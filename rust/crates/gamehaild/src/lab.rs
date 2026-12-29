//! Open Lab Page (`src/gamehail/lab.py`): the lab.starorg.tools page for whatever the pilot
//! just asked about.
//!
//! Nothing asks the model. A turn's MCP calls and their results ([`ToolCall`]) already say
//! which record the answer came from; [`find_entity`] picks it out and [`Lab::page_for`]
//! turns it into a link. Both run when the key is pressed, so a turn pays nothing for this.
//!
//! This module knows two things and both are Star Citizen's: what starorg-codex results
//! look like, and which pages the lab has. A game gets links only if its module sets
//! `lab = "https://..."`.
//!
//! Which page opens: the first in the row that has the record wins, checked against the
//! JSON the site itself loads, so a link never lands on an empty page.
//!
//! | asked about          | tool                    | page                                        |
//! |----------------------|-------------------------|---------------------------------------------|
//! | where an ore is      | where_mined             | map ore finder, else the mineral's record   |
//! | a ship               | item, search, compare   | loadout                                     |
//! | an item's numbers    | item, search, compare   | FPS kit, blueprint, resource, trade map     |
//! | how to get / craft   | how_to_obtain           | blueprint, resource, trade map, FPS kit     |
//! | where to loot        | where_found             | blueprint, resource, trade map, FPS kit     |
//! | where to buy         | where_to_buy            | trade map, resource, blueprint, FPS kit     |
//! | a commodity's price  | uex_commodity_prices    | resource, trade map                         |
//! | a trade route        | uex_trade_routes        | its commodity: resource, trade map          |
//! | a mission            | mission                 | that mission, else the mission search       |

use std::{
    any::Any,
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use gamehail_control::{config::LabConfig, protocol::LabPage};
use log::{debug, info, warn};
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::{backend::ToolCall, find_on_path, lock, terminate};

/// Silence on one connection.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// The most one file may take in all; a fetch that no press waits for any longer still ends.
const FETCH_LIMIT: Duration = Duration::from_secs(60);
/// Bytes read of one file, unpacked. The largest today is a few megabytes.
const FETCH_BYTES: u64 = 64 << 20;

/// The first one installed opens the page as an app window (no tabs, no address bar).
const BROWSERS: [&str; 8] = [
    "google-chrome-stable",
    "google-chrome",
    "chromium",
    "chromium-browser",
    "brave",
    "brave-browser",
    "microsoft-edge-stable",
    "vivaldi-stable",
];

/// How long our own window gets to close before it is killed.
const WINDOW_GRACE: Duration = Duration::from_secs(3);

/// The time limits of [`SiteData`]; tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// All the site data one press may wait for, however many files.
    pub press_budget: Duration,
    /// How long a fetched file counts as fresh.
    pub index_ttl: Duration,
    /// After a failed refresh, use the kept copies this long.
    pub retry: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            press_budget: Duration::from_secs(5),
            index_ttl: Duration::from_secs(3600),
            retry: Duration::from_secs(60),
        }
    }
}

// -- what was asked about --------------------------------------------------------------

/// What a question was about: a row of the table in the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Question {
    Mined,
    Ship,
    Stats,
    Obtain,
    Loot,
    Buy,
    Price,
    Mission,
}

impl Question {
    /// Every question, with Python's name for it.
    pub const ALL: [(Self, &str); 8] = [
        (Self::Mined, "mined"),
        (Self::Ship, "ship"),
        (Self::Stats, "stats"),
        (Self::Obtain, "obtain"),
        (Self::Loot, "loot"),
        (Self::Buy, "buy"),
        (Self::Price, "price"),
        (Self::Mission, "mission"),
    ];
}

/// The record a turn's answer came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    pub question: Question,
    /// Class name, ship id, ore key; for a mission the words searched for.
    pub key: String,
    pub name: String,
    /// Ore, shop: star systems, in the answer's own order.
    pub systems: Vec<String>,
    /// Item: its blueprint's record name, when the tool gave it.
    pub blueprint: String,
    /// Mission: contract record names.
    pub contracts: Vec<String>,
    /// Mission: mission broker ids.
    pub ids: Vec<String>,
}

impl Entity {
    pub fn new(question: Question, key: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            question,
            key: key.into(),
            name: name.into(),
            systems: Vec::new(),
            blueprint: String::new(),
            contracts: Vec::new(),
            ids: Vec::new(),
        }
    }
}

/// Lower case, accents and punctuation off: how the site's own search compares.
pub(crate) fn fold(text: &str) -> String {
    let plain: String = text.nfkd().filter(char::is_ascii).collect();
    plain
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Python's `str(value or "")` for what these files hold: text and numbers.
pub(crate) fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) if number.as_f64() != Some(0.0) => number.to_string(),
        _ => String::new(),
    }
}

/// The objects in a list; anything else has none.
pub(crate) fn dicts(value: &Value) -> Vec<&Value> {
    let items = value.as_array().map_or(&[][..], Vec::as_slice);
    items.iter().filter(|item| item.is_object()).collect()
}

pub(crate) fn rows(value: &Value) -> Vec<&Value> {
    dicts(&value["rows"])
}

/// A record's identity, `""` for none.
pub(crate) fn key(record: &Value) -> String {
    ["key", "className", "ore"]
        .into_iter()
        .map(|field| text(&record[field]))
        .find(|key| !key.is_empty())
        .unwrap_or_default()
}

/// First occurrences only, in order.
pub(crate) fn unique(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = Vec::new();
    for item in items {
        if !seen.contains(&item) {
            seen.push(item);
        }
    }
    seen
}

/// The record the question meant, as its place in the list: the only match, or the one
/// called exactly that.
///
/// A list of loose matches ("gladius" -> 65 items, seats and posters first) resolves to
/// nothing: its first row is not what was asked.
pub(crate) fn pick(
    records: &[&Value],
    asked: &Value,
    data: &Value,
    total: &Value,
) -> Option<usize> {
    let known: Vec<usize> = (0..records.len())
        .filter(|&i| !key(records[i]).is_empty())
        .collect();
    if let [only] = known[..]
        && (total.is_null() || total.as_f64() == Some(1.0))
    {
        return Some(only);
    }
    // The name codex answered for instead.
    let used = match &data["inexact"]["used"] {
        Value::String(name) => name.clone(),
        record => key(record),
    };
    let wanted = [fold(&text(asked)), fold(&used)];
    let is_wanted = |name: String| !name.is_empty() && wanted.contains(&name);
    known
        .into_iter()
        .find(|&i| is_wanted(fold(&key(records[i]))) || is_wanted(fold(&text(&records[i]["name"]))))
}

fn item(record: &Value, question: Question) -> Option<Entity> {
    let key = key(record);
    if key.is_empty() {
        return None;
    }
    let question = if record["kind"] == "ship" {
        Question::Ship
    } else {
        question
    };
    let name = Some(text(&record["name"])).filter(|name| !name.is_empty());
    Some(Entity::new(
        question,
        key.clone(),
        name.unwrap_or_else(|| key.clone()),
    ))
}

fn mission(data: &Value, query: &str) -> Option<Entity> {
    let contracts = rows(&data["contracts"]);
    let brokers = rows(&data["missions"]);
    if contracts.is_empty() && brokers.is_empty() {
        return None;
    }
    let total = |list: &str| data[list]["total"].as_u64().unwrap_or(0);
    let found = total("contracts") + total("missions");
    let titles = unique(
        contracts
            .iter()
            .filter_map(|c| c["missions"].as_array())
            .flatten()
            .map(text),
    );
    // Many hits open the search the tool ran; one title (or one mission) opens as itself.
    let name = match &titles[..] {
        [title] if found == contracts.len() as u64 => title.as_str(),
        _ => query,
    };
    let mut entity = Entity::new(Question::Mission, name, name);
    if found == 1 {
        entity.contracts = contracts.iter().map(|c| text(&c["contract"])).collect();
        entity.ids = brokers.iter().map(|m| text(&m["id"])).collect();
    }
    Some(entity)
}

fn entity(call: &ToolCall) -> Option<Entity> {
    let tool = call.name.rsplit("__").next().unwrap_or_default();
    let args = &call.args;
    // A newer codex may answer in another shape; that costs a link, nothing else.
    let data: Value = match serde_json::from_str(&call.result) {
        Ok(data @ Value::Object(_)) => data,
        Ok(_) => return None,
        Err(e) => {
            debug!("no entity in {}: {e}", call.name);
            return None;
        }
    };
    let results = dicts(&data["results"]);
    match tool {
        "item" => item(&data["item"], Question::Stats),
        "compare" => item(dicts(&data["items"]).first()?, Question::Stats),
        "search" => {
            let rows = rows(&data);
            let hit = pick(&rows, &args["query"], &data, &data["total"])?;
            item(rows[hit], Question::Stats)
        }
        "where_mined" => {
            let hit = results[pick(&results, &args["ore"], &data, &data["matches"])?];
            let mut entity = item(hit, Question::Mined)?;
            entity.question = Question::Mined;
            let belts = rows(&hit["belts"]);
            let systems = belts.iter().map(|belt| text(&belt["system"]));
            entity.systems = unique(systems.filter(|system| !system.is_empty()));
            Some(entity)
        }
        "how_to_obtain" | "where_found" | "where_to_buy" => {
            let items: Vec<&Value> = results.iter().map(|r| &r["item"]).collect();
            let hit = pick(&items, &args["item"], &data, &data["matches"])?;
            let source = results[hit];
            let question = match tool {
                "how_to_obtain" => Question::Obtain,
                "where_found" => Question::Loot,
                _ => Question::Buy,
            };
            let mut entity = item(items[hit], question)?;
            if let Some(blueprint) = dicts(&source["blueprints"]).first() {
                let record = text(&blueprint["record"]);
                entity.blueprint = record.rsplit('.').next().unwrap_or_default().to_owned();
            }
            // "Checkmate Station, Monox Lagrange Point 4, Pyro"
            entity.systems = unique(rows(&source["shops"]).iter().map(|shop| {
                let location = text(&shop["location"]);
                location.rsplit(", ").next().unwrap_or_default().to_owned()
            }));
            Some(entity)
        }
        "uex_commodity_prices" => {
            let name = text(&args["commodity"]);
            (!name.is_empty()).then(|| Entity::new(Question::Price, name.clone(), name))
        }
        // A commodity's routes, or the best one from a terminal: that commodity's page,
        // where all its terminals are, which no card has room for.
        "uex_trade_routes" => {
            let asked = text(&args["commodity"]);
            let first = rows(&data["routes"])
                .first()
                .map(|row| text(&row["commodity_name"]));
            let name = first.filter(|name| !name.is_empty()).unwrap_or(asked);
            (!name.is_empty()).then(|| Entity::new(Question::Price, name.clone(), name))
        }
        "mission" => mission(&data, &text(&args["query"])),
        _ => None,
    }
}

/// The last thing a turn looked up and found.
pub fn find_entity(calls: &[ToolCall]) -> Option<Entity> {
    calls.iter().rev().find_map(entity)
}

// -- the lab's own data ----------------------------------------------------------------

/// One of the site's JSON files, reduced to what a page is chosen by.
trait Index: Any + Send + Sync + Sized {
    /// The file, without `.json`.
    const NAME: &str;

    /// `None` when the file has another shape than expected.
    fn build(data: &Value) -> Option<Self>;
}

/// A list the file must have.
fn list<'a>(value: &'a Value, name: &str) -> Option<&'a Vec<Value>> {
    value[name].as_array()
}

/// A text or number the record must have.
fn must(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

struct Resources {
    /// Ore key -> the mineral's id and its keys on the map.
    ores: HashMap<String, (String, Vec<String>)>,
    /// Folded name -> resource id.
    names: HashMap<String, String>,
}

impl Index for Resources {
    const NAME: &str = "resources";

    fn build(data: &Value) -> Option<Self> {
        let mut ores = HashMap::new();
        for mineral in list(data, "minerals")? {
            let texts = |field: &str| -> Vec<String> {
                let items = mineral[field].as_array().into_iter().flatten();
                items.map(text).collect()
            };
            for ore in texts("ores") {
                let record = (must(&mineral["id"])?, texts("map"));
                ores.insert(ore.to_lowercase(), record);
            }
        }
        let names = list(data, "resources")?
            .iter()
            .map(|r| Some((fold(&must(&r["name"])?), must(&r["id"])?)))
            .collect::<Option<_>>()?;
        Some(Self { ores, names })
    }
}

/// How many places each star system has something in, in the order they were met.
#[derive(Default, Clone)]
struct Systems(Vec<(String, usize)>);

impl Systems {
    fn add(&mut self, system: &str) {
        match self.0.iter_mut().find(|(name, _)| name == system) {
            Some((_, count)) => *count += 1,
            None => self.0.push((system.to_owned(), 1)),
        }
    }

    /// The system to open the map on: the answer's first that has it, else the one with the
    /// most places, the first of equals.
    fn best(&self, e: &Entity) -> Option<String> {
        let has = |system: &&String| self.0.iter().any(|(name, _)| name == *system);
        e.systems.iter().find(has).cloned().or_else(|| {
            let most = self.0.iter().map(|(_, count)| *count).max()?;
            let found = self.0.iter().find(|(_, count)| *count == most)?;
            Some(found.0.clone())
        })
    }
}

struct Map {
    ores: HashMap<String, Systems>,
    /// Terminal id -> its system.
    terminals: HashMap<String, String>,
}

impl Index for Map {
    const NAME: &str = "map";

    fn build(data: &Value) -> Option<Self> {
        let mining = &data["mining"];
        let listed = |ore: &str| match &mining["ores"] {
            Value::Object(ores) => ores.contains_key(ore),
            Value::Array(ores) => ores.iter().any(|o| o == ore),
            _ => false,
        };
        let mut ores: HashMap<String, Systems> = HashMap::new();
        for provider in list(mining, "providers")? {
            let system = text(&provider["s"]);
            if system.is_empty() {
                continue; // "Lagrange points (A)" and the like: in no one system
            }
            let here = rows(provider);
            let here = here.iter().filter_map(|row| row["ores"].as_array());
            for ore in unique(here.flatten().map(|ore| text(&ore[0]))) {
                if listed(&ore) {
                    ores.entry(ore).or_default().add(&system);
                }
            }
        }
        let terminals = list(&data["uex"], "terminals")?
            .iter()
            .map(|t| (text(&t["id"]), text(&t["s"])))
            .filter(|(_, system)| !system.is_empty())
            .collect();
        Some(Self { ores, terminals })
    }
}

struct Missions {
    ids: HashSet<String>,
    contracts: HashMap<String, String>,
    /// What the mission list shows by default, released contracts: folded title and key.
    listed: Vec<String>,
}

impl Index for Missions {
    const NAME: &str = "missions";

    fn build(data: &Value) -> Option<Self> {
        let titles = list(data, "titles")?;
        let mut found = Self {
            ids: HashSet::new(),
            contracts: HashMap::new(),
            listed: Vec::new(),
        };
        for row in list(data, "rows")? {
            let (id, contract) = (must(&row["id"])?, must(&row["k"])?);
            let unreleased = match &row["nr"] {
                Value::Null | Value::Bool(false) => false,
                Value::Number(n) => n.as_f64() != Some(0.0),
                _ => true,
            };
            if row["s"] == "c" && !unreleased {
                let title = match row["t"].as_u64() {
                    Some(at) => text(titles.get(usize::try_from(at).ok()?)?),
                    None => String::new(),
                };
                let line = format!("{} {}", fold(&title), fold(&contract));
                found.listed.push(line);
            }
            found.ids.insert(id.clone());
            found.contracts.insert(contract, id);
        }
        Some(found)
    }
}

/// Item name -> the terminals that sell it.
struct Offers(HashMap<String, Vec<String>>);

impl Index for Offers {
    const NAME: &str = "map-uex";

    fn build(data: &Value) -> Option<Self> {
        let offers = |item: &Value| {
            let sold_at = item[1].as_array()?;
            Some((
                must(&item[0])?,
                sold_at.iter().map(|o| text(&o[0])).collect(),
            ))
        };
        let items = list(data, "items")?.iter().map(offers);
        items.collect::<Option<_>>().map(Self)
    }
}

/// Ship id in lower case -> as the site writes it.
struct Ships(HashMap<String, String>);

impl Index for Ships {
    const NAME: &str = "loadout";

    fn build(data: &Value) -> Option<Self> {
        let ids = list(data, "ships")?.iter().map(|ship| {
            let id = must(&ship["id"])?;
            Some((id.to_lowercase(), id))
        });
        ids.collect::<Option<_>>().map(Self)
    }
}

/// Blueprint record name in lower case -> its id.
struct Blueprints(HashMap<String, String>);

impl Index for Blueprints {
    const NAME: &str = "blueprints";

    fn build(data: &Value) -> Option<Self> {
        let records = list(data, "rows")?
            .iter()
            .map(|row| Some((must(&row["k"])?.to_lowercase(), must(&row["id"])?)));
        records.collect::<Option<_>>().map(Self)
    }
}

/// What the FPS kit page can add.
struct Kit(HashSet<String>);

impl Index for Kit {
    const NAME: &str = "kit";

    fn build(data: &Value) -> Option<Self> {
        let armor = list(data, "armor")?.iter().map(|a| must(&a[0]));
        let weapons = list(data, "weapons")?.iter().map(|w| must(&w["id"]));
        armor.chain(weapons).collect::<Option<_>>().map(Self)
    }
}

/// Why a file could not be had.
#[derive(Debug, Clone)]
pub enum FetchError {
    /// The site does not answer, which it then will not for any other file either.
    Unreachable(String),
    /// It answered, but not with this file.
    Bad(String),
}

/// Gets one of the site's files by URL.
pub type Fetch = Arc<dyn Fn(&str) -> Result<Value, FetchError> + Send + Sync>;

/// [`Fetch`] over HTTP(S), checking certificates against the system's.
pub fn http_fetch() -> Fetch {
    let config = ureq::Agent::config_builder()
        .tls_config(crate::mcp::system_tls())
        .timeout_connect(Some(FETCH_TIMEOUT))
        .timeout_recv_response(Some(FETCH_TIMEOUT))
        .timeout_global(Some(FETCH_LIMIT))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    Arc::new(move |url| {
        // A page from https may not send us on to plain http.
        let request = agent
            .get(url)
            .config()
            .https_only(url.starts_with("https:"))
            .build();
        let failed = |e: ureq::Error| match e {
            ureq::Error::StatusCode(code) => FetchError::Bad(format!("HTTP error {code}")),
            e => FetchError::Unreachable(e.to_string()),
        };
        let mut response = request.call().map_err(failed)?;
        let body = response.body_mut().with_config().limit(FETCH_BYTES);
        let body = body.read_to_vec().map_err(failed)?;
        serde_json::from_slice(&body).map_err(|e| FetchError::Bad(e.to_string()))
    })
}

type Loaded = Arc<dyn Any + Send + Sync>;

/// A fetch under way, joined by every press that needs the file.
#[derive(Default)]
struct Load {
    result: Mutex<Option<Result<Loaded, FetchError>>>,
    done: Condvar,
}

#[derive(Default)]
struct Kept {
    /// Index name -> when it was fetched, and the index.
    indexes: HashMap<&'static str, (Instant, Loaded)>,
    loading: HashMap<&'static str, Arc<Load>>,
}

/// The ids the lab has pages for, read from its JSON and kept for an hour.
struct SiteData {
    base: String,
    fetch: Fetch,
    limits: Limits,
    /// Shared with the fetching threads.
    kept: Arc<Mutex<Kept>>,
    /// When to try again, by index name; `""` is the whole site.
    retry_at: HashMap<&'static str, Instant>,
    /// When the press being served stops waiting.
    deadline: Instant,
}

impl SiteData {
    fn new(base: &str, fetch: Fetch, limits: Limits) -> Self {
        Self {
            base: base.to_owned(),
            fetch,
            limits,
            kept: Arc::default(),
            retry_at: HashMap::new(),
            deadline: Instant::now() + limits.press_budget,
        }
    }

    /// Fetch an index on a thread of its own, joining a fetch already under way. No timeout
    /// bounds a name lookup or a site that trickles, so the press waits on the [`Load`]
    /// instead. A fetch it gave up on is still kept when it lands.
    fn load<T: Index>(&self) -> Result<Loaded, FetchError> {
        let load = {
            let mut kept = lock(&self.kept);
            match kept.loading.get(T::NAME) {
                Some(running) => Arc::clone(running),
                None => {
                    let load = Arc::new(Load::default());
                    let work = {
                        let (load, kept) = (Arc::clone(&load), Arc::clone(&self.kept));
                        let fetch = Arc::clone(&self.fetch);
                        let url = format!("{}/{}.json", self.base, T::NAME);
                        move || {
                            let fresh = fetch(&url).and_then(|data| {
                                let index = T::build(&data).map(|index| Arc::new(index) as Loaded);
                                index.ok_or_else(|| FetchError::Bad("unexpected content".into()))
                            });
                            {
                                let mut kept = lock(&kept);
                                kept.loading.remove(T::NAME);
                                if let Ok(index) = &fresh {
                                    let entry = (Instant::now(), Arc::clone(index));
                                    kept.indexes.insert(T::NAME, entry);
                                }
                            }
                            *lock(&load.result) = Some(fresh);
                            load.done.notify_all();
                        }
                    };
                    thread::Builder::new()
                        .name(format!("lab-{}", T::NAME))
                        .spawn(work)
                        .map_err(|e| FetchError::Bad(e.to_string()))?;
                    kept.loading.insert(T::NAME, Arc::clone(&load));
                    load
                }
            }
        };
        let left = self.deadline.saturating_duration_since(Instant::now());
        let (result, _) = load
            .done
            .wait_timeout_while(lock(&load.result), left, |result| result.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        result
            .clone()
            .unwrap_or_else(|| Err(FetchError::Unreachable("the site took too long".to_owned())))
    }

    fn index<T: Index>(&mut self) -> Result<Arc<T>, String> {
        let now = Instant::now();
        let kept = lock(&self.kept).indexes.get(T::NAME).cloned();
        let typed = |index: Loaded| index.downcast::<T>().map_err(|_| "mixed up".to_owned());
        let hold_off = [T::NAME, ""]
            .iter()
            .any(|name| self.retry_at.get(name).is_some_and(|at| now < *at));
        if let Some((at, index)) = &kept
            && (now.duration_since(*at) < self.limits.index_ttl || hold_off)
        {
            return typed(Arc::clone(index));
        }
        let (name, why) = match self.load::<T>() {
            Ok(index) => return typed(index),
            // A site that does not answer is down for every index, not just this one.
            Err(FetchError::Unreachable(why)) => ("", why),
            Err(FetchError::Bad(why)) => (T::NAME, why),
        };
        self.retry_at
            .insert(name, Instant::now() + self.limits.retry);
        warn!("lab data {}.json: {why}", T::NAME);
        match kept {
            Some((_, index)) => typed(index),
            None => Err(format!("could not check the lab's {} data: {why}", T::NAME)),
        }
    }
}

// -- pages -----------------------------------------------------------------------------

/// A path on the lab and its parameters.
type Link = (&'static str, Vec<(&'static str, String)>);

/// The page this gives, `None` when the lab has nothing on the entity there.
type Page = fn(&mut SiteData, &Entity) -> Result<Option<Link>, String>;

fn ore_finder(site: &mut SiteData, e: &Entity) -> Result<Option<Link>, String> {
    let resources = site.index::<Resources>()?;
    let Some((_, map_keys)) = resources.ores.get(&e.key.to_lowercase()) else {
        return Ok(None);
    };
    for ore in map_keys {
        let map = site.index::<Map>()?;
        if let Some(system) = map.ores.get(ore).and_then(|found| found.best(e)) {
            let parameters = vec![
                ("sys", system),
                ("tab", "mining".to_owned()),
                ("ore", ore.clone()),
            ];
            return Ok(Some(("map.html", parameters)));
        }
    }
    Ok(None)
}

fn mineral(site: &mut SiteData, e: &Entity) -> Result<Option<Link>, String> {
    let resources = site.index::<Resources>()?;
    let found = resources.ores.get(&e.key.to_lowercase());
    Ok(found.map(|(id, _)| ("resources.html", vec![("m", id.clone())])))
}

fn resource(site: &mut SiteData, e: &Entity) -> Result<Option<Link>, String> {
    let resources = site.index::<Resources>()?;
    let link = |id: &String| {
        let parameters = vec![("tab", "resources".to_owned()), ("r", id.clone())];
        ("resources.html", parameters)
    };
    Ok(resources.names.get(&fold(&e.name)).map(link))
}

fn loadout(site: &mut SiteData, e: &Entity) -> Result<Option<Link>, String> {
    let ships = site.index::<Ships>()?;
    let ship = ships.0.get(&e.key.to_lowercase());
    Ok(ship.map(|id| ("loadout.html", vec![("ship", id.clone())])))
}

fn blueprint(site: &mut SiteData, e: &Entity) -> Result<Option<Link>, String> {
    let records = site.index::<Blueprints>()?;
    let crafted = format!("bp_craft_{}", e.key.to_lowercase());
    let named = records.0.get(&e.blueprint.to_lowercase());
    let found = named.or_else(|| records.0.get(&crafted));
    Ok(found.map(|id| ("blueprints.html", vec![("bp", id.clone())])))
}

fn kit(site: &mut SiteData, e: &Entity) -> Result<Option<Link>, String> {
    let key = e.key.to_lowercase();
    let has = site.index::<Kit>()?.0.contains(&key);
    Ok(has.then(|| ("kit.html", vec![("add", key)])))
}

fn trade(site: &mut SiteData, e: &Entity) -> Result<Option<Link>, String> {
    let items = site.index::<Offers>()?;
    let Some(offers) = items.0.get(&e.name).filter(|offers| !offers.is_empty()) else {
        return Ok(None);
    };
    let map = site.index::<Map>()?;
    let mut found = Systems::default();
    for system in offers.iter().filter_map(|t| map.terminals.get(t)) {
        found.add(system);
    }
    Ok(found.best(e).map(|system| {
        let parameters = vec![
            ("sys", system),
            ("tab", "trade".to_owned()),
            ("item", e.name.clone()),
        ];
        ("map.html", parameters)
    }))
}

fn mission_page(site: &mut SiteData, e: &Entity) -> Result<Option<Link>, String> {
    let data = site.index::<Missions>()?;
    let contracts = e.contracts.iter().map(|c| data.contracts.get(c));
    let known = e.ids.iter().filter(|id| data.ids.contains(*id)).map(Some);
    if let [Some(id)] = contracts.chain(known).collect::<Vec<_>>()[..] {
        return Ok(Some(("missions.html", vec![("m", id.clone())])));
    }
    let folded = fold(&e.key);
    let words: Vec<&str> = folded.split_whitespace().collect();
    let matches = |line: &String| words.iter().all(|word| line.contains(word));
    if !words.is_empty() && data.listed.iter().any(matches) {
        return Ok(Some(("missions.html", vec![("q", e.key.clone())])));
    }
    Ok(None)
}

/// The one place that decides which page a question opens (table in the module docs).
fn pages(question: Question) -> &'static [Page] {
    match question {
        Question::Mined => &[ore_finder, mineral],
        Question::Ship => &[loadout],
        Question::Stats => &[kit, blueprint, resource, trade],
        Question::Obtain => &[blueprint, resource, trade, kit, loadout],
        Question::Loot => &[blueprint, resource, trade, kit],
        Question::Buy => &[trade, resource, blueprint, kit, loadout],
        Question::Price => &[resource, trade],
        Question::Mission => &[mission_page],
    }
}

/// A link on the lab, LIVE data, every value percent-encoded.
pub fn build_url(base: &str, path: &str, parameters: &[(&str, String)]) -> String {
    let mut url = format!("{}/{path}?channel=live", base.trim_end_matches('/'));
    for (name, value) in parameters {
        url.push('&');
        url.push_str(name);
        url.push('=');
        for byte in value.bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                url.push(char::from(byte));
            } else {
                url.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    url
}

/// https on exactly the module's lab host, and nothing a browser could read otherwise.
pub fn allowed(url: &str, base: &str) -> bool {
    fn host(url: &str) -> Option<&str> {
        let (scheme, rest) = url.split_once("://")?;
        let host = rest.split(['/', '?', '#']).next()?;
        let named = !host.is_empty() && !host.starts_with(':');
        (scheme.eq_ignore_ascii_case("https") && named).then_some(host)
    }
    // Printable ASCII, no space or backslash.
    let plain = url.bytes().all(|b| b.is_ascii_graphic() && b != b'\\');
    plain
        && host(url)
            .zip(host(base))
            .is_some_and(|(got, want)| got == want && !got.contains('@'))
}

// -- opening it ------------------------------------------------------------------------

/// `shutil.which`.
pub type Which = Box<dyn Fn(&str) -> Option<PathBuf> + Send>;

/// What the window needs to know of the machine; tests make it up.
pub struct Machine {
    pub which: Which,
    /// Whether systemd's user manager runs us as a service.
    pub in_user_service: bool,
    /// The browser profile our own window runs in.
    pub profile: PathBuf,
}

impl Machine {
    /// This one.
    pub fn real() -> Self {
        let cgroup = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
        Self {
            which: Box::new(find_on_path),
            in_user_service: is_user_service(&cgroup),
            profile: gamehail_control::paths::cache_dir().join("lab-browser"),
        }
    }
}

/// Whether a `/proc/<pid>/cgroup` (v2) is that of a service of the user manager.
fn is_user_service(cgroup: &str) -> bool {
    let cgroup = cgroup.trim();
    cgroup.contains("/user@") && cgroup.ends_with(".service")
}

/// `shlex.split(command)`: words as a POSIX shell would cut them, nothing expanded.
pub fn split_command(command: &str) -> Result<Vec<String>, &'static str> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => words.extend(word.take()),
            '\\' => word
                .get_or_insert_default()
                .push(chars.next().ok_or("No escaped character")?),
            '\'' | '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next().ok_or("No closing quotation")? {
                        end if end == c => break,
                        // Within double quotes a backslash escapes only itself and the quote.
                        '\\' if c == '"' => {
                            let next = chars.next().ok_or("No escaped character")?;
                            if next != '\\' && next != '"' {
                                word.push('\\');
                            }
                            word.push(next);
                        }
                        other => word.push(other),
                    }
                }
            }
            other => word.get_or_insert_default().push(other),
        }
    }
    words.extend(word);
    Ok(words)
}

/// One small browser window, replaced on every press.
///
/// A default window runs in a browser profile of its own. That makes it a process we own:
/// it takes the size asked for even while the pilot's browser is open, and the next press
/// closes it and opens the new page on top, so there is never more than one. A custom
/// command (or xdg-open) may hand the link to a browser that is already running, which
/// leaves nothing to close: those open a window or tab per press, and outlive the daemon.
pub struct Window {
    cfg: LabConfig,
    machine: Machine,
    /// The window we own.
    ours: Option<Child>,
    /// Commands that are not ours to close; kept to be reaped once they have ended.
    others: Vec<Child>,
}

impl Window {
    pub fn new(cfg: LabConfig, machine: Machine) -> Self {
        Self {
            cfg,
            machine,
            ours: None,
            others: Vec::new(),
        }
    }

    /// The command, and whether the process it starts is ours to close.
    pub fn argv(&self, url: &str) -> Result<(Vec<String>, bool), String> {
        if !self.cfg.command.is_empty() {
            let mut words = split_command(&self.cfg.command)
                .map_err(|e| format!("[lab] command is not a valid command line: {e}"))?;
            if words.iter().any(|word| word.contains("{url}")) {
                for word in &mut words {
                    *word = word.replace("{url}", url);
                }
            } else {
                words.push(url.to_owned());
            }
            return Ok((words, false));
        }
        let browser = BROWSERS.iter().find_map(|name| (self.machine.which)(name));
        Ok(match browser {
            Some(browser) => {
                let (width, height) = (self.cfg.width, self.cfg.height);
                let argv = vec![
                    browser.display().to_string(),
                    format!("--app={url}"),
                    format!("--window-size={width},{height}"),
                    format!("--user-data-dir={}", self.machine.profile.display()),
                    "--no-first-run".to_owned(),
                    "--no-default-browser-check".to_owned(),
                ];
                (argv, true)
            }
            None => (vec!["xdg-open".to_owned(), url.to_owned()], false),
        })
    }

    /// The command, in a systemd scope of its own when we run as a service.
    ///
    /// Stopping a service kills its whole cgroup, and a new session does not leave that. The
    /// pilot's own browser, started by a press, would die with every daemon restart.
    pub fn detached(&self, argv: Vec<String>) -> Vec<String> {
        let which = &self.machine.which;
        let systemd_run = match (self.machine.in_user_service, which(&argv[0])) {
            (true, Some(_)) => which("systemd-run"),
            _ => None, // a missing command: let the start say so
        };
        let Some(systemd_run) = systemd_run else {
            return argv;
        };
        let mut wrapped = vec![systemd_run.display().to_string()];
        wrapped.extend(
            [
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--description=gamehail lab page",
            ]
            .map(str::to_owned),
        );
        // systemd-run would expand "$x" itself. The switch is newer (v254) than --scope, so
        // it is only passed when it matters.
        if argv.iter().any(|word| word.contains('$')) {
            wrapped.push("--expand-environment=no".to_owned());
        }
        wrapped.push("--".to_owned());
        wrapped.extend(argv);
        wrapped
    }

    pub fn open(&mut self, url: &str) -> Result<(), String> {
        let (mut argv, ours) = self.argv(url)?;
        if !ours {
            argv = self.detached(argv);
        }
        self.others
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        self.close();
        use std::os::unix::process::CommandExt;
        let child = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Not hit by a Ctrl-C meant for a daemon run in a terminal.
            .process_group(0)
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", argv[0]))?;
        if ours {
            self.ours = Some(child);
        } else {
            self.others.push(child);
        }
        Ok(())
    }

    /// Close the window we own. Until it is gone the profile is locked and a new window
    /// would join it.
    fn close(&mut self) {
        if let Some(mut child) = self.ours.take() {
            terminate(&mut child, WINDOW_GRACE);
        }
    }
}

/// What the pipeline holds: the turn's calls in, a window out.
pub struct Lab {
    /// Held for a whole press: a second one waits for the first.
    inner: Mutex<Inner>,
    fetch: Fetch,
    limits: Limits,
}

struct Inner {
    window: Window,
    site: Option<SiteData>,
}

impl Lab {
    pub fn new(cfg: LabConfig) -> Self {
        Self::with(cfg, Machine::real(), http_fetch(), Limits::default())
    }

    /// [`new`](Self::new) on a made-up machine and site, for tests.
    pub fn with(cfg: LabConfig, machine: Machine, fetch: Fetch, limits: Limits) -> Self {
        Self {
            inner: Mutex::new(Inner {
                window: Window::new(cfg, machine),
                site: None,
            }),
            fetch,
            limits,
        }
    }

    /// Settings for the next window.
    pub fn set_config(&self, cfg: LabConfig) {
        lock(&self.inner).window.cfg = cfg;
    }

    /// The link for an entity, or in words why there is none.
    pub fn page_for(&self, base: &str, entity: &Entity) -> Result<String, String> {
        self.link(&mut lock(&self.inner), base, entity)
    }

    fn link(&self, inner: &mut Inner, base: &str, entity: &Entity) -> Result<String, String> {
        let base = base.trim_end_matches('/');
        if inner.site.as_ref().is_none_or(|site| site.base != base) {
            inner.site = None;
        }
        let site = inner
            .site
            .get_or_insert_with(|| SiteData::new(base, Arc::clone(&self.fetch), self.limits));
        site.deadline = Instant::now() + self.limits.press_budget;
        for page in pages(entity.question) {
            if let Some((path, parameters)) = page(site, entity)? {
                return Ok(build_url(base, path, &parameters));
            }
        }
        Err(format!("the lab has no page for {}", entity.name))
    }

    /// Open the page for a turn's lookups. The error says, in words, why nothing opened.
    pub fn open(&self, base: &str, calls: &[ToolCall]) -> Result<LabPage, String> {
        let entity = find_entity(calls)
            .ok_or("the last answer did not look up anything the lab has a page for")?;
        let mut inner = lock(&self.inner);
        let url = self.link(&mut inner, base, &entity)?;
        if !allowed(&url, base) {
            return Err(format!(
                "refusing to open {url}: not an https page of {base}"
            ));
        }
        inner.window.open(&url)?;
        info!("lab page for {}: {url}", entity.name);
        Ok(LabPage {
            url,
            name: entity.name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_service_is_recognised() {
        let user = "0::/user.slice/user-1000.slice/user@1000.service/app.slice";
        assert!(is_user_service(&format!("{user}/gamehail.service\n")));
        assert!(!is_user_service(&format!("{user}/app-konsole-1.scope\n")));
        // No user manager to ask.
        assert!(!is_user_service("0::/system.slice/gamehail.service\n"));
    }

    #[test]
    fn folding_drops_case_accents_and_punctuation() {
        assert_eq!(fold(" Müller's  FS-9 (LMG) "), "muller s fs 9 lmg");
        assert_eq!(fold("ﬁ"), "fi");
        assert_eq!(fold("—"), "");
    }

    #[test]
    fn the_first_of_the_systems_with_most_places_wins() {
        let mut systems = Systems::default();
        for system in ["Pyro", "Stanton", "Nyx", "Stanton", "Nyx"] {
            systems.add(system);
        }
        let mut entity = Entity::new(Question::Mined, "x", "x");
        assert_eq!(systems.best(&entity).unwrap(), "Stanton");
        entity.systems = vec!["Terra".to_owned(), "Pyro".to_owned()];
        assert_eq!(systems.best(&entity).unwrap(), "Pyro");
        assert_eq!(Systems::default().best(&entity), None);
    }
}

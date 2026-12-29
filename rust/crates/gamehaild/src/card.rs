//! What a turn's lookups were about, and the info card for it (`docs/cards.md`).
//!
//! As with Open Lab Page (`lab.rs`) nothing asks the model: the MCP calls and their results
//! say it all. The model's words are used for one thing only, to tell which of several things
//! that were looked up the answer is about; no value on a card comes from them. What the data
//! does not have is left out.
//!
//! This is the one place that knows starorg-codex's results as cards. A result of another
//! shape costs the card a line, or the card, and nothing else.

use std::collections::BTreeMap;

use gamehail_control::card::{CARD_VERSION, Card, CardKind, Figure, Row, Tone};
use serde_json::{Value, json};

use crate::{
    backend::ToolCall,
    lab::{dicts, fold, key, pick, rows, text, unique},
};

/// The longest text on a card, and the most lines and compared things.
const TEXT_MAX: usize = 120;
const ROWS_MAX: usize = 12;
const COLUMNS_MAX: usize = 3;
/// As many of a terminal's commodities as one lookup gives.
const TERMINAL_PAGE: usize = 50;
/// How many more pages of a terminal the card asks for, at most.
const TERMINAL_MORE: u64 = 2;
/// As many pools as one `reward_pools` lookup gives.
const POOLS_PAGE: usize = 50;
/// As many terminals as the card asks `uex_terminals` for at once.
const TERMINALS_PAGE: usize = 50;
/// A price this many days old is one starorg-codex calls stale too.
const STALE_DAYS: i64 = 30;

/// One kind of thing the server says about a subject; the newest of each is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Fact {
    /// `item`: identity and stats.
    Item,
    /// `search`: identity only.
    Listed,
    /// `where_to_buy`: an item's shops.
    Shops,
    /// `where_to_buy`: a ship's sellers and renters.
    Vehicle,
    /// `how_to_obtain`.
    Obtain,
    /// `where_found`: loot, and where a plant grows.
    Found,
    Mined,
    /// `uex_commodity_prices`.
    Prices,
    /// `uex_marketplace`.
    Market,
    /// `scan_signature` with an ore: what its rocks read on a scanner.
    Signatures,
    /// `scan_signature` with a number.
    Scan,
    /// `scan_signature` without one, asked for on its own: the table as a card.
    Rocks,
    Routes,
    /// `contract`: what it needs and gives.
    Contract,
    /// `mission`: a contract with the blueprints it awards.
    Mission,
    /// `mission`: the broker's entry, with what it pays and the buy-in.
    Broker,
    Compared,
    /// `reputation`: a faction's ranks.
    Standing,
    /// `where_to_buy` with a place and no item: its shops and what they sell.
    Stock,
    /// `reward_pools`: the pools a blueprint is in, and the contracts that award from them.
    Pools,
    /// `travel` with a drive: the trip, with each drive it was timed for under `drives`.
    Trip,
    /// `law` with a crime: the crimes that match it.
    Crimes,
    /// `planet`: a body or belt, what it is like and what spawns there.
    Body,
    /// `uex_terminals`: the trade terminals at a place, with what was asked under `query` and
    /// `type`.
    Terminals,
    /// `site` with one match: the site in full, with `source`, `game` and `lootNote` beside it.
    /// One of several matches is [`Fact::Listed`], of the same shape.
    Site,
    /// `cargo` with a ship: its hold and grids. Of a trade route, the ship of the run.
    Hold,
    /// `cargo` without a ship: the ships that hold at least so much.
    Haulers,
}

/// Things of different classes are never the same, whatever they are called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Thing,
    Route,
    Scan,
    Mission,
    Comparison,
    /// A trade terminal, with all it trades.
    Terminal,
    /// A faction's reputation track.
    Standing,
    /// The shops at a place.
    Place,
    /// A quantum trip from one place to another.
    Trip,
    /// A crime, or those that match what was asked.
    Crime,
    /// A planet, moon, belt or Lagrange point.
    Body,
    /// The trade terminals at a place, as `uex_terminals` lists them.
    Terminals,
    /// A surface site of the Lab's map: a compound, an outpost, a cave.
    Site,
    /// The ships that hold at least so much cargo.
    Haulers,
}

/// What of a thing its card is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Focus {
    /// The thing itself: its numbers, and where it is had.
    #[default]
    Whole,
    /// What it is crafted from: the answer named a material of it.
    Recipe,
    /// Where it is looted: that was looked up, and the thing itself was not.
    Loot,
    /// The contracts that give its blueprint: those were looked up, and the thing itself was
    /// not.
    Blueprint,
    /// What a ship holds: its hold was looked up, and nothing else of it was.
    Cargo,
}

/// What a card is about, with everything known of it.
#[derive(Debug, Clone)]
pub struct Subject {
    class: Class,
    /// The server's identity for it; `""` when no lookup has given one.
    pub key: String,
    pub name: String,
    /// The server the lookups went to, `starorg-codex`.
    pub server: String,
    build: String,
    nearest_to: String,
    facts: BTreeMap<Fact, Value>,
    /// Of a comparison: the things compared, each with what is known of it. Of a recipe: its
    /// materials.
    parts: Vec<Subject>,
    focus: Focus,
}

/// One thing one lookup returned.
struct Finding {
    class: Class,
    key: String,
    name: String,
    nearest_to: String,
    fact: Fact,
    value: Value,
    /// It is what was asked for, not one of several loose matches.
    certain: bool,
    /// The lookup found something out about it, more than its name.
    lists: bool,
}

/// What one lookup returned, parsed.
struct Lookup {
    server: String,
    build: String,
    findings: Vec<Finding>,
}

fn total(list: &Value) -> u64 {
    list["total"].as_u64().unwrap_or(0)
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| n.is_finite())
}

/// The object `value[a][b]...`, `null` when there is none.
fn lookup(call: &ToolCall) -> Option<Lookup> {
    let mut parts = call.name.splitn(3, "__");
    let (_, server, tool) = (parts.next()?, parts.next()?, parts.next()?);
    let data: Value = serde_json::from_str(&call.result).ok()?;
    if !data.is_object() {
        return None;
    }
    let args = &call.args;
    let inexact = |found: &str| {
        let used = &data["inexact"]["used"];
        if key(used) == found && !found.is_empty() {
            text(&data["inexact"]["asked"])
        } else {
            String::new()
        }
    };
    let thing = |record: &Value, fact: Fact, value: Value, certain: bool, lists: bool| {
        let key = key(record);
        Finding {
            class: Class::Thing,
            name: text(&record["name"]),
            nearest_to: inexact(&key),
            key,
            fact,
            value,
            certain,
            lists,
        }
    };
    let named = |class: Class, key: String, name: String, fact: Fact, value: Value| Finding {
        class,
        key,
        name,
        nearest_to: String::new(),
        fact,
        value,
        certain: true,
        lists: true,
    };
    let results = dicts(&data["results"]);
    let mut findings = Vec::new();
    match tool {
        "item" => findings.push(thing(&data["item"], Fact::Item, data.clone(), true, true)),
        "search" => {
            let rows = rows(&data);
            let hit = pick(&rows, &args["query"], &data, &data["total"]);
            for (i, row) in rows.iter().enumerate() {
                let certain = hit == Some(i);
                findings.push(thing(row, Fact::Listed, (*row).clone(), certain, false));
            }
        }
        "where_mined" => {
            let hit = pick(&results, &args["ore"], &data, &data["matches"]);
            for (i, ore) in results.iter().enumerate() {
                let certain = hit == Some(i);
                findings.push(thing(ore, Fact::Mined, (*ore).clone(), certain, true));
            }
        }
        // Without an item it is about the place: what its shops sell.
        "where_to_buy" if !args["item"].is_string() => {
            let shops = rows(&data["terminals"]);
            let places = dicts(&data["places"]);
            let sites = |records: &[&Value]| {
                let sites = records.iter().map(|r| {
                    let location = text(&r["location"]);
                    location.split(", ").next().unwrap_or_default().to_owned()
                });
                unique(sites.filter(|site| !site.is_empty()))
            };
            let name = match (&shops[..], &sites(&shops)[..]) {
                ([shop], _) => terminal(&text(&shop["terminal"])),
                (_, [site]) => site.clone(),
                _ => clean(&text(&data["place"])),
            };
            if !shops.is_empty() || !places.is_empty() {
                let key = format!("shops {}", fold(&name));
                findings.push(named(Class::Place, key, name, Fact::Stock, data.clone()));
            }
        }
        "how_to_obtain" | "where_found" | "where_to_buy" => {
            let vehicle = &data["vehicle"];
            if vehicle.is_object() {
                let name = text(&vehicle["vehicle"]);
                let value = vehicle.clone();
                let found = named(Class::Thing, String::new(), name, Fact::Vehicle, value);
                findings.push(found);
            }
            let items: Vec<&Value> = results.iter().map(|r| &r["item"]).collect();
            let hit = pick(&items, &args["item"], &data, &data["matches"]);
            for (i, result) in results.iter().enumerate() {
                let (fact, lists) = match tool {
                    "how_to_obtain" => (Fact::Obtain, !dicts(&result["rows"]).is_empty()),
                    "where_found" => {
                        let grows = !dicts(&result["harvested"]).is_empty();
                        (Fact::Found, grows || total(&result["areas"]) > 0)
                    }
                    _ => (Fact::Shops, total(&result["shops"]) > 0),
                };
                let certain = hit == Some(i) && !vehicle.is_object();
                findings.push(thing(items[i], fact, (*result).clone(), certain, lists));
            }
        }
        "uex_commodity_prices" => {
            // Without one it is a terminal's list of everything.
            if args["commodity"].is_string() {
                let name = Some(text(&data["for"])).filter(|name| !name.is_empty());
                let name = name.unwrap_or_else(|| text(&args["commodity"]));
                let (class, value) = (Class::Thing, data["prices"].clone());
                findings.push(named(class, String::new(), name, Fact::Prices, value));
            } else if args["terminal"].is_string() && data["for"].is_string() {
                let name = terminal(&text(&data["for"]));
                let key = format!("terminal {}", fold(&name));
                findings.push(named(
                    Class::Terminal,
                    key,
                    name,
                    Fact::Prices,
                    data.clone(),
                ));
            }
        }
        "uex_marketplace" => {
            let name = text(&data["item"]);
            let (class, value) = (Class::Thing, data.clone());
            // "no item named exactly "Polaris"; this is the only match, Polaris Bit"
            let notes = data["notes"].as_array().into_iter().flatten().map(text);
            let near = notes.into_iter().any(|note| note.contains("named exactly"));
            findings.push(Finding {
                nearest_to: if near {
                    text(&args["item"])
                } else {
                    String::new()
                },
                ..named(class, String::new(), name, Fact::Market, value)
            });
        }
        "scan_signature" if data["matches"].is_array() => {
            let signature = number(&data["signature"])?;
            let (key, name) = (
                format!("scan {signature}"),
                format!("Signature {}", num(signature)),
            );
            findings.push(named(Class::Scan, key, name, Fact::Scan, data.clone()));
        }
        "scan_signature" => {
            let table = data["signatures"].clone();
            let name = text(&args["ore"]);
            let mut found = named(Class::Thing, String::new(), name, Fact::Signatures, table);
            // It has no name of its own for the ore, only for the rocks.
            (found.certain, found.lists) = (false, false);
            findings.push(found);
            // Asked for on its own, the table is a card: each rock and its clusters.
            if !dicts(&data["signatures"]).is_empty() {
                let asked = text(&args["ore"]);
                let (key, name) = match asked.as_str() {
                    "" => ("rocks".to_owned(), "Rock signatures".to_owned()),
                    ore => (format!("rocks {}", fold(ore)), ore.to_owned()),
                };
                let table = data["signatures"].clone();
                findings.push(named(Class::Scan, key, name, Fact::Rocks, table));
            }
        }
        "uex_trade_routes" => {
            // With what was to be spent: a run is no larger than that buys.
            let mut routes = data["routes"].clone();
            let names = rows(&routes);
            let name = names.first().map(|r| text(&r["commodity_name"]))?;
            let key = format!("route {}", fold(&text(&args["commodity"])));
            if routes.is_object() && args["investment"].is_number() {
                routes["investment"] = args["investment"].clone();
            }
            findings.push(named(Class::Route, key, name, Fact::Routes, routes));
            // Sized to a ship by the server: that ship's hold.
            let hold = &data["hold"];
            if number(&hold["cargoScu"]).is_some() {
                let ship = text(&hold["ship"]);
                findings.push(named(
                    Class::Thing,
                    String::new(),
                    ship,
                    Fact::Hold,
                    hold.clone(),
                ));
            }
        }
        // The ships that hold so much, or one ship's hold. A ship without one has no number.
        "cargo" if data["ships"].is_object() => {
            let least = number(&data["minScu"]).unwrap_or(1.0);
            let name = if least > 1.0 {
                format!("Ships with {} SCU or more", num(least))
            } else {
                "Ships by cargo".to_owned()
            };
            let key = format!("haulers {}", num(least));
            if !rows(&data["ships"]).is_empty() {
                findings.push(named(
                    Class::Haulers,
                    key,
                    name,
                    Fact::Haulers,
                    data.clone(),
                ));
            }
        }
        "cargo" if data["ship"].is_string() => {
            let found = named(
                Class::Thing,
                String::new(),
                text(&data["ship"]),
                Fact::Hold,
                data.clone(),
            );
            findings.push(Finding {
                nearest_to: text(&data["inexact"]["asked"]),
                ..found
            });
        }
        "contract" | "mission" => {
            let contracts = &data["contracts"];
            let asked = fold(&text(&args["query"]));
            let only = total(contracts) + total(&data["missions"]) == 1;
            let fact = if tool == "contract" {
                Fact::Contract
            } else {
                Fact::Mission
            };
            let all = rows(contracts);
            for row in &all {
                let title = text(&row["title"]);
                // Variants of one title (one in Nyx, one in Stanton): each, for the card to
                // tell which the answer is about.
                let variants: Vec<Value> = all
                    .iter()
                    .filter(|other| !title.is_empty() && text(&other["title"]) == title)
                    .map(|other| (*other).clone())
                    .collect();
                let mut value = (*row).clone();
                if variants.len() > 1 {
                    value["variants"] = Value::Array(variants);
                }
                let titles = row["missions"].as_array().into_iter().flatten().map(text);
                for title in titles.chain([title]).filter(|title| !title.is_empty()) {
                    let key = fold(&title);
                    let certain = only || key == asked;
                    findings.push(Finding {
                        certain,
                        lists: false,
                        ..named(Class::Mission, key, title, fact, value.clone())
                    });
                }
            }
            // The mission broker's entries: what it pays, and the buy-in.
            for row in rows(&data["missions"]) {
                let title = match text(&row["title"]) {
                    title if title.is_empty() => text(&row["name"]),
                    title => title,
                };
                let key = fold(&title);
                let certain = only || key == asked;
                findings.push(Finding {
                    certain,
                    lists: false,
                    ..named(Class::Mission, key, title, Fact::Broker, row.clone())
                });
            }
        }
        "reputation" => {
            // "mercenary guild" as asked: the track is shared by several guilds.
            let asked = text(&args["faction"]);
            let words = asked.split_whitespace().map(capital);
            let name = words.collect::<Vec<_>>().join(" ");
            let scopes = rows(&data["scopes"]);
            for scope in &scopes {
                let mut key = format!("standing {}", fold(&name));
                let found = if let [_] = scopes[..] {
                    named(
                        Class::Standing,
                        key,
                        name.clone(),
                        Fact::Standing,
                        (*scope).clone(),
                    )
                } else {
                    // Of several the answer tells which (`scope_of`), or none is meant.
                    key = format!("{key} {}", fold(&text(&scope["scope"])));
                    Finding {
                        certain: false,
                        lists: false,
                        ..named(
                            Class::Standing,
                            key,
                            name.clone(),
                            Fact::Standing,
                            (*scope).clone(),
                        )
                    }
                };
                findings.push(found);
            }
        }
        "reward_pools" => {
            // Each blueprint a contract awards is a thing; the pools are what is known of it.
            let asked = fold(&text(&args["query"]));
            let pools = rows(&data["pools"]);
            // Only those a contract gives with a chance: without one there is nothing to show.
            let given = pools.iter().filter(|pool| {
                let given = dicts(&pool["awardedBy"]);
                given
                    .iter()
                    .any(|contract| number(&contract["chance"]).is_some())
            });
            let blueprints = given.flat_map(|pool| dicts(&pool["blueprints"]));
            for name in unique(blueprints.map(|blueprint| text(&blueprint["name"]))) {
                let certain = fold(&name) == asked;
                let found = named(Class::Thing, String::new(), name, Fact::Pools, data.clone());
                findings.push(Finding { certain, ..found });
            }
        }
        // Without a drive it is only a distance, and between systems not even that.
        "travel" if data["quantum"]["seconds"].is_number() => {
            let (from, to) = (text(&data["from"]["name"]), text(&data["to"]["name"]));
            if !from.is_empty() && !to.is_empty() {
                let key = format!("trip {} to {}", fold(&from), fold(&to));
                let name = format!("{from} to {to}");
                findings.push(named(Class::Trip, key, name, Fact::Trip, data.clone()));
            }
        }
        // A good that is controlled somewhere is no crime: its `goods` have no card. Nor has a
        // crime the data gives no numbers for: it would be a name and nothing else.
        "law" if rows(&data["crimes"]).iter().any(|r| crime_numbers(r)) => {
            let crimes = rows(&data["crimes"]);
            let name = match &unique(crimes.iter().map(|row| text(&row["crime"])))[..] {
                [one] => one.clone(),
                _ => {
                    let asked = text(&args["crime"]);
                    asked
                        .split_whitespace()
                        .map(capital)
                        .collect::<Vec<_>>()
                        .join(" ")
                }
            };
            let key = format!("crime {}", fold(&name));
            let value = data["crimes"].clone();
            findings.push(named(Class::Crime, key, name, Fact::Crimes, value));
        }
        // A belt has no `body`, only the place its spawns are rolled for: "Keeger Belt
        // (Nyx_KeegerBelt)".
        "planet" if data["body"].is_object() || data["spawnLocation"].is_string() => {
            let name = match text(&data["body"]["name"]) {
                name if name.is_empty() => {
                    let place = text(&data["spawnLocation"]);
                    place.split(" (").next().unwrap_or_default().to_owned()
                }
                name => name,
            };
            let key = format!("body {}", fold(&name));
            let mut value = data.clone();
            if args["ground"].is_string() {
                value["ground"] = args["ground"].clone();
            }
            findings.push(named(Class::Body, key, name, Fact::Body, value));
        }
        "uex_terminals" if !rows(&data["terminals"]).is_empty() => {
            let list = rows(&data["terminals"]);
            let kind = text(&args["type"]);
            let name = match shared_place(&list) {
                Some(place) => place,
                None if args["query"].is_string() => {
                    let words = text(&args["query"]);
                    let words = words.split_whitespace().map(capital);
                    words.collect::<Vec<_>>().join(" ")
                }
                None => capital(&terminal_kind(&kind)),
            };
            let key = format!("terminals {}", fold(&format!("{name} {kind}")));
            let value = json!({
                "terminals": data["terminals"], "query": args["query"], "type": args["type"],
            });
            findings.push(named(Class::Terminals, key, name, Fact::Terminals, value));
        }
        // One site in full, or rows of several to pick from: the answer may name one of them.
        "site" => {
            let found = |record: &Value, fact: Fact, certain: bool| {
                let id = text(&record["id"]);
                let key = if id.is_empty() {
                    String::new()
                } else {
                    format!("site {id}")
                };
                let value = json!({
                    "site": record, "source": data["source"], "game": data["game"],
                    "lootNote": data["lootNote"],
                });
                let found = named(Class::Site, key, text(&record["name"]), fact, value);
                Finding {
                    certain,
                    lists: certain,
                    ..found
                }
            };
            if data["site"].is_object() {
                findings.push(found(&data["site"], Fact::Site, true));
            }
            for row in rows(&data["matches"]) {
                findings.push(found(row, Fact::Listed, false));
            }
        }
        "compare" => {
            let names: Vec<String> = dicts(&data["items"]).iter().map(|i| short(i)).collect();
            if names.len() > 1 {
                let (key, name) = (
                    format!("compare {}", fold(&names.join(" "))),
                    names.join(" vs "),
                );
                findings.push(named(
                    Class::Comparison,
                    key,
                    name,
                    Fact::Compared,
                    data.clone(),
                ));
            }
        }
        _ => {}
    }
    findings.retain(|f| !f.name.is_empty());
    // The Lab's map is of a build of its own.
    let build = match text(&data["build"]) {
        build if build.is_empty() => text(&data["source"]["sitesBuild"]),
        build => build,
    };
    Some(Lookup {
        server: server.to_owned(),
        build,
        findings,
    })
}

/// The fields of a crime's record that are numbers on its card.
const CRIME_NUMBERS: [&str; 2] = ["crimeStatPoints", "escalatedFineMultiplier"];

/// Whether a crime's record has a number for the card.
fn crime_numbers(record: &Value) -> bool {
    CRIME_NUMBERS
        .iter()
        .any(|field| number(&record[*field]).is_some())
}

/// The places a `uex_terminals` row names, from the narrowest to the widest.
const TERMINAL_PLACES: [&str; 6] = [
    "outpost_name",
    "space_station_name",
    "city_name",
    "moon_name",
    "planet_name",
    "star_system_name",
];

/// The narrowest place every terminal of a list is at, as the data names it.
fn shared_place(list: &[&Value]) -> Option<String> {
    TERMINAL_PLACES.iter().find_map(|field| {
        let first = text(&list.first()?[*field]);
        let all = list.iter().all(|row| text(&row[*field]) == first);
        (all && !first.is_empty()).then_some(first)
    })
}

/// The body a terminal is on or at: its moon, else its planet; `""` for neither (a station
/// at a jump point).
fn body_of(row: &Value) -> String {
    match text(&row["moon_name"]) {
        moon if moon.is_empty() => text(&row["planet_name"]),
        moon => moon,
    }
}

/// The outpost, station or city a terminal is in; its own name when it gives none.
fn post_of(row: &Value) -> String {
    let posts = ["outpost_name", "space_station_name", "city_name", "name"];
    let found = posts.iter().map(|field| text(&row[*field]));
    found
        .into_iter()
        .find(|post| !post.is_empty())
        .unwrap_or_default()
}

/// A terminal's `type` in plain words: `vehicle_rent` as `vehicle rental`.
fn terminal_kind(kind: &str) -> String {
    match kind {
        "commodity_raw" => "raw commodity".to_owned(),
        "vehicle_buy" => "vehicle sales".to_owned(),
        "vehicle_rent" => "vehicle rental".to_owned(),
        kind => kind.replace('_', " "),
    }
}

/// Whether a finding is the terminals at a body, of every type: what its card wants.
fn terminals_of(body: &str, found: &Finding) -> bool {
    let asked = fold(&text(&found.value["query"]));
    found.fact == Fact::Terminals
        && text(&found.value["type"]).is_empty()
        && !fold(body).is_empty()
        && (asked == fold(body) || fold(&found.name) == fold(body))
}

/// A ship's name without its maker, which nobody says: "Drake Cutlass Black". Items have none.
fn short(record: &Value) -> String {
    let name = text(&record["name"]);
    match name.split_once(' ') {
        Some((_, rest)) if record["kind"] == "ship" => rest.to_owned(),
        _ => name,
    }
}

/// Whether a ship's full name and its short one are of one ship. Makers have no space in
/// them: "C.O. Mustang Alpha".
fn one_ship(a: &str, b: &str) -> bool {
    let ends = |long: &str, short: &str| {
        long.strip_suffix(short)
            .and_then(|maker| maker.strip_suffix(' '))
            .is_some_and(|maker| !maker.is_empty() && !maker.contains(' '))
    };
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    !a.is_empty() && !b.is_empty() && (ends(&a, &b) || ends(&b, &a))
}

impl Finding {
    fn same(&self, other: &Self) -> bool {
        self.class == other.class && same((&self.key, &self.name), (&other.key, &other.name))
    }
}

/// Whether two (key, name) pairs are of one thing.
fn same(a: (&str, &str), b: (&str, &str)) -> bool {
    if !a.0.is_empty() && !b.0.is_empty() {
        return a.0.eq_ignore_ascii_case(b.0);
    }
    fold(a.1) == fold(b.1) || one_ship(a.1, b.1)
}

/// The words of a name an answer has, of those that tell it from its rivals. A word two of
/// them have tells none apart: "rifle" of two rifles and a pistol. A name with no word of its
/// own ("P8-AR Rifle" beside "P8-AR Rifle Magazine") is named where it is said whole and a
/// longer rival is not.
fn heard(name: &str, rivals: &[&str], answer: &[&str]) -> (usize, usize) {
    let folded = fold(name);
    let rivals: Vec<String> = rivals.iter().map(|rival| fold(rival)).collect();
    let shared = |word: &str| {
        let having = rivals
            .iter()
            .filter(|rival| rival.split(' ').any(|w| w == word));
        having.count() > 1
    };
    let own: Vec<&str> = folded.split(' ').filter(|word| !shared(word)).collect();
    if own.is_empty() && !folded.is_empty() {
        let mut all = rivals;
        all.retain(|rival| *rival != folded);
        all.insert(0, folded.clone());
        let named = said_whole(&answer.join(" "), &all)[0];
        return (if named { 100 } else { 0 }, folded.len());
    }
    let hits = own.iter().filter(|word| answer.contains(word)).count();
    (hits * 100 / own.len().max(1), folded.len())
}

/// Which of the folded `names` a folded text says, each where it is not part of a longer one
/// said at that place: "Contractor" in "Sr. Contractor" is not said.
fn said_whole(text: &str, names: &[String]) -> Vec<bool> {
    let text = format!(" {text} ");
    let spans: Vec<Vec<(usize, usize)>> = names
        .iter()
        .map(|name| {
            if name.is_empty() {
                return Vec::new();
            }
            let phrase = format!(" {name} ");
            let at = places(&text, &phrase);
            at.into_iter().map(|at| (at, at + phrase.len())).collect()
        })
        .collect();
    let within = |(from, to): (usize, usize), of: usize| {
        spans[of]
            .iter()
            .any(|&(a, b)| a <= from && to <= b && b - a > to - from)
    };
    (0..names.len())
        .map(|at| {
            spans[at]
                .iter()
                .any(|&span| !(0..names.len()).any(|other| other != at && within(span, other)))
        })
        .collect()
}

/// The finding the turn was about. `done`: the answer is complete, so if it does not name one
/// of several it never will.
fn choose<'a>(found: &[&'a Finding], answer: &str, done: bool) -> Option<&'a Finding> {
    let answer = fold(answer);
    let answer: Vec<&str> = answer.split(' ').collect();
    // Newest first, each thing once.
    let distinct = |certain: bool| {
        let mut distinct: Vec<&Finding> = Vec::new();
        for &finding in found.iter().rev().filter(|f| f.certain == certain) {
            if !distinct.iter().any(|known| known.same(finding)) {
                distinct.push(finding);
            }
        }
        distinct
    };
    let certain = distinct(true);
    if let [only] = certain[..] {
        return Some(only);
    }
    if let Some(&newest) = certain.first() {
        let names: Vec<&str> = certain.iter().map(|f| f.name.as_str()).collect();
        let score = |f: &Finding| heard(&f.name, &names, &answer).0;
        let best = certain.iter().map(|f| score(f)).max().unwrap_or(0);
        let mut best = certain.iter().filter(|f| best > 0 && score(f) == best);
        return match (best.next(), best.next()) {
            (Some(one), None) => Some(one),
            _ => done.then_some(newest),
        };
    }
    // Loose matches only: the one the answer names in full, else the only one there was
    // anything to say about.
    let loose = distinct(false);
    let mut named: Vec<(usize, &Finding)> = loose
        .iter()
        .filter_map(|f| match heard(&f.name, &[], &answer) {
            (100, length) if !matches!(f.fact, Fact::Signatures | Fact::Standing) => {
                Some((length, *f))
            }
            _ => None,
        })
        .collect();
    named.sort_by_key(|(length, _)| std::cmp::Reverse(*length));
    if let Some((_, finding)) = named.first() {
        return Some(finding);
    }
    let mut lists = loose.iter().filter(|f| f.lists);
    match (lists.next(), lists.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

/// Whether a loose match is the only one of its class the answer names in full: of several
/// sites, one named beside another is no telling which. A name inside the chosen one's ("Rock
/// cave" in "Rock cave entrance") is not another.
fn named_alone(chosen: &Finding, found: &[&Finding], answer: &str) -> bool {
    if chosen.certain || chosen.class != Class::Site {
        return true;
    }
    let answer = fold(answer);
    let words: Vec<&str> = answer.split(' ').collect();
    let within = format!(" {} ", fold(&chosen.name));
    !found.iter().any(|f| {
        f.class == chosen.class
            && !f.certain
            && !f.same(chosen)
            && heard(&f.name, &[], &words).0 == 100
            && !within.contains(&format!(" {} ", fold(&f.name)))
    })
}

/// The things of one sort that were each looked up and that the answer names, as a comparison:
/// asked about two rifles, the answer is about both. `None` when it names fewer than two.
fn versus(found: &[&Finding], answer: &str) -> Option<Finding> {
    let mut things: Vec<&Finding> = Vec::new();
    let looked_up = |f: &&&Finding| {
        f.certain && f.class == Class::Thing && f.fact == Fact::Item && f.nearest_to.is_empty()
    };
    for &finding in found.iter().filter(looked_up) {
        if !things.iter().any(|known| known.same(finding)) {
            things.push(finding);
        }
    }
    let answer = fold(answer);
    let answer: Vec<&str> = answer.split(' ').collect();
    let names: Vec<&str> = things.iter().map(|f| f.name.as_str()).collect();
    things.retain(|f| heard(&f.name, &names, &answer).0 > 0);
    let sort = |f: &Finding| {
        (
            text(&f.value["item"]["kind"]),
            text(&f.value["item"]["type"]),
        )
    };
    let first = things.first()?;
    if things.len() < 2 || things.iter().any(|f| sort(f) != sort(first)) {
        return None;
    }
    let items: Vec<Value> = things.iter().map(|f| f.value["item"].clone()).collect();
    let names: Vec<String> = items.iter().map(short).collect();
    Some(Finding {
        class: Class::Comparison,
        key: format!("compare {}", fold(&names.join(" "))),
        name: names.join(" vs "),
        nearest_to: String::new(),
        fact: Fact::Compared,
        value: json!({ "items": items }),
        certain: true,
        lists: true,
    })
}

/// The materials a blueprint takes, each once, as they are called.
fn materials(item: &Value) -> Vec<String> {
    let slots = dicts(&item["crafted"]["materials"]);
    let all = slots
        .into_iter()
        .flat_map(|slot| slot["materials"].as_array().into_iter().flatten());
    unique(all.map(|material| tidy(&text(material))))
}

/// Whether the answer lists what a blueprint is made of: two of its materials, or the one it
/// has. One word of several is no list: "iron sights".
fn lists_materials(item: &Value, answer: &str) -> bool {
    let answer = format!(" {} ", fold(answer));
    let materials = materials(item);
    let named = materials
        .iter()
        .filter(|material| answer.contains(&format!(" {} ", fold(material))))
        .count();
    named > 1 || (named == 1 && materials.len() == 1)
}

/// The thing whose materials the answer lists: the answer is about making it, though an ore
/// was looked up as well and it is the ore that is named.
fn recipe_of<'a>(found: &[&'a Finding], answer: &str) -> Option<&'a Finding> {
    let crafted =
        |f: &&&Finding| f.certain && f.fact == Fact::Item && lists_materials(&f.value, answer);
    found.iter().rev().find(crafted).copied()
}

/// Of a faction with several reputation tracks, the one the answer names a rank of, those
/// sharing that rank told apart by the faction it names; else the one it names a faction of.
/// A rank inside another named at that place is not named ("Contractor" in "Security
/// Contractor"). `None` unless exactly one is left.
fn scope_of<'a>(found: &[&'a Finding], answer: &str) -> Option<&'a Finding> {
    let folded = fold(answer);
    let words: Vec<&str> = folded.split(' ').collect();
    let tracks: Vec<&Finding> = found
        .iter()
        .filter(|f| f.fact == Fact::Standing && !f.certain)
        .copied()
        .collect();
    let ranks = |f: &Finding| -> Vec<String> {
        let ranks = dicts(&f.value["ranks"]);
        ranks
            .iter()
            .map(|rank| fold(&text(&rank["rank"])))
            .collect()
    };
    let all: Vec<String> = unique(tracks.iter().flat_map(|f| ranks(f)));
    let said = said_whole(&folded, &all);
    let rank = |f: &Finding| {
        let own = ranks(f);
        all.iter()
            .zip(&said)
            .any(|(name, said)| *said && own.contains(name))
    };
    let faction = |f: &Finding| {
        let factions = f.value["factions"].as_array().into_iter().flatten();
        factions
            .map(text)
            .any(|name| !fold(&name).is_empty() && heard(&name, &[], &words).0 == 100)
    };
    let mut fit: Vec<&Finding> = tracks.iter().copied().filter(|f| rank(f)).collect();
    if fit.len() > 1 {
        fit.retain(|f| faction(f));
    } else if fit.is_empty() {
        fit = tracks.iter().copied().filter(|f| faction(f)).collect();
    }
    match fit[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// A stat of `item`'s `crafted` at the best quality everywhere, and whether it is estimated.
/// `damageTaken:physical` is the one of that damage type.
fn crafted_best(crafted: &Value, stat: &str) -> Option<(f64, bool)> {
    let found = crafted_stat(crafted, stat)?;
    Some((number(&found["q1000"])?, found["estimated"] == true))
}

/// The row of `item`'s `crafted` for a stat, as `crafted_best` names it.
fn crafted_stat<'a>(crafted: &'a Value, stat: &str) -> Option<&'a Value> {
    let (stat, of) = stat.split_once(':').unwrap_or((stat, ""));
    let stats = dicts(&crafted["stats"]);
    stats.into_iter().find(|s| {
        let kinds = s["of"].as_array();
        s["stat"] == stat
            && s["mode"].is_null()
            && (of.is_empty() || kinds.is_some_and(|k| k.iter().any(|k| k == of)))
    })
}

/// A trip as `travel` last gave it, with under `drives` each drive it was timed for, the
/// newest last: one drive, then another, is the same trip compared.
fn timed(before: &Value, trip: &Value) -> Value {
    let one = |q: &Value| (text(&q["drive"]), text(&q["ship"]));
    let quantum = &trip["quantum"];
    let mut drives: Vec<Value> = dicts(&before["drives"])
        .into_iter()
        .filter(|q| one(q) != one(quantum))
        .cloned()
        .collect();
    drives.push(quantum.clone());
    let mut trip = trip.clone();
    trip["drives"] = Value::Array(drives);
    trip
}

/// A terminal's prices with the page `uex_commodity_prices` last gave added to those known:
/// a row of a commodity known is the newer one. `pages` counts those that added any. Prices
/// that are no list stay as they came.
fn paged(before: &Value, page: &Value) -> Value {
    if before["for"] != page["for"] || before.is_null() || !page["prices"].is_object() {
        return page.clone();
    }
    let name = |row: &Value| text(&row["commodity_name"]);
    let fresh = rows(&page["prices"]);
    let mut list: Vec<Value> = rows(&before["prices"])
        .into_iter()
        .map(|row| {
            let newer = fresh.iter().find(|new| name(new) == name(row));
            (*newer.unwrap_or(&row)).clone()
        })
        .collect();
    let added: Vec<Value> = fresh
        .iter()
        .filter(|new| !list.iter().any(|row| name(row) == name(new)))
        .map(|new| (*new).clone())
        .collect();
    let pages = before["pages"].as_u64().unwrap_or(1) + u64::from(!added.is_empty());
    list.extend(added);
    let mut merged = page.clone();
    merged["prices"]["rows"] = Value::Array(list);
    merged["pages"] = json!(pages);
    merged
}

/// `record[a][b]` for `a.b`; `null` when there is none.
fn at<'a>(record: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(record, |value, name| &value[name])
}

impl Subject {
    /// What a turn's lookups were about, with all they said of it. `before` is the subject of
    /// the card that is up: about the same thing, what was known stays.
    pub fn find(
        calls: &[ToolCall],
        answer: &str,
        done: bool,
        before: Option<&Subject>,
    ) -> Option<Self> {
        let lookups: Vec<Lookup> = calls.iter().filter_map(lookup).collect();
        let all: Vec<&Finding> = lookups.iter().flat_map(|l| &l.findings).collect();
        // A body's terminals, looked up with it, are a line on its card and no card beside it.
        let bodies: Vec<&str> = all
            .iter()
            .filter(|f| f.class == Class::Body)
            .map(|f| f.name.as_str())
            .collect();
        let all: Vec<&Finding> = all
            .into_iter()
            .filter(|f| !bodies.iter().any(|body| terminals_of(body, f)))
            .collect();
        // A hold looked up with a route is the ship of the run, and the trip its way: no card
        // beside it.
        let routed = all.iter().any(|f| f.class == Class::Route);
        let held = all.iter().any(|f| f.fact == Fact::Hold);
        let all: Vec<&Finding> = all
            .into_iter()
            .filter(|f| !routed || !(f.fact == Fact::Hold || (held && f.fact == Fact::Trip)))
            .collect();
        // The table of rock signatures is a card only when nothing else was looked up: with
        // an ore it is a line of the ore's card.
        let alone = all
            .iter()
            .all(|f| matches!(f.fact, Fact::Rocks | Fact::Signatures));
        let all: Vec<&Finding> = all
            .into_iter()
            .filter(|f| alone || f.fact != Fact::Rocks)
            .collect();
        // Nor are the prices of what is run, looked up with it: they are the run's range.
        let run: Vec<String> = all
            .iter()
            .filter(|f| held && f.class == Class::Route)
            .map(|f| fold(&f.name))
            .collect();
        let all: Vec<&Finding> = all
            .into_iter()
            .filter(|f| !(f.fact == Fact::Prices && run.contains(&fold(&f.name))))
            .collect();
        // A hold alone, with a route's card up: that route, for this ship.
        let rerun = before
            .filter(|b| b.class == Class::Route && !all.is_empty())
            .filter(|_| all.iter().all(|f| f.fact == Fact::Hold))
            .map(|b| Finding {
                class: Class::Route,
                key: b.key.clone(),
                name: b.name.clone(),
                nearest_to: String::new(),
                fact: Fact::Routes,
                value: b.fact(Fact::Routes).clone(),
                certain: true,
                lists: true,
            });
        // A `compare` lookup is the comparison; the things looked up one by one fill it in.
        let compared = all.iter().rev().find(|f| f.fact == Fact::Compared);
        let (made, real) = match (versus(&all, answer), compared) {
            (Some(_), Some(real)) => (None, Some(*real)),
            (made, _) => (made, None),
        };
        let chosen = match (&made, real, recipe_of(&all, answer)) {
            _ if rerun.is_some() => rerun.as_ref()?,
            (_, Some(real), _) => real,
            (Some(made), _, _) => made,
            (None, None, Some(crafted)) => crafted,
            (None, None, None) => choose(&all, answer, done)
                .filter(|f| named_alone(f, &all, answer))
                .or_else(|| scope_of(&all, answer).filter(|_| done))?,
        };
        let fresh = Self {
            class: chosen.class,
            key: chosen.key.clone(),
            name: chosen.name.clone(),
            server: String::new(),
            build: String::new(),
            nearest_to: chosen.nearest_to.clone(),
            facts: BTreeMap::new(),
            parts: Vec::new(),
            focus: Focus::Whole,
        };
        let known = before.filter(|before| {
            let newer = |l: &Lookup| !l.build.is_empty() && l.build != before.build;
            before.is(chosen) && !(lookups.iter().any(newer) && !before.build.is_empty())
        });
        let mut subject = known.cloned().unwrap_or(fresh);
        subject.nearest_to.clone_from(&chosen.nearest_to);
        // The ship whose hold was last asked about is the one the next route is run with.
        let hold = before.map(|before| before.fact(Fact::Hold));
        if let Some(hold) = hold.filter(|hold| subject.class == Class::Route && !hold.is_null()) {
            subject
                .facts
                .entry(Fact::Hold)
                .or_insert_with(|| hold.clone());
        }
        if let Some(made) = &made {
            subject.compare(&dicts(&made.value["items"]));
        }
        for lookup in &lookups {
            subject.take(lookup);
        }
        subject.focus(&all, answer);
        for lookup in &lookups {
            subject.take(lookup);
        }
        Some(subject)
    }

    fn is(&self, found: &Finding) -> bool {
        self.class == found.class && same((&self.key, &self.name), (&found.key, &found.name))
    }

    /// Whether this is the thing `other` is.
    pub fn is_same(&self, other: &Self) -> bool {
        self.class == other.class && same((&self.key, &self.name), (&other.key, &other.name))
    }

    /// What of the thing this turn was about, from what it looked up and what the answer names.
    fn focus(&mut self, found: &[&Finding], answer: &str) {
        if self.class != Class::Thing {
            return;
        }
        let materials = materials(self.fact(Fact::Item));
        let has = |fact: Fact| {
            found
                .iter()
                .any(|f| f.fact == fact && self.is(f) && f.lists)
        };
        let asked = |fact: Fact| found.iter().any(|f| f.fact == fact && self.is(f));
        // Its pools and nothing else: looked up some other way too, it is that card.
        let only_pools = found
            .iter()
            .filter(|f| self.is(f))
            .all(|f| f.fact == Fact::Pools);
        // What grows is had where it grows, and what is bought and looted has a price too.
        let grows = !dicts(&self.fact(Fact::Found)["harvested"]).is_empty()
            || self.key.starts_with("Harvestable_");
        let looted = has(Fact::Found)
            && !has(Fact::Item)
            && self.fact(Fact::Mined).is_null()
            && !grows
            && !asked(Fact::Shops)
            && !asked(Fact::Vehicle);
        let only_hold = found
            .iter()
            .filter(|f| self.is(f))
            .all(|f| f.fact == Fact::Hold);
        self.focus = if lists_materials(self.fact(Fact::Item), answer) {
            Focus::Recipe
        } else if has(Fact::Pools) && only_pools {
            Focus::Blueprint
        } else if looted {
            Focus::Loot
        } else if has(Fact::Hold) && only_hold {
            Focus::Cargo
        } else {
            Focus::Whole
        };
        if self.focus == Focus::Recipe {
            for name in materials {
                if !self
                    .parts
                    .iter()
                    .any(|part| fold(&part.name) == fold(&name))
                {
                    self.parts.push(Self {
                        class: Class::Thing,
                        key: String::new(),
                        name,
                        server: String::new(),
                        build: String::new(),
                        nearest_to: String::new(),
                        facts: BTreeMap::new(),
                        parts: Vec::new(),
                        focus: Focus::Whole,
                    });
                }
            }
        } else {
            self.parts.clear();
        }
    }

    /// These are compared: each is a part, to be told more of.
    fn compare(&mut self, items: &[&Value]) {
        for item in items.iter().take(COLUMNS_MAX) {
            let (key, name) = (key(item), text(&item["name"]));
            let known = |part: &Subject| same((&part.key, &part.name), (&key, &name));
            if !self.parts.iter().any(known) {
                self.parts.push(Self {
                    class: Class::Thing,
                    key,
                    name,
                    server: String::new(),
                    build: String::new(),
                    nearest_to: String::new(),
                    facts: BTreeMap::from([(Fact::Listed, (*item).clone())]),
                    parts: Vec::new(),
                    focus: Focus::Whole,
                });
            }
        }
    }

    /// The part that `item` of a comparison is.
    fn part(&self, item: &Value) -> Option<&Self> {
        let (key, name) = (key(item), text(&item["name"]));
        let is = |part: &&Self| same((&part.key, &part.name), (&key, &name));
        self.parts.iter().find(is)
    }

    /// Keep what a lookup says of this subject. Whether it said anything.
    fn take(&mut self, lookup: &Lookup) -> bool {
        let mut taken: Vec<Fact> = Vec::new();
        for finding in &lookup.findings {
            // Of several with one name (a contract's variants) the first.
            let about = self.is(finding)
                || (self.class == Class::Body && terminals_of(&self.name, finding))
                || (self.class == Class::Route && matches!(finding.fact, Fact::Hold | Fact::Trip))
                || (self.class == Class::Route
                    && finding.fact == Fact::Prices
                    && finding.class == Class::Thing
                    && fold(&finding.name) == fold(&self.name));
            if !about || taken.contains(&finding.fact) {
                continue;
            }
            taken.push(finding.fact);
            let value = match finding.fact {
                Fact::Trip => timed(self.fact(Fact::Trip), &finding.value),
                Fact::Prices if self.class == Class::Terminal => {
                    paged(self.fact(Fact::Prices), &finding.value)
                }
                _ => finding.value.clone(),
            };
            self.facts.insert(finding.fact, value);
            // An ore's mining record and its cargo box have a key each; the first one stays.
            if self.key.is_empty() && self.is(finding) {
                self.key.clone_from(&finding.key);
            }
            // "Drake Cutlass Black" says more than "Cutlass Black".
            if finding.fact == Fact::Item {
                self.name.clone_from(&finding.name);
            }
        }
        if self.class == Class::Comparison {
            let items = self.fact(Fact::Compared)["items"].clone();
            self.compare(&dicts(&items));
        }
        for part in &mut self.parts {
            if part.take(lookup) {
                taken.push(Fact::Item);
            }
        }
        if !taken.is_empty() {
            self.server.clone_from(&lookup.server);
            if !lookup.build.is_empty() {
                self.build.clone_from(&lookup.build);
            }
        }
        !taken.is_empty()
    }

    /// Add what another lookup says of this subject, if it says anything. A nearest match is
    /// somebody else.
    pub fn learn(&mut self, call: &ToolCall) {
        if let Some(mut lookup) = lookup(call) {
            lookup.findings.retain(|f| f.nearest_to.is_empty());
            self.take(&lookup);
        }
    }

    /// Whether a question that looked nothing up is still about this: it, or its answer, names
    /// it, or it points back ("how much is it").
    pub fn still_meant(&self, question: &str, answer: &str) -> bool {
        let names = |said: &str| {
            let said = fold(said);
            let words: Vec<&str> = said.split(' ').collect();
            heard(&self.name, &[], &words).0 >= 60
        };
        let question_words = fold(question);
        let words: Vec<&str> = question_words.split(' ').collect();
        let back = [
            "it", "its", "that", "this", "one", "them", "they", "those", "these",
        ];
        // "What time is it", "is it raining".
        let idle = ["time", "day", "date", "weather", "raining", "joke"];
        names(question)
            || names(answer)
            || (words.iter().any(|w| back.contains(w)) && !words.iter().any(|w| idle.contains(w)))
    }

    /// The lookups that would complete the card, most wanted first.
    pub fn wants(&self) -> Vec<(&'static str, Value)> {
        let name = &self.name;
        let mut wants = Vec::new();
        let mut want = |facts: &[Fact], tool: &'static str, args: Value| {
            if !facts.iter().any(|fact| self.facts.contains_key(fact)) {
                wants.push((tool, args));
            }
        };
        match (self.class, self.kind()) {
            (Class::Comparison, _) => {
                // The first page of numbers is seldom the one that has those that matter.
                let compared = self.fact(Fact::Compared);
                if !compared["rows"]["nextCursor"].is_null() {
                    let keys: Vec<String> =
                        dicts(&compared["items"]).iter().map(|i| key(i)).collect();
                    wants.push(("compare", json!({"keys": keys, "limit": 100})));
                }
                // What crafting makes of each, then what each costs.
                for tool in ["item", "where_to_buy"] {
                    let of_part = |part: &Self| part.wants().into_iter().find(|w| w.0 == tool);
                    wants.extend(self.parts.iter().filter_map(of_part));
                }
            }
            // `contract` finds a contract by its title, not by the missions it is offered as.
            // What a run's two terminals have paid and asked before, and when that was said.
            (Class::Route, CardKind::TradeRun) => {
                let args = json!({"commodity": name, "limit": TERMINAL_PAGE});
                want(&[Fact::Prices], "uex_commodity_prices", args);
            }
            (Class::Mission, _) => {
                let known = [Fact::Contract, Fact::Mission];
                want(&known, "contract", json!({"query": name}));
            }
            (Class::Terminal, _) => {
                // The first page is what it pays most for; what it sells comes after. The next
                // ones, until something it sells is known or a card's worth is.
                let prices = self.fact(Fact::Prices);
                let list = rows(&prices["prices"]);
                let cursor = &prices["prices"]["nextCursor"];
                let sells = list
                    .iter()
                    .any(|row| number(&row["price_buy"]).is_some_and(|p| p > 0.0));
                let pages = prices["pages"].as_u64().unwrap_or(1);
                let few = list.len() < TERMINAL_PAGE;
                if !cursor.is_null() && pages <= TERMINAL_MORE && (few || !sells) {
                    let args = json!({
                        "terminal": prices["for"], "limit": TERMINAL_PAGE, "cursor": cursor,
                    });
                    wants.push(("uex_commodity_prices", args));
                }
            }
            (Class::Thing, _) if self.focus == Focus::Recipe => {
                for part in &self.parts {
                    if part.fact(Fact::Mined).is_null() {
                        wants.push(("where_mined", json!({"ore": part.name, "limit": 5})));
                    }
                }
            }
            // A page of the pools: the rest, as many as one lookup gives.
            (Class::Thing, _) if self.focus == Focus::Blueprint => {
                let pools = &self.fact(Fact::Pools)["pools"];
                if !whole(pools) && rows(pools).len() < POOLS_PAGE {
                    wants.push(("reward_pools", json!({"query": name, "limit": POOLS_PAGE})));
                }
            }
            // The places to trade at, of a planet or moon: a belt has none of its own.
            (Class::Body, _) if self.fact(Fact::Body)["body"].is_object() => {
                let args = json!({"query": name, "limit": TERMINALS_PAGE});
                want(&[Fact::Terminals], "uex_terminals", args);
            }
            // One of several matches: the site in full, by its map id.
            (Class::Site, _) => {
                let id = text(&self.fact(Fact::Listed)["site"]["id"]);
                let query = if id.is_empty() { name } else { &id };
                want(&[Fact::Site], "site", json!({"query": query}));
            }
            (Class::Thing, _) if matches!(self.focus, Focus::Loot | Focus::Cargo) => {}
            (Class::Thing, CardKind::Ore | CardKind::Commodity) => {
                want(&[Fact::Mined], "where_mined", json!({"ore": name}));
                want(
                    &[Fact::Prices],
                    "uex_commodity_prices",
                    json!({"commodity": name}),
                );
                want(&[Fact::Signatures], "scan_signature", json!({"ore": name}));
            }
            (Class::Thing, CardKind::Plant) => {
                want(&[Fact::Found], "where_found", json!({"item": name}));
            }
            (Class::Thing, kind) => {
                let id = if self.key.is_empty() { name } else { &self.key };
                want(&[Fact::Item], "item", json!({"key": id}));
                let sold_as = if kind == CardKind::Ship {
                    &self.short_name()
                } else {
                    name
                };
                let shops = [Fact::Shops, Fact::Vehicle];
                want(&shops, "where_to_buy", json!({"item": sold_as}));
                let lootable = matches!(kind, CardKind::Weapon | CardKind::Armor | CardKind::Item);
                if lootable {
                    let loot = [Fact::Found, Fact::Obtain];
                    want(&loot, "where_found", json!({"item": name, "limit": 5}));
                }
            }
            _ => {}
        }
        wants
    }

    fn short_name(&self) -> String {
        match self.name.split_once(' ') {
            // The seller's list has the name without the maker, and `item` the one with it.
            Some((_, rest)) if self.identity()["kind"] == "ship" || self.holds() => rest.to_owned(),
            _ => self.name.clone(),
        }
    }

    fn fact(&self, fact: Fact) -> &Value {
        self.facts.get(&fact).unwrap_or(&Value::Null)
    }

    /// Whether its hold is known: only a ship has one.
    fn holds(&self) -> bool {
        self.class == Class::Thing && self.facts.contains_key(&Fact::Hold)
    }

    /// The SCU the ship of a run holds, when it holds any.
    fn capacity(&self) -> Option<f64> {
        number(&self.fact(Fact::Hold)["cargoScu"]).filter(|scu| *scu > 0.0)
    }

    /// Its entry of identity: what `item` or `search` says.
    fn identity(&self) -> &Value {
        match &self.fact(Fact::Item)["item"] {
            Value::Null => self.fact(Fact::Listed),
            item => item,
        }
    }

    fn kind(&self) -> CardKind {
        match self.class {
            Class::Route if self.capacity().is_some() => return CardKind::TradeRun,
            Class::Route => return CardKind::TradeRoute,
            Class::Haulers => return CardKind::CargoShips,
            Class::Scan => return CardKind::Scan,
            // A contract that takes things in return is a trade.
            Class::Mission if !dicts(&self.fact(Fact::Contract)["needs"]["handIns"]).is_empty() => {
                return CardKind::Trade;
            }
            Class::Mission => return CardKind::Mission,
            Class::Comparison => return CardKind::Comparison,
            Class::Terminal => return CardKind::Terminal,
            Class::Standing => return CardKind::Reputation,
            Class::Place => return CardKind::Shop,
            Class::Trip => return CardKind::Travel,
            Class::Crime => return CardKind::Crime,
            Class::Body | Class::Terminals => return CardKind::Place,
            Class::Site => return CardKind::Site,
            Class::Thing => {}
        }
        match self.focus {
            Focus::Recipe => return CardKind::Recipe,
            Focus::Loot => return CardKind::Loot,
            Focus::Blueprint => return CardKind::Blueprint,
            Focus::Cargo => return CardKind::Cargo,
            Focus::Whole => {}
        }
        let has = |fact| self.facts.contains_key(&fact);
        let (item, stats) = (self.identity(), &self.fact(Fact::Item)["stats"]);
        let kind = item["type"].as_str().unwrap_or_default();
        let harvested = !dicts(&self.fact(Fact::Found)["harvested"]).is_empty();
        if has(Fact::Mined) {
            CardKind::Ore
        } else if has(Fact::Vehicle) || has(Fact::Hold) || item["kind"] == "ship" {
            CardKind::Ship
        } else if kind == "WeaponPersonal" {
            CardKind::Weapon
        } else if ["WeaponGun", "WeaponMining", "Missile"].contains(&kind) {
            CardKind::ShipWeapon
        } else if kind.starts_with("Char_Armor") {
            CardKind::Armor
        } else if stats["dataset"] == "game-ship-components" {
            CardKind::Component
        } else if harvested || self.key.starts_with("Harvestable_") {
            CardKind::Plant
        } else if has(Fact::Prices) || kind == "Cargo" {
            CardKind::Commodity
        } else {
            CardKind::Item
        }
    }

    /// The card, from what is known so far. `answer` tells which of several shops, or trade
    /// routes, was the one spoken of.
    pub fn card(&self, answer: &str, partial: bool) -> Card {
        let kind = self.kind();
        let mut card = Card {
            version: CARD_VERSION,
            kind,
            name: clean(&self.name),
            nearest_to: clean(&self.nearest_to),
            build: build(&self.build),
            partial,
            ..Card::default()
        };
        card.id = match &fold(&self.name)[..] {
            _ if matches!(kind, CardKind::Ship | CardKind::Cargo) => fold(&self.short_name()),
            name if self.class == Class::Thing => name.to_owned(),
            _ => self.key.clone(),
        };
        let mut draft = Draft {
            card,
            crafted: self.fact(Fact::Item)["crafted"].clone(),
            answer: fold(answer),
            said: answer.to_owned(),
            days: Vec::new(),
            stale: false,
        };
        match kind {
            CardKind::Weapon | CardKind::ShipWeapon => draft.weapon(self),
            CardKind::Armor => draft.armor(self),
            CardKind::Ship => draft.ship(self),
            CardKind::Component => draft.component(self),
            CardKind::Ore => draft.ore(self),
            CardKind::Plant => draft.plant(self),
            CardKind::Mission => draft.mission(self),
            CardKind::Trade => draft.trade(self),
            CardKind::TradeRoute | CardKind::TradeRun => draft.route(self),
            CardKind::Cargo => draft.hold(self),
            CardKind::CargoShips => draft.haulers(self),
            CardKind::Scan => draft.scan(self),
            CardKind::Comparison => draft.comparison(self),
            CardKind::Recipe => draft.recipe(self),
            CardKind::Loot => draft.loot_table(self),
            CardKind::Blueprint => draft.blueprint(self),
            CardKind::Terminal => draft.terminal(self),
            CardKind::Reputation => draft.standing(self),
            CardKind::Shop => draft.stock(self),
            CardKind::Travel => draft.trip(self),
            CardKind::Crime => draft.crime(self),
            CardKind::Place if self.class == Class::Body => draft.body(self),
            CardKind::Place => draft.terminals(self),
            CardKind::Site => draft.site(self),
            CardKind::Commodity | CardKind::Item => draft.item(self),
        }
        draft.finish()
    }
}

// -- texts -----------------------------------------------------------------------------

/// The numbers in what was said, each with where it begins and where the words after it do:
/// "about 1,650", "1 650", "1.6k" and "1650.5" are one each, "-400" is below zero. Digits of a name ("P8",
/// "5.0.205") and of a word ("2nd") are none.
fn numbers(said: &str) -> Vec<(f64, usize, usize)> {
    let chars: Vec<(usize, char)> = said.char_indices().collect();
    let letter = |at: usize| chars.get(at).map(|(_, c)| *c);
    let digit = |at: usize| letter(at).is_some_and(|c| c.is_ascii_digit());
    let word = |at: usize| letter(at).is_some_and(char::is_alphanumeric);
    let mut found = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let start = at;
        let before = start.checked_sub(1);
        let glued = before.is_some_and(|b| {
            word(b) || (matches!(letter(b), Some('.' | ':')) && b > 0 && digit(b - 1))
        });
        if !digit(at) {
            at += 1;
            continue;
        }
        let mut plain = String::new();
        loop {
            while digit(at) {
                plain.extend(letter(at));
                at += 1;
            }
            // "1,650" and "1 650", not "1,2,3".
            let groups = matches!(letter(at), Some(',' | ' ' | '\u{a0}' | '\u{202f}'));
            if groups && (1..=3).all(|n| digit(at + n)) && !digit(at + 4) {
                at += 1;
            } else {
                break;
            }
        }
        if letter(at) == Some('.') && digit(at + 1) {
            plain.push('.');
            at += 1;
            while digit(at) {
                plain.extend(letter(at));
                at += 1;
            }
        }
        let Ok(mut value) = plain.parse::<f64>() else {
            continue;
        };
        if matches!(letter(at), Some('k' | 'K')) && !word(at + 1) {
            value *= 1000.0;
            at += 1;
        }
        let minus = before.is_some_and(|b| {
            matches!(letter(b), Some('-' | '\u{2212}')) && (b == 0 || !word(b - 1))
        });
        if minus {
            value = -value;
        }
        let dotted = letter(at) == Some('.') && digit(at + 1);
        if !glued && !word(at) && !dotted {
            let from = if minus { start - 1 } else { start };
            let end = letter(at).map_or(said.len(), |_| chars[at].0);
            found.push((value, chars[from].0, end));
        }
    }
    found
}

/// How a number is said: `Some(true)` as a standing ("about 1,650", "1,650 rep"), `Some(false)`
/// as something else ("40%", "400 each", "need 1,800 rep"), `None` when the words around it
/// tell neither ("8 ranks", "pays 4,000 credits", "today, 2026").
fn standing_said(before: &str, after: &str) -> Option<bool> {
    let rest = after.trim_start();
    if rest.starts_with('%') {
        return Some(false);
    }
    let folded = fold(after);
    let mut words = folded.split(' ').filter(|w| !w.is_empty()).peekable();
    let rep = words
        .next_if(|w| ["rep", "reputation", "points"].contains(w))
        .is_some();
    let (first, second) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let counts = ["each", "per", "short", "more", "auec", "uec", "percent"];
    if counts.contains(&first) || (first, second) == ("to", "go") {
        return Some(false);
    }
    let folded = fold(before);
    let last = folded.rsplit(' ').next().unwrap_or("");
    let owed = [
        "need", "needs", "needed", "another", "more", "extra", "pays", "pay", "gives", "give",
        "get", "gets", "earn", "earns", "gain", "gains", "costs", "cost", "requires", "require",
        "required", "to", "than",
    ];
    if owed.contains(&last) {
        return Some(false);
    }
    let about = [
        "about",
        "around",
        "roughly",
        "approximately",
        "nearly",
        "almost",
        "at",
        "is",
        "s",
    ];
    let close = rest.is_empty() || rest.starts_with(['.', ',', ';', '!', '?', ')']);
    let near = about.contains(&last) || before.trim_end().ends_with('~');
    // Not "8 ranks", "4 contracts" or "today, 2026".
    (rep || (close && near)).then_some(true)
}

/// Where a phrase stands in a text, each time.
fn places(text: &str, phrase: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text.get(from..).and_then(|rest| rest.find(phrase)) {
        found.push(from + at);
        from += at + 1;
    }
    found
}

/// `1234.56` as `1,235`, `16.5` as `16.5`, `0.08` as `0.08`: as many digits as mean anything.
fn num(n: f64) -> String {
    let digits = match n.abs() {
        size if size >= 100.0 => 0,
        size if size >= 1.0 => 1,
        _ => 2,
    };
    let plain = format!("{:.digits$}", n.abs());
    let (whole, part) = plain.split_once('.').unwrap_or((&plain, ""));
    let mut grouped = String::new();
    for (i, digit) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let part = part.trim_end_matches('0');
    let point = if part.is_empty() { "" } else { "." };
    let sign = if n < 0.0 && (grouped != "0" || !part.is_empty()) {
        "-"
    } else {
        ""
    };
    format!("{sign}{grouped}{point}{part}")
}

fn percent(share: f64) -> String {
    format!("{}%", num(share * 100.0))
}

/// One line, of a length that fits, without the game's unfilled `~mission(...)` blanks.
fn clean(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(at) = rest.find("~mission(") {
        out.push_str(&rest[..at]);
        out.push('…');
        rest = rest[at..].split_once(')').map_or("", |(_, after)| after);
    }
    out.push_str(rest);
    if out.contains('…') {
        // "Verified Bounty: … | …"
        let said = out.trim_end_matches([' ', ':', '|', '-', '…']).len();
        out.truncate(said);
    }
    let words: Vec<&str> = out
        .split(|c: char| c.is_whitespace() || c.is_control())
        .collect();
    let line = words
        .into_iter()
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if line.chars().count() > TEXT_MAX {
        let cut: String = line.chars().take(TEXT_MAX - 1).collect();
        return format!("{}…", cut.trim_end());
    }
    line
}

/// `harvestable_mineral_1h_dolivine` as `Dolivine`, `Pressurized_Ice` as `Pressurized Ice`;
/// a real name stays as it is.
fn tidy(name: &str) -> String {
    let bare = name.trim_start_matches("harvestable_mineral_");
    let bare = ["1h_", "2h_"]
        .iter()
        .find_map(|p| bare.strip_prefix(p))
        .unwrap_or(bare);
    if bare == name && !name.contains('_') {
        return clean(name);
    }
    let words = bare.split('_').filter(|word| !word.is_empty()).map(|word| {
        let mut letters = word.chars();
        let first = letters.next().map(|c| c.to_ascii_uppercase());
        first.into_iter().chain(letters).collect::<String>()
    });
    clean(&words.collect::<Vec<_>>().join(" "))
}

/// `5.0.205.51942` as players know it: `5.0.205`.
fn build(build: &str) -> String {
    clean(&build.split('.').take(3).collect::<Vec<_>>().join("."))
}

/// `TDD - Trade and Development Division - Cloudview Center - Orison` as `TDD, Orison`.
fn terminal(name: &str) -> String {
    match name.split(" - ").collect::<Vec<_>>()[..] {
        [first, .., last] => clean(&format!("{first}, {last}")),
        _ => clean(name),
    }
}

/// A shop with as much of `Area 18, ArcCorp, Stanton` as its name does not say.
fn place(shop: &str, location: &str) -> String {
    let parts: Vec<&str> = location.split(", ").filter(|p| !p.is_empty()).collect();
    let mut out = vec![shop];
    for part in [parts.first(), parts.last()].into_iter().flatten() {
        if !out.iter().any(|known| known.contains(part)) {
            out.push(part);
        }
    }
    clean(&out.join(", "))
}

/// `lootgeneration slotpreset contestedzones` as players call it; `""` for one that is no
/// place (`generic`).
fn loot_area(area: &str) -> String {
    let presets = [
        "lootgeneration",
        "slotpreset",
        "multislotpreset",
        "v3slotpreset",
    ];
    let words: Vec<&str> = area.split(' ').filter(|w| !presets.contains(w)).collect();
    fn known(word: &&str) -> &'static str {
        match *word {
            "generic" => "",
            "contestedzones" => "contested zones",
            "derelictoutposts" => "derelict outposts",
            "asteroidbases" => "asteroid bases",
            "rockcracker" => "Rock Cracker",
            "asddelving" => "ASD Delving",
            "sciencewing" => "science wing",
            _ => "",
        }
    }
    let said = words.iter().map(|word| match known(word) {
        "" if *word != "generic" => *word,
        known => known,
    });
    capital(said.collect::<Vec<_>>().join(" ").trim())
}

/// `2026-12-19` as `19 Dec`, with the year when that is not this one; `""` for anything else.
fn day(date: &str) -> String {
    let date: Option<jiff::civil::Date> = date.get(..10).and_then(|d| d.parse().ok());
    date.map_or_else(String::new, |date| {
        let this_year = date.year() == jiff::Zoned::now().year();
        let form = if this_year { "%-d %b" } else { "%-d %b %Y" };
        date.strftime(form).to_string()
    })
}

/// The day of a moment in seconds.
fn date_of(seconds: &Value) -> String {
    let moment = seconds
        .as_i64()
        .and_then(|s| jiff::Timestamp::from_second(s).ok());
    moment.map_or_else(String::new, |m| m.strftime("%Y-%m-%d").to_string())
}

/// Whether that day is longer ago than a price is good for.
fn is_old(date: &str) -> bool {
    let Ok(date) = date.parse::<jiff::civil::Date>() else {
        return false;
    };
    let today = jiff::Zoned::now().date();
    (today - date).get_days() > i32::try_from(STALE_DAYS).unwrap_or(i32::MAX)
}

fn names(values: impl Iterator<Item = String>, most: usize) -> String {
    let all = unique(values.filter(|name| !name.is_empty()));
    let more = all.len().saturating_sub(most);
    let shown = all[..all.len() - more].join(", ");
    match more {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// As `names`, of a page of them: how many more there are is not known, only that there are.
fn page_of(values: impl Iterator<Item = String>, most: usize, whole: bool) -> String {
    if whole {
        return names(values, most);
    }
    let first = unique(values.filter(|name| !name.is_empty()));
    match first
        .iter()
        .take(most)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ")
    {
        none if none.is_empty() => none,
        shown => format!("{shown} and more"),
    }
}

/// Whether a list of a lookup's is all there is, not a page of it.
fn whole(list: &Value) -> bool {
    list["nextCursor"].is_null() && usize::try_from(total(list)).unwrap_or(0) <= rows(list).len()
}

fn tier(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    let known = ["common", "uncommon", "rare", "epic", "legendary"];
    if known.contains(&name.as_str()) {
        name
    } else {
        String::new()
    }
}

fn capital(word: &str) -> String {
    let mut letters = word.chars();
    let first = letters.next().map(|c| c.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

// -- the cards -------------------------------------------------------------------------

/// The most rocks of a cluster a rock's card spells out.
const CLUSTER: u32 = 6;

/// Where one price is had.
#[derive(Default)]
struct Offer {
    price: f64,
    /// The least, the mean and the most it has been there, where the server says.
    range: Option<(f64, f64, f64)>,
    place: String,
    /// `2026-12-19`.
    updated: String,
    stale: bool,
}

/// A row of `where_to_buy`, for an item (`priceBuy`) or a ship (`price`).
fn shop_offer(shop: &Value) -> Option<Offer> {
    let price = number(&shop["priceBuy"]).or_else(|| number(&shop["price"]))?;
    let updated = text(&shop["updated"]);
    Some(Offer {
        price,
        place: place(&text(&shop["terminal"]), &text(&shop["location"])),
        stale: shop["stale"].as_bool().unwrap_or_else(|| is_old(&updated)),
        updated,
        ..Offer::default()
    })
}

/// Names for the head of a column, without the last word when all end in the same one:
/// "P8-AR" and "Model-K2", both rifles. The card's name has them in full.
fn brief(mut names: Vec<String>) -> Vec<String> {
    let last = |name: &String| name.rsplit_once(' ').map(|(_, last)| last.to_owned());
    while let Some(word) = names.first().and_then(last)
        && names.len() > 1
        && names.iter().all(|name| last(name).as_ref() == Some(&word))
    {
        for name in &mut names {
            name.truncate(name.len() - word.len() - 1);
        }
    }
    names
}

/// Which way a number is better.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    More,
    Less,
    /// No telling: a crew of three is not better than one.
    Neither,
}

/// The column with the best of `values`, as `shown`; `None` when two share it.
fn lead(values: &[Option<f64>], shown: &[String], way: Way) -> Option<usize> {
    let sign = match way {
        Way::More => 1.0,
        Way::Less => -1.0,
        Way::Neither => return None,
    };
    let known = values
        .iter()
        .enumerate()
        .filter_map(|(i, v)| Some((i, sign * (*v)?)));
    let (best, _) = known.clone().max_by(|a, b| a.1.total_cmp(&b.1))?;
    let alone = known.clone().count() > 1
        && known
            .clone()
            .all(|(i, _)| i == best || shown[i] != shown[best]);
    alone.then_some(best)
}

/// A card being filled in.
struct Draft {
    card: Card,
    /// `item`'s `crafted`.
    crafted: Value,
    /// Folded.
    answer: String,
    /// As it was said.
    said: String,
    /// The days of the prices used.
    days: Vec<String>,
    stale: bool,
}

const STATS: &str = "stats";
const SOURCES: &str = "sources";
const PRICES: &str = "prices";

impl Draft {
    fn row(&mut self, group: &str, label: &str, value: String, detail: String) {
        if !value.is_empty() {
            self.card.rows.push(Row {
                group: group.to_owned(),
                label: label.to_owned(),
                value,
                detail,
                ..Row::default()
            });
        }
    }

    /// The value of a stat at the best quality everywhere, and whether it is estimated.
    fn best(&self, stat: &str) -> Option<(f64, bool)> {
        crafted_best(&self.crafted, stat)
    }

    /// A stat with what crafting makes of it, `show` turning a number into words.
    fn stat(&mut self, label: &str, value: &Value, crafts: &str, show: impl Fn(f64) -> String) {
        let Some(base) = number(value) else { return };
        let mut value = show(base);
        let best = self
            .best(crafts)
            .map(|(best, estimated)| (show(best), estimated));
        let (to, estimated) = best.filter(|(to, _)| *to != value).unwrap_or_default();
        // "560 → 627 rpm"
        if let Some((_, unit)) = to.split_once(' ')
            && let Some(bare) = value.strip_suffix(unit)
        {
            value = bare.trim_end().to_owned();
        }
        self.card.rows.push(Row {
            group: STATS.to_owned(),
            label: label.to_owned(),
            value,
            to: if estimated { format!("~{to}") } else { to },
            estimated,
            ..Row::default()
        });
    }

    /// The headline: a stat, and what crafting makes of it.
    fn headline(&mut self, label: &str, value: &Value, crafts: &str, show: impl Fn(f64) -> String) {
        let Some(base) = number(value) else { return };
        let figure = |value: String, label: &str| Figure {
            value,
            label: label.to_owned(),
            ..Figure::default()
        };
        let value = show(base);
        self.card.figures.push(figure(value.clone(), label));
        let best = self
            .best(crafts)
            .map(|(best, estimated)| (show(best), estimated));
        if let Some((best, estimated)) = best.filter(|(best, _)| *best != value) {
            let label = if estimated {
                "max craft, est."
            } else {
                "max craft"
            };
            self.card.figures.push(Figure {
                tone: Tone::Better,
                estimated,
                ..figure(best, label)
            });
        }
    }

    /// A price as a line; the first one of a card about nothing but prices is its headline.
    fn price(&mut self, label: &str, unit: &str, offer: &Offer, headline: bool) {
        let mut detail = offer.place.clone();
        let day = day(&offer.updated);
        if offer.stale && !day.is_empty() {
            detail = format!("{detail}, old price of {day}");
        } else if offer.stale {
            detail.push_str(", old price");
        }
        // Of a card about one shop, the price is all there is to say.
        let detail = detail.trim_start_matches(", ").to_owned();
        let tone = if offer.stale { Tone::Old } else { Tone::Price };
        self.stale |= offer.stale;
        self.days
            .extend(Some(offer.updated.clone()).filter(|day| !day.is_empty()));
        if headline {
            self.card.figures.push(Figure {
                value: num(offer.price),
                label: label.to_owned(),
                detail: format!("{unit} at {detail}"),
                tone,
                estimated: false,
            });
        } else {
            self.row(
                PRICES,
                label,
                format!("{} {unit}", num(offer.price)),
                detail,
            );
            if let Some(row) = self.card.rows.last_mut() {
                row.tone = tone;
            }
        }
        // What it has been there: the last price is one report, and seldom a whole hold's.
        if let Some((least, mean, most)) = offer.range.filter(|(least, _, most)| least < most) {
            let value = format!("{} {unit}", num(mean));
            let detail = format!("{} to {}", num(least), num(most));
            self.row(PRICES, &format!("{label}, mean"), value, detail);
            if let Some(row) = self.card.rows.last_mut() {
                row.tone = tone;
            }
        }
    }

    /// The offer the answer spoke of, else the first that is not old: the lists begin with
    /// the best price. An old one is only taken for spoken of if its price was named too: the
    /// place may have been that of another.
    fn offer(
        &self,
        offers: Vec<Offer>,
        spoken_as: impl Fn(&Offer) -> Vec<String>,
    ) -> Option<Offer> {
        let answer = format!(" {} ", self.answer);
        let said = |name: &str| !name.is_empty() && answer.contains(&format!(" {name} "));
        let spoken = |offer: &Offer| {
            let mut names = spoken_as(offer).into_iter().map(|name| fold(&name));
            names.any(|name| said(&name)) && (!offer.stale || said(&fold(&num(offer.price))))
        };
        let at = offers.iter().position(spoken);
        let at = at.or_else(|| offers.iter().position(|offer| !offer.stale));
        offers.into_iter().nth(at.unwrap_or(0))
    }

    /// Rows of `where_to_buy`, for an item (`priceBuy`) or a ship (`price`).
    fn shop_price(&mut self, label: &str, shops: &Value, count: u64) {
        let offers = dicts(shops).into_iter().filter_map(shop_offer);
        // "CenterMass Area 18, Stanton": by the shop, or by where it is.
        let locations: Vec<(String, String)> = dicts(shops)
            .iter()
            .map(|shop| {
                let location = text(&shop["location"]);
                let first = location.split(", ").next().unwrap_or_default().to_owned();
                (place(&text(&shop["terminal"]), &location), first)
            })
            .collect();
        let spoken_as = |offer: &Offer| {
            let at = locations.iter().find(|(place, _)| *place == offer.place);
            vec![at.map(|(_, first)| first.clone()).unwrap_or_default()]
        };
        if let Some(mut offer) = self.offer(offers.collect(), spoken_as) {
            if count > 1 {
                offer.place = format!("{}, one of {count} shops", offer.place);
            }
            self.price(label, "aUEC", &offer, false);
        }
    }

    /// Where to get an item: made, looted, bought in a shop or from a player.
    fn sources(&mut self, s: &Subject) {
        self.wares(s);
        self.market(s, false);
    }

    fn wares(&mut self, s: &Subject) {
        let materials = dicts(&self.crafted["materials"])
            .into_iter()
            .flat_map(|slot| slot["materials"].as_array().into_iter().flatten())
            .map(|m| tidy(&text(m)))
            .collect::<Vec<_>>();
        self.row(
            SOURCES,
            "Craft from",
            names(materials.into_iter(), 4),
            String::new(),
        );
        self.loot(s);
        let shops = &s.fact(Fact::Shops)["shops"];
        if shops.is_object() {
            match total(shops) {
                0 => self.row(SOURCES, "Shops", "None listed".to_owned(), String::new()),
                count => self.shop_price("Buy for", &shops["rows"], count),
            }
        }
    }

    /// The best odds there are: `where_found` lists those first.
    fn loot(&mut self, s: &Subject) {
        let found = &s.fact(Fact::Found)["areas"];
        if let Some(best) = rows(found).first() {
            let (size, holds) = (text(&best["size"]), text(&best["contents"]));
            let holds = holds.strip_suffix('s').unwrap_or(&holds).to_lowercase();
            let kind = [size, holds, "boxes".to_owned()];
            let kind: Vec<String> = kind.into_iter().filter(|word| !word.is_empty()).collect();
            let odds = number(&best["oddsPerBox"]);
            let odds = odds.map_or_else(String::new, |o| format!("about {} per box", percent(o)));
            let kind = capital(&kind.join(" ").to_lowercase());
            self.row(SOURCES, "Loot", clean(&kind), odds);
        } else if let Some(way) = dicts(&s.fact(Fact::Obtain)["rows"])
            .iter()
            .find(|way| way["method"] == "loot")
            && let Some(odds) = number(&way["odds"])
        {
            let odds = format!("Up to about {} per box", percent(odds));
            self.row(SOURCES, "Loot", odds, String::new());
        }
        self.loot_blueprint(s);
    }

    /// What players ask on the marketplace, which is not what anything costs.
    fn market(&mut self, s: &Subject, headline: bool) {
        let market = s.fact(Fact::Market);
        let wanted = market["operation"] == "buy";
        let mut told = false;
        for prices in dicts(&market["prices"]).into_iter().take(2) {
            let unit = match text(&prices["unit"]) {
                unit if unit.is_empty() || unit == "unit" => String::new(),
                unit => format!(" per {unit}"),
            };
            let open = &prices["open"];
            let count = open["count"].as_u64().unwrap_or(0);
            if let Some(median) = number(&open["median"]).filter(|_| count > 0) {
                let label = if wanted { "Players pay" } else { "Players ask" };
                let of = if count == 1 {
                    "the one open offer".to_owned()
                } else {
                    format!("middle of {count} open offers")
                };
                let range = |list: &Value| {
                    let ends = number(&list["lowest"]).zip(number(&list["highest"]));
                    ends.filter(|(low, high)| low < high)
                        .map(|(low, high)| format!("{} to {}", num(low), num(high)))
                };
                if headline && !told {
                    self.card.figures.push(Figure {
                        value: num(median),
                        label: label.to_owned(),
                        detail: format!("aUEC{unit}, {of}"),
                        tone: Tone::Price,
                        estimated: false,
                    });
                    self.row(
                        PRICES,
                        "Range",
                        range(open).unwrap_or_default(),
                        String::new(),
                    );
                } else {
                    let value = format!("{} aUEC{unit}", num(median));
                    self.row(PRICES, label, value, of);
                }
                told = true;
            }
            let sold = &prices["soldOut"];
            if let Some(median) = number(&sold["median"]) {
                let count = sold["count"].as_u64().unwrap_or(0);
                let days = market["soldOutDays"].as_u64();
                let days = days.map_or_else(String::new, |d| format!(", last {d} days"));
                let value = format!("{} aUEC{unit}", num(median));
                self.row(
                    PRICES,
                    "Sold out at",
                    value,
                    format!("middle of {count} offers{days}"),
                );
                told = true;
            }
        }
        if told {
            self.card
                .notes
                .push("Asking prices of players, not confirmed sales.".to_owned());
            self.card.prices.get_or_insert_default();
        }
    }

    /// What terminals pay and ask for a commodity.
    fn commodity(&mut self, s: &Subject, headline: bool) {
        let list = rows(s.fact(Fact::Prices));
        if list.is_empty() {
            if s.facts.contains_key(&Fact::Prices) {
                let none = "No terminal trades it".to_owned();
                self.row(PRICES, "Terminals", none, String::new());
            }
            return;
        }
        let offers = |field: &str| -> Vec<Offer> {
            let offer = |row: &&Value| {
                let updated = date_of(&row["date_modified"]);
                let had = |end: &str| number(&row[format!("{field}_{end}")]).filter(|n| *n > 0.0);
                Some(Offer {
                    price: number(&row[field]).filter(|price| *price > 0.0)?,
                    range: had("min")
                        .zip(had("avg"))
                        .zip(had("max"))
                        .map(|((a, b), c)| (a, b, c)),
                    place: terminal(&text(&row["terminal_name"])),
                    stale: is_old(&updated),
                    updated,
                })
            };
            list.iter().filter_map(offer).collect()
        };
        let at = |offer: &Offer| {
            let last = offer
                .place
                .rsplit(", ")
                .next()
                .unwrap_or_default()
                .to_owned();
            vec![offer.place.clone(), last]
        };
        let (mut sells, mut buys) = (offers("price_sell"), offers("price_buy"));
        sells.sort_by(|a, b| b.price.total_cmp(&a.price));
        buys.sort_by(|a, b| a.price.total_cmp(&b.price));
        let mut first = headline;
        for (label, offers) in [("Sells for", sells), ("Buy for", buys)] {
            if let Some(offer) = self.offer(offers, at) {
                self.price(label, "aUEC per SCU", &offer, first);
                first = false;
            }
        }
    }

    fn describe(&mut self, subtitle: &[String], aside: String) {
        let said: Vec<String> = subtitle.iter().filter(|t| !t.is_empty()).cloned().collect();
        self.card.subtitle = clean(&capital(&said.join(", ")));
        self.card.aside = clean(&aside);
    }

    /// Size, for what has one.
    fn size(record: &Value) -> String {
        number(&record["size"]).map_or_else(String::new, |size| format!("Size {}", num(size)))
    }

    fn rarity(&mut self, s: &Subject) {
        let found = s.fact(Fact::Found);
        let rarity = [&s.identity()["loot"]["rarity"], &found["loot"]["rarity"]];
        let rarity = rarity.into_iter().map(|r| tier(&text(r)));
        self.card.tier = rarity
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or_default();
    }

    fn weapon(&mut self, s: &Subject) {
        let item = s.identity();
        let record = &s.fact(Fact::Item)["stats"]["record"];
        self.rarity(s);
        let tags = item["tags"].as_array().into_iter().flatten();
        // "Weapon/FPS/Stocked/Rifle"
        let sort = tags
            .filter_map(Value::as_str)
            .filter_map(|tag| tag.strip_prefix("Weapon/FPS/"))
            .filter_map(|tag| tag.split('/').nth(1));
        // "Rifle", but "LMG" stays one.
        let sort = sort.map(|word| match word {
            word if word == word.to_uppercase() => word.to_owned(),
            word => word.to_lowercase(),
        });
        let sort = unique(sort).into_iter().next();
        let sort = match (s.kind(), text(&item["type"]).as_str()) {
            (CardKind::Weapon, _) => sort.unwrap_or_else(|| "weapon".to_owned()),
            (_, "WeaponMining") => "mining laser".to_owned(),
            (_, "Missile") => "missile".to_owned(),
            _ => "ship weapon".to_owned(),
        };
        let class = if s.kind() == CardKind::Weapon {
            text(&item["subType"]).to_lowercase()
        } else {
            // The record's own word, which for a rifle is not what the game shows.
            text(&record["damageType"]).to_lowercase()
        };
        self.describe(&[sort, class], Self::size(record));
        if text(&item["type"]) == "Missile" {
            self.headline("damage", &record["damageTotal"], "", num);
            self.stat("Lock time", &record["lockTime"], "", |n| {
                format!("{} s", num(n))
            });
            self.stat("Lock range", &record["lockRangeMax"], "", metres);
            self.stat("Speed", &record["speed"], "speed", |n| {
                format!("{} m/s", num(n))
            });
        } else {
            self.headline("DPS", &record["dps"], "dps", num);
            if number(&record["sustainedDps"]) != number(&record["dps"]) {
                self.stat(
                    "Sustained DPS",
                    &record["sustainedDps"],
                    "sustainedDps",
                    num,
                );
            }
            self.stat("Damage per shot", &record["alpha"], "alpha", num);
            self.stat("Fire rate", &record["fireRate"], "fireRate", |n| {
                format!("{} rpm", num(n))
            });
            self.stat("Range", &record["range"], "range", metres);
            let magazine = text(&s.fact(Fact::Item)["magazine"]["name"]);
            let holds = if magazine.contains("Battery") {
                "Battery"
            } else {
                "Magazine"
            };
            if s.kind() == CardKind::Weapon {
                let shots = |n: f64| format!("{} shots", num(n));
                self.stat(holds, &record["ammoCapacity"], "ammoCapacity", shots);
            } else {
                self.stat("Shots", &record["ammoCapacity"], "ammoCapacity", num);
            }
        }
        self.sources(s);
    }

    fn armor(&mut self, s: &Subject) {
        let item = s.identity();
        let record = &s.fact(Fact::Item)["stats"]["record"];
        self.rarity(s);
        let part = text(&item["type"])
            .rsplit('_')
            .next()
            .map(str::to_lowercase);
        let part = match part.as_deref() {
            Some("torso") => "core".to_owned(),
            Some("undersuit") => "undersuit".to_owned(),
            Some(part) => part.to_owned(),
            None => String::new(),
        };
        let class = match text(&item["subType"]).to_lowercase() {
            class if class == "personal" => String::new(),
            class => class,
        };
        self.describe(&["armour".to_owned(), part, class], String::new());
        // `damageTaken` is the share let through, one entry per set of damage types.
        let crafted = dicts(&self.crafted["stats"])
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let best = |kind: &str| {
            let of = |s: &&Value| {
                let kinds = s["of"].as_array();
                s["stat"] == "damageTaken" && kinds.is_some_and(|k| k.iter().any(|k| k == kind))
            };
            let row = crafted.iter().find(of)?;
            Some((number(&row["q1000"])?, row["estimated"] == true))
        };
        let taken = &record["resistances"];
        if let Some(share) = number(&taken["physical"]["multiplier"]) {
            self.card.figures.push(Figure {
                value: percent(share),
                label: "damage taken".to_owned(),
                ..Figure::default()
            });
            if let Some((best, estimated)) = best("physical") {
                let label = if estimated {
                    "max craft, est."
                } else {
                    "max craft"
                };
                self.card.figures.push(Figure {
                    value: percent(best),
                    label: label.to_owned(),
                    tone: Tone::Better,
                    estimated,
                    ..Figure::default()
                });
            }
            self.card
                .notes
                .push("Damage taken: lower is better.".to_owned());
        }
        for kind in ["energy", "distortion", "thermal", "biochemical", "stun"] {
            let share = number(&taken[kind]["multiplier"]);
            // Only those that differ from the headline.
            if let Some(share) =
                share.filter(|s| number(&taken["physical"]["multiplier"]) != Some(*s))
            {
                let to = best(kind).filter(|(best, _)| percent(*best) != percent(share));
                let estimated = to.is_some_and(|(_, estimated)| estimated);
                let about = if estimated { "~" } else { "" };
                self.card.rows.push(Row {
                    group: STATS.to_owned(),
                    label: format!("{} taken", capital(kind)),
                    value: percent(share),
                    to: to.map_or_else(String::new, |(to, _)| format!("{about}{}", percent(to))),
                    estimated,
                    ..Row::default()
                });
            }
        }
        self.temperature(&record["temperatureMin"], &record["temperatureMax"]);
        self.stat(
            "Radiation",
            &record["radiationCapacity"],
            "radiationCapacity",
            num,
        );
        self.stat("Storage", &record["storageMicroScu"], "", |n| {
            format!("{} µSCU", num(n))
        });
        self.stat("Mass", &record["mass"], "", |n| format!("{} kg", num(n)));
        self.sources(s);
    }

    /// The range it bears, and what crafting makes of it.
    fn temperature(&mut self, low: &Value, high: &Value) {
        let range = |low: f64, high: f64| format!("{} to {}", num(low), num(high));
        let Some((low, high)) = number(low).zip(number(high)) else {
            return;
        };
        let mut value = range(low, high);
        let best = (self.best("temperatureMin"), self.best("temperatureMax"));
        let to = range(best.0.map_or(low, |b| b.0), best.1.map_or(high, |b| b.0));
        let crafted = to != value;
        let estimated = crafted && [best.0, best.1].into_iter().flatten().any(|(_, est)| est);
        let about = if estimated { "~" } else { "" };
        if !crafted {
            value.push_str(" °C");
        }
        self.card.rows.push(Row {
            group: STATS.to_owned(),
            label: "Temperature".to_owned(),
            value,
            to: if crafted {
                format!("{about}{to} °C")
            } else {
                String::new()
            },
            estimated,
            ..Row::default()
        });
    }

    fn ship(&mut self, s: &Subject) {
        let stats = &s.fact(Fact::Item)["stats"];
        let totals = &stats["totals"];
        let role = match text(&stats["role"]) {
            role if role.is_empty() => "ship".to_owned(),
            role => role,
        };
        self.describe(&[role], text(&stats["manufacturerName"]));
        self.headline("gun DPS", &totals["weaponDps"], "", num);
        self.headline("shield", &totals["shieldHealth"], "", num);
        self.stat("Crew", &stats["crewSize"], "", num);
        self.stat("Cargo", &totals["cargoScu"], "", |n| {
            format!("{} SCU", num(n))
        });
        self.stat("Hull", &stats["hull"]["health"], "", num);
        self.stat("Missiles", &totals["missiles"], "", num);
        let flight = &stats["flight"];
        let speeds = number(&flight["scmSpeed"]).zip(number(&flight["maxSpeed"]));
        if let Some((scm, max)) = speeds {
            let value = format!("{} m/s, top {}", num(scm), num(max));
            self.row(STATS, "Speed", value, String::new());
        }
        let vehicle = s.fact(Fact::Vehicle);
        for (label, offers) in [("Buy for", &vehicle["buy"]), ("Rent for", &vehicle["rent"])] {
            let shops = dicts(&offers["shops"]);
            if !shops.is_empty() {
                let mut cheapest: Vec<Value> = shops.into_iter().cloned().collect();
                let price = |shop: &Value| number(&shop["price"]).unwrap_or(f64::MAX);
                cheapest.sort_by(|a, b| price(a).total_cmp(&price(b)));
                let count = cheapest.len() as u64;
                self.shop_price(label, &Value::Array(cheapest), count);
            } else if label == "Buy for" && vehicle.is_object() {
                self.row(PRICES, "Shops", "None listed".to_owned(), String::new());
            }
        }
    }

    fn component(&mut self, s: &Subject) {
        let record = &s.fact(Fact::Item)["stats"]["record"];
        let stats = &record["stats"];
        let seconds = |n: f64| format!("{} s", num(n));
        let grade = number(&record["grade"]).and_then(|g| {
            let letters = [(1.0, "A"), (2.0, "B"), (3.0, "C"), (4.0, "D")];
            letters
                .into_iter()
                .find(|(n, _)| *n == g)
                .map(|(_, l)| format!("grade {l}"))
        });
        let kind = text(&record["type"]);
        let sort = match kind.as_str() {
            "Shield" => "shield generator",
            "Cooler" => "cooler",
            "PowerPlant" => "power plant",
            "QuantumDrive" => "quantum drive",
            _ => "ship component",
        };
        self.describe(
            &[sort.to_owned(), grade.unwrap_or_default()],
            Self::size(record),
        );
        match kind.as_str() {
            "Shield" => {
                self.headline("shield", &stats["MaxShieldHealth"], "shieldHealth", num);
                self.stat("Regeneration", &stats["MaxShieldRegen"], "shieldRegen", num);
                self.stat("Delay when down", &stats["DownedRegenDelay"], "", seconds);
            }
            "Cooler" => self.headline(
                "coolant output",
                &stats["coolantOutput"],
                "coolantOutput",
                num,
            ),
            "PowerPlant" => {
                self.headline("power output", &stats["powerOutput"], "powerOutput", num)
            }
            "QuantumDrive" => {
                let speed = |n: f64| format!("{} km/s", num(n / 1000.0));
                self.stat("Top speed", &stats["driveSpeed"], "driveSpeed", speed);
                self.stat("Spool up", &stats["spoolUpTime"], "", seconds);
                self.stat("Cooldown", &stats["cooldownTime"], "", seconds);
            }
            _ => {}
        }
        self.stat("Power draw", &record["power"], "", num);
        self.stat("Health", &record["health"], "health", num);
        self.sources(s);
    }

    fn ore(&mut self, s: &Subject) {
        let mined = s.fact(Fact::Mined);
        let belts = rows(&mined["belts"]);
        let by = |kind: &str| match kind {
            "" => String::new(),
            kind => format!("{kind} mining"),
        };
        let kinds = belts.iter().map(|b| by(&text(&b["kind"])));
        let tiers = belts.iter().map(|b| tier(&text(&b["tier"])));
        let quality = &mined["quality"];
        let tiers = [tier(&text(&quality["tier"]))].into_iter().chain(tiers);
        self.card.tier = tiers
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        self.describe(&["ore".to_owned(), names(kinds, 3)], String::new());
        self.commodity(s, true);
        self.market(s, self.card.figures.is_empty());

        let bodies = unique(belts.iter().map(|b| match text(&b["body"]) {
            body if body.is_empty() => text(&b["location"]),
            body => body,
        }));
        // A row is a rock on a body: of a page of them, how many more places is not known.
        let whole = whole(&mined["belts"]);
        if bodies.is_empty() {
            // "caves: loot caves unoccupied sand stanton": the first word is what it is.
            let spots = rows(&mined["spots"]);
            let sorts = spots.iter().map(|spot| {
                let area = text(&spot["area"]);
                capital(area.split(':').next().unwrap_or_default())
            });
            self.row(SOURCES, "Where", names(sorts, 3), String::new());
        } else {
            let shown = bodies.len().min(3);
            let detail = match bodies.len() - shown {
                _ if !whole => "and more places".to_owned(),
                0 => String::new(),
                more => format!("and {more} more places"),
            };
            self.row(SOURCES, "Where", clean(&bodies[..shown].join(", ")), detail);
        }
        let range = &quality["range"];
        if let Some((low, high)) = number(&range["min"]).zip(number(&range["max"])) {
            let value = format!("{} to {}", num(low), num(high));
            self.row(SOURCES, "Quality", value, String::new());
        }
        // The rock called after the ore, not every rock it can be in.
        let wanted = fold(&s.name);
        let rocks = dicts(s.fact(Fact::Signatures)).into_iter().filter(|rock| {
            let names = rock["names"].as_array().into_iter().flatten();
            let mut names = names.map(|n| fold(&text(n)));
            names.any(|n| {
                n == wanted || n == format!("{wanted} raw") || n == format!("{wanted} ore")
            })
        });
        let each: Vec<f64> = rocks
            .filter_map(|rock| number(&rock["signature"]))
            .collect();
        let readings = names(each.iter().copied().map(num), 3);
        if !readings.is_empty() {
            // One rock's number, and what clusters of it read.
            let clusters = match each[..] {
                [one] => {
                    let sums: Vec<String> = (2..=4).map(|n| num(one * f64::from(n))).collect();
                    format!("Clusters: {}", sums.join(", "))
                }
                _ => String::new(),
            };
            self.row(
                SOURCES,
                "Scanner",
                format!("{readings} for each rock"),
                clusters,
            );
        }
    }

    fn plant(&mut self, s: &Subject) {
        self.rarity(s);
        let found = s.fact(Fact::Found);
        let known = dicts(&found["harvested"]);
        let grown: Vec<&Value> = match known[..] {
            [] => dicts(&s.fact(Fact::Obtain)["harvested"]),
            _ => known,
        };
        self.describe(
            &["plant or pickup, picked by hand".to_owned()],
            String::new(),
        );
        for spot in grown.iter().take(4) {
            let (body, system) = (text(&spot["body"]), text(&spot["system"]));
            let grounds = spot["grounds"].as_array().into_iter().flatten().map(text);
            // `spawnShare` is a weight and not a percentage, so it is not shown.
            let detail = match names(grounds, 3) {
                grounds if grounds.is_empty() => grounds,
                grounds => format!("On {} ground", grounds.to_lowercase()),
            };
            let place = if body.contains(&system) {
                body
            } else {
                format!("{body}, {system}")
            };
            self.row(SOURCES, "Grows on", clean(&place), clean(&detail));
        }
        if grown.len() > 4 {
            let more = format!("{} more places", grown.len() - 4);
            self.row(SOURCES, "And", more, String::new());
        }
        self.loot(s);
        self.commodity(s, false);
        self.market(s, false);
    }

    /// Commodities, and whatever has no card of its own.
    fn item(&mut self, s: &Subject) {
        self.rarity(s);
        let item = s.identity();
        let record = &s.fact(Fact::Item)["stats"]["record"];
        let sort = match (self.card.kind, text(&item["subType"]).as_str()) {
            (CardKind::Commodity, _) => "commodity",
            (_, "MedPack") => "medical",
            _ if s.facts.contains_key(&Fact::Market) => "on the players' marketplace",
            _ => "",
        };
        self.describe(&[sort.to_owned()], Self::size(record));
        self.commodity(s, true);
        self.market(s, self.card.figures.is_empty());
        self.wares(s);
    }

    fn mission(&mut self, s: &Subject) {
        let contract = self.variant(s.fact(Fact::Contract));
        let broker = s.fact(Fact::Broker);
        let sort = match text(&contract["type"]) {
            sort if sort.is_empty() => text(&broker["type"]),
            sort => sort,
        };
        let sort = match sort.as_str() {
            "" => "contract".to_owned(),
            "bountyhunter" => "bounty hunting contract".to_owned(),
            sort => format!("{} contract", tidy(sort).to_lowercase()),
        };
        let who = match text(&contract["contractor"]) {
            who if who.is_empty() => text(&broker["giver"]),
            who => who,
        };
        self.describe(&[sort], who);
        let (needs, gives) = (&contract["needs"], &contract["gives"]);
        let standing = &needs["standing"];
        let rank = text(&standing["from"]["rank"]);
        if !rank.is_empty() && !rank.contains('_') {
            let from = number(&standing["from"]["rep"]);
            let rep =
                from.map_or_else(String::new, |rep| format!(", from {} reputation", num(rep)));
            let with = clean(&format!("with {}{rep}", text(&standing["faction"])));
            self.row(STATS, "Rank needed", clean(&rank), with);
        }
        self.finish_first(needs);
        let buy_in = number(&needs["buyIn"]).or_else(|| number(&broker["buyIn"]));
        if let Some(buy_in) = buy_in.filter(|n| *n > 0.0) {
            self.row(
                STATS,
                "Buy-in",
                format!("{} aUEC", num(buy_in)),
                String::new(),
            );
        }
        let amount = |thing: &&Value| {
            let count = number(&thing["amount"]).filter(|n| *n != 1.0);
            let count = count.map_or_else(String::new, |n| format!("{} ", num(n)));
            format!("{count}{}", tidy(&text(&thing["item"])))
        };
        let bring = dicts(&needs["handIns"]);
        self.row(
            STATS,
            "Bring",
            clean(&names(bring.iter().map(amount), 4)),
            String::new(),
        );
        // The broker's reward is in UEC, which in the game is aUEC.
        let reward = number(&broker["reward"]).map(|reward| match text(&broker["currency"]) {
            unit if unit.is_empty() || unit == "UEC" => (reward, "aUEC".to_owned()),
            unit => (reward, unit),
        });
        let payout = number(&gives["payout"]).map(|payout| (payout, "aUEC".to_owned()));
        if let Some((pays, unit)) = payout.or(reward) {
            self.row(
                SOURCES,
                "Pays",
                format!("{} {unit}", num(pays)),
                String::new(),
            );
        }
        let items = dicts(&gives["items"]);
        self.row(
            SOURCES,
            "Gives",
            clean(&names(items.iter().map(amount), 4)),
            String::new(),
        );
        self.gained(s, gives);
        let places = contract["where"].as_array().into_iter().flatten().map(text);
        self.row(SOURCES, "Where", clean(&names(places, 4)), String::new());
    }

    /// Of a contract's variants (`variants`, one in Nyx and one in Stanton), the one whose
    /// places the answer names; else what all of them need and give, with all their places,
    /// and a note that they differ.
    fn variant(&mut self, contract: &Value) -> Value {
        let variants = dicts(&contract["variants"]);
        if variants.len() < 2 {
            return contract.clone();
        }
        let answer = format!(" {} ", self.answer);
        let places = |v: &Value| -> Vec<String> {
            let places = v["where"].as_array().into_iter().flatten();
            places.map(|place| fold(&text(place))).collect()
        };
        let mut named = variants.iter().filter(|v| {
            let places = places(v);
            !places.is_empty()
                && places
                    .iter()
                    .all(|place| !place.is_empty() && answer.contains(&format!(" {place} ")))
        });
        if let (Some(one), None) = (named.next(), named.next()) {
            return (*one).clone();
        }
        let mut common = variants[0].clone();
        let mut differ = false;
        for section in ["needs", "gives"] {
            let Some(fields) = variants[0][section].as_object() else {
                continue;
            };
            for (field, value) in fields {
                let all = variants.iter().map(|v| &v[section][field]);
                if all.clone().all(|other| other == value) {
                    continue;
                }
                differ = true;
                // Of a list, what each of them has: "+50 Bounty Hunters Guild".
                let kept = value.as_array().map(|list| {
                    let each = |item: &&Value| {
                        variants.iter().all(|v| {
                            let list = v[section][field].as_array();
                            list.is_some_and(|list| list.contains(item))
                        })
                    };
                    list.iter().filter(each).cloned().collect::<Vec<_>>()
                });
                match kept {
                    Some(kept) => common[section][field] = Value::Array(kept),
                    None => common[section][field] = Value::Null,
                }
            }
        }
        let all = variants
            .iter()
            .flat_map(|v| v["where"].as_array().into_iter().flatten());
        common["where"] = json!(unique(all.map(text).filter(|place| !place.is_empty())));
        if differ {
            let count = variants.len();
            self.card.notes.push(format!(
                "Its {count} variants by place differ: shown is what all of them have."
            ));
        }
        common
    }

    /// How many earlier contracts are to be finished first.
    fn finish_first(&mut self, needs: &Value) {
        // One group each of those it takes, each with how many of it.
        let counts = dicts(&needs["completed"]).into_iter();
        let count = counts
            .filter_map(|d| number(&d["count"]))
            .reduce(|a, b| a + b);
        if let Some(count) = count {
            let what = if count == 1.0 {
                "earlier contract"
            } else {
                "earlier contracts"
            };
            self.row(
                STATS,
                "Finish first",
                format!("{} {what}", num(count)),
                String::new(),
            );
        }
    }

    /// The reputation a contract gives, and its chance of a blueprint.
    fn gained(&mut self, s: &Subject, gives: &Value) {
        for reputation in dicts(&gives["reputation"]).into_iter().take(2) {
            if let Some(amount) = number(&reputation["amount"]) {
                let sign = if amount > 0.0 { "+" } else { "" };
                let with = clean(&text(&reputation["faction"]));
                self.row(
                    SOURCES,
                    "Reputation",
                    format!("{sign}{}", num(amount)),
                    with,
                );
            }
        }
        // The contract's chance of its pool, else the one `mission` gives each blueprint.
        let pools = dicts(&gives["blueprintPools"]);
        let blueprints = dicts(&s.fact(Fact::Mission)["blueprints"]);
        let chance = match pools.first() {
            Some(pool) => number(&pool["chance"]),
            None => blueprints.first().and_then(|b| number(&b["chance"])),
        };
        if let Some(chance) = chance {
            let one = format!("{} chance of one", percent(chance));
            let count = blueprints.len();
            let of = if count > 1 {
                format!("out of {count}")
            } else {
                String::new()
            };
            self.row(SOURCES, "Blueprint", one, of);
        }
    }

    /// A trade: each thing to bring with how many, then each thing it gives, the reputation
    /// and what is to be finished first. Without room for all, the things to bring give way,
    /// and the last of them says how many more there are: what it gives is always there.
    fn trade(&mut self, s: &Subject) {
        let contract = &self.variant(s.fact(Fact::Contract));
        let (needs, gives) = (&contract["needs"], &contract["gives"]);
        let sort = match clean(&text(&contract["contractor"])) {
            who if who.is_empty() => "trade".to_owned(),
            who => format!("{who} trade"),
        };
        self.describe(&[sort], String::new());
        // Each thing with how many, and how many the list leaves out (`{"_more": 1}`). Given
        // things may carry a `choice`, which the data does not explain: it is left out.
        let things = |list: &Value| {
            let (mut shown, mut more) = (Vec::new(), 0);
            for thing in dicts(list) {
                let left_out = thing["_more"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok());
                more += left_out.unwrap_or(0);
                let name = tidy(&text(&thing["item"]));
                if !name.is_empty() {
                    let amount = number(&thing["amount"]).map(num).unwrap_or_default();
                    shown.push((name, amount));
                }
            }
            (shown, more)
        };
        let line = |group: &str, label: String, value: String| Row {
            group: group.to_owned(),
            label,
            value,
            ..Row::default()
        };
        let more_of =
            |group: &str, more: usize| line(group, "And".to_owned(), format!("{more} more"));
        let (given, more_given) = things(&gives["items"]);
        for (name, amount) in given {
            self.card.rows.push(line(SOURCES, name, amount));
        }
        if more_given > 0 {
            self.card.rows.push(more_of(SOURCES, more_given));
        }
        self.gained(s, gives);
        self.finish_first(needs);
        let after = std::mem::take(&mut self.card.rows);
        let (bring, more) = things(&needs["handIns"]);
        let room = ROWS_MAX.saturating_sub(after.len());
        let fits = if bring.len() + more > room {
            room.saturating_sub(1)
        } else {
            bring.len()
        };
        let left = bring.len() + more - fits.min(bring.len());
        for (name, amount) in bring.into_iter().take(fits) {
            self.card.rows.push(line(STATS, name, amount));
        }
        if left > 0 && room > 0 {
            self.card.rows.push(more_of(STATS, left));
        }
        self.card.rows.extend(after);
    }

    /// A trade route: the one the answer names both ends of, else the best. With a ship's
    /// hold known it is a run: what one load of that ship makes, the best being the one that
    /// makes the most of it.
    fn route(&mut self, s: &Subject) {
        let data = s.fact(Fact::Routes);
        let routes = rows(data);
        let (hold, capacity) = (s.fact(Fact::Hold), s.capacity());
        let budget = number(&data["investment"]).filter(|money| *money > 0.0);
        let known = |value: &Value| number(value).filter(|n| *n > 0.0);
        // The commodity's own row at a terminal says more than the route does: what it really
        // has and takes, and what its price has been.
        let listed = rows(s.fact(Fact::Prices));
        let at = |name: &Value| {
            let row = listed.iter().find(|row| row["terminal_name"] == *name);
            row.copied().unwrap_or(&Value::Null)
        };
        let prices =
            |route: &Value| number(&route["price_origin"]).zip(number(&route["price_destination"]));
        // One load, and what keeps it that small: no more than fits, than the origin has,
        // than the destination takes, than the money buys. The hold first, when it is full.
        let load = |route: &Value| -> Option<(f64, &'static str)> {
            let (buy, _) = prices(route)?;
            let bought = budget
                .filter(|_| buy > 0.0)
                .map(|money| (money / buy).floor());
            let limits = [
                (capacity, "hold"),
                (
                    known(&at(&route["origin_terminal_name"])["scu_buy"])
                        .or(known(&route["scu_origin"])),
                    "stock",
                ),
                (
                    known(&at(&route["destination_terminal_name"])["scu_sell"])
                        .or(known(&route["scu_destination"])),
                    "demand",
                ),
                (bought, "money"),
            ];
            let mut least = (capacity?, "hold");
            for (limit, what) in limits {
                if let Some(limit) = limit.filter(|limit| *limit < least.0) {
                    least = (limit, what);
                }
            }
            Some(least)
        };
        let made = |route: &Value| {
            let ((buy, sell), (load, _)) = prices(route).zip(load(route))?;
            Some(load * (sell - buy))
        };
        // Both ends as spoken, else the best, which is first: for a run, the best load.
        let answer = format!(" {} ", self.answer);
        let said = |name: &Value| {
            // "Terra Gateway (Stanton)" is spoken of as Terra Gateway.
            let name = terminal(&text(name));
            let name = name.rsplit(", ").next().unwrap_or_default();
            let name = fold(name.split(" (").next().unwrap_or_default());
            !name.is_empty() && answer.contains(&format!(" {name} "))
        };
        let ends = |route: &&&Value| {
            said(&route["origin_terminal_name"]) && said(&route["destination_terminal_name"])
        };
        let mut best: Option<(&Value, f64)> = None;
        for route in &routes {
            if let Some(profit) = made(route)
                && best.is_none_or(|(_, most)| profit > most)
            {
                best = Some((route, profit));
            }
        }
        let best = best.map(|(route, _)| route);
        let Some(route) = routes
            .iter()
            .find(ends)
            .copied()
            .or(best)
            .or(routes.first().copied())
        else {
            return;
        };
        let run = load(route).zip(made(route));
        self.card.name = clean(&text(&route["commodity_name"]));
        let (origin, destination) = (
            terminal(&text(&route["origin_terminal_name"])),
            terminal(&text(&route["destination_terminal_name"])),
        );
        if let Some(((load, _), profit)) = run {
            self.describe(&["trade run".to_owned()], text(&hold["ship"]));
            self.card.figures.push(Figure {
                value: num(profit),
                label: "Profit".to_owned(),
                detail: format!("aUEC a run, {} SCU", num(load)),
                tone: Tone::Price,
                estimated: false,
            });
        } else {
            self.describe(&["trade route".to_owned()], String::new());
            if let Some(profit) = number(&route["profit"]) {
                let load = number(&route["scu_origin"]).zip(number(&route["scu_destination"]));
                let load = load.map(|(from, to)| format!(" for {} SCU", num(from.min(to))));
                self.card.figures.push(Figure {
                    value: num(profit),
                    label: "Profit".to_owned(),
                    detail: format!("aUEC{}", load.unwrap_or_default()),
                    tone: Tone::Price,
                    estimated: false,
                });
            }
        }
        for (label, price, place) in [
            ("Buy for", "price_origin", &origin),
            ("Sells for", "price_destination", &destination),
        ] {
            if let Some(price) = number(&route[price]) {
                self.row(
                    PRICES,
                    label,
                    format!("{} aUEC per SCU", num(price)),
                    place.clone(),
                );
                if let Some(row) = self.card.rows.last_mut() {
                    row.tone = Tone::Price;
                }
            }
        }
        let cost = match (run, prices(route)) {
            (Some(((load, _), _)), Some((buy, _))) => Some(load * buy),
            _ => number(&route["investment"]),
        };
        if let Some(cost) = cost {
            self.row(
                PRICES,
                "Money needed",
                format!("{} aUEC", num(cost)),
                String::new(),
            );
        }
        if let Some(((load, limit), _)) = run {
            let (from, to) = (
                at(&route["origin_terminal_name"]),
                at(&route["destination_terminal_name"]),
            );
            // What the same load makes at the prices these two terminals have had: their
            // mean, and the dearest buy with the cheapest sale.
            let now = prices(route).map(|(buy, sell)| load * (sell - buy));
            for (label, buy, sell) in [
                ("Mean profit", "price_buy_avg", "price_sell_avg"),
                ("Lowest profit", "price_buy_max", "price_sell_min"),
            ] {
                let Some((buy, sell)) = known(&from[buy]).zip(known(&to[sell])) else {
                    continue;
                };
                let profit = load * (sell - buy);
                if now.is_some_and(|now| num(now) != num(profit)) {
                    let detail = format!("Buy {}, sell {} per SCU", num(buy), num(sell));
                    self.row(PRICES, label, format!("{} aUEC", num(profit)), detail);
                    if let Some(row) = self.card.rows.last_mut() {
                        row.tone = Tone::Price;
                    }
                }
            }
            let full = capacity.unwrap_or(load);
            let (value, detail) = match limit {
                "stock" => (
                    format!("{} of {} SCU", num(load), num(full)),
                    format!("All {origin} has"),
                ),
                "demand" => (
                    format!("{} of {} SCU", num(load), num(full)),
                    format!("All {destination} takes"),
                ),
                "money" => (
                    format!("{} of {} SCU", num(load), num(full)),
                    format!("What {} aUEC buys", num(budget.unwrap_or_default())),
                ),
                _ => (format!("{} SCU", num(load)), "A full hold".to_owned()),
            };
            self.row(STATS, "Load", value, clean(&detail));
            // How old the two prices are: an old one is no promise.
            for row in [from, to] {
                let updated = date_of(&row["date_modified"]);
                if !updated.is_empty() {
                    self.stale |= is_old(&updated);
                    self.days.push(updated);
                }
            }
            let ranged = self.card.rows.iter().any(|row| row.label == "Mean profit");
            if ranged {
                self.card.notes.push(
                    "Profit is at the last prices reported; prices move with stock, so expect nearer the mean."
                        .to_owned(),
                );
            }
            // The trip looked up with it: the last drive it was timed for.
            let trip = s.fact(Fact::Trip);
            if let Some(seconds) = number(&trip["quantum"]["seconds"]) {
                let (from, to) = (text(&trip["from"]["name"]), text(&trip["to"]["name"]));
                self.row(
                    STATS,
                    "Quantum time, est.",
                    duration(seconds),
                    clean(&format!("{from} to {to}")),
                );
                self.card.notes.push(
                    "Quantum time is an estimate: top speed and spool, no routing around planets."
                        .to_owned(),
                );
            }
            self.card.notes.push(
                "One load: what the hold fits, the origin has and the destination takes."
                    .to_owned(),
            );
        }
        self.card.prices.get_or_insert_default();
    }

    /// A ship's hold: its SCU, and a line for each of its grids.
    fn hold(&mut self, s: &Subject) {
        let hold = s.fact(Fact::Hold);
        let grids = dicts(&hold["grids"]);
        let count = |grid: &Value| number(&grid["count"]).unwrap_or(1.0);
        let all: f64 = grids.iter().map(|grid| count(grid)).sum();
        let counted = |count: f64| {
            let what = if count == 1.0 { "grid" } else { "grids" };
            format!("{} {what}", num(count))
        };
        let aside = if grids.is_empty() {
            String::new()
        } else {
            counted(all)
        };
        self.describe(&["cargo hold".to_owned()], aside);
        self.card.figures.push(Figure {
            value: format!("{} SCU", num(number(&hold["cargoScu"]).unwrap_or(0.0))),
            label: "cargo".to_owned(),
            ..Figure::default()
        });
        if grids.is_empty() {
            self.row(STATS, "Grids", "None".to_owned(), String::new());
        }
        for grid in grids.iter().take(ROWS_MAX) {
            let label = grid_name(&text(&grid["grid"]));
            // What one of it holds, where the server says: "8 × 384 SCU".
            let value = match (count(grid), number(&grid["scu"])) {
                (1.0, Some(scu)) => format!("{} SCU", num(scu)),
                (count, Some(scu)) => format!("{} × {} SCU", num(count), num(scu)),
                (count, None) => counted(count),
            };
            // The largest box its shape takes, which the server works out.
            let boxes = number(&grid["largestBoxScu"])
                .map_or_else(String::new, |scu| format!("Boxes up to {} SCU", num(scu)));
            self.row(STATS, &label, value, boxes);
        }
        // A full load put aboard by the terminal: the server's reading of the game's rules.
        let full = &hold["fullLoad"];
        if let Some(seconds) = number(&full["loadSeconds"]) {
            let count = number(&full["boxCount"]).map(|count| {
                let what = if count == 1.0 { "box" } else { "boxes" };
                format!("{} {what}", num(count))
            });
            let fee = number(&full["auec"]).map(|fee| format!("{} aUEC", num(fee)));
            let detail: Vec<String> = [count, fee].into_iter().flatten().collect();
            self.row(
                SOURCES,
                "Auto-load, est.",
                duration(seconds),
                detail.join(", "),
            );
            self.card.notes.push(
                "Auto-load is for a full hold in the largest boxes, by the game's rules: not checked in game."
                    .to_owned(),
            );
        }
        if grids.len() > ROWS_MAX {
            let more = grids.len() - ROWS_MAX;
            let what = if more == 1 { "kind" } else { "kinds" };
            self.card.notes.push(format!("{more} more {what} of grid."));
        }
    }

    /// The ships that hold at least so much, largest first, a line each.
    fn haulers(&mut self, s: &Subject) {
        let data = s.fact(Fact::Haulers);
        let ships = rows(&data["ships"]);
        let count = total(&data["ships"]).max(ships.len() as u64);
        self.describe(&["cargo ships".to_owned()], "Largest first".to_owned());
        self.card.figures.push(Figure {
            value: num(count as f64),
            label: if count == 1 { "ship" } else { "ships" }.to_owned(),
            ..Figure::default()
        });
        let mut shown = 0;
        for ship in ships.iter().take(ROWS_MAX) {
            if let Some(scu) = number(&ship["cargoScu"]) {
                let name = clean(&text(&ship["ship"]));
                self.row(STATS, &name, format!("{} SCU", num(scu)), String::new());
                shown += 1;
            }
        }
        let more = usize::try_from(count).unwrap_or(0).saturating_sub(shown);
        if more > 0 {
            let what = if more == 1 { "ship" } else { "ships" };
            self.card.notes.push(format!("{more} more {what}."));
        }
    }

    /// The signatures of rocks, each with what a cluster of them reads.
    fn rocks(&mut self, s: &Subject) {
        let rocks = dicts(s.fact(Fact::Rocks));
        let rock = |m: &Value| names(m["names"].as_array().into_iter().flatten().map(text), 2);
        let cluster = |each: f64, count: u32| num(each * f64::from(count));
        if let [only] = rocks[..]
            && let Some(each) = number(&only["signature"])
        {
            self.card.name = clean(&rock(only));
            self.card.tier = tier(&text(&only["tier"]));
            let how = match text(&only["kind"]) {
                kind if kind.is_empty() => String::new(),
                kind => format!("{kind} mining"),
            };
            self.describe(&["rock signature".to_owned(), how], String::new());
            self.card.figures.push(Figure {
                value: num(each),
                label: "Signature".to_owned(),
                detail: "one rock".to_owned(),
                ..Figure::default()
            });
            for count in 2..=CLUSTER {
                self.row(
                    STATS,
                    &format!("{count} rocks"),
                    cluster(each, count),
                    String::new(),
                );
            }
            let holds = only["holds"].as_array().into_iter().flatten().map(text);
            self.row(SOURCES, "Can hold", clean(&names(holds, 4)), String::new());
            return;
        }
        self.describe(&["rock signatures".to_owned()], "One rock".to_owned());
        const SHOWN: usize = 12;
        for found in rocks.iter().take(SHOWN) {
            let Some(each) = number(&found["signature"]) else {
                continue;
            };
            let more: Vec<String> = (2..=4).map(|count| cluster(each, count)).collect();
            let detail = format!("Clusters: {}", more.join(", "));
            self.row(STATS, &clean(&rock(found)), num(each), detail);
        }
        if rocks.len() > SHOWN {
            let note = format!("{} more rocks.", rocks.len() - SHOWN);
            self.card.notes.push(note);
        }
        self.card
            .notes
            .push("A cluster reads the sum: 2, 3 and 4 rocks beside each.".to_owned());
    }

    fn scan(&mut self, s: &Subject) {
        if s.facts.contains_key(&Fact::Rocks) {
            return self.rocks(s);
        }
        let scan = s.fact(Fact::Scan);
        let matches = dicts(&scan["matches"]);
        let rock = |m: &Value| names(m["names"].as_array().into_iter().flatten().map(text), 2);
        let count = |m: &Value| match number(&m["rocks"]) {
            Some(1.0) => "1 rock".to_owned(),
            Some(rocks) => format!("{} rocks", num(rocks)),
            None => String::new(),
        };
        let signature = number(&scan["signature"]).map(num).unwrap_or_default();
        let exact = matches.iter().all(|m| m["off"].is_null());
        if let ([only], true) = (&matches[..], exact) {
            self.card.name = clean(&rock(only));
            self.card.tier = tier(&text(&only["tier"]));
            let how = match text(&only["kind"]) {
                kind if kind.is_empty() => String::new(),
                kind => format!("{kind} mining"),
            };
            self.describe(&["scanned rock".to_owned(), how], count(only));
            self.card.figures.push(Figure {
                value: signature,
                label: "Signature".to_owned(),
                detail: match (number(&only["rocks"]), number(&only["signature"])) {
                    (Some(rocks), Some(each)) if rocks > 1.0 => {
                        format!("{} rocks of {}", num(rocks), num(each))
                    }
                    _ => "one rock".to_owned(),
                },
                ..Figure::default()
            });
            let holds = only["holds"].as_array().into_iter().flatten().map(text);
            self.row(STATS, "Can hold", clean(&names(holds, 4)), String::new());
            return;
        }
        self.describe(&["mining scan".to_owned()], String::new());
        for found in matches.iter().take(5) {
            let mut detail = count(found);
            if let Some(off) = number(&found["off"]) {
                detail = format!("{detail}, off by {}", num(off.abs()));
            }
            self.row(
                STATS,
                &clean(&rock(found)),
                num(number(&found["signature"]).unwrap_or(0.0)),
                detail,
            );
        }
        if !exact {
            self.card
                .notes
                .push("Nothing reads exactly that: these are the closest.".to_owned());
        }
    }

    fn comparison(&mut self, s: &Subject) {
        type Show = fn(f64) -> String;
        use Way::{Less, More, Neither};
        // What `compare` calls it, what the card does, and what `item`'s `crafted` does.
        const FIELDS: [(&str, &str, Show, Way, &str); 24] = [
            ("dps", "DPS", num, More, "dps"),
            ("sustainedDps", "Sustained DPS", num, More, "sustainedDps"),
            ("alpha", "Damage per shot", num, More, "alpha"),
            ("fireRate", "Fire rate", num, More, "fireRate"),
            ("range", "Range", metres, More, "range"),
            ("ammoCapacity", "Shots", num, More, "ammoCapacity"),
            ("totals.weaponDps", "Gun DPS", num, More, ""),
            ("totals.shieldHealth", "Shield", num, More, ""),
            ("stats.MaxShieldHealth", "Shield", num, More, "shieldHealth"),
            (
                "stats.MaxShieldRegen",
                "Regeneration",
                num,
                More,
                "shieldRegen",
            ),
            (
                "stats.coolantOutput",
                "Coolant output",
                num,
                More,
                "coolantOutput",
            ),
            (
                "stats.powerOutput",
                "Power output",
                num,
                More,
                "powerOutput",
            ),
            (
                "stats.driveSpeed",
                "Top speed, km/s",
                |n| num(n / 1000.0),
                More,
                "driveSpeed",
            ),
            ("stats.spoolUpTime", "Spool up, s", num, Less, ""),
            ("hull.health", "Hull", num, More, ""),
            ("totals.cargoScu", "Cargo, SCU", num, More, ""),
            ("totals.missiles", "Missiles", num, More, ""),
            ("crewSize", "Crew", num, Neither, ""),
            ("flight.scmSpeed", "Speed, m/s", num, More, ""),
            ("flight.maxSpeed", "Top speed, m/s", num, More, ""),
            (
                "resistances.physical.multiplier",
                "Damage taken",
                percent,
                Less,
                "damageTaken:physical",
            ),
            ("temperatureMin", "Coldest, °C", num, Less, "temperatureMin"),
            ("temperatureMax", "Hottest, °C", num, More, "temperatureMax"),
            ("mass", "Mass, kg", num, Neither, ""),
        ];
        let data = s.fact(Fact::Compared);
        // As `compare` has them, which is the order of its numbers.
        let items = match dicts(&data["items"]) {
            items if items.is_empty() => s.parts.iter().map(Subject::identity).collect(),
            items => items,
        };
        let columns = items.len().min(COLUMNS_MAX);
        let parts: Vec<Option<&Subject>> = items[..columns].iter().map(|i| s.part(i)).collect();
        self.card.columns = brief(items[..columns].iter().map(|i| clean(&short(i))).collect());
        self.card.name = clean(
            &items
                .iter()
                .map(|i| short(i))
                .collect::<Vec<_>>()
                .join(" vs "),
        );
        self.describe(&["side by side".to_owned()], String::new());
        if items.len() > COLUMNS_MAX {
            let more = items.len() - COLUMNS_MAX;
            self.card.notes.push(format!("{more} more compared."));
        }
        // What `item` says of each: the same numbers, and what crafting makes of them.
        let record = |part: &Subject| {
            let stats = &part.fact(Fact::Item)["stats"];
            match &stats["record"] {
                Value::Null => stats.clone(),
                record => record.clone(),
            }
        };
        let records: Vec<Value> = parts
            .iter()
            .map(|p| p.map_or(Value::Null, record))
            .collect();
        let listed = rows(&data["rows"]);
        let of = |field: &str| -> Vec<Option<f64>> {
            let row = listed.iter().find(|row| row["field"] == field);
            let own = |column: usize| number(at(&records[column], field));
            let one =
                |column: usize| row.map_or_else(|| own(column), |r| number(&r["values"][column]));
            (0..columns).map(one).collect()
        };
        let mut crafts = false;
        for (field, label, show, way, crafted) in FIELDS {
            let numbers = of(field);
            if numbers.iter().all(Option::is_none) {
                continue;
            }
            if field == "sustainedDps" && numbers == of("dps") {
                continue; // nothing here overheats
            }
            let values: Vec<String> = numbers
                .iter()
                .map(|n| n.map_or_else(String::new, show))
                .collect();
            let best = |column: usize| {
                let made = &parts[column]?.fact(Fact::Item)["crafted"];
                crafted_best(made, crafted).filter(|_| !crafted.is_empty())
            };
            let made: Vec<Option<(f64, bool)>> = (0..columns)
                .map(|c| best(c).filter(|(best, _)| show(*best) != values[c]))
                .collect();
            let listed_row = listed.iter().any(|row| row["field"] == field);
            let same = values.iter().all(|value| *value == values[0]);
            if same && !listed_row && made.iter().all(Option::is_none) {
                continue; // `compare` leaves out what does not differ, too
            }
            let mut row = Row {
                group: STATS.to_owned(),
                label: label.to_owned(),
                best: lead(&numbers, &values, way),
                values,
                ..Row::default()
            };
            if made.iter().any(Option::is_some) {
                crafts = true;
                let about = |estimated: bool| if estimated { "~" } else { "" };
                row.to_values = made
                    .iter()
                    .map(|m| {
                        m.map_or_else(String::new, |(n, est)| format!("{}{}", about(est), show(n)))
                    })
                    .collect();
                row.estimated = made.iter().flatten().any(|(_, estimated)| *estimated);
                // One that crafting does not change stays what it is.
                let ends: Vec<Option<f64>> = (0..columns)
                    .map(|c| made[c].map(|(n, _)| n).or(numbers[c]))
                    .collect();
                let shown: Vec<String> = ends
                    .iter()
                    .map(|n| n.map_or_else(String::new, show))
                    .collect();
                row.best_to = lead(&ends, &shown, way);
            }
            self.card.rows.push(row);
        }
        if crafts {
            self.card
                .notes
                .push("After the arrow: crafted from the best materials.".to_owned());
        }
        self.card.rows.truncate(ROWS_MAX - 1);
        self.costs(&parts);
    }

    /// What each of the things compared costs in a shop, where it is known.
    fn costs(&mut self, parts: &[Option<&Subject>]) {
        let cheapest = |part: &Subject| {
            let sold = [
                &part.fact(Fact::Shops)["shops"]["rows"],
                &part.fact(Fact::Vehicle)["buy"]["shops"],
            ];
            let mut offers: Vec<Offer> = sold
                .into_iter()
                .flat_map(dicts)
                .filter_map(shop_offer)
                .collect();
            offers.sort_by(|a, b| a.price.total_cmp(&b.price));
            let fresh = offers.iter().position(|offer| !offer.stale).unwrap_or(0);
            offers.into_iter().nth(fresh)
        };
        let offers: Vec<Option<Offer>> = parts.iter().map(|p| p.and_then(cheapest)).collect();
        if offers.iter().all(Option::is_none) {
            return;
        }
        let prices: Vec<Option<f64>> = offers.iter().map(|o| o.as_ref().map(|o| o.price)).collect();
        let values: Vec<String> = offers
            .iter()
            .map(|offer| match offer {
                Some(offer) if offer.stale => format!("{}*", num(offer.price)),
                Some(offer) => num(offer.price),
                None => String::new(),
            })
            .collect();
        // Without the mark: an old price as low as another is no better or worse than it.
        let plain: Vec<String> = prices
            .iter()
            .map(|price| price.map_or_else(String::new, num))
            .collect();
        if offers.iter().flatten().any(|offer| offer.stale) {
            self.card.notes.push("* An old price.".to_owned());
        }
        for offer in offers.iter().flatten() {
            self.stale |= offer.stale;
            self.days
                .extend(Some(offer.updated.clone()).filter(|day| !day.is_empty()));
        }
        self.card.rows.push(Row {
            group: PRICES.to_owned(),
            label: "Buy for, aUEC".to_owned(),
            tone: Tone::Price,
            best: lead(&prices, &plain, Way::Less),
            values,
            ..Row::default()
        });
    }

    /// What it is crafted from, slot by slot, and what that changes.
    fn recipe(&mut self, s: &Subject) {
        self.rarity(s);
        self.describe(&["crafting recipe".to_owned()], String::new());
        let crafted = self.crafted.clone();
        for slot in dicts(&crafted["materials"]) {
            let part = text(&slot["slot"]);
            let materials: Vec<String> = slot["materials"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|material| tidy(&text(material)))
                .collect();
            let changes = dicts(&crafted["properties"])
                .into_iter()
                .filter(|property| {
                    let slots = property["slots"].as_array();
                    slots.is_some_and(|slots| slots.iter().any(|slot| text(slot) == part))
                });
            let changes = names(changes.map(|p| text(&p["name"]).to_lowercase()), 2);
            let mut detail = Vec::new();
            if !changes.is_empty() {
                detail.push(format!("Changes {changes}"));
            }
            let quality = &slot["quality"];
            if let Some((low, high)) = number(&quality[0]).zip(number(&quality[1])) {
                detail.push(format!("Quality {} to {}", num(low), num(high)));
            }
            // Where the first of them is mined: most common first.
            let mined = materials
                .first()
                .and_then(|name| s.parts.iter().find(|p| fold(&p.name) == fold(name)));
            if let Some(mined) = mined.map(|part| part.fact(Fact::Mined)) {
                let belts = rows(&mined["belts"]);
                let bodies = belts.iter().map(|belt| text(&belt["body"]));
                let bodies = page_of(bodies, 3, whole(&mined["belts"]));
                let how = belts.first().map(|belt| text(&belt["kind"]));
                if !bodies.is_empty() {
                    let how = how.filter(|how| !how.is_empty());
                    let how = how.map_or_else(
                        || "Mined".to_owned(),
                        |how| capital(&format!("{how} mined")),
                    );
                    detail.push(format!("{how} on {bodies}"));
                }
            }
            let label = if part.is_empty() { "Material" } else { &part };
            self.row(
                SOURCES,
                &clean(label),
                names(materials.into_iter(), 3),
                clean(&detail.join(". ")),
            );
        }
        // What the best materials make of it.
        type Show = fn(f64) -> String;
        const STATS_SHOWN: [(&str, &str, Show); 11] = [
            ("dps", "DPS", num),
            ("alpha", "Damage per shot", num),
            ("fireRate", "Fire rate", num),
            ("shieldHealth", "Shield", num),
            ("shieldRegen", "Regeneration", num),
            ("coolantOutput", "Coolant output", num),
            ("powerOutput", "Power output", num),
            ("driveSpeed", "Top speed", |n| {
                format!("{} km/s", num(n / 1000.0))
            }),
            ("damageTaken:physical", "Damage taken", percent),
            ("damageTaken:stun", "Stun taken", percent),
            ("health", "Health", num),
        ];
        let base =
            |stat: &str| crafted_stat(&crafted, stat).map_or(Value::Null, |s| s["base"].clone());
        for (stat, label, show) in STATS_SHOWN {
            self.stat(label, &base(stat), stat, show);
        }
        self.temperature(&base("temperatureMin"), &base("temperatureMax"));
        self.loot_blueprint(s);
    }

    /// The boxes and racks it is looted from, best odds first, each with where they stand.
    fn loot_table(&mut self, s: &Subject) {
        self.rarity(s);
        self.describe(&["where to loot it".to_owned()], String::new());
        let found = s.fact(Fact::Found);
        // Many places have the same box at the same odds: the box is what matters.
        let mut boxes: Vec<(String, String, Vec<String>)> = Vec::new();
        for area in rows(&found["areas"]) {
            let fixed = area["kind"] == "fixed";
            let (size, holds) = (text(&area["size"]), text(&area["contents"]));
            let sort = if fixed {
                let rack = text(&area["container"]).contains("rack");
                if rack { "Weapon rack" } else { "Fixed spot" }.to_owned()
            } else if holds.is_empty() {
                text(&area["container"])
            } else {
                let holds = holds.strip_suffix('s').unwrap_or(&holds).to_lowercase();
                capital(&format!("{size} {holds} boxes").trim().to_lowercase())
            };
            let odds = number(&area["oddsPerBox"]);
            let odds = odds.map_or_else(String::new, |o| format!("about {}", percent(o)));
            let place = match text(&area["place"]) {
                place if place.is_empty() => loot_area(&text(&area["area"])),
                place => place,
            };
            match boxes
                .iter_mut()
                .find(|known| known.0 == sort && known.1 == odds)
            {
                Some(known) => known.2.push(place),
                None => boxes.push((sort, odds, vec![place])),
            }
        }
        // Of a page of the areas, any box may stand in more places than it shows.
        let whole = whole(&found["areas"]);
        for (sort, odds, places) in boxes.into_iter().take(6) {
            let places = page_of(places.into_iter(), 3, whole);
            self.row(SOURCES, &clean(&sort), odds, clean(&places));
        }
        if !self.card.rows.is_empty() {
            self.card
                .notes
                .push("Odds are for each box opened.".to_owned());
        }
        let carried = dicts(&found["carriedBy"]);
        let groups = names(carried.iter().map(|group| text(&group["group"])), 3);
        self.row(SOURCES, "Carried by", clean(&groups), String::new());
        self.loot_blueprint(s);
    }

    /// "blueprint from Clear the Board", or "blueprint from A, B, C +11": the first two that
    /// have a name players know and how many more. A class name
    /// (`CFP_Pyro_RegionB_..._MultiSabotage`) is one of the more.
    fn loot_blueprint(&mut self, s: &Subject) {
        let ways = dicts(&s.fact(Fact::Obtain)["rows"]);
        let Some(from) = ways.iter().find(|way| way["method"] == "craft") else {
            return;
        };
        let detail = text(&from["detail"]);
        let Some(givers) = detail.strip_prefix("blueprint from ") else {
            return;
        };
        let (givers, mut more) = match givers.rsplit_once(" +") {
            Some((list, count)) if count.parse::<usize>().is_ok() => {
                (list, count.parse().unwrap_or(0))
            }
            _ => (givers, 0),
        };
        let mut named = Vec::new();
        for giver in givers.split(", ").map(clean).filter(|g| !g.is_empty()) {
            if (giver.contains('_') && !giver.contains(' ')) || named.len() == 2 {
                more += 1;
            } else {
                named.push(giver);
            }
        }
        let mut value = named.join(", ");
        if more > 0 && !value.is_empty() {
            value = format!("{value} and {more} more");
        }
        self.row(SOURCES, "Blueprint", clean(&value), String::new());
    }

    /// The contracts that give its blueprint, in the words of the StarOrg Codex app: one that
    /// always gives this one is "Guaranteed", one that always gives one of a pool of N "Pool,
    /// 1 of N", one that may give none "Chance N%". The odds for this one are the contract's
    /// chance times its share of the pool, where the data has both; best first. Contracts of
    /// one title that give it alike are one line, with how many missions they are.
    fn blueprint(&mut self, s: &Subject) {
        self.rarity(s);
        self.describe(
            &["contracts that give the blueprint".to_owned()],
            String::new(),
        );
        let wanted = fold(&s.name);
        // Title, how it is given, the odds for this one, how many missions.
        let mut lines: Vec<(String, String, Option<f64>, usize)> = Vec::new();
        let mut missions = 0;
        for pool in rows(&s.fact(Fact::Pools)["pools"]) {
            let mut own = dicts(&pool["blueprints"]).into_iter();
            let Some(own) = own.find(|blueprint| fold(&text(&blueprint["name"])) == wanted) else {
                continue;
            };
            let share = number(&own["share"]);
            let given = dicts(&pool["awardedBy"]);
            let count = pool["awardedByCount"].as_u64();
            missions += count.map_or(given.len(), |n| usize::try_from(n).unwrap_or(0));
            let size = number(&pool["blueprintCount"]);
            let alone = size == Some(1.0) || share == Some(1.0);
            let of = size.filter(|n| *n > 1.0);
            for contract in given {
                let Some(chance) = number(&contract["chance"]) else {
                    continue;
                };
                let title = match clean(&text(&contract["mission"])) {
                    title if title.is_empty() => tidy(&text(&contract["contract"])),
                    title => title,
                };
                let how = match (chance >= 1.0, of) {
                    (true, _) if alone => "Guaranteed".to_owned(),
                    (true, Some(of)) => format!("Pool, 1 of {}", num(of)),
                    (true, None) => "Pool".to_owned(),
                    (false, Some(of)) => {
                        format!("Chance {}, of a pool of {}", percent(chance), num(of))
                    }
                    (false, None) => format!("Chance {}", percent(chance)),
                };
                let odds = share.map(|share| chance * share);
                let shown = |odds: Option<f64>| odds.map(percent);
                let same = |line: &&mut (String, String, Option<f64>, usize)| {
                    line.0 == title && line.1 == how && shown(line.2) == shown(odds)
                };
                match lines.iter_mut().find(same) {
                    Some(known) => known.3 += 1,
                    None => lines.push((title, how, odds, 1)),
                }
            }
        }
        let best = |odds: Option<f64>| odds.unwrap_or(-1.0);
        lines.sort_by(|a, b| best(b.2).total_cmp(&best(a.2)));
        let mut shown = 0;
        let mut odds_shown = false;
        for (title, how, odds, count) in lines.into_iter().take(ROWS_MAX) {
            // A sure thing needs no odds.
            let odds = odds
                .filter(|odds| *odds < 1.0)
                .map(|odds| format!("{} for this one", percent(odds)));
            odds_shown |= odds.is_some();
            let several = (count > 1).then(|| format!("{count} missions"));
            let detail = odds
                .into_iter()
                .chain(several)
                .collect::<Vec<_>>()
                .join(", ");
            self.row(SOURCES, &title, how, detail);
            shown += count;
        }
        if odds_shown {
            self.card
                .notes
                .push("Odds are for each mission finished.".to_owned());
        }
        // Of a page of the pools, the missions counted are not all there are.
        if !whole(&s.fact(Fact::Pools)["pools"]) {
            self.card
                .notes
                .push("Only a page of the pools was looked up; more pools may give it.".to_owned());
        } else if missions > shown {
            let more = missions - shown;
            let what = if more == 1 { "mission" } else { "missions" };
            self.card.notes.push(format!("{more} more {what} give it."));
        }
    }

    /// A faction's ranks. The answer says which one the player has, and may give a number it
    /// read off the screen: the one thing on any card that is the model's, and marked so.
    fn standing(&mut self, s: &Subject) {
        let scope = s.fact(Fact::Standing);
        // Those the game shows: the rest have no names yet.
        let ranks: Vec<(String, f64)> = dicts(&scope["ranks"])
            .into_iter()
            .filter_map(|rank| Some((text(&rank["rank"]), number(&rank["rep"])?)))
            .filter(|(name, _)| !name.is_empty() && !name.contains('_'))
            .collect();
        self.describe(&["reputation".to_owned()], String::new());
        // Where the answer names each rank. "Contractor" in "Sr. Contractor" is not named.
        let folded: Vec<String> = ranks.iter().map(|(name, _)| fold(name)).collect();
        let said = said_whole(&self.answer, &folded);
        // The rank held is the one named; of several, there is no telling.
        let named: Vec<usize> = (0..ranks.len()).filter(|&at| said[at]).collect();
        let held = match named[..] {
            [one] => Some(one),
            _ => None,
        };
        let next = held.and_then(|at| ranks.get(at + 1));
        // The one number between where this rank starts and where the next one does, said as a
        // standing and not as a payout, a share or what is missing.
        let estimate = held.zip(next).and_then(|(at, next)| {
            let said = numbers(&self.said);
            let inside: Vec<(f64, Option<bool>)> = said
                .iter()
                .filter(|(n, _, _)| *n > ranks[at].1 && *n < next.1)
                .map(|&(n, from, end)| (n, standing_said(&self.said[..from], &self.said[end..])))
                .collect();
            let (first, _) = *inside.first()?;
            let one = inside.iter().all(|(n, _)| *n == first);
            let as_standing = inside.iter().any(|(_, how)| *how == Some(true));
            let other = inside.iter().any(|(_, how)| *how == Some(false));
            (one && as_standing && !other).then_some(first)
        });
        let per = &scope["repPerContract"];
        let each = number(&per["min"]).zip(number(&per["max"]));
        if let Some((rep, next)) = estimate.zip(next) {
            self.card.figures.push(Figure {
                value: num(rep),
                label: "your rep, est.".to_owned(),
                estimated: true,
                ..Figure::default()
            });
            self.card.figures.push(Figure {
                value: num(next.1 - rep),
                label: format!("to {}", next.0),
                ..Figure::default()
            });
            self.card
                .notes
                .push("Your rep is read off the screen, not game data.".to_owned());
        } else if let Some(next) = next {
            self.card.figures.push(Figure {
                value: num(next.1),
                label: format!("for {}", next.0),
                ..Figure::default()
            });
        }
        // The ranks around the one held; from the first when none is.
        let from = held.map_or(0, |at| at.saturating_sub(2));
        for (at, (name, rep)) in ranks.iter().enumerate().skip(from).take(7) {
            self.card.rows.push(Row {
                group: STATS.to_owned(),
                label: clean(name),
                value: num(*rep),
                detail: if held == Some(at) {
                    "Your rank".to_owned()
                } else {
                    String::new()
                },
                tone: if held == Some(at) {
                    Tone::Better
                } else {
                    Tone::Plain
                },
                ..Row::default()
            });
        }
        if let Some((least, most)) = each.filter(|(least, most)| *least > 0.0 && *most >= *least) {
            let count = number(&per["contracts"]);
            let of = count.map_or_else(String::new, |n| format!("{} contracts give it", num(n)));
            self.row(
                SOURCES,
                "Per contract",
                format!("{} to {}", num(least), num(most)),
                of,
            );
            if let Some((rep, next)) = estimate.zip(next) {
                let need = next.1 - rep;
                let (few, many) = ((need / most).ceil(), (need / least).ceil());
                let value = if few == many {
                    num(few)
                } else {
                    format!("{} to {}", num(few), num(many))
                };
                self.row(SOURCES, "Contracts to go", value, format!("to {}", next.0));
            }
        }
    }

    /// What a terminal pays for each commodity, and what it asks.
    fn terminal(&mut self, s: &Subject) {
        let data = s.fact(Fact::Prices);
        let list = rows(&data["prices"]);
        let at = list.first().map_or_else(String::new, |row| {
            names(
                [&row["planet_name"], &row["star_system_name"]]
                    .into_iter()
                    .map(text),
                2,
            )
        });
        self.describe(&["trade terminal, aUEC per SCU".to_owned()], at);
        self.card.columns = vec!["You get".to_owned(), "You pay".to_owned()];
        let price = |row: &Value, field: &str| number(&row[field]).filter(|price| *price > 0.0);
        let mut sold: Vec<&Value> = list
            .iter()
            .copied()
            .filter(|r| price(r, "price_sell").is_some())
            .collect();
        sold.sort_by(|a, b| {
            price(b, "price_sell")
                .unwrap_or(0.0)
                .total_cmp(&price(a, "price_sell").unwrap_or(0.0))
        });
        let mut bought: Vec<&Value> = list
            .iter()
            .copied()
            .filter(|r| price(r, "price_sell").is_none() && price(r, "price_buy").is_some())
            .collect();
        bought.sort_by(|a, b| {
            price(b, "price_buy")
                .unwrap_or(0.0)
                .total_cmp(&price(a, "price_buy").unwrap_or(0.0))
        });
        // Something of both, when there is both; only what is shown has a say in the notes.
        let most = ROWS_MAX - bought.len().min(4);
        let room = ROWS_MAX - sold.len().min(most);
        let mut old = false;
        for (group, row) in sold
            .iter()
            .take(most)
            .map(|r| (STATS, r))
            .chain(bought.iter().take(room).map(|r| (PRICES, r)))
        {
            let updated = date_of(&row["date_modified"]);
            let stale = is_old(&updated);
            old |= stale;
            self.stale |= stale;
            self.days
                .extend(Some(updated).filter(|day| !day.is_empty()));
            let mark = if stale { "*" } else { "" };
            let show = |field: &str| {
                price(row, field).map_or_else(String::new, |p| format!("{}{mark}", num(p)))
            };
            self.card.rows.push(Row {
                group: group.to_owned(),
                label: clean(&text(&row["commodity_name"])),
                tone: Tone::Price,
                values: vec![show("price_sell"), show("price_buy")],
                ..Row::default()
            });
        }
        if old {
            self.card.notes.push("* An old price.".to_owned());
        }
        let total = usize::try_from(total(&data["prices"])).unwrap_or(0);
        let shown = self.card.rows.len().min(ROWS_MAX);
        if total > shown {
            self.card
                .notes
                .push(format!("{} more traded here.", total - shown));
        }
        self.card.prices.get_or_insert_default();
    }

    /// What the shops at a place sell: what the answer names first, then one shop's wares
    /// cheapest first, or the shops with how much each has. Of a place too wide for that, the
    /// places in it that have shops.
    fn stock(&mut self, s: &Subject) {
        let data = s.fact(Fact::Stock);
        let shops = rows(&data["terminals"]);
        let several = shops.len() > 1;
        let location = shops.first().map(|shop| text(&shop["location"]));
        let parts: Vec<String> = location
            .iter()
            .flat_map(|l| l.split(", ").map(str::to_owned))
            .collect();
        // "Yela, Stanton" beside "Grim HEX"
        let around = [parts.get(1), parts.last().filter(|_| parts.len() > 1)];
        let around = unique(around.into_iter().flatten().cloned());
        let sort = match (shops.len(), several) {
            (0, _) => "places with shops",
            (_, true) => "shops",
            _ => "shop",
        };
        self.describe(&[sort.to_owned()], around.join(", "));
        let wares = |shop: &&Value| -> Vec<(String, Offer)> {
            let at = if several {
                terminal(&text(&shop["terminal"]))
            } else {
                String::new()
            };
            let items = dicts(&shop["items"]).into_iter().filter_map(|item| {
                let updated = text(&item["updated"]);
                let offer = Offer {
                    price: number(&item["price_buy"]).filter(|p| *p > 0.0)?,
                    place: at.clone(),
                    stale: item["stale"].as_bool().unwrap_or_else(|| is_old(&updated)),
                    updated,
                    ..Offer::default()
                };
                Some((clean(&text(&item["name"])), offer))
            });
            items.collect()
        };
        // "MedPen" is "MedPen (Hemozal)"; the cheapest shop of those that have it.
        let answer = format!(" {} ", self.answer);
        let bare = |name: &str| fold(name.split(" (").next().unwrap_or_default());
        let mut named: Vec<(String, Offer)> = Vec::new();
        for (name, offer) in shops.iter().flat_map(wares) {
            let said = bare(&name);
            if said.is_empty() || !answer.contains(&format!(" {said} ")) {
                continue;
            }
            match named.iter_mut().find(|(known, _)| bare(known) == said) {
                Some(known) if known.1.price > offer.price => *known = (name, offer),
                Some(_) => {}
                None => named.push((name, offer)),
            }
        }
        // "Adiva Jacket" is part of "Adiva Jacket Aqua", which was the one named.
        let all: Vec<String> = named.iter().map(|(name, _)| bare(name)).collect();
        named.retain(|(name, _)| {
            let said = format!(" {} ", bare(name));
            !all.iter()
                .any(|other| *other != said.trim() && format!(" {other} ").contains(&said))
        });
        named.sort_by(|a, b| a.1.price.total_cmp(&b.1.price));
        // What is named leaves room for some of the list after it.
        let list = match shops.len() {
            1 => dicts(&shops[0]["items"]).len(),
            0 => dicts(&data["places"]).len(),
            several => several,
        };
        named.truncate(ROWS_MAX - list.min(4));
        let shown: Vec<String> = named.iter().map(|(name, _)| name.clone()).collect();
        for (name, offer) in named {
            self.price(&name, "aUEC", &offer, false);
        }
        if let [shop] = shops[..] {
            let mut rest: Vec<(String, Offer)> = wares(&shop)
                .into_iter()
                .filter(|(name, _)| !shown.contains(name))
                .collect();
            rest.sort_by(|a, b| a.1.price.total_cmp(&b.1.price));
            let room = ROWS_MAX.saturating_sub(self.card.rows.len());
            for (name, offer) in rest.into_iter().take(room) {
                self.price(&name, "aUEC", &offer, false);
            }
            let count = shop["itemCount"].as_u64().unwrap_or(0);
            let more = usize::try_from(count).unwrap_or(0);
            let more = more.saturating_sub(self.card.rows.len().min(ROWS_MAX));
            if more > 0 {
                self.card.notes.push(format!("{more} more sold here."));
            }
        } else if several {
            if let Some(count) = number(&data["terminals"]["total"]) {
                self.card.figures.push(Figure {
                    value: num(count),
                    label: "shops".to_owned(),
                    ..Figure::default()
                });
            }
            let mut by_size = shops.clone();
            by_size.sort_by_key(|shop| std::cmp::Reverse(shop["itemCount"].as_u64().unwrap_or(0)));
            let room = ROWS_MAX.saturating_sub(self.card.rows.len());
            let count = usize::try_from(total(&data["terminals"])).unwrap_or(0);
            let more = count.max(shops.len()).saturating_sub(room.min(shops.len()));
            if more > 0 {
                let what = if more == 1 { "shop" } else { "shops" };
                self.card.notes.push(format!("{more} more {what} here."));
            }
            for shop in by_size.into_iter().take(room) {
                let count = number(&shop["itemCount"]).unwrap_or(0.0);
                let items = if count == 1.0 { "item" } else { "items" };
                let name = terminal(&text(&shop["terminal"]));
                self.row(
                    SOURCES,
                    &name,
                    format!("{} {items}", num(count)),
                    String::new(),
                );
            }
        } else {
            let places = dicts(&data["places"]);
            let room = ROWS_MAX.saturating_sub(self.card.rows.len());
            let count = usize::try_from(data["placeCount"].as_u64().unwrap_or(0)).unwrap_or(0);
            let more = count
                .max(places.len())
                .saturating_sub(room.min(places.len()));
            if more > 0 {
                let what = if more == 1 { "place" } else { "places" };
                self.card
                    .notes
                    .push(format!("{more} more {what} with shops."));
            }
            for place in places.into_iter().take(room) {
                let location = text(&place["location"]);
                let site = location.split(", ").next().unwrap_or_default();
                let count = |field: &str, one: &str, many: &str| {
                    number(&place[field]).map_or_else(String::new, |n| {
                        format!("{} {}", num(n), if n == 1.0 { one } else { many })
                    })
                };
                let items = count("items", "item", "items");
                self.row(
                    SOURCES,
                    &clean(site),
                    items,
                    count("terminals", "shop", "shops"),
                );
            }
        }
    }

    /// One quantum trip: how far, and how long with each drive it was timed for, side by side
    /// when there are several.
    fn trip(&mut self, s: &Subject) {
        use Way::{Less, More};
        // What `travel` calls it, the line, its unit, and which way is better.
        const FIELDS: [(&str, &str, &str, Way); 3] = [
            ("speedKmS", "Top speed", "km/s", More),
            ("spoolSeconds", "Spool up", "s", Less),
            ("cooldownSeconds", "Cooldown", "s", Less),
        ];
        let data = s.fact(Fact::Trip);
        let drives = dicts(&data["drives"]);
        let drives = &drives[drives.len().saturating_sub(COLUMNS_MAX)..];
        self.describe(&["quantum travel".to_owned()], text(&data["to"]["system"]));
        let time = |drive: &Value| number(&drive["seconds"]);
        if let [drive] = drives {
            self.card.figures.extend(time(drive).map(|seconds| Figure {
                value: duration(seconds),
                label: "quantum time, est.".to_owned(),
                estimated: true,
                ..Figure::default()
            }));
        }
        if let Some(km) = number(&data["distance"]["km"]) {
            self.card.figures.push(Figure {
                value: distance(km),
                label: "distance".to_owned(),
                ..Figure::default()
            });
        }
        if let [drive] = drives {
            self.row(STATS, "Ship", clean(&text(&drive["ship"])), String::new());
            self.row(STATS, "Drive", clean(&text(&drive["drive"])), String::new());
            for (field, label, unit, _) in FIELDS {
                let value = number(&drive[field]).map(|n| format!("{} {unit}", num(n)));
                self.row(STATS, label, value.unwrap_or_default(), String::new());
            }
        } else {
            // The drive, or the ship it is in: "Cutlass Black".
            let column = |drive: &&Value| match text(&drive["ship"]) {
                ship if ship.is_empty() => clean(&text(&drive["drive"])),
                ship => clean(&short(&json!({"name": ship, "kind": "ship"}))),
            };
            self.card.columns = drives.iter().map(column).collect();
            let lines = [("seconds", "Quantum time, est.", "", Less)];
            for (field, label, unit, way) in lines.into_iter().chain(FIELDS) {
                let numbers: Vec<Option<f64>> = drives.iter().map(|d| number(&d[field])).collect();
                let show = |n: f64| if unit.is_empty() { duration(n) } else { num(n) };
                let values: Vec<String> = numbers
                    .iter()
                    .map(|n| n.map_or_else(String::new, show))
                    .collect();
                if values.iter().all(String::is_empty) {
                    continue;
                }
                let label = if unit.is_empty() {
                    label.to_owned()
                } else {
                    format!("{label}, {unit}")
                };
                self.card.rows.push(Row {
                    group: STATS.to_owned(),
                    label,
                    best: lead(&numbers, &values, way),
                    values,
                    ..Row::default()
                });
            }
        }
        for end in ["from", "to"] {
            let (name, parent) = (text(&data[end]["name"]), text(&data[end]["positionOf"]));
            if !name.is_empty() && !parent.is_empty() && !self.card.figures.is_empty() {
                self.card.notes.push(clean(&format!(
                    "{name} is measured at {parent}: the distance is off by up to its size."
                )));
            }
        }
        if !drives.is_empty() {
            self.card.notes.push(
                "Quantum time is an estimate: top speed and spool, no routing around planets."
                    .to_owned(),
            );
        }
    }

    /// A crime: felony or not, its CrimeStat and what paying late multiplies the fine by; of
    /// several that match, a line each. The records of one crime are one, their numbers a
    /// range. How long it lasts is left out: the data gives that no unit.
    fn crime(&mut self, s: &Subject) {
        let data = s.fact(Fact::Crimes);
        let records = rows(data);
        let crimes = unique(records.iter().map(|r| text(&r["crime"])));
        let of = |crime: &str| -> Vec<&Value> {
            let records = records.iter().copied();
            records.filter(|r| text(&r["crime"]) == crime).collect()
        };
        // "×160 to ×320" when its records differ.
        let span = |crime: &str, field: &str, mark: &str| {
            let all: Vec<f64> = of(crime).iter().filter_map(|r| number(&r[field])).collect();
            let least = all.iter().copied().reduce(f64::min)?;
            let most = all.iter().copied().reduce(f64::max)?;
            Some(if least == most {
                format!("{mark}{}", num(least))
            } else {
                format!("{mark}{} to {mark}{}", num(least), num(most))
            })
        };
        let sort = |crime: &str| {
            let record = *of(crime).first()?;
            match (
                record["felony"].as_bool(),
                text(&record["category"]).as_str(),
            ) {
                (Some(true), _) | (None, "felonies") => Some("felony"),
                (Some(false), _) | (None, "misdemeanours") => Some("misdemeanour"),
                _ => None,
            }
        };
        let late = "escalatedFineMultiplier";
        if let [crime] = &crimes[..] {
            self.describe(&[sort(crime).unwrap_or("crime").to_owned()], String::new());
            let figures = [
                (CRIME_NUMBERS[0], "", "CrimeStat points"),
                (late, "×", "late fine"),
            ];
            for (field, mark, label) in figures {
                if let Some(value) = span(crime, field, mark) {
                    self.card.figures.push(Figure {
                        value,
                        label: label.to_owned(),
                        ..Figure::default()
                    });
                }
            }
        } else {
            self.describe(&["crimes".to_owned()], String::new());
            for crime in crimes.iter().take(ROWS_MAX) {
                let points = span(crime, "crimeStatPoints", "").map(|n| format!("{n} CrimeStat"));
                let fine = span(crime, late, "×").map(|n| format!("late fine {n}"));
                let detail = points
                    .into_iter()
                    .chain(fine)
                    .collect::<Vec<_>>()
                    .join(", ");
                // Of a crime the data says nothing of, only the name: no line.
                if sort(crime).is_none() && detail.is_empty() {
                    continue;
                }
                self.card.rows.push(Row {
                    group: STATS.to_owned(),
                    label: clean(crime),
                    value: capital(sort(crime).unwrap_or("crime")),
                    detail: clean(&detail),
                    ..Row::default()
                });
            }
        }
        if records.iter().any(|r| number(&r[late]).is_some()) {
            self.card.notes.push(
                "The fine is the jurisdiction's; paid late, it is multiplied as shown.".to_owned(),
            );
        }
        let total = usize::try_from(total(data)).unwrap_or(0);
        if total > records.len() || crimes.len() > ROWS_MAX {
            self.card.notes.push("More crimes match.".to_owned());
        }
    }

    /// A planet, moon, belt or Lagrange point: its gravity and heat, its day and air, then what
    /// is mined and picked there, most common first, and the places on it with a terminal.
    /// With a ground asked for, what is found is only what is on that, and the subtitle says so.
    fn body(&mut self, s: &Subject) {
        let data = s.fact(Fact::Body);
        let body = &data["body"];
        let air = &body["atmosphere"];
        let asked = text(&data["ground"]);
        let grounds = dicts(&data["grounds"]);
        let groups = dicts(&data["spawnGroups"]);
        let narrowed = if asked.is_empty() {
            String::new()
        } else if grounds.is_empty() {
            let sorts = unique(groups.iter().map(|g| spawn_group(&text(&g["group"]))));
            match &sorts[..] {
                [] => String::new(),
                sorts => format!("{} only", sorts.join(" and ")),
            }
        } else {
            let layers = grounds
                .iter()
                .map(|g| tidy(&text(&g["ground"])).to_lowercase());
            match &unique(layers)[..] {
                [] => String::new(),
                [one] => format!("{one} ground only"),
                [one, two] => format!("{one} and {two} ground only"),
                many => format!("{} ground layers of {}", many.len(), asked.to_lowercase()),
            }
        };
        self.describe(&[text(&body["type"]), narrowed], text(&body["system"]));
        if !asked.is_empty() && grounds.is_empty() && groups.is_empty() {
            self.card
                .notes
                .push(clean(&format!("Nothing here matches “{asked}”.")));
        }
        if let Some(gravity) = number(&body["gravity"]) {
            // The data gives it no unit, so it is as the data has it: 9.81, not 9.8.
            let value = format!("{gravity:.2}");
            let value = value.trim_end_matches('0').trim_end_matches('.');
            self.card.figures.push(Figure {
                value: value.to_owned(),
                label: "gravity".to_owned(),
                ..Figure::default()
            });
        }
        if let Some(heat) = number(&air["temperatureC"]) {
            self.card.figures.push(Figure {
                value: format!("{} °C", num(heat)),
                label: "at ground level".to_owned(),
                ..Figure::default()
            });
        }
        if let Some(hours) = number(&body["dayHours"]).filter(|hours| *hours > 0.0) {
            let day = if hours < 24.0 {
                duration(hours * 3600.0)
            } else {
                format!("{} h", num(hours))
            };
            self.row(STATS, "Day", day, String::new());
        }
        if air.is_object() {
            let pressure = number(&air["pressureAtm"]);
            let gases = dicts(&air["composition"]);
            let main = gases.iter().copied().max_by(|a, b| {
                let share = |gas: &Value| number(&gas["share"]).unwrap_or(0.0);
                share(a).total_cmp(&share(b))
            });
            let gas = main.map(|gas| {
                let name = gas_name(&text(&gas["gas"]));
                match number(&gas["share"]) {
                    Some(share) if share >= 0.5 => format!("mostly {name}"),
                    _ => format!("{name} the most"),
                }
            });
            let value = match (pressure, gas) {
                (Some(0.0), _) => "None".to_owned(),
                (Some(pressure), Some(gas)) => format!("{} atm, {gas}", num(pressure)),
                (Some(pressure), None) => format!("{} atm", num(pressure)),
                (None, Some(gas)) => capital(&gas),
                (None, None) => String::new(),
            };
            self.row(STATS, "Atmosphere", clean(&value), String::new());
        }
        // Each thing found once a line, with its weight: the share it has in its spawn group,
        // or of a planet file the layers it is on and the most it is found on one.
        let mut found: Vec<(usize, String, f64, f64)> = Vec::new();
        let mut add = |entry: &Value, group: &str, weight: f64| {
            let Some(line) = found_as(entry, group) else {
                return;
            };
            let name = match text(&entry["rock"]) {
                rock if rock.is_empty() => text(&entry["pickup"]),
                rock => rock,
            };
            let name = tidy(&name);
            if name.is_empty() {
                return;
            }
            match found.iter_mut().find(|f| f.0 == line && f.1 == name) {
                Some(known) => (known.2, known.3) = (known.2 + 1.0, known.3.max(weight)),
                None => found.push((line, name, 1.0, weight)),
            }
        };
        for group in &groups {
            let name = text(&group["group"]);
            for entry in dicts(&group["entries"]) {
                add(entry, &name, number(&entry["share"]).unwrap_or(0.0));
            }
        }
        for ground in &grounds {
            let things = dicts(&ground["rocks"]).into_iter();
            for entry in things.chain(dicts(&ground["pickups"])) {
                add(entry, "", number(&entry["density"]).unwrap_or(0.0));
            }
        }
        if grounds.is_empty() {
            // A spawn group's entries are each there once: the share decides.
            found.sort_by(|a, b| b.3.total_cmp(&a.3));
        } else {
            found.sort_by(|a, b| b.2.total_cmp(&a.2).then(b.3.total_cmp(&a.3)));
        }
        for (line, label) in FOUND.iter().enumerate() {
            let these = found.iter().filter(|f| f.0 == line).map(|f| f.1.clone());
            self.row(SOURCES, label, names(these, 3), String::new());
        }
        if !grounds.is_empty() && !found.is_empty() {
            self.card
                .notes
                .push("Most common first: on the most ground layers.".to_owned());
        }
        // Only terminals on this body: a lookup by its name finds others that have it in theirs.
        // Two of them: their names are long, and three do not fit the two lines a value has.
        let terminals = &s.fact(Fact::Terminals)["terminals"];
        let here = fold(&s.name);
        let posts = rows(terminals)
            .into_iter()
            .filter(|row| fold(&body_of(row)) == here);
        let posts = page_of(posts.map(|row| clean(&post_of(row))), 2, whole(terminals));
        self.row(PRICES, "Trading posts", posts, String::new());
    }

    /// The terminals `uex_terminals` found: a line for each place, with what its terminals are
    /// for.
    fn terminals(&mut self, s: &Subject) {
        let data = s.fact(Fact::Terminals);
        let list = rows(&data["terminals"]);
        let kind = text(&data["type"]);
        let sort = match kind.as_str() {
            "" => "terminals".to_owned(),
            kind => format!("{} terminals", terminal_kind(kind)),
        };
        let here = fold(&s.name);
        let systems = unique(list.iter().map(|row| text(&row["star_system_name"])));
        let aside = match &systems[..] {
            [one] if fold(one) != here => one.clone(),
            _ => String::new(),
        };
        self.describe(&[sort], aside);
        let count = total(&data["terminals"]).max(list.len() as u64);
        let what = if count == 1 { "terminal" } else { "terminals" };
        self.card.figures.push(Figure {
            value: num(count as f64),
            label: what.to_owned(),
            ..Figure::default()
        });
        let mut shown = 0;
        for post in unique(list.iter().map(|row| post_of(row)))
            .iter()
            .take(ROWS_MAX)
        {
            let at: Vec<&Value> = list
                .iter()
                .copied()
                .filter(|row| post_of(row) == *post)
                .collect();
            shown += at.len();
            let kinds = at.iter().map(|row| terminal_kind(&text(&row["type"])));
            let kinds = unique(kinds.filter(|kind| !kind.is_empty()));
            let value = match kinds.join(", ") {
                none if none.is_empty() => "terminal".to_owned(),
                kinds => kinds,
            };
            // Where it is, when the card's name does not say: "Aberdeen" of Hurston's.
            let wider = at
                .first()
                .map(|row| [body_of(row), text(&row["star_system_name"])]);
            let detail = wider.into_iter().flatten().find(|place| !place.is_empty());
            let detail = detail.filter(|place| fold(place) != here && fold(place) != fold(post));
            self.row(
                SOURCES,
                &clean(post),
                clean(&value),
                detail.unwrap_or_default(),
            );
        }
        let more = usize::try_from(count).unwrap_or(0).saturating_sub(shown);
        if more > 0 {
            let what = if more == 1 { "terminal" } else { "terminals" };
            self.card.notes.push(format!("{more} more {what}."));
        }
    }

    /// A surface site: who holds it and where it is. When the answer is about its loot, that
    /// and its pools of ship components as a table, best odds first; else what it has, a line
    /// each.
    fn site(&mut self, s: &Subject) {
        let data = match s.fact(Fact::Site) {
            Value::Null => s.fact(Fact::Listed),
            full => full,
        };
        let site = &data["site"];
        let kind = text(&site["kind"]);
        let sort = match text(&site["size"]) {
            size if size.is_empty() || kind.is_empty() => kind,
            size => format!("{size} {}", kind.to_lowercase()),
        };
        let at = [&site["body"], &site["system"]].into_iter().map(text);
        self.describe(&[sort], names(at, 2));
        // Who holds it, in the data's own words for how it meets players: "First Legion
        // (hostile by default)". Red only when the data says hostile.
        let held = &site["heldBy"];
        let faction = text(&held["faction"]);
        let hostile = held["hostile"] == true;
        if !faction.is_empty() {
            let shown = text(&held["shown"]);
            let said = shown.strip_prefix(faction.as_str()).and_then(|rest| {
                let rest = rest.trim().strip_prefix('(')?;
                rest.strip_suffix(')')
            });
            let detail = match said {
                Some(said) => said.to_owned(),
                None if hostile => "hostile by default".to_owned(),
                None => String::new(),
            };
            self.card.rows.push(Row {
                group: STATS.to_owned(),
                label: "Held by".to_owned(),
                value: clean(&faction),
                detail: clean(&detail),
                tone: if hostile { Tone::Old } else { Tone::Plain },
                ..Row::default()
            });
        }
        // A row of several matches has the region's name alone.
        let region = &site["region"];
        let (area, biome) = if region.is_object() {
            (text(&region["name"]), text(&region["biome"]))
        } else {
            (text(region), String::new())
        };
        let biome = if biome.is_empty() {
            biome
        } else {
            format!("{biome} biome")
        };
        self.row(STATS, "Region", clean(&area), clean(&biome));
        self.row(
            STATS,
            "Cluster",
            clean(&text(&site["cluster"])),
            String::new(),
        );
        let position = &site["position"];
        self.row(
            STATS,
            "Position",
            clean(&text(&position["latLong"])),
            String::new(),
        );
        // "384 m over the mean radius": the height, and over what under it.
        let altitude = text(&position["altitude"]);
        let (high, over) = match altitude.split_once(" over ") {
            Some((high, over)) => (high.to_owned(), format!("over {over}")),
            None => (altitude, String::new()),
        };
        self.row(STATS, "Altitude", clean(&high), clean(&over));
        let loot = &site["loot"];
        let slots = &loot["componentSlots"];
        let pools = dicts(&slots["pools"]);
        let components = pools.iter().flat_map(|pool| dicts(&pool["rows"]));
        let components: Vec<String> = components.map(|row| fold(&text(&row["name"]))).collect();
        let answer = format!(" {} ", self.answer);
        let says = |words: &str| !words.is_empty() && answer.contains(&format!(" {words} "));
        let about_loot = !pools.is_empty()
            && (["loot", "looted", "looting", "component", "components"]
                .into_iter()
                .any(says)
                || components.iter().any(|name| says(name)));
        if about_loot {
            self.card
                .rows
                .retain(|row| matches!(row.label.as_str(), "Held by" | "Position"));
            self.site_pools(slots);
        } else {
            self.site_plan(site);
        }
        let notes = &mut self.card.notes;
        // Without loot data the result says why, as one sentence that fits.
        let why = text(&data["lootNote"]);
        if pools.is_empty() && !why.is_empty() && why.chars().count() <= 100 {
            let why = capital(why.trim_end_matches('.'));
            notes.push(clean(&format!("{why}.")));
        }
        // "StarOrg Lab map (lab.starorg.tools), baked into this StarOrg Codex build"
        let source = &data["source"];
        let from = text(&source["from"]);
        let from = from.split(" (").next().unwrap_or_default();
        if !from.is_empty() {
            notes.push(clean(&format!("From the {from}, not this game's files.")));
        }
        // When this game's build is another, both, in full where the short ones are alike.
        let game = &data["game"];
        let (map, this) = (text(&source["sitesBuild"]), text(&game["build"]));
        if game["sameAsSitesBuild"] == false && !map.is_empty() && !this.is_empty() {
            let full = build(&map) == build(&this);
            let shown = |b: &str| if full { b.to_owned() } else { build(b) };
            let mut said = format!("This game is {}, the map {}", shown(&this), shown(&map));
            let looted = text(&source["lootBuild"]);
            if about_loot && game["sameAsLootBuild"] == false && !looted.is_empty() {
                said.push_str(&format!(", its loot {}", shown(&looted)));
            }
            notes.push(clean(&format!("{said}.")));
        }
    }

    /// What a site has, a line each: its bigger tiles, its ship component slots, the contracts
    /// that can send a player there.
    fn site_plan(&mut self, site: &Value) {
        // Cover and perimeter pieces are clutter: only tiles of this many metres or more.
        const BIG_TILE: f64 = 20.0;
        let mut tiles: Vec<(f64, f64, String)> = dicts(&site["plan"]["rows"])
            .into_iter()
            .filter_map(|tile| {
                let size = number(&tile["sizeM"]).filter(|size| *size >= BIG_TILE)?;
                let name = text(&tile["tile"]).to_lowercase();
                Some((size, number(&tile["count"])?, name))
            })
            .filter(|(_, _, name)| !name.is_empty())
            .collect();
        tiles.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1)));
        let tiles = tiles
            .iter()
            .map(|(_, count, name)| format!("{} {name}", num(*count)));
        self.row(STATS, "Buildings", clean(&names(tiles, 4)), String::new());
        // "13 slots", under it "6 S1 uncommon, 4 S1 rare, 3 S2 rare".
        let slots = &site["loot"]["componentSlots"];
        let pools = dicts(&slots["pools"]).into_iter().filter_map(|pool| {
            let count = number(&pool["slots"])?;
            Some(format!("{} {}", num(count), pool_name(pool, false)))
        });
        let pools = pools.collect::<Vec<_>>().join(", ");
        let total = number(&slots["total"]).map(|total| {
            let what = if total == 1.0 { "slot" } else { "slots" };
            format!("{} {what}", num(total))
        });
        let (value, detail) = match total {
            Some(total) => (total, pools),
            None => (pools, String::new()),
        };
        self.row(SOURCES, "Ship components", clean(&value), clean(&detail));
        let missions = &site["missions"];
        let givers = dicts(&missions["byGiver"]).len();
        let value = match number(&missions["total"]) {
            Some(total) if total > 0.0 => {
                let what = if total == 1.0 {
                    "contract"
                } else {
                    "contracts"
                };
                let from = match givers {
                    0 => String::new(),
                    1 => ", 1 giver".to_owned(),
                    many => format!(", {many} givers"),
                };
                format!("{} {what}{from}", num(total))
            }
            _ => String::new(),
        };
        let detail = "that can send you here".to_owned();
        self.row(SOURCES, "Missions", value, detail);
    }

    /// A site's pools of ship components as a table: a heading for each pool, then each of its
    /// components with its chance per slot and of at least one in the site. The pool with the
    /// best odds first, as many as fit, and a note of how many more.
    fn site_pools(&mut self, slots: &Value) {
        self.card.columns = vec!["Per slot".to_owned(), "At least one".to_owned()];
        let odds = |row: &Value| number(&row["atLeastOne"]).unwrap_or(-1.0);
        let mut pools: Vec<(&Value, Vec<&Value>)> = dicts(&slots["pools"])
            .into_iter()
            .map(|pool| {
                let mut rows = dicts(&pool["rows"]);
                rows.retain(|row| !text(&row["name"]).is_empty());
                rows.sort_by(|a, b| odds(b).total_cmp(&odds(a)));
                (pool, rows)
            })
            .filter(|(_, rows)| !rows.is_empty())
            .collect();
        let best = |rows: &[&Value]| rows.first().map_or(-1.0, |row| odds(row));
        pools.sort_by(|a, b| best(&b.1).total_cmp(&best(&a.1)));
        let all: usize = pools.iter().map(|(_, rows)| rows.len()).sum();
        let mut shown = 0;
        for (at, (pool, rows)) in pools.iter().enumerate() {
            // A heading and one of its components at least.
            let room = ROWS_MAX.saturating_sub(self.card.rows.len());
            if room < 2 {
                break;
            }
            let group = format!("pool {}", at + 1);
            let slots = number(&pool["slots"]).map(|n| {
                let what = if n == 1.0 { "slot" } else { "slots" };
                format!("{} {what}", num(n))
            });
            let heading = [pool_name(pool, true)].into_iter().chain(slots);
            let heading = heading.filter(|part| !part.is_empty());
            self.card.rows.push(Row {
                group: group.clone(),
                label: clean(&heading.collect::<Vec<_>>().join(", ")),
                ..Row::default()
            });
            for row in rows.iter().take(room - 1) {
                let kind = text(&row["type"]).to_lowercase();
                let label = format!("{} {kind}", text(&row["name"]));
                let chance = |field: &str| number(&row[field]).map(whole_percent);
                self.card.rows.push(Row {
                    group: group.clone(),
                    label: clean(&label),
                    values: vec![
                        chance("perSlot").unwrap_or_default(),
                        chance("atLeastOne").unwrap_or_default(),
                    ],
                    ..Row::default()
                });
                shown += 1;
            }
        }
        let inside = text(&slots["where"]);
        if !inside.is_empty() && shown > 0 {
            let said = format!("Ship components are in the {inside}.");
            self.card.notes.push(clean(&said));
        }
        if all > shown {
            let more = all - shown;
            let what = if more == 1 { "component" } else { "components" };
            let said = format!("{more} more {what} in its pools.");
            self.card.notes.push(said);
        }
    }

    fn finish(mut self) -> Card {
        let card = &mut self.card;
        if !self.days.is_empty() {
            card.prices.get_or_insert_default();
        }
        if let Some(prices) = &mut card.prices {
            prices.source = "UEX players".to_owned();
            prices.updated = self.days.iter().min().cloned().unwrap_or_default();
            prices.stale = self.stale;
        }
        let about_craft =
            card.rows.iter().any(|r| r.estimated) || card.figures.iter().any(|f| f.estimated);
        if about_craft && !matches!(card.kind, CardKind::Reputation | CardKind::Travel) {
            card.notes
                .push("Max craft is an estimate here (~).".to_owned());
        }
        card.rows.truncate(ROWS_MAX);
        card.figures.truncate(2);
        let mut footer = Vec::new();
        if !card.build.is_empty() {
            footer.push(format!("game data {}", card.build));
        }
        if let Some(prices) = &card.prices {
            let day = day(&prices.updated);
            let of = if day.is_empty() {
                String::new()
            } else {
                format!(", {day}")
            };
            footer.push(format!("prices from {}{of}", prices.source));
        }
        card.footer = capital(&footer.join(", "));
        self.card
    }
}

/// The lines of a body's card for what is found there, in the order shown.
const FOUND: [&str; 5] = [
    "Ship mining",
    "Vehicle mining",
    "Hand mining",
    "Plants and pickups",
    "Salvage",
];

/// Which of [`FOUND`] a spawn entry or a ground's rock or pickup is: a rock by its `kind`, a
/// pickup by its group. `None` for a rock of a kind not known.
fn found_as(entry: &Value, group: &str) -> Option<usize> {
    if entry["rock"].is_string() {
        return match entry["kind"].as_str()? {
            "ship" => Some(0),
            "vehicle" => Some(1),
            "hand" => Some(2),
            _ => None,
        };
    }
    entry["pickup"].is_string().then(|| {
        if group.to_lowercase().starts_with("salvage") {
            4
        } else {
            3
        }
    })
}

/// `DRAK_Caterpillar_CargoGrid_Module_Walkway` as `Module Walkway`; a grid with no name of
/// its own is the `Hold`.
fn grid_name(grid: &str) -> String {
    let own = grid.split_once("CargoGrid").map_or(grid, |(_, own)| own);
    match tidy(own.trim_matches('_')) {
        name if name.is_empty() => "Hold".to_owned(),
        name => name,
    }
}

/// A spawn group in plain words: `GroundVehicle_Mineables` as `vehicle mining`.
fn spawn_group(group: &str) -> String {
    let lower = group.to_lowercase();
    let known = [
        ("spaceship", "ship mining"),
        ("groundvehicle", "vehicle mining"),
        ("fps", "hand mining"),
        ("salvage", "salvage"),
        // "Havestables" too, as one of them is spelt.
        ("vestables", "plants and pickups"),
    ];
    let said = known.iter().find(|(word, _)| lower.contains(word));
    said.map_or_else(
        || tidy(group).to_lowercase(),
        |(_, said)| (*said).to_owned(),
    )
}

/// `CarbonDioxide` as `carbon dioxide`.
fn gas_name(gas: &str) -> String {
    let mut words = String::new();
    for (at, letter) in gas.char_indices() {
        if letter.is_uppercase() && at > 0 {
            words.push(' ');
        }
        words.extend(letter.to_lowercase());
    }
    words
}

/// A pool of ship components as players say it: "S1 Uncommon", the rarity as the data has
/// it, or in a list "S1 uncommon".
fn pool_name(pool: &Value, heading: bool) -> String {
    let size = number(&pool["size"]).map(|size| format!("S{}", num(size)));
    let rarity = match text(&pool["rarity"]) {
        rarity if heading => rarity,
        rarity => rarity.to_lowercase(),
    };
    let rarity = Some(rarity).filter(|rarity| !rarity.is_empty());
    let name = size.into_iter().chain(rarity).collect::<Vec<_>>();
    name.join(" ")
}

/// A chance as a whole percent: `0.7379` as `74%`.
fn whole_percent(share: f64) -> String {
    format!("{}%", num((share * 100.0).round()))
}

fn metres(n: f64) -> String {
    format!("{} m", num(n))
}

/// `20315760` km as `20.3 Gm`, the unit the game's map uses.
fn distance(km: f64) -> String {
    match km {
        km if km >= 1e6 => format!("{} Gm", num(km / 1e6)),
        km if km >= 1e3 => format!("{} Mm", num(km / 1e3)),
        km => format!("{} km", num(km)),
    }
}

/// `109` seconds as `1 min 49 s`.
fn duration(seconds: f64) -> String {
    // Whole seconds, at most a day's worth of them: no trip is longer.
    let total = seconds.round().clamp(0.0, 86_400.0) as u32;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    match (hours, minutes, seconds) {
        (0, 0, s) => format!("{s} s"),
        (0, m, 0) => format!("{m} min"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, 0, _) => format!("{h} h"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

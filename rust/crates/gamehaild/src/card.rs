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
    Routes,
    /// `contract`: what it needs and gives.
    Contract,
    /// `mission`.
    Mission,
    Compared,
    /// `reputation`: a faction's ranks.
    Standing,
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
            findings.push(named(class, String::new(), name, Fact::Market, value));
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
        }
        "uex_trade_routes" => {
            let routes = data["routes"].clone();
            let names = rows(&routes);
            let name = names.first().map(|r| text(&r["commodity_name"]))?;
            let key = format!("route {}", fold(&text(&args["commodity"])));
            findings.push(named(Class::Route, key, name, Fact::Routes, routes));
        }
        "contract" | "mission" => {
            let contracts = &data["contracts"];
            let asked = fold(&text(&args["query"]));
            let only = total(contracts) + total(&data["missions"]) == 1;
            for row in rows(contracts) {
                let fact = if tool == "contract" {
                    Fact::Contract
                } else {
                    Fact::Mission
                };
                let title = text(&row["title"]);
                let titles = row["missions"].as_array().into_iter().flatten().map(text);
                for title in titles.chain([title]).filter(|title| !title.is_empty()) {
                    let key = fold(&title);
                    let certain = only || key == asked;
                    let value = row.clone();
                    findings.push(Finding {
                        certain,
                        lists: false,
                        ..named(Class::Mission, key, title, fact, value)
                    });
                }
            }
        }
        "reputation" => {
            if let Some(scope) = rows(&data["scopes"]).first() {
                // "mercenary guild" as asked: the track is shared by several guilds.
                let asked = text(&args["faction"]);
                let words = asked.split_whitespace().map(capital);
                let name = words.collect::<Vec<_>>().join(" ");
                let key = format!("standing {}", fold(&name));
                let value = (*scope).clone();
                findings.push(named(Class::Standing, key, name, Fact::Standing, value));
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
    Some(Lookup {
        server: server.to_owned(),
        build: text(&data["build"]),
        findings,
    })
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

/// The words of a name an answer has, of those that tell it from its rivals.
fn heard(name: &str, rivals: &[&str], answer: &[&str]) -> (usize, usize) {
    let folded = fold(name);
    let rivals: Vec<String> = rivals.iter().map(|rival| fold(rival)).collect();
    let shared = |word: &str| {
        let mut all = rivals
            .iter()
            .map(|rival| rival.split(' ').any(|w| w == word));
        rivals.len() > 1 && all.all(|has| has)
    };
    let own: Vec<&str> = folded.split(' ').filter(|word| !shared(word)).collect();
    let hits = own.iter().filter(|word| answer.contains(word)).count();
    (hits * 100 / own.len().max(1), folded.len())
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
            (100, length) if f.fact != Fact::Signatures => Some((length, *f)),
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

/// The thing whose materials the answer lists, two of them or more: the answer is about
/// making it, though an ore was looked up as well and it is the ore that is named.
fn recipe_of<'a>(found: &[&'a Finding], answer: &str) -> Option<&'a Finding> {
    let answer = format!(" {} ", fold(answer));
    let named = |material: &String| answer.contains(&format!(" {} ", fold(material)));
    let crafted = |f: &&&Finding| {
        f.certain
            && f.fact == Fact::Item
            && materials(&f.value).iter().filter(|m| named(m)).count() > 1
    };
    found.iter().rev().find(crafted).copied()
}

/// A stat of `item`'s `crafted` at the best quality everywhere, and whether it is estimated.
/// `damageTaken:physical` is the one of that damage type.
fn crafted_best(crafted: &Value, stat: &str) -> Option<(f64, bool)> {
    let (stat, of) = stat.split_once(':').unwrap_or((stat, ""));
    let stats = dicts(&crafted["stats"]);
    let found = stats.iter().find(|s| {
        let kinds = s["of"].as_array();
        s["stat"] == stat
            && s["mode"].is_null()
            && (of.is_empty() || kinds.is_some_and(|k| k.iter().any(|k| k == of)))
    })?;
    Some((number(&found["q1000"])?, found["estimated"] == true))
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
        let made = versus(&all, answer);
        let chosen = match (&made, recipe_of(&all, answer)) {
            (Some(made), _) => made,
            (None, Some(crafted)) => crafted,
            (None, None) => choose(&all, answer, done)?,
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
        let answer = format!(" {} ", fold(answer));
        let materials = materials(self.fact(Fact::Item));
        let named = |material: &String| answer.contains(&format!(" {} ", fold(material)));
        let has = |fact: Fact| {
            found
                .iter()
                .any(|f| f.fact == fact && self.is(f) && f.lists)
        };
        self.focus = if materials.iter().any(named) {
            Focus::Recipe
        } else if has(Fact::Found) && !has(Fact::Item) && self.fact(Fact::Mined).is_null() {
            Focus::Loot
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
            if !self.is(finding) || taken.contains(&finding.fact) {
                continue;
            }
            taken.push(finding.fact);
            self.facts.insert(finding.fact, finding.value.clone());
            // An ore's mining record and its cargo box have a key each; the first one stays.
            if self.key.is_empty() {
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
            (Class::Mission, _) => {
                want(&[Fact::Contract], "contract", json!({"query": name}));
            }
            (Class::Terminal, _) => {
                // The first page is what it pays most for; what it sells comes after.
                let prices = self.fact(Fact::Prices);
                let more = !prices["prices"]["nextCursor"].is_null();
                if more && rows(&prices["prices"]).len() < TERMINAL_PAGE {
                    let args = json!({"terminal": prices["for"], "limit": TERMINAL_PAGE});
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
            (Class::Thing, _) if self.focus == Focus::Loot => {}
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
            Some((_, rest)) if self.identity()["kind"] == "ship" => rest.to_owned(),
            _ => self.name.clone(),
        }
    }

    fn fact(&self, fact: Fact) -> &Value {
        self.facts.get(&fact).unwrap_or(&Value::Null)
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
            Class::Route => return CardKind::TradeRoute,
            Class::Scan => return CardKind::Scan,
            Class::Mission => return CardKind::Mission,
            Class::Comparison => return CardKind::Comparison,
            Class::Terminal => return CardKind::Terminal,
            Class::Standing => return CardKind::Reputation,
            Class::Thing => {}
        }
        match self.focus {
            Focus::Recipe => return CardKind::Recipe,
            Focus::Loot => return CardKind::Loot,
            Focus::Whole => {}
        }
        let has = |fact| self.facts.contains_key(&fact);
        let (item, stats) = (self.identity(), &self.fact(Fact::Item)["stats"]);
        let kind = item["type"].as_str().unwrap_or_default();
        let harvested = !dicts(&self.fact(Fact::Found)["harvested"]).is_empty();
        if has(Fact::Mined) {
            CardKind::Ore
        } else if has(Fact::Vehicle) || item["kind"] == "ship" {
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
            _ if kind == CardKind::Ship => fold(&self.short_name()),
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
            CardKind::TradeRoute => draft.route(self),
            CardKind::Scan => draft.scan(self),
            CardKind::Comparison => draft.comparison(self),
            CardKind::Recipe => draft.recipe(self),
            CardKind::Loot => draft.loot_table(self),
            CardKind::Terminal => draft.terminal(self),
            CardKind::Reputation => draft.standing(self),
            CardKind::Commodity | CardKind::Item => draft.item(self),
        }
        draft.finish()
    }
}

// -- texts -----------------------------------------------------------------------------

/// The numbers in what was said: "about 1,650" has 1650.
fn numbers(said: &str) -> Vec<f64> {
    let mut found = Vec::new();
    let mut digits = String::new();
    let mut letters = said.chars().peekable();
    while let Some(letter) = letters.next() {
        let grouping = letter == ',' && letters.peek().is_some_and(char::is_ascii_digit);
        if letter.is_ascii_digit() {
            digits.push(letter);
        } else if !(grouping && !digits.is_empty()) {
            found.extend(std::mem::take(&mut digits).parse::<f64>().ok());
        }
    }
    found.extend(digits.parse::<f64>().ok());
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

/// Where one price is had.
struct Offer {
    price: f64,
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
                Some(Offer {
                    price: number(&row[field]).filter(|price| *price > 0.0)?,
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
        let range = |low: f64, high: f64| format!("{} to {}", num(low), num(high));
        let (low, high) = (
            number(&record["temperatureMin"]),
            number(&record["temperatureMax"]),
        );
        if let Some((low, high)) = low.zip(high) {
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
        let count = usize::try_from(total(&mined["belts"])).unwrap_or(0);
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
            let more = count.saturating_sub(shown);
            let detail = if more > 0 {
                format!("and {more} more places")
            } else {
                String::new()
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
        let readings = rocks.filter_map(|rock| number(&rock["signature"])).map(num);
        let readings = names(readings, 3);
        if !readings.is_empty() {
            self.row(
                SOURCES,
                "Scanner",
                format!("{readings} for each rock"),
                String::new(),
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
        let contract = s.fact(Fact::Contract);
        let sort = match text(&contract["type"]).as_str() {
            "" => "contract".to_owned(),
            "bountyhunter" => "bounty hunting contract".to_owned(),
            sort => format!("{} contract", tidy(sort).to_lowercase()),
        };
        self.describe(&[sort], text(&contract["contractor"]));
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
        let done = dicts(&needs["completed"]);
        if let Some(count) = done.first().and_then(|d| number(&d["count"])) {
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
        if let Some(payout) = number(&gives["payout"]) {
            let value = format!("{} aUEC", num(payout));
            self.row(SOURCES, "Pays", value, String::new());
        }
        let items = dicts(&gives["items"]);
        self.row(
            SOURCES,
            "Gives",
            clean(&names(items.iter().map(amount), 4)),
            String::new(),
        );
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
        let pools = dicts(&gives["blueprintPools"]);
        if let Some(chance) = pools.first().and_then(|pool| number(&pool["chance"])) {
            let one = format!("{} chance of one", percent(chance));
            let count = dicts(&s.fact(Fact::Mission)["blueprints"]).len();
            let of = if count > 1 {
                format!("out of {count}")
            } else {
                String::new()
            };
            self.row(SOURCES, "Blueprint", one, of);
        }
        let places = contract["where"].as_array().into_iter().flatten().map(text);
        self.row(SOURCES, "Where", clean(&names(places, 4)), String::new());
    }

    fn route(&mut self, s: &Subject) {
        let routes = rows(s.fact(Fact::Routes));
        // Both ends as spoken, else the best, which is first.
        let answer = format!(" {} ", self.answer);
        let said = |name: &Value| {
            let name = fold(
                terminal(&text(name))
                    .rsplit(", ")
                    .next()
                    .unwrap_or_default(),
            );
            !name.is_empty() && answer.contains(&format!(" {name} "))
        };
        let ends = |route: &&&Value| {
            said(&route["origin_terminal_name"]) && said(&route["destination_terminal_name"])
        };
        let Some(route) = routes.iter().find(ends).or(routes.first()) else {
            return;
        };
        self.card.name = clean(&text(&route["commodity_name"]));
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
        for (label, price, at) in [
            ("Buy for", "price_origin", "origin_terminal_name"),
            (
                "Sells for",
                "price_destination",
                "destination_terminal_name",
            ),
        ] {
            if let Some(price) = number(&route[price]) {
                let place = terminal(&text(&route[at]));
                self.row(PRICES, label, format!("{} aUEC per SCU", num(price)), place);
                if let Some(row) = self.card.rows.last_mut() {
                    row.tone = Tone::Price;
                }
            }
        }
        if let Some(cost) = number(&route["investment"]) {
            self.row(
                PRICES,
                "Money needed",
                format!("{} aUEC", num(cost)),
                String::new(),
            );
        }
        self.card.prices.get_or_insert_default();
    }

    fn scan(&mut self, s: &Subject) {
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
            best: lead(&prices, &values, Way::Less),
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
                let bodies = names(belts.iter().map(|belt| text(&belt["body"])), 3);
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
        const STATS_SHOWN: [(&str, &str); 8] = [
            ("dps", "DPS"),
            ("alpha", "Damage per shot"),
            ("fireRate", "Fire rate"),
            ("shieldHealth", "Shield"),
            ("shieldRegen", "Regeneration"),
            ("coolantOutput", "Coolant output"),
            ("powerOutput", "Power output"),
            ("health", "Health"),
        ];
        for (stat, label) in STATS_SHOWN {
            let found = dicts(&crafted["stats"])
                .into_iter()
                .find(|row| row["stat"] == stat && row["mode"].is_null());
            if let Some(found) = found {
                self.stat(label, &found["base"], stat, num);
            }
        }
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
        for (sort, odds, places) in boxes.into_iter().take(6) {
            let places = names(places.into_iter(), 3);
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

    /// "blueprint from Clear the Board"
    fn loot_blueprint(&mut self, s: &Subject) {
        let ways = dicts(&s.fact(Fact::Obtain)["rows"]);
        if let Some(from) = ways.iter().find(|way| way["method"] == "craft") {
            let detail = text(&from["detail"]);
            if let Some(giver) = detail.strip_prefix("blueprint from ") {
                self.row(SOURCES, "Blueprint", clean(giver), String::new());
            }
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
        // "Sr. Contractor" before "Contractor".
        let answer = format!(" {} ", self.answer);
        let said = |name: &String| answer.contains(&format!(" {} ", fold(name)));
        let held = (0..ranks.len())
            .filter(|at| said(&ranks[*at].0))
            .max_by_key(|at| ranks[*at].0.len());
        let next = held.and_then(|at| ranks.get(at + 1));
        // A number between where this rank starts and where the next one does.
        let estimate = held.zip(next).and_then(|(at, next)| {
            let mut inside = numbers(&self.said)
                .into_iter()
                .filter(|n| *n > ranks[at].1 && *n < next.1);
            inside.next().filter(|_| inside.next().is_none())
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
        // Something of both, when there is both.
        let most = ROWS_MAX - bought.len().min(4);
        let mut old = false;
        for (group, row) in sold
            .iter()
            .take(most)
            .map(|r| (STATS, r))
            .chain(bought.iter().take(ROWS_MAX).map(|r| (PRICES, r)))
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
        if about_craft && card.kind != CardKind::Reputation {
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

fn metres(n: f64) -> String {
    format!("{} m", num(n))
}

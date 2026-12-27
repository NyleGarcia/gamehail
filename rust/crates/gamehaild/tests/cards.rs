//! The info card: built from real starorg-codex answers (`data/cards`, shortened), kept,
//! filled in and published.

mod common;

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use common::{eventually, python};
use gamehail_control::{
    card::{Card, CardKind, Figure, Row, Tone},
    config::{BackendConfig, TtsConfig},
    events::{EventBus, Subscription},
    protocol::{Event, EventKind, SubscribeOptions},
};
use gamehaild::{
    backend::ToolCall,
    card::Subject,
    cards::{Cards, Limits, Turn, reaches_squad},
};
use serde_json::{Value, json};

/// Commodity and ship prices carry a day and no word on whether that is long ago: it is today.
fn renew(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            let judged = fields.contains_key("stale");
            for (name, value) in fields {
                let now = jiff::Zoned::now();
                match name.as_str() {
                    "date_modified" => *value = json!(now.timestamp().as_second()),
                    "updated" if !judged => *value = json!(now.date().to_string()),
                    _ => renew(value),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(renew),
        _ => {}
    }
}

fn call(name: &str) -> ToolCall {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/data/cards/{name}.json"));
    let mut data: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    renew(&mut data);
    ToolCall {
        name: format!("mcp__starorg-codex__{}", data["tool"].as_str().unwrap()),
        args: data["args"].clone(),
        result: data["result"].to_string(),
    }
}

fn subject(names: &[&str], answer: &str) -> Option<Subject> {
    let calls: Vec<ToolCall> = names.iter().map(|name| call(name)).collect();
    Subject::find(&calls, answer, true, None)
}

fn card(names: &[&str], answer: &str) -> Card {
    subject(names, answer)
        .expect("a subject")
        .card(answer, false)
}

/// Every kind of card, for `GAMEHAIL_CARDS_OUT` and to see that each says something.
const SHOWCASE: [(&str, &[&str], &str); 26] = [
    (
        "rifle",
        &["rifle", "rifle_loot", "p8_shops"],
        "The K2 rifle does 154.",
    ),
    ("armor-nearest", &["armor_nearest"], ""),
    (
        "ship-gun",
        &["ship_gun", "ship_gun_shops"],
        "It costs 36,308 at Area 18.",
    ),
    ("armor", &["armor", "armor_shops"], ""),
    ("ship", &["ship", "ship_shops"], ""),
    ("shield", &["shield", "shield_shops"], ""),
    ("cooler", &["cooler"], ""),
    ("quantum-drive", &["quantum_drive"], ""),
    ("missile", &["missile"], ""),
    ("ore", &["ore_mined", "ore_prices", "ore_signatures"], ""),
    ("ore-spots", &["ore_spots"], ""),
    ("plant", &["plant"], ""),
    ("commodity", &["commodity_prices"], ""),
    ("marketplace", &["marketplace"], ""),
    ("contract", &["contract", "mission"], ""),
    ("contract-wikelo", &["contract_wikelo"], ""),
    ("trade-route", &["trade_routes"], ""),
    ("scan", &["scan_two_rocks"], ""),
    ("scan-nearest", &["scan_nearest"], ""),
    ("comparison", &["comparison"], ""),
    ("comparison-ships", &["comparison_ships"], ""),
    (
        "comparison-crafted",
        &["p8_item", "rifle"],
        "The P8 hits harder than the K2.",
    ),
    (
        "recipe",
        &["rifle", "rifle_obtain", "copper_mined", "dolivine_mined"],
        "Corundum for the frame, copper wiring and dolivine lenses.",
    ),
    ("loot", &["rifle_loot"], ""),
    ("terminal", &["terminal_prices"], ""),
    (
        "reputation",
        &["reputation"],
        "Your Mercenary Guild rep is about 1,650, only just past the 1,550 that Contractor starts at.",
    ),
];

#[test]
fn every_kind_of_thing_has_a_card() {
    for (name, calls, answer) in SHOWCASE {
        let card = card(calls, answer);
        assert!(
            !card.name.is_empty() && !card.subtitle.is_empty(),
            "{name}: {card:?}"
        );
        assert!(card.rows.len() + card.figures.len() > 0, "{name}: {card:?}");
        if let Some(out) = std::env::var_os("GAMEHAIL_CARDS_OUT") {
            fs::write(
                Path::new(&out).join(format!("{name}.json")),
                json!(card).to_string(),
            )
            .unwrap();
        }
    }
}

fn row<'a>(card: &'a Card, label: &str) -> &'a Row {
    let found = card.rows.iter().find(|row| row.label == label);
    found.unwrap_or_else(|| panic!("no {label} on {card:#?}"))
}

fn has(card: &Card, label: &str) -> bool {
    card.rows.iter().any(|row| row.label == label)
}

// -- what the data says ----------------------------------------------------------------

#[test]
fn a_rifle_has_its_numbers_and_what_crafting_makes_of_them() {
    let card = card(&["rifle", "rifle_loot"], "");
    assert_eq!(
        (card.kind, card.name.as_str()),
        (CardKind::Weapon, "Model-K2 Rifle")
    );
    assert_eq!(
        (card.tier.as_str(), card.build.as_str()),
        ("common", "5.0.205")
    );
    let figure = |value: &str, label: &str, tone| Figure {
        value: value.to_owned(),
        label: label.to_owned(),
        tone,
        ..Figure::default()
    };
    let figures = [
        figure("154", "DPS", Tone::Plain),
        figure("185", "max craft", Tone::Better),
    ];
    assert_eq!(card.figures, figures);
    let rate = row(&card, "Fire rate");
    assert_eq!((rate.value.as_str(), rate.to.as_str()), ("560", "627 rpm"));
    assert_eq!(row(&card, "Craft from").value, "Corundum, Copper, Dolivine");
    let loot = row(&card, "Loot");
    assert_eq!(
        (&*loot.value, &*loot.detail),
        ("Medium weapon boxes", "about 3.6% per box")
    );
    // Nobody asked a shop, so there is nothing about shops; that there are none is another
    // matter.
    assert!(!has(&card, "Shops") && card.prices.is_none());
    let sold = self::card(&["pistol_shops_nearest"], "");
    assert_eq!(row(&sold, "Shops").value, "None listed");
}

#[test]
fn estimates_say_so() {
    let card = card(&["ship_gun"], "");
    let best = &card.figures[1];
    assert!(best.estimated && best.label.contains("est."), "{best:?}");
    let shot = row(&card, "Damage per shot");
    assert_eq!((shot.to.as_str(), shot.estimated), ("~130", true));
    assert!(card.notes.iter().any(|note| note.contains("estimate")));
    let sure = self::card(&["rifle"], "");
    assert!(!sure.figures[1].estimated && sure.notes.is_empty());
}

#[test]
fn armour_counts_the_damage_let_through() {
    let card = card(&["armor"], "");
    assert_eq!(card.kind, CardKind::Armor);
    assert_eq!(
        (&*card.figures[0].value, &*card.figures[1].value),
        ("60%", "54%")
    );
    assert!(
        card.notes
            .iter()
            .any(|note| note.contains("lower is better"))
    );
    let stun = row(&card, "Stun taken");
    assert_eq!((stun.value.as_str(), stun.to.as_str()), ("40%", "31%"));
    assert!(!has(&card, "Energy taken"), "the same as the headline");
    let heat = row(&card, "Temperature");
    assert_eq!((&*heat.value, &*heat.to), ("-75 to 105", "-93 to 123 °C"));
}

#[test]
fn buying_and_selling_are_not_mixed_up() {
    let ore = card(&["ore_mined", "ore_prices", "ore_signatures"], "");
    assert_eq!((ore.kind, ore.tier.as_str()), (CardKind::Ore, "legendary"));
    let price = &ore.figures[0];
    assert_eq!((&*price.label, &*price.value), ("Sells for", "170,000"));
    assert_eq!(price.detail, "aUEC per SCU at TDD, Orison");
    assert!(!has(&ore, "Buy for"), "nobody sells it");
    assert_eq!(row(&ore, "Scanner").value, "3,170 for each rock");
    let where_to = row(&ore, "Where");
    assert_eq!(where_to.value, "Calliope, Hurston, Arial");
    assert_eq!(where_to.detail, "and 14 more places");

    let ship = card(&["ship", "ship_shops"], "");
    assert_eq!(
        (ship.kind, ship.name.as_str()),
        (CardKind::Ship, "Drake Cutlass Black")
    );
    assert_eq!(row(&ship, "Buy for").value, "2,010,960 aUEC");
    assert_eq!(row(&ship, "Rent for").value, "50,274 aUEC");

    let route = card(&["trade_routes"], "");
    assert_eq!(row(&route, "Buy for").detail, "HDMS-Lathan");
    assert_eq!(row(&route, "Sells for").detail, "TDD, New Babbage");
    // The answer was about the second one.
    let route = card(&["trade_routes"], "Buy at HDMS-Lathan and sell in Orison.");
    assert_eq!(row(&route, "Sells for").detail, "TDD, Orison");
}

#[test]
fn old_prices_say_so_and_give_way_to_fresh_ones() {
    // The cheapest is stale, the next as cheap and fresh.
    let fresh = card(&["armor_shops"], "");
    let price = row(&fresh, "Buy for");
    assert!(
        price.detail.starts_with("FPS Armor Pyro Gateway"),
        "{price:?}"
    );
    assert_eq!(
        (price.tone, fresh.prices.unwrap().stale),
        (Tone::Price, false)
    );
    // But the shop that was spoken of is the one to show.
    let said = card(&["armor_shops"], "5,409 to buy in Lorville.");
    let price = row(&said, "Buy for");
    assert!(price.detail.contains("Tammany and Sons"), "{price:?}");
    assert!(price.detail.contains("old price of 12 Sep"), "{price:?}");
    assert_eq!(price.tone, Tone::Old);
    let other = card(&["armor_shops"], "Not in Lorville, but in Area 18.");
    assert!(row(&other, "Buy for").detail.starts_with("Cubby Area 18"));
    let prices = said.prices.unwrap();
    assert_eq!(
        (prices.updated.as_str(), prices.stale),
        ("2026-09-12", true)
    );
    assert!(said.footer.contains("prices from UEX players, 12 Sep"));
}

#[test]
fn what_players_ask_is_not_a_price() {
    let card = card(&["marketplace"], "");
    let ask = &card.figures[0];
    assert_eq!((&*ask.label, &*ask.value), ("Players ask", "17,500,000"));
    assert_eq!(ask.detail, "aUEC, middle of 58 open offers");
    assert_eq!(row(&card, "Sold out at").value, "16,000,000 aUEC");
    // The other unit is another line, not another price for the same thing.
    assert_eq!(row(&card, "Players ask").value, "60,000,000 aUEC per set");
    assert!(card.notes[0].contains("not confirmed sales"));
}

#[test]
fn a_nearest_match_names_what_was_asked() {
    let card = card(&["armor_nearest"], "");
    assert_eq!(card.name, "Pembroke Backpack RSI Ivory Edition");
    assert_eq!(card.nearest_to, "Pembroke Armor Core");
    assert_eq!(self::card(&["armor"], "").nearest_to, "");
    let scan = self::card(&["scan_nearest"], "");
    assert_eq!(row(&scan, "Ouratite").detail, "1 rock, off by 37");
    assert!(scan.notes[0].contains("closest"));
}

#[test]
fn a_contract_says_what_it_needs_and_gives() {
    let card = card(&["contract", "mission"], "");
    assert_eq!(
        (card.kind, card.name.as_str()),
        (CardKind::Mission, "Clear the Board")
    );
    assert_eq!(row(&card, "Rank needed").value, "Contractor");
    assert_eq!(row(&card, "Blueprint").value, "100% chance of one");
    let way = self::card(&["rifle_obtain"], "");
    assert_eq!(row(&way, "Blueprint").value, "Clear the Board");
    // "calculated" is not an amount.
    assert!(!has(&card, "Pays"));
    let trade = self::card(&["contract_wikelo"], "");
    assert!(
        row(&trade, "Bring")
            .value
            .starts_with("Berry Blend Smoothie, Ermer")
    );
}

// -- what it is about ------------------------------------------------------------------

#[test]
fn nothing_in_particular_has_no_card() {
    for calls in [&["search_many"][..], &["travel"], &["contracts_many"], &[]] {
        assert!(subject(calls, "Fly around a bit.").is_none(), "{calls:?}");
    }
    let odd = |result: &str| ToolCall {
        name: "mcp__starorg-codex__item".to_owned(),
        args: json!({"key": "x"}),
        result: result.to_owned(),
    };
    for result in [
        "",
        "nothing",
        "[1]",
        "{}",
        r#"{"item": []}"#,
        r#"{"item": {"key": "x"}}"#,
    ] {
        assert!(
            Subject::find(&[odd(result)], "", true, None).is_none(),
            "{result}"
        );
    }
}

#[test]
fn of_several_things_it_is_the_one_the_answer_names() {
    let name = |calls: &[&str], answer: &str| subject(calls, answer).map(|s| s.name);
    let two = ["p8_item", "rifle"];
    let k2 = Some("Model-K2 Rifle".to_owned());
    let p8 = Some("P8-AR Rifle".to_owned());
    assert_eq!(name(&two, "The P8-AR, 176 against 154."), p8);
    assert_eq!(name(&two, "The K2 rifle holds more."), k2);
    assert_eq!(name(&two, "Neither."), k2, "the newest");
    // Before the end there is no telling yet.
    let calls = two.map(call);
    assert!(Subject::find(&calls, "The", false, None).is_none());
    // Loose matches: only one of them is sold anywhere, and only one is named.
    let panther = Some("CF-337 Panther Repeater".to_owned());
    assert_eq!(
        name(&["ship_gun_shops"], "36,308 to buy at Area 18."),
        panther
    );
    let contract = name(&["contracts_many"], "Take Alliance Aid: Resource Raiders.");
    assert_eq!(contract.as_deref(), Some("Alliance Aid: Resource Raiders"));
}

#[test]
fn things_compared_have_what_crafting_makes_of_each_and_which_is_best() {
    // Two that were each looked up and that the answer names are a comparison.
    let two = ["p8_item", "rifle"];
    let versus = card(&two, "The P8 hits harder than the K2.");
    assert_eq!(versus.kind, CardKind::Comparison);
    assert_eq!(versus.columns, ["P8-AR", "Model-K2"], "both are rifles");
    assert_eq!(versus.name, "P8-AR Rifle vs Model-K2 Rifle");
    let dps = row(&versus, "DPS");
    assert_eq!(dps.values, ["176", "154"]);
    assert_eq!(dps.to_values[1], "185", "as on the rifle's own card");
    assert_eq!(dps.best, Some(0));
    let rate = row(&versus, "Fire rate");
    assert_eq!((rate.best, rate.best_to), (Some(1), Some(1)));
    assert!(versus.notes.iter().any(|note| note.contains("arrow")));
    // What does not say which way is better has no best.
    assert_eq!(row(&versus, "Mass, kg").best, None);

    // `compare` has the numbers; the card asks for the rest, and takes it as it comes.
    let mut subject = subject(&["comparison"], "").unwrap();
    let plain = subject.card("", false);
    assert!(row(&plain, "DPS").to_values.is_empty());
    assert_eq!(row(&plain, "DPS").best, Some(0));
    let wants = subject.wants();
    let asked = |tool: &str| wants.iter().filter(|want| want.0 == tool).count();
    assert_eq!((asked("item"), asked("where_to_buy")), (2, 2), "{wants:?}");
    subject.learn(&call("rifle"));
    subject.learn(&call("p8_item"));
    let filled = subject.card("", false);
    assert_eq!(filled.columns, versus.columns);
    assert_eq!(row(&filled, "DPS").to_values[1], "185");
    assert!(subject.wants().iter().all(|want| want.0 != "item"));

    // Ships: the price of the one that is sold, and it is the only one to go by.
    let mut ships = self::subject(&["comparison_ships"], "").unwrap();
    ships.learn(&call("ship_shops"));
    let ships = ships.card("", false);
    let price = row(&ships, "Buy for, aUEC");
    assert_eq!(price.values, ["", "2,010,960"]);
    assert_eq!((price.tone, price.best), (Tone::Price, None));
    assert_eq!(row(&ships, "Crew").best, None);
    assert_eq!(row(&ships, "Hull").best, Some(1));
    assert!(
        ships.footer.contains("prices from UEX players"),
        "{ships:?}"
    );
}

#[test]
fn what_was_asked_of_a_thing_decides_its_card() {
    // The answer names what it is made of: the recipe, and where each of it is mined.
    let made = "Corundum for the frame, copper wiring and dolivine lenses.";
    let recipe = subject(&["rifle", "copper_mined"], made).unwrap();
    let crafted = recipe.card(made, false);
    assert_eq!(
        (crafted.kind, crafted.name.as_str()),
        (CardKind::Recipe, "Model-K2 Rifle")
    );
    let wiring = row(&crafted, "Wiring");
    assert_eq!(wiring.value, "Copper");
    assert_eq!(
        wiring.detail,
        "Quality 501 to 1,000. Ship mined on Ignis, Hurston, Pyro I"
    );
    assert_eq!(row(&crafted, "Lenses").value, "Dolivine");
    assert_eq!(row(&crafted, "Fire rate").to, "627");
    let wants = recipe.wants();
    let ores: Vec<&str> = wants
        .iter()
        .filter_map(|want| want.1["ore"].as_str())
        .collect();
    assert_eq!(ores, ["Corundum", "Dolivine"], "copper is known");
    assert!(wants.iter().all(|want| want.0 == "where_mined"));
    // Its numbers, when the answer is about those.
    assert_eq!(card(&["rifle"], "154.").kind, CardKind::Weapon);

    // Only where it is looted was looked up: the boxes, best odds first.
    let loot = card(&["rifle_loot"], "");
    assert_eq!(loot.kind, CardKind::Loot);
    let boxes = &loot.rows[0];
    assert_eq!(
        (boxes.label.as_str(), boxes.value.as_str()),
        ("Medium weapon boxes", "about 3.6%")
    );
    assert!(boxes.detail.starts_with("ASD Delving, Kaboos"), "{boxes:?}");
    assert!(has(&loot, "Weapon rack") && loot.figures.is_empty());
    assert_eq!(card(&["rifle", "rifle_loot"], "").kind, CardKind::Weapon);
}

#[test]
fn a_terminal_has_what_it_pays_and_asks() {
    let subject = subject(&["terminal_prices"], "").unwrap();
    let card = subject.card("", false);
    assert_eq!(
        (card.kind, card.name.as_str()),
        (CardKind::Terminal, "Admin, ARC-L1")
    );
    assert_eq!(card.columns, ["You get", "You pay"]);
    assert_eq!(card.aside, "ArcCorp, Stanton");
    assert_eq!(row(&card, "Dolivine").values, ["150,000", ""]);
    assert_eq!(row(&card, "Waste").values, ["", "229"]);
    assert_eq!(
        card.rows.len(),
        12,
        "what it sells is kept when the rest does not fit"
    );
    assert_eq!(card.rows.last().unwrap().group, "prices");
    assert!(
        card.notes.contains(&"3 more traded here.".to_owned()),
        "{:?}",
        card.notes
    );
    assert!(card.prices.is_some());
    // The rest of what it trades is asked for.
    let wants = subject.wants();
    assert_eq!(wants[0].0, "uex_commodity_prices");
    assert_eq!(
        wants[0].1,
        json!({"terminal": "Admin - ARC-L1", "limit": 50})
    );
    // A commodity's prices are still a commodity's card.
    assert_eq!(
        self::card(&["commodity_prices"], "").kind,
        CardKind::Commodity
    );
}

#[test]
fn reputation_has_the_ranks_and_the_estimate_the_answer_read_off_the_screen() {
    let said = "Your Mercenary Guild rep is about 1,650, only just past the 1,550 that \
                Contractor starts at. The screen shows no number, so I estimated it.";
    let card = card(&["reputation"], said);
    assert_eq!(
        (card.kind, card.name.as_str()),
        (CardKind::Reputation, "Mercenary Guild")
    );
    let figure = |at: usize| {
        (
            card.figures[at].value.as_str(),
            card.figures[at].label.as_str(),
        )
    };
    assert_eq!(figure(0), ("1,650", "your rep, est."));
    assert_eq!(figure(1), ("950", "to Sr. Contractor"));
    assert!(card.figures[0].estimated);
    assert!(card.notes[0].contains("read off the screen"));
    let rank = row(&card, "Contractor");
    assert_eq!((rank.value.as_str(), rank.tone), ("1,550", Tone::Better));
    assert_eq!(row(&card, "Sr. Contractor").tone, Tone::Plain);
    assert_eq!(row(&card, "Per contract").value, "50 to 400");
    assert_eq!(row(&card, "Contracts to go").value, "3 to 19");
    assert!(card.rows.iter().all(|row| !row.label.contains('_')));

    // Without a rank in the answer it is the ladder, and no number is taken from it.
    let ladder = self::card(&["reputation"], "It takes 2,000.");
    assert!(ladder.figures.is_empty() && ladder.notes.is_empty());
    assert_eq!(ladder.rows[0].label, "Applicant");
    // A rank and no number of the player's: what the next one takes.
    let next = self::card(&["reputation"], "You are a Sr. Contractor.");
    assert_eq!(next.figures.len(), 1);
    assert_eq!(next.figures[0].label, "for Veteran Contractor");
    assert_eq!(row(&next, "Sr. Contractor").tone, Tone::Better);
}

#[test]
fn more_about_the_same_thing_adds_to_what_is_known() {
    let before = subject(&["rifle"], "").unwrap();
    let shops = [call("rifle_obtain")];
    let after = Subject::find(&shops, "", true, Some(&before)).unwrap();
    assert!(after.is_same(&before));
    let card = after.card("", false);
    assert_eq!(card.figures[0].value, "154");
    assert_eq!(row(&card, "Blueprint").value, "Clear the Board");
    assert_eq!(card.id, before.card("", false).id);
    // Something else has nothing of it.
    let other = Subject::find(&[call("shield_shops")], "", true, Some(&before)).unwrap();
    assert!(other.card("", false).figures.is_empty());
    // Nor has the same thing of another build.
    let mut old = call("rifle_loot");
    old.result = old.result.replace("5.0.205", "5.0.206");
    let newer = Subject::find(&[old], "", true, Some(&before)).unwrap();
    assert!(newer.card("", false).figures.is_empty());

    for (question, answer, meant) in [
        ("how heavy is it", "3.2 kilos.", true),
        ("and the range", "The K2 rifle reaches 1,100 metres.", true),
        ("what time is it", "Ten past nine.", false),
        ("tell me a joke", "A Vanduul walks into a bar.", false),
        ("where is Hurston", "In Stanton.", false),
    ] {
        assert_eq!(before.still_meant(question, answer), meant, "{question}");
    }
}

// -- keeping and filling it in ---------------------------------------------------------

/// starorg-codex, as far as a card needs it: real answers, and a note of who asked what.
struct Codex {
    url: String,
    seen: Arc<Mutex<Vec<String>>>,
    slow: Arc<Mutex<Duration>>,
}

impl Codex {
    /// `answers`: tool -> the name of its answer in `data/cards`; other tools find nothing.
    fn start(answers: &[(&str, &str)]) -> Self {
        let answers: HashMap<String, String> = answers
            .iter()
            .map(|(tool, name)| ((*tool).to_owned(), call(name).result))
            .collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp/", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let slow: Arc<Mutex<Duration>> = Arc::default();
        let (log, wait) = (Arc::clone(&seen), Arc::clone(&slow));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut head, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let message: Value = serde_json::from_slice(&body).unwrap_or_default();
                let method = message["method"].as_str().unwrap_or("DELETE").to_owned();
                let tool = message["params"]["name"].as_str().unwrap_or_default();
                log.lock().unwrap().push(match method.as_str() {
                    "tools/call" => format!("{tool} {}", message["params"]["arguments"]),
                    _ => method.clone(),
                });
                let result = match method.as_str() {
                    "tools/call" => {
                        std::thread::sleep(*wait.lock().unwrap());
                        let missing = "nothing matches".to_owned();
                        let text = answers.get(tool).unwrap_or(&missing);
                        let content = json!([{"type": "text", "text": text}]);
                        json!({"content": content, "isError": !answers.contains_key(tool)})
                    }
                    _ => json!({"protocolVersion": "2025-03-26", "capabilities": {}}),
                };
                let body = match message.get("id") {
                    Some(id) => json!({"id": id, "result": result}).to_string(),
                    None => String::new(),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nMcp-Session-Id: s1\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self { url, seen, slow }
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }

    /// The tools that were called.
    fn tools(&self) -> Vec<String> {
        let tool = |line: String| line.split_once(" {").map(|(tool, _)| tool.to_owned());
        self.take().into_iter().filter_map(tool).collect()
    }
}

struct Rig {
    cards: Cards,
    events: Subscription,
    backend: BackendConfig,
    _dir: tempfile::TempDir,
}

fn rig(server: &Value, limits: Limits) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("mcp.json");
    let servers = json!({"mcpServers": {"starorg-codex": server}});
    fs::write(&config, servers.to_string()).unwrap();
    let bus = EventBus::new();
    let events = bus.subscribe_with(&SubscribeOptions {
        events: vec![EventKind::Card],
        ..SubscribeOptions::default()
    });
    Rig {
        cards: Cards::with(bus, limits),
        events,
        backend: BackendConfig {
            mcp_config: Some(config),
            allowed_tools: vec!["mcp__starorg-codex".to_owned()],
            ..BackendConfig::default()
        },
        _dir: dir,
    }
}

impl Rig {
    fn hosted(codex: &Codex) -> Self {
        rig(
            &json!({"type": "http", "url": codex.url}),
            Limits::default(),
        )
    }

    /// Answer a question in one go, as the pipeline does.
    fn turn(&self, question: &str, calls: &[&str], answer: &str) {
        let mut turn = self.cards.begin(false);
        let calls: Vec<ToolCall> = calls.iter().map(|name| call(name)).collect();
        self.run(&mut turn, question, &calls, answer);
    }

    fn run(&self, turn: &mut Turn, question: &str, calls: &[ToolCall], answer: &str) {
        turn.found(calls, answer, || self.backend.clone());
        turn.finish(question, answer, || self.backend.clone());
    }

    fn next(&self) -> Event {
        let event = self.events.recv_timeout(Duration::from_secs(10)).unwrap();
        event.expect("a card within 10 s")
    }

    fn card(&self) -> Card {
        serde_json::from_str(&self.next().payload).unwrap()
    }

    /// The card once nothing more is coming.
    fn filled(&self) -> Card {
        loop {
            let card = self.card();
            if !card.partial {
                return card;
            }
        }
    }

    fn quiet(&self) -> bool {
        let wait = Duration::from_millis(100);
        self.events.recv_timeout(wait).unwrap().is_none()
    }
}

const RIFLE: [(&str, &str); 2] = [("item", "p8_item"), ("where_to_buy", "p8_shops")];

#[test]
fn asked_only_where_to_buy_it_the_card_still_gets_its_numbers() {
    let codex = Codex::start(&RIFLE);
    let rig = Rig::hosted(&codex);
    rig.turn(
        "where can I buy a P8",
        &["p8_shops"],
        "Nobody sells the P8-AR.",
    );
    // At once with what is known.
    let first = rig.card();
    assert!(first.partial && first.figures.is_empty());
    assert_eq!(row(&first, "Shops").value, "None listed");
    let card = rig.filled();
    assert_eq!(
        (card.id.as_str(), card.figures[0].value.as_str()),
        (&*first.id, "176")
    );
    assert_eq!(row(&card, "Shops").value, "None listed");
    eventually("the session to be ended", || {
        codex.seen.lock().unwrap().contains(&"DELETE".to_owned())
    });
    let seen = codex.take();
    assert_eq!(
        seen.iter().filter(|m| *m == "initialize").count(),
        1,
        "{seen:?}"
    );
    assert!(seen.contains(&r#"item {"key":"behr_rifle_ballistic_02_civilian"}"#.to_owned()));
    assert!(
        !seen.iter().any(|m| m.starts_with("where_to_buy")),
        "known: {seen:?}"
    );

    // Again: it is all kept, what was not found too, and no session is opened.
    rig.turn(
        "where can I buy a P8",
        &["p8_shops"],
        "Nobody sells the P8-AR.",
    );
    assert_eq!(rig.filled().figures[0].value, "176");
    assert_eq!(codex.take(), Vec::<String>::new());
}

#[test]
fn a_follow_up_keeps_the_card_and_another_subject_ends_it() {
    let codex = Codex::start(&[]);
    let rig = Rig::hosted(&codex);
    rig.turn("what does the K2 do", &["rifle"], "154.");
    let card = rig.filled();
    assert!(rig.cards.event().is_some());
    rig.turn("how heavy is it", &[], "3.2 kilos.");
    assert_eq!(rig.card().id, card.id);
    rig.turn("tell me a joke", &[], "No.");
    assert_eq!(rig.next().payload, "");
    assert_eq!(rig.cards.event(), None);
    let last: Value = serde_json::from_str(&rig.cards.show_last("q", "No.").payload).unwrap();
    assert_eq!(last, json!({"question": "q", "answer": "No."}));
}

#[test]
fn a_lookup_that_finds_nothing_does_not_end_the_others() {
    let codex = Codex::start(&[("where_found", "rifle_loot")]);
    let rig = Rig::hosted(&codex);
    rig.turn("what does the K2 do", &["rifle"], "154.");
    let first = rig.card();
    assert!(rig.filled().rows.len() > first.rows.len());
    assert_eq!(codex.tools(), ["where_to_buy", "where_found"]);
}

#[test]
fn only_what_the_module_allows_is_looked_up() {
    let codex = Codex::start(&RIFLE);
    let mut rig = Rig::hosted(&codex);
    rig.backend.allowed_tools = vec!["mcp__starorg-codex__where_found".to_owned()];
    rig.turn("where can I buy a P8", &["p8_shops"], "Nobody sells it.");
    assert!(rig.filled().figures.is_empty());
    assert_eq!(codex.tools(), ["where_found"]);
    rig.backend.allowed_tools.clear();
    rig.turn("and a K2", &["rifle"], "154.");
    rig.filled();
    assert_eq!(
        codex.take().iter().filter(|m| *m == "initialize").count(),
        0
    );
}

#[test]
fn a_new_question_ends_the_filling_in_and_nothing_waits_for_it() {
    let codex = Codex::start(&RIFLE);
    let rig = Rig::hosted(&codex);
    *codex.slow.lock().unwrap() = Duration::from_millis(400);
    let started = Instant::now();
    rig.turn("where can I buy a P8", &["p8_shops"], "Nobody sells it.");
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "the answer waited"
    );
    assert!(rig.card().partial);
    eventually("the first lookup", || {
        !codex.seen.lock().unwrap().is_empty()
    });
    let mut next = rig.cards.begin(false);
    eventually("the session to end", || {
        codex.seen.lock().unwrap().contains(&"DELETE".to_owned())
    });
    assert!(codex.tools().len() <= 1);
    rig.cards.close(); // the lookup under way has come to its end
    assert!(rig.quiet(), "a card that went into the next answer");
    // It says that no more is coming to whoever asks for it, or goes on with it.
    let kept: Card = serde_json::from_str(&rig.cards.event().unwrap().payload).unwrap();
    assert!(!kept.partial && kept.figures.is_empty());
    let last = rig
        .cards
        .show_last("where can I buy a P8", "Nobody sells it.");
    let last: Value = serde_json::from_str(&last.payload).unwrap();
    assert_eq!(last["card"]["partial"], false);
    rig.run(&mut next, "a joke", &[], "No.");
    assert_eq!(rig.next().payload, "");
}

#[test]
fn an_answer_that_was_overtaken_fills_nothing_in() {
    let codex = Codex::start(&RIFLE);
    let rig = Rig::hosted(&codex);
    let mut old = rig.cards.begin(false);
    let _new = rig.cards.begin(false);
    let calls = [call("p8_shops")];
    rig.run(&mut old, "where can I buy a P8", &calls, "Nobody sells it.");
    assert!(!rig.card().partial);
    assert!(rig.quiet());
    assert_eq!(codex.take(), Vec::<String>::new());
}

#[test]
fn a_cancel_ends_the_filling_in_and_the_card_says_so() {
    let codex = Codex::start(&RIFLE);
    let rig = Rig::hosted(&codex);
    *codex.slow.lock().unwrap() = Duration::from_millis(400);
    rig.turn("where can I buy a P8", &["p8_shops"], "Nobody sells it.");
    assert!(rig.card().partial);
    eventually("the first lookup", || {
        !codex.seen.lock().unwrap().is_empty()
    });
    rig.cards.stop_filling();
    let last = rig.card();
    assert!(!last.partial && last.figures.is_empty());
    rig.cards.close();
    assert!(rig.quiet(), "once is enough");
}

#[test]
fn a_server_that_is_slow_or_gone_costs_the_rest_of_the_card_only() {
    let codex = Codex::start(&RIFLE);
    *codex.slow.lock().unwrap() = Duration::from_secs(30);
    let limits = Limits {
        budget: Duration::from_millis(500),
        patience: Duration::from_millis(200),
        ..Limits::default()
    };
    for server in [
        json!({"url": codex.url}),
        common::dead(),
        json!({"url": ""}),
    ] {
        let rig = rig(&server, limits);
        let started = Instant::now();
        rig.turn("where can I buy a P8", &["p8_shops"], "Nobody sells it.");
        assert_eq!(row(&rig.filled(), "Shops").value, "None listed");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(rig.quiet());
    }
}

#[test]
fn a_local_server_can_fill_it_in_too() {
    let script = format!(
        r#"
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" in m:
        name = m["params"].get("name")
        found = name == "item"
        text = open({:?}).read() if found else "nothing"
        content = [{{"type": "text", "text": json.dumps(json.loads(text)["result"]) if found else text}}]
        print(json.dumps({{"id": m["id"], "result": {{"content": content, "isError": not found}}}}), flush=True)
"#,
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/cards/p8_item.json")
    );
    let program = if python().exists() {
        python()
    } else {
        PathBuf::from("python3")
    };
    let server = json!({"command": program, "args": ["-c", script]});
    let rig = rig(&server, Limits::default());
    rig.turn("where can I buy a P8", &["p8_shops"], "Nobody sells it.");
    assert_eq!(rig.filled().figures[0].value, "176");
}

// -- who may see it --------------------------------------------------------------------

#[test]
fn a_private_answer_is_marked_from_when_it_is_known_and_so_is_its_card() {
    let codex = Codex::start(&[]);
    let rig = Rig::hosted(&codex);
    let mark = |payload: &str| {
        let event = rig.cards.marked(Event::new(EventKind::Append, payload));
        (event.private, event.squad)
    };
    let mut turn = rig.cards.begin(true);
    assert_eq!(mark("Your"), (false, true));
    turn.found(&[call("rifle")], "Your", || rig.backend.clone());
    assert!(!rig.next().private);
    rig.cards.keep_private();
    assert_eq!(
        mark("base"),
        (true, false),
        "not for the squad's screens either"
    );
    assert!(rig.cards.event().unwrap().private);
    turn.finish("q", "Your base", || rig.backend.clone());
    drop(turn);
    // The server had nothing to add, which may come before or after the end.
    let wait = Duration::from_millis(300);
    while let Some(event) = rig.events.recv_timeout(wait).unwrap() {
        assert!(event.private);
    }
    assert_eq!(mark("next"), (false, false));
    let last = rig.cards.show_last("q", "Your base");
    assert!(last.private);
    // Two at once: the narrower of the two holds for both.
    let (_a, _b) = (rig.cards.begin(true), rig.cards.begin(false));
    assert_eq!(mark("x"), (false, false));
}

#[test]
fn the_squad_is_reached_by_its_channels_only() {
    let mut tts = TtsConfig::default();
    let me = ["me".to_owned()];
    let both = ["me".to_owned(), "squad".to_owned()];
    assert!(!reaches_squad(&tts, &both), "the channel is off");
    tts.channels[1].enabled = true;
    assert!(reaches_squad(&tts, &both) && !reaches_squad(&tts, &me));
    // By any other name: it is what is only used to ask for the squad.
    for list in tts.routes.values_mut() {
        for name in list.iter_mut().filter(|name| *name == "squad") {
            "org".clone_into(name);
        }
    }
    "org".clone_into(&mut tts.channels[1].name);
    "voice".clone_into(&mut tts.channels[1].target);
    let org = ["org".to_owned()];
    assert!(reaches_squad(&tts, &org));
    let voice = tts.routes.get_mut("ask_voice").unwrap();
    voice.push("org".to_owned());
    assert!(!reaches_squad(&tts, &org));
    tts.enabled = false;
    tts.channels[1].name = "squad".to_owned();
    assert!(!reaches_squad(&tts, &both), "nothing is spoken at all");
}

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
const SHOWCASE: [(&str, &[&str], &str); 44] = [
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
    ("trade", &["trade_vanduul"], ""),
    ("trade-ship", &["trade_polaris"], ""),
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
    (
        "shop",
        &["place_shops"],
        "Grim HEX's pharmacy has the MedPen for 265.",
    ),
    ("blueprint", &["pools_palatino"], ""),
    ("travel", &["travel_ship"], ""),
    ("travel-drives", &["travel_atlas", "travel_xl1"], ""),
    ("crime", &["crime_murder"], ""),
    ("crimes", &["crime_trespass"], ""),
    ("place", &["planet_daymar", "terminals_daymar"], ""),
    ("place-grounds", &["planet_nyx"], ""),
    ("terminals", &["terminals_hurston"], ""),
    (
        "site",
        &["site_sigma"],
        "Liberated Stronghold Sigma is a First Legion compound in Nyx I's Eastern Expanse.",
    ),
    (
        "site-loot",
        &["site_sigma"],
        "Its command building can have ship components, like the Polar cooler.",
    ),
    ("site-noloot", &["site_noloot"], ""),
    ("cargo", &["cargo_caterpillar"], ""),
    ("cargo-ships", &["cargo_ships"], ""),
    ("trade-run", &["cargo_caterpillar", "trade_routes"], ""),
    (
        "trade-run-trip",
        &["cargo_hull_c", "trade_routes", "travel_ship"],
        "",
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

/// The cards live results make, to check them by hand: every `*.json` in the folder
/// `GAMEHAIL_CARDS_IN` names is one lookup, `{"tool", "args", "result", "answer"?, "turn"?}`,
/// its result as the tool gave it or as the JSON text of that. Files of one `turn` are one
/// turn's lookups in the order of their names, with the last one's `answer`; a file without a
/// `turn` is a turn of its own. A line of JSON for each turn: what it was about, what its card
/// would look up next, and the card, `null` when there is none or it says nothing but a name.
/// The results are not made to look new: old prices stay old.
#[test]
#[ignore = "reads the folder GAMEHAIL_CARDS_IN names"]
fn cards_from_a_folder() {
    let folder = std::env::var_os("GAMEHAIL_CARDS_IN").expect("GAMEHAIL_CARDS_IN: a folder");
    let mut files: Vec<PathBuf> = fs::read_dir(&folder)
        .expect("a folder")
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    // Each turn with its files, in the order of the first of them.
    let mut turns: Vec<(Value, Vec<(PathBuf, Value)>)> = Vec::new();
    for path in files {
        let data: Value = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null);
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let turn = match &data["turn"] {
            Value::Null => json!(stem),
            turn => turn.clone(),
        };
        match turns.iter_mut().find(|(known, _)| *known == turn) {
            Some((_, files)) => files.push((path, data)),
            None => turns.push((turn, vec![(path, data)])),
        }
    }
    for (turn, files) in turns {
        let mut calls = Vec::new();
        let mut wrong = None;
        for (path, data) in &files {
            let result = match &data["result"] {
                Value::String(text) => text.clone(),
                result => result.to_string(),
            };
            let tool = data["tool"].as_str().unwrap_or_default();
            let parsed: Option<Value> = serde_json::from_str(&result).ok();
            if tool.is_empty() || !parsed.is_some_and(|r| r.is_object()) {
                wrong = Some(format!(
                    "{}: no tool, or a result that is not an object",
                    path.display()
                ));
                break;
            }
            let name = if tool.starts_with("mcp__") {
                tool.to_owned()
            } else {
                format!("mcp__starorg-codex__{tool}")
            };
            calls.push(ToolCall {
                name,
                args: data["args"].clone(),
                result,
            });
        }
        if let Some(error) = wrong {
            println!("{}", json!({"turn": turn, "error": error}));
            continue;
        }
        let answer = files
            .last()
            .and_then(|(_, data)| data["answer"].as_str())
            .unwrap_or_default();
        let subject = Subject::find(&calls, answer, true, None);
        let wants: Vec<Value> = subject
            .iter()
            .flat_map(Subject::wants)
            .map(|(tool, args)| json!([tool, args]))
            .collect();
        let card = subject
            .as_ref()
            .map(|subject| subject.card(answer, false))
            .filter(|card| !card.figures.is_empty() || !card.rows.is_empty());
        let line = json!({
            "turn": turn,
            "subject": subject.as_ref().map(|subject| subject.name.clone()),
            "wants": wants,
            "card": card,
        });
        println!("{line}");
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
    // A page of rocks on bodies: how many more places is not known.
    assert_eq!(where_to.detail, "and more places");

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
    // Nothing to bring, so a contract and no trade; one that takes things is a trade.
    assert_eq!(self::card(&["contract_wikelo"], "").kind, CardKind::Trade);
}

/// Label, value and group of each line.
fn lines(card: &Card) -> Vec<(&str, &str, &str)> {
    let rows = card.rows.iter();
    rows.map(|r| (r.label.as_str(), r.value.as_str(), r.group.as_str()))
        .collect()
}

#[test]
fn a_trade_has_a_line_for_each_thing_to_bring_and_each_given() {
    let card = card(&["trade_atls"], "");
    assert_eq!(
        (card.kind, card.name.as_str(), card.subtitle.as_str()),
        (CardKind::Trade, "ATLS Cool Metal Color", "Wikelo trade")
    );
    // Class names stay as the data has them, tidied: no name is made up.
    assert_eq!(
        lines(&card),
        [
            ("Argo Atls", "1", "stats"),
            ("Wikelo Favor", "1", "stats"),
            ("Carinite (Pure)", "1", "stats"),
            ("Argo Atls Geo Collector Grad03", "1", "sources"),
            ("Reputation", "+20", "sources"),
            ("Finish first", "1 earlier contract", "stats"),
        ]
    );
    assert_eq!(row(&card, "Reputation").detail, "Wikelo");
    assert!(card.figures.is_empty() && card.notes.is_empty());

    // More than fits: the things to bring give way, never the things given.
    let card = self::card(&["trade_vanduul"], "");
    assert_eq!(
        lines(&card),
        [
            ("Vanduul Plating", "15", "stats"),
            ("Vanduul Metal", "15", "stats"),
            ("Testudo Arms Turfwar", "1", "stats"),
            ("Testudo Backpack Turfwar", "1", "stats"),
            ("And", "3 more", "stats"),
            ("Testudo Helmet Clanguard", "1", "sources"),
            ("Testudo Arms Clanguard", "1", "sources"),
            ("Testudo Core Clanguard", "1", "sources"),
            ("Testudo Legs Clanguard", "1", "sources"),
            ("Testudo Backpack Clanguard", "1", "sources"),
            ("Reputation", "+25", "sources"),
            ("Finish first", "1 earlier contract", "stats"),
        ]
    );
    // What the server's list leaves out counts too.
    let ship = self::card(&["trade_polaris"], "");
    assert_eq!(ship.rows.len(), 12);
    assert_eq!(
        (ship.rows[7].label.as_str(), ship.rows[8].label.as_str()),
        ("RCMBNT-PWL-1", "And")
    );
    assert_eq!(ship.rows[8].value, "5 more");
    assert_eq!(
        lines(&ship)[9..],
        [
            ("Rsi Polaris Collector Military", "1", "sources"),
            ("Reputation", "+1,000", "sources"),
            ("Finish first", "1 earlier contract", "stats"),
        ]
    );
    // One that gives nothing has its things to bring all the same.
    let hungry = self::card(&["contract_wikelo"], "");
    assert_eq!(
        lines(&hungry),
        [
            ("Berry Blend Smoothie", "1", "stats"),
            ("Ermer Family Farms Fat Free Ice Cream", "1", "stats"),
            ("Finish first", "1 earlier contract", "stats"),
        ]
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
    // A page of the places, not all of them: how many more is not known.
    assert_eq!(
        wiring.detail,
        "Quality 501 to 1,000. Ship mined on Ignis, Hurston, Pyro I and more"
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
        json!({"terminal": "Admin - ARC-L1", "limit": 50, "cursor": "14"})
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
fn a_trip_has_its_time_and_distance_and_each_drive_side_by_side() {
    let card = card(&["travel_ship"], "");
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (
            CardKind::Travel,
            "Area18 to Port Tressler",
            "trip area18 to port tressler"
        )
    );
    assert_eq!(
        (card.subtitle.as_str(), card.aside.as_str()),
        ("Quantum travel", "Stanton")
    );
    let figures: Vec<(&str, &str, bool)> = card
        .figures
        .iter()
        .map(|f| (f.value.as_str(), f.label.as_str(), f.estimated))
        .collect();
    assert_eq!(
        figures,
        [
            ("4 min 58 s", "quantum time, est.", true),
            ("59.5 Gm", "distance", false)
        ]
    );
    let lines: Vec<(&str, &str)> = card
        .rows
        .iter()
        .map(|r| (r.label.as_str(), r.value.as_str()))
        .collect();
    assert_eq!(
        lines,
        [
            ("Ship", "Drake Cutlass Black"),
            ("Drive", "Odyssey"),
            ("Top speed", "238,314 km/s"),
            ("Spool up", "6.9 s"),
            ("Cooldown", "14.3 s"),
        ]
    );
    assert_eq!(
        card.notes,
        [
            "Area18 is measured at ArcCorp: the distance is off by up to its size.",
            "Quantum time is an estimate: top speed and spool, no routing around planets.",
        ]
    );
    assert!(card.columns.is_empty() && card.prices.is_none());

    // Timed for two drives: a column each, the best bold.
    let both = self::card(&["travel_atlas", "travel_xl1", "travel_atlas"], "");
    assert_eq!(both.kind, CardKind::Travel);
    assert_eq!(
        both.columns,
        ["XL-1", "Atlas"],
        "each once, the newest last"
    );
    assert_eq!(both.figures.len(), 1);
    assert_eq!(both.figures[0].value, "20.3 Gm");
    let time = row(&both, "Quantum time, est.");
    assert_eq!(
        (time.values.clone(), time.best),
        (
            vec!["1 min 53 s".to_owned(), "1 min 49 s".to_owned()],
            Some(1)
        )
    );
    assert_eq!(row(&both, "Top speed, km/s").best, Some(0));
    assert_eq!(row(&both, "Cooldown, s").values, ["10.4", "7.6"]);

    // A distance alone, or two systems apart, is no trip to show.
    for calls in [&["travel"][..], &["travel_systems"]] {
        assert!(subject(calls, "").is_none(), "{calls:?}");
    }
}

#[test]
fn a_hold_has_its_scu_and_a_line_for_each_grid() {
    let card = card(&["cargo_caterpillar"], "");
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (CardKind::Cargo, "Drake Caterpillar", "caterpillar")
    );
    assert_eq!(
        (card.subtitle.as_str(), card.aside.as_str()),
        ("Cargo hold", "14 grids")
    );
    assert_eq!(figures(&card), [("576 SCU", "cargo")]);
    assert_eq!(
        values(&card),
        [
            ("Nose", "1 grid", ""),
            ("Nose Access", "1 grid", ""),
            ("Module", "4 grids", ""),
            ("Module Walkway", "4 grids", ""),
            ("Module Ladder", "4 grids", ""),
        ]
    );
    assert!(card.prices.is_none() && card.notes.is_empty());
    // Nothing more is looked up for it: the hold is all that was asked.
    assert!(subject_of(&["cargo_caterpillar"], "").wants().is_empty());

    // A grid with no name of its own is the hold.
    let hull = self::card(&["cargo_hull_c"], "");
    assert_eq!(
        values(&hull),
        [("Hold", "8 grids", ""), ("Outer", "8 grids", "")]
    );
    assert_eq!(figures(&hull), [("4,608 SCU", "cargo")]);

    // A server that knows each grid says what one holds and the largest box it takes, and
    // what putting a full load aboard takes.
    let mut known = call("cargo_hull_c");
    known.result = known
        .result
        .replace(
            r#""size":1,"count":8}"#,
            r#""size":1,"count":8,"cells":[8,8,6],"scu":288,"largestBoxScu":32}"#,
        )
        .replace(
            r#""loading":"#,
            r#""fullLoad":{"boxes":{"32":144},"boxCount":144,"loadSeconds":2712,"unloadSeconds":2712,"auec":9000},"loading":"#,
        );
    let known = Subject::find(&[known], "", true, None).expect("a subject");
    let known = known.card("", false);
    assert_eq!(
        values(&known),
        [
            ("Hold", "8 × 288 SCU", "Boxes up to 32 SCU"),
            ("Outer", "8 × 288 SCU", "Boxes up to 32 SCU"),
            ("Auto-load, est.", "45 min 12 s", "144 boxes, 9,000 aUEC"),
        ]
    );
    assert_eq!(known.notes.len(), 1);

    // A ship without one says so.
    let none = self::card(&["cargo_gladius"], "");
    assert_eq!(none.kind, CardKind::Cargo);
    assert_eq!(figures(&none), [("0 SCU", "cargo")]);
    assert_eq!(values(&none), [("Grids", "None", "")]);
    assert_eq!(none.aside, "");

    // Looked up as a ship too, it is the ship's card, which has its cargo.
    let mut cargo = call("cargo_c2");
    cargo.result = cargo
        .result
        .replace("Crusader C2 Hercules Starlifter", "Drake Cutlass Black");
    let both = Subject::find(&[call("ship"), cargo], "", true, None).expect("a subject");
    let ship = both.card("", false);
    assert_eq!(
        (ship.kind, row(&ship, "Cargo").value.as_str()),
        (CardKind::Ship, "46 SCU")
    );
}

#[test]
fn the_ships_that_hold_so_much_are_a_line_each_largest_first() {
    let card = card(&["cargo_ships"], "");
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (
            CardKind::CargoShips,
            "Ships with 500 SCU or more",
            "haulers 500"
        )
    );
    assert_eq!(
        (card.subtitle.as_str(), card.aside.as_str()),
        ("Cargo ships", "Largest first")
    );
    assert_eq!(figures(&card), [("17", "ships")]);
    assert_eq!(card.rows.len(), 12);
    assert_eq!(
        values(&card)[..2],
        [
            ("MISC Hull C", "4,608 SCU", ""),
            ("Drake Ironclad", "2,200 SCU", "")
        ]
    );
    assert_eq!(card.notes, ["5 more ships."]);
    assert!(subject_of(&["cargo_ships"], "").wants().is_empty());
}

#[test]
fn a_route_with_a_ship_is_a_run_of_one_load() {
    // The best is the one that makes the most of this hold, which is not the first.
    let card = card(&["cargo_caterpillar", "trade_routes"], "");
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (CardKind::TradeRun, "Laranite", "route laranite")
    );
    assert_eq!(
        (card.subtitle.as_str(), card.aside.as_str()),
        ("Trade run", "Drake Caterpillar")
    );
    assert_eq!(card.figures.len(), 1);
    let profit = &card.figures[0];
    assert_eq!(
        (
            profit.value.as_str(),
            profit.label.as_str(),
            profit.detail.as_str(),
            profit.tone
        ),
        ("979,200", "Profit", "aUEC a run, 576 SCU", Tone::Price)
    );
    assert_eq!(
        values(&card),
        [
            ("Buy for", "7,400 aUEC per SCU", "ArcCorp Mining Area 045"),
            ("Sells for", "9,100 aUEC per SCU", "TDD, New Babbage"),
            ("Money needed", "4,262,400 aUEC", ""),
            ("Load", "576 SCU", "A full hold"),
        ]
    );
    assert_eq!(
        card.notes,
        ["One load: what the hold fits, the origin has and the destination takes."]
    );
    assert!(card.prices.is_some());

    // A hold larger than what there is: the load is all the origin has.
    let hull = self::card(&["trade_routes", "cargo_hull_c"], "");
    assert_eq!(hull.kind, CardKind::TradeRun);
    assert_eq!(hull.figures[0].value, "1,636,950");
    let load = row(&hull, "Load");
    assert_eq!(
        (load.value.as_str(), load.detail.as_str()),
        ("1,050 of 4,608 SCU", "All HDMS-Lathan has")
    );
    assert_eq!(row(&hull, "Money needed").value, "7,918,050 aUEC");

    // The ends the answer names are the run, whatever is best.
    let named = self::card(
        &["cargo_caterpillar", "trade_routes"],
        "Buy at HDMS-Lathan and sell at Area 18.",
    );
    assert_eq!(row(&named, "Sells for").detail, "TDD, Area 18");
    assert_eq!(named.figures[0].value, "782,784");

    // The trip looked up with them is a line of it, and no card of its own.
    let timed = self::card(&["cargo_hull_c", "trade_routes", "travel_ship"], "");
    assert_eq!(timed.kind, CardKind::TradeRun);
    let time = row(&timed, "Quantum time, est.");
    assert_eq!(
        (time.value.as_str(), time.detail.as_str()),
        ("4 min 58 s", "Area18 to Port Tressler")
    );
    assert_eq!(timed.notes.len(), 2);

    // A ship without a hold makes no run of it; a route alone stays what it was.
    let none = self::card(&["cargo_gladius", "trade_routes"], "");
    assert_eq!(none.kind, CardKind::TradeRoute);
    let alone = self::card(&["trade_routes"], "");
    assert_eq!(
        (alone.kind, alone.aside.as_str()),
        (CardKind::TradeRoute, "")
    );
    assert!(!has(&alone, "Load"));
}

#[test]
fn a_run_has_what_its_prices_have_been_and_not_only_the_last_one() {
    let said = "Buy at Everus Harbor and sell at Terra Gateway.";
    // The card asks for the commodity's prices itself.
    let bare = subject_of(&["cargo_hull_c", "carbon_routes"], said);
    assert_eq!(
        bare.wants(),
        [(
            "uex_commodity_prices",
            json!({"commodity": "Carbon", "limit": 50})
        )]
    );
    let names = ["cargo_hull_c", "carbon_routes", "carbon_prices_ranged"];
    assert!(subject_of(&names, said).wants().is_empty());
    let card = card(&names, said);
    assert_eq!(
        (card.kind, card.name.as_str()),
        (CardKind::TradeRun, "Carbon")
    );
    assert_eq!(card.figures[0].value, "741,888");
    assert_eq!(
        values(&card),
        [
            ("Buy for", "269 aUEC per SCU", "Admin, Everus Harbor"),
            (
                "Sells for",
                "430 aUEC per SCU",
                "Admin, Terra Gateway (Stanton)"
            ),
            ("Money needed", "1,239,552 aUEC", ""),
            ("Mean profit", "460,800 aUEC", "Buy 272, sell 372 per SCU"),
            ("Lowest profit", "138,240 aUEC", "Buy 300, sell 330 per SCU"),
            ("Load", "4,608 SCU", "A full hold"),
        ]
    );
    assert!(
        card.notes
            .iter()
            .any(|note| note.contains("nearer the mean"))
    );
    let prices = card.prices.expect("prices");
    assert!(!prices.updated.is_empty() && !prices.stale);

    // What the destination takes is its own row's, not the route's: 6,993 SCU here.
    let mut big = call("cargo_hull_c");
    big.result = big.result.replace("4608", "9000");
    let calls = [big, call("carbon_routes"), call("carbon_prices_ranged")];
    let run = Subject::find(&calls, said, true, None).expect("a subject");
    let load = run.card(said, false);
    let load = row(&load, "Load");
    assert_eq!(
        (load.value.as_str(), load.detail.as_str()),
        (
            "6,993 of 9,000 SCU",
            "All Admin, Terra Gateway (Stanton) takes"
        )
    );

    // A server that gives the last price only: no range, and nothing made up.
    let plain = self::card(&["cargo_hull_c", "carbon_routes", "carbon_prices"], said);
    assert!(!has(&plain, "Mean profit") && !has(&plain, "Lowest profit"));
    assert_eq!(plain.figures[0].value, "741,888");
}

#[test]
fn a_commodity_has_what_its_price_has_been_where_the_server_says() {
    let card = card(&["carbon_prices_ranged"], "");
    assert_eq!(card.kind, CardKind::Commodity);
    assert_eq!(
        values(&card),
        [
            // The best sale is the headline; its mean and range follow.
            ("Sells for, mean", "372 aUEC per SCU", "330 to 430"),
            ("Buy for", "235 aUEC per SCU", "Admin, Checkmate"),
        ]
    );
    // Checkmate's 235 never moved, so there is no range to give; a server with the last
    // price only gives none anywhere.
    let plain = self::card(&["carbon_prices"], "");
    assert!(!has(&plain, "Sells for, mean") && has(&plain, "Buy for"));
}

#[test]
fn an_ores_rock_signature_alone_is_a_card_with_what_its_clusters_read() {
    let said = "Quantainium rocks scan at 3170.";
    let card = card(&["ore_signatures"], said);
    assert_eq!(
        (card.kind, card.name.as_str(), card.subtitle.as_str()),
        (
            CardKind::Scan,
            "Quantainium (Raw)",
            "Rock signature, ship mining"
        )
    );
    assert_eq!(card.tier.to_lowercase(), "legendary");
    assert_eq!(
        (
            card.figures[0].value.as_str(),
            card.figures[0].detail.as_str()
        ),
        ("3,170", "one rock")
    );
    assert_eq!(
        values(&card),
        [
            ("2 rocks", "6,340", ""),
            ("3 rocks", "9,510", ""),
            ("4 rocks", "12,680", ""),
            ("5 rocks", "15,850", ""),
            ("6 rocks", "19,020", ""),
            ("Can hold", "Quantainium, Beryl", ""),
        ]
    );
    assert!(subject_of(&["ore_signatures"], said).wants().is_empty());

    // Several rocks, or the whole table: a line each, with its clusters beside it.
    let mut table = call("ore_signatures");
    let mut data: Value = serde_json::from_str(&table.result).unwrap();
    let gold = json!({"signature": 3585, "kind": "ship", "names": ["Gold (Ore)"]});
    data["signatures"].as_array_mut().unwrap().push(gold);
    (table.args, table.result) = (json!({}), data.to_string());
    let all = Subject::find(&[table], "", true, None).expect("a subject");
    let all = all.card("", false);
    assert_eq!(all.name, "Rock signatures");
    assert_eq!(
        values(&all),
        [
            (
                "Quantainium (Raw)",
                "3,170",
                "Clusters: 6,340, 9,510, 12,680"
            ),
            ("Gold (Ore)", "3,585", "Clusters: 7,170, 10,755, 14,340"),
        ]
    );

    // With the ore looked up too it is a line of the ore's card, as before.
    let ore = self::card(&["ore_mined", "ore_prices", "ore_signatures"], "");
    assert_eq!(ore.kind, CardKind::Ore);
    let scanner = row(&ore, "Scanner");
    assert_eq!(
        (scanner.value.as_str(), scanner.detail.as_str()),
        ("3,170 for each rock", "Clusters: 6,340, 9,510, 12,680")
    );
}

#[test]
fn the_ship_asked_about_stays_for_the_next_route_and_a_route_for_the_next_ship() {
    let find = |names: &[&str], before: Option<&Subject>| {
        let calls: Vec<ToolCall> = names.iter().map(|name| call(name)).collect();
        Subject::find(&calls, "", true, before).expect("a subject")
    };
    // A hold, then a route: run with that ship.
    let hold = find(&["cargo_caterpillar"], None);
    let run = find(&["trade_routes"], Some(&hold));
    let card = run.card("", false);
    assert_eq!(
        (card.kind, card.aside.as_str()),
        (CardKind::TradeRun, "Drake Caterpillar")
    );
    // A route, then a hold: that route, with this ship. Then another ship: with that one.
    let route = find(&["trade_routes"], None);
    assert_eq!(route.card("", false).kind, CardKind::TradeRoute);
    let run = find(&["cargo_c2"], Some(&route));
    let card = run.card("", false);
    assert_eq!(
        (card.kind, card.name.as_str(), card.aside.as_str()),
        (
            CardKind::TradeRun,
            "Laranite",
            "Crusader C2 Hercules Starlifter"
        )
    );
    assert_eq!(card.figures[0].detail, "aUEC a run, 696 SCU");
    let next = find(&["cargo_caterpillar"], Some(&run));
    assert_eq!(next.card("", false).aside, "Drake Caterpillar");
    // With anything else looked up beside the hold, the turn is about what it is about.
    let ship = find(&["cargo_hull_c", "rifle"], Some(&route));
    assert_ne!(ship.card("", false).kind, CardKind::TradeRun);
}

#[test]
fn a_crime_has_whether_it_is_a_felony_its_crimestat_and_the_late_fine() {
    let card = card(&["crime_murder"], "");
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (CardKind::Crime, "Homicide", "crime homicide")
    );
    assert_eq!(card.subtitle, "Felony");
    let figures: Vec<(&str, &str)> = card
        .figures
        .iter()
        .map(|f| (f.value.as_str(), f.label.as_str()))
        .collect();
    assert_eq!(figures, [("5,000", "CrimeStat points")]);
    assert!(card.rows.is_empty() && card.notes.is_empty() && card.prices.is_none());

    let one = self::card(&["crime_assault"], "");
    assert_eq!(
        (one.name.as_str(), one.subtitle.as_str()),
        ("Assault", "Crimes")
    );
    let line = row(&one, "Assaulting Security Personnel");
    assert_eq!(
        (line.value.as_str(), line.detail.as_str()),
        ("Misdemeanour", "2,500 CrimeStat, late fine ×512")
    );
    assert_eq!(row(&one, "Aggravated Assault").detail, "late fine ×512");
    assert_eq!(
        one.notes,
        ["The fine is the jurisdiction's; paid late, it is multiplied as shown."]
    );

    // The records of one crime are one line, their numbers a range.
    let several = self::card(&["crime_trespass"], "");
    let lines: Vec<(&str, &str, &str)> = several
        .rows
        .iter()
        .map(|r| (r.label.as_str(), r.value.as_str(), r.detail.as_str()))
        .collect();
    assert_eq!(
        lines,
        [
            (
                "Trespassing (First Degree)",
                "Misdemeanour",
                "late fine ×160 to ×320"
            ),
            (
                "Trespassing (Second Degree)",
                "Misdemeanour",
                "late fine ×32"
            ),
        ]
    );
    assert_eq!(several.name, "Trespass");

    // A good that is controlled somewhere is no crime.
    assert!(subject(&["crime_goods"], "").is_none());
    // Nor is a crime with no numbers a card: it would be a name and nothing else.
    let bare = ToolCall {
        name: "mcp__starorg-codex__law".to_owned(),
        args: json!({"crime": "loitering"}),
        result: json!({"crimes": {"total": 1, "rows": [{"crime": "Loitering", "lifetime": 3}]}})
            .to_string(),
    };
    assert!(Subject::find(&[bare], "", true, None).is_none());
}

fn figures(card: &Card) -> Vec<(&str, &str)> {
    let figures = card.figures.iter();
    figures
        .map(|f| (f.value.as_str(), f.label.as_str()))
        .collect()
}

fn values(card: &Card) -> Vec<(&str, &str, &str)> {
    let rows = card.rows.iter();
    rows.map(|r| (r.label.as_str(), r.value.as_str(), r.detail.as_str()))
        .collect()
}

#[test]
fn a_body_has_its_gravity_heat_air_and_what_is_found_there() {
    let subject = subject(&["planet_daymar"], "").unwrap();
    let card = subject.card("", false);
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (CardKind::Place, "Daymar", "body daymar")
    );
    assert_eq!(
        (card.subtitle.as_str(), card.aside.as_str()),
        ("Moon", "Stanton")
    );
    // Gravity has no unit in the data; the temperature is at altitude 0.
    assert_eq!(
        figures(&card),
        [("3.5", "gravity"), ("160 °C", "at ground level")]
    );
    assert_eq!(
        values(&card),
        [
            ("Day", "2 h 28 min", ""),
            ("Atmosphere", "0.6 atm, mostly nitrogen", ""),
            (
                "Ship mining",
                "Raw Silicon, Quartz (Raw), Agricium (Ore) and 1 more",
                ""
            ),
            ("Vehicle mining", "Beradom, Feynmaline, Glacosite", ""),
            ("Hand mining", "Aphorite, Dolivine, Hadanite", ""),
            ("Plants and pickups", "Revenant", ""),
        ]
    );
    assert!(card.notes.is_empty() && card.prices.is_none());
    // Its trading posts are the card's own lookup.
    assert_eq!(
        subject.wants(),
        [("uex_terminals", json!({"query": "Daymar", "limit": 50}))]
    );

    // With them, a line naming three and counting the rest; nothing more is wanted.
    let both = subject_of(&["planet_daymar", "terminals_daymar"], "Daymar has seven.");
    let card = both.card("", false);
    assert_eq!(card.kind, CardKind::Place);
    assert_eq!(
        row(&card, "Trading posts").value,
        "ArcCorp Mining Area 141, Bountiful Harvest Hydroponics and 5 more"
    );
    assert!(both.wants().is_empty());
    let mut learnt = subject;
    learnt.learn(&call("terminals_daymar"));
    assert_eq!(learnt.card("", false), card);

    // Pyro I has a planet file of spawn groups too, one of them spelt "Havestables".
    let pyro = self::card(&["planet_pyro"], "");
    assert_eq!(
        figures(&pyro),
        [("9.81", "gravity"), ("226 °C", "at ground level")]
    );
    assert_eq!(
        row(&pyro, "Atmosphere").value,
        "2.6 atm, mostly carbon dioxide"
    );
    assert_eq!(
        row(&pyro, "Plants and pickups").value,
        "Decari, Fotia, Wuotan"
    );
}

fn subject_of(names: &[&str], answer: &str) -> Subject {
    subject(names, answer).expect("a subject")
}

#[test]
fn terminals_that_only_have_a_body_in_their_names_are_not_on_it() {
    // "Pyro I" finds Pyro Gateway, which is in Stanton, and stations around other planets.
    let mut pyro = subject_of(&["planet_pyro"], "");
    pyro.learn(&call("terminals_pyro"));
    let card = pyro.card("", false);
    assert!(!has(&card, "Trading posts"), "{card:#?}");
    assert!(pyro.wants().is_empty());
    let both = self::card(&["planet_pyro", "terminals_pyro"], "");
    assert_eq!(
        (both.name.as_str(), has(&both, "Trading posts")),
        ("Pyro I", false)
    );

    // Of Hurston's, those on its moons are not on it; a page that is not all says "and more".
    let hurston = ToolCall {
        name: "mcp__starorg-codex__planet".to_owned(),
        args: json!({"body": "Hurston"}),
        result: json!({"build": "5.0.205.51942", "spawnLocation": "Hurston",
            "body": {"name": "Hurston", "system": "Stanton", "type": "Planet"}})
        .to_string(),
    };
    let card = Subject::find(&[hurston, call("terminals_hurston")], "", true, None)
        .unwrap()
        .card("", false);
    assert_eq!(
        row(&card, "Trading posts").value,
        "Lorville, Everus Harbor and more"
    );
}

#[test]
fn a_body_with_ground_layers_has_what_is_on_the_most_of_them_first() {
    let card = card(&["planet_nyx"], "");
    assert_eq!(
        (card.subtitle.as_str(), card.aside.as_str()),
        ("Planet", "Nyx")
    );
    assert_eq!(
        figures(&card),
        [("9.81", "gravity"), ("-7.1 °C", "at ground level")]
    );
    assert_eq!(
        values(&card),
        [
            ("Day", "2 h 28 min", ""),
            ("Atmosphere", "1.1 atm, mostly nitrogen", ""),
            (
                "Ship mining",
                "Gold (Ore), Bexalite (Raw), Copper (Ore) and 8 more",
                ""
            ),
            ("Vehicle mining", "Glacosite, Feynmaline", ""),
            ("Hand mining", "Dolivine, Sadaryx, Aphorite", ""),
            (
                "Plants and pickups",
                "Pouchweed, Heart Of Woods, Sunset Berry and 1 more",
                ""
            ),
        ]
    );
    assert_eq!(
        card.notes,
        ["Most common first: on the most ground layers."]
    );
}

#[test]
fn a_ground_asked_for_narrows_the_card_and_its_subtitle_says_so() {
    let granite = card(&["planet_nyx_granite"], "");
    assert_eq!(
        granite.subtitle,
        "Planet, granite 01 and granite 02 ground only"
    );
    assert_eq!(
        values(&granite)[2..],
        [(
            "Ship mining",
            "Gold (Ore), Bexalite (Raw), Hephaestanite (R) and 2 more",
            ""
        )]
    );
    let picked = card(&["planet_daymar_harvestables"], "");
    assert_eq!(picked.subtitle, "Moon, plants and pickups only");
    assert_eq!(
        values(&picked)[2..],
        [("Plants and pickups", "Revenant", "")]
    );
    // Nothing matches: the body is still the body, and a note says so.
    let none = card(&["planet_daymar_granite"], "");
    assert_eq!((none.subtitle.as_str(), none.rows.len()), ("Moon", 2));
    assert_eq!(none.notes, ["Nothing here matches “granite”."]);
}

#[test]
fn a_belt_has_what_is_mined_and_salvaged_and_a_body_not_found_has_no_card() {
    let belt = subject_of(&["planet_keeger"], "");
    let card = belt.card("", false);
    assert_eq!(
        (
            card.name.as_str(),
            card.subtitle.as_str(),
            card.aside.as_str()
        ),
        ("Keeger Belt", "", "")
    );
    assert!(card.figures.is_empty());
    assert_eq!(
        row(&card, "Ship mining").value,
        "Torite (Ore), Raw Ice, Aluminum (Ore) and 3 more"
    );
    assert_eq!(
        row(&card, "Salvage").value,
        "Salvage Scrappiece Reclaimermultigeo, Salvageablerepairable Shipdebris S Avenger \
         Wingtip, Salvageablerepairable Shipdebris S Vanguard Thruster A and 2 more"
    );
    // A belt has no trading posts of its own to look up.
    assert!(belt.wants().is_empty());

    let missing = ToolCall {
        name: "mcp__starorg-codex__planet".to_owned(),
        args: json!({"body": "Narnia"}),
        result: "no body or belt matches \"Narnia\"; known: 001, Aaron Halo, Daymar".to_owned(),
    };
    assert!(Subject::find(&[missing], "There is no Narnia.", true, None).is_none());
}

#[test]
fn terminals_at_a_place_have_a_line_for_each_post() {
    let card = card(&["terminals_daymar"], "");
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (CardKind::Place, "Daymar", "terminals daymar")
    );
    assert_eq!(
        (card.subtitle.as_str(), card.aside.as_str()),
        ("Terminals", "Stanton")
    );
    assert_eq!(figures(&card), [("9", "terminals")]);
    assert_eq!(
        values(&card),
        [
            ("ArcCorp Mining Area 141", "commodity, fuel", ""),
            ("Bountiful Harvest Hydroponics", "commodity", ""),
            ("Brio's Breaker Yard", "commodity", ""),
            ("Kudre Ore", "commodity", ""),
            ("Nuen Waste Management", "commodity", ""),
            ("Shubin Mining Facility SCD-1", "commodity, fuel", ""),
            ("Jumptown", "commodity", ""),
        ]
    );
    assert!(card.notes.is_empty() && card.prices.is_none());

    // Spread over a planet and its moons: the name asked, where each is, and how many more.
    let hurston = self::card(&["terminals_hurston"], "");
    assert_eq!(hurston.name, "Hurston");
    assert_eq!(
        values(&hurston)[..4],
        [
            (
                "Lorville",
                "commodity, item, vehicle sales, vehicle rental",
                ""
            ),
            ("Everus Harbor", "commodity, item", ""),
            ("HDMS-Anderson", "commodity", "Aberdeen"),
            ("HDMS-Bezdek", "commodity", "Arial"),
        ]
    );
    assert_eq!(hurston.notes, ["106 more terminals."]);

    // Of one type: the subtitle says which.
    let refining = self::card(&["terminals_refinery"], "");
    assert_eq!(
        (
            refining.name.as_str(),
            refining.subtitle.as_str(),
            refining.aside.as_str()
        ),
        ("Stanton", "Refinery terminals", "")
    );
    assert_eq!(
        row(&refining, "Stanton Gateway (Pyro)").detail,
        "Pyro",
        "found by its name, and not in Stanton"
    );
    assert!(subject(&["terminals_none"], "").is_none());
}

/// The Sigma site's lookup, changed.
fn sigma(change: impl FnOnce(&mut Value)) -> ToolCall {
    let mut data = call("site_sigma");
    let mut result: Value = serde_json::from_str(&data.result).unwrap();
    change(&mut result);
    data.result = result.to_string();
    data
}

/// Label, value and detail of each row, with the values of a table's.
fn table(card: &Card) -> Vec<(&str, &str, Vec<&str>)> {
    let rows = card.rows.iter();
    rows.map(|r| {
        let values = r.values.iter().map(String::as_str).collect();
        (r.label.as_str(), r.value.as_str(), values)
    })
    .collect()
}

#[test]
fn a_site_has_who_holds_it_where_it_is_and_what_it_has() {
    let answer = "Liberated Stronghold Sigma is a First Legion compound in the Eastern Expanse.";
    let subject = subject_of(&["site_sigma"], answer);
    let card = subject.card(answer, false);
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (
            CardKind::Site,
            "Liberated Stronghold Sigma",
            "site s:Nyx1:4b6f7792ed"
        )
    );
    assert_eq!(
        (card.subtitle.as_str(), card.aside.as_str()),
        ("Large compound", "Nyx I, Nyx")
    );
    assert!(card.figures.is_empty() && card.columns.is_empty());
    assert_eq!(
        values(&card),
        [
            ("Held by", "First Legion", "hostile by default"),
            ("Region", "Eastern Expanse", "grass biome"),
            ("Cluster", "Last Junction", ""),
            ("Position", "32.037° N 3.855° W", ""),
            ("Altitude", "384 m", "over the mean radius"),
            // The bigger tiles only: no cover or perimeter pieces, and no total.
            (
                "Buildings",
                "5 compound, 6 turret, 2 depot, 2 watchtower",
                ""
            ),
            (
                "Ship components",
                "13 slots",
                "6 S1 uncommon, 4 S1 rare, 3 S2 rare"
            ),
            (
                "Missions",
                "31 contracts, 4 givers",
                "that can send you here"
            ),
        ]
    );
    assert_eq!(row(&card, "Held by").tone, Tone::Old);
    assert!(card.rows.iter().skip(1).all(|r| r.tone == Tone::Plain));
    assert_eq!(
        card.notes,
        [
            "From the StarOrg Lab map, not this game's files.",
            "This game is 5.0.205.51942, the map 5.0.205.33738.",
        ]
    );
    assert_eq!(card.footer, "Game data 5.0.205");
    assert!(card.prices.is_none() && subject.wants().is_empty());

    // The same build as the game's says nothing of it.
    let same = sigma(|r| r["game"]["sameAsSitesBuild"] = json!(true));
    let card = Subject::find(&[same], "", true, None)
        .unwrap()
        .card("", false);
    assert_eq!(
        card.notes,
        ["From the StarOrg Lab map, not this game's files."]
    );
}

#[test]
fn a_site_is_red_only_when_the_data_says_hostile() {
    let held = |change: fn(&mut Value)| {
        let found = Subject::find(&[sigma(change)], "", true, None).unwrap();
        let card = found.card("", false);
        let held = row(&card, "Held by");
        (held.value.clone(), held.detail.clone(), held.tone)
    };
    let hostile = |r: &mut Value| r["site"]["heldBy"]["hostile"] = json!(true);
    assert_eq!(
        held(hostile),
        (
            "First Legion".into(),
            "hostile by default".into(),
            Tone::Old
        )
    );
    // The data's own words for another reaction, in the plain colour.
    let neutral = |r: &mut Value| {
        let held = &mut r["site"]["heldBy"];
        held["hostile"] = json!(false);
        held["defaultReaction"] = json!("Neutral");
        held["shown"] = json!("First Legion (neutral by default)");
    };
    assert_eq!(
        held(neutral),
        (
            "First Legion".into(),
            "neutral by default".into(),
            Tone::Plain
        )
    );
    // Hostile not said is not hostile, whatever else the record has.
    let unsaid = |r: &mut Value| {
        let held = &mut r["site"]["heldBy"];
        held.as_object_mut().unwrap().remove("hostile");
        held.as_object_mut().unwrap().remove("shown");
    };
    assert_eq!(
        held(unsaid),
        ("First Legion".into(), String::new(), Tone::Plain)
    );
    let nobody = |r: &mut Value| {
        r["site"].as_object_mut().unwrap().remove("heldBy");
    };
    let found = Subject::find(&[sigma(nobody)], "", true, None).unwrap();
    assert!(!has(&found.card("", false), "Held by"));
}

#[test]
fn a_site_asked_about_its_loot_has_its_pools_best_odds_first() {
    let answer = "Its command building can have a Polar cooler in one of six slots.";
    let card = card(&["site_sigma"], answer);
    assert_eq!(card.kind, CardKind::Site);
    assert_eq!(card.columns, ["Per slot", "At least one"]);
    // Who holds it and where, then each pool under its heading, as many lines as fit.
    assert_eq!(
        table(&card),
        [
            ("Held by", "First Legion", vec![]),
            ("Position", "32.037° N 3.855° W", vec![]),
            ("S1 Uncommon, 6 slots", "", vec![]),
            ("Polar cooler", "", vec!["20%", "74%"]),
            ("DynaFlux power plant", "", vec!["20%", "74%"]),
            ("Fierell Cascade power plant", "", vec!["20%", "74%"]),
            ("ForceWall shield generator", "", vec!["20%", "74%"]),
            ("Veil shield generator", "", vec!["20%", "74%"]),
            ("S1 Rare, 4 slots", "", vec![]),
            ("Glacier cooler", "", vec!["14%", "46%"]),
            ("SnowBlind cooler", "", vec!["14%", "46%"]),
            ("Slipstream power plant", "", vec!["14%", "46%"]),
        ]
    );
    assert_eq!(card.rows.len(), 12);
    assert_eq!(row(&card, "Held by").tone, Tone::Old);
    // A pool is a group of its own, its heading in it: the line is drawn between pools.
    let groups: Vec<&str> = card.rows.iter().map(|r| r.group.as_str()).collect();
    assert_eq!(groups[1..4], ["stats", "pool 1", "pool 1"]);
    assert_eq!(groups[7..10], ["pool 1", "pool 2", "pool 2"]);
    assert!(
        card.rows
            .iter()
            .all(|r| r.best.is_none() && r.to_values.is_empty())
    );
    assert_eq!(
        card.notes,
        [
            "Ship components are in the command building.",
            "13 more components in its pools.",
            "From the StarOrg Lab map, not this game's files.",
            "This game is 5.0.205.51942, the map 5.0.205.33738.",
        ]
    );
    // Loot said in so many words, and a component of the lowest pool named, are the same.
    for said in ["What loot is there?", "Maybe an Umbra."] {
        assert_eq!(self::card(&["site_sigma"], said).columns.len(), 2, "{said}");
    }
    // A word inside a name is not the name: "polaris" is no Polar.
    let ship = self::card(&["site_sigma"], "Bring a Polaris.");
    assert!(ship.columns.is_empty() && has(&ship, "Buildings"));
}

#[test]
fn a_site_shows_chances_as_whole_percents_and_counts_what_does_not_fit() {
    // Without the first pool, the second fits whole and the third has one line.
    let fewer = sigma(|r| {
        let pools = r["site"]["loot"]["componentSlots"]["pools"]
            .as_array_mut()
            .unwrap();
        pools.remove(0);
    });
    let found = Subject::find(&[fewer], "", true, None).unwrap();
    let card = found.card("Its loot is mostly coolers.", false);
    let rows = table(&card);
    assert_eq!(rows.len(), 12);
    assert_eq!(rows[2], ("S1 Rare, 4 slots", "", vec![]));
    // 0.1429 and 0.4603, 0.1111 and 0.2976.
    assert_eq!(rows[3], ("Glacier cooler", "", vec!["14%", "46%"]));
    assert_eq!(
        rows[10..],
        [
            ("S2 Rare, 3 slots", "", vec![]),
            ("Avalanche cooler", "", vec!["11%", "30%"]),
        ]
    );
    assert_eq!(card.notes[1], "8 more components in its pools.");
    // 0.7379 is 74%, not 73.8%.
    let whole = self::card(&["site_sigma"], "Loot: a Polar.");
    assert_eq!(table(&whole)[3].2, ["20%", "74%"]);
}

#[test]
fn a_site_without_loot_data_has_where_it_is() {
    let card = card(&["site_noloot"], "");
    assert_eq!(
        (
            card.kind,
            card.name.as_str(),
            card.subtitle.as_str(),
            card.aside.as_str()
        ),
        (
            CardKind::Site,
            "Underground facility",
            "Bunker",
            "Hurston, Stanton"
        )
    );
    assert_eq!(
        values(&card),
        [
            ("Position", "39.740° S 5.530° W", ""),
            ("Altitude", "1.5 km", "over the mean radius"),
        ]
    );
    assert!(card.columns.is_empty());
    assert_eq!(
        card.notes[0],
        "No loot or missions here: the Lab's loot data covers Nyx I only, not Hurston."
    );
    // Asked about loot, there is none to show: the same card.
    assert_eq!(self::card(&["site_noloot"], "No loot data there."), card);
}

#[test]
fn of_several_sites_the_card_is_the_one_the_answer_names_alone() {
    // None named, or only the words they share: no card.
    assert!(subject(&["site_several"], "").is_none());
    assert!(
        subject(
            &["site_several"],
            "There are 19 Liberated Stronghold sites."
        )
        .is_none()
    );
    // One named in full: its row, and the card wants the whole record by its map id.
    let answer = "Liberated Stronghold Epsilon is in the Eastern Expanse.";
    let found = subject_of(&["site_several"], answer);
    let card = found.card(answer, false);
    assert_eq!(
        (
            card.kind,
            card.name.as_str(),
            card.subtitle.as_str(),
            card.aside.as_str()
        ),
        (
            CardKind::Site,
            "Liberated Stronghold Epsilon",
            "Compound",
            "Nyx I, Nyx"
        )
    );
    assert_eq!(
        values(&card),
        [
            ("Region", "Eastern Expanse", ""),
            ("Cluster", "Winter Junction", ""),
        ]
    );
    assert_eq!(
        found.wants(),
        [("site", json!({"query": "s:Nyx1:4c0313d9a3"}))]
    );
    // Two named are no telling which.
    let both = "Liberated Stronghold Hiram or Liberated Stronghold Hunter.";
    assert!(subject(&["site_several"], both).is_none());
    // The record in full, learnt later, fills the same card in.
    let mut learnt = found;
    let full = sigma(|r| {
        r["site"]["id"] = json!("s:Nyx1:4c0313d9a3");
        r["site"]["name"] = json!("Liberated Stronghold Epsilon");
    });
    learnt.learn(&full);
    assert!(learnt.wants().is_empty());
    let card = learnt.card(answer, false);
    assert_eq!(card.id, "site s:Nyx1:4c0313d9a3");
    assert!(has(&card, "Held by") && has(&card, "Buildings"));
}

#[test]
fn no_site_found_has_no_card() {
    assert!(subject(&["site_none"], "Nothing by that name.").is_none());
}

#[test]
fn a_terminal_and_an_ore_keep_their_own_cards() {
    let terminal = card(&["terminal_prices"], "");
    assert_eq!(
        (terminal.kind, terminal.name.as_str()),
        (CardKind::Terminal, "Admin, ARC-L1")
    );
    let ore = card(&["ore_mined", "ore_prices", "ore_signatures"], "");
    assert_eq!(ore.kind, CardKind::Ore);
    // Nor does a body looked up beside them take their place when the answer names them.
    let with = card(
        &["planet_daymar", "terminal_prices"],
        "Admin ARC-L1 pays most.",
    );
    assert_eq!(with, terminal);
}

#[test]
fn a_blueprint_has_the_contracts_that_give_it_best_odds_first() {
    // Asked for by its name: the one pool it is in, each contract's chance times its share.
    let card = card(&["pools_palatino"], "");
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (CardKind::Blueprint, "Palatino Helmet", "palatino helmet")
    );
    assert_eq!(card.subtitle, "Contracts that give the blueprint");
    let lines: Vec<(&str, &str, &str)> = card
        .rows
        .iter()
        .map(|r| (r.label.as_str(), r.value.as_str(), r.detail.as_str()))
        .collect();
    assert_eq!(
        lines,
        [
            ("Verified Bounty", "Pool, 1 of 10", "10% for this one"),
            (
                "Additional Resources For Research",
                "Chance 25%, of a pool of 10",
                "2.5% for this one"
            ),
        ]
    );
    assert_eq!(card.notes, ["Odds are for each mission finished."]);
    assert!(card.figures.is_empty() && card.prices.is_none());
    assert!(subject(&["pools_palatino"], "").unwrap().wants().is_empty());

    // Several pools: the one the answer names in full, contracts of one title as one line.
    let said = "The Karna Rifle Battery (35 cap) comes from CFP outpost contracts.";
    let battery = self::card(&["pools_karna"], said);
    assert_eq!(battery.name, "Karna Rifle Battery (35 cap)");
    assert_eq!(
        (
            battery.rows[0].label.as_str(),
            battery.rows[0].value.as_str()
        ),
        ("Campaign to reclaim XenoThreat outposts", "Pool, 1 of 4")
    );
    let help = row(&battery, "Call for Help");
    assert_eq!(
        (help.value.as_str(), help.detail.as_str()),
        ("Pool, 1 of 6", "16.7% for this one, 2 missions")
    );
    assert_eq!(battery.rows.len(), 6);
    assert!(
        battery
            .notes
            .contains(&"14 more missions give it.".to_owned()),
        "{:?}",
        battery.notes
    );

    // One of many, and the answer names none: no card. Nothing found: none either.
    assert!(subject(&["pools_karna"], "CFP outposts in Pyro give them.").is_none());
    assert!(subject(&["pools_none"], "").is_none());
    // The thing itself looked up as well: its own card.
    let both = ["p8_item", "pools_palatino"];
    assert_eq!(
        self::card(&both, "The P8-AR Rifle does 176.").kind,
        CardKind::Weapon
    );
}

/// `reward_pools` with one pool that gives `blueprint`.
fn pools_of(blueprint: &str) -> ToolCall {
    let result = json!({
        "channel": "LIVE",
        "build": "5.0.205.51942",
        "pools": {"total": 1, "rows": [{
            "pool": "BP_MISSIONREWARD_ClearTheBoard",
            "blueprintCount": 2,
            "blueprints": [
                {"name": blueprint, "weight": 1, "share": 0.5},
                {"name": "Something Else", "weight": 1, "share": 0.5},
            ],
            "awardedByCount": 1,
            "awardedBy": [{
                "contract": "ClearTheBoard",
                "mission": "Clear the Board",
                "generator": "Somebody",
                "chance": 1,
            }],
        }]},
    });
    ToolCall {
        name: "mcp__starorg-codex__reward_pools".to_owned(),
        args: json!({"query": blueprint}),
        result: result.to_string(),
    }
}

/// `reward_pools` for `blueprint`: each pool its size, this one's share, and the chance its
/// one contract gives from it.
fn pools(blueprint: &str, pools: &[(u64, f64, Value)]) -> ToolCall {
    let rows: Vec<Value> = pools
        .iter()
        .enumerate()
        .map(|(n, (size, share, chance))| {
            json!({
                "pool": format!("BP_MISSIONREWARD_{n}"),
                "blueprintCount": size,
                "blueprints": [{"name": blueprint, "weight": 1, "share": share}],
                "awardedByCount": 1,
                "awardedBy": [{"contract": format!("Contract_{n}"), "mission": format!("Mission {n}"),
                               "chance": chance}],
            })
        })
        .collect();
    let total = rows.len();
    let result = json!({"build": "5.0.205.51942", "pools": {"total": total, "rows": rows}});
    ToolCall {
        name: "mcp__starorg-codex__reward_pools".to_owned(),
        args: json!({"query": blueprint}),
        result: result.to_string(),
    }
}

#[test]
fn a_blueprint_is_guaranteed_one_of_a_pool_or_a_chance() {
    let calls = [pools(
        "Karna Rifle",
        &[
            (1, 1.0, json!(1)),
            (6, 0.1667, json!(1)),
            (1, 1.0, json!(0.3)),
            (4, 0.25, json!(0.5)),
        ],
    )];
    let card = Subject::find(&calls, "", true, None)
        .unwrap()
        .card("", false);
    let lines: Vec<(&str, &str, &str)> = card
        .rows
        .iter()
        .map(|r| (r.label.as_str(), r.value.as_str(), r.detail.as_str()))
        .collect();
    assert_eq!(
        lines,
        [
            ("Mission 0", "Guaranteed", ""),
            ("Mission 2", "Chance 30%", "30% for this one"),
            ("Mission 1", "Pool, 1 of 6", "16.7% for this one"),
            (
                "Mission 3",
                "Chance 50%, of a pool of 4",
                "12.5% for this one"
            ),
        ]
    );
    // Without a chance there is nothing to say of a contract, and no card.
    let none = [pools("Karna Rifle", &[(6, 0.1667, Value::Null)])];
    assert!(Subject::find(&none, "", true, None).is_none());
}

#[test]
fn the_pools_of_a_thing_looked_up_some_other_way_too_leave_its_card() {
    // How to get it: the item's card, which goes on to fill in its stats and shops.
    let calls = [call("rifle_obtain"), pools_of("Model-K2 Rifle")];
    let said = "Buy or loot the Model-K2 Rifle, or craft it.";
    let rifle = Subject::find(&calls, said, true, None).unwrap();
    let card = rifle.card(said, false);
    assert_eq!(card.kind, CardKind::Item);
    assert_eq!(row(&card, "Blueprint").value, "Clear the Board");
    let tools: Vec<&str> = rifle.wants().iter().map(|want| want.0).collect();
    assert_eq!(tools, ["item", "where_to_buy"]);

    // Where to buy it.
    let calls = [call("p8_shops"), pools_of("P8-AR Rifle")];
    let p8 = Subject::find(&calls, "", true, None).unwrap();
    assert_eq!(p8.card("", false).kind, CardKind::Item);
    let tools: Vec<&str> = p8.wants().iter().map(|want| want.0).collect();
    assert_eq!(tools, ["item", "where_found"]);

    // Where it is found: still the loot card.
    let calls = [call("rifle_loot"), pools_of("Model-K2 Rifle")];
    assert_eq!(
        Subject::find(&calls, "", true, None)
            .unwrap()
            .card("", false)
            .kind,
        CardKind::Loot
    );
}

#[test]
fn a_place_has_what_its_shops_sell() {
    // Several shops: what the answer names, cheapest shop first, then the shops by size.
    let card = card(
        &["place_shops"],
        "Grim HEX's pharmacy has the MedPen for 265.",
    );
    assert_eq!(
        (card.kind, card.name.as_str(), card.id.as_str()),
        (CardKind::Shop, "Grim HEX", "shops grim hex")
    );
    assert_eq!(
        (card.subtitle.as_str(), card.aside.as_str()),
        ("Shops", "Yela, Stanton")
    );
    assert_eq!(
        (
            card.figures[0].value.as_str(),
            card.figures[0].label.as_str()
        ),
        ("5", "shops")
    );
    let medpen = &card.rows[0];
    assert_eq!(
        (medpen.label.as_str(), medpen.value.as_str(), medpen.tone),
        ("MedPen (Hemozal)", "265 aUEC", Tone::Old)
    );
    assert!(
        medpen.detail.starts_with("Pharmacy GrimHEX, old price"),
        "{medpen:?}"
    );
    let shops: Vec<(&str, &str)> = card.rows[1..]
        .iter()
        .map(|row| (row.label.as_str(), row.value.as_str()))
        .collect();
    assert_eq!(
        shops,
        [
            ("Dumper's GrimHEX", "188 items"),
            ("Skutters Grim", "137 items"),
            ("KC Trending GrimHEX", "83 items"),
            ("Pharmacy GrimHEX", "12 items"),
            ("Technotic GrimHEX", "1 item"),
        ]
    );
    assert!(card.prices.as_ref().is_some_and(|p| p.stale));
    // Sold in two shops, it is one line.
    let both = self::card(&["place_shops"], "An APX Fire Extinguisher is 1,150.");
    let sold = both
        .rows
        .iter()
        .filter(|row| row.label == "APX Fire Extinguisher");
    assert_eq!(sold.count(), 1);
    assert!(
        both.rows[0].detail.starts_with("Dumper's GrimHEX"),
        "{both:?}"
    );

    // One shop: all it sells, cheapest first, with no shop to name.
    let one = self::card(&["place_one_shop"], "");
    assert_eq!(
        (one.name.as_str(), one.subtitle.as_str(), one.aside.as_str()),
        ("Pharmacy Area 18", "Shop", "ArcCorp, Stanton")
    );
    assert!(one.figures.is_empty());
    assert_eq!(one.rows.len(), 12);
    let first = &one.rows[0];
    assert_eq!(
        (
            first.label.as_str(),
            first.value.as_str(),
            first.detail.as_str(),
            first.tone
        ),
        ("LifeGuard Refill", "125 aUEC", "", Tone::Price)
    );
    assert_eq!(one.rows[11].value, "100,000 aUEC");
    assert!(one.notes.is_empty(), "it sells 12, all shown");

    // A place too wide: the places in it with shops.
    let wide = self::card(&["place_wide"], "");
    assert_eq!(
        (wide.name.as_str(), wide.subtitle.as_str()),
        ("ArcCorp", "Places with shops")
    );
    let area = &wide.rows[0];
    assert_eq!(
        (
            area.label.as_str(),
            area.value.as_str(),
            area.detail.as_str()
        ),
        ("Area 18", "1,012 items", "9 shops")
    );
    assert!(wide.prices.is_none());

    // More shops than fit: the things named leave room for some, and a note says the rest.
    let shop = |n: usize| {
        let items: Vec<Value> = (0..14)
            .map(|i| json!({"name": format!("Thing {i}"), "price_buy": 100 + i, "stale": false}))
            .collect();
        json!({"terminal": format!("Shop {n}"), "location": "Lorville, Hurston, Stanton",
               "itemCount": 14, "items": items})
    };
    let shops: Vec<Value> = (0..15).map(shop).collect();
    let many = ToolCall {
        name: "mcp__starorg-codex__where_to_buy".to_owned(),
        args: json!({"place": "Lorville"}),
        result: json!({"place": "Lorville", "terminals": {"total": 15, "rows": shops}}).to_string(),
    };
    let named: Vec<String> = (0..14).map(|i| format!("Thing {i}")).collect();
    let said = format!("They sell {}.", named.join(", "));
    let card = Subject::find(&[many], &said, true, None)
        .unwrap()
        .card(&said, false);
    assert_eq!(card.rows.len(), 12);
    assert_eq!(
        (card.rows[7].label.as_str(), card.rows[8].label.as_str()),
        ("Thing 7", "Shop 0")
    );
    assert_eq!(card.notes, ["11 more shops here."]);
    // And more places than fit.
    let places: Vec<Value> = (0..15)
        .map(|n| json!({"location": format!("Place {n}, Hurston, Stanton"), "terminals": 2, "items": 30}))
        .collect();
    let wide = ToolCall {
        name: "mcp__starorg-codex__where_to_buy".to_owned(),
        args: json!({"place": "Hurston"}),
        result: json!({"place": "Hurston", "places": places, "placeCount": 20}).to_string(),
    };
    let card = Subject::find(&[wide], "", true, None)
        .unwrap()
        .card("", false);
    assert_eq!(card.rows.len(), 12);
    assert_eq!(card.notes, ["8 more places with shops."]);

    // Nothing there: no card. With an item it is still the item's shops.
    assert!(subject(&["place_none"], "").is_none());
    assert_eq!(self::card(&["p8_shops"], "").kind, CardKind::Item);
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

// -- what is not on a card ------------------------------------------------------------

/// A lookup made up here, as starorg-codex gives it.
fn made(tool: &str, args: Value, result: &Value) -> ToolCall {
    ToolCall {
        name: format!("mcp__starorg-codex__{tool}"),
        args,
        result: result.to_string(),
    }
}

fn today() -> String {
    jiff::Zoned::now().date().to_string()
}

/// `where_to_buy` of one item, at one shop.
fn sold_at(key: &str, name: &str, price: f64, updated: &str, stale: bool) -> ToolCall {
    let shop = json!({"terminal": "Cubby Area 18", "location": "Area 18, ArcCorp, Stanton",
                      "priceBuy": price, "updated": updated, "stale": stale});
    let result = json!({"build": "5.0.205.51942", "matches": 1, "results": [{
        "item": {"key": key, "name": name}, "shops": {"total": 1, "rows": [shop]}}]});
    made("where_to_buy", json!({"item": name}), &result)
}

#[test]
fn what_grows_is_where_it_grows_and_what_is_also_sold_has_its_price() {
    assert_eq!(card(&["plant"], "").kind, CardKind::Plant);
    let one = subject(&["plant_one_place"], "").unwrap();
    assert_eq!(one.card("", false).kind, CardKind::Plant);
    // Where it is looted and where it is bought: the thing, with its price.
    let calls = [
        call("rifle_loot"),
        sold_at(
            "asad_rifle_energy_01",
            "Model-K2 Rifle",
            5409.0,
            &today(),
            false,
        ),
    ];
    let both = Subject::find(&calls, "", true, None).unwrap();
    let card = both.card("", false);
    assert_ne!(card.kind, CardKind::Loot);
    assert_eq!(row(&card, "Buy for").value, "5,409 aUEC");
    assert!(both.wants().iter().any(|want| want.0 == "item"));
}

#[test]
fn one_material_named_among_other_words_is_no_recipe() {
    let said = "The P8-AR does 176 DPS with iron sights and a 30 round magazine.";
    assert_eq!(card(&["p8_item"], said).kind, CardKind::Weapon);
    assert_eq!(card(&["rifle"], "Copper is cheap.").kind, CardKind::Weapon);
}

#[test]
fn a_word_two_names_share_names_neither() {
    let mut pistol = call("p8_item");
    pistol.result = pistol.result.replace("P8-AR Rifle", "S-38 Pistol").replace(
        "\"behr_rifle_ballistic_02_civilian\"",
        "\"behr_pistol_ballistic_01\"",
    );
    let calls = [call("p8_item"), call("rifle"), pistol];
    let said = "The P8-AR rifle out-damages the S-38 pistol.";
    let card = Subject::find(&calls, said, true, None)
        .unwrap()
        .card(said, false);
    assert_eq!(card.kind, CardKind::Comparison);
    assert_eq!(
        card.columns,
        ["P8-AR Rifle", "S-38 Pistol"],
        "the K2 is not named"
    );
}

#[test]
fn a_compare_lookup_is_the_comparison_the_items_fill_in() {
    let said = "The P8 hits harder than the K2.";
    let card = card(&["rifle", "p8_item", "comparison"], said);
    assert_eq!(card.columns, ["P8-AR", "Model-K2"], "as `compare` has them");
    assert_eq!(row(&card, "DPS").to_values[1], "185");
}

#[test]
fn an_old_price_as_low_as_a_fresh_one_is_no_better() {
    let calls = [
        call("p8_item"),
        call("rifle"),
        sold_at(
            "behr_rifle_ballistic_02_civilian",
            "P8-AR Rifle",
            5409.0,
            &today(),
            false,
        ),
        sold_at(
            "asad_rifle_energy_01",
            "Model-K2 Rifle",
            5409.0,
            "2026-09-12",
            true,
        ),
    ];
    let said = "The P8 hits harder than the K2.";
    let card = Subject::find(&calls, said, true, None)
        .unwrap()
        .card(said, false);
    let price = row(&card, "Buy for, aUEC");
    assert_eq!(price.values, ["5,409", "5,409*"]);
    assert_eq!(price.best, None);
}

/// A row of a terminal's prices, `days` old.
fn traded(name: &str, sell: Option<f64>, buy: Option<f64>, days: i64) -> Value {
    let when = jiff::Timestamp::now().as_second() - days * 86_400;
    json!({"commodity_name": name, "terminal_name": "TDD - Area 18", "planet_name": "ArcCorp",
           "star_system_name": "Stanton", "price_sell": sell, "price_buy": buy,
           "date_modified": when})
}

fn terminal(rows: Vec<Value>, total: usize, next: Value) -> ToolCall {
    let result = json!({"for": "TDD - Area 18",
                        "prices": {"total": total, "nextCursor": next, "rows": rows}});
    made(
        "uex_commodity_prices",
        json!({"terminal": "TDD Area 18"}),
        &result,
    )
}

#[test]
fn a_terminal_card_says_only_of_the_prices_it_shows() {
    let mut rows: Vec<Value> = (0..8)
        .map(|i| traded(&format!("Ore {i}"), Some(1000.0 - f64::from(i)), None, 0))
        .collect();
    rows.extend((0..4).map(|i| traded(&format!("Food {i}"), None, Some(500.0 - f64::from(i)), 0)));
    rows.push(traded("Waste", None, Some(10.0), 60));
    let card = Subject::find(&[terminal(rows, 13, Value::Null)], "", true, None)
        .unwrap()
        .card("", false);
    assert_eq!(card.rows.len(), 12);
    assert!(!has(&card, "Waste"));
    assert!(
        !card.notes.iter().any(|note| note.contains("old")),
        "{card:?}"
    );
    let prices = card.prices.unwrap();
    let day = jiff::Timestamp::now().strftime("%Y-%m-%d").to_string();
    assert_eq!((prices.stale, prices.updated), (false, day));
}

#[test]
fn a_terminal_is_followed_to_what_it_sells_two_pages_at_most() {
    let first: Vec<Value> = (0..50)
        .map(|i| traded(&format!("Ore {i}"), Some(1000.0 - f64::from(i)), None, 0))
        .collect();
    let mut subject =
        Subject::find(&[terminal(first.clone(), 85, json!("50"))], "", true, None).unwrap();
    let wants = subject.wants();
    assert_eq!(
        wants[0].1,
        json!({"terminal": "TDD - Area 18", "limit": 50, "cursor": "50"})
    );
    let rest = vec![
        traded("Ship Ammunition", Some(11.0), None, 0),
        traded("Processed Food", None, Some(1202.0), 0),
    ];
    subject.learn(&terminal(rest, 85, Value::Null));
    let card = subject.card("", false);
    assert_eq!(row(&card, "Processed Food").values, ["", "1,202"]);
    assert_eq!(
        row(&card, "Ore 0").values[0],
        "1,000",
        "the first page stays"
    );
    assert!(subject.wants().is_empty());

    // Two more pages and no more, whatever they bring.
    let mut subject = Subject::find(&[terminal(first, 200, json!("50"))], "", true, None).unwrap();
    for page in 1..=2 {
        assert_eq!(subject.wants().len(), 1, "page {page}");
        let rows = (0..50)
            .map(|i| traded(&format!("Ore {page} {i}"), Some(10.0), None, 0))
            .collect();
        subject.learn(&terminal(
            rows,
            200,
            json!((page + 1) * 50).to_string().into(),
        ));
    }
    assert!(subject.wants().is_empty());
}

fn guild() -> ToolCall {
    call("reputation_guild")
}

/// The Guild's track alone.
fn contractors() -> ToolCall {
    let mut one = guild();
    let mut data: Value = serde_json::from_str(&one.result).unwrap();
    data["scopes"]["rows"].as_array_mut().unwrap().remove(0);
    data["scopes"]["total"] = json!(1);
    one.result = data.to_string();
    one
}

fn standing(call: &ToolCall, said: &str) -> Card {
    let subject = Subject::find(std::slice::from_ref(call), said, true, None);
    subject.expect("a subject").card(said, false)
}

fn estimate(card: &Card) -> Option<&str> {
    let figure = card.figures.iter().find(|f| f.label == "your rep, est.");
    figure.map(|f| f.value.as_str())
}

fn held(card: &Card) -> Vec<&str> {
    let held = card.rows.iter().filter(|row| row.detail == "Your rank");
    held.map(|row| row.label.as_str()).collect()
}

#[test]
fn the_rank_held_is_the_one_named_and_not_the_longest() {
    let both = "You're a Contractor with about 1,650 rep. Sr. Contractor starts at 2,600.";
    let card = standing(&contractors(), both);
    assert!(
        held(&card).is_empty() && card.figures.is_empty(),
        "{card:?}"
    );
    let said = "You're a Contractor at about 1,650. Sr. Contractor needs 2,600, and the 3,000 \
                aUEC contracts are the quickest way there.";
    assert_eq!(estimate(&standing(&contractors(), said)), None);
    // One name in another is that one: "Sr. Contractor".
    assert_eq!(
        held(&standing(&contractors(), "You are a Sr. Contractor.")),
        ["Sr. Contractor"]
    );
    // Words that happen to be a rank's name.
    let mut bounty = guild();
    let mut data: Value = serde_json::from_str(&bounty.result).unwrap();
    data["scopes"]["rows"].as_array_mut().unwrap().remove(1);
    bounty.result = data.to_string();
    let said = "You're an Applicant with about 300 rep, so you're not eligible for the tracker \
                permit yet.";
    let card = standing(&bounty, said);
    assert!(!held(&card).contains(&"Not Eligible"), "{card:?}");
}

#[test]
fn a_number_that_counts_something_else_is_no_standing() {
    for said in [
        "You're an Applicant, the bar is about 40% full.",
        "You're an Applicant; these contracts give up to 400 each.",
        "You're a Head Contractor, about 6,000 short of Elite.",
        "You're an Applicant, 300 more to go.",
        "You're an Applicant; tiers 1,2,3 open later.",
        "You're an Applicant, 1 650 on the bar.",
        "You're an Applicant with the P8 rifle.",
    ] {
        let card = standing(&contractors(), said);
        assert_eq!(estimate(&card), None, "{said}");
        assert!(!held(&card).is_empty(), "{said}");
    }
    for (said, rep) in [
        ("You're a Contractor at about 1.6k.", "1,600"),
        ("You're a Contractor, 1 650 rep.", "1,650"),
        ("You're a Contractor, 1650 rep.", "1,650"),
        ("You're a Contractor at 1,650.75.", "1,651"),
        (
            "You're a Contractor, about 1,650; from 1,650 that is 950 more.",
            "1,650",
        ),
    ] {
        assert_eq!(
            estimate(&standing(&contractors(), said)),
            Some(rep),
            "{said}"
        );
    }
}

#[test]
fn of_several_tracks_the_card_is_the_one_the_answer_names() {
    let said = "You are a Contractor with the Mercenary Guild, about 1,650.";
    let card = standing(&guild(), said);
    assert_eq!(held(&card), ["Contractor"]);
    assert_eq!(estimate(&card), Some("1,650"));
    assert!(!has(&card, "Guild Member"));
    // Both have an Applicant; neither is named.
    for said in ["You are an Applicant.", "Here are the ranks."] {
        let calls = [guild()];
        assert!(Subject::find(&calls, said, true, None).is_none(), "{said}");
    }
}

/// `p8_item` as another thing of that name: `name`, `key` and `type` changed.
fn p8_as(name: &str, key: &str, kind: &str) -> ToolCall {
    let mut call = call("p8_item");
    let mut data: Value = serde_json::from_str(&call.result).unwrap();
    data["item"]["name"] = json!(name);
    data["item"]["key"] = json!(key);
    data["item"]["type"] = json!(kind);
    call.args = json!({"key": key});
    call.result = data.to_string();
    call
}

#[test]
fn a_name_inside_another_is_named_where_the_longer_one_is_not() {
    let magazine = || {
        p8_as(
            "P8-AR Rifle Magazine",
            "behr_rifle_ballistic_02_mag",
            "WeaponAttachment",
        )
    };
    let name =
        |calls: Vec<ToolCall>, said: &str| Subject::find(&calls, said, true, None).map(|s| s.name);
    let said = "The P8-AR Rifle does 176 DPS.";
    let p8 = Some("P8-AR Rifle".to_owned());
    assert_eq!(
        name(vec![call("p8_item"), magazine(), call("rifle")], said),
        p8
    );
    assert_eq!(
        name(vec![call("rifle"), call("p8_item"), magazine()], said),
        p8
    );
    assert_eq!(name(vec![call("p8_item"), magazine()], said), p8);
    let said = "The P8-AR Rifle Magazine holds 30 rounds.";
    assert_eq!(
        name(vec![call("p8_item"), magazine(), call("rifle")], said).as_deref(),
        Some("P8-AR Rifle Magazine")
    );
    // Compared: each of the three the answer names.
    let mk2 = p8_as(
        "P8-AR Rifle Mk2",
        "behr_rifle_ballistic_02_mk2",
        "WeaponPersonal",
    );
    let calls = [call("p8_item"), mk2, call("rifle")];
    let said = "The P8-AR Rifle does 176, the P8-AR Rifle Mk2 180 and the Model-K2 Rifle 154.";
    let card = Subject::find(&calls, said, true, None)
        .unwrap()
        .card(said, false);
    assert_eq!(card.columns.len(), 3, "{:?}", card.columns);
    // A ship known from its sellers, and an item that has its name in a longer one.
    let calls = [call("atls_buy"), call("atls_item")];
    let said = "The ATLS is cheapest at New Deal in Lorville for 71,820 aUEC.";
    let atls = Subject::find(&calls, said, true, None).unwrap();
    assert_eq!(atls.name, "ATLS");
    assert_eq!(atls.card(said, false).kind, CardKind::Ship);
}

#[test]
fn a_number_said_as_something_else_is_no_standing_either() {
    let bounty = || {
        let mut one = guild();
        let mut data: Value = serde_json::from_str(&one.result).unwrap();
        data["scopes"]["rows"].as_array_mut().unwrap().remove(1);
        data["scopes"]["total"] = json!(1);
        one.result = data.to_string();
        one
    };
    for (call, said) in [
        (contractors(), "You're an Applicant, the first of 8 ranks."),
        (
            contractors(),
            "You're an Applicant. About 4 contracts would get you promoted.",
        ),
        (
            contractors(),
            "You're a Contractor. You need another 2,000 for the next rank.",
        ),
        (
            contractors(),
            "You're a Contractor; you need 1,800 rep for the tracker permit.",
        ),
        (
            contractors(),
            "You're a Contractor as of 12:30 today, 2026.",
        ),
        (
            bounty(),
            "You're a Guild Member, and the certification pays 4,000 credits.",
        ),
        (
            bounty(),
            "You're a Guild Member and need 15,000 to rank up.",
        ),
        (
            bounty(),
            "You're a Guild Member; the next bounty gives 2,500.",
        ),
    ] {
        let card = standing(&call, said);
        assert_eq!(estimate(&card), None, "{said}: {:?}", card.figures);
        assert!(!held(&card).is_empty(), "{said}");
    }
    let card = standing(&bounty(), "You're a Guild Member at about 5,000 rep.");
    assert_eq!(estimate(&card), Some("5,000"));
}

#[test]
fn of_several_tracks_a_rank_inside_another_or_a_shared_one_with_its_faction_tells() {
    let track = |call: &ToolCall, said: &str| {
        let subject = Subject::find(std::slice::from_ref(call), said, true, None);
        let card = subject.map(|s| s.card(said, false));
        card.map(|card| {
            held(&card)
                .iter()
                .map(|r| (*r).to_owned())
                .collect::<Vec<_>>()
        })
    };
    let guild = guild();
    let applicant = Some(vec!["Applicant".to_owned()]);
    let said = "You're an Applicant with the Mercenary Guild, about 300 rep.";
    let card = standing(&guild, said);
    assert!(has(&card, "Jr. Contractor"), "the Guild's track: {card:?}");
    assert_eq!(track(&guild, said), applicant);
    let said = "With the Bounty Hunters Guild you're an Applicant, about 300 rep.";
    assert!(has(&standing(&guild, said), "Guild Member"));
    let eckhart = call("reputation_eckhart");
    for (said, rank) in [
        (
            "With Eckhart Security you're a Security Contractor.",
            "Security Contractor",
        ),
        (
            "You're a Security Contractor, at about 45,000.",
            "Security Contractor",
        ),
        (
            "With Eckhart Security you're a Jr. Security Contractor at about 12,000.",
            "Jr. Security Contractor",
        ),
        (
            "With Foxwell Enforcement you are a Sr. Contractor at about 2,000.",
            "Sr. Contractor",
        ),
    ] {
        assert_eq!(track(&eckhart, said), Some(vec![rank.to_owned()]), "{said}");
    }
    let card = standing(&eckhart, "You're a Security Contractor, at about 45,000.");
    assert_eq!(estimate(&card), Some("45,000"));
}

#[test]
fn a_page_of_pools_says_there_are_more_and_asks_for_them() {
    let mut page = call("pools_karna");
    let mut data: Value = serde_json::from_str(&page.result).unwrap();
    let rows = data["pools"]["rows"].as_array().unwrap().clone();
    data["pools"]["rows"] = json!([rows[0], rows[2]]);
    data["pools"]["nextCursor"] = json!("2");
    page.result = data.to_string();
    let said = "The Karna Rifle Battery (35 cap) comes from CFP outpost contracts.";
    let subject = Subject::find(std::slice::from_ref(&page), said, true, None).unwrap();
    let card = subject.card(said, false);
    assert_eq!(card.kind, CardKind::Blueprint);
    assert!(
        !card
            .notes
            .iter()
            .any(|note| note.contains("more missions give it")),
        "a count of a page: {:?}",
        card.notes
    );
    assert!(
        card.notes.iter().any(|note| note.contains("more pools")),
        "{:?}",
        card.notes
    );
    assert_eq!(
        subject.wants(),
        [(
            "reward_pools",
            json!({"query": "Karna Rifle Battery (35 cap)", "limit": 50})
        )]
    );
}

#[test]
fn a_terminal_whose_prices_are_no_list_has_no_lines() {
    let odd = made(
        "uex_commodity_prices",
        json!({"terminal": "x"}),
        &json!({"for": "TDD - Area 18", "prices": []}),
    );
    let subject = Subject::find(&[odd], "", true, None).unwrap();
    assert!(subject.card("", false).rows.is_empty());
}

#[test]
fn a_recipe_has_what_the_best_materials_make_of_armour_and_drives() {
    let armour = card(&["armor"], "The ADP takes ouratite and aslarite.");
    assert_eq!(armour.kind, CardKind::Recipe);
    let taken = row(&armour, "Damage taken");
    assert_eq!((taken.value.as_str(), taken.to.as_str()), ("60%", "54%"));
    assert_eq!(row(&armour, "Stun taken").to, "31%");
    assert_eq!(row(&armour, "Temperature").to, "-93 to 123 °C");
    let drive = card(
        &["quantum_drive"],
        "The Atlas is built from torite, tungsten and bexalite.",
    );
    assert_eq!(drive.kind, CardKind::Recipe);
    assert_eq!(row(&drive, "Top speed").to, "310,865 km/s");
}

#[test]
fn a_blueprint_from_contracts_names_them_whole_and_counts_the_rest() {
    let card = card(&["obtain_br2"], "");
    let giver = row(&card, "Blueprint");
    assert_eq!(
        giver.value,
        "Assistance Needed Against XenoThreat Raid, Clear Outlaw Data Center and 12 more"
    );
}

#[test]
fn places_of_a_box_from_a_page_are_not_counted_as_all() {
    let loot = card(&["rifle_loot"], "");
    assert!(loot.rows.iter().all(|row| !row.detail.contains(" 1 more")));
    let boxes = &loot.rows[0];
    assert_eq!(boxes.detail, "ASD Delving, Kaboos, Orbageddon and more");
}

#[test]
fn a_marketplace_nearest_match_names_what_was_asked() {
    let card = card(&["marketplace_nearest"], "");
    assert_eq!(
        (card.name.as_str(), card.nearest_to.as_str()),
        ("Polaris Bit", "Polaris")
    );
    assert_eq!(self::card(&["marketplace"], "").nearest_to, "");
}

#[test]
fn an_ore_counts_places_and_not_rocks() {
    let card = card(&["gold_mined"], "");
    let place = row(&card, "Where");
    assert_eq!(place.value, "Pyro IV, Bloom, Ignis");
    assert_eq!(place.detail, "and more places");
}

#[test]
fn a_contract_counts_every_earlier_one_and_its_variants_by_place() {
    let master = card(&["contract_master"], "");
    assert_eq!(row(&master, "Finish first").value, "5 earlier contracts");
    // Two variants: what both give, both places.
    let lines = |card: &Card| {
        let rows = card.rows.iter().filter(|r| r.label == "Reputation");
        rows.map(|r| format!("{} {}", r.value, r.detail))
            .collect::<Vec<_>>()
    };
    let tracker = card(&["contract_tracker"], "");
    assert_eq!(lines(&tracker), ["+50 Bounty Hunters Guild"]);
    assert_eq!(row(&tracker, "Where").value, "Nyx, Stanton1");
    assert!(
        tracker.notes.iter().any(|n| n.contains("variants")),
        "{:?}",
        tracker.notes
    );
    // The answer names the place: that one.
    let said = "In Nyx the Tracker Training Permit Certification gives 50 to each guild.";
    let nyx = card(&["contract_tracker"], said);
    assert_eq!(lines(&nyx).len(), 2);
    assert_eq!(row(&nyx, "Where").value, "Nyx");
}

#[test]
fn a_mission_has_its_reward_and_buy_in_and_its_blueprints() {
    let said = "Tracker Training Permit Certification pays 4,000 aUEC with a 500 buy-in.";
    let card = card(&["mission_tracker"], said);
    assert_eq!(card.name, "Tracker Training Permit Certification");
    assert_eq!(row(&card, "Pays").value, "4,000 aUEC");
    assert_eq!(row(&card, "Buy-in").value, "500 aUEC");
    let both = self::card(&["mission_tracker", "contract_tracker"], said);
    assert_eq!(row(&both, "Pays").value, "4,000 aUEC");
    assert!(has(&both, "Reputation"));
    let said = "End of a Salamander always awards one blueprint from a pool of eleven.";
    let subject = subject(&["mission_salamander"], said).unwrap();
    let card = subject.card(said, false);
    let blueprint = row(&card, "Blueprint");
    assert_eq!(
        (blueprint.value.as_str(), blueprint.detail.as_str()),
        ("100% chance of one", "out of 11")
    );
    assert!(subject.wants().is_empty(), "{:?}", subject.wants());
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
fn a_body_looks_up_its_trading_posts() {
    let codex = Codex::start(&[("uex_terminals", "terminals_daymar")]);
    let rig = Rig::hosted(&codex);
    rig.turn("what is Daymar like", &["planet_daymar"], "A hot moon.");
    assert!(!has(&rig.card(), "Trading posts"));
    let card = rig.filled();
    assert!(
        row(&card, "Trading posts")
            .value
            .starts_with("ArcCorp Mining Area 141")
    );
    assert_eq!(codex.tools(), ["uex_terminals"]);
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

#[test]
fn a_recipe_the_end_of_the_answer_reveals_still_looks_up_its_ores() {
    let codex = Codex::start(&[("where_mined", "copper_mined")]);
    let rig = Rig::hosted(&codex);
    let mut turn = rig.cards.begin(false);
    turn.found(&[call("rifle")], "The Model-K2 ", || rig.backend.clone());
    let said = "The Model-K2 takes corundum, copper and dolivine.";
    turn.finish("what is the K2 made of", said, || rig.backend.clone());
    let card = loop {
        let card = rig.card();
        if card.kind == CardKind::Recipe && !card.partial {
            break card;
        }
    };
    assert!(row(&card, "Wiring").detail.contains("mined on"), "{card:?}");
    assert!(codex.tools().contains(&"where_mined".to_owned()));
}

#[test]
fn filling_in_a_terminal_follows_its_pages() {
    let codex = Codex::start(&[("uex_commodity_prices", "terminal_page")]);
    let rig = Rig::hosted(&codex);
    let first: Vec<Value> = (0..50)
        .map(|i| traded(&format!("Ore {i}"), Some(1000.0 - f64::from(i)), None, 0))
        .collect();
    let mut turn = rig.cards.begin(false);
    let calls = [terminal(first, 120, json!("50"))];
    rig.run(&mut turn, "what does TDD buy", &calls, "Ore 0 pays most.");
    rig.filled();
    eventually("the session to be ended", || {
        codex.seen.lock().unwrap().contains(&"DELETE".to_owned())
    });
    let asked: Vec<String> = codex
        .take()
        .into_iter()
        .filter(|line| line.starts_with("uex_commodity_prices"))
        .collect();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked[0].contains(r#""cursor":"50""#) && asked[1].contains(r#""cursor":"100""#));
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

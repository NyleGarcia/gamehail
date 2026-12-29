//! Open Lab Page (`tests/test_lab.py`), and the same inputs through Python's `lab.py`
//! (`lab.py` beside this file). No test touches the network beyond this machine or starts a
//! browser.

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use common::{eventually, python, repo, script};
use gamehail_control::config::LabConfig;
use gamehaild::{
    backend::ToolCall,
    lab::{
        Entity, Fetch, FetchError, Lab, Limits, Machine, Question, Window, allowed, build_url,
        find_entity, http_fetch, split_command,
    },
};
use serde_json::{Value, json};

const BASE: &str = "https://lab.starorg.tools";

fn fixture(name: &str) -> Value {
    let path = repo().join("tests/fixtures").join(name);
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// Real starorg-codex answers.
fn results() -> Vec<ToolCall> {
    let results = fixture("codex_results.json");
    let call = |r: &Value| ToolCall {
        name: r["tool"].as_str().unwrap().to_owned(),
        args: r["args"].clone(),
        result: r["text"].as_str().unwrap().to_owned(),
    };
    results.as_array().unwrap().iter().map(call).collect()
}

fn result(tool: &str, asked: &str) -> ToolCall {
    let is = |c: &ToolCall| {
        let first = c.args.as_object().unwrap().values().next().unwrap();
        c.name.ends_with(&format!("__{tool}")) && first == asked
    };
    results().into_iter().find(is).unwrap()
}

/// A made-up answer.
fn answer(tool: &str, args: Value, result: &Value) -> ToolCall {
    ToolCall {
        name: format!("mcp__c__{tool}"),
        args,
        result: result.to_string(),
    }
}

/// The site's files, answered as this says, and which were asked for.
struct Site {
    files: Value,
    asked: Mutex<Vec<String>>,
    /// A file this one is refused with.
    broken: Mutex<Option<(&'static str, FetchError)>>,
    hangs: AtomicBool,
}

impl Site {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            files: fixture("lab_site.json"),
            asked: Mutex::default(),
            broken: Mutex::default(),
            hangs: AtomicBool::new(false),
        })
    }

    fn fetch(self: &Arc<Self>) -> Fetch {
        let site = Arc::clone(self);
        Arc::new(move |url| {
            let name = url.strip_prefix(BASE).unwrap();
            let name = name.trim_start_matches('/').strip_suffix(".json").unwrap();
            site.asked.lock().unwrap().push(name.to_owned());
            if site.hangs.load(SeqCst) {
                eventually("the test to let go", || !site.hangs.load(SeqCst));
            }
            match &*site.broken.lock().unwrap() {
                Some((which, e)) if name == *which || which.is_empty() => Err(e.clone()),
                _ => Ok(site.files[name].clone()),
            }
        })
    }

    fn lab(self: &Arc<Self>, limits: Limits) -> Lab {
        Lab::with(LabConfig::default(), machine(&[]), self.fetch(), limits)
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

fn machine(installed: &'static [&'static str]) -> Machine {
    Machine {
        which: Box::new(|name| {
            let found = installed.contains(&name);
            found.then(|| PathBuf::from(format!("/bin/{name}")))
        }),
        in_user_service: false,
        profile: "/cache/lab-browser".into(),
    }
}

fn command(command: &str) -> LabConfig {
    LabConfig {
        command: command.to_owned(),
        ..LabConfig::default()
    }
}

// -- against Python ----------------------------------------------------------
#[test]
fn everything_python_decides_is_decided_the_same_here() {
    let mut calls = results();
    // What the captured answers leave out: corrected names, one mission, odd shapes.
    let mut corrected: Value =
        serde_json::from_str(&result("how_to_obtain", "gladius").result).unwrap();
    let extra = json!({"item": {"className": "x_1", "name": "Gladius Model"},
        "blueprints": [{"record": "BlueprintRecord.BP_x"}], "shops": {"rows": [
            {"location": "A, B, Pyro"}, {"location": "Nyx"}, {"location": "C, Pyro"}]}});
    corrected["results"].as_array_mut().unwrap().push(extra);
    for used in [
        json!("Gladius Model"),
        json!({"key": "x_1", "name": "Gladius Model"}),
    ] {
        corrected["inexact"] = json!({"asked": "gladus", "used": used, "others": []});
        let args = json!({"item": "gladus"});
        calls.push(answer("how_to_obtain", args, &corrected));
    }
    let salvage = result("mission", "Adagio Holdings in Need of Salvagers");
    let mut one: Value = serde_json::from_str(&salvage.result).unwrap();
    let rows = one["contracts"]["rows"].as_array().unwrap().clone();
    let intro = rows
        .iter()
        .find(|r| r["contract"] == "Adagio_Salvage_Nyx_Intro");
    one["contracts"] = json!({"total": 1, "rows": [intro.unwrap()]});
    calls.push(answer("mission", json!({"query": "adagio"}), &one));
    let ore = json!({"results": [{"ore": "MinableElement_FPS_Saldynium", "name": "Saldynium"}]});
    calls.push(answer("where_mined", json!({"ore": "x"}), &ore));
    calls.push(answer(
        "uex_commodity_prices",
        json!({"commodity": "Decari Pod"}),
        &json!({}),
    ));
    calls.push(answer("uex_commodity_prices", json!({}), &json!({})));
    let ship = json!({"kind": "ship", "className": "ANVL_Arrow", "name": ""});
    calls.push(answer("item", json!({}), &json!({"item": ship})));
    calls.push(answer(
        "item",
        json!({}),
        &json!({"item": {"key": "Banu Thing"}}),
    ));
    for text in [
        "",
        "not json",
        "[]",
        "null",
        r#"{"item": null}"#,
        r#"{"item": "x"}"#,
        r#"{"item": {"name": "x"}}"#,
        r#"{"results": {"a": 1}}"#,
        r#"{"results": [null, 3]}"#,
    ] {
        for tool in [
            "item",
            "search",
            "compare",
            "where_mined",
            "how_to_obtain",
            "mission",
            "brand_new",
        ] {
            calls.push(ToolCall {
                name: format!("mcp__c__{tool}"),
                args: json!({}),
                result: text.to_owned(),
            });
        }
    }

    let values = [
        "a b&ship=x#y",
        "../../etc",
        "'; rm -rf ~ $(id) `id`",
        "é%20",
        "Müller's FS-9 (LMG)",
        "~-_.",
        "ﬁ — ½",
    ];
    let links = [
        "https://lab.starorg.tools/ttk.html?a=b#c",
        "HTTPS://lab.starorg.tools/",
        "https://lab.starorg.tools",
        "https://LAB.starorg.tools/",
        "http://lab.starorg.tools/ttk.html",
        "https://evil.example/ttk.html",
        "https://lab.starorg.tools.evil.example/",
        "https://lab.starorg.tools@evil.example/",
        "https://a@lab.starorg.tools/",
        "https://lab.starorg.tools:8443/",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "--app=https://lab.starorg.tools/",
        "//lab.starorg.tools/",
        "https://evil.example\\@lab.starorg.tools/",
        "https://lab.starorg.tools/a b",
        "https://lab.starorg.tools/\n",
        "https:///x",
        "https://?lab.starorg.tools",
        "",
    ];
    let commands = [
        "firefox --new-window",
        "v --url={url} -x",
        "  a\t b\n",
        "'a b'\"c d\" e\\ f",
        "''",
        r#""a\"b\\c\d$x`" 'a\b'"#,
        "# no comment",
        "oops 'open",
        "oops \"open",
        "oops\\",
        "",
    ];
    let windows = [
        ("", vec!["chromium", "brave"]),
        ("", vec![]),
        ("my-view --small", vec!["chromium"]),
        ("v --url={url} -x", vec![]),
        ("  ", vec![]),
    ];
    let keys = [
        "KEY_F13",
        "KEY_MUTE",
        "BTN_TRIGGER_HAPPY5",
        "BTN_LEFT",
        "KEY_NOPE",
    ];
    let as_json = |c: &ToolCall| json!({"name": c.name, "args": c.args, "result": c.result});
    let site = Site::new();
    let job = json!({
        "site": site.files, "base": BASE, "values": values, "links": links, "keys": keys,
        "commands": commands, "windows": windows,
        "calls": calls.iter().map(as_json).collect::<Vec<_>>(),
    });
    let mut child = Command::new(python())
        .env("PYTHONPATH", repo().join("src"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("XDG_CACHE_HOME", "/cache")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/lab.py"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(job.to_string().as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "lab.py failed, see stderr");
    let want: Value = serde_json::from_slice(&output.stdout).unwrap();

    let mut found = 0;
    for (n, call) in calls.iter().enumerate() {
        let entity = find_entity(std::slice::from_ref(call));
        found += usize::from(entity.is_some());
        let question = |q| {
            Question::ALL
                .iter()
                .find(|(known, _)| *known == q)
                .unwrap()
                .1
        };
        let got = entity.as_ref().map(|e| {
            json!({
                "question": question(e.question), "key": e.key, "name": e.name,
                "systems": e.systems, "blueprint": e.blueprint, "contracts": e.contracts,
                "ids": e.ids,
            })
        });
        assert_eq!(
            json!(got),
            want["entities"][n],
            "{} {}",
            call.name,
            call.args
        );
        // A Lab each, as in lab.py.
        let page = entity.map(|e| {
            let page = site.lab(Limits::default()).page_for(BASE, &e);
            page.unwrap_or_else(|e| format!("error: {e}"))
        });
        assert_eq!(json!(page), want["pages"][n], "{} {}", call.name, call.args);
    }
    assert!(found >= 20, "{found}");
    for (n, value) in values.iter().enumerate() {
        let url = build_url(BASE, "map.html", &[("item", (*value).to_owned())]);
        assert_eq!(json!(url), want["urls"][n]);
        assert!(allowed(&url, BASE));
    }
    for (n, link) in links.iter().enumerate() {
        assert_eq!(json!(allowed(link, BASE)), want["allowed"][n], "{link}");
    }
    for (n, line) in commands.iter().enumerate() {
        let got = split_command(line).map_or_else(|e| json!(e), |words| json!(words));
        assert_eq!(got, want["words"][n], "{line}");
    }
    for (n, (line, _)) in windows.iter().enumerate() {
        let machine = Machine {
            profile: "/cache/gamehail/lab-browser".into(),
            ..machine(if n == 0 { &["brave", "chromium"] } else { &[] })
        };
        let got = Window::new(command(line), machine).argv("https://x/ y");
        assert_eq!(json!(got.unwrap()), want["argv"][n], "{line}");
    }
    let table = include_str!("../assets/keys.txt");
    for (n, key) in keys.iter().enumerate() {
        let mut lines = table.lines().filter_map(|l| l.split_once(' '));
        let code = lines.find(|(name, _)| name == key).map(|(_, code)| code);
        let code: Option<u16> = code.map(|code| code.parse().unwrap());
        assert_eq!(json!(code), want["keys"][n], "{key}");
    }
}

// -- pages -------------------------------------------------------------------
#[test]
fn the_last_lookup_that_found_something_wins() {
    let calls = [
        result("item", "gladius"),
        result("item", "FR-76"),
        result("where_mined", "quantanium"), // no matches
    ];
    assert_eq!(find_entity(&calls).unwrap().name, "FR-76");
}

#[test]
fn no_page_says_so_by_name() {
    let site = Site::new();
    for (question, name) in Question::ALL {
        let entity = Entity::new(question, "banu_thing", "Banu Thing");
        let error = site.lab(Limits::default()).page_for(BASE, &entity);
        assert_eq!(
            error.unwrap_err(),
            "the lab has no page for Banu Thing",
            "{name}"
        );
    }
}

// -- the site's data ---------------------------------------------------------
const NOT_KEPT: Limits = Limits {
    press_budget: Duration::from_millis(300),
    index_ttl: Duration::ZERO,
    retry: Duration::from_secs(60),
};

fn ship() -> Entity {
    Entity::new(Question::Ship, "AEGS_Gladius", "Gladius")
}

/// A press that reads several files.
fn nowhere_to_buy() -> Entity {
    Entity::new(Question::Buy, "vk00", "VK-00")
}

#[test]
fn site_data_is_kept_and_survives_an_outage() {
    let site = Site::new();
    let lab = site.lab(Limits::default());
    for _ in 0..2 {
        lab.page_for(BASE, &ship()).unwrap();
        lab.page_for(&format!("{BASE}/"), &ship()).unwrap();
    }
    assert_eq!(site.asked(), ["loadout"]);

    let lab = site.lab(Limits {
        press_budget: Duration::from_secs(5),
        ..NOT_KEPT
    });
    lab.page_for(BASE, &ship()).unwrap();
    let down = FetchError::Unreachable("no route".to_owned());
    *site.broken.lock().unwrap() = Some(("", down));
    assert!(lab.page_for(BASE, &ship()).is_ok(), "the kept copy");
    let error = lab.page_for(BASE, &nowhere_to_buy()).unwrap_err();
    assert_eq!(error, "could not check the lab's map-uex data: no route");
}

#[test]
fn a_hanging_site_costs_one_wait_then_none() {
    let site = Site::new();
    let lab = site.lab(NOT_KEPT);
    lab.page_for(BASE, &nowhere_to_buy()).unwrap_err();
    assert!(site.asked().len() > 2, "the chain reads several files");
    site.asked.lock().unwrap().clear();
    site.hangs.store(true, SeqCst);
    for limit in [2000, 250] {
        // the second press does not wait at all
        let began = Instant::now();
        let error = lab.page_for(BASE, &nowhere_to_buy()).unwrap_err();
        assert_eq!(error, "the lab has no page for VK-00");
        assert!(began.elapsed() < Duration::from_millis(limit));
    }
    assert_eq!(site.asked().len(), 1);
    site.hangs.store(false, SeqCst);
}

#[test]
fn nothing_kept_and_a_hanging_site_ends_at_the_budget() {
    let site = Site::new();
    let lab = site.lab(Limits {
        press_budget: Duration::from_millis(300),
        ..Limits::default()
    });
    site.hangs.store(true, SeqCst);
    for _ in 0..2 {
        let began = Instant::now();
        let error = lab.page_for(BASE, &ship()).unwrap_err();
        assert!(error.ends_with("the site took too long"), "{error}");
        assert!(began.elapsed() < Duration::from_secs(2));
    }
    // The second press joined the fetch of the first, and what came too late for them
    // serves the next one.
    site.hangs.store(false, SeqCst);
    eventually("the late file", || lab.page_for(BASE, &ship()).is_ok());
    assert_eq!(site.asked(), ["loadout"]);
}

#[test]
fn one_missing_file_does_not_hold_back_the_others() {
    let site = Site::new();
    let lab = site.lab(Limits {
        press_budget: Duration::from_secs(5),
        retry: Duration::from_millis(400),
        ..NOT_KEPT
    });
    let gun = Entity::new(Question::Stats, "behr_lmg_ballistic_01", "FS-9 LMG");
    let press = |entity: &Entity| lab.page_for(BASE, entity).unwrap();
    press(&gun);
    press(&ship());
    site.asked.lock().unwrap().clear();
    let missing = FetchError::Bad("HTTP error 404".to_owned());
    *site.broken.lock().unwrap() = Some(("kit", missing));
    press(&gun);
    press(&gun);
    press(&ship());
    assert_eq!(site.asked(), ["kit", "loadout"]);
    std::thread::sleep(Duration::from_millis(450));
    press(&gun);
    assert_eq!(site.asked(), ["kit", "loadout", "kit"]);
}

/// The real client against a server on this machine.
#[test]
fn files_are_fetched_over_http() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for (status, body) in [
            ("200 OK", r#"{"a": 1}"#),
            ("404 Not Found", "x"),
            ("200 OK", "x"),
        ] {
            let (mut stream, _) = server.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
            let length = body.len();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            )
            .unwrap();
        }
    });
    let fetch = http_fetch();
    let url = format!("{base}/x.json");
    assert_eq!(fetch(&url).unwrap(), json!({"a": 1}));
    assert!(matches!(fetch(&url), Err(FetchError::Bad(why)) if why.contains("404")));
    assert!(matches!(fetch(&url), Err(FetchError::Bad(_))), "not JSON");
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let closed = fetch(&format!("http://{}/x.json", closed.unwrap()));
    assert!(matches!(closed, Err(FetchError::Unreachable(_))));
}

/// `cargo test -p gamehaild --test lab -- --ignored`: the real site still has the files, in
/// the shape read here. Opens nothing.
#[test]
#[ignore = "needs the network"]
fn the_real_site_still_answers() {
    let limits = Limits {
        press_budget: Duration::from_secs(60),
        ..Limits::default()
    };
    let lab = Lab::with(LabConfig::default(), machine(&[]), http_fetch(), limits);
    for (tool, asked) in [
        ("where_mined", "quantainium"),
        ("item", "gladius"),
        ("item", "behr_lmg_ballistic_01"),
        ("how_to_obtain", "F55 LMG"),
        ("where_to_buy", "FS-9 LMG"),
    ] {
        let entity = find_entity(&[result(tool, asked)]).unwrap();
        println!("{tool} {asked}: {}", lab.page_for(BASE, &entity).unwrap());
    }
    let nowhere = Entity::new(Question::Mission, "zzqx", "zzqx");
    let error = lab.page_for(BASE, &nowhere).unwrap_err();
    assert_eq!(
        error, "the lab has no page for zzqx",
        "missions.json was read"
    );
}

#[test]
fn a_plain_http_lab_opens_nothing() {
    let site = Site::new();
    let fetch = site.fetch();
    let lab = Lab::with(
        command("/no/such/browser"), // would be the error if it came that far
        machine(&[]),
        Arc::new(move |url| fetch(&url.replace("http:", "https:"))),
        Limits::default(),
    );
    let calls = [result("item", "gladius")];
    let error = lab.open("http://lab.starorg.tools", &calls).unwrap_err();
    assert!(error.starts_with("refusing to open http://"), "{error}");
}

// -- the window --------------------------------------------------------------
/// A browser that notes its arguments and stays open.
fn browser(dir: &Path, stays: bool) -> String {
    let program = dir.join("browser");
    let stay = if stays { "exec sleep 60" } else { "" };
    let log = dir.join("argv");
    let body = format!(
        "#!/bin/sh\necho \"$$ $#\" \"$@\" >> {}\n{stay}\n",
        log.display()
    );
    script(&program, &body);
    program.display().to_string()
}

fn opened(dir: &Path, count: usize) -> Vec<String> {
    let read = || fs::read_to_string(dir.join("argv")).unwrap_or_default();
    eventually("the browser", || read().lines().count() >= count);
    read().lines().map(str::to_owned).collect()
}

fn alive(pid: &str) -> bool {
    Path::new("/proc").join(pid).exists()
}

#[test]
fn a_second_press_replaces_our_window() {
    let dir = tempfile::tempdir().unwrap();
    let program = PathBuf::from(browser(dir.path(), true));
    let machine = Machine {
        which: Box::new(move |name| (name == "brave").then(|| program.clone())),
        in_user_service: true, // the window we own stays in the service
        profile: dir.path().join("profile"),
    };
    let mut window = Window::new(LabConfig::default(), machine);
    window.open("one").unwrap();
    let first = opened(dir.path(), 1);
    window.open("two").unwrap();
    let both = opened(dir.path(), 2);
    let pid = |line: &str| line.split(' ').next().unwrap().to_owned();
    assert!(both[0].contains(" --app=one --window-size=820,900 --user-data-dir="));
    assert!(both[1].contains(" --app=two "));
    assert!(!alive(&pid(&first[0])) && alive(&pid(&both[1])));
    let killed = Command::new("kill").arg(pid(&both[1])).status();
    assert!(killed.unwrap().success());
}

#[test]
fn a_custom_command_is_never_killed_and_no_shell_sees_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let mut window = Window::new(command(&browser(dir.path(), true)), machine(&[]));
    let hostile = format!("$(touch {}/owned);`id`", dir.path().display());
    window.open(&hostile).unwrap();
    window.open("two").unwrap();
    let lines = opened(dir.path(), 2);
    let pids: Vec<&str> = lines.iter().map(|l| l.split(' ').next().unwrap()).collect();
    assert!(lines.iter().any(|l| l.ends_with(&format!(" 1 {hostile}"))));
    assert!(!dir.path().join("owned").exists());
    assert!(pids.iter().all(|pid| alive(pid)));
    for pid in pids {
        Command::new("kill").arg(pid).status().unwrap();
    }
}

#[test]
fn a_missing_or_broken_command_is_an_error_in_words() {
    let open = |line: &str| {
        let mut window = Window::new(command(line), machine(&[]));
        window.open(BASE).unwrap_err()
    };
    let missing = open("no-such-browser");
    assert!(
        missing.starts_with("could not start no-such-browser: "),
        "{missing}"
    );
    assert_eq!(
        open("oops 'open"),
        "[lab] command is not a valid command line: No closing quotation"
    );
}

#[test]
fn a_browser_that_is_not_ours_leaves_the_service() {
    let started = |installed: &'static [&'static str], in_user_service, line: &str| {
        let machine = Machine {
            in_user_service,
            ..machine(installed)
        };
        let window = Window::new(command(line), machine);
        let (argv, ours) = window.argv(BASE).unwrap();
        assert!(!ours);
        window.detached(argv).join(" ")
    };
    let all: &[&str] = &["firefox", "xdg-open", "systemd-run"];
    let scope = "/bin/systemd-run --user --scope --collect --quiet \
                 --description=gamehail lab page";
    assert_eq!(
        started(all, true, "firefox --new-window"),
        format!("{scope} -- firefox --new-window {BASE}")
    );
    assert_eq!(
        started(all, true, ""),
        format!("{scope} -- xdg-open {BASE}")
    );
    // A "$" in the command is the pilot's, not systemd-run's to expand.
    assert_eq!(
        started(all, true, "firefox '$x'"),
        format!("{scope} --expand-environment=no -- firefox $x {BASE}")
    );
    let plain = format!("firefox {BASE}");
    assert_eq!(started(all, false, "firefox"), plain);
    assert_eq!(started(&["firefox"], true, "firefox"), plain);
    assert_eq!(started(&["systemd-run"], true, "firefox"), plain);
}

#[test]
fn a_trade_route_opens_its_commoditys_page() {
    let routes = |rows: Value| json!({"routes": {"total": 1, "rows": rows}});
    let row =
        json!([{"commodity_name": "Carbon", "origin_terminal_name": "Admin - Everus Harbor"}]);
    // Asked by commodity, and from a terminal: the route that leads says which.
    let by_name = answer(
        "uex_trade_routes",
        json!({"commodity": "carbon"}),
        &routes(row.clone()),
    );
    let from = answer(
        "uex_trade_routes",
        json!({"from": "Everus Harbor"}),
        &routes(row),
    );
    for call in [by_name, from] {
        let entity = find_entity(&[call]).expect("a commodity");
        assert_eq!(
            (entity.key.as_str(), entity.name.as_str()),
            ("Carbon", "Carbon")
        );
    }
    // A run is the ship's hold and then the routes: the routes decide.
    let hold = answer(
        "cargo",
        json!({"ship": "Hull C"}),
        &json!({"ship": "MISC Hull C"}),
    );
    let none = answer(
        "uex_trade_routes",
        json!({"from": "Nowhere"}),
        &routes(json!([])),
    );
    assert!(find_entity(&[hold, none]).is_none());
}

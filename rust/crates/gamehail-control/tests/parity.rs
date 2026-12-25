//! Differential tests: the same inputs through the Python package and through this crate,
//! the results compared as JSON. `parity.py` is the Python half.
//!
//! Needs the repo's `.venv` (or `GAMEHAIL_PYTHON`); without it these tests fail rather than
//! pass by being skipped.

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::{Command as Process, Stdio},
    time::Duration,
};

use common::{Stub, python, repo};
use gamehail_control::{config, events::EventBus, games, server::ControlServer};
use serde_json::{Value, json};

fn ask_python(mut process: Process, jobs: &Value) -> Vec<Value> {
    let mut child = process
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/parity.py"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the repo's .venv, or GAMEHAIL_PYTHON, is needed for the parity tests");
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(jobs.to_string().as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "parity.py failed, see stderr");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Every difference between two values, with its path. Numbers compare by value: Python
/// keeps `120` where the Rust field is a float.
fn differences(at: &str, python: &Value, rust: &Value, out: &mut Vec<String>) {
    match (python, rust) {
        (Value::Object(p), Value::Object(r)) => {
            for key in p.keys().chain(r.keys().filter(|k| !p.contains_key(*k))) {
                match (p.get(key), r.get(key)) {
                    (Some(p), Some(r)) => differences(&format!("{at}.{key}"), p, r, out),
                    (p, r) => out.push(format!("{at}.{key}: python {p:?}, rust {r:?}")),
                }
            }
        }
        (Value::Array(p), Value::Array(r)) if p.len() == r.len() => {
            for (n, (p, r)) in p.iter().zip(r).enumerate() {
                differences(&format!("{at}[{n}]"), p, r, out);
            }
        }
        (Value::Number(p), Value::Number(r)) if p.as_f64() == r.as_f64() => {}
        _ if python == rust => {}
        _ => out.push(format!("{at}: python {python}, rust {rust}")),
    }
}

fn assert_same(what: &str, python: &Value, rust: &Value) {
    let mut found = Vec::new();
    differences("", python, rust, &mut found);
    assert!(found.is_empty(), "{what}:\n{}", found.join("\n"));
}

/// `(name, config.toml, config.local.toml, profile argument)`. `WORK` becomes a temp path.
const CONFIGS: &[(&str, &str, &str, Option<&str>)] = &[
    ("empty", "", "", None),
    (
        "every section",
        r#"
        work_dir = "WORK//work/"
        [backend]
        mode = "oneshot"
        mcp_config = "~/x/mcp.json"
        mcp_fallback = "rel/./local.json"
        system_prompt = "short"
        allowed_tools = ["Read", "mcp__x"]
        restricted = false
        effort = ""
        add_dirs = ["~", "~/a/./b//c/", "/abs/", "rel/../x"]
        timeout_s = 7
        max_turns = 0
        [hotkeys]
        enabled = true
        ask_voice = "BTN_TRIGGER_HAPPY5"
        devices = ["/dev/input/event5"]
        min_hold_ms = 1
        [stt]
        input_device = "mic"
        device = "cpu"
        samplerate = 48000
        max_seconds = 12.5
        vocabulary = ["Hurston", "Müller"]
        [tts]
        enabled = false
        voice_model = "~/v.onnx"
        fallback_voice = "~/f.onnx"
        kokoro_model = "full"
        kokoro_threads = 2
        pronounce = { aUEC = "Ay U E C" }
        speaker = 3
        length_scale = 1.1
        player = "aplay"
        peak = 1
        [[tts.channels]]
        name = "a"
        voice_model = "~/c.onnx"
        volume = 2
        [[tts.channels]]
        [tts.routes]
        ask_voice = []
        custom = ["a", "b"]
        [screen]
        mode = "full"
        [overlay]
        opacity = 1
        margin = 0
        card = false
        [obs]
        enabled = true
        port = 1234
        squad_only = true
        [ui]
        tray = false
        [games]
        auto_switch = false
        default = "minecraft"
        override = "star-citizen"
        [lab]
        command = "firefox {url}"
        width = 1
        "#,
        "",
        None,
    ),
    (
        "empty paths mean unset",
        "work_dir = 'WORK'\n[backend]\nmcp_config = ''\n[tts]\nvoice_model = ''\n\
         fallback_voice = ''\n[[tts.channels]]\nvoice_model = ''",
        "",
        None,
    ),
    (
        "the overlay beats the file and its profile",
        "work_dir = 'WORK/a'\nprofile = 'p'\n[tts]\npeak = 0.1\nplayer = 'aplay'\n\
         [profiles.p.tts]\npeak = 0.2\nspeaker = 1\n[profiles.p]\nwork_dir = 'WORK/b'",
        "[tts]\npeak = 0.3\n[overlay]\ncorner = 'bottom-left'",
        None,
    ),
    (
        "the overlay's profile table is last",
        "work_dir = 'WORK'\n[backend]\nmodel = 'a'\n[profiles.q.backend]\nmodel = 'b'",
        "profile = 'q'\n[backend]\nmodel = 'c'\n[profiles.q.backend]\nmodel = 'd'\n\
         [profiles.q.stt]\nlanguage = 'de'",
        None,
    ),
    (
        "the argument picks the profile",
        "work_dir = 'WORK'\nprofile = 'p'\n[profiles.p.stt]\nmodel = 'a'\n\
         [profiles.r.stt]\nmodel = 'b'",
        "profile = 'p'",
        Some("r"),
    ),
    (
        "empty and unknown profiles",
        "work_dir = 'WORK'\nprofile = 'gone'\nprofiles = 3",
        "profile = ''",
        Some(""),
    ),
    (
        "lists and routes replace, not merge",
        "work_dir = 'WORK'\n[[tts.channels]]\nname = 'x'\n[[tts.channels]]\nname = 'y'\n\
         [tts.routes]\nask_voice = ['x']\nask_screen = ['y']",
        "[[tts.channels]]\nname = 'z'\n[tts.routes]\nask_voice = ['z']",
        None,
    ),
    (
        "work_dir already listed",
        "work_dir = 'WORK/w'\n[backend]\nadd_dirs = ['WORK/w/', '/other']",
        "",
        None,
    ),
    (
        "advanced settings: a game's keys are layered, its tables are not merged",
        r#"
        work_dir = "WORK"
        [advanced.star-citizen]
        instructions = """I "fly"
        a Prospector"""
        knowledge_dir = "~/notes"
        mishears = { "b" = "2", "a" = "1", "c.d" = "\u0000é" }
        [advanced.minecraft.pronounce]
        x = "y"
        [profiles.default.advanced.star-citizen]
        knowledge_for_squad = true
        "#,
        "[advanced.star-citizen]\nmishears = { z = 'q' }\ninstructions = ''\n[advanced.new]\nx = 1.5",
        None,
    ),
    (
        "broken advanced settings do not stop it",
        "work_dir = 'WORK'\nadvanced = 3\n[profiles.default.advanced]\nstar-citizen = 'x'\n\
         minecraft = { instructions = 5, mishears = [1, { a = 2 }], colour = 'red' }",
        "[advanced.star-citizen]\npronounce = 'x'",
        None,
    ),
    (
        "CRLF line endings",
        "work_dir = 'WORK'\r\n[backend]\r\nsystem_prompt = \"\"\"\r\none\r\ntwo \\\r\n  three\"\"\"\r\n",
        "",
        None,
    ),
    (
        "unknown top-level keys",
        "work_dir = 'WORK'\nnope = 1\n[nope2]\nx = 1",
        "",
        None,
    ),
    // Both must refuse these.
    (
        "unknown key",
        "work_dir = 'WORK'\n[backend]\nmodle = 'x'",
        "",
        None,
    ),
    (
        "what is filled in is no setting",
        "work_dir = 'WORK'\n[backend]\nnotes = '/x'",
        "",
        None,
    ),
    (
        "unknown channel key",
        "work_dir = 'WORK'\n[[tts.channels]]\nnmae = 'x'",
        "",
        None,
    ),
    (
        "unknown key in the overlay",
        "work_dir = 'WORK'",
        "[stt]\nx = 1",
        None,
    ),
    ("not TOML", "work_dir = ", "", None),
    ("overlay not TOML", "work_dir = 'WORK'", "[[[", None),
];

#[test]
fn configs_load_to_the_same_values() {
    let dir = tempfile::tempdir().unwrap();
    let example = fs::read_to_string(repo().join("config/config.example.toml")).unwrap();
    let mut cases = vec![
        ("shipped example", example.as_str(), "", None),
        (
            "shipped example with an overlay",
            example.as_str(),
            "[tts]\npeak = 0.25\n[ui]\ntray = false\n[backend]\nmodel = 'haiku'",
            None,
        ),
    ];
    // The default work_dir is the live daemon's; "empty" is the one case that keeps it, and
    // loading only makes sure the directory exists.
    cases.extend_from_slice(CONFIGS);

    let mut jobs = Vec::new();
    for (n, (_, file, local, profile)) in cases.iter().enumerate() {
        let home = dir.path().join(n.to_string());
        fs::create_dir(&home).unwrap();
        let fill = |text: &str| text.replace("WORK", home.to_str().unwrap());
        let path = home.join("config.toml");
        fs::write(&path, fill(file)).unwrap();
        if !local.is_empty() {
            fs::write(home.join("config.local.toml"), fill(local)).unwrap();
        }
        jobs.push(json!({"kind": "config", "path": path, "profile": profile}));
    }
    jobs.push(json!({"kind": "config", "path": dir.path().join("no/file.toml"), "profile": null}));
    let mut names: Vec<&str> = cases.iter().map(|c| c.0).collect();
    names.push("no file at all");

    let expected = ask_python(python(), &json!(jobs));
    let mut refused = 0;
    for ((name, job), want) in names.iter().zip(&jobs).zip(&expected) {
        let path = Path::new(job["path"].as_str().unwrap());
        let got = config::load(Some(path), job["profile"].as_str());
        match (want.get("raised"), got) {
            (Some(_), Err(_)) => refused += 1,
            (Some(why), Ok(_)) => panic!("{name}: Python refuses it ({why}), Rust does not"),
            (None, Err(e)) => panic!("{name}: Rust refuses it ({e}), Python does not"),
            (None, Ok(cfg)) => {
                assert_same(name, want, &json!(cfg));
                assert!(cfg.work_dir.is_dir(), "{name}: work_dir not created");
            }
        }
    }
    assert_eq!(refused, 6);
}

/// User files covering the merge rules and the odd shapes.
const USER_MODULES: &[(&str, &str)] = &[
    (
        "star-citizen",
        r#"
        [game]
        model = "opus"
        vocabulary = ["Laranite", "my own word", "Laranite"]
        pronounce = { mine = "yours" }
        [mcp.codex]
        type = "http"
        url = "https://$CARGO_PKG_NAME/${CARGO_PKG_NAME}/$NOT_SET_X/${NOT_SET_X}/$/"
        headers = { Authorization = "Bearer $CARGO_PKG_NAME", X = "ü" }
        "#,
    ),
    (
        "mine",
        r#"
        [mcp.zeta]
        command = "$HOME/bin/x"
        args = ["--n", 3, "$HOME", "~/no", true]
        env = { B = "$HOME", A = "1" }
        nested = { list = [1, 2.5, false, { k = "v" }], empty = [], none = {} }
        [mcp.alpha]
        command = "a"
        [game]
        id = "renamed"
        detect = ["OtherGame"]
        prewarm = [["search", { query = "x", limit = 1 }]]
        names_tool = "guide"
        effort = "high"
        lab = "https://lab.example"
        "#,
    ),
    // No [game] table: the top level is the game, and a top-level mcp_config counts.
    (
        "flat",
        "name = 'Flat'\ndetect = ['flat.exe']\nmcp_config = '$HOME/flat/../m.json'\n\
         [mcp.x]\ncommand = 'y'",
    ),
    // With one, it does not.
    (
        "toplevel",
        "mcp_config = '/top.json'\n[game]\nname = ''\n[mcp.x]\ncommand = 'y'",
    ),
    // Same, merged onto a bundled module.
    ("elden-ring", "mcp_config = '/top.json'\nname = 'ignored'"),
    ("minecraft", "[game]\nmcp_config = '~/mc.json'\ndetect = []"),
    ("empty", ""),
    ("broken", "not toml {{{"),
    // Two files, one id: the later name wins.
    ("dup-a", "[game]\nid = 'dup'\nname = 'A'"),
    ("dup-b", "[game]\nid = 'dup'\nname = 'B'"),
    (
        "crlf",
        "[game]\r\nsystem_prompt = \"\"\"\r\none\r\ntwo\r\n\"\"\"\r\n",
    ),
];

#[test]
fn game_modules_load_to_the_same_values() {
    let dir = tempfile::tempdir().unwrap();
    let user = dir.path().join("user");
    let none = dir.path().join("none");
    let odd = dir.path().join("odd");
    fs::create_dir(&user).unwrap();
    fs::create_dir(&odd).unwrap();
    for (name, body) in USER_MODULES {
        fs::write(user.join(format!("{name}.toml")), body).unwrap();
    }
    // Bundled files without [game], which no shipped module has.
    fs::write(odd.join("flat.toml"), "name = 'Base'\neffort = 'low'").unwrap();
    fs::write(
        odd.join("mine.toml"),
        "[game]\nid = 'renamed'\n[mcp.alpha]\nurl = 'u'",
    )
    .unwrap();

    let job = |bundled: &Value, user: &Path, processes: &[&str], auto: bool, over: Option<&str>| {
        json!({
            "kind": "modules", "bundled": bundled, "user": user, "work": dir.path().join("work"),
            "processes": processes, "auto": auto, "override": over, "default": "generic",
        })
    };
    let shipped = &json!(repo().join("src/gamehail/games"));
    let jobs = [
        job(shipped, &none, &["bash", "starcitizen.exe"], true, None),
        job(shipped, &none, &["StarCitizen.exe"], false, None),
        job(shipped, &none, &[], true, Some("minecraft")),
        job(shipped, &user, &["OTHERGAME-x64"], true, Some("no-such")),
        job(shipped, &user, &["PrismLauncher"], true, Some("")),
        job(&json!(odd), &user, &["bash"], true, None),
    ];
    let expected = ask_python(python(), &json!(jobs));
    for (n, (job, want)) in jobs.iter().zip(&expected).enumerate() {
        let path = |key: &str| Path::new(job[key].as_str().unwrap());
        let modules = if job["bundled"] == *shipped {
            games::discover(path("user"))
        } else {
            games::combine(
                games::load_dir(path("bundled")),
                games::load_dir(path("user")),
            )
        };
        let work = path("work");
        // Python wrote its files here; what is read back below must be ours.
        let _ = fs::remove_dir_all(work);
        let mut found = serde_json::Map::new();
        for (id, m) in &modules {
            let mcp_path = m.mcp_config_path(work).unwrap();
            // Python escapes non-ASCII in the file; the values are the same.
            let mcp_file = mcp_path
                .as_ref()
                .filter(|_| m.mcp_config.is_none())
                .map(|p| fs::read_to_string(p).unwrap().replace('ü', "\\u00fc"));
            // Python names the file a bundled module came from; here it is compiled in.
            let source = m
                .source
                .clone()
                .unwrap_or_else(|| path("bundled").join(format!("{id}.toml")));
            let entry = json!({
                "id": m.id, "name": m.name, "detect": m.detect,
                "system_prompt": m.system_prompt, "allowed_tools": m.allowed_tools,
                "vocabulary": m.vocabulary, "pronounce": m.pronounce, "mcp": m.mcp,
                "mcp_config": m.mcp_config, "mcp_fallback": m.mcp_fallback,
                "prewarm": m.prewarm, "names_tool": m.names_tool, "model": m.model, "effort": m.effort,
                "lab": m.lab, "source": source, "mcp_path": mcp_path, "mcp_file": mcp_file,
            });
            found.insert(id.clone(), entry);
        }
        let processes: Vec<String> = serde_json::from_value(job["processes"].clone()).unwrap();
        let resolved = games::resolve(
            &modules,
            &processes,
            "generic",
            job["auto"].as_bool().unwrap(),
            job["override"].as_str(),
        );
        let got = json!({"modules": found, "resolved": resolved.map(|m| &m.id)});
        assert_same(&format!("job {n}"), want, &got);
    }
    assert_eq!(expected[0]["resolved"], "star-citizen");
    assert_eq!(expected[3]["resolved"], "renamed");
}

const LINES: &[&str] = &[
    r#"{"cmd": "press", "action": "ask_voice"}"#,
    r#"{"cmd": "press"}"#,
    r#"{"cmd": "release", "action": "ask_screen"}"#,
    r#"{"cmd": "release", "action": "cancel"}"#,
    r#"{"cmd": "press", "action": "launch_missiles"}"#,
    r#"{"cmd": "press", "action": "it's"}"#,
    r#"{"cmd": "press", "action": "\"it's\"\\\n\u0001é"}"#,
    r#"{"cmd": "press", "action": null}"#,
    r#"{"cmd": "press", "action": ["ask_voice", 1, true, {"a": 1.5}]}"#,
    r#"{"cmd": "ask", "text": " eta? "}"#,
    r#"{"cmd": "ask", "text": "eta", "route": "ask_broadcast"}"#,
    r#"{"cmd": "ask", "text": "eta", "route": "nope"}"#,
    r#"{"cmd": "ask", "text": "eta", "route": null}"#,
    r#"{"cmd": "ask", "text": "eta", "route": "ask_broadcast", "channels": ["squad"]}"#,
    r#"{"cmd": "ask", "text": "eta", "route": "ask_broadcast", "channels": []}"#,
    r#"{"cmd": "ask", "text": "   "}"#,
    r#"{"cmd": "ask", "text": null}"#,
    r#"{"cmd": "ask"}"#,
    r#"{"cmd": "cancel"}"#,
    r#"{"cmd": "reset", "extra": 1}"#,
    r#"{"cmd": "mute"}"#,
    r#"{"cmd": "mute", "on": false}"#,
    r#"{"cmd": "mute", "on": 0}"#,
    r#"{"cmd": "mute", "on": 0.0}"#,
    r#"{"cmd": "mute", "on": ""}"#,
    r#"{"cmd": "mute", "on": null}"#,
    r#"{"cmd": "mute", "on": []}"#,
    r#"{"cmd": "mute", "on": "false"}"#,
    r#"{"cmd": "status"}"#,
    r#"{"cmd": "move-overlay"}"#,
    r#"{"cmd": "show-last"}"#,
    r#"{"cmd": "status"}"#,
    r#"{"cmd": "show-last"}"#,
    r#"{"cmd": "open-page"}"#,
    r#"{"cmd": "explode"}"#,
    r#"{"cmd": 5}"#,
    r#"{"cmd": null}"#,
    r#"{}"#,
    r#"not json"#,
];

#[test]
fn the_socket_gives_the_same_replies() {
    let dir = tempfile::tempdir().unwrap();
    let job = json!([{"kind": "protocol", "socket": dir.path().join("py.sock"), "lines": LINES}]);
    let expected = &ask_python(python(), &job)[0];
    let expected = expected.as_array().expect("replies");
    assert_eq!(expected.len(), LINES.len());

    let path = dir.path().join("rs.sock");
    let _server = ControlServer::start(&path, Stub::new(), EventBus::new()).unwrap();
    let mut stream = UnixStream::connect(&path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    for (line, want) in LINES.iter().zip(expected) {
        stream.write_all(format!("{line}\n").as_bytes()).unwrap();
        let mut reply = String::new();
        reader.read_line(&mut reply).unwrap();
        let reply: serde_json::Map<String, Value> = serde_json::from_str(&reply).unwrap();
        // What `status` gained in phase 2 comes after everything Python sends.
        let phase_2 = ["key_held", "engine", "protocol", "config", "warmup"];
        let known = reply
            .into_iter()
            .filter(|(key, _)| !phase_2.contains(&key.as_str()));
        let mut got = json!(known.collect::<Vec<_>>());
        let mut want = want.clone();
        // The rest of a "bad json" message is the parser's own.
        for pairs in [&mut got, &mut want] {
            if let Some(text) = pairs[1][1].as_str().filter(|t| t.starts_with("bad json: ")) {
                assert!(text.len() > 10);
                pairs[1][1] = json!("bad json: ");
            }
        }
        assert_same(line, &want, &got);
    }
}

/// A UI or a script that sends a phase 2 command to the Python daemon gets a refusal by
/// name and nothing happens; `cancel` with `speech_only` is an ordinary cancel there.
#[test]
fn the_python_daemon_shrugs_at_the_phase_2_commands() {
    const NEW: &[&str] = &[
        r#"{"cmd": "subscribe", "ui": "overlay", "events": ["key", "level", "changed"]}"#,
        r#"{"cmd": "unpin"}"#,
        r#"{"cmd": "reload"}"#,
        r#"{"cmd": "quit"}"#,
        r#"{"cmd": "devices"}"#,
        r#"{"cmd": "mic-test", "device": "", "seconds": 3.0}"#,
        r#"{"cmd": "say", "sentences": ["hi"]}"#,
        r#"{"cmd": "say", "stop": true}"#,
        r#"{"cmd": "prompt", "game": "star-citizen", "advanced": {"instructions": "x"}}"#,
        r#"{"cmd": "try", "question": "where", "advanced": {"mishears": {"a": "b"}}}"#,
        r#"{"cmd": "try", "stop": true}"#,
        r#"{"cmd": "cancel", "speech_only": true}"#,
        r#"{"cmd": "status"}"#,
    ];
    let dir = tempfile::tempdir().unwrap();
    let job = json!([{"kind": "protocol", "socket": dir.path().join("py.sock"), "lines": NEW}]);
    let replies = &ask_python(python(), &job)[0];
    let replies = replies.as_array().expect("replies");
    for (line, reply) in NEW.iter().zip(replies).take(11) {
        let name = line.split('"').nth(3).unwrap();
        let refusal = json!([["ok", false], ["error", format!("unknown cmd '{name}'")]]);
        assert_same(line, &refusal, reply);
    }
    assert_same(NEW[11], &json!([["ok", true]]), &replies[11]);
    // Still serving, and the stub was not muted, reset or asked anything on the way.
    assert_eq!(replies[12][0], json!(["ok", true]));

    // The same lines to an engine that knows the names and can do none of it yet.
    let path = dir.path().join("rs.sock");
    let _server = ControlServer::start(&path, Stub::new(), EventBus::new()).unwrap();
    for line in &NEW[1..12] {
        let mut stream = UnixStream::connect(&path).unwrap();
        stream.write_all(format!("{line}\n").as_bytes()).unwrap();
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).unwrap();
        assert_eq!(
            reply.trim(),
            r#"{"ok":false,"error":"not supported yet"}"#,
            "{line}"
        );
    }
}

#[test]
fn the_unmodified_deck_client_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gp.sock");
    let _server = ControlServer::start(&path, Stub::new(), EventBus::new()).unwrap();
    let mut process = python();
    process.env("GAMEHAIL_SOCKET", &path);
    let job = json!([{"kind": "deck", "plugin": repo().join("dev.gamehail.sdPlugin")}]);
    let replies = &ask_python(process, &job)[0];
    let field = |n: usize, key: &str| replies[n][key].clone();
    assert!(
        (0..11).all(|n| field(n, "ok") == true),
        "a command was refused: {replies}"
    );
    assert_eq!(field(0, "pressed"), true);
    assert_eq!(field(2, "channels"), json!(["me", "squad"]));
    assert_eq!(field(3, "channels"), json!(["squad"]));
    assert_eq!(field(5, "muted"), true);
    assert_eq!(field(5, "game_name"), "Star Citizen");
    assert_eq!(
        (field(7, "pinned"), field(8, "pinned")),
        (json!(true), json!(false))
    );
    assert_eq!(field(9, "url"), "https://lab.example/x.html");
}

/// `gamehail ctl`, the Python command line, against the Rust server.
#[test]
fn the_python_ctl_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gp.sock");
    let _server = ControlServer::start(&path, Stub::new(), EventBus::new()).unwrap();
    let ctl = |args: &[&str]| {
        let output = python()
            .args([
                "-c",
                "import sys; from gamehail.cli import main; sys.exit(main())",
            ])
            .args(["ctl", "--socket", path.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        (text.trim().to_owned(), output.status.code())
    };
    assert_eq!(ctl(&["show-last"]), ("pinned".to_owned(), Some(0)));
    assert_eq!(
        ctl(&["press", "nope"]),
        ("unknown action 'nope'".to_owned(), Some(1))
    );
}

//! The `gamehaild` program itself on a private socket, with an empty home of its own, a
//! fake `claude`, and fake `pw-play` / `pw-record` first on `PATH`. Nothing here can reach
//! the user's daemon, microphone or speakers: `XDG_RUNTIME_DIR` is private too, so even the
//! real PipeWire tools would find no server.

mod common;

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use common::{FakeClaude, answer, eventually, init, python, repo, script, text, wait};
use gamehail_control::{
    client::{self, EventStream},
    protocol::{
        Action, Command as Ask, Draft, EventKind, MicTest, Sample, SubscribeOptions, Surface,
    },
};
use serde_json::{Value, json};

struct Home {
    dir: tempfile::TempDir,
    claude: FakeClaude,
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir_all(dir.path().join("config/gamehail")).unwrap();
        fs::create_dir(&bin).unwrap();
        for tool in ["pw-play", "pw-record"] {
            script(&bin.join(tool), "#!/bin/sh\nexec cat > /dev/null\n");
        }
        let claude = FakeClaude::new(&bin);
        let home = Self { dir, claude };
        let config = format!(
            "work_dir = {:?}\n[games]\nauto_switch = false\ndefault = \"generic\"\n",
            home.path("work")
        );
        fs::write(home.path("config/gamehail/config.toml"), config).unwrap();
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_RUNTIME_DIR", self.dir.path())
            .env("GAMEHAIL_SOCKET", self.path("private.sock"))
            .env("GAMEHAIL_CLAUDE_BIN", self.claude.program())
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::null());
        command
    }

    fn gamehaild(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_gamehaild"))
            .args(args)
            .output()
            .unwrap()
    }

    fn start(&self, args: &[&str]) -> Daemon {
        let daemon = self
            .command(env!("CARGO_BIN_EXE_gamehaild"))
            .arg("run")
            .args(args)
            .stdout(File::create(self.path("out")).unwrap())
            .stderr(File::create(self.path("log")).unwrap())
            .spawn()
            .unwrap();
        let daemon = Daemon(daemon);
        eventually("the daemon to be up", || self.log().contains("gamehail up"));
        daemon
    }

    fn log(&self) -> String {
        fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    /// Attach as the UI does, and stay until dropped.
    fn attach(&self, ui: Surface) -> EventStream {
        let options = SubscribeOptions {
            ui,
            events: EventKind::EXTRA.to_vec(),
        };
        let socket = self.path("private.sock");
        client::subscribe_with(&options, &socket, Duration::from_secs(10)).unwrap()
    }

    fn send(&self, command: &Ask) -> Value {
        let socket = self.path("private.sock");
        client::send(command, &socket, Duration::from_secs(30)).unwrap()
    }

    /// Run `script` against the deck plugin's own client module.
    fn deck(&self, script: &str) -> Value {
        let out = self
            .command("/usr/bin/python3")
            .env("PYTHONPATH", repo().join("dev.gamehail.sdPlugin"))
            .args(["-c", script])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn terminate(daemon: &mut Daemon) -> Duration {
    let started = Instant::now();
    let pid = daemon.0.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let status = daemon.0.wait().unwrap();
    assert!(status.success(), "{status}");
    started.elapsed()
}

#[test]
fn the_deck_plugins_client_drives_it() {
    let home = Home::new();
    home.claude.plan(json!([[answer("Port Olisar.")]]));
    let mut daemon = home.start(&["--no-warmup"]);
    let _ui = home.attach(Surface::Overlay);
    let got = home.deck(
        r#"
import json, time
from ghdeck import client as c
out = {"before": c.status(), "none": c.show_last(), "ask": c.ask("where", route="ask_broadcast")}
for _ in range(500):
    s = c.status()
    if s["answer"] and s["state"] == "idle":
        break
    time.sleep(0.02)
out["after"] = s
out["shown"], out["pinned"], out["hidden"] = c.show_last(), c.status()["pinned"], c.show_last()
out["mute"], out["muted"], out["unmute"] = c.mute(True), c.status()["muted"], c.mute(False)
out["press"] = c.press("ask_voice")
out["listening"] = c.status()
out["cancel"] = c.cancel()
out["cancelled"] = c.status()["state"]
out["release"], out["bad"], out["page"] = c.release("ask_voice"), c.press("eject"), c.open_page()
print(json.dumps(out))
"#,
    );
    assert_eq!(got["before"]["state"], "idle");
    assert_eq!(got["before"]["game"], "generic");
    assert_eq!(got["before"]["warmup"], json!({"stt": "", "tts": ""}));
    assert_eq!(
        got["none"],
        json!({"ok": true, "pinned": false, "has_answer": false, "state": "no answer yet"})
    );
    assert_eq!(
        got["ask"],
        json!({"ok": true, "text": "where", "channels": ["me", "squad"]})
    );
    assert_eq!(got["after"]["answer"], "Port Olisar.");
    assert_eq!(got["shown"]["state"], "pinned");
    assert_eq!(got["pinned"], true);
    assert_eq!(got["hidden"]["state"], "hidden");
    assert_eq!(got["mute"], json!({"ok": true, "muted": true}));
    assert_eq!(got["muted"], true);
    assert_eq!(got["unmute"]["muted"], false);
    assert_eq!(got["press"]["ok"], true);
    assert_eq!(got["listening"]["recording"], true);
    assert_eq!(got["listening"]["state"], "listening");
    assert_eq!(got["cancel"], json!({"ok": true}));
    assert_eq!(got["cancelled"], "idle");
    assert_eq!(got["release"]["ok"], true);
    assert_eq!(
        got["bad"],
        json!({"ok": false, "error": "unknown action 'eject'"})
    );
    assert_eq!(got["page"]["error"], "no lab pages for No game detected");
    terminate(&mut daemon);
    let printed = fs::read_to_string(home.path("out")).unwrap();
    assert!(printed.lines().any(|l| l == "Port Olisar."), "{printed}");
}

#[test]
fn move_overlay_ends_the_pin_and_reaches_a_subscriber() {
    let home = Home::new();
    home.claude.plan(json!([[answer("Port Olisar.")]]));
    let _daemon = home.start(&["--no-warmup"]);
    let _ui = home.attach(Surface::Overlay);
    let got = home.deck(
        r#"
import json, socket, time
from ghdeck import client as c
c.ask("where")
for _ in range(500):
    s = c.status()
    if s["answer"] and s["state"] == "idle":
        break
    time.sleep(0.02)
sock = socket.socket(socket.AF_UNIX)
sock.settimeout(10)
sock.connect(c.socket_path())
sock.sendall(b'{"cmd": "subscribe"}\n')
stream = sock.makefile("rb")
stream.readline()
out = {"shown": c.show_last(), "move": c.send({"cmd": "move-overlay"})}
out["pinned"], out["again"] = c.status()["pinned"], c.show_last()
out["events"] = [json.loads(stream.readline()) for _ in range(3)]
print(json.dumps(out))
"#,
    );
    assert_eq!(got["shown"]["state"], "pinned");
    assert_eq!(got["move"], json!({"ok": true}));
    assert_eq!(got["pinned"], false);
    assert_eq!(got["again"]["state"], "pinned", "shown again, not hidden");
    let events = got["events"].as_array().unwrap();
    let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["show_last", "move_overlay", "show_last"]);
    assert_eq!(events[1]["payload"], "");
}

#[test]
fn sigterm_in_the_middle_of_an_answer_leaves_nothing_behind() {
    let home = Home::new();
    home.claude
        .plan(json!([[[init(), text("partial"), wait("never")]]]));
    let mut daemon = home.start(&["--no-warmup"]);
    let mut events = home
        .command(env!("CARGO_BIN_EXE_gamehaild"))
        .arg("events")
        .stdout(File::create(home.path("events")).unwrap())
        .spawn()
        .unwrap();
    let seen = || fs::read_to_string(home.path("events")).unwrap();
    eventually("the subscription", || seen().contains(r#""state":"idle""#));
    let asked = home.gamehaild(&["ctl", "ask", "where", "am", "I"]);
    assert_eq!(stdout(&asked), "ok\n");
    eventually("the first chunk", || {
        seen().contains(r#"{"kind":"append","payload":"partial"}"#)
    });
    assert_eq!(home.claude.asked(), [(0, "where am I".to_owned())]);

    let took = terminate(&mut daemon);
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert!(!home.path("private.sock").exists());
    let log = home.log();
    assert!(
        log.contains("shutting down") && log.trim_end().ends_with("stopped"),
        "{log}"
    );
    let fake = home.claude.program();
    let left = Command::new("pgrep").arg("-f").arg(&fake).output().unwrap();
    assert_eq!(stdout(&left), "", "claude outlived the daemon");
    events.wait().unwrap(); // the stream ends with the daemon
    // No "user" in it: the engine may come back, so a UI stays.
    assert!(
        seen().contains(r#"{"kind":"quit","payload":""}"#),
        "{}",
        seen()
    );
}

/// What the settings window and the tray do, over the socket, with the real recorder and
/// config code behind it. PipeWire is out of reach: its tools are fakes.
#[test]
fn an_attached_ui_can_do_what_it_did_in_process() {
    let home = Home::new();
    let bin = home.path("bin");
    // Half a second of sound, then quiet until it is stopped.
    script(
        &bin.join("pw-record"),
        &format!(
            "#!/bin/sh\necho \"$@\" >> {:?}\nhead -c 32000 /dev/zero | tr '\\0' '\\76'\nexec sleep 30\n",
            home.path("recorded")
        ),
    );
    script(
        &bin.join("pw-dump"),
        r#"#!/bin/sh
echo '[{"info": {"props": {"media.class": "Audio/Source", "node.name": "yeti",
       "node.description": "Blue Yeti"}}}]'
"#,
    );
    let mut daemon = home.start(&["--no-warmup", "--model", "haiku"]);
    let mut ui = home.attach(Surface::Overlay);
    assert_eq!(ui.events, EventKind::EXTRA);
    assert_eq!(
        (ui.status.engine.as_str(), ui.status.protocol),
        ("gamehaild", 2)
    );
    let config = home.path("config/gamehail/config.toml");
    assert_eq!(Path::new(&ui.status.config), config);
    let mut next = |kind: EventKind| loop {
        let event = ui.next_event().unwrap().expect("the stream to go on");
        if event.kind == kind {
            return event.payload;
        }
    };

    // The microphone on the overlay's meter while a key is held.
    home.send(&Ask::Press(Action::AskVoice));
    assert_eq!(next(EventKind::Key), "down");
    assert_eq!(next(EventKind::Status), "listening");
    while next(EventKind::Level).is_empty() {}
    home.send(&Ask::Release(Action::AskVoice));
    assert_eq!(next(EventKind::Key), "up");

    // Settings: the microphones, a test of one, Save.
    assert_eq!(
        home.send(&Ask::Devices),
        json!({"ok": true, "inputs": [{"id": "yeti", "name": "Blue Yeti"}]})
    );
    let test = |device: &str| {
        home.send(&Ask::MicTest(MicTest {
            device: device.to_owned(),
            seconds: 0.7,
        }))
    };
    let heard = test("yeti");
    assert_eq!(
        (&heard["ok"], &heard["seconds"]),
        (&json!(true), &json!(0.5))
    );
    assert!(heard["peak"].as_f64().unwrap() > 0.0);
    let why = heard["failed"].as_str().unwrap();
    assert!(why.contains("is not downloaded"), "{why}");
    let recorded = fs::read_to_string(home.path("recorded")).unwrap();
    assert!(
        recorded.trim_end().ends_with("--target yeti -"),
        "{recorded}"
    );
    assert_eq!(test("gone")["ok"], false);

    let local = home.path("config/gamehail/config.local.toml");
    let saved = "[backend]\nmode = 'oneshot'\nmodel = 'opus'\n[stt]\ninput_device = 'yeti'\n\
                 [games]\noverride = 'minecraft'\n[tts]\nenabled = false\n";
    fs::write(&local, saved).unwrap();
    assert_eq!(
        home.send(&Ask::Reload),
        json!({"ok": true, "restart": ["backend.mode"]})
    );
    assert_eq!(next(EventKind::Changed), "game");
    assert_eq!(next(EventKind::Changed), "config");
    let status = home.send(&Ask::Status);
    assert_eq!(status["game"], "minecraft");
    assert_eq!(status["muted"], true);
    assert_eq!(status["model"], "haiku", "the command line still wins");
    fs::write(&local, "[overlay]\ncolour = 'red'\n").unwrap();
    let refused = home.send(&Ask::Reload);
    let error = refused["error"].as_str().unwrap();
    assert!(error.starts_with("config: [overlay] "), "{error}");
    assert!(error.contains("colour") && !error.contains('\n'), "{error}");
    assert_eq!(home.send(&Ask::Status)["game"], "minecraft");

    let sample = home.send(&Ask::Say(Sample {
        sentences: vec!["Hello.".to_owned()],
        ..Sample::default()
    }));
    assert_eq!(
        sample,
        json!({"ok": false, "error": "no voice is installed"})
    );
    for command in [Ask::StopSample, Ask::StopSpeaking] {
        assert_eq!(home.send(&command), json!({"ok": true}));
    }

    // The tray's Quit takes everything along.
    assert_eq!(home.send(&Ask::Quit), json!({"ok": true}));
    assert_eq!(next(EventKind::Quit), "user");
    assert!(daemon.0.wait().unwrap().success());
    assert!(!home.path("private.sock").exists());
}

/// `try` and `prompt`: drafts, and nothing of them in the conversation, on the overlay or in
/// the status.
#[test]
fn unsaved_settings_can_be_seen_and_tried() {
    let home = Home::new();
    let tool = |id: &str, name: &str, input: Value| {
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": id, "name": name, "input": input}]}})
    };
    let found = |id: &str| {
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": "x"}]}})
    };
    let note = json!({"file": "routes.md"});
    let looked = json!([
        init(),
        tool("a", "mcp__gamehail-notes__read_note", note),
        found("a"),
        tool("b", "mcp__codex__item", json!({"name": "Hull C"})),
        found("b"),
        text("64 SCU."),
        common::result("64 SCU.")
    ]);
    let hangs = json!([[init(), text("wait"), wait("never")]]);
    home.claude.plan(json!([
        [answer("Port Olisar.")],
        [looked],
        hangs,
        hangs,
        [[json!({"type": "result", "is_error": true, "result": "over limit"})]]
    ]));
    fs::create_dir(home.path("notes")).unwrap();
    fs::write(home.path("notes/routes.md"), "x").unwrap();
    let _daemon = home.start(&["--no-warmup"]);
    let mut ui = home.attach(Surface::Overlay);
    home.send(&Ask::Ask {
        text: "where".to_owned(),
        route: None,
        channels: None,
    });
    eventually("the answer", || {
        home.send(&Ask::Status)["answer"] == "Port Olisar."
    });
    let before = home.send(&Ask::Status);
    let mut closed = || {
        let event = ui.next_event().unwrap().unwrap();
        event.kind == EventKind::Answer && !event.payload.is_empty()
    };
    while !closed() {}

    let table = json!({"instructions": "Be brief.", "mishears": {"halsey": "Hull C"},
                       "knowledge_dir": home.path("notes"), "nope": 1});
    let draft = Draft {
        game: String::new(),
        advanced: table.as_object().unwrap().clone(),
    };
    let seen = home.send(&Ask::Prompt(draft.clone()));
    assert_eq!(
        (&seen["game"], &seen["notes"]),
        (&json!("generic"), &json!(1))
    );
    assert_eq!(seen["heard_by_others"], json!(["squad"]));
    assert_eq!(seen["warnings"], json!(["unknown settings, ignored: nope"]));
    let parts = seen["parts"].as_array().unwrap();
    let from: Vec<&Value> = parts.iter().map(|p| &p["from"]).collect();
    assert_eq!(from, ["built-in", "player", "notes"]);
    let whole: String = parts.iter().map(|p| p["text"].as_str().unwrap()).collect();

    let ask = |question: &str| Ask::Try {
        question: question.to_owned(),
        draft: draft.clone(),
    };
    let mut tried = home.send(&ask("What does a Halsey carry?"));
    assert!(tried["seconds"].take().is_number());
    assert_eq!(
        tried,
        json!({"ok": true, "question": "What does a Hull C carry?", "answer": "64 SCU.",
               "lookups": [{"tool": "item", "args": {"name": "Hull C"}}],
               "files": ["routes.md"], "seconds": null,
               "warnings": ["unknown settings, ignored: nope"]})
    );
    let argv = home.claude.argv();
    assert!(
        argv[1].as_array().unwrap().contains(&json!(whole)),
        "as shown"
    );
    assert!(!argv[0].to_string().contains("Be brief."));

    // One at a time; stopped on request, or when whoever asked goes.
    let error = |why: &str| json!({"ok": false, "error": why});
    let asked = |n: usize| eventually("the question", || home.claude.asked().len() == n);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| home.send(&ask("slow")));
        asked(3);
        assert_eq!(
            home.send(&ask("second")),
            error("a question is already being tried")
        );
        assert_eq!(home.send(&Ask::StopTrying), json!({"ok": true}));
        assert_eq!(first.join().unwrap(), error("cancelled"));
    });
    let mut leaving = home
        .command(env!("CARGO_BIN_EXE_gamehaild"))
        .args(["ctl", "try", "slow"])
        .spawn()
        .unwrap();
    asked(4);
    leaving.kill().unwrap();
    leaving.wait().unwrap();
    let fake = home.claude.program();
    eventually("its child to be gone", || {
        let left = Command::new("pgrep").arg("-f").arg(&fake).output().unwrap();
        stdout(&left).lines().count() == 1 // the conversation's
    });
    eventually("the place to be free, and claude's own words", || {
        let failed = stdout(&home.gamehaild(&["ctl", "try", "dear"]));
        assert!(failed.starts_with("claude: over limit") || failed.contains("already"));
        failed.starts_with("claude")
    });

    let other = |game: &str| {
        home.send(&Ask::Prompt(Draft {
            game: game.to_owned(),
            ..Draft::default()
        }))
    };
    assert_eq!(other("minecraft")["name"], "Minecraft");
    assert_eq!(other("pong"), error("unknown game 'pong'"));
    // As if nothing had happened.
    assert_eq!(home.send(&Ask::Status), before);
    home.send(&Ask::MoveOverlay);
    let next = ui.next_event().unwrap().unwrap();
    assert_eq!(next.kind, EventKind::MoveOverlay, "no event in between");
}

#[test]
fn an_answer_is_only_pinned_while_an_overlay_is_there_to_hold_it() {
    let home = Home::new();
    home.claude.plan(json!([[answer("Port Olisar.")]]));
    let _daemon = home.start(&["--no-warmup"]);
    let show = || {
        home.send(&Ask::ShowLast)["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let mut ui = home.attach(Surface::Overlay);
    let ask = Ask::Ask {
        text: "where".to_owned(),
        route: None,
        channels: None,
    };
    home.send(&ask);
    let first = ui.next_event().unwrap().unwrap();
    assert_eq!(
        (first.kind, first.payload.as_str()),
        (EventKind::Status, "» where")
    );
    eventually("the answer", || home.send(&Ask::Status)["state"] == "idle");
    assert_eq!(show(), "pinned");
    drop(ui);
    eventually("the overlay to be missed", || {
        home.send(&Ask::Status)["pinned"] == false
    });
    assert_eq!(show(), "no overlay running");
    let _tray = home.attach(Surface::Tray);
    assert_eq!(show(), "shown in the tray");
}

/// Off by default; asked for, it says what is missing and the socket works on. Reads no
/// key here: no input device has this one.
#[test]
fn hotkeys_that_cannot_be_read_are_reported_and_cost_nothing_else() {
    let home = Home::new();
    let config = home.path("config/gamehail/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("[hotkeys]\ndevices = ['/no/such/event']\nask_voice = 'KEY_F24'\n");
    fs::write(&config, text).unwrap();
    let _daemon = home.start(&["--no-warmup", "--hotkeys"]);
    let log = home.log();
    assert!(log.contains("| keys KEY_F24/KEY_F14/KEY_F16"), "{log}");
    assert!(
        log.contains("hotkeys are off: cannot read the input devices"),
        "{log}"
    );
    assert_eq!(home.send(&Ask::Status)["ok"], true);
}

#[test]
fn a_second_daemon_is_turned_away_before_it_starts_claude() {
    let home = Home::new();
    let _daemon = home.start(&["--no-warmup"]);
    let second = home.gamehaild(&["run"]);
    assert_eq!(second.status.code(), Some(1));
    let said = stderr(&second);
    assert!(said.contains("another gamehail is listening on"), "{said}");
    assert!(home.claude.argv().is_empty());
    let status = home.gamehaild(&["ctl", "status"]);
    assert_eq!(stdout(&status), "idle\n", "the first one still answers");
}

#[test]
fn warming_up_asks_claude_and_shows_nothing() {
    let home = Home::new();
    home.claude.plan(json!([[answer("7029")]]));
    let _daemon = home.start(&[]);
    eventually("the warm-up", || home.claude.asked().len() == 1);
    eventually("the missing model", || {
        home.log().contains("STT warmup failed")
    });
    let status = home.gamehaild(&["ctl", "status", "--json"]);
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        (&status["state"], &status["answer"]),
        (&json!("idle"), &json!(""))
    );
    // It answers, but it cannot hear: that is not to pass for a working engine.
    let failed = status["warmup"]["stt"].as_str().unwrap();
    assert!(
        failed.starts_with("failed: ") && failed.contains("is not downloaded"),
        "{failed}"
    );
    assert_eq!(
        status["warmup"]["tts"], "ready",
        "no voice, so nothing to load"
    );
}

#[test]
fn ask_prints_the_answer_and_uses_the_exit_code() {
    let home = Home::new();
    home.claude
        .plan(json!([[answer("Lorville.")], [answer("")]]));
    let out = home.gamehaild(&["ask", "--no-tts", "where", "to"]);
    assert_eq!(
        (stdout(&out).as_str(), out.status.code()),
        ("Lorville.\n", Some(0))
    );
    assert_eq!(home.claude.asked(), [(0, "where to".to_owned())]);
    // A picture from anywhere is copied to where the child may read it.
    let picture = home.path("map.png");
    fs::write(&picture, "png").unwrap();
    let picture = picture.to_str().unwrap();
    let out = home.gamehaild(&["ask", "--no-tts", "--image", picture, "and", "now"]);
    assert_eq!(out.status.code(), Some(1));
    let question = home.claude.asked().pop().unwrap().1;
    let copy = question.rsplit("- ").next().unwrap();
    assert!(Path::new(copy).starts_with(home.path("work")), "{question}");
    assert_eq!(fs::read_to_string(copy).unwrap(), "png");
}

#[test]
fn ctl_and_say_fail_in_words() {
    let home = Home::new();
    let out = home.gamehaild(&["ctl", "status"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("no running gamehail"),
        "{}",
        stderr(&out)
    );
    let out = home.gamehaild(&["ctl", "press", "eject"]);
    assert_eq!(
        (stdout(&out).as_str(), out.status.code()),
        ("unknown action 'eject'\n", Some(1))
    );
    let out = home.gamehaild(&["say", "hello"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("tts unavailable"), "{}", stderr(&out));
}

#[test]
fn games_and_channels_print_what_python_prints() {
    let home = Home::new();
    for args in [["games"], ["channels"]] {
        let ours = home.gamehaild(&args);
        let theirs = home
            .command(python())
            .env("PYTHONPATH", repo().join("src"))
            .args(["-m", "gamehail"])
            .args(args)
            .output()
            .unwrap();
        assert!(theirs.status.success(), "{}", stderr(&theirs));
        // Python lists modules and routes in no fixed order.
        let lines = |out: &Output| {
            let mut lines: Vec<String> = stdout(out).lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        assert_eq!(lines(&ours), lines(&theirs), "{args:?}");
    }
}

#[test]
fn the_card_reaches_a_late_subscriber_and_the_page() {
    use std::io::{Read, Write};
    let home = Home::new();
    let config = home.path("config/gamehail/config.toml");
    let written = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!("{written}\n[obs]\nenabled = true\nport = 0\n"),
    )
    .unwrap();
    let rock = json!({"rocks": 1, "signature": 3170, "names": ["Quantainium (Raw)"]});
    let found = json!({"build": "5.0.205.1", "signature": 3170, "matches": [rock]}).to_string();
    let lookup = json!({"type": "assistant", "message": {"content": [{"type": "tool_use",
        "id": "t0", "name": "mcp__codex__scan_signature", "input": {"signature": 3170}}]}});
    let result = json!({"type": "user", "message": {"content": [{"type": "tool_result",
        "tool_use_id": "t0", "content": found}]}});
    let done = common::result("");
    let turn = json!([init(), lookup, result, text("Quantainium."), done]);
    home.claude.plan(json!([[turn]]));
    let _daemon = home.start(&["--no-warmup"]);
    let url = home.send(&Ask::Status)["obs"].as_str().unwrap().to_owned();
    home.send(&Ask::Ask {
        text: "what is 3170".to_owned(),
        route: None,
        channels: None,
    });
    eventually("the answer", || {
        let status = home.send(&Ask::Status);
        status["state"] == "idle" && status["answer"] == "Quantainium."
    });
    // As `gamehaild events --events card` sees it.
    let first = home.attach(Surface::None).next_event().unwrap().unwrap();
    assert_eq!(first.kind, EventKind::Card);
    let card: Value = serde_json::from_str(&first.payload).unwrap();
    assert_eq!(card["name"], "Quantainium (Raw)");

    let host = url.strip_prefix("http://").unwrap();
    let mut page = std::net::TcpStream::connect(host).unwrap();
    page.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(page, "GET /events HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut told = String::new();
    while !told.contains("Quantainium.") {
        let mut some = [0; 4096];
        let read = page.read(&mut some).unwrap();
        assert!(read > 0, "{told}");
        told.push_str(&String::from_utf8_lossy(&some[..read]));
    }
    assert!(told.contains("what is 3170") && told.contains("Quantainium (Raw)"));
}

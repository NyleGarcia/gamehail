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
    assert_eq!(got["page"]["ok"], false);
    terminate(&mut daemon);
    let printed = fs::read_to_string(home.path("out")).unwrap();
    assert!(printed.lines().any(|l| l == "Port Olisar."), "{printed}");
}

#[test]
fn move_overlay_ends_the_pin_and_reaches_a_subscriber() {
    let home = Home::new();
    home.claude.plan(json!([[answer("Port Olisar.")]]));
    let _daemon = home.start(&["--no-warmup"]);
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
    let out = home.gamehaild(&["ask", "--no-tts", "and", "now"]);
    assert_eq!(out.status.code(), Some(1));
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

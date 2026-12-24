//! Shared by the daemon's tests: a fake `claude` that replays event lines, so that the real
//! process, pipe and reader-thread handling runs (`FAKE_CLAUDE` in
//! `tests/test_backend_recovery.py`).
#![allow(dead_code)] // each test binary uses a part of this

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// Its directory holds `plan.json`: per child, per question, the events to emit.
/// `{"wait": name}` blocks until that file exists; `{"exit": true}` ends the child. Writes
/// `spawns` (one byte per child), `argv` and `asked` (`[child, question]` lines). With
/// `-p` and no stream-json input the question is the last argument, as in oneshot mode.
const FAKE_CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
with open(here + "/spawns", "a") as f:
    f.write("x")
child = os.path.getsize(here + "/spawns") - 1
with open(here + "/argv", "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
turns = json.load(open(here + "/plan.json"))[child]
if "--input-format" in sys.argv:
    questions = (json.loads(l)["message"]["content"][0]["text"] for l in sys.stdin)
else:
    questions = iter([sys.argv[-1]])
for events in turns:
    q = next(questions, None)
    if q is None:
        break
    with open(here + "/asked", "a") as f:
        f.write(json.dumps([child, q]) + "\n")
    for ev in events:
        if "wait" in ev:
            while not os.path.exists(here + "/" + ev["wait"]):
                time.sleep(0.01)
        elif "exit" in ev:
            sys.exit(0)
        else:
            print(json.dumps(ev), flush=True)
sys.stdin.read()
"#;

pub struct FakeClaude {
    dir: PathBuf,
}

impl FakeClaude {
    pub fn new(dir: &Path) -> Self {
        script(&dir.join("claude"), FAKE_CLAUDE);
        let fake = Self {
            dir: dir.to_owned(),
        };
        fake.plan(json!([]));
        fake
    }

    pub fn program(&self) -> PathBuf {
        self.dir.join("claude")
    }

    pub fn plan(&self, children: Value) {
        fs::write(self.dir.join("plan.json"), children.to_string()).unwrap();
    }

    /// Let a child go on past `{"wait": name}`.
    pub fn release(&self, name: &str) {
        fs::write(self.dir.join(name), "").unwrap();
    }

    /// `(child, question)` for every question that reached a child.
    pub fn asked(&self) -> Vec<(u64, String)> {
        self.lines("asked")
            .iter()
            .map(|l| (l[0].as_u64().unwrap(), l[1].as_str().unwrap().to_owned()))
            .collect()
    }

    /// The arguments each child was started with.
    pub fn argv(&self) -> Vec<Value> {
        self.lines("argv")
    }

    fn lines(&self, name: &str) -> Vec<Value> {
        let text = fs::read_to_string(self.dir.join(name)).unwrap_or_default();
        // The last line may still be being written.
        text.split_inclusive('\n')
            .filter(|l| l.ends_with('\n'))
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

/// Write an executable. A child does the writing: a file this process had open for writing
/// can leak into what other tests fork meanwhile, and then it cannot be run ("text file
/// busy").
pub fn script(path: &Path, body: &str) {
    let written = std::process::Command::new("sh")
        .args(["-c", r#"printf %s "$2" > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .arg(body)
        .status();
    assert!(written.unwrap().success());
}

pub fn init() -> Value {
    server("connected", "dynamic")
}

/// An init event with one MCP server in this state.
pub fn server(status: &str, source: &str) -> Value {
    json!({"type": "system", "subtype": "init",
           "mcp_servers": [{"name": "codex", "status": status, "source": source}]})
}

pub fn text(t: &str) -> Value {
    json!({"type": "stream_event", "event": {
        "type": "content_block_delta", "delta": {"type": "text_delta", "text": t}}})
}

pub fn result(t: &str) -> Value {
    json!({"type": "result", "is_error": false, "result": t})
}

pub fn wait(name: &str) -> Value {
    json!({"wait": name})
}

pub fn answer(t: &str) -> Value {
    json!([init(), text(t), result(t)])
}

/// Wait for something another thread or process does.
pub fn eventually(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

/// The repo's Python, which has the package's dependencies.
pub fn python() -> PathBuf {
    std::env::var_os("GAMEHAIL_PYTHON").map_or(repo().join(".venv/bin/python"), PathBuf::from)
}

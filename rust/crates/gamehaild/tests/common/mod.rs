//! Shared by the daemon's tests: a fake `claude` that replays event lines, so that the real
//! process, pipe and reader-thread handling runs (`FAKE_CLAUDE` in
//! `tests/test_backend_recovery.py`).
#![allow(dead_code)] // each test binary uses a part of this

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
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

/// A streamable-HTTP MCP server that writes down what it is sent. The path says how it
/// behaves.
pub struct Gateway {
    pub url: String,
    seen: Arc<Mutex<Vec<Value>>>,
    /// The number in the only session id it knows.
    session: Arc<AtomicUsize>,
}

fn guide(ore: &str) -> Value {
    let text = json!({"build": "9.9", "names": {"ores": [ore], "harvestables": []}});
    json!({"content": [{"type": "text", "text": text.to_string()}]})
}

impl Gateway {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let session = Arc::new(AtomicUsize::new(1));
        let known = Arc::clone(&session);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                serve(stream.unwrap(), &log, known.load(Ordering::SeqCst));
            }
        });
        Self { url, seen, session }
    }

    /// Forget the open session, as an idle one is or after a restart.
    #[allow(dead_code)]
    pub fn expire(&self) {
        self.session.fetch_add(1, Ordering::SeqCst);
    }

    pub fn server(&self, path: &str) -> Value {
        let url = format!("{}/{path}/", self.url);
        json!({"type": "http", "url": url, "headers": {"Authorization": "Bearer t"}})
    }

    pub fn take(&self) -> Vec<Value> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }
}

fn serve(mut stream: TcpStream, seen: &Mutex<Vec<Value>>, session: usize) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = || {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line.trim().to_owned()
    };
    let request = line();
    let mut headers = serde_json::Map::new();
    loop {
        let header = line();
        let Some((name, value)) = header.split_once(':') else {
            break;
        };
        headers.insert(name.to_lowercase(), json!(value.trim()));
    }
    let length = headers.get("content-length").and_then(Value::as_str);
    let mut body = vec![0; length.map_or(0, |l| l.parse().unwrap())];
    reader.read_exact(&mut body).unwrap();
    let message: Value = serde_json::from_slice(&body).unwrap_or_default();
    let mut words = request.split(' ');
    let (method, path) = (words.next().unwrap(), words.next().unwrap().to_owned());
    let kept = ["authorization", "accept", "content-type", "mcp-session-id"];
    let kept: Vec<_> = kept
        .iter()
        .map(|name| headers.get(*name).cloned())
        .collect();
    seen.lock()
        .unwrap()
        .push(json!({"method": method, "path": path, "headers": kept, "body": message}));

    let result = match message["method"].as_str() {
        Some("initialize") => json!({"capabilities": {}, "protocolVersion": "2025-06-18"}),
        Some("tools/call") if path == "/toolless/" => {
            json!({"isError": true, "content": [{"type": "text", "text": "unknown tool"}]})
        }
        Some("tools/call") => guide("Farium"),
        _ => Value::Null,
    };
    let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
    let known = format!("s{session}");
    let lost = headers
        .get("mcp-session-id")
        .is_some_and(|id| *id != json!(known));
    let status = match path.as_str() {
        _ if lost => "404 Not Found",
        "/locked/" => "401 Unauthorized",
        "/moved/" => "307 Temporary Redirect\r\nLocation: /names/",
        _ if message.get("id").is_none() => "202 Accepted",
        _ => "200 OK",
    };
    let body = match path.as_str() {
        _ if message.get("id").is_none() => String::new(),
        "/refusing/" => json!({"id": message["id"], "error": {"code": 1}}).to_string(),
        "/web/" => "<html>".to_owned(),
        "/plain/" => reply.to_string(),
        _ => format!("event: message\ndata: {{\"method\": \"note\"}}\n\ndata: {reply}\n\n"),
    };
    let session = match path.as_str() {
        "/web/" => String::new(),
        _ => format!("Mcp-Session-Id: {known}\r\n"),
    };
    let length = body.len();
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\n{session}Content-Length: {length}\r\n\
         Connection: close\r\n\r\n{body}"
    );
}

/// A URL nothing listens on.
pub fn dead() -> Value {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    json!({"url": format!("http://{}/mcp/", port.unwrap())})
}

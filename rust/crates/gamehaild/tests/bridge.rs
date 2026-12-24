//! `gamehaild mcp-bridge`, the program between a `claude` child and a hosted MCP server: the
//! real binary, against the test's own HTTP server.

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use common::{Gateway, dead, eventually, script};
use gamehail_control::config::BackendConfig;
use gamehaild::{
    backend::{Backend, Persistent, mcp_dead},
    bridge,
};
use serde_json::{Value, json};

const GAMEHAILD: &str = env!("CARGO_BIN_EXE_gamehaild");

fn write(dir: &Path, servers: &Value) -> PathBuf {
    let config = dir.join("mcp.json");
    fs::write(&config, json!({"mcpServers": servers}).to_string()).unwrap();
    config
}

/// `<method> <path> <session>` of each request, and the MCP method.
fn requests(gateway: &Gateway) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap_or("-").to_owned();
    let line = |r: Value| {
        let session = text(&r["headers"][3]);
        (
            format!("{} {session}", text(&r["method"])),
            text(&r["body"]["method"]),
        )
    };
    gateway.take().into_iter().map(line).collect()
}

fn pair(request: &str, method: &str) -> (String, String) {
    (request.to_owned(), method.to_owned())
}

struct Bridge {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    _dir: tempfile::TempDir,
}

impl Bridge {
    fn to(server: &Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = write(dir.path(), &json!({"codex": server}));
        let mut child = Command::new(GAMEHAILD)
            .args([bridge::COMMAND, "--"])
            .arg(config)
            .arg("codex")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            stdin: child.stdin.take(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            _dir: dir,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin.as_ref().unwrap(), "{message}").unwrap();
    }

    /// The answer to a request, past anything else the server says.
    fn ask(&mut self, id: u32, method: &str) -> Value {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {}}));
        loop {
            let mut line = String::new();
            assert!(self.stdout.read_line(&mut line).unwrap() > 0, "it ended");
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == id {
                return reply;
            }
            assert_eq!(reply, json!({"method": "note"}), "the server's own message");
        }
    }

    fn open(&mut self) {
        let hello = self.ask(1, "initialize");
        assert_eq!(hello["result"]["protocolVersion"], "2025-06-18");
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn ended(&mut self) {
        assert!(self.child.wait().unwrap().success());
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn it_passes_messages_on_and_ends_the_session_with_its_input() {
    let gateway = Gateway::start();
    let mut bridge = Bridge::to(&gateway.server("names"));
    // What `claude` tries first; it must not reach a server that would open a session for it.
    assert_eq!(bridge.ask(9, "server/discover")["error"]["code"], -32601);
    bridge.open();
    let answer = bridge.ask(2, "tools/call");
    let answer = answer["result"]["content"][0]["text"].as_str().unwrap();
    assert!(answer.contains("Farium"), "{answer}");
    drop(bridge.stdin.take());
    bridge.ended();
    assert_eq!(
        requests(&gateway),
        [
            pair("POST -", "initialize"),
            pair("POST s1", "notifications/initialized"),
            pair("POST s1", "tools/call"),
            pair("DELETE s1", "-"),
        ]
    );
}

#[test]
fn told_to_stop_it_ends_the_session_too() {
    let gateway = Gateway::start();
    // `claude` sends SIGINT first, systemd SIGTERM to everything at once.
    for signal in ["-INT", "-TERM"] {
        let mut bridge = Bridge::to(&gateway.server("names"));
        bridge.open();
        bridge.ask(2, "tools/list");
        let pid = bridge.child.id().to_string();
        let kill = Command::new("kill").args([signal, &pid]).status();
        assert!(kill.unwrap().success());
        bridge.ended();
        let last = requests(&gateway).pop().unwrap();
        assert_eq!(last, pair("DELETE s1", "-"), "{signal}");
    }
}

#[test]
fn a_session_the_server_dropped_is_replaced_unseen() {
    let gateway = Gateway::start();
    let mut bridge = Bridge::to(&gateway.server("names"));
    bridge.open();
    bridge.ask(2, "tools/call");
    gateway.take();
    gateway.expire();
    let answer = bridge.ask(3, "tools/call");
    let answer = answer["result"]["content"][0]["text"].as_str().unwrap();
    assert!(answer.contains("Farium"), "{answer}");
    drop(bridge.stdin.take());
    bridge.ended();
    assert_eq!(
        requests(&gateway),
        [
            pair("POST s1", "tools/call"),
            pair("POST -", "initialize"),
            pair("POST s2", "notifications/initialized"),
            pair("POST s2", "tools/call"),
            pair("DELETE s2", "-"),
        ]
    );
}

/// Two lookups at once must not open a session each.
#[test]
fn lookups_that_lose_the_session_together_share_the_new_one() {
    let gateway = Gateway::start();
    let mut bridge = Bridge::to(&gateway.server("names"));
    bridge.open();
    bridge.ask(2, "tools/list");
    gateway.take();
    gateway.expire();
    let call = |id| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call"});
    bridge.send(&call(3));
    bridge.send(&call(4));
    let mut left = vec![3, 4];
    while !left.is_empty() {
        let mut line = String::new();
        assert!(bridge.stdout.read_line(&mut line).unwrap() > 0, "it ended");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert!(reply.get("error").is_none(), "{reply}");
        left.retain(|id| reply["id"] != *id);
    }
    let opened = requests(&gateway);
    let opened = opened.iter().filter(|(_, m)| m == "initialize");
    assert_eq!(opened.count(), 1);
}

/// The recovery rules go by these words.
#[test]
fn a_lost_server_is_reported_as_one() {
    let gateway = Gateway::start();
    for server in [dead(), gateway.server("locked"), gateway.server("web")] {
        let reply = Bridge::to(&server).ask(1, "initialize");
        let why = reply["error"]["message"].as_str().unwrap();
        assert!(mcp_dead(why), "{why}");
        assert!(!why.contains("127.0.0.1"), "{why}");
    }
}

#[test]
fn only_plain_hosted_servers_are_bridged_and_no_token_is_copied() {
    let dir = tempfile::tempdir().unwrap();
    let hosted =
        json!({"type": "http", "url": "http://x/", "headers": {"Authorization": "s3cret"}});
    let left = json!({
        "local": {"command": "codex", "env": {"A": "b"}},
        "variable": {"type": "http", "url": "http://x/", "headers": {"Authorization": "${TOKEN}"}},
        "login": {"type": "http", "url": "http://x/", "oauth": {}},
        "events": {"type": "sse", "url": "http://x/"},
    });
    let gamehaild = Path::new("/lib/gamehaild");
    let config = write(dir.path(), &left);
    assert!(bridge::bridged(&config, gamehaild).is_none());
    assert!(bridge::bridged(Path::new("/no/such.json"), gamehaild).is_none());

    let mut servers = left.clone();
    servers["codex"] = hosted;
    let config = write(dir.path(), &servers);
    let file = bridge::bridged(&config, gamehaild).unwrap();
    let written = fs::read_to_string(file.path()).unwrap();
    assert!(!written.contains("s3cret"));
    let mut want = left;
    want["codex"] = json!({"type": "stdio", "command": gamehaild,
                           "args": ["mcp-bridge", "--", config, "codex"]});
    let written: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(written, json!({"mcpServers": want}));
}

/// Connects to its MCP servers as `claude` does, answers every question with one lookup, and
/// goes at SIGTERM without a word to them.
const CLAUDE: &str = r#"#!/usr/bin/env python3
import json, os, subprocess, sys
config = json.load(open(sys.argv[sys.argv.index("--mcp-config") + 1]))
server = config["mcpServers"]["codex"]
mcp = subprocess.Popen([server["command"], *server["args"]], stdin=subprocess.PIPE,
                       stdout=subprocess.PIPE, text=True)
def ask(n, method):
    print(json.dumps({"jsonrpc": "2.0", "id": n, "method": method}), file=mcp.stdin, flush=True)
    while (reply := json.loads(mcp.stdout.readline())).get("id") != n:
        pass
    return reply["result"]
ask(0, "initialize")
for n, _ in enumerate(sys.stdin, 1):
    text = ask(n, "tools/call")["content"][0]["text"]
    print(json.dumps({"type": "result", "is_error": False, "result": text}), flush=True)
"#;

#[test]
fn every_child_that_is_replaced_or_stopped_ends_its_session() {
    let gateway = Gateway::start();
    let dir = tempfile::tempdir().unwrap();
    let claude = dir.path().join("claude");
    script(&claude, CLAUDE);
    let cfg = BackendConfig {
        mcp_config: Some(write(
            dir.path(),
            &json!({"codex": gateway.server("names")}),
        )),
        max_turns: 1,
        ..BackendConfig::default()
    };
    let backend = Persistent::with_claude(cfg, claude).bridging(GAMEHAILD.into());
    let ask = || {
        let mut said = String::new();
        let question = backend.ask("q", &[], &mut |chunk| said += &chunk.text);
        question.unwrap();
        assert!(said.contains("Farium"), "{said}");
    };
    let mut seen = Vec::new();
    let mut ended = |count: usize| {
        let seen = std::cell::RefCell::new(&mut seen);
        eventually("the session to be ended", || {
            let mut seen = seen.borrow_mut();
            seen.extend(requests(&gateway));
            let ends = seen.iter().filter(|(r, _)| r == "DELETE s1").count();
            let opened = seen.iter().filter(|(_, m)| m == "initialize").count();
            assert!(ends <= opened);
            ends == count
        });
    };
    ask();
    ask(); // past max_turns: a new child
    ended(1);
    backend.reset();
    ended(2);
    ask();
    backend.close();
    ended(3);
}

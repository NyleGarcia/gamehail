//! Between a `claude` child and a hosted MCP server, so that the session it opens there is
//! ended with it.
//!
//! `claude` opens a session on every hosted server and never sends the `DELETE` that ends
//! it, however it is stopped (end of input, SIGINT, SIGTERM; seen with 2.1.346). A gateway
//! that keeps a process per session then keeps one for every child there ever was. So the
//! child gets `gamehaild mcp-bridge` as a local server in place of the hosted one. That is a
//! program of its own, started by `claude`: it passes messages on, and ends the session when
//! its input ends or it is told to stop, also when `claude` or the daemon was killed.

use std::{
    io::{self, BufRead, Write},
    path::Path,
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};

use log::{debug, warn};
use serde_json::{Value, json};
use signal_hook::{consts::TERM_SIGNALS, iterator::Signals};
use tempfile::NamedTempFile;

use crate::{
    lock,
    mcp::{self, Hosted, HostedError, field},
};

/// The subcommand, as [`bridged`] writes it and `main.rs` reads it.
pub const COMMAND: &str = "mcp-bridge";

/// How long the server may stay silent, but for the answer to a request. Shorter than the
/// 25 s systemd gives the daemon's processes to end.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Whether the bridge can stand in for this server. Not when `claude` works out the
/// address or the credentials itself.
fn can_carry(server: &Value) -> bool {
    matches!(server["type"].as_str(), Some("http" | "streamable-http"))
        && field(server, "url").is_some()
        && ["headersHelper", "oauth"]
            .iter()
            .all(|key| server.get(key).is_none())
        && !server.to_string().contains("${")
}

/// The `mcp.json` for a child: `config` with `program` (gamehaild) in front of each hosted
/// server. `None` when there is none, or the file does not read, which is `claude`'s to say.
/// Only this user can read the file, as other entries may hold secrets; it is gone when
/// dropped.
pub fn bridged(config: &Path, program: &Path) -> Option<NamedTempFile> {
    let mut servers = mcp::servers(Some(config)).ok()?;
    let config = std::path::absolute(config).ok()?;
    let mut any = false;
    for (name, server) in &mut servers {
        if can_carry(server) {
            any = true;
            *server = json!({"type": "stdio", "command": program,
                             "args": [COMMAND, "--", config, name]});
        }
    }
    if !any {
        return None;
    }
    let servers: serde_json::Map<String, Value> = servers.into_iter().collect();
    let written = NamedTempFile::with_prefix("gamehail-mcp-").and_then(|mut file| {
        file.write_all(json!({"mcpServers": servers}).to_string().as_bytes())?;
        Ok(file)
    });
    written
        .inspect_err(|e| warn!("claude's sessions on the hosted server will not be ended: {e}"))
        .ok()
}

struct Bridge<'a> {
    hosted: Hosted<'a>,
    /// Held while the handshake is under way: a session must not open after the end.
    opening: Mutex<()>,
    /// The protocol version the handshake settled on.
    version: OnceLock<String>,
}

/// Serve the entry `name` of the `mcp.json` at `config` on stdin and stdout, until stdin ends
/// or a signal comes. Returns only if it cannot start.
pub fn run(config: &Path, name: &str) -> Result<(), String> {
    let servers = mcp::servers(Some(config))?;
    let server = servers.iter().find(|(known, _)| known == name);
    let (_, server) = server.ok_or_else(|| format!("no MCP server {name:?}"))?;
    let mut signals = Signals::new(TERM_SIGNALS).map_err(|e| e.to_string())?;
    let bridge = Bridge {
        hosted: Hosted::unopened(server, TIMEOUT).map_err(|e| e.to_string())?,
        opening: Mutex::default(),
        version: OnceLock::new(),
    };
    let bridge = &bridge;
    thread::scope(|scope| {
        scope.spawn(move || {
            signals.forever().next();
            bridge.finish()
        });
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let request = message.get("id").is_some() && message.get("method").is_some();
            if message["method"] == "initialize" {
                let _opening = lock(&bridge.opening);
                bridge.pass_on(&message, false);
            } else if bridge.version.get().is_none() {
                // `claude` first asks for a newer protocol, without sessions. The server may
                // open one to refuse it.
                if request {
                    say(&error(&message, -32601, "Method not found"));
                }
            } else if request {
                scope.spawn(move || bridge.pass_on(&message, true));
            } else {
                bridge.pass_on(&message, false); // in order: "initialized" comes first
            }
        }
        bridge.finish()
    })
}

impl Bridge<'_> {
    fn pass_on(&self, message: &Value, patient: bool) {
        let id = message
            .get("id")
            .filter(|_| message.get("method").is_some());
        let mut answered = false;
        let version = self.version.get().map(String::as_str);
        let sent = self
            .hosted
            .pass_on(message, version, patient, &mut |reply| {
                if id.is_some() && reply.get("id") == id && reply.get("method").is_none() {
                    answered = true;
                    if message["method"] == "initialize"
                        && let Some(version) = reply["result"]["protocolVersion"].as_str()
                    {
                        let _ = self.version.set(version.to_owned());
                    }
                }
                say(&reply);
            });
        if id.is_none() || answered {
            if let Err(e) = sent {
                debug!("not passed on: {e}");
            }
            return;
        }
        let why = sent.err().unwrap_or(HostedError::Garbled);
        // `claude`'s own words for it, by which `mcp_dead` knows a lost connection.
        let why = format!("Error POSTing to endpoint: {why}");
        say(&error(message, -32000, &why));
    }

    /// End the session, and with it this process.
    fn finish(&self) -> ! {
        let _opening = lock(&self.opening);
        self.hosted.end();
        std::process::exit(0)
    }
}

fn error(request: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": request["id"], "error": {"code": code, "message": message}})
}

/// One message to `claude`. If it is gone, stdin ends as well.
fn say(message: &Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{message}").and_then(|()| out.flush());
}

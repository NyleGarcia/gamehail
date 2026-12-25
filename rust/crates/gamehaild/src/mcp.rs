//! Talking to a game's MCP servers without `claude` in between: the servers an `mcp.json`
//! names, and a session on a hosted one over streamable HTTP (`session`, `call_hosted` in
//! `src/gamehail/prewarm.py`, `reachable` in `src/gamehail/backends/claude_cli.py`).

use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    sync::Mutex,
    time::Duration,
};

use log::debug;
use serde_json::{Value, json};
use ureq::{
    Agent, RequestBuilder,
    tls::{RootCerts, TlsConfig, TlsProvider},
};

use crate::lock;

/// The most an answer may weigh; a gateway's list of names is about 30 kB.
const ANSWER_BYTES: u64 = 10 << 20;

/// Certificates are checked against the system's.
pub(crate) fn system_tls() -> TlsConfig {
    TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build()
}

/// The `mcpServers` of an `mcp.json`, in the file's order. No file is no servers; the error
/// is one that does not read.
pub fn servers(config: Option<&Path>) -> Result<Vec<(String, Value)>, String> {
    let Some(config) = config else {
        return Ok(Vec::new());
    };
    let raw = fs::read(config).map_err(|e| e.to_string())?;
    // Not the parser's own message with a value in it: the file can hold a token.
    let document: Value = serde_json::from_slice(&raw)
        .map_err(|e| format!("not JSON at line {} column {}", e.line(), e.column()))?;
    match document.get("mcpServers") {
        Some(Value::Object(servers)) => Ok(servers.clone().into_iter().collect()),
        _ => Err("no mcpServers".to_owned()),
    }
}

/// A non-empty string field.
pub(crate) fn field<'a>(server: &'a Value, name: &str) -> Option<&'a str> {
    server[name].as_str().filter(|text| !text.is_empty())
}

/// `str(value)`, for the settings that should be text and may be a number.
pub(crate) fn plain(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// Why a hosted server gave no answer. Never says where it is: a URL can carry a key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostedError {
    #[error("HTTP status {0}")]
    Status(u16),
    #[error("no connection")]
    Unreachable,
    #[error("no answer in time")]
    Timeout,
    #[error("an answer that is not MCP")]
    Garbled,
    #[error("the server refused the handshake")]
    Refused,
}

impl From<ureq::Error> for HostedError {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::StatusCode(code) => Self::Status(code),
            ureq::Error::Timeout(_) => Self::Timeout,
            ureq::Error::BodyExceedsLimit(_) => Self::Garbled,
            _ => Self::Unreachable,
        }
    }
}

/// An open session. Dropping it ends it on the server too: a gateway may hold a whole
/// process per open session.
pub struct Hosted<'a> {
    agent: Agent,
    url: &'a str,
    headers: Vec<(&'a str, String)>,
    session: Mutex<Option<String>>,
    /// Whether the handshake went through, session id or not.
    open: bool,
}

impl<'a> Hosted<'a> {
    /// Shake hands with `server`, an entry of `mcpServers` with a `url`. `timeout` is for
    /// each thing waited for (connecting, the next piece of an answer), not for the whole.
    pub fn open(server: &'a Value, timeout: Duration) -> Result<Self, HostedError> {
        let mut hosted = Self::unopened(server, timeout)?;
        let hello = json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "gamehail", "version": "1"},
        });
        let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": hello});
        if hosted.post(&hello)?.get("result").is_none() {
            return Err(HostedError::Refused);
        }
        hosted.open = true;
        hosted.post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(hosted)
    }

    /// `server` with nothing sent to it yet: the handshake is the caller's to pass on.
    pub(crate) fn unopened(server: &'a Value, timeout: Duration) -> Result<Self, HostedError> {
        let agent = Agent::config_builder()
            .tls_config(system_tls())
            // A token goes where the file says and nowhere else.
            .max_redirects(0)
            .timeout_resolve(Some(timeout))
            .timeout_connect(Some(timeout))
            .timeout_per_read(Some(timeout))
            .timeout_per_write(Some(timeout))
            .build()
            .new_agent();
        let ours = ["content-type", "accept", "mcp-session-id"];
        let headers = server["headers"].as_object().into_iter().flatten();
        Ok(Self {
            agent,
            url: field(server, "url").ok_or(HostedError::Unreachable)?,
            headers: headers
                .filter(|(name, _)| !ours.contains(&&*name.to_lowercase()))
                .map(|(name, value)| (name.as_str(), plain(value)))
                .collect(),
            session: Mutex::default(),
            open: false,
        })
    }

    /// The id of the session, if the server gave one.
    pub(crate) fn session(&self) -> Option<String> {
        lock(&self.session).clone()
    }

    /// The server no longer knows the session: the next handshake opens another.
    pub(crate) fn forget(&self) {
        *lock(&self.session) = None;
    }

    fn dressed<B>(&self, mut request: RequestBuilder<B>) -> RequestBuilder<B> {
        for (name, value) in &self.headers {
            request = request.header(*name, value);
        }
        if let Some(session) = self.session() {
            request = request.header("Mcp-Session-Id", session);
        }
        request
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
    }

    /// Send one message; the reply with its id, or null when there is none.
    fn post(&self, message: &Value) -> Result<Value, HostedError> {
        let request = self.dressed(self.agent.post(self.url));
        let mut answer = None;
        exchange(request, message, &self.session, &mut |reply| {
            if answer.is_none() && reply.get("id") == message.get("id") {
                answer = Some(reply);
            }
        })?;
        Ok(answer.unwrap_or_default())
    }

    /// Send `message` as it is and pass on every message of the answer as it arrives.
    /// `version` is what the handshake settled on. With `patient`, the answer may take as
    /// long as it takes: a lookup can.
    pub(crate) fn pass_on(
        &self,
        message: &Value,
        version: Option<&str>,
        patient: bool,
        each: &mut dyn FnMut(Value),
    ) -> Result<(), HostedError> {
        let mut request = self.dressed(self.agent.post(self.url));
        if let Some(version) = version {
            request = request.header("MCP-Protocol-Version", version);
        }
        if patient {
            request = request.config().timeout_per_read(None).build();
        }
        exchange(request, message, &self.session, each)
    }

    /// End the session on the server, if there is one.
    pub(crate) fn end(&self) {
        if !self.open && self.session().is_none() {
            return;
        }
        if let Err(e) = self.dressed(self.agent.delete(self.url)).call() {
            // Not every server supports it, and the work is done.
            debug!("the session was not ended: {}", HostedError::from(e));
        }
    }

    /// One tool call without arguments: its `result`, or `None` for an error reply.
    pub fn call(&mut self, tool: &str) -> Result<Option<Value>, HostedError> {
        self.call_with(tool, &json!({}))
    }

    /// One tool call: its `result`, or `None` for an error reply.
    pub fn call_with(
        &mut self,
        tool: &str,
        arguments: &Value,
    ) -> Result<Option<Value>, HostedError> {
        let params = json!({"name": tool, "arguments": arguments});
        let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": params});
        Ok(self.post(&call)?.get("result").cloned())
    }
}

impl Drop for Hosted<'_> {
    fn drop(&mut self) {
        self.end();
    }
}

/// Send `message`, keep the session id that comes with the answer, and hand over the answer's
/// messages: server-sent events, or one JSON document, or nothing.
fn exchange(
    request: RequestBuilder<ureq::typestate::WithBody>,
    message: &Value,
    session: &Mutex<Option<String>>,
    each: &mut dyn FnMut(Value),
) -> Result<(), HostedError> {
    let mut response = request.send(message.to_string())?;
    if !response.status().is_success() {
        return Err(HostedError::Status(response.status().as_u16())); // a redirect
    }
    let id = response.headers().get("Mcp-Session-Id");
    if let Some(id) = id.and_then(|id| id.to_str().ok()) {
        // A server gives one, with the handshake. A late answer may still carry an old one.
        lock(session).get_or_insert_with(|| id.to_owned());
    }
    let body = response.body_mut().with_config().limit(ANSWER_BYTES);
    replies(BufReader::new(body.reader()), each)
}

fn replies(mut body: impl BufRead, each: &mut dyn FnMut(Value)) -> Result<(), HostedError> {
    let garbled = |_| HostedError::Garbled;
    let (mut events, mut whole, mut line) = (false, Vec::new(), Vec::new());
    while body
        .read_until(b'\n', &mut line)
        .map_err(ureq::Error::from)?
        > 0
    {
        if let Some(document) = line.strip_prefix(b"data:") {
            events = true;
            each(serde_json::from_slice(document).map_err(garbled)?);
        } else if !events {
            whole.extend_from_slice(&line);
        }
        line.clear();
    }
    if !events && !whole.trim_ascii().is_empty() {
        each(serde_json::from_slice(&whole).map_err(garbled)?);
    }
    Ok(())
}

/// Whether every hosted server in an `mcp.json` completes the MCP handshake.
pub fn reachable(config: Option<&Path>, timeout: Duration) -> bool {
    let Ok(servers) = servers(config) else {
        return false;
    };
    servers
        .iter()
        .filter(|(_, server)| field(server, "url").is_some())
        .all(|(name, server)| match Hosted::open(server, timeout) {
            Ok(_) => true,
            Err(e) => {
                debug!("{name} cannot be reached: {e}");
                false
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_come_as_events_or_as_one_document() {
        let replies = |body: &str| {
            let mut all = Vec::new();
            super::replies(body.as_bytes(), &mut |reply| all.push(reply)).map(|()| all)
        };
        let one = json!({"id": 1});
        assert_eq!(replies(" \n"), Ok(vec![]));
        assert_eq!(replies(r#"{"id": 1}"#), Ok(vec![one.clone()]));
        assert_eq!(
            replies("event: message\r\ndata: {\"method\": \"x\"}\r\n\r\ndata:{\"id\": 1}\n\n"),
            Ok(vec![json!({"method": "x"}), one])
        );
        assert_eq!(replies("<html>"), Err(HostedError::Garbled));
        assert_eq!(replies("data: nope"), Err(HostedError::Garbled));
    }

    #[test]
    fn a_file_that_does_not_read_does_not_show_what_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("mcp.json");
        assert_eq!(servers(None), Ok(vec![]));
        assert!(servers(Some(&file)).is_err());
        assert!(!reachable(Some(&file), Duration::ZERO));
        assert!(reachable(None, Duration::ZERO));
        fs::write(
            &file,
            r#"{"mcpServers": {"x": {"headers": "Bearer s3cret" "#,
        )
        .unwrap();
        let why = servers(Some(&file)).unwrap_err();
        assert!(!why.contains("s3cret"), "{why}");
        fs::write(&file, r#"{"mcpServers": {"b": {"command": "x"}, "a": {}}}"#).unwrap();
        let names: Vec<_> = servers(Some(&file)).unwrap();
        assert_eq!((names[0].0.as_str(), names[1].0.as_str()), ("b", "a"));
        assert!(reachable(Some(&file), Duration::ZERO), "nothing hosted");
    }
}

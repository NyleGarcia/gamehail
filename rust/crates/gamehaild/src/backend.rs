//! Driving the `claude` CLI headless (`src/gamehail/backends/claude_cli.py`, `base.py`,
//! `docs/backend-modes.md`).
//!
//! Two modes, one argv builder:
//!
//! - [`Oneshot`]: a `claude -p ... --output-format stream-json` process per question
//! - [`Persistent`]: one long-lived `claude -p --input-format stream-json` child fed over
//!   stdin; follow-up turns are fast because the prompt prefix stays cached server-side
//!
//! Tests replace the binary through `GAMEHAIL_CLAUDE_BIN` with a script that replays
//! recorded stream-json (`tests/test_backend_recovery.py`,
//! `tests/fixtures/mcp_invalid_session.jsonl`).

use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant},
};

use gamehail_control::config::BackendConfig;
use log::{debug, info, warn};
use regex::Regex;
use serde_json::{Value, json};
use tempfile::NamedTempFile;

use crate::{bridge, find_on_path, lock, mcp, notes, terminate};

/// How long a child gets to end after SIGTERM before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// While on the fallback server, how often the hosted one is tried again, at most.
const RECHECK: Duration = Duration::from_secs(60);

/// How long a hosted server may stay silent when asked whether it is there.
const REACH_TIMEOUT: Duration = Duration::from_secs(4);

/// One MCP lookup that worked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// The full tool name: `mcp__<server>__<tool>`.
    pub name: String,
    /// The arguments, an object.
    pub args: Value,
    /// The result's text, unparsed: this is collected mid-stream.
    pub result: String,
}

/// One piece of a streamed answer. The last chunk of a turn has `last` set and may be
/// empty.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Chunk {
    pub text: String,
    pub last: bool,
    /// The MCP calls that have worked since the chunk before, oldest first: those an answer
    /// was made from come with its first words. Each comes once.
    pub calls: Vec<ToolCall>,
    /// It comes from a conversation that has the player's notes, or had them for an earlier
    /// turn, whether or not it opened one.
    pub notes: bool,
}

/// Why a backend could not be used at all. Failures *during* a turn are not errors: they
/// arrive as a final chunk (`[backend error] ...`, `[backend timeout]`) so they are shown
/// and spoken like any answer.
#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    /// `claude` is neither in `GAMEHAIL_CLAUDE_BIN` nor on `PATH`.
    #[error("`claude` CLI not found on PATH (set GAMEHAIL_CLAUDE_BIN)")]
    NotFound,
    /// `backend.mode` is neither `persistent` nor `oneshot`.
    #[error("unknown backend mode: {0:?} (want 'persistent' or 'oneshot')")]
    UnknownMode(String),
    /// Asked after [`Backend::close`]: the daemon is shutting down.
    #[error("the claude session is closed")]
    Closed,
    /// Refused by [`Backend::ask_aloud`]: this conversation has the player's notes.
    #[error("the notes are not for others to hear")]
    NotesPrivate,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// A conversation with `claude`. Shared between threads: a reset, or a shutdown, has to get
/// through while a question is still being answered, and ends it.
pub trait Backend: Send + Sync {
    /// Ask one question; `on_chunk` is called for every chunk as it arrives, the last one
    /// with `last` set. Returns when the turn is over. A second caller waits its turn.
    ///
    /// (Python yields from a generator. A callback keeps the child's stdout reader, the
    /// retry and the locking inside the backend, which is where they have to be.)
    fn ask(
        &self,
        prompt: &str,
        images: &[PathBuf],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError>;

    /// [`ask`](Self::ask) a question whose answer other people will hear. This is the last
    /// gate for the player's notes: a child that has them, or had them for an earlier turn,
    /// never gets such a question. With [`BackendConfig::notes`] set it is
    /// [`BackendError::NotesPrivate`], before the first chunk. It is checked where the question
    /// is handed over, so a setting that changes while questions are waiting cannot get past it.
    fn ask_aloud(
        &self,
        prompt: &str,
        images: &[PathBuf],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError>;

    /// Drop conversation state: the next question starts a new session. A question in
    /// flight ends with what it has said so far.
    fn reset(&self);

    /// Have the next question start a new session. The one being answered, if any, is left to
    /// finish. After [`configure`](Self::configure), never before it.
    fn renew(&self);

    /// Stop the child once it has answered; a later question starts another. Blocks for that
    /// long.
    fn rest(&self);

    /// Stop the child: close stdin, SIGTERM, wait 5 s, SIGKILL. No child is started after
    /// this.
    fn close(&self);

    /// Replace the settings used for the *next* child (a game module switch changes the
    /// prompt, tools, model, effort and MCP config; the caller then resets).
    fn configure(&self, cfg: BackendConfig);
}

/// The backend for `cfg.mode`. Looks for `claude` only when it is first needed, as Python
/// does, so a missing CLI costs answers and not the daemon.
pub fn make_backend(cfg: BackendConfig) -> Result<Box<dyn Backend>, BackendError> {
    match cfg.mode.as_str() {
        "persistent" => Ok(Box::new(Persistent::new(cfg))),
        "oneshot" => Ok(Box::new(Oneshot::new(cfg))),
        _ => Err(BackendError::UnknownMode(cfg.mode)),
    }
}

/// `$GAMEHAIL_CLAUDE_BIN`, else `claude` on `PATH`.
pub fn claude_bin() -> Result<PathBuf, BackendError> {
    std::env::var_os("GAMEHAIL_CLAUDE_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| find_on_path("claude"))
        .ok_or(BackendError::NotFound)
}

/// The `claude` command line, in Python's order:
///
/// `-p --output-format stream-json --include-partial-messages --verbose --model M
/// --system-prompt S --permission-mode P --permission-prompts none --setting-sources ""
/// --disable-slash-commands --no-session-persistence`, then `--input-format stream-json`
/// when `streaming_stdin`, `--restricted` when set, `--effort E`, `--mcp-config PATH`,
/// `--allowed-tools T...` (one flag, many values), and `--add-dir D` per directory. Paths are
/// made absolute: the child does not run where this process does.
pub fn build_argv(claude: &Path, cfg: &BackendConfig, streaming_stdin: bool) -> Vec<String> {
    let mut argv: Vec<String> = vec![claude.to_string_lossy().into_owned()];
    let mut add = |args: &[&str]| argv.extend(args.iter().map(|a| (*a).to_owned()));
    add(&["-p", "--output-format", "stream-json"]);
    add(&["--include-partial-messages", "--verbose"]);
    add(&["--model", &cfg.model]);
    add(&["--system-prompt", &cfg.system_prompt]);
    add(&["--permission-mode", &cfg.permission_mode]);
    add(&["--permission-prompts", "none"]);
    add(&["--setting-sources", ""]);
    add(&["--disable-slash-commands", "--no-session-persistence"]);
    if streaming_stdin {
        add(&["--input-format", "stream-json"]);
    }
    if cfg.restricted {
        add(&["--restricted"]);
    }
    if let Some(effort) = cfg.effort.as_deref().filter(|e| !e.is_empty()) {
        add(&["--effort", effort]);
    }
    let absolute = |path: &Path| {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        path.to_string_lossy().into_owned()
    };
    if let Some(path) = &cfg.mcp_config {
        add(&["--mcp-config", &absolute(path)]);
    }
    if !cfg.allowed_tools.is_empty() {
        add(&["--allowed-tools"]);
        for tool in &cfg.allowed_tools {
            add(&[tool]);
        }
    }
    for dir in &cfg.add_dirs {
        add(&["--add-dir", &absolute(dir)]);
    }
    argv
}

/// The prompt with its screenshots: unchanged without images, else followed by
/// `\n\nScreenshots from the running game (read them with the Read tool):\n- <path>` lines.
pub fn compose(prompt: &str, images: &[PathBuf]) -> String {
    if images.is_empty() {
        return prompt.to_owned();
    }
    let paths: Vec<String> = images
        .iter()
        .map(|p| format!("- {}", p.display()))
        .collect();
    format!(
        "{prompt}\n\nScreenshots from the running game (read them with the Read tool):\n{}",
        paths.join("\n")
    )
}

/// The stdin line for one question in persistent mode:
/// `{"type":"user","message":{"role":"user","content":[{"type":"text","text":...}]}}\n`.
pub fn user_line(prompt: &str, images: &[PathBuf]) -> String {
    let text = compose(prompt, images);
    let message = json!({
        "type": "user",
        "message": {"role": "user", "content": [{"type": "text", "text": text}]},
    });
    format!("{message}\n")
}

/// What a turn's event stream asks the reader to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing to say for this line (not JSON, a tool event, a blank line).
    Skip,
    /// Text to pass on.
    Chunk(Chunk),
}

/// Translates `claude`'s stream-json lines into chunks (`_events_to_chunks`), one line at
/// a time.
///
/// - `stream_event` / `content_block_delta` / `text_delta` with text: a chunk, and the turn
///   is now "streamed"
/// - `result`: the last chunk. `[backend error] <result>` when `is_error`; empty when text
///   was streamed; else the `result` text (no partials arrived)
/// - a line that is not JSON is skipped
///
/// End of stream without a `result` is the caller's to turn into an empty last chunk, with
/// [`calls`](Self::take_calls).
#[derive(Debug, Default)]
pub struct TurnParser {
    streamed: bool,
    log: CallLog,
}

impl TurnParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether any text has been yielded in this turn. The MCP retry is only allowed
    /// before this turns true.
    pub fn streamed(&self) -> bool {
        self.streamed
    }

    /// Feed one stdout line. Returns the parsed event too, so the caller can hand it to
    /// [`McpWatch`] *before* acting on the step, as Python's `on_event` does.
    pub fn line(&mut self, line: &str) -> (Option<Value>, Step) {
        let line = line.trim();
        if line.is_empty() {
            return (None, Step::Skip);
        }
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            debug!("non-json line from claude: {line:.120}");
            return (None, Step::Skip);
        };
        self.log.see(&event);
        let step = self.step(&event);
        (Some(event), step)
    }

    /// The MCP calls that have worked and were not handed over yet, oldest first.
    pub fn take_calls(&mut self) -> Vec<ToolCall> {
        std::mem::take(&mut self.log.calls)
    }

    fn step(&mut self, event: &Value) -> Step {
        match event["type"].as_str() {
            Some("stream_event") => {
                let inner = &event["event"];
                let delta = &inner["delta"];
                if inner["type"] == "content_block_delta"
                    && delta["type"] == "text_delta"
                    && let Some(text) = delta["text"].as_str().filter(|t| !t.is_empty())
                {
                    self.streamed = true;
                    return Step::Chunk(Chunk {
                        text: text.to_owned(),
                        last: false,
                        calls: self.take_calls(),
                        ..Chunk::default()
                    });
                }
                Step::Skip
            }
            Some("result") => {
                let text = event["result"].as_str().unwrap_or_default();
                let text = if event["is_error"] == true {
                    format!("[backend error] {text}").trim().to_owned()
                } else if self.streamed {
                    String::new()
                } else {
                    text.to_owned()
                };
                Step::Chunk(Chunk {
                    text,
                    last: true,
                    calls: self.take_calls(),
                    ..Chunk::default()
                })
            }
            _ => Step::Skip,
        }
    }
}

/// Keeps a turn's successful MCP calls (`_CallLog`), for Open Lab Page and the info card.
#[derive(Debug, Default)]
struct CallLog {
    /// tool_use id -> name and arguments, until the result arrives.
    open: HashMap<String, (String, Value)>,
    calls: Vec<ToolCall>,
}

impl CallLog {
    fn see(&mut self, event: &Value) {
        if event["type"] != "assistant" && event["type"] != "user" {
            return;
        }
        let blocks = event["message"]["content"].as_array();
        for block in blocks.into_iter().flatten() {
            if block["type"] == "tool_use" {
                if let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str())
                    && name.starts_with("mcp__")
                {
                    let args = match &block["input"] {
                        args @ Value::Object(_) => args.clone(),
                        _ => json!({}),
                    };
                    self.open.insert(id.to_owned(), (name.to_owned(), args));
                }
            } else if block["type"] == "tool_result"
                && let Some(id) = block["tool_use_id"].as_str()
                && let Some((name, args)) = self.open.remove(id)
                && block["is_error"] != true
            {
                self.calls.push(ToolCall {
                    name,
                    args,
                    result: result_text(block, ""),
                });
            }
        }
    }
}

/// Whether a failed tool result's text looks like a dead MCP connection (`_MCP_DEAD`),
/// case-insensitively:
///
/// - `error posting to endpoint`
/// - `ECONN*`, `EHOSTUNREACH`, `ENETUNREACH`, `ENOTFOUND`, `ETIMEDOUT`, `EPIPE` as words
/// - `mcp server ... not connected` (up to 80 characters between)
/// - `invalid|unknown|expired|no valid session`
/// - `session [id] [was|is|has] not found|invalid|expired|terminated`
/// - `connection refused|reset|closed`
/// - `http|status|status code|error` then 1-3 of `[\s:=(/]` then `502|503|504`
/// - `502|503|504` then `bad gateway|service [temporarily] unavailable|gateway time[-]out`
///
/// An ordinary tool error ("unknown commodity") must not match: it has the same shape and
/// even the same `mcp_error_source`.
pub fn mcp_dead(text: &str) -> bool {
    static DEAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)error posting to endpoint",
            r"|\bE(?:CONN\w+|HOSTUNREACH|NETUNREACH|NOTFOUND|TIMEDOUT|PIPE)\b",
            r"|mcp server .{0,80}not connected",
            r"|(?:invalid|unknown|expired|no valid) session",
            r"|session (?:id )?(?:was |is |has )?(?:not found|invalid|expired|terminated)",
            r"|connection (?:refused|reset|closed)",
            r"|(?:http|status|status code|error)[\s:=(/]{1,3}50[234]\b",
            r"|\b50[234] (?:bad gateway|service (?:temporarily )?unavailable|gateway time-?out)",
        ))
        .expect("a valid pattern")
    });
    DEAD.is_match(text)
}

/// Spots a dead MCP connection in one turn's events (`_McpWatch`). One per turn.
#[derive(Debug, Default)]
pub struct McpWatch {
    /// tool_use id -> tool name, for `mcp__*` tools only.
    calls: HashMap<String, String>,
}

impl McpWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// A reason, if this event is an MCP tool call failing on its connection.
    ///
    /// `assistant` events only record `tool_use` blocks whose name starts with `mcp__`.
    /// A `user` event's `tool_result` block counts when it `is_error`, belongs to a
    /// recorded call, and either its id is listed in `tool_result_meta` with
    /// `mcp_error_source == "downstream_unreachable"` or its text is [`mcp_dead`]. Content
    /// may be a string or a list of `{text}` blocks. The reason is
    /// `<tool name>: <text, whitespace collapsed, first 200 chars>`.
    pub fn tool_failure(&mut self, event: &Value) -> Option<String> {
        let assistant = match event["type"].as_str() {
            Some("assistant") => true,
            Some("user") => false,
            _ => return None,
        };
        let blocks = event["message"]["content"].as_array()?;
        if assistant {
            for block in blocks.iter().filter(|b| b["type"] == "tool_use") {
                if let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str())
                    && name.starts_with("mcp__")
                {
                    self.calls.insert(id.to_owned(), name.to_owned());
                }
            }
            return None;
        }
        let unreachable = |id: &str| {
            event["tool_result_meta"].as_array().is_some_and(|metas| {
                metas
                    .iter()
                    .any(|m| m["id"] == id && m["mcp_error_source"] == "downstream_unreachable")
            })
        };
        blocks
            .iter()
            .filter(|b| b["type"] == "tool_result" && b["is_error"] == true)
            .find_map(|block| {
                let id = block["tool_use_id"].as_str()?;
                let name = self.calls.get(id)?;
                let text = result_text(block, " ");
                if !unreachable(id) && !mcp_dead(&text) {
                    return None;
                }
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let text: String = text.chars().take(200).collect();
                Some(format!("{name}: {text}"))
            })
    }

    /// A reason, if a `system`/`init` event lists one of *our* servers as failed:
    /// `source` is `dynamic` (the default when absent; that is `--mcp-config`) and `status`
    /// is `failed`. The account's claude.ai connectors are listed too and are ignored.
    /// The reason is `MCP server <name> not connected`.
    pub fn failed_server(event: &Value) -> Option<String> {
        if event["type"] != "system" || event["subtype"] != "init" {
            return None;
        }
        let failed = event["mcp_servers"].as_array()?.iter().find(|server| {
            // Without the notes the game's data is still there; a new child would not help.
            server["name"] != notes::SERVER
                && server.get("source").is_none_or(|s| s == "dynamic")
                && server["status"] == "failed"
        })?;
        let name = failed["name"].as_str().unwrap_or("?");
        Some(format!("MCP server {name} not connected"))
    }
}

/// A tool result's text: a string, or the `text` of each block in a list.
fn result_text(block: &Value, separator: &str) -> String {
    match &block["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let parts: Vec<&str> = parts.iter().filter_map(|p| p["text"].as_str()).collect();
            parts.join(separator)
        }
        _ => String::new(),
    }
}

/// A line of a child's stdout; `None` is its end of stream.
type Line = Option<String>;

/// A running `claude`.
struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    /// Ends the turn that is reading this child, whatever else still holds its stdout.
    lines: Sender<Line>,
    /// The MCP config written for it, if one was.
    _config: Option<NamedTempFile>,
}

/// What to start a child with.
struct Start {
    argv: Vec<String>,
    /// The MCP config the arguments name, if it was written for this child.
    config: Option<NamedTempFile>,
    cwd: Option<PathBuf>,
    /// Whether it gets the player's notes.
    notes: bool,
}

impl Process {
    /// Start `argv` and a thread that pumps its stdout into a channel of its own: a
    /// replaced child's late output, and above all its end of stream, must not land in the
    /// next child's turn.
    ///
    /// It runs in the work directory. With `--restricted` its Read opens files below the
    /// directory it runs in and each `--add-dir`, and nothing else (tried with 2.1.346: `..`
    /// and symlinks do not get out). So it must not run where the daemon happens to: that was
    /// the source checkout, or the whole home directory.
    fn spawn(start: Start, stdin: Stdio) -> io::Result<(Self, Receiver<Line>)> {
        let mut command = Command::new(&start.argv[0]);
        if let Some(cwd) = &start.cwd {
            std::fs::create_dir_all(cwd)?; // /tmp is tidied up now and then
            command.current_dir(cwd);
        }
        let mut child = command
            .args(&start.argv[1..])
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout is piped");
        let (tx, rx) = channel();
        let mut process = Self {
            child,
            stdin,
            lines: tx.clone(),
            _config: start.config,
        };
        let pump = std::thread::Builder::new()
            .name("claude-stdout".to_owned())
            .spawn(move || {
                let mut stdout = BufReader::new(stdout);
                let mut raw = Vec::new();
                while stdout.read_until(b'\n', &mut raw).is_ok_and(|n| n > 0) {
                    // Nobody listens to a replaced child, but it must not block on a full
                    // pipe before it sees that it was told to stop.
                    let _ = tx.send(Some(String::from_utf8_lossy(&raw).into_owned()));
                    raw.clear();
                }
                let _ = tx.send(None);
            });
        if let Err(error) = pump {
            process.stop();
            return Err(error);
        }
        Ok((process, rx))
    }

    fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn stop(&mut self) {
        drop(self.stdin.take());
        if !terminate(&mut self.child, STOP_GRACE) {
            warn!("claude ignored SIGTERM and was killed");
        }
        let _ = self.lines.send(None);
    }
}

/// What both backends share: the settings, and the child of the moment.
struct Session {
    cfg: Mutex<BackendConfig>,
    /// Overrides [`claude_bin`]; tests cannot set the environment variable, which is
    /// process-wide.
    claude: Option<PathBuf>,
    /// This program, for [`bridge`]. Looked up once: after an update the running file has no
    /// name any more.
    gamehaild: Option<PathBuf>,
    /// Held briefly only, never for a turn, so [`stop`](Self::stop) always gets through.
    slot: Mutex<Slot>,
}

#[derive(Default)]
struct Slot {
    process: Option<Process>,
    closed: bool,
}

impl Session {
    fn new(cfg: BackendConfig, claude: Option<PathBuf>) -> Self {
        Self {
            cfg: Mutex::new(cfg),
            claude,
            gamehaild: std::env::current_exe().ok(),
            slot: Mutex::default(),
        }
    }

    /// The command line; with `on_fallback`, on the fallback server if there is one. Hosted
    /// servers are reached through [`bridge`], or the child would leave its session open.
    fn argv(&self, streaming_stdin: bool, on_fallback: bool) -> Result<Start, BackendError> {
        let mut claude = self.claude.clone().map_or_else(claude_bin, Ok)?;
        if claude.components().count() > 1 {
            claude = std::path::absolute(claude)?;
        }
        let mut cfg = lock(&self.cfg).clone();
        if on_fallback && cfg.mcp_fallback.is_some() {
            cfg.mcp_config = cfg.mcp_fallback.take();
        }
        let config = cfg.mcp_config.as_deref().zip(self.gamehaild.as_deref());
        let config = config.and_then(|(config, program)| bridge::bridged(config, program));
        if let Some(config) = &config {
            cfg.mcp_config = Some(config.path().to_owned());
        }
        let mut argv = build_argv(&claude, &cfg, streaming_stdin);
        if let Some((folder, program)) = cfg.notes.as_deref().zip(self.gamehaild.as_deref()) {
            let server = notes::server(program, folder).to_string();
            match argv.iter().position(|arg| arg == "--mcp-config") {
                Some(at) => argv.insert(at + 2, server), // one flag, many values
                None => argv.extend(["--mcp-config".to_owned(), server]),
            }
        }
        Ok(Start {
            argv,
            config,
            cwd: cfg.cwd,
            notes: cfg.notes.is_some(),
        })
    }

    fn has_notes(&self) -> bool {
        lock(&self.cfg).notes.is_some()
    }

    fn timeout(&self) -> Duration {
        Duration::try_from_secs_f64(lock(&self.cfg).timeout_s).unwrap_or(Duration::MAX)
    }

    fn stop(&self) {
        // Out of the slot first: waiting for it to end must not hold the lock.
        let process = lock(&self.slot).process.take();
        if let Some(mut process) = process {
            process.stop();
        }
    }

    fn close(&self) {
        lock(&self.slot).closed = true;
        self.stop();
    }
}

/// How reading a turn ended.
enum TurnEnd {
    /// The last chunk has been passed on.
    Done,
    /// No line for `timeout_s`; `[backend timeout]` has been passed on. Late lines may
    /// still come.
    TimedOut,
    /// `on_event` gave this reason to abandon the turn.
    Abandoned(String),
}

/// Read one turn. `on_event(event, streamed)` sees every event first, with whether any text
/// had been passed on before it, and may end the turn by returning a reason.
fn read_turn(
    lines: &Receiver<Line>,
    timeout: Duration,
    mut on_event: impl FnMut(&Value, bool) -> Option<String>,
    on_chunk: &mut dyn FnMut(Chunk),
) -> TurnEnd {
    let mut parser = TurnParser::new();
    loop {
        let line = match lines.recv_timeout(timeout) {
            Ok(Some(line)) => line,
            Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                on_chunk(Chunk {
                    last: true,
                    calls: parser.take_calls(),
                    ..Chunk::default()
                });
                return TurnEnd::Done;
            }
            Err(RecvTimeoutError::Timeout) => {
                on_chunk(Chunk {
                    text: "[backend timeout]".to_owned(),
                    last: true,
                    ..Chunk::default()
                });
                return TurnEnd::TimedOut;
            }
        };
        let streamed = parser.streamed();
        let (event, step) = parser.line(&line);
        if let Some(reason) = event.and_then(|event| on_event(&event, streamed)) {
            return TurnEnd::Abandoned(reason);
        }
        if let Step::Chunk(chunk) = step {
            let last = chunk.last;
            on_chunk(chunk);
            if last {
                return TurnEnd::Done;
            }
        }
    }
}

/// One `claude` process per question. Stateless; `--session-id <uuid>` and the composed
/// prompt are appended to the argv.
///
/// Unlike Python's, questions take turns and a silent child is given up on after
/// `timeout_s`.
pub struct Oneshot {
    session: Session,
    turn: Mutex<()>,
}

impl Oneshot {
    pub fn new(cfg: BackendConfig) -> Self {
        Self {
            session: Session::new(cfg, None),
            turn: Mutex::new(()),
        }
    }

    /// [`new`](Self::new) with the `claude` program named.
    pub fn with_claude(cfg: BackendConfig, claude: PathBuf) -> Self {
        Self {
            session: Session::new(cfg, Some(claude)),
            turn: Mutex::new(()),
        }
    }
}

impl Oneshot {
    fn answer(
        &self,
        prompt: &str,
        images: &[PathBuf],
        aloud: bool,
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        let _turn = lock(&self.turn);
        let mut start = self.session.argv(false, false)?;
        if aloud && start.notes {
            return Err(BackendError::NotesPrivate);
        }
        let notes = start.notes;
        let session = ["--session-id".to_owned(), uuid::Uuid::new_v4().to_string()];
        start.argv.extend(session);
        start.argv.push(compose(prompt, images));
        debug!("oneshot argv: {:?}", start.argv);
        let lines = {
            let mut slot = lock(&self.session.slot);
            if slot.closed {
                return Err(BackendError::Closed);
            }
            let (process, lines) = Process::spawn(start, Stdio::null())?;
            slot.process = Some(process);
            lines
        };
        let mut on_chunk = |chunk| on_chunk(Chunk { notes, ..chunk });
        read_turn(&lines, self.session.timeout(), |_, _| None, &mut on_chunk);
        self.session.stop();
        Ok(())
    }
}

impl Backend for Oneshot {
    fn ask(
        &self,
        prompt: &str,
        images: &[PathBuf],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        self.answer(prompt, images, false, on_chunk)
    }

    fn ask_aloud(
        &self,
        prompt: &str,
        images: &[PathBuf],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        self.answer(prompt, images, true, on_chunk)
    }

    // Stateless already.
    fn reset(&self) {}
    fn renew(&self) {}
    fn rest(&self) {}

    fn close(&self) {
        self.session.close();
    }

    fn configure(&self, cfg: BackendConfig) {
        *lock(&self.session.cfg) = cfg;
    }
}

/// One long-lived `claude` child. The rules that make it survivable, each with a test in
/// `tests/test_backend_recovery.py` to port:
///
/// - **Recycling.** Before a question, the child is replaced if it is marked stale (and
///   the reason logged) or has answered `max_turns` questions.
/// - **A reader per child, with its own queue.** Each child's stdout is pumped by its own
///   thread into its own channel. A replaced child's late output, and above all its
///   end-of-stream, must not land in the next child's turn.
/// - **Dead MCP session.** The child keeps its MCP session id for life, so a restarted
///   server leaves it failing every tool call. When [`McpWatch`] reports that on a *warm*
///   child (one that has answered before) and nothing has been streamed yet, the child is
///   replaced and the same question asked once more, with no further retry. If text was
///   already streamed, or this was the retry, the child is only marked stale and replaced
///   before the next question.
/// - **Server down from the start.** On a child's first turn a failure only marks it
///   stale: a second child would fail the same way and the retry would only add delay.
///   `failed_server` is checked on warm children only. With a fallback server to turn to,
///   both are worth knowing at once, and the first question is replayed on it.
/// - **Fallback.** With `mcp_fallback` set, a server that is really down is swapped for the
///   fallback, and swapped back once it answers again: every failed connection is checked
///   with a handshake, so a hiccup stays on the hosted server, and while on the fallback the
///   hosted one is tried again at most once a minute. This is decided here, not by the
///   model: told it might use a second server, it kept to it after a single hiccup.
/// - **Timeout.** No line for `timeout_s` ends the turn with `[backend timeout]` and marks
///   the child stale, or the late answer would be read as the next question's.
/// - **Broken pipe.** A write to a dead child's stdin restarts it and writes once more.
/// - One question at a time: `ask` holds the backend for the whole turn.
pub struct Persistent {
    session: Session,
    /// Held for the whole of a question.
    turn: Mutex<Turns>,
    /// The settings have changed since the current child was started.
    renew: AtomicBool,
    /// Whether the hosted servers of an `mcp.json` answer.
    reachable: Reachable,
    recheck: Duration,
}

/// See [`mcp::reachable`]; tests have their own.
pub type Reachable = Box<dyn Fn(Option<&Path>) -> bool + Send + Sync>;

/// What the asker knows about the current child, reset when a new one starts, and about the
/// servers, which is not.
#[derive(Default)]
struct Turns {
    lines: Option<Receiver<Line>>,
    /// Questions sent to this child.
    count: u32,
    /// Why this child must not take another question.
    stale: Option<String>,
    /// This child has the player's notes.
    notes: bool,
    /// The next child gets `mcp_fallback` instead of `mcp_config`.
    on_fallback: bool,
    /// When the hosted server was last tried.
    checked: Option<Instant>,
}

impl Persistent {
    pub fn new(cfg: BackendConfig) -> Self {
        Self::with(Session::new(cfg, None))
    }

    fn with(session: Session) -> Self {
        Self {
            session,
            turn: Mutex::default(),
            renew: AtomicBool::new(false),
            reachable: Box::new(|config| mcp::reachable(config, REACH_TIMEOUT)),
            recheck: RECHECK,
        }
    }

    /// [`new`](Self::new) with the `claude` program named.
    pub fn with_claude(cfg: BackendConfig, claude: PathBuf) -> Self {
        Self::with(Session::new(cfg, Some(claude)))
    }

    /// Another way to tell whether the hosted server is there, and how often to look while on
    /// the fallback.
    #[must_use]
    pub fn checking(mut self, reachable: Reachable, recheck: Duration) -> Self {
        (self.reachable, self.recheck) = (reachable, recheck);
        self
    }

    /// The gamehaild that children reach hosted servers through, when it is not this program.
    #[must_use]
    pub fn bridging(mut self, gamehaild: PathBuf) -> Self {
        self.session.gamehaild = Some(gamehaild);
        self
    }

    fn has_fallback(&self) -> bool {
        lock(&self.session.cfg).mcp_fallback.is_some()
    }

    /// Hosted server or fallback, by whether the hosted one answers right now
    /// (`_pick_server`).
    fn pick_server(&self, turns: &mut Turns) {
        if !self.has_fallback() {
            return;
        }
        let hosted = lock(&self.session.cfg).mcp_config.clone();
        let on_fallback = !(self.reachable)(hosted.as_deref());
        turns.checked = Some(Instant::now());
        if turns.on_fallback != on_fallback {
            turns.on_fallback = on_fallback;
            let which = if on_fallback { "fallback" } else { "hosted" };
            warn!("game data now comes from the {which} server");
        }
    }

    /// Write one question to the child, starting one if there is none.
    fn send(&self, turns: &mut Turns, line: &str, aloud: bool) -> Result<(), BackendError> {
        if aloud && self.session.has_notes() {
            return Err(BackendError::NotesPrivate);
        }
        if aloud && turns.notes {
            self.session.stop();
        }
        let mut slot = lock(&self.session.slot);
        if slot.closed {
            return Err(BackendError::Closed);
        }
        if !slot.process.as_mut().is_some_and(Process::running) {
            let start = self.session.argv(true, turns.on_fallback)?;
            if aloud && start.notes {
                return Err(BackendError::NotesPrivate); // since the look above
            }
            debug!("persistent argv: {:?}", start.argv);
            turns.notes = start.notes;
            let (process, lines) = Process::spawn(start, Stdio::piped())?;
            slot.process = Some(process);
            (turns.lines, turns.count, turns.stale) = (Some(lines), 0, None);
        }
        let stdin = slot.process.as_mut().and_then(|p| p.stdin.as_mut());
        let stdin = stdin
            .ok_or(io::ErrorKind::BrokenPipe)
            .map_err(io::Error::from)?;
        stdin.write_all(line.as_bytes())?;
        Ok(stdin.flush()?)
    }

    /// Send one question and stream its answer. A reason comes back, only if `may_retry`
    /// and before the first chunk, when the MCP connection turns out to be dead.
    fn turn(
        &self,
        turns: &mut Turns,
        line: &str,
        aloud: bool,
        may_retry: bool,
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<Option<String>, BackendError> {
        match self.send(turns, line, aloud) {
            Err(BackendError::Io(e)) if e.kind() == io::ErrorKind::BrokenPipe => {
                self.session.stop();
                self.send(turns, line, aloud)?;
            }
            sent => sent?,
        }
        let reused = turns.count > 0;
        turns.count += 1;
        // With a fallback to turn to, a server that is down is worth knowing at once.
        let swappable = self.has_fallback() && !turns.on_fallback;
        let notes = turns.notes;
        let mut on_chunk = |chunk| on_chunk(Chunk { notes, ..chunk });
        let Turns { lines, stale, .. } = turns;
        let lines = lines.as_ref().ok_or(BackendError::Closed)?; // set by send
        let mut watch = McpWatch::new();
        let on_event = |event: &Value, streamed: bool| {
            // A server that is down from a child's very first turn is simply down, and the
            // CLI keeps reconnecting on its own: another restart would only add delay.
            let dropped = if reused || swappable {
                McpWatch::failed_server(event)
            } else {
                None
            };
            let reason = dropped.or_else(|| watch.tool_failure(event))?;
            *stale = Some(reason.clone());
            // Only a warm child can hold a dead session; on a new one the server is simply
            // down, and a second child would fail the same way.
            ((reused || swappable) && may_retry && !streamed).then_some(reason)
        };
        match read_turn(lines, self.session.timeout(), on_event, &mut on_chunk) {
            TurnEnd::Done => Ok(None),
            TurnEnd::Abandoned(reason) => Ok(Some(reason)),
            TurnEnd::TimedOut => {
                // Still mid-turn: the late answer would be read as the next question's.
                turns.stale = Some("turn timed out".to_owned());
                Ok(None)
            }
        }
    }

    fn answer(
        &self,
        prompt: &str,
        images: &[PathBuf],
        aloud: bool,
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        let mut turns = lock(&self.turn);
        let max_turns = lock(&self.session.cfg).max_turns;
        if self.renew.swap(false, SeqCst) {
            info!("restarting the claude session: the settings have changed");
            self.session.stop();
        } else if let Some(reason) = turns.stale.take() {
            warn!("restarting claude session before this question: {reason}");
            self.pick_server(&mut turns);
            self.session.stop();
        } else if turns.on_fallback
            && self.has_fallback()
            && turns.checked.is_none_or(|at| at.elapsed() > self.recheck)
        {
            self.pick_server(&mut turns);
            if !turns.on_fallback {
                self.session.stop();
            }
        } else if max_turns > 0 && turns.count >= max_turns {
            info!("persistent session hit max_turns={max_turns}, restarting");
            self.session.stop();
        }
        let line = user_line(prompt, images);
        if let Some(lost) = self.turn(&mut turns, &line, aloud, true, on_chunk)? {
            warn!("restarting claude session and retrying the question: {lost}");
            self.pick_server(&mut turns);
            self.session.stop();
            self.turn(&mut turns, &line, aloud, false, on_chunk)?;
        }
        Ok(())
    }
}

impl Backend for Persistent {
    fn ask(
        &self,
        prompt: &str,
        images: &[PathBuf],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        self.answer(prompt, images, false, on_chunk)
    }

    fn ask_aloud(
        &self,
        prompt: &str,
        images: &[PathBuf],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        self.answer(prompt, images, true, on_chunk)
    }

    fn reset(&self) {
        self.session.stop();
    }

    fn renew(&self) {
        self.renew.store(true, SeqCst);
    }

    fn rest(&self) {
        let _turn = lock(&self.turn);
        self.session.stop();
    }

    fn close(&self) {
        self.session.close();
    }

    fn configure(&self, cfg: BackendConfig) {
        *lock(&self.session.cfg) = cfg;
    }
}

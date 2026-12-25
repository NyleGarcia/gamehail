//! The control socket's wire format (`src/gamehail/ipc.py`): one JSON object per line in,
//! one JSON object per line out.
//!
//! ```text
//! {"cmd": "press",   "action": "ask_voice"}   -> {"ok": true, "action": "ask_voice", "pressed": true}
//! {"cmd": "release", "action": "ask_voice"}   -> {"ok": true, "action": "ask_voice", "pressed": false}
//! {"cmd": "ask", "text": "...", "route": "ask_voice" | "channels": ["me"]}
//!                                             -> {"ok": true, "text": "...", "channels": ["me"]}
//! {"cmd": "cancel"} | {"cmd": "reset"} | {"cmd": "move-overlay"}  -> {"ok": true}
//! {"cmd": "mute", "on": true}                 -> {"ok": true, "muted": true}
//! {"cmd": "show-last"}   -> {"ok": true, "pinned": bool, "has_answer": bool, "state": "..."}
//! {"cmd": "open-page"}   -> {"ok": true, "url": "https://...", "name": "..."}
//! {"cmd": "status"}      -> {"ok": true, ...Status}
//! anything else          -> {"ok": false, "error": "..."}
//! ```
//!
//! New in the Rust daemon (phase 1):
//!
//! ```text
//! {"cmd": "subscribe"}   -> {"ok": true, "subscribed": true, "events": [], ...Status}
//!                           then one {"kind": "...", "payload": "..."} per line, until the
//!                           client closes the connection
//! ```
//!
//! Phase 2, what a detached UI needs (the contract, with who does what, is the section
//! "Phase 2 contract" in `docs/plans/specs/rust-port.md`; its Python twin is
//! `src/gamehail/engine_client.py`):
//!
//! ```text
//! {"cmd": "subscribe", "ui": "overlay" | "tray", "events": ["key", "level", "changed"]}
//!                        -> {"ok": true, "subscribed": true, "events": ["key", ...], ...Status}
//! {"cmd": "cancel", "speech_only": true}      -> {"ok": true}       speech stops, overlay stays
//! {"cmd": "unpin"}       -> {"ok": true}       a pinned answer comes down; else nothing
//! {"cmd": "reload"}      -> {"ok": true, "restart": ["backend.mode"]}
//! {"cmd": "quit"}        -> {"ok": true}       then {"kind": "quit", "payload": "user"}
//! {"cmd": "devices"}     -> {"ok": true, "inputs": [{"id": "...", "name": "..."}]}
//! {"cmd": "mic-test", "device": "", "seconds": 3.0}
//!                        -> {"ok": true, "peak": 0.42, "seconds": 3.0, "text": "...", "failed": ""}
//! {"cmd": "say", "sentences": ["..."], "target": "default", "app_name": "gamehail-preview",
//!  "volume": 1.0, "voice": "/path/or/empty", "length_scale": 1.0, "peak": 0.5}
//!                        -> {"ok": true, "played": true, "stopped": false}   when it ends
//! {"cmd": "say", "stop": true}                -> {"ok": true}
//! {"cmd": "prompt", "game": "star-citizen", "advanced": {...}}
//!                        -> {"ok": true, "game": "star-citizen", "name": "Star Citizen",
//!                            "parts": [{"from": "built-in", "text": "..."}, ...], "notes": 2,
//!                            "heard_by_others": ["squad"], "warnings": []}
//! {"cmd": "try", "question": "...", "game": "star-citizen", "advanced": {...}}
//!                        -> {"ok": true, "question": "...", "answer": "...",
//!                            "lookups": [{"tool": "...", "args": {...}}], "files": ["..."],
//!                            "seconds": 4.2, "warnings": []}              when it is answered
//! {"cmd": "try", "stop": true}                -> {"ok": true}
//! ```
//!
//! The info card (`docs/cards.md`): `card` is one more kind for `subscribe.events`, and such a
//! stream begins with the card that is up, if one is. An event about an answer may carry
//! `"private": true` or `"squad": true` beside its payload.
//!
//! Sent to the Python daemon, each new `cmd` is answered `unknown cmd '...'` and does
//! nothing; `cancel` with `speech_only` is an ordinary cancel there (the overlay hides too).
//!
//! The deck plugin (`dev.gamehail.sdPlugin/ghdeck/client.py`) opens a connection per
//! command, reads exactly one line and closes. That must keep working unmodified: every
//! command but `subscribe` gets exactly one reply line, and a connection may also send
//! several commands in a row.

/// The protocol generation a daemon speaks, in `status.protocol`. The Python daemon sends
/// none, which a client reads as 1 (no `subscribe`, none of the phase 2 commands).
pub const PROTOCOL: u32 = 2;

/// The `error` of a command this engine knows by name and cannot do.
pub const UNSUPPORTED: &str = "not supported yet";

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// What a key or button asks for. `press`/`release` carry one; `cancel` only acts on press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    AskVoice,
    AskScreen,
    AskBroadcast,
    Cancel,
}

impl Action {
    /// The wire and config name: `ask_voice`, `ask_screen`, `ask_broadcast`, `cancel`.
    /// Also the key into `[tts.routes]`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AskVoice => "ask_voice",
            Self::AskScreen => "ask_screen",
            Self::AskBroadcast => "ask_broadcast",
            Self::Cancel => "cancel",
        }
    }

    /// The action with this wire name, if any.
    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::AskVoice,
            Self::AskScreen,
            Self::AskBroadcast,
            Self::Cancel,
        ]
        .into_iter()
        .find(|action| action.as_str() == name)
    }
}

/// What a subscriber can put in front of the user. The engine decides with it what
/// `show-last` can honestly reply: an answer is only pinned if some connected subscriber
/// has an overlay to pin it on.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    /// An observer (`gamehaild events`, a script): shows nothing.
    #[default]
    None,
    /// A tray icon: `show_last` becomes a notification, which cannot be pinned.
    Tray,
    /// An overlay window.
    Overlay,
}

impl Surface {
    /// The wire name: `""`, `tray`, `overlay`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Tray => "tray",
            Self::Overlay => "overlay",
        }
    }
}

/// The fields of `subscribe`. All optional: a bare `{"cmd": "subscribe"}` is the phase 1
/// stream, the seven kinds the Python queue carries and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubscribeOptions {
    /// `"ui"`: what this client shows. A client that names one must keep its sending side
    /// open: the engine takes end-of-file on it as the UI having gone.
    pub ui: Surface,
    /// `"events"`: the extra kinds wanted, of [`EventKind::EXTRA`]. Names this engine does
    /// not know are dropped, and the greeting's `events` says which were granted.
    pub events: Vec<EventKind>,
}

/// `mic-test`: record from one microphone for a moment and transcribe it.
#[derive(Debug, Clone, PartialEq)]
pub struct MicTest {
    /// What `stt.input_device` would hold; `""` is the system default. Need not be the
    /// configured one: the settings window tests the device on screen before saving.
    pub device: String,
    /// How long to record; clamped to 0.5 to 10, default 3.
    pub seconds: f64,
}

impl MicTest {
    pub const DEFAULT_SECONDS: f64 = 3.0;
}

/// `mic-test`, done. `ok` is false instead only when nothing could be recorded at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MicResult {
    /// Peak of the recording, 0 to 1.
    pub peak: f64,
    /// Seconds of audio that arrived; 0 means the microphone delivered nothing.
    pub seconds: f64,
    /// What was heard; `""` when no words were recognised.
    pub text: String,
    /// Why the transcription failed, `""` when it did not.
    pub failed: String,
}

/// `say`: speak test sentences on one output, for the voice preview and the channel test.
/// A sample is no answer: nothing goes to the overlay, mute does not silence it, and it is
/// never spoken in a fallback voice.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub sentences: Vec<String>,
    /// PipeWire sink node name, or `default`.
    pub target: String,
    /// `application.name` of the stream.
    pub app_name: String,
    pub volume: f64,
    /// Voice file; `""` is the configured default voice.
    pub voice: String,
    /// `None`: as configured. The settings window sends what is on screen, unsaved.
    pub length_scale: Option<f64>,
    pub peak: Option<f64>,
}

impl Default for Sample {
    fn default() -> Self {
        Self {
            sentences: Vec::new(),
            target: "default".to_owned(),
            app_name: "gamehail-preview".to_owned(),
            volume: 1.0,
            voice: String::new(),
            length_scale: None,
            peak: None,
        }
    }
}

/// `say`, ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleResult {
    /// Sound reached a player. False without `stopped`: the voice made no sound.
    pub played: bool,
    /// Ended early by `say` `stop` or by a newer sample.
    pub stopped: bool,
}

/// `reload`: the config files were read again and what can change live has.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Reloaded {
    /// Config keys (`section.key`) whose saved value differs from what this engine runs
    /// with and that only a restart of the engine applies.
    pub restart: Vec<String>,
    /// What was cut or left out of the active game's advanced settings, `<setting>: <why>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Settings of one game that are not saved: what `prompt` and `try` go by.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Draft {
    /// The game module's id; `""` is the active one.
    pub game: String,
    /// Keys of `[advanced.<game>]`. Each wins, as a whole, over the saved one.
    pub advanced: Map<String, Value>,
}

/// `prompt`: the prompt as it is used. The parts one after the other are it, to the letter.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PromptView {
    pub game: String,
    pub name: String,
    pub parts: Vec<PromptPart>,
    /// Usable files in the knowledge folder.
    pub notes: usize,
    /// Channels that others can hear: what is said there never comes from the notes, unless
    /// `knowledge_for_squad` allows it.
    pub heard_by_others: Vec<String>,
    /// What was cut or left out, `<setting>: <why>`.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptPart {
    /// `built-in` (the game module), `server` (names its MCP server taught), `player`
    /// (instructions and misheard words) or `notes` (what is said of the folder).
    #[serde(rename = "from")]
    pub source: String,
    pub text: String,
}

/// `try`, answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tried {
    /// As it was asked: with the misheard words put right.
    pub question: String,
    pub answer: String,
    /// The lookups that worked, in order.
    pub lookups: Vec<Lookup>,
    /// The notes that were opened.
    pub files: Vec<String>,
    pub seconds: f64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lookup {
    /// The tool without its server: `uex_commodity_prices`.
    pub tool: String,
    pub args: Value,
}

/// One microphone the engine can record from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDevice {
    /// The value for `stt.input_device`. A PipeWire node name in `gamehaild`, a PortAudio
    /// name in the Python daemon: ask the engine that will record, do not enumerate.
    pub id: String,
    /// What to show; may equal `id`.
    pub name: String,
}

/// `devices`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Devices {
    pub inputs: Vec<InputDevice>,
}

/// One parsed command.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Key down: start recording (and, for `ask_screen`, take the screenshot now).
    Press(Action),
    /// Key up: stop recording and answer.
    Release(Action),
    /// A typed question. `channels` wins over `route`; with neither, the `ask_voice` route.
    Ask {
        text: String,
        route: Option<String>,
        channels: Option<Vec<String>>,
    },
    Cancel,
    /// Drop the warm `claude` session and re-warm it.
    Reset,
    Mute {
        on: bool,
    },
    MoveOverlay,
    ShowLast,
    /// Open the lab page for what was just asked about.
    OpenPage,
    Status,
    /// Turn this connection into an event stream.
    Subscribe(SubscribeOptions),
    /// `cancel` with `speech_only`: stop speaking and leave the overlay as it is (the
    /// tray's "Stop speaking").
    StopSpeaking,
    /// Take a pinned answer down, if one is up (the overlay was right-clicked away).
    Unpin,
    /// Read the config files again and apply what can change live.
    Reload,
    /// Shut the engine down and tell every UI to go with it (the tray's "Quit gamehail").
    Quit,
    /// List the microphones.
    Devices,
    MicTest(MicTest),
    /// Speak a sample; replied to when it ends.
    Say(Sample),
    /// `say` with `stop`: end the sample that is playing.
    StopSample,
    /// The prompt as it is used, or would be with a draft.
    Prompt(Draft),
    /// Answer a typed question silently with a draft; replied to when it is answered.
    Try {
        question: String,
        draft: Draft,
    },
    /// `try` with `stop`: end the question being tried.
    StopTrying,
}

impl Command {
    /// Parse one line. The error is the reply to send, with Python's wording:
    ///
    /// - not JSON: `bad json: <parser message>`
    /// - `press`/`release` with an action outside [`Action`]: `unknown action 'x'`
    /// - `ask` with empty or whitespace text: `empty text`
    /// - anything else: `unknown cmd 'x'` (`unknown cmd None` when `cmd` is missing)
    ///
    /// Defaults, as in Python: `action` is `ask_voice`; `mute.on` is `true`, and any JSON
    /// value is read by truthiness (`0`, `""`, `null`, `false`, `[]`, `{}` are off).
    /// `ask.text` is trimmed. An empty `channels` list counts as absent.
    ///
    /// Python drops the connection on JSON that is not an object, and treats a string of
    /// `channels` as a list of letters; both are error replies here.
    ///
    /// Phase 2: `cancel.speech_only` and `say.stop` are read by truthiness. `subscribe.ui`
    /// other than `tray`, `overlay`, `""` or `null` is `unknown ui 'x'`; names in
    /// `subscribe.events` that are not extra kinds are dropped. `mic-test.seconds` is
    /// clamped to 0.5 to 10. `say` without `stop` needs a non-empty `sentences` list, else
    /// `empty text`.
    pub fn parse(line: &str) -> Result<Self, Reply> {
        let fail = |message: String| Err(Reply::Error(message));
        let msg: Map<String, Value> = match serde_json::from_str(line) {
            Ok(Value::Object(msg)) => msg,
            Ok(_) => return fail("bad json: expected an object".to_owned()),
            Err(e) => return fail(format!("bad json: {e}")),
        };
        let cmd = msg.get("cmd").unwrap_or(&Value::Null);
        Ok(match cmd.as_str() {
            Some(name @ ("press" | "release")) => {
                let action = match msg.get("action") {
                    None => Action::AskVoice,
                    Some(value) => match value.as_str().and_then(Action::from_name) {
                        Some(action) => action,
                        None => return fail(format!("unknown action {}", python_repr(value))),
                    },
                };
                if name == "press" {
                    Self::Press(action)
                } else {
                    Self::Release(action)
                }
            }
            Some("ask") => {
                let text = match msg.get("text").filter(|v| truthy(v)) {
                    None => "",
                    Some(Value::String(text)) => text.trim(),
                    Some(_) => return fail("text must be a string".to_owned()),
                };
                if text.is_empty() {
                    return fail("empty text".to_owned());
                }
                let route = match msg.get("route") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(route)) => Some(route.clone()),
                    Some(_) => return fail("route must be a string".to_owned()),
                };
                let channels = match msg.get("channels").filter(|v| truthy(v)) {
                    None => None,
                    Some(value) => match Vec::<String>::deserialize(value) {
                        Ok(names) => Some(names),
                        Err(_) => return fail("channels must be a list of names".to_owned()),
                    },
                };
                Self::Ask {
                    text: text.to_owned(),
                    route,
                    channels,
                }
            }
            Some("cancel") if msg.get("speech_only").is_some_and(truthy) => Self::StopSpeaking,
            Some("cancel") => Self::Cancel,
            Some("reset") => Self::Reset,
            Some("mute") => Self::Mute {
                on: msg.get("on").is_none_or(truthy),
            },
            Some("move-overlay") => Self::MoveOverlay,
            Some("show-last") => Self::ShowLast,
            Some("open-page") => Self::OpenPage,
            Some("status") => Self::Status,
            Some("subscribe") => {
                let ui = match msg.get("ui") {
                    None | Some(Value::Null) => Surface::None,
                    Some(Value::String(name)) if name.is_empty() => Surface::None,
                    Some(Value::String(name)) if name == "tray" => Surface::Tray,
                    Some(Value::String(name)) if name == "overlay" => Surface::Overlay,
                    Some(other) => return fail(format!("unknown ui {}", python_repr(other))),
                };
                let mut events = Vec::new();
                match msg.get("events") {
                    None | Some(Value::Null) => {}
                    Some(Value::Array(names)) => {
                        for kind in names.iter().filter_map(Value::as_str) {
                            let kind = EventKind::EXTRA.into_iter().find(|k| k.as_str() == kind);
                            if let Some(kind) = kind.filter(|k| !events.contains(k)) {
                                events.push(kind);
                            }
                        }
                    }
                    Some(_) => return fail("events must be a list of names".to_owned()),
                }
                Self::Subscribe(SubscribeOptions { ui, events })
            }
            Some("unpin") => Self::Unpin,
            Some("reload") => Self::Reload,
            Some("quit") => Self::Quit,
            Some("devices") => Self::Devices,
            Some("mic-test") => {
                let device = match msg.get("device") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(device)) => device.clone(),
                    Some(_) => return fail("device must be a string".to_owned()),
                };
                let seconds = match msg.get("seconds") {
                    None | Some(Value::Null) => MicTest::DEFAULT_SECONDS,
                    Some(value) => match value.as_f64() {
                        Some(seconds) => seconds.clamp(0.5, 10.0),
                        None => return fail("seconds must be a number".to_owned()),
                    },
                };
                Self::MicTest(MicTest { device, seconds })
            }
            Some("say") if msg.get("stop").is_some_and(truthy) => Self::StopSample,
            Some("say") => {
                let text = |key: &str, default: &str| match msg.get(key) {
                    None | Some(Value::Null) => Ok(default.to_owned()),
                    Some(Value::String(text)) => Ok(text.clone()),
                    Some(_) => Err(Reply::Error(format!("{key} must be a string"))),
                };
                let number = |key: &str| match msg.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(value) => value
                        .as_f64()
                        .map(Some)
                        .ok_or_else(|| Reply::Error(format!("{key} must be a number"))),
                };
                let sentences = match msg.get("sentences") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(value) => match Vec::<String>::deserialize(value) {
                        Ok(sentences) => sentences,
                        Err(_) => return fail("sentences must be a list of strings".to_owned()),
                    },
                };
                if sentences.iter().all(|s| s.trim().is_empty()) {
                    return fail("empty text".to_owned());
                }
                let default = Sample::default();
                Self::Say(Sample {
                    sentences,
                    target: text("target", &default.target)?,
                    app_name: text("app_name", &default.app_name)?,
                    volume: number("volume")?.unwrap_or(default.volume),
                    voice: text("voice", "")?,
                    length_scale: number("length_scale")?,
                    peak: number("peak")?,
                })
            }
            Some("try") if msg.get("stop").is_some_and(truthy) => Self::StopTrying,
            Some(name @ ("prompt" | "try")) => {
                let game = match msg.get("game") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(game)) => game.clone(),
                    Some(_) => return fail("game must be a string".to_owned()),
                };
                let advanced = match msg.get("advanced") {
                    None | Some(Value::Null) => Map::new(),
                    Some(Value::Object(advanced)) => advanced.clone(),
                    Some(_) => return fail("advanced must be an object".to_owned()),
                };
                let draft = Draft { game, advanced };
                if name == "prompt" {
                    return Ok(Self::Prompt(draft));
                }
                let question = match msg.get("question") {
                    None | Some(Value::Null) => "",
                    Some(Value::String(question)) => question.trim(),
                    Some(_) => return fail("question must be a string".to_owned()),
                };
                if question.is_empty() {
                    return fail("empty text".to_owned());
                }
                Self::Try {
                    question: question.to_owned(),
                    draft,
                }
            }
            _ => return fail(format!("unknown cmd {}", python_repr(cmd))),
        })
    }

    /// The JSON object a client sends for this command (`gamehail ctl`, tests).
    pub fn to_json(&self) -> Value {
        match self {
            Self::Press(action) => json!({"cmd": "press", "action": action}),
            Self::Release(action) => json!({"cmd": "release", "action": action}),
            Self::Ask {
                text,
                route,
                channels,
            } => {
                let mut msg = json!({"cmd": "ask", "text": text});
                if let Some(route) = route {
                    msg["route"] = json!(route);
                }
                if let Some(channels) = channels {
                    msg["channels"] = json!(channels);
                }
                msg
            }
            Self::Cancel => json!({"cmd": "cancel"}),
            Self::Reset => json!({"cmd": "reset"}),
            Self::Mute { on } => json!({"cmd": "mute", "on": on}),
            Self::MoveOverlay => json!({"cmd": "move-overlay"}),
            Self::ShowLast => json!({"cmd": "show-last"}),
            Self::OpenPage => json!({"cmd": "open-page"}),
            Self::Status => json!({"cmd": "status"}),
            Self::Subscribe(options) => {
                let mut msg = json!({"cmd": "subscribe"});
                if options.ui != Surface::None {
                    msg["ui"] = json!(options.ui);
                }
                if !options.events.is_empty() {
                    msg["events"] = json!(options.events);
                }
                msg
            }
            Self::StopSpeaking => json!({"cmd": "cancel", "speech_only": true}),
            Self::Unpin => json!({"cmd": "unpin"}),
            Self::Reload => json!({"cmd": "reload"}),
            Self::Quit => json!({"cmd": "quit"}),
            Self::Devices => json!({"cmd": "devices"}),
            Self::MicTest(test) => {
                json!({"cmd": "mic-test", "device": test.device, "seconds": test.seconds})
            }
            Self::Say(sample) => {
                let mut msg = json!({
                    "cmd": "say",
                    "sentences": sample.sentences,
                    "target": sample.target,
                    "app_name": sample.app_name,
                    "volume": sample.volume,
                    "voice": sample.voice,
                });
                if let Some(length_scale) = sample.length_scale {
                    msg["length_scale"] = json!(length_scale);
                }
                if let Some(peak) = sample.peak {
                    msg["peak"] = json!(peak);
                }
                msg
            }
            Self::StopSample => json!({"cmd": "say", "stop": true}),
            Self::Prompt(draft) => with_draft(json!({"cmd": "prompt"}), draft),
            Self::Try { question, draft } => {
                with_draft(json!({"cmd": "try", "question": question}), draft)
            }
            Self::StopTrying => json!({"cmd": "try", "stop": true}),
        }
    }
}

fn with_draft(mut msg: Value, draft: &Draft) -> Value {
    if !draft.game.is_empty() {
        msg["game"] = json!(draft.game);
    }
    if !draft.advanced.is_empty() {
        msg["advanced"] = json!(draft.advanced);
    }
    msg
}

/// Python's `bool(value)`.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python's `repr(value)`, which its error texts quote names with.
fn python_repr(value: &Value) -> String {
    let list = |items: Vec<String>| items.join(", ");
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let quote = if s.contains('\'') && !s.contains('"') {
                '"'
            } else {
                '\''
            };
            let mut out = String::from(quote);
            for c in s.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if c == quote => out.extend(['\\', c]),
                    c if c.is_control() => out.push_str(&format!("\\x{:02x}", u32::from(c))),
                    c => out.push(c),
                }
            }
            out.push(quote);
            out
        }
        Value::Array(items) => format!("[{}]", list(items.iter().map(python_repr).collect())),
        Value::Object(map) => {
            let entry = |(k, v): (&String, &Value)| {
                format!("{}: {}", python_repr(&json!(k)), python_repr(v))
            };
            format!("{{{}}}", list(map.iter().map(entry).collect()))
        }
    }
}

/// `status`: everything a control surface needs to label its keys (`Pipeline.status`).
/// Field names and types are what the deck plugin reads; do not rename.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// The last `status` event's text, or `idle`.
    pub state: String,
    /// Active game module id, `""` if none.
    pub game: String,
    pub game_name: String,
    /// A question is in flight.
    pub busy: bool,
    pub recording: bool,
    pub muted: bool,
    pub profile: String,
    /// Backend mode: `persistent` or `oneshot`.
    pub backend: String,
    pub model: String,
    /// The last question heard (moves as soon as a new one is transcribed).
    pub question: String,
    pub answer: String,
    pub pinned: bool,
    /// Names of the enabled TTS channels.
    pub channels: Vec<String>,
    pub routes: BTreeMap<String, Vec<String>>,
    // Phase 2. The Python daemon sends none of these, so each reads as its default.
    /// A push-to-talk key is down right now. Not `recording`, which lags behind the
    /// `listening` event while the microphone opens.
    #[serde(default)]
    pub key_held: bool,
    /// Which program answers: `gamehaild`. `""` from the Python daemon.
    #[serde(default)]
    pub engine: String,
    /// [`PROTOCOL`]; 0 when absent, which is the Python daemon.
    #[serde(default)]
    pub protocol: u32,
    /// The config file the engine was started with (the `.local.toml` beside it is the
    /// one a settings window writes). A UI loads the same file and `profile`.
    #[serde(default)]
    pub config: String,
    /// How loading the speech models went. The socket answers before they are loaded.
    #[serde(default)]
    pub warmup: Warmup,
    /// Where the pages for OBS are served, `http://127.0.0.1:47811`; `failed: <why>` when they
    /// should be and cannot; `""` when they are off.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub obs: String,
}

/// Each is `loading`, `ready` or `failed: <why>`, and says how it went at the start only.
/// `""` when they were not asked to load (`--no-warmup`), or by a daemon that does not say.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Warmup {
    /// Speech-to-text.
    pub stt: String,
    /// Speech. `ready` too when it is off, or no channel has a voice that needs loading.
    pub tts: String,
}

/// `show-last`: what toggling the pinned answer did (`Pipeline.toggle_last_answer`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShowLast {
    pub pinned: bool,
    pub has_answer: bool,
    /// `pinned`, `hidden`, `no answer yet`, `shown in the tray` or `no overlay running`.
    pub state: String,
}

/// `open-page`: the page that was opened (`Pipeline.open_page`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabPage {
    pub url: String,
    pub name: String,
}

/// One reply line. Serialises to exactly the objects listed in the module docs: `ok` first,
/// then the variant's fields flattened beside it.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// `{"ok": true}`
    Ok,
    /// `{"ok": true, "action": ..., "pressed": ...}`
    Key { action: Action, pressed: bool },
    /// `{"ok": true, "text": ..., "channels": [...]}`
    Asked { text: String, channels: Vec<String> },
    /// `{"ok": true, "muted": ...}`
    Muted { muted: bool },
    /// `{"ok": true, "pinned": ..., "has_answer": ..., "state": ...}`
    ShowLast(ShowLast),
    /// `{"ok": true, "url": ..., "name": ...}`
    Page(LabPage),
    /// `{"ok": true, ...Status}`
    Status(Box<Status>),
    /// `{"ok": true, "subscribed": true, "events": [...], ...Status}`: the first line of
    /// an event stream. `events` are the extra kinds this stream will carry.
    Subscribed {
        status: Box<Status>,
        events: Vec<EventKind>,
    },
    /// `{"ok": true, "restart": [...]}`
    Reloaded(Reloaded),
    /// `{"ok": true, "inputs": [...]}`
    Devices(Devices),
    /// `{"ok": true, "peak": ..., "seconds": ..., "text": ..., "failed": ...}`
    MicTested(MicResult),
    /// `{"ok": true, "played": ..., "stopped": ...}`
    Sampled(SampleResult),
    /// `{"ok": true, "game": ..., "name": ..., "parts": [...], ...}`
    Prompt(Box<PromptView>),
    /// `{"ok": true, "question": ..., "answer": ..., "lookups": [...], ...}`
    Tried(Box<Tried>),
    /// `{"ok": false, "error": ...}`
    Error(String),
}

impl Reply {
    /// The reply as one line of JSON, without the trailing newline.
    pub fn to_line(&self) -> String {
        let (ok, fields) = match self {
            Self::Ok => (true, json!({})),
            Self::Key { action, pressed } => (true, json!({"action": action, "pressed": pressed})),
            Self::Asked { text, channels } => (true, json!({"text": text, "channels": channels})),
            Self::Muted { muted } => (true, json!({"muted": muted})),
            Self::ShowLast(result) => (true, json!(result)),
            Self::Page(page) => (true, json!(page)),
            Self::Status(status) => (true, json!(status)),
            Self::Reloaded(result) => (true, json!(result)),
            Self::Devices(devices) => (true, json!(devices)),
            Self::MicTested(result) => (true, json!(result)),
            Self::Sampled(result) => (true, json!(result)),
            Self::Prompt(view) => (true, json!(view)),
            Self::Tried(result) => (true, json!(result)),
            Self::Subscribed { status, events } => {
                let mut fields = json!({"subscribed": true, "events": events});
                if let (Some(all), Value::Object(status)) = (fields.as_object_mut(), json!(status))
                {
                    all.extend(status);
                }
                (true, fields)
            }
            Self::Error(message) => (false, json!({"error": message})),
        };
        let mut reply = Map::from_iter([("ok".to_owned(), Value::Bool(ok))]);
        if let Value::Object(fields) = fields {
            reply.extend(fields);
        }
        Value::Object(reply).to_string()
    }
}

/// What kind of thing happened. These are the `kind` strings the Python pipeline puts on
/// its queue (`Pipeline._emit`, `toggle_last_answer`, `ipc.py`), and the overlay and tray
/// switch on them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// Payload: a state line (`listening`, `transcribing`, `» <question>`).
    Status,
    /// Payload `""`: an answer is starting, clear the overlay. Non-empty: the finished
    /// answer (or `heard nothing`, `no answer`, an error), which starts the hide timer.
    Answer,
    /// Payload: the next piece of the streaming answer.
    Append,
    /// Take the overlay down.
    Hide,
    /// Show the overlay empty so it can be dragged.
    MoveOverlay,
    /// Payload: `{"question": ..., "answer": ...}` as a JSON string, or `""` when there is
    /// no answer yet. With `"card"`, a card as in [`Card`](Self::Card), when it had one.
    ShowLast,
    /// The daemon is shutting down. Payload `user`: someone asked for all of gamehail to
    /// quit (`quit`), so a UI exits too. Payload `""`, or the stream just ending: the
    /// engine is going away and may come back, so a UI stays and reconnects.
    Quit,
    // The extra kinds: only on a stream that asked for them in `subscribe.events`.
    /// Payload `down`: a push-to-talk key went down and none was held; published before
    /// the `listening` status. Payload `up`: the last held key went up; published before
    /// whatever the release leads to, which may be nothing (a question dropped because one
    /// is already being answered has no other event).
    Key,
    /// The microphone level while a key is held, about 22 times a second: payload a
    /// decimal 0 to 1 (`0.137`), or `""` while the microphone has delivered nothing yet.
    /// Never published while nothing records. Lossy: a subscriber already
    /// [`LEVEL_BACKLOG`](crate::events::LEVEL_BACKLOG) events behind is skipped.
    Level,
    /// Something `status` reports has changed without an event of its own; the payload
    /// says what: `config` (a `reload` was applied), `muted`, `game`. Ask `status` again.
    /// `private` is for whatever shows answers to others: the current one turned out to be
    /// for the user alone, as the event's own mark says.
    Changed,
    /// The info card of the current answer: payload a [`Card`](crate::card::Card) as a JSON
    /// string, or `""` when the answer is about nothing that has one. Every question brings at
    /// least one, before its closing `answer`; until then the card before it stands. The same
    /// card (same `id`) may come again, filled in further, also after the answer has ended.
    Card,
}

impl EventKind {
    /// The kinds a subscriber has to ask for.
    pub const EXTRA: [Self; 4] = [Self::Key, Self::Level, Self::Changed, Self::Card];

    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Answer => "answer",
            Self::Append => "append",
            Self::Hide => "hide",
            Self::MoveOverlay => "move_overlay",
            Self::ShowLast => "show_last",
            Self::Quit => "quit",
            Self::Key => "key",
            Self::Level => "level",
            Self::Changed => "changed",
            Self::Card => "card",
        }
    }

    /// Whether only subscribers that asked get this kind.
    pub fn is_extra(self) -> bool {
        Self::EXTRA.contains(&self)
    }
}

/// One event: the `(kind, payload)` tuple of the Python queue, as
/// `{"kind": "append", "payload": "..."}` on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub kind: EventKind,
    pub payload: String,
    /// This is of an answer for the user's own eyes: nothing others can see may show it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    /// This is of an answer that is also spoken to the squad.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub squad: bool,
}

impl Event {
    pub fn new(kind: EventKind, payload: impl Into<String>) -> Self {
        Self {
            kind,
            payload: payload.into(),
            private: false,
            squad: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_survives_the_wire() {
        let ask = |route: Option<&str>, channels: Option<Vec<String>>| Command::Ask {
            text: "eta".to_owned(),
            route: route.map(str::to_owned),
            channels,
        };
        let mishears = json!({"Halsey": "Hull C", "\"q\"\n": "é"});
        let draft = Draft {
            game: "star-citizen".to_owned(),
            advanced: Map::from_iter([
                ("instructions".to_owned(), json!("I fly a \"Prospector\".")),
                ("mishears".to_owned(), mishears),
            ]),
        };
        for command in [
            Command::Press(Action::AskVoice),
            Command::Press(Action::AskScreen),
            Command::Release(Action::AskBroadcast),
            Command::Release(Action::Cancel),
            ask(None, None),
            ask(Some("ask_broadcast"), None),
            ask(None, Some(vec!["me".to_owned(), "squad".to_owned()])),
            Command::Cancel,
            Command::Reset,
            Command::Mute { on: true },
            Command::Mute { on: false },
            Command::MoveOverlay,
            Command::ShowLast,
            Command::OpenPage,
            Command::Status,
            Command::Subscribe(SubscribeOptions::default()),
            Command::Subscribe(SubscribeOptions {
                ui: Surface::Overlay,
                events: EventKind::EXTRA.to_vec(),
            }),
            Command::Subscribe(SubscribeOptions {
                ui: Surface::Tray,
                events: vec![EventKind::Changed],
            }),
            Command::StopSpeaking,
            Command::Unpin,
            Command::Reload,
            Command::Quit,
            Command::Devices,
            Command::MicTest(MicTest {
                device: "alsa_input.usb-mic".to_owned(),
                seconds: 2.5,
            }),
            Command::Say(Sample {
                sentences: vec!["This is Heart.".to_owned()],
                ..Sample::default()
            }),
            Command::Say(Sample {
                sentences: vec!["one".to_owned(), "two".to_owned()],
                target: "game_sink".to_owned(),
                app_name: "gamehail".to_owned(),
                volume: 0.8,
                voice: "/v/af_heart.kokoro".to_owned(),
                length_scale: Some(1.1),
                peak: Some(0.5),
            }),
            Command::StopSample,
            Command::Prompt(Draft::default()),
            Command::Prompt(draft.clone()),
            Command::Try {
                question: "where to".to_owned(),
                draft,
            },
            Command::StopTrying,
        ] {
            assert_eq!(Command::parse(&command.to_json().to_string()), Ok(command));
        }
    }

    #[test]
    fn the_phase_2_commands_have_these_exact_lines() {
        let parsed = |line: &str| Command::parse(line);
        assert_eq!(
            parsed(r#"{"cmd": "subscribe"}"#),
            Ok(Command::Subscribe(SubscribeOptions::default()))
        );
        assert_eq!(
            parsed(
                r#"{"cmd": "subscribe", "ui": "overlay", "events": ["level", "status", "later", "level", "key"]}"#
            ),
            Ok(Command::Subscribe(SubscribeOptions {
                ui: Surface::Overlay,
                events: vec![EventKind::Level, EventKind::Key],
            }))
        );
        assert_eq!(
            parsed(r#"{"cmd": "subscribe", "ui": "hud"}"#),
            Err(Reply::Error("unknown ui 'hud'".to_owned()))
        );
        assert_eq!(
            parsed(r#"{"cmd": "cancel", "speech_only": true}"#),
            Ok(Command::StopSpeaking)
        );
        assert_eq!(
            parsed(r#"{"cmd": "cancel", "speech_only": 0}"#),
            Ok(Command::Cancel)
        );
        assert_eq!(
            parsed(r#"{"cmd": "mic-test"}"#),
            Ok(Command::MicTest(MicTest {
                device: String::new(),
                seconds: 3.0
            }))
        );
        assert_eq!(
            parsed(r#"{"cmd": "mic-test", "device": "x", "seconds": 600}"#),
            Ok(Command::MicTest(MicTest {
                device: "x".to_owned(),
                seconds: 10.0
            }))
        );
        assert_eq!(
            parsed(r#"{"cmd": "say", "stop": true}"#),
            Ok(Command::StopSample)
        );
        assert_eq!(
            parsed(r#"{"cmd": "say", "sentences": [" "]}"#),
            Err(Reply::Error("empty text".to_owned()))
        );
        assert_eq!(
            parsed(r#"{"cmd": "say", "sentences": ["hi"], "volume": "loud"}"#),
            Err(Reply::Error("volume must be a number".to_owned()))
        );
        assert_eq!(
            parsed(r#"{"cmd": "try", "question": "  "}"#),
            Err(Reply::Error("empty text".to_owned()))
        );
        assert_eq!(
            parsed(r#"{"cmd": "try", "question": "x", "advanced": [1]}"#),
            Err(Reply::Error("advanced must be an object".to_owned()))
        );
    }

    #[test]
    fn the_phase_2_replies_have_these_exact_lines() {
        for (reply, line) in [
            (
                Reply::Reloaded(Reloaded {
                    restart: vec!["backend.mode".to_owned()],
                    warnings: vec![],
                }),
                r#"{"ok":true,"restart":["backend.mode"]}"#,
            ),
            (
                Reply::Reloaded(Reloaded {
                    restart: vec![],
                    warnings: vec!["pronounce: not a table, ignored".to_owned()],
                }),
                r#"{"ok":true,"restart":[],"warnings":["pronounce: not a table, ignored"]}"#,
            ),
            (
                Reply::Prompt(Box::new(PromptView {
                    game: "sc".to_owned(),
                    name: "SC".to_owned(),
                    parts: vec![PromptPart {
                        source: "built-in".to_owned(),
                        text: "Short.".to_owned(),
                    }],
                    notes: 2,
                    heard_by_others: vec!["squad".to_owned()],
                    warnings: vec![],
                })),
                r#"{"ok":true,"game":"sc","name":"SC","parts":[{"from":"built-in","text":"Short."}],"notes":2,"heard_by_others":["squad"],"warnings":[]}"#,
            ),
            (
                Reply::Tried(Box::new(Tried {
                    question: "q".to_owned(),
                    answer: "a".to_owned(),
                    lookups: vec![Lookup {
                        tool: "item".to_owned(),
                        args: json!({"name": "Hull C"}),
                    }],
                    files: vec!["routes.md".to_owned()],
                    seconds: 4.2,
                    warnings: vec![],
                })),
                r#"{"ok":true,"question":"q","answer":"a","lookups":[{"tool":"item","args":{"name":"Hull C"}}],"files":["routes.md"],"seconds":4.2,"warnings":[]}"#,
            ),
            (
                Reply::Devices(Devices {
                    inputs: vec![InputDevice {
                        id: "alsa_input.usb".to_owned(),
                        name: "Desk mic".to_owned(),
                    }],
                }),
                r#"{"ok":true,"inputs":[{"id":"alsa_input.usb","name":"Desk mic"}]}"#,
            ),
            (
                Reply::MicTested(MicResult {
                    peak: 0.5,
                    seconds: 3.0,
                    text: "hello".to_owned(),
                    failed: String::new(),
                }),
                r#"{"ok":true,"peak":0.5,"seconds":3.0,"text":"hello","failed":""}"#,
            ),
            (
                Reply::Sampled(SampleResult {
                    played: true,
                    stopped: false,
                }),
                r#"{"ok":true,"played":true,"stopped":false}"#,
            ),
            (
                Reply::Error(UNSUPPORTED.to_owned()),
                r#"{"ok":false,"error":"not supported yet"}"#,
            ),
        ] {
            assert_eq!(reply.to_line(), line);
        }
    }

    #[test]
    fn a_status_from_the_python_daemon_still_reads() {
        let line = r#"{"ok": true, "state": "idle", "game": "", "game_name": "", "busy": false,
            "recording": false, "muted": false, "profile": "default", "backend": "persistent",
            "model": "sonnet", "question": "", "answer": "", "pinned": false,
            "channels": ["me"], "routes": {"ask_voice": ["me"]}}"#;
        let status: Status = serde_json::from_str(line).unwrap();
        assert_eq!((status.protocol, status.key_held), (0, false));
        assert_eq!((status.engine.as_str(), status.config.as_str()), ("", ""));
    }

    #[test]
    fn events_have_the_python_queue_names() {
        for (kind, name) in [
            (EventKind::Status, "status"),
            (EventKind::Answer, "answer"),
            (EventKind::Append, "append"),
            (EventKind::Hide, "hide"),
            (EventKind::MoveOverlay, "move_overlay"),
            (EventKind::ShowLast, "show_last"),
            (EventKind::Quit, "quit"),
            (EventKind::Key, "key"),
            (EventKind::Level, "level"),
            (EventKind::Changed, "changed"),
            (EventKind::Card, "card"),
        ] {
            assert_eq!(kind.as_str(), name);
            assert_eq!(
                serde_json::to_string(&Event::new(kind, "x")).unwrap(),
                format!(r#"{{"kind":"{name}","payload":"x"}}"#)
            );
        }
        let private = Event {
            private: true,
            ..Event::new(EventKind::Append, "x")
        };
        let line = r#"{"kind":"append","payload":"x","private":true}"#;
        assert_eq!(serde_json::to_string(&private).unwrap(), line);
        assert_eq!(serde_json::from_str::<Event>(line).unwrap(), private);
    }
}

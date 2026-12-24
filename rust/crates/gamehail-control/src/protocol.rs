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
//! New in the Rust daemon, and the only addition:
//!
//! ```text
//! {"cmd": "subscribe"}   -> {"ok": true, "subscribed": true, ...Status}
//!                           then one {"kind": "...", "payload": "..."} per line, until the
//!                           client closes the connection
//! ```
//!
//! The deck plugin (`dev.gamehail.sdPlugin/ghdeck/client.py`) opens a connection per
//! command, reads exactly one line and closes. That must keep working unmodified: every
//! command but `subscribe` gets exactly one reply line, and a connection may also send
//! several commands in a row.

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
    Subscribe,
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
            Some("cancel") => Self::Cancel,
            Some("reset") => Self::Reset,
            Some("mute") => Self::Mute {
                on: msg.get("on").is_none_or(truthy),
            },
            Some("move-overlay") => Self::MoveOverlay,
            Some("show-last") => Self::ShowLast,
            Some("open-page") => Self::OpenPage,
            Some("status") => Self::Status,
            Some("subscribe") => Self::Subscribe,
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
            Self::Subscribe => json!({"cmd": "subscribe"}),
        }
    }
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
}

/// `show-last`: what toggling the pinned answer did (`Pipeline.toggle_last_answer`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShowLast {
    pub pinned: bool,
    pub has_answer: bool,
    /// `pinned`, `hidden`, `no answer yet` or `shown in the tray`.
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
    /// `{"ok": true, "subscribed": true, ...Status}`: the first line of an event stream.
    Subscribed(Box<Status>),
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
            Self::Subscribed(status) => {
                let mut fields = json!({"subscribed": true});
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
    /// no answer yet.
    ShowLast,
    /// The daemon is shutting down.
    Quit,
}

/// One event: the `(kind, payload)` tuple of the Python queue, as
/// `{"kind": "append", "payload": "..."}` on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub kind: EventKind,
    pub payload: String,
}

impl Event {
    pub fn new(kind: EventKind, payload: impl Into<String>) -> Self {
        Self {
            kind,
            payload: payload.into(),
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
            Command::Subscribe,
        ] {
            assert_eq!(Command::parse(&command.to_json().to_string()), Ok(command));
        }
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
        ] {
            assert_eq!(
                serde_json::to_string(&Event::new(kind, "x")).unwrap(),
                format!(r#"{{"kind":"{name}","payload":"x"}}"#)
            );
        }
    }
}

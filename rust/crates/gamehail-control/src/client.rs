//! The client side of the control socket (`ipc.send`, `gamehail ctl`, and in phase 2 the
//! Python UI's Rust-side twin for tests).

use std::{
    io::{self, BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

use serde_json::Value;

use crate::protocol::{Command, Event, EventKind, Status, SubscribeOptions, truthy};

/// Why a command got no usable reply.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Nothing is listening. `gamehail ctl` prints
    /// `no running gamehail on the control socket: <reason>` and exits 1.
    #[error("{path}: {source}")]
    NotRunning { path: PathBuf, source: io::Error },
    /// The daemon closed the connection without a reply line.
    #[error("no reply")]
    NoReply,
    /// `subscribe` was answered with an error, for example by the Python daemon, which
    /// does not know the command.
    #[error("{0}")]
    Refused(String),
    #[error("bad reply: {0}")]
    BadReply(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Send one command and return its reply object. `timeout` applies to connect, write and
/// read in turn; Python's default is 30 s (`ctl`) and the deck plugin's 20 s.
pub fn send(command: &Command, path: &Path, timeout: Duration) -> Result<Value, ClientError> {
    request(command, path, timeout).map(|(reply, _)| reply)
}

/// What `gamehail ctl` prints without `--json` and its exit code: the reply's `error`, else
/// its `state`, else its `url`, else `ok`; 0 when `ok` is true, 1 otherwise.
pub fn summarise(reply: &Value) -> (String, i32) {
    let shown = ["error", "state", "url"]
        .into_iter()
        .filter_map(|key| reply.get(key))
        .find(|value| truthy(value))
        .map_or_else(
            || "ok".to_owned(),
            |value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            },
        );
    let ok = reply.get("ok").is_some_and(truthy);
    (shown, i32::from(!ok))
}

/// An open event stream.
pub struct EventStream {
    /// The daemon's state at the moment of subscribing.
    pub status: Status,
    /// The extra kinds the daemon granted, of those asked for.
    pub events: Vec<EventKind>,
    reader: BufReader<UnixStream>,
}

impl EventStream {
    /// The next event, waiting as long as it takes; `Ok(None)` when the daemon closed the
    /// stream.
    pub fn next_event(&mut self) -> Result<Option<Event>, ClientError> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(&line)?))
    }
}

/// Connect and subscribe to the seven kinds of the Python queue. Blocks only for the first
/// line.
pub fn subscribe(path: &Path, timeout: Duration) -> Result<EventStream, ClientError> {
    subscribe_with(&SubscribeOptions::default(), path, timeout)
}

/// Connect and subscribe as a UI, or for extra kinds. A daemon that predates an extra kind
/// leaves it out of [`EventStream::events`].
pub fn subscribe_with(
    options: &SubscribeOptions,
    path: &Path,
    timeout: Duration,
) -> Result<EventStream, ClientError> {
    let (reply, reader) = request(&Command::Subscribe(options.clone()), path, timeout)?;
    if !reply.get("ok").is_some_and(truthy) {
        return Err(ClientError::Refused(summarise(&reply).0));
    }
    reader.get_ref().set_read_timeout(None)?;
    let events = match reply.get("events") {
        Some(granted) => serde_json::from_value(granted.clone())?,
        None => Vec::new(),
    };
    Ok(EventStream {
        status: serde_json::from_value(reply)?,
        events,
        reader,
    })
}

fn request(
    command: &Command,
    path: &Path,
    timeout: Duration,
) -> Result<(Value, BufReader<UnixStream>), ClientError> {
    // The OS rejects a zero timeout.
    let timeout = timeout.max(Duration::from_millis(1));
    let mut stream = connect_timeout(path, timeout).map_err(|source| ClientError::NotRunning {
        path: path.to_path_buf(),
        source,
    })?;
    stream.set_write_timeout(Some(timeout))?;
    stream.set_read_timeout(Some(timeout))?;
    stream
        .write_all(format!("{}\n", command.to_json()).as_bytes())
        .map_err(timed_out)?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).map_err(timed_out)? == 0 {
        return Err(ClientError::NoReply);
    }
    Ok((serde_json::from_str(&line)?, reader))
}

/// A socket timeout surfaces as `EAGAIN`, "Resource temporarily unavailable".
fn timed_out(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::WouldBlock {
        io::Error::new(io::ErrorKind::TimedOut, "timed out")
    } else {
        error
    }
}

/// Connect, giving up after `timeout`. A Unix `connect` only blocks when the listener's
/// queue is full, that is when the daemon is stuck; std has no timeout for it, so it runs on
/// a thread that is left behind if it does not return.
pub(crate) fn connect_timeout(path: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let (tx, rx) = mpsc::channel();
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .name("ipc-connect".to_owned())
        .spawn(move || tx.send(UnixStream::connect(path)))?;
    rx.recv_timeout(timeout)
        .unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "timed out")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ctl_prints_the_error_then_the_state_then_the_link() {
        for (reply, want) in [
            (
                json!({"ok": false, "error": "empty text"}),
                ("empty text", 1),
            ),
            (json!({"ok": true, "state": "pinned"}), ("pinned", 0)),
            (json!({"ok": true, "url": "https://x/"}), ("https://x/", 0)),
            (json!({"ok": true, "state": ""}), ("ok", 0)),
        ] {
            assert_eq!(summarise(&reply), (want.0.to_owned(), want.1));
        }
    }
}

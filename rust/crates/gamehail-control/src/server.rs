//! The control socket server (`ipc.ControlServer`).
//!
//! Thread per connection, blocking IO, no async runtime: a handful of local clients send a
//! few lines a minute. The server knows nothing about audio or `claude`; it parses a line,
//! calls the [`Engine`], writes the reply.

use std::{
    any::Any,
    fs,
    io::{self, BufRead, BufReader, Write},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use log::{debug, error, info};

use crate::{
    client::connect_timeout,
    events::EventBus,
    protocol::{Action, Command, LabPage, Reply, ShowLast, Status},
};

/// How long a daemon already on the socket has to accept a connection.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// A client that stops reading is cut off after this long, rather than holding a thread
/// (and, for `subscribe`, hiding that it fell behind).
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How soon a quiet event stream notices that the server is closing.
const STREAM_POLL: Duration = Duration::from_millis(500);

/// What the socket drives. Implemented by the pipeline in `gamehaild`; a recording fake in
/// tests (the Python tests use `StubPipeline` the same way).
///
/// Every method is called from a connection thread and must return promptly, except
/// [`ask`](Engine::ask), which the server calls on its own worker thread.
pub trait Engine: Send + Sync + 'static {
    /// Key down or up (`Pipeline.trigger`). `Action::Cancel` acts on `pressed` only.
    fn trigger(&self, action: Action, pressed: bool);

    /// The channel names an answer to this route is spoken on; `["me"]` for an unknown
    /// route (`Pipeline.route_for`).
    fn route_for(&self, route: &str) -> Vec<String>;

    /// Answer a typed question, streaming to speech and events. Blocks until the answer is
    /// complete (`Pipeline.ask`).
    fn ask(&self, text: &str, channels: &[String]);

    /// Drop the warm session and re-warm in the background (`Pipeline.reset_backend`).
    fn reset(&self);

    /// Switch speech off or on; muting also cancels speech in flight.
    fn set_muted(&self, muted: bool);

    /// Pin the last finished answer, or take it down (`Pipeline.toggle_last_answer`).
    fn toggle_last_answer(&self) -> ShowLast;

    /// Publish `move_overlay`, which has the UI show the overlay so it can be dragged. The
    /// move box replaces a pinned answer, so this also ends the pin: the next
    /// [`toggle_last_answer`](Engine::toggle_last_answer) shows the answer again.
    fn move_overlay(&self);

    /// Open the lab page for what was just asked about (`Pipeline.open_page`). The error
    /// says, in words, why there is nothing to open.
    ///
    /// Has a default because the page lookup (`lab.py`) is not ported: until an engine
    /// implements it, the key gets this answer.
    fn open_page(&self) -> Result<LabPage, String> {
        Err("this daemon cannot open lab pages yet".to_owned())
    }

    fn status(&self) -> Status;
}

/// Why the socket could not be served.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// A live daemon answered on the path. Python: `another gamehail is listening on <path>`.
    #[error("another gamehail is listening on {0}")]
    AlreadyRunning(PathBuf),
    #[error("control socket {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

/// A bound, serving control socket. Dropping it stops the accept loop and removes the
/// socket file; connections already open end when their client closes them.
pub struct ControlServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    /// The listening socket again, as a stream: std can only shut down a stream, and that
    /// is what wakes the thread blocked in `accept`.
    listener: UnixStream,
    /// Device and inode of the socket file this server created.
    bound: (u64, u64),
    accept: Option<JoinHandle<()>>,
}

impl ControlServer {
    /// Bind `path` and start serving.
    ///
    /// - A socket file that nothing answers on (a killed daemon's leftover) is removed
    ///   first; one that a live process holds, even one too busy to accept within 0.5 s, is
    ///   [`ServerError::AlreadyRunning`]. A file that is not a socket is left alone and is
    ///   an error.
    /// - The parent directory is created; the socket is mode `0600`.
    /// - `subscribe` streams from `bus`. Everything else goes to `engine`, which is the
    ///   only publisher: the server never puts an event on `bus` itself.
    pub fn start(path: &Path, engine: Arc<dyn Engine>, bus: EventBus) -> Result<Self, ServerError> {
        remove_stale(path)?;
        Self::bind(path, engine, bus).map_err(|source| ServerError::Io {
            path: path.to_path_buf(),
            source,
        })
    }

    fn bind(path: &Path, engine: Arc<dyn Engine>, bus: EventBus) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let bound = identity(path)?;
        let stop = Arc::new(AtomicBool::new(false));
        let handle = UnixStream::from(OwnedFd::from(listener.try_clone()?));
        let accept = thread::Builder::new().name("ipc".to_owned()).spawn({
            let stop = Arc::clone(&stop);
            move || accept_loop(&listener, &engine, &bus, &stop)
        })?;
        info!("control socket at {}", path.display());
        Ok(Self {
            path: path.to_path_buf(),
            stop,
            listener: handle,
            bound,
            accept: Some(accept),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop accepting and remove the socket file. Only a server that bound the socket
    /// removes it: a second daemon that failed with `AlreadyRunning` never held a
    /// `ControlServer`, so it cannot delete the live one's socket on its way out.
    pub fn close(self) {}
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        match self.listener.shutdown(Shutdown::Both) {
            Ok(()) => {
                if let Some(accept) = self.accept.take() {
                    let _ = accept.join();
                }
            }
            // Joining would hang; the thread ends with the process.
            Err(e) => error!("control socket did not shut down: {e}"),
        }
        // Someone may have deleted our file and bound their own.
        if identity(&self.path).is_ok_and(|now| now == self.bound) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn identity(path: &Path) -> io::Result<(u64, u64)> {
    fs::symlink_metadata(path).map(|m| (m.dev(), m.ino()))
}

/// Clear a dead daemon's socket out of the way, or say why `path` cannot be used.
fn remove_stale(path: &Path) -> Result<(), ServerError> {
    let failed = |source| ServerError::Io {
        path: path.to_path_buf(),
        source,
    };
    match fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(failed(e)),
        Ok(found) if !found.file_type().is_socket() => {
            return Err(failed(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "exists and is not a socket",
            )));
        }
        Ok(_) => {}
    }
    match connect_timeout(path, PROBE_TIMEOUT).map_err(|e| (e.kind(), e)) {
        Ok(_) | Err((io::ErrorKind::TimedOut, _)) => {
            Err(ServerError::AlreadyRunning(path.to_path_buf()))
        }
        Err((io::ErrorKind::NotFound, _)) => Ok(()),
        Err((io::ErrorKind::ConnectionRefused, _)) => fs::remove_file(path).map_err(failed),
        Err((_, e)) => Err(failed(e)),
    }
}

fn accept_loop(
    listener: &UnixListener,
    engine: &Arc<dyn Engine>,
    bus: &EventBus,
    stop: &Arc<AtomicBool>,
) {
    loop {
        let accepted = listener.accept();
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let spawned = accepted.and_then(|(stream, _)| {
            let (engine, bus, stop) = (Arc::clone(engine), bus.clone(), Arc::clone(stop));
            thread::Builder::new()
                .name("ipc-client".to_owned())
                .spawn(move || {
                    if let Err(e) = serve_client(&stream, &engine, &bus, &stop) {
                        debug!("control client gone: {e}");
                    }
                })
        });
        if let Err(e) = spawned {
            // Out of file descriptors or threads: wait for some to come back.
            error!("control socket: {e}");
            thread::sleep(Duration::from_millis(200));
        }
    }
}

/// One connection: a reply line per command line, until the client closes it.
fn serve_client(
    stream: &UnixStream,
    engine: &Arc<dyn Engine>,
    bus: &EventBus,
    stop: &AtomicBool,
) -> io::Result<()> {
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut reader = BufReader::new(stream);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        if reader.read_until(b'\n', &mut raw)? == 0 {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let reply = match Command::parse(line) {
            Ok(Command::Subscribe) => return stream_events(stream, engine, bus, stop),
            Ok(command) => handle(command, engine),
            Err(reply) => reply,
        };
        send_line(stream, reply.to_line())?;
    }
}

/// The rest of a connection that sent `subscribe`.
fn stream_events(
    stream: &UnixStream,
    engine: &Arc<dyn Engine>,
    bus: &EventBus,
    stop: &AtomicBool,
) -> io::Result<()> {
    // Before the snapshot: an event in between is seen twice, not lost.
    let events = bus.subscribe();
    let reply = guarded(|| Reply::Subscribed(Box::new(engine.status())));
    send_line(stream, reply.to_line())?;
    if matches!(reply, Reply::Error(_)) {
        return Ok(());
    }
    // Nothing is read from here on, so a client may close its sending side and listen.
    while let Ok(event) = events.recv_timeout(STREAM_POLL) {
        match event {
            Some(event) => send_line(stream, serde_json::to_string(&event)?)?,
            None if stop.load(Ordering::Relaxed) => break,
            None => {}
        }
    }
    Ok(())
}

fn send_line(mut stream: &UnixStream, mut line: String) -> io::Result<()> {
    line.push('\n');
    stream.write_all(line.as_bytes())
}

/// Run one command against the engine and build its reply (`ControlServer.handle`).
///
/// A panic inside the engine is caught and becomes `{"ok": false, "error": ...}`: a bad
/// command must not kill the daemon. `Command::Ask` is answered immediately and the
/// question runs on a new `ipc-ask` thread, so the caller's key is not held open for it.
/// `Command::Subscribe` is handled by the connection loop; here it is an error.
pub fn handle(command: Command, engine: &Arc<dyn Engine>) -> Reply {
    guarded(|| match command {
        Command::Press(action) | Command::Release(action) => {
            let pressed = matches!(command, Command::Press(_));
            engine.trigger(action, pressed);
            Reply::Key { action, pressed }
        }
        Command::Ask {
            text,
            route,
            channels,
        } => {
            let channels = channels.filter(|c| !c.is_empty()).unwrap_or_else(|| {
                engine.route_for(route.as_deref().unwrap_or(Action::AskVoice.as_str()))
            });
            let spawned = thread::Builder::new().name("ipc-ask".to_owned()).spawn({
                let (engine, text, channels) = (Arc::clone(engine), text.clone(), channels.clone());
                move || engine.ask(&text, &channels)
            });
            match spawned {
                Ok(_) => Reply::Asked { text, channels },
                Err(e) => Reply::Error(e.to_string()),
            }
        }
        Command::Cancel => {
            engine.trigger(Action::Cancel, true);
            Reply::Ok
        }
        Command::Reset => {
            engine.reset();
            Reply::Ok
        }
        Command::Mute { on } => {
            engine.set_muted(on);
            Reply::Muted { muted: on }
        }
        Command::MoveOverlay => {
            engine.move_overlay();
            Reply::Ok
        }
        Command::ShowLast => Reply::ShowLast(engine.toggle_last_answer()),
        Command::OpenPage => match engine.open_page() {
            Ok(page) => Reply::Page(page),
            Err(reason) => Reply::Error(reason),
        },
        Command::Status => Reply::Status(Box::new(engine.status())),
        Command::Subscribe => Reply::Error("subscribe needs its own connection".to_owned()),
    })
}

/// Turn a panic in `run` into an error reply.
fn guarded(run: impl FnOnce() -> Reply) -> Reply {
    catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|panic| {
        let message = panic_message(panic.as_ref());
        error!("control command failed: {message}");
        Reply::Error(message)
    })
}

fn panic_message(panic: &(dyn Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "internal error".to_owned())
}

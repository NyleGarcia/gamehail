//! The control socket server (`ipc.ControlServer`).
//!
//! Thread per connection, blocking IO, no async runtime: a handful of local clients send a
//! few lines a minute. The server knows nothing about audio or `claude`; it parses a line,
//! calls the [`Engine`], writes the reply.

use std::{
    any::Any,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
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
    protocol::{
        Action, Command, Devices, Draft, Event, EventKind, LabPage, MicResult, MicTest, PromptView,
        Reloaded, Reply, Sample, SampleResult, ShowLast, Status, SubscribeOptions, Surface, Tried,
        UNSUPPORTED,
    },
};

/// How long a daemon already on the socket has to accept a connection.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// A client that stops reading is cut off after this long, rather than holding a thread
/// (and, for `subscribe`, hiding that it fell behind).
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How soon a quiet event stream notices that the server is closing, or its UI gone.
const STREAM_POLL: Duration = Duration::from_millis(500);
/// How long a look at whether a UI has hung up may wait.
const HANGUP_PROBE: Duration = Duration::from_millis(1);

/// What the socket drives. Implemented by the pipeline in `gamehaild`; a recording fake in
/// tests (the Python tests use `StubPipeline` the same way).
///
/// Every method is called from a connection thread and must return promptly, except
/// [`ask`](Engine::ask), which the server calls on its own worker thread, and
/// [`mic_test`](Engine::mic_test), [`say`](Engine::say) and
/// [`try_question`](Engine::try_question), which hold their own connection until they are done.
///
/// The phase 2 methods have defaults that fail with [`UNSUPPORTED`], so an engine that
/// has not got to one yet still answers the command by name.
pub trait Engine: Send + Sync + 'static {
    /// Key down or up (`Pipeline.trigger`). `Action::Cancel` acts on `pressed` only.
    fn trigger(&self, action: Action, pressed: bool);

    /// The channel names an answer to this route is spoken on; `["me"]` for an unknown
    /// route (`Pipeline.route_for`).
    fn route_for(&self, route: &str) -> Vec<String>;

    /// Answer a typed question, streaming to speech and events. Blocks until the answer is
    /// complete (`Pipeline.ask`). A preset key speaks no question, so the first event is the
    /// status `» <question>`, which shows which one is being answered.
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
    fn open_page(&self) -> Result<LabPage, String> {
        unsupported()
    }

    fn status(&self) -> Status;

    /// The `card` event a new subscriber to that kind starts with: the card that is up.
    fn card(&self) -> Option<Event> {
        None
    }

    // -- phase 2: what a detached UI needs --------------------------------------------

    /// Stop speaking and leave the overlay and the state alone (`speaker.cancel()`, the
    /// tray's "Stop speaking"). `cancel` also hides the overlay.
    fn stop_speaking(&self) -> Result<(), String> {
        unsupported()
    }

    /// Take a pinned answer down everywhere; nothing when none is up. What a UI sends when
    /// the user has right-clicked its overlay away.
    fn unpin(&self) -> Result<(), String> {
        unsupported()
    }

    /// Read the config files again (same file, same profile, the same command-line
    /// overrides on top) and apply what can change live: channels, routes, voices, speed
    /// and peak, `tts.enabled`, the microphone, screenshots, the game override (switching
    /// module if it now resolves to another), and the model and effort for the next
    /// session. Then publish `changed` `config`.
    ///
    /// A file that does not load is the error, and the engine keeps what it has.
    fn reload(&self) -> Result<Reloaded, String> {
        unsupported()
    }

    /// Publish `quit` `user` and begin the shutdown a SIGTERM begins. Returns at once; the
    /// reply is written before the socket closes.
    fn quit(&self) -> Result<(), String> {
        unsupported()
    }

    /// The microphones this engine can record from.
    fn devices(&self) -> Result<Devices, String> {
        unsupported()
    }

    /// Record `test.seconds` from `test.device` with a recorder of its own (a key pressed
    /// meanwhile records as usual), then transcribe with the loaded model. Blocks for the
    /// recording and the transcription. One at a time: a second is refused with
    /// `a microphone test is already running`. A device that cannot be opened is the
    /// error `could not open this microphone: ...`.
    fn mic_test(&self, test: &MicTest) -> Result<MicResult, String> {
        let _ = test;
        unsupported()
    }

    /// Speak a sample and return when it has ended. A newer sample, or
    /// [`stop_sample`](Engine::stop_sample), ends it early. Apart from the answer queue: it
    /// neither waits for an answer being spoken nor cancels one. The error says why
    /// nothing can be spoken (`no voice is installed`, a voice file that is not there).
    fn say(&self, sample: &Sample) -> Result<SampleResult, String> {
        let _ = sample;
        unsupported()
    }

    /// End the sample that is playing, if any.
    fn stop_sample(&self) -> Result<(), String> {
        unsupported()
    }

    /// The prompt as it is used, or would be with these settings.
    fn prompt(&self, draft: &Draft) -> Result<PromptView, String> {
        let _ = draft;
        unsupported()
    }

    /// Answer a question with these settings in a conversation of its own: no speech, no
    /// events, and nothing the engine remembers. One at a time, and bounded in time. Asks
    /// `left` now and then whether the client has gone, and gives up if so.
    fn try_question(
        &self,
        question: &str,
        draft: &Draft,
        left: &dyn Fn() -> bool,
    ) -> Result<Tried, String> {
        let _ = (question, draft, left);
        unsupported()
    }

    /// End the question being tried, if any.
    fn stop_trying(&self) -> Result<(), String> {
        unsupported()
    }
}

fn unsupported<T>() -> Result<T, String> {
    Err(UNSUPPORTED.to_owned())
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
            Ok(Command::Subscribe(options)) => {
                return stream_events(stream, engine, bus, stop, &options);
            }
            Ok(command @ Command::Try { .. }) => {
                // As with a UI's stream: the end of its sending side is the client leaving.
                stream.set_read_timeout(Some(HANGUP_PROBE))?;
                let reply = answer(command, engine, &|| hung_up(stream));
                stream.set_read_timeout(None)?;
                reply
            }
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
    options: &SubscribeOptions,
) -> io::Result<()> {
    // Before the snapshot: an event in between is seen twice, not lost.
    let events = bus.subscribe_with(options);
    let reply = guarded(|| Reply::Subscribed {
        status: Box::new(engine.status()),
        events: options.events.clone(),
    });
    send_line(stream, reply.to_line())?;
    if matches!(reply, Reply::Error(_)) {
        return Ok(());
    }
    if options.events.contains(&EventKind::Card)
        && let Some(card) = engine.card()
    {
        send_line(stream, serde_json::to_string(&card)?)?;
    }
    // Nothing is read from an observer from here on, so it may close its sending side and
    // listen. A UI counts as a surface while it is subscribed, so its hanging up has to be
    // noticed without waiting for an event to fail on: it must keep its sending side open.
    let is_ui = options.ui != Surface::None;
    if is_ui {
        stream.set_read_timeout(Some(HANGUP_PROBE))?;
    }
    while let Ok(event) = events.recv_timeout(STREAM_POLL) {
        match event {
            Some(event) => send_line(stream, serde_json::to_string(&event)?)?,
            None if stop.load(Ordering::Relaxed) => break,
            None if is_ui && hung_up(stream) => break,
            None => {}
        }
    }
    Ok(())
}

/// Whether the client has closed the connection. Anything it sent after `subscribe` is
/// read and dropped.
fn hung_up(mut stream: &UnixStream) -> bool {
    let mut scratch = [0u8; 256];
    loop {
        match stream.read(&mut scratch) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                return !matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                );
            }
        }
    }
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
/// `Command::MicTest`, `Command::Say` and `Command::Try` are answered when the engine is done,
/// which is seconds later: the connection thread is theirs for that long.
pub fn handle(command: Command, engine: &Arc<dyn Engine>) -> Reply {
    answer(command, engine, &|| false)
}

fn answer(command: Command, engine: &Arc<dyn Engine>, left: &dyn Fn() -> bool) -> Reply {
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
        Command::Subscribe(_) => Reply::Error("subscribe needs its own connection".to_owned()),
        Command::StopSpeaking => done(engine.stop_speaking()),
        Command::Unpin => done(engine.unpin()),
        Command::Quit => done(engine.quit()),
        Command::StopSample => done(engine.stop_sample()),
        Command::Reload => engine.reload().map_or_else(Reply::Error, Reply::Reloaded),
        Command::Devices => engine.devices().map_or_else(Reply::Error, Reply::Devices),
        Command::MicTest(test) => engine
            .mic_test(&test)
            .map_or_else(Reply::Error, Reply::MicTested),
        Command::Say(sample) => engine
            .say(&sample)
            .map_or_else(Reply::Error, Reply::Sampled),
        Command::Prompt(draft) => engine
            .prompt(&draft)
            .map_or_else(Reply::Error, |view| Reply::Prompt(Box::new(view))),
        Command::Try { question, draft } => engine
            .try_question(&question, &draft, left)
            .map_or_else(Reply::Error, |tried| Reply::Tried(Box::new(tried))),
        Command::StopTrying => done(engine.stop_trying()),
    })
}

fn done(result: Result<(), String>) -> Reply {
    result.map_or_else(Reply::Error, |()| Reply::Ok)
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

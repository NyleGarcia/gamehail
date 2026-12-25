//! The answer box and the info card as pages for a streaming program (`docs/cards.md`):
//! `/answer`, `/card` and `/all` on 127.0.0.1, kept up to date over `/events` (server-sent
//! events). Off unless `[obs] enabled`.
//!
//! What may be seen on a stream is decided here and not in the page: [`Stage`] follows the
//! pipeline's events and holds the one thing that is up. A page gets that as a whole, each
//! time it changes, so one that is slow or was away has nothing to catch up on.
//!
//! Any web page open in a browser on this machine can send requests to 127.0.0.1. None can
//! read an answer: a request has to name this server as its host (which a rebound DNS name
//! does not), one sent by another site is refused, and no reply allows cross-origin reading or
//! framing. Requests change nothing: there is only GET, for four paths.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    os::fd::OwnedFd,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use gamehail_control::{
    config::ObsConfig,
    events::{EventBus, Subscription},
    protocol::{Event, EventKind, SubscribeOptions},
};
use log::{debug, info, warn};
use serde_json::{Value, json};

use crate::lock;

/// The page, for all three paths; what it shows goes by its path.
const PAGE: &str = include_str!("../assets/obs.html");
/// Connections served at once. OBS holds one per source.
const CLIENTS: usize = 24;
/// A request's lines, at most.
const REQUEST_BYTES: u64 = 16 << 10;
/// For a request to arrive, and for a client to take what it is sent.
const PATIENCE: Duration = Duration::from_secs(5);
/// A quiet stream says something this often, or a client that is gone would never be noticed.
const KEEPALIVE: Duration = Duration::from_secs(20);
/// At most this often to one client: a streaming answer grows many times a second.
const PACE: Duration = Duration::from_millis(60);
/// How soon the follower notices that the server is closing.
const POLL: Duration = Duration::from_millis(500);

// -- what is up ------------------------------------------------------------------------

/// What a page shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub question: String,
    /// So far, while not `done`.
    pub answer: String,
    pub done: bool,
    /// Stays until it is taken down (Show Last Answer).
    pub pinned: bool,
    /// The card as it was published.
    pub card: Option<Value>,
    /// When the answer last grew; how long it stays counts from here.
    since: Instant,
}

/// How far the question being answered has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// None is, or what comes of it is not to be seen.
    Off,
    /// A recording is being transcribed.
    Hearing,
    /// Dismissed before it was even understood.
    Misheard,
    /// Asked, no answer yet.
    Asked,
    Answering,
}

/// Follows the events and says what is up. See the module docs.
///
/// The question is shown with the first words of its answer and not before: that leaves the
/// seconds in between to see on the overlay that it was misheard, and cancel.
#[derive(Debug)]
pub struct Stage {
    squad_only: bool,
    phase: Phase,
    /// The question being answered, its answer so far and its card. Another one may be up
    /// meanwhile: the last one, or a pinned one.
    question: String,
    answer: String,
    card: Option<Value>,
    pub scene: Option<Scene>,
}

impl Stage {
    pub fn new(squad_only: bool) -> Self {
        Self {
            squad_only,
            phase: Phase::Off,
            question: String::new(),
            answer: String::new(),
            card: None,
            scene: None,
        }
    }

    fn clear(&mut self) {
        self.scene = None;
        self.card = None;
        self.phase = Phase::Off;
    }

    /// Take in one event.
    pub fn follow(&mut self, event: &Event) {
        if event.private {
            // Whatever is up may be of the same answer, from before it was known.
            return self.clear();
        }
        let seen = event.squad || !self.squad_only;
        let payload = event.payload.as_str();
        match event.kind {
            EventKind::Status => {
                if self.scene.as_ref().is_some_and(|scene| scene.pinned) {
                    self.scene = None;
                }
                if payload == "transcribing" {
                    self.phase = Phase::Hearing;
                } else if let Some(question) = payload.strip_prefix("» ") {
                    if self.phase == Phase::Misheard || !seen {
                        self.phase = Phase::Off;
                    } else {
                        self.phase = Phase::Asked;
                        self.question = question.to_owned();
                        self.answer.clear();
                        self.card = None;
                    }
                }
            }
            EventKind::Append if self.running() => self.grow(payload),
            EventKind::Answer if payload.is_empty() || !self.running() => {
                // Beginning; or "heard nothing", a notice for the user alone.
                if !payload.is_empty() {
                    self.phase = Phase::Off;
                }
            }
            EventKind::Answer => {
                // "no answer" has nothing before it.
                if self.phase == Phase::Asked {
                    self.scene = None;
                } else {
                    payload.clone_into(&mut self.answer);
                    self.put_up(true);
                }
                self.phase = Phase::Off;
            }
            EventKind::Card => self.take_card(payload),
            EventKind::Hide => {
                let unpinned = self.scene.as_ref().is_some_and(|scene| scene.pinned);
                self.scene = None;
                if unpinned {
                    return; // which says nothing about a question that is running
                }
                self.card = None;
                self.phase = match self.phase {
                    Phase::Hearing | Phase::Misheard => Phase::Misheard,
                    _ => Phase::Off,
                };
            }
            EventKind::ShowLast if seen => {
                let Ok(last) = serde_json::from_str::<Value>(payload) else {
                    return; // no answer yet
                };
                let text = |name: &str| last[name].as_str().unwrap_or_default().to_owned();
                if !is_failure(&text("answer")) {
                    self.scene = Some(Scene {
                        question: text("question"),
                        answer: text("answer"),
                        done: true,
                        pinned: true,
                        card: Some(last["card"].clone()).filter(Value::is_object),
                        since: Instant::now(),
                    });
                }
            }
            EventKind::Quit => self.clear(),
            EventKind::MoveOverlay if self.scene.as_ref().is_some_and(|s| s.pinned) => {
                self.scene = None;
            }
            _ => {}
        }
    }

    /// Nothing holds a pinned answer up (no overlay is attached that could be asked to take it
    /// down again), so it stays as long as any other.
    fn unpin(&mut self) {
        if let Some(scene) = self.scene.as_mut().filter(|scene| scene.pinned) {
            scene.pinned = false;
            scene.since = Instant::now();
        }
    }

    fn running(&self) -> bool {
        matches!(self.phase, Phase::Asked | Phase::Answering)
    }

    fn grow(&mut self, text: &str) {
        if self.phase == Phase::Asked {
            if is_failure(text) {
                return self.clear();
            }
            self.phase = Phase::Answering;
        }
        self.answer.push_str(text);
        self.put_up(false);
    }

    fn put_up(&mut self, done: bool) {
        self.scene = Some(Scene {
            question: self.question.clone(),
            answer: self.answer.clone(),
            done,
            pinned: false,
            card: self.card.clone(),
            since: Instant::now(),
        });
    }

    fn take_card(&mut self, payload: &str) {
        let card: Option<Value> = serde_json::from_str(payload).ok();
        let id = |card: &Option<Value>| card.as_ref().map(|card| card["id"].clone());
        if let Some(scene) = &mut self.scene {
            // The one that is up, filled in; also after its answer has ended.
            let same = card.is_some() && id(&scene.card) == id(&card);
            if same || (self.phase == Phase::Answering && !scene.pinned) {
                scene.card.clone_from(&card);
            }
        }
        if self.running() {
            self.card = card;
        }
    }
}

/// The engine's own words in place of an answer. They can name files.
fn is_failure(answer: &str) -> bool {
    answer.trim_start().starts_with("[backend ")
}

// -- the server ------------------------------------------------------------------------

/// What the page is told; `None` in place of a scene takes down what it has at once.
fn message(scene: Option<&Scene>) -> String {
    let mut told = json!({"page": page_version()});
    if let Some(scene) = scene {
        told["scene"] = json!({
            "question": scene.question,
            "answer": scene.answer,
            "done": scene.done,
            "pinned": scene.pinned,
            "card": scene.card,
            "age": u64::try_from(scene.since.elapsed().as_millis()).unwrap_or(u64::MAX),
        });
    } else {
        told["scene"] = Value::Null;
    }
    told.to_string()
}

/// Changes with the page, so that one left open by an older engine fetches the new one.
fn page_version() -> String {
    // FNV-1a.
    let hash = PAGE.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

struct Shared {
    port: u16,
    stages: Mutex<Stages>,
    changed: Condvar,
    clients: AtomicUsize,
}

struct Stages {
    all: Stage,
    squad: Stage,
    /// Counts the changes.
    at: u64,
    closing: bool,
}

/// The running server. Dropping it closes the pages' connections; they come back by
/// themselves when there is a server again.
pub struct Pages {
    cfg: ObsConfig,
    port: u16,
    shared: Arc<Shared>,
    listener: TcpStream,
    accept: Option<JoinHandle<()>>,
}

/// `status.obs`.
pub fn describe(pages: Option<&Result<Pages, String>>) -> String {
    match pages {
        None => String::new(),
        Some(Ok(pages)) => format!("http://127.0.0.1:{}", pages.port),
        Some(Err(why)) => format!("failed: {why}"),
    }
}

impl Pages {
    /// Serve on `cfg.port` (0 for any that is free) what `bus` tells from now on.
    pub fn start(cfg: ObsConfig, bus: &EventBus) -> Result<Self, String> {
        Self::bind(cfg, bus).inspect_err(|e| warn!("no pages for OBS: {e}"))
    }

    fn bind(cfg: ObsConfig, bus: &EventBus) -> Result<Self, String> {
        let failed = |e: io::Error| match e.kind() {
            io::ErrorKind::AddrInUse => {
                format!("port {} is used by another program", cfg.port)
            }
            _ => format!("port {}: {e}", cfg.port),
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, cfg.port)).map_err(failed)?;
        let port = listener.local_addr().map_err(failed)?.port();
        let handle = TcpStream::from(OwnedFd::from(listener.try_clone().map_err(failed)?));
        let shared = Arc::new(Shared {
            port,
            stages: Mutex::new(Stages {
                all: Stage::new(cfg.squad_only),
                squad: Stage::new(true),
                at: 0,
                closing: false,
            }),
            changed: Condvar::new(),
            clients: AtomicUsize::new(0),
        });
        // `changed` says when an answer turns out to be private.
        let options = SubscribeOptions {
            events: vec![EventKind::Card, EventKind::Changed],
            ..SubscribeOptions::default()
        };
        let events = bus.subscribe_with(&options);
        let follow = {
            let (shared, bus) = (Arc::clone(&shared), bus.clone());
            move || follow(&shared, events, &bus, &options)
        };
        let spawn = |name: &str, work: Box<dyn FnOnce() + Send>| {
            thread::Builder::new().name(name.to_owned()).spawn(work)
        };
        spawn("obs-follow", Box::new(follow)).map_err(failed)?;
        let accept = {
            let shared = Arc::clone(&shared);
            move || accept(&listener, &shared)
        };
        let accept = spawn("obs", Box::new(accept)).map_err(failed)?;
        info!("pages for OBS at http://127.0.0.1:{port}/all, /answer and /card");
        Ok(Self {
            cfg,
            port,
            shared,
            listener: handle,
            accept: Some(accept),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn config(&self) -> &ObsConfig {
        &self.cfg
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        lock(&self.shared.stages).closing = true;
        self.shared.changed.notify_all();
        // Wakes the thread in `accept`, as for the control socket.
        if self.listener.shutdown(Shutdown::Both).is_ok()
            && let Some(accept) = self.accept.take()
        {
            let _ = accept.join();
        }
    }
}

/// Keep the stages in step with the pipeline.
fn follow(shared: &Shared, mut events: Subscription, bus: &EventBus, options: &SubscribeOptions) {
    loop {
        let event = match events.recv_timeout(POLL) {
            Ok(event) => event,
            Err(_) => {
                // Cut off for falling behind. What was missed may have been a "take it down".
                events = bus.subscribe_with(options);
                Some(Event::new(EventKind::Quit, ""))
            }
        };
        let mut stages = lock(&shared.stages);
        if stages.closing {
            return;
        }
        let before = (stages.all.scene.clone(), stages.squad.scene.clone());
        if let Some(event) = &event {
            stages.all.follow(event);
            stages.squad.follow(event);
        }
        if bus.overlays().is_empty() {
            stages.all.unpin();
            stages.squad.unpin();
        }
        if before != (stages.all.scene.clone(), stages.squad.scene.clone()) {
            stages.at += 1;
            shared.changed.notify_all();
        }
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    loop {
        let accepted = listener.accept();
        if lock(&shared.stages).closing {
            return;
        }
        let served = accepted.and_then(|(stream, _)| {
            let shared = Arc::clone(shared);
            thread::Builder::new()
                .name("obs-client".to_owned())
                .spawn(move || {
                    let others = shared.clients.fetch_add(1, SeqCst);
                    if let Err(e) = serve(&stream, &shared, others) {
                        debug!("a page is gone: {e}");
                    }
                    shared.clients.fetch_sub(1, SeqCst);
                })
        });
        if let Err(e) = served {
            warn!("pages for OBS: {e}");
            thread::sleep(Duration::from_millis(200)); // out of descriptors or threads
        }
    }
}

/// The parts of a request that matter.
#[derive(Default)]
struct Request {
    method: String,
    path: String,
    query: String,
    hosts: Vec<String>,
    origin: Option<String>,
    /// `Sec-Fetch-Site`: what the browser says of who sent it.
    site: Option<String>,
}

/// Read a request's head; `None` when it is not one.
fn read_request(stream: &TcpStream) -> io::Result<Option<Request>> {
    let mut lines = BufReader::new(stream.take(REQUEST_BYTES)).lines();
    let Some(first) = lines.next().transpose()? else {
        return Ok(None);
    };
    let mut words = first.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return Ok(None);
    };
    if !version.starts_with("HTTP/1.") {
        return Ok(None);
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut request = Request {
        method: method.to_owned(),
        path: path.to_owned(),
        query: query.to_owned(),
        ..Request::default()
    };
    loop {
        let Some(line) = lines.next().transpose()? else {
            return Ok(None); // cut short, or too long
        };
        if line.is_empty() {
            return Ok(Some(request));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Ok(None);
        };
        let value = value.trim().to_ascii_lowercase();
        match name.to_ascii_lowercase().as_str() {
            "host" => request.hosts.push(value),
            "origin" => request.origin = Some(value),
            "sec-fetch-site" => request.site = Some(value),
            _ => {}
        }
    }
}

/// Why a request is refused, as an HTTP status; `None` to serve it.
fn refuse(request: &Request, port: u16) -> Option<&'static str> {
    let ours = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    // A name of someone else's that resolves to this machine shows here.
    let [host] = &request.hosts[..] else {
        return Some("400 Bad Request");
    };
    if !ours.contains(host) {
        return Some("403 Forbidden");
    }
    let from = request.origin.as_deref();
    if from.is_some_and(|from| from.strip_prefix("http://") != Some(host.as_str())) {
        return Some("403 Forbidden");
    }
    if !matches!(request.site.as_deref(), None | Some("same-origin" | "none")) {
        return Some("403 Forbidden");
    }
    if request.method != "GET" {
        return Some("405 Method Not Allowed\r\nAllow: GET");
    }
    let known = ["/answer", "/card", "/all", "/events"];
    (!known.contains(&request.path.as_str())).then_some("404 Not Found")
}

/// On every reply: nothing is kept, framed, guessed at or handed to another site.
const HEADERS: &str = "Cache-Control: no-store\r\n\
    X-Content-Type-Options: nosniff\r\n\
    X-Frame-Options: DENY\r\n\
    Referrer-Policy: no-referrer\r\n\
    Cross-Origin-Resource-Policy: same-origin\r\n\
    Cross-Origin-Opener-Policy: same-origin\r\n";

fn serve(mut stream: &TcpStream, shared: &Shared, others: usize) -> io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.set_nodelay(true)?;
    let refusal = if others >= CLIENTS {
        Some("503 Service Unavailable")
    } else {
        None
    };
    let request = match refusal {
        None => read_request(stream)?,
        Some(_) => None,
    };
    let refusal = match &request {
        Some(request) => refuse(request, shared.port),
        None => refusal.or(Some("400 Bad Request")),
    };
    if let Some(status) = refusal {
        return write!(
            stream,
            "HTTP/1.1 {status}\r\n{HEADERS}Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }
    let request = request.unwrap_or_default();
    if request.path == "/events" {
        let squad = request
            .query
            .split('&')
            .any(|option| option == "only=squad");
        return stream_scenes(stream, shared, squad);
    }
    // Only this script runs, and it can reach nothing but this server. Styles may come from
    // anywhere in the page: OBS adds its "Custom CSS" as one.
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let page = PAGE
        .replace("{{nonce}}", &nonce)
        .replace("{{version}}", &page_version());
    write!(
        stream,
        "HTTP/1.1 200 OK\r\n{HEADERS}Content-Type: text/html; charset=utf-8\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'nonce-{nonce}'; \
         style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{page}",
        page.len()
    )
}

/// The stream of one page: the scene as it is now, and again whenever it changes. What
/// changed while the page was slow is skipped, never queued.
fn stream_scenes(mut stream: &TcpStream, shared: &Shared, squad: bool) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\n{HEADERS}Content-Type: text/event-stream\r\nConnection: close\r\n\r\n"
    )?;
    let mut sent: Option<u64> = None;
    loop {
        let line = {
            let stages = lock(&shared.stages);
            let same = |stages: &mut Stages| !stages.closing && sent == Some(stages.at);
            let (stages, _) = shared
                .changed
                .wait_timeout_while(stages, KEEPALIVE, same)
                .unwrap_or_else(PoisonError::into_inner);
            if stages.closing {
                return Ok(());
            }
            if sent == Some(stages.at) {
                ":\n\n".to_owned()
            } else {
                sent = Some(stages.at);
                let stage = if squad { &stages.squad } else { &stages.all };
                format!("data: {}\n\n", message(stage.scene.as_ref()))
            }
        };
        stream.write_all(line.as_bytes())?;
        thread::sleep(PACE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(squad_only: bool, events: &[(EventKind, &str)]) -> Stage {
        let mut stage = Stage::new(squad_only);
        for (kind, payload) in events {
            stage.follow(&Event::new(*kind, *payload));
        }
        stage
    }

    use EventKind::{Answer, Append, Card, Hide, ShowLast, Status};

    const ASKED: [(EventKind, &str); 4] = [
        (Status, "listening"),
        (Status, "transcribing"),
        (Status, "» where"),
        (Answer, ""),
    ];

    fn up(stage: &Stage) -> Option<(&str, &str)> {
        let scene = stage.scene.as_ref()?;
        Some((scene.question.as_str(), scene.answer.as_str()))
    }

    #[test]
    fn a_question_is_seen_with_the_first_words_of_its_answer() {
        let mut stage = stage(false, &ASKED);
        assert_eq!(up(&stage), None);
        stage.follow(&Event::new(Card, r#"{"id": "x", "partial": true}"#));
        stage.follow(&Event::new(Append, "Port "));
        assert_eq!(up(&stage), Some(("where", "Port ")));
        stage.follow(&Event::new(Append, "Olisar."));
        stage.follow(&Event::new(Answer, "Port Olisar."));
        stage.follow(&Event::new(Card, r#"{"id": "x", "partial": false}"#));
        let scene = stage.scene.clone().unwrap();
        assert!(scene.done && !scene.pinned);
        assert_eq!(scene.card.unwrap()["partial"], false, "filled in later");
        // The next question leaves it up until there is something to put in its place.
        for (kind, payload) in ASKED {
            stage.follow(&Event::new(kind, payload));
        }
        stage.follow(&Event::new(Card, r#"{"id": "y"}"#));
        assert_eq!(
            stage.scene.as_ref().unwrap().card.as_ref().unwrap()["id"],
            "x"
        );
        stage.follow(&Event::new(Append, "No"));
        assert_eq!(
            stage.scene.as_ref().unwrap().card.as_ref().unwrap()["id"],
            "y"
        );
    }

    #[test]
    fn a_cancelled_question_goes_at_once_and_stays_away() {
        let mut stage = stage(false, &ASKED);
        stage.follow(&Event::new(Append, "Port "));
        for (kind, payload) in [
            (Hide, ""),
            (Append, "Olisar."),
            (Card, r#"{"id": "x"}"#),
            (Answer, "Port Olisar."),
        ] {
            stage.follow(&Event::new(kind, payload));
            assert_eq!(stage.scene, None, "after {kind:?}");
        }
        // Cancelled while it was being transcribed: the question comes out after that.
        for (kind, payload) in [
            (Status, "transcribing"),
            (Hide, ""),
            (Status, "» something embarrassing"),
            (Answer, ""),
            (Append, "What?"),
            (Answer, "What?"),
        ] {
            stage.follow(&Event::new(kind, payload));
            assert_eq!(stage.scene, None, "after {kind:?}");
        }
        // The next one is seen again, typed or spoken.
        for (kind, payload) in [(Status, "» eta"), (Answer, ""), (Append, "Soon.")] {
            stage.follow(&Event::new(kind, payload));
        }
        assert_eq!(up(&stage), Some(("eta", "Soon.")));
    }

    #[test]
    fn private_answers_are_never_seen() {
        let private = |kind, payload: &str| Event {
            private: true,
            ..Event::new(kind, payload)
        };
        let mut stage = stage(false, &ASKED);
        stage.follow(&Event::new(Append, "Your "));
        // Found out in the middle.
        stage.follow(&private(EventKind::Changed, "private"));
        assert_eq!(stage.scene, None);
        for event in [
            private(Append, "base"),
            private(Card, r#"{"id": "x"}"#),
            private(Answer, "Your base"),
            Event::new(Card, r#"{"id": "x"}"#),
            private(ShowLast, r#"{"question": "q", "answer": "Your base"}"#),
        ] {
            stage.follow(&event);
            assert_eq!(stage.scene, None, "after {event:?}");
        }
    }

    #[test]
    fn squad_only_shows_what_the_squad_heard() {
        let squad = |kind, payload: &str| Event {
            squad: true,
            ..Event::new(kind, payload)
        };
        let mut stage = stage(true, &ASKED);
        stage.follow(&Event::new(Append, "Port "));
        stage.follow(&Event::new(Card, r#"{"id": "x"}"#));
        stage.follow(&Event::new(Answer, "Port Olisar."));
        stage.follow(&Event::new(ShowLast, r#"{"question": "q", "answer": "a"}"#));
        assert_eq!(stage.scene, None);
        for (kind, payload) in ASKED {
            stage.follow(&squad(kind, payload));
        }
        stage.follow(&squad(Append, "Port "));
        assert_eq!(up(&stage), Some(("where", "Port ")));
    }

    #[test]
    fn notices_and_failures_are_for_the_user_alone() {
        let quiet = [
            vec![(Status, "transcribing"), (Answer, "heard nothing")],
            [&ASKED[..], &[(Answer, "no answer")]].concat(),
            [
                &ASKED[..],
                &[
                    (Append, "[backend error] /home/x"),
                    (Answer, "[backend error] /home/x"),
                ],
            ]
            .concat(),
            vec![(ShowLast, "")],
            vec![(
                ShowLast,
                r#"{"question": "q", "answer": "[backend timeout]"}"#,
            )],
        ];
        for events in quiet {
            assert_eq!(stage(false, &events).scene, None, "{events:?}");
        }
    }

    #[test]
    fn a_pinned_answer_goes_with_its_pin_and_leaves_a_running_one_alone() {
        let mut stage = stage(false, &ASKED);
        let last = r#"{"question": "q", "answer": "a", "card": {"id": "x"}}"#;
        stage.follow(&Event::new(ShowLast, last));
        let scene = stage.scene.clone().unwrap();
        assert!(scene.pinned && scene.card.is_some());
        stage.follow(&Event::new(Hide, ""));
        assert_eq!(stage.scene, None);
        stage.follow(&Event::new(Append, "Port"));
        assert_eq!(up(&stage), Some(("where", "Port")));
        stage.follow(&Event::new(ShowLast, last));
        stage.follow(&Event::new(Status, "listening"));
        assert_eq!(stage.scene, None, "a new key press ends the pin");
    }

    #[test]
    fn only_this_servers_own_pages_get_through() {
        let request = |method: &str, path: &str, host: &str| Request {
            method: method.to_owned(),
            path: path.to_owned(),
            hosts: vec![host.to_owned()],
            ..Request::default()
        };
        let ours = "127.0.0.1:47811";
        let get = |path: &str| request("GET", path, ours);
        for path in ["/answer", "/card", "/all", "/events"] {
            assert_eq!(refuse(&get(path), 47811), None);
        }
        assert_eq!(
            refuse(&request("GET", "/all", "localhost:47811"), 47811),
            None
        );
        let from = |origin: &str, site: Option<&str>| Request {
            origin: Some(origin.to_owned()).filter(|o| !o.is_empty()),
            site: site.map(str::to_owned),
            ..get("/events")
        };
        assert_eq!(
            refuse(&from("http://127.0.0.1:47811", Some("same-origin")), 47811),
            None
        );
        for (bad, status) in [
            (request("GET", "/all", "evil.example:47811"), "403"),
            (request("GET", "/all", "127.0.0.1"), "403"),
            (
                request("GET", "/all", "127.0.0.1:47811.evil.example"),
                "403",
            ),
            (
                Request {
                    hosts: vec![],
                    ..get("/all")
                },
                "400",
            ),
            (
                Request {
                    hosts: vec![ours.into(), "evil".into()],
                    ..get("/all")
                },
                "400",
            ),
            (from("https://evil.example", None), "403"),
            (from("null", None), "403"),
            (from("http://localhost:3000", None), "403"),
            (from("http://localhost:47811", None), "403"),
            (from("", Some("cross-site")), "403"),
            (from("", Some("same-site")), "403"),
            (request("POST", "/all", ours), "405"),
            (request("OPTIONS", "/events", ours), "405"),
            (request("HEAD", "/all", ours), "405"),
            (get("/"), "404"),
            (get("/all/"), "404"),
            (get("/../etc/passwd"), "404"),
        ] {
            let got = refuse(&bad, 47811).unwrap_or("200");
            assert!(
                got.starts_with(status),
                "{} {}: {got}",
                bad.method,
                bad.path
            );
        }
    }
}

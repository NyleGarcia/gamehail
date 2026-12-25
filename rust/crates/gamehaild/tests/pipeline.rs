//! The pipeline's half of `tests/test_show_last.py`, `test_screenshot_key.py` and
//! `test_gamemodules.py`, and what those leave to use. Only the model, the microphone, the
//! recogniser and speech are fake; the overlay's half stays in Python with the overlay.

mod common;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

use common::{eventually, script};
use gamehail_audio::{Audio, AudioError, capture::Recorder, speaker::Speaker, stt::Transcriber};
use gamehail_control::{
    config::{BackendConfig, Config},
    events::{EventBus, Subscription},
    games::{self, GameModule},
    protocol::{
        Action, Event, EventKind, InputDevice, MicTest, Reloaded, Sample, ShowLast,
        SubscribeOptions, Surface, Warmup,
    },
    server::Engine,
};
use gamehaild::{
    backend::{Backend, BackendError, Chunk, ToolCall},
    lab::{FetchError, Lab, Limits, Machine},
    names::Names,
    obs::Stage,
    pipeline::{Host, Parts, Pipeline, WARMUP_PROMPT},
    screen::Screenshotter,
};
use serde_json::{Value, json};

type Hook = Box<dyn FnMut() + Send>;

#[derive(Default)]
struct World {
    chunks: Mutex<Vec<String>>,
    /// Runs after each chunk has been passed on.
    during: Mutex<Option<Hook>>,
    fails: AtomicBool,
    /// What the conversation that others hear was asked, and its settings.
    asked_aloud: Mutex<Vec<String>>,
    public: Mutex<Option<BackendConfig>>,
    renewed: AtomicUsize,
    asked: Mutex<Vec<(String, Vec<PathBuf>)>>,
    configured: Mutex<Option<BackendConfig>>,
    resets: AtomicUsize,
    order: Mutex<Vec<&'static str>>,
    audio: Mutex<Vec<f32>>,
    /// What the recogniser hears; an error when `None`.
    hears: Mutex<Option<String>>,
    vocabulary: Mutex<Vec<String>>,
    /// Which game is running.
    game: Mutex<String>,
    /// What the turn looks up.
    calls: Mutex<Vec<ToolCall>>,
    /// The microphone's level while it records.
    level: Mutex<Option<f32>>,
    /// The device the push-to-talk recorder was pointed at.
    device: Mutex<String>,
    /// The microphone test's device and longest recording.
    tested: Mutex<Vec<(String, f64)>>,
    /// The config files; an error text when they do not load.
    files: Mutex<Option<Result<Config, String>>>,
    shut_down: AtomicUsize,
    /// Whether the recogniser's model has loaded; `warmup` waits for it.
    loaded: AtomicBool,
}

struct FakeBackend(Arc<World>);

/// The other conversation: it notes the question and says "Aloud."
struct PublicBackend(Arc<World>);
impl Backend for PublicBackend {
    fn ask(&self, _: &str, _: &[PathBuf], _: &mut dyn FnMut(Chunk)) -> Result<(), BackendError> {
        panic!("only for what others hear")
    }
    fn ask_aloud(
        &self,
        prompt: &str,
        _: &[PathBuf],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        self.0.asked_aloud.lock().unwrap().push(prompt.to_owned());
        on_chunk(Chunk {
            text: "Aloud.".to_owned(),
            last: true,
            ..Chunk::default()
        });
        Ok(())
    }
    fn reset(&self) {}
    fn renew(&self) {}
    fn rest(&self) {}
    fn close(&self) {}
    fn configure(&self, cfg: BackendConfig) {
        *self.0.public.lock().unwrap() = Some(cfg);
    }
}

impl Backend for FakeBackend {
    fn ask(
        &self,
        prompt: &str,
        images: &[PathBuf],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        let world = &self.0;
        let asked = (prompt.to_owned(), images.to_vec());
        world.asked.lock().unwrap().push(asked);
        if prompt == WARMUP_PROMPT {
            return Ok(());
        }
        if world.fails.load(SeqCst) {
            return Err(BackendError::NotFound);
        }
        let chunks = world.chunks.lock().unwrap().clone();
        let configured = world.configured.lock().unwrap().clone();
        let notes = configured.is_some_and(|cfg| cfg.notes.is_some());
        for text in chunks {
            on_chunk(Chunk {
                text,
                notes,
                ..Chunk::default()
            });
            if let Some(during) = &mut *world.during.lock().unwrap() {
                during();
            }
        }
        on_chunk(Chunk {
            last: true,
            calls: world.calls.lock().unwrap().clone(),
            ..Chunk::default()
        });
        Ok(())
    }
    fn ask_aloud(
        &self,
        prompt: &str,
        images: &[PathBuf],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        let configured = self.0.configured.lock().unwrap().clone();
        assert!(configured.is_none_or(|cfg| cfg.notes.is_none()));
        self.ask(prompt, images, on_chunk)
    }
    fn reset(&self) {
        self.0.resets.fetch_add(1, SeqCst);
    }
    fn renew(&self) {
        self.0.renewed.fetch_add(1, SeqCst);
    }
    fn rest(&self) {}
    fn close(&self) {
        self.0.order.lock().unwrap().push("claude closed");
    }
    fn configure(&self, cfg: BackendConfig) {
        *self.0.configured.lock().unwrap() = Some(cfg);
    }
}

struct FakeMic(Arc<World>, bool);
impl Recorder for FakeMic {
    fn start(&mut self) -> Result<(), AudioError> {
        self.0.order.lock().unwrap().push("mic");
        self.1 = true;
        Ok(())
    }
    fn stop(&mut self) -> Audio {
        self.1 = false;
        Audio {
            samples: self.0.audio.lock().unwrap().clone(),
            rate: 16_000,
        }
    }
    fn active(&self) -> bool {
        self.1
    }
    fn set_device(&mut self, device: &str) {
        *self.0.device.lock().unwrap() = device.to_owned();
    }
    fn level(&self) -> Option<f32> {
        self.0.level.lock().unwrap().filter(|_| self.1)
    }
}

struct FakeEars(Arc<World>);
impl Transcriber for FakeEars {
    fn warmup(&mut self) -> Result<(), AudioError> {
        while !self.0.loaded.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
    fn transcribe(&mut self, _: &Audio) -> Result<String, AudioError> {
        let heard = self.0.hears.lock().unwrap().clone();
        heard.ok_or_else(|| AudioError::Unavailable("no model".to_owned()))
    }
    fn set_vocabulary(&mut self, terms: Vec<String>) {
        *self.0.vocabulary.lock().unwrap() = terms;
    }
    fn device(&self) -> &str {
        "fake"
    }
}

struct Rig {
    dir: tempfile::TempDir,
    world: Arc<World>,
    pipe: Arc<Pipeline>,
    bus: EventBus,
    /// A UI with an overlay that asked for no extra kinds.
    events: Subscription,
}

fn ui(ui: Surface, events: &[EventKind]) -> SubscribeOptions {
    SubscribeOptions {
        ui,
        events: events.to_vec(),
    }
}

fn module(id: &str) -> Option<GameModule> {
    games::discover(Path::new("/nonexistent")).get(id).cloned()
}

fn rig() -> Rig {
    rig_with("exit 1", |_| {})
}

/// `spectacle` is the body of the screenshot script; `$OUT` is where the picture goes.
fn rig_with(spectacle: &str, adjust: impl FnOnce(&mut Config)) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = gamehail_control::config::from_layers(
        PathBuf::new(),
        &toml::Table::new(),
        &toml::Table::new(),
        None,
    )
    .unwrap();
    cfg.work_dir = dir.path().to_owned();
    cfg.hotkeys.min_hold_ms = 0;
    cfg.tts.enabled = false; // no test may reach a player
    adjust(&mut cfg);

    let world = Arc::new(World::default());
    *world.chunks.lock().unwrap() = vec!["Port ".to_owned(), "Olisar".to_owned()];
    *world.hears.lock().unwrap() = Some("what is this".to_owned());
    *world.audio.lock().unwrap() = vec![1.0; 10];
    *world.game.lock().unwrap() = "generic".to_owned();

    let program = dir.path().join("spectacle");
    let grab = format!(
        "#!/bin/sh\nfor OUT; do :; done\ncd {:?}\n{spectacle}\n",
        dir.path()
    );
    script(&program, &grab);
    let bus = EventBus::new();
    let events = bus.subscribe_with(&ui(Surface::Overlay, &[]));
    let running = Arc::clone(&world);
    let (mic, files, down) = (Arc::clone(&world), Arc::clone(&world), Arc::clone(&world));
    let host = Host {
        load: Box::new(move || {
            let files = files.files.lock().unwrap();
            files.clone().expect("the test to have written the files")
        }),
        microphones: Box::new(|| {
            let yeti = InputDevice {
                id: "yeti".to_owned(),
                name: "Blue Yeti".to_owned(),
            };
            Ok(vec![yeti])
        }),
        open_microphone: Box::new(move |device, seconds| {
            mic.tested
                .lock()
                .unwrap()
                .push((device.to_owned(), seconds));
            Box::new(FakeMic(Arc::clone(&mic), false))
        }),
        shut_down: Box::new(move || {
            down.shut_down.fetch_add(1, SeqCst);
        }),
    };
    // A site that is down, and nothing installed that could open a window.
    let nowhere = Machine {
        which: Box::new(|_| None),
        in_user_service: false,
        profile: PathBuf::new(),
    };
    let lab = Lab::with(
        cfg.lab.clone(),
        nowhere,
        Arc::new(|_| Err(FetchError::Unreachable("no route".to_owned()))),
        Limits::default(),
    );
    let pipe = Pipeline::new(Parts {
        backend: Box::new(FakeBackend(Arc::clone(&world))),
        public_backend: Box::new(PublicBackend(Arc::clone(&world))),
        try_backend: Box::new(|_| unreachable!("tried in daemon.rs")),
        recorder: Box::new(FakeMic(Arc::clone(&world), false)),
        transcriber: Box::new(FakeEars(Arc::clone(&world))),
        speaker: Speaker::new(cfg.tts.clone()),
        shots: Screenshotter::with_commands(cfg.screen.clone(), dir.path(), Some(program), None),
        resolve: Box::new(move |games| {
            let pinned = Some(&games.override_id).filter(|id| !id.is_empty());
            module(pinned.unwrap_or(&running.game.lock().unwrap()))
        }),
        lab,
        host,
        cache_dir: dir.path().join("cache"),
        bus: bus.clone(),
        cfg,
    });
    Rig {
        dir,
        world,
        pipe,
        bus,
        events,
    }
}

impl Rig {
    fn ask(&self, question: &str) -> String {
        self.pipe.ask_with_images(question, &[], &[])
    }

    fn answers(&self, chunks: &[&str]) {
        *self.world.chunks.lock().unwrap() = chunks.iter().map(|c| (*c).to_owned()).collect();
    }

    fn drain(&self) -> Vec<(EventKind, String)> {
        std::iter::from_fn(|| self.events.recv_timeout(Duration::ZERO).unwrap())
            .map(|e| (e.kind, e.payload))
            .collect()
    }

    /// Events up to and including the closing `answer`.
    fn until_answered(&self) -> Vec<(EventKind, String)> {
        let mut seen = Vec::new();
        loop {
            let event = self.events.recv_timeout(Duration::from_secs(10)).unwrap();
            let event = event.expect("an answer within 10 s");
            seen.push((event.kind, event.payload));
            if matches!(seen.last(), Some((EventKind::Answer, text)) if !text.is_empty()) {
                return seen;
            }
        }
    }

    fn state(&self) -> String {
        self.pipe.status().state
    }

    fn release(&self, file: &str) {
        std::fs::write(self.dir.path().join(file), "").unwrap();
    }

    fn questions(&self) -> Vec<(String, Vec<PathBuf>)> {
        let asked = self.world.asked.lock().unwrap();
        let real = asked.iter().filter(|(q, _)| q != WARMUP_PROMPT);
        real.cloned().collect()
    }
}

fn event(kind: EventKind, payload: &str) -> (EventKind, String) {
    (kind, payload.to_owned())
}

fn shown(question: &str, answer: &str) -> Value {
    json!({"question": question, "answer": answer})
}

fn last_shown(events: &[(EventKind, String)]) -> Value {
    let (kind, payload) = events.last().unwrap();
    assert_eq!(*kind, EventKind::ShowLast);
    serde_json::from_str(payload).unwrap()
}

fn reply(pinned: bool, has_answer: bool, state: &str) -> ShowLast {
    ShowLast {
        pinned,
        has_answer,
        state: state.to_owned(),
    }
}

// -- answering ---------------------------------------------------------------
#[test]
fn an_answer_is_streamed_and_then_closed() {
    let rig = rig();
    assert_eq!(rig.ask("where is the shop"), "Port Olisar");
    assert_eq!(
        rig.drain(),
        [
            event(EventKind::Answer, ""),
            event(EventKind::Append, "Port "),
            event(EventKind::Append, "Olisar"),
            event(EventKind::Answer, "Port Olisar"),
        ]
    );
    let status = rig.pipe.status();
    assert_eq!(
        (status.state.as_str(), status.answer.as_str()),
        ("idle", "Port Olisar")
    );
}

#[test]
fn no_text_is_no_answer_and_does_not_replace_the_last_exchange() {
    let rig = rig();
    rig.ask("first");
    rig.answers(&[" "]);
    assert_eq!(rig.ask("second"), "");
    assert_eq!(
        rig.drain().last().unwrap(),
        &event(EventKind::Answer, "no answer")
    );
    assert_eq!(rig.pipe.status().answer, "");
    rig.pipe.toggle_last_answer();
    assert_eq!(last_shown(&rig.drain()), shown("first", "Port Olisar"));
}

#[test]
fn a_backend_that_cannot_start_is_shown_and_does_not_leave_the_key_thinking() {
    let rig = rig();
    rig.world.fails.store(true, SeqCst);
    let answer = rig.ask("where");
    assert!(
        answer.starts_with("[backend error] `claude` CLI not found"),
        "{answer}"
    );
    assert_eq!(
        rig.drain().last().unwrap(),
        &event(EventKind::Answer, &answer)
    );
    assert_eq!(rig.state(), "idle");
}

// -- show last answer --------------------------------------------------------
#[test]
fn pins_question_and_answer_then_hides() {
    let rig = rig();
    rig.ask("where is the shop");
    rig.drain();
    assert_eq!(rig.pipe.toggle_last_answer(), reply(true, true, "pinned"));
    assert!(rig.pipe.status().pinned);
    assert_eq!(
        last_shown(&rig.drain()),
        shown("where is the shop", "Port Olisar")
    );
    assert_eq!(rig.pipe.toggle_last_answer(), reply(false, true, "hidden"));
    assert_eq!(rig.drain(), [event(EventKind::Hide, "")]);
    assert!(!rig.pipe.status().pinned);
}

#[test]
fn no_answer_yet_pins_nothing() {
    let rig = rig();
    assert_eq!(
        rig.pipe.toggle_last_answer(),
        reply(false, false, "no answer yet")
    );
    assert_eq!(rig.drain(), [event(EventKind::ShowLast, "")]);
    assert!(!rig.pipe.status().pinned);
}

#[test]
fn a_new_question_a_key_and_a_cancel_each_replace_the_pin() {
    let rig = rig();
    rig.ask("first");
    let news: [&dyn Fn(); 3] = [
        &|| drop(rig.ask("second")),
        &|| rig.pipe.trigger(Action::AskVoice, true),
        &|| rig.pipe.trigger(Action::Cancel, true),
    ];
    for new in news {
        assert!(rig.pipe.toggle_last_answer().pinned);
        new();
        assert!(!rig.pipe.status().pinned);
    }
}

/// What the UI sends when the overlay is right-clicked away. Never a toggle: it may come
/// after something else has ended the pin.
#[test]
fn unpin_takes_the_answer_down_and_never_puts_it_up() {
    let rig = rig();
    rig.ask("first");
    rig.pipe.toggle_last_answer();
    rig.drain();
    rig.pipe.unpin().unwrap();
    assert_eq!(rig.drain(), [event(EventKind::Hide, "")]);
    assert!(!rig.pipe.status().pinned);
    rig.pipe.unpin().unwrap();
    assert!(rig.drain().is_empty());
    assert_eq!(rig.pipe.toggle_last_answer(), reply(true, true, "pinned"));
}

#[test]
fn move_overlay_ends_the_pin() {
    let rig = rig();
    rig.ask("first");
    rig.pipe.toggle_last_answer();
    rig.drain();
    rig.pipe.move_overlay();
    assert_eq!(rig.drain(), [event(EventKind::MoveOverlay, "")]);
    assert!(!rig.pipe.status().pinned);
    assert_eq!(rig.pipe.toggle_last_answer(), reply(true, true, "pinned"));
    assert_eq!(last_shown(&rig.drain()), shown("first", "Port Olisar"));
}

#[test]
fn moving_the_overlay_does_not_claim_idle_while_a_question_runs() {
    let rig = rig();
    rig.pipe.trigger(Action::AskVoice, true); // state: listening
    rig.pipe.move_overlay();
    assert_eq!(rig.state(), "listening");
}

#[test]
fn pressed_mid_stream_the_rest_of_the_new_answer_takes_over() {
    let rig = rig();
    rig.ask("first");
    rig.answers(&["A", "B"]);
    rig.drain();
    let replies: Arc<Mutex<Vec<ShowLast>>> = Arc::default();
    let (pipe, seen) = (Arc::clone(&rig.pipe), Arc::clone(&replies));
    *rig.world.during.lock().unwrap() = Some(Box::new(move || {
        let mut seen = seen.lock().unwrap();
        if seen.is_empty() {
            seen.push(pipe.toggle_last_answer());
        }
    }));
    rig.ask("second");
    assert!(replies.lock().unwrap()[0].pinned);
    assert!(!rig.pipe.status().pinned);
    let events = rig.drain();
    assert_eq!(events[1], event(EventKind::Append, "A"));
    // The finished exchange, not the one being streamed.
    assert_eq!(last_shown(&events[..3]), shown("first", "Port Olisar"));
    assert_eq!(
        events[3..],
        [
            event(EventKind::Append, "B"),
            event(EventKind::Answer, "AB")
        ]
    );
    *rig.world.during.lock().unwrap() = None; // it holds the pipeline
}

#[test]
fn hiding_does_not_claim_idle_while_a_question_runs() {
    let rig = rig();
    rig.ask("first");
    rig.pipe.trigger(Action::AskVoice, true); // state: listening
    rig.pipe.toggle_last_answer();
    assert_eq!(rig.pipe.toggle_last_answer().state, "hidden");
    assert_eq!(rig.state(), "listening");
}

#[test]
fn without_an_overlay_every_press_shows_the_answer_in_the_tray() {
    let mut rig = rig();
    rig.ask("first");
    for (surface, state) in [
        (Surface::Tray, "shown in the tray"),
        (Surface::None, "no overlay running"),
    ] {
        rig.events = rig.bus.subscribe_with(&ui(surface, &[]));
        for _ in 0..2 {
            assert_eq!(rig.pipe.toggle_last_answer(), reply(false, true, state));
            assert_eq!(last_shown(&rig.drain()), shown("first", "Port Olisar"));
            assert!(!rig.pipe.status().pinned);
        }
    }
}

/// Not even when another one has connected since: it is not showing the answer.
#[test]
fn a_pin_goes_with_the_overlay_that_held_it() {
    let mut rig = rig();
    rig.ask("first");
    assert!(rig.pipe.toggle_last_answer().pinned);
    let second = rig.bus.subscribe_with(&ui(Surface::Overlay, &[]));
    rig.events = rig.bus.subscribe();
    assert!(!rig.pipe.status().pinned, "the second one never showed it");
    assert_eq!(rig.pipe.toggle_last_answer(), reply(true, true, "pinned"));
    drop(second);
    assert!(!rig.pipe.status().pinned);
    assert_eq!(
        rig.pipe.toggle_last_answer(),
        reply(false, true, "no overlay running")
    );
}

/// The deck's preset keys speak no question, so it is shown which one is being answered.
#[test]
fn a_typed_question_is_shown_before_its_answer() {
    let rig = rig();
    let pipe = Arc::clone(&rig.pipe);
    let state = Arc::new(Mutex::new(String::new()));
    let seen = Arc::clone(&state);
    *rig.world.during.lock().unwrap() = Some(Box::new(move || {
        *seen.lock().unwrap() = pipe.status().state;
    }));
    rig.pipe.ask("where is the shop", &["me".to_owned()]);
    *rig.world.during.lock().unwrap() = None;
    assert_eq!(
        rig.drain()[..2],
        [
            event(EventKind::Status, "» where is the shop"),
            event(EventKind::Answer, ""),
        ]
    );
    assert_eq!(*state.lock().unwrap(), "» where is the shop");
    assert_eq!(rig.state(), "idle");
}

// -- what a detached UI needs ------------------------------------------------
#[test]
fn key_events_frame_the_hold() {
    let rig = rig();
    let watching = rig
        .bus
        .subscribe_with(&ui(Surface::None, &[EventKind::Key]));
    let drain = || -> Vec<Event> {
        std::iter::from_fn(|| watching.recv_timeout(Duration::ZERO).unwrap()).collect()
    };
    rig.pipe.trigger(Action::AskVoice, true);
    assert!(rig.pipe.status().key_held);
    assert_eq!(
        drain(),
        [
            Event::new(EventKind::Key, "down"),
            Event::new(EventKind::Status, "listening"),
        ]
    );
    rig.pipe.trigger(Action::AskBroadcast, true); // a second key, one already held
    rig.pipe.trigger(Action::AskVoice, false);
    rig.pipe.trigger(Action::AskVoice, false); // released twice
    assert!(rig.pipe.status().key_held);
    assert!(drain().iter().all(|e| e.kind != EventKind::Key));
    *rig.world.hears.lock().unwrap() = Some(String::new());
    eventually("the first to end", || !rig.pipe.status().busy);
    drain();
    rig.pipe.trigger(Action::AskBroadcast, false);
    assert_eq!(drain()[0], Event::new(EventKind::Key, "up"));
    assert!(!rig.pipe.status().key_held);
    rig.pipe.trigger(Action::Cancel, true);
    assert!(drain().iter().all(|e| e.kind != EventKind::Key));
}

#[test]
fn the_level_is_published_while_a_key_is_held_and_someone_watches() {
    let rig = rig();
    let extra = [EventKind::Key, EventKind::Level];
    let watching = rig.bus.subscribe_with(&ui(Surface::Overlay, &extra));
    let next = || {
        let event = watching.recv_timeout(Duration::from_secs(10)).unwrap();
        event.expect("an event within 10 s")
    };
    rig.pipe.trigger(Action::AskVoice, true);
    assert_eq!(
        (next().kind, next().kind),
        (EventKind::Key, EventKind::Status)
    );
    assert_eq!(next(), Event::new(EventKind::Level, "")); // nothing has arrived yet
    *rig.world.level.lock().unwrap() = Some(0.1375);
    eventually("a level", || {
        next() == Event::new(EventKind::Level, "0.1375")
    });
    *rig.world.level.lock().unwrap() = Some(0.0002);
    eventually("a quiet room", || next().payload == "0.0002");
    rig.pipe.trigger(Action::AskVoice, false);
    eventually("the key to be up", || {
        next() == Event::new(EventKind::Key, "up")
    });
    std::thread::sleep(Duration::from_millis(150));
    while let Some(event) = watching.recv_timeout(Duration::ZERO).unwrap() {
        assert_ne!(event.kind, EventKind::Level, "after the key went up");
    }
}

#[test]
fn stop_speaking_leaves_the_overlay_and_the_state_alone() {
    let rig = rig();
    rig.pipe.trigger(Action::AskVoice, true);
    rig.drain();
    rig.pipe.stop_speaking().unwrap();
    assert!(rig.drain().is_empty());
    assert_eq!(rig.state(), "listening");
}

#[test]
fn mute_and_a_game_switch_are_announced_and_do_not_end_a_pin() {
    let rig = rig();
    let watching = rig
        .bus
        .subscribe_with(&ui(Surface::None, &[EventKind::Changed]));
    let next = || watching.recv_timeout(Duration::ZERO).unwrap().unwrap();
    rig.ask("first");
    rig.pipe.toggle_last_answer();
    while watching.recv_timeout(Duration::ZERO).unwrap().is_some() {}
    rig.pipe.set_muted(true);
    assert_eq!(next(), Event::new(EventKind::Changed, "muted"));
    rig.pipe.apply_module(module("minecraft").unwrap());
    assert_eq!(next(), Event::new(EventKind::Changed, "game"));
    assert!(rig.pipe.status().pinned);
}

#[test]
fn quit_takes_the_uis_along_and_shuts_down_once() {
    let rig = rig();
    rig.pipe.quit().unwrap();
    rig.pipe.quit().unwrap();
    assert_eq!(rig.drain(), [event(EventKind::Quit, "user")]);
    assert_eq!(rig.world.shut_down.load(SeqCst), 0, "the reply goes first");
    eventually("the shutdown", || rig.world.shut_down.load(SeqCst) == 1);
    rig.pipe.close();
    assert!(rig.drain().is_empty(), "no second, different goodbye");

    let restarted = rig_with("exit 1", |_| {});
    restarted.pipe.close();
    assert_eq!(restarted.drain(), [event(EventKind::Quit, "")]);
}

#[test]
fn a_reload_applies_what_it_can_and_names_the_rest() {
    let mut started = None;
    let rig = rig_with("exit 1", |cfg| {
        cfg.tts.channels.truncate(1);
        started = Some(cfg.clone());
    });
    let watching = rig
        .bus
        .subscribe_with(&ui(Surface::None, &[EventKind::Changed]));
    let mut files: Config = started.unwrap();
    let write = |files: &Config| *rig.world.files.lock().unwrap() = Some(Ok(files.clone()));

    write(&files);
    assert_eq!(rig.pipe.reload(), Ok(Reloaded::default()));
    let config = Event::new(EventKind::Changed, "config");
    assert_eq!(watching.recv_timeout(Duration::ZERO).unwrap(), Some(config));

    files.tts.enabled = true;
    files.tts.channels[0].name = "ears".to_owned();
    files.tts.routes = BTreeMap::from([("ask_voice".to_owned(), vec!["ears".to_owned()])]);
    files.stt.input_device = "yeti".to_owned();
    files.backend.model = "opus".to_owned();
    files.backend.effort = Some("high".to_owned());
    files.backend.mode = "oneshot".to_owned();
    files.stt.model = "base.en".to_owned();
    files.hotkeys.min_hold_ms = 60_000;
    write(&files);
    let restart = vec!["backend.mode".to_owned(), "stt.model".to_owned()];
    assert_eq!(
        rig.pipe.reload(),
        Ok(Reloaded {
            restart,
            warnings: vec![]
        })
    );
    let status = rig.pipe.status();
    assert!(!status.muted);
    assert_eq!(status.channels, ["ears"]);
    assert_eq!(rig.pipe.route_for("ask_voice"), ["ears"]);
    assert_eq!(*rig.world.device.lock().unwrap(), "yeti");
    assert_eq!(status.backend, "persistent", "needs the restart");
    let backend = rig.world.configured.lock().unwrap().clone().unwrap();
    assert_eq!(
        (backend.mode.as_str(), backend.model.as_str()),
        ("persistent", "opus")
    );
    assert_eq!(backend.effort.as_deref(), Some("high"));
    assert_eq!(rig.world.resets.load(SeqCst), 0, "the session goes on");
    rig.drain();
    rig.pipe.trigger(Action::AskVoice, true);
    rig.pipe.trigger(Action::AskVoice, false);
    assert_eq!(rig.drain()[1], event(EventKind::Hide, ""), "min_hold_ms");

    // The same keys are still waiting for a restart; a file that does not load changes
    // nothing.
    *rig.world.files.lock().unwrap() = Some(Err("config: [overlay] nope".to_owned()));
    assert_eq!(rig.pipe.reload(), Err("config: [overlay] nope".to_owned()));
    assert_eq!(rig.pipe.status().model, "opus");
}

#[test]
fn a_reload_switches_game_and_keeps_the_modules_own_settings_on_top() {
    let mut started = None;
    let rig = rig_with("exit 1", |cfg| started = Some(cfg.clone()));
    let mut files: Config = started.unwrap();
    files.games.override_id = "star-citizen".to_owned();
    files.backend.system_prompt = "mine".to_owned();
    for resets in [1, 1] {
        *rig.world.files.lock().unwrap() = Some(Ok(files.clone()));
        rig.pipe.reload().unwrap();
        assert_eq!(rig.pipe.status().game, "star-citizen");
        assert_eq!(rig.world.resets.load(SeqCst), resets);
        let backend = rig.world.configured.lock().unwrap().clone().unwrap();
        assert!(backend.system_prompt.contains("Star Citizen"));
        assert!(backend.add_dirs.contains(&rig.dir.path().to_owned()));
    }
}

#[test]
fn the_microphone_test_records_with_a_recorder_of_its_own() {
    let rig = rig();
    let test = |device: &str| MicTest {
        device: device.to_owned(),
        seconds: 0.5,
    };
    *rig.world.audio.lock().unwrap() = vec![0.5; 8000];
    rig.pipe.trigger(Action::AskVoice, true);
    let result = rig.pipe.mic_test(&test("yeti")).unwrap();
    assert_eq!((result.peak, result.seconds), (0.5, 0.5));
    assert_eq!(
        (result.text.as_str(), result.failed.as_str()),
        ("what is this", "")
    );
    assert_eq!(
        *rig.world.tested.lock().unwrap(),
        [("yeti".to_owned(), 2.5)]
    );
    assert!(rig.pipe.status().recording, "the held key records on");
    assert_eq!(rig.drain(), [event(EventKind::Status, "listening")]);

    *rig.world.hears.lock().unwrap() = None;
    let result = rig.pipe.mic_test(&test("")).unwrap();
    assert_eq!(
        (result.text.as_str(), result.failed.as_str()),
        ("", "no model")
    );
    *rig.world.audio.lock().unwrap() = Vec::new();
    let result = rig.pipe.mic_test(&test("")).unwrap();
    assert_eq!(
        (result.peak, result.seconds, result.failed.as_str()),
        (0.0, 0.0, "")
    );

    let gone = rig.pipe.mic_test(&test("unplugged")).unwrap_err();
    assert!(
        gone.starts_with("could not open this microphone: "),
        "{gone}"
    );
    std::thread::scope(|scope| {
        let first = scope.spawn(|| rig.pipe.mic_test(&test("")));
        eventually("the first test", || {
            rig.world.tested.lock().unwrap().len() == 4
        });
        assert_eq!(
            rig.pipe.mic_test(&test("")).unwrap_err(),
            "a microphone test is already running"
        );
        first.join().unwrap().unwrap();
    });
}

// -- the Advanced tab --------------------------------------------------------
fn advanced(cfg: &mut Config, table: Value) {
    cfg.advanced.insert("generic".to_owned(), table);
}

#[test]
fn a_misheard_word_is_put_right_before_the_question_is_shown() {
    let rig = rig_with("exit 1", |cfg| {
        advanced(cfg, json!({"mishears": {"halsey": "Hull C"}}));
    });
    *rig.world.hears.lock().unwrap() = Some("What does a Halsey carry?".to_owned());
    rig.pipe.trigger(Action::AskVoice, true);
    rig.pipe.trigger(Action::AskVoice, false);
    let seen = rig.until_answered();
    assert!(seen.contains(&event(EventKind::Status, "» What does a Hull C carry?")));
    assert_eq!(rig.questions()[0].0, "What does a Hull C carry?");
    assert_eq!(rig.world.vocabulary.lock().unwrap()[0], "Hull C");
    // What is typed is meant as it is typed.
    rig.pipe.ask("Who is Halsey?", &[]);
    assert_eq!(rig.questions()[1].0, "Who is Halsey?");
}

#[test]
fn an_answer_that_others_hear_is_asked_of_the_conversation_without_the_notes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("routes.md"), "x").unwrap();
    let mut started = None;
    let rig = rig_with("exit 1", |cfg| {
        cfg.tts.channels[0].target = "mine".to_owned();
        cfg.tts.channels[1].enabled = true;
        advanced(cfg, json!({"knowledge_dir": dir.path()}));
        started = Some(cfg.clone());
    });
    let names = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let aloud = || std::mem::take(&mut *rig.world.asked_aloud.lock().unwrap());
    let prompts = || {
        let private = rig.world.configured.lock().unwrap().clone().unwrap();
        let public = rig.world.public.lock().unwrap().clone().unwrap();
        (private, public)
    };
    let (private, public) = prompts();
    assert!(private.system_prompt.contains("- routes.md") && private.notes.is_some());
    assert!(!public.system_prompt.contains("notes") && public.notes.is_none());
    assert!(!public.allowed_tools.iter().any(|t| t.contains("notes")));

    // A preset, `ctl ask --channel`, and a held key, each by where the answer really goes.
    rig.pipe.ask("mine", &names(&["me"]));
    assert_eq!(aloud(), [""; 0]);
    rig.pipe.ask("ours", &names(&["me", "squad"]));
    rig.pipe.ask("theirs", &names(&["squad"]));
    assert_eq!(rig.pipe.status().answer, "Aloud.");
    rig.drain();
    rig.pipe.trigger(Action::AskBroadcast, true);
    rig.pipe.trigger(Action::AskBroadcast, false);
    rig.until_answered();
    eventually("the end of it", || !rig.pipe.status().busy);
    assert_eq!(aloud(), ["ours", "theirs", "what is this"]);
    assert_eq!(
        rig.questions().len(),
        1,
        "and only the first went to the other"
    );

    // With the squad's channel off nobody else hears it.
    let mut files: Config = started.unwrap();
    let reload = |files: &Config| {
        *rig.world.files.lock().unwrap() = Some(Ok(files.clone()));
        rig.pipe.reload().unwrap()
    };
    files.tts.channels[1].enabled = false;
    reload(&files);
    rig.pipe.ask("alone", &names(&["me", "squad"]));
    assert_eq!(aloud(), [""; 0]);
    // The player's own channel now plays where the squad's does.
    files.tts.channels[0].target = "openwave_chat_mix".to_owned();
    reload(&files);
    rig.pipe.ask("moved", &names(&["me"]));
    assert_eq!(aloud(), ["moved"]);
    // Allowed.
    advanced(
        &mut files,
        json!({"knowledge_dir": dir.path(), "knowledge_for_squad": true}),
    );
    reload(&files);
    rig.pipe.ask("allowed", &names(&["me"]));
    assert_eq!(aloud(), [""; 0]);
    // Without notes there is one conversation.
    advanced(&mut files, json!({}));
    reload(&files);
    rig.pipe.ask("plain", &names(&["me", "squad"]));
    assert_eq!(aloud(), [""; 0]);
}

#[test]
fn a_reload_starts_a_new_conversation_only_when_it_has_to() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.md"), "x").unwrap();
    let mut started = None;
    let rig = rig_with("exit 1", |cfg| started = Some(cfg.clone()));
    let mut files: Config = started.unwrap();
    let mut table = json!({});
    let mut reload = |key: &str, value: Value| {
        table[key] = value;
        advanced(&mut files, table.clone());
        *rig.world.files.lock().unwrap() = Some(Ok(files.clone()));
        let warnings = rig.pipe.reload().unwrap().warnings;
        (rig.world.renewed.swap(0, SeqCst), warnings)
    };
    let none = Vec::<String>::new();
    assert_eq!(reload("instructions", json!("")), (0, none.clone()));
    assert_eq!(reload("instructions", json!("Short.")), (1, none.clone()));
    assert_eq!(reload("instructions", json!("Short.")), (0, none.clone()));
    assert_eq!(reload("mishears", json!({"a": "b"})), (1, none.clone()));
    assert_eq!(reload("pronounce", json!({"a": "b"})), (0, none.clone()));
    assert_eq!(
        reload("knowledge_dir", json!(dir.path())),
        (1, none.clone())
    );
    assert_eq!(reload("knowledge_for_squad", json!(true)), (0, none));
    let (renewed, warnings) = reload("instructions", json!("x".repeat(5000)));
    assert_eq!(renewed, 1);
    assert_eq!(
        warnings,
        ["instructions: only the first 4000 of 5000 characters are used"]
    );
    assert_eq!(rig.world.resets.load(SeqCst), 0, "nothing was cut off");

    let inside = rig.dir.path().join("notes");
    std::fs::create_dir(&inside).unwrap();
    let (_, warnings) = reload("knowledge_dir", json!(inside));
    assert!(
        warnings[1].contains("inside the work directory"),
        "{warnings:?}"
    );
    assert_eq!(reload("knowledge_dir", json!(dir.path())).0, 1);

    // Files that come and go are told with the next question, once, and without a restart.
    rig.ask("before");
    std::fs::write(dir.path().join("b.md"), "x").unwrap();
    assert_eq!(reload("pronounce", json!({})).0, 0);
    rig.ask("after");
    rig.ask("again");
    let asked: Vec<String> = rig.questions().into_iter().map(|(q, _)| q).collect();
    assert_eq!((asked[0].as_str(), asked[2].as_str()), ("before", "again"));
    assert_eq!(
        asked[1],
        "[Not from the player: their notes have changed. Files:\n- a.md\n- b.md]\n\nafter"
    );
    let prompt = rig.world.configured.lock().unwrap().clone().unwrap();
    assert!(prompt.system_prompt.ends_with("- a.md\n- b.md"));
    assert_eq!(rig.world.renewed.load(SeqCst), 0);
}

#[test]
fn samples_and_microphones_say_what_is_missing() {
    let rig = rig();
    let sample = Sample {
        sentences: vec!["Hello.".to_owned()],
        ..Sample::default()
    };
    assert_eq!(rig.pipe.say(&sample).unwrap_err(), "no voice is installed");
    rig.pipe.stop_sample().unwrap();
    assert_eq!(rig.pipe.devices().unwrap().inputs[0].name, "Blue Yeti");
}

#[test]
fn names_the_server_taught_are_used_without_cutting_off_an_answer() {
    let rig = rig();
    let mut module = module("star-citizen").unwrap();
    module.mcp_fallback = Some("/spare.json".into());
    rig.pipe.apply_module(module.clone());
    let names = Names {
        build: "9.9".to_owned(),
        ores: vec!["Zorbium".to_owned()],
        spoken: [("Nyx IV".to_owned(), json!("Nyx Four"))]
            .into_iter()
            .collect(),
        ..Names::default()
    };
    let resets = || rig.world.resets.load(SeqCst);
    assert_eq!(resets(), 1);
    let (pipe, taught) = (Arc::clone(&rig.pipe), names.clone());
    let (learner, during) = (Arc::new(Mutex::new(None)), Arc::new(AtomicUsize::new(0)));
    let (started, world) = (Arc::clone(&learner), Arc::clone(&rig.world));
    let seen = Arc::clone(&during);
    *rig.world.during.lock().unwrap() = Some(Box::new(move || {
        let mut started = started.lock().unwrap();
        if started.is_none() {
            let (pipe, module, taught) = (Arc::clone(&pipe), module.clone(), taught.clone());
            let learn = move || pipe.learn_names(&module, &taught);
            *started = Some(std::thread::spawn(learn));
            std::thread::sleep(Duration::from_millis(400));
            seen.store(world.resets.load(SeqCst), SeqCst);
        }
    }));
    rig.pipe.ask("where is laranite", &[]); // typed: `busy` stays false
    *rig.world.during.lock().unwrap() = None;
    let learner = learner.lock().unwrap().take().unwrap();
    learner.join().unwrap();
    assert_eq!((during.load(SeqCst), resets()), (1, 2), "after the answer");
    let prompt = || {
        let backend = rig.world.configured.lock().unwrap().clone().unwrap();
        backend.system_prompt
    };
    assert!(prompt().ends_with("not listed above: Zorbium."));
    assert_eq!(rig.world.vocabulary.lock().unwrap()[0], "Zorbium");

    // Known by now: nothing to do. A reload keeps them.
    let module = self::module("star-citizen").unwrap();
    rig.pipe.learn_names(&module, &names);
    assert_eq!(resets(), 2);
    let mut files = gamehail_control::config::from_layers(
        PathBuf::new(),
        &toml::Table::new(),
        &toml::Table::new(),
        None,
    )
    .unwrap();
    files.games.override_id = "star-citizen".to_owned();
    *rig.world.files.lock().unwrap() = Some(Ok(files));
    rig.pipe.reload().unwrap();
    assert!(prompt().contains("Zorbium"));
    let backend = rig.world.configured.lock().unwrap().clone().unwrap();
    assert_eq!(backend.mcp_fallback, Some("/spare.json".into()));
}

// -- open lab page -----------------------------------------------------------
#[test]
fn the_page_is_about_the_last_question_only() {
    let rig = rig();
    let page = || rig.pipe.open_page().unwrap_err();
    assert_eq!(page(), "no lab pages for No game detected");
    rig.pipe.apply_module(module("star-citizen").unwrap());
    let nothing = "the last answer did not look up anything the lab has a page for";
    assert_eq!(page(), nothing);

    let call = ToolCall {
        name: "mcp__starorg-codex__item".to_owned(),
        args: json!({"key": "gladius"}),
        result: json!({"item": {"key": "AEGS_Gladius", "kind": "ship"}}).to_string(),
    };
    *rig.world.calls.lock().unwrap() = vec![call];
    let (pipe, during) = (Arc::clone(&rig.pipe), Arc::new(Mutex::new(String::new())));
    let seen = Arc::clone(&during);
    *rig.world.during.lock().unwrap() = Some(Box::new(move || {
        *seen.lock().unwrap() = pipe.open_page().unwrap_err();
    }));
    rig.ask("how fast is a gladius");
    *rig.world.during.lock().unwrap() = None;
    assert_eq!(*during.lock().unwrap(), "still answering the last question");
    // It got as far as asking the site, which is down here.
    assert!(page().starts_with("could not check the lab's loadout data: "));

    rig.world.calls.lock().unwrap().clear();
    rig.ask("thanks");
    assert_eq!(page(), nothing, "not the one before it");

    // A turn that fails does not leave the key waiting, and another game has other records.
    rig.world.fails.store(true, SeqCst);
    rig.ask("again");
    assert_eq!(page(), nothing);
    rig.pipe.apply_module(module("minecraft").unwrap());
    assert_eq!(page(), "no lab pages for Minecraft");
}

// -- keys --------------------------------------------------------------------
#[test]
fn a_held_key_records_transcribes_and_asks() {
    let rig = rig();
    rig.pipe.trigger(Action::AskVoice, true);
    assert!(rig.pipe.status().recording);
    assert_eq!(rig.state(), "listening");
    rig.pipe.trigger(Action::AskVoice, false);
    let seen = rig.until_answered();
    assert_eq!(
        seen[..4],
        [
            event(EventKind::Status, "listening"),
            event(EventKind::Status, "transcribing"),
            event(EventKind::Status, "» what is this"),
            event(EventKind::Answer, ""),
        ]
    );
    assert_eq!(seen.last().unwrap().1, "Port Olisar");
    assert_eq!(rig.questions(), [("what is this".to_owned(), vec![])]);
    let status = rig.pipe.status();
    assert!(!status.recording);
    assert_eq!(status.question, "what is this");
    eventually("the question to end", || !rig.pipe.status().busy);
}

#[test]
fn a_mis_tap_hides_the_overlay_and_asks_nothing() {
    let rig = rig_with("exit 1", |cfg| cfg.hotkeys.min_hold_ms = 10_000);
    rig.pipe.trigger(Action::AskBroadcast, true);
    rig.pipe.trigger(Action::AskBroadcast, false);
    assert_eq!(
        rig.drain(),
        [
            event(EventKind::Status, "listening (answer goes to the squad)"),
            event(EventKind::Hide, ""),
        ]
    );
    assert_eq!(rig.state(), "idle");
    assert!(rig.questions().is_empty());
}

#[test]
fn a_second_question_is_dropped_while_one_is_in_flight() {
    let rig = rig();
    let (entered, go) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (here, leave) = (Arc::clone(&entered), Arc::clone(&go));
    *rig.world.during.lock().unwrap() = Some(Box::new(move || {
        here.store(true, SeqCst);
        eventually("the test to let go", || leave.load(SeqCst));
    }));
    let tap = || {
        rig.pipe.trigger(Action::AskVoice, true);
        rig.pipe.trigger(Action::AskVoice, false);
    };
    tap();
    eventually("the first question", || entered.load(SeqCst));
    assert!(rig.pipe.status().busy);
    tap();
    std::thread::sleep(Duration::from_millis(100));
    go.store(true, SeqCst);
    eventually("the first answer", || !rig.pipe.status().busy);
    assert_eq!(rig.questions().len(), 1);
}

#[test]
fn what_was_not_heard_is_said_in_words() {
    let rig = rig();
    let tap = |hears: Option<&str>, peak: f32| {
        *rig.world.hears.lock().unwrap() = hears.map(str::to_owned);
        *rig.world.audio.lock().unwrap() = vec![peak; 10];
        eventually("the last one to end", || !rig.pipe.status().busy);
        rig.pipe.trigger(Action::AskVoice, true);
        rig.pipe.trigger(Action::AskVoice, false);
        rig.until_answered().pop().unwrap().1
    };
    assert_eq!(tap(Some(""), 0.5), "heard nothing");
    assert_eq!(
        tap(Some(""), 0.001),
        "heard nothing (mic level 0.00 — wrong input device?)"
    );
    assert_eq!(tap(None, 0.5), "transcription failed: no model");
    assert!(rig.questions().is_empty());
    assert_eq!(rig.state(), "idle");
}

// -- screenshots -------------------------------------------------------------
const SLOW: &str = r#"while [ ! -e go ]; do sleep 0.01; done; echo x > "$OUT""#;

#[test]
fn the_microphone_does_not_wait_for_the_screenshot() {
    let rig = rig_with(SLOW, |_| {});
    rig.pipe.trigger(Action::AskScreen, true);
    assert_eq!(*rig.world.order.lock().unwrap(), ["mic"]); // while the capture still runs
    rig.pipe.trigger(Action::AskScreen, false); // released before the picture is ready
    std::thread::sleep(Duration::from_millis(100));
    assert!(rig.questions().is_empty());
    rig.release("go");
    let seen = rig.until_answered();
    let (question, images) = rig.questions().pop().unwrap();
    assert_eq!(question, "what is this");
    assert_eq!(images.len(), 1);
    let note = event(EventKind::Status, "listening (screenshot captured)");
    assert!(!seen.contains(&note), "the key was already up");
}

#[test]
fn the_note_appears_once_there_is_a_picture() {
    let rig = rig_with(r#"echo x > "$OUT""#, |_| {});
    rig.pipe.trigger(Action::AskScreen, true);
    eventually("the note", || {
        rig.state() == "listening (screenshot captured)"
    });
}

#[test]
fn a_failed_screenshot_is_not_claimed_and_the_question_still_goes() {
    let rig = rig(); // spectacle exits 1
    rig.pipe.trigger(Action::AskScreen, true);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(rig.drain(), [event(EventKind::Status, "listening")]);
    rig.pipe.trigger(Action::AskScreen, false);
    rig.until_answered();
    assert_eq!(rig.questions(), [("what is this".to_owned(), vec![])]);
}

// -- game modules and lifecycle ----------------------------------------------
#[test]
fn switching_module_reconfigures_the_pipeline() {
    let rig = rig();
    assert_eq!(rig.pipe.status().game, "generic");
    assert!(rig.world.vocabulary.lock().unwrap().is_empty());
    assert_eq!(rig.world.resets.load(SeqCst), 0);
    assert!(
        rig.world.asked.lock().unwrap().is_empty(),
        "nothing to re-warm yet"
    );

    let mut game = module("star-citizen").unwrap();
    game.mcp = toml::from_str("[codex]\nurl = 'https://gateway.example/mcp/'").unwrap();
    game.mcp_fallback = Some("/spare.json".into());
    game.model = Some(String::new()); // empty leaves the model alone
    game.pronounce = BTreeMap::from([("aUEC".to_owned(), "credits".to_owned())]);
    rig.pipe.apply_module(game);
    let backend = rig.world.configured.lock().unwrap().clone().unwrap();
    assert_eq!(backend.allowed_tools, ["Read", "mcp__starorg-codex"]);
    assert_eq!(backend.model, "sonnet");
    assert!(backend.system_prompt.contains("Star Citizen"));
    assert_eq!(backend.system_prompt, backend.system_prompt.trim());
    assert!(backend.mcp_config.unwrap().exists());
    assert_eq!(backend.mcp_fallback, Some("/spare.json".into()));
    let vocabulary = rig.world.vocabulary.lock().unwrap().clone();
    assert!(vocabulary.iter().any(|t| t == "Laranite"));
    assert_eq!(rig.pipe.status().game_name, "Star Citizen");
    assert_eq!(rig.world.resets.load(SeqCst), 1);
    eventually("the new session to be warmed", || {
        rig.world.asked.lock().unwrap().len() == 1
    });
    assert!(
        rig.drain().is_empty(),
        "warming up must not flash on the overlay"
    );
}

#[test]
fn a_running_game_is_noticed_but_not_looked_for_on_every_question() {
    let rig = rig();
    *rig.world.game.lock().unwrap() = "minecraft".to_owned();
    rig.ask("too soon");
    assert_eq!(rig.pipe.status().game, "generic");
    rig.pipe.refresh_module(true);
    assert_eq!(rig.pipe.status().game, "minecraft");
}

#[test]
fn a_reset_warms_the_new_session_and_oneshot_has_none() {
    let rig = rig();
    rig.pipe.reset();
    eventually("the warm-up", || rig.world.asked.lock().unwrap().len() == 1);
    let oneshot = rig_with("exit 1", |cfg| cfg.backend.mode = "oneshot".to_owned());
    oneshot.pipe.reset();
    std::thread::sleep(Duration::from_millis(100));
    assert!(oneshot.world.asked.lock().unwrap().is_empty());
}

#[test]
fn mute_and_routes_are_reported() {
    let rig = rig_with("exit 1", |cfg| cfg.tts.enabled = true);
    rig.pipe.set_muted(true);
    assert!(rig.pipe.status().muted);
    rig.pipe.set_muted(false);
    assert!(!rig.pipe.status().muted);
    assert_eq!(rig.pipe.route_for("nope"), ["me"]);
    let status = rig.pipe.status();
    assert_eq!(rig.pipe.route_for("ask_voice"), status.routes["ask_voice"]);
}

#[test]
fn close_stops_the_microphone_and_claude() {
    let rig = rig();
    rig.pipe.trigger(Action::AskVoice, true);
    rig.pipe.close();
    assert!(!rig.pipe.status().recording);
    assert_eq!(
        rig.world.order.lock().unwrap().last(),
        Some(&"claude closed")
    );
}

/// Whoever started the daemon has to be able to tell when it can hear.
#[test]
fn status_says_when_the_speech_models_are_loaded() {
    let rig = rig();
    let warmup = || rig.pipe.status().warmup;
    assert_eq!(warmup(), Warmup::default());
    rig.pipe.expect_warmup();
    assert_eq!((&*warmup().stt, &*warmup().tts), ("loading", "loading"));
    rig.pipe.warmup();
    eventually("speech, which is off", || warmup().tts == "ready");
    assert_eq!(warmup().stt, "loading");
    rig.world.loaded.store(true, SeqCst);
    eventually("speech-to-text", || warmup().stt == "ready");
}

// -- the info card (cards.rs has what is on it) ----------------------------------------

/// A lookup with nothing left to look up, so that no test reaches for a server.
fn scan() -> ToolCall {
    let rock = json!({"rocks": 2, "signature": 3585, "names": ["Gold (Ore)"], "holds": ["Gold"]});
    ToolCall {
        name: "mcp__starorg-codex__scan_signature".to_owned(),
        args: json!({"signature": 7170}),
        result: json!({"build": "5.0.205.1", "signature": 7170, "matches": [rock]}).to_string(),
    }
}

#[test]
fn an_answer_brings_its_card_before_it_ends_and_show_last_brings_it_back() {
    let rig = rig();
    let cards = rig
        .bus
        .subscribe_with(&ui(Surface::Tray, &[EventKind::Card]));
    *rig.world.calls.lock().unwrap() = vec![scan()];
    rig.ask("what reads 7170");
    let events: Vec<Event> =
        std::iter::from_fn(|| cards.recv_timeout(Duration::ZERO).unwrap()).collect();
    let at = |kind: EventKind| events.iter().rposition(|e| e.kind == kind).unwrap();
    assert!(at(EventKind::Card) < at(EventKind::Answer), "{events:?}");
    let card: Value = serde_json::from_str(&events[at(EventKind::Card)].payload).unwrap();
    assert_eq!(card["name"], "Gold (Ore)");
    assert!(events.iter().all(|e| !e.private && !e.squad));

    // Those who did not ask for cards saw none, but the answer has one to bring back.
    assert!(rig.drain().iter().all(|(kind, _)| *kind != EventKind::Card));
    assert_eq!(
        rig.pipe.card().unwrap().payload,
        events[at(EventKind::Card)].payload
    );
    rig.pipe.toggle_last_answer();
    let mut want = shown("what reads 7170", "Port Olisar");
    want["card"] = card;
    assert_eq!(last_shown(&rig.drain()), want);

    // About nothing in particular: none, also for whoever comes later.
    rig.world.calls.lock().unwrap().clear();
    rig.ask("tell me a joke");
    assert_eq!(rig.pipe.card(), None);
}

#[test]
fn an_answer_found_to_be_private_is_marked_to_its_end_and_when_it_is_shown_again() {
    let rig = rig();
    let watch = rig
        .bus
        .subscribe_with(&ui(Surface::Tray, &[EventKind::Card, EventKind::Changed]));
    let pipe = Arc::clone(&rig.pipe);
    *rig.world.during.lock().unwrap() = Some(Box::new(move || pipe.keep_private()));
    *rig.world.calls.lock().unwrap() = vec![scan()];
    Engine::ask(&*rig.pipe, "where is my base", &["me".to_owned()]);
    rig.pipe.toggle_last_answer();
    let events: Vec<Event> =
        std::iter::from_fn(|| watch.recv_timeout(Duration::ZERO).unwrap()).collect();
    let known = events.iter().position(|e| e.private).unwrap();
    assert_eq!(
        events[known],
        Event {
            private: true,
            ..Event::new(EventKind::Changed, "private")
        }
    );
    assert_eq!(events[known - 1], Event::new(EventKind::Append, "Port "));
    assert!(events[known..].iter().all(|e| e.private), "{events:?}");
    assert_eq!(events.last().unwrap().kind, EventKind::ShowLast);
    // And the next one is not.
    *rig.world.during.lock().unwrap() = None;
    rig.ask("and yours");
    let next = std::iter::from_fn(|| watch.recv_timeout(Duration::ZERO).unwrap());
    assert!(next.map(|e| e.private).all(|private| !private));
}

/// The rule for the squad, for everyone who watches a stream: by the conversation that answers,
/// whatever it says it has read.
#[test]
fn what_may_come_from_the_notes_never_reaches_the_pages() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("routes.md"), "x").unwrap();
    let mut started = None;
    let rig = rig_with("exit 1", |cfg| {
        cfg.tts.channels[0].target = "mine".to_owned();
        cfg.tts.channels[1].enabled = true;
        advanced(
            cfg,
            json!({"knowledge_dir": dir.path(), "mishears": {"halsey": "Hull C"}}),
        );
        started = Some(cfg.clone());
    });
    *rig.world.calls.lock().unwrap() = vec![scan()];
    let watch = rig
        .bus
        .subscribe_with(&ui(Surface::Tray, &[EventKind::Card, EventKind::Changed]));
    let mut stage = Stage::new(false);
    // Whatever was up at any moment, as question, answer and whether there was a card.
    let mut shown = || {
        let mut seen = Vec::new();
        while let Some(event) = watch.recv_timeout(Duration::ZERO).unwrap() {
            stage.follow(&event);
            if let Some(scene) = &stage.scene {
                let card = scene.card.is_some();
                seen.push((scene.question.clone(), scene.answer.clone(), card));
            }
        }
        seen
    };
    let scene = |question: &str, answer: &str, card| (question.to_owned(), answer.to_owned(), card);
    let none: [(String, String, bool); 0] = [];
    let me = ["me".to_owned()];
    let squad = ["squad".to_owned()];

    rig.pipe.ask("what reads 7170", &me);
    assert_eq!(rig.pipe.status().answer, "Port Olisar");
    assert!(rig.pipe.card().unwrap().private, "for whoever comes later");
    rig.pipe.toggle_last_answer();
    assert_eq!(shown(), none);
    // The squad's conversation never had them. Nor does it take over the private one's card.
    rig.pipe.ask("what reads 7170 then", &squad);
    assert_eq!(
        shown().last(),
        Some(&scene("what reads 7170 then", "Aloud.", false))
    );
    // A held key: the question is private from its answer's first word.
    rig.pipe.trigger(Action::AskVoice, true);
    rig.pipe.trigger(Action::AskVoice, false);
    eventually("the end of it", || {
        let status = rig.pipe.status();
        !status.busy && status.answer == "Port Olisar"
    });
    let seen = shown();
    assert!(seen.iter().all(|(q, _, _)| q == "what reads 7170 then"));

    // Leave for the squad to hear them is not leave to publish them.
    let mut files: Config = started.unwrap();
    let reload = |files: &Config| {
        *rig.world.files.lock().unwrap() = Some(Ok(files.clone()));
        rig.pipe.reload().unwrap()
    };
    advanced(
        &mut files,
        json!({"knowledge_dir": dir.path(), "knowledge_for_squad": true}),
    );
    reload(&files);
    rig.pipe.ask("allowed", &squad);
    assert_eq!(rig.pipe.status().answer, "Port Olisar");
    assert_eq!(shown(), none);

    // Without a folder everything is shown, with the words that were meant.
    advanced(&mut files, json!({"mishears": {"halsey": "Hull C"}}));
    reload(&files);
    *rig.world.hears.lock().unwrap() = Some("Does a Halsey read 7170?".to_owned());
    rig.pipe.trigger(Action::AskVoice, true);
    rig.pipe.trigger(Action::AskVoice, false);
    eventually("the end of it", || {
        !rig.pipe.status().busy && rig.pipe.status().question.contains("Hull C")
    });
    let seen = shown();
    let want = scene("Does a Hull C read 7170?", "Port Olisar", true);
    assert_eq!(seen.last(), Some(&want));
    assert!(seen.iter().all(|(question, _, _)| *question == want.0));
}

#[test]
fn the_pages_for_obs_follow_the_config() {
    let rig = rig();
    assert_eq!(rig.pipe.status().obs, "");
    let reload = |enabled: bool, port: u16| {
        let mut cfg = rig_config(&rig);
        (cfg.obs.enabled, cfg.obs.port) = (enabled, port);
        *rig.world.files.lock().unwrap() = Some(Ok(cfg));
        assert_eq!(rig.pipe.reload().unwrap(), Reloaded::default());
        rig.pipe.status().obs
    };
    let url = reload(true, 0);
    let port: u16 = url
        .strip_prefix("http://127.0.0.1:")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(reload(true, 0), url, "nothing changed, no page is cut off");
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = taken.local_addr().unwrap().port();
    assert_eq!(
        reload(true, busy),
        format!("failed: port {busy} is used by another program")
    );
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    assert_eq!(reload(false, 0), "");
}

/// The config the rig was built with.
fn rig_config(rig: &Rig) -> Config {
    let none = toml::Table::new();
    let mut cfg =
        gamehail_control::config::from_layers(PathBuf::new(), &none, &none, None).unwrap();
    cfg.work_dir = rig.dir.path().to_owned();
    cfg.hotkeys.min_hold_ms = 0;
    cfg.tts.enabled = false;
    cfg
}

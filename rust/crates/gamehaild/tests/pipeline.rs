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
    protocol::{Action, EventKind, ShowLast},
    server::Engine,
};
use gamehaild::{
    backend::{Backend, BackendError, Chunk},
    pipeline::{Parts, Pipeline, WARMUP_PROMPT},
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
}

struct FakeBackend(Arc<World>);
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
        for text in chunks {
            on_chunk(Chunk { text, last: false });
            if let Some(during) = &mut *world.during.lock().unwrap() {
                during();
            }
        }
        on_chunk(Chunk {
            text: String::new(),
            last: true,
        });
        Ok(())
    }
    fn reset(&self) {
        self.0.resets.fetch_add(1, SeqCst);
    }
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
}

struct FakeEars(Arc<World>);
impl Transcriber for FakeEars {
    fn warmup(&mut self) -> Result<(), AudioError> {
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
    events: Subscription,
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
    let events = bus.subscribe();
    let running = Arc::clone(&world);
    let pipe = Pipeline::new(Parts {
        backend: Box::new(FakeBackend(Arc::clone(&world))),
        recorder: Box::new(FakeMic(Arc::clone(&world), false)),
        transcriber: Box::new(FakeEars(Arc::clone(&world))),
        speaker: Speaker::new(cfg.tts.clone()),
        shots: Screenshotter::with_commands(cfg.screen.clone(), dir.path(), Some(program), None),
        resolve: Box::new(move |_| module(&running.game.lock().unwrap())),
        bus,
        cfg,
    });
    Rig {
        dir,
        world,
        pipe,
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
    let rig = rig_with("exit 1", |cfg| cfg.overlay.enabled = false);
    rig.ask("first");
    for _ in 0..2 {
        rig.drain();
        assert_eq!(
            rig.pipe.toggle_last_answer(),
            reply(false, true, "shown in the tray")
        );
        assert_eq!(last_shown(&rig.drain()), shown("first", "Port Olisar"));
    }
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
    game.model = Some(String::new()); // empty leaves the model alone
    game.pronounce = BTreeMap::from([("aUEC".to_owned(), "credits".to_owned())]);
    rig.pipe.apply_module(game);
    let backend = rig.world.configured.lock().unwrap().clone().unwrap();
    assert_eq!(backend.allowed_tools, ["Read", "mcp__starorg-codex"]);
    assert_eq!(backend.model, "sonnet");
    assert!(backend.system_prompt.contains("Star Citizen"));
    assert_eq!(backend.system_prompt, backend.system_prompt.trim());
    assert!(backend.mcp_config.unwrap().exists());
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

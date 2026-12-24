//! Wires triggers -> capture -> `claude` -> speech + events (`src/gamehail/pipeline.py`).
//!
//! The pipeline is the [`Engine`] the control socket drives and the only publisher on the
//! [`EventBus`]. Threads: connection threads call the `Engine` methods; each released key
//! spawns one `query` thread; the speaker has its own worker; screenshots and warm-ups run
//! in the background.

use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc::{Receiver, channel},
    },
    thread,
    time::{Duration, Instant},
};

use gamehail_audio::{Audio, capture::Recorder, speaker::Speaker, stt::Transcriber};
use gamehail_control::{
    config::{Config, GamesConfig},
    events::EventBus,
    games::{self, GameModule},
    paths,
    protocol::{Action, Event, EventKind, ShowLast, Status},
    server::Engine,
};
use log::{debug, error, info, warn};
use serde_json::json;

use crate::{backend::Backend, lock, screen::Screenshotter};

/// The warm-up question (`Pipeline.warmup_backend`). It must make the model call a tool:
/// Claude Code defers loading MCP tool schemas until searched for, which costs the first
/// tool call of a session several seconds; a tool-free reply would warm nothing.
pub const WARMUP_PROMPT: &str = "Use one of your MCP tools to fetch the current sell price \
    for Laranite, then reply with just the number. This is a warmup call, not a real question.";

/// How often the process table is re-scanned for a game switch, at most.
const MODULE_RECHECK: Duration = Duration::from_secs(5);

/// Screenshots kept in the work directory.
const KEEP_SHOTS: usize = 10;

/// Picks the game module to answer as.
pub type Resolve = Box<dyn Fn(&GamesConfig) -> Option<GameModule> + Send + Sync>;

/// The [`Resolve`] the daemon uses: bundled and user modules, and the running processes.
pub fn resolve_running(cfg: &GamesConfig) -> Option<GameModule> {
    games::resolve(
        &games::discover(&paths::user_games_dir()),
        &games::running_processes(),
        &cfg.default,
        cfg.auto_switch,
        Some(&cfg.override_id),
    )
    .cloned()
}

/// The parts a pipeline is built from. `gamehaild run` fills this from the config; tests
/// fill it with fakes.
pub struct Parts {
    pub cfg: Config,
    pub backend: Box<dyn Backend>,
    pub recorder: Box<dyn Recorder>,
    pub transcriber: Box<dyn Transcriber>,
    pub speaker: Speaker,
    pub shots: Screenshotter,
    pub resolve: Resolve,
    pub bus: EventBus,
}

/// State that changes while the daemon runs. Its lock is never held across a model, a
/// subprocess or a `claude` turn.
struct State {
    cfg: Config,
    /// `idle`, or the last `status` event's payload.
    state: String,
    last_question: String,
    last_answer: String,
    /// The last *finished* exchange, kept as a pair: `last_question` moves as soon as a
    /// new question is heard, which would put it beside the previous answer.
    last_exchange: Option<(String, String)>,
    module: Option<GameModule>,
    module_checked: Option<Instant>,
    press_at: HashMap<Action, Instant>,
}

/// A screenshot being taken. The picture, or `None`, arrives on `shot`.
struct PendingShot {
    id: u64,
    shot: Receiver<Option<PathBuf>>,
}

/// See the module docs. Shared as `Arc<Pipeline>`.
pub struct Pipeline {
    /// For the background threads this starts.
    me: Weak<Pipeline>,
    /// Whether the overlay is holding the last answer up. Its lock also covers publishing:
    /// the flag and the order of events on the bus must not disagree when a key press
    /// lands in the middle of a streaming answer. Taken before `state`, never after.
    pinned: Mutex<bool>,
    state: Mutex<State>,
    /// The screenshot of the key being held. Taken before `pinned`, never after.
    pending_shot: Mutex<Option<PendingShot>>,
    shot_ids: AtomicU64,
    /// Set for the whole of a spoken question; a second one is dropped, not queued.
    busy: AtomicBool,
    backend: Box<dyn Backend>,
    recorder: Mutex<Box<dyn Recorder>>,
    transcriber: Mutex<Box<dyn Transcriber>>,
    speaker: Speaker,
    shots: Screenshotter,
    resolve: Resolve,
    bus: EventBus,
}

/// Clears `busy` however the question ends.
struct Busy<'a>(&'a AtomicBool);

impl<'a> Busy<'a> {
    fn take(flag: &'a AtomicBool) -> Option<Self> {
        (!flag.swap(true, SeqCst)).then_some(Self(flag))
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

impl Pipeline {
    /// Build the pipeline and apply the game module for whatever is running
    /// (`refresh_module(force=True)`).
    pub fn new(parts: Parts) -> Arc<Self> {
        let pipeline = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            pinned: Mutex::new(false),
            state: Mutex::new(State {
                cfg: parts.cfg,
                state: "idle".to_owned(),
                last_question: String::new(),
                last_answer: String::new(),
                last_exchange: None,
                module: None,
                module_checked: None,
                press_at: HashMap::new(),
            }),
            pending_shot: Mutex::new(None),
            shot_ids: AtomicU64::new(0),
            busy: AtomicBool::new(false),
            backend: parts.backend,
            recorder: Mutex::new(parts.recorder),
            transcriber: Mutex::new(parts.transcriber),
            speaker: parts.speaker,
            shots: parts.shots,
            resolve: parts.resolve,
            bus: parts.bus,
        });
        pipeline.refresh_module(true);
        pipeline
    }

    /// Run `work` on a thread of its own.
    fn background(&self, name: &str, work: impl FnOnce(&Self) + Send + 'static) {
        let Some(me) = self.me.upgrade() else { return };
        let spawned = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || work(&me));
        if let Err(e) = spawned {
            error!("could not start the {name} thread: {e}");
        }
    }

    /// Publish an event and keep `state` in step (`Pipeline._emit`):
    /// `status` sets the state to its payload; a non-empty `answer`, and `hide`, set it to
    /// `idle`. Every emit clears `pinned`: a new question, a cancel, or the move box takes
    /// the overlay over from a pinned answer. Flag and publish happen under the pin lock.
    fn emit(&self, kind: EventKind, payload: &str) {
        let mut pinned = lock(&self.pinned);
        match kind {
            EventKind::Status => lock(&self.state).state = payload.to_owned(),
            EventKind::Answer if payload.is_empty() => {}
            EventKind::Answer | EventKind::Hide => lock(&self.state).state = "idle".to_owned(),
            _ => {}
        }
        *pinned = false;
        self.bus.publish(Event::new(kind, payload));
    }

    /// Pick the module for whatever is running and reconfigure if it changed. Throttled to
    /// one process scan per [`MODULE_RECHECK`] unless `force`.
    pub fn refresh_module(&self, force: bool) {
        let games = {
            let mut state = lock(&self.state);
            let recent = |at: Instant| at.elapsed() < MODULE_RECHECK;
            if !force && state.module_checked.is_some_and(recent) {
                return;
            }
            state.module_checked = Some(Instant::now());
            state.cfg.games.clone()
        };
        let Some(module) = (self.resolve)(&games) else {
            return;
        };
        let current = lock(&self.state).module.as_ref().map(|m| m.id.clone());
        if current.as_ref() != Some(&module.id) {
            self.apply_module(module);
        }
    }

    /// Point the backend, the recogniser and the voice at one game (`apply_module`).
    ///
    /// Only non-empty module fields override the config: `system_prompt` (trimmed),
    /// `allowed_tools`, `model`, `effort`. `mcp_config` is always replaced, with `None`
    /// when the module names no server. Vocabulary and respellings are always replaced.
    /// When a module was already active, the warm session carries the old game's prompt
    /// and tools, so the backend is reset (and re-warmed).
    pub fn apply_module(&self, module: GameModule) {
        let (id, name) = (module.id.clone(), module.name.clone());
        let (vocabulary, pronounce) = (module.vocabulary.clone(), module.pronounce.clone());
        let previous = {
            let mut state = lock(&self.state);
            let mcp_config = module
                .mcp_config_path(&state.cfg.work_dir)
                .unwrap_or_else(|e| {
                    error!("game module {id}: no MCP servers: {e}");
                    None
                });
            let backend = &mut state.cfg.backend;
            if !module.system_prompt.is_empty() {
                backend.system_prompt = module.system_prompt.trim().to_owned();
            }
            if !module.allowed_tools.is_empty() {
                backend.allowed_tools.clone_from(&module.allowed_tools);
            }
            if let Some(model) = module.model.as_ref().filter(|m| !m.is_empty()) {
                backend.model.clone_from(model);
            }
            if module.effort.as_ref().is_some_and(|e| !e.is_empty()) {
                backend.effort.clone_from(&module.effort);
            }
            backend.mcp_config = mcp_config;
            self.backend.configure(backend.clone());
            state.cfg.stt.vocabulary.clone_from(&vocabulary);
            state.cfg.tts.pronounce.clone_from(&pronounce);
            state.module.replace(module).map(|m| m.id)
        };
        self.speaker.set_pronounce(pronounce);
        // Last: it waits for a transcription in progress.
        lock(&self.transcriber).set_vocabulary(vocabulary);
        match previous {
            Some(previous) => {
                info!("game module {previous} -> {id}, restarting the session");
                self.reset_backend();
            }
            None => info!("game module: {name} ({id})"),
        }
    }

    /// Run one question through the backend, streaming to speech and events (`ask`):
    ///
    /// `refresh_module`, `speaker.begin(route)`, `answer ""`, then per chunk `append` +
    /// `speaker.feed`, `speaker.flush` on the last chunk, and finally `answer <text>` (or
    /// `answer "no answer"`). Without that closing event the state stays on the question:
    /// the deck key sits on "thinking" and the overlay never starts its hide timer.
    /// `last_answer` is always updated; `last_exchange` only when the answer is non-empty.
    ///
    /// A backend that cannot be used at all (no `claude`) is an answer too:
    /// `[backend error] <why>`. Python raises there and leaves the key on "thinking".
    pub fn ask_with_images(
        &self,
        question: &str,
        images: &[PathBuf],
        channels: &[String],
    ) -> String {
        self.refresh_module(false);
        let route = if channels.is_empty() {
            self.route_for(Action::AskVoice.as_str())
        } else {
            channels.to_vec()
        };
        self.speaker.begin(&route);
        self.emit(EventKind::Answer, "");
        let started = Instant::now();
        let mut answer = String::new();
        let mut say = |text: &str, last: bool| {
            if !text.is_empty() {
                answer.push_str(text);
                self.emit(EventKind::Append, text);
                self.speaker.feed(text);
            }
            if last {
                self.speaker.flush();
            }
        };
        let asked = self
            .backend
            .ask(question, images, &mut |chunk| say(&chunk.text, chunk.last));
        if let Err(e) = asked {
            error!("backend failed: {e}");
            say(&format!("[backend error] {e}"), true);
        }
        let text = answer.trim().to_owned();
        {
            let mut state = lock(&self.state);
            state.last_answer.clone_from(&text);
            if !text.is_empty() {
                state.last_exchange = Some((question.to_owned(), text.clone()));
            }
        }
        info!(
            "A ({:.1}s, -> {}): {text}",
            started.elapsed().as_secs_f64(),
            route.join(",")
        );
        let shown = if text.is_empty() { "no answer" } else { &text };
        self.emit(EventKind::Answer, shown);
        text
    }

    /// Take the screenshot for the key being held, beside the recording: saving it takes
    /// long enough to lose the first words if the microphone had to wait for it.
    fn start_shot(&self) {
        let id = self.shot_ids.fetch_add(1, SeqCst);
        let (tx, shot) = channel();
        *lock(&self.pending_shot) = Some(PendingShot { id, shot });
        self.background("screenshot", move |me| {
            let shot = catch_unwind(AssertUnwindSafe(|| me.shots.capture())).unwrap_or_else(|_| {
                error!("screenshot failed");
                None // ask without it, never hang
            });
            let taken = shot.is_some();
            let _ = tx.send(shot); // nobody waits for a mis-tap's picture
            // Say so only if there is a picture, and only while this key is still held:
            // after the release the overlay has moved on to transcribing.
            let pending = lock(&me.pending_shot);
            if taken && pending.as_ref().is_some_and(|p| p.id == id) {
                me.emit(EventKind::Status, "listening (screenshot captured)");
            }
        });
    }

    /// The `query` thread for a released key (`_handle`): drop the question if one is
    /// already in flight, `status "transcribing"`, transcribe, then
    ///
    /// - a transcription error: `answer "transcription failed: <error>"`
    /// - nothing heard and a peak under 0.01:
    ///   `answer "heard nothing (mic level 0.00 — wrong input device?)"`
    /// - nothing heard otherwise: `answer "heard nothing"`
    /// - else `status "» <question>"` and [`ask_with_images`](Self::ask_with_images) on the
    ///   action's route
    ///
    /// and prune old screenshots on the way out.
    fn handle_recording(&self, audio: &Audio, pending: Option<PendingShot>, action: Action) {
        let Some(_busy) = Busy::take(&self.busy) else {
            info!("dropping query: one already in flight");
            return;
        };
        self.answer_recording(audio, pending, action);
        self.shots.prune(KEEP_SHOTS);
    }

    fn answer_recording(&self, audio: &Audio, pending: Option<PendingShot>, action: Action) {
        self.refresh_module(false);
        self.emit(EventKind::Status, "transcribing");
        let heard = lock(&self.transcriber).transcribe(audio);
        let question = match heard {
            Ok(question) => question,
            Err(e) => {
                error!("transcription failed: {e}");
                self.emit(EventKind::Answer, &format!("transcription failed: {e}"));
                return;
            }
        };
        if question.is_empty() {
            // Distinguish "said nothing" from "recording the wrong device": a silent peak
            // means the microphone never carried the voice at all.
            let peak = audio.peak();
            if audio.is_dead() {
                warn!("mic peak {peak:.3} - check the input device in settings");
                let text = format!("heard nothing (mic level {peak:.2} — wrong input device?)");
                self.emit(EventKind::Answer, &text);
            } else {
                self.emit(EventKind::Answer, "heard nothing");
            }
            return;
        }

        info!("Q: {question}");
        lock(&self.state).last_question.clone_from(&question);
        self.emit(EventKind::Status, &format!("» {question}"));
        let mut images = Vec::new();
        if let Some(pending) = pending {
            images.extend(pending.shot.recv().ok().flatten());
            if images.is_empty() {
                warn!("no screenshot was taken; asking without one");
            }
        }
        self.ask_with_images(&question, &images, &self.route_for(action.as_str()));
    }

    /// Drop the warm session and re-warm it in the background (`reset_backend`). Every
    /// reset goes through here, so the next real question does not pay the cold-start
    /// cost.
    pub fn reset_backend(&self) {
        self.backend.reset();
        self.background("backend-rewarm", Self::warmup_backend);
    }

    /// Ask [`WARMUP_PROMPT`] straight at the backend: no events, no speech. A failure is a
    /// warning, not an error. Nothing to do in oneshot mode, which has no session to warm.
    pub fn warmup_backend(&self) {
        if lock(&self.state).cfg.backend.mode == "oneshot" {
            return;
        }
        if let Err(e) = self.backend.ask(WARMUP_PROMPT, &[], &mut |_| {}) {
            warn!("backend warmup failed: {e}");
        }
    }

    /// Load the speech recogniser and Kokoro and warm the `claude` session, each on a
    /// thread of its own: none of them may hold up the control socket. A question that
    /// arrives first waits for the part it needs.
    pub fn warmup(&self) {
        self.background("stt-warmup", |me| {
            if let Err(e) = lock(&me.transcriber).warmup() {
                error!("STT warmup failed: {e}"); // degraded, not fatal
            }
        });
        self.background("tts-warmup", |me| me.speaker.warmup());
        self.background("backend-warmup", Self::warmup_backend);
    }

    /// Speech from this pipeline still queued or playing.
    pub fn speaking(&self) -> bool {
        self.speaker.busy()
    }

    /// Close the microphone, then in Python's order: speech, then the `claude` session.
    /// (The control socket is closed by whoever owns the `ControlServer`, first.) One
    /// failing step must not strand the rest.
    pub fn close(&self) {
        let steps: [(&str, &dyn Fn()); 3] = [
            ("microphone", &|| drop(lock(&self.recorder).stop())),
            ("speech", &|| self.speaker.close()),
            ("claude session", &|| self.backend.close()),
        ];
        for (step, shutdown) in steps {
            let started = Instant::now();
            if catch_unwind(AssertUnwindSafe(shutdown)).is_err() {
                warn!("closing {step} failed");
            }
            debug!("closed {step} in {:.2}s", started.elapsed().as_secs_f64());
        }
    }
}

impl Engine for Pipeline {
    /// `Pipeline.trigger`.
    ///
    /// - `Cancel`, pressed: cancel speech, emit `hide`. Released: nothing.
    /// - pressed: remember the time; emit `status` `listening` (or `listening (answer goes
    ///   to the squad)`); cancel speech; start recording; then, for `AskScreen`, grab the
    ///   frame the player was looking at, in the background.
    /// - released: stop recording. Held under `hotkeys.min_hold_ms`: emit `hide` and drop
    ///   the screenshot. Otherwise spawn the `query` thread.
    fn trigger(&self, action: Action, pressed: bool) {
        let now = Instant::now();
        if action == Action::Cancel {
            if pressed {
                self.speaker.cancel();
                self.emit(EventKind::Hide, "");
            }
            return;
        }

        if pressed {
            lock(&self.state).press_at.insert(action, now);
            let status = match action {
                Action::AskBroadcast => "listening (answer goes to the squad)",
                _ => "listening",
            };
            self.emit(EventKind::Status, status);
            self.speaker.cancel();
            // The release then answers "heard nothing (… wrong input device?)".
            if let Err(e) = lock(&self.recorder).start() {
                error!("{e}");
            }
            if action == Action::AskScreen {
                self.start_shot();
            }
            return;
        }

        let (held, min_hold) = {
            let mut state = lock(&self.state);
            let pressed_at = state.press_at.remove(&action).unwrap_or(now);
            let min_hold = Duration::from_millis(state.cfg.hotkeys.min_hold_ms);
            (now - pressed_at, min_hold)
        };
        let audio = lock(&self.recorder).stop();
        let shot = lock(&self.pending_shot).take();
        if held < min_hold {
            self.emit(EventKind::Hide, "");
            return;
        }
        self.background("query", move |me| me.handle_recording(&audio, shot, action));
    }

    /// Which audio channels an answer to this action is spoken on.
    fn route_for(&self, route: &str) -> Vec<String> {
        let routes = &lock(&self.state).cfg.tts.routes;
        routes
            .get(route)
            .cloned()
            .unwrap_or_else(|| vec!["me".to_owned()])
    }

    fn ask(&self, text: &str, channels: &[String]) {
        self.ask_with_images(text, &[], channels);
    }

    fn reset(&self) {
        self.reset_backend();
    }

    fn set_muted(&self, muted: bool) {
        self.speaker.set_enabled(!muted);
        if muted {
            self.speaker.cancel();
        }
    }

    /// `Pipeline.toggle_last_answer`, under the pin lock:
    ///
    /// - pinned: unpin, publish `hide` **directly** (not through `emit`, which would report
    ///   idle while a question is still running) -> `{false, true, "hidden"}`
    /// - no finished exchange yet: publish `show_last ""` -> `{false, false, "no answer yet"}`
    /// - else publish `show_last {"question":..., "answer":...}` and pin only if the
    ///   overlay is enabled -> `{pinned, true, "pinned" | "shown in the tray"}`
    fn toggle_last_answer(&self) -> ShowLast {
        let reply = |pinned, has_answer, state: &str| ShowLast {
            pinned,
            has_answer,
            state: state.to_owned(),
        };
        let mut pinned = lock(&self.pinned);
        if *pinned {
            *pinned = false;
            self.bus.publish(Event::new(EventKind::Hide, ""));
            return reply(false, true, "hidden");
        }
        let (exchange, overlay) = {
            let state = lock(&self.state);
            (state.last_exchange.clone(), state.cfg.overlay.enabled)
        };
        let Some((question, answer)) = exchange else {
            self.bus.publish(Event::new(EventKind::ShowLast, ""));
            return reply(false, false, "no answer yet");
        };
        let payload = json!({"question": question, "answer": answer}).to_string();
        self.bus.publish(Event::new(EventKind::ShowLast, payload));
        *pinned = overlay;
        let state = if overlay {
            "pinned"
        } else {
            "shown in the tray"
        };
        reply(overlay, true, state)
    }

    /// In Python the UI's dispatcher clears the pin when it sees this event
    /// (`Dispatcher.drain`). Here a UI is only a socket client, so the daemon does it.
    fn move_overlay(&self) {
        self.emit(EventKind::MoveOverlay, "");
    }

    fn status(&self) -> Status {
        let pinned = *lock(&self.pinned);
        let recording = lock(&self.recorder).active();
        let state = lock(&self.state);
        let cfg = &state.cfg;
        let (game, game_name) = state
            .module
            .as_ref()
            .map(|m| (m.id.clone(), m.name.clone()))
            .unwrap_or_default();
        Status {
            state: state.state.clone(),
            game,
            game_name,
            busy: self.busy.load(SeqCst),
            recording,
            muted: !self.speaker.enabled(),
            profile: cfg.profile.clone(),
            backend: cfg.backend.mode.clone(),
            model: cfg.backend.model.clone(),
            question: state.last_question.clone(),
            answer: state.last_answer.clone(),
            pinned,
            channels: cfg
                .tts
                .channels
                .iter()
                .filter(|c| c.enabled)
                .map(|c| c.name.clone())
                .collect(),
            routes: cfg.tts.routes.clone(),
        }
    }
}

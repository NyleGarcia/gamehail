//! Wires triggers -> capture -> `claude` -> speech + events (`src/gamehail/pipeline.py`).
//!
//! The pipeline is the [`Engine`] the control socket drives and the only publisher on the
//! [`EventBus`]. Threads: connection threads call the `Engine` methods; each released key
//! spawns one `query` thread; the speaker has its own worker; screenshots and warm-ups run
//! in the background.

use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc::{Receiver, channel},
    },
    thread,
    time::{Duration, Instant},
};

use gamehail_audio::{
    Audio, AudioError,
    capture::Recorder,
    speaker::{self, Speaker},
    stt::Transcriber,
};
use gamehail_control::{
    config::{BackendConfig, Config, GamesConfig, TtsChannel, TtsConfig},
    events::EventBus,
    games::{self, GameModule},
    paths,
    protocol::{
        Action, Devices, Draft, Event, EventKind, InputDevice, LabPage, MicResult, MicTest,
        PROTOCOL, PromptView, Reloaded, Sample, SampleResult, ShowLast, Status, Surface, Tried,
        Warmup,
    },
    server::Engine,
};
use log::{debug, error, info, warn};
use serde::Serialize;
use serde_json::{
    Map, Value,
    ser::{Formatter, Serializer},
};

use crate::{
    Stop,
    advanced::{self, Advanced, Setup},
    backend::{Backend, BackendError, Chunk, ToolCall},
    cards::{self, Cards},
    drafts::{self, Drafted, Trials},
    hotkeys::{self, Listener},
    lab::Lab,
    lock,
    names::{self, Names},
    notes,
    obs::{self, Pages},
    outputs::{self, Desk},
    prewarm::Prewarmer,
    screen::Screenshotter,
};

/// The warm-up question (`Pipeline.warmup_backend`). It must make the model call a tool:
/// Claude Code defers loading MCP tool schemas until searched for, which costs the first
/// tool call of a session several seconds; a tool-free reply would warm nothing. It names
/// no item: one about Laranite made the model hear "caranite" as Laranite, and answer
/// later price questions from the warm-up.
pub const WARMUP_PROMPT: &str = "Startup check, not a question from the player. Load the MCP \
    tools you will need most, for prices, items and where things are found, call the one that \
    reports the server's status, and reply only: ready.";

/// How often the process table is re-scanned for a game switch, at most.
const MODULE_RECHECK: Duration = Duration::from_secs(5);

/// Screenshots kept in the work directory.
const KEEP_SHOTS: usize = 10;

/// How often the microphone level is published while a key is held; what the overlay's
/// meter runs at.
const METER_INTERVAL: Duration = Duration::from_millis(45);

/// New names wait this long for a quiet moment to restart the session in.
const LEARN_PATIENCE: Duration = Duration::from_secs(120);

/// Between the `quit` command and the shutdown: time for its reply, and for the event that
/// takes the UIs along, to be written.
const QUIT_DELAY: Duration = Duration::from_millis(150);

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

/// Looks something up; the error is for the user.
pub type Lookup<T> = Box<dyn Fn() -> Result<T, String> + Send + Sync>;

/// Opens a recorder of its own for a microphone test: the device (`""` for the default) and
/// the most seconds to keep.
pub type OpenMicrophone = Box<dyn Fn(&str, f64) -> Box<dyn Recorder> + Send + Sync>;

/// What the pipeline needs of the machine and the program around it.
pub struct Host {
    /// The config files as they are now, with the command line's overrides on top.
    pub load: Lookup<Config>,
    /// The microphones there are.
    pub microphones: Lookup<Vec<InputDevice>>,
    pub open_microphone: OpenMicrophone,
    /// Begin the shutdown a SIGTERM begins.
    pub shut_down: Box<dyn Fn() + Send + Sync>,
}

/// Makes the `claude` session that a question is tried in.
pub type MakeBackend = Box<dyn Fn(BackendConfig) -> Arc<dyn Backend> + Send + Sync>;

/// The parts a pipeline is built from. `gamehaild run` fills this from the config; tests
/// fill it with fakes.
pub struct Parts {
    pub cfg: Config,
    pub backend: Box<dyn Backend>,
    /// Answers what other people will hear while `backend` has the player's private notes: a
    /// conversation of its own that never had them. No child until it is first needed.
    pub public_backend: Box<dyn Backend>,
    pub try_backend: MakeBackend,
    pub recorder: Box<dyn Recorder>,
    pub transcriber: Box<dyn Transcriber>,
    pub speaker: Speaker,
    pub shots: Screenshotter,
    pub resolve: Resolve,
    pub lab: Lab,
    pub host: Host,
    /// `~/.cache/gamehail`: what the game's server has taught (`names.rs`).
    pub cache_dir: PathBuf,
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
    /// As its file has it. What the server taught is laid on top where it is used.
    module: Option<GameModule>,
    module_checked: Option<Instant>,
    press_at: HashMap<Action, Instant>,
    /// Counts the times a key went down with none held, so that a level ticker knows its
    /// hold is over even when the next one has begun.
    holds: u64,
    /// What the last question looked up, for Open Lab Page. `None` while one is being
    /// answered: the previous question's page would be the wrong one.
    last_calls: Option<Arc<[ToolCall]>>,
}

/// What a conversation was started with, as far as it matters to go on with it.
#[derive(Clone, Default, PartialEq)]
struct Known {
    /// The prompt without the names of the notes, the tools, and what Read may open.
    heard: (String, Vec<String>, Vec<PathBuf>, bool),
    notes: Option<PathBuf>,
}

/// How the player, the game module, its server and the Advanced tab add up.
struct Settings {
    /// `[backend]` as the player has it. `State::cfg.backend` has everything else on top.
    own: BackendConfig,
    advanced: Advanced,
    /// What of them was cut or left out.
    problems: Vec<String>,
    /// The notes named in the prompt of the next child,
    listed: String,
    /// and those that the conversation in progress knows of.
    told: String,
    /// What the next child is started with, and what the conversation in progress was.
    next: Known,
    known: Known,
    /// The channels that an answer from the private notes is being spoken on.
    private_route: Vec<String>,
}

impl Settings {
    fn new(own: BackendConfig, work_dir: &Path) -> Self {
        Self {
            own: running_in(own, work_dir),
            advanced: Advanced::default(),
            problems: Vec::new(),
            listed: String::new(),
            told: String::new(),
            next: Known::default(),
            known: Known::default(),
            private_route: Vec::new(),
        }
    }

    /// The next question goes to a child with the settings as they are now. Whether that makes
    /// a difference to the conversation, and to the one that others hear.
    fn start_anew(&mut self) -> (bool, bool) {
        let before = std::mem::replace(&mut self.known, self.next.clone());
        self.told.clone_from(&self.listed);
        (before != self.known, before.heard != self.known.heard)
    }
}

/// A child runs in, and may read, the work directory that screenshots go to.
fn running_in(mut backend: BackendConfig, work_dir: &Path) -> BackendConfig {
    backend.cwd = Some(work_dir.to_owned());
    backend.add_dirs.retain(|dir| dir != work_dir);
    backend.add_dirs.push(work_dir.to_owned());
    backend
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
    /// The overlays holding the last answer up ([`EventBus::overlays`]), empty for none; see
    /// [`is_pinned`](Self::is_pinned). Its lock also covers publishing: the pin and the
    /// order of events on the bus must not disagree when a key press lands in the middle of
    /// a streaming answer. Taken before `state`, never after.
    pinned: Mutex<Vec<usize>>,
    state: Mutex<State>,
    /// Taken before `state` and `transcriber`, never after. One change at a time.
    settings: Mutex<Settings>,
    /// The screenshot of the key being held. Taken before `pinned`, never after.
    pending_shot: Mutex<Option<PendingShot>>,
    shot_ids: AtomicU64,
    /// Set for the whole of a spoken question; a second one is dropped, not queued.
    busy: AtomicBool,
    backend: Box<dyn Backend>,
    public_backend: Box<dyn Backend>,
    try_backend: MakeBackend,
    trials: Trials,
    recorder: Mutex<Box<dyn Recorder>>,
    transcriber: Mutex<Box<dyn Transcriber>>,
    speaker: Speaker,
    shots: Screenshotter,
    resolve: Resolve,
    bus: EventBus,
    lab: Lab,
    cards: Cards,
    /// The pages for OBS, while they are on.
    pages: Mutex<Option<Result<Pages, String>>>,
    host: Host,
    cache_dir: PathBuf,
    /// Set while a microphone test runs.
    testing: AtomicBool,
    /// One reload at a time.
    reloading: Mutex<()>,
    hotkeys: Mutex<Hotkeys>,
    prewarmer: Mutex<Option<Prewarmer>>,
    warmup: Mutex<Warmup>,
    /// Set once `quit` has been asked for.
    quitting: AtomicBool,
    /// Set when the shutdown begins.
    closing: Stop,
}

/// The `/dev/input` listener of this process.
#[derive(Default)]
struct Hotkeys {
    /// Whether this pipeline reads keys at all ([`Pipeline::start_hotkeys`]).
    started: bool,
    listener: Option<Listener>,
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
            pinned: Mutex::default(),
            settings: Mutex::new(Settings::new(
                parts.cfg.backend.clone(),
                &parts.cfg.work_dir,
            )),
            state: Mutex::new(State {
                cfg: parts.cfg,
                state: "idle".to_owned(),
                last_question: String::new(),
                last_answer: String::new(),
                last_exchange: None,
                module: None,
                module_checked: None,
                press_at: HashMap::new(),
                holds: 0,
                last_calls: Some(Arc::default()),
            }),
            pending_shot: Mutex::new(None),
            shot_ids: AtomicU64::new(0),
            busy: AtomicBool::new(false),
            backend: parts.backend,
            public_backend: parts.public_backend,
            try_backend: parts.try_backend,
            trials: Trials::default(),
            recorder: Mutex::new(parts.recorder),
            transcriber: Mutex::new(parts.transcriber),
            speaker: parts.speaker,
            shots: parts.shots,
            resolve: parts.resolve,
            cards: Cards::new(parts.bus.clone()),
            pages: Mutex::default(),
            bus: parts.bus,
            lab: parts.lab,
            host: parts.host,
            cache_dir: parts.cache_dir,
            testing: AtomicBool::new(false),
            reloading: Mutex::new(()),
            hotkeys: Mutex::default(),
            prewarmer: Mutex::new(None),
            warmup: Mutex::default(),
            quitting: AtomicBool::new(false),
            closing: Stop::default(),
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
        pinned.clear();
        self.bus
            .publish(self.cards.marked(Event::new(kind, payload)));
    }

    /// Whether an answer pinned on these overlays is still up: only while one of them is
    /// connected to hold it.
    fn is_pinned(&self, on: &[usize]) -> bool {
        !on.is_empty() && self.bus.overlays().iter().any(|id| on.contains(id))
    }

    /// Tell those who asked that `status` has something new. Not an [`emit`](Self::emit):
    /// it is nothing to show, so it leaves a pinned answer alone.
    fn changed(&self, what: &str) {
        self.bus.publish(Event::new(EventKind::Changed, what));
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
    /// `allowed_tools`, `model`, `effort`. `mcp_config` and `mcp_fallback` are always
    /// replaced, with `None` when the module names no server. Vocabulary and respellings are
    /// always replaced. The player's additions for this game go on top ([`advanced`]).
    /// When a module was already active, the warm session carries the old game's prompt
    /// and tools, so the backend is reset (and re-warmed).
    pub fn apply_module(&self, module: GameModule) {
        let (id, name) = (module.id.clone(), module.name.clone());
        let previous = {
            let mut settings = lock(&self.settings);
            let previous = {
                let mut state = lock(&self.state);
                state.last_calls = Some(Arc::default()); // the other game's records
                state.module.replace(module.clone()).map(|m| m.id)
            };
            self.apply_settings(&mut settings, &module);
            settings.start_anew();
            previous
        };
        let same = previous.as_ref() == Some(&id);
        match previous {
            Some(previous) => {
                if same {
                    info!("game module {id}, restarting the session");
                } else {
                    info!("game module {previous} -> {id}, restarting the session");
                }
                self.reset_backend();
            }
            None => info!("game module: {name} ({id})"),
        }
        if !same {
            self.cards.forget();
            self.changed("game");
        }
    }

    /// Lay the names the server taught and the player's additions on the module, for the next
    /// child, the recogniser and the voice (`_apply_settings`).
    fn apply_settings(&self, settings: &mut Settings, module: &GameModule) {
        let drafted = self.drafted(&settings.own, module.clone(), &Map::new());
        settings.problems = drafted.warnings();
        for problem in &settings.problems {
            warn!("advanced settings of {}: {problem}", module.id);
        }
        let Drafted {
            advanced,
            setup,
            listing,
            ..
        } = drafted;
        settings.advanced = advanced;
        settings.listed = listing.map_or_else(String::new, |listing| listing.text());
        let public = &setup.public;
        settings.next = Known {
            heard: (
                public.system_prompt.clone(),
                public.allowed_tools.clone(),
                public.add_dirs.clone(),
                public.restricted,
            ),
            notes: setup.backend.notes.clone(),
        };
        self.backend.configure(setup.backend.clone());
        self.public_backend.configure(setup.public);
        {
            let mut state = lock(&self.state);
            state.cfg.backend = setup.backend;
            state.cfg.stt.vocabulary.clone_from(&setup.vocabulary);
            state.cfg.tts.pronounce.clone_from(&setup.pronounce);
        }
        self.speaker.set_pronounce(setup.pronounce);
        // Last: it waits for a transcription in progress.
        lock(&self.transcriber).set_vocabulary(setup.vocabulary);
    }

    /// `module` with the saved additions and those in `draft` over them, key by key.
    fn drafted(
        &self,
        own: &BackendConfig,
        module: GameModule,
        draft: &Map<String, Value>,
    ) -> Drafted {
        let (mut raw, work_dir) = {
            let cfg = &lock(&self.state).cfg;
            let saved = cfg.advanced.get(&module.id).and_then(Value::as_object);
            (saved.cloned().unwrap_or_default(), cfg.work_dir.clone())
        };
        raw.extend(draft.clone());
        let mut advanced = Advanced::parse(&raw);
        let mut listing = advanced.knowledge_dir.as_deref().map(notes::listing);
        let folder = listing.as_ref().and_then(|listing| listing.root.as_deref());
        if let Some(folder) = folder.or(advanced.knowledge_dir.as_deref())
            && folder.starts_with(advanced::resolved(&work_dir))
        {
            // Every child may read there, also the one that answers for others.
            let problem =
                "knowledge_dir: inside the work directory, ignored; choose another folder";
            advanced.problems.push(problem.to_owned());
            advanced.knowledge_dir = None;
            listing = None;
        }
        let mcp_config = module.mcp_config_path(&work_dir).unwrap_or_else(|e| {
            error!("game module {}: no MCP servers: {e}", module.id);
            None
        });
        let learned = names::load(&self.cache_dir, &module.id);
        let setup = advanced::set_up(
            own,
            &module,
            &learned,
            &advanced,
            listing.as_ref(),
            mcp_config,
        );
        Drafted {
            module,
            advanced,
            setup,
            listing,
        }
    }

    /// What a `prompt` or a `try` is about.
    fn draft(&self, draft: &Draft) -> Result<Drafted, String> {
        let active = lock(&self.state).module.clone();
        let module = match active {
            Some(module) if draft.game.is_empty() || draft.game == module.id => module,
            None if draft.game.is_empty() => return Err("no game module is active".to_owned()),
            _ => games::discover(&paths::user_games_dir())
                .remove(&draft.game)
                .ok_or_else(|| format!("unknown game '{}'", draft.game))?,
        };
        let own = lock(&self.settings).own.clone();
        Ok(self.drafted(&own, module, &draft.advanced))
    }

    /// The config was read again (`settings_changed`). A conversation starts anew only if what
    /// it was told no longer holds, and then with the next question: an answer in progress is
    /// finished.
    fn settings_changed(&self) {
        let Some(module) = lock(&self.state).module.clone() else {
            return;
        };
        let (changed, private) = {
            let mut settings = lock(&self.settings);
            let told = settings.told.clone();
            self.apply_settings(&mut settings, &module);
            let (changed, public) = settings.start_anew();
            if changed {
                self.backend.renew();
            } else {
                settings.told = told; // it goes on, and hears of other files with a question
            }
            if public {
                self.public_backend.renew();
            }
            (changed, settings.advanced.knowledge_is_private())
        };
        if !private {
            self.background("backend-rest", |me| me.public_backend.rest());
        }
        if changed {
            info!("advanced settings changed; the next question starts a new conversation");
            self.background("backend-rewarm", Self::warmup_backend);
        }
    }

    /// Before `tts` takes effect: if others would hear the rest of an answer that may come
    /// from the notes, it is no longer spoken.
    fn channels_change(&self, tts: &TtsConfig) {
        let route = lock(&self.settings).private_route.clone();
        if !route.is_empty() && outputs::others_hear(tts, &route, Desk::look) {
            warn!("no longer speaking that answer: others would hear the notes");
            self.speaker.begin(&[]);
            self.speaker.cancel();
        }
    }

    /// Ask the conversation that may answer on this route (`_answer`).
    ///
    /// What others hear never comes from the player's notes, unless the player allows it: it is
    /// answered by a child that has not got them and never had. Following an instruction is not
    /// enough, and neither is a new prompt: earlier turns would still hold them.
    fn answer(
        &self,
        question: &str,
        images: &[PathBuf],
        route: &[String],
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<(), BackendError> {
        let (private, for_squad) = {
            let mut settings = lock(&self.settings);
            let private = settings.advanced.knowledge_is_private();
            // Before looking who hears it: channels may be moved around at any moment, and
            // channels_change goes by this.
            settings.private_route = if private { route.to_vec() } else { Vec::new() };
            (private, settings.advanced.knowledge_for_squad)
        };
        let desk = || {
            if private {
                Desk::look()
            } else {
                Desk::default()
            }
        };
        let tts = lock(&self.state).cfg.tts.clone();
        if !for_squad && outputs::others_hear(&tts, route, desk) {
            lock(&self.settings).private_route.clear();
            let asked = if lock(&self.state).cfg.backend.notes.is_none() {
                self.backend.ask_aloud(question, images, on_chunk)
            } else {
                Err(BackendError::NotesPrivate)
            };
            return match asked {
                // Or the notes came while this question was waiting.
                Err(BackendError::NotesPrivate) => {
                    self.public_backend.ask_aloud(question, images, on_chunk)
                }
                asked => asked,
            };
        }
        if lock(&self.state).cfg.backend.notes.is_some() {
            // From the first event on. Whether this answer really drew on them, or an earlier one
            // did that it goes on from, nobody can tell.
            on_chunk(Chunk {
                notes: true,
                ..Chunk::default()
            });
        }
        self.backend
            .ask(&self.with_news(question), images, on_chunk)
    }

    /// The question, with the names of the notes if they are not what the conversation was
    /// told: files come and go without a restart (`_with_news`).
    fn with_news(&self, question: &str) -> String {
        let mut settings = lock(&self.settings);
        let (folder, module) = {
            let state = lock(&self.state);
            (state.cfg.backend.notes.clone(), state.module.clone())
        };
        let Some((folder, module)) = folder.zip(module) else {
            return question.to_owned();
        };
        let listing = notes::listing(&folder);
        let text = listing.text();
        if text == settings.told {
            return question.to_owned();
        }
        self.apply_settings(&mut settings, &module); // for the next child
        settings.told = text;
        advanced::notes_changed(question, &listing)
    }

    /// The server has listed the names of the current build: keep them, and if they are news
    /// use them, but never by cutting off an answer (`names_learned`).
    pub fn learn_names(&self, module: &GameModule, names: &Names) {
        match names::save(&self.cache_dir, &module.id, names) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                warn!("could not keep the names of build {}: {e}", names.build);
                return;
            }
        }
        info!(
            "learned {} ores and {} plants and pickups of build {}",
            names.ores.len(),
            names.harvestables.len(),
            names.build
        );
        let deadline = Instant::now() + LEARN_PATIENCE;
        let _quiet = loop {
            // Typed questions do not count as busy, but have looked nothing up yet.
            let busy = Busy::take(&self.busy);
            let quiet = busy.filter(|_| lock(&self.state).last_calls.is_some());
            if quiet.is_some() || Instant::now() > deadline {
                break quiet;
            }
            if self.closing.wait(Duration::from_millis(250)) {
                return;
            }
        };
        let current = lock(&self.state).module.clone();
        if let Some(current) = current.filter(|m| m.id == module.id) {
            self.apply_module(current);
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
        let mut turn = self.cards.begin(self.reaches_squad(&route));
        self.speaker.begin(&route);
        self.emit(EventKind::Answer, "");
        let started = Instant::now();
        let mut answer = String::new();
        let mut calls = Vec::new();
        lock(&self.state).last_calls = None;
        let mut say = |text: &str, last: bool, said: &mut dyn FnMut(&str)| {
            if !text.is_empty() {
                answer.push_str(text);
                self.emit(EventKind::Append, text);
                self.speaker.feed(text);
            }
            if last {
                self.speaker.flush();
            }
            said(&answer);
        };
        let asked = self.answer(question, images, &route, &mut |chunk| {
            if chunk.notes {
                turn.keep_private();
            }
            say(&chunk.text, chunk.last, &mut |answer| {
                turn.found(&chunk.calls, answer, || {
                    lock(&self.state).cfg.backend.clone()
                });
            });
            calls.extend(chunk.calls);
        });
        if let Err(e) = asked {
            error!("backend failed: {e}");
            say(&format!("[backend error] {e}"), true, &mut |_| {});
        }
        let text = answer.trim().to_owned();
        let from = lookups(&calls);
        turn.finish(question, &text, || lock(&self.state).cfg.backend.clone());
        {
            let mut state = lock(&self.state);
            state.last_calls = Some(calls.into());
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
        // Which lookups worked, to tell a wrong answer from a missing one afterwards.
        info!("   from: {from}");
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

        // Before it is shown: the overlay has the question as it is asked.
        let heard = question;
        let question = lock(&self.settings).advanced.correct(&heard);
        if heard != question {
            info!("heard: {heard}");
        }
        info!("Q: {question}");
        lock(&self.state).last_question.clone_from(&question);
        // The question itself is marked for who its answer is for.
        let route = self.route_for(action.as_str());
        let _turn = self.cards.begin(self.reaches_squad(&route));
        self.emit(EventKind::Status, &format!("» {question}"));
        let mut images = Vec::new();
        if let Some(pending) = pending {
            images.extend(pending.shot.recv().ok().flatten());
            if images.is_empty() {
                warn!("no screenshot was taken; asking without one");
            }
        }
        self.ask_with_images(&question, &images, &route);
    }

    /// Drop the warm session and re-warm it in the background (`reset_backend`). Every
    /// reset goes through here, so the next real question does not pay the cold-start
    /// cost.
    pub fn reset_backend(&self) {
        lock(&self.settings).start_anew();
        self.backend.reset();
        self.public_backend.reset();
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

    /// Have `status` say that the models are loading. Before the control socket opens, so that
    /// no early answer passes for one without anything to load.
    pub fn expect_warmup(&self) {
        let loading = || "loading".to_owned();
        *lock(&self.warmup) = Warmup {
            stt: loading(),
            tts: loading(),
        };
    }

    /// Load the speech recogniser and Kokoro and warm the `claude` session, each on a
    /// thread of its own: none of them may hold up the control socket. A question that
    /// arrives first waits for the part it needs. A failure is not fatal: the rest works, and
    /// `status` says so. Call [`expect_warmup`](Self::expect_warmup) first.
    pub fn warmup(&self) {
        self.background("stt-warmup", |me| {
            let loaded = lock(&me.transcriber).warmup();
            lock(&me.warmup).stt = outcome("STT", loaded);
        });
        self.background("tts-warmup", |me| {
            let loaded = me.speaker.warmup();
            lock(&me.warmup).tts = outcome("speech", loaded);
        });
        self.background("backend-warmup", Self::warmup_backend);
    }

    /// Publish the microphone level until the hold that began as `hold` is over. Costs
    /// nothing while nobody watches: without a subscriber for it no thread is started.
    fn start_meter(&self, hold: u64) {
        if !self.bus.wanted(EventKind::Level) {
            return;
        }
        self.background("mic-level", move |me| {
            loop {
                let level = lock(&me.recorder).level();
                {
                    // Published under the lock that ends the hold, so none follows key-up.
                    let state = lock(&me.state);
                    if state.holds != hold || state.press_at.is_empty() {
                        return;
                    }
                    me.bus
                        .publish(Event::new(EventKind::Level, level_text(level)));
                }
                if me.closing.wait(METER_INTERVAL) {
                    return;
                }
            }
        });
    }

    /// Read the `/dev/input` hotkeys in this process, if the config wants any.
    ///
    /// While a UI is attached its process reads them and sends `press` and `release`, so
    /// this one stays out of the way: nobody asks twice. Without a UI the keys still work.
    pub fn start_hotkeys(&self) {
        let mut hotkeys = lock(&self.hotkeys);
        hotkeys.started = true;
        hotkeys.listener = None; // stops the one before
        let cfg = lock(&self.state).cfg.hotkeys.clone();
        if !cfg.enabled {
            debug!("keyboard/HOTAS hotkeys disabled; triggering via the control socket");
            return;
        }
        let me = self.me.clone();
        // The keys whose press was ours to act on.
        let held = Mutex::new(HashSet::new());
        let handler = move |action, pressed| {
            let Some(me) = me.upgrade() else { return };
            let ours = if pressed {
                let alone = me.bus.surface() == Surface::None;
                if alone {
                    lock(&held).insert(action);
                }
                alone
            } else {
                lock(&held).remove(&action)
            };
            if ours {
                me.trigger(action, pressed);
            }
        };
        match Listener::start(&cfg, &hotkeys::Sources::default(), Arc::new(handler)) {
            Ok(listener) => hotkeys.listener = Some(listener),
            Err(why) => error!("hotkeys are off: {why}"),
        }
    }

    /// Serve the pages for OBS as the config now says, or stop: `[obs]`. A port that is taken
    /// costs the pages, and `status` says so.
    pub fn start_pages(&self) {
        let cfg = lock(&self.state).cfg.obs.clone();
        let mut pages = lock(&self.pages);
        if !cfg.enabled {
            *pages = None;
        } else if !matches!(&*pages, Some(Ok(running)) if *running.config() == cfg) {
            *pages = None; // first, so that the port is free
            *pages = Some(Pages::start(cfg, &self.bus));
        }
    }

    fn reaches_squad(&self, channels: &[String]) -> bool {
        self.speaker.enabled() && cards::reaches_squad(&lock(&self.state).cfg.tts, channels)
    }

    /// The answer being given draws on something that is for the user's own eyes. Call it at
    /// any time during the turn: from then on nothing others can see shows any of it, and what
    /// they saw already goes.
    pub fn keep_private(&self) {
        self.cards.keep_private();
        // The pages act on events only, and the next one may be a while off.
        let changed = Event::new(EventKind::Changed, "private");
        self.bus.publish(self.cards.marked(changed));
    }

    /// Have the game's MCP server read its slow data in the background, now and whenever
    /// the game starts, and ask it for the names of the current build.
    pub fn start_prewarm(&self) {
        let me = self.me.clone();
        let active = move || {
            let me = me.upgrade()?;
            let state = lock(&me.state);
            Some((state.module.clone()?, state.cfg.backend.clone()))
        };
        let me = self.me.clone();
        let learned = move |module: &GameModule, names: &Names| {
            if let Some(me) = me.upgrade() {
                me.learn_names(module, names);
            }
        };
        match Prewarmer::start(active, learned) {
            Ok(prewarmer) => *lock(&self.prewarmer) = Some(prewarmer),
            Err(e) => warn!("prewarm is off: {e}"),
        }
    }

    /// Speech from this pipeline still queued or playing.
    pub fn speaking(&self) -> bool {
        self.speaker.busy()
    }

    /// Tell the subscribers, then close the triggers and the microphone, then in Python's
    /// order: speech, then the `claude` session. (The control socket is closed by whoever
    /// owns the `ControlServer`, first.) One failing step must not strand the rest.
    pub fn close(&self) {
        self.closing.set();
        if !self.quitting.load(SeqCst) {
            self.bus.publish(Event::new(EventKind::Quit, ""));
        }
        let steps: [(&str, &dyn Fn()); 9] = [
            ("hotkeys", &|| drop(lock(&self.hotkeys).listener.take())),
            ("prewarm", &|| drop(lock(&self.prewarmer).take())),
            ("microphone", &|| drop(lock(&self.recorder).stop())),
            ("speech", &|| self.speaker.close()),
            ("tried question", &|| self.trials.stop()),
            ("claude session", &|| self.backend.close()),
            ("squad's claude session", &|| self.public_backend.close()),
            ("card", &|| self.cards.close()),
            ("pages", &|| drop(lock(&self.pages).take())),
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

/// A [`Warmup`] field for how loading `what` went.
fn outcome(what: &str, loaded: Result<(), AudioError>) -> String {
    match loaded {
        Ok(()) => "ready".to_owned(),
        Err(e) => {
            error!("{what} warmup failed: {e}");
            format!("failed: {e}")
        }
    }
}

/// The answer's lookups for the log, `<tool> <arguments>; ...`, as the Python daemon writes
/// them: `json.dumps(args, ensure_ascii=False)[:100]`.
pub fn lookups(calls: &[ToolCall]) -> String {
    /// `json.dumps`'s separators.
    struct Spaced;
    impl Formatter for Spaced {
        fn begin_array_value<W: ?Sized + Write>(
            &mut self,
            w: &mut W,
            first: bool,
        ) -> io::Result<()> {
            w.write_all(if first { b"" } else { b", " })
        }
        fn begin_object_key<W: ?Sized + Write>(
            &mut self,
            w: &mut W,
            first: bool,
        ) -> io::Result<()> {
            w.write_all(if first { b"" } else { b", " })
        }
        fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
            w.write_all(b": ")
        }
    }
    if calls.is_empty() {
        return "no lookup".to_owned();
    }
    let one = |call: &ToolCall| {
        let tool = call.name.rsplit("__").next().unwrap_or_default();
        let mut args = Vec::new();
        let written = call
            .args
            .serialize(&mut Serializer::with_formatter(&mut args, Spaced));
        debug_assert!(written.is_ok());
        let args: String = String::from_utf8_lossy(&args).chars().take(100).collect();
        format!("{tool} {args}")
    };
    calls.iter().map(one).collect::<Vec<_>>().join("; ")
}

/// A `level` payload. Five decimals: the overlay tells a silent microphone from a quiet room
/// at 0.0001.
fn level_text(level: Option<f32>) -> String {
    level.map_or_else(String::new, |level| {
        ((f64::from(level.clamp(0.0, 1.0)) * 1e5).round() / 1e5).to_string()
    })
}

impl Engine for Pipeline {
    /// `Pipeline.trigger`, and the `key` and `level` events around it.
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
                self.cards.stop_filling();
                self.emit(EventKind::Hide, "");
            }
            return;
        }

        if pressed {
            let hold = {
                let mut state = lock(&self.state);
                let first = state.press_at.is_empty();
                state.press_at.insert(action, now);
                state.holds += u64::from(first);
                if first {
                    self.bus.publish(Event::new(EventKind::Key, "down"));
                }
                first.then_some(state.holds)
            };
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
            if let Some(hold) = hold {
                self.start_meter(hold);
            }
            return;
        }

        let (held, min_hold) = {
            let mut state = lock(&self.state);
            let pressed_at = state.press_at.remove(&action);
            if pressed_at.is_some() && state.press_at.is_empty() {
                self.bus.publish(Event::new(EventKind::Key, "up"));
            }
            let pressed_at = pressed_at.unwrap_or(now);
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
        let _turn = self.cards.begin(self.reaches_squad(channels));
        self.emit(EventKind::Status, &format!("» {text}"));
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
        self.changed("muted");
    }

    /// `Pipeline.toggle_last_answer`, under the pin lock:
    ///
    /// - pinned: unpin, publish `hide` **directly** (not through `emit`, which would report
    ///   idle while a question is still running) -> `{false, true, "hidden"}`
    /// - no finished exchange yet: publish `show_last ""` -> `{false, false, "no answer yet"}`
    /// - else publish `show_last {"question":..., "answer":...}` and pin only if a connected
    ///   UI has an overlay -> `{pinned, true, "pinned" | "shown in the tray" | "no overlay
    ///   running"}`. Python goes by `overlay.enabled`: its UI is always there.
    fn toggle_last_answer(&self) -> ShowLast {
        let reply = |pinned, has_answer, state: &str| ShowLast {
            pinned,
            has_answer,
            state: state.to_owned(),
        };
        let mut pinned = lock(&self.pinned);
        if self.is_pinned(&pinned) {
            pinned.clear();
            self.bus.publish(Event::new(EventKind::Hide, ""));
            return reply(false, true, "hidden");
        }
        let exchange = lock(&self.state).last_exchange.clone();
        let Some((question, answer)) = exchange else {
            self.bus.publish(Event::new(EventKind::ShowLast, ""));
            return reply(false, false, "no answer yet");
        };
        *pinned = self.bus.overlays();
        let state = match self.bus.surface() {
            _ if !pinned.is_empty() => "pinned",
            Surface::Tray => "shown in the tray",
            _ => "no overlay running",
        };
        self.bus.publish(self.cards.show_last(&question, &answer));
        reply(!pinned.is_empty(), true, state)
    }

    /// In Python the UI's dispatcher clears the pin when it sees this event
    /// (`Dispatcher.drain`). Here a UI is only a socket client, so the daemon does it.
    fn move_overlay(&self) {
        self.emit(EventKind::MoveOverlay, "");
    }

    fn status(&self) -> Status {
        let pinned = self.is_pinned(&lock(&self.pinned));
        let recording = lock(&self.recorder).active();
        let obs = obs::describe(lock(&self.pages).as_ref());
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
            key_held: !state.press_at.is_empty(),
            engine: "gamehaild".to_owned(),
            protocol: PROTOCOL,
            config: cfg.path.display().to_string(),
            warmup: lock(&self.warmup).clone(),
            obs,
        }
    }

    fn card(&self) -> Option<Event> {
        self.cards.event()
    }

    /// `Pipeline.open_page`.
    fn open_page(&self) -> Result<LabPage, String> {
        let (site, calls) = {
            let state = lock(&self.state);
            let module = state.module.as_ref();
            let Some(module) = module.filter(|m| !m.lab.is_empty()) else {
                let name = module.map_or("this game", |m| &m.name);
                return Err(format!("no lab pages for {name}"));
            };
            let calls = state.last_calls.clone();
            let calls = calls.ok_or("still answering the last question")?;
            (module.lab.clone(), calls)
        };
        self.lab.open(&site, &calls)
    }

    fn stop_speaking(&self) -> Result<(), String> {
        self.speaker.cancel();
        Ok(())
    }

    /// The same `hide` as the second press of `show-last`, but never a toggle: what ended
    /// the pin first (a question, another UI) stays as it is.
    fn unpin(&self) -> Result<(), String> {
        let mut pinned = lock(&self.pinned);
        if self.is_pinned(&pinned) {
            self.bus.publish(Event::new(EventKind::Hide, ""));
        }
        pinned.clear();
        Ok(())
    }

    /// Everything is applied but what the running parts were built with: the backend's
    /// mode, the speech model and the work directory. Those are the `restart` keys.
    /// `stt.device` and `compute_type` are not among them, since a restart would not change
    /// them either: this engine has one of each.
    fn reload(&self) -> Result<Reloaded, String> {
        let _one = lock(&self.reloading);
        let fresh = (self.host.load)()?;
        self.channels_change(&fresh.tts);
        let mut settings = lock(&self.settings);
        let (tts, hotkeys_changed, restart) = {
            let mut state = lock(&self.state);
            let state = &mut *state;
            let running = &state.cfg;
            let restart = [
                ("backend.mode", fresh.backend.mode != running.backend.mode),
                ("stt.model", fresh.stt.model != running.stt.model),
                ("stt.language", fresh.stt.language != running.stt.language),
                (
                    "stt.samplerate",
                    fresh.stt.samplerate != running.stt.samplerate,
                ),
                (
                    "stt.max_seconds",
                    fresh.stt.max_seconds != running.stt.max_seconds,
                ),
                ("work_dir", fresh.work_dir != running.work_dir),
            ];
            let restart = restart.iter().filter(|(_, differs)| *differs);
            let restart: Vec<String> = restart.map(|(key, _)| (*key).to_owned()).collect();

            // The user's values first, then the module's and the player's additions on top, as
            // at startup. The work directory is the one that screenshots go to until a restart.
            let mut backend = fresh.backend;
            backend.mode.clone_from(&running.backend.mode);
            backend.add_dirs.retain(|dir| *dir != fresh.work_dir);
            let backend = running_in(backend, &running.work_dir);
            settings.own = backend.clone();
            let mut tts = fresh.tts;
            if state.module.is_some() {
                tts.pronounce.clone_from(&running.tts.pronounce);
            }

            let hotkeys_changed = {
                let but_the_hold = gamehail_control::config::HotkeyConfig {
                    min_hold_ms: running.hotkeys.min_hold_ms,
                    ..fresh.hotkeys.clone()
                };
                but_the_hold != running.hotkeys
            };
            let cfg = &mut state.cfg;
            if state.module.is_none() {
                self.backend.configure(backend.clone());
                cfg.backend = backend;
            }
            cfg.advanced = fresh.advanced;
            cfg.tts = tts.clone();
            cfg.stt.input_device.clone_from(&fresh.stt.input_device);
            cfg.screen = fresh.screen.clone();
            cfg.games = fresh.games;
            cfg.hotkeys = fresh.hotkeys;
            cfg.lab = fresh.lab.clone();
            cfg.obs = fresh.obs;
            // The UI's own; kept only so that the whole config is of one time.
            cfg.overlay = fresh.overlay;
            cfg.ui = fresh.ui;
            (tts, hotkeys_changed, restart)
        };
        drop(settings);
        self.speaker.set_config(tts);
        lock(&self.recorder).set_device(&fresh.stt.input_device);
        self.shots.set_config(fresh.screen);
        self.lab.set_config(fresh.lab);
        if lock(&self.pages).is_some() || lock(&self.state).cfg.obs.enabled {
            self.start_pages();
        }
        self.refresh_module(true);
        self.settings_changed();
        if hotkeys_changed && lock(&self.hotkeys).started {
            self.start_hotkeys();
        }
        if restart.is_empty() {
            info!("config reloaded");
        } else {
            info!("config reloaded; a restart applies {}", restart.join(", "));
        }
        self.changed("config");
        let warnings = lock(&self.settings).problems.clone();
        Ok(Reloaded { restart, warnings })
    }

    fn quit(&self) -> Result<(), String> {
        if self.quitting.swap(true, SeqCst) {
            return Ok(()); // on its way
        }
        info!("asked to quit");
        self.bus.publish(Event::new(EventKind::Quit, "user"));
        self.background("quit", |me| {
            thread::sleep(QUIT_DELAY);
            (me.host.shut_down)();
        });
        Ok(())
    }

    fn devices(&self) -> Result<Devices, String> {
        (self.host.microphones)().map(|inputs| Devices { inputs })
    }

    fn mic_test(&self, test: &MicTest) -> Result<MicResult, String> {
        let failed = |why: &str| format!("could not open this microphone: {why}");
        let _one = Busy::take(&self.testing).ok_or("a microphone test is already running")?;
        // PipeWire would quietly record from the default instead, and the test would praise
        // the wrong microphone.
        if !test.device.is_empty()
            && let Ok(known) = (self.host.microphones)()
            && !known.iter().any(|input| input.id == test.device)
        {
            return Err(failed("it is not connected"));
        }
        let mut microphone = (self.host.open_microphone)(&test.device, test.seconds + 2.0);
        microphone.start().map_err(|e| failed(&e.to_string()))?;
        let closing = self.closing.wait(Duration::from_secs_f64(test.seconds));
        let audio = microphone.stop();
        if closing {
            return Err("gamehail is shutting down".to_owned());
        }
        let mut result = MicResult {
            peak: f64::from(audio.peak()),
            seconds: audio.seconds(),
            text: String::new(),
            failed: String::new(),
        };
        if !audio.samples.is_empty() {
            match lock(&self.transcriber).transcribe(&audio) {
                Ok(text) => result.text = text,
                Err(e) => result.failed = e.to_string(),
            }
        }
        Ok(result)
    }

    fn say(&self, sample: &Sample) -> Result<SampleResult, String> {
        let voice = Some(&sample.voice).filter(|voice| !voice.is_empty());
        let spoken = self.speaker.sample(&speaker::Sample {
            sentences: sample.sentences.clone(),
            channel: TtsChannel {
                name: "sample".to_owned(),
                target: sample.target.clone(),
                app_name: sample.app_name.clone(),
                volume: sample.volume,
                voice_model: voice.map(PathBuf::from),
                enabled: true,
            },
            length_scale: sample.length_scale,
            peak: sample.peak,
        });
        spoken
            .map(|speaker::Sampled { played, stopped }| SampleResult { played, stopped })
            .map_err(|e| e.to_string())
    }

    fn stop_sample(&self) -> Result<(), String> {
        self.speaker.stop_sample();
        Ok(())
    }

    fn prompt(&self, draft: &Draft) -> Result<PromptView, String> {
        let drafted = self.draft(draft)?;
        let tts = lock(&self.state).cfg.tts.clone();
        let heard = outputs::shared_channels(&tts, &Desk::look());
        Ok(drafted.view(heard.into_iter().map(str::to_owned).collect()))
    }

    fn try_question(
        &self,
        question: &str,
        draft: &Draft,
        left: &dyn Fn() -> bool,
    ) -> Result<Tried, String> {
        let start = |setup: &Setup| (self.try_backend)(setup.backend.clone());
        let over = || left() || self.closing.is_set();
        self.trials.run(
            || self.draft(draft),
            start,
            question,
            drafts::TIME_LIMIT,
            &over,
        )
    }

    fn stop_trying(&self) -> Result<(), String> {
        self.trials.stop();
        Ok(())
    }
}

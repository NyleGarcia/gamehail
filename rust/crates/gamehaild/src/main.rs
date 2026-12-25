//! `gamehaild`: the headless gamehail daemon.
//!
//! ```text
//! gamehaild run [-c CONFIG] [-P PROFILE] [--mode persistent|oneshot] [--model M]
//!               [-g GAME] [--socket PATH] [--hotkeys] [--no-warmup] [-v]
//! gamehaild ask QUESTION... [--image I]... [--channel C]... [--broadcast] [--no-tts]
//! gamehaild say TEXT... [--channel C]...    speak a phrase to check the routing
//! gamehaild ctl <press|release|ask|cancel|reset|mute|status|move-overlay|show-last|open-page
//!                |stop-speaking|unpin|reload|quit|devices|mic-test|say|stop-sample
//!                |prompt|try|stop-trying>
//!               [ARG...] [--route R] [--channel C]... [--socket PATH] [--json]
//! gamehaild events [--ui overlay|tray] [--events key,level,changed,card] [--socket PATH]
//!                                           print the subscribe stream, one JSON per line
//! gamehaild games | channels | devices      what `gamehail games` / `channels` / `devices` print
//! ```
//!
//! `run` is `gamehail run` without the tray and the overlay window, which `gamehail ui`
//! shows from a process of its own: same config files, same game modules, same socket. It
//! refuses to start while another daemon holds the socket, so it can never run beside the
//! Python one by accident.

use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::PathBuf,
    process::{Command as Process, ExitCode, Stdio},
    sync::Arc,
    time::Duration,
};

use clap::{Args, Parser, Subcommand, ValueEnum};
use gamehail_audio::{
    Audio, AudioError,
    capture::{self, CommandRecorder},
    speaker::Speaker,
    stt::{self, Transcriber},
};
use gamehail_control::{
    client,
    config::{self, Config},
    events::EventBus,
    games, paths,
    protocol::{
        Action, Command, Draft, EventKind, InputDevice, MicTest, Sample, SubscribeOptions, Surface,
    },
    server::{ControlServer, Engine, ServerError},
};
use gamehaild::{
    backend::{Persistent, make_backend},
    bridge, hotkeys,
    lab::Lab,
    notes,
    pipeline::{Host, Parts, Pipeline, resolve_running},
    screen::{self, Screenshotter},
};
use log::{error, info};
use signal_hook::{
    consts::{SIGTERM, TERM_SIGNALS},
    iterator::Signals,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// How long `ctl` waits for a reply, as `gamehail ctl` does.
const CTL_TIMEOUT: Duration = Duration::from_secs(30);
/// The same for a sample or a microphone test, which are answered when they are done.
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Parser)]
#[command(name = "gamehaild", version, about = "Headless gamehail daemon")]
struct Cli {
    #[command(subcommand)]
    command: Sub,
}

#[derive(Subcommand)]
enum Sub {
    /// Start the daemon
    Run {
        #[command(flatten)]
        common: Common,
        /// Skip loading the models and warming the claude session
        #[arg(long)]
        no_warmup: bool,
        /// Also listen on /dev/input (off by default: the socket is the trigger)
        #[arg(long)]
        hotkeys: bool,
        /// Control socket path [default: $GAMEHAIL_SOCKET, else the runtime directory]
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Ask one typed question (no mic)
    Ask {
        #[command(flatten)]
        common: Common,
        #[arg(required = true)]
        question: Vec<String>,
        /// Attach an image path (repeatable)
        #[arg(long)]
        image: Vec<PathBuf>,
        /// Speak on this audio channel (repeatable) [default: the ask_voice route]
        #[arg(long)]
        channel: Vec<String>,
        /// Use the ask_broadcast route (you + the squad)
        #[arg(long)]
        broadcast: bool,
        #[arg(long)]
        no_tts: bool,
    },
    /// Speak a test phrase on given channels
    Say {
        #[command(flatten)]
        common: Common,
        #[arg(required = true)]
        text: Vec<String>,
        /// Channel name (repeatable) [default: the ask_broadcast route]
        #[arg(long)]
        channel: Vec<String>,
    },
    /// Drive a running daemon (for decks and scripts)
    Ctl {
        command: CtlCommand,
        /// Action name, question or sample text, on/off, or a microphone
        arg: Vec<String>,
        /// Route name for `ask` [default: ask_voice]
        #[arg(long)]
        route: Option<String>,
        /// Explicit channel (repeatable)
        #[arg(long)]
        channel: Vec<String>,
        /// Control socket path
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Print the raw reply
        #[arg(long)]
        json: bool,
    },
    /// Print a running daemon's events, one JSON object per line
    Events {
        /// Count as a UI that has this
        #[arg(long)]
        ui: Option<UiSurface>,
        /// Extra kinds, comma-separated
        #[arg(long, value_delimiter = ',')]
        events: Vec<ExtraEvent>,
        /// Control socket path
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// List game modules and which is active
    Games {
        #[command(flatten)]
        common: Common,
    },
    /// Show audio channels, routes and sinks
    Channels {
        #[command(flatten)]
        common: Common,
    },
    /// List the keyboards and controllers hotkeys can be read from
    Devices,
    /// Pass a `claude` child's messages on to a hosted MCP server, and end its session there
    #[command(name = bridge::COMMAND, hide = true)]
    McpBridge { config: PathBuf, server: String },
    /// Let a `claude` child open the player's notes in this folder, and nothing else
    #[command(name = notes::COMMAND, hide = true)]
    NotesMcp { folder: PathBuf },
}

#[derive(Clone, Copy, ValueEnum)]
enum UiSurface {
    Overlay,
    Tray,
}

#[derive(Clone, Copy, ValueEnum)]
enum ExtraEvent {
    Key,
    Level,
    Changed,
    Card,
}

#[derive(Args)]
struct Common {
    /// Path to config.toml
    #[arg(short, long)]
    config: Option<PathBuf>,
    /// Config profile to use
    #[arg(short = 'P', long)]
    profile: Option<String>,
    /// Override backend mode
    #[arg(long, value_parser = ["persistent", "oneshot"])]
    mode: Option<String>,
    /// Override model (sonnet, opus, haiku, ...)
    #[arg(long)]
    model: Option<String>,
    /// Pin a game module instead of detecting one (see `gamehaild games`)
    #[arg(short, long)]
    game: Option<String>,
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum CtlCommand {
    Press,
    Release,
    Ask,
    Cancel,
    Reset,
    Mute,
    Status,
    MoveOverlay,
    ShowLast,
    OpenPage,
    /// Stop speaking, leaving the overlay up
    StopSpeaking,
    Unpin,
    /// Read the config files again
    Reload,
    /// Shut the daemon and its UIs down
    Quit,
    /// List the microphones
    Devices,
    /// Record three seconds and transcribe them
    MicTest,
    /// Speak a sample on the default output
    Say,
    StopSample,
    /// Show the prompt as it is used
    Prompt,
    /// Answer a question silently, in a conversation of its own
    Try,
    StopTrying,
}

/// What the command line says instead of the config files, also after a `reload`.
#[derive(Clone, Default)]
struct Overrides {
    mode: Option<String>,
    model: Option<String>,
    game: Option<String>,
    hotkeys: bool,
    no_tts: bool,
}

impl Overrides {
    fn apply(self, cfg: &mut Config) {
        if let Some(mode) = self.mode {
            cfg.backend.mode = mode;
        }
        if let Some(model) = self.model {
            cfg.backend.model = model;
        }
        if let Some(game) = self.game {
            cfg.games.override_id = game;
        }
        cfg.hotkeys.enabled |= self.hotkeys;
        cfg.tts.enabled &= !self.no_tts;
    }
}

impl Common {
    fn load(self) -> Result<Config> {
        self.load_with(|_| {}).map(|(cfg, _)| cfg)
    }

    /// The config, and what was put on top of the files. `more` adds a subcommand's own.
    fn load_with(self, more: impl FnOnce(&mut Overrides)) -> Result<(Config, Overrides)> {
        start_logging(self.verbose);
        let mut cfg = config::load(self.config.as_deref(), self.profile.as_deref())?;
        let mut overrides = Overrides {
            mode: self.mode,
            model: self.model,
            game: self.game,
            ..Overrides::default()
        };
        more(&mut overrides);
        overrides.clone().apply(&mut cfg);
        Ok((cfg, overrides))
    }
}

/// Log lines as the Python daemon writes them, to stderr:
/// `21:14:06 INFO    gamehaild::pipeline: game module: Star Citizen (star-citizen)`.
struct Logger;

static LOGGER: Logger = Logger;

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        // The libraries have a lot to say that only their authors need.
        metadata.target().starts_with("gamehail") || metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = match record.level() {
            log::Level::Warn => "WARNING",
            other => other.as_str(),
        };
        let time = jiff::Zoned::now().strftime("%H:%M:%S");
        // One write, so lines from different threads do not mix; a closed stderr is no
        // reason to stop.
        let line = format!("{time} {level:<7} {}: {}\n", record.target(), record.args());
        let _ = io::stderr().write_all(line.as_bytes());
    }

    fn flush(&self) {}
}

fn start_logging(verbose: bool) {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(if verbose {
            log::LevelFilter::Debug
        } else {
            log::LevelFilter::Info
        });
    }
}

/// Stands in for speech-to-text that the config rules out: voice questions are answered
/// with the reason, everything else works.
struct NoTranscriber(String);

impl Transcriber for NoTranscriber {
    fn warmup(&mut self) -> std::result::Result<(), AudioError> {
        Err(AudioError::Unavailable(self.0.clone()))
    }

    fn transcribe(&mut self, _audio: &Audio) -> std::result::Result<String, AudioError> {
        Err(AudioError::Unavailable(self.0.clone()))
    }

    fn set_vocabulary(&mut self, _terms: Vec<String>) {}

    fn device(&self) -> &str {
        "none"
    }
}

/// The real microphones, config files and process. `cfg` is what the daemon starts with: a
/// reload reads the same file and the same profile.
fn host(cfg: &Config, overrides: Overrides) -> Host {
    let (path, profile, stt) = (cfg.path.clone(), cfg.profile.clone(), cfg.stt.clone());
    Host {
        load: Box::new(move || {
            let loaded = config::load(Some(&path), Some(&profile)).map_err(|e| {
                // The parser shows the line it stopped at; a reply is one line.
                let reason = e.to_string();
                let words = reason.split_whitespace().collect::<Vec<_>>().join(" ");
                format!("config: {words}")
            });
            let mut cfg = loaded?;
            overrides.clone().apply(&mut cfg);
            Ok(cfg)
        }),
        microphones: Box::new(|| {
            let sources = capture::input_devices().map_err(|e| e.to_string())?;
            let device = |s: capture::Source| InputDevice {
                id: s.id,
                name: s.name,
            };
            Ok(sources.into_iter().map(device).collect())
        }),
        open_microphone: Box::new(move |device, max_seconds| {
            Box::new(CommandRecorder::pipewire(&config::SttConfig {
                input_device: device.to_owned(),
                max_seconds,
                ..stt.clone()
            }))
        }),
        shut_down: Box::new(|| {
            if let Err(e) = signal_hook::low_level::raise(SIGTERM) {
                error!("cannot shut down: {e}");
            }
        }),
    }
}

fn build(cfg: Config, overrides: Overrides, bus: EventBus) -> Result<Arc<Pipeline>> {
    let transcriber = stt::open(&cfg.stt).unwrap_or_else(|e| {
        error!("no speech-to-text: {e}");
        Box::new(NoTranscriber(e.to_string()))
    });
    Ok(Pipeline::new(Parts {
        backend: make_backend(cfg.backend.clone())?,
        public_backend: make_backend(cfg.backend.clone())?,
        try_backend: Box::new(|cfg| Arc::new(Persistent::new(cfg))),
        recorder: Box::new(CommandRecorder::pipewire(&cfg.stt)),
        transcriber,
        speaker: Speaker::new(cfg.tts.clone()),
        shots: Screenshotter::new(cfg.screen.clone(), &cfg.work_dir),
        resolve: Box::new(resolve_running),
        lab: Lab::new(cfg.lab.clone()),
        host: host(&cfg, overrides),
        cache_dir: paths::cache_dir(),
        bus,
        cfg,
    }))
}

fn run(
    cfg: Config,
    overrides: Overrides,
    no_warmup: bool,
    socket: Option<PathBuf>,
) -> Result<ExitCode> {
    // Before anything is started, so that no early SIGTERM can skip the shutdown below.
    let mut signals = Signals::new(TERM_SIGNALS)?;
    let bus = EventBus::new();
    let (mode, model) = (cfg.backend.mode.clone(), cfg.backend.model.clone());
    let mut triggers = String::new();
    if cfg.hotkeys.enabled {
        let keys = &cfg.hotkeys;
        triggers = format!(
            " | keys {}/{}/{}",
            keys.ask_voice, keys.ask_screen, keys.ask_broadcast
        );
    }
    let pipeline = build(cfg, overrides, bus.clone())?;
    let path = socket.unwrap_or_else(paths::socket_path);
    if !no_warmup {
        pipeline.expect_warmup();
    }

    // The socket is the primary trigger, so a daemon that cannot bind it has nothing to
    // listen to. First, so that a second daemon is turned away before it starts a claude session.
    let engine: Arc<dyn Engine> = pipeline.clone();
    let server = match ControlServer::start(&path, engine, bus.clone()) {
        Ok(server) => server,
        Err(e) => {
            error!("cannot start: {e}");
            if matches!(e, ServerError::AlreadyRunning(_)) {
                error!(
                    "stop the running one first, or point this one elsewhere with GAMEHAIL_SOCKET"
                );
            }
            pipeline.close();
            return Ok(ExitCode::FAILURE);
        }
    };
    pipeline.start_hotkeys();
    pipeline.start_pages();
    if !no_warmup {
        pipeline.warmup();
    }
    pipeline.start_prewarm();
    let game = pipeline.status().game;
    info!(
        "gamehail up | game={} backend={mode} model={model} | triggers: socket {}{triggers}",
        if game.is_empty() { "none" } else { &game },
        path.display()
    );

    std::thread::Builder::new()
        .name("print-events".to_owned())
        .spawn(move || print_events(&bus))?;

    signals.forever().next();
    info!("shutting down");
    std::thread::spawn(move || {
        // Asked again while closing: whoever it is does not want to wait.
        signals.forever().next();
        std::process::exit(1);
    });
    server.close();
    pipeline.close();
    info!("stopped");
    Ok(ExitCode::SUCCESS)
}

/// What a headless Python daemon prints: every status and answer.
fn print_events(bus: &EventBus) {
    loop {
        let events = bus.subscribe();
        while let Ok(event) = events.recv_timeout(Duration::MAX) {
            if let Some(event) = event
                && matches!(event.kind, EventKind::Status | EventKind::Answer)
                && !event.payload.is_empty()
            {
                let _ = writeln!(io::stdout(), "{}", event.payload);
            }
        }
        // Cut off: stdout was stuck for thousands of events. Carry on from here.
    }
}

fn say(cfg: &Config, text: &str, channels: Vec<String>) -> ExitCode {
    let speaker = Speaker::new(cfg.tts.clone());
    if let Some(reason) = speaker.unavailable_reason() {
        eprintln!("tts unavailable: {reason}");
        return ExitCode::FAILURE;
    }
    let route = if channels.is_empty() {
        let route = cfg.tts.routes.get(Action::AskBroadcast.as_str()).cloned();
        route.unwrap_or_else(|| vec!["me".to_owned()])
    } else {
        channels
    };
    speaker.begin(&route);
    speaker.feed(text);
    speaker.flush();
    println!("speaking on: {}", route.join(", "));
    finish_speaking(|| speaker.busy());
    speaker.close();
    ExitCode::SUCCESS
}

fn finish_speaking(busy: impl Fn() -> bool) {
    while busy() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn list_games(cfg: &Config) -> ExitCode {
    let modules = games::discover(&paths::user_games_dir());
    if modules.is_empty() {
        eprintln!("no game modules found");
        return ExitCode::FAILURE;
    }
    let processes = games::running_processes();
    let detected = games::detect(&modules, &processes).map(|m| &m.id);
    let pinned = &cfg.games.override_id;
    let active = games::resolve(
        &modules,
        &processes,
        &cfg.games.default,
        cfg.games.auto_switch,
        Some(pinned),
    )
    .map(|m| &m.id);
    for module in modules.values() {
        let mut marks = Vec::new();
        if detected == Some(&module.id) {
            marks.push("running");
        }
        let is_active = active == Some(&module.id);
        if is_active {
            marks.push("active");
        }
        let servers = if !module.mcp.is_empty() {
            module.mcp.keys().cloned().collect::<Vec<_>>().join(", ")
        } else if module.mcp_config.is_some() {
            "file".to_owned()
        } else {
            "-".to_owned()
        };
        let marks = if marks.is_empty() {
            String::new()
        } else {
            format!("({})", marks.join(", "))
        };
        println!(
            "{} {:<16} {:<22} mcp: {servers:<12} {marks}",
            if is_active { '*' } else { ' ' },
            module.id,
            module.name,
        );
    }
    if !pinned.is_empty() {
        println!("\npinned to {pinned} by config/--game; detection is ignored.");
    } else if detected.is_none() {
        println!(
            "\nno game running; using the default ({}). Pin one with --game or [games] override.",
            cfg.games.default
        );
    }
    ExitCode::SUCCESS
}

/// The names of PipeWire's sinks; empty when `pactl` cannot tell.
fn sinks() -> BTreeSet<String> {
    let listed = Process::new("pactl")
        .args(["list", "short", "sinks"])
        .stderr(Stdio::null())
        .output();
    let listed = listed.map(|out| out.stdout).unwrap_or_default();
    String::from_utf8_lossy(&listed)
        .lines()
        .filter_map(|line| line.split('\t').nth(1).map(str::to_owned))
        .collect()
}

fn list_channels(cfg: &Config) -> ExitCode {
    let sinks = sinks();
    println!("player: {}", cfg.tts.player);
    println!("channels:");
    for channel in &cfg.tts.channels {
        let known = if sinks.contains(&channel.target) || channel.target == "default" {
            ""
        } else {
            "  [sink not found]"
        };
        println!(
            "  {} {:<10} -> {:<24} app={} vol={:?}{known}",
            if channel.enabled { "on " } else { "off" },
            channel.name,
            channel.target,
            channel.app_name,
            channel.volume,
        );
        if let Some(voice) = &channel.voice_model {
            println!("      voice: {}", voice.display());
        }
    }
    println!("routes:");
    for (action, names) in &cfg.tts.routes {
        println!("  {action:<14} -> {}", names.join(", "));
    }
    if !sinks.is_empty() {
        println!("available sinks:");
        for name in &sinks {
            println!("  {name}");
        }
    }
    ExitCode::SUCCESS
}

/// The command for `ctl NAME ARG...`, or what is wrong with it.
fn ctl_command(
    name: CtlCommand,
    args: &[String],
    route: Option<String>,
    channels: Vec<String>,
) -> std::result::Result<Command, String> {
    let action = || {
        let name = args.first().map_or("ask_voice", String::as_str);
        Action::from_name(name).ok_or_else(|| format!("unknown action '{name}'"))
    };
    Ok(match name {
        CtlCommand::Press => Command::Press(action()?),
        CtlCommand::Release => Command::Release(action()?),
        CtlCommand::Ask => Command::Ask {
            text: args.join(" "),
            route,
            channels: Some(channels).filter(|c| !c.is_empty()),
        },
        CtlCommand::Cancel => Command::Cancel,
        CtlCommand::Reset => Command::Reset,
        CtlCommand::Mute => Command::Mute {
            on: !args
                .first()
                .is_some_and(|a| matches!(a.as_str(), "off" | "false" | "0")),
        },
        CtlCommand::Status => Command::Status,
        CtlCommand::MoveOverlay => Command::MoveOverlay,
        CtlCommand::ShowLast => Command::ShowLast,
        CtlCommand::OpenPage => Command::OpenPage,
        CtlCommand::StopSpeaking => Command::StopSpeaking,
        CtlCommand::Unpin => Command::Unpin,
        CtlCommand::Reload => Command::Reload,
        CtlCommand::Quit => Command::Quit,
        CtlCommand::Devices => Command::Devices,
        CtlCommand::MicTest => Command::MicTest(MicTest {
            device: args.first().cloned().unwrap_or_default(),
            seconds: MicTest::DEFAULT_SECONDS,
        }),
        CtlCommand::Say => Command::Say(Sample {
            sentences: vec![args.join(" ")],
            ..Sample::default()
        }),
        CtlCommand::StopSample => Command::StopSample,
        CtlCommand::Prompt => Command::Prompt(Draft::default()),
        CtlCommand::Try => Command::Try {
            question: args.join(" "),
            draft: Draft::default(),
        },
        CtlCommand::StopTrying => Command::StopTrying,
    })
}

fn no_daemon(error: client::ClientError) -> String {
    format!("no running gamehail on the control socket: {error}")
}

fn ctl(command: &Command, socket: Option<PathBuf>, json: bool) -> Result<ExitCode> {
    let socket = socket.unwrap_or_else(paths::socket_path);
    let (timeout, has_more_to_say) = match command {
        Command::MicTest(_) | Command::Say(_) | Command::Try { .. } => (SAMPLE_TIMEOUT, true),
        Command::Reload | Command::Devices | Command::Prompt(_) => (CTL_TIMEOUT, true),
        _ => (CTL_TIMEOUT, false),
    };
    let reply = client::send(command, &socket, timeout).map_err(no_daemon)?;
    let (summary, code) = client::summarise(&reply);
    if json || (has_more_to_say && code == 0) {
        println!("{}", serde_json::to_string_pretty(&reply)?);
    } else {
        println!("{summary}");
    }
    Ok(if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn list_devices() -> ExitCode {
    for (path, name) in hotkeys::list_input_devices(&hotkeys::Sources::default()) {
        println!("{}\t{name}", path.display());
    }
    ExitCode::SUCCESS
}

fn events(options: &SubscribeOptions, socket: Option<PathBuf>) -> Result<ExitCode> {
    let socket = socket.unwrap_or_else(paths::socket_path);
    let mut stream = client::subscribe_with(options, &socket, CTL_TIMEOUT).map_err(no_daemon)?;
    let mut out = io::stdout();
    writeln!(out, "{}", serde_json::to_string(&stream.status)?)?;
    while let Some(event) = stream.next_event()? {
        writeln!(out, "{}", serde_json::to_string(&event)?)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn dispatch(command: Sub) -> Result<ExitCode> {
    match command {
        Sub::Run {
            common,
            no_warmup,
            hotkeys,
            socket,
        } => {
            let (cfg, overrides) = common.load_with(|o| o.hotkeys = hotkeys)?;
            run(cfg, overrides, no_warmup, socket)
        }
        Sub::Ask {
            common,
            question,
            image,
            channel,
            broadcast,
            no_tts,
        } => {
            let (cfg, overrides) = common.load_with(|o| o.no_tts = no_tts)?;
            let images = image
                .iter()
                .map(|image| screen::adopt(&cfg.work_dir, image));
            let images = images
                .collect::<io::Result<Vec<_>>>()
                .map_err(|e| format!("cannot read the image: {e}"))?;
            let pipeline = build(cfg, overrides, EventBus::new())?;
            let channels = if channel.is_empty() && broadcast {
                pipeline.route_for(Action::AskBroadcast.as_str())
            } else {
                channel
            };
            let answer = pipeline.ask_with_images(&question.join(" "), &images, &channels);
            println!("{answer}");
            // Python closes at once here, which cuts the spoken answer off.
            finish_speaking(|| pipeline.speaking());
            pipeline.close();
            Ok(ExitCode::from(u8::from(answer.is_empty())))
        }
        Sub::Say {
            common,
            text,
            channel,
        } => Ok(say(&common.load()?, &text.join(" "), channel)),
        Sub::Ctl {
            command,
            arg,
            route,
            channel,
            socket,
            json,
        } => match ctl_command(command, &arg, route, channel) {
            Ok(command) => ctl(&command, socket, json),
            Err(reason) => {
                println!("{reason}");
                Ok(ExitCode::FAILURE)
            }
        },
        Sub::Events {
            ui,
            events: extra,
            socket,
        } => {
            let options = SubscribeOptions {
                ui: match ui {
                    None => Surface::None,
                    Some(UiSurface::Tray) => Surface::Tray,
                    Some(UiSurface::Overlay) => Surface::Overlay,
                },
                events: extra
                    .into_iter()
                    .map(|kind| match kind {
                        ExtraEvent::Key => EventKind::Key,
                        ExtraEvent::Level => EventKind::Level,
                        ExtraEvent::Changed => EventKind::Changed,
                        ExtraEvent::Card => EventKind::Card,
                    })
                    .collect(),
            };
            events(&options, socket)
        }
        Sub::Devices => Ok(list_devices()),
        Sub::McpBridge { config, server } => {
            bridge::run(&config, &server)?;
            Ok(ExitCode::SUCCESS)
        }
        Sub::NotesMcp { folder } => {
            notes::run(&folder)?;
            Ok(ExitCode::SUCCESS)
        }
        Sub::Games { common } => Ok(list_games(&common.load()?)),
        Sub::Channels { common } => Ok(list_channels(&common.load()?)),
    }
}

fn main() -> ExitCode {
    dispatch(Cli::parse().command).unwrap_or_else(|e| {
        eprintln!("gamehaild: {e}");
        ExitCode::FAILURE
    })
}

//! Have a game's MCP server read its slow data before the pilot asks for it
//! (`src/gamehail/prewarm.py`).
//!
//! starorg-codex extracts datasets from the game's archive the first time a tool needs
//! them, 10-30 s each, and keeps them on disk until the archive changes. A game patch
//! changes it, sometimes under the same version number, and then the first question of each
//! kind waited: 72 s for "where can I buy a P8-AR" (four datasets in a row).
//!
//! A module lists cheap calls that between them touch every dataset (`prewarm`). They run in
//! a separate, short-lived server process when the daemon starts and again whenever the game
//! appears; once the cache is warm a full pass takes a second or two.

use std::{
    collections::HashSet,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        mpsc::{Receiver, RecvTimeoutError, channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use gamehail_control::{
    config::BackendConfig,
    games::{self, GameModule},
};
use log::{info, warn};
use serde_json::{Value, json};

use crate::{
    Stop,
    mcp::{self, Hosted, field, plain},
    names::{self, Names},
    terminate,
};

/// The longest one call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(180);
/// How often the process table is looked at for the game.
const POLL: Duration = Duration::from_secs(20);
/// The archive is touched while the game starts; let that settle.
const SETTLE: Duration = Duration::from_secs(30);
/// How long a hosted server may stay silent when asked for its names.
const HOSTED_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest a shutdown waits for a pass to end: a local server gets 5 s to.
const CLOSE_PATIENCE: Duration = Duration::from_secs(6);
/// How soon a call under way notices the shutdown.
const STOP_POLL: Duration = Duration::from_millis(250);
/// Below the game, but not idle-only: the pilot may be about to ask.
const NICE: i32 = 10;

/// Whether the assistant may call this tool of this server.
pub(crate) fn may_use(allowed: &[String], server: &str, tool: &str) -> bool {
    let whole = format!("mcp__{server}");
    let one = format!("{whole}__{tool}");
    allowed.iter().any(|a| *a == whole || *a == one)
}

/// A server being spoken to over its stdin and stdout.
struct Session<'a> {
    stdin: ChildStdin,
    /// Its JSON lines; the channel closes with its stdout.
    replies: Receiver<Value>,
    stop: &'a Stop,
}

impl Session<'_> {
    fn send(&mut self, message: &Value) -> io::Result<()> {
        self.stdin.write_all(format!("{message}\n").as_bytes())?;
        self.stdin.flush()
    }

    /// Send a request and wait for its answer. `None` when none came: the server ended,
    /// took too long, or the daemon is closing.
    fn request(&mut self, id: usize, method: &str, params: &Value) -> io::Result<Option<Value>> {
        let request = json!({"jsonrpc": "2.0", "method": method, "params": params, "id": id});
        self.send(&request)?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        while !self.stop.is_set() && Instant::now() < deadline {
            match self.replies.recv_timeout(STOP_POLL) {
                Ok(reply) if reply["id"] == id => return Ok(Some(reply)),
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
        Ok(None)
    }

    /// Make the calls in order, putting each answer's `result` in `results`.
    fn calls(&mut self, calls: &[(String, Value)], results: &mut Vec<Value>) -> io::Result<()> {
        let hello = json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "gamehail-prewarm", "version": "1"},
        });
        if self.request(1, "initialize", &hello)?.is_none() {
            return Ok(());
        }
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        for (n, (tool, arguments)) in calls.iter().enumerate() {
            let started = Instant::now();
            let params = json!({"name": tool, "arguments": arguments});
            let Some(mut reply) = self.request(n + 2, "tools/call", &params)? else {
                break;
            };
            results.push(reply["result"].take());
            let took = started.elapsed();
            if took > Duration::from_secs(2) {
                info!(
                    "prewarm: {tool} read game data in {:.0}s",
                    took.as_secs_f64()
                );
            }
        }
        Ok(())
    }
}

/// Start `server` (an entry of `mcpServers`), make the calls in order and end it. Returns the
/// `result` of each that was answered, null for an error reply; the error is a server that
/// could not be started.
pub fn run(server: &Value, calls: &[(String, Value)], stop: &Stop) -> io::Result<Vec<Value>> {
    let mut command = Command::new(plain(&server["command"]));
    command.args(server["args"].as_array().into_iter().flatten().map(plain));
    for (name, value) in server["env"].as_object().into_iter().flatten() {
        command.env(name, plain(value));
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    be_nice(&child);
    let stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    let (tx, replies) = channel();
    let reader = thread::Builder::new()
        .name("prewarm-read".to_owned())
        .spawn(move || {
            for line in BufReader::new(stdout).split(b'\n') {
                let Ok(line) = line else { return };
                // Anything else it prints is not for us.
                if let Ok(reply) = serde_json::from_slice(&line)
                    && tx.send(reply).is_err()
                {
                    return;
                }
            }
        });
    let mut results = Vec::new();
    let mut session = Session {
        stdin,
        replies,
        stop,
    };
    let done = reader.and_then(|_| session.calls(calls, &mut results));
    if let Err(e) = done {
        warn!("prewarm stopped: {e}");
    }
    drop(session); // closes its stdin
    terminate(&mut child, Duration::from_secs(5));
    Ok(results)
}

/// The child has only just been started; the threads it will make inherit this.
fn be_nice(child: &Child) {
    let pid = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    if let Some(pid) = pid
        && let Err(e) = rustix::process::setpriority_process(Some(pid), NICE)
    {
        warn!("prewarm runs at normal priority: {e}");
    }
}

/// The module's `detect` strings that match a running process.
fn running(module: &GameModule, processes: &[String]) -> HashSet<String> {
    let names: Vec<String> = processes.iter().map(|p| p.to_lowercase()).collect();
    let matches = |needle: &&String| {
        let needle = needle.to_lowercase();
        names.iter().any(|name| name.contains(&needle))
    };
    module.detect.iter().filter(matches).cloned().collect()
}

/// Calls `warm` at startup and each time the active module's game appears, until stopped.
fn watch(
    stop: &Stop,
    (poll, settle): (Duration, Duration),
    module: impl Fn() -> Option<GameModule>,
    processes: impl Fn() -> Vec<String>,
    warm: impl Fn(&GameModule),
) {
    let mut warmed: Option<String> = None;
    let mut seen = HashSet::new();
    while !stop.is_set() {
        if let Some(module) = module().filter(|m| !m.prewarm.is_empty()) {
            // By process, not "is the game detected": the launcher counts as the game too,
            // and is usually open long before the game itself starts.
            let now = running(&module, &processes());
            let started = !now.is_subset(&seen);
            if started || warmed.as_ref() != Some(&module.id) {
                if started && warmed.is_some() && stop.wait(settle) {
                    return;
                }
                warm(&module);
                warmed = Some(module.id);
            }
            seen = now;
        }
        stop.wait(poll);
    }
}

/// Runs the active module's calls at startup and each time its game appears. Dropping it
/// is [`close`](Self::close).
pub struct Prewarmer {
    stop: Arc<Stop>,
    thread: Option<JoinHandle<()>>,
}

impl Prewarmer {
    /// `active` returns the module in use and the settings its `claude` is started with.
    /// `learned` gets the names a server lists, if the module says one can, after each pass.
    pub fn start(
        active: impl Fn() -> Option<(GameModule, BackendConfig)> + Send + 'static,
        learned: impl Fn(&GameModule, &Names) + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(Stop::default());
        let thread = thread::Builder::new().name("prewarm".to_owned()).spawn({
            let stop = Arc::clone(&stop);
            move || {
                let warm = |module: &GameModule| {
                    if let Some((_, backend)) = active()
                        && let Some(names) = pass(module, &backend, &stop)
                    {
                        learned(module, &names);
                    }
                };
                let module = || active().map(|(module, _)| module);
                watch(
                    &stop,
                    (POLL, SETTLE),
                    module,
                    games::running_processes,
                    warm,
                );
            }
        })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }

    /// Stop, ending a server that is running.
    pub fn close(self) {}
}

impl Drop for Prewarmer {
    fn drop(&mut self) {
        self.stop.set();
        let Some(thread) = self.thread.take() else {
            return;
        };
        // A hosted server that does not answer may hold it for longer; that must not hold up
        // the shutdown, and it has nothing left to do.
        let deadline = Instant::now() + CLOSE_PATIENCE;
        while !thread.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// Warm each local server with the calls the assistant may make to it, then ask for the
/// names (`Prewarmer._warm`).
///
/// A hosted server keeps its own cache warm and is only asked for names - first, as it is
/// the likelier one to be up to date.
pub fn pass(module: &GameModule, backend: &BackendConfig, stop: &Stop) -> Option<Names> {
    let servers = |config: &Option<PathBuf>| {
        mcp::servers(config.as_deref()).unwrap_or_else(|e| {
            let file = config.as_deref().unwrap_or(Path::new("")).display();
            warn!("prewarm: cannot read {file}: {e}");
            Vec::new()
        })
    };
    let allowed = &backend.allowed_tools;
    let mut main = servers(&backend.mcp_config);
    for (name, server) in main.iter().chain(&servers(&backend.mcp_fallback)) {
        let calls = module.prewarm.iter();
        let calls: Vec<_> = calls
            .filter(|(tool, _)| may_use(allowed, name, tool))
            .cloned()
            .collect();
        if field(server, "command").is_some() && !calls.is_empty() && !stop.is_set() {
            warm(module, name, server, &calls, stop);
        }
    }
    let tool = &module.names_tool;
    if tool.is_empty() {
        return None;
    }
    main.sort_by_key(|(_, server)| server.get("url").is_none());
    main.iter()
        .filter(|(name, _)| may_use(allowed, name, tool))
        .find_map(|(_, server)| ask_names(tool, server, stop))
}

fn warm(module: &GameModule, name: &str, server: &Value, calls: &[(String, Value)], stop: &Stop) {
    let started = Instant::now();
    match run(server, calls, stop) {
        Ok(answers) => info!(
            "prewarm: {} of {} {} lookups ready in {:.0}s",
            answers.len(),
            calls.len(),
            module.name,
            started.elapsed().as_secs_f64()
        ),
        Err(e) => warn!("prewarm could not start {name}: {e}"),
    }
}

/// Ask one server for this build's names; `None` when it had none to give.
fn ask_names(tool: &str, server: &Value, stop: &Stop) -> Option<Names> {
    if stop.is_set() {
        return None;
    }
    let answer = if field(server, "url").is_some() {
        Hosted::open(server, HOSTED_TIMEOUT)
            .and_then(|mut session| session.call(tool))
            .map_err(|e| e.to_string())
    } else {
        run(server, &[(tool.to_owned(), json!({}))], stop)
            .map(|answers| answers.into_iter().next())
            .map_err(|e| e.to_string())
    };
    match answer {
        Ok(answer) => names::parse(&answer?),
        Err(e) => {
            warn!("could not ask the server for names: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    const SERVER: &str = r#"
import json, os, sys
log = open(sys.argv[1], "a")
for line in sys.stdin:
    m = json.loads(line)
    if m["method"] == "tools/call":
        log.write(m["params"]["name"] + str(m["params"]["arguments"].get("x", "")) + "\n")
        log.flush()
        if m["params"]["name"] == "die": sys.exit(1)
        if m["params"]["name"] == "hang": continue
        if m["params"]["name"] == "nice": log.write(str(os.nice(0)) + os.environ["E"] + "\n")
    if "id" in m:
        text = json.dumps({"build": 1, "names": {"ores": ["Zorbium"]}})
        result = {"content": [{"type": "text", "text": text}]}
        print("noise"); print(json.dumps({"id": m["id"], "result": result}), flush=True)
"#;

    struct Rig {
        dir: tempfile::TempDir,
        server: Value,
    }

    impl Rig {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("calls");
            let args = ["-c", SERVER, log.to_str().unwrap()];
            let server = json!({"command": "python3", "args": args, "env": {"E": "env"}});
            Self { dir, server }
        }

        fn run(&self, tools: &[&str], stop: &Stop) -> usize {
            let calls: Vec<_> = tools
                .iter()
                .map(|t| ((*t).to_owned(), json!({"x": 1})))
                .collect();
            run(&self.server, &calls, stop).unwrap().len()
        }

        fn log(&self) -> String {
            std::fs::read_to_string(self.dir.path().join("calls")).unwrap()
        }
    }

    #[test]
    fn calls_run_in_order_below_the_game() {
        let rig = Rig::new();
        assert_eq!(rig.run(&["a", "nice", "b"], &Stop::default()), 3);
        // Never raised above what the tests themselves run at.
        let lines: Vec<String> = rig.log().lines().map(str::to_owned).collect();
        assert_eq!((lines[0].as_str(), lines[3].as_str()), ("a1", "b1"));
        let nice: i32 = lines[2].strip_suffix("env").unwrap().parse().unwrap();
        assert!(nice >= 10, "{nice}");
    }

    #[test]
    fn a_server_that_dies_ends_the_pass() {
        let rig = Rig::new();
        assert_eq!(rig.run(&["a", "die", "b"], &Stop::default()), 1);
        assert_eq!(rig.log(), "a1\ndie1\n");
    }

    #[test]
    fn shutdown_does_not_wait_for_a_slow_lookup() {
        let rig = Rig::new();
        let stop = Arc::new(Stop::default());
        let later = Arc::clone(&stop);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            later.set();
        });
        let started = Instant::now();
        assert_eq!(rig.run(&["hang", "b"], &stop), 0);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_tool_is_allowed_by_itself_or_with_its_whole_server() {
        let allowed = ["mcp__far".to_owned(), "mcp__near__shops".to_owned()];
        assert!(may_use(&allowed, "far", "anything"));
        assert!(may_use(&allowed, "near", "shops"));
        assert!(!may_use(&allowed, "near", "mines"));
        assert!(!may_use(&allowed, "fa", "r"));
    }

    #[test]
    fn a_server_that_does_not_start_is_an_error() {
        let missing = json!({"command": "/no/such"});
        assert!(run(&missing, &[], &Stop::default()).is_err());
    }

    #[test]
    fn a_shutdown_does_not_wait_for_a_silent_hosted_server() {
        // Accepts and never answers.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", silent.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("mcp.json");
        let servers = json!({"mcpServers": {"far": {"url": url}}});
        std::fs::write(&config, servers.to_string()).unwrap();
        let data = "id = 'sc'\nnames_tool = 'guide'\nprewarm = [['a', {}]]";
        let module = GameModule::from_table(&data.parse().unwrap(), "sc", None);
        let backend = BackendConfig {
            mcp_config: Some(config),
            allowed_tools: vec!["mcp__far".to_owned()],
            ..BackendConfig::default()
        };
        let active = move || Some((module.clone(), backend.clone()));
        let prewarmer = Prewarmer::start(active, |_, _| panic!("no names")).unwrap();
        let _asked = silent.accept().unwrap();
        let started = Instant::now();
        prewarmer.close();
        assert!(started.elapsed() < CLOSE_PATIENCE + Duration::from_secs(2));
    }

    #[test]
    fn warms_at_startup_and_when_the_game_starts_but_not_the_launcher_twice() {
        let data = "id = 'sc'\ndetect = ['Launcher', 'Game.exe']\nprewarm = [['a', {}]]";
        let module = GameModule::from_table(&data.parse().unwrap(), "sc", None);
        // Launcher already open / game starts / keeps running / closes / starts again.
        let script: [&[&str]; 5] = [
            &["launcher"],
            &["launcher", "game.exe"],
            &["launcher", "game.exe"],
            &["launcher"],
            &["launcher", "game.exe"],
        ];
        let (stop, step, warmed) = (Stop::default(), Cell::new(0), RefCell::new(Vec::new()));
        let processes = || {
            let now = step.replace(step.get() + 1);
            if now + 1 == script.len() {
                // The last one: the loop ends once this step is done.
                step.set(now);
            }
            script[now].iter().map(|p| (*p).to_owned()).collect()
        };
        let none = (Duration::ZERO, Duration::ZERO);
        watch(
            &stop,
            none,
            || Some(module.clone()),
            processes,
            |_| {
                warmed.borrow_mut().push(step.get());
                if warmed.borrow().len() == 3 {
                    stop.set();
                }
            },
        );
        // Counted after the step: steps 0, 1 and 4.
        assert_eq!(*warmed.borrow(), [1, 2, 4]);
    }
}

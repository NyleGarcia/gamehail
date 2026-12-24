//! Have a game's MCP server read its slow data before the pilot asks for it
//! (`src/gamehail/prewarm.py`).
//!
//! starorg-codex extracts datasets from the game's archive the first time a tool needs
//! them, 10-30 s each, and keeps them on disk until the archive changes. Launching Star
//! Citizen touches the archive, so every launch made the first question of each kind wait:
//! 72 s for "where can I buy a P8-AR" (four datasets in a row).
//!
//! A module lists cheap calls that between them touch every dataset (`prewarm`). They run in
//! a separate, short-lived server process when the daemon starts and again whenever the game
//! appears; once the cache is warm a full pass takes a second or two.

use std::{
    collections::HashSet,
    fs,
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

use gamehail_control::games::{self, GameModule};
use log::{debug, info, warn};
use serde_json::{Value, json};

use crate::{
    Stop,
    names::{self, Names},
    terminate,
};

/// The longest one call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(180);
/// How often the process table is looked at for the game.
const POLL: Duration = Duration::from_secs(20);
/// The archive is touched while the game starts; let that settle.
const SETTLE: Duration = Duration::from_secs(30);
/// How soon a call under way notices the shutdown.
const STOP_POLL: Duration = Duration::from_millis(250);
/// Below the game, but not idle-only: the pilot may be about to ask.
const NICE: i32 = 10;

/// The first server in an `mcp.json` that is started by command. A hosted one keeps its own
/// cache warm.
pub fn stdio_server(config: &Path) -> Option<Value> {
    let read = fs::read(config).map_err(|e| e.to_string());
    let parsed = read.and_then(|raw| {
        let document: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        let servers = document["mcpServers"].as_object().cloned();
        servers.ok_or_else(|| "no mcpServers".to_owned())
    });
    match parsed {
        Ok(servers) => servers
            .into_iter()
            .map(|(_, server)| server)
            .find(|server| server["command"].as_str().is_some_and(|c| !c.is_empty())),
        Err(e) => {
            warn!("prewarm: cannot read {}: {e}", config.display());
            None
        }
    }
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
    let texts = |value: &Value| {
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned)
    };
    let mut command = Command::new(texts(&server["command"]));
    command.args(server["args"].as_array().into_iter().flatten().map(texts));
    for (name, value) in server["env"].as_object().into_iter().flatten() {
        command.env(name, texts(value));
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
    /// `active` returns the module in use and the `mcp.json` its `claude` is started with.
    /// `learned` gets the names the server lists, if the module says it can, after each pass.
    pub fn start(
        active: impl Fn() -> Option<(GameModule, Option<PathBuf>)> + Send + 'static,
        learned: impl Fn(&GameModule, &Names) + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(Stop::default());
        let thread = thread::Builder::new().name("prewarm".to_owned()).spawn({
            let stop = Arc::clone(&stop);
            move || {
                let warm = |module: &GameModule| {
                    let config = active().and_then(|(_, config)| config);
                    if let Some(server) = config.as_deref().and_then(stdio_server) {
                        warm(module, &server, &stop);
                        if let Some(names) = learn_names(module, &server, &stop) {
                            learned(module, &names);
                        }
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
        if let Some(thread) = self.thread.take() {
            let _ = thread.join(); // at most the 5 s a server may take to end
        }
    }
}

fn warm(module: &GameModule, server: &Value, stop: &Stop) {
    let started = Instant::now();
    match run(server, &module.prewarm, stop) {
        Ok(answers) => info!(
            "prewarm: {} of {} {} lookups ready in {:.0}s",
            answers.len(),
            module.prewarm.len(),
            module.name,
            started.elapsed().as_secs_f64()
        ),
        Err(e) => warn!("prewarm could not start the server: {e}"),
    }
}

/// Ask the server for this build's names.
fn learn_names(module: &GameModule, server: &Value, stop: &Stop) -> Option<Names> {
    if module.names_tool.is_empty() {
        return None;
    }
    let call = (module.names_tool.clone(), json!({}));
    let answers = run(server, &[call], stop).ok()?;
    let names = answers.first().and_then(names::parse);
    if names.is_none() {
        debug!(
            "the server has no {}; using the module's own names",
            module.names_tool
        );
    }
    names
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
            fs::read_to_string(self.dir.path().join("calls")).unwrap()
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
    fn a_module_that_says_so_gets_its_names_from_the_server() {
        let rig = Rig::new();
        let module = |data: &str| GameModule::from_table(&data.parse().unwrap(), "sc", None);
        let stop = Stop::default();
        let learned = learn_names(&module("names_tool = 'guide'"), &rig.server, &stop).unwrap();
        assert_eq!(
            (learned.build.as_str(), &learned.ores[..]),
            ("1", &["Zorbium".to_owned()][..])
        );
        assert_eq!(rig.log(), "guide\n");
        assert_eq!(learn_names(&module(""), &rig.server, &stop), None);
    }

    #[test]
    fn hosted_servers_are_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("mcp.json");
        let write = |servers: Value| {
            fs::write(&config, json!({"mcpServers": servers}).to_string()).unwrap();
        };
        let hosted = json!({"type": "http", "url": "https://x"});
        write(json!({"x": hosted}));
        assert_eq!(stdio_server(&config), None);
        let local = json!({"command": "codex", "args": ["mcp"]});
        write(json!({"x": hosted, "y": local}));
        assert_eq!(stdio_server(&config), Some(local));
        assert_eq!(stdio_server(&dir.path().join("missing.json")), None);
        assert!(run(&json!({"command": "/no/such"}), &[], &Stop::default()).is_err());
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

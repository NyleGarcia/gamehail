//! `tests/test_backend_recovery.py`, plus what Python's tests leave to use: the argv, the
//! recycling, the broken pipe, and a reset or a shutdown in the middle of an answer.
//!
//! `tests/fixtures/mcp_invalid_session.jsonl` is a real turn captured from claude 2.1.346
//! against an MCP server that had started answering 400.

mod common;

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use common::{FakeClaude, answer, eventually, init, python, repo, result, server, text, wait};
use gamehail_control::config::BackendConfig;
use gamehaild::backend::{
    Backend, BackendError, Chunk, McpWatch, Oneshot, Persistent, TurnParser, build_argv, compose,
    make_backend,
};
use serde_json::{Value, json};

// -- log capture: `ask` logs on the caller's thread --------------------------
thread_local!(static LOGGED: RefCell<Vec<(log::Level, String)>> = const { RefCell::new(Vec::new()) });
struct Capture;
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        LOGGED.with_borrow_mut(|l| l.push((record.level(), record.args().to_string())));
    }
    fn flush(&self) {}
}

fn restarts() -> Vec<(log::Level, String)> {
    LOGGED.with_borrow(|l| {
        let restart = |(_, m): &&(log::Level, String)| m.contains("restarting");
        l.iter().filter(restart).cloned().collect()
    })
}

struct Fake {
    _dir: tempfile::TempDir,
    claude: FakeClaude,
    backend: Arc<Persistent>,
}

fn config(timeout_s: f64) -> BackendConfig {
    BackendConfig {
        timeout_s,
        ..BackendConfig::default()
    }
}

fn fake(children: Value) -> Fake {
    fake_with(children, config(20.0))
}

fn fake_with(children: Value, cfg: BackendConfig) -> Fake {
    let _ = log::set_logger(&Capture).map(|()| log::set_max_level(log::LevelFilter::Info));
    let dir = tempfile::tempdir().unwrap();
    let claude = FakeClaude::new(dir.path());
    claude.plan(children);
    let backend = Arc::new(Persistent::with_claude(cfg, claude.program()));
    Fake {
        _dir: dir,
        claude,
        backend,
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.backend.close();
    }
}

fn ask(backend: &dyn Backend, question: &str) -> String {
    let mut chunks = Vec::new();
    backend
        .ask(question, &[], &mut |chunk| chunks.push(chunk))
        .unwrap();
    assert_eq!(chunks.iter().filter(|c| c.last).count(), 1);
    assert!(chunks.last().unwrap().last);
    chunks.into_iter().map(|c| c.text).collect()
}

impl Fake {
    fn ask(&self, question: &str) -> String {
        ask(&*self.backend, question)
    }

    fn asked(&self) -> Vec<(u64, String)> {
        self.claude.asked()
    }
}

fn asked(expected: &[(u64, &str)]) -> Vec<(u64, String)> {
    expected
        .iter()
        .map(|(c, q)| (*c, (*q).to_owned()))
        .collect()
}

fn captured() -> Vec<Value> {
    fs::read_to_string(repo().join("tests/fixtures/mcp_invalid_session.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn tool_result(content: Value, is_error: bool, name: &str, source: &str) -> Vec<Value> {
    vec![
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": name, "input": {}}]}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "is_error": is_error,
             "content": content}]},
         "tool_result_meta": [{"id": "t1", "mcp_error_source": source}]}),
    ]
}

fn tool(content: &str) -> Vec<Value> {
    tool_result(
        json!(content),
        true,
        "mcp__codex__price",
        "downstream_error",
    )
}

fn dead() -> Vec<Value> {
    tool("Error POSTing to endpoint: mcp: invalid session ID header")
}

/// A turn: init, `middle`, then this text and the result.
fn turn(middle: Vec<Value>, says: &str) -> Value {
    let mut events = vec![init()];
    events.extend(middle);
    events.extend([text(says), result("")]);
    json!(events)
}

fn failure_in(events: &[Value]) -> Option<String> {
    let mut watch = McpWatch::new();
    events.iter().find_map(|e| watch.tool_failure(e))
}

// -- detector ----------------------------------------------------------------
#[test]
fn detects_the_captured_failure() {
    assert_eq!(
        failure_in(&captured()).unwrap(),
        "mcp__starorg-codex__price: Error POSTing to endpoint: mcp: invalid session ID header"
    );
}

#[test]
fn detects_connection_errors() {
    for content in [
        // observed from the CLI
        json!("Error POSTing to endpoint: upstream connect error"),
        json!("ECONNREFUSED: Unable to connect. Is the computer able to access the url?"),
        json!("MCP server \"starorg-codex\" is not connected"),
        // a gateway reporting its lost upstream as a tool error
        json!([{"type": "text", "text": "mcp: invalid session ID header"}]),
        json!("MCP error -32001: Session not found"),
        json!("MCP error -32000: Connection closed"),
        json!("HTTP 503 from upstream"),
        json!("502 Bad Gateway"),
    ] {
        let events = tool_result(content.clone(), true, "mcp__c__p", "downstream_error");
        assert!(failure_in(&events).is_some(), "{content}");
    }
}

#[test]
fn trusts_the_unreachable_marker_whatever_the_text() {
    let events = tool_result(
        json!("something new"),
        true,
        "mcp__c__p",
        "downstream_unreachable",
    );
    assert!(failure_in(&events).is_some());
}

#[test]
fn ignores_everything_else() {
    let other = "downstream_error";
    for events in [
        tool("unknown commodity: check 503 spelling"), // observed: also "downstream_error"
        tool("MCP error -32602: Invalid params"),
        tool_result(
            json!("mission text: session expired, connection refused"),
            false,
            "mcp__c__p",
            other,
        ),
        tool_result(json!("ECONNREFUSED"), true, "Read", other),
    ] {
        assert_eq!(failure_in(&events), None, "{events:?}");
    }
}

// -- recovery ----------------------------------------------------------------
#[test]
fn replays_the_question_once_on_a_fresh_child() {
    let fake = fake(json!([
        [answer("one"), captured()],
        [answer("two"), answer("three")]
    ]));
    assert_eq!(
        ["q1", "q2", "q3"].map(|q| fake.ask(q)),
        ["one", "two", "three"]
    );
    assert_eq!(
        fake.asked(),
        asked(&[(0, "q1"), (0, "q2"), (1, "q2"), (1, "q3")])
    );
    let restarts = restarts();
    assert_eq!(restarts.len(), 1, "{restarts:?}");
    assert_eq!(restarts[0].0, log::Level::Warn);
    assert!(restarts[0].1.contains("invalid session ID header"));
}

#[test]
fn never_retries_twice_but_the_next_question_gets_a_fresh_child() {
    let down = turn(dead(), "service down");
    let fake = fake(json!([[answer("one"), down], [down], [answer("back")]]));
    assert_eq!(fake.ask("q1"), "one");
    assert_eq!(fake.ask("q2"), "service down");
    assert_eq!(fake.asked(), asked(&[(0, "q1"), (0, "q2"), (1, "q2")]));
    assert_eq!(fake.ask("q3"), "back");
    assert_eq!(fake.asked()[3..], asked(&[(2, "q3")]));
}

/// A new child cannot hold a dead session, so a second one would only add delay.
#[test]
fn a_server_down_on_a_new_child_is_not_replayed() {
    let down = turn(dead(), "service down");
    let fake = fake(json!([[down], [down], [answer("back")]]));
    assert_eq!(
        ["q1", "q2", "q3"].map(|q| fake.ask(q)),
        ["service down", "service down", "back"]
    );
    assert_eq!(fake.asked(), asked(&[(0, "q1"), (1, "q2"), (2, "q3")]));
}

#[test]
fn no_replay_once_text_was_streamed() {
    let mut middle = vec![text("Looking. ")];
    middle.extend(dead());
    // Warm, so that only the text already spoken forbids the replay.
    let fake = fake(json!([
        [answer("one"), turn(middle, "It is down.")],
        [answer("back")]
    ]));
    assert_eq!(fake.ask("q1"), "one");
    assert_eq!(fake.ask("q2"), "Looking. It is down.");
    assert_eq!(fake.asked(), asked(&[(0, "q1"), (0, "q2")]));
    assert_eq!(fake.ask("q3"), "back");
    assert_eq!(fake.asked(), asked(&[(0, "q1"), (0, "q2"), (1, "q3")]));
    assert_eq!(restarts().len(), 1);
}

#[test]
fn an_ordinary_tool_error_keeps_the_session() {
    let fake = fake(json!([[
        turn(tool("unknown commodity"), "No such thing."),
        answer("two")
    ]]));
    assert_eq!(["q1", "q2"].map(|q| fake.ask(q)), ["No such thing.", "two"]);
    assert_eq!(fake.asked(), asked(&[(0, "q1"), (0, "q2")]));
}

#[test]
fn a_server_dropped_from_a_warm_child_restarts_it() {
    let dropped = json!([
        server("failed", "dynamic"),
        text("disconnected"),
        result("")
    ]);
    let fake = fake(json!([[answer("one"), dropped], [answer("two")]]));
    assert_eq!(["q1", "q2"].map(|q| fake.ask(q)), ["one", "two"]);
}

#[test]
fn a_server_down_at_startup_does_not_delay_the_answer() {
    for source in ["dynamic", "claudeai"] {
        let first = json!([server("failed", source), text("hi"), result("")]);
        let fake = fake(json!([[first, answer("two")]]));
        assert_eq!(["q1", "q2"].map(|q| fake.ask(q)), ["hi", "two"]);
        assert_eq!(fake.asked(), asked(&[(0, "q1"), (0, "q2")]));
    }
}

#[test]
fn the_accounts_own_connectors_may_fail_on_a_warm_child() {
    let other = json!([server("failed", "claudeai"), text("two"), result("")]);
    let fake = fake(json!([[answer("one"), other]]));
    assert_eq!(["q1", "q2"].map(|q| fake.ask(q)), ["one", "two"]);
    assert_eq!(fake.asked(), asked(&[(0, "q1"), (0, "q2")]));
}

/// Ask on another thread; the chunks so far are in the returned list.
fn ask_aside(
    backend: &Arc<Persistent>,
    question: &'static str,
) -> (Arc<Mutex<Vec<Chunk>>>, std::thread::JoinHandle<()>) {
    let got: Arc<Mutex<Vec<Chunk>>> = Arc::default();
    let (backend, seen) = (Arc::clone(backend), Arc::clone(&got));
    let asking = std::thread::spawn(move || {
        backend
            .ask(question, &[], &mut |c| seen.lock().unwrap().push(c))
            .unwrap();
    });
    (got, asking)
}

fn texts(chunks: &Mutex<Vec<Chunk>>) -> Vec<String> {
    let chunks = chunks.lock().unwrap();
    chunks.iter().map(|c| c.text.clone()).collect()
}

#[test]
fn the_first_chunk_is_not_held_back() {
    let fake = fake(json!([[[
        init(),
        text("first"),
        wait("go"),
        text(" second"),
        result("")
    ]]]));
    let (got, asking) = ask_aside(&fake.backend, "q1");
    // The child is still blocked in the middle of its answer.
    eventually("the first chunk", || texts(&got) == ["first"]);
    fake.claude.release("go");
    asking.join().unwrap();
    assert_eq!(texts(&got), ["first", " second", ""]);
}

#[test]
fn a_timed_out_turn_does_not_leak_into_the_next() {
    let fake = fake_with(
        json!([[[init(), wait("never")]], [answer("two")]]),
        config(1.0),
    );
    assert_eq!(fake.ask("q1"), "[backend timeout]");
    fake.backend.configure(config(20.0));
    assert_eq!(fake.ask("q2"), "two");
    assert_eq!(fake.asked(), asked(&[(0, "q1"), (1, "q2")]));
}

/// A replaced child must not end its replacement's turn with an empty answer.
#[test]
fn an_old_childs_end_of_stream_stays_out_of_the_new_turn() {
    let fake = fake(json!([
        [[init(), text("one"), result("one"), {"exit": true}]],
        [answer("two")]
    ]));
    assert_eq!(fake.ask("q1"), "one");
    fake.backend.reset();
    assert_eq!(fake.ask("q2"), "two");
}

// -- lifecycle ---------------------------------------------------------------
#[test]
fn a_child_that_died_between_questions_is_replaced() {
    let dies = json!([init(), text("one"), result("one"), {"exit": true}]);
    let fake = fake(json!([[dies], [dies], [answer("three")]]));
    // At once, so the write may still find the old pipe; and later, when it cannot.
    assert_eq!(fake.ask("q1"), "one");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(fake.ask("q2"), "one");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(fake.ask("q3"), "three");
}

#[test]
fn the_child_is_recycled_after_max_turns() {
    let cfg = BackendConfig {
        max_turns: 2,
        ..config(20.0)
    };
    let fake = fake_with(
        json!([[answer("1"), answer("2")], [answer("3"), answer("4")]]),
        cfg,
    );
    assert_eq!(
        ["a", "b", "c", "d"].map(|q| fake.ask(q)),
        ["1", "2", "3", "4"]
    );
    assert_eq!(
        fake.asked(),
        asked(&[(0, "a"), (0, "b"), (1, "c"), (1, "d")])
    );
}

// -- fallback server ----------------------------------------------------------
struct Spare {
    fake: Fake,
    /// Whether the hosted server answers.
    up: Arc<AtomicBool>,
    checks: Arc<AtomicUsize>,
}

fn spare(children: Value, up: bool, recheck: Duration) -> Spare {
    let cfg = BackendConfig {
        mcp_config: Some("/hosted.json".into()),
        mcp_fallback: Some("/spare.json".into()),
        ..config(20.0)
    };
    let mut fake = fake_with(children, cfg.clone());
    let up = Arc::new(AtomicBool::new(up));
    let checks = Arc::new(AtomicUsize::new(0));
    let (answers, counted) = (Arc::clone(&up), Arc::clone(&checks));
    let probe = move |config: Option<&Path>| {
        assert_eq!(config, Some(Path::new("/hosted.json")));
        counted.fetch_add(1, SeqCst);
        answers.load(SeqCst)
    };
    let backend = Persistent::with_claude(cfg, fake.claude.program());
    fake.backend = Arc::new(backend.checking(Box::new(probe), recheck));
    Spare { fake, up, checks }
}

impl Spare {
    /// The `--mcp-config` of each child.
    fn used(&self) -> Vec<String> {
        let config = |argv: Value| {
            let argv: Vec<String> = serde_json::from_value(argv).unwrap();
            let at = argv.iter().position(|a| a == "--mcp-config").unwrap();
            argv[at + 1].clone()
        };
        self.fake.claude.argv().into_iter().map(config).collect()
    }
}

const NEVER: Duration = Duration::from_secs(3600);

#[test]
fn a_hiccup_stays_on_the_hosted_server() {
    let plan = json!([[answer("one"), turn(dead(), "")], [answer("two")]]);
    let spare = spare(plan, true, NEVER);
    assert_eq!(["q1", "q2"].map(|q| spare.fake.ask(q)), ["one", "two"]);
    assert_eq!(spare.used(), ["/hosted.json", "/hosted.json"]);
}

#[test]
fn a_server_that_is_down_is_swapped_out_and_back() {
    let plan = json!([
        [answer("one"), turn(dead(), "")],
        [answer("two"), answer("three")],
        [answer("four")]
    ]);
    let spare = spare(plan, true, Duration::from_millis(300));
    assert_eq!(spare.fake.ask("q1"), "one");
    spare.up.store(false, SeqCst);
    assert_eq!(spare.fake.ask("q2"), "two");
    assert_eq!(spare.checks.load(SeqCst), 1);
    std::thread::sleep(Duration::from_millis(350));
    assert_eq!(spare.fake.ask("q3"), "three", "still down: the same child");
    assert_eq!(spare.checks.load(SeqCst), 2);
    spare.up.store(true, SeqCst);
    std::thread::sleep(Duration::from_millis(350));
    assert_eq!(spare.fake.ask("q4"), "four");
    assert_eq!(
        spare.used(),
        ["/hosted.json", "/spare.json", "/hosted.json"]
    );
}

#[test]
fn the_hosted_server_is_not_tried_before_every_question() {
    let plan = json!([[turn(dead(), "")], [answer("1"), answer("2"), answer("3")]]);
    let spare = spare(plan, false, NEVER);
    assert_eq!(["a", "b", "c"].map(|q| spare.fake.ask(q)), ["1", "2", "3"]);
    assert_eq!(spare.checks.load(SeqCst), 1);
}

#[test]
fn a_server_down_at_the_first_question_is_swapped_at_once() {
    let missing = json!([server("failed", "dynamic"), text("no data"), result("")]);
    for down in [turn(dead(), "service down"), missing] {
        let spare = spare(json!([[down], [answer("from the spare")]]), false, NEVER);
        assert_eq!(spare.fake.ask("q1"), "from the spare");
        assert_eq!(spare.used(), ["/hosted.json", "/spare.json"]);
    }
}

#[test]
fn a_failing_fallback_is_not_retried_forever() {
    let down = turn(dead(), "service down");
    let spare = spare(json!([[down], [down]]), false, NEVER);
    assert_eq!(spare.fake.ask("q1"), "service down");
    assert_eq!(spare.used(), ["/hosted.json", "/spare.json"]);
}

/// The next game may have no fallback; its own server is used.
#[test]
fn a_game_without_a_fallback_is_not_held_to_the_last_ones() {
    let plan = json!([[turn(dead(), "")], [answer("one")], [answer("two")]]);
    let spare = spare(plan, false, NEVER);
    assert_eq!(spare.fake.ask("q1"), "one");
    spare.fake.backend.configure(BackendConfig {
        mcp_config: Some("/other.json".into()),
        ..config(20.0)
    });
    spare.fake.backend.reset();
    assert_eq!(spare.fake.ask("q2"), "two");
    assert_eq!(spare.used()[2], "/other.json");
    assert_eq!(spare.checks.load(SeqCst), 1);
}

#[test]
fn a_reset_ends_the_answer_in_flight() {
    let fake = fake(json!([
        [[init(), text("partial"), wait("never")]],
        [answer("two")]
    ]));
    let (got, asking) = ask_aside(&fake.backend, "q1");
    eventually("the first chunk", || texts(&got) == ["partial"]);
    let started = Instant::now();
    fake.backend.reset();
    asking.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(4), "waited for it");
    assert_eq!(texts(&got), ["partial", ""]);
    assert_eq!(fake.ask("q2"), "two");
}

#[test]
fn a_closed_backend_ends_the_answer_and_starts_no_child() {
    let fake = fake(json!([[[init(), text("partial"), wait("never")]]]));
    let (got, asking) = ask_aside(&fake.backend, "q1");
    eventually("the first chunk", || texts(&got) == ["partial"]);
    fake.backend.close();
    asking.join().unwrap();
    let refused = fake.backend.ask("q2", &[], &mut |_| {});
    assert!(matches!(refused, Err(BackendError::Closed)));
    assert_eq!(fake.asked(), asked(&[(0, "q1")]));
}

#[test]
fn a_new_configuration_reaches_the_next_child_only() {
    let fake = fake(json!([[answer("1"), answer("2")], [answer("3")]]));
    fake.ask("a");
    fake.backend.configure(BackendConfig {
        model: "opus".to_owned(),
        ..config(20.0)
    });
    fake.ask("b");
    assert_eq!(fake.claude.argv().len(), 1);
    fake.backend.reset();
    fake.ask("c");
    let argv = fake.claude.argv();
    let model = |i: usize| {
        let args = argv[i].as_array().unwrap();
        let at = args.iter().position(|a| a == "--model").unwrap();
        args[at + 1].clone()
    };
    assert_eq!([model(0), model(1)], ["sonnet", "opus"]);
}

#[test]
fn oneshot_starts_a_child_per_question_with_the_prompt_last() {
    let dir = tempfile::tempdir().unwrap();
    let claude = FakeClaude::new(dir.path());
    claude.plan(json!([[answer("one")], [[init(), result("two")]]]));
    let backend = Oneshot::with_claude(config(20.0), claude.program());
    assert_eq!(ask(&backend, "q1"), "one");
    assert_eq!(ask(&backend, "q2"), "two");
    assert_eq!(claude.asked(), asked(&[(0, "q1"), (1, "q2")]));
    let ids: Vec<Value> = claude
        .argv()
        .iter()
        .map(|argv| {
            let argv = argv.as_array().unwrap();
            assert!(!argv.contains(&json!("--input-format")));
            assert_eq!(argv[argv.len() - 3], "--session-id");
            argv[argv.len() - 2].clone()
        })
        .collect();
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn unknown_modes_and_a_missing_claude_say_so() {
    let cfg = BackendConfig {
        mode: "psychic".to_owned(),
        ..config(1.0)
    };
    let error = make_backend(cfg).err().unwrap().to_string();
    assert!(error.contains("psychic"), "{error}");
    let gone = Persistent::with_claude(config(1.0), "/nonexistent/claude".into());
    let failed = gone.ask("q", &[], &mut |_| {});
    assert!(matches!(failed, Err(BackendError::Io(_))));
}

// -- stream parsing ----------------------------------------------------------
fn parse(lines: &[&str]) -> Vec<(String, bool)> {
    let mut parser = TurnParser::new();
    lines
        .iter()
        .filter_map(|line| match parser.line(line).1 {
            gamehaild::backend::Step::Chunk(c) => Some((c.text, c.last)),
            gamehaild::backend::Step::Skip => None,
        })
        .collect()
}

#[test]
fn a_result_carries_the_text_only_when_nothing_was_streamed() {
    let delta = text("hi").to_string();
    let done = result("hi").to_string();
    let chunk = |t: &str, last| (t.to_owned(), last);
    assert_eq!(
        parse(&["", "not json", "[1]", &delta, &done]),
        [chunk("hi", false), chunk("", true)]
    );
    assert_eq!(parse(&[&done]), [chunk("hi", true)]);
    assert_eq!(
        parse(&[r#"{"type":"result","is_error":true,"result":"over limit"}"#]),
        [chunk("[backend error] over limit", true)]
    );
    assert_eq!(
        parse(&[r#"{"type":"result","is_error":true,"result":null}"#]),
        [chunk("[backend error]", true)]
    );
}

// -- the player's notes, and settings that change --------------------------------
fn with_notes(dir: &Path) -> BackendConfig {
    BackendConfig {
        notes: Some(dir.join("notes")),
        cwd: Some(dir.join("made/for/it")),
        ..config(20.0)
    }
}

fn ask_aloud(backend: &dyn Backend, question: &str) -> Result<String, BackendError> {
    let mut said = String::new();
    backend.ask_aloud(question, &[], &mut |chunk| said.push_str(&chunk.text))?;
    Ok(said)
}

#[test]
fn what_others_hear_never_comes_from_a_child_with_the_notes() {
    let dir = tempfile::tempdir().unwrap();
    let plan = json!([[answer("one")], [answer("two"), answer("three")]]);
    let fake = fake_with(plan, with_notes(dir.path()));
    let refused = |asked| matches!(asked, Err(BackendError::NotesPrivate));
    assert!(
        refused(ask_aloud(&*fake.backend, "q0")),
        "nor from a new one"
    );
    assert_eq!(fake.ask("q1"), "one");
    assert!(refused(ask_aloud(&*fake.backend, "q2")));
    // The folder was taken away, but this child has had it.
    fake.backend.configure(config(20.0));
    assert_eq!(ask_aloud(&*fake.backend, "q3").unwrap(), "two");
    assert_eq!(fake.ask("q4"), "three");
    assert_eq!(fake.asked(), asked(&[(0, "q1"), (1, "q3"), (1, "q4")]));

    let argv = fake.claude.argv();
    let servers = |argv: &Value| {
        let argv: Vec<String> = serde_json::from_value(argv.clone()).unwrap();
        let at = argv.iter().position(|a| a == "--mcp-config")?;
        serde_json::from_str::<Value>(&argv[at + 1]).ok()
    };
    let server = servers(&argv[0]).unwrap()["mcpServers"]["gamehail-notes"].clone();
    assert_eq!(
        server["args"],
        json!(["notes-mcp", "--", dir.path().join("notes")])
    );
    assert_eq!(servers(&argv[1]), None);

    let claude = FakeClaude::new(dir.path());
    claude.plan(json!([[answer("one")]]));
    let oneshot = Oneshot::with_claude(with_notes(dir.path()), claude.program());
    assert!(refused(ask_aloud(&oneshot, "q")));
    assert_eq!(ask(&oneshot, "q"), "one");
}

/// By what the child was started with, not by the settings of the moment, nor by what it opened.
#[test]
fn every_word_of_a_child_with_the_notes_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let marks = |backend: &dyn Backend| {
        let mut marks = Vec::new();
        let asked = backend.ask("q", &[], &mut |chunk| marks.push(chunk.notes));
        asked.unwrap();
        assert!(!marks.is_empty());
        marks
    };
    let plan = json!([[answer("one"), answer("two")], [answer("three")]]);
    let fake = fake_with(plan, with_notes(dir.path()));
    assert!(marks(&*fake.backend).iter().all(|notes| *notes));
    fake.backend.configure(config(20.0));
    assert!(marks(&*fake.backend).iter().all(|notes| *notes));
    fake.backend.renew();
    assert!(marks(&*fake.backend).iter().all(|notes| !*notes));

    let claude = FakeClaude::new(dir.path());
    claude.plan(json!([[answer("one")]]));
    let oneshot = Oneshot::with_claude(with_notes(dir.path()), claude.program());
    assert!(marks(&oneshot).iter().all(|notes| *notes));
}

/// Settings that change while questions are waiting cannot get past the gate either.
#[test]
fn a_question_that_waited_is_refused_if_the_notes_came_meanwhile() {
    let fake = fake(json!([[[init(), wait("go"), text("one"), result("")]]]));
    std::thread::scope(|scope| {
        let first = scope.spawn(|| fake.ask("q1"));
        eventually("q1", || fake.asked().len() == 1);
        let second = scope.spawn(|| ask_aloud(&*fake.backend, "q2"));
        std::thread::sleep(Duration::from_millis(50));
        fake.backend.configure(with_notes(fake._dir.path()));
        fake.backend.renew();
        fake.claude.release("go");
        assert_eq!(first.join().unwrap(), "one", "not cut off");
        let second = second.join().unwrap();
        assert!(matches!(second, Err(BackendError::NotesPrivate)));
    });
    assert_eq!(fake.asked(), asked(&[(0, "q1")]));
}

#[test]
fn renewing_and_resting_wait_for_the_answer() {
    let slow = json!([init(), text("one"), wait("go"), text(" two"), result("")]);
    let fake = fake(json!([[slow], [answer("three")], [answer("four")]]));
    std::thread::scope(|scope| {
        let first = scope.spawn(|| fake.ask("q1"));
        eventually("q1", || fake.asked().len() == 1);
        fake.backend.renew();
        let resting = scope.spawn(|| fake.backend.rest());
        std::thread::sleep(Duration::from_millis(50));
        assert!(!resting.is_finished());
        fake.claude.release("go");
        assert_eq!(first.join().unwrap(), "one two");
    });
    assert_eq!(fake.ask("q2"), "three", "a new session");
    fake.backend.rest();
    assert_eq!(fake.ask("q3"), "four");
}

/// `Read` opens what is below the directory a child runs in, so that is the work directory and
/// not wherever the daemon was started.
#[test]
fn a_child_runs_in_the_work_directory() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("claude");
    let said = format!("#!/bin/sh\npwd > {:?}\n", dir.path().join("where"));
    common::script(&program, &said);
    let backend = Oneshot::with_claude(with_notes(dir.path()), program);
    assert_eq!(ask(&backend, "q"), "");
    let ran = fs::read_to_string(dir.path().join("where")).unwrap();
    let work = dir.path().join("made/for/it").canonicalize().unwrap();
    assert_eq!(Path::new(ran.trim()), work);
}

#[test]
fn notes_that_do_not_start_are_no_reason_for_a_new_child() {
    let down = json!({"type": "system", "subtype": "init", "mcp_servers": [
        {"name": "gamehail-notes", "status": "failed"}, {"name": "codex", "status": "connected"}]});
    assert_eq!(McpWatch::failed_server(&down), None);
}

// -- argv --------------------------------------------------------------------
/// The same settings through Python's `build_argv` and this one.
#[test]
fn the_command_line_is_pythons() {
    let full = BackendConfig {
        model: "opus".to_owned(),
        mcp_config: Some("/x/mcp.json".into()),
        system_prompt: "Say \"hi\"\nin ünïcode".to_owned(),
        allowed_tools: vec!["Read".to_owned(), "mcp__codex".to_owned()],
        effort: Some("low".to_owned()),
        add_dirs: vec!["/a".into(), "/b c".into()],
        ..BackendConfig::default()
    };
    let bare = BackendConfig {
        restricted: false,
        effort: None,
        mcp_config: None,
        allowed_tools: Vec::new(),
        add_dirs: Vec::new(),
        ..full.clone()
    };
    let program = r#"
import json, sys
from pathlib import Path
from gamehail.backends.claude_cli import build_argv, _compose
from gamehail.config import BackendConfig
out = []
for c in json.load(sys.stdin):
    c["mcp_config"] = Path(c["mcp_config"]) if c["mcp_config"] else None
    c["add_dirs"] = [Path(d) for d in c["add_dirs"]]
    cfg = BackendConfig(**c)
    out.append([build_argv(cfg, streaming_stdin=s) for s in (True, False)])
print(json.dumps([out, _compose("q", None), _compose("q", [Path("/a.jpg"), Path("/b.png")])]))
"#;
    let settings = [&full, &bare].map(|c| {
        json!({"model": c.model, "mcp_config": c.mcp_config, "system_prompt": c.system_prompt,
               "allowed_tools": c.allowed_tools, "effort": c.effort, "add_dirs": c.add_dirs,
               "restricted": c.restricted, "permission_mode": c.permission_mode})
    });
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("in.json");
    fs::write(&input, json!(settings).to_string()).unwrap();
    let out = Command::new(python())
        .args(["-c", program])
        .env("PYTHONPATH", repo().join("src"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("GAMEHAIL_CLAUDE_BIN", "/bin/claude")
        .stdin(fs::File::open(&input).unwrap())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let python: Value = serde_json::from_slice(&out.stdout).unwrap();
    let ours = [&full, &bare]
        .map(|c| [true, false].map(|stdin| build_argv(Path::new("/bin/claude"), c, stdin)));
    assert_eq!(python[0], json!(ours));
    assert_eq!(python[1], compose("q", &[]));
    let images = ["/a.jpg", "/b.png"].map(PathBuf::from);
    assert_eq!(python[2], compose("q", &images));
}

// -- what a turn looked up (tests/test_lab.py) -------------------------------
/// The calls handed over with the first words of a turn that made this one.
fn calls_of(name: &str, is_error: bool) -> Vec<gamehaild::backend::ToolCall> {
    let events = [
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t0", "name": name, "input": {"key": "gladius"}}]}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t0", "is_error": is_error,
             "content": [{"type": "text", "text": "{\"a\":"}, {"type": "text", "text": "1}"}]}]}}),
        text("Yes."),
        result("Yes."),
    ];
    let mut parser = TurnParser::new();
    let mut chunks = Vec::new();
    for event in events {
        if let (_, gamehaild::backend::Step::Chunk(chunk)) = parser.line(&event.to_string()) {
            chunks.push(chunk);
        }
    }
    let [first, last] = chunks.try_into().unwrap();
    assert!(last.last && last.calls.is_empty(), "handed over once");
    first.calls
}

#[test]
fn successful_mcp_calls_come_with_the_first_words() {
    let calls = calls_of("mcp__codex__item", false);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "mcp__codex__item");
    assert_eq!(calls[0].args, json!({"key": "gladius"}));
    assert_eq!(calls[0].result, r#"{"a":1}"#, "joined without a gap");
    assert!(calls_of("mcp__codex__item", true).is_empty());
    assert!(calls_of("Read", false).is_empty());
}

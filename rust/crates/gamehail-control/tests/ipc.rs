//! `tests/test_ipc.py`, ported, plus what the Rust server adds: `subscribe`, and the
//! promises about the socket file.

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering::SeqCst},
    time::{Duration, Instant},
};

use common::{Stub, eventually};
use gamehail_control::{
    client::{self, ClientError},
    events::{EventBus, QUEUE_LIMIT},
    protocol::{Action, Command, Event, EventKind, ShowLast, Status, SubscribeOptions, Surface},
    server::{ControlServer, Engine, ServerError},
};
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Running {
    server: ControlServer,
    engine: Arc<Stub>,
    bus: EventBus,
    dir: tempfile::TempDir,
}

fn running(engine: Arc<Stub>) -> Running {
    let dir = tempfile::tempdir().unwrap();
    let bus = EventBus::new();
    let server =
        ControlServer::start(&dir.path().join("gp.sock"), engine.clone(), bus.clone()).unwrap();
    Running {
        server,
        engine,
        bus,
        dir,
    }
}

impl Running {
    fn send(&self, command: Command) -> Value {
        client::send(&command, self.server.path(), TIMEOUT).unwrap()
    }
}

/// Send raw lines on one connection, one reply each.
fn raw(path: &Path, lines: &[&[u8]]) -> Vec<Value> {
    let mut stream = UnixStream::connect(path).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    lines
        .iter()
        .map(|line| {
            stream.write_all(line).unwrap();
            let mut reply = String::new();
            reader.read_line(&mut reply).unwrap();
            serde_json::from_str(&reply).unwrap()
        })
        .collect()
}

#[test]
fn press_and_release_reach_the_pipeline() {
    let run = running(Stub::new());
    assert_eq!(
        run.send(Command::Press(Action::AskVoice)),
        json!({"ok": true, "action": "ask_voice", "pressed": true})
    );
    run.send(Command::Release(Action::AskVoice));
    run.send(Command::Cancel);
    assert_eq!(
        *run.engine.triggers.lock().unwrap(),
        [
            (Action::AskVoice, true),
            (Action::AskVoice, false),
            (Action::Cancel, true)
        ]
    );
}

#[test]
fn a_bad_command_gets_an_error_and_the_connection_lives_on() {
    let run = running(Stub::new());
    let replies = raw(
        run.server.path(),
        &[
            b"not json\n",
            b"[1]\n",
            b"\xff\xfe\n",
            b"\n  \n{\"cmd\": \"press\", \"action\": \"launch_missiles\"}\n",
            b"{\"cmd\": \"explode\"}\n",
            b"{\"cmd\": \"status\"}\n",
        ],
    );
    for reply in &replies[..3] {
        assert!(reply["error"].as_str().unwrap().starts_with("bad json: "));
    }
    assert_eq!(replies[3]["error"], "unknown action 'launch_missiles'");
    assert_eq!(replies[4]["error"], "unknown cmd 'explode'");
    assert_eq!(replies[5]["ok"], true);
    assert!(run.engine.triggers.lock().unwrap().is_empty());
}

#[test]
fn ask_replies_before_the_answer_and_uses_the_route() {
    let run = running(Stub::slow(Duration::from_millis(300)));
    let asked = Instant::now();
    let reply = run.send(Command::Ask {
        text: " eta ".to_owned(),
        route: Some("ask_broadcast".to_owned()),
        channels: None,
    });
    assert!(asked.elapsed() < Duration::from_millis(250));
    assert_eq!(
        reply,
        json!({"ok": true, "text": "eta", "channels": ["me", "squad"]})
    );
    eventually("the question", || {
        !run.engine.asked.lock().unwrap().is_empty()
    });
    assert_eq!(
        run.engine.asked.lock().unwrap()[0],
        ("eta".to_owned(), vec!["me".to_owned(), "squad".to_owned()])
    );
}

#[test]
fn mute_and_reset_reach_the_pipeline() {
    let run = running(Stub::new());
    assert_eq!(run.send(Command::Mute { on: true })["muted"], true);
    assert!(run.engine.muted.load(SeqCst));
    assert_eq!(run.send(Command::Mute { on: false })["muted"], false);
    assert!(!run.engine.muted.load(SeqCst));
    assert_eq!(run.send(Command::Reset), json!({"ok": true}));
    assert_eq!(run.engine.resets.load(SeqCst), 1);
}

#[test]
fn show_last_toggles_and_reports() {
    let run = running(Stub::new());
    assert_eq!(
        run.send(Command::ShowLast),
        json!({"ok": true, "pinned": true, "has_answer": true, "state": "pinned"})
    );
    assert_eq!(run.send(Command::Status)["pinned"], true);
    assert_eq!(run.send(Command::ShowLast)["pinned"], false);
}

#[test]
fn move_overlay_goes_to_the_engine_which_owns_the_pin() {
    let run = running(Stub::new());
    assert_eq!(run.send(Command::MoveOverlay), json!({"ok": true}));
    assert_eq!(run.engine.overlay_moves.load(SeqCst), 1);
}

#[test]
fn open_page_replies_with_the_link_or_the_reason() {
    let run = running(Stub::new());
    assert_eq!(
        run.send(Command::OpenPage),
        json!({"ok": true, "url": "https://lab.example/x.html", "name": "Thing"})
    );
    *run.engine.page.lock().unwrap() = None;
    assert_eq!(
        run.send(Command::OpenPage),
        json!({"ok": false, "error": "no page for that"})
    );
}

#[test]
fn subscribe_starts_with_the_status_then_streams_events_in_order() {
    let run = running(Stub::new());
    run.bus.publish(Event::new(EventKind::Status, "too early"));
    let mut stream = client::subscribe(run.server.path(), TIMEOUT).unwrap();
    assert_eq!(stream.status, run.engine.status());

    let moved = Event::new(EventKind::MoveOverlay, "");
    run.bus.publish(moved.clone());
    let answer = Event::new(EventKind::Append, "line one\nline \"two\" »");
    run.bus.publish(answer.clone());
    assert_eq!(stream.next_event().unwrap(), Some(moved));
    assert_eq!(stream.next_event().unwrap(), Some(answer));

    // The stream ends when the server closes, without any event to wake it.
    run.server.close();
    assert_eq!(stream.next_event().unwrap(), None);
}

#[test]
fn the_first_line_of_a_stream_is_an_ordinary_reply() {
    let run = running(Stub::new());
    let reply = &raw(run.server.path(), &[b"{\"cmd\": \"subscribe\"}\n"])[0];
    assert_eq!(
        (&reply["ok"], &reply["subscribed"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(reply["game"], "star-citizen");
}

#[test]
fn a_subscriber_that_stops_reading_is_cut_off_without_stalling_the_rest() {
    let run = running(Stub::new());
    let mut stuck = client::subscribe(run.server.path(), TIMEOUT).unwrap();
    let text = "x".repeat(1000);
    let started = Instant::now();
    // Far more than the socket buffer and the queue hold together.
    for _ in 0..QUEUE_LIMIT * 3 {
        run.bus
            .publish(Event::new(EventKind::Append, text.as_str()));
    }
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "publish blocked"
    );
    assert_eq!(run.bus.subscribers(), 0);
    assert_eq!(run.send(Command::Status)["ok"], true);
    let mut seen = 0;
    while let Ok(Some(_)) = stuck.next_event() {
        seen += 1;
    }
    assert!(seen < QUEUE_LIMIT * 3, "nothing was dropped");
}

#[test]
fn a_subscriber_that_hangs_up_is_forgotten() {
    let run = running(Stub::new());
    drop(client::subscribe(run.server.path(), TIMEOUT).unwrap());
    eventually("the subscriber to go", || {
        run.bus.publish(Event::new(EventKind::Hide, ""));
        run.bus.subscribers() == 0
    });
}

#[test]
fn a_ui_asks_for_the_extra_kinds_and_an_observer_never_sees_them() {
    let run = running(Stub::new());
    let mut observer = client::subscribe(run.server.path(), TIMEOUT).unwrap();
    let options = SubscribeOptions {
        ui: Surface::Overlay,
        events: vec![EventKind::Key, EventKind::Level],
    };
    let mut ui = client::subscribe_with(&options, run.server.path(), TIMEOUT).unwrap();
    assert_eq!(ui.events, options.events);
    assert!(observer.events.is_empty());
    assert_eq!(ui.status.protocol, gamehail_control::protocol::PROTOCOL);
    assert_eq!(run.bus.surface(), Surface::Overlay);

    let events = [
        Event::new(EventKind::Key, "down"),
        Event::new(EventKind::Status, "listening"),
        Event::new(EventKind::Level, "0.137"),
        Event::new(EventKind::Changed, "muted"),
        Event::new(EventKind::Key, "up"),
        Event::new(EventKind::Hide, ""),
    ];
    for event in &events {
        run.bus.publish(event.clone());
    }
    for n in [0, 1, 2, 4, 5] {
        assert_eq!(ui.next_event().unwrap().as_ref(), Some(&events[n]));
    }
    for n in [1, 5] {
        assert_eq!(observer.next_event().unwrap().as_ref(), Some(&events[n]));
    }
}

#[test]
fn a_ui_that_hangs_up_stops_counting_without_an_event_to_fail_on() {
    let run = running(Stub::new());
    let options = SubscribeOptions {
        ui: Surface::Tray,
        events: Vec::new(),
    };
    let ui = client::subscribe_with(&options, run.server.path(), TIMEOUT).unwrap();
    assert_eq!(run.bus.surface(), Surface::Tray);
    drop(ui);
    eventually("the tray to go", || run.bus.surface() == Surface::None);
}

#[test]
fn the_socket_is_private_and_gone_after_close() {
    let run = running(Stub::new());
    let path = run.server.path().to_path_buf();
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    run.server.close();
    assert!(!path.exists());
    let error = client::send(&Command::Status, &path, TIMEOUT).unwrap_err();
    assert!(matches!(error, ClientError::NotRunning { .. }));
}

#[test]
fn a_second_daemon_is_refused_and_leaves_the_first_alone() {
    let run = running(Stub::new());
    let second = ControlServer::start(run.server.path(), Stub::new(), EventBus::new());
    let Err(error) = second else {
        panic!("two daemons on one socket");
    };
    assert!(matches!(error, ServerError::AlreadyRunning(_)));
    assert!(
        error
            .to_string()
            .starts_with("another gamehail is listening on ")
    );
    assert_eq!(run.send(Command::Status)["ok"], true);
}

#[test]
fn a_leftover_socket_is_replaced_but_another_file_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/er/gp.sock");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    drop(UnixListener::bind(&path).unwrap()); // the file stays, nobody listens
    assert!(path.exists());
    let server = ControlServer::start(&path, Stub::new(), EventBus::new()).unwrap();
    assert!(client::send(&Command::Status, &path, TIMEOUT).is_ok());
    server.close();

    fs::write(&path, "notes").unwrap();
    assert!(ControlServer::start(&path, Stub::new(), EventBus::new()).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "notes");
}

#[test]
fn closing_leaves_a_socket_someone_else_bound_since() {
    let run = running(Stub::new());
    let path: PathBuf = run.server.path().to_path_buf();
    // Kept, not deleted, so the new file cannot reuse its inode number.
    fs::rename(&path, run.dir.path().join("moved")).unwrap();
    let _other = UnixListener::bind(&path).unwrap();
    run.server.close();
    assert!(path.exists());
}

struct Panics;

impl Engine for Panics {
    fn trigger(&self, _: Action, _: bool) {}
    fn route_for(&self, _: &str) -> Vec<String> {
        vec![]
    }
    fn ask(&self, _: &str, _: &[String]) {
        panic!("ask failed")
    }
    fn reset(&self) {
        panic!("backend is {}", "gone")
    }
    fn set_muted(&self, _: bool) {}
    fn toggle_last_answer(&self) -> ShowLast {
        panic!("static message")
    }
    fn move_overlay(&self) {}
    fn status(&self) -> Status {
        panic!("no status")
    }
}

#[test]
fn a_panicking_engine_is_an_error_reply() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gp.sock");
    let _server = ControlServer::start(&path, Arc::new(Panics), EventBus::new()).unwrap();
    let send = |command| client::send(&command, &path, TIMEOUT).unwrap();
    assert_eq!(
        send(Command::Reset),
        json!({"ok": false, "error": "backend is gone"})
    );
    assert_eq!(send(Command::ShowLast)["error"], "static message");
    let ask = Command::Ask {
        text: "x".to_owned(),
        route: None,
        channels: None,
    };
    assert_eq!(send(ask)["ok"], true);
    // The default of an engine that has no page lookup.
    assert_eq!(send(Command::OpenPage)["ok"], false);
    let refused = client::subscribe(&path, TIMEOUT);
    assert!(matches!(refused, Err(ClientError::Refused(m)) if m == "no status"));
}

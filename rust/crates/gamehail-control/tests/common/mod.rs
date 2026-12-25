//! Shared by the socket tests: a recording engine, the twin of `StubPipeline` in
//! `tests/test_ipc.py` and of `Stub` in `parity.py`.
#![allow(dead_code)] // each test binary uses a part of this

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command as Process,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

use gamehail_control::{
    protocol::{Action, LabPage, ShowLast, Status, Warmup},
    server::Engine,
};

pub struct Stub {
    pub triggers: Mutex<Vec<(Action, bool)>>,
    pub asked: Mutex<Vec<(String, Vec<String>)>>,
    pub resets: AtomicUsize,
    pub overlay_moves: AtomicUsize,
    pub muted: AtomicBool,
    pub pinned: AtomicBool,
    pub page: Mutex<Option<LabPage>>,
    /// How long `ask` takes.
    pub ask_time: Duration,
}

impl Stub {
    pub fn new() -> Arc<Self> {
        Self::slow(Duration::ZERO)
    }

    pub fn slow(ask_time: Duration) -> Arc<Self> {
        Arc::new(Self {
            triggers: Mutex::default(),
            asked: Mutex::default(),
            resets: AtomicUsize::new(0),
            overlay_moves: AtomicUsize::new(0),
            muted: AtomicBool::new(false),
            pinned: AtomicBool::new(false),
            page: Mutex::new(Some(LabPage {
                url: "https://lab.example/x.html".to_owned(),
                name: "Thing".to_owned(),
            })),
            ask_time,
        })
    }
}

impl Engine for Stub {
    fn trigger(&self, action: Action, pressed: bool) {
        self.triggers.lock().unwrap().push((action, pressed));
    }

    fn route_for(&self, route: &str) -> Vec<String> {
        match route {
            "ask_broadcast" => vec!["me".to_owned(), "squad".to_owned()],
            _ => vec!["me".to_owned()],
        }
    }

    fn ask(&self, text: &str, channels: &[String]) {
        std::thread::sleep(self.ask_time);
        self.asked
            .lock()
            .unwrap()
            .push((text.to_owned(), channels.to_vec()));
    }

    fn reset(&self) {
        self.resets.fetch_add(1, SeqCst);
    }

    fn set_muted(&self, muted: bool) {
        self.muted.store(muted, SeqCst);
    }

    fn toggle_last_answer(&self) -> ShowLast {
        let pinned = !self.pinned.fetch_xor(true, SeqCst);
        ShowLast {
            pinned,
            has_answer: true,
            state: if pinned { "pinned" } else { "hidden" }.to_owned(),
        }
    }

    fn move_overlay(&self) {
        self.overlay_moves.fetch_add(1, SeqCst);
    }

    fn open_page(&self) -> Result<LabPage, String> {
        let page = self.page.lock().unwrap().clone();
        page.ok_or_else(|| "no page for that".to_owned())
    }

    fn status(&self) -> Status {
        Status {
            state: "» wo ist Müller?".to_owned(),
            game: "star-citizen".to_owned(),
            game_name: "Star Citizen".to_owned(),
            busy: false,
            recording: false,
            muted: self.muted.load(SeqCst),
            profile: "default".to_owned(),
            backend: "persistent".to_owned(),
            model: "sonnet".to_owned(),
            question: "q".to_owned(),
            answer: "a \"quoted\"\nanswer".to_owned(),
            pinned: self.pinned.load(SeqCst),
            channels: vec!["me".to_owned()],
            routes: BTreeMap::from([("ask_voice".to_owned(), vec!["me".to_owned()])]),
            key_held: false,
            engine: "stub".to_owned(),
            protocol: gamehail_control::protocol::PROTOCOL,
            config: "/etc/gamehail/config.toml".to_owned(),
            warmup: Warmup::default(),
            obs: String::new(),
        }
    }
}

/// Wait for something another thread does.
pub fn eventually(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap()
}

/// The repo's Python (`GAMEHAIL_PYTHON` overrides), importing the package from `src/` and
/// writing nothing into it.
pub fn python() -> Process {
    let repo = repo();
    let program =
        std::env::var_os("GAMEHAIL_PYTHON").map_or(repo.join(".venv/bin/python"), PathBuf::from);
    let mut process = Process::new(program);
    process
        .env("PYTHONPATH", repo.join("src"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env_remove("GAMEHAIL_SOCKET");
    process
}

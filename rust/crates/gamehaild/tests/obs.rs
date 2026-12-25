//! The pages for OBS over real connections: what is refused, what a page is sent, and clients
//! that are slow, gone or too many.

mod common;

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

use common::eventually;
use gamehail_control::{
    config::ObsConfig,
    events::EventBus,
    protocol::{Event, EventKind, SubscribeOptions, Surface},
};
use gamehaild::obs::{Pages, describe};
use serde_json::{Value, json};

struct Rig {
    bus: EventBus,
    pages: Pages,
}

fn on(port: u16) -> ObsConfig {
    ObsConfig {
        enabled: true,
        port,
        ..ObsConfig::default()
    }
}

fn rig() -> Rig {
    let bus = EventBus::new();
    let pages = Pages::start(on(0), &bus).unwrap();
    Rig { bus, pages }
}

/// The scenes one page is sent.
struct Page(BufReader<TcpStream>);

impl Page {
    fn open(port: u16, path: &str) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut page = Self(BufReader::new(stream));
        let head = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        page.0.get_mut().write_all(head.as_bytes()).unwrap();
        assert_eq!(page.line().unwrap(), "HTTP/1.1 200 OK");
        while !page.line().unwrap().is_empty() {}
        page
    }

    fn line(&mut self) -> Option<String> {
        let mut line = String::new();
        let read = self.0.read_line(&mut line).unwrap();
        (read > 0).then(|| line.trim_end().to_owned())
    }

    /// The next message; `None` when the server has closed the stream.
    fn next(&mut self) -> Option<Value> {
        loop {
            let line = self.line()?;
            if let Some(told) = line.strip_prefix("data: ") {
                return Some(serde_json::from_str(told).unwrap());
            }
        }
    }

    /// Read on until the page shows this.
    fn until(&mut self, what: &str, check: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let scene = self.next().expect("the stream to go on")["scene"].take();
            if check(&scene) {
                return scene;
            }
            assert!(Instant::now() < deadline, "never showed {what}");
        }
    }
}

impl Rig {
    fn tell(&self, events: &[(EventKind, &str)]) {
        for (kind, payload) in events {
            self.bus.publish(Event::new(*kind, *payload));
        }
    }

    fn answer(&self, question: &str, answer: &str) {
        self.tell(&[
            (EventKind::Status, &format!("» {question}")),
            (EventKind::Answer, ""),
            (EventKind::Append, answer),
            (EventKind::Card, r#"{"id": "x", "name": "<b>X</b>"}"#),
            (EventKind::Answer, answer),
        ]);
    }

    /// Send this as it is and read all that comes back.
    fn raw(&self, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", self.pages.port())).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        // It may refuse, and hang up, before it has read everything.
        let _ = stream.write_all(request.as_bytes());
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply);
        String::from_utf8_lossy(&reply).into_owned()
    }

    fn get(&self, path: &str, headers: &str) -> String {
        let port = self.pages.port();
        self.raw(&format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{headers}\r\n"
        ))
    }
}

#[test]
fn the_pages_need_nothing_from_anywhere_else() {
    let rig = rig();
    for path in ["/answer", "/card?scale=1.5&side=right", "/all"] {
        let reply = rig.get(path, "Sec-Fetch-Site: none\r\n");
        let (head, page) = reply.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        for header in [
            "default-src 'none'",
            "frame-ancestors 'none'",
            "no-store",
            "nosniff",
        ] {
            assert!(head.contains(header), "{header} in {head}");
        }
        assert!(!head.to_lowercase().contains("access-control"), "{head}");
        // One script, by the nonce of this reply; no address of another machine anywhere.
        let nonce = head
            .split("'nonce-")
            .nth(1)
            .unwrap()
            .split('\'')
            .next()
            .unwrap();
        assert_eq!(page.matches("<script").count(), 1);
        assert!(page.contains(&format!("<script nonce=\"{nonce}\">")));
        assert!(!page.contains("{{") && !page.contains("//cdn") && !page.contains("http"));
        assert!(!page.contains("innerHTML"), "text goes in as text");
        assert!(rig.get(path, "").split("'nonce-").nth(1) != head.split("'nonce-").nth(1));
    }
}

#[test]
fn other_sites_and_other_requests_are_refused_and_told_nothing() {
    let rig = rig();
    let port = rig.pages.port();
    rig.answer("where", "Port Olisar.");
    let host = format!("Host: 127.0.0.1:{port}\r\n");
    let long = "x".repeat(40_000);
    for (request, status) in [
        (
            format!("GET /events HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"),
            403,
        ),
        (
            format!("GET /events HTTP/1.1\r\n{host}Origin: https://evil.example\r\n\r\n"),
            403,
        ),
        (
            format!("GET /events HTTP/1.1\r\n{host}Origin: null\r\n\r\n"),
            403,
        ),
        (
            format!("GET /all HTTP/1.1\r\n{host}Sec-Fetch-Site: cross-site\r\n\r\n"),
            403,
        ),
        (
            format!("POST /events HTTP/1.1\r\n{host}Content-Length: 0\r\n\r\n"),
            405,
        ),
        (format!("OPTIONS /events HTTP/1.1\r\n{host}\r\n"), 405),
        (format!("GET / HTTP/1.1\r\n{host}\r\n"), 404),
        (
            format!("GET http://127.0.0.1:{port}/all HTTP/1.1\r\n{host}\r\n"),
            404,
        ),
        ("GET /all HTTP/1.1\r\n\r\n".to_owned(), 400),
        ("{\"cmd\": \"status\"}\n\n".to_owned(), 400),
        (format!("GET /all HTTP/1.1\r\n{host}X: {long}\r\n\r\n"), 400),
    ] {
        let reply = rig.raw(&request);
        // One that is cut off for its length may not get to read why.
        if !(reply.is_empty() && request.len() > 16 << 10) {
            let want = format!("HTTP/1.1 {status} ");
            assert!(reply.starts_with(&want), "{:.80} -> {reply:.80}", request);
        }
        assert!(!reply.contains("Olisar"));
        assert!(!reply.to_lowercase().contains("access-control"));
    }
    // It takes connections from this machine only.
    let listening = std::fs::read_to_string("/proc/net/tcp").unwrap();
    let ours = format!("0100007F:{port:04X}");
    assert!(listening.contains(&ours));
}

#[test]
fn a_page_gets_what_is_up_and_every_change() {
    let rig = rig();
    rig.answer("where", "Port Olisar.");
    let mut page = Page::open(rig.pages.port(), "/events");
    let scene = page.until("the answer", |s| s["done"] == true);
    assert_eq!(scene["question"], "where");
    assert_eq!(scene["answer"], "Port Olisar.");
    assert_eq!(scene["card"]["name"], "<b>X</b>");
    assert!(scene["age"].as_u64().unwrap() < 5_000);
    // Dismissed: at once, and with nothing left to show.
    rig.tell(&[(EventKind::Hide, "")]);
    page.until("nothing", Value::is_null);

    let mut squad = Page::open(rig.pages.port(), "/events?only=squad");
    rig.answer("for me", "Yes.");
    page.until("the next answer", |s| s["answer"] == "Yes.");
    for (kind, payload) in [
        (EventKind::Status, "» for all"),
        (EventKind::Answer, ""),
        (EventKind::Append, "No."),
    ] {
        rig.bus.publish(Event {
            squad: true,
            ..Event::new(kind, payload)
        });
    }
    loop {
        let scene = squad.next().unwrap()["scene"].take();
        assert_ne!(scene["answer"], "Yes.");
        if scene["answer"] == "No." {
            break;
        }
    }
}

#[test]
fn a_restarted_engine_is_found_again_on_the_same_port() {
    let Rig { bus, pages } = rig();
    let port = pages.port();
    let mut page = Page::open(port, "/events");
    let version = page.next().unwrap()["page"].clone();
    let started = Instant::now();
    drop(pages);
    assert_eq!(
        page.next(),
        None,
        "the stream ends, which is what makes a page reconnect"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());

    let pages = Pages::start(on(port), &bus).unwrap();
    let rig = Rig { bus, pages };
    let mut page = Page::open(port, "/events");
    let told = page.next().unwrap();
    assert_eq!(told, json!({"page": version, "scene": null}));
    rig.answer("where", "Here.");
    page.until("the answer", |s| s["answer"] == "Here.");
    // A second one is turned away with a reason, which `status` passes on.
    let second = Pages::start(on(port), &rig.bus);
    assert_eq!(
        describe(Some(&second)),
        format!("failed: port {port} is used by another program")
    );
}

#[test]
fn a_page_that_does_not_read_holds_up_nobody_and_misses_nothing_that_counts() {
    let rig = rig();
    let mut stuck = Page::open(rig.pages.port(), "/events");
    let mut quick = Page::open(rig.pages.port(), "/events");
    // Megabytes in all: far more than the connection holds.
    let long = "word ".repeat(2_000);
    let started = Instant::now();
    for n in 0..400 {
        rig.answer(&n.to_string(), &long);
    }
    rig.answer("last", "The end.");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "publishing waited"
    );
    let end = |s: &Value| s["answer"] == "The end." && s["done"] == true;
    quick.until("the end", end);
    // Skipped to the end instead of being sent all of it.
    let mut messages = 0;
    loop {
        messages += 1;
        if end(&stuck.next().expect("not cut off")["scene"]) {
            break;
        }
    }
    assert!(messages < 100, "{messages}");
    assert_eq!(rig.bus.subscribers(), 1);
}

#[test]
fn there_is_an_end_to_how_many_can_connect() {
    let rig = rig();
    let port = rig.pages.port();
    let mut open: Vec<Page> = (0..24).map(|_| Page::open(port, "/events")).collect();
    assert!(rig.get("/all", "").starts_with("HTTP/1.1 503 "));
    open.truncate(10);
    // Those that hung up are noticed when there is something to tell them.
    rig.answer("where", "Here.");
    rig.answer("where", "There.");
    eventually("room for another", || {
        rig.tell(&[(EventKind::Hide, "")]);
        rig.answer("where", "Here.");
        std::thread::sleep(Duration::from_millis(50));
        rig.get("/all", "").starts_with("HTTP/1.1 200 ")
    });
}

#[test]
fn a_pinned_answer_stays_only_while_an_overlay_can_take_it_down() {
    let rig = rig();
    let mut page = Page::open(rig.pages.port(), "/events");
    let last = r#"{"question": "q", "answer": "a"}"#;
    rig.tell(&[(EventKind::ShowLast, last)]);
    assert_eq!(
        page.until("the answer", |s| s["answer"] == "a")["pinned"],
        false
    );
    let overlay = rig.bus.subscribe_with(&SubscribeOptions {
        ui: Surface::Overlay,
        events: Vec::new(),
    });
    rig.tell(&[(EventKind::Hide, ""), (EventKind::ShowLast, last)]);
    page.until("the pin", |s| s["pinned"] == true);
    drop(overlay);
    page.until("the end of the pin", |s| s["pinned"] == false);
}

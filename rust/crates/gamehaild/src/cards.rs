//! The card that is up: built from a turn's lookups when its answer begins, filled in by a
//! few lookups of the engine's own, published as `card` events (`docs/cards.md`).
//!
//! The pipeline says when a turn begins, what it looked up and when it ended; everything else
//! happens here, and nothing here holds a turn up: filling in runs on a thread of its own,
//! after the answer has begun, and ends when the next question comes.
//!
//! This also knows who an answer is for ([`Turn`]), and marks the events of one that is
//! private or goes to the squad, for whatever shows them to others.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, Mutex, TryLockError},
    thread,
    time::{Duration, Instant},
};

use gamehail_control::{
    card::Card,
    config::{BackendConfig, TtsConfig},
    events::EventBus,
    protocol::{Event, EventKind},
};
use log::{debug, warn};
use serde_json::{Value, json};

use crate::{
    Stop,
    backend::ToolCall,
    card::Subject,
    lock,
    mcp::{self, Hosted, HostedError, field},
    prewarm::{self, may_use},
};

/// The time limits of filling in; tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// For all of one card's lookups. None is begun after it.
    pub budget: Duration,
    /// How long the server may stay silent in one.
    pub patience: Duration,
    /// How long a looked-up price is good for. The rest is good for as long as the build.
    pub price_ttl: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            budget: Duration::from_secs(8),
            patience: Duration::from_secs(4),
            price_ttl: Duration::from_secs(600),
        }
    }
}

/// The longest a shutdown waits for a lookup under way.
const CLOSE_PATIENCE: Duration = Duration::from_secs(2);

/// Lookups kept, at most.
const CACHED: usize = 200;

/// The tools a card may use. Each only reads; the game's module has to allow it as well.
const TOOLS: [&str; 10] = [
    "item",
    "where_to_buy",
    "where_found",
    "where_mined",
    "scan_signature",
    "contract",
    "compare",
    "uex_commodity_prices",
    "uex_terminals",
    "site",
];

/// Those whose answers go out of date without a new build: UEX's, which players report.
const PRICED: [&str; 3] = ["where_to_buy", "uex_commodity_prices", "uex_terminals"];

/// Who may see a turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Audience {
    private: bool,
    squad: bool,
}

impl Audience {
    fn mark(self, event: Event) -> Event {
        Event {
            private: event.private || self.private,
            // What is private does not go to the squad's screens either.
            squad: self.squad && !self.private,
            ..event
        }
    }
}

struct Shown {
    turn: u64,
    subject: Subject,
    card: Arc<Card>,
    /// The answer, which says which shop was spoken of.
    answer: String,
}

/// The last finished answer's card.
struct Last {
    turn: u64,
    question: String,
    answer: String,
    audience: Audience,
    card: Option<Arc<Card>>,
}

#[derive(Default)]
struct State {
    /// The turns being answered. Typed questions can overlap a spoken one.
    turns: BTreeMap<u64, Audience>,
    next: u64,
    shown: Option<Shown>,
    /// Who the shown card is for.
    audience: Audience,
    last: Option<Last>,
    /// Ends the filling in under way.
    filling: Arc<Stop>,
}

/// Tool and arguments -> when it was asked, and the answer; `None` for a miss.
#[derive(Default)]
struct Cache {
    build: String,
    kept: HashMap<String, (Instant, Option<String>)>,
}

struct Inner {
    bus: EventBus,
    limits: Limits,
    state: Mutex<State>,
    cache: Mutex<Cache>,
    /// Held while a card is filled in: one session at a time.
    one: Mutex<()>,
}

/// See the module docs.
pub struct Cards(Arc<Inner>);

/// A question being answered. Until it is dropped, events are for who it is for.
pub struct Turn {
    cards: Arc<Inner>,
    id: u64,
    calls: Vec<ToolCall>,
}

/// Whether an answer spoken on these channels reaches the squad, as the settings window tells
/// which outputs are the user's own: a channel is not if it plays on the chat mix, is named
/// for the squad, or is only used when asking for the squad.
pub fn reaches_squad(tts: &TtsConfig, route: &[String]) -> bool {
    let used =
        |action: &str, name: &String| tts.routes.get(action).is_some_and(|r| r.contains(name));
    tts.enabled
        && tts.channels.iter().any(|channel| {
            let name = &channel.name;
            channel.enabled
                && route.contains(name)
                && (name == "squad"
                    || channel.target.contains("chat_mix")
                    || (used("ask_broadcast", name)
                        && !used("ask_voice", name)
                        && !used("ask_screen", name)))
        })
}

impl Cards {
    pub fn new(bus: EventBus) -> Self {
        Self::with(bus, Limits::default())
    }

    pub fn with(bus: EventBus, limits: Limits) -> Self {
        Self(Arc::new(Inner {
            bus,
            limits,
            state: Mutex::default(),
            cache: Mutex::default(),
            one: Mutex::default(),
        }))
    }

    /// A question is about to be answered. The one before gets no more filling in, and nothing
    /// is published about its card: whoever shows it would put it beside the new answer.
    pub fn begin(&self, squad: bool) -> Turn {
        let mut state = lock(&self.0.state);
        state.next += 1;
        let id = state.next;
        let audience = Audience {
            private: false,
            squad,
        };
        state.turns.insert(id, audience);
        state.settle();
        Turn {
            cards: Arc::clone(&self.0),
            id,
            calls: Vec::new(),
        }
    }

    /// The answers being given are for the user's own eyes. From here on their events say so,
    /// and whatever shows them to others takes down what it has.
    pub fn keep_private(&self) {
        let mut state = lock(&self.0.state);
        for audience in state.turns.values_mut() {
            audience.private = true;
        }
        let shown = state.shown.as_ref().map(|shown| shown.turn);
        if shown.is_some_and(|turn| state.turns.contains_key(&turn)) {
            state.audience.private = true;
        }
    }

    /// `event` with who the answers being given are for. With more than one, the narrowest.
    pub fn marked(&self, event: Event) -> Event {
        let state = lock(&self.0.state);
        let audience = Audience {
            private: state.turns.values().any(|a| a.private),
            squad: !state.turns.is_empty() && state.turns.values().all(|a| a.squad),
        };
        audience.mark(event)
    }

    /// The user dismissed the answer: nothing more is looked up for it, and its card says so.
    pub fn stop_filling(&self) {
        let mut state = lock(&self.0.state);
        if let Some(card) = state.settle() {
            let event = state.audience.mark(card_event(Some(&card)));
            self.0.bus.publish(event);
        }
    }

    /// Drop what is being looked up, and give a session a moment to be ended on the server.
    pub fn close(&self) {
        self.stop_filling();
        let deadline = Instant::now() + CLOSE_PATIENCE;
        while Instant::now() < deadline {
            if !matches!(self.0.one.try_lock(), Err(TryLockError::WouldBlock)) {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Another game: its things are not this one's.
    pub fn forget(&self) {
        let mut state = lock(&self.0.state);
        state.filling.set();
        state.shown = None;
        *lock(&self.0.cache) = Cache::default();
    }

    /// The `card` event for the card that is up.
    pub fn event(&self) -> Option<Event> {
        let state = lock(&self.0.state);
        let shown = state.shown.as_ref()?;
        let event = card_event(Some(&shown.card));
        (!event.payload.is_empty()).then(|| state.audience.mark(event))
    }

    /// The `show_last` event for the last finished exchange, its card included.
    pub fn show_last(&self, question: &str, answer: &str) -> Event {
        let mut payload = json!({"question": question, "answer": answer});
        let state = lock(&self.0.state);
        // With two answers ending at once it can be the other one's, and who may see this one is
        // not known.
        let last = state.last.as_ref();
        let last = last.filter(|last| last.question == question && last.answer == answer);
        let card = last.and_then(|last| last.card.as_ref());
        if let Some(card) = card.filter(|card| worth_showing(card)) {
            payload["card"] = json!(**card);
        }
        let event = Event::new(EventKind::ShowLast, payload.to_string());
        let unknown = Audience {
            private: true,
            squad: false,
        };
        last.map_or(unknown, |last| last.audience).mark(event)
    }
}

/// Whether it says more than a name. One that does not is not put up, but may be filled in.
fn worth_showing(card: &Card) -> bool {
    !card.figures.is_empty() || !card.rows.is_empty()
}

fn card_event(card: Option<&Card>) -> Event {
    let card = card.filter(|card| worth_showing(card));
    let payload = card.map(|card| json!(card).to_string());
    Event::new(EventKind::Card, payload.unwrap_or_default())
}

impl State {
    /// The card that is up, for a turn to go on from. What a private answer put up says something
    /// about it, so an answer that others may see starts afresh.
    fn before(&self, audience: Audience) -> Option<&Shown> {
        let shown = self.shown.as_ref();
        shown.filter(|_| audience.private || !self.audience.private)
    }

    /// End the filling in. The card that no longer waits for more, if it did.
    fn settle(&mut self) -> Option<Arc<Card>> {
        self.filling.set();
        self.redraw(false)
    }

    /// Build the card that is up again from what is known. `None` when it stays the same.
    fn redraw(&mut self, more: bool) -> Option<Arc<Card>> {
        let shown = self.shown.as_mut()?;
        let card = shown.subject.card(&shown.answer, more);
        if card == *shown.card {
            return None;
        }
        shown.card = Arc::new(card);
        if let Some(last) = self.last.as_mut().filter(|last| last.turn == shown.turn) {
            last.card = Some(Arc::clone(&shown.card));
        }
        Some(Arc::clone(&shown.card))
    }
}

impl Turn {
    /// This answer may draw on something that is for the user's own eyes: its events say so from
    /// here on. Before it has said anything, or use `Pipeline::keep_private`.
    pub fn keep_private(&self) {
        if let Some(audience) = lock(&self.cards.state).turns.get_mut(&self.id) {
            audience.private = true;
        }
    }

    /// The answer has got as far as `answer`, and `calls` more lookups have worked. `backend`
    /// is asked for only if the card lacks something.
    pub fn found(
        &mut self,
        calls: &[ToolCall],
        answer: &str,
        backend: impl FnOnce() -> BackendConfig,
    ) {
        self.calls.extend_from_slice(calls);
        if !answer.trim().is_empty() && !self.calls.is_empty() {
            let undecided = {
                let state = lock(&self.cards.state);
                state
                    .shown
                    .as_ref()
                    .is_none_or(|shown| shown.turn != self.id)
            };
            // Later words may name another of the things looked up, but the card should not
            // flicker through them: the end of the answer settles it.
            if undecided || !calls.is_empty() {
                self.show(answer, false, backend);
            }
        }
    }

    /// The answer has ended; call before the event that says so.
    pub fn finish(
        &mut self,
        question: &str,
        answer: &str,
        backend: impl FnOnce() -> BackendConfig,
    ) {
        if !self.show(answer, true, backend) {
            let mut state = lock(&self.cards.state);
            // Nothing was looked up: the card stays only for more about the same thing.
            let calls = &self.calls;
            let stays =
                |shown: &Shown| calls.is_empty() && shown.subject.still_meant(question, answer);
            let audience = state.turns.get(&self.id).copied().unwrap_or_default();
            if state.before(audience).is_some_and(stays) {
                // Nor may it come out again after a private question about it.
                state.audience = audience;
                if let Some(shown) = &mut state.shown {
                    shown.turn = self.id;
                }
            } else {
                state.shown = None;
                state.audience = audience;
            }
            let event = card_event(state.shown.as_ref().map(|shown| &*shown.card));
            self.cards.bus.publish(audience.mark(event));
        }
        let mut state = lock(&self.cards.state);
        if !answer.is_empty() {
            let audience = state.turns.get(&self.id).copied().unwrap_or_default();
            let card = state.shown.as_ref().map(|shown| Arc::clone(&shown.card));
            state.last = Some(Last {
                turn: self.id,
                question: question.to_owned(),
                answer: answer.to_owned(),
                audience,
                card,
            });
        }
    }

    /// Put up the card for what was looked up, if it was about something.
    fn show(&self, answer: &str, done: bool, backend: impl FnOnce() -> BackendConfig) -> bool {
        if self.calls.is_empty() {
            return false;
        }
        let (stop, wants) = {
            let mut state = lock(&self.cards.state);
            let audience = state.turns.get(&self.id).copied().unwrap_or_default();
            let before = state.before(audience).map(|shown| &shown.subject);
            let Some(subject) = Subject::find(&self.calls, answer, done, before) else {
                return false;
            };
            // An answer that a newer question has overtaken gets nothing filled in.
            let newest = self.id == state.next;
            let wants = if newest { subject.wants() } else { Vec::new() };
            let shown = state.shown.as_ref().filter(|shown| shown.turn == self.id);
            // The end of an answer whose card is up and being filled in already.
            let same = shown.is_some_and(|shown| shown.subject.is_same(&subject));
            // Unless the end of it made it another card of that thing: a recipe wants other
            // lookups than the thing itself.
            let asked = shown.map(|shown| shown.subject.wants());
            let again = !same || asked.as_ref() != Some(&wants);
            let filling = same && !state.filling.is_set();
            let card = Arc::new(subject.card(answer, !wants.is_empty() && (filling || again)));
            let news = !same || state.shown.as_ref().is_none_or(|shown| shown.card != card);
            state.shown = Some(Shown {
                turn: self.id,
                subject,
                card: Arc::clone(&card),
                answer: answer.to_owned(),
            });
            state.audience = audience;
            if news {
                self.cards
                    .bus
                    .publish(audience.mark(card_event(Some(&card))));
            }
            if !again || wants.is_empty() {
                return true;
            }
            state.filling.set();
            state.filling = Arc::default();
            (Arc::clone(&state.filling), wants)
        };
        let (cards, turn, backend) = (Arc::clone(&self.cards), self.id, backend());
        let spawned = thread::Builder::new()
            .name("card".to_owned())
            .spawn(move || cards.fill(turn, &wants, &backend, &stop));
        if let Err(e) = spawned {
            warn!("the card stays as it is: {e}");
        }
        true
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        lock(&self.cards.state).turns.remove(&self.id);
    }
}

/// Where the lookups go: a session opened by the first one that is not in the cache.
enum Server<'a> {
    Unopened,
    Open(Hosted<'a>),
    Local(&'a Value),
    Gone,
}

impl Inner {
    /// Look up what the card lacks and publish it as it comes in.
    fn fill(
        &self,
        turn: u64,
        wants: &[(&'static str, Value)],
        backend: &BackendConfig,
        stop: &Stop,
    ) {
        let _one = lock(&self.one);
        let deadline = Instant::now() + self.limits.budget;
        let Some(name) = self.shown(turn, |shown| shown.subject.server.clone()) else {
            return;
        };
        let read = |config: &Option<std::path::PathBuf>| -> Option<Value> {
            let servers = mcp::servers(config.as_deref().map(Path::new));
            let servers = servers.inspect_err(|e| debug!("no lookups for the card: {e}"));
            let mut servers = servers.ok()?.into_iter();
            servers
                .find(|(server, _)| *server == name)
                .map(|(_, server)| server)
        };
        let servers: Vec<Value> = [&backend.mcp_config, &backend.mcp_fallback]
            .into_iter()
            .filter_map(read)
            .collect();
        let mut server = Server::Unopened;
        // What a lookup brings may want more: the next page of a terminal's prices.
        let mut wants: Vec<(&str, Value)> = wants.to_vec();
        let mut asked: Vec<String> = Vec::new();
        while !wants.is_empty() {
            let (tool, args) = wants.remove(0);
            let id = format!("{tool} {args}");
            asked.push(id.clone());
            let late = stop.is_set() || Instant::now() >= deadline;
            if late || !TOOLS.contains(&tool) || !may_use(&backend.allowed_tools, &name, tool) {
                continue;
            }
            let answer = match self.cached(&id, tool) {
                Some(answer) => answer,
                None => {
                    let answer = self.ask(&servers, &mut server, tool, &args, stop, deadline);
                    let Some(answer) = answer else { continue };
                    self.keep(id, answer.clone());
                    answer
                }
            };
            let call = answer.map(|result| ToolCall {
                name: format!("mcp__{name}__{tool}"),
                args: args.clone(),
                result,
            });
            // The server having nothing on one says nothing about the others.
            if let Some(call) = &call {
                let more = self.learn(turn, Some(call), &wants, &asked, stop);
                wants.extend(more);
            }
        }
        // Whatever was not found, this is all there will be.
        self.learn(turn, None, &[], &asked, stop);
    }

    /// `None` when there was no asking; `Some(None)` when the server has nothing on it.
    fn ask<'a>(
        &self,
        servers: &'a [Value],
        server: &mut Server<'a>,
        tool: &str,
        args: &Value,
        stop: &Stop,
        deadline: Instant,
    ) -> Option<Option<String>> {
        if matches!(server, Server::Unopened) {
            *server = Server::Gone;
            for candidate in servers {
                if field(candidate, "url").is_none() {
                    *server = Server::Local(candidate);
                    break;
                }
                match Hosted::open(candidate, self.limits.patience) {
                    Ok(hosted) => {
                        *server = Server::Open(hosted);
                        break;
                    }
                    Err(e) => debug!("no lookups for the card: {e}"),
                }
            }
        }
        let result = match server {
            Server::Unopened | Server::Gone => return None,
            Server::Open(hosted) => match hosted.call_with(tool, args) {
                Ok(result) => result?,
                Err(e) => {
                    debug!("{tool} for the card: {e}");
                    if e == HostedError::Unreachable || e == HostedError::Timeout {
                        *server = Server::Gone; // it will not do better for the next one
                    }
                    return None;
                }
            },
            Server::Local(command) => {
                let calls = [(tool.to_owned(), args.clone())];
                // A process per lookup, which is ended when nobody waits for it any more.
                let ended = Stop::default();
                thread::scope(|scope| {
                    let asked = scope.spawn(|| prewarm::run(command, &calls, &ended));
                    while !asked.is_finished() {
                        if stop.wait(Duration::from_millis(50)) || Instant::now() >= deadline {
                            ended.set();
                            break;
                        }
                    }
                    asked.join().ok()?.ok()?.into_iter().next()
                })?
            }
        };
        if result["isError"] == true {
            return Some(None);
        }
        let parts = result["content"].as_array()?;
        Some(Some(
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect(),
        ))
    }

    fn shown<T>(&self, turn: u64, read: impl FnOnce(&Shown) -> T) -> Option<T> {
        let state = lock(&self.state);
        state
            .shown
            .as_ref()
            .filter(|shown| shown.turn == turn)
            .map(read)
    }

    /// Add a lookup to the card, or with `None` say that there are no more. Whoever set `stop`
    /// has seen to the card already. The lookups it wants now that are neither `waiting` nor
    /// `asked`.
    fn learn(
        &self,
        turn: u64,
        call: Option<&ToolCall>,
        waiting: &[(&'static str, Value)],
        asked: &[String],
        stop: &Stop,
    ) -> Vec<(&'static str, Value)> {
        let mut state = lock(&self.state);
        if stop.is_set() {
            return Vec::new();
        }
        let Some(shown) = state.shown.as_mut().filter(|shown| shown.turn == turn) else {
            return Vec::new();
        };
        let mut more = Vec::new();
        match call {
            Some(call) => {
                shown.subject.learn(call);
                let known = |id: &String| {
                    asked.contains(id) || waiting.iter().any(|(t, a)| format!("{t} {a}") == *id)
                };
                let wanted = shown.subject.wants().into_iter();
                more.extend(wanted.filter(|(tool, args)| !known(&format!("{tool} {args}"))));
            }
            // With the lock held: whoever builds this card next must not say more is coming.
            None => stop.set(),
        }
        if let Some(card) = state.redraw(!waiting.is_empty() || !more.is_empty()) {
            let event = state.audience.mark(card_event(Some(&card)));
            self.bus.publish(event);
        }
        more
    }

    fn cached(&self, id: &str, tool: &str) -> Option<Option<String>> {
        let cache = lock(&self.cache);
        let (at, answer) = cache.kept.get(id)?;
        let good = !PRICED.contains(&tool) || at.elapsed() < self.limits.price_ttl;
        good.then(|| answer.clone())
    }

    fn keep(&self, id: String, answer: Option<String>) {
        let build = answer.as_deref().and_then(|answer| {
            let answer: Value = serde_json::from_str(answer).ok()?;
            Some(answer["build"].as_str()?.to_owned())
        });
        let mut cache = lock(&self.cache);
        if let Some(build) = build.filter(|build| *build != cache.build) {
            *cache = Cache {
                build,
                kept: HashMap::new(),
            };
        }
        if cache.kept.len() >= CACHED {
            cache.kept.clear();
        }
        cache.kept.insert(id, (Instant::now(), answer));
    }
}

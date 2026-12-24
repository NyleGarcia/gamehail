//! The daemon's event bus: the Rust shape of the `Queue` the Python pipeline shares with
//! the Qt dispatcher (`pipeline.py`, `ui/app.py`).
//!
//! The pipeline publishes; each `subscribe` connection, and the headless stdout printer,
//! holds a [`Subscription`]. Python has one consumer and an unbounded queue. Here there can
//! be several consumers and none of them may stall the pipeline, so each subscription has
//! its own bounded queue and a subscriber that falls [`QUEUE_LIMIT`] events behind is
//! dropped: its iterator ends and the socket closes, so the client reconnects and gets a
//! fresh `status` snapshot.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
    },
    time::Duration,
};

use crate::protocol::{Event, EventKind, SubscribeOptions, Surface};

/// Events a subscriber may have waiting before it is cut off. A long answer is a few
/// hundred `append` events.
pub const QUEUE_LIMIT: usize = 4096;

/// `level` events a slow subscriber may have waiting before further ones are skipped for
/// it. The meter only wants the latest, so a UI that stalls loses frames, never the
/// stream: levels cannot push it towards [`QUEUE_LIMIT`].
pub const LEVEL_BACKLOG: usize = 8;

struct Subscriber {
    id: usize,
    tx: SyncSender<Event>,
    /// The extra kinds this one asked for.
    extra: Vec<EventKind>,
    ui: Surface,
    /// Events sent and not yet received.
    waiting: Arc<AtomicUsize>,
}

#[derive(Default)]
struct Inner {
    subscribers: Vec<Subscriber>,
    next_id: usize,
}

/// Cheap to clone; all clones publish to the same subscribers.
#[derive(Clone, Default)]
pub struct EventBus {
    inner: Arc<Mutex<Inner>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Deliver to every live subscriber, in order, without blocking. Subscribers that have
    /// gone away or are full are removed.
    ///
    /// The extra kinds ([`EventKind::EXTRA`]) go only to subscribers that asked for them,
    /// and `level` is skipped for one that is [`LEVEL_BACKLOG`] behind.
    ///
    /// Ordering matters to the pinned-answer logic: the pipeline publishes while holding
    /// its pin lock so the flag and the event order cannot disagree (`Pipeline._emit`).
    pub fn publish(&self, event: Event) {
        let kind = event.kind;
        self.inner().subscribers.retain(|subscriber| {
            if kind.is_extra() && !subscriber.extra.contains(&kind) {
                return true;
            }
            if kind == EventKind::Level && subscriber.waiting.load(Relaxed) >= LEVEL_BACKLOG {
                return true;
            }
            let sent = subscriber.tx.try_send(event.clone()).is_ok();
            if sent {
                subscriber.waiting.fetch_add(1, Relaxed);
            }
            sent
        });
    }

    /// A new subscriber to the seven kinds of the Python queue. It sees events published
    /// after this call only.
    pub fn subscribe(&self) -> Subscription {
        self.subscribe_with(&SubscribeOptions::default())
    }

    /// A new subscriber that also gets the extra kinds it names, and counts as the
    /// surface it says it is until it is dropped.
    pub fn subscribe_with(&self, options: &SubscribeOptions) -> Subscription {
        let (tx, rx) = sync_channel(QUEUE_LIMIT);
        let waiting = Arc::new(AtomicUsize::new(0));
        let mut inner = self.inner();
        let id = inner.next_id;
        inner.next_id += 1;
        inner.subscribers.push(Subscriber {
            id,
            tx,
            extra: options.events.clone(),
            ui: options.ui,
            waiting: Arc::clone(&waiting),
        });
        Subscription {
            rx,
            id,
            waiting,
            bus: Arc::downgrade(&self.inner),
        }
    }

    /// Number of subscribers (for logs and tests). One that was cut off for falling behind
    /// is counted until the [`publish`](Self::publish) that notices; one that was dropped
    /// is gone at once.
    pub fn subscribers(&self) -> usize {
        self.inner().subscribers.len()
    }

    /// Whether any subscriber asked for this extra kind. The engine checks before it does
    /// work only such an event needs: no `level` subscriber, no level thread.
    pub fn wanted(&self, kind: EventKind) -> bool {
        let inner = self.inner();
        inner.subscribers.iter().any(|s| s.extra.contains(&kind))
    }

    /// The best surface among the connected subscribers: an overlay if any has one, else a
    /// tray, else none. What `show-last` replies depends on it.
    pub fn surface(&self) -> Surface {
        let inner = self.inner();
        inner
            .subscribers
            .iter()
            .map(|s| s.ui)
            .max()
            .unwrap_or_default()
    }

    /// The subscribers that have an overlay, by an id that is never used again. An answer is
    /// pinned on these: once they are all gone so is the pin, even if another UI has
    /// connected since.
    pub fn overlays(&self) -> Vec<usize> {
        let inner = self.inner();
        let overlays = inner
            .subscribers
            .iter()
            .filter(|s| s.ui == Surface::Overlay);
        overlays.map(|s| s.id).collect()
    }

    /// A panic while the lock is held cannot leave the list half-changed.
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One consumer's end of the bus. Dropping it unsubscribes.
pub struct Subscription {
    rx: Receiver<Event>,
    id: usize,
    waiting: Arc<AtomicUsize>,
    bus: Weak<Mutex<Inner>>,
}

impl Subscription {
    /// The next event, waiting up to `timeout`. `Ok(None)` on timeout; `Err` once the bus
    /// has dropped this subscriber or shut down and every queued event has been read.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<Event>, Disconnected> {
        match self.rx.recv_timeout(timeout) {
            Ok(event) => {
                self.waiting.fetch_sub(1, Relaxed);
                Ok(Some(event))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(Disconnected),
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(bus) = self.bus.upgrade() {
            let mut inner = bus.lock().unwrap_or_else(PoisonError::into_inner);
            inner.subscribers.retain(|s| s.id != self.id);
        }
    }
}

/// The subscription has ended: it fell too far behind, or the daemon is going away.
#[derive(Debug, thiserror::Error)]
#[error("event subscription closed")]
pub struct Disconnected;

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Duration = Duration::ZERO;

    #[test]
    fn every_subscriber_gets_every_later_event_in_order() {
        let bus = EventBus::new();
        bus.publish(Event::new(EventKind::Status, "before"));
        let (a, b) = (bus.subscribe(), bus.clone().subscribe());
        for text in ["one", "two"] {
            bus.publish(Event::new(EventKind::Append, text));
        }
        for sub in [&a, &b] {
            for text in ["one", "two"] {
                let event = sub.recv_timeout(NOW).unwrap().unwrap();
                assert_eq!(event.payload, text);
            }
            assert_eq!(sub.recv_timeout(NOW).unwrap(), None);
        }
        drop(b);
        bus.publish(Event::new(EventKind::Hide, ""));
        assert_eq!(bus.subscribers(), 1);
    }

    #[test]
    fn a_subscriber_that_falls_too_far_behind_is_cut_off() {
        let bus = EventBus::new();
        let (slow, quick) = (bus.subscribe(), bus.subscribe());
        for n in 0..=QUEUE_LIMIT {
            bus.publish(Event::new(EventKind::Append, n.to_string()));
            quick.recv_timeout(NOW).unwrap().unwrap();
        }
        assert_eq!(bus.subscribers(), 1);
        for _ in 0..QUEUE_LIMIT {
            slow.recv_timeout(NOW).unwrap().unwrap();
        }
        assert!(slow.recv_timeout(NOW).is_err());
    }

    #[test]
    fn extra_kinds_reach_only_those_who_asked() {
        let bus = EventBus::new();
        let plain = bus.subscribe();
        let ui = bus.subscribe_with(&SubscribeOptions {
            ui: Surface::Overlay,
            events: vec![EventKind::Key, EventKind::Level],
        });
        assert!(bus.wanted(EventKind::Level));
        assert!(!bus.wanted(EventKind::Changed));
        bus.publish(Event::new(EventKind::Key, "down"));
        bus.publish(Event::new(EventKind::Changed, "muted"));
        bus.publish(Event::new(EventKind::Status, "listening"));
        let kinds = |sub: &Subscription| {
            std::iter::from_fn(|| sub.recv_timeout(NOW).unwrap())
                .map(|event| event.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(kinds(&plain), [EventKind::Status]);
        assert_eq!(kinds(&ui), [EventKind::Key, EventKind::Status]);
    }

    #[test]
    fn levels_are_skipped_for_a_slow_subscriber_and_never_cut_it_off() {
        let bus = EventBus::new();
        let slow = bus.subscribe_with(&SubscribeOptions {
            ui: Surface::Overlay,
            events: vec![EventKind::Level],
        });
        for n in 0..QUEUE_LIMIT * 2 {
            bus.publish(Event::new(EventKind::Level, n.to_string()));
        }
        bus.publish(Event::new(EventKind::Hide, ""));
        assert_eq!(bus.subscribers(), 1);
        let got: Vec<_> = std::iter::from_fn(|| slow.recv_timeout(NOW).unwrap()).collect();
        assert_eq!(got.len(), LEVEL_BACKLOG + 1);
        assert_eq!(got.last().unwrap().kind, EventKind::Hide);
        // Read up: levels flow again.
        bus.publish(Event::new(EventKind::Level, "0.5"));
        assert_eq!(slow.recv_timeout(NOW).unwrap().unwrap().payload, "0.5");
    }

    #[test]
    fn the_surface_is_the_best_one_connected_and_goes_with_its_subscriber() {
        let bus = EventBus::new();
        let _observer = bus.subscribe();
        assert_eq!(bus.surface(), Surface::None);
        let with = |ui| SubscribeOptions {
            ui,
            events: Vec::new(),
        };
        let tray = bus.subscribe_with(&with(Surface::Tray));
        let overlay = bus.subscribe_with(&with(Surface::Overlay));
        assert_eq!(bus.surface(), Surface::Overlay);
        let first = bus.overlays();
        assert_eq!(first.len(), 1);
        drop(overlay);
        assert!(bus.overlays().is_empty());
        let overlay = bus.subscribe_with(&with(Surface::Overlay));
        assert_ne!(bus.overlays(), first);
        drop(overlay);
        assert_eq!(bus.surface(), Surface::Tray);
        drop(tray);
        assert_eq!((bus.surface(), bus.subscribers()), (Surface::None, 1));
    }
}

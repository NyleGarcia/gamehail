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
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
    },
    time::Duration,
};

use crate::protocol::Event;

/// Events a subscriber may have waiting before it is cut off. A long answer is a few
/// hundred `append` events.
pub const QUEUE_LIMIT: usize = 4096;

/// Cheap to clone; all clones publish to the same subscribers.
#[derive(Clone, Default)]
pub struct EventBus {
    inner: Arc<Mutex<Vec<SyncSender<Event>>>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Deliver to every live subscriber, in order, without blocking. Subscribers that have
    /// gone away or are full are removed.
    ///
    /// Ordering matters to the pinned-answer logic: the pipeline publishes while holding
    /// its pin lock so the flag and the event order cannot disagree (`Pipeline._emit`).
    pub fn publish(&self, event: Event) {
        self.senders()
            .retain(|subscriber| subscriber.try_send(event.clone()).is_ok());
    }

    /// A new subscriber. It sees events published after this call only.
    pub fn subscribe(&self) -> Subscription {
        let (tx, rx) = sync_channel(QUEUE_LIMIT);
        self.senders().push(tx);
        Subscription { rx }
    }

    /// Number of subscribers (for logs and tests). One that has gone away is counted until
    /// the next [`publish`](Self::publish) notices.
    pub fn subscribers(&self) -> usize {
        self.senders().len()
    }

    /// A panic while the lock is held cannot leave the list half-changed.
    fn senders(&self) -> MutexGuard<'_, Vec<SyncSender<Event>>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One consumer's end of the bus.
pub struct Subscription {
    rx: Receiver<Event>,
}

impl Subscription {
    /// The next event, waiting up to `timeout`. `Ok(None)` on timeout; `Err` once the bus
    /// has dropped this subscriber or shut down and every queued event has been read.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<Event>, Disconnected> {
        match self.rx.recv_timeout(timeout) {
            Ok(event) => Ok(Some(event)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(Disconnected),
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
    use crate::protocol::EventKind;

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
}

//! Reading engine events while a call waits for its answer.
//!
//! The client reads one pipe: events and answers come in the order the
//! engine wrote them, and its reader stops when the event stream is full
//! (`docs/ipc.md`, «Медленные клиенты и переполнение»). A bridge that waited
//! for an answer without reading events would never see an answer that
//! follows a burst of live output: the call would time out and the
//! connection would be dropped although the engine is healthy. So every
//! call the bridge makes on a connection goes through [`Drain::during`],
//! which keeps reading events into a queue the bridge forwards afterwards,
//! in order.

use std::collections::VecDeque;
use std::future::Future;
use std::task::{Context, Poll, Waker};

use navak_ipc::{Event, EventStream};

/// Events held while calls run, at most: the engine's own catch-up buffer
/// holds as many (`REPLAY_MAX_EVENTS`). Past it the bridge stops reading and
/// the engine's rule for a slow client applies, as before.
pub(crate) const HOLD_LIMIT: usize = 4096;

/// The connection's event stream and what was read from it ahead of time.
#[derive(Debug)]
pub(crate) struct Drain {
    events: EventStream,
    held: VecDeque<Event>,
    /// The stream has not ended.
    open: bool,
}

impl Default for Drain {
    fn default() -> Self {
        Self::new(EventStream::detached())
    }
}

impl Drain {
    /// Drains `events`, holding nothing yet.
    pub(crate) fn new(events: EventStream) -> Self {
        Self {
            events,
            held: VecDeque::new(),
            open: true,
        }
    }

    /// Runs `work`, holding every event that arrives meanwhile, and those
    /// that came before its answer: the client queues events in the order
    /// it reads them, so once an answer is in, every event the engine
    /// wrote before it is queued already. Cancel-safe: dropping it keeps
    /// what was held.
    pub(crate) async fn during<F: Future>(&mut self, work: F) -> F::Output {
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                output = &mut work => {
                    self.hold_queued();
                    return output;
                }
                event = self.events.next(), if self.open && self.held.len() < HOLD_LIMIT => {
                    match event {
                        Some(event) => self.held.push_back(event),
                        None => self.open = false,
                    }
                }
            }
        }
    }

    /// Holds the events already queued, without waiting for more.
    fn hold_queued(&mut self) {
        let mut cx = Context::from_waker(Waker::noop());
        while self.open && self.held.len() < HOLD_LIMIT {
            let next = std::pin::pin!(self.events.next());
            match next.poll(&mut cx) {
                Poll::Ready(Some(event)) => self.held.push_back(event),
                Poll::Ready(None) => self.open = false,
                Poll::Pending => break,
            }
        }
    }

    /// The oldest held event.
    pub(crate) fn take_held(&mut self) -> Option<Event> {
        self.held.pop_front()
    }

    /// The next event: a held one first. `None` once the stream ended and
    /// nothing is held.
    pub(crate) async fn next(&mut self) -> Option<Event> {
        if let Some(event) = self.held.pop_front() {
            return Some(event);
        }
        if !self.open {
            return None;
        }
        self.events.next().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_closed_stream_ends_after_what_is_held() {
        let mut drain = Drain::default();
        let answer = drain.during(async { 7 }).await;
        assert_eq!(answer, 7);
        assert!(drain.next().await.is_none());
    }
}

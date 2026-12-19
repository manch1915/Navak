//! Live-process slots: how many agent processes each session class may run.
//!
//! A session must hold a [`SlotPermit`] for as long as its process exists,
//! from just before the spawn until the process is gone. Dropping the permit
//! frees the slot, and a freed slot is handed straight to the oldest waiter of
//! its class, so a newcomer can never overtake a session that waits (first
//! come, first served).
//!
//! When a class is full, the scheduler asks the least recently active idle
//! session of that class to sleep, one eviction per waiter. Evictions carry a
//! ticket: an actor honours one only while the ticket is still current, so a
//! session that got busy again (or whose eviction is no longer needed) keeps
//! its process.
//!
//! State sits behind a plain mutex that is never held across an `.await` and
//! never while calling out of this module: senders are handed back to the
//! caller, which delivers them after the lock is released.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use navak_core::model::{SessionClass, SessionId};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::actor::Command;

/// Per-class limits and bookkeeping.
#[derive(Debug)]
struct ClassSlots {
    limit: usize,
    /// Permits that exist, including ones in flight to a waiter.
    live: usize,
    waiters: VecDeque<Waiter>,
    /// Sessions holding a permit whose process waits for the next message.
    idle: HashMap<SessionId, IdleEntry>,
    /// Sessions asked to sleep to make room, with the ticket they were given.
    evicting: HashMap<SessionId, u64>,
}

#[derive(Debug)]
struct Waiter {
    id: SessionId,
    tx: oneshot::Sender<SlotPermit>,
}

#[derive(Debug)]
struct IdleEntry {
    since: Instant,
    actor: mpsc::Sender<Command>,
}

#[derive(Debug)]
struct Inner {
    closed: bool,
    next_ticket: u64,
    interactive: ClassSlots,
    background: ClassSlots,
}

impl Inner {
    fn class(&mut self, class: SessionClass) -> &mut ClassSlots {
        match class {
            SessionClass::Interactive => &mut self.interactive,
            SessionClass::Background => &mut self.background,
        }
    }

    /// Asks idle sessions to sleep until every waiter has a slot coming, and
    /// withdraws evictions that are no longer needed.
    fn rebalance(&mut self, class: SessionClass) -> Vec<Eviction> {
        let mut out = Vec::new();
        loop {
            let ticket = self.next_ticket;
            let slots = self.class(class);
            if slots.evicting.len() > slots.waiters.len() {
                // Withdrawn evictions are ignored by their actor (ticket check).
                let Some(id) = slots.evicting.keys().next().cloned() else {
                    break;
                };
                slots.evicting.remove(&id);
                continue;
            }
            if slots.evicting.len() == slots.waiters.len() {
                break;
            }
            let candidate = slots
                .idle
                .iter()
                .filter(|(id, _)| !slots.evicting.contains_key(*id))
                .min_by_key(|(id, entry)| (entry.since, (*id).clone()))
                .map(|(id, entry)| (id.clone(), entry.actor.clone()));
            let Some((id, actor)) = candidate else {
                break;
            };
            slots.evicting.insert(id.clone(), ticket);
            self.next_ticket += 1;
            out.push(Eviction { id, ticket, actor });
        }
        out
    }
}

/// A request to put an idle session to sleep, to be delivered by the caller
/// once the scheduler's lock is released.
#[derive(Debug)]
pub(crate) struct Eviction {
    pub(crate) id: SessionId,
    pub(crate) ticket: u64,
    pub(crate) actor: mpsc::Sender<Command>,
}

impl Eviction {
    /// Hands the request to the actor without ever blocking: an actor whose
    /// inbox is full gets it from a short-lived task instead.
    pub(crate) fn deliver(self) {
        tracing::debug!(session = %self.id, ticket = self.ticket, "asking an idle session to sleep");
        let command = Command::Evict {
            ticket: self.ticket,
        };
        match self.actor.try_send(command) {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => {}
            Err(mpsc::error::TrySendError::Full(command)) => {
                let actor = self.actor;
                tokio::spawn(async move {
                    let _ = actor.send(command).await;
                });
            }
        }
    }
}

/// Outcome of [`Slots::acquire`].
#[derive(Debug)]
pub(crate) enum Acquired {
    /// A slot was free.
    Granted(SlotPermit),
    /// The class is full; the permit arrives on this channel when a slot frees.
    /// The channel closes without a permit when the scheduler shuts down.
    Waiting(oneshot::Receiver<SlotPermit>),
}

/// The scheduler. Shared by every actor through an `Arc`.
#[derive(Debug)]
pub(crate) struct Slots {
    inner: Mutex<Inner>,
}

/// The right to run one agent process. Dropping it frees the slot.
#[derive(Debug)]
pub(crate) struct SlotPermit {
    slots: Arc<Slots>,
    class: SessionClass,
    id: SessionId,
}

impl Drop for SlotPermit {
    fn drop(&mut self) {
        self.slots.release(self.class, &self.id);
    }
}

impl Slots {
    pub(crate) fn new(max_interactive: usize, max_background: usize) -> Arc<Self> {
        let class = |limit| ClassSlots {
            limit,
            live: 0,
            waiters: VecDeque::new(),
            idle: HashMap::new(),
            evicting: HashMap::new(),
        };
        Arc::new(Self {
            inner: Mutex::new(Inner {
                closed: false,
                next_ticket: 1,
                interactive: class(max_interactive),
                background: class(max_background),
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Every critical section leaves the maps consistent before anything
        // that could panic, so a poisoned lock is still usable.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a slot for `id`, or joins the waiters of its class.
    pub(crate) fn acquire(
        self: &Arc<Self>,
        class: SessionClass,
        id: &SessionId,
    ) -> (Acquired, Vec<Eviction>) {
        let mut inner = self.lock();
        let closed = inner.closed;
        let slots = inner.class(class);
        if !closed && slots.live < slots.limit && slots.waiters.is_empty() {
            slots.live += 1;
            drop(inner);
            let permit = SlotPermit {
                slots: Arc::clone(self),
                class,
                id: id.clone(),
            };
            return (Acquired::Granted(permit), Vec::new());
        }
        let (tx, rx) = oneshot::channel();
        if closed {
            // Dropping `tx` tells the caller there is nothing to wait for.
            return (Acquired::Waiting(rx), Vec::new());
        }
        slots.waiters.push_back(Waiter { id: id.clone(), tx });
        let evictions = inner.rebalance(class);
        (Acquired::Waiting(rx), evictions)
    }

    /// Withdraws `id` from the waiters, e.g. when it is deleted while waiting.
    pub(crate) fn cancel_wait(&self, class: SessionClass, id: &SessionId) {
        let mut inner = self.lock();
        inner.class(class).waiters.retain(|w| w.id != *id);
        // Only withdrawals can follow from fewer waiters, never new evictions.
        let _ = inner.rebalance(class);
    }

    /// Marks `id` (which holds a permit) as idle, so it may be evicted.
    pub(crate) fn set_idle(
        &self,
        class: SessionClass,
        id: &SessionId,
        actor: mpsc::Sender<Command>,
    ) -> Vec<Eviction> {
        let mut inner = self.lock();
        inner.class(class).idle.insert(
            id.clone(),
            IdleEntry {
                since: Instant::now(),
                actor,
            },
        );
        inner.rebalance(class)
    }

    /// Marks `id` as busy again: it is no longer an eviction candidate, and an
    /// eviction already asked of it is moved to another idle session.
    pub(crate) fn set_busy(&self, class: SessionClass, id: &SessionId) -> Vec<Eviction> {
        let mut inner = self.lock();
        let slots = inner.class(class);
        slots.idle.remove(id);
        if slots.evicting.remove(id).is_some() {
            return inner.rebalance(class);
        }
        Vec::new()
    }

    /// Removes `id` from the eviction candidates because its process is being
    /// stopped. Unlike [`set_busy`](Self::set_busy) an eviction under way
    /// stays recorded: this stop is what fulfils it.
    pub(crate) fn stop_idle(&self, class: SessionClass, id: &SessionId) {
        self.lock().class(class).idle.remove(id);
    }

    /// Whether the eviction with `ticket` still stands.
    pub(crate) fn eviction_wanted(&self, class: SessionClass, id: &SessionId, ticket: u64) -> bool {
        self.lock().class(class).evicting.get(id) == Some(&ticket)
    }

    /// Stops handing out slots: waiters are told there is nothing to wait for.
    pub(crate) fn close(&self) {
        let waiters: Vec<Waiter> = {
            let mut inner = self.lock();
            inner.closed = true;
            let mut all: Vec<Waiter> = inner.interactive.waiters.drain(..).collect();
            all.extend(inner.background.waiters.drain(..));
            all
        };
        // Dropped outside the lock; nothing is sent, the receivers just close.
        drop(waiters);
    }

    /// How many permits of `class` exist (for tests and diagnostics).
    #[cfg(test)]
    pub(crate) fn live(&self, class: SessionClass) -> usize {
        self.lock().class(class).live
    }

    fn release(self: &Arc<Self>, class: SessionClass, id: &SessionId) {
        let handoff = {
            let mut inner = self.lock();
            let closed = inner.closed;
            let slots = inner.class(class);
            slots.idle.remove(id);
            slots.evicting.remove(id);
            let next = if closed {
                None
            } else {
                slots.waiters.pop_front()
            };
            if next.is_none() {
                slots.live = slots.live.saturating_sub(1);
            }
            let _ = inner.rebalance(class);
            next
        };
        // The slot moves to the waiter without ever becoming free. Sent outside
        // the lock: a waiter that gave up returns the permit, and dropping it
        // re-enters `release` to try the next waiter.
        if let Some(waiter) = handoff {
            let permit = SlotPermit {
                slots: Arc::clone(self),
                class,
                id: waiter.id,
            };
            if let Err(permit) = waiter.tx.send(permit) {
                drop(permit);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> SessionId {
        SessionId(name.to_owned())
    }

    fn granted(acquired: Acquired) -> SlotPermit {
        match acquired {
            Acquired::Granted(permit) => permit,
            Acquired::Waiting(_) => panic!("expected a free slot"),
        }
    }

    fn waiting(acquired: Acquired) -> oneshot::Receiver<SlotPermit> {
        match acquired {
            Acquired::Waiting(rx) => rx,
            Acquired::Granted(_) => panic!("expected to wait"),
        }
    }

    #[tokio::test]
    async fn acquire_should_grant_up_to_the_limit_per_class() {
        let slots = Slots::new(1, 1);
        let _a = granted(slots.acquire(SessionClass::Interactive, &id("a")).0);
        let _b = granted(slots.acquire(SessionClass::Background, &id("b")).0);

        let (third, _) = slots.acquire(SessionClass::Interactive, &id("c"));

        assert!(matches!(third, Acquired::Waiting(_)));
    }

    #[tokio::test]
    async fn release_should_hand_the_slot_to_the_oldest_waiter() {
        let slots = Slots::new(1, 1);
        let a = granted(slots.acquire(SessionClass::Interactive, &id("a")).0);
        let mut b = waiting(slots.acquire(SessionClass::Interactive, &id("b")).0);
        let mut c = waiting(slots.acquire(SessionClass::Interactive, &id("c")).0);

        drop(a);
        let handed = b.try_recv();

        assert!(handed.is_ok() && c.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_newcomer_should_not_overtake_a_waiter() {
        let slots = Slots::new(1, 1);
        let a = granted(slots.acquire(SessionClass::Interactive, &id("a")).0);
        let _b = waiting(slots.acquire(SessionClass::Interactive, &id("b")).0);
        drop(a);

        let (late, _) = slots.acquire(SessionClass::Interactive, &id("late"));

        assert!(matches!(late, Acquired::Waiting(_)));
    }

    #[tokio::test]
    async fn a_waiter_that_gave_up_should_pass_the_slot_on() {
        let slots = Slots::new(1, 1);
        let a = granted(slots.acquire(SessionClass::Interactive, &id("a")).0);
        let gone = waiting(slots.acquire(SessionClass::Interactive, &id("gone")).0);
        let mut next = waiting(slots.acquire(SessionClass::Interactive, &id("next")).0);
        drop(gone);

        drop(a);

        assert!(next.try_recv().is_ok());
    }

    #[tokio::test]
    async fn the_last_release_should_free_the_slot() {
        let slots = Slots::new(2, 1);
        let a = granted(slots.acquire(SessionClass::Interactive, &id("a")).0);

        drop(a);

        assert_eq!(slots.live(SessionClass::Interactive), 0);
    }

    #[tokio::test]
    async fn a_waiter_should_evict_the_least_recently_idle_session() {
        tokio::time::pause();
        let slots = Slots::new(2, 1);
        let (actor, _inbox) = mpsc::channel(4);
        let _a = granted(slots.acquire(SessionClass::Interactive, &id("a")).0);
        let _b = granted(slots.acquire(SessionClass::Interactive, &id("b")).0);
        let _ = slots.set_idle(SessionClass::Interactive, &id("b"), actor.clone());
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        let _ = slots.set_idle(SessionClass::Interactive, &id("a"), actor);

        let (_, evictions) = slots.acquire(SessionClass::Interactive, &id("c"));

        let ids: Vec<_> = evictions.iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids, [id("b")]);
    }

    #[tokio::test]
    async fn a_busy_session_should_pass_its_eviction_to_another_idle_one() {
        let slots = Slots::new(2, 1);
        let (actor, _inbox) = mpsc::channel(4);
        let _a = granted(slots.acquire(SessionClass::Interactive, &id("a")).0);
        let _b = granted(slots.acquire(SessionClass::Interactive, &id("b")).0);
        let _ = slots.set_idle(SessionClass::Interactive, &id("a"), actor.clone());
        let (_, first) = slots.acquire(SessionClass::Interactive, &id("c"));
        let _ = slots.set_idle(SessionClass::Interactive, &id("b"), actor);

        let second = slots.set_busy(SessionClass::Interactive, &id("a"));

        assert!(
            first[0].id == id("a")
                && second.iter().map(|e| &e.id).eq([&id("b")])
                && !slots.eviction_wanted(SessionClass::Interactive, &id("a"), first[0].ticket)
        );
    }

    #[tokio::test]
    async fn close_should_end_every_wait() {
        let slots = Slots::new(1, 1);
        let _a = granted(slots.acquire(SessionClass::Interactive, &id("a")).0);
        let mut b = waiting(slots.acquire(SessionClass::Interactive, &id("b")).0);

        slots.close();

        assert!(matches!(
            b.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
    }
}

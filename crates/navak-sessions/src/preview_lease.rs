//! Process-lifetime invalidation for the owner's local project preview.

use navak_core::model::SessionId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use tokio::sync::{Notify, oneshot};

#[derive(Debug, Default)]
struct Lifetime {
    current: Option<Arc<Notify>>,
    deleting: usize,
}

impl Lifetime {
    fn owns(&self, generation: &Arc<Notify>) -> bool {
        self.current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, generation))
    }
}

/// One uninterrupted local preview lifetime. A later explicit open after
/// retirement receives a new generation; outstanding leases stay revoked.
#[derive(Clone, Debug)]
pub struct PreviewSessionLease {
    session: Arc<Mutex<Lifetime>>,
    generation: Arc<Notify>,
}

impl PreviewSessionLease {
    /// Whether the session still permits delivery for this generation.
    pub fn is_current(&self) -> bool {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .owns(&self.generation)
    }

    /// Waits for retirement, including when it happened before this wait.
    pub async fn revoked(&self) {
        let changed = self.generation.notified();
        if self.is_current() {
            changed.await;
        }
    }

    /// Execute a short final commit while this generation still owns the session.
    pub fn if_current<T>(&self, commit: impl FnOnce() -> T) -> Option<T> {
        let guard = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        guard.owns(&self.generation).then(commit)
    }

    /// Sends a final reply under the same mutex the actor uses to revoke it.
    /// Returns `None` on revocation, otherwise the channel's delivery result.
    pub fn send_if_current<T>(&self, reply: oneshot::Sender<T>, value: T) -> Option<Result<(), T>> {
        let session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        if !session.owns(&self.generation) {
            return None;
        }
        let result = reply.send(value);
        drop(session);
        Some(result)
    }
}

type Sessions = HashMap<SessionId, Weak<Mutex<Lifetime>>>;

#[derive(Clone, Default)]
pub(crate) struct PreviewLeases(Arc<Mutex<Sessions>>);

impl PreviewLeases {
    fn session(&self, id: &SessionId) -> Arc<Mutex<Lifetime>> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|_, slot| slot.strong_count() > 0);
        let slot = map.entry(id.clone()).or_default();
        slot.upgrade().unwrap_or_else(|| {
            let session = Arc::new(Mutex::new(Lifetime::default()));
            *slot = Arc::downgrade(&session);
            session
        })
    }

    pub(crate) fn open(&self, id: &SessionId) -> Option<PreviewSessionLease> {
        let session = self.session(id);
        let generation = {
            let mut lifetime = session.lock().unwrap_or_else(PoisonError::into_inner);
            if lifetime.deleting != 0 {
                return None;
            }
            lifetime.current.get_or_insert_with(Arc::default).clone()
        };
        Some(PreviewSessionLease {
            session,
            generation,
        })
    }

    pub(crate) fn retire(&self, id: &SessionId) {
        let session = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .and_then(Weak::upgrade);
        if let Some(session) = session {
            let prior = session
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .current
                .take();
            if let Some(prior) = prior {
                prior.notify_waiters();
            }
        }
    }

    pub(crate) fn deleting(&self, id: &SessionId) -> DeletingPreview {
        let session = self.session(id);
        let prior = {
            let mut lifetime = session.lock().unwrap_or_else(PoisonError::into_inner);
            lifetime.deleting += 1;
            lifetime.current.take()
        };
        if let Some(prior) = prior {
            prior.notify_waiters();
        }
        DeletingPreview(session)
    }
}

/// Blocks new opens while deletion is in progress. Holds no mutex across
/// the store write or the shutdown of the session's process.
pub(crate) struct DeletingPreview(Arc<Mutex<Lifetime>>);

impl Drop for DeletingPreview {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .deleting -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, TryLockError};
    use std::task::{Context, Wake, Waker};

    struct PausedDelivery {
        entered: Barrier,
        resume: Barrier,
    }

    impl Wake for PausedDelivery {
        fn wake(self: Arc<Self>) {
            self.entered.wait();
            self.resume.wait();
        }
    }

    #[test]
    fn preview_lease_holds_the_retirement_mutex_during_the_actual_ack_send() {
        let leases = PreviewLeases::default();
        let id = SessionId("a".into());
        let lease = leases.open(&id).unwrap();
        let pause = Arc::new(PausedDelivery {
            entered: Barrier::new(2),
            resume: Barrier::new(2),
        });
        let (ack, mut receiver) = oneshot::channel();
        let waker = Waker::from(pause.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(std::pin::Pin::new(&mut receiver).poll(&mut cx).is_pending());
        let held = std::thread::scope(|scope| {
            let lease = &lease;
            let send = scope.spawn(move || lease.send_if_current(ack, 42));
            // Waking the actual receiver parks oneshot::Sender::send on the worker thread.
            pause.entered.wait();
            let held = matches!(lease.session.try_lock(), Err(TryLockError::WouldBlock));
            pause.resume.wait();
            assert_eq!(send.join().unwrap(), Some(Ok(())));
            held
        });
        assert!(held);
        assert_eq!(receiver.try_recv().unwrap(), 42);
        let deleting = leases.deleting(&id);
        assert!(leases.open(&id).is_none());
        let (late, mut receiver) = oneshot::channel();
        assert_eq!(lease.send_if_current(late, 43), None);
        assert!(receiver.try_recv().is_err());
        drop(deleting);
        assert!(leases.open(&id).unwrap().is_current());
        assert!(!lease.is_current());
    }
}

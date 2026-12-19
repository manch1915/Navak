//! Synchronizes the lifetime of a manual preview with the server process it can reach.

use std::time::Duration;

use tokio::sync::watch;

use crate::process::ExitState;

#[derive(Clone, Copy, Debug, Default)]
struct State {
    readers: usize,
    closing: bool,
    failed: bool,
}

#[derive(Clone)]
pub(crate) struct RunViews(watch::Sender<State>);

impl Default for RunViews {
    fn default() -> Self {
        Self(watch::channel(State::default()).0)
    }
}

impl RunViews {
    pub(crate) fn accepting(&self) -> bool {
        !self.0.borrow().closing
    }

    pub(crate) fn acquire(&self, exit: watch::Receiver<ExitState>) -> Option<ViewLease> {
        if exit.has_changed().is_err() || exit.borrow().is_some() {
            return None;
        }
        self.0
            .send_if_modified(|state| {
                if state.closing {
                    return false;
                }
                state.readers += 1;
                true
            })
            .then(|| ViewLease {
                state: self.0.clone(),
                exit,
            })
    }

    /// Returns whether live views had to close. Their caller must recheck the grant after waiting.
    pub(crate) async fn drain(&self, limit: Duration) -> Option<bool> {
        let mut changed = self.0.subscribe();
        let mut waited = false;
        self.0.send_modify(|state| {
            state.closing = true;
            waited = state.readers != 0;
        });
        let released =
            tokio::time::timeout(limit, changed.wait_for(|s| s.failed || s.readers == 0))
                .await
                .ok()?
                .ok()?;
        (!released.failed).then_some(waited)
    }

    pub(crate) fn fail(&self) {
        self.0.send_modify(|state| {
            state.failed = true;
            state.closing = true;
        });
    }

    pub(crate) fn reopen(&self) {
        self.0.send_if_modified(|state| {
            if !state.failed && state.readers == 0 && state.closing {
                state.closing = false;
                return true;
            }
            false
        });
    }
}

/// A single view of one reviewed server process. Keep it until the browser job is empty.
#[derive(Debug)]
pub struct ViewLease {
    state: watch::Sender<State>,
    exit: watch::Receiver<ExitState>,
}

impl ViewLease {
    /// Completes when the server exits or its supervisor requests the browser to close.
    pub async fn cancelled(&self) {
        let mut state = self.state.subscribe();
        let mut exit = self.exit.clone();
        tokio::select! {
            _ = state.wait_for(|s| s.closing) => {},
            _ = exit.wait_for(Option::is_some) => {},
        }
    }

    /// Complete a short local commit before a simultaneous stop or reported process exit.
    pub fn if_current<T>(&self, commit: impl FnOnce() -> T) -> Option<T> {
        let state = self.state.borrow();
        let exit = self.exit.borrow();
        (!state.closing && !state.failed && exit.is_none()).then(commit)
    }

    /// Report an unconfirmed browser shutdown before releasing the lease.
    pub fn cleanup_failed(&self) {
        RunViews(self.state.clone()).fail();
    }
}

impl Drop for ViewLease {
    fn drop(&mut self) {
        self.state.send_modify(|s| s.readers -= 1);
    }
}

//! `engine.prepare_update`: the handshake between the call and the engine's
//! own stop sequence, which does the work.
//!
//! One state, changed under one lock, decides every race: a call that
//! arrives before the engine starts to stop is taken up by the stop sequence
//! and answered from it; a second call joins the first; a call that arrives
//! once a plain stop is under way is refused, since nobody would answer it.

use std::sync::Arc;
use std::time::Duration;

use navak_ipc::{ErrorCode, RpcError, UpdateReady};
use tokio::sync::watch;

/// Where the engine stands with an update.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Serving; nobody asked.
    Serving,
    /// A client asked; running turns get this long.
    Requested(Duration),
    /// A plain stop is under way.
    Stopping,
    /// Everything is saved; the answer for every caller.
    Ready(UpdateReady),
}

/// Shared by the handler (the calls) and [`crate::Engine::run`] (the work).
#[derive(Debug, Clone)]
pub(crate) struct UpdateGate(Arc<watch::Sender<State>>);

impl UpdateGate {
    pub(crate) fn new() -> Self {
        Self(Arc::new(watch::channel(State::Serving).0))
    }

    /// Asks for the update and waits until everything is saved. A call while
    /// one is under way waits for the same answer; its `turn_wait` is not
    /// used.
    pub(crate) async fn prepare(&self, turn_wait: Duration) -> Result<UpdateReady, RpcError> {
        let mut answer = self.0.subscribe();
        let mut refused = false;
        self.0.send_if_modified(|state| match state {
            State::Serving => {
                *state = State::Requested(turn_wait);
                true
            }
            State::Stopping => {
                refused = true;
                false
            }
            State::Requested(_) | State::Ready(_) => false,
        });
        if refused {
            return Err(stopping());
        }
        let ready = answer
            .wait_for(|state| matches!(state, State::Ready(_)))
            .await
            .map_err(|_| stopping())?;
        match &*ready {
            State::Ready(ready) => Ok(ready.clone()),
            _ => Err(stopping()),
        }
    }

    /// Resolves once a client asked for an update.
    pub(crate) async fn requested(&self) {
        let mut state = self.0.subscribe();
        // An error means the gate is gone, which cannot happen while `self` lives.
        let _ = state
            .wait_for(|state| matches!(state, State::Requested(_)))
            .await;
    }

    /// The engine starts to stop: returns the turn wait when it stops for an
    /// update, `None` for a plain stop (later calls are then refused).
    pub(crate) fn begin_stop(&self) -> Option<Duration> {
        let mut wait = None;
        self.0.send_if_modified(|state| match state {
            State::Serving => {
                *state = State::Stopping;
                true
            }
            State::Requested(turn_wait) => {
                wait = Some(*turn_wait);
                false
            }
            State::Stopping | State::Ready(_) => false,
        });
        wait
    }

    /// Everything is saved: answers every waiting call.
    pub(crate) fn ready(&self, ready: UpdateReady) {
        self.0.send_replace(State::Ready(ready));
    }
}

fn stopping() -> RpcError {
    RpcError::new(
        ErrorCode::Unavailable,
        "the engine is already stopping; wait for it to exit, then replace it",
    )
}

#[cfg(test)]
mod tests {
    use navak_core::model::SessionId;

    use super::*;

    #[tokio::test]
    async fn two_calls_should_get_the_one_answer_of_the_stop_sequence() {
        let gate = UpdateGate::new();
        let first = tokio::spawn({
            let gate = gate.clone();
            async move { gate.prepare(Duration::from_secs(3)).await }
        });
        gate.requested().await;
        let second = tokio::spawn({
            let gate = gate.clone();
            async move { gate.prepare(Duration::from_secs(99)).await }
        });
        tokio::task::yield_now().await;

        let wait = gate.begin_stop();
        let ready = UpdateReady {
            interrupted: vec![SessionId("s".to_owned())],
            not_asleep: Vec::new(),
        };
        gate.ready(ready.clone());

        assert_eq!(wait, Some(Duration::from_secs(3)));
        assert_eq!(first.await.unwrap().unwrap(), ready);
        assert_eq!(second.await.unwrap().unwrap(), ready);
    }

    #[tokio::test]
    async fn a_call_during_a_plain_stop_should_be_refused_at_once() {
        let gate = UpdateGate::new();

        let wait = gate.begin_stop();
        let refused = gate.prepare(Duration::from_secs(1)).await;

        assert_eq!(wait, None);
        assert_eq!(refused.unwrap_err().code, ErrorCode::Unavailable);
    }
}

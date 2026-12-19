//! Local push-to-talk owned by one identified desktop connection at a time.

mod process;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use navak_core::paths::Paths;
use navak_ipc::{ConnectionContext, ConnectionId};
use navak_voice::{MODELS, ModelSpec, wire::ErrorCode};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

type Result<T> = std::result::Result<T, VoiceError>;
type Finish = oneshot::Sender<Result<String>>;
const START_LIMIT: Duration = Duration::from_secs(60);
const FINISH_LIMIT: Duration = Duration::from_secs(120);
const REAP_LIMIT: Duration = Duration::from_secs(5);
const MAX_PEERS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VoiceError {
    InvalidTake,
    Busy,
    Stale,
    Unavailable,
    Helper(ErrorCode),
}

struct Attempt {
    take: u64,
    ready: bool,
    release: Option<oneshot::Sender<Finish>>,
}

struct Work {
    take: u64,
    started: oneshot::Sender<Result<()>>,
    release: oneshot::Receiver<Finish>,
}

struct Worker {
    peer: ConnectionId,
    model: &'static ModelSpec,
    stop: CancellationToken,
    done: watch::Receiver<Option<Result<()>>>,
    tx: mpsc::Sender<Work>,
}

impl Worker {
    async fn stopped(&self) -> Result<()> {
        let mut done = self.done.clone();
        timeout(REAP_LIMIT, async {
            let result = *done
                .wait_for(Option::is_some)
                .await
                .map_err(|_| VoiceError::Unavailable)?;
            result.ok_or(VoiceError::Unavailable)?
        })
        .await
        .map_err(|_| VoiceError::Unavailable)?
    }
}

struct Slot {
    worker: Arc<Worker>,
    active: Option<Attempt>,
}

#[derive(Default)]
struct State {
    peers: HashMap<ConnectionId, u64>,
    slot: Option<Slot>,
    // A cancellation may land after the helper replied but before the release RPC wakes.
    delivery: Option<(ConnectionId, u64)>,
    stopped: bool,
}

impl State {
    fn same_worker(&mut self, worker: &Arc<Worker>) -> Option<&mut Slot> {
        self.slot
            .as_mut()
            .filter(|s| Arc::ptr_eq(&s.worker, worker))
    }

    fn remember(&mut self, peer: ConnectionId, take: u64) -> Result<u64> {
        if take == 0 {
            return Err(VoiceError::InvalidTake);
        }
        let last = self.peers.get_mut(&peer).ok_or(VoiceError::Stale)?;
        let previous = *last;
        *last = previous.max(take);
        Ok(previous)
    }
}

#[derive(Clone)]
pub(crate) struct LocalVoice {
    paths: Arc<Paths>,
    state: Arc<Mutex<State>>,
    exclusive: Arc<Semaphore>,
    shutdown: CancellationToken,
    #[cfg(test)]
    fixture: Option<Arc<tests::Fixture>>,
}

impl std::fmt::Debug for LocalVoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalVoice").finish_non_exhaustive()
    }
}

impl LocalVoice {
    pub(crate) fn new(paths: Paths) -> Self {
        Self {
            paths: Arc::new(paths),
            state: Arc::default(),
            exclusive: Arc::new(Semaphore::new(1)),
            shutdown: CancellationToken::new(),
            #[cfg(test)]
            fixture: None,
        }
    }
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn track(&self, ctx: &ConnectionContext) -> Result<()> {
        let mut state = self.state();
        if state.stopped {
            return Err(VoiceError::Unavailable);
        }
        let peer = ctx.id();
        if state.peers.contains_key(&peer) {
            return Ok(());
        }
        if state.peers.len() >= MAX_PEERS {
            return Err(VoiceError::Busy);
        }
        state.peers.insert(peer, 0);
        let voice = self.clone();
        let ctx = ctx.clone();
        tokio::spawn(async move {
            tokio::select! { _ = ctx.closed() => {}, _ = voice.shutdown.cancelled() => {} }
            voice.disconnect(peer);
        });
        Ok(())
    }

    fn disconnect(&self, peer: ConnectionId) {
        let mut state = self.state();
        if let Some(slot) = &state.slot
            && slot.worker.peer == peer
        {
            slot.worker.stop.cancel();
        }
        state.peers.remove(&peer);
        if state.delivery.is_some_and(|(owner, _)| owner == peer) {
            state.delivery = None;
        }
    }

    pub(crate) async fn start(
        &self,
        ctx: &ConnectionContext,
        take: u64,
        model: &str,
    ) -> Result<()> {
        self.track(ctx)?;
        let model = MODELS
            .iter()
            .find(|m| m.id == model)
            .ok_or(VoiceError::Helper(ErrorCode::InvalidModel))?;
        tokio::select! {
            biased;
            _ = ctx.closed() => Err(VoiceError::Stale),
            result = self.begin(ctx.id(), take, model) => result,
        }
    }

    async fn begin(&self, peer: ConnectionId, take: u64, model: &'static ModelSpec) -> Result<()> {
        let (started, ack) = oneshot::channel();
        let (release, pending) = oneshot::channel();
        {
            let mut state = self.state();
            if state.stopped {
                return Err(VoiceError::Unavailable);
            }
            if take <= state.remember(peer, take)? {
                return Err(VoiceError::Stale);
            }
            if let Some(slot) = &state.slot
                && !slot.worker.stop.is_cancelled()
                && slot.active.is_some()
            {
                return Err(VoiceError::Busy);
            }
            let reuse = state.slot.as_ref().is_some_and(|s| {
                s.worker.peer == peer
                    && s.worker.model.id == model.id
                    && !s.worker.stop.is_cancelled()
            });
            if !reuse {
                if let Some(old) = state.slot.take() {
                    old.worker.stop.cancel();
                }
                let (tx, rx) = mpsc::channel(1);
                let (done, completed) = watch::channel(None);
                let worker = Arc::new(Worker {
                    peer,
                    model,
                    stop: self.shutdown.child_token(),
                    done: completed,
                    tx,
                });
                let voice = self.clone();
                let owner = worker.clone();
                tokio::spawn(async move {
                    let result = voice.drive(&owner, rx).await;
                    let mut state = voice.state();
                    if result.is_err() {
                        state.stopped = true;
                    }
                    if state.same_worker(&owner).is_some() {
                        state.slot = None;
                    }
                    done.send_replace(Some(result));
                });
                state.slot = Some(Slot {
                    worker,
                    active: None,
                });
            }
            let slot = state.slot.as_mut().ok_or(VoiceError::Unavailable)?;
            slot.worker
                .tx
                .try_send(Work {
                    take,
                    started,
                    release: pending,
                })
                .map_err(|_| VoiceError::Unavailable)?;
            slot.active = Some(Attempt {
                take,
                ready: false,
                release: Some(release),
            });
            state.delivery = None;
        }
        ack.await.unwrap_or(Err(VoiceError::Stale))
    }

    pub(crate) async fn finish(&self, ctx: &ConnectionContext, take: u64) -> Result<String> {
        self.track(ctx)?;
        tokio::select! {
            biased;
            _ = ctx.closed() => Err(VoiceError::Stale),
            result = self.release(ctx.id(), take) => result,
        }
    }

    async fn release(&self, peer: ConnectionId, take: u64) -> Result<String> {
        let (reply, ack) = oneshot::channel();
        let stopping = {
            let mut state = self.state();
            state.remember(peer, take)?;
            let slot = state
                .slot
                .as_mut()
                .filter(|s| s.worker.peer == peer && !s.worker.stop.is_cancelled())
                .ok_or(VoiceError::Stale)?;
            let active = slot
                .active
                .as_mut()
                .filter(|a| a.take == take)
                .ok_or(VoiceError::Stale)?;
            if active.ready {
                active
                    .release
                    .take()
                    .ok_or(VoiceError::Stale)?
                    .send(reply)
                    .map_err(|_| VoiceError::Stale)?;
                None
            } else {
                // The finger is already up. A slow model load must never open the mic later.
                slot.worker.stop.cancel();
                Some(slot.worker.clone())
            }
        };
        if let Some(worker) = stopping {
            worker.stopped().await?;
            return Ok(String::new());
        }
        let text = ack.await.unwrap_or(Err(VoiceError::Stale))?;
        let mut state = self.state();
        if state.stopped || state.delivery != Some((peer, take)) {
            return Err(VoiceError::Stale);
        }
        state.delivery = None;
        Ok(text)
    }

    pub(crate) async fn cancel(&self, ctx: &ConnectionContext, take: u64) -> Result<()> {
        self.track(ctx)?;
        self.revoke(ctx.id(), take).await
    }

    async fn revoke(&self, peer: ConnectionId, take: u64) -> Result<()> {
        let closing = {
            let mut state = self.state();
            state.remember(peer, take)?;
            if state.delivery == Some((peer, take)) {
                state.delivery = None;
            }
            state
                .slot
                .as_ref()
                .filter(|s| {
                    s.worker.peer == peer && s.active.as_ref().is_some_and(|a| a.take == take)
                })
                .map(|s| {
                    s.worker.stop.cancel();
                    s.worker.clone()
                })
        };
        if let Some(worker) = closing {
            worker.stopped().await?;
        }
        Ok(())
    }

    pub(crate) async fn shutdown(&self) {
        {
            let mut state = self.state();
            state.stopped = true;
            self.shutdown.cancel();
        }
        let _permit = self.exclusive.acquire().await;
    }
}

mod run;

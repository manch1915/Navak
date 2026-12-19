//! Long polling for updates.
//!
//! One loop per token: ask for updates with a long timeout, classify and commit each one,
//! then move the offset past the batch. Network trouble waits 1, 2, 4 … 60 s (reset by the
//! first success); `429` waits its `retry_after`; `409` (someone else polls with the
//! token) and `401` (token revoked) stop the loop with their own reason instead of
//! fighting over the token. Cancellation, or dropping the future, ends it at once; the
//! loop spawns no tasks of its own, so nothing is left running.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::access::{Owner, SharedAccess};
use crate::api::BotApi;
use crate::error::ApiError;
use crate::inbound::{Accepted, classify, mark_stale};
use crate::store::{Commit, PendingAction, UpdateStore};
use crate::types::Update;

/// Polling settings.
#[derive(Debug, Clone)]
pub struct PollConfig {
    /// Long-poll timeout sent to Telegram, seconds.
    pub timeout_secs: u32,
    /// Added to the poll timeout for the HTTP timeout, so a dead connection is dropped.
    pub http_slack: Duration,
    /// Most updates per request (1–100).
    pub limit: u8,
    /// Update kinds asked for.
    pub allowed_updates: Vec<&'static str>,
    /// First pause after a failure.
    pub backoff_first: Duration,
    /// Longest pause after failures.
    pub backoff_max: Duration,
    /// Messages from the owner older than this (by Telegram's `date`) come as
    /// [`Accepted::Stale`] instead of [`Accepted::Owner`]: after a restart with an empty
    /// update store, Telegram resends up to a day of messages, and an old command must not
    /// run as if it were new.
    pub max_message_age: Duration,
    /// The wall clock `date` is compared with.
    pub clock: WallClock,
}

/// Unix time in seconds; the system clock outside tests.
#[derive(Clone)]
pub struct WallClock(Arc<dyn Fn() -> i64 + Send + Sync>);

impl WallClock {
    /// The system clock.
    pub fn system() -> Self {
        Self(Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        }))
    }

    /// A clock that always reads `secs`.
    pub fn fixed(secs: i64) -> Self {
        Self(Arc::new(move || secs))
    }

    /// The current reading.
    pub fn now(&self) -> i64 {
        (self.0)()
    }
}

impl std::fmt::Debug for WallClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WallClock")
    }
}

impl Default for PollConfig {
    fn default() -> Self {
        Self {
            max_message_age: Duration::from_secs(5 * 60),
            clock: WallClock::system(),
            timeout_secs: 50,
            http_slack: Duration::from_secs(15),
            limit: 100,
            allowed_updates: vec!["message", "callback_query", "my_chat_member"],
            backoff_first: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
        }
    }
}

/// Where updates come from: [`BotApi`] in the product, a stand-in in tests.
pub trait UpdateSource: Send + Sync {
    /// One `getUpdates` call.
    fn fetch_updates(
        &self,
        offset: Option<i64>,
        config: &PollConfig,
    ) -> impl Future<Output = Result<Vec<Update>, ApiError>> + Send;
}

impl UpdateSource for BotApi {
    fn fetch_updates(
        &self,
        offset: Option<i64>,
        config: &PollConfig,
    ) -> impl Future<Output = Result<Vec<Update>, ApiError>> + Send {
        self.get_updates(
            offset,
            config.limit,
            config.timeout_secs,
            &config.allowed_updates,
            config.http_slack,
        )
    }
}

/// What the loop reports while it runs.
#[derive(Debug)]
pub enum PollEvent {
    /// A committed update, including unfinished work recovered on startup.
    Update {
        /// The update id.
        update_id: i64,
        /// What it was classified as.
        accepted: Accepted,
        /// For owner actions, who was authorized when this update arrived.
        owner: Option<Owner>,
        /// True once handled, false to retry the same pending action.
        handled: Option<oneshot::Sender<bool>>,
    },
    /// A request failed; the next one goes after `wait`.
    Trouble {
        /// Failures in a row.
        attempt: u32,
        /// Pause before the next request.
        wait: Duration,
        /// The error, free of the token.
        error: String,
    },
    /// Telegram asked to slow down (`429`).
    Throttled {
        /// Pause before the next request.
        wait: Duration,
    },
    /// Requests succeed again after trouble.
    Recovered,
}

/// Why the loop ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// Cancelled by the caller.
    Cancelled,
    /// `409`: another client takes updates for this token (or a webhook is set). The token
    /// may be in someone else's hands.
    Conflict,
    /// `401`: the token was revoked or is wrong.
    Unauthorized,
    /// The caller's store failed; the service must reopen it to resume.
    Store(String),
    /// The receiver of [`PollEvent`]s was dropped.
    EventsClosed,
}

/// Restarts the current request, for example after the machine wakes up: the old
/// connection may be dead and waiting for its timeout would lose a minute.
#[derive(Debug, Clone, Default)]
pub struct PollControl {
    restart: Arc<Notify>,
}

impl PollControl {
    /// Drops the request (or pause) in progress and asks again at once.
    pub fn restart(&self) {
        self.restart.notify_waiters();
    }
}

/// The polling loop for one bot.
#[derive(Debug)]
pub struct Poller<S> {
    source: S,
    config: PollConfig,
    access: SharedAccess,
    control: PollControl,
}

enum Step<T> {
    Done(T),
    Cancelled,
    Restarted,
}

impl<S: UpdateSource> Poller<S> {
    /// A loop reading from `source` and checking senders against `access`.
    pub fn new(source: S, config: PollConfig, access: SharedAccess) -> Self {
        Self {
            source,
            config,
            access,
            control: PollControl::default(),
        }
    }

    /// The handle that restarts the request in progress.
    pub fn control(&self) -> PollControl {
        self.control.clone()
    }

    /// Runs until cancelled, stopped by `409`/`401`, or a store failure. Each update is
    /// skipped if already committed, else classified and committed. Pending actions are
    /// dispatched first and acknowledged by the worker before reading the next update.
    pub async fn run<St: UpdateStore>(
        &self,
        mut store: St,
        events: mpsc::Sender<PollEvent>,
        cancel: CancellationToken,
    ) -> StopReason {
        loop {
            let (id, pending) = match store.next_pending() {
                Ok(Some(record)) => record,
                Ok(None) => break,
                Err(e) => return StopReason::Store(e.to_string()),
            };
            // The machine or recognition configuration may have changed while stopped.
            // Only a newly received voice note can authorize sending audio for recognition.
            if matches!(
                &pending,
                PendingAction::Owner {
                    inbound: crate::Inbound::Voice { .. },
                    ..
                }
            ) {
                if let Err(e) = store.finish(id) {
                    return StopReason::Store(e.to_string());
                }
                continue;
            }
            if let Err(stop) = self
                .dispatch_pending(id, pending, &events, &cancel, &mut store)
                .await
            {
                return stop;
            }
        }
        let mut failures: u32 = 0;
        loop {
            // Telegram retains updates for a day and can assign a lower id after a week
            // of inactivity. An old high offset would confirm that new batch unread.
            let offset = match store.resume_offset() {
                Ok(offset) => offset,
                Err(e) => return StopReason::Store(e.to_string()),
            };
            let fetched = match self
                .step(&cancel, self.source.fetch_updates(offset, &self.config))
                .await
            {
                Step::Done(result) => result,
                Step::Cancelled => return StopReason::Cancelled,
                Step::Restarted => continue,
            };
            let mut updates = match fetched {
                Ok(updates) => updates,
                Err(ApiError::Conflict) => {
                    tracing::warn!("telegram polling stopped: another client uses the token");
                    return StopReason::Conflict;
                }
                Err(ApiError::Unauthorized) => {
                    tracing::warn!("telegram polling stopped: the token was rejected");
                    return StopReason::Unauthorized;
                }
                Err(ApiError::RetryAfter(wait)) => {
                    tracing::info!(wait_secs = wait.as_secs(), "telegram asked to slow down");
                    if let Some(stop) = self
                        .emit(&events, &cancel, PollEvent::Throttled { wait })
                        .await
                    {
                        return stop;
                    }
                    if let Step::Cancelled = self.step(&cancel, tokio::time::sleep(wait)).await {
                        return StopReason::Cancelled;
                    }
                    continue;
                }
                Err(e) => {
                    failures = failures.saturating_add(1);
                    let wait = self.backoff(failures);
                    let error = e.to_string();
                    tracing::warn!(attempt = failures, wait_secs = wait.as_secs(), %error, "telegram polling failed");
                    let event = PollEvent::Trouble {
                        attempt: failures,
                        wait,
                        error,
                    };
                    if let Some(stop) = self.emit(&events, &cancel, event).await {
                        return stop;
                    }
                    if let Step::Cancelled = self.step(&cancel, tokio::time::sleep(wait)).await {
                        return StopReason::Cancelled;
                    }
                    continue;
                }
            };
            if failures > 0 {
                failures = 0;
                if let Some(stop) = self.emit(&events, &cancel, PollEvent::Recovered).await {
                    return stop;
                }
            }
            updates.sort_by_key(|u| u.update_id);
            for update in updates {
                let id = update.update_id;
                match store.is_committed(id) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e) => return StopReason::Store(e.to_string()),
                }
                let (owner, accepted) = {
                    let mut access = self.access.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        access.owner(),
                        classify(&update, &mut access, Instant::now()),
                    )
                };
                let accepted = mark_stale(
                    accepted,
                    self.config.clock.now(),
                    self.config.max_message_age,
                );
                let pending = match (&accepted, owner) {
                    (Accepted::Owner(inbound), Some(owner)) => Some(PendingAction::Owner {
                        owner,
                        inbound: inbound.clone(),
                    }),
                    (Accepted::Leave { chat_id }, _) => {
                        Some(PendingAction::Leave { chat_id: *chat_id })
                    }
                    _ => None,
                };
                match store.commit(id, pending.as_ref()) {
                    Ok(Commit::New) => {
                        if let Some(pending) = pending {
                            if let Err(stop) = self
                                .dispatch_pending(id, pending, &events, &cancel, &mut store)
                                .await
                            {
                                return stop;
                            }
                        } else {
                            let event = PollEvent::Update {
                                update_id: id,
                                accepted,
                                owner: None,
                                handled: None,
                            };
                            if let Some(stop) = self.emit(&events, &cancel, event).await {
                                return stop;
                            }
                        }
                    }
                    Ok(Commit::Duplicate) => {}
                    Err(e) => {
                        tracing::warn!(error = %e, "telegram update could not be stored");
                        return StopReason::Store(e.to_string());
                    }
                }
            }
        }
    }

    async fn dispatch_pending(
        &self,
        update_id: i64,
        pending: PendingAction,
        events: &mpsc::Sender<PollEvent>,
        cancel: &CancellationToken,
        store: &mut impl UpdateStore,
    ) -> Result<(), StopReason> {
        let (owner, accepted) = match pending {
            // Freshness was checked before committing this text and its destination.
            PendingAction::Owner {
                owner,
                inbound: inbound @ crate::Inbound::Text { .. },
            } => (Some(owner), Accepted::Owner(inbound)),
            PendingAction::Owner { owner, inbound } => (
                Some(owner),
                mark_stale(
                    Accepted::Owner(inbound),
                    self.config.clock.now(),
                    self.config.max_message_age,
                ),
            ),
            PendingAction::Leave { chat_id } => (None, Accepted::Leave { chat_id }),
        };
        let mut failures = 0u32;
        loop {
            let (handled, receipt) = oneshot::channel();
            let event = PollEvent::Update {
                update_id,
                owner,
                accepted: accepted.clone(),
                handled: Some(handled),
            };
            if let Some(stop) = self.emit(events, cancel, event).await {
                return Err(stop);
            }
            let done = tokio::select! {
                biased;
                received = receipt => match received {
                    Ok(done) => done,
                    Err(_) if cancel.is_cancelled() => return Err(StopReason::Cancelled),
                    Err(_) => return Err(StopReason::EventsClosed),
                },
                () = cancel.cancelled() => return Err(StopReason::Cancelled),
            };
            if done {
                break;
            }
            failures = failures.saturating_add(1);
            if let Step::Cancelled = self
                .step(cancel, tokio::time::sleep(self.backoff(failures)))
                .await
            {
                return Err(StopReason::Cancelled);
            }
            // A timed-out send can still have committed the queue item and its receipt.
            // Revoking the owner can also clear the row while the worker was waiting.
            let next = store
                .next_pending()
                .map_err(|e| StopReason::Store(e.to_string()))?;
            if !matches!(next, Some((id, _)) if id == update_id) {
                return Ok(());
            }
        }
        store
            .finish(update_id)
            .map_err(|e| StopReason::Store(e.to_string()))
    }

    async fn step<T>(&self, cancel: &CancellationToken, work: impl Future<Output = T>) -> Step<T> {
        let restarted = self.control.restart.notified();
        tokio::select! {
            biased;
            () = cancel.cancelled() => Step::Cancelled,
            () = restarted => Step::Restarted,
            out = work => Step::Done(out),
        }
    }

    async fn emit(
        &self,
        events: &mpsc::Sender<PollEvent>,
        cancel: &CancellationToken,
        event: PollEvent,
    ) -> Option<StopReason> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Some(StopReason::Cancelled),
            sent = events.send(event) => sent.err().map(|_| StopReason::EventsClosed),
        }
    }

    fn backoff(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(16);
        self.config
            .backoff_first
            .saturating_mul(1u32 << shift)
            .min(self.config.backoff_max)
    }
}

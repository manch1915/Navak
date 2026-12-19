//! The agents' subscription limits: kept, shown, and acted on.
//!
//! Every limits update an agent reports reaches [`RateLimits::on_update`] through the
//! session manager's sink, on the session's own task. The update is merged into the
//! agent's snapshot, the snapshot is written to the store (it outlives the engine),
//! and the agent's state is decided again from the snapshot and the wall clock.
//! Past the pause threshold the queued messages of every session of that agent are
//! held right there, before the session could send its next message; a running turn
//! is never cut. The hold ends by itself: a tick re-reads the wall clock at least every
//! [`TICK`] and right after the earliest known reset, so a clock jump or a sleep of the
//! computer is noticed at the next tick, and fresh data below the threshold ends it at
//! once. The hold is the engine's, apart from the per-session pause a person or a
//! failure sets (see [`SessionManager::hold_for_limits`]).
//!
//! Logged: agents, states and thresholds only; never what a session says.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use navak_core::config::LimitsConfig;
use navak_core::limits::{LimitState, LimitsSnapshot, LimitsUpdate, Thresholds, window_state};
use navak_core::model::{AgentKind, SessionId, Timestamp};
use navak_ipc::{AgentLimits, Event, LimitWindowView, LimitsView};
use navak_sessions::{LimitsSink, SessionManager};
use navak_store::Store;
use tokio::sync::{Notify, mpsc};

/// The longest a tick waits: a reset the engine missed while the computer slept, or a
/// clock that jumped, is noticed this late at most.
const TICK: Duration = Duration::from_secs(30);

/// How long after a reset the tick for it comes: the decision counts in milliseconds
/// and a timer may fire a moment early.
const TICK_MARGIN: Duration = Duration::from_millis(250);

/// The wall clock the decisions are made by.
pub(crate) trait Clock: Send + Sync + 'static {
    /// Unix time in milliseconds.
    fn now_ms(&self) -> Timestamp;
}

/// The computer's clock.
#[derive(Debug)]
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> Timestamp {
        navak_core::limits::received_now()
    }
}

/// Publishes an event to the clients.
pub(crate) type Publish = Arc<dyn Fn(Event) + Send + Sync>;

/// Called once the sessions of an agent heard of a change of its hold, with the
/// sessions that were told: the engine announces the hold to the sessions clients watch
/// that have nothing going on (and so were not told).
pub(crate) type HoldAnnounced = Arc<dyn Fn(AgentKind, Vec<SessionId>) + Send + Sync>;

/// One agent's limits as the engine keeps them.
#[derive(Debug, Clone)]
struct Tracked {
    snapshot: LimitsSnapshot,
    /// The state last announced.
    state: LimitState,
}

#[derive(Default)]
struct State {
    agents: Vec<Tracked>,
}

struct Inner {
    manager: SessionManager,
    clock: Arc<dyn Clock>,
    settings: LimitsConfig,
    thresholds: Thresholds,
    publish: Publish,
    state: Mutex<State>,
    /// Agents whose snapshot changed and is not written yet, in order.
    dirty: mpsc::UnboundedSender<AgentKind>,
    /// Woken when a decision may have moved the next tick earlier.
    wake: Notify,
    /// See [`HoldAnnounced`]; unset in tests that do not watch it.
    hold_announced: Mutex<Option<HoldAnnounced>>,
}

/// The engine's limits; cheap to clone.
#[derive(Clone)]
pub(crate) struct RateLimits {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for RateLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimits")
            .field("settings", &self.inner.settings)
            .finish_non_exhaustive()
    }
}

impl RateLimits {
    /// Limits kept in `store`, acted on through `manager`. Starts the task that writes
    /// snapshots, so it needs a runtime.
    pub(crate) fn new(
        store: Store,
        manager: SessionManager,
        clock: Arc<dyn Clock>,
        settings: LimitsConfig,
        publish: Publish,
    ) -> Self {
        let (dirty, pending) = mpsc::unbounded_channel();
        let limits = Self {
            inner: Arc::new(Inner {
                manager,
                clock,
                thresholds: settings.thresholds(),
                settings,
                publish,
                state: Mutex::new(State::default()),
                dirty,
                wake: Notify::new(),
                hold_announced: Mutex::new(None),
            }),
        };
        tokio::spawn(write_snapshots(
            Arc::downgrade(&limits.inner),
            store,
            pending,
        ));
        limits
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads what the previous engine knew and decides from it at once: a pause that
    /// still holds goes on after a restart. A store error only loses the old values.
    pub(crate) async fn load(&self, store: &Store) {
        match store.call(|db| db.limits()).await {
            Ok(snapshots) => {
                let mut state = self.state();
                for snapshot in snapshots {
                    if let Some(known) = state
                        .agents
                        .iter_mut()
                        .find(|a| a.snapshot.agent == snapshot.agent)
                    {
                        known.snapshot = snapshot;
                    } else {
                        // Announced as `Normal` so far: a pause found here is applied
                        // and announced by the decision below.
                        state.agents.push(Tracked {
                            snapshot,
                            state: LimitState::Normal,
                        });
                    }
                }
            }
            Err(err) => tracing::warn!(%err, "limits: the last known limits could not be read"),
        }
        self.decide(&[]);
    }

    /// Sets what runs after the sessions of an agent heard of a change of its hold.
    pub(crate) fn on_hold_announced(&self, announced: HoldAnnounced) {
        *self
            .inner
            .hold_announced
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(announced);
    }

    /// The sink for the session manager: every update an agent reports.
    pub(crate) fn sink(&self) -> LimitsSink {
        let limits = self.clone();
        Arc::new(move |update: &LimitsUpdate| limits.on_update(update))
    }

    /// Takes in an update: merges, stores, decides. Never waits: it runs on the task of
    /// the session that reported it.
    pub(crate) fn on_update(&self, update: &LimitsUpdate) {
        if update.is_empty() {
            return;
        }
        let agent = {
            let mut state = self.state();
            let index = match state
                .agents
                .iter()
                .position(|a| a.snapshot.agent == update.agent)
            {
                Some(index) => index,
                None => {
                    state.agents.push(Tracked {
                        snapshot: LimitsSnapshot::new(update.agent),
                        state: LimitState::Normal,
                    });
                    state.agents.len() - 1
                }
            };
            let tracked = &mut state.agents[index];
            if !tracked.snapshot.merge(update) {
                return;
            }
            tracked.snapshot.agent
        };
        let _ = self.inner.dirty.send(agent);
        self.decide(&[agent]);
    }

    /// The share (0.0 to 1.0) of `agent`'s five-hour window used, as last reported; `None`
    /// when unknown or when the window has reset since.
    pub(crate) fn five_hour_used(&self, agent: AgentKind) -> Option<f64> {
        let now = self.inner.clock.now_ms();
        self.state()
            .agents
            .iter()
            .find(|a| a.snapshot.agent == agent)
            .and_then(|a| {
                a.snapshot
                    .window(&navak_core::limits::LimitWindow::FiveHour)
            })
            .filter(|limit| limit.is_current(now))
            .and_then(|limit| limit.used)
    }

    /// Decides every agent again by the clock now (a tick).
    pub(crate) fn tick(&self) {
        self.decide(&[]);
    }

    /// Decides every agent by the clock now; announces agents whose state changed or
    /// whose data is in `changed`, and holds or releases the agents' queues.
    fn decide(&self, changed: &[AgentKind]) {
        let now = self.inner.clock.now_ms();
        let thresholds = self.inner.thresholds;
        let mut announce = Vec::new();
        // Every agent known, each with whether it is paused and when that ends by
        // itself (`None` when only fresh data ends it).
        let mut decided_agents: Vec<(AgentKind, Option<Option<Timestamp>>)> = Vec::new();
        {
            let mut state = self.state();
            for tracked in &mut state.agents {
                let decided = tracked.snapshot.state(now, &thresholds);
                let agent = tracked.snapshot.agent;
                if decided != tracked.state {
                    tracing::info!(
                        ?agent,
                        from = ?tracked.state,
                        to = ?decided,
                        "limits: state changed"
                    );
                    tracked.state = decided;
                    announce.push(agent);
                } else if changed.contains(&agent) {
                    announce.push(agent);
                }
                let pause = (decided == LimitState::Paused)
                    .then(|| tracked.snapshot.resume_at(now, &thresholds));
                decided_agents.push((agent, pause));
            }
        }
        let mut hold_changed = Vec::new();
        for (agent, pause) in decided_agents {
            let hold = self.inner.settings.pause_queue && pause.is_some();
            let resume_at = pause.flatten();
            if self
                .inner
                .manager
                .hold_for_limits_until(agent, hold, resume_at)
            {
                tracing::info!(
                    ?agent,
                    held = hold,
                    "limits: the hold of queued messages changed"
                );
                hold_changed.push(agent);
            }
        }
        for agent in announce {
            if let Some(view) = self.agent_view(agent, now) {
                (self.inner.publish)(Event::LimitsChanged {
                    limits: Box::new(view),
                });
            }
        }
        for agent in hold_changed {
            let manager = self.inner.manager.clone();
            let announced = self
                .inner
                .hold_announced
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            tokio::spawn(async move {
                match manager.announce_limit_hold(agent).await {
                    Ok(told) => {
                        if let Some(announced) = announced {
                            announced(agent, told);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(?agent, %err, "limits: sessions did not hear of the hold");
                    }
                }
            });
        }
        self.inner.wake.notify_one();
    }

    /// When the next decision could differ without new data: the earliest reset or
    /// resume still ahead, or `None` for nothing ahead.
    fn next_change(&self, now: Timestamp) -> Option<Timestamp> {
        let thresholds = self.inner.thresholds;
        let state = self.state();
        let mut next: Option<Timestamp> = None;
        let mut consider = |at: Timestamp| {
            if at > now {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        };
        for tracked in &state.agents {
            if let Some(at) = tracked.snapshot.resume_at(now, &thresholds) {
                consider(at);
            }
            for limit in &tracked.snapshot.windows {
                if let Some(resets_at) = limit.resets_at {
                    consider(resets_at.saturating_mul(1000));
                }
            }
        }
        next
    }

    /// Ticks until the task is aborted.
    pub(crate) async fn run_forever(self) {
        loop {
            let now = self.inner.clock.now_ms();
            let wait = self.next_change(now).map_or(TICK, |at| {
                let ms = u64::try_from(at.saturating_sub(now)).unwrap_or(0);
                (Duration::from_millis(ms) + TICK_MARGIN).min(TICK)
            });
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.inner.wake.notified() => continue,
            }
            self.tick();
        }
    }

    /// Everything known, for `limits.get`.
    pub(crate) fn view(&self) -> LimitsView {
        let now = self.inner.clock.now_ms();
        let agents: Vec<AgentKind> = self
            .state()
            .agents
            .iter()
            .map(|a| a.snapshot.agent)
            .collect();
        LimitsView {
            now,
            warn_percent: self.inner.settings.warn_percent,
            pause_percent: self.inner.settings.pause_percent,
            pause_queue: self.inner.settings.pause_queue,
            // Collected first: `agent_view` takes the state's lock again.
            accounts: agents
                .iter()
                .filter_map(|agent| self.agent_view(*agent, now))
                .collect(),
        }
    }

    fn agent_view(&self, agent: AgentKind, now: Timestamp) -> Option<AgentLimits> {
        let thresholds = self.inner.thresholds;
        let state = self.state();
        let tracked = state.agents.iter().find(|a| a.snapshot.agent == agent)?;
        let snapshot = &tracked.snapshot;
        let decided = snapshot.state(now, &thresholds);
        Some(AgentLimits {
            provider: None,
            agent,
            profile: navak_ipc::LIMITS_PROFILE.to_owned(),
            state: decided,
            queue_held: self.inner.manager.is_limit_held(agent),
            resume_at: snapshot.resume_at(now, &thresholds),
            windows: snapshot
                .windows
                .iter()
                .map(|limit| LimitWindowView {
                    window: limit.window.clone(),
                    used: limit.used,
                    resets_at: limit.resets_at,
                    source: limit.source,
                    received_at: limit.received_at,
                    age_ms: limit.age_ms(now),
                    current: limit.is_current(now),
                    state: window_state(limit, now, &thresholds),
                })
                .collect(),
            rejection: snapshot.rejection.clone(),
        })
    }

    /// The snapshot of one agent, for the writer.
    fn snapshot(&self, agent: AgentKind) -> Option<LimitsSnapshot> {
        self.state()
            .agents
            .iter()
            .find(|a| a.snapshot.agent == agent)
            .map(|a| a.snapshot.clone())
    }
}

/// Writes changed snapshots one at a time, each as it is when its turn comes, so the
/// last write is always the newest value.
async fn write_snapshots(
    inner: std::sync::Weak<Inner>,
    store: Store,
    mut pending: mpsc::UnboundedReceiver<AgentKind>,
) {
    while let Some(agent) = pending.recv().await {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let limits = RateLimits { inner };
        let Some(snapshot) = limits.snapshot(agent) else {
            continue;
        };
        let at = limits.inner.clock.now_ms();
        drop(limits);
        if let Err(err) = store.call(move |db| db.save_limits(&snapshot, at)).await {
            tracing::warn!(?agent, %err, "limits: could not be stored");
        }
    }
}

#[cfg(test)]
mod tests;

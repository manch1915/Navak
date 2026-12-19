//! `resources.subscribe`: one timer in the engine that sends a snapshot of the processes to
//! every connection that asked, instead of each panel asking on its own timer.
//!
//! The timer runs only while at least one connection subscribes: the last
//! `resources.unsubscribe`, or the last subscriber's connection closing, ends it at its next
//! turn. It ticks at the shortest interval any subscriber asked. A snapshot is offered to
//! each subscriber; a connection that is behind misses that one and gets the next, one that
//! is gone is dropped from the subscribers.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use navak_ipc::{
    ConnectionId, DEFAULT_RESOURCES_INTERVAL_MS, Event, MIN_RESOURCES_INTERVAL_MS, Offered,
    ResourceSnapshot, RpcError,
};

/// One snapshot being taken.
pub(crate) type SnapshotFuture =
    Pin<Box<dyn Future<Output = Result<ResourceSnapshot, RpcError>> + Send>>;

/// Takes one snapshot.
pub(crate) type SnapshotFn = Arc<dyn Fn() -> SnapshotFuture + Send + Sync>;

/// Offers an event to one connection.
pub(crate) type Deliver = Arc<dyn Fn(ConnectionId, &Event) -> Offered + Send + Sync>;

#[derive(Default)]
struct State {
    /// Every subscriber and the interval it asked for.
    subscribers: HashMap<ConnectionId, Duration>,
    /// The timer, while it runs.
    ticking: bool,
    /// How a snapshot is taken: given with each subscription, the latest kept.
    snapshot: Option<SnapshotFn>,
}

struct Inner {
    deliver: Deliver,
    state: Mutex<State>,
}

/// The shared resources timer; cheap to clone.
#[derive(Clone)]
pub(crate) struct ResourceFeed {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ResourceFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResourceFeed")
            .field("subscribers", &self.state().subscribers.len())
            .finish_non_exhaustive()
    }
}

impl ResourceFeed {
    pub(crate) fn new(deliver: Deliver) -> Self {
        Self {
            inner: Arc::new(Inner {
                deliver,
                state: Mutex::new(State::default()),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds (or changes) the subscription of connection `id` and starts the timer when it
    /// is not running. The subscription ends when `closed` resolves.
    pub(crate) fn subscribe(
        &self,
        id: ConnectionId,
        interval_ms: Option<u32>,
        closed: impl Future<Output = ()> + Send + 'static,
        snapshot: SnapshotFn,
    ) {
        let interval = Duration::from_millis(u64::from(
            interval_ms
                .unwrap_or(DEFAULT_RESOURCES_INTERVAL_MS)
                .max(MIN_RESOURCES_INTERVAL_MS),
        ));
        let start = {
            let mut state = self.state();
            let fresh = state.subscribers.insert(id, interval).is_none();
            state.snapshot = Some(snapshot);
            let start = !state.ticking;
            state.ticking = true;
            if fresh {
                let feed = self.clone();
                tokio::spawn(async move {
                    closed.await;
                    feed.unsubscribe(id);
                });
            }
            start
        };
        if start {
            tracing::debug!("resources: the shared timer starts");
            tokio::spawn(self.clone().run());
        }
    }

    /// Ends the subscription of connection `id`; the timer stops at its next turn when no
    /// subscriber is left.
    pub(crate) fn unsubscribe(&self, id: ConnectionId) {
        self.state().subscribers.remove(&id);
    }

    /// Whether the timer runs.
    #[cfg(test)]
    pub(crate) fn is_ticking(&self) -> bool {
        self.state().ticking
    }

    async fn run(self) {
        loop {
            let (ids, interval, snapshot) = {
                let mut state = self.state();
                let interval = state.subscribers.values().min().copied();
                let (Some(interval), Some(snapshot)) = (interval, state.snapshot.clone()) else {
                    state.ticking = false;
                    tracing::debug!("resources: no subscriber left; the shared timer stops");
                    return;
                };
                let ids: Vec<ConnectionId> = state.subscribers.keys().copied().collect();
                (ids, interval, snapshot)
            };
            match snapshot().await {
                Ok(taken) => {
                    let event = Event::ResourcesUpdate(Box::new(taken));
                    for id in ids {
                        if (self.inner.deliver)(id, &event) == Offered::Gone {
                            self.unsubscribe(id);
                        }
                    }
                }
                Err(err) => tracing::warn!(code = ?err.code, "resources: a snapshot failed"),
            }
            tokio::time::sleep(interval).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    fn snapshot_counting(taken: Arc<AtomicU32>) -> SnapshotFn {
        Arc::new(move || {
            taken.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok::<_, RpcError>(ResourceSnapshot {
                    engine: navak_core::model::ProcessInfo {
                        pid: 1,
                        parent_pid: 0,
                        name: "navak-engine.exe".to_owned(),
                        working_set_bytes: 0,
                        private_bytes: 0,
                        private_working_set_bytes: None,
                        cpu_time_ms: None,
                        created_at: None,
                    },
                    sessions: Vec::new(),
                    mcp: Vec::new(),
                    total: None,
                    taken_at: None,
                    took_us: None,
                    system_processes: None,
                })
            }) as SnapshotFuture
        })
    }

    #[tokio::test]
    async fn one_timer_should_serve_every_subscriber_and_stop_with_the_last() {
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&delivered);
        let feed = ResourceFeed::new(Arc::new(move |id: ConnectionId, event: &Event| {
            sink.lock().unwrap().push((id.0, event.name().to_owned()));
            Offered::Sent
        }));
        let taken = Arc::new(AtomicU32::new(0));
        let (_keep_a, closed_a) = tokio::sync::oneshot::channel::<()>();
        let (close_b, closed_b) = tokio::sync::oneshot::channel::<()>();

        feed.subscribe(
            ConnectionId(1),
            Some(500),
            async move {
                let _ = closed_a.await;
            },
            snapshot_counting(Arc::clone(&taken)),
        );
        feed.subscribe(
            ConnectionId(2),
            Some(5_000),
            async move {
                let _ = closed_b.await;
            },
            snapshot_counting(Arc::clone(&taken)),
        );
        // Ticks at the shortest interval: one snapshot each, sent to both.
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        let snapshots = taken.load(Ordering::SeqCst);
        let to_two = delivered
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| *id == 2)
            .count();

        // B's connection closes, A unsubscribes: the timer stops.
        drop(close_b);
        feed.unsubscribe(ConnectionId(1));
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        let after = taken.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1_000)).await;

        assert!(snapshots >= 2, "{snapshots}");
        assert_eq!(to_two, snapshots as usize);
        assert!(
            delivered
                .lock()
                .unwrap()
                .iter()
                .all(|(_, name)| name == "resources.update")
        );
        assert!(!feed.is_ticking());
        assert_eq!(taken.load(Ordering::SeqCst), after);
    }
}

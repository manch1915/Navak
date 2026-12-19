//! The in-process gateway slot for session-local desktop MCP adapters.
use crate::GatewayEvent;
use crate::schedule::{Scheduler, Ticket};
use navak_core::mcp::{
    DEFAULT_LEASE_IDLE_SECONDS, DEFAULT_QUEUE_LIMIT, McpConfig, Policy, ServerName, ServerState,
    ServerStatus,
};
use navak_core::model::SessionId;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

/// Admission to the single local reader. Each agent runs its own stdio adapter.
pub struct DesktopSlot {
    name: Arc<Mutex<ServerName>>,
    scheduler: Arc<Scheduler>,
    readers: Mutex<Vec<watch::Receiver<()>>>,
    events: broadcast::Sender<GatewayEvent>,
    closing: CancellationToken,
}

impl std::fmt::Debug for DesktopSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopSlot")
            .field("name", &self.name())
            .finish_non_exhaustive()
    }
}

/// A turn belonging to the session authenticated on the local transport.
pub struct DesktopReadPermit(Ticket);

impl DesktopReadPermit {
    /// Retains this lease only if the caller is still entitled to publish its reply.
    /// A release during a read prevents that read from publishing.
    pub fn retain(&self) -> bool {
        self.0.retain()
    }

    /// Publishes a ready reply to its waiting receiver and retains this lease together.
    /// The delivery callback must be nonblocking and must not call the gateway.
    pub fn retain_on_delivery(&self, deadline: Instant, deliver: impl FnOnce() -> bool) -> bool {
        self.0.retain_if(|| Instant::now() < deadline && deliver())
    }
}

impl DesktopSlot {
    pub(crate) fn new(
        name: ServerName,
        events: broadcast::Sender<GatewayEvent>,
        closing: CancellationToken,
    ) -> Self {
        let name = Arc::new(Mutex::new(name));
        let event_name = Arc::clone(&name);
        let queue_events = events.clone();
        let scheduler = Scheduler::exclusive_reader(
            usize::try_from(DEFAULT_QUEUE_LIMIT).unwrap_or(usize::MAX),
            Duration::from_secs(DEFAULT_LEASE_IDLE_SECONDS),
            Box::new(move |holder, queue| {
                let server = event_name
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                let _ = queue_events.send(GatewayEvent::QueueChanged {
                    server,
                    holder,
                    queue,
                });
            }),
        );
        Self {
            name,
            scheduler,
            readers: Mutex::new(Vec::new()),
            events,
            closing,
        }
    }

    pub(crate) fn available_name(
        config: &McpConfig,
        previous: Option<&McpConfig>,
    ) -> crate::Result<ServerName> {
        let occupied: HashSet<_> = std::iter::once(config)
            .chain(previous)
            .flat_map(|c| c.servers.iter().map(|s| s.name.as_str()))
            .collect();
        let mut suffix = 0_usize;
        loop {
            let name = match suffix {
                0 => "desktop".to_owned(),
                1 => "navak-desktop".to_owned(),
                other => format!("navak-desktop-{other}"),
            };
            if !occupied.contains(name.as_str()) {
                return ServerName::new(name)
                    .map_err(|err| crate::Error::InvalidConfig(err.to_string()));
            }
            suffix += 1;
        }
    }

    pub(crate) fn update_name(&self, name: ServerName) {
        *self.name.lock().unwrap_or_else(PoisonError::into_inner) = name;
    }

    pub(crate) fn name(&self) -> ServerName {
        self.name
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Waits for a verified session's turn. Dropping the future removes its waiter.
    /// No window, provider or native read slot is acquired while waiting.
    pub async fn admit(&self, session: &SessionId) -> Option<DesktopReadPermit> {
        // IPC 1.77 clients wait 30 seconds for the reply; the native read needs up to five.
        let deadline = Instant::now() + Duration::from_secs(20);
        let ticket = self
            .scheduler
            .admit(session.as_str(), Some(deadline), &self.closing, None)
            .await
            .ok()?;
        (Instant::now() < deadline && !self.closing.is_cancelled())
            .then_some(DesktopReadPermit(ticket))
    }

    /// Records one authenticated desktop reader until its engine connection closes.
    /// Repeated calls over the same transport keep a single observation.
    pub fn observe_reader(self: &Arc<Self>, mut lifetime: watch::Receiver<()>) {
        let mut readers = self.readers.lock().unwrap_or_else(PoisonError::into_inner);
        if self.closing.is_cancelled()
            || lifetime.has_changed().is_err()
            || readers.iter().any(|known| known.same_channel(&lifetime))
        {
            return;
        }
        let first = readers.is_empty();
        readers.push(lifetime.clone());
        if first {
            self.announce(ServerState::Running);
        }
        drop(readers);
        let slot = Arc::downgrade(self);
        let closing = self.closing.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = closing.cancelled() => {}
                () = async { while lifetime.changed().await.is_ok() {} } => {}
            }
            if let Some(slot) = slot.upgrade() {
                let mut readers = slot.readers.lock().unwrap_or_else(PoisonError::into_inner);
                readers.retain(|known| !known.same_channel(&lifetime));
                if readers.is_empty() {
                    slot.announce(ServerState::Stopped);
                }
            }
        });
    }

    fn announce(&self, state: ServerState) {
        let _ = self.events.send(GatewayEvent::StateChanged {
            server: self.name(),
            state,
        });
    }

    pub(crate) fn release(&self, client: &str) -> bool {
        self.scheduler.release(client)
    }

    pub(crate) fn status(&self) -> ServerStatus {
        let (lease_holder, queue, in_flight) = self.scheduler.status();
        let live = self
            .readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|reader| reader.has_changed().is_ok());
        ServerStatus {
            name: self.name(),
            state: if live {
                ServerState::Running
            } else {
                ServerState::Stopped
            },
            policy: Policy::Exclusive,
            pid: None,
            tool_count: Some(3),
            in_flight,
            queued: u32::try_from(queue.len()).unwrap_or(u32::MAX),
            restarts: 0,
            last_error: None,
            last_used_at: None,
            catalog_cached: true,
            lease_holder,
            queue,
            next_attempt_at: None,
            calls: None,
            errors: None,
            last_error_at: None,
            memory: None,
        }
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[tokio::test]
    async fn catalog_follows_the_last_reader_connection_and_keeps_its_cached_tools() {
        let (events, mut changed) = broadcast::channel(8);
        let name = ServerName::new("desktop").unwrap_or_else(|e| panic!("{e}"));
        let slot = Arc::new(DesktopSlot::new(
            name.clone(),
            events,
            CancellationToken::new(),
        ));
        let initial = slot.status();
        assert_eq!(initial.state, ServerState::Stopped);
        assert!(initial.catalog_cached && initial.tool_count == Some(3));
        let (first, a) = watch::channel(());
        let (second, b) = watch::channel(());
        slot.observe_reader(a.clone());
        slot.observe_reader(a);
        slot.observe_reader(b);
        assert_eq!(slot.status().state, ServerState::Running);
        assert_eq!(
            changed.try_recv().ok(),
            Some(GatewayEvent::StateChanged {
                server: name.clone(),
                state: ServerState::Running
            })
        );
        assert!(changed.try_recv().is_err());
        drop(first);
        tokio::task::yield_now().await;
        assert_eq!(slot.status().state, ServerState::Running);
        drop(second);
        assert_eq!(slot.status().state, ServerState::Stopped);
        let stopped = tokio::time::timeout(Duration::from_secs(2), changed.recv())
            .await
            .ok()
            .and_then(Result::ok);
        assert_eq!(
            stopped,
            Some(GatewayEvent::StateChanged {
                server: name.clone(),
                state: ServerState::Stopped
            })
        );
        let (new_worker, c) = watch::channel(());
        slot.observe_reader(c);
        assert_eq!(slot.status().state, ServerState::Running);
        assert_eq!(
            changed.try_recv().ok(),
            Some(GatewayEvent::StateChanged {
                server: name,
                state: ServerState::Running
            })
        );
        drop(new_worker);
    }
}

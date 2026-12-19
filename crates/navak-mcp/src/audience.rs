//! The clients of one server name that hear about its list changes.
//!
//! Two kinds of client listen. A client on a protocol with `initialize` keeps a session, and
//! the gateway sends list-changed notifications to that session. A client on protocol
//! 2026-07-28 (Claude Code 2.1) has no session: every request stands alone, and it hears about
//! changes only through a `subscriptions/listen` request it keeps open.
//!
//! The audience belongs to the server name, not to a slot, so a reload that replaces the slot
//! keeps every listener. Closed sessions are pruned whenever the list is touched, and a
//! subscription removes itself when its request ends, so nothing here outlives its client.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use rmcp::service::{Peer, RoleServer, SubscriptionSendError, SubscriptionSink};

use crate::catalog::Changes;
use crate::grant::GrantId;

/// Listeners of one server name, each with the credential it came with (`None`: the operator
/// credential), so a change of one session's server set reaches that session only.
#[derive(Default)]
pub(crate) struct Audience {
    sessions: Mutex<Vec<(Option<GrantId>, Peer<RoleServer>)>>,
    subscriptions: Mutex<HashMap<u64, (Option<GrantId>, SubscriptionSink)>>,
    next: AtomicU64,
}

/// Keeps a subscription registered while it lives.
pub(crate) struct Listening {
    audience: Weak<Audience>,
    id: u64,
}

impl Drop for Listening {
    fn drop(&mut self) {
        if let Some(audience) = self.audience.upgrade() {
            lock(&audience.subscriptions).remove(&self.id);
        }
    }
}

impl Audience {
    /// Remembers a client session.
    pub(crate) fn add_session(&self, grant: Option<GrantId>, peer: Peer<RoleServer>) {
        let mut sessions = lock(&self.sessions);
        sessions.retain(|(_, peer)| !peer.is_transport_closed());
        sessions.push((grant, peer));
    }

    /// Registers a subscription until the returned guard is dropped.
    pub(crate) fn listen(
        self: &Arc<Self>,
        grant: Option<GrantId>,
        sink: SubscriptionSink,
    ) -> Listening {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.subscriptions).insert(id, (grant, sink));
        Listening {
            audience: Arc::downgrade(self),
            id,
        }
    }

    /// Tells every listener which lists changed.
    pub(crate) async fn notify(&self, changes: Changes) {
        self.notify_where(changes, |_| true).await;
    }

    /// Tells the listeners that came with credential `grant` which lists changed.
    pub(crate) async fn notify_grant(&self, grant: GrantId, changes: Changes) {
        self.notify_where(changes, |of| of == Some(grant)).await;
    }

    async fn notify_where(&self, changes: Changes, wanted: impl Fn(Option<GrantId>) -> bool) {
        let sessions: Vec<Peer<RoleServer>> = {
            let mut sessions = lock(&self.sessions);
            sessions.retain(|(_, peer)| !peer.is_transport_closed());
            sessions
                .iter()
                .filter(|(grant, _)| wanted(*grant))
                .map(|(_, peer)| peer.clone())
                .collect()
        };
        for peer in sessions {
            if changes.tools {
                let _ = peer.notify_tool_list_changed().await;
            }
            if changes.resources {
                let _ = peer.notify_resource_list_changed().await;
            }
            if changes.prompts {
                let _ = peer.notify_prompt_list_changed().await;
            }
        }
        let subscriptions: Vec<(u64, SubscriptionSink)> = lock(&self.subscriptions)
            .iter()
            .filter(|(_, (grant, _))| wanted(*grant))
            .map(|(id, (_, sink))| (*id, sink.clone()))
            .collect();
        for (id, sink) in subscriptions {
            let mut sent = Vec::new();
            if changes.tools {
                sent.push(sink.notify_tool_list_changed().await);
            }
            if changes.resources {
                sent.push(sink.notify_resource_list_changed().await);
            }
            if changes.prompts {
                sent.push(sink.notify_prompt_list_changed().await);
            }
            // A category the client did not ask for is refused by the sink and simply skipped.
            if sent
                .iter()
                .any(|result| matches!(result, Err(SubscriptionSendError::SubscriptionClosed)))
            {
                lock(&self.subscriptions).remove(&id);
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

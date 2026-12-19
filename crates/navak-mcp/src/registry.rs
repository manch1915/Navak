//! The servers a gateway serves right now and their HTTP endpoints.
//!
//! Endpoints are keyed by server and credential and outlive reloads. A client session belongs
//! to its endpoint, and its handler looks the current [`Slot`] up by name on every request. So a
//! reload that changes a server's spec swaps the slot behind the endpoint and connected
//! clients keep their sessions. Removing a server ends the operator's endpoint, but a session
//! credential's endpoint stays until the credential is revoked: its client then reads empty
//! lists and gets a clear refusal for calls instead of a broken connection, and gets the
//! server back if it is added again. The same holds for the [`Audience`] that hears about list
//! changes.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, PoisonError, RwLock, Weak};
use std::time::Duration;

use navak_core::mcp::ServerName;
use rmcp::transport::streamable_http_server::session::local::{LocalSessionManager, SessionConfig};
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use tokio_util::sync::CancellationToken;

use crate::audience::Audience;
use crate::grant::{Caller, GrantId};
use crate::proxy::ProxyHandler;
use crate::slot::Slot;

#[derive(Clone)]
pub(crate) struct Endpoint {
    pub(crate) service: StreamableHttpService<ProxyHandler, LocalSessionManager>,
    sessions: Arc<LocalSessionManager>,
}

impl Endpoint {
    pub(crate) async fn has_session(&self, id: &str) -> bool {
        self.sessions.sessions.read().await.contains_key(id)
    }
}

#[derive(Default)]
struct Endpoints {
    operator: Option<Endpoint>,
    grants: HashMap<GrantId, Endpoint>,
}

pub(crate) struct Registry {
    slots: RwLock<BTreeMap<ServerName, Arc<Slot>>>,
    endpoints: RwLock<BTreeMap<ServerName, Endpoints>>,
    audiences: RwLock<BTreeMap<ServerName, Arc<Audience>>>,
    closing: CancellationToken,
    session_keep_alive: Duration,
    me: Weak<Registry>,
}

impl Registry {
    pub(crate) fn new(closing: CancellationToken, session_keep_alive: Duration) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            slots: RwLock::new(BTreeMap::new()),
            endpoints: RwLock::new(BTreeMap::new()),
            audiences: RwLock::new(BTreeMap::new()),
            closing,
            session_keep_alive,
            me: me.clone(),
        })
    }

    pub(crate) fn slot(&self, name: &str) -> Option<Arc<Slot>> {
        self.with_slot(name, Arc::clone)
    }

    /// Keeps session accounting on the current slot until the synchronous update finishes.
    pub(crate) fn with_slot<T>(&self, name: &str, f: impl FnOnce(&Arc<Slot>) -> T) -> Option<T> {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .map(f)
    }

    pub(crate) fn slots(&self) -> Vec<Arc<Slot>> {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// Whether a server of this name is served now.
    pub(crate) fn serves(&self, name: &str) -> bool {
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(name)
    }

    /// The endpoint of `name` for `caller`: made on first use when `create`, otherwise only
    /// one that exists already (a session credential that reached the server before).
    pub(crate) fn endpoint(&self, name: &str, caller: &Caller, create: bool) -> Option<Endpoint> {
        let mut by_server = self
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let name = by_server.get_key_value(name)?.0.clone();
        let endpoints = by_server.get_mut(&name)?;
        match caller {
            Caller::Operator if create => Some(
                endpoints
                    .operator
                    .get_or_insert_with(|| self.endpoint_for(name, None))
                    .clone(),
            ),
            Caller::Operator => endpoints.operator.clone(),
            Caller::Session(grant) if grant.revoked.is_cancelled() => None,
            Caller::Session(grant) if create => Some(
                endpoints
                    .grants
                    .entry(grant.id)
                    .or_insert_with(|| self.endpoint_for(name, Some(grant.id)))
                    .clone(),
            ),
            Caller::Session(grant) => endpoints.grants.get(&grant.id).cloned(),
        }
    }

    pub(crate) fn forget_grant(&self, id: GrantId) {
        let mut endpoints = self
            .endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for entry in endpoints.values_mut() {
            entry.grants.remove(&id);
        }
        // Nothing is left of a removed server once its last session credential is gone.
        let slots = self.slots.read().unwrap_or_else(PoisonError::into_inner);
        endpoints.retain(|name, entry| {
            slots.contains_key(name) || entry.operator.is_some() || !entry.grants.is_empty()
        });
    }

    /// The listeners of `name`, created with its first slot and kept across reloads.
    pub(crate) fn audience(&self, name: &ServerName) -> Arc<Audience> {
        self.audiences
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(name.clone())
            .or_default()
            .clone()
    }

    /// Serves `slot`, replacing the slot of the same name if there is one, which is returned.
    pub(crate) fn insert(&self, slot: Arc<Slot>) -> Option<Arc<Slot>> {
        let name = slot.name().clone();
        self.endpoints
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(name.clone())
            .or_default();
        self.slots
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name, slot)
    }

    /// Swaps a retired slot without losing concurrent client session opens or closes.
    pub(crate) fn replace(&self, slot: Arc<Slot>) {
        let mut slots = self.slots.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(old) = slots.get(slot.name()) {
            slot.scheduler().adopt_sessions(old.scheduler().sessions());
        }
        slots.insert(slot.name().clone(), slot);
    }

    /// Stops serving `name`. The operator's endpoint goes away; session credentials keep
    /// theirs (see the module documentation), and so do the listeners.
    pub(crate) fn remove(&self, name: &ServerName) -> Option<Arc<Slot>> {
        {
            let mut endpoints = self
                .endpoints
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = endpoints.get_mut(name) {
                entry.operator = None;
                if entry.grants.is_empty() {
                    endpoints.remove(name);
                }
            }
        }
        self.slots
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name)
    }

    fn endpoint_for(&self, name: ServerName, grant: Option<GrantId>) -> Endpoint {
        let mut sessions = LocalSessionManager::default();
        let mut session_config = SessionConfig::default();
        session_config.keep_alive = Some(self.session_keep_alive);
        sessions.session_config = session_config;
        let config = StreamableHttpServerConfig::default()
            // Loopback names only (the default list, any port) against DNS rebinding.
            .with_allowed_hosts(["localhost", "127.0.0.1", "::1"])
            .with_cancellation_token(self.closing.child_token());
        let registry = self.me.clone();
        let sessions = Arc::new(sessions);
        let service = StreamableHttpService::new(
            move || Ok(ProxyHandler::new(registry.clone(), name.clone(), grant)),
            sessions.clone(),
            config,
        );
        Endpoint { service, sessions }
    }
}

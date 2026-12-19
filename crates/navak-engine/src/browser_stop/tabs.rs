//! The gateway grant owns a group on one paired native connection.
mod table;

use super::{BrowserStop, Host, State};
use navak_core::model::{SessionClass, SessionId};
use navak_ipc::{
    BrowserHostSync, BrowserHostSyncReply, BrowserPairState, BrowserTabAction, BrowserTabCommand,
    BrowserTabEvent, ConnectionContext, ConnectionId, RpcError,
};
use navak_mcp::{ArtifactFuture, ArtifactSession, NativeBrowser, NativeBrowserRequest};
use navak_store::{Db, Store};
use serde_json::{Value, json};
pub(super) use table::PortTabs;
use tokio::sync::oneshot;

const UNAVAILABLE: &str = "browser session or port is no longer available";
const STOPPED_BY_USER: &str = "stopped_by_user";
type OpenSignal = Result<(), &'static str>;
fn token() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn active(db: &Db, access: &ArtifactSession) -> bool {
    access.current().is_some_and(|id| {
        db.session(&SessionId(id.to_owned()))
            .is_ok_and(|row| row.class == SessionClass::Interactive && row.state.has_process())
    })
}

fn take_tab_report(
    request: &mut BrowserHostSync,
    minor: u32,
) -> Option<navak_ipc::BrowserTabReport> {
    request.tabs_capable &= minor >= navak_ipc::BROWSER_TABS_MINOR;
    let report = request.tab_event.take();
    if request.tabs_capable { report } else { None }
}

impl Host {
    fn port(&self) -> Option<(&str, &str)> {
        if self.held {
            return None;
        }
        let pair = self.pairing.as_ref()?;
        let BrowserPairState::Paired { grant } = &pair.view else {
            return None;
        };
        (self.tabs.grant.as_deref() == Some(grant.as_str()))
            .then_some((pair.port.as_str(), grant.as_str()))
    }
}

impl State {
    fn host_for(&mut self, port: &str, grant: &str) -> Result<&mut Host, &'static str> {
        if self.stopped {
            return Err(STOPPED_BY_USER);
        }
        self.hosts
            .values_mut()
            .find(|h| h.port() == Some((port, grant)))
            .ok_or(UNAVAILABLE)
    }
}

impl BrowserStop {
    pub(crate) fn with_store(store: Store) -> Self {
        Self {
            store: Some(store),
            ..Self::default()
        }
    }

    fn list_tabs(&self, access: &ArtifactSession) -> Result<Value, &'static str> {
        let s = self.lock();
        let _permit = access.write_permit().ok_or(UNAVAILABLE)?;
        if s.stopped {
            return Err(STOPPED_BY_USER);
        }
        let mut rows = Vec::new();
        for host in s.hosts.values() {
            let (Some((port, grant)), Some(peer)) = (host.port(), host.native_connection.as_ref())
            else {
                continue;
            };
            let tabs = host
                .tabs
                .group(access)
                .map_or_else(Vec::new, |g| host.tabs.tab_list(g));
            let row = (
                port.to_owned(),
                json!({"port":port,"grant":grant,"family":host.family}),
                tabs,
            );
            if let Some(row) = peer.if_registered_native_host(|| row) {
                rows.push(row);
            }
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut ports = Vec::new();
        let mut tabs = Vec::new();
        for (port, selection, mut ids) in rows {
            ports.push(selection);
            ids.sort_unstable();
            tabs.extend(ids.into_iter().map(|tab| json!({"port":port,"tab":tab})));
        }
        Ok(json!({"ports":ports,"tabs":tabs}))
    }

    fn send_ready(
        &self,
        access: &ArtifactSession,
        port: &str,
        grant: &str,
        id: &str,
        callback: oneshot::Sender<u32>,
    ) -> Result<(), &'static str> {
        let mut s = self.lock();
        let _permit = access.write_permit().ok_or(UNAVAILABLE)?;
        let host = s.host_for(port, grant)?;
        let peer = host.native_connection.as_ref().ok_or(UNAVAILABLE)?;
        let tab = host.tabs.owns_ready(access, id).ok_or(UNAVAILABLE)?;
        peer.if_registered_native_host(|| callback.send(tab))
            .ok_or(UNAVAILABLE)?
            .map_err(|_| UNAVAILABLE)
    }

    fn begin_open(
        &self,
        access: ArtifactSession,
        port: String,
        grant: String,
    ) -> Result<(Pending, oneshot::Receiver<OpenSignal>), &'static str> {
        let id = token();
        let (send, wait) = oneshot::channel();
        {
            let mut s = self.lock();
            let _permit = access.write_permit().ok_or(UNAVAILABLE)?;
            let host = s.host_for(&port, &grant)?;
            let peer = host.native_connection.clone().ok_or(UNAVAILABLE)?;
            peer.if_registered_native_host(|| host.tabs.begin(access.clone(), id.clone(), send))
                .ok_or(UNAVAILABLE)??;
        }
        Ok((
            Pending {
                browser: self.clone(),
                port,
                grant,
                id,
                published: false,
            },
            wait,
        ))
    }

    pub(super) async fn sync_with_tabs(
        &self,
        mut request: BrowserHostSync,
        ctx: &ConnectionContext,
    ) -> Result<BrowserHostSyncReply, RpcError> {
        let event = take_tab_report(&mut request, ctx.protocol_minor());
        let capable = request.tabs_capable;
        let initial = self.sync_registered(request, ctx)?;
        let grant = match &initial.pairing {
            BrowserPairState::Paired { grant } if capable => grant.clone(),
            _ => return Ok(initial),
        };
        let id = ctx.id();
        let needed = self
            .lock()
            .hosts
            .get(&id)
            .is_some_and(|h| !h.tabs.groups.is_empty());
        if !needed {
            return Ok(initial);
        }
        let Some(store) = &self.store else {
            return Ok(initial);
        };
        let browser = self.clone();
        let peer = ctx.clone();
        store
            .call(move |db| {
                // Database reads finish before the domain and registration guards are taken.
                // New groups are created on this same Store worker.
                let users = browser
                    .lock()
                    .hosts
                    .get(&id)
                    .map(|h| {
                        h.tabs
                            .groups
                            .iter()
                            .map(|(key, g)| (key.clone(), g.access.clone()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let ending: Vec<_> = users
                    .iter()
                    .filter(|(_, g)| !active(db, g))
                    .map(|(key, _)| key.clone())
                    .collect();
                Ok(browser.tab_step(id, &peer, &grant, event, ending))
            })
            .await
            .map_err(|_| RpcError::conflict("native browser unavailable"))?
    }

    fn tab_step(
        &self,
        id: ConnectionId,
        peer: &ConnectionContext,
        poll_grant: &str,
        report: Option<navak_ipc::BrowserTabReport>,
        ending: Vec<String>,
    ) -> Result<BrowserHostSyncReply, RpcError> {
        let mut s = self.lock();
        let stopped = s.stopped;
        let h = s
            .hosts
            .get_mut(&id)
            .ok_or_else(|| RpcError::conflict("native browser retired"))?;
        let mut command = None;
        let stopped = stopped || h.held;
        if !stopped && h.port().is_some_and(|(_, grant)| grant == poll_grant) {
            for group in ending {
                h.tabs.retire(&group);
            }
            if let Some(report) = report.filter(|r| h.tabs.accepts(r)) {
                let owner = h.tabs.destination(&report.event);
                let permit = owner.as_ref().and_then(|(_, a)| a.write_permit());
                if let Some((group, _)) = &owner
                    && permit.is_none()
                {
                    h.tabs.retire(group);
                }
                peer.if_registered_native_host(|| h.tabs.apply(report.event))
                    .ok_or_else(|| RpcError::conflict("native browser retired"))?;
            }
            command = h.tabs.next();
        }
        // Hold the specific session epoch and native registration through delivery.
        let opening = command.as_ref().and_then(|next| {
            matches!(&next.action, BrowserTabAction::OpenBlank { .. }).then_some(next)
        });
        let owner = opening
            .and_then(|next| h.tabs.groups.get(&next.group))
            .map(|g| g.access.clone());
        let permit = owner.as_ref().and_then(ArtifactSession::write_permit);
        if let Some(unsent) = opening
            && permit.is_none()
        {
            h.tabs.accepted(&unsent.delivery);
            h.tabs.retire(&unsent.group);
            command = None;
        }
        let pairing = h
            .pairing
            .as_ref()
            .map_or(BrowserPairState::Available, |p| p.view.clone());
        h.issued |= stopped;
        peer.if_registered_native_host(|| BrowserHostSyncReply {
            control: navak_ipc::HostStopPoll {
                stop: (stopped && !h.confirmed).then(|| h.challenge.clone()),
            },
            pairing,
            tab_command: command,
        })
        .ok_or_else(|| RpcError::conflict("native browser retired"))
    }
}

struct Pending {
    browser: BrowserStop,
    port: String,
    grant: String,
    id: String,
    published: bool,
}
impl Pending {
    fn take(&mut self, access: &ArtifactSession, expected: u32) -> Result<Value, &'static str> {
        let mut s = self.browser.lock();
        let _permit = access.write_permit().ok_or(UNAVAILABLE)?;
        let host = s.host_for(&self.port, &self.grant)?;
        let peer = host.native_connection.clone().ok_or(UNAVAILABLE)?;
        peer.if_registered_native_host(|| {
            let tab = host
                .tabs
                .owns_ready(access, &self.id)
                .filter(|tab| *tab == expected)
                .ok_or(UNAVAILABLE)?;
            host.tabs.accepted(&self.id);
            self.published = true;
            Ok(json!({"port":self.port,"tab":tab}))
        })
        .ok_or(UNAVAILABLE)?
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        if !self.published
            && let Ok(h) = self.browser.lock().host_for(&self.port, &self.grant)
        {
            h.tabs.cancel(&self.id);
        }
    }
}

impl NativeBrowser for BrowserStop {
    fn eligible(
        &self,
        access: ArtifactSession,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>> {
        Box::pin(async move {
            let Some(store) = &self.store else {
                return false;
            };
            store
                .call(move |db| Ok(active(db, &access)))
                .await
                .unwrap_or(false)
        })
    }
    fn call(&self, access: ArtifactSession, request: NativeBrowserRequest) -> ArtifactFuture<'_> {
        Box::pin(async move {
            let store = self.store.as_ref().ok_or(UNAVAILABLE)?;
            match request {
                NativeBrowserRequest::List {} => {
                    let browser = self.clone();
                    let check = access.clone();
                    store
                        .call(move |db| {
                            Ok(if active(db, &check) {
                                browser.list_tabs(&check)
                            } else {
                                Err(UNAVAILABLE)
                            })
                        })
                        .await
                        .map_err(|_| UNAVAILABLE)?
                }
                NativeBrowserRequest::Open { port, grant } => {
                    let browser = self.clone();
                    let check = access.clone();
                    let (mut pending, ready) = store
                        .call(move |db| {
                            Ok(if active(db, &check) {
                                browser.begin_open(check, port, grant)
                            } else {
                                Err(UNAVAILABLE)
                            })
                        })
                        .await
                        .map_err(|_| UNAVAILABLE)??;
                    ready.await.map_err(|_| UNAVAILABLE)??;
                    let check = access.clone();
                    let port = pending.port.clone();
                    let grant = pending.grant.clone();
                    let id = pending.id.clone();
                    let browser = self.clone();
                    let (send, receive) = oneshot::channel();
                    // Publish only into this request's private callback. The Store worker
                    // cannot process a sleep transition during the guarded handoff.
                    store
                        .call(move |db| {
                            Ok(if active(db, &check) {
                                browser.send_ready(&check, &port, &grant, &id, send)
                            } else {
                                Err(UNAVAILABLE)
                            })
                        })
                        .await
                        .map_err(|_| UNAVAILABLE)??;
                    let tab = receive.await.map_err(|_| UNAVAILABLE)?;
                    pending.take(&access, tab)
                }
            }
        })
    }
}

#[cfg(test)]
mod tests;

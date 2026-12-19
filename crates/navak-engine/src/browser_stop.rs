//! Engine-lifetime protective latch shared by all installed native ports.
mod pairing;
mod recovery;
mod tabs;

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use navak_ipc::{
    BrowserStopStatus, Call, ConnectionContext, ConnectionId, HostStopPoll, HostStopState,
    NativeBrowserFamily, NativePortCapability, NativePortStatus, Reply, RpcError,
};
use tokio::sync::watch;

#[derive(Debug)]
struct Host {
    family: NativeBrowserFamily,
    pairing: Option<pairing::Pairing>,
    tabs: tabs::PortTabs,
    native_connection: Option<ConnectionContext>,
    challenge: String,
    issued: bool,
    confirmed: bool,
    held: bool,
    stop_sequence: Option<u64>,
    resume_owner: Option<(ConnectionContext, u32)>,
}

#[derive(Debug, Default)]
struct State {
    stopped: bool,
    hosts: HashMap<ConnectionId, Host>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct BrowserStop {
    state: Arc<Mutex<State>>,
    changes: watch::Sender<()>,
    store: Option<navak_store::Store>,
}

impl BrowserStop {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn status(&self, minor: u32) -> BrowserStopStatus {
        let state = self.lock();
        let ports = (minor >= 76).then(|| {
            let mut ports: Vec<_> = state
                .hosts
                .values()
                .map(|host| NativePortStatus {
                    family: host.family,
                    capabilities: if minor >= navak_ipc::BROWSER_PAIR_MINOR
                        && host.pairing.is_some()
                    {
                        vec![NativePortCapability::Stop, NativePortCapability::Pairing]
                    } else {
                        vec![NativePortCapability::Stop]
                    },
                })
                .collect();
            ports.sort_by_key(|p| p.family);
            ports
        });
        BrowserStopStatus {
            stopped: state.stopped,
            hosts: state.hosts.len(),
            confirmed: state.hosts.values().filter(|h| h.confirmed).count(),
            ports,
        }
    }

    fn host_state(
        &self,
        id: ConnectionId,
        minor: u32,
        report: HostStopState,
        closed: impl Future<Output = ()> + Send + 'static,
    ) -> Result<HostStopPoll, RpcError> {
        self.report_state(id, minor, report, None, closed)
    }

    fn report_state(
        &self,
        id: ConnectionId,
        minor: u32,
        report: HostStopState,
        sequence: Option<u64>,
        closed: impl Future<Output = ()> + Send + 'static,
    ) -> Result<HostStopPoll, RpcError> {
        if sequence.is_some() && minor < navak_ipc::BROWSER_RESUME_MINOR {
            return Err(RpcError::new(
                navak_ipc::ErrorCode::UnsupportedVersion,
                "browser recovery needs IPC 1.83",
            ));
        }
        if minor < 76 && report.family.is_some() {
            return Err(RpcError::new(
                navak_ipc::ErrorCode::UnsupportedVersion,
                "native port families need IPC 1.76",
            ));
        }
        let mut state = self.lock();
        if let Some(host) = state.hosts.get(&id) {
            if report.family.is_some_and(|family| family != host.family) {
                return Err(RpcError::conflict(
                    "native port family changed on this connection",
                ));
            }
        } else if state.hosts.len() >= 64 {
            return Err(RpcError::conflict("too many native hosts"));
        }
        state.observe_stop(id, sequence, report.stopped)?;
        let stopped = state.stopped;
        let host = state.hosts.entry(id).or_insert_with(|| {
            let registry = self.clone();
            tokio::spawn(async move {
                closed.await;
                registry.lock().hosts.remove(&id);
                registry.changes.send_replace(());
            });
            Host {
                family: report.family.unwrap_or_default(),
                pairing: None,
                tabs: tabs::PortTabs::default(),
                native_connection: None,
                challenge: uuid::Uuid::new_v4().to_string(),
                issued: false,
                confirmed: false,
                held: stopped,
                stop_sequence: sequence,
                resume_owner: None,
            }
        });
        if host.issued
            && report.stopped
            && report.receipt.as_ref() == Some(&host.challenge)
            && !host.confirmed
        {
            host.confirmed = true;
            self.changes.send_replace(());
        }
        let stopped = stopped || host.held;
        host.issued |= stopped;
        Ok(HostStopPoll {
            stop: (stopped && !host.confirmed).then(|| host.challenge.clone()),
        })
    }

    pub(crate) async fn apply(
        &self,
        call: Call,
        ctx: ConnectionContext,
    ) -> Result<Reply, RpcError> {
        if ctx.protocol_minor() < 71 {
            return Err(RpcError::new(
                navak_ipc::ErrorCode::UnsupportedVersion,
                "browser stop needs IPC 1.71",
            ));
        }
        if matches!(&call, Call::BrowserHostSync(_) | Call::BrowserPair(_))
            && ctx.protocol_minor() < navak_ipc::BROWSER_PAIR_MINOR
        {
            return Err(RpcError::new(
                navak_ipc::ErrorCode::UnsupportedVersion,
                "browser pairing needs IPC 1.81",
            ));
        }
        match call {
            Call::BrowserHostSync(request) if ctx.is_native_stop_host() => self
                .sync_with_tabs(request, &ctx)
                .await
                .map(Reply::BrowserHostSync),
            Call::BrowserPair(request) => self
                .decide_registered(request, &ctx)
                .map(Reply::BrowserPairs),
            Call::BrowserHostState(report) if ctx.is_native_stop_host() => self
                .host_state(ctx.id(), ctx.protocol_minor(), report, async move {
                    ctx.closed().await
                })
                .map(Reply::HostStop),
            Call::BrowserStatus if ctx.is_browser_stop_owner() => {
                Ok(Reply::BrowserStop(self.status(ctx.protocol_minor())))
            }
            Call::BrowserStop if ctx.is_browser_stop_owner() => {
                let mut changes = self.changes.subscribe();
                let (stopped, cohort) = {
                    let mut state = self.lock();
                    state.explicit_stop();
                    (
                        state.stopped,
                        state
                            .hosts
                            .iter()
                            .map(|(&id, host)| (id, host.challenge.clone()))
                            .collect::<Vec<_>>(),
                    )
                };
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                loop {
                    let (confirmed, pending) = self.lock().stop_receipts(&cohort);
                    if pending == 0 || tokio::time::Instant::now() >= deadline {
                        return Ok(Reply::BrowserStop(BrowserStopStatus {
                            stopped,
                            hosts: cohort.len(),
                            confirmed,
                            ports: None,
                        }));
                    }
                    let _ = tokio::time::timeout_at(deadline, changes.changed()).await;
                }
            }
            _ => Err(navak_ipc::roles::forbidden(call.method())),
        }
    }
}

#[cfg(test)]
mod capability_tests {
    use super::*;
    use tokio::sync::oneshot;

    fn report(family: Option<NativeBrowserFamily>) -> HostStopState {
        HostStopState {
            family,
            stopped: false,
            receipt: None,
        }
    }

    #[tokio::test]
    async fn reporting_details_keeps_the_existing_port_limit() {
        let service = BrowserStop::default();
        for id in 0..64 {
            service
                .host_state(
                    ConnectionId(id),
                    76,
                    report(Some(NativeBrowserFamily::Chromium)),
                    std::future::pending(),
                )
                .unwrap();
        }
        assert!(
            service
                .host_state(
                    ConnectionId(64),
                    76,
                    report(Some(NativeBrowserFamily::Firefox)),
                    std::future::pending()
                )
                .is_err()
        );
        let current = service.status(76);
        assert_eq!(current.hosts, 64);
        assert_eq!(current.ports.as_ref().unwrap().len(), 64);
        assert!(serde_json::to_vec(&current).unwrap().len() < 64 * 1024);
    }

    #[tokio::test]
    async fn port_snapshot_tracks_negotiation_confirmation_and_disconnect() {
        let service = BrowserStop::default();
        let (drop_old, old) = oneshot::channel::<()>();
        let (drop_chrome, chrome) = oneshot::channel::<()>();
        let (drop_firefox, firefox) = oneshot::channel::<()>();
        let (old_id, chrome_id, firefox_id) = (ConnectionId(1), ConnectionId(2), ConnectionId(3));
        assert!(
            service
                .host_state(
                    old_id,
                    75,
                    report(Some(NativeBrowserFamily::Firefox)),
                    std::future::pending()
                )
                .is_err()
        );
        assert_eq!(service.status(76).ports, Some(vec![]));
        service
            .host_state(old_id, 71, report(None), async move {
                let _ = old.await;
            })
            .unwrap();
        service
            .host_state(
                chrome_id,
                76,
                report(Some(NativeBrowserFamily::Chromium)),
                async move {
                    let _ = chrome.await;
                },
            )
            .unwrap();
        service
            .host_state(
                firefox_id,
                76,
                report(Some(NativeBrowserFamily::Firefox)),
                async move {
                    let _ = firefox.await;
                },
            )
            .unwrap();
        for minor in 71..=75 {
            let s = service.status(minor);
            assert_eq!(s.hosts, 3);
            assert_eq!(s.ports, None);
            assert!(serde_json::to_value(s).unwrap().get("ports").is_none());
        }
        let status = service.status(76);
        let ports = status.ports.unwrap();
        assert_eq!(
            ports.iter().map(|p| p.family).collect::<Vec<_>>(),
            [
                NativeBrowserFamily::Unknown,
                NativeBrowserFamily::Chromium,
                NativeBrowserFamily::Firefox
            ]
        );
        assert!(
            ports
                .iter()
                .all(|p| p.capabilities == [NativePortCapability::Stop])
        );
        assert!(
            service
                .host_state(
                    chrome_id,
                    76,
                    report(Some(NativeBrowserFamily::Firefox)),
                    std::future::pending()
                )
                .is_err()
        );
        let mut stopped = report(None);
        stopped.stopped = true;
        let challenge = service
            .host_state(chrome_id, 76, stopped.clone(), std::future::pending())
            .unwrap();
        stopped.receipt = challenge.stop;
        service
            .host_state(chrome_id, 76, stopped, std::future::pending())
            .unwrap();
        let status = service.status(76);
        assert!(status.stopped);
        assert_eq!(status.confirmed, 1);
        let mut changes = service.changes.subscribe();
        for (sender, count) in [(drop_chrome, 2), (drop_old, 1), (drop_firefox, 0)] {
            sender.send(()).unwrap();
            changes.changed().await.unwrap();
            let status = service.status(76);
            assert_eq!(status.hosts, count);
            assert_eq!(status.ports.unwrap().len(), count);
            assert_eq!(status.confirmed, 0);
        }
    }
}

//! Pairing is bound to the native pipe connection, one offer and two owner actions.
use std::time::{Duration, Instant};

use navak_ipc::{
    BrowserHostSync, BrowserHostSyncReply, BrowserPairPort, BrowserPairPorts, BrowserPairRequest,
    BrowserPairState, BrowserPairTicket, ConnectionId, NativeBrowserFamily, RpcError,
};
use uuid::Uuid;

use super::{BrowserStop, State};

const VALID_FOR: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug)]
pub(super) struct Pairing {
    pub(super) port: String,
    pub(super) view: BrowserPairState,
    deadline: Option<Instant>,
}

impl Pairing {
    fn new() -> Self {
        Self {
            port: Uuid::new_v4().to_string(),
            view: BrowserPairState::Available,
            deadline: None,
        }
    }

    pub(super) fn clear(&mut self) {
        self.view = BrowserPairState::Available;
        self.deadline = None;
    }

    pub(super) fn recovery_live(&self, ticket: &BrowserPairTicket, now: Instant) -> bool {
        self.deadline.is_some_and(|end| now < end)
            && matches!(&self.view, BrowserPairState::Recovering {ticket:shown,phase:navak_ipc::BrowserResumePhase::DesktopConfirmed} if shown==ticket)
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.clear();
        }
    }

    pub(super) fn start_recovery(&mut self, ticket: BrowserPairTicket, now: Instant) {
        self.view = BrowserPairState::Recovering {
            ticket,
            phase: navak_ipc::BrowserResumePhase::Offered,
        };
        self.deadline = Some(now + VALID_FOR);
    }

    fn offer(&mut self, ticket: BrowserPairTicket, now: Instant) {
        self.view = BrowserPairState::Offered {
            ticket,
            browser_confirmed: false,
        };
        self.deadline = Some(now + VALID_FOR);
    }
}

impl State {
    pub(super) fn latch_stop(&mut self) {
        if !self.stopped {
            self.explicit_stop();
        }
    }

    pub(super) fn ticket(&self) -> BrowserPairTicket {
        loop {
            // Generate the comparison code separately from the public offer identifier.
            let random = Uuid::new_v4().into_bytes();
            let value = u32::from_le_bytes([random[0], random[1], random[2], random[3]]);
            let code = format!("{:08}", value % 100_000_000);
            let in_use = self.hosts.values().filter_map(|host| host.pairing.as_ref()).any(|pair| {
                matches!(&pair.view, BrowserPairState::Offered { ticket, .. } | BrowserPairState::Recovering { ticket, .. } if ticket.code == code)
            });
            if !in_use {
                return BrowserPairTicket {
                    id: Uuid::new_v4().to_string(),
                    code,
                };
            }
        }
    }

    fn next_peer(
        &self,
        id: ConnectionId,
        confirmed: Option<&BrowserPairTicket>,
        now: Instant,
    ) -> Result<Pairing, RpcError> {
        let host = self.hosts.get(&id).ok_or_else(retired)?;
        let mut pair = match &host.pairing {
            Some(existing) => existing.clone(),
            None => {
                let mut initial = Pairing::new();
                if !self.stopped && !host.held {
                    initial.offer(self.ticket(), now);
                }
                initial
            }
        };
        pair.expire(now);
        if let BrowserPairState::Offered {
            ticket,
            browser_confirmed,
        } = &mut pair.view
            && confirmed == Some(ticket)
        {
            *browser_confirmed = true;
        }
        Ok(pair)
    }

    fn sync_pair_state(
        &mut self,
        id: ConnectionId,
        confirm: Option<&BrowserPairTicket>,
        recovery: Option<&navak_ipc::BrowserHostRecovery>,
        local_stopped: bool,
        tabs_capable: bool,
        now: Instant,
    ) -> Result<BrowserHostSyncReply, RpcError> {
        let mut next = self.next_peer(id, confirm, now)?;
        if let Some(recovery) = recovery {
            self.update_recovery(id, &mut next, recovery, local_stopped, now);
        }
        next.expire(Instant::now());
        let stopped = self.stopped;
        let host = self.hosts.get_mut(&id).ok_or_else(retired)?;
        let pairing = next.view.clone();
        let grant = match &pairing {
            BrowserPairState::Paired { grant } if !host.held && !stopped && tabs_capable => {
                Some(grant.as_str())
            }
            _ => None,
        };
        host.tabs.negotiate(grant);
        host.pairing = Some(next);
        let held = stopped || host.held;
        host.issued |= held;
        Ok(BrowserHostSyncReply {
            control: navak_ipc::HostStopPoll {
                stop: (held && !host.confirmed).then(|| host.challenge.clone()),
            },
            pairing,
            tab_command: None,
        })
    }

    fn prepare_change(
        &mut self,
        request: BrowserPairRequest,
        now: Instant,
    ) -> Result<Option<(ConnectionId, Pairing)>, RpcError> {
        for host in self.hosts.values_mut() {
            if let Some(pair) = &mut host.pairing {
                pair.expire(now);
            }
        }
        let port = match &request {
            BrowserPairRequest::List => return Ok(None),
            BrowserPairRequest::Offer { port }
            | BrowserPairRequest::Resume { port, .. }
            | BrowserPairRequest::Confirm { port, .. }
            | BrowserPairRequest::Decline { port, .. }
            | BrowserPairRequest::Revoke { port, .. } => port,
        };
        let (id, mut next) = self
            .hosts
            .iter()
            .find_map(|(id, host)| {
                host.pairing
                    .as_ref()
                    .filter(|p| p.port == *port)
                    .map(|p| (*id, p.clone()))
            })
            .ok_or_else(retired)?;
        let held = self.hosts[&id].held;
        match (&next.view, request) {
            (
                BrowserPairState::Recovering {
                    ticket,
                    phase: navak_ipc::BrowserResumePhase::PopupConfirmed,
                },
                BrowserPairRequest::Resume { ticket: shown, .. },
            ) if held && !self.legacy_holds_stop() && *ticket == shown => {
                next.view = BrowserPairState::Recovering {
                    ticket: shown,
                    phase: navak_ipc::BrowserResumePhase::DesktopConfirmed,
                };
            }
            (
                BrowserPairState::Recovering { ticket, .. },
                BrowserPairRequest::Decline { ticket: shown, .. },
            ) if *ticket == shown => next.clear(),
            (BrowserPairState::Available, BrowserPairRequest::Offer { .. })
                if !self.stopped && !held =>
            {
                next.offer(self.ticket(), now);
            }
            (
                BrowserPairState::Offered {
                    ticket,
                    browser_confirmed: true,
                },
                BrowserPairRequest::Confirm { ticket: shown, .. },
            ) if !self.stopped && !held && ticket == &shown => {
                next.view = BrowserPairState::Paired { grant: shown.id };
                next.deadline = None;
            }
            (
                BrowserPairState::Offered { ticket, .. },
                BrowserPairRequest::Decline { ticket: shown, .. },
            ) if ticket == &shown => next.clear(),
            (
                BrowserPairState::Paired { grant },
                BrowserPairRequest::Revoke { grant: shown, .. },
            ) if grant == &shown => next.clear(),
            _ => return Err(RpcError::conflict("browser offer changed")),
        }
        Ok(Some((id, next)))
    }

    fn registered_pairs(
        &mut self,
        registered: impl Fn(&super::Host) -> bool,
    ) -> Vec<(NativeBrowserFamily, &mut Pairing)> {
        let mut ports = self
            .hosts
            .values_mut()
            .filter(|host| registered(host))
            .filter_map(|host| Some((host.family, host.pairing.as_mut()?)))
            .collect::<Vec<_>>();
        ports.sort_by(|(_, left), (_, right)| left.port.cmp(&right.port));
        ports
    }
}

fn snapshot(
    stopped: bool,
    ports: Vec<(NativeBrowserFamily, &mut Pairing)>,
    now: Instant,
) -> BrowserPairPorts {
    let browser_ports = ports
        .into_iter()
        .map(|(family, pair)| {
            pair.expire(now);
            BrowserPairPort {
                port: pair.port.clone(),
                family,
                pairing: pair.view.clone(),
            }
        })
        .collect();
    BrowserPairPorts {
        stopped,
        browser_ports,
    }
}

fn retired() -> RpcError {
    RpcError::conflict("browser connection retired")
}

fn store_decision(host: &mut super::Host, next: Pairing, now: Instant) -> Result<(), RpcError> {
    if let Some(previous) = &mut host.pairing
        && previous.deadline.is_some_and(|until| now >= until)
    {
        previous.clear();
        return Err(RpcError::conflict("browser offer expired"));
    }
    if !matches!(&next.view, BrowserPairState::Paired { .. }) {
        host.tabs.negotiate(None);
    }
    if !matches!(
        &next.view,
        BrowserPairState::Recovering {
            phase: navak_ipc::BrowserResumePhase::DesktopConfirmed,
            ..
        }
    ) {
        host.resume_owner = None;
    }
    host.pairing = Some(next);
    Ok(())
}

impl BrowserStop {
    pub(super) fn sync_registered(
        &self,
        request: BrowserHostSync,
        ctx: &navak_ipc::ConnectionContext,
    ) -> Result<BrowserHostSyncReply, RpcError> {
        if request.stop.family != Some(NativeBrowserFamily::Chromium) {
            return Err(RpcError::bad_request(
                "this native port has no pairing support",
            ));
        }
        let connection = ctx.clone();
        let id = ctx.id();
        let local_stopped = request.stop.stopped;
        let sequence = request.recovery.as_ref().map(|r| r.stop_sequence);
        self.report_state(
            id,
            ctx.protocol_minor(),
            request.stop,
            sequence,
            async move { connection.closed().await },
        )?;
        let mut state = self.lock();
        ctx.if_registered_native_host(|| {
            let answer = state.sync_pair_state(
                id,
                request.confirm.as_ref(),
                request.recovery.as_ref(),
                local_stopped,
                request.tabs_capable,
                Instant::now(),
            )?;
            state
                .hosts
                .get_mut(&id)
                .ok_or_else(retired)?
                .native_connection
                .get_or_insert_with(|| ctx.clone());
            Ok(answer)
        })
        .ok_or_else(retired)?
    }

    pub(super) fn decide_registered(
        &self,
        request: BrowserPairRequest,
        ctx: &navak_ipc::ConnectionContext,
    ) -> Result<BrowserPairPorts, RpcError> {
        let refused = || navak_ipc::roles::forbidden("browser.pair");
        let pid = ctx.desktop_pid().ok_or_else(refused)?;
        let resume = matches!(&request, BrowserPairRequest::Resume { .. });
        if resume && ctx.protocol_minor() < navak_ipc::BROWSER_RESUME_MINOR {
            return Err(RpcError::new(
                navak_ipc::ErrorCode::UnsupportedVersion,
                "browser recovery needs IPC 1.83",
            ));
        }
        let mut state = self.lock();
        if let Some((id, next)) = state.prepare_change(request, Instant::now())? {
            let host = state.hosts.get_mut(&id).ok_or_else(retired)?;
            let peer = host.native_connection.clone().ok_or_else(retired)?;
            // No other domain lock is taken under either connection's registration.
            peer.if_registered_native_host(|| {
                ctx.if_registered_desktop(pid, || {
                    if !peer.is_native_stop_host() {
                        return Err(retired());
                    }
                    store_decision(host, next, Instant::now())?;
                    if resume {
                        host.resume_owner = Some((ctx.clone(), pid));
                    }
                    Ok(())
                })
            })
            .flatten()
            .ok_or_else(retired)??;
        }
        // Check native registrations under the domain lock, before taking the desktop guard.
        let stopped = state.stopped;
        let ports = state.registered_pairs(|host| {
            host.native_connection
                .as_ref()
                .and_then(|peer| peer.if_registered_native_host(|| ()))
                .is_some()
        });
        // Sample time after both kinds of registration check have finished.
        ctx.if_registered_desktop(pid, || {
            snapshot(stopped, ports, Instant::now()).for_minor(ctx.protocol_minor())
        })
        .ok_or_else(refused)
    }
}

#[cfg(test)]
impl State {
    fn snapshot(&mut self) -> BrowserPairPorts {
        snapshot(
            self.stopped,
            self.registered_pairs(|_| true),
            Instant::now(),
        )
    }

    pub(super) fn peer_decision(
        &mut self,
        request: BrowserPairRequest,
        now: Instant,
    ) -> Result<BrowserPairPorts, RpcError> {
        if let Some((id, next)) = self.prepare_change(request, now)? {
            store_decision(self.hosts.get_mut(&id).ok_or_else(retired)?, next, now)?;
        }
        Ok(self.snapshot())
    }
}

#[cfg(test)]
impl BrowserStop {
    fn decide(&self, request: BrowserPairRequest) -> Result<BrowserPairPorts, RpcError> {
        self.lock().peer_decision(request, Instant::now())
    }
    pub(super) fn sync_pair(
        &self,
        id: ConnectionId,
        minor: u32,
        request: BrowserHostSync,
        closed: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Result<BrowserHostSyncReply, RpcError> {
        let local_stopped = request.stop.stopped;
        self.report_state(
            id,
            minor,
            request.stop,
            request.recovery.as_ref().map(|r| r.stop_sequence),
            closed,
        )?;
        self.lock().sync_pair_state(
            id,
            request.confirm.as_ref(),
            request.recovery.as_ref(),
            local_stopped,
            request.tabs_capable,
            Instant::now(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_ipc::{BrowserPairTicket, HostStopState};

    fn request(confirm: Option<BrowserPairTicket>) -> BrowserHostSync {
        BrowserHostSync {
            stop: HostStopState {
                family: Some(NativeBrowserFamily::Chromium),
                stopped: false,
                receipt: None,
            },
            confirm,
            tabs_capable: false,
            recovery: None,
            tab_event: None,
        }
    }

    fn poll(service: &BrowserStop, id: u64, ticket: Option<BrowserPairTicket>) -> BrowserPairState {
        service
            .sync_pair(
                ConnectionId(id),
                81,
                request(ticket),
                std::future::pending(),
            )
            .unwrap()
            .pairing
    }

    fn offer(state: &BrowserPairState) -> BrowserPairTicket {
        match state {
            BrowserPairState::Offered { ticket, .. } => ticket.clone(),
            other => panic!("expected a live offer, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn both_decisions_belong_to_one_current_port_and_offer() {
        let service = BrowserStop::default();
        let first = offer(&poll(&service, 1, None));
        let other = offer(&poll(&service, 2, None));
        assert!(
            service
                .status(80)
                .ports
                .unwrap()
                .iter()
                .all(|p| p.capabilities == [navak_ipc::NativePortCapability::Stop])
        );
        assert!(service.status(81).ports.unwrap().iter().all(|p| {
            p.capabilities
                .contains(&navak_ipc::NativePortCapability::Pairing)
        }));
        assert_ne!(first.code, other.code);
        let page = service.decide(BrowserPairRequest::List).unwrap();
        let port = page
            .browser_ports
            .iter()
            .find(|p| offer(&p.pairing) == first)
            .unwrap()
            .port
            .clone();
        let confirm = BrowserPairRequest::Confirm {
            port: port.clone(),
            ticket: first.clone(),
        };
        assert!(service.decide(confirm.clone()).is_err());
        assert!(matches!(
            poll(&service, 1, Some(other)),
            BrowserPairState::Offered {
                browser_confirmed: false,
                ..
            }
        ));
        assert!(matches!(
            poll(&service, 1, Some(first.clone())),
            BrowserPairState::Offered {
                browser_confirmed: true,
                ..
            }
        ));
        service.decide(confirm.clone()).unwrap();
        assert_eq!(
            poll(&service, 1, None),
            BrowserPairState::Paired {
                grant: first.id.clone()
            }
        );
        assert!(service.decide(confirm.clone()).is_err());
        service
            .decide(BrowserPairRequest::Revoke {
                port: port.clone(),
                grant: first.id.clone(),
            })
            .unwrap();
        service
            .decide(BrowserPairRequest::Offer { port: port.clone() })
            .unwrap();
        let next = offer(&poll(&service, 1, Some(first.clone())));
        assert_ne!(next.id, first.id);
        assert!(service.decide(confirm).is_err());
        assert!(
            service
                .decide(BrowserPairRequest::Revoke {
                    port,
                    grant: first.id
                })
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_list_omits_retired_registrations_and_expires_codes_at_read_time() {
        let service = BrowserStop::default();
        for id in 1..=3 {
            poll(&service, id, None);
        }
        let mut state = service.lock();
        let [expired_port, retired_port, live_port] = [1, 2, 3].map(|id| {
            state.hosts[&ConnectionId(id)]
                .pairing
                .as_ref()
                .unwrap()
                .port
                .clone()
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        state
            .hosts
            .get_mut(&ConnectionId(1))
            .unwrap()
            .pairing
            .as_mut()
            .unwrap()
            .deadline = Some(deadline);
        // EOF cleanup can still be waiting for this same domain lock.
        let stopped = state.stopped;
        let ports =
            state.registered_pairs(|host| host.pairing.as_ref().unwrap().port != retired_port);
        let page = snapshot(stopped, ports, deadline);
        assert_eq!(page.browser_ports.len(), 2);
        assert!(
            page.browser_ports.iter().any(
                |port| port.port == expired_port && port.pairing == BrowserPairState::Available
            )
        );
        assert!(page.browser_ports.iter().any(|port| port.port == live_port
            && matches!(port.pairing, BrowserPairState::Offered { .. })));
    }

    #[tokio::test]
    async fn waiting_for_an_owner_registration_cannot_extend_an_offer_deadline() {
        let service = BrowserStop::default();
        let current = offer(&poll(&service, 4, None));
        let _ = poll(&service, 4, Some(current.clone()));
        let mut state = service.lock();
        let port = state.snapshot().browser_ports[0].port.clone();
        let until = state.hosts[&ConnectionId(4)]
            .pairing
            .as_ref()
            .unwrap()
            .deadline
            .unwrap();
        let change = state
            .prepare_change(
                BrowserPairRequest::Confirm {
                    port,
                    ticket: current,
                },
                until - Duration::from_secs(1),
            )
            .unwrap()
            .unwrap();
        let target = state.hosts.get_mut(&change.0).unwrap();
        assert!(store_decision(target, change.1, until).is_err());
        assert_eq!(
            state.snapshot().browser_ports[0].pairing,
            BrowserPairState::Available
        );
    }

    #[tokio::test]
    async fn expiry_and_stop_retire_both_sides_without_losing_the_stop_receipt() {
        let service = BrowserStop::default();
        let initial = offer(&poll(&service, 7, None));
        poll(&service, 7, Some(initial.clone()));
        let port = service
            .decide(BrowserPairRequest::List)
            .unwrap()
            .browser_ports[0]
            .port
            .clone();
        let expired = service
            .lock()
            .peer_decision(BrowserPairRequest::List, Instant::now() + VALID_FOR)
            .unwrap();
        assert_eq!(
            expired.browser_ports[0].pairing,
            BrowserPairState::Available
        );
        assert!(
            service
                .decide(BrowserPairRequest::Confirm {
                    port: port.clone(),
                    ticket: initial
                })
                .is_err()
        );
        service
            .decide(BrowserPairRequest::Offer { port: port.clone() })
            .unwrap();
        let current = offer(&poll(&service, 7, None));
        poll(&service, 7, Some(current.clone()));
        service
            .decide(BrowserPairRequest::Confirm {
                port: port.clone(),
                ticket: current,
            })
            .unwrap();
        let mut stop = request(None);
        stop.stop.stopped = true;
        let answer = service
            .sync_pair(ConnectionId(7), 81, stop, std::future::pending())
            .unwrap();
        assert!(answer.control.stop.is_some());
        assert_eq!(answer.pairing, BrowserPairState::Available);
        assert!(service.decide(BrowserPairRequest::Offer { port }).is_err());
    }

    #[tokio::test]
    async fn retiring_the_native_connection_removes_its_offer_from_the_window() {
        let service = BrowserStop::default();
        let (quit, end) = tokio::sync::oneshot::channel::<()>();
        let initial = service
            .sync_pair(ConnectionId(1), 81, request(None), async move {
                let _ = end.await;
            })
            .unwrap();
        let ticket = offer(&initial.pairing);
        let port = service
            .decide(BrowserPairRequest::List)
            .unwrap()
            .browser_ports[0]
            .port
            .clone();
        let mut changed = service.changes.subscribe();
        quit.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), changed.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(
            service
                .decide(BrowserPairRequest::List)
                .unwrap()
                .browser_ports
                .is_empty()
        );
        poll(&service, 2, None);
        assert!(
            service
                .decide(BrowserPairRequest::Confirm { port, ticket })
                .is_err()
        );
    }
}

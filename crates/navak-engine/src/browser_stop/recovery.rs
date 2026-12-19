//! Recovery always creates a fresh grant for one stopped port.
use super::pairing::Pairing;
use super::{Host, State};
use navak_ipc::{
    BrowserHostRecovery, BrowserPairState, BrowserPairTicket, BrowserResumeDecision,
    BrowserResumePhase, ConnectionId, RpcError,
};
use std::time::Instant;

impl Host {
    fn reset_stop_receipt(&mut self) {
        self.challenge = uuid::Uuid::new_v4().to_string();
        self.issued = false;
        self.confirmed = false;
    }
}

impl State {
    pub(super) fn stop_receipts(&self, cohort: &[(ConnectionId, String)]) -> (usize, usize) {
        let current = cohort
            .iter()
            .filter_map(|(id, issued)| self.hosts.get(id).filter(|h| &h.challenge == issued));
        (
            current.clone().filter(|host| host.confirmed).count(),
            current.filter(|host| !host.confirmed).count(),
        )
    }

    pub(super) fn explicit_stop(&mut self) {
        self.stopped = true;
        for host in self.hosts.values_mut() {
            host.tabs.stop();
            if let Some(pair) = &mut host.pairing {
                pair.clear();
            }
            // Older ports acknowledge the idempotent latch. A recovery-capable
            // port also needs a new receipt to invalidate decisions from the old Stop.
            if host.stop_sequence.is_some() {
                host.reset_stop_receipt();
            }
            host.held = true;
            host.resume_owner = None;
        }
    }

    pub(super) fn observe_stop(
        &mut self,
        id: ConnectionId,
        sequence: Option<u64>,
        stopped: bool,
    ) -> Result<(), RpcError> {
        if let Some(host) = self.hosts.get(&id) {
            let previous = host.stop_sequence;
            if previous.is_some() != sequence.is_some() || sequence < previous {
                if stopped && previous.is_some() != sequence.is_some() {
                    self.explicit_stop();
                }
                return Err(RpcError::conflict("browser stop sequence changed"));
            }
            if sequence > previous {
                self.explicit_stop();
                if !stopped {
                    return Err(RpcError::conflict("missing browser Stop"));
                }
                if let Some(host) = self.hosts.get_mut(&id) {
                    host.stop_sequence = sequence;
                }
            } else if stopped && !host.held {
                self.latch_stop();
            }
        } else if stopped || (self.stopped && sequence.is_none()) {
            // A saved Stop on a new connection is protective, even after a recovery elsewhere.
            self.explicit_stop();
        }
        Ok(())
    }

    pub(super) fn legacy_holds_stop(&self) -> bool {
        self.hosts
            .values()
            .any(|host| host.held && host.stop_sequence.is_none())
    }

    /// Called under the checked native registration and the domain lock.
    pub(super) fn update_recovery(
        &mut self,
        id: ConnectionId,
        pair: &mut Pairing,
        report: &BrowserHostRecovery,
        local_stopped: bool,
        now: Instant,
    ) {
        let blocked = self.legacy_holds_stop();
        let Some(host) = self.hosts.get(&id) else {
            return;
        };
        if !host.held || host.stop_sequence != Some(report.stop_sequence) {
            return;
        }
        let confirmed = host.confirmed;
        let consent = host.resume_owner.clone();
        let native = host.native_connection.clone();
        if !blocked
            && confirmed
            && let Some(BrowserResumeDecision::Applied { ticket }) = &report.decision
            && !local_stopped
            && matches!(&pair.view, BrowserPairState::Recovering { ticket: current, phase: BrowserResumePhase::DesktopConfirmed } if current == ticket)
            && let Some((desktop, pid)) = consent
            && let Some(native) = native
            && native.id() == id
            && desktop
                .if_registered_desktop(pid, || {
                    self.commit_recovery(id, pair, ticket, Instant::now, || {
                        native.is_native_stop_host()
                    })
                })
                .unwrap_or(false)
        {
            return;
        }
        if blocked || !confirmed || !local_stopped {
            pair.clear();
            pair.view = BrowserPairState::Suspended {
                legacy_port: blocked,
            };
            let Some(host) = self.hosts.get_mut(&id) else {
                return;
            };
            host.resume_owner = None;
            if host.confirmed && !local_stopped {
                // The popup may have persisted a gesture which lost a race with expiry or Stop.
                host.reset_stop_receipt();
            }
            return;
        }
        if !matches!(pair.view, BrowserPairState::Recovering { .. }) {
            pair.start_recovery(self.ticket(), now);
            if let Some(host) = self.hosts.get_mut(&id) {
                host.resume_owner = None;
            }
        }
        if let BrowserPairState::Recovering { ticket, phase } = &mut pair.view
            && *phase == BrowserResumePhase::Offered
            && matches!(&report.decision, Some(BrowserResumeDecision::Confirm { ticket: shown }) if shown==ticket)
        {
            *phase = BrowserResumePhase::PopupConfirmed;
        }
    }

    fn commit_recovery(
        &mut self,
        id: ConnectionId,
        pair: &mut Pairing,
        ticket: &BrowserPairTicket,
        now: impl FnOnce() -> Instant,
        native_live: impl FnOnce() -> bool,
    ) -> bool {
        if self.legacy_holds_stop() {
            return false;
        }
        let Some(host) = self.hosts.get_mut(&id) else {
            return false;
        };
        if !host.held || !host.confirmed || !native_live() {
            return false;
        }
        let checked_at = now();
        if !pair.recovery_live(ticket, checked_at)
            || !host
                .pairing
                .as_ref()
                .is_some_and(|current| current.recovery_live(ticket, checked_at))
        {
            return false;
        }
        pair.clear();
        pair.view = BrowserPairState::Paired {
            grant: ticket.id.clone(),
        };
        host.pairing = Some(pair.clone());
        host.held = false;
        host.resume_owner = None;
        host.reset_stop_receipt();
        self.stopped = false;
        true
    }
}

#[cfg(test)]
mod tests;

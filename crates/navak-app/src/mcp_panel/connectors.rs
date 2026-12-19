//! The owner's sign-in drawer. Status reads can never open a browser.
#[cfg(test)]
mod tests;
mod view;
pub(crate) use view::{EN, RU, Words};
pub(super) use view::{button, render};

use navak_ipc::{Connector, ConnectorPhase as Phase, ConnectorStatus, SecretValue};

use super::McpPanel;
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Read,
    Configure,
    Start,
    Cancel,
}

#[derive(Debug, Default)]
pub(super) struct Catalog {
    pub(super) open: bool,
    selected: Connector,
    fields: Option<[gpui_kit::Entity<gpui_kit::component::input::InputState>; 2]>,
    status: Option<ConnectorStatus>,
    pending: Option<(RequestId, Operation)>,
    address: Option<SecretValue>,
    open_once: bool,
    failed: bool,
    next_read: i64,
}

fn waiting(phase: Phase) -> bool {
    matches!(phase, Phase::Preparing | Phase::Waiting | Phase::Finishing)
}

fn trusted_address(entry: Connector, value: &SecretValue) -> bool {
    let Ok(address) = reqwest::Url::parse(value.expose()) else {
        return false;
    };
    let (host, path) = match entry {
        Connector::Linear => ("mcp.linear.app", "/authorize"),
        Connector::Slack => ("slack.com", "/oauth/v2_user/authorize"),
    };
    address.scheme() == "https"
        && address.host_str() == Some(host)
        && address.username().is_empty()
        && address.password().is_none()
        && address.port().is_none()
        && address.path() == path
        && address.fragment().is_none()
}

impl McpPanel {
    pub(crate) fn connectors_open(&self) -> bool {
        self.connectors.open
    }

    pub(crate) fn visible_connection_status(&self) -> Option<Phase> {
        self.connectors.status.as_ref().map(|state| state.phase)
    }

    pub(crate) fn open_connectors(&mut self) -> Option<PanelRequest> {
        if !self.visible || self.connectors.open {
            return None;
        }
        self.connectors.open = true;
        self.read_connector()
    }

    pub(crate) fn close_connectors(&mut self) {
        self.connectors = Catalog::default();
    }

    fn connector_request(&mut self, op: PanelOp, kind: Operation) -> PanelRequest {
        let ask = self.request(op);
        self.connectors.pending = Some((ask.request, kind));
        self.connectors.failed = false;
        ask
    }

    fn select_connector(&mut self, selected: Connector) -> Option<PanelRequest> {
        self.connectors = Catalog {
            open: true,
            selected,
            ..Default::default()
        };
        self.read_connector()
    }

    fn read_connector(&mut self) -> Option<PanelRequest> {
        (self.connectors.open && self.connectors.pending.is_none()).then(|| {
            self.connector_request(
                PanelOp::ConnectorStatus(self.connectors.selected),
                Operation::Read,
            )
        })
    }

    pub(crate) fn poll_connector(&mut self, now: i64) -> Option<PanelRequest> {
        let state = &self.connectors;
        if state.failed
            || now < state.next_read
            || !state.status.as_ref().is_some_and(|s| waiting(s.phase))
        {
            return None;
        }
        self.read_connector()
    }

    fn start_connector(&mut self) -> Option<PanelRequest> {
        let state = &self.connectors;
        if !state.open
            || state.pending.is_some()
            || state.failed
            || !state.status.as_ref().is_some_and(|s| {
                matches!(
                    s.phase,
                    Phase::Idle
                        | Phase::Cancelled
                        | Phase::Expired
                        | Phase::Denied
                        | Phase::Failed
                        | Phase::Saved
                        | Phase::LoginRequired
                )
            })
        {
            return None;
        }
        Some(self.connector_request(
            PanelOp::ConnectorStart(self.connectors.selected),
            Operation::Start,
        ))
    }

    fn configure_slack(&mut self, app: navak_ipc::SlackApplication) -> Option<PanelRequest> {
        let state = &self.connectors;
        if !state.open
            || state.selected != Connector::Slack
            || state.failed
            || state.pending.is_some()
            || !state
                .status
                .as_ref()
                .is_some_and(|s| !waiting(s.phase) && s.phase != Phase::Connected)
        {
            return None;
        }
        Some(self.connector_request(PanelOp::ConfigureSlack(app), Operation::Configure))
    }

    fn cancel_connector(&mut self) -> Option<PanelRequest> {
        let state = &self.connectors;
        let current = state.status.as_ref()?;
        if !state.open
            || !matches!(current.phase, Phase::Waiting | Phase::Preparing)
            || state
                .pending
                .is_some_and(|(_, kind)| kind != Operation::Read)
        {
            return None;
        }
        let attempt = current.attempt.clone()?;
        self.connectors.address = None;
        self.connectors.open_once = false;
        Some(self.connector_request(
            PanelOp::ConnectorCancel(self.connectors.selected, attempt),
            Operation::Cancel,
        ))
    }

    pub(super) fn accept_connector_reply(
        &mut self,
        request: RequestId,
        reply: &Result<PanelReply, ActionError>,
        now: i64,
    ) -> bool {
        let state = &mut self.connectors;
        let Some((expected, kind)) = state.pending else {
            return false;
        };
        if !state.open || request != expected {
            return false;
        }
        state.pending = None;
        state.next_read = now.saturating_add(2000);
        let status = match (kind, reply) {
            (Operation::Start, Ok(PanelReply::ConnectorStarted(started))) => {
                state.address = started
                    .authorization_url
                    .as_ref()
                    .filter(|address| {
                        started.state.phase == Phase::Waiting
                            && started.state.attempt.is_some()
                            && trusted_address(state.selected, address)
                    })
                    .cloned();
                state.open_once = state.address.is_some();
                &started.state
            }
            (
                Operation::Configure | Operation::Read | Operation::Cancel,
                Ok(PanelReply::ConnectorStatus(status)),
            ) => {
                if status.phase != Phase::Waiting
                    || state.status.as_ref().and_then(|s| s.attempt.as_ref())
                        != status.attempt.as_ref()
                {
                    state.address = None;
                    state.open_once = false;
                }
                status
            }
            _ => {
                state.address = None;
                state.open_once = false;
                state.failed = true;
                return true;
            }
        };
        state.status = Some(status.clone());
        true
    }

    pub(crate) fn requested_login_address(
        &mut self,
        initiating_window_active: bool,
    ) -> Option<&str> {
        if std::mem::take(&mut self.connectors.open_once) && initiating_window_active {
            return self.connectors.address.as_ref().map(SecretValue::expose);
        }
        None
    }
}

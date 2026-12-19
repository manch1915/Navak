//! The devices window owns only the browser ports and offers in its last observed snapshot.
use gpui_kit::Context;
use navak_ipc::{
    BrowserPairPorts, BrowserPairRequest as Request, BrowserPairState, BrowserPairTicket,
};

use super::Page;
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId, TailRefusal};

pub(super) const FIRST: u64 = (super::theme_peer::FIRST + super::super::plugins::REQUESTS) / 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Open,
    Back,
    Refresh,
    Change(u64, Request),
}

impl Choice {
    pub(super) fn same_control(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Change(_, first), Self::Change(_, second)) => first == second,
            _ => self == other,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Problem {
    Incompatible,
    Offline,
    Refused,
}

#[derive(Default)]
pub(super) struct Browsers {
    pub(super) open: bool,
    pub(super) state: Option<BrowserPairPorts>,
    pub(super) problem: Option<Problem>,
    pub(super) revision: u64,
    seq: u64,
    pending: Option<(RequestId, Request)>,
    abandoned: bool,
}

pub(super) fn comparison(ticket: &BrowserPairTicket) -> Option<String> {
    let code = &ticket.code;
    (!ticket.id.is_empty() && code.len() == 8 && code.bytes().all(|c| c.is_ascii_digit()))
        .then(|| format!("{} {}", &code[..4], &code[4..]))
}

impl Browsers {
    pub(super) fn actions(&self) -> Vec<Choice> {
        let mut choices = vec![Choice::Back];
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, op)| *op != Request::List)
        {
            return choices;
        }
        choices.push(Choice::Refresh);
        let Some(state) = &self.state else {
            return choices;
        };
        for port in &state.browser_ports {
            let mut add = |request| choices.push(Choice::Change(self.revision, request));
            match &port.pairing {
                BrowserPairState::Available if !state.stopped => {
                    add(Request::Offer {
                        port: port.port.clone(),
                    });
                }
                BrowserPairState::Offered {
                    ticket,
                    browser_confirmed,
                } => {
                    add(Request::Decline {
                        port: port.port.clone(),
                        ticket: ticket.clone(),
                    });
                    if !state.stopped && *browser_confirmed && comparison(ticket).is_some() {
                        add(Request::Confirm {
                            port: port.port.clone(),
                            ticket: ticket.clone(),
                        });
                    }
                }
                BrowserPairState::Paired { grant } => {
                    add(Request::Revoke {
                        port: port.port.clone(),
                        grant: grant.clone(),
                    });
                }
                BrowserPairState::Recovering {
                    ticket,
                    phase: navak_ipc::BrowserResumePhase::PopupConfirmed,
                } if comparison(ticket).is_some() => {
                    add(Request::Resume {
                        port: port.port.clone(),
                        ticket: ticket.clone(),
                    });
                }
                BrowserPairState::Available
                | BrowserPairState::Suspended { .. }
                | BrowserPairState::Recovering { .. } => {}
            }
        }
        choices
    }

    fn send(&mut self, request: Request, cx: &mut Context<Page>) {
        self.seq += 1;
        let id = RequestId(FIRST + self.seq);
        self.pending = Some((id, request.clone()));
        cx.emit(PanelRequest {
            request: id,
            op: PanelOp::BrowserPair(request),
        });
        cx.notify();
    }

    pub(super) fn poll(&mut self, cx: &mut Context<Page>) {
        if self.open && self.pending.is_none() && self.problem != Some(Problem::Incompatible) {
            self.send(Request::List, cx);
        }
    }

    pub(super) fn leave(&mut self) {
        self.open = false;
        self.state = None;
        self.problem = None;
        self.revision += 1;
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, op)| *op == Request::List)
        {
            self.pending = None;
        }
        self.abandoned = self.pending.is_some();
    }

    pub(super) fn activate(&mut self, choice: Choice, cx: &mut Context<Page>) {
        match choice {
            Choice::Open => {
                self.open = true;
                self.poll(cx);
            }
            Choice::Back => self.leave(),
            Choice::Refresh if self.pending.is_none() => self.send(Request::List, cx),
            Choice::Change(_, request) => self.send(request, cx),
            Choice::Refresh => {}
        }
        cx.notify();
    }

    pub(super) fn answer(
        &mut self,
        id: RequestId,
        reply: Result<PanelReply, ActionError>,
        cx: &mut Context<Page>,
    ) {
        if self
            .pending
            .as_ref()
            .is_none_or(|(expected, _)| *expected != id)
        {
            return;
        }
        let Some((_, request)) = self.pending.take() else {
            return;
        };
        if std::mem::take(&mut self.abandoned) || !self.open {
            self.poll(cx);
            return;
        }
        let (state, problem) = match reply {
            Ok(PanelReply::BrowserPairs(ports)) => (Some(ports), None),
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::Unsupported,
                ..
            }) => (None, Some(Problem::Incompatible)),
            _ if request == Request::List => (None, Some(Problem::Offline)),
            _ => (None, Some(Problem::Refused)),
        };
        if self.state != state {
            self.revision += 1;
        }
        self.state = state;
        self.problem = problem;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_ipc::{BrowserPairPort, NativeBrowserFamily};

    #[test]
    fn a_missing_or_malformed_comparison_cannot_be_confirmed() {
        for (id, code) in [
            ("", "01234567"),
            ("id", "0123456"),
            ("id", "0123a567"),
            ("id", "٠١٢٣٤٥٦٧"),
        ] {
            let ticket = BrowserPairTicket {
                id: id.into(),
                code: code.into(),
            };
            assert!(comparison(&ticket).is_none());
            let page = Browsers {
                open: true,
                state: Some(BrowserPairPorts {
                    stopped: false,
                    browser_ports: vec![BrowserPairPort {
                        port: "port".into(),
                        family: NativeBrowserFamily::Chromium,
                        pairing: BrowserPairState::Offered {
                            ticket,
                            browser_confirmed: true,
                        },
                    }],
                }),
                ..Default::default()
            };
            assert!(
                page.actions()
                    .iter()
                    .all(|a| !matches!(a, Choice::Change(_, Request::Confirm { .. })))
            );
        }
    }
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    use navak_ipc::{BrowserPairPort, BrowserResumePhase, NativeBrowserFamily};
    #[test]
    fn resume_action_binds_the_valid_code_and_popup_confirmation() {
        for (phase, code, allowed) in [
            (BrowserResumePhase::Offered, "01234567", false),
            (BrowserResumePhase::DesktopConfirmed, "01234567", false),
            (BrowserResumePhase::PopupConfirmed, "123", false),
            (BrowserResumePhase::PopupConfirmed, "01234567", true),
        ] {
            let ticket = BrowserPairTicket {
                id: "fresh".into(),
                code: code.into(),
            };
            let page = Browsers {
                open: true,
                state: Some(BrowserPairPorts {
                    stopped: true,
                    browser_ports: vec![BrowserPairPort {
                        port: "port".into(),
                        family: NativeBrowserFamily::Chromium,
                        pairing: BrowserPairState::Recovering {
                            ticket: ticket.clone(),
                            phase,
                        },
                    }],
                }),
                ..Default::default()
            };
            assert_eq!(
                page.actions().contains(&Choice::Change(
                    0,
                    Request::Resume {
                        port: "port".into(),
                        ticket
                    }
                )),
                allowed
            );
            assert!(!page.actions().iter().any(|c| matches!(
                c,
                Choice::Change(_, Request::Offer { .. } | Request::Confirm { .. })
            )));
        }
    }
}

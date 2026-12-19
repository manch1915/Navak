//! Pairing state belongs to the window that requested the offer. A list reply
//! can advance that offer, but can never introduce another window's candidate.
use gpui_kit::{ClipboardItem, Context};
use navak_ipc::{PairingConfirm, PairingList, PairingOffered, PairingPhase, PairingScope};

use super::{Page, REQUESTS};
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

pub(super) const FIRST: u64 = (REQUESTS + super::super::plugins::REQUESTS) / 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Add(String),
    Back,
    Copy(String),
    Toggle(PairingConfirm, Permission),
    Confirm(PairingConfirm),
    Refuse(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Permission {
    Read,
    Send,
    Approve,
    Risk,
    Match,
}

#[derive(Default)]
pub(super) enum Step {
    #[default]
    List,
    Starting,
    Scan(PairingOffered),
    Review {
        name: String,
        grant: PairingConfirm,
        matched: bool,
        risk: bool,
    },
    Permitted,
    Ended,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Write {
    Offer,
    Abandoned,
    Confirm,
    Refuse,
}

#[derive(Default)]
pub(super) struct Pairing {
    pub origin: Option<String>,
    pub step: Step,
    pub copied: bool,
    pub failed: bool,
    pub write_failed: bool,
    collecting: Vec<String>,
    pub loaded: bool,
    owned: Option<String>,
    expires: u64,
    seq: u64,
    read: Option<RequestId>,
    write: Option<(RequestId, Write)>,
}

pub(super) fn now() -> u64 {
    jiff::Timestamp::now().as_millisecond().max(0) as u64
}

impl Pairing {
    pub(super) fn current(&self) -> bool {
        self.expires > now()
    }

    pub(super) fn remaining(&self) -> u64 {
        self.expires.saturating_sub(now()).div_ceil(1000)
    }

    pub(super) fn actions(&self) -> Vec<Choice> {
        if self.write.is_some() {
            return if matches!(self.step, Step::Starting) {
                vec![Choice::Back]
            } else {
                vec![]
            };
        }
        let add = || self.origin.clone().map(Choice::Add);
        match &self.step {
            Step::List => add().into_iter().collect(),
            Step::Ended => std::iter::once(Choice::Back).chain(add()).collect(),
            Step::Scan(offer) => {
                let mut v = vec![Choice::Back];
                if self.current() && !self.failed {
                    v.push(Choice::Copy(offer.id.clone()));
                }
                v
            }
            Step::Review {
                grant,
                matched,
                risk,
                ..
            } => {
                let mut v = vec![Choice::Refuse(grant.id.clone())];
                if self.current() && !self.failed {
                    for right in [Permission::Read, Permission::Send, Permission::Approve] {
                        v.push(Choice::Toggle(grant.clone(), right));
                    }
                    let needs_risk = grant.scopes.contains(&PairingScope::Approve);
                    if needs_risk {
                        v.push(Choice::Toggle(grant.clone(), Permission::Risk));
                    }
                    v.push(Choice::Toggle(grant.clone(), Permission::Match));
                    if *matched && (!needs_risk || *risk) && !grant.scopes.is_empty() {
                        v.push(Choice::Confirm(grant.clone()));
                    }
                }
                v
            }
            Step::Permitted | Step::Starting => vec![Choice::Back],
        }
    }

    fn send(&mut self, op: PanelOp, cx: &mut Context<Page>) -> RequestId {
        self.seq += 1;
        let request = RequestId(FIRST + self.seq);
        cx.emit(PanelRequest { request, op });
        request
    }

    pub(super) fn poll(&mut self, cx: &mut Context<Page>) {
        if self.read.is_none() && self.write.is_none() {
            self.read = Some(self.send(PanelOp::PairingList, cx));
        }
    }

    fn write(&mut self, kind: Write, op: PanelOp, cx: &mut Context<Page>) {
        self.read = None; // A preceding snapshot cannot decide the outcome of a mutation.
        self.failed = false;
        self.write_failed = false;
        self.write = Some((self.send(op, cx), kind));
        cx.notify();
    }

    pub(super) fn leave(&mut self, cx: &mut Context<Page>) {
        self.read = None;
        if let Some((_, kind)) = &mut self.write {
            if *kind == Write::Offer {
                *kind = Write::Abandoned;
            }
        } else if !matches!(self.step, Step::Permitted)
            && let Some(id) = self.owned.take()
        {
            self.write(Write::Refuse, PanelOp::PairingRefuse(id), cx);
        }
        self.step = Step::List;
        self.owned = None;
        self.copied = false;
        self.failed = false;
        self.write_failed = false;
    }

    pub(super) fn activate(&mut self, choice: Choice, cx: &mut Context<Page>) {
        if !self.actions().contains(&choice) {
            return;
        }
        match choice {
            Choice::Add(origin) => {
                self.copied = false;
                self.step = Step::Starting;
                self.write(Write::Offer, PanelOp::PairingOffer(origin), cx);
            }
            Choice::Back => self.leave(cx),
            Choice::Copy(_) => {
                if let Step::Scan(offer) = &self.step {
                    cx.write_to_clipboard(ClipboardItem::new_string(offer.code.clone()));
                    self.copied = true;
                }
            }
            Choice::Toggle(_, what) => {
                if let Step::Review {
                    grant,
                    matched,
                    risk,
                    ..
                } = &mut self.step
                {
                    let scope = match what {
                        Permission::Read => Some(PairingScope::Read),
                        Permission::Send => Some(PairingScope::Send),
                        Permission::Approve => {
                            *risk = false;
                            Some(PairingScope::Approve)
                        }
                        Permission::Risk => {
                            *risk = !*risk;
                            None
                        }
                        Permission::Match => {
                            *matched = !*matched;
                            None
                        }
                    };
                    if let Some(scope) = scope {
                        let selected = !grant.scopes.contains(&scope);
                        grant.scopes = [
                            PairingScope::Read,
                            PairingScope::Send,
                            PairingScope::Approve,
                        ]
                        .into_iter()
                        .filter(|s| {
                            if *s == scope {
                                selected
                            } else {
                                grant.scopes.contains(s)
                            }
                        })
                        .collect();
                    }
                }
            }
            Choice::Confirm(grant) => {
                self.write(Write::Confirm, PanelOp::PairingConfirm(grant), cx)
            }
            Choice::Refuse(id) => self.write(Write::Refuse, PanelOp::PairingRefuse(id), cx),
        }
        cx.notify();
    }

    fn list(&mut self, list: PairingList) -> bool {
        self.loaded = true;
        self.failed = false;
        let origin_changed = self.origin != list.origin;
        self.origin = list.origin;
        let previous = self.collecting.len();
        self.collecting.retain(|id| {
            list.pairings
                .iter()
                .any(|s| s.id == *id && s.expires_at > now())
        });
        let collected = previous != self.collecting.len();
        let Some(id) = self.owned.as_ref() else {
            return collected;
        };
        let summary = list
            .pairings
            .into_iter()
            .find(|s| &s.id == id && s.expires_at > now());
        let Some(s) = summary.filter(|_| !origin_changed) else {
            let permitted = matches!(self.step, Step::Permitted);
            if !permitted {
                self.step = Step::Ended;
            }
            self.owned = None;
            return permitted || collected;
        };
        self.expires = s.expires_at;
        match s.state {
            PairingPhase::Offered if !matches!(self.step, Step::Scan(_)) => {
                self.owned = None;
                self.step = Step::Ended;
            }
            PairingPhase::Offered => (),
            PairingPhase::Confirmed => {
                if !self.collecting.contains(&s.id) {
                    self.collecting.push(s.id);
                }
                self.step = Step::Permitted;
                self.write_failed = false;
            }
            PairingPhase::AwaitingConfirmation {
                device_name,
                key_fingerprint,
                check_code,
            } => {
                if !matches!(&self.step, Step::Review {name, grant, ..} if *name == device_name && grant.key_fingerprint == key_fingerprint && grant.check_code == check_code)
                {
                    self.step = Step::Review {
                        name: device_name,
                        grant: PairingConfirm {
                            id: s.id,
                            key_fingerprint,
                            check_code,
                            scopes: vec![PairingScope::Read],
                        },
                        matched: false,
                        risk: false,
                    };
                }
            }
        }
        collected
    }

    /// Returns true when the device list should be refreshed after the phone collected a grant.
    pub(super) fn answer(
        &mut self,
        id: RequestId,
        result: Result<PanelReply, ActionError>,
        visible: bool,
        cx: &mut Context<Page>,
    ) -> bool {
        if self.read == Some(id) {
            self.read = None;
            if let Ok(PanelReply::PairingList(list)) = result {
                return self.list(list);
            }
            self.failed = true;
            if self.owned.is_none() {
                self.origin = None;
            }
            return false;
        }
        let Some((expected, kind)) = self.write else {
            return false;
        };
        if expected != id {
            return false;
        }
        self.write = None;
        match (kind, result) {
            (Write::Offer | Write::Abandoned, Ok(PanelReply::PairingOffered(offer))) => {
                if kind == Write::Abandoned
                    || !visible
                    || offer.expires_at <= now()
                    || !valid_qr(&offer)
                {
                    self.step = if visible && kind == Write::Offer {
                        Step::Ended
                    } else {
                        Step::List
                    };
                    self.write(Write::Refuse, PanelOp::PairingRefuse(offer.id), cx);
                    return false;
                }
                self.owned = Some(offer.id.clone());
                self.expires = offer.expires_at;
                self.step = Step::Scan(offer);
            }
            (Write::Confirm, Ok(PanelReply::Done)) if visible && self.owned.is_some() => {
                if let Some(id) = self.owned.clone() {
                    self.collecting.push(id);
                }
                self.step = Step::Permitted;
            }
            (Write::Refuse, Ok(PanelReply::Done)) => {
                self.owned = None;
                if !matches!(self.step, Step::Ended) {
                    self.step = Step::List;
                }
            }
            (Write::Abandoned, _) => (),
            (_, _) if visible => {
                self.failed = true;
                self.write_failed = true;
                if let Step::Review { matched, risk, .. } = &mut self.step {
                    *matched = false;
                    *risk = false;
                }
                if matches!(self.step, Step::Starting) {
                    self.step = Step::Ended;
                }
            }
            _ => (),
        }
        if visible {
            self.poll(cx);
        }
        false
    }
}

fn valid_qr(offer: &PairingOffered) -> bool {
    let w = usize::from(offer.qr_width);
    (21..=177).contains(&w) && (w - 17).is_multiple_of(4) && offer.qr_modules.len() == w * w
}

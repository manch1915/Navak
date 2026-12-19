//! A confirmation belongs to the exact offer, pasted public card and comparison displayed.
use gpui_kit::{ClipboardItem, Context};
use navak_ipc::{ThemePeerPreview, ThemePeerRequest as Request, ThemePeerState};
use navak_remote::theme_peer::{Card, MAX_BYTES};

use super::Page;
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId, TailRefusal};

pub(super) const FIRST: u64 = (super::pairing::FIRST + super::super::plugins::REQUESTS) / 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Open,
    Back,
    Refresh,
    Offer(String),
    OfferColors(String),
    Copy(String),
    Paste(String),
    Cancel(String),
    Confirm(String, String, bool),
    Details(String),
    Arm(String),
    Keep(String),
    Revoke(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Problem {
    Offline,
    Incompatible,
    ScopeMismatch,
    Invalid,
    Refused,
}

struct Comparison {
    offer: String,
    card: String,
    remote: ThemePeerPreview,
    expires_at: u64,
}

#[derive(Default)]
pub(super) struct PeerPage {
    pub(super) open: bool,
    pub(super) state: Option<ThemePeerState>,
    pub(super) problem: Option<Problem>,
    pub(super) copied: bool,
    pub(super) expanded: Option<String>,
    armed: Option<String>,
    comparison: Option<Comparison>,
    pending: Option<(RequestId, Request)>,
    seq: u64,
    abandoned: bool,
}

impl PeerPage {
    pub(super) fn preview(&self) -> Option<&ThemePeerPreview> {
        self.comparison.as_ref().map(|p| &p.remote)
    }

    pub(super) fn actions(&self) -> Vec<Choice> {
        let mut actions = vec![Choice::Back];
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, op)| *op != Request::Status)
        {
            return actions;
        }
        actions.push(Choice::Refresh);
        let Some(state) = self.state.as_ref() else {
            return actions;
        };
        if let Some(offer) = &state.offer {
            if offer.expires_at > super::pairing::now() {
                actions.push(Choice::Copy(offer.id.clone()));
                actions.push(Choice::Paste(offer.id.clone()));
            }
            actions.push(Choice::Cancel(offer.id.clone()));
            if let Some(c) = &self.comparison
                && c.expires_at > super::pairing::now()
            {
                actions.push(Choice::Confirm(
                    c.offer.clone(),
                    c.remote.link.clone(),
                    c.remote.colors,
                ));
            }
        } else if let Some(origin) = &state.origin {
            actions.push(Choice::Offer(origin.clone()));
            if state.supports_colors {
                actions.push(Choice::OfferColors(origin.clone()));
            }
        }
        for peer in &state.peers {
            let link = &peer.peer.link;
            actions.push(Choice::Details(link.clone()));
            if self.armed.as_ref() == Some(link) {
                actions.extend([Choice::Keep(link.clone()), Choice::Revoke(link.clone())]);
            } else {
                actions.push(Choice::Arm(link.clone()));
            }
        }
        actions
    }

    fn send(&mut self, op: Request, cx: &mut Context<Page>) {
        self.seq += 1;
        let id = RequestId(FIRST + self.seq);
        self.pending = Some((id, op.clone()));
        cx.emit(PanelRequest {
            request: id,
            op: PanelOp::ThemePeer(op),
        });
        cx.notify();
    }

    pub(super) fn poll(&mut self, cx: &mut Context<Page>) {
        if self.open && self.pending.is_none() && self.problem != Some(Problem::Incompatible) {
            self.send(Request::Status, cx);
        }
    }

    pub(super) fn leave(&mut self) {
        self.open = false;
        self.expanded = None;
        self.state = None;
        self.comparison = None;
        self.problem = None;
        self.copied = false;
        self.armed = None;
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, op)| *op == Request::Status)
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
            Choice::Refresh => {
                if self.pending.is_none() {
                    self.send(Request::Status, cx);
                }
            }
            Choice::Offer(origin) => self.send(Request::Offer { origin }, cx),
            Choice::OfferColors(origin) => self.send(Request::OfferColors { origin }, cx),
            Choice::Copy(_) => {
                if let Some(offer) = self.state.as_ref().and_then(|s| s.offer.as_ref()) {
                    cx.write_to_clipboard(ClipboardItem::new_string(offer.card.clone()));
                    self.copied = true;
                }
            }
            Choice::Paste(offer) => {
                self.comparison = None;
                let pasted = cx.read_from_clipboard().and_then(|c| c.text());
                let parse = |text: &str| {
                    if text.len() > MAX_BYTES {
                        return None;
                    }
                    serde_json::from_str::<Card>(text)
                        .ok()
                        .filter(|c| c.open(super::pairing::now()))
                };
                let local = self
                    .state
                    .as_ref()
                    .and_then(|s| s.offer.as_ref())
                    .and_then(|o| parse(&o.card));
                match (
                    local,
                    pasted.and_then(|text| parse(&text).map(|c| (text, c))),
                ) {
                    (Some(own), Some((_, peer))) if own.v != peer.v => {
                        self.problem = Some(Problem::ScopeMismatch)
                    }
                    (Some(_), Some((card, _))) => self.send(Request::Preview { offer, card }, cx),
                    _ => self.problem = Some(Problem::Invalid),
                }
            }
            Choice::Confirm(offer, link, colors) => {
                if let Some(c) = self.comparison.take()
                    && c.offer == offer
                    && c.remote.link == link
                    && c.remote.colors == colors
                    && c.expires_at > super::pairing::now()
                {
                    self.send(
                        Request::Confirm {
                            offer,
                            card: c.card,
                            link,
                        },
                        cx,
                    );
                }
            }
            Choice::Cancel(offer) => {
                self.comparison = None;
                self.send(Request::Cancel { offer }, cx);
            }
            Choice::Details(link) => {
                self.expanded = (self.expanded.as_ref() != Some(&link)).then_some(link);
            }
            Choice::Arm(link) => self.armed = Some(link),
            Choice::Keep(_) => self.armed = None,
            Choice::Revoke(link) => {
                self.armed = None;
                self.send(Request::Revoke { link }, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn answer(
        &mut self,
        id: RequestId,
        result: Result<PanelReply, ActionError>,
        cx: &mut Context<Page>,
    ) {
        if self.pending.as_ref().is_none_or(|(want, _)| *want != id) {
            return;
        }
        let Some((_, op)) = self.pending.take() else {
            return;
        };
        if std::mem::take(&mut self.abandoned) || !self.open {
            self.poll(cx);
            return;
        }
        match result {
            Ok(PanelReply::ThemePeer(state)) => {
                let changed = self.state.as_ref().is_none_or(|old| {
                    old.offer != state.offer
                        || old.supports_colors != state.supports_colors
                        || old.installation != state.installation
                        || old.origin != state.origin
                });
                if changed {
                    self.comparison = None;
                    self.copied = false;
                }
                if op != Request::Status
                    || matches!(self.problem, Some(Problem::Offline | Problem::Incompatible))
                {
                    self.problem = None;
                }
                if let Request::Preview { offer, card } = &op {
                    if !changed {
                        self.comparison = comparison(&state, offer, card);
                    }
                    if self.comparison.is_none() {
                        self.problem = Some(Problem::Invalid);
                    }
                }
                if self
                    .expanded
                    .as_ref()
                    .is_some_and(|link| !state.peers.iter().any(|p| &p.peer.link == link))
                {
                    self.expanded = None;
                }
                self.state = Some(*state);
            }
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::Unsupported,
                ..
            }) => {
                self.state = None;
                self.comparison = None;
                self.problem = Some(Problem::Incompatible);
            }
            _ => {
                self.state = None;
                self.comparison = None;
                self.problem = Some(if op == Request::Status {
                    Problem::Offline
                } else {
                    Problem::Refused
                });
            }
        }
        cx.notify();
    }
}

fn comparison(state: &ThemePeerState, id: &str, text: &str) -> Option<Comparison> {
    let offer = state.offer.as_ref()?;
    let own: Card = serde_json::from_str(&offer.card).ok()?;
    let other: Card = serde_json::from_str(text).ok()?;
    let preview = state.preview.as_ref()?;
    let link = navak_remote::theme_peer::link_id(&own, &other)?;
    (offer.id == id
        && own.key == id
        && own.open(super::pairing::now())
        && other.open(super::pairing::now())
        && state.installation == own.installation
        && state.origin.as_ref() == Some(&own.origin)
        && other.origin == preview.origin
        && other.installation == preview.installation
        && preview.colors == (own.v == navak_remote::theme_peer::COLORS_VERSION)
        && (!preview.colors || state.supports_colors)
        && preview.link == link)
        .then(|| Comparison {
            offer: id.into(),
            card: text.into(),
            remote: preview.clone(),
            expires_at: own.expires_at.min(other.expires_at).min(offer.expires_at),
        })
}

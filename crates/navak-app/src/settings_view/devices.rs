//! The local owner's list of paired devices. Revocation always names a device id.
mod address;
mod browsers;
mod browsers_view;
mod pairing;
mod pairing_view;
mod theme_peer;
mod theme_peer_view;
mod view;
mod words;

use gpui_kit::{AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Subscription};
use navak_ipc::DevicePage;

use crate::engine::{ActionError, Command, PanelOp, PanelReply, PanelRequest, RequestId};
use crate::window::MainWindow;
pub(super) use view::Devices;
pub use words::Labels;
pub(super) use words::{EN, RU};

pub(crate) const REQUESTS: u64 =
    (super::telegram::REQUESTS + crate::side_panel::cards::CARDS_REQUESTS) / 2;
pub(crate) fn owns(id: RequestId) -> bool {
    (REQUESTS..super::plugins::REQUESTS).contains(&id.0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    CheckAddress(String),
    Refresh,
    Previous,
    Next,
    CopyId(String),
    Arm(String),
    Cancel(String),
    Revoke(String),
    Pair(pairing::Choice),
    Theme(theme_peer::Choice),
    Browser(browsers::Choice),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    List,
    Revoke,
}

/// The paired devices shown by a single window.
#[derive(Default)]
pub struct Page {
    data: Option<DevicePage>,
    pairing: pairing::Pairing,
    theme_peer: theme_peer::PeerPage,
    browsers: browsers::Browsers,
    address: Option<address::Check>,
    #[cfg(test)]
    pub(in crate::settings_view) http_fixture_port: Option<u16>,
    cursors: Vec<String>,
    armed: Option<String>,
    copied_id: Option<String>,
    pending: Option<(RequestId, Operation)>,
    seq: u64,
    visible: bool,
    failed: bool,
}
impl EventEmitter<PanelRequest> for Page {}

impl Page {
    fn actions(&self) -> Vec<Action> {
        if !self.visible {
            return Vec::new();
        }
        if self.theme_peer.open {
            return self
                .theme_peer
                .actions()
                .into_iter()
                .map(Action::Theme)
                .collect();
        }
        if self.browsers.open {
            return self
                .browsers
                .actions()
                .into_iter()
                .map(Action::Browser)
                .collect();
        }
        let mut actions = self.device_actions();
        if matches!(self.pairing.step, pairing::Step::List) {
            if self.pending.is_none() {
                actions.push(Action::Theme(theme_peer::Choice::Open));
            }
            actions.push(Action::Browser(browsers::Choice::Open));
        }
        actions
    }

    fn device_actions(&self) -> Vec<Action> {
        let mut result: Vec<_> = self
            .pairing
            .actions()
            .into_iter()
            .map(Action::Pair)
            .collect();
        if !matches!(self.pairing.step, pairing::Step::List) {
            return result;
        }
        if !self.pairing.failed
            && let Some(origin) = &self.pairing.origin
        {
            result.push(Action::CheckAddress(origin.clone()));
        }
        if self.pending.is_some() {
            return result;
        }
        result.push(Action::Refresh);
        if !self.cursors.is_empty() {
            result.push(Action::Previous);
        }
        if let Some(page) = &self.data {
            if page.next_cursor.is_some() {
                result.push(Action::Next);
            }
            for device in page
                .devices
                .iter()
                .filter(|device| device.revoked_at.is_none())
            {
                result.push(Action::CopyId(device.id.clone()));
                if self.armed.as_ref() == Some(&device.id) {
                    // A held Enter or a double-click lands on Cancel. Confirm is a separate action.
                    result.push(Action::Cancel(device.id.clone()));
                    result.push(Action::Revoke(device.id.clone()));
                } else {
                    result.push(Action::Arm(device.id.clone()));
                }
            }
        }
        result
    }

    fn request(&mut self, op: PanelOp, kind: Operation, cx: &mut Context<Self>) {
        self.seq += 1;
        let id = RequestId(REQUESTS + self.seq);
        self.armed = None;
        self.failed = false;
        self.pending = Some((id, kind));
        cx.emit(PanelRequest { request: id, op });
        cx.notify();
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        self.data = None;
        self.request(
            PanelOp::DevicesList(self.cursors.last().cloned()),
            Operation::List,
            cx,
        );
    }

    fn activate(&mut self, action: Action, cx: &mut Context<Self>) {
        if !self.actions().contains(&action) {
            return;
        }
        self.copied_id = None;
        match action {
            Action::CopyId(id) => {
                cx.write_to_clipboard(ClipboardItem::new_string(id.clone()));
                self.copied_id = Some(id);
                cx.notify();
            }
            Action::CheckAddress(origin) => self.check_address(origin, cx),
            Action::Pair(choice) => self.pairing.activate(choice, cx),
            Action::Theme(choice) => self.theme_peer.activate(choice, cx),
            Action::Browser(choice) => self.browsers.activate(choice, cx),
            Action::Refresh => {
                self.pairing.poll(cx);
                self.read(cx);
            }
            Action::Previous => {
                self.cursors.pop();
                self.read(cx);
            }
            Action::Next => {
                if let Some(next) = self.data.as_ref().and_then(|p| p.next_cursor.clone()) {
                    self.cursors.push(next);
                    self.read(cx);
                }
            }
            Action::Arm(id) => {
                self.armed = Some(id);
                cx.notify();
            }
            Action::Cancel(_) => {
                self.armed = None;
                cx.notify();
            }
            Action::Revoke(id) => self.request(PanelOp::DevicesRevoke(id), Operation::Revoke, cx),
        }
    }

    fn hide(&mut self, cx: &mut Context<Self>) {
        self.address = None;
        self.theme_peer.leave();
        self.browsers.leave();
        self.pairing.leave(cx);
        self.pairing.origin = None;
        self.pairing.loaded = false;
        self.visible = false;
        self.data = None;
        self.armed = None;
        self.copied_id = None;
        self.cursors.clear();
        self.failed = false;
        // A write already sent may still finish after the section is opened again.
        if self.pending.is_some_and(|(_, op)| op == Operation::List) {
            self.pending = None;
        }
    }

    pub(crate) fn answer(
        &mut self,
        id: RequestId,
        result: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        if id.0 >= browsers::FIRST {
            self.browsers.answer(id, result, cx);
            return;
        }
        if id.0 >= theme_peer::FIRST {
            self.theme_peer.answer(id, result, cx);
            return;
        }
        if id.0 >= pairing::FIRST {
            let refresh = self.pairing.answer(id, result, self.visible, cx);
            if self.address.as_ref().is_some_and(|check| {
                self.pairing.failed || self.pairing.origin.as_ref() != Some(&check.origin)
            }) {
                self.address = None;
            }
            if refresh && self.visible && self.pending.is_none() {
                self.cursors.clear();
                self.read(cx);
            }
            cx.notify();
            return;
        }
        let Some((expected, kind)) = self.pending else {
            return;
        };
        if expected != id {
            return;
        }
        self.pending = None;
        if !self.visible {
            return;
        }
        match (kind, result) {
            (Operation::List, Ok(PanelReply::Devices(page))) => self.data = Some(page),
            (Operation::Revoke, Ok(PanelReply::DeviceRevoked(_))) => self.read(cx),
            _ => {
                self.data = None;
                self.failed = true;
            }
        }
        cx.notify();
    }
}

pub(crate) fn attach(cx: &mut Context<MainWindow>) -> (Entity<Page>, Subscription) {
    let page = cx.new(|_| Page::default());
    let subscription = cx.subscribe(&page, |this, page, request: &PanelRequest, cx| {
        if !this.send_command(Command::Panel(request.clone())) {
            let id = request.request;
            cx.defer(move |cx| {
                page.update(cx, |page, cx| {
                    page.answer(id, Err(ActionError::Unavailable), cx)
                })
            });
        }
    });
    (page, subscription)
}

#[cfg(test)]
mod request_ranges {
    use super::*;

    #[test]
    fn pairing_and_appearance_replies_return_to_devices() {
        let ids = [
            REQUESTS + 1,
            pairing::FIRST + 1,
            theme_peer::FIRST + 1,
            browsers::FIRST + 1,
        ];
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(ids.into_iter().all(|value| owns(RequestId(value))));
        assert!(!owns(RequestId(super::super::plugins::REQUESTS)));
    }
}

use std::num::{NonZeroU32, NonZeroU64};

use gpui_kit::{App, Context, WeakEntity};
use navak_ipc::{
    PreviewPickAction as Action, PreviewPickReply as Reply, PreviewPickRequest as Request,
    PreviewPickedElement,
};

use super::{
    PREVIEW_REQUESTS, PanelOp, PanelReply, PanelRequest, Preview, RequestId, SessionId,
    SidePanelView, Window,
};
use crate::{composer_view::ComposerView, engine::ActionError};

pub(crate) struct Recipient {
    field: WeakEntity<ComposerView>,
    mask_generation: u64,
    session: SessionId,
    sent: u64,
}

impl Recipient {
    pub(crate) fn deliver(
        self,
        front: &gpui_kit::Entity<ComposerView>,
        element: PreviewPickedElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        let known = crate::secrets::Redaction::known(cx);
        if self.field.upgrade().as_ref() != Some(front)
            || (element.has_named_selector()
                && self.mask_generation != known.as_ref().map_or(0, |k| k.generation()))
        {
            return;
        }
        front.update(cx, |field, cx| {
            if field.session() == Some(&self.session)
                && field.sent_count() == self.sent
                && !field.is_sending()
            {
                field.insert_page_element(&self.session, element, window, cx);
            }
        });
    }
}

// Keep the destination beside the gesture. Cancel clears it synchronously, even if a pipe
// read is already in flight. Its acknowledgement can then only unblock the next command.
pub(super) struct Picker<T> {
    last: u64,
    gesture: Option<(Request, T)>,
    queued: Option<Request>,
    pending: Option<(RequestId, Request)>,
}

impl<T> Default for Picker<T> {
    fn default() -> Self {
        Self {
            last: 0,
            gesture: None,
            queued: None,
            pending: None,
        }
    }
}

impl<T> Picker<T> {
    pub(super) fn live(&self) -> bool {
        self.gesture.is_some()
    }
    /// A live gesture accepts a click once the helper has answered Start.
    fn awaiting_click(&self) -> bool {
        self.live()
            && !self
                .queued
                .iter()
                .chain(self.pending.iter().map(|(_, request)| request))
                .any(|request| request.action == Action::Start)
    }

    pub(super) fn busy(&self) -> bool {
        self.live() || self.queued.is_some() || self.pending.is_some()
    }
    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn owns(&self, id: RequestId) -> bool {
        self.pending.as_ref().is_some_and(|(r, _)| *r == id)
    }
    fn start(
        &mut self,
        view_id: NonZeroU64,
        tab: NonZeroU32,
        recipient: T,
        retained: Vec<PreviewPickedElement>,
    ) {
        if self.busy() {
            return;
        }
        let Some(ticket) = self.last.checked_add(1).and_then(NonZeroU64::new) else {
            return;
        };
        let request = Request {
            view_id,
            tab,
            ticket,
            action: Action::Start,
            retained: Some(retained),
        };
        self.last = ticket.get();
        self.gesture = Some((request.with_action(Action::Start), recipient));
        self.queued = Some(request);
    }
    pub(super) fn cancel(&mut self) {
        if let Some((req, _)) = self.gesture.take() {
            self.queued = Some(req.with_action(Action::Cancel));
        }
    }
    fn read(&mut self) {
        if self.pending.is_none()
            && self.queued.is_none()
            && let Some((req, _)) = &self.gesture
        {
            self.queued = Some(req.with_action(Action::Read));
        }
    }
    pub(super) fn next(&mut self, next: &mut u64) -> Option<PanelRequest> {
        if self.pending.is_some() {
            return None;
        }
        let req = self.queued.take()?;
        *next += 1;
        let id = RequestId(PREVIEW_REQUESTS + *next);
        self.pending = Some((id, req.with_action(req.action)));
        Some(PanelRequest {
            request: id,
            op: PanelOp::PreviewPick(req),
        })
    }
    fn answer(&mut self, id: RequestId, reply: Option<Reply>) -> Option<(T, PreviewPickedElement)> {
        if !self.owns(id) {
            return None;
        }
        let (_, req) = self.pending.take()?;
        let (gesture, _) = self.gesture.as_ref()?;
        if (req.view_id, req.tab, req.ticket) != (gesture.view_id, gesture.tab, gesture.ticket) {
            return None;
        }
        match reply.filter(|r| r.answers(&req)) {
            Some(Reply::Pending { .. }) => None,
            Some(Reply::Picked { element, .. }) => self
                .gesture
                .take()
                .map(|(_, recipient)| (recipient, element)),
            _ => {
                self.gesture = None;
                None
            }
        }
    }
}

impl Preview {
    pub(in crate::side_panel) fn pick_ready(&self) -> bool {
        self.embedded
            .active
            .as_ref()
            .is_some_and(|page| page.picker.awaiting_click())
    }

    pub(in crate::side_panel) fn pick_busy(&self) -> bool {
        self.embedded
            .active
            .as_ref()
            .is_some_and(|a| a.picker.busy())
    }
    pub(super) fn pick_page(&self, id: u64) -> Option<(NonZeroU64, NonZeroU32)> {
        let page = self.palette_page(id)?;
        if page.run_id.is_none()
            || page.action.is_some()
            || page.nav.busy()
            || page.tabs.busy()
            || page.nav.editing()
        {
            return None;
        }
        let tab = page.tabs.current()?;
        Some((NonZeroU64::new(id)?, NonZeroU32::new(tab)?))
    }
    pub(in crate::side_panel) fn poll_pick(&mut self) -> Option<PanelRequest> {
        let active = self.embedded.active.as_mut()?;
        active.picker.read();
        active.update(&mut self.next)
    }
}

impl SidePanelView {
    pub(crate) fn owns_preview_pick(&self, id: RequestId) -> bool {
        self.preview
            .embedded
            .active
            .as_ref()
            .is_some_and(|a| a.picker.owns(id))
    }
    pub(crate) fn cancel_preview_pick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(active) = self
            .preview
            .embedded
            .active
            .as_mut()
            .filter(|a| a.picker.live())
        else {
            return false;
        };
        active.picker.cancel();
        let next = active.update(&mut self.preview.next);
        self.emit_all(next, cx);
        cx.notify();
        true
    }
    pub(in crate::side_panel) fn toggle_preview_pick(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .preview
            .embedded
            .active
            .as_ref()
            .is_none_or(|a| a.id != id)
        {
            return;
        }
        if self.cancel_preview_pick(cx) {
            return;
        }
        if self.host.shown() != Some(crate::side_panel::Tab::Browser)
            || !self.preview.page_visible()
            || crate::window::MainWindow::preview_modal_open(window, cx)
        {
            return;
        }
        let Some((view_id, tab)) = self.preview.pick_page(id) else {
            return;
        };
        let Some(root) = self.preview_window.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let Some(field) = root.read(cx).preview_pick_field(window, cx) else {
            return;
        };
        let Some(session) = self
            .preview
            .session
            .as_ref()
            .filter(|s| field.read(cx).session() == Some(s))
        else {
            return;
        };
        let Some(retained) = field.update(cx, |field, cx| field.draft_for_page_pick(cx)) else {
            return;
        };
        let recipient = Recipient {
            field: field.downgrade(),
            mask_generation: crate::secrets::Redaction::known(cx).map_or(0, |k| k.generation()),
            session: session.clone(),
            sent: field.read(cx).sent_count(),
        };
        let Some(active) = self.preview.embedded.active.as_mut() else {
            return;
        };
        active.picker.start(view_id, tab, recipient, retained);
        let next = active.update(&mut self.preview.next);
        self.emit_all(next, cx);
        cx.notify();
    }
    pub(in crate::side_panel) fn toggle_current_pick(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_focus(window, cx) || self.host.shown() != Some(crate::side_panel::Tab::Browser)
        {
            return;
        }
        if let Some(id) = self.preview.embedded.active.as_ref().map(|a| a.id) {
            self.toggle_preview_pick(id, window, cx);
        }
    }
    pub(crate) fn preview_pick_answer(
        &mut self,
        id: RequestId,
        outcome: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) -> Option<(Recipient, PreviewPickedElement)> {
        let page = self.preview.embedded.active.as_ref()?;
        let exposed = self.host.shown() == Some(crate::side_panel::Tab::Browser)
            && self.preview.page_visible()
            && page.picker.gesture.as_ref().is_some_and(|(req, _)| {
                self.preview.pick_page(page.id) == Some((req.view_id, req.tab))
            });
        let active = self.preview.embedded.active.as_mut()?;
        if !exposed {
            active.picker.cancel();
        }
        let answer = match outcome {
            Ok(PanelReply::PreviewPick(reply)) => Some(reply),
            _ => None,
        };
        let selected = active.picker.answer(id, answer);
        let next = active.update(&mut self.preview.next);
        self.emit_all(next, cx);
        cx.notify();
        selected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn reply(req: &Request, picked: bool) -> Reply {
        if picked {
            serde_json::from_value(json!({"state":"picked","ticket":req.ticket,"tab":req.tab,"element":{"tag":"main","selector":":root"}})).unwrap()
        } else {
            Reply::Pending {
                ticket: req.ticket,
                tab: req.tab,
            }
        }
    }
    fn next(model: &mut Picker<u8>, count: &mut u64) -> (RequestId, Request) {
        let frame = model.next(count).unwrap();
        let PanelOp::PreviewPick(req) = frame.op else {
            panic!("unexpected operation")
        };
        (frame.request, req)
    }
    fn pending_read(model: &mut Picker<u8>, count: &mut u64, draft: u8) -> (RequestId, Request) {
        model.start(NonZeroU64::MIN, NonZeroU32::MIN, draft, Vec::new());
        let (id, req) = next(model, count);
        assert_eq!(req.action, Action::Start);
        assert_eq!(req.retained, Some(Vec::new()));
        assert!(model.answer(id, Some(reply(&req, false))).is_none());
        assert!(model.next(count).is_none());
        model.read();
        let read = next(model, count);
        assert!(read.1.retained.is_none());
        read
    }
    #[test]
    fn readiness_tracks_the_real_start_acknowledgement_and_cancellation() {
        let mut model = Picker::default();
        let mut counter = 0;
        model.start(NonZeroU64::MIN, NonZeroU32::MIN, 1, Vec::new());
        assert!(!model.awaiting_click());
        let (id, request) = next(&mut model, &mut counter);
        assert!(!model.awaiting_click());
        assert!(model.answer(id, Some(reply(&request, false))).is_none());
        assert!(model.awaiting_click());
        model.read();
        let (id, request) = next(&mut model, &mut counter);
        assert!(model.awaiting_click());
        model.cancel();
        assert!(!model.awaiting_click());
        assert!(model.answer(id, Some(reply(&request, true))).is_none());
        assert!(!model.awaiting_click());
    }

    #[test]
    fn a_late_click_after_cancel_cannot_attach_to_a_reopened_draft() {
        let mut picker = Picker::default();
        let mut count = 0;
        let (old_id, old) = pending_read(&mut picker, &mut count, 3);
        picker.cancel();
        assert!(!picker.live());
        assert!(picker.answer(old_id, Some(reply(&old, true))).is_none());
        let (id, cancel) = next(&mut picker, &mut count);
        assert_eq!(cancel.action, Action::Cancel);
        picker.answer(
            id,
            Some(Reply::Cancelled {
                tab: cancel.tab,
                ticket: cancel.ticket,
            }),
        );
        let (id, new) = pending_read(&mut picker, &mut count, 7);
        assert_ne!(old.ticket, new.ticket);
        assert!(picker.answer(old_id, Some(reply(&old, true))).is_none());
        assert_eq!(picker.answer(id, Some(reply(&new, true))).unwrap().0, 7);
        assert!(picker.answer(id, Some(reply(&new, true))).is_none());
    }
    #[test]
    fn a_wrong_tab_or_ticket_never_yields_the_saved_recipient() {
        let mut picker = Picker::default();
        let mut count = 0;
        let (id, req) = pending_read(&mut picker, &mut count, 9);
        let other = Request {
            tab: NonZeroU32::new(2).unwrap(),
            ..req
        };
        assert!(picker.answer(id, Some(reply(&other, true))).is_none());
        assert!(!picker.live());
    }
}

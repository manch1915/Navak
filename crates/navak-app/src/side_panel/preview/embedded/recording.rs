//! Local gestures and acknowledgements. The window never receives images.
use super::*;
use gpui_kit::prelude::FluentBuilder;
use navak_ipc::{
    PreviewRecordAction as Action, PreviewRecordReply as Reply, PreviewRecordRequest as Request,
};

#[derive(Default)]
pub(super) struct Recorder {
    last: u64,
    live: Option<Request>,
    queued: Option<Request>,
    pending: Option<(RequestId, Request)>,
    saved: Option<String>,
    failed: bool,
    save_notice: Option<SaveNotice>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveNotice {
    Expired,
    Uncertain,
}
impl Recorder {
    pub(super) fn cancel(&mut self) {
        if let Some(req) = self.live.take() {
            if self.pending.is_some_and(|(_, p)| p.action == Action::Save) {
                self.save_notice = Some(SaveNotice::Uncertain);
            }
            self.queued = Some(Request {
                action: Action::Cancel,
                ..req
            });
            self.pending = None;
        }
    }
    pub(super) fn show_details(&self) -> bool {
        self.live.is_some() || self.saved.is_some() || self.failed || self.save_notice.is_some()
    }

    fn waiting(&self) -> bool {
        self.pending.is_some() || self.queued.is_some()
    }
    pub(super) fn check(&mut self) -> bool {
        if !self.waiting()
            && let Some(req) = self.live
        {
            self.queued = Some(Request {
                action: Action::Check,
                ..req
            });
            return true;
        }
        false
    }
    pub(super) fn in_flight(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn owns(&self, id: RequestId) -> bool {
        self.pending.is_some_and(|(r, _)| r == id)
    }
    fn gesture(&mut self, view: u64, tab: u32, action: Action) {
        if action == Action::Cancel {
            self.cancel();
            return;
        }
        if self.waiting() {
            return;
        }
        let req = match (action, self.live) {
            (Action::Start, None) => {
                let (Ok(view_id), Ok(tab), Some(ticket)) = (
                    view.try_into(),
                    tab.try_into(),
                    self.last.checked_add(1).and_then(std::num::NonZeroU64::new),
                ) else {
                    return;
                };
                self.last = ticket.get();
                Request {
                    view_id,
                    tab,
                    ticket,
                    frames: 0,
                    action,
                }
            }
            (Action::Add | Action::Save, Some(req))
                if req.view_id.get() == view
                    && req.tab.get() == tab
                    && (action != Action::Save || req.frames > 0) =>
            {
                Request { action, ..req }
            }
            _ => return,
        };
        self.failed = false;
        self.save_notice = None;
        self.saved = None;
        self.live = Some(req);
        self.queued = Some(req);
    }
    pub(super) fn next(&mut self, count: &mut u64) -> Option<PanelRequest> {
        let req = self.queued.take()?;
        *count += 1;
        let id = RequestId(PREVIEW_REQUESTS + *count);
        self.pending = Some((id, req));
        Some(PanelRequest {
            request: id,
            op: PanelOp::PreviewRecord(req),
        })
    }
    pub(super) fn cancelling(&self) -> bool {
        self.queued.is_some_and(|q| q.action == Action::Cancel)
    }
    pub(super) fn answer(&mut self, id: RequestId, reply: Result<PanelReply, ActionError>) {
        if !self.owns(id) {
            return;
        }
        let Some((_, req)) = self.pending.take() else {
            return;
        };
        match reply {
            Ok(PanelReply::PreviewRecord(reply)) if reply.answers(req) => match reply {
                Reply::Active { .. } if req.action == Action::Check => {}
                Reply::Active { frames } => self.live = Some(Request { frames, ..req }),
                Reply::Saved { path } => {
                    self.live = None;
                    self.saved = Some(path);
                }
                Reply::SaveExpired | Reply::SaveUncertain => {
                    self.live = None;
                    self.save_notice = Some(if reply == Reply::SaveExpired {
                        SaveNotice::Expired
                    } else {
                        SaveNotice::Uncertain
                    });
                }
                Reply::Cancelled => self.live = None,
            },
            Err(ActionError::Unknown) if req.action == Action::Save => {
                self.save_notice = Some(SaveNotice::Uncertain);
                self.cancel();
            }
            _ => {
                self.failed = true;
                self.cancel();
            }
        }
    }
}
impl Preview {
    pub(in crate::side_panel) fn recording_status(&self) -> String {
        let Some(a) = self.embedded.active.as_ref() else {
            return "idle".into();
        };
        let recording = &a.recording;
        if let Some(notice) = recording.save_notice {
            return match notice {
                SaveNotice::Expired => "expired",
                SaveNotice::Uncertain => "uncertain",
            }
            .into();
        }
        if recording.failed {
            return "failed".into();
        }
        if recording.waiting() {
            return "pending".into();
        }
        if recording.saved.is_some() {
            return "saved".into();
        }
        recording
            .live
            .map_or_else(|| "idle".into(), |r| r.frames.to_string())
    }

    pub(super) fn recording_row(
        &self,
        a: &Active,
        s: &PreviewStrings,
        t: &NavakTokens,
        view: &Entity<SidePanelView>,
    ) -> AnyElement {
        let recorder = &a.recording;
        let target = a.tabs.current();
        let enabled = target.is_some()
            && self.palette_page(a.id).is_some()
            && a.run_id.is_some()
            && !a.tabs.busy()
            && !a.nav.busy()
            && a.action.is_none()
            && !a.picker.busy();
        let live = recorder.live;
        let status = if let Some(notice) = recorder.save_notice {
            match notice {
                SaveNotice::Expired => s.record_expired,
                SaveNotice::Uncertain => s.record_uncertain,
            }
            .to_owned()
        } else if recorder.failed {
            s.record_failed.to_owned()
        } else if recorder.saved.is_some() {
            s.record_saved.to_owned()
        } else {
            live.map_or_else(String::new, |q| format!("{} {}", s.record_frames, q.frames))
        };
        let ops = if live.is_some() {
            &[Action::Add, Action::Save, Action::Cancel][..]
        } else {
            &[Action::Start][..]
        };
        let controls = ops.iter().copied().filter_map(|action| {
            let (id, label, icon) = match action {
                Action::Check => return None,
                Action::Start => ("preview-record-start", s.record_start, AssetIcon::CircleDot),
                Action::Add => ("preview-record-add", s.record_add, AssetIcon::Image),
                Action::Save => ("preview-record-save", s.record_save, AssetIcon::Download),
                Action::Cancel => ("preview-record-cancel", s.record_cancel, AssetIcon::CircleX),
            };
            let view = view.clone();
            let view_id = a.id;
            let serial = recorder.last;
            let disable = action != Action::Cancel
                && (!enabled
                    || recorder.waiting()
                    || (action == Action::Save && live.is_none_or(|q| q.frames == 0)));
            let mut context = gpui_kit::KeyContext::default();
            context.add("BrowserRuntimeControl");
            context.set("control", id);
            let mut b = Button::new(id)
                .key_context(context)
                .small()
                .ghost()
                .tab_stop(true)
                .icon(icon)
                .accessibility_label(label)
                .tooltip(label)
                .disabled(disable);
            if action == Action::Start {
                b = b.label("GIF");
            }
            Some(b.on_click(move |_, window, cx| {
                view.update(cx, |panel, cx| {
                    if panel.host.shown() != Some(crate::side_panel::Tab::Browser) {
                        return;
                    }
                    if action != Action::Cancel
                        && (!panel.preview.page_visible()
                            || crate::window::MainWindow::preview_modal_open(window, cx)
                            || panel.preview.palette_page(view_id).is_none())
                    {
                        return;
                    }
                    let Some(a) = panel.preview.embedded.active.as_mut() else {
                        return;
                    };
                    if a.id != view_id
                        || a.tabs.current() != target
                        || a.recording.last != serial
                        || a.recording.live != live
                    {
                        return;
                    }
                    if action != Action::Cancel
                        && (a.run_id.is_none()
                            || a.tabs.busy()
                            || a.nav.busy()
                            || a.action.is_some()
                            || a.picker.busy())
                    {
                        return;
                    }
                    let Some(tab) = target else { return };
                    a.recording.gesture(view_id, tab, action);
                    let req = a.update(&mut panel.preview.next);
                    panel.emit_all(req, cx);
                    cx.notify();
                })
            }))
        });
        h_flex()
            .when(recorder.show_details(), |row| row.w_full())
            .when(!recorder.show_details(), |row| row.flex_none())
            .items_center()
            .gap(px_rems(3))
            .children(controls)
            .children(recorder.saved.as_ref().map(|path| {
                let path = path.clone();
                let description = format!(
                    "{} · {}",
                    s.record_copy_path,
                    crate::requests::display::label(&path, 512)
                );
                Button::new("preview-record-copy-path")
                    .small()
                    .ghost()
                    .tab_stop(true)
                    .icon(gpui_kit::component::IconName::Copy)
                    .accessibility_label(s.record_copy_path)
                    .tooltip(description)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(path.clone()));
                    })
            }))
            .children(recorder.show_details().then(|| {
                div()
                    .id("preview-record-state")
                    .role(Role::Status)
                    .flex_1()
                    .min_w_0()
                    .when(
                        recorder.save_notice.is_none() && !recorder.failed,
                        |status| status.text_ellipsis().overflow_hidden(),
                    )
                    .text_role(t.font.caption)
                    .text_color(t.text.secondary)
                    .child(status)
            }))
            .into_any_element()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn manual_recording_reports_expired_preparation_and_uncertain_publication_separately() {
        for (response, expected) in [
            (
                Ok(PanelReply::PreviewRecord(Reply::SaveExpired)),
                SaveNotice::Expired,
            ),
            (
                Ok(PanelReply::PreviewRecord(Reply::SaveUncertain)),
                SaveNotice::Uncertain,
            ),
            (Err(ActionError::Unknown), SaveNotice::Uncertain),
        ] {
            let mut r = Recorder::default();
            let mut seq = 0;
            r.gesture(4, 2, Action::Start);
            let start = r.next(&mut seq).unwrap().request;
            r.answer(
                start,
                Ok(PanelReply::PreviewRecord(Reply::Active { frames: 0 })),
            );
            r.gesture(4, 2, Action::Add);
            let add = r.next(&mut seq).unwrap().request;
            r.answer(
                add,
                Ok(PanelReply::PreviewRecord(Reply::Active { frames: 1 })),
            );
            r.gesture(4, 2, Action::Save);
            let save = r.next(&mut seq).unwrap().request;
            r.answer(save, response);
            assert_eq!(r.save_notice, Some(expected));
            assert!(r.saved.is_none() && r.live.is_none());
            assert!(!r.queued.is_some_and(|q| q.action == Action::Save));
        }
    }

    #[test]
    fn manual_recording_poll_only_checks_the_document_and_clears_a_retired_take() {
        let mut recorder = Recorder::default();
        let mut next = 0;
        recorder.gesture(4, 2, Action::Start);
        let start = recorder.next(&mut next).unwrap();
        recorder.answer(
            start.request,
            Ok(PanelReply::PreviewRecord(Reply::Active { frames: 0 })),
        );
        assert!(recorder.check());
        let check = recorder.next(&mut next).unwrap();
        assert!(
            matches!(check.op,PanelOp::PreviewRecord(req) if req.action==Action::Check && req.frames==0)
        );
        recorder.answer(
            check.request,
            Ok(PanelReply::PreviewRecord(Reply::Cancelled)),
        );
        assert!(recorder.live.is_none());
        assert!(!recorder.check());
    }

    #[test]
    fn manual_recording_adds_only_on_click_and_ignores_late_capture_after_cancel() {
        let mut r = Recorder::default();
        let mut n = 0;
        assert!(r.next(&mut n).is_none());
        r.gesture(7, 2, Action::Start);
        let start = r.next(&mut n).unwrap();
        r.answer(
            start.request,
            Ok(PanelReply::PreviewRecord(Reply::Active { frames: 0 })),
        );
        r.gesture(7, 2, Action::Save);
        assert!(r.next(&mut n).is_none());
        r.gesture(7, 2, Action::Add);
        let add = r.next(&mut n).unwrap();
        r.cancel();
        let cancel = r.next(&mut n).unwrap();
        r.answer(
            add.request,
            Ok(PanelReply::PreviewRecord(Reply::Active { frames: 1 })),
        );
        assert!(r.live.is_none());
        r.answer(
            cancel.request,
            Ok(PanelReply::PreviewRecord(Reply::Cancelled)),
        );
        assert!(!r.waiting());
    }
}

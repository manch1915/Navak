//! Attachments, the draft file and the history of the message field: the
//! view's side of [`crate::composer::upload`], [`crate::composer::store`]
//! and [`crate::composer::history`].
//!
//! - A pasted picture, pasted or dropped files and a long pasted text become
//!   attachments: they show in the strip above the text at once, are made
//!   ready on a background thread (a large picture made smaller) and go to
//!   the engine through the bridge (`attachments.put`); the strip says how
//!   each one stands and why one was refused.
//! - The drafts of every session are written to the window's data folder a
//!   second after the last change, on a background thread, and at once when
//!   the window closes within that second; they are read back on start.
//! - `Up` and `Down` in an empty field walk the session's sent messages.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, ClipboardEntry, ClipboardItem, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, Styled as _, Window, div,
};
use navak_core::model::SessionId;

use super::{ComposerRequest, ComposerView};
use crate::composer::attach::{
    Attachment, AttachmentId, AttachmentKind, AttachmentStatus, Refusal,
};
use crate::composer::history::{Step, UserMessages, recall};
use crate::composer::store::SaveDue;
use crate::composer::upload::{self, LONG_PASTE_BYTES, Payload, Source};
use crate::composer::uploads::{Finished, Uploads};
use crate::composer::{Draft, store};
use crate::engine::{
    ActionError, ActionRequest, MESSAGE_REQUESTS, RequestId, SessionAction, Upload, UploadSource,
};
use crate::feed_view::FeedView;
use crate::i18n::ComposerStrings;
use crate::theme::{NavakTokens, TextRoleStyle as _};

/// Request ids of uploads and deletions start here, between the messages'
/// and the command lists'.
pub const UPLOAD_REQUESTS: u64 = MESSAGE_REQUESTS + (1 << 60);

/// The drafts are written this long after the last change.
const SAVE_AFTER: Duration = Duration::from_secs(1);

/// What the field keeps for attachments, the draft file and the history.
#[derive(Default)]
pub struct Extras {
    /// Uploads on their way: whose attachment each request is, and the
    /// bytes they hold.
    uploads: Uploads,
    /// Numbers names of pasted pictures and texts.
    pasted: u64,
    /// The drafts file; `None` without a data folder.
    drafts_path: Option<PathBuf>,
    /// The drafts were read (or there were none to read).
    drafts_read: bool,
    save_timer: Option<gpui_kit::Task<()>>,
    /// A change waits for its write.
    due: SaveDue,
    /// Draft writes done, for the check.
    saves: u64,
    history: crate::composer::history::History,
    feed: Option<Entity<FeedView>>,
}

impl Extras {
    /// Extras writing drafts under the data folder of `NAVAK_HOME` (or the
    /// user's), when it can be found.
    pub fn new() -> Self {
        let drafts_path = navak_core::paths::Paths::from_env()
            .ok()
            .map(|paths| store::path_in(paths.data_dir()));
        Self {
            drafts_path,
            uploads: Uploads::new(UPLOAD_REQUESTS),
            ..Self::default()
        }
    }

    /// Moves the uploads' request ids up by `base`.
    pub(super) fn shift_requests(&mut self, base: u64) {
        self.uploads.shift_requests(base);
    }
}

/// The sentence of a refused attachment.
pub fn refusal_text(s: &ComposerStrings, why: Refusal) -> &'static str {
    match why {
        Refusal::TooLarge => s.attach_too_large,
        Refusal::Unsupported => s.attach_unsupported,
        Refusal::NotFound => s.attach_not_found,
        Refusal::EngineTooOld => s.attach_engine_old,
        Refusal::Failed => s.attach_failed,
        Refusal::Interrupted => s.attach_interrupted,
        Refusal::Busy => s.attach_busy,
    }
}

/// A size for people: bytes, KB or MB.
pub fn size_text(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.0} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

pub use crate::composer::uploads::refusal_of;

/// The feed's messages as the history walks them: what the user sent,
/// whole; a shortened one is not what was sent.
impl UserMessages for crate::feed::Feed {
    fn entries(&self) -> usize {
        crate::feed::Feed::len(self)
    }

    fn user_text(&self, index: usize) -> Option<&str> {
        match self.entry(index)? {
            crate::feed::EntryView::User {
                text,
                truncated: None,
                ..
            } => Some(text),
            _ => None,
        }
    }
}

impl ComposerView {
    /// The feed whose user messages are the history.
    pub fn set_feed(&mut self, feed: Entity<FeedView>) {
        self.extras.feed = Some(feed);
    }

    /// Whether `request` is an upload or deletion of the field.
    pub(super) fn is_upload(request: RequestId) -> bool {
        (UPLOAD_REQUESTS..super::COMMAND_REQUESTS).contains(&request.0)
    }

    fn next_upload(&mut self) -> RequestId {
        self.extras.uploads.next_request()
    }

    // --- Attaching -------------------------------------------------------------------

    /// Attaches `source` to the open session's message: shown at once,
    /// made ready in the background, then uploaded.
    pub fn attach(&mut self, source: Source, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.desk.current().cloned() else {
            return false;
        };
        let (name, kind) = match &source {
            Source::Path(path) => (
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_owned(),
                AttachmentKind::File,
            ),
            Source::Image(_) => {
                self.extras.pasted += 1;
                (
                    format!("pasted-{}.png", self.extras.pasted),
                    AttachmentKind::Image,
                )
            }
            Source::Text(_) => {
                self.extras.pasted += 1;
                (
                    format!("pasted-{}.txt", self.extras.pasted),
                    AttachmentKind::File,
                )
            }
        };
        let n = self.extras.pasted;
        // A full message says so over the field: a file left out is never
        // silent.
        let Some(id) = self.desk.attach(name, kind) else {
            tracing::info!("a message holds no more attachments");
            cx.notify();
            return false;
        };
        self.dirty_draft(cx);
        let prepare = cx
            .background_executor()
            .spawn(async move { upload::prepare(source, n) });
        cx.spawn(async move |this, cx| {
            let prepared = prepare.await;
            let _ = this.update(cx, |this, cx| this.prepared(session, id, prepared, cx));
        })
        .detach();
        cx.notify();
        true
    }

    /// A source is ready to go, or refused before it went.
    fn prepared(
        &mut self,
        session: SessionId,
        id: AttachmentId,
        prepared: Result<upload::Prepared, Refusal>,
        cx: &mut Context<Self>,
    ) {
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(why) => {
                self.desk.attachment_done(&session, id, Err(why));
                self.dirty_draft(cx);
                cx.notify();
                cx.emit(super::ComposerDrafts);
                return;
            }
        };
        if self.desk.current() == Some(&session) {
            let _ = self.desk.composer_mut().attachments_mut().describe(
                id,
                prepared.name.clone(),
                prepared.bytes,
                prepared.kind,
            );
        }
        let held = match &prepared.payload {
            Payload::Path(_) => 0,
            Payload::Bytes(bytes) => bytes.len() as u64,
        };
        let request = match self.extras.uploads.begin(session.clone(), id, held) {
            Ok(request) => request,
            Err(why) => {
                self.desk.attachment_done(&session, id, Err(why));
                self.dirty_draft(cx);
                cx.notify();
                cx.emit(super::ComposerDrafts);
                return;
            }
        };
        let source = match prepared.payload {
            Payload::Path(path) => UploadSource::Path(path),
            Payload::Bytes(bytes) => UploadSource::Bytes(bytes.into()),
        };
        cx.emit(ComposerRequest(ActionRequest {
            request,
            session,
            action: SessionAction::Upload(Upload {
                name: prepared.name,
                source,
            }),
        }));
        cx.notify();
    }

    /// The engine stored an upload (`Ok` with its id) or refused it. The
    /// request names its session; `_session` is the one the answer came
    /// for, when it says.
    pub fn upload_done(
        &mut self,
        request: RequestId,
        _session: &SessionId,
        outcome: Result<String, ActionError>,
        cx: &mut Context<Self>,
    ) {
        self.upload_finished(request, outcome, cx);
    }

    /// An upload was answered: its attachment, open or parked, takes it.
    pub(super) fn upload_finished(
        &mut self,
        request: RequestId,
        outcome: Result<String, ActionError>,
        cx: &mut Context<Self>,
    ) {
        match self.extras.uploads.finish(request, outcome, &mut self.desk) {
            Finished::NotMine => return,
            Finished::Done => {}
            // Taken off the message while it went up: the engine's copy goes
            // too.
            Finished::Orphan { session, engine_id } => self.forget_upload(session, engine_id, cx),
        }
        self.dirty_draft(cx);
        cx.notify();
        // The session may be open in another pane by now.
        cx.emit(super::ComposerDrafts);
    }

    /// Asks the engine to delete an attachment no message will name.
    pub(super) fn forget_upload(
        &mut self,
        session: SessionId,
        engine_id: String,
        cx: &mut Context<Self>,
    ) {
        let request = self.next_upload();
        cx.emit(ComposerRequest(ActionRequest {
            request,
            session,
            action: SessionAction::DeleteAttachment(engine_id),
        }));
    }

    /// Takes an attachment off the message.
    pub fn remove_attachment(&mut self, id: AttachmentId, cx: &mut Context<Self>) {
        let Some(session) = self.desk.current().cloned() else {
            return;
        };
        let Ok(removed) = self.desk.composer_mut().attachments_mut().remove(id) else {
            return;
        };
        if let AttachmentStatus::Ready { engine_id } = removed.status {
            self.forget_upload(session, engine_id, cx);
        }
        self.dirty_draft(cx);
        cx.notify();
    }

    /// Takes the last attachment off: `Ctrl+Backspace` in the field.
    pub fn remove_last_attachment(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(last) = self.desk.composer().attachments().items().last() else {
            return false;
        };
        let id = last.id;
        self.remove_attachment(id, cx);
        true
    }

    /// The clipboard is pasted into the field: a picture, files or a long
    /// text become attachments (`true`: the paste is taken); anything else
    /// is the field's.
    pub fn paste(&mut self, item: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        if self.desk.current().is_none() {
            return false;
        }
        // A picture copied as a file can come as both: the picture wins.
        if let Some(image) = item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::Image(image) => Some(image.bytes.clone()),
            _ => None,
        }) {
            return self.attach(Source::Image(image), cx);
        }
        let paths: Vec<PathBuf> = item
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::ExternalPaths(paths) => Some(paths.paths().to_vec()),
                _ => None,
            })
            .flatten()
            .collect();
        if !paths.is_empty() {
            for path in paths {
                self.attach(Source::Path(path), cx);
            }
            return true;
        }
        match item.text() {
            Some(text) if text.len() >= LONG_PASTE_BYTES => self.attach(Source::Text(text), cx),
            _ => false,
        }
    }

    /// Files dropped on the field.
    pub fn drop_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        for path in paths {
            self.attach(Source::Path(path.clone()), cx);
        }
    }

    // --- Drafts on disk --------------------------------------------------------------

    /// Reads the drafts file in the background; once read, the drafts are
    /// put back (the open session's only into an empty field).
    pub(super) fn read_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.extras.drafts_path.clone() else {
            self.extras.drafts_read = true;
            return;
        };
        let read = cx
            .background_executor()
            .spawn(async move { store::read(&path) });
        cx.spawn_in(window, async move |this, cx| {
            let drafts = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.drafts_arrived(drafts, window, cx)
            });
        })
        .detach();
    }

    fn drafts_arrived(
        &mut self,
        drafts: Vec<(SessionId, Draft)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extras.drafts_read = true;
        self.sync(cx);
        if let Some(draft) = self.desk.preload(drafts) {
            self.load(&draft, window, cx);
            self.refresh(window, cx);
        }
        cx.notify();
    }

    /// Something of a draft changed: it is written a second later, in the
    /// background. Nothing is written before the file was read, so a quick
    /// edit at start never overwrites the drafts of other sessions.
    pub(super) fn dirty_draft(&mut self, cx: &mut Context<Self>) {
        self.desk.touch_current();
        if self.extras.drafts_path.is_none() {
            return;
        }
        self.extras.due.changed();
        self.extras.save_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |this, cx| this.save_drafts(cx));
        }));
    }

    fn save_drafts(&mut self, cx: &mut Context<Self>) {
        self.extras.save_timer = None;
        let Some(path) = self.extras.drafts_path.clone() else {
            return;
        };
        if !self.extras.drafts_read {
            self.dirty_draft(cx);
            return;
        }
        if !self.extras.due.fire() {
            return;
        }
        self.sync(cx);
        let job = self.desk.save_job();
        if job.changes.is_empty() {
            return;
        }
        self.extras.saves += 1;
        let write = cx.background_executor().spawn(async move {
            let result = job.run(&path);
            (job, result)
        });
        cx.spawn(async move |this, cx| {
            let (job, result) = write.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(saved) => {
                    this.desk.saved(&saved);
                    cx.notify();
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot write the drafts file");
                    this.desk.save_failed(&job);
                }
            });
        })
        .detach();
    }

    /// The field is going with its window: a change still waiting for its
    /// write is written now. Blocks, once, as the window closes: a write on
    /// another thread could be cut off by the exit.
    pub(super) fn save_on_close(&mut self, cx: &App) {
        if !self.extras.due.closing() {
            return;
        }
        let Some(path) = self.extras.drafts_path.clone() else {
            return;
        };
        self.sync(cx);
        let job = self.desk.save_job();
        if job.changes.is_empty() {
            return;
        }
        if let Err(error) = job.run(&path) {
            tracing::warn!(%error, "cannot write the drafts file");
        }
    }

    /// Draft writes done.
    pub fn draft_saves(&self) -> u64 {
        self.extras.saves
    }

    // --- History ---------------------------------------------------------------------

    /// `Up` or `Down`: a message of the history into the field, when the
    /// key belongs to the history; `false` leaves the key to the field.
    pub fn history_step(
        &mut self,
        step: Step,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let field = {
            let input = self.input.read(cx);
            if input.text().len() > super::MENU_TEXT_LIMIT {
                return false;
            }
            input.value().to_string()
        };
        if !self.extras.history.owns_keys(&field) {
            return false;
        }
        let Some(feed) = self.extras.feed.clone() else {
            return false;
        };
        let text = {
            let model = feed.read(cx).model();
            if model.session() != self.desk.current() {
                return false;
            }
            recall(&mut self.extras.history, step, &field, model.feed())
        };
        let Some(text) = text else {
            return false;
        };
        let end = text.len();
        self.input.update(cx, |input, cx| {
            input.set_value(text, window, cx);
            input.set_selected_range(end..end, cx);
        });
        self.changed(cx);
        true
    }

    /// The field was sent or emptied: the history starts at the newest.
    pub(super) fn history_reset(&mut self) {
        self.extras.history.reset();
    }

    // --- The strip --------------------------------------------------------------------

    /// The strip of attachments above the text, if there are any.
    pub(super) fn strip(&self, t: &NavakTokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let items = self.desk.composer().attachments().items();
        if items.is_empty() {
            return None;
        }
        let s = &self.strings.composer;
        let view = cx.entity();
        Some(
            h_flex()
                .id("composer-attachments")
                .flex_wrap()
                .gap(t.space.xs)
                .px(t.space.sm)
                .pt(t.space.sm)
                .children(
                    items
                        .iter()
                        .map(|item| chip(t, s, item, view.clone()).into_any_element()),
                )
                .into_any_element(),
        )
    }
}

/// One attachment in the strip: icon, name, size or state, and a button
/// that takes it off.
fn chip(
    t: &NavakTokens,
    s: &'static ComposerStrings,
    item: &Attachment,
    view: Entity<ComposerView>,
) -> impl IntoElement {
    let (state, error): (SharedString, bool) = match &item.status {
        AttachmentStatus::Waiting | AttachmentStatus::Uploading { .. } => {
            (s.attach_uploading.into(), false)
        }
        AttachmentStatus::Ready { .. } => (size_text(item.bytes).into(), false),
        AttachmentStatus::Refused(why) => (refusal_text(s, *why).into(), true),
    };
    let icon = match item.kind {
        AttachmentKind::Image => IconName::File,
        AttachmentKind::File => IconName::FileText,
    };
    let id = item.id;
    let remove = Button::new(("composer-attachment-remove", id.0))
        .ghost()
        .xsmall()
        .icon(IconName::Close)
        .tooltip(s.attach_remove)
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| this.remove_attachment(id, cx));
        });
    h_flex()
        .max_w(crate::theme::px_rems(320))
        .gap(t.space.xs)
        .items_center()
        .pl(t.space.sm)
        .pr(t.space.xxs)
        .py(t.space.xxs)
        .rounded(t.radius.md)
        .border_1()
        .border_color(if error {
            t.session.error.icon
        } else {
            t.card.border
        })
        .bg(t.card.background)
        .child(gpui_kit::component::Icon::new(icon).text_color(t.text.secondary))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_role(t.font.caption)
                .text_color(t.text.primary)
                .child(SharedString::from(item.name.clone())),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_role(t.font.caption)
                .text_color(if error {
                    t.session.error.icon
                } else {
                    t.text.tertiary
                })
                .child(state),
        )
        .child(remove)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_for_people() {
        assert_eq!(size_text(512), "512 B");
        assert_eq!(size_text(2048), "2 KB");
        assert_eq!(size_text(5 * 1_048_576 + 1), "5.0 MB");
    }

    #[test]
    fn engine_refusals_of_an_upload_say_what_to_do() {
        assert_eq!(refusal_of(ActionError::TooLarge), Refusal::TooLarge);
        assert_eq!(refusal_of(ActionError::NotFound), Refusal::NotFound);
        assert_eq!(refusal_of(ActionError::Rejected), Refusal::Unsupported);
        assert_eq!(refusal_of(ActionError::Unavailable), Refusal::Failed);
    }

    #[test]
    fn upload_requests_lie_between_messages_and_command_lists() {
        assert!(ComposerView::is_upload(RequestId(UPLOAD_REQUESTS + 1)));
        assert!(!ComposerView::is_upload(RequestId(MESSAGE_REQUESTS + 1)));
        assert!(!ComposerView::is_upload(RequestId(
            super::super::COMMAND_REQUESTS + 1
        )));
    }
}

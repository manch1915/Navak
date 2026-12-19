//! What the user does to sessions from the panel: pin, archive and bring
//! back, rename in place, mark read, switch grouping and view; the row's
//! action menu; and how the engine's answers reach the user.
//!
//! The panel never talks to the engine. It emits a [`SessionRequest`]; the
//! window hands it to the bridge and brings the outcome back to
//! [`Sidebar::action_done`]. Nothing is drawn ahead of the engine: the row
//! changes when its `summary.changed` arrives, so the list never shows a
//! state the engine did not take. A refusal is told in a notice with a
//! sentence the user can act on; the engine's own text goes to the log.
//! After an archive the notice offers to undo it, as `Ctrl+Z` in the panel
//! does, for [`UNDO_WINDOW`].

use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Icon, Sizable as _, WindowExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Pixels, Point,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    anchored, deferred, div, point, px,
};
use navak_core::model::{SessionId, SessionSummary};

use super::edit::{UNDO_WINDOW, title_for_rename};
use super::read::ReadStep;
use super::row::key_cap;
use super::tone::{Tone, lp};
use super::{CONTEXT, Sidebar, WINDOW_CONTEXT};
use crate::engine::{ActionError, ActionRequest, RequestId, SessionAction};
use crate::i18n::Strings;
use crate::sessions::{Grouping, SessionKey, View};

gpui_kit::actions!(
    sidebar,
    [
        /// Pins the selected session to the top of its group, or unpins it.
        TogglePin,
        /// Moves the selected session into the archive; in the archive view,
        /// brings it back.
        ToggleArchive,
        /// Edits the selected session's title in place.
        RenameSession,
        /// Opens the selected session: it counts as seen.
        OpenSession,
        /// Marks the selected session read.
        MarkSessionRead,
        /// Brings back the session archived last, for a short while.
        UndoArchive,
        /// Groups the list by project, or by state again.
        ToggleGrouping,
        /// Shows the archive, or the active sessions again.
        ToggleArchiveView,
        /// Shows or hides temporary, scratch and missing project folders.
        ToggleHiddenFolders,
        /// Opens the action menu of the selected session.
        OpenSessionMenu,
        /// Saves the title being edited.
        RenameConfirm,
        /// Leaves the title as it was.
        RenameCancel,
    ]
);

/// Key context of the title field's wrapper.
const RENAME_CONTEXT: &str = "SidebarRename";
/// Our keys win over the text input's own `Enter` and `Esc`: same depth,
/// registered later.
const RENAME_FIELD: &str = "SidebarRename > Input";
/// How far the keyboard-opened menu sits inside the row's corner.
const MENU_INSET_PX: f32 = 8.;

/// Registers the action keys. Call once after `gpui_kit::init`.
///
/// Keys follow the research of 02.12.2026 (keys table): Codex's Windows
/// bindings where it has one, Zed's `Shift+Backspace` for archive, `F2` for
/// rename. `Ctrl+Alt+G` and `Ctrl+Alt+H` (grouping, archive view) have no
/// counterpart there and clash with nothing the window or the text field
/// binds.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The shortcuts [`bind_keys`] registers.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("ctrl-alt-p", TogglePin, Some(WINDOW_CONTEXT)),
        KeyBinding::new("ctrl-shift-a", ToggleArchive, Some(WINDOW_CONTEXT)),
        KeyBinding::new("ctrl-alt-r", RenameSession, Some(WINDOW_CONTEXT)),
        KeyBinding::new("ctrl-alt-g", ToggleGrouping, Some(WINDOW_CONTEXT)),
        KeyBinding::new("ctrl-alt-h", ToggleArchiveView, Some(WINDOW_CONTEXT)),
        KeyBinding::new("shift-backspace", ToggleArchive, Some(CONTEXT)),
        KeyBinding::new("f2", RenameSession, Some(CONTEXT)),
        KeyBinding::new("enter", OpenSession, Some(CONTEXT)),
        KeyBinding::new("ctrl-z", UndoArchive, Some(CONTEXT)),
        // Windows' two keys for "the menu of what is selected".
        KeyBinding::new("shift-f10", OpenSessionMenu, Some(CONTEXT)),
        KeyBinding::new("menu", OpenSessionMenu, Some(CONTEXT)),
        KeyBinding::new("enter", RenameConfirm, Some(RENAME_FIELD)),
        KeyBinding::new("escape", RenameCancel, Some(RENAME_FIELD)),
    ]
}

/// The panel asks the engine to change a session; the window passes it on.
#[derive(Clone, Debug)]
pub struct SessionRequest(pub ActionRequest);

impl EventEmitter<SessionRequest> for Sidebar {}

/// The selected session, after anything that may have moved the selection;
/// the window opens its feed. Repeats are harmless: the feed ignores the
/// session it already shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSelected(pub Option<SessionId>);

impl EventEmitter<SessionSelected> for Sidebar {}

/// `Alt+click` on a row: open this session in a pane beside the others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenBesideRequested(pub SessionId);

impl EventEmitter<OpenBesideRequested> for Sidebar {}

/// Marks the notice that offers to undo an archive: a newer one replaces it.
struct UndoNotice;
/// Marks the notice about a refused action: a newer one replaces it.
struct FailureNotice;

/// An action the panel asked for and has not heard back about.
pub(super) struct Asked {
    session: SessionId,
    action: SessionAction,
    /// The title when asked, for the notice: the row may be gone by then.
    title: String,
}

/// A title being edited in its row.
pub(super) struct Rename {
    pub(super) key: SessionKey,
    id: SessionId,
    pub(super) input: Entity<InputState>,
    /// Why the text cannot be saved yet; the text stays as typed.
    pub(super) error: Option<SharedString>,
    _blur: Subscription,
}

/// The open action menu of a row.
pub(super) struct RowMenu {
    menu: Entity<PopupMenu>,
    at: Point<Pixels>,
    _dismiss: Subscription,
}

/// Actions and answers the panel keeps track of.
#[derive(Default)]
pub(super) struct ActionState {
    next_request: u64,
    asked: std::collections::HashMap<RequestId, Asked>,
    /// The latest answers, newest last, for the `--act` check.
    answered: std::collections::VecDeque<(RequestId, SessionAction, Result<(), ActionError>)>,
    last_request: Option<RequestId>,
    /// A session brought back by undo, to select once it is shown again.
    reselect: Option<SessionId>,
    undo_expiry: Option<Task<()>>,
    read_timer: Option<Task<()>>,
    /// The selection the read marks last saw.
    watched: Option<SessionId>,
    /// The selection of the other view, restored when switching back.
    other_view_selection: Option<SessionId>,
}

/// Answers kept for the `--act` check; older ones are dropped.
const ANSWERS_KEPT: usize = 32;

/// The notice title and sentence for a refused action.
pub fn failure_text(
    strings: &'static Strings,
    action: &SessionAction,
    error: ActionError,
) -> (&'static str, &'static str) {
    let title = match action {
        SessionAction::Pin(true) => strings.failed_pin,
        SessionAction::Pin(false) => strings.failed_unpin,
        SessionAction::Archive(true) => strings.failed_archive,
        SessionAction::Archive(false) => strings.failed_unarchive,
        SessionAction::Rename(_) => strings.failed_rename,
        SessionAction::MarkRead => strings.failed_mark_read,
        SessionAction::Send(_)
        | SessionAction::ListCommands
        | SessionAction::Upload(_)
        | SessionAction::DeleteAttachment(_) => strings.composer.failed_send,
        SessionAction::Answer(_) | SessionAction::RequestInput(_) => strings.requests.failed_answer,
    };
    let reason = match (error, action) {
        (ActionError::Busy, SessionAction::Archive(true)) => strings.reason_busy_archive,
        (ActionError::Busy, _) => strings.reason_busy,
        (ActionError::NotFound, _) => strings.reason_not_found,
        (ActionError::Rejected, _) => strings.reason_rejected,
        (ActionError::Unavailable, _) => strings.reason_unavailable,
        (
            ActionError::Failed
            | ActionError::Unknown
            | ActionError::TooLarge
            | ActionError::Lost
            | ActionError::IdTaken
            | ActionError::PickUnsupported
            | ActionError::PickExpired,
            _,
        ) => strings.reason_failed,
    };
    (title, reason)
}

impl Sidebar {
    // --- What the actions act on ------------------------------------------------

    /// The session an action applies to: the search cursor while typing in
    /// the search field, the selection otherwise.
    fn target(&self, window: &Window, cx: &App) -> Option<SessionSummary> {
        let key = if self.is_searching() && self.search_focused(window, cx) {
            self.search_cursor_key()
        } else {
            None
        };
        match key {
            Some(key) => self.list.summary(key).cloned(),
            None => self.list.summary_by_id(self.list.selected()?).cloned(),
        }
    }

    // --- Talking to the engine ----------------------------------------------------

    /// Asks the engine (through the window) to do `action` to a session.
    fn request(&mut self, summary: &SessionSummary, action: SessionAction, cx: &mut Context<Self>) {
        self.actions.next_request += 1;
        let request = RequestId(self.actions.next_request);
        self.actions.asked.insert(
            request,
            Asked {
                session: summary.id.clone(),
                action: action.clone(),
                title: summary.title.clone(),
            },
        );
        self.actions.last_request = Some(request);
        cx.emit(SessionRequest(ActionRequest {
            request,
            session: summary.id.clone(),
            action,
        }));
    }

    /// The engine's answer to a request (or the window's, when there was no
    /// bridge to take it).
    pub fn action_done(
        &mut self,
        request: RequestId,
        outcome: Result<(), ActionError>,
        cx: &mut Context<Self>,
    ) {
        let Some(asked) = self.actions.asked.remove(&request) else {
            return;
        };
        if self.actions.answered.len() == ANSWERS_KEPT {
            self.actions.answered.pop_front();
        }
        self.actions
            .answered
            .push_back((request, asked.action.clone(), outcome));
        match outcome {
            Ok(()) => {
                if asked.action == SessionAction::Archive(true) {
                    self.offer_undo(asked.session, &asked.title, cx);
                } else if asked.action == SessionAction::Archive(false) {
                    self.undo.forget(&asked.session);
                }
            }
            // A read mark the dwell made on its own is not worth a notice
            // while the status bar already says the engine is away.
            Err(ActionError::Unavailable) if asked.action == SessionAction::MarkRead => {}
            Err(error) => {
                let (title, reason) = failure_text(self.strings, &asked.action, error);
                let note = Notification::error(reason)
                    .title(title)
                    .id::<FailureNotice>();
                self.show_notice(note, cx);
                if asked.action == SessionAction::Archive(false) {
                    self.actions.reselect = None;
                }
            }
        }
        cx.notify();
    }

    /// The answer to `request`, once it came.
    pub fn outcome(&self, request: RequestId) -> Option<Result<(), ActionError>> {
        self.actions
            .answered
            .iter()
            .rev()
            .find(|(id, _, _)| *id == request)
            .map(|(_, _, outcome)| *outcome)
    }

    /// What `request` asked for, once answered.
    pub fn asked_action(&self, request: RequestId) -> Option<SessionAction> {
        self.actions
            .answered
            .iter()
            .rev()
            .find(|(id, _, _)| *id == request)
            .map(|(_, action, _)| action.clone())
    }

    /// The interface strings of the panel.
    pub fn strings(&self) -> &'static Strings {
        self.strings
    }

    /// Why the open title field cannot be saved, if it cannot.
    pub fn rename_note(&self) -> Option<SharedString> {
        self.rename.as_ref().and_then(|rename| rename.error.clone())
    }

    /// The newest request the panel made.
    pub fn last_request(&self) -> Option<RequestId> {
        self.actions.last_request
    }

    /// Shows a notice in the window. Deferred: the panel may be inside an
    /// update of the window right now.
    fn show_notice(&self, note: Notification, cx: &mut App) {
        let window = self.window_handle;
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| window.push_notification(note, cx));
        });
    }

    fn close_undo_notice(&self, cx: &mut App) {
        let window = self.window_handle;
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                window.remove_notification::<UndoNotice>(cx);
            });
        });
    }

    fn offer_undo(&mut self, id: SessionId, title: &str, cx: &mut Context<Self>) {
        self.undo.offer(id, Instant::now());
        let text = self.strings.archived_notice.replace("{title}", title);
        let label = self.strings.undo;
        let panel = cx.weak_entity();
        let note = Notification::new()
            .id::<UndoNotice>()
            .message(text)
            .action(move |_, _, _| {
                let panel = panel.clone();
                Button::new("undo-archive")
                    .label(label)
                    .ghost()
                    .on_click(move |_, window, cx| {
                        let _ = panel.update(cx, |this, cx| {
                            this.undo_archive(&UndoArchive, window, cx);
                        });
                    })
            });
        self.show_notice(note, cx);
        // An action keeps a notice up; it goes when the undo does.
        self.actions.undo_expiry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_WINDOW).await;
            let _ = this.update(cx, |this, cx| this.close_undo_notice(cx));
        }));
    }

    /// Selects the session undo brought back, once its row is shown.
    pub(super) fn reselect_returned(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.actions.reselect.clone() else {
            return;
        };
        if self.list.is_shown(&id) {
            self.actions.reselect = None;
            self.heading_cursor = None;
            self.list.select(Some(id));
            if let Some(index) = self.list.selected_index() {
                self.reveal(index);
            }
            cx.notify();
        }
    }

    // --- Marking read ---------------------------------------------------------------

    /// Follows the selection for the read marks; call after anything that
    /// may have moved it without the user opening a session.
    pub(super) fn selection_settled(&mut self, cx: &mut Context<Self>) {
        let selected = self.list.selected().cloned();
        cx.emit(SessionSelected(selected.clone()));
        if selected == self.actions.watched {
            return;
        }
        self.actions.watched = selected;
        let summary = self
            .actions
            .watched
            .as_ref()
            .and_then(|id| self.list.summary_by_id(id));
        let step = self.read.selection_moved(summary, self.window_active);
        self.apply_read_step(step, cx);
    }

    /// The window came to the front or went behind: a dwell starts again or
    /// stops.
    pub(super) fn window_activation_changed(&mut self, active: bool, cx: &mut Context<Self>) {
        self.window_active = active;
        self.actions.watched = None;
        self.selection_settled(cx);
    }

    fn opened(&mut self, cx: &mut Context<Self>) {
        self.actions.watched = self.list.selected().cloned();
        cx.emit(SessionSelected(self.actions.watched.clone()));
        let Some(summary) = self
            .list
            .selected()
            .and_then(|id| self.list.summary_by_id(id))
        else {
            return;
        };
        let step = self.read.opened(summary);
        self.apply_read_step(step, cx);
    }

    fn apply_read_step(&mut self, step: ReadStep, cx: &mut Context<Self>) {
        match step {
            ReadStep::Now(id) => {
                self.actions.read_timer = None;
                if let Some(summary) = self.list.summary_by_id(&id).cloned() {
                    self.request(&summary, SessionAction::MarkRead, cx);
                }
            }
            ReadStep::After { token, delay } => {
                self.actions.read_timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = this.update(cx, |this, cx| {
                        let selected = this
                            .list
                            .selected()
                            .and_then(|id| this.list.summary_by_id(id))
                            .cloned();
                        if let Some(id) =
                            this.read.fire(token, selected.as_ref(), this.window_active)
                            && let Some(summary) = selected.filter(|s| s.id == id)
                        {
                            this.request(&summary, SessionAction::MarkRead, cx);
                        }
                    });
                }));
            }
            ReadStep::Nothing => self.actions.read_timer = None,
        }
    }

    /// A click on a row opened it.
    pub(super) fn clicked_open(&mut self, cx: &mut Context<Self>) {
        self.opened(cx);
    }

    // --- Action handlers ------------------------------------------------------------

    /// Pins or unpins the target session (`Ctrl+Alt+P`).
    pub fn toggle_pin(&mut self, _: &TogglePin, window: &mut Window, cx: &mut Context<Self>) {
        self.take_focus(window, cx);
        if let Some(summary) = self.target(window, cx) {
            self.request(&summary, SessionAction::Pin(!summary.pinned), cx);
        }
    }

    /// Archives the target session, or in the archive view brings it back
    /// (`Ctrl+Shift+A`, `Shift+Backspace`).
    pub fn toggle_archive(
        &mut self,
        _: &ToggleArchive,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        if let Some(summary) = self.target(window, cx) {
            self.request(&summary, SessionAction::Archive(!summary.archived), cx);
        }
    }

    /// Opens the target session (`Enter` in the list): it counts as seen.
    /// On a project's heading `Enter` folds or opens it; on its "N more"
    /// row it lists the rest.
    pub fn open_session(&mut self, _: &OpenSession, window: &mut Window, cx: &mut Context<Self>) {
        self.take_focus(window, cx);
        if let Some(project) = self.more_cursor {
            self.show_all(project, cx);
            return;
        }
        if let Some(group) = self.heading_cursor {
            self.toggle_group(group, window, cx);
            self.moved_by_keys = true;
            return;
        }
        self.opened(cx);
    }

    /// Marks the target session read (its menu).
    pub fn mark_session_read(
        &mut self,
        _: &MarkSessionRead,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(summary) = self.target(window, cx)
            && summary.attention.is_some()
        {
            self.request(&summary, SessionAction::MarkRead, cx);
        }
    }

    /// Brings back the session archived last (`Ctrl+Z` in the panel, the
    /// notice's button), within [`UNDO_WINDOW`].
    pub fn undo_archive(&mut self, _: &UndoArchive, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.undo.take(Instant::now()) else {
            return;
        };
        self.actions.undo_expiry = None;
        self.close_undo_notice(cx);
        let Some(summary) = self.list.summary_by_id(&id).cloned() else {
            return;
        };
        self.take_focus(window, cx);
        self.actions.reselect = Some(id);
        self.request(&summary, SessionAction::Archive(false), cx);
    }

    /// Groups by project, or by state again (`Ctrl+Alt+G`).
    pub fn toggle_grouping(
        &mut self,
        _: &ToggleGrouping,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        // The overview and the projects take turns; grouping by state is
        // picked from the list's filter menu.
        let grouping = match self.list.grouping() {
            Grouping::Overview | Grouping::State => Grouping::Project,
            Grouping::Project => Grouping::Overview,
        };
        self.set_grouping(grouping, cx);
        self.after_view_change(cx);
    }

    /// Shows the archive, or the active sessions again (`Ctrl+Alt+H`).
    pub fn toggle_archive_view(
        &mut self,
        _: &ToggleArchiveView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        let view = match self.list.view() {
            View::Active => View::Archived,
            View::Archived => View::Active,
        };
        self.set_view(view, cx);
    }

    /// Shows `view`, keeping each view's own selection.
    pub fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        if self.list.view() == view {
            return;
        }
        let leaving = self.list.selected().cloned();
        self.list.set_view(view);
        self.heading_cursor = None;
        self.cancel_rename(cx);
        self.refresh_rows(cx);
        let back = std::mem::replace(&mut self.actions.other_view_selection, leaving);
        self.list.select(back);
        self.search_data_changed(cx);
        self.after_view_change(cx);
    }

    fn after_view_change(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.list.selected_index() {
            self.reveal(index);
        }
        self.selection_settled(cx);
        cx.notify();
    }

    /// Lists the folders the engine marked as noise (in one folded group at
    /// the bottom) or leaves them out again; kept for the next run.
    pub fn toggle_hidden_folders(
        &mut self,
        _: &ToggleHiddenFolders,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        let show = !self.list.show_hidden();
        self.list.set_show_hidden(show);
        self.refresh_rows(cx);
        self.search_data_changed(cx);
        self.folds_changed(cx);
        self.after_view_change(cx);
    }

    /// Picks the grouping and view of one switch segment.
    fn pick_segment(&mut self, segment: Segment, window: &mut Window, cx: &mut Context<Self>) {
        self.take_focus(window, cx);
        match segment {
            Segment::Overview | Segment::State | Segment::Projects => {
                let grouping = match segment {
                    Segment::State => Grouping::State,
                    Segment::Projects => Grouping::Project,
                    _ => Grouping::Overview,
                };
                self.set_view(View::Active, cx);
                if self.list.grouping() != grouping {
                    self.set_grouping(grouping, cx);
                }
            }
            Segment::Archive => self.set_view(View::Archived, cx),
        }
        self.after_view_change(cx);
    }

    // --- Renaming ---------------------------------------------------------------------

    /// Opens the title field in the target row (`F2`, `Ctrl+Alt+R`).
    pub fn rename_session(
        &mut self,
        _: &RenameSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(summary) = self.target(window, cx) else {
            return;
        };
        let Some(key) = self.list.key_of(&summary.id) else {
            return;
        };
        // The row has to be there to type into: leave search for the list.
        if self.is_searching() {
            self.list.select(Some(summary.id.clone()));
            self.set_query("", window, cx);
        }
        let placeholder = self.strings.rename_placeholder;
        let title = summary.title.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(title)
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        let blur = cx.subscribe_in(
            &input,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur) {
                    this.rename_blurred(window, cx);
                }
            },
        );
        self.rename = Some(Rename {
            key,
            id: summary.id,
            input,
            error: None,
            _blur: blur,
        });
        let step = self.gate.set_editing(true);
        self.apply_freeze(step, cx);
        if let Some(index) = self.list.selected_index() {
            self.reveal(index);
        }
        cx.notify();
    }

    /// Replaces the text in the open title field, as typing would.
    pub fn set_rename_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(rename) = &self.rename {
            rename
                .input
                .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
        }
    }

    /// Whether a title field is open.
    pub fn is_renaming(&self) -> bool {
        self.rename.is_some()
    }

    /// `Enter` in the title field: saves it, unless it is too long.
    pub fn rename_confirm(
        &mut self,
        _: &RenameConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.save_rename(cx) {
            self.focus_handle.focus(window, cx);
        }
    }

    /// `Esc` in the title field: closes it without saving.
    pub fn rename_cancel(&mut self, _: &RenameCancel, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_rename(cx);
        self.focus_handle.focus(window, cx);
    }

    /// Focus left the field another way (a click elsewhere): save, as
    /// Explorer does; a title that is too long keeps the field open.
    fn rename_blurred(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.save_rename(cx);
    }

    /// Sends the field's title and closes it. Returns whether it closed.
    fn save_rename(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(rename) = &mut self.rename else {
            return false;
        };
        let text = rename.input.read(cx).value();
        let title = match title_for_rename(&text) {
            Ok(title) => title,
            Err(too_long) => {
                let note = self
                    .strings
                    .rename_too_long
                    .replace("{max}", &super::edit::MAX_TITLE_CHARS.to_string())
                    .replace("{count}", &too_long.chars.to_string());
                rename.error = Some(note.into());
                cx.notify();
                return false;
            }
        };
        let id = rename.id.clone();
        self.cancel_rename(cx);
        if let Some(summary) = self.list.summary_by_id(&id).cloned()
            && title.as_deref() != Some(summary.title.as_str())
        {
            self.request(&summary, SessionAction::Rename(title), cx);
        }
        true
    }

    /// Closes the field, if open, without saving.
    pub(super) fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        if self.rename.take().is_some() {
            let step = self.gate.set_editing(false);
            self.apply_freeze(step, cx);
            cx.notify();
        }
    }

    /// The field closes when its session leaves the view.
    pub(super) fn check_rename(&mut self, cx: &mut Context<Self>) {
        if let Some(rename) = &self.rename
            && !self.list.is_shown(&rename.id)
        {
            self.cancel_rename(cx);
        }
    }

    /// The title field for the row being renamed.
    pub(super) fn rename_field(&self, rename: &Rename, cx: &mut Context<Self>) -> AnyElement {
        div()
            .key_context(RENAME_CONTEXT)
            .on_action(cx.listener(Self::rename_confirm))
            .on_action(cx.listener(Self::rename_cancel))
            .w_full()
            .child(Input::new(&rename.input).appearance(false).xsmall())
            .into_any_element()
    }

    // --- The action menu ----------------------------------------------------------------

    /// Opens the target row's menu below it (`Shift+F10`, the menu key).
    pub fn open_session_menu(
        &mut self,
        _: &OpenSessionMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.list.selected_index() else {
            return;
        };
        self.reveal(index);
        let at = match self.list_state.bounds_for_item(index) {
            Some(bounds) => point(
                bounds.left() + px(MENU_INSET_PX),
                bounds.bottom() - px(MENU_INSET_PX),
            ),
            None => self.list_state.viewport_bounds().origin,
        };
        self.open_menu_at(at, window, cx);
    }

    /// A right click on a row: select it and open its menu at the pointer.
    pub(super) fn row_menu_requested(
        &mut self,
        key: SessionKey,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        self.heading_cursor = None;
        self.more_cursor = None;
        let id = self.list.summary(key).map(|summary| summary.id.clone());
        // A right click keeps the row it was made on, when that row is
        // already selected.
        if self.list.selected() != id.as_ref() {
            self.list.select(id);
        }
        self.selection_settled(cx);
        self.open_menu_at(at, window, cx);
    }

    fn open_menu_at(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(summary) = self.target(window, cx) else {
            return;
        };
        let s = self.strings;
        let panel = self.focus_handle.clone();
        let archive_view = self.list.view() == View::Archived;
        let grouping = self.list.grouping();
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            let menu = menu
                .action_context(panel)
                .menu(
                    if summary.pinned {
                        s.action_unpin
                    } else {
                        s.action_pin
                    },
                    Box::new(TogglePin),
                )
                .menu(s.action_rename, Box::new(RenameSession))
                .menu(s.split.open_beside, Box::new(crate::split::OpenBeside));
            let menu = if summary.attention.is_some() {
                menu.menu(s.action_mark_read, Box::new(MarkSessionRead))
            } else {
                menu
            };
            menu.separator()
                .menu(
                    if archive_view {
                        s.action_unarchive
                    } else {
                        s.action_archive
                    },
                    Box::new(ToggleArchive),
                )
                .separator()
                .menu(
                    match grouping {
                        Grouping::Overview | Grouping::State => s.action_group_by_project,
                        Grouping::Project => s.action_group_by_state,
                    },
                    Box::new(ToggleGrouping),
                )
                .menu(
                    if archive_view {
                        s.action_show_active
                    } else {
                        s.action_show_archive
                    },
                    Box::new(ToggleArchiveView),
                )
        });
        let dismiss = cx.subscribe_in(
            &menu,
            window,
            |this: &mut Self, _, _: &DismissEvent, _, cx| {
                this.row_menu = None;
                cx.notify();
            },
        );
        menu.focus_handle(cx).focus(window, cx);
        self.row_menu = Some(RowMenu {
            menu,
            at,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    /// Whether a row's action menu is open.
    pub fn is_menu_open(&self) -> bool {
        self.row_menu.is_some()
    }

    /// The open menu, drawn above everything at its place in the window.
    pub(super) fn menu_layer(&self) -> Option<AnyElement> {
        let menu = self.row_menu.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(menu.at)
                    .snap_to_window_with_margin(px(MENU_INSET_PX))
                    .child(menu.menu.clone()),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    // --- What the list shows ------------------------------------------------------------

    /// The button next to the search field: what the list shows (overview,
    /// by state, by project, the archive). Lit while the list shows other
    /// than the overview.
    pub(super) fn filter_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let tone = Tone::of(cx);
        let lit = self.list.show_hidden()
            || self.list.view() == View::Archived
            || self.list.grouping() != Grouping::Overview;
        let tip = self.strings.sidebar.filter;
        let view = cx.entity();
        div()
            .id("list-filter")
            .flex_none()
            .size(lp(28.))
            .rounded(lp(7.))
            .flex()
            .items_center()
            .justify_center()
            .when(lit, |button| button.bg(tone.selected()))
            .hover(|button| button.bg(tone.hover()))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
            })
            .child(
                Icon::new(IconName::ListFilter)
                    .size(lp(15.))
                    .text_color(if lit { tone.text } else { tone.muted }),
            )
            .on_click(move |event, window, cx| {
                let at = event.position();
                view.update(cx, |this, cx| this.open_filter_menu(at, window, cx));
            })
            .into_any_element()
    }

    /// The menu of [`Sidebar::filter_button`], at `at`.
    fn open_filter_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let s = &self.strings.sidebar;
        let current = match (self.list.view(), self.list.grouping()) {
            (View::Archived, _) => Segment::Archive,
            (View::Active, Grouping::Overview) => Segment::Overview,
            (View::Active, Grouping::State) => Segment::State,
            (View::Active, Grouping::Project) => Segment::Projects,
        };
        let archive = s
            .show_archive
            .replace("{n}", &self.list.archived_count().to_string());
        let items = [
            (Segment::Overview, SharedString::from(s.show_overview)),
            (Segment::State, s.show_states.into()),
            (Segment::Projects, s.show_projects.into()),
            (Segment::Archive, archive.into()),
        ];
        let hidden_label = SharedString::from(s.show_hidden);
        let hidden_on = self.list.show_hidden();
        let panel = cx.entity().downgrade();
        let menu = PopupMenu::build(window, cx, move |mut menu, _, _| {
            for (segment, label) in items.clone() {
                if segment == Segment::Archive {
                    menu = menu.separator();
                }
                let panel = panel.clone();
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .checked(segment == current)
                        .on_click(move |_, window, cx| {
                            let _ = panel.update(cx, |this, cx| {
                                this.pick_segment(segment, window, cx);
                            });
                        }),
                );
            }
            let panel = panel.clone();
            menu.separator().item(
                PopupMenuItem::new(hidden_label.clone())
                    .checked(hidden_on)
                    .on_click(move |_, window, cx| {
                        let _ = panel.update(cx, |this, cx| {
                            this.toggle_hidden_folders(&ToggleHiddenFolders, window, cx)
                        });
                    }),
            )
        });
        let dismiss = cx.subscribe_in(
            &menu,
            window,
            |this: &mut Self, _, _: &DismissEvent, _, cx| {
                this.row_menu = None;
                cx.notify();
            },
        );
        menu.focus_handle(cx).focus(window, cx);
        self.row_menu = Some(RowMenu {
            menu,
            at,
            _dismiss: dismiss,
        });
        cx.notify();
    }

    /// Over the list in the archive: what is shown and the way back.
    pub(super) fn archive_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.list.view() != View::Archived {
            return None;
        }
        let tone = Tone::of(cx);
        let s = &self.strings.sidebar;
        let view = cx.entity();
        Some(
            h_flex()
                .flex_shrink_0()
                .mx(lp(8.))
                .mt(lp(8.))
                .h(lp(24.))
                .px(lp(10.))
                .gap(lp(6.))
                .items_center()
                .text_size(lp(13.))
                .child(
                    div()
                        .flex_1()
                        .font_weight(crate::theme::fonts::EMPHASIS)
                        .text_color(tone.muted)
                        .child(format!(
                            "{} · {}",
                            s.archive_title,
                            self.list.archived_count()
                        )),
                )
                .child(
                    div()
                        .id("archive-back")
                        .px(lp(6.))
                        .rounded(lp(6.))
                        .text_color(tone.text2)
                        .hover(|back| back.bg(tone.hover()))
                        .child(s.archive_back)
                        .on_click(move |_, window, cx| {
                            view.update(cx, |this, cx| {
                                this.pick_segment(Segment::Overview, window, cx);
                            });
                        }),
                )
                .into_any_element(),
        )
    }

    /// Under the list: a new session with its key, and the settings.
    pub(super) fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let tone = Tone::of(cx);
        let s = &self.strings.sidebar;
        let tip = s.settings;
        h_flex()
            .flex_none()
            .h(lp(48.))
            .px(lp(8.))
            .gap(lp(4.))
            .items_center()
            .border_t_1()
            .border_color(tone.line)
            .child(
                h_flex()
                    .id("new-session")
                    .flex_1()
                    .min_w_0()
                    .h(lp(32.))
                    .px(lp(10.))
                    .gap(lp(9.))
                    .items_center()
                    .rounded(lp(8.))
                    .hover(|button| button.bg(tone.hover()))
                    .child(
                        Icon::new(IconName::SquarePen)
                            .size(lp(15.))
                            .text_color(tone.text2),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(lp(14.))
                            .text_color(tone.text)
                            .child(s.new_session),
                    )
                    .child(key_cap(&tone, s.new_session_key))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(
                            Box::new(crate::new_session::view::StartNewSession),
                            cx,
                        );
                    }),
            )
            .child(
                div()
                    .id("open-settings")
                    .flex_none()
                    .size(lp(32.))
                    .rounded(lp(7.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|button| button.bg(tone.hover()))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                    })
                    .child(
                        Icon::new(IconName::Settings)
                            .size(lp(16.))
                            .text_color(tone.muted),
                    )
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::settings_view::ShowSettings), cx);
                    }),
            )
            .into_any_element()
    }
}

/// What the list shows, as its filter menu offers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Segment {
    Overview,
    State,
    Projects,
    Archive,
}

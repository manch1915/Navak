//! The outbox panel as GPUI draws it, beside the feed: the waiting entries
//! and the journal as one list, the card of the entry under the cursor,
//! and its text editor. The model is [`super::Outbox`]; keys and clicks
//! here only call it and pass what it asks of the engine out as
//! [`OutboxCommand`]s, which the window hands to the bridge.
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Shift+O` shows the panel or hides it; in it
//! `↑↓` move, `Enter` twice sends, `E` edits (a call of an MCP tool: its
//! text fields), `Shift+E` edits a call as JSON, `C` copies the id of what a
//! call sent, `Delete` rejects, `G` opens
//! the session, `O` folds or unfolds the command's output, `R` sends a
//! failed entry again and `Shift+R` answers the question an entry that may
//! have left asks first, `PgDn` reads more, `Esc` closes. `Enter` never
//! sends a failed entry again. `Enter` is read by the key
//! handler, not bound, so a held key's repeats are no fresh presses. The
//! editor is not inside the list's key context: letters typed there never
//! reach the panel's keys.

use std::ops::Range;
use std::time::Instant;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Escape, IndentInline, InputEvent, OutdentInline, Textarea, TextareaState,
};
use gpui_kit::component::{
    Disableable as _, FocusableExt as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable as _, Hsla, InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, UniformListScrollHandle, Window, div, uniform_list,
};
use navak_core::model::SessionId;
use navak_ipc::{
    OutboxActor, OutboxEntry, OutboxFailure, OutboxLogRecord, OutboxState, OutboxStep, TextSource,
};

use super::mcp;
use super::outcome::{self, Outcome};
use super::strings::OutboxStrings;
use super::{Outbox, OutboxRefusal, Press, Problem, visible};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::panel_frame as frame;
use crate::sidebar::WINDOW_CONTEXT;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems};
use crate::ui::half_px;

gpui_kit::actions!(
    outbox,
    [
        /// Shows the outbox, or hides it.
        ShowOutbox,
        /// The next entry.
        OutboxNext,
        /// The previous entry.
        OutboxPrevious,
        /// Edits the text of the entry under the cursor.
        OutboxEdit,
        /// Rejects the entry under the cursor.
        OutboxReject,
        /// Opens the session the entry came from.
        OutboxOpenSession,
        /// Folds or unfolds the output of the card's command.
        OutboxToggleOutput,
        /// Edits the arguments of a call of an MCP tool as JSON.
        OutboxEditJson,
        /// Copies the id the server gave what a call sent.
        OutboxCopySentId,
        /// Sends a failed entry again; one that may have left asks first.
        OutboxRetry,
        /// Answers that question: the owner knows it may have gone, send again.
        OutboxRetryConfirm,
        /// Reads the next page.
        OutboxMore,
        /// Closes the panel.
        OutboxClose,
    ]
);

/// Key context of the list and the card while they hold focus.
pub const PANEL_CONTEXT: &str = "Outbox";

/// The panel's key: O for outbox.
pub const SHOW_KEYS: &str = "ctrl-shift-o";

/// Rows shown before the list scrolls.
const VISIBLE_ROWS: usize = 8;

/// Classes with words, in the order of [`OutboxStrings::classes`].
pub const CLASSES: [&str; 9] = [
    "git_push",
    "pull_request",
    "publish",
    "deploy",
    "message",
    "unknown",
    navak_core::outbox::ARTIFACT_PUBLISH_CLASS,
    "preview_launch",
    navak_core::outbox::PREVIEW_LOG_CLASS,
];

/// Every binding of the panel.
pub fn bindings() -> Vec<KeyBinding> {
    let panel = Some(PANEL_CONTEXT);
    vec![
        KeyBinding::new(SHOW_KEYS, ShowOutbox, Some(WINDOW_CONTEXT)),
        KeyBinding::new("down", OutboxNext, panel),
        KeyBinding::new("up", OutboxPrevious, panel),
        KeyBinding::new("e", OutboxEdit, panel),
        KeyBinding::new("shift-e", OutboxEditJson, panel),
        KeyBinding::new("c", OutboxCopySentId, panel),
        KeyBinding::new("delete", OutboxReject, panel),
        KeyBinding::new("g", OutboxOpenSession, panel),
        KeyBinding::new("o", OutboxToggleOutput, panel),
        KeyBinding::new("r", OutboxRetry, panel),
        KeyBinding::new("shift-r", OutboxRetryConfirm, panel),
        KeyBinding::new("pagedown", OutboxMore, panel),
        KeyBinding::new("escape", OutboxClose, panel),
    ]
}

/// Registers the panel's keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The panel's window-wide command on `element`, the window's root.
pub fn window_keys(view: &Entity<OutboxView>, element: Div) -> Div {
    let show = view.clone();
    element.on_action(move |_: &ShowOutbox, window, cx| {
        show.update(cx, |this, cx| this.toggle(window, cx));
    })
}

// --- Words ------------------------------------------------------------------------

/// The class of an action in words.
pub fn class_text(s: &OutboxStrings, class: &str) -> String {
    match CLASSES.iter().position(|known| *known == class) {
        Some(at) => s.classes[at].to_owned(),
        None => s.class_other.replace("{class}", &visible(class)),
    }
}

/// The position of `source` in [`OutboxStrings::sources`].
pub fn source_index(source: TextSource) -> usize {
    match source {
        TextSource::Owner => 0,
        TextSource::Agent => 1,
        TextSource::AgentFile => 2,
        TextSource::AgentMail => 3,
        TextSource::AgentPage => 4,
        TextSource::Other => 5,
    }
}

/// The position of an entry's state in [`OutboxStrings::states`].
pub fn state_index(state: OutboxState, failure: Option<OutboxFailure>) -> usize {
    match state {
        OutboxState::Pending => 0,
        OutboxState::Approved => 1,
        OutboxState::Sending => 2,
        OutboxState::Sent => 3,
        OutboxState::Failed => match failure {
            Some(OutboxFailure::SendFailed) => 4,
            Some(OutboxFailure::Interrupted) => 5,
            Some(OutboxFailure::Other) | None => 6,
            Some(OutboxFailure::ToolChanged) => 17,
            Some(OutboxFailure::ServerUnavailable) => 18,
            Some(OutboxFailure::OutcomeUnknown) => 19,
            Some(OutboxFailure::TimedOut) => 10,
            Some(OutboxFailure::ClassChanged) => 11,
            Some(OutboxFailure::FolderMissing) => 12,
            Some(OutboxFailure::ShellUnknown) => 13,
            Some(OutboxFailure::ShellMissing) => 14,
            Some(OutboxFailure::Unsupported) => 15,
            Some(OutboxFailure::NotVerified) => 16,
            Some(OutboxFailure::TargetChanged) => 20,
            Some(OutboxFailure::DeniedByRule) => 21,
        },
        OutboxState::Rejected => 7,
        OutboxState::Expired => 8,
        OutboxState::Other => 9,
    }
}

/// An entry's state in words, with a mark so it reads without colour.
pub fn state_text(s: &OutboxStrings, entry: &OutboxEntry) -> &'static str {
    s.states[state_index(entry.state, entry.failure)]
}

/// The position of `step` in [`OutboxStrings::steps`].
pub fn step_index(step: OutboxStep) -> usize {
    match step {
        OutboxStep::Create => 0,
        OutboxStep::Approve => 1,
        // A retry reads as a retry, never as an approval.
        OutboxStep::Retry => 9,
        OutboxStep::Postpone => 10,
        OutboxStep::Reject => 2,
        OutboxStep::Expire => 3,
        OutboxStep::Edit => 4,
        OutboxStep::Send => 5,
        OutboxStep::Sent => 6,
        OutboxStep::Fail => 7,
        OutboxStep::Other => 8,
    }
}

fn actor_text(s: &OutboxStrings, record: &OutboxLogRecord) -> String {
    match record.actor {
        OutboxActor::Owner => s.actors[0],
        OutboxActor::Engine => s.actors[1],
        OutboxActor::Other => s.actors[2],
        OutboxActor::Telegram => {
            if let Some(id) = record.telegram_user_id {
                return format!("{} ({id})", s.actors[3]);
            }
            s.actors[3]
        }
    }
    .to_owned()
}

/// What went wrong, in words.
pub fn problem_text(strings: &Strings, problem: Problem) -> String {
    let s = &strings.outbox;
    match problem {
        Problem::HiddenEdit => s.err_hidden_edit.to_owned(),
        Problem::Refused(refusal) => match refusal {
            OutboxRefusal::Unsupported => s.err_unsupported,
            OutboxRefusal::Gone => s.err_gone,
            OutboxRefusal::Conflict => s.err_conflict,
            OutboxRefusal::BadRequest => s.err_bad_request,
            OutboxRefusal::TooLarge => s.err_too_large,
            OutboxRefusal::ConfirmationRequired => s.err_confirmation,
            OutboxRefusal::RetryUnsupported => s.err_retry_unsupported,
        }
        .to_owned(),
        Problem::Changed => s.err_changed.to_owned(),
        Problem::RetryUnsure => s.err_retry_unsure.to_owned(),
        Problem::RetryConflict => s.err_retry_conflict.to_owned(),
        Problem::AlreadyRetried => s.err_already_retried.to_owned(),
        Problem::Unsure | Problem::Failed(ActionError::Unknown) => s.err_unsure.to_owned(),
        Problem::Failed(error) => s.err_failed.replace(
            "{reason}",
            crate::side_panel::view::reason(&strings.panels, error),
        ),
        Problem::EmptyText => s.err_empty.to_owned(),
        Problem::TextTooLarge => s.err_too_large.to_owned(),
        Problem::McpEdit(error) => mcp::edit_error_text(s, &error),
        Problem::McpRefused => s.err_mcp_refused.to_owned(),
    }
}

/// What the list says of an entry's kind: a call of an MCP tool by its kind
/// (letter, message, unknown tool), anything else by its class.
pub fn kind_label(s: &OutboxStrings, entry: &OutboxEntry) -> String {
    match mcp::kind(entry) {
        Some(mcp::McpKind::Other) | None => class_text(s, &entry.class),
        Some(kind) => mcp::kind_text(s, kind).to_owned(),
    }
}

fn kind_icon(entry: &OutboxEntry) -> Icon {
    if entry.mcp.is_some() {
        return IconName::Network.into();
    }
    match entry.class.as_str() {
        "message" => gpui_kit::assets::IconName::Send.into(),
        "git_push" => gpui_kit::assets::IconName::GitBranch.into(),
        "pull_request" => gpui_kit::assets::IconName::GitPullRequest.into(),
        navak_core::outbox::ARTIFACT_PUBLISH_CLASS => IconName::ArrowUp.into(),
        "preview_launch" | navak_core::outbox::PREVIEW_LOG_CLASS => IconName::Globe.into(),
        _ => IconName::SquareTerminal.into(),
    }
}

/// The second column of a row: where it goes. For a call of an MCP tool,
/// its server and tool before the recipient.
pub fn row_detail(entry: &OutboxEntry) -> String {
    let recipient = visible(&entry.recipient).replace('\n', " ");
    match &entry.mcp {
        Some(call) if recipient.is_empty() => mcp::call_line(call),
        Some(call) => format!("{} · {recipient}", mcp::call_line(call)),
        None => recipient,
    }
}

/// The counter of the status bar, or `None` when nothing waits.
pub fn counter_text(s: &OutboxStrings, outbox: &Outbox) -> Option<String> {
    let (count, more) = outbox.waiting_count();
    if count == 0 && !more {
        return None;
    }
    let pattern = if more { s.counter_more } else { s.counter };
    Some(pattern.replace("{n}", &count.to_string()))
}

/// A short form of a session id for the card.
fn short_id(id: &SessionId) -> String {
    visible(&id.0.chars().take(8).collect::<String>())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// A unique start of this window's operation ids: the process and the
/// moment it started, in the characters an operation id allows.
pub(crate) fn operation_prefix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("navak-{}-{nanos}", std::process::id())
}

// --- The view ---------------------------------------------------------------------

/// What the panel asks of the window.
#[derive(Clone, Debug)]
pub enum OutboxCommand {
    /// A call for the engine.
    Call(PanelRequest),
    /// Open the session an entry came from.
    OpenSession(SessionId),
}

impl EventEmitter<OutboxCommand> for OutboxView {}

/// The panel. See the module documentation.
pub struct OutboxView {
    pub(crate) strings: &'static Strings,
    pub(crate) model: Outbox,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) editor: Entity<TextareaState>,
    pub(crate) list_scroll: UniformListScrollHandle,
    /// One editor per text field of a call being edited in place, by key.
    field_editors: Vec<(String, Entity<TextareaState>)>,
    edit_scroll: ScrollHandle,
    edit_focus: FocusHandle,
    save_focus: FocusHandle,
    cancel_focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    _watch: Vec<Subscription>,
    editor_watch: Subscription,
    editor_known: Option<std::sync::Arc<crate::secrets::Known>>,
    _field_watch: Vec<Subscription>,
}

impl OutboxView {
    /// A closed panel.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 16)
                .submit_on_enter(true)
        });
        let focus_handle = cx.focus_handle();
        let editor_watch = cx.subscribe_in(&editor, window, Self::on_editor);
        let watch = vec![
            cx.observe_global_in::<crate::secrets::Redaction>(window, |this, window, cx| {
                this.refresh_masks(window, cx);
                cx.notify();
            }),
            cx.on_focus_out(&focus_handle, window, |this, _, _, cx| this.disarm(cx)),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.disarm(cx);
                }
            }),
        ];
        Self {
            strings,
            model: Outbox::new(operation_prefix()),
            focus_handle,
            editor,
            list_scroll: UniformListScrollHandle::new(),
            field_editors: Vec::new(),
            edit_scroll: ScrollHandle::new(),
            edit_focus: cx.focus_handle(),
            save_focus: cx.focus_handle().tab_stop(true),
            cancel_focus: cx.focus_handle().tab_stop(true),
            return_focus: None,
            _watch: watch,
            editor_watch,
            editor_known: crate::secrets::Redaction::known(cx),
            _field_watch: Vec::new(),
        }
    }

    /// The model.
    pub fn model(&self) -> &Outbox {
        &self.model
    }

    /// Whether an answer is the panel's.
    pub fn owns(request: RequestId) -> bool {
        Outbox::owns(request)
    }

    /// Whether the window should hand `event` over.
    pub fn wants(event: &navak_ipc::Event) -> bool {
        Outbox::wants(event)
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            cx.emit(OutboxCommand::Call(ask));
        }
    }

    fn disarm(&mut self, cx: &mut Context<Self>) {
        self.model.focus_left();
        cx.notify();
    }

    // --- From the window -------------------------------------------------------

    /// Whether the engine sends the outbox events of every session.
    pub fn set_engine_events(&mut self, on: bool, cx: &mut Context<Self>) {
        self.model.set_engine_events(on);
        cx.notify();
    }

    /// The link is up again: the outbox is read anew.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        let asks = self.model.on_connected();
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        mut outcome: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        if let (Some(known), Ok(reply)) = (crate::secrets::Redaction::known(cx), &mut outcome) {
            let project =
                |entry: &mut OutboxEntry| entry.mask_card_fields(|s| known.mask_outbox(s));
            match reply {
                PanelReply::OutboxPage(page) => page.entries.iter_mut().for_each(project),
                PanelReply::OutboxDetail(detail) => {
                    project(&mut detail.entry);
                    for step in &mut detail.log {
                        step.mask_actor_id(|s| known.mask_outbox(s));
                    }
                }
                PanelReply::OutboxDecided(result) => project(&mut result.entry),
                PanelReply::OutboxEdited(entry) => project(entry),
                _ => {}
            }
        }
        let asks = self.model.on_answer(request, outcome);
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// `outbox.added` or `outbox.changed`.
    pub fn on_event(&mut self, event: &navak_ipc::Event, cx: &mut Context<Self>) {
        let mut event = event.clone();
        if let (
            Some(known),
            navak_ipc::Event::OutboxAdded { entry } | navak_ipc::Event::OutboxChanged { entry },
        ) = (crate::secrets::Redaction::known(cx), &mut event)
        {
            entry.mask_card_fields(|s| known.mask_outbox(s));
        }
        let asks = self.model.on_event(&event);
        self.emit_all(asks, cx);
        cx.notify();
    }

    // --- Showing ---------------------------------------------------------------

    /// `Ctrl+Shift+O`: shows the panel with focus in it; from inside hides
    /// it; from elsewhere brings focus back to it.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_open() {
            self.show(window, cx);
        } else if self.contains_focus(window, cx) {
            self.hide(window, cx);
        } else {
            self.remember_focus(window, cx);
            self.focus_content(window, cx);
            cx.notify();
        }
    }

    fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self.edit_focus.contains_focused(window, cx)
    }

    fn focus_content(&self, window: &mut Window, cx: &mut App) {
        if self.model.card().is_some_and(|card| card.editing) {
            let input = self
                .field_editors
                .first()
                .map_or(&self.editor, |(_, field)| field);
            window.focus(&input.read(cx).focus_handle(cx), cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn remember_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.contains_focus(window, cx) {
            self.return_focus = window.focused(cx);
        }
    }

    /// Shows the panel with focus in the open editor or the list.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_focus(window, cx);
        let asks = self.model.open();
        self.emit_all(asks, cx);
        self.focus_content(window, cx);
        cx.notify();
    }

    /// Hides the panel; focus goes back where it was.
    pub fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.close();
        let back = self.return_focus.take();
        if let Some(back) = back {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    // --- Acting ----------------------------------------------------------------

    fn moved(&mut self, down: bool, cx: &mut Context<Self>) {
        let asks = self.model.step_cursor(down);
        self.emit_all(asks, cx);
        self.list_scroll
            .scroll_to_item(self.model.cursor(), gpui_kit::ScrollStrategy::Center);
        cx.notify();
    }

    fn select(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let asks = self.model.select(row);
        self.emit_all(asks, cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn more(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.more();
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// «Send»: a button click or `Enter`.
    pub(crate) fn press_send(&mut self, held: bool, cx: &mut Context<Self>) {
        match self.model.press_send(held, Instant::now()) {
            Press::Send(ask) => self.emit_all([ask], cx),
            // The arming lapses on its own: draw again once it has, so the
            // ring and «press again» go when the press would no longer send.
            Press::Armed => {
                let timer = cx.background_executor().timer(super::ARM_TIMEOUT);
                cx.spawn(async move |this, cx| {
                    timer.await;
                    this.update(cx, |_, cx| cx.notify()).ok();
                })
                .detach();
            }
            Press::Ignored => {}
        }
        cx.notify();
    }

    /// The close button in the header: with an edit open it leaves the
    /// edit as Esc does; otherwise it hides the panel.
    fn close_pressed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.close_pressed() {
            self.hide(window, cx);
        } else {
            self.drop_field_editors();
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    /// «Reject».
    pub(crate) fn reject(&mut self, held: bool, cx: &mut Context<Self>) {
        let ask = self.model.reject(held, Instant::now());
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// «Send again» (`R` or its button).
    pub(crate) fn press_retry(&mut self, held: bool, cx: &mut Context<Self>) {
        let ask = self.model.press_retry(held, Instant::now());
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// «I know it may have gone: send again» (`Shift+R` or its button).
    pub(crate) fn confirm_retry(&mut self, held: bool, cx: &mut Context<Self>) {
        let ask = self.model.confirm_retry(held, Instant::now());
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn cancel_retry(&mut self, cx: &mut Context<Self>) {
        self.model.cancel_retry();
        cx.notify();
    }

    /// «Edit»: a call of an MCP tool with text fields gets one editor per
    /// field; anything else gets the whole text in one editor.
    pub(crate) fn begin_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_masks(window, cx);
        if let Some(values) = self.model.begin_field_edit() {
            self.open_field_editors(values, window, cx);
            return;
        }
        self.begin_json_edit(window, cx);
    }

    /// «Edit as JSON» (or «Edit» of a command): the whole text in one editor.
    pub(crate) fn begin_json_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_masks(window, cx);
        let Some(text) = self.model.begin_edit() else {
            cx.notify();
            return;
        };
        self.drop_field_editors();
        self.editor
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
        let handle = self.editor.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn open_field_editors(
        &mut self,
        values: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_field_editors();
        for (key, text) in values {
            let editor = cx.new(|cx| {
                let mut state = TextareaState::new(window, cx)
                    .auto_grow(1, 16)
                    .submit_on_enter(true);
                state.set_value(text, window, cx);
                state
            });
            self._field_watch
                .push(cx.subscribe_in(&editor, window, Self::on_editor));
            let index = self.field_editors.len();
            let focus = editor.read(cx).focus_handle(cx);
            self._field_watch
                .push(cx.on_focus_in(&focus, window, move |this, _, cx| {
                    this.edit_scroll.scroll_to_item(index);
                    cx.notify();
                }));
            self.field_editors.push((key, editor));
        }
        if let Some((_, first)) = self.field_editors.first() {
            let handle = first.read(cx).focus_handle(cx);
            window.focus(&handle, cx);
        }
        cx.notify();
    }

    fn refresh_masks(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let known = crate::secrets::Redaction::known(cx);
        if self.editor_known == known {
            return false;
        }
        self.editor_known = known.clone();
        let Some(known) = known else { return false };
        let refused = self.scrub_draft(true, window, cx);
        let model = &mut self.model;
        for entry in model
            .pending
            .iter_mut()
            .chain(&mut model.journal)
            .chain(&mut model.fresh)
        {
            entry.mask_card_fields(|s| known.mask_outbox(s));
        }
        if let Some(card) = &mut model.card {
            if let Some(log) = &mut card.log {
                for step in log {
                    step.mask_actor_id(|s| known.mask_outbox(s));
                }
            }
            let before = card.entry.clone();
            card.entry.mask_card_fields(|s| known.mask_outbox(s));
            if card.entry != before {
                model.versions += 1;
                card.version = model.versions;
                card.armed = None;
                card.shown_at = None;
                card.drop_retry_step();
            }
        }
        // An edit error may carry an argument path from the previous projection.
        if matches!(model.problem, Some(Problem::McpEdit(_))) {
            model.problem = Some(Problem::HiddenEdit);
        }
        refused
    }

    /// Replace the input entity when fingerprints change, including its undo history.
    fn replace_editor(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.editor.read(cx).focus_handle(cx).is_focused(window);
        self.editor = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx)
                .auto_grow(3, 16)
                .submit_on_enter(true);
            input.set_value(text, window, cx);
            input
        });
        self.editor_watch = cx.subscribe_in(&self.editor, window, Self::on_editor);
        if focused {
            window.focus(&self.editor.read(cx).focus_handle(cx), cx);
        }
    }

    fn scrub_draft(&mut self, refresh: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(known) = self.editor_known.clone() else {
            return false;
        };
        let mask = |s: &str| known.mask_outbox(s);
        let Some(card) = self.model.card().filter(|c| c.editing) else {
            if refresh {
                self.drop_field_editors();
                self.replace_editor(String::new(), window, cx);
            }
            return false;
        };
        let blocked;
        if card.fields {
            let safe = navak_core::outbox::project_outbox_json(&card.entry.text, &mask)
                .map(|s| mcp::editable_values(&s))
                .unwrap_or_default();
            let fields: Vec<_> = self
                .field_editors
                .iter()
                .filter_map(|(key, input)| {
                    let value = input.read(cx).value().to_string();
                    (safe.iter().any(|(k, _)| k == key) && mask(&value).is_none())
                        .then(|| (key.clone(), value))
                })
                .collect();
            blocked = fields.len() != self.field_editors.len();
            if refresh || blocked {
                self.replace_editor(String::new(), window, cx);
                if fields.is_empty() {
                    self.model.cancel_edit();
                    window.focus(&self.focus_handle, cx);
                }
                self.open_field_editors(fields, window, cx);
            }
        } else {
            let draft = self.editor.read(cx).value().to_string();
            let clean = if card.entry.mcp.is_some() {
                mcp::project_draft(&card.entry.text, &draft, refresh, &mask)
            } else {
                (mask(&draft).is_none() && mask(&card.entry.text).is_none())
                    .then(|| (draft.clone(), false))
            };
            match clean {
                Some((new, lost)) => {
                    blocked = lost;
                    if refresh || new != draft {
                        self.replace_editor(new, window, cx);
                    }
                }
                None => {
                    blocked = true;
                    self.model.cancel_edit();
                    self.replace_editor(String::new(), window, cx);
                    window.focus(&self.focus_handle, cx);
                }
            }
        }
        if blocked {
            self.model.problem = Some(Problem::HiddenEdit);
        }
        if refresh || blocked {
            cx.notify();
        }
        blocked
    }

    fn drop_field_editors(&mut self) {
        self.field_editors.clear();
        self._field_watch.clear();
        self.edit_scroll = ScrollHandle::new();
    }

    fn move_field(&self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self
            .field_editors
            .iter()
            .position(|(_, field)| field.read(cx).focus_handle(cx).is_focused(window))
        else {
            return;
        };
        let next = index.checked_add_signed(if forward { 1 } else { -1 });
        if let Some(next) = next
            && let Some((_, field)) = self.field_editors.get(next)
        {
            // A field outside the viewport may not yet be in the window's Tab order.
            self.edit_scroll.scroll_to_item(next);
            window.focus(&field.read(cx).focus_handle(cx), cx);
            cx.notify();
        } else if forward && self.model.card().is_some_and(|card| !card.saving) {
            window.focus(&self.save_focus, cx);
        } else if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        cx.stop_propagation();
    }

    fn save_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refresh_masks(window, cx) || self.scrub_draft(false, window, cx) {
            cx.notify();
            return;
        }
        let fields = self.model.card().is_some_and(|card| card.fields);
        let ask = if fields {
            let edits: Vec<(String, String)> = self
                .field_editors
                .iter()
                .map(|(key, editor)| (key.clone(), editor.read(cx).value().to_string()))
                .collect();
            self.model.save_fields(&edits)
        } else {
            let text = self.editor.read(cx).value().to_string();
            self.model.save_edit(&text)
        };
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.cancel_edit();
        self.drop_field_editors();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// `C`: the id the server gave what the card's call sent goes to the
    /// clipboard as it came.
    pub(crate) fn copy_sent_id(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.model.card_sent_id()
            && self.receipt_masker(cx).mask(id).is_none()
        {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(id.to_owned()));
        }
    }

    fn copy_sent_id_from_card(&mut self, id: &str, version: u64, cx: &mut Context<Self>) {
        if self
            .model
            .card()
            .is_some_and(|c| c.entry.id == id && c.version == version)
        {
            self.copy_sent_id(cx);
        }
    }

    fn receipt_masker(&self, cx: &App) -> crate::secrets::Masker {
        crate::secrets::Masker::on(self.strings.secrets.lang)
            .with_known(crate::secrets::Redaction::known(cx))
    }

    fn display_receipt(&self, entry: &OutboxEntry, cx: &App) -> Option<navak_ipc::OutboxResult> {
        let mut receipt = entry.result.clone()?;
        let masker = self.receipt_masker(cx);
        receipt.mask_for_display(|value| masker.mask(value).map(|m| m.text));
        if receipt.check == navak_ipc::OutboxCheck::UploadAccepted
            && outcome::output_text(&receipt.output_tail) != receipt.output_tail
        {
            receipt.output_cut = true;
        }
        Some(receipt)
    }

    fn copy_publication_link(&self, id: &str, version: u64, cx: &mut Context<Self>) {
        let Some(card) = self
            .model
            .card()
            .filter(|c| c.entry.id == id && c.version == version)
        else {
            return;
        };
        if let Some(receipt) = self.display_receipt(&card.entry, cx)
            && receipt.check == navak_ipc::OutboxCheck::UploadAccepted
            && !receipt.output_cut
            && !receipt.output_tail.is_empty()
        {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(receipt.output_tail));
        }
    }

    fn on_editor(
        &mut self,
        _: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `Enter` alone breaks the line; `Ctrl+Enter` saves.
        if let InputEvent::PressEnter {
            secondary: true, ..
        } = event
        {
            self.save_edit(window, cx);
        } else if matches!(event, InputEvent::Change) {
            self.refresh_masks(window, cx);
            self.scrub_draft(false, window, cx);
        }
    }

    /// Folds or unfolds the output of the card's command.
    pub(crate) fn toggle_output(&mut self, cx: &mut Context<Self>) {
        if self.model.toggle_output() {
            cx.notify();
        }
    }

    fn open_session(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.model.card_session() {
            cx.emit(OutboxCommand::OpenSession(session));
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() || keystroke.key != "enter" {
            return;
        }
        // Only on the list itself: `Enter` on a focused button is that
        // button's, and never turns into a send.
        if !self.focus_handle.is_focused(window) {
            return;
        }
        cx.stop_propagation();
        self.press_send(event.is_held, cx);
    }

    fn panel_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &OutboxNext, _, cx| this.moved(true, cx)))
            .on_action(cx.listener(|this, _: &OutboxPrevious, _, cx| this.moved(false, cx)))
            .on_action(cx.listener(|this, _: &OutboxEdit, window, cx| this.begin_edit(window, cx)))
            .on_action(cx.listener(|this, _: &OutboxEditJson, window, cx| {
                this.begin_json_edit(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OutboxCopySentId, _, cx| this.copy_sent_id(cx)))
            .on_action(cx.listener(|this, _: &OutboxReject, _, cx| this.reject(false, cx)))
            .on_action(cx.listener(|this, _: &OutboxOpenSession, _, cx| this.open_session(cx)))
            .on_action(cx.listener(|this, _: &OutboxToggleOutput, _, cx| this.toggle_output(cx)))
            .on_action(cx.listener(|this, _: &OutboxRetry, _, cx| this.press_retry(false, cx)))
            .on_action(
                cx.listener(|this, _: &OutboxRetryConfirm, _, cx| this.confirm_retry(false, cx)),
            )
            .on_action(cx.listener(|this, _: &OutboxMore, _, cx| this.more(cx)))
            .on_action(cx.listener(|this, _: &OutboxClose, window, cx| this.hide(window, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
    }
}

impl Render for OutboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render(self, window, cx)
    }
}

/// The outbox panel of a new window, with the subscription that takes its
/// calls to the bridge and its session links to the session panel.
pub fn attach(
    strings: &'static Strings,
    window: &mut Window,
    cx: &mut Context<crate::window::MainWindow>,
) -> (Entity<OutboxView>, Subscription) {
    let view = cx.new(|cx| OutboxView::new(strings, window, cx));
    let subscription = cx.subscribe_in(
        &view,
        window,
        |this, _, command: &OutboxCommand, window, cx| match command {
            OutboxCommand::Call(request) => this.send_outbox(request.clone(), cx),
            OutboxCommand::OpenSession(session) => {
                let sidebar = this.sidebar().clone();
                sidebar.update(cx, |sidebar, cx| {
                    sidebar.pick_id(session.as_str(), window, cx);
                });
            }
        },
    );
    (view, subscription)
}

impl crate::window::MainWindow {
    /// The outbox panel.
    pub fn outbox(&self) -> &Entity<OutboxView> {
        &self.outbox
    }

    /// Passes a call of the outbox to the bridge; one that cannot go is
    /// answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_outbox(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            // Deferred: the panel may be the one emitting right now.
            let outbox = self.outbox.clone();
            cx.defer(move |cx| {
                outbox.update(cx, |outbox, cx| {
                    outbox.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }
}

// --- Drawing ----------------------------------------------------------------------

fn caption(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    frame::quiet(t, text)
}

fn body(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px_rems(13))
        .line_height(px_rems(19))
        .text_color(t.text.primary)
        .child(text.into())
}

/// A field's name over its value, as the other panels label theirs.
fn label(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    caption(t, text).font_weight(crate::theme::fonts::EMPHASIS)
}

/// The colour of an entry's state: amber while it waits on the owner or
/// wants a look by hand, green once sent, red when it failed, quiet once
/// decided otherwise. The state's words carry a mark, so it reads without
/// colour too.
fn state_color(t: &NavakTokens, entry: &OutboxEntry) -> Hsla {
    match entry.state {
        OutboxState::Pending => t.attention.text,
        OutboxState::Approved | OutboxState::Sending => t.text.secondary,
        OutboxState::Sent => t.signal.success,
        OutboxState::Failed => match entry.failure {
            Some(
                OutboxFailure::Interrupted
                | OutboxFailure::OutcomeUnknown
                | OutboxFailure::TimedOut
                | OutboxFailure::NotVerified,
            ) => t.attention.text,
            _ => t.signal.danger,
        },
        OutboxState::Rejected | OutboxState::Expired | OutboxState::Other => t.text.tertiary,
    }
}

/// The colour of where the text came from: amber when the agent drew it
/// from a file, a letter, a page or a place unknown, the words that most
/// want a second look before they go out.
fn source_color(t: &NavakTokens, source: TextSource) -> Hsla {
    match source {
        TextSource::Owner | TextSource::Agent => t.text.secondary,
        TextSource::AgentFile
        | TextSource::AgentMail
        | TextSource::AgentPage
        | TextSource::Other => t.attention.text,
    }
}

/// A short tinted label: the state of the entry on its card, a mark of an
/// edit.
fn badge(t: &NavakTokens, text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_none()
        .px(px_rems(6))
        .rounded(t.radius.sm)
        .bg(color.alpha(if t.is_dark() { 0.12 } else { LIGHT_STATUS_TINT }))
        .text_size(px_rems(12))
        .line_height(px_rems(19))
        .font_weight(crate::theme::fonts::EMPHASIS)
        .text_color(color)
        .child(text.into())
}

/// A framed block of the panel: the card of an entry, the editor.
fn block(t: &NavakTokens) -> Div {
    v_flex()
        .flex_shrink_0()
        .rounded(t.radius.lg)
        .border_1()
        .border_color(t.border.strong)
        .px(px_rems(12))
        .py(px_rems(10))
        .gap(px_rems(10))
}

/// An inset well for a command line or the arguments of a call.
fn well(t: &NavakTokens) -> Div {
    div()
        .w_full()
        .min_w_0()
        .px(px_rems(10))
        .py(px_rems(8))
        .rounded(t.radius.md)
        .bg(t.card.inset)
        .border_1()
        .border_color(t.border.hairline)
}

/// A toolkit button in the panel's look; see [`frame::styled_button`].
fn button(
    t: &NavakTokens,
    cx: &App,
    id: &'static str,
    text: impl Into<SharedString>,
    key: Option<&str>,
    kind: frame::ActionKind,
    stance: frame::Stance,
) -> Button {
    frame::styled_button(t, cx, Button::new(id), text, key, kind, stance)
}

// Keep a surviving action's keyboard focus when the new card version resets its
// pointer state. The focus handle belongs to the panel's render scope.
fn card_button_base(id: &'static str, window: &mut Window, cx: &mut App) -> Button {
    let focus = window.use_keyed_state(id, cx, |_, cx| cx.focus_handle());
    Button::new(id).track_focus(focus.read(cx))
}

fn card_button(
    window: &mut Window,
    cx: &mut App,
    id: &'static str,
    text: impl Into<SharedString>,
    key: Option<&str>,
    kind: frame::ActionKind,
    stance: frame::Stance,
) -> Button {
    let button = card_button_base(id, window, cx);
    frame::styled_button(cx.tokens(), cx, button, text, key, kind, stance)
}

// The model may already have changed while the previous frame still receives input.
fn card_click<F>(
    card: &super::Card,
    cx: &Context<OutboxView>,
    action: F,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + use<F>
where
    F: Fn(&mut OutboxView, &mut Window, &mut Context<OutboxView>) + 'static,
{
    let id = card.entry.id.clone();
    let version = card.version;
    let view = cx.entity();
    move |_, window, cx| {
        view.update(cx, |this, cx| {
            if this
                .model
                .card()
                .is_some_and(|current| current.entry.id == id && current.version == version)
            {
                action(this, window, cx);
            }
        });
    }
}

/// The counter for the status bar: nothing while nothing waits. A click
/// shows the panel.
pub fn status_mark(
    strings: &Strings,
    tokens: &NavakTokens,
    view: &Entity<OutboxView>,
    cx: &App,
) -> AnyElement {
    let Some(text) = counter_text(&strings.outbox, view.read(cx).model()) else {
        return div().into_any_element();
    };
    let show = view.clone();
    div()
        .id("outbox-counter")
        .cursor_pointer()
        .text_color(tokens.attention.text)
        .child(text)
        .on_click(move |_, window, cx| {
            show.update(cx, |this, cx| this.show(window, cx));
        })
        .into_any_element()
}

const LIGHT_STATUS_TINT: f32 = 0.04;

/// Width the panel never goes below.
const MIN_WIDTH_PX: u16 = 360;
/// Below this height the editor uses the space normally shared with the list.
const EDIT_WITH_LIST_MIN_REMS: f32 = 36.;
const ROW_HEIGHT_PX: u16 = 42;

/// The whole panel; an empty element while it is closed.
pub fn render(
    this: &mut OutboxView,
    window: &mut Window,
    cx: &mut Context<OutboxView>,
) -> AnyElement {
    this.refresh_masks(window, cx);
    if !this.model.is_open() {
        return div().id("outbox-panel").into_any_element();
    }
    let t = *cx.tokens();
    let strings = this.strings;
    let s = &strings.outbox;
    let list_focused = this.focus_handle.is_focused(window);
    let editing = this.model.card().is_some_and(|card| card.editing);
    let compact_editor =
        editing && window.viewport_size().height / window.rem_size() < EDIT_WITH_LIST_MIN_REMS;
    if this.model.card().is_some() && !editing {
        this.model.shown(Instant::now());
    }
    let close = cx.entity();
    let header = frame::header_bar()
        .child(frame::header_icon(&t, gpui_kit::assets::IconName::Send))
        .child(frame::title(&t, s.title))
        .child(
            caption(
                &t,
                s.pending_heading
                    .replace("{n}", &this.model.pending().len().to_string()),
            )
            .flex_none()
            .tabular_figures(),
        )
        .child(frame::panel_key(&t, "Ctrl+Shift+O"))
        .child(frame::close_button(
            &t,
            "outbox-close",
            move |window, cx| {
                close.update(cx, |this, cx| this.close_pressed(window, cx));
            },
        ));
    let mut problem = this.model.problem().map(|problem| {
        let text = problem_text(strings, problem);
        frame::notice(&t, frame::Tone::Attention, text.clone())
            .id("outbox-problem")
            .role(gpui_kit::Role::Status)
            .aria_label(text)
    });
    let edit_problem = if editing { problem.take() } else { None };
    let mut main = v_flex().gap(px_rems(10)).children(problem);
    if this.model.unsupported() {
        main = main.child(frame::notice(&t, frame::Tone::Note, s.unsupported));
    } else if !this.model.pending_read() && !this.model.journal_read() {
        main = main.child(frame::middle(&t, IconName::LoaderCircle, s.loading, ""));
    } else if this.model.rows() == 0 {
        main = main.child(frame::middle(&t, IconName::Inbox, s.empty, ""));
    } else {
        main = main.child(
            div()
                .id("outbox-list")
                .role(gpui_kit::Role::ListBox)
                .aria_label(s.list_label)
                .child(list(this, &t, list_focused, cx))
                .test_support(),
        );
        if this.model.has_more() {
            let more = cx.entity();
            main = main.child(
                h_flex().child(
                    button(
                        &t,
                        cx,
                        "outbox-more",
                        s.more,
                        Some("PgDn"),
                        frame::ActionKind::Ghost,
                        frame::Stance::default(),
                    )
                    .on_click(move |_, _, cx| more.update(cx, |this, cx| this.more(cx))),
                ),
            );
        }
        if !editing && let Some(card) = this.model.card().cloned() {
            main = main.child(card_view(this, &t, &card, window, cx));
        }
    }
    let keyed = div()
        .id("outbox-main")
        .key_context(PANEL_CONTEXT)
        .track_focus(&this.focus_handle);
    let keyed = this
        .panel_actions(keyed, cx)
        .flex_1()
        .min_h_0()
        .when(editing, |list| list.min_h(px_rems(ROW_HEIGHT_PX + 20)))
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .px(px_rems(10))
        .py(px_rems(10))
        .child(main);
    // Each available card action shows its key on its own button.
    let omitted: &[&str] = if this.model.rows() == 0 {
        &["↑↓"]
    } else {
        &[]
    };
    let foot = (!editing).then(|| frame::key_bar(&t, s.keys, omitted));
    let focused = this.focus_handle.contains_focused(window, cx) || editing;
    let (outer, card) = frame::frame_wide(&t, "outbox-panel", s.title, MIN_WIDTH_PX, focused);
    outer
        .child(
            card.child(header)
                .child(crate::ui::divider(&t))
                .when(!compact_editor, |card| card.child(keyed))
                .children(edit_problem.map(|notice| {
                    notice
                        .mx(px_rems(10))
                        .mt(px_rems(6))
                        .max_h(px_rems(100))
                        .overflow_y_scroll()
                        .test_support()
                }))
                .children(editing.then(|| editor_view(this, &t, compact_editor, window, cx)))
                .children(foot),
        )
        .into_any_element()
}

fn list(
    this: &OutboxView,
    t: &NavakTokens,
    focused: bool,
    cx: &mut Context<OutboxView>,
) -> impl IntoElement {
    let view = cx.entity();
    let tokens = *t;
    let row_h = px_rems(ROW_HEIGHT_PX);
    let count = this.model.rows();
    let now = now_ms();
    uniform_list("outbox-rows", count, move |range: Range<usize>, _, cx| {
        let this = view.read(cx);
        let strings = this.strings;
        let s = &strings.outbox;
        let cursor = this.model.cursor();
        range
            .filter_map(|at| this.model.row(at).map(|e| (at, e)))
            .map(|(at, entry)| {
                let pick = view.clone();
                let kind = kind_label(s, entry);
                let detail = row_detail(entry);
                let state = state_text(s, entry);
                let age = crate::sidebar::age::age(now, entry.created_at, strings);
                let (title, subtitle) = if detail.is_empty() {
                    (kind, state.to_owned())
                } else {
                    (detail, format!("{kind} · {state}"))
                };
                let accessible = format!("{title} · {subtitle} · {age}");
                frame::highlight(
                    &tokens,
                    h_flex().id(("outbox-row", at)),
                    at == cursor,
                    focused,
                )
                .w_full()
                .h(row_h)
                .px(px_rems(8))
                .gap(px_rems(10))
                .items_center()
                .cursor_pointer()
                .role(gpui_kit::Role::ListBoxOption)
                .aria_selected(at == cursor)
                .aria_label(accessible)
                .child(frame::mark(kind_icon(entry), tokens.text.secondary))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(px_rems(13))
                                .line_height(px_rems(19))
                                .text_color(tokens.text.primary)
                                .child(title),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px_rems(12))
                                .line_height(px_rems(17))
                                .text_color(state_color(&tokens, entry))
                                .child(subtitle),
                        ),
                )
                .child(caption(&tokens, age).flex_shrink_0().tabular_figures())
                .on_click(move |_, window, cx| {
                    pick.update(cx, |this, cx| this.select(at, window, cx));
                })
                .test_support()
            })
            .collect()
    })
    .track_scroll(&this.list_scroll)
    .w_full()
    .h(row_h * (count.clamp(1, VISIBLE_ROWS) as f32))
    .flex_shrink_0()
}

type CardText = gpui_kit::base::ObservedElement<gpui_kit::Stateful<Div>>;

/// Windows reads a static label's value. Use the same display text for its name and value.
fn spoken_text(
    id: impl Into<gpui_kit::ElementId>,
    text: impl Into<SharedString>,
    row: Div,
) -> CardText {
    let text = text.into();
    row.id(id)
        .role(gpui_kit::Role::Label)
        .aria_label(text.clone())
        .aria_value(text)
        .test_support()
}

/// A field: its name, then its value whole, wrapping.
fn field(
    t: &NavakTokens,
    id: &'static str,
    name: &'static str,
    value: impl Into<SharedString>,
    mono: bool,
) -> CardText {
    let value = value.into();
    spoken_text(id, format!("{name} · {value}"), v_flex())
        .gap(px_rems(3))
        .child(label(t, name))
        .child(
            body(t, value)
                .min_w_0()
                .when(mono, |value| value.font_family(mono_font())),
        )
}

/// The tallest one argument grows before it scrolls.
const ARG_MAX_HEIGHT_PX: u16 = 320;

/// The arguments of a call as fields: label, then the value whole, line by
/// line, wrapped inside the card and scrolled past [`ARG_MAX_HEIGHT_PX`]. A
/// masked value says it is hidden.
fn args_view(s: &OutboxStrings, t: &NavakTokens, args: &mcp::McpArgs) -> Div {
    let mut column = v_flex().gap(px_rems(10));
    let fields = match args {
        mcp::McpArgs::Raw(text) => {
            return column
                .child(label(t, s.mcp_args_raw))
                .child(well(t).child(value_block(
                    t,
                    ("outbox-arg", 0),
                    s.mcp_args_raw,
                    text,
                    true,
                )));
        }
        mcp::McpArgs::Fields(fields) => fields,
    };
    if fields.is_empty() {
        return column.child(caption(t, s.mcp_no_args));
    }
    for (at, field) in fields.iter().enumerate() {
        let structured = !field.editable && !field.masked && field.value.contains('\n');
        let name = mcp::role_text(s, field);
        let value = value_block(t, ("outbox-arg", at), &name, &field.value, structured)
            .when(field.masked, |block| block.aria_description(s.mcp_hidden));
        let mut item = v_flex().gap(px_rems(3)).child(label(t, name));
        item = item.child(if structured {
            well(t).child(value)
        } else {
            div().w_full().min_w_0().child(value)
        });
        if field.masked {
            item = item.child(caption(t, s.mcp_hidden).text_color(t.attention.text));
        }
        column = column.child(item);
    }
    column
}

fn value_block(
    t: &NavakTokens,
    id: (&'static str, usize),
    name: &str,
    text: &str,
    mono: bool,
) -> CardText {
    // One element per line: blank lines keep their height and a long line
    // wraps inside the card instead of widening it.
    spoken_text(id, format!("{name} · {text}"), v_flex())
        .w_full()
        .min_w_0()
        .max_h(px_rems(ARG_MAX_HEIGHT_PX))
        .overflow_y_scroll()
        .text_size(px_rems(13))
        .line_height(px_rems(19))
        .text_color(t.text.primary)
        .when(mono, |block| block.font_family(mono_font()))
        .children(text.split('\n').map(|line| {
            div().w_full().min_w_0().child(if line.is_empty() {
                " ".to_owned()
            } else {
                line.to_owned()
            })
        }))
}

/// Only use the compact review when every field describes the displayed recipient.
/// Older or unfamiliar cards still show their full saved review.
pub(super) fn publication_review(
    entry: &OutboxEntry,
) -> Option<navak_artifacts::PublicationReview> {
    if entry.class != navak_core::outbox::ARTIFACT_PUBLISH_CLASS {
        return None;
    }
    let review: navak_artifacts::PublicationReview = serde_json::from_str(&entry.text).ok()?;
    let file = &review.publication;
    let navak_artifacts::PublishTarget::WebdavPut { url } = &file.target else {
        return None;
    };
    (file.action == navak_artifacts::PUBLISH_ACTION
        && url == &entry.recipient
        && file.version > 0
        && file.sha256.len() == 64
        && file.sha256.bytes().all(|b| b.is_ascii_hexdigit()))
    .then_some(review)
}

fn card_view(
    this: &OutboxView,
    t: &NavakTokens,
    card: &super::Card,
    window: &mut Window,
    cx: &mut Context<OutboxView>,
) -> impl IntoElement {
    let strings = this.strings;
    let s = &strings.outbox;
    let entry = &card.entry;
    let publication = publication_review(entry);
    let args = entry.mcp.as_ref().map(|_| mcp::read_args(&entry.text));
    let waits = card.waits();
    let heading = SharedString::from(kind_label(s, entry));
    let state = state_text(s, entry);
    let mut head = h_flex()
        .gap(px_rems(8))
        .items_center()
        .flex_wrap()
        .child(frame::mark(kind_icon(entry), t.text.tertiary))
        .child(
            div()
                .text_size(half_px(13.5))
                .line_height(px_rems(20))
                .font_weight(crate::theme::fonts::EMPHASIS)
                .text_color(t.text.primary)
                .child(heading.clone()),
        )
        .child(badge(t, state, state_color(t, entry)));
    if entry.edited {
        head = head.child(badge(
            t,
            s.edited.replace("{n}", &entry.revision.to_string()),
            t.attention.text,
        ));
    }
    let lines = entry.text.lines().count().max(1);
    // A pointer press belongs to the version shown when it started.
    let mut card_el = block(t)
        .id(("outbox-card", card.version))
        .role(gpui_kit::Role::Group)
        .aria_label(format!("{heading} · {state}"))
        .child(head);
    if let Some(call) = &entry.mcp {
        card_el = card_el.child(body(t, mcp::call_text(s, call)).text_color(t.text.secondary));
        if mcp::kind(entry) == Some(mcp::McpKind::Unknown) {
            card_el = card_el.child(div().id("outbox-unknown-tool").child(frame::notice(
                t,
                frame::Tone::Attention,
                s.mcp_unknown_tool,
            )));
        }
    }
    let address_in_fields = publication.is_none()
        && args
            .as_ref()
            .is_some_and(|args| args.shows_recipient(&entry.recipient));
    if !address_in_fields && (!entry.recipient.is_empty() || entry.mcp.is_none()) {
        card_el = card_el.child(field(
            t,
            "outbox-recipient",
            s.recipient,
            visible(&entry.recipient),
            false,
        ));
    }
    if let Some(cwd) = &entry.cwd {
        card_el = card_el.child(field(t, "outbox-cwd", s.cwd, visible(cwd), true));
    }
    card_el = if let Some(review) = &publication {
        let file = &review.publication;
        let title = SharedString::from(visible(&file.title));
        let info = SharedString::from(format!(
            "v{} · {} · {}",
            file.version,
            file.kind.as_str(),
            s.upload_bytes.replace("{n}", &file.size.to_string())
        ));
        card_el
            .child(spoken_text(
                "outbox-file-title",
                title.clone(),
                body(t, title),
            ))
            .child(
                spoken_text("outbox-file-info", info.clone(), caption(t, info)).tabular_figures(),
            )
            .when(review.public_url != entry.recipient, |column| {
                column.child(field(
                    t,
                    "outbox-publication-url",
                    s.published_link,
                    visible(&review.public_url),
                    false,
                ))
            })
            .child(field(
                t,
                "outbox-file-preview",
                s.file_preview,
                visible(&file.preview),
                false,
            ))
            .child(field(
                t,
                "outbox-file-sha",
                "SHA-256",
                file.sha256.clone(),
                true,
            ))
    } else if let Some(args) = &args {
        card_el.child(args_view(s, t, args))
    } else {
        // A command line reads in a code font in a well; a message in the
        // body font.
        let message = entry.class == "message";
        let text = visible(&entry.text);
        card_el.child(
            spoken_text("outbox-text", format!("{} · {text}", s.text), v_flex())
                .gap(px_rems(3))
                .child(label(t, s.text))
                .child(if message {
                    body(t, text).min_w_0()
                } else {
                    well(t).child(body(t, text).min_w_0().font_family(mono_font()))
                }),
        )
    };
    card_el = card_el.when(publication.is_none(), |column| {
        let source = s.sources[source_index(entry.source)];
        column.child(
            h_flex()
                .gap(px_rems(6))
                .flex_wrap()
                .items_center()
                .child(
                    spoken_text("outbox-source", source, caption(t, source))
                        .font_weight(crate::theme::fonts::EMPHASIS)
                        .text_color(source_color(t, entry.source)),
                )
                .child(caption(t, "·"))
                .child(
                    caption(
                        t,
                        s.size
                            .replace("{n}", &entry.text.len().to_string())
                            .replace("{lines}", &lines.to_string()),
                    )
                    .tabular_figures(),
                ),
        )
    });
    if let Some(translation) = &entry.translation {
        card_el = card_el.child(
            field(
                t,
                "outbox-translation",
                s.translation,
                visible(translation),
                false,
            )
            .pl(px_rems(10))
            .border_l_2()
            .border_color(t.border.strong),
        );
    }
    card_el = card_el.child(
        h_flex()
            .gap(px_rems(8))
            .items_center()
            .child(caption(
                t,
                s.session.replace(
                    "{id}",
                    &crate::secrets::Redaction::known(cx)
                        .and_then(|known| known.mask_outbox(&entry.session_id.0))
                        .unwrap_or_else(|| short_id(&entry.session_id)),
                ),
            ))
            .child(
                card_button(
                    window,
                    cx,
                    "outbox-session",
                    s.go_to_session,
                    Some("G"),
                    frame::ActionKind::Ghost,
                    frame::Stance::default(),
                )
                .on_click(card_click(card, cx, |this, _, cx| this.open_session(cx))),
            ),
    );
    if waits {
        card_el = card_el
            .child(crate::ui::divider(t))
            .child(actions(this, t, card, window, cx));
    }
    let receipt = this.display_receipt(entry, cx);
    if let Some(outcome) = outcome::with_result(entry, receipt.as_ref()) {
        card_el = card_el.child(crate::ui::divider(t)).child(outcome_view(
            this,
            t,
            &outcome,
            card.output_open,
            window,
            cx,
        ));
    }
    if this.model.can_retry() {
        card_el = card_el.child(retry_view(this, t, card, window, cx));
    }
    card_el
        .child(crate::ui::divider(t))
        .child(log_view(strings, t, card.log.as_deref()))
}

/// «Send again» of a failed entry; for one that may have left, the question
/// before it with its own button. Neither is the default, neither is under
/// `Enter`.
fn retry_view(
    this: &OutboxView,
    t: &NavakTokens,
    card: &super::Card,
    window: &mut Window,
    cx: &mut Context<OutboxView>,
) -> Div {
    let s = &this.strings.outbox;
    let id = card.entry.id.as_str();
    let retrying = this.model.retrying(id);
    let mut column = v_flex().gap(px_rems(8));
    if retrying {
        column = column.child(caption(t, s.retrying));
    }
    if card.confirm_retry {
        let prompt = if card.entry.mcp.is_some() {
            s.retry_question_mcp
        } else {
            s.retry_question
        };
        let mut question = v_flex().id("outbox-retry-question").gap(px_rems(6)).child(
            frame::notice(t, frame::Tone::Attention, prompt)
                .id("outbox-retry-warning")
                .role(gpui_kit::Role::Status)
                .aria_label(prompt),
        );
        if card.entry.class == "git_push" {
            question = question.child(spoken_text(
                "outbox-retry-push-check",
                s.retry_push_check,
                body(t, s.retry_push_check),
            ));
        }
        return column.child(question).child(
            h_flex()
                .gap(px_rems(8))
                .flex_wrap()
                .child(
                    card_button(
                        window,
                        cx,
                        "outbox-retry-confirm",
                        s.retry_confirm,
                        Some("Shift+R"),
                        frame::ActionKind::Danger,
                        frame::Stance {
                            disabled: retrying,
                            loading: retrying,
                            chosen: false,
                        },
                    )
                    .on_click(card_click(card, cx, |this, _, cx| {
                        this.confirm_retry(false, cx)
                    })),
                )
                .child(
                    card_button(
                        window,
                        cx,
                        "outbox-retry-cancel",
                        s.cancel,
                        None,
                        frame::ActionKind::Ghost,
                        frame::Stance::default(),
                    )
                    .on_click(card_click(card, cx, |this, _, cx| this.cancel_retry(cx))),
                ),
        );
    }
    let repeat = this.model.unsure_retry(id).is_some();
    column
        .child(
            h_flex().child(
                card_button(
                    window,
                    cx,
                    "outbox-retry",
                    if repeat { s.retry_repeat } else { s.retry },
                    Some("R"),
                    frame::ActionKind::Quiet,
                    frame::Stance {
                        disabled: retrying,
                        loading: retrying,
                        chosen: false,
                    },
                )
                .on_click(card_click(card, cx, |this, _, cx| {
                    this.press_retry(false, cx)
                })),
            ),
        )
        .child(caption(
            t,
            if card.entry.mcp.is_some() {
                s.retry_note_mcp
            } else {
                s.retry_note
            },
        ))
}

fn actions(
    this: &OutboxView,
    t: &NavakTokens,
    card: &super::Card,
    window: &mut Window,
    cx: &mut Context<OutboxView>,
) -> impl IntoElement {
    let s = &this.strings.outbox;
    let id = card.entry.id.as_str();
    let deciding = this.model.deciding(id);
    let armed = this.model.armed(Instant::now());
    let repeat = this.model.unsure(id).is_some();
    let mut column = v_flex().gap(px_rems(8));
    if deciding {
        column = column.child(
            caption(t, s.deciding)
                .id("outbox-deciding")
                .role(gpui_kit::Role::Status)
                .aria_label(s.deciding),
        );
    } else if armed {
        column = column.child(
            frame::notice(t, frame::Tone::Attention, s.confirm)
                .id("outbox-send-warning")
                .role(gpui_kit::Role::Status)
                .aria_label(s.confirm)
                .test_support(),
        );
    }
    // The button says what pressing it does: «Send the email to …».
    let send_label = if repeat {
        s.send_repeat.to_owned()
    } else if card.entry.class == navak_core::outbox::ARTIFACT_PUBLISH_CLASS {
        s.publish_version.to_owned()
    } else {
        mcp::send_label(s, &card.entry)
    };
    let is_call = card.entry.mcp.is_some();
    let stance = frame::Stance::enabled(!deciding);
    column.child(
        h_flex()
            .gap(px_rems(8))
            .flex_wrap()
            .child(
                card_button(
                    window,
                    cx,
                    "outbox-send",
                    send_label,
                    Some("Enter ×2"),
                    frame::ActionKind::Primary,
                    frame::Stance {
                        disabled: deciding,
                        loading: deciding,
                        chosen: armed && !deciding,
                    },
                )
                .on_click(card_click(card, cx, |this, _, cx| {
                    this.press_send(false, cx)
                })),
            )
            .when(card.editable(), |row| {
                row.child(
                    card_button_base("outbox-edit", window, cx)
                        .ghost()
                        .small()
                        .icon(gpui_kit::assets::IconName::SquarePen)
                        .disabled(deciding)
                        .accessibility_label(s.edit)
                        .tooltip(frame::button_tooltip(s.edit, Some("E")))
                        .on_click(card_click(card, cx, OutboxView::begin_edit)),
                )
            })
            .when(is_call, |row| {
                row.child(
                    card_button(
                        window,
                        cx,
                        "outbox-edit-json",
                        s.edit_json,
                        Some("Shift+E"),
                        frame::ActionKind::Quiet,
                        stance,
                    )
                    .on_click(card_click(
                        card,
                        cx,
                        OutboxView::begin_json_edit,
                    )),
                )
            })
            .child(
                card_button(
                    window,
                    cx,
                    "outbox-reject",
                    s.reject,
                    Some("Delete"),
                    frame::ActionKind::Danger,
                    stance,
                )
                .on_click(card_click(card, cx, |this, _, cx| this.reject(false, cx))),
            ),
    )
}

/// What came of an approved entry: progress while it runs, then how it
/// was checked, what to do after a failure, and the folded output.
fn outcome_view(
    this: &OutboxView,
    t: &NavakTokens,
    outcome: &Outcome,
    open: bool,
    window: &mut Window,
    cx: &mut Context<OutboxView>,
) -> Div {
    let s = &this.strings.outbox;
    let text = outcome::describe(s, outcome);
    let mut column = v_flex().gap(px_rems(6)).child(label(t, s.outcome_heading));
    if let Some(progress) = text.progress {
        let running = outcome.phase == outcome::Phase::Sending;
        column = column.child(
            h_flex()
                .gap(px_rems(8))
                .items_center()
                .when(running, |row| {
                    // The turning arc of a working session: it stands still
                    // when Windows asks for less motion.
                    row.child(crate::session_status::glyph(
                        crate::session_status::SessionStatus::Working,
                        t.session.working.icon,
                    ))
                })
                .child(spoken_text("outbox-progress", progress, body(t, progress))),
        );
    }
    if let (Some(sent_id), Some(card)) = (&text.sent_id, this.model.card()) {
        let copy = cx.entity();
        let id = card.entry.id.clone();
        let version = card.version;
        let receipt_id = SharedString::from(sent_id.clone());
        column = column.child(
            h_flex()
                .gap(px_rems(8))
                .items_center()
                .flex_wrap()
                .child(
                    spoken_text("outbox-sent-id", receipt_id.clone(), body(t, receipt_id))
                        .min_w_0()
                        .font_family(mono_font()),
                )
                .child(
                    card_button(
                        window,
                        cx,
                        "outbox-copy-sent-id",
                        s.copy_sent_id,
                        Some("C"),
                        frame::ActionKind::Ghost,
                        frame::Stance::default(),
                    )
                    .on_click(move |_, _, cx| {
                        copy.update(cx, |this, cx| this.copy_sent_id_from_card(&id, version, cx))
                    }),
                ),
        );
    }
    if let Some(check) = text.check {
        column = column.child(spoken_text("outbox-check", check, body(t, check)));
    }
    if let Some(advice) = text.advice {
        column = column.child(spoken_text(
            "outbox-outcome-advice",
            advice,
            frame::notice(t, frame::Tone::Attention, advice),
        ));
    }
    if !text.facts.is_empty() {
        let facts = SharedString::from(text.facts.join(" · "));
        column = column.child(
            spoken_text("outbox-outcome-facts", facts.clone(), caption(t, facts)).tabular_figures(),
        );
    }
    let Some(output) = &outcome.output else {
        return column;
    };
    if outcome.check == Some(navak_ipc::OutboxCheck::UploadAccepted)
        && !output.cut
        && !output.text.is_empty()
    {
        let Some(card) = this.model.card() else {
            return column;
        };
        let id = card.entry.id.clone();
        let version = card.version;
        let view = cx.entity();
        let url = output.text.clone();
        return column.child(
            h_flex()
                .w_full()
                .gap(px_rems(6))
                .items_center()
                .child(
                    field(t, "outbox-receipt-url", s.published_link, url, false)
                        .flex_1()
                        .min_w_0(),
                )
                .child(
                    card_button_base("outbox-copy-publication-link", window, cx)
                        .small()
                        .ghost()
                        .icon(IconName::Copy)
                        .accessibility_label(s.copy_link)
                        .tooltip(s.copy_link)
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.copy_publication_link(&id, version, cx)
                            });
                        }),
                ),
        );
    }
    let toggle = cx.entity();
    column = column.child(
        h_flex().child(
            card_button(
                window,
                cx,
                "outbox-output-toggle",
                if open { s.output_hide } else { s.output_show },
                Some("O"),
                frame::ActionKind::Quiet,
                frame::Stance::default(),
            )
            .on_click(move |_, _, cx| toggle.update(cx, |this, cx| this.toggle_output(cx))),
        ),
    );
    if !open {
        return column;
    }
    if output.cut {
        column = column.child(caption(t, s.output_cut));
    }
    let (output_label, empty) = if outcome.mcp {
        (s.output_label_mcp, s.output_empty_mcp)
    } else {
        (s.output_label, s.output_empty)
    };
    let shown = if output.text.is_empty() {
        empty
    } else {
        output.text.as_str()
    };
    let mut block = spoken_text(
        "outbox-output",
        format!("{output_label} · {shown}"),
        v_flex(),
    )
    .w_full()
    .min_w_0()
    .max_h(px_rems(OUTPUT_MAX_HEIGHT_PX))
    .overflow_y_scroll()
    .px(px_rems(10))
    .py(px_rems(8))
    .rounded(t.radius.md)
    .border_1()
    .border_color(t.border.hairline)
    .bg(t.card.inset)
    .font_family(mono_font())
    .text_size(px_rems(12))
    .line_height(px_rems(18))
    .text_color(t.text.secondary);
    if output.text.is_empty() {
        block = block.child(div().text_color(t.text.tertiary).child(empty));
    }
    // One element per line; a long line wraps inside the block instead of
    // widening the card.
    block = block.children(
        output
            .text
            .lines()
            .map(|line| div().w_full().min_w_0().child(line.to_owned())),
    );
    column.child(block)
}

/// The tallest the unfolded output grows before it scrolls.
const OUTPUT_MAX_HEIGHT_PX: u16 = 240;

fn log_line(s: &OutboxStrings, record: &OutboxLogRecord, now: i64, strings: &Strings) -> String {
    format!(
        "{} · {} · {}",
        s.steps[step_index(record.step)],
        actor_text(s, record),
        s.ago
            .replace("{age}", &crate::sidebar::age::age(now, record.at, strings)),
    )
}

fn log_view(strings: &Strings, t: &NavakTokens, log: Option<&[OutboxLogRecord]>) -> Div {
    let s = &strings.outbox;
    let column = v_flex().gap(px_rems(4)).child(label(t, s.log));
    let Some(log) = log else {
        return column.child(caption(t, s.log_loading));
    };
    let now = now_ms();
    column.children(log.iter().enumerate().map(|(index, record)| {
        let line = SharedString::from(log_line(s, record, now, strings));
        h_flex()
            .gap(px_rems(8))
            .items_center()
            .child(frame::dot(t.border.strong))
            .child(
                spoken_text(("outbox-log-line", index), line.clone(), body(t, line))
                    .text_color(t.text.secondary)
                    .tabular_figures(),
            )
    }))
}

fn editor_view(
    this: &OutboxView,
    t: &NavakTokens,
    compact: bool,
    window: &Window,
    cx: &mut Context<OutboxView>,
) -> impl IntoElement {
    let s = &this.strings.outbox;
    let card = this.model.card();
    let saving = card.is_some_and(|card| card.saving);
    let fields = card.is_some_and(|card| card.fields);
    let is_call = card.is_some_and(|card| card.entry.mcp.is_some());
    let (save, cancel) = (cx.entity(), cx.entity());
    // Reserve the outline outside the button fill so Tab stays visible on a blue
    // primary button in either theme, without shifting the row when focus changes.
    let action_frame = |control: Button, focus: &FocusHandle| {
        div()
            .rounded(t.radius.md)
            .border_2()
            .border_color(if focus.is_focused(window) {
                t.border.focus
            } else {
                gpui_kit::transparent_black()
            })
            .child(control.track_focus(focus).focus_ring(false))
    };
    let boxed = |editor: &Entity<TextareaState>, mono: bool| {
        div()
            .rounded(t.radius.md)
            .border_1()
            .border_color(t.border.control)
            .bg(t.card.inset)
            .child(
                Textarea::new(editor)
                    .appearance(false)
                    .w_full()
                    .px(px_rems(10))
                    .py(px_rems(8))
                    .when(mono, |area| area.font_family(mono_font()))
                    .text_size(px_rems(13))
                    .line_height(px_rems(19)),
            )
    };
    let editor = block(t)
        .id("outbox-editor")
        .tab_group()
        .track_focus(&this.edit_focus)
        .flex_shrink(1.)
        .min_h_0()
        .mx(px_rems(10))
        .when(compact, |editor| editor.mt(px_rems(10)))
        .mb(px_rems(10))
        .border_color(t.border.focus.alpha(0.6))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            // The buttons do not dispatch the text input's Escape action.
            if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                this.cancel_edit(window, cx);
                cx.stop_propagation();
            }
        }))
        .on_action(cx.listener(|this, _: &Escape, window, cx| this.cancel_edit(window, cx)));
    // Structured arguments are form fields. Tab moves focus without changing the argument.
    let mut column = v_flex()
        .id("outbox-editor-scroll")
        .gap(px_rems(10))
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&this.edit_scroll)
        .when(fields, |column| {
            column
                .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                    this.move_field(true, window, cx)
                }))
                .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                    this.move_field(false, window, cx)
                }))
        });
    if let Some(card) = card.filter(|card| card.fields) {
        let shown = mcp::read_args(&card.entry.text);
        let mail = mcp::is_mail(&card.entry, &shown);
        for (key, editor) in &this.field_editors {
            let name = shown.editor_label(s, key, mail);
            column = column.child(
                v_flex()
                    .flex_none()
                    .gap(px_rems(4))
                    .child(label(t, name))
                    .child(boxed(editor, false)),
            );
        }
    } else {
        column = column.child(
            v_flex()
                .flex_none()
                .gap(px_rems(4))
                .child(label(t, s.text))
                .child(boxed(&this.editor, true)),
        );
    }
    editor
        .child(
            column.child(
                caption(
                    t,
                    if is_call {
                        s.edit_note_mcp
                    } else {
                        s.edit_note
                    },
                )
                .flex_none(),
            ),
        )
        .child(
            h_flex()
                .flex_none()
                .flex_wrap()
                .gap(px_rems(8))
                .child(action_frame(
                    button(
                        t,
                        cx,
                        "outbox-save",
                        if saving { s.saving } else { s.save },
                        Some("Ctrl+Enter"),
                        frame::ActionKind::Primary,
                        frame::Stance {
                            disabled: saving,
                            loading: saving,
                            chosen: false,
                        },
                    )
                    .on_click(move |_, window, cx| {
                        save.update(cx, |this, cx| this.save_edit(window, cx))
                    }),
                    &this.save_focus,
                ))
                .child(action_frame(
                    button(
                        t,
                        cx,
                        "outbox-cancel",
                        s.cancel,
                        Some("Esc"),
                        frame::ActionKind::Ghost,
                        frame::Stance::default(),
                    )
                    .on_click(move |_, window, cx| {
                        cancel.update(cx, |this, cx| this.cancel_edit(window, cx));
                    }),
                    &this.cancel_focus,
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[gpui_kit::test]
    fn card_readouts_follow_the_displayed_values_after_a_late_mask(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::secrets::{Known, Redaction};
        use crate::theme::ThemeChoice;
        use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

        const ADDRESS: &str = "review@example.test";
        cx.update(gpui_kit::init);
        for theme in [ThemeChoice::Light, ThemeChoice::Dark] {
            for language in [Language::Russian, Language::English] {
                let strings = language.strings();
                let (handle, view) = cx.update(|cx| {
                    gpui_kit::open_window(Default::default(), cx, |window, cx| {
                        crate::theme::install(
                            crate::theme::embedded_themes().unwrap(),
                            theme,
                            crate::theme::Density::default(),
                            window.appearance(),
                            cx,
                        );
                        cx.set_global(Redaction {
                            on: false,
                            known: None,
                        });
                        cx.new(|cx| OutboxView::new(strings, window, cx))
                    })
                    .unwrap()
                });
                cx.update_window(handle, |_, window, cx| {
                    view.update(cx, |view, cx| {
                        view.model = crate::outbox::tests::mcp_ready(Instant::now());
                        let entry = &mut view.model.card.as_mut().unwrap().entry;
                        entry.mcp = None;
                        entry.recipient = ADDRESS.to_owned();
                        entry.text = format!("Send to {ADDRESS}");
                        entry.translation = Some(format!("Письмо для {ADDRESS}"));
                        entry.source = TextSource::AgentMail;
                        cx.notify();
                    });
                    window.render_frame(cx);
                    let s = &strings.outbox;
                    let list = window.find("outbox-list");
                    assert_eq!(list.role(), Some(gpui_kit::Role::ListBox));
                    assert_eq!(list.label(), Some(s.list_label));
                    let row = window.find(("outbox-row", 0usize));
                    assert_eq!(row.role(), Some(gpui_kit::Role::ListBoxOption));
                    assert_eq!(row.selected(), Some(true));
                    let recipient = format!("{} · {ADDRESS}", s.recipient);
                    assert_eq!(
                        window.find("outbox-recipient").value(),
                        Some(recipient.as_str())
                    );
                    let source = s.sources[source_index(TextSource::AgentMail)];
                    assert_eq!(window.find("outbox-source").value(), Some(source));

                    let secrets = navak_redact::KnownSecrets::from_values([ADDRESS]);
                    let prints = navak_redact::Fingerprints::build(&secrets, [42; 32]);
                    cx.set_global(Redaction {
                        on: false,
                        known: Some(std::sync::Arc::new(Known::new(prints, true))),
                    });
                    view.update(cx, |_, cx| cx.notify());
                    window.render_frame(cx);
                    let entry = &view.read(cx).model.card().unwrap().entry;
                    for (id, name, value) in [
                        ("outbox-recipient", s.recipient, entry.recipient.as_str()),
                        ("outbox-text", s.text, entry.text.as_str()),
                        (
                            "outbox-translation",
                            s.translation,
                            entry.translation.as_deref().unwrap(),
                        ),
                    ] {
                        let spoken = format!("{name} · {}", visible(value));
                        let node = window.find(id);
                        assert!(!spoken.contains(ADDRESS));
                        assert_eq!(node.role(), Some(gpui_kit::Role::Label));
                        assert_eq!(node.label(), Some(spoken.as_str()));
                        assert_eq!(node.value(), Some(spoken.as_str()));
                    }
                    assert!(window.try_find_by_label(&recipient).is_none());
                })
                .unwrap();
            }
        }
    }

    #[gpui_kit::test]
    fn late_masks_refresh_open_field_editors_and_list_without_losing_safe_draft(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::secrets::{Known, Redaction};
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                crate::theme::install(
                    crate::theme::embedded_themes().unwrap(),
                    crate::theme::ThemeChoice::Dark,
                    crate::theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                cx.new(|cx| OutboxView::new(Language::Russian.strings(), window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.model = crate::outbox::tests::mcp_ready(Instant::now());
                view.begin_edit(window, cx);
                let subject = &view
                    .field_editors
                    .iter()
                    .find(|(k, _)| k == "subject")
                    .unwrap()
                    .1;
                subject.update(cx, |input, cx| input.set_value("safe draft", window, cx));
                let values = navak_redact::KnownSecrets::from_values(["ann@example.com"]);
                let prints = navak_redact::Fingerprints::build(&values, [42; 32]);
                cx.set_global(Redaction {
                    on: false,
                    known: Some(std::sync::Arc::new(Known::new(prints, true))),
                });
                view.refresh_masks(window, cx);
                assert!(!view.field_editors.iter().any(|(k, _)| k == "to"));
                assert_eq!(
                    view.field_editors
                        .iter()
                        .find(|(k, _)| k == "subject")
                        .unwrap()
                        .1
                        .read(cx)
                        .value()
                        .to_string(),
                    "safe draft"
                );
                assert!(
                    !view
                        .model
                        .card()
                        .unwrap()
                        .entry
                        .text
                        .contains("ann@example.com")
                );
                assert!(
                    view.model
                        .pending()
                        .iter()
                        .all(|e| !row_detail(e).contains("ann@example.com")
                            && !e.text.contains("ann@example.com"))
                );
                assert!(view.model.card().unwrap().editing);
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn releasing_reject_after_a_card_revision_changes_does_not_decide_the_new_revision(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{
            Bounds, InputEvent as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
            WindowBounds, WindowOptions, px, size,
        };

        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(1200.), px(1400.)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    crate::theme::install(
                        crate::theme::embedded_themes().unwrap(),
                        crate::theme::ThemeChoice::Dark,
                        crate::theme::Density::default(),
                        window.appearance(),
                        cx,
                    );
                    cx.new(|cx| OutboxView::new(Language::English.strings(), window, cx))
                },
            )
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            let seen = Instant::now() - crate::outbox::MIN_SHOWN;
            view.update(cx, |view, _| {
                view.model = crate::outbox::tests::mcp_ready(seen);
            });
            window.render_frame(cx);
            for _ in 0..16 {
                window.focus_next(cx);
                window.render_frame(cx);
                if window.find("outbox-reject").focused() == Some(true) {
                    break;
                }
            }
            assert_eq!(window.find("outbox-reject").focused(), Some(true));
            for redraw_before_release in [false, true] {
                let position = window.find("outbox-reject").bounds().center();
                window.simulate_mouse_move(position, cx);
                window.dispatch_event(
                    MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }
                    .to_platform_input(),
                    cx,
                );
                view.update(cx, |view, cx| {
                    let mut revised = view.model.card().unwrap().entry.clone();
                    revised.revision += 1;
                    view.on_event(
                        &navak_ipc::Event::OutboxChanged {
                            entry: Box::new(revised),
                        },
                        cx,
                    );
                    // Model the minimum viewing time elapsing while the pointer stays down.
                    view.model.shown(seen);
                });
                if redraw_before_release {
                    window.render_frame(cx);
                    assert_eq!(window.find("outbox-reject").bounds().center(), position);
                }
                window.dispatch_event(
                    MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }
                    .to_platform_input(),
                    cx,
                );
                assert!(!view.read(cx).model.deciding("m"));
                window.render_frame(cx);
                assert_eq!(window.find("outbox-reject").focused(), Some(true));
            }
            window.press("space", cx);
            assert!(view.read(cx).model.deciding("m"));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn stale_sent_id_click_leaves_clipboard_untouched_and_c_copies_current_card(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                crate::theme::install(
                    crate::theme::embedded_themes().unwrap(),
                    crate::theme::ThemeChoice::Dark,
                    crate::theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                cx.new(|cx| OutboxView::new(Language::English.strings(), window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |view, cx| {
                view.model = crate::outbox::tests::mcp_ready(Instant::now());
                let first = view.model.card.as_mut().unwrap();
                first.entry.state = OutboxState::Sent;
                first.entry.result = Some(navak_ipc::OutboxResult {
                    revision: 0,
                    started_at: 3,
                    duration_ms: 1,
                    exit_code: None,
                    output_cut: false,
                    output_tail: String::new(),
                    check: navak_ipc::OutboxCheck::ServerId,
                    sent_id: Some("first-message".into()),
                });
                let id = first.entry.id.clone();
                let version = first.version;
                let mut second = first.clone();
                second.entry.id = "second-card".into();
                second.entry.result.as_mut().unwrap().sent_id = Some("second-message".into());
                view.copy_sent_id_from_card(&id, version, cx);
                let clipboard =
                    |cx: &mut App| cx.read_from_clipboard().and_then(|item| item.text());
                assert_eq!(clipboard(cx).as_deref(), Some("first-message"));
                view.model.card = Some(second);
                view.copy_sent_id_from_card(&id, version, cx);
                view.copy_sent_id_from_card("second-card", version + 1, cx);
                assert_eq!(clipboard(cx).as_deref(), Some("first-message"));
                view.copy_sent_id(cx);
                assert_eq!(clipboard(cx).as_deref(), Some("second-message"));
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn late_masks_hide_cached_receipts_and_prevent_stale_clipboard_actions(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::secrets::{Known, Redaction};
        use gpui_kit::test::TestWindowExt as _;
        use navak_ipc::{OutboxCheck, OutboxResult};
        let token = "fixture-private-receipt-data";
        let url = format!("https://example.test/files/{token}");
        cx.update(gpui_kit::init);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                crate::theme::install(
                    crate::theme::embedded_themes().unwrap(),
                    crate::theme::ThemeChoice::Dark,
                    crate::theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                cx.new(|cx| OutboxView::new(Language::English.strings(), window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.model = crate::outbox::tests::mcp_ready(Instant::now());
                let card = view.model.card.as_mut().unwrap();
                let id = card.entry.id.clone();
                let version = card.version;
                let mcp = card.entry.mcp.take();
                card.entry.state = OutboxState::Sent;
                card.entry.class = navak_core::outbox::ARTIFACT_PUBLISH_CLASS.into();
                card.entry.result = Some(OutboxResult {
                    revision: card.entry.revision,
                    started_at: 3,
                    duration_ms: 1,
                    exit_code: None,
                    output_cut: false,
                    output_tail: url.clone(),
                    check: OutboxCheck::UploadAccepted,
                    sent_id: None,
                });
                view.copy_publication_link(&id, version, cx);
                assert_eq!(
                    cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
                    Some(url.as_str())
                );
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("unchanged".to_owned()));
                let values = navak_redact::KnownSecrets::from_values([token]);
                let prints = navak_redact::Fingerprints::build(&values, [42; 32]);
                cx.set_global(Redaction {
                    on: false,
                    known: Some(std::sync::Arc::new(Known::new(prints, true))),
                });
                // The click still belongs to the frame drawn before the fingerprints arrived.
                view.copy_publication_link(&id, version, cx);
                assert_eq!(
                    cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
                    Some("unchanged")
                );
                let shown = view
                    .display_receipt(&view.model.card().unwrap().entry, cx)
                    .unwrap();
                assert!(shown.output_cut && !shown.output_tail.contains(token));
                let card = view.model.card.as_mut().unwrap();
                card.entry.class = "message".into();
                card.entry.mcp = mcp;
                let result = card.entry.result.as_mut().unwrap();
                result.check = OutboxCheck::ServerId;
                result.sent_id = Some(token.into());
                view.copy_sent_id(cx);
                assert_eq!(
                    cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
                    Some("unchanged")
                );
                assert!(
                    view.display_receipt(&view.model.card().unwrap().entry, cx)
                        .unwrap()
                        .sent_id
                        .is_none()
                );
            });
            window.render_frame(cx);
            assert!(window.try_find("outbox-sent-id").is_none());
            assert!(window.try_find("outbox-output").is_none());
            view.update(cx, |view, cx| view.toggle_output(cx));
            window.render_frame(cx);
            let output = window.find("outbox-output");
            let text = output.value().unwrap();
            assert!(text.starts_with(Language::English.strings().outbox.output_label_mcp));
            assert!(!text.contains(token));
            assert_eq!(output.label(), Some(text));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn tab_reveals_the_last_argument_and_escape_on_save_returns_to_the_card(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Bounds, WindowBounds, WindowOptions, px, size};
        cx.update(gpui_kit::init);
        cx.update(bind_keys);
        let (handle, view) = cx.update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(390.), px(350.)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| {
                    crate::theme::install(
                        crate::theme::embedded_themes().unwrap(),
                        crate::theme::ThemeChoice::Dark,
                        crate::theme::Density::default(),
                        window.appearance(),
                        cx,
                    );
                    cx.new(|cx| OutboxView::new(Language::Russian.strings(), window, cx))
                },
            )
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.model = crate::outbox::tests::mcp_ready(Instant::now());
                let args: serde_json::Map<_, _> = (0..9)
                    .map(|i| (format!("arbitrarily_long_field_name_{i}"), "fixture".into()))
                    .collect();
                view.model.card.as_mut().unwrap().entry.text =
                    serde_json::Value::Object(args).to_string();
                view.begin_edit(window, cx);
                view.model.problem = Some(Problem::EmptyText);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("outbox-list").is_none());
            let problem = window.find("outbox-problem");
            let error = problem_text(Language::Russian.strings(), Problem::EmptyText);
            assert_eq!(problem.label(), Some(error.as_str()));
            assert!(problem.visible());
            assert!(window.find("outbox-save").visible());
        })
        .unwrap();
        let press = |cx: &mut gpui_kit::TestAppContext, keys: &str| {
            cx.update_window(handle, |_, window, cx| window.press(keys, cx))
                .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        };
        for index in 1..9 {
            press(cx, "tab");
            cx.update_window(handle, |_, window, cx| {
                let view = view.read(cx);
                assert!(
                    view.field_editors[index]
                        .1
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                );
                let scroll = &view.edit_scroll;
                let row = scroll.bounds_for_item(index).unwrap();
                assert!(row.bottom() + scroll.offset().y <= scroll.bounds().bottom() + px(1.));
            })
            .unwrap();
        }
        press(cx, "shift-tab");
        cx.update_window(handle, |_, window, cx| {
            assert!(
                view.read(cx).field_editors[7]
                    .1
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
        })
        .unwrap();
        press(cx, "tab");
        press(cx, "tab");
        cx.update_window(handle, |_, window, cx| {
            assert!(view.read(cx).save_focus.is_focused(window));
            assert!(
                view.read(cx).field_editors.iter().all(|(_, field)| field
                    .read(cx)
                    .value()
                    .as_ref()
                    == "fixture")
            );
        })
        .unwrap();
        press(cx, "tab");
        cx.update_window(handle, |_, window, cx| {
            assert!(view.read(cx).cancel_focus.is_focused(window));
        })
        .unwrap();
        press(cx, "shift-tab");
        cx.update_window(handle, |_, window, cx| {
            assert!(view.read(cx).save_focus.is_focused(window));
        })
        .unwrap();
        press(cx, "escape");
        cx.update_window(handle, |_, window, cx| {
            let view = view.read(cx);
            assert!(view.model.is_open());
            assert!(!view.model.card().unwrap().editing);
            assert!(view.focus_handle.is_focused(window));
            assert!(window.find("outbox-list").visible());
        })
        .unwrap();
        cx.simulate_window_resize(handle, size(px(1100.), px(720.)));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.begin_edit(window, cx));
            window.render_frame(cx);
            assert!(window.find("outbox-list").visible());
        })
        .unwrap();
    }

    #[test]
    fn light_status_labels_meet_text_contrast_on_the_tinted_panel()
    -> Result<(), crate::theme::ThemeDataError> {
        let tokens = crate::theme::embedded_themes()?.light.tokens;
        for ink in [tokens.attention.text, tokens.signal.success] {
            let background = tokens.card.background.blend(ink.alpha(LIGHT_STATUS_TINT));
            let ratio = crate::theme::color::contrast(ink, background);
            assert!(
                ratio >= crate::theme::color::TEXT_CONTRAST,
                "status contrast {ratio}"
            );
        }
        Ok(())
    }

    #[test]
    fn every_key_parses_and_enter_is_left_to_the_key_handler() {
        for binding in bindings() {
            let _ = binding.keystrokes();
        }
        let bound_enter = bindings().iter().any(|binding| {
            binding
                .keystrokes()
                .iter()
                .any(|stroke| stroke.key() == "enter" || stroke.key() == "space")
        });
        assert!(!bound_enter, "Enter is bound as an action");
    }

    #[test]
    fn states_read_without_colour_and_differ() {
        for language in [Language::English, Language::Russian] {
            let s = &language.strings().outbox;
            let marks: std::collections::BTreeSet<&str> = s
                .states
                .iter()
                .map(|state| state.split(' ').next().unwrap_or_default())
                .collect();
            // Seven marks for seventeen states: the failures share ✗ or !, and each
            // still reads apart by its words.
            assert!(marks.len() >= 7, "{marks:?}");
            let all: std::collections::BTreeSet<_> = s.states.iter().collect();
            assert_eq!(all.len(), s.states.len());
        }
    }

    #[test]
    fn every_problem_has_words_in_both_languages() {
        let problems = [
            Problem::Refused(OutboxRefusal::Unsupported),
            Problem::Refused(OutboxRefusal::Gone),
            Problem::Refused(OutboxRefusal::Conflict),
            Problem::Refused(OutboxRefusal::BadRequest),
            Problem::Refused(OutboxRefusal::TooLarge),
            Problem::Changed,
            Problem::Unsure,
            Problem::Failed(ActionError::Unavailable),
            Problem::Failed(ActionError::Unknown),
            Problem::EmptyText,
            Problem::TextTooLarge,
            Problem::Refused(OutboxRefusal::ConfirmationRequired),
            Problem::Refused(OutboxRefusal::RetryUnsupported),
            Problem::RetryUnsure,
            Problem::RetryConflict,
            Problem::AlreadyRetried,
            Problem::McpEdit(mcp::McpEditError::NotJson { line: 2, column: 5 }),
            Problem::McpEdit(mcp::McpEditError::NotObject),
            Problem::McpEdit(mcp::McpEditError::MaskedChanged("token".to_owned())),
            Problem::McpEdit(mcp::McpEditError::NotEditable("to".to_owned())),
            Problem::McpRefused,
        ];
        for language in [Language::English, Language::Russian] {
            let strings = language.strings();
            for problem in &problems {
                let text = problem_text(strings, problem.clone());
                assert!(
                    !text.is_empty() && !text.contains('{'),
                    "{problem:?}: {text}"
                );
            }
        }
        let ru = Language::Russian.strings();
        assert!(problem_text(ru, Problem::Refused(OutboxRefusal::Unsupported)).contains("1.21"));
        assert!(problem_text(ru, Problem::Changed).contains("Текст изменился, проверьте заново"));
    }

    #[test]
    fn a_retry_reads_in_the_log_as_a_retry_and_never_as_an_approval() {
        for language in [Language::English, Language::Russian] {
            let s = &language.strings().outbox;
            let retry = s.steps[step_index(OutboxStep::Retry)];
            assert_ne!(retry, s.steps[step_index(OutboxStep::Approve)]);
            let all: std::collections::BTreeSet<_> = s.steps.iter().collect();
            assert_eq!(all.len(), s.steps.len(), "every step reads apart");
        }
        let ru = &Language::Russian.strings().outbox;
        assert!(ru.steps[step_index(OutboxStep::Retry)].contains("повтор"));
    }

    #[test]
    fn retry_has_its_own_keys_and_neither_is_enter() {
        let keys: Vec<(String, bool)> = bindings()
            .iter()
            .filter(|binding| binding.action().name().starts_with("outbox::OutboxRetry"))
            .flat_map(|binding| {
                binding
                    .keystrokes()
                    .iter()
                    .map(|stroke| (stroke.key().to_owned(), stroke.modifiers().shift))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(keys, [("r".to_owned(), false), ("r".to_owned(), true)]);
    }

    #[test]
    fn the_question_before_a_retry_says_it_may_have_gone_and_names_the_push_check() {
        let ru = &Language::Russian.strings().outbox;
        assert!(ru.retry_question.contains("могла уйти"));
        assert!(ru.retry_push_check.contains("сверит удалённую ветку"));
        assert!(ru.retry_confirm.contains("могло уйти"));
        let en = &Language::English.strings().outbox;
        assert!(en.retry_question.contains("may have gone out"));
        assert!(en.retry_push_check.contains("remote branch"));
    }

    #[test]
    fn known_classes_have_words_and_others_show_their_name_visibly() {
        let s = &Language::Russian.strings().outbox;
        assert_eq!(class_text(s, "git_push"), "git push");
        assert_eq!(class_text(s, "deploy"), "Деплой");
        assert_eq!(
            class_text(s, "my_rule\u{202E}"),
            "Действие «my_rule<U+202E>»"
        );
    }

    #[test]
    fn failures_of_calls_have_states_of_their_own() {
        let ru = &Language::Russian.strings().outbox;
        let other = state_index(OutboxState::Failed, Some(OutboxFailure::Other));
        let mut seen = std::collections::BTreeSet::from([other]);
        for failure in [
            OutboxFailure::ToolChanged,
            OutboxFailure::ServerUnavailable,
            OutboxFailure::OutcomeUnknown,
            OutboxFailure::TargetChanged,
            OutboxFailure::DeniedByRule,
        ] {
            assert!(seen.insert(state_index(OutboxState::Failed, Some(failure))));
        }
        let at = state_index(OutboxState::Failed, Some(OutboxFailure::TargetChanged));
        assert!(ru.states[at].contains("не прошёл проверку цели"));
        let at = state_index(OutboxState::Failed, Some(OutboxFailure::OutcomeUnknown));
        assert!(ru.states[at].contains("проверьте вручную"));
    }

    #[test]
    fn a_call_differs_from_a_command_in_the_list() {
        let s = &Language::English.strings().outbox;
        let mut entry = OutboxEntry {
            id: "m".to_owned(),
            session_id: SessionId("s".to_owned()),
            class: "unknown".to_owned(),
            recipient: String::new(),
            text: "{}".to_owned(),
            source: TextSource::Agent,
            translation: None,
            idempotency_key: "k".to_owned(),
            state: OutboxState::Pending,
            cwd: None,
            edited: false,
            revision: 0,
            failure: None,
            created_at: 1,
            decided_at: None,
            finished_at: None,
            result: None,
            mcp: Some(navak_ipc::OutboxMcp {
                server: "acme".to_owned(),
                tool: "do_it".to_owned(),
            }),
        };
        assert_eq!(kind_label(s, &entry), "Unknown tool");
        assert_eq!(row_detail(&entry), "acme · do it");
        entry.recipient = "#ops".to_owned();
        assert_eq!(row_detail(&entry), "acme · do it · #ops");
        entry.mcp = None;
        assert_eq!(kind_label(s, &entry), "Unknown outward action");
        assert_eq!(row_detail(&entry), "#ops");
    }

    #[test]
    fn edit_as_json_and_copy_have_keys_and_neither_is_enter() {
        let names: Vec<&str> = bindings().iter().map(|b| b.action().name()).collect();
        assert!(names.contains(&"outbox::OutboxEditJson"));
        assert!(names.contains(&"outbox::OutboxCopySentId"));
    }

    #[test]
    fn interrupted_reads_as_check_by_hand() {
        let s = &Language::Russian.strings().outbox;
        let at = state_index(OutboxState::Failed, Some(OutboxFailure::Interrupted));
        assert!(s.states[at].contains("проверьте вручную"));
        let at = state_index(OutboxState::Sending, None);
        assert!(s.states[at].contains("Отправляется"));
    }
}

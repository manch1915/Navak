//! The message field under the feed.
//!
//! [`ComposerView`] owns the multi-line text input of the component library
//! (`TextareaState`, growing with its text up to [`MAX_ROWS`] rows and
//! scrolling past them) and the field's model ([`Composer`]). The input
//! keeps the text; the model is brought in step with it only when it is
//! needed (a press of `Enter`, a check, a draft), so typing into a long text
//! copies nothing.
//!
//! `Enter` sends, `Shift+Enter` breaks the line (the input does that
//! itself), `Ctrl+Enter` steers into a running turn. What a press does comes
//! from [`crate::composer::send::decide`]; a message goes to the window as a
//! [`ComposerRequest`], from there through the engine bridge, and its answer
//! comes back by [`ComposerView::send_done`]. Until then the field is read
//! only; a refusal leaves the text in place with the reason over the field.
//!
//! Which session a message and its answer belong to, the drafts of the
//! sessions not open and their notices are [`Desk`]'s: the view only moves
//! text between it and the input.
//!
//! The field is a sibling of the feed in the window, not inside it: the
//! feed's capture of `Ctrl+C` and `Ctrl+A` lies on the feed's own focus path
//! only and never sees the field's keys.

pub mod attachments;
pub mod bench;
mod card;
pub(crate) mod dictation;
pub mod look;
pub mod menu;
mod page_element;
pub mod place;
pub mod probe;
mod put_back;
#[cfg(test)]
mod tests;

use gpui_kit::component::input::{
    Enter, Escape, IndentInline, InlineToken, InputContent, InputEvent, MoveDown, MovePageDown,
    MovePageUp, MoveUp, Textarea, TextareaState,
};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, Focusable as _, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{ScrollStrategy, UniformListScrollHandle};
use navak_core::model::{SessionId, SessionState};

use crate::composer::commands::CommandCache;
use crate::composer::files::{self, FileIndex, Limits, WalkSlot};
use crate::composer::keys::{BoundBy, FIELD_CONTEXT, KEYS, KeyAction};
use crate::composer::menu::{MenuNote, MenuStatus};
use crate::composer::{
    Answered, Chip, ChipKind, Composer, Decision, Desk, Draft, Follow, Hold, Notice, Phase, Popup,
    Press, TriggerKind,
};
use crate::engine::{ActionError, ActionRequest, MESSAGE_REQUESTS, RequestId, SessionAction};
use crate::i18n::Strings;
use crate::sessions::search::Searches;
use crate::theme::{ActiveTokens as _, px_rems};
use look::{r, size};

/// Rows the field grows to before it scrolls.
pub const MAX_ROWS: usize = 10;
/// The widest the field gets; centred under the feed beyond that, as wide
/// as the feed's column.
const FIELD_MAX_PX: u16 = crate::feed_view::row::COLUMN_PX;

gpui_kit::actions!(
    composer,
    [
        /// Moves focus to the previous region: field, feed, panel.
        FocusPreviousRegion,
        /// Takes the last attachment off the message.
        RemoveLastAttachment,
        /// Starts or finishes local voice typing in the current field.
        ToggleDictation,
    ]
);

/// Registers the field's keys. Call once after `gpui_kit::init`.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The field's own bindings, from the window rows of
/// [`crate::composer::keys::KEYS`]; `Enter`, `Shift+Enter`, `Ctrl+Enter`
/// and `Esc` are the text input's. `F6` is bound by the feed, which owns
/// the action, from the same table.
pub fn bindings() -> Vec<KeyBinding> {
    KEYS.iter()
        .filter(|entry| entry.bound_by == BoundBy::Window)
        .filter_map(|entry| match entry.action {
            KeyAction::PreviousRegion => Some(KeyBinding::new(
                entry.keys,
                FocusPreviousRegion,
                Some(crate::sidebar::WINDOW_CONTEXT),
            )),
            _ => None,
        })
        .chain(
            KEYS.iter()
                .filter(|entry| entry.bound_by == BoundBy::Field)
                .filter_map(|entry| match entry.action {
                    KeyAction::RemoveAttachment => Some(KeyBinding::new(
                        entry.keys,
                        RemoveLastAttachment,
                        Some(FIELD_CONTEXT),
                    )),
                    _ => None,
                }),
        )
        .collect()
}

/// Request ids of `commands.list` start here, above the messages'.
pub const COMMAND_REQUESTS: u64 = MESSAGE_REQUESTS + (1 << 61);

/// The menus follow the caret only in texts up to this size: finding the
/// query reads the text from its start (code fences), and a longer text is
/// not read on every keystroke.
pub const MENU_TEXT_LIMIT: usize = 64 * 1024;

/// The file index goes this long after the `@` menu last closed.
const INDEX_IDLE: Duration = Duration::from_secs(60);

/// The file index of the open session's folder.
struct FileState {
    root: PathBuf,
    index: Option<Arc<FileIndex>>,
    /// A walk is under way; its number, so a result for an older one is
    /// dropped.
    building: Option<u64>,
    /// Stops the walk under way.
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for FileState {
    /// The session left, the folder changed or the window closed: the walk
    /// under way stops at its next entry.
    fn drop(&mut self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

impl FileState {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            index: None,
            building: None,
            cancel: Arc::default(),
        }
    }
}

/// The input's content for a draft: its text with a token on every chip,
/// so the input keeps each chip one unit. A chip the input would not take
/// stays plain text.
pub fn content_of(draft: &Draft) -> InputContent {
    let mut content = InputContent::new(draft.text.clone());
    let mut placed: Vec<(std::ops::Range<usize>, InlineToken)> = Vec::new();
    for chip in draft.token_chips() {
        let Some(text) = draft.text.get(chip.range.clone()) else {
            continue;
        };
        // What the input would refuse anyway is left out here, so the
        // content is not copied on every chip to survive a refusal.
        if chip.range.is_empty()
            || placed
                .last()
                .is_some_and(|(range, _)| range.end > chip.range.start)
        {
            continue;
        }
        let token = token_of(&chip.kind, text);
        match content.with_token(chip.range.clone(), token.clone()) {
            Ok(with) => {
                content = with;
                placed.push((chip.range.clone(), token));
            }
            // A chip splitting a character: rare enough to start over with
            // the tokens taken so far.
            Err(_) => {
                content = placed.iter().fold(
                    InputContent::new(draft.text.clone()),
                    |content, (range, token)| {
                        content
                            .clone()
                            .with_token(range.clone(), token.clone())
                            .unwrap_or(content)
                    },
                );
            }
        }
    }
    content
}

/// The input's token for a chip of `kind` covering `text`.
fn token_of(kind: &ChipKind, text: &str) -> InlineToken {
    let id = match kind {
        ChipKind::Path(path) => format!("path:{path}"),
        ChipKind::Command(name) => format!("command:{name}"),
        ChipKind::PageElement(element) => page_element::token_id(element),
    };
    InlineToken::new(id, text.to_owned()).with_label(kind.label().into_owned())
}

/// A message for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct ComposerRequest(pub ActionRequest);

/// `Esc` in an empty field: focus goes to the feed.
#[derive(Clone, Copy, Debug)]
pub struct ComposerLeave;

/// The field got an answer that may belong to a draft open in another
/// pane of the window: the other fields settle.
#[derive(Clone, Copy, Debug)]
pub struct ComposerDrafts;

impl EventEmitter<ComposerRequest> for ComposerView {}
impl EventEmitter<ComposerLeave> for ComposerView {}
impl EventEmitter<ComposerDrafts> for ComposerView {}

/// The message field. See the module documentation.
pub struct ComposerView {
    // Only a fresh native gesture can expose a page-supplied name in this field.
    pick_names: std::collections::VecDeque<(String, u64)>,
    voice_controls: Option<dictation::Controls>,
    voice: dictation::State,
    strings: &'static Strings,
    desk: Desk,
    input: Entity<TextareaState>,
    state: Option<SessionState>,
    link_down: bool,
    /// The input's text changed since the model last read it.
    dirty: bool,
    /// Whether the input holds nothing but whitespace.
    blank: bool,
    /// The placeholder last given to the input.
    placeholder: &'static str,
    /// Messages the engine took, for the check.
    sent: u64,
    frames: u64,
    /// The timer of the next repeat of a lost message; a newer one
    /// replaces it.
    retry_timer: Option<gpui_kit::Task<()>>,
    /// The menu at the caret.
    popup: Popup,
    menu_scroll: UniformListScrollHandle,
    /// The text length and caret the menu last followed.
    followed: Option<(usize, usize)>,
    /// The session's folder, for the file menu.
    folder: Option<PathBuf>,
    commands: Option<CommandCache>,
    /// The `commands.list` on its way.
    commands_request: Option<RequestId>,
    next_command_request: u64,
    files: Option<FileState>,
    next_walk: u64,
    /// Tickets of menu searches: a newer one cancels the older.
    searches: Searches,
    search_task: Option<gpui_kit::Task<()>>,
    /// Drops the file index after the menu has been idle.
    release_timer: Option<gpui_kit::Task<()>>,
    /// Attachments on their way, the drafts file and the history.
    extras: attachments::Extras,
    probe: Option<probe::ComposerProbe>,
    bench: Option<bench::ComposerBench>,
    _subscriptions: Vec<Subscription>,
    /// The switches drawn on the card's bottom row (`crate::switches_view`).
    switches: Option<gpui_kit::AnyView>,
    /// The queue drawn on top of the card (`crate::queue_view`). Weak: the
    /// queue holds the field.
    queue: Option<gpui_kit::WeakEntity<crate::queue_view::QueueView>>,
    /// The branch named in the line under the card.
    branch: card::Branch,
}

/// Bytes of text up to which blankness is read from the text itself; a
/// longer text is never only whitespace in practice and is not walked on
/// every keystroke.
const BLANK_CHECK_BYTES: usize = 4096;

impl ComposerView {
    /// An empty field with no session.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = strings.composer.placeholder_no_session;
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, MAX_ROWS)
                .submit_on_enter(true)
                .placeholder(placeholder)
        });
        input.update(cx, |input, cx| input.set_disabled(true, cx));
        let subscription = cx.subscribe_in(&input, window, Self::on_input);
        let pick_masks = cx.observe_global::<crate::secrets::Redaction>(|_, cx| cx.notify());
        // The caret moves without a change of text: the menu follows it.
        let caret = cx.observe(&input, |this, _, cx| this.follow(cx));
        cx.on_next_frame(window, |this: &mut Self, window, cx| {
            this.read_drafts(window, cx)
        });
        // The window closing within the pause before a write still writes.
        let closing = cx.on_release(|this, cx| this.save_on_close(cx));
        Self {
            pick_names: Default::default(),
            voice_controls: None,
            voice: dictation::State::Idle,
            strings,
            desk: Desk::new(),
            input,
            state: None,
            link_down: false,
            dirty: false,
            blank: true,
            placeholder,
            sent: 0,
            frames: 0,
            retry_timer: None,
            popup: Popup::new(),
            menu_scroll: UniformListScrollHandle::new(),
            followed: None,
            folder: None,
            commands: None,
            commands_request: None,
            next_command_request: COMMAND_REQUESTS,
            files: None,
            next_walk: 0,
            searches: Searches::default(),
            search_task: None,
            release_timer: None,
            extras: attachments::Extras::new(),
            probe: None,
            bench: None,
            _subscriptions: vec![subscription, caret, closing, pick_masks],
            switches: None,
            queue: None,
            branch: card::Branch::default(),
        }
    }

    /// Arms the field check (`--composer-act=…`) and the measurement
    /// (`--bench-composer`); both start once a session is open.
    pub fn arm(
        &mut self,
        probe: Option<probe::ComposerProbe>,
        bench: Option<bench::ComposerBench>,
    ) {
        self.probe = probe;
        self.bench = bench;
    }

    fn on_input(
        &mut self,
        _: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.changed(cx);
                self.follow(cx);
            }
            // `Shift+Enter` has already broken the line.
            InputEvent::PressEnter { shift: true, .. } => {}
            InputEvent::PressEnter { secondary, .. } => {
                let press = if *secondary {
                    Press::CtrlEnter
                } else {
                    Press::Enter
                };
                self.submit(press, window, cx);
            }
            InputEvent::Focus => cx.notify(),
            // The menu belongs to the field: with focus elsewhere its keys
            // would not reach it.
            InputEvent::Blur => {
                if self.popup.focus_moved(false) {
                    self.menu_closed(cx);
                }
                cx.notify();
            }
        }
    }

    /// The input's text changed: cheap bookkeeping only, the text itself
    /// is read when it is needed.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.dirty_draft(cx);
        let blank = blank(&self.input.read(cx).value_if_short());
        let notice = self.desk.notice();
        self.desk.edited(blank);
        if blank != self.blank || notice != self.desk.notice() {
            self.blank = blank;
            cx.notify();
        }
    }

    // --- From the window ---------------------------------------------------------

    /// Writes to `session` (in `state`) from now on, or to nothing. The
    /// text of the session left stays as its draft.
    pub fn set_session(
        &mut self,
        session: Option<(SessionId, SessionState)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (id, state) = match session {
            Some((id, state)) => (Some(id), Some(state)),
            None => (None, None),
        };
        self.state = state;
        if self.desk.current() != id.as_ref() {
            self.pick_names.clear();
            self.cancel_dictation(cx);
            self.sync(cx);
            if let Some(draft) = self.desk.switch(id) {
                self.load(&draft, window, cx);
            }
            self.schedule_retry(cx);
            // Nothing of the session left stays in memory "just in case".
            self.popup.close();
            self.followed = None;
            self.commands = None;
            self.commands_request = None;
            self.searches.cancel();
            self.search_task = None;
            self.files = None;
            self.release_timer = None;
        }
        self.refresh(window, cx);
    }

    /// The state of the session written to changed.
    pub fn set_state(&mut self, state: SessionState, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != Some(state) {
            self.state = Some(state);
            // A turn may have switched the branch.
            self.branch.stale();
            self.refresh(window, cx);
        }
    }

    /// Draws `switches` on the card's bottom row.
    pub fn set_switches(&mut self, switches: gpui_kit::AnyView) {
        self.switches = Some(switches);
    }

    /// Draws `queue` on top of the card, over the text.
    pub fn set_queue(&mut self, queue: gpui_kit::WeakEntity<crate::queue_view::QueueView>) {
        self.queue = Some(queue);
    }

    /// Whether focus is in the queue drawn inside the card, whose keys
    /// pass through the field's on their way.
    fn queue_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.queue
            .as_ref()
            .and_then(|queue| queue.upgrade())
            .is_some_and(|queue| queue.read(cx).has_focus(window, cx))
    }

    /// The session written to, if any.
    pub fn session(&self) -> Option<&SessionId> {
        self.desk.current()
    }

    /// The session is gone: its parked draft goes too.
    pub fn forget(&mut self, session: &SessionId) {
        self.desk.forget(session);
    }

    /// The link to the engine went down or came back.
    pub fn set_link_down(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.link_down != down {
            self.link_down = down;
            if down {
                self.cancel_dictation(cx);
            }
            if !down {
                self.desk.link_back();
                self.schedule_retry(cx);
            }
            self.refresh(window, cx);
        }
    }

    /// Whether `request` is one of the field's.
    pub fn owns(request: RequestId) -> bool {
        request.0 >= MESSAGE_REQUESTS
    }

    /// Moves every request id the field draws (messages, uploads, command
    /// lists) up by `base`, before the first: each pane of a split window
    /// has a range of its own (`crate::split::request_base`).
    pub fn set_request_base(&mut self, base: u64) {
        self.desk.shift_requests(base);
        self.extras.shift_requests(base);
        self.next_command_request += base;
    }

    /// The engine answered a message.
    pub fn send_done(
        &mut self,
        request: RequestId,
        outcome: Result<(), ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if Self::is_upload(request) {
            // The upload's own record names its session: the open one may be
            // another by now.
            if let Err(error) = outcome {
                self.upload_finished(request, Err(error), cx);
            }
            return;
        }
        if self.commands_request == Some(request) {
            self.commands_request = None;
            if outcome.is_err() {
                self.popup
                    .set_status(TriggerKind::Command, MenuStatus::Failed);
                cx.notify();
            }
            return;
        }
        // The answer is compared with the text the field holds now.
        self.sync(cx);
        let taken = outcome.is_ok();
        let answered = self.desk.answer(request, outcome);
        match answered {
            Answered::NotMine => return,
            Answered::Open { cleared: true } => {
                self.cancel_dictation(cx);
                self.history_reset();
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.dirty = false;
                self.blank = true;
                self.desk.edited(true);
            }
            Answered::Open { .. } | Answered::Parked => {}
        }
        if answered.touches_drafts() {
            self.dirty_draft(cx);
        }
        if taken {
            self.sent += 1;
        }
        self.schedule_retry(cx);
        self.refresh(window, cx);
        // A pane holding the session open, or holding it read only while
        // the message went, takes the answer.
        cx.emit(ComposerDrafts);
    }

    /// Shares the drafts of the window's other panes, before the first
    /// session opens.
    pub fn share_drafts(&mut self, shelf: crate::composer::desk::DraftShelf) {
        self.desk.share(shelf);
    }

    /// Another pane's field got an answer: the open session takes what
    /// was meant for it, and the field's look follows.
    pub fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(cx);
        if let Some(settled) = self.desk.settle() {
            if settled.cleared {
                self.cancel_dictation(cx);
                self.history_reset();
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.dirty = false;
                self.blank = true;
            }
            if let Some(session) = self.desk.current().cloned() {
                for engine_id in settled.orphans {
                    self.forget_upload(session.clone(), engine_id, cx);
                }
            }
            self.dirty_draft(cx);
            self.schedule_retry(cx);
        }
        self.refresh(window, cx);
    }

    /// The engine answered a `commands.list` of the field.
    pub fn commands_arrived(
        &mut self,
        request: RequestId,
        session: &SessionId,
        list: navak_ipc::CommandList,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only the answer to the request on its way: an older one may hold
        // a list the engine has since said is out of date.
        if self.commands_request != Some(request) {
            return;
        }
        self.commands_request = None;
        if self.desk.current() != Some(session) {
            return;
        }
        self.commands = Some(CommandCache::new(session.clone(), list, Instant::now()));
        self.refilter(cx);
    }

    /// `session.commands`: the session's commands changed. The list goes
    /// stale; an open `/` menu reads it again at once.
    pub fn commands_changed(&mut self, session: &SessionId, cx: &mut Context<Self>) {
        if let Some(cache) = &mut self.commands {
            cache.invalidate(session);
        }
        if self.desk.current() != Some(session) {
            return;
        }
        // An answer already on its way may predate the change.
        self.commands_request = None;
        if self
            .popup
            .menu()
            .is_some_and(|m| m.kind() == TriggerKind::Command)
        {
            self.ensure_commands(cx);
        }
    }

    /// The session's working directory can arrive after a mention query is open.
    pub fn set_folder(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.folder == folder {
            return;
        }
        self.folder = folder;
        self.branch = Default::default();
        self.files = None;
        if let Some(query) = self
            .popup
            .menu()
            .filter(|menu| menu.kind() == TriggerKind::Mention)
        {
            let text = query.text().to_owned();
            self.popup
                .set_items(TriggerKind::Mention, &text, Vec::new(), None);
            self.ensure_index(cx);
            self.refilter(cx);
        }
        cx.notify();
    }

    // --- The menu at the caret ------------------------------------------------------

    /// The menu, for checks.
    pub fn popup(&self) -> &Popup {
        &self.popup
    }

    /// Bytes the file index keeps, and its entries; zeros without one.
    pub fn index_size(&self) -> (usize, usize) {
        self.files
            .as_ref()
            .and_then(|files| files.index.as_ref())
            .map_or((0, 0), |index| (index.bytes(), index.len()))
    }

    /// Follows the open `@` or `/` query before the caret: opens, filters
    /// or closes the menu.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let (len, caret) = {
            let input = self.input.read(cx);
            (input.text().len(), input.cursor())
        };
        if self.followed == Some((len, caret)) && !self.dirty {
            return;
        }
        self.followed = Some((len, caret));
        let query = if len <= MENU_TEXT_LIMIT && self.desk.current().is_some() {
            self.sync(cx);
            self.desk.composer().query()
        } else {
            None
        };
        match self.popup.follow(query.as_ref()) {
            Follow::Same => {}
            Follow::Opened(kind) => {
                self.release_timer = None;
                self.menu_scroll.scroll_to_item(0, ScrollStrategy::Top);
                match kind {
                    TriggerKind::Command => self.ensure_commands(cx),
                    TriggerKind::Mention => self.ensure_index(cx),
                }
                self.refilter(cx);
                cx.notify();
            }
            Follow::Filter => {
                self.menu_scroll.scroll_to_item(0, ScrollStrategy::Top);
                self.refilter(cx);
            }
            Follow::Closed => self.menu_closed(cx),
        }
    }

    /// Asks for the session's commands unless a fresh list is at hand.
    fn ensure_commands(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.desk.current().cloned() else {
            return;
        };
        let fresh = self
            .commands
            .as_ref()
            .is_some_and(|c| c.is_fresh(&session, Instant::now()));
        if fresh || self.commands_request.is_some() {
            return;
        }
        self.next_command_request += 1;
        let request = RequestId(self.next_command_request);
        self.commands_request = Some(request);
        cx.emit(ComposerRequest(ActionRequest {
            request,
            session,
            action: SessionAction::ListCommands,
        }));
    }

    /// Builds the folder's index in the background unless a fresh one is
    /// at hand or on its way; a stale one answers meanwhile.
    fn ensure_index(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.folder.clone() else {
            return;
        };
        let files = self
            .files
            .get_or_insert_with(|| FileState::new(root.clone()));
        let stale = files.index.as_ref().is_none_or(|index| index.is_stale());
        if !stale || files.building.is_some() {
            return;
        }
        // A walk stuck in a slow file system call holds its place; no more
        // than two run at once. The menu says it is indexing and tries again
        // the next time it opens or filters.
        let Some(slot) = WalkSlot::take() else {
            tracing::debug!("file index walks are all busy");
            return;
        };
        self.next_walk += 1;
        let walk = self.next_walk;
        files.building = Some(walk);
        let cancel = files.cancel.clone();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let spawned = std::thread::Builder::new()
            .name("navak-file-index".to_owned())
            .spawn(move || {
                let _slot = slot;
                let Some(index) = FileIndex::build_until(&root, Limits::default(), &cancel) else {
                    tracing::debug!("file index walk stopped: no longer wanted");
                    return;
                };
                tracing::debug!(
                    entries = index.len(),
                    truncated = index.truncated(),
                    bytes = index.bytes(),
                    took_ms = index.took().as_millis() as u64,
                    "file index built"
                );
                let _ = sender.send(index);
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "cannot start the file index thread");
            files.building = None;
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(index) = receiver.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.index_built(walk, index, cx));
        })
        .detach();
    }

    /// A walk finished: kept if it is still the one wanted.
    fn index_built(&mut self, walk: u64, index: FileIndex, cx: &mut Context<Self>) {
        let Some(files) = &mut self.files else {
            return;
        };
        if files.building != Some(walk) || files.root != index.root() {
            return;
        }
        files.building = None;
        files.index = Some(Arc::new(index));
        if self
            .popup
            .menu()
            .is_some_and(|m| m.kind() == TriggerKind::Mention)
        {
            self.refilter(cx);
        } else {
            self.schedule_release(cx);
        }
    }

    /// Filters the open menu again, off the window's thread; an older
    /// search still running is cancelled.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = self.popup.menu() else {
            return;
        };
        let kind = menu.kind();
        let text = menu.text().to_owned();
        let ticket = self.searches.begin();
        let job: gpui_kit::Task<Option<(Vec<crate::composer::MenuItem>, Option<MenuNote>)>> =
            match kind {
                TriggerKind::Command => {
                    let Some(cache) = self.commands.as_ref() else {
                        self.popup.set_status(kind, MenuStatus::Loading);
                        return;
                    };
                    let list = cache.list().clone();
                    cx.background_executor().spawn(async move {
                        Some(crate::composer::commands::items(
                            &list.commands,
                            list.origin,
                            &text,
                        ))
                    })
                }
                TriggerKind::Mention => {
                    let Some(files) = self.files.as_ref() else {
                        self.popup.set_status(kind, MenuStatus::Loading);
                        return;
                    };
                    let Some(index) = files.index.clone() else {
                        self.popup.set_status(kind, MenuStatus::Loading);
                        return;
                    };
                    let note = if files.building.is_some() {
                        Some(MenuNote::Refreshing)
                    } else if index.truncated() {
                        Some(MenuNote::Truncated(index.len()))
                    } else {
                        None
                    };
                    let ticket = ticket.clone();
                    cx.background_executor().spawn(async move {
                        files::search(&index, &text, &ticket).map(|items| (items, note))
                    })
                }
            };
        let text = self
            .popup
            .menu()
            .map(|m| m.text().to_owned())
            .unwrap_or_default();
        self.search_task = Some(cx.spawn(async move |this, cx| {
            let Some((items, note)) = job.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.searches.is_current(&ticket)
                    && this.popup.set_items(kind, &text, items, note)
                {
                    cx.notify();
                }
            });
        }));
    }

    /// The menu closed: the file index goes after a while unless the menu
    /// opens again.
    fn menu_closed(&mut self, cx: &mut Context<Self>) {
        self.searches.cancel();
        self.search_task = None;
        self.schedule_release(cx);
        cx.notify();
    }

    fn schedule_release(&mut self, cx: &mut Context<Self>) {
        if self.files.is_none() {
            return;
        }
        self.release_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(INDEX_IDLE).await;
            let _ = this.update(cx, |this, _| {
                let open = this
                    .popup
                    .menu()
                    .is_some_and(|m| m.kind() == TriggerKind::Mention);
                if !open {
                    this.files = None;
                }
            });
        }));
    }

    /// Check the draft limit before arming the native picker and again when its result arrives.
    pub(crate) fn can_add_page_element(&mut self, cx: &mut Context<Self>) -> bool {
        self.sync(cx);
        let allowed = self.desk.can_add_page_element();
        if !allowed {
            cx.notify();
        }
        allowed
    }

    pub(crate) fn draft_for_page_pick(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Vec<navak_ipc::PreviewPickedElement>> {
        self.can_add_page_element(cx)
            .then(|| self.desk.page_elements().cloned().collect())
    }

    /// Adds a manually selected preview element to the open draft. An interior
    /// selection stays available for editing when focus returns from the preview.
    pub(crate) fn insert_page_element(
        &mut self,
        session: &SessionId,
        element: navak_ipc::PreviewPickedElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session() != Some(session) || !self.editable(cx) || !self.can_add_page_element(cx) {
            return false;
        }
        let named = element.has_named_selector();
        let kind = ChipKind::PageElement(element);
        let token = token_of(&kind, &kind.wire());
        let grant = if named {
            crate::secrets::Redaction::known(cx)
                .map(|known| (token.id().to_string(), known.generation()))
        } else {
            None
        };
        let inserted = self.input.update(cx, |input, cx| {
            let end = input.text().len();
            let selection = input.selected_range();
            let reversed = input.cursor() == selection.start;
            if input
                .replace_range_with_token(end..end, token, window, cx)
                .is_err()
            {
                return false;
            }
            if !selection.is_empty() || selection.end < end {
                input.set_selected_range_with_direction(selection, reversed, cx);
            }
            true
        });
        if inserted {
            if let Some(grant) = grant {
                if self.pick_names.len() == navak_core::preview::MAX_PICKED_ELEMENTS {
                    self.pick_names.pop_front();
                }
                self.pick_names.push_back(grant);
            }
            self.changed(cx);
            self.follow(cx);
            cx.notify();
        }
        inserted
    }

    /// Puts the selected item in place of the query: a chip and a space
    /// after it, so typing goes on after the chip.
    pub fn accept_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // A field that is sending or composing takes no pick, by click or
        // by key: the programmatic edits below would bypass its read-only
        // state.
        if !self.editable(cx) {
            return false;
        }
        let Some((range, chip)) = self.popup.accept() else {
            return false;
        };
        let wire = chip.wire();
        let token = token_of(&chip, &wire);
        self.input.update(cx, |input, cx| {
            if input
                .replace_range_with_token(range.clone(), token, window, cx)
                .is_err()
            {
                // The input would not take the chip: the path goes in as text.
                input.set_selected_range(range, cx);
                input.insert(wire, window, cx);
            }
            input.insert(" ".to_owned(), window, cx);
        });
        self.changed(cx);
        self.follow(cx);
        self.menu_closed(cx);
        true
    }

    /// Moves the menu's selection; for checks and the keys.
    pub fn step_menu(&mut self, steps: isize, cx: &mut Context<Self>) -> bool {
        if !self.popup.step(steps) {
            return false;
        }
        self.reveal_selection();
        cx.notify();
        true
    }

    /// Closes the menu for this query; for checks and `Esc`.
    pub fn dismiss_menu(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.popup.dismiss() {
            return false;
        }
        self.menu_closed(cx);
        true
    }

    fn reveal_selection(&self) {
        if let Some(row) = self.popup.menu().and_then(|m| m.selected_row()) {
            self.menu_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    fn menu_open(&self) -> bool {
        self.popup.menu().is_some_and(|m| !m.rows().is_empty())
    }

    fn capture_down(&mut self, _: &MoveDown, window: &mut Window, cx: &mut Context<Self>) {
        // The queue's editor lies inside the field's card: its keys are
        // its own.
        if self.queue_has_focus(window, cx) {
            return;
        }
        if self.menu_open() {
            if self.step_menu(1, cx) {
                cx.stop_propagation();
            }
        } else if !self.popup.is_open()
            && self.history_step(crate::composer::history::Step::Newer, window, cx)
        {
            cx.stop_propagation();
        }
    }

    fn capture_up(&mut self, _: &MoveUp, window: &mut Window, cx: &mut Context<Self>) {
        // The queue's editor lies inside the field's card: its keys are
        // its own.
        if self.queue_has_focus(window, cx) {
            return;
        }
        if self.menu_open() {
            if self.step_menu(-1, cx) {
                cx.stop_propagation();
            }
        } else if !self.popup.is_open()
            && self.history_step(crate::composer::history::Step::Older, window, cx)
        {
            cx.stop_propagation();
        }
    }

    fn capture_page_down(&mut self, _: &MovePageDown, window: &mut Window, cx: &mut Context<Self>) {
        // The queue's editor lies inside the field's card: its keys are
        // its own.
        if self.queue_has_focus(window, cx) {
            return;
        }
        if self.menu_open() && self.popup.page(menu::VISIBLE_ROWS as isize) {
            self.reveal_selection();
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn capture_page_up(&mut self, _: &MovePageUp, window: &mut Window, cx: &mut Context<Self>) {
        // The queue's editor lies inside the field's card: its keys are
        // its own.
        if self.queue_has_focus(window, cx) {
            return;
        }
        if self.menu_open() && self.popup.page(-(menu::VISIBLE_ROWS as isize)) {
            self.reveal_selection();
            cx.notify();
            cx.stop_propagation();
        }
    }

    /// `Esc` with the menu open closes the menu and nothing else: focus
    /// stays in the field and the feed does not get it.
    fn capture_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        if self.cancel_dictation(cx) {
            cx.stop_propagation();
            return;
        }
        // The queue's editor lies inside the field's card: its keys are
        // its own.
        if self.queue_has_focus(window, cx) {
            return;
        }
        if self.dismiss_menu(cx) {
            cx.stop_propagation();
        }
    }

    /// Whether the field takes edits now: no message of its own on its
    /// way and no composition in progress.
    fn editable(&self, cx: &App) -> bool {
        let sending = self
            .desk
            .current()
            .is_some_and(|id| self.desk.is_sending_from(id));
        !sending && !self.input.read(cx).is_composing()
    }

    /// `Enter` or `Tab` with the menu open: picks the selected item, or does
    /// nothing at all while there is nothing current to pick yet (the list
    /// is being read, or the field takes no edits). A menu whose search
    /// found nothing leaves the key to the field, so `Enter` sends.
    fn menu_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.popup.key(self.editable(cx)) {
            crate::composer::MenuKey::Pass => {}
            crate::composer::MenuKey::Hold => cx.stop_propagation(),
            crate::composer::MenuKey::Accept => {
                self.accept_menu(window, cx);
                cx.stop_propagation();
            }
        }
    }

    /// `Shift+Enter` and `Ctrl+Enter` are left to the field.
    fn capture_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if action.secondary || action.shift || self.queue_has_focus(window, cx) {
            return;
        }
        self.menu_key(window, cx);
    }

    fn capture_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        // The queue's editor lies inside the field's card: its keys are
        // its own.
        if self.queue_has_focus(window, cx) {
            return;
        }
        self.menu_key(window, cx);
    }

    /// Starts the timer of the next repeat of a lost message, if one is
    /// due. The repeat itself goes only if the message is still the field's
    /// text and the link is up ([`Desk::retry`]).
    fn schedule_retry(&mut self, cx: &mut Context<Self>) {
        let Some(pause) = self.desk.retry_after() else {
            self.retry_timer = None;
            return;
        };
        self.retry_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(pause).await;
            let _ = this.update(cx, |this, cx| this.retry_now(cx));
        }));
    }

    /// Sends the lost message again under its id, when it may go now.
    fn retry_now(&mut self, cx: &mut Context<Self>) {
        self.retry_timer = None;
        self.sync(cx);
        if let Some(request) = self.desk.retry(self.phase()) {
            self.cancel_dictation(cx);
            tracing::info!("repeating a message whose answer was lost, under the same id");
            cx.emit(ComposerRequest(request));
            self.readonly_while_sending(cx);
        }
        cx.notify();
    }

    /// The field takes no typing while its message is on its way.
    fn readonly_while_sending(&mut self, cx: &mut Context<Self>) {
        let readonly = self
            .desk
            .current()
            .is_some_and(|id| self.desk.is_sending_from(id));
        self.input
            .update(cx, |input, cx| input.set_readonly(readonly, cx));
    }

    /// Gives the field focus; false when there is nothing to write to.
    pub fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.desk.current().is_none() {
            return false;
        }
        self.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
        true
    }

    /// The window moved focus with its own keys: the menu goes if the
    /// field no longer has focus. The blur event alone is not enough, since
    /// a window that is not the active one does not get it.
    pub fn focus_moved(&mut self, window: &Window, cx: &mut Context<Self>) {
        let in_field = self.has_focus(window, cx);
        if self.popup.focus_moved(in_field) {
            self.menu_closed(cx);
        }
    }

    /// Whether focus is in the field.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
    }

    /// The text field's focus, for the split window to tell which pane
    /// the user works in.
    pub fn input_focus(&self, cx: &App) -> gpui_kit::FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }

    // --- Sending -------------------------------------------------------------------

    /// What the field shows itself as now.
    pub fn phase(&self) -> Phase {
        match (self.desk.current(), self.link_down, self.state) {
            (None, ..) => Phase::NoSession,
            (Some(_), true, _) => Phase::Offline,
            (Some(_), false, Some(state)) => Phase::of(state),
            (Some(_), false, None) => Phase::Idle,
        }
    }

    /// Whether a press would try to send: a session to write to, a link,
    /// something typed and nothing on its way.
    pub fn can_send(&self) -> bool {
        let empty = self.blank && self.desk.composer().attachments().is_empty();
        can_send(self.phase(), empty, self.desk.is_sending())
    }

    /// A press of a send key.
    pub fn submit(
        &mut self,
        press: Press,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Decision {
        // A composition in progress takes `Enter` as its own confirmation.
        if self.input.read(cx).is_composing() {
            return Decision::Hold(Hold::Empty);
        }
        self.sync(cx);
        let (decision, request) = self.desk.submit(self.phase(), press);
        if let Some(request) = request {
            self.cancel_dictation(cx);
            // The field goes read-only until the answer: no menu stays over
            // it to edit it meanwhile.
            if self.popup.is_open() {
                self.popup.close();
                self.menu_closed(cx);
            }
            cx.emit(ComposerRequest(request));
            // The drafts file learns the message's id: closed before the
            // answer, it goes again under it after a restart.
            self.dirty_draft(cx);
        }
        self.refresh(window, cx);
        decision
    }

    /// Brings the model in step with the input: the caret and selection
    /// always (moving them is no edit), the text when it changed.
    pub fn sync(&mut self, cx: &App) {
        let input = self.input.read(cx);
        let range = input.selected_range();
        let head = input.cursor();
        let anchor = if head == range.start {
            range.end
        } else {
            range.start
        };
        let buffer = self.desk.composer_mut().buffer_mut();
        if !std::mem::take(&mut self.dirty) {
            buffer.set_selection(anchor, head);
            return;
        }
        let text = input.value().to_string();
        let chips = input
            .tokens()
            .iter()
            .filter_map(|span| {
                let id = span.token().id();
                let kind = if let Some(path) = id.strip_prefix("path:") {
                    ChipKind::Path(path.to_owned())
                } else if let Some(command) = id.strip_prefix("command:") {
                    ChipKind::Command(command.to_owned())
                } else {
                    let element = page_element::from_token(id)?;
                    let kind = ChipKind::PageElement(element);
                    if text.get(span.range())? != kind.wire() {
                        return None;
                    }
                    kind
                };
                Some(Chip {
                    range: span.range(),
                    kind,
                })
            })
            .collect();
        buffer.set(text, anchor, head, chips);
    }

    /// Puts a draft into the input: text, chips as tokens, and the
    /// selection with its active end where it was.
    fn load(&mut self, draft: &Draft, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_dictation(cx);
        let content = content_of(draft);
        let (anchor, head) = (draft.anchor, draft.head);
        self.input.update(cx, |input, cx| {
            input.set_value(content, window, cx);
            let range = anchor.min(head)..anchor.max(head);
            input.set_selected_range_with_direction(range, head < anchor, cx);
        });
        self.dirty = false;
        self.blank = draft.text.trim().is_empty();
    }

    /// Puts the input's look in step with the state: editable, placeholder.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let phase = self.phase();
        let placeholder = placeholder(&self.strings.composer, phase);
        let disabled = phase == Phase::NoSession;
        let readonly = self
            .desk
            .current()
            .is_some_and(|id| self.desk.is_sending_from(id));
        let changed = placeholder != self.placeholder;
        self.placeholder = placeholder;
        self.input.update(cx, |input, cx| {
            input.set_disabled(disabled, cx);
            input.set_readonly(readonly, cx);
            if changed {
                input.set_placeholder(placeholder, window, cx);
            }
        });
        cx.notify();
    }

    // --- For checks and measurements ------------------------------------------------------

    /// The model, in step with the input.
    pub fn model(&mut self, cx: &App) -> &Composer {
        self.sync(cx);
        self.desk.composer()
    }

    /// What the field says over itself.
    pub fn notice(&self) -> Option<Notice> {
        self.desk.notice()
    }

    /// The text input.
    pub fn input(&self) -> &Entity<TextareaState> {
        &self.input
    }

    /// Inserts `text` at the caret, as typing or a paste would.
    pub fn type_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.insert(text.to_owned(), window, cx));
        self.changed(cx);
        self.follow(cx);
    }

    /// [`Self::type_text`] with its two parts timed, in milliseconds: the
    /// text input's insertion, and the field's own bookkeeping after it.
    pub fn type_text_timed(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (f64, f64) {
        let start = std::time::Instant::now();
        self.input
            .update(cx, |input, cx| input.insert(text.to_owned(), window, cx));
        let inserted = start.elapsed();
        self.changed(cx);
        let total = start.elapsed();
        (
            inserted.as_secs_f64() * 1000.,
            (total - inserted).as_secs_f64() * 1000.,
        )
    }

    /// Empties the field.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.changed(cx);
        self.follow(cx);
    }

    /// Whether a message is on its way.
    pub fn is_sending(&self) -> bool {
        self.desk.is_sending()
    }

    /// Messages the engine took.
    pub fn sent_count(&self) -> u64 {
        self.sent
    }

    /// Frames the field drew.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Bytes of text in parked drafts.
    pub fn parked_bytes(&self) -> usize {
        self.desk.parked_bytes()
    }

    /// Sets what `Enter` does while a turn runs; the hints follow.
    pub fn set_enter_during_turn(
        &mut self,
        setting: crate::composer::EnterDuringTurn,
        cx: &mut Context<Self>,
    ) {
        self.desk.composer_mut().set_enter_during_turn(setting);
        cx.notify();
    }

    /// A send key the input passed on after it said so by `PressEnter`.
    /// Taken here, so the keystroke ends: left to go on, the window would
    /// hand its character (a line break) to the input as typed text.
    fn on_enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.queue_has_focus(window, cx) {
            cx.propagate();
        }
    }

    fn on_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        // An `Esc` the queue's editor left unhandled is not the field's.
        if self.queue_has_focus(window, cx) {
            cx.propagate();
            return;
        }
        // Reaches here only when the input had nothing of its own to close.
        // A running turn comes next: the window stops it.
        if self.phase() == Phase::Turn {
            cx.emit(crate::queue_view::ComposerStop);
            return;
        }
        if self.input.read(cx).text().len() == 0 {
            cx.emit(ComposerLeave);
        }
    }
}

/// The input's text when short enough to look at on every keystroke.
trait ShortValue {
    fn value_if_short(&self) -> Option<SharedString>;
}

impl ShortValue for TextareaState {
    fn value_if_short(&self) -> Option<SharedString> {
        (self.text().len() <= BLANK_CHECK_BYTES).then(|| self.value())
    }
}

/// Whether a text (`None`: a long one) is only whitespace.
fn blank(text: &Option<SharedString>) -> bool {
    text.as_ref().is_some_and(|text| text.trim().is_empty())
}

/// Whether a press would try to send in `phase`.
pub fn can_send(phase: Phase, blank: bool, sending: bool) -> bool {
    !matches!(phase, Phase::NoSession | Phase::Offline) && !blank && !sending
}

/// What the empty field says in `phase`.
pub fn placeholder(s: &crate::i18n::ComposerStrings, phase: Phase) -> &'static str {
    match phase {
        Phase::NoSession => s.placeholder_no_session,
        Phase::Offline => s.placeholder_offline,
        Phase::Idle => s.placeholder_idle,
        Phase::Turn => s.placeholder_turn,
        Phase::Asleep => s.placeholder_asleep,
        Phase::Failed => s.placeholder_failed,
    }
}

/// The key hints under the field in `phase`: `(keys, what)`.
pub fn hints(
    s: &crate::i18n::ComposerStrings,
    phase: Phase,
    setting: crate::composer::EnterDuringTurn,
) -> Vec<(&'static str, &'static str)> {
    use crate::composer::EnterDuringTurn;
    match phase {
        Phase::NoSession | Phase::Offline => Vec::new(),
        Phase::Turn => {
            let (enter, ctrl) = match setting {
                EnterDuringTurn::Queue => (s.hint_queue, s.hint_steer),
                EnterDuringTurn::Steer => (s.hint_steer, s.hint_queue),
            };
            vec![
                ("Enter", enter),
                ("Ctrl Enter", ctrl),
                ("Shift Enter", s.hint_newline),
            ]
        }
        Phase::Asleep | Phase::Failed => {
            vec![("Enter", s.hint_wake), ("Shift Enter", s.hint_newline)]
        }
        Phase::Idle => vec![("Enter", s.hint_send), ("Shift Enter", s.hint_newline)],
    }
}

/// The sentence over the field for `notice`, and whether it is an error;
/// `None` when the placeholder already says it.
pub fn notice_text(strings: &'static Strings, notice: Notice) -> Option<(SharedString, bool)> {
    let s = &strings.composer;
    let refused = |reason: &str| {
        Some((
            format!("{}. {reason} {}", s.failed_send, s.kept).into(),
            true,
        ))
    };
    match notice {
        Notice::Unknown => Some((s.failed_unknown.into(), true)),
        Notice::Retrying => Some((s.retrying.into(), false)),
        Notice::Lost | Notice::Refused(ActionError::Lost) => Some((s.lost.into(), true)),
        Notice::Held(Hold::TooManyPicks) => Some((s.too_many_picks.into(), true)),
        Notice::Refused(ActionError::PickUnsupported) => Some((s.pick_unsupported.into(), true)),
        Notice::Refused(ActionError::PickExpired) => Some((s.pick_expired.into(), true)),
        Notice::Refused(ActionError::IdTaken) => Some((s.id_taken.into(), true)),
        Notice::DraftLost => Some((s.draft_lost.into(), true)),
        Notice::DraftNotSaved => Some((s.draft_not_saved.into(), true)),
        Notice::AttachmentsOmitted => Some((s.attachments_omitted.into(), true)),
        Notice::Refused(ActionError::TooLarge) | Notice::Held(Hold::TooLong) => {
            Some((s.too_long.into(), true))
        }
        Notice::Refused(ActionError::Unknown) => Some((s.failed_unknown.into(), true)),
        Notice::Refused(ActionError::Busy) => refused(strings.reason_busy),
        Notice::Refused(ActionError::NotFound) => refused(strings.reason_not_found),
        Notice::Refused(ActionError::Rejected) => refused(strings.reason_rejected),
        Notice::Refused(ActionError::Unavailable) => refused(strings.reason_unavailable),
        Notice::Refused(ActionError::Failed) => refused(strings.reason_failed),
        Notice::Held(Hold::AttachmentsPending) => Some((s.attachments_pending.into(), false)),
        Notice::Held(Hold::AttachmentRefused) => Some((s.attachment_refused.into(), true)),
        Notice::Held(Hold::Unconfirmed) => Some((s.confirm_repeat.into(), true)),
        Notice::Held(Hold::Sending) => Some((s.wait_previous.into(), false)),
        // The placeholder already says these.
        Notice::Held(Hold::Empty | Hold::NoSession | Hold::Offline) => None,
    }
}

/// What the round button at the field's end does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldButton {
    /// Sends (or queues, during a turn) what is typed; `enabled` when a
    /// press would send.
    Send {
        /// A press would send.
        enabled: bool,
    },
    /// A turn runs and nothing is typed: the button stops the turn, as
    /// `Esc` does.
    Stop,
}

/// The field's button in `phase`: a turn with an empty field offers to
/// stop it, anything typed offers to send.
pub fn field_button(phase: Phase, empty: bool, sending: bool) -> FieldButton {
    if phase == Phase::Turn && empty && !sending {
        FieldButton::Stop
    } else {
        FieldButton::Send {
            enabled: can_send(phase, empty, sending),
        }
    }
}

/// The send button's tooltip: what `Enter` does now and its key, the
/// only place the keys are named.
pub fn send_tooltip(
    s: &crate::i18n::ComposerStrings,
    phase: Phase,
    setting: crate::composer::EnterDuringTurn,
) -> SharedString {
    match hints(s, phase, setting).first() {
        Some((keys, what)) => format!("{} \u{b7} {keys}", capitalized(what)).into(),
        None => s.send.into(),
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

impl Render for ComposerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        self.read_branch_if_stale(cx);
        if let Some(bench) = &self.bench {
            bench.frame_begin(cx);
        }
        if self.desk.current().is_some() {
            if let Some(probe) = &self.probe {
                probe.start(cx.entity(), window);
            }
            if let Some(bench) = &self.bench {
                bench.start(cx.entity(), window);
            }
        }
        let t = *cx.tokens();
        let s = &self.strings.composer;
        let phase = self.phase();
        let focused = self.has_focus(window, cx);
        let sending = self
            .desk
            .current()
            .is_some_and(|id| self.desk.is_sending_from(id));
        let look = look::FieldLook::of(&t);
        let notice = self
            .desk
            .notice()
            .and_then(|notice| notice_text(self.strings, notice))
            .map(|(text, error)| {
                div()
                    .px(r(10.))
                    .pb(r(6.))
                    .text_size(r(size::CAPTION))
                    .line_height(r(size::LINE))
                    .text_color(if error { look.red } else { look.text2 })
                    .child(text)
            });
        let status = sending.then(|| {
            div()
                .flex_shrink_0()
                .px(r(6.))
                .text_size(r(size::CAPTION))
                .text_color(look.muted)
                .child(s.sending)
        });
        let empty = self.blank && self.desk.composer().attachments().is_empty();
        // One button at the row's end. During a turn with nothing typed it
        // stops the turn; otherwise it sends.
        let button = self.send_button(
            field_button(phase, empty, self.desk.is_sending()),
            send_tooltip(s, phase, self.desk.composer().enter_during_turn()),
            &look,
            cx,
        );
        let border = if focused {
            look.focus
        } else {
            look.line_strong
        };
        let menu_layer = self.popup.menu().map(|open| {
            let input = self.input.read(cx);
            let start = open.range().start;
            let at = input
                .range_to_bounds(&(start..start))
                .unwrap_or_else(|| input.input_bounds());
            let view = cx.entity();
            let on_pick: menu::OnPick = std::sync::Arc::new(move |row, window, cx| {
                view.update(cx, |this, cx| {
                    this.popup.select_row(row);
                    this.accept_menu(window, cx);
                });
            });
            menu::layer(&t, s, open, at, &self.menu_scroll, on_pick)
        });
        let strip = self.strip(&t, cx);
        let open = phase != Phase::NoSession;
        let attach = open.then(|| self.attach_button(&look, cx));
        let dictation = open.then(|| self.dictation_button(&look, cx));
        let voice_status = s.dictation.status(self.voice).map(|label| {
            h_flex()
                .id("composer-dictation-status")
                .role(gpui_kit::Role::Status)
                .aria_label(label)
                .px(r(16.))
                .pt(r(6.))
                .gap(r(6.))
                .text_size(r(size::CAPTION))
                .text_color(if matches!(self.voice, dictation::State::Error(_)) {
                    look.red
                } else {
                    look.text2
                })
                .when(
                    matches!(self.voice, dictation::State::Recording(_)),
                    |row| row.child(div().flex_none().size(r(7.)).rounded_full().bg(look.red)),
                )
                .child(label)
        });
        let place = self.place_line(&look);
        let drop_outline = look.focus;
        div()
            .id("composer")
            .key_context(FIELD_CONTEXT)
            .capture_action(cx.listener(Self::capture_down))
            .capture_action(cx.listener(Self::capture_up))
            .capture_action(cx.listener(Self::capture_page_down))
            .capture_action(cx.listener(Self::capture_page_up))
            .capture_action(cx.listener(Self::capture_escape))
            .capture_action(cx.listener(Self::capture_enter))
            .capture_action(cx.listener(Self::capture_tab))
            .on_action(cx.listener(|this, _: &ToggleDictation, window, cx| {
                this.toggle_dictation(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RemoveLastAttachment, window, cx| {
                if !this.queue_has_focus(window, cx) {
                    this.remove_last_attachment(cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(Self::on_escape))
            .on_action(cx.listener(Self::on_enter))
            .w_full()
            .flex_shrink_0()
            .px(t.space.xl)
            .pb(r(12.))
            .bg(look.canvas)
            .font_family(crate::theme::ui_font())
            .children(menu_layer)
            .child(
                v_flex()
                    .w_full()
                    .max_w(px_rems(FIELD_MAX_PX))
                    .mx_auto()
                    .gap(r(8.))
                    .child(
                        v_flex().w_full().children(notice).child(
                            // One card: the queue, the attachments, the
                            // text, and the row of settings and buttons.
                            v_flex()
                                .id("composer-card")
                                .w_full()
                                .overflow_hidden()
                                .rounded(r(look::CARD_RADIUS))
                                .bg(look.well)
                                .border_1()
                                .border_color(border)
                                // Files dropped anywhere on the card
                                // become attachments; the card is
                                // outlined while they are dragged over.
                                .on_drop(cx.listener(
                                    |this, paths: &gpui_kit::ExternalPaths, _, cx| {
                                        this.drop_paths(paths.paths(), cx);
                                    },
                                ))
                                .drag_over::<gpui_kit::ExternalPaths>(move |style, _, _, _| {
                                    style.border_color(drop_outline)
                                })
                                .children(self.queue.as_ref().and_then(|queue| queue.upgrade()))
                                .children(strip)
                                .children(voice_status)
                                .child(
                                    Textarea::new(&self.input)
                                        .token(page_element::renderer(
                                            cx.entity().downgrade(),
                                            self.session().cloned(),
                                            self.sent_count(),
                                            s,
                                        ))
                                        .on_paste({
                                            let view = cx.entity().downgrade();
                                            move |item, _, cx| {
                                                view.update(cx, |this, cx| this.paste(item, cx))
                                                    .unwrap_or(false)
                                            }
                                        })
                                        .appearance(false)
                                        .aria_label(s.label)
                                        .w_full()
                                        .min_h(r(40.))
                                        .px(r(16.))
                                        .pt(r(4.))
                                        .pb(r(2.))
                                        .text_size(r(size::FIELD))
                                        .line_height(r(size::FIELD_LINE))
                                        .text_color(look.text),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_h(r(look::CHIP_H + 8.))
                                        .px(r(8.))
                                        .pb(r(8.))
                                        .gap(r(2.))
                                        .items_center()
                                        .children(attach)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .children(self.switches.clone()),
                                        )
                                        .children(status)
                                        .children(dictation)
                                        .when(open, |row| row.child(div().ml(r(4.)).child(button))),
                                ),
                        ),
                    )
                    .children(place),
            )
    }
}

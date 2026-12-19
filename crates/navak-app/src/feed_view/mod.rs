//! The session feed on the right of the main window.
//!
//! [`FeedView`] is its own view, drawn by the window as a cached child. It
//! owns the session's [`Feed`] (through [`FeedSession`], which deals with
//! the bridge), the virtual list's measured rows and scroll position
//! ([`ListState`]), the reading position ([`Follow`]) and the markdown state
//! of the rows near the screen ([`TextSlots`]).
//!
//! Data flows one way, as in the panel: the window hands the bridge's
//! updates and the session's live events to the view; they change the model
//! only. Once per frame the render takes the model's changes
//! ([`Feed::take_changes`]): splices for the list, one markdown operation
//! per changed text row, and the inputs of the follow automaton. However
//! many pieces of an answer arrived between two frames, the row is repainted
//! once.
//!
//! - **Rows** are keyed by the model's ids, never by index: element ids,
//!   expansion and the reading position follow a row through pages of
//!   history added on top and through a reload.
//! - **Following.** GPUI's list follows its tail by itself while the view is
//!   at the bottom; the view keeps [`Follow`] in step with it, so a page on
//!   top or a card opening above puts the reading position back, and new
//!   rows while reading only count on the «to latest» button.
//! - **History** is asked for when a drawn row comes within
//!   [`crate::feed::LOAD_OLDER_WITHIN`] of the top.

pub mod agent;
pub mod bench;
pub mod copy;
pub mod ink;
pub mod nav;
pub mod parked;
mod plugin_cards;
pub mod probe;
pub mod row;
pub mod scroll;
pub mod secrets;
pub mod select;
pub mod session;
pub mod text;
pub mod tool_body;

use std::cell::Cell;
use std::ops::{Range, RangeInclusive};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{Disableable as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FollowMode, InteractiveElement as _, IntoElement, KeyBinding, ListAlignment,
    ListHorizontalSizingBehavior, ListOffset, ListState, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, list, px, relative, rems, uniform_list,
};
use navak_core::event::AgentEvent;
use navak_core::model::{SessionId, Timestamp};

use crate::code::{CodeShared, markdown as code_markdown};
use crate::diff::store::DiffShared;
use crate::engine::{
    Command, FeedError, FeedJobKind, FeedTicket, FeedUpdate, ImagePayload, ImageRefusal,
};
use crate::feed::{Anchor, EntryId, EntryView, Follow, FollowInput, Scroll, ToolCard};
use crate::i18n::Strings;
use crate::media::{ImageFailure, MediaShared, Source};
use crate::session_status::{self, SessionStatus};
use crate::sidebar::splice;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};

use crate::feed::Fold;
use row::{caption, card, card_header, cut_note, output_body, spaced};
use std::sync::Arc;

use copy::{BlockCopy, FeedPoint, FeedSelection};
use nav::Jump;
use session::{FeedSession, FullOutput, Phase, Reloaded};
use text::{TextOp, TextSlots};

/// Where a row's own copy button keeps its «copied» note: past any code
/// block's offset.
const BLOCK_COPY_AT: usize = usize::MAX;

gpui_kit::actions!(
    feed,
    [
        /// Scrolls the feed up by a page.
        FeedPageUp,
        /// Scrolls the feed down by a page.
        FeedPageDown,
        /// Goes to the start of what is loaded.
        FeedTop,
        /// Goes to the newest entry and follows it again.
        FeedLatest,
        /// Moves the keyboard cursor to the previous row.
        FeedPrevious,
        /// Moves the keyboard cursor to the next row.
        FeedNext,
        /// Opens or closes the card under the keyboard cursor.
        FeedToggle,
        /// Moves focus between the session panel and the feed.
        FocusFeed,
        /// Gives focus back to the session panel.
        FeedLeave,
        /// Closes the large view of a picture.
        FeedCloseImage,
        /// Tab inside the large view of a picture: focus stays in it.
        FeedViewerTab,
        /// Moves the keyboard cursor to the user's previous message.
        FeedPreviousMessage,
        /// Moves the keyboard cursor to the user's next message.
        FeedNextMessage,
        /// Moves the keyboard cursor to the previous step (tool card).
        FeedPreviousStep,
        /// Moves the keyboard cursor to the next step (tool card).
        FeedNextStep,
        /// Moves the keyboard cursor to the start of its turn; again, to the
        /// turn before.
        FeedTurnStart,
        /// Copies the block under the keyboard cursor.
        FeedCopyBlock,
        /// Selects everything loaded.
        FeedSelectAll,
        /// Grows the selection by a row upwards.
        FeedSelectPrevious,
        /// Grows the selection by a row downwards.
        FeedSelectNext,
        /// Shows the next masked secret of the row under the cursor.
        FeedRevealSecret,
        /// Copies the value of the secret shown last in the row under the
        /// cursor.
        FeedCopySecret,
        /// Hides every shown secret.
        FeedHideSecrets,
        /// Switches the masking of secrets on or off for this run.
        FeedToggleRedaction,
    ]
);

/// Key context of the feed.
pub const CONTEXT: &str = "SessionFeed";
/// Key context of the large view of a picture.
pub const VIEWER_CONTEXT: &str = "FeedImageViewer";

/// Rows drawn beyond the visible part: enough for a fast wheel over cards
/// and short answers.
const OVERDRAW_PX: f32 = 600.;
/// A press of an arrow key scrolls this far when no row is under the
/// cursor.
const LINE_PX: f32 = 48.;
/// Lines of a whole tool output in view at once; the rest scrolls inside
/// the card.
const VIEWER_LINES: usize = 24;

/// Registers the feed's shortcuts. Call once after `gpui_kit::init`.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The feed's shortcuts.
///
/// The jumps use `Alt` and `Ctrl` with the arrows the plain cursor already
/// has, so the three ways of moving sit on one hand: nothing else in the
/// window, the text field included, binds them in a context on the feed's
/// focus path, and Windows gives none of them a meaning. `Ctrl+C` is not
/// bound here: the window's own copy action is caught on its way through
/// the feed, so a copy inside an answer that has focus copies the feed's
/// selection too.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("pageup", FeedPageUp, Some(CONTEXT)),
        KeyBinding::new("pagedown", FeedPageDown, Some(CONTEXT)),
        KeyBinding::new("home", FeedTop, Some(CONTEXT)),
        KeyBinding::new("end", FeedLatest, Some(CONTEXT)),
        KeyBinding::new("up", FeedPrevious, Some(CONTEXT)),
        KeyBinding::new("down", FeedNext, Some(CONTEXT)),
        KeyBinding::new("enter", FeedToggle, Some(CONTEXT)),
        KeyBinding::new("space", FeedToggle, Some(CONTEXT)),
        KeyBinding::new("escape", FeedLeave, Some(CONTEXT)),
        KeyBinding::new("alt-up", FeedPreviousMessage, Some(CONTEXT)),
        KeyBinding::new("alt-down", FeedNextMessage, Some(CONTEXT)),
        KeyBinding::new("ctrl-up", FeedPreviousStep, Some(CONTEXT)),
        KeyBinding::new("ctrl-down", FeedNextStep, Some(CONTEXT)),
        KeyBinding::new("alt-home", FeedTurnStart, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-c", FeedCopyBlock, Some(CONTEXT)),
        KeyBinding::new("ctrl-a", FeedSelectAll, Some(CONTEXT)),
        KeyBinding::new("shift-up", FeedSelectPrevious, Some(CONTEXT)),
        KeyBinding::new("shift-down", FeedSelectNext, Some(CONTEXT)),
        KeyBinding::new("escape", FeedCloseImage, Some(VIEWER_CONTEXT)),
        KeyBinding::new("tab", FeedViewerTab, Some(VIEWER_CONTEXT)),
        KeyBinding::new("shift-tab", FeedViewerTab, Some(VIEWER_CONTEXT)),
        KeyBinding::new(
            crate::composer::keys::NEXT_REGION,
            FocusFeed,
            Some(crate::sidebar::WINDOW_CONTEXT),
        ),
    ]
}

/// A command for the bridge; the window passes it on.
#[derive(Clone, Debug)]
pub struct FeedRequest(pub Command);

impl EventEmitter<FeedRequest> for FeedView {}

/// The feed asks the window to give focus back to the session panel.
#[derive(Clone, Copy, Debug)]
pub struct FocusPanel;

impl EventEmitter<FocusPanel> for FeedView {}

/// «Stop» on the line of the turn under way: the window stops the turn,
/// as the field's stop button does.
#[derive(Clone, Copy, Debug)]
pub struct FeedStop;

impl EventEmitter<FeedStop> for FeedView {}

/// What the header says changed: the session, its state, branch, source or
/// agent marks. The window's bar repeats them, so it draws again.
#[derive(Clone, Copy, Debug)]
pub struct HeaderChanged;

impl EventEmitter<HeaderChanged> for FeedView {}

/// The header of the feed: what is open.
#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    /// Session title.
    pub title: SharedString,
    /// Project name.
    pub project: SharedString,
    /// Session state.
    pub status: SessionStatus,
    /// The session's agent.
    pub agent: navak_core::model::AgentKind,
    /// The branch of the session's own worktree, if it works in one.
    pub branch: Option<SharedString>,
    /// The session this one took over from (`sessions.handoff`) and its
    /// title.
    pub handed_from: Option<(navak_core::model::SessionId, SharedString)>,
}

/// The session feed. See the module documentation.
pub struct FeedView {
    strings: &'static Strings,
    model: FeedSession,
    list_state: ListState,
    follow: Follow,
    texts: TextSlots<Entity<TextViewState>>,
    /// Highlights and fold state of the code blocks near the screen.
    code: CodeShared,
    /// What the `Read` cards near the screen got from their results.
    reads: std::cell::RefCell<tool_body::ReadCache>,
    plugin_cards: plugin_cards::Cards,
    /// Diffs of the edit cards near the screen.
    diffs: DiffShared,
    /// Thumbnails near the screen and the large view.
    media: MediaShared,
    /// Focus of the large view of a picture.
    viewer_focus: FocusHandle,
    /// What had focus before the large view opened.
    opener: Option<FocusHandle>,
    /// The window's scale factor at the last frame, for decoding pictures
    /// to the pixels they take.
    scale: f32,
    focus_handle: FocusHandle,
    header: Option<Header>,
    /// The row under the keyboard cursor.
    cursor: Option<crate::feed::EntryId>,
    /// How each row shows with runs of work folded, by row; rebuilt when
    /// the rows change.
    folds: Vec<(crate::feed::EntryId, Fold)>,
    /// Text selected across rows, kept as two points of the model.
    selection: Option<FeedSelection>,
    /// A mouse drag across rows, while the button is down and for a
    /// moment after it.
    drag: Option<select::Drag>,
    /// The rows the selection touches this frame, for painting.
    selected_rows: Option<RangeInclusive<usize>>,
    /// Rows the list drew last frame, lowest and highest.
    drawn: Rc<Cell<Option<(usize, usize)>>>,
    /// Frames drawn, and frames that changed rows: for measurements.
    frames: u64,
    /// Whether focus was in the feed when it was last drawn.
    focused: bool,
    /// A reload could not keep the place being read: said once, until the
    /// reader scrolls.
    place_lost: bool,
    /// Armed only under `--feed-act=…`.
    probe: Option<probe::FeedProbe>,
    /// Armed only under `--bench-feed`, with the panel it switches in.
    bench: Option<(bench::FeedBench, Entity<crate::sidebar::Sidebar>)>,
    /// The task strip and the suggestions (`crate::tasks_view`).
    tasks: crate::tasks_view::TasksPanel,
    /// In the background of a split window: keeps only what it draws.
    background: bool,
    /// Whether the feed draws its own header line; off while the window's
    /// bar carries it (a window of one pane).
    own_header: bool,
    /// Where the reader was when the feed let its history go in the
    /// background; found again once the feed is in front.
    parked: parked::ParkedPlace,
    /// In front again: older pages load until the parked place is in.
    returning: bool,
    /// The parked place, found: the list goes there once it holds the rows
    /// the model has (at the next frame's start).
    go_to: Option<Anchor>,
    /// What the session's switches say about its agent (`agent`).
    agent_notes: crate::new_session::AgentNotes,
    /// The steps under the sandbox notice show.
    sandbox_help: bool,
    /// Masks secrets, or not (`crate::secrets`).
    masker: crate::secrets::Masker,
    /// Rows as masked, by revision.
    masks: crate::secrets::cache::MaskCache,
    /// Whole tool outputs as masked.
    whole_masks: std::cell::RefCell<crate::secrets::cache::WholeMasks>,
    /// Secrets the owner asked to see.
    reveals: crate::secrets::reveal::Reveals,
    /// Hides shown secrets when their time is up.
    reveal_timer: Option<gpui_kit::Task<()>>,
    /// Masking switched, window focus left.
    _subscriptions: Vec<gpui_kit::Subscription>,
}

impl Focusable for FeedView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FeedView {
    /// A feed with no session.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let list_state = ListState::new(0, ListAlignment::Top, px(OVERDRAW_PX));
        list_state.set_follow_mode(FollowMode::Tail);
        let masker = secrets::current_masker(strings, cx);
        let masker_on = masker.is_on();
        if masker_on {
            crate::secrets::warm(strings.secrets.lang);
        }
        let _subscriptions = secrets::subscribe(window, cx);
        Self {
            strings,
            model: FeedSession::new(),
            list_state,
            follow: Follow::Following,
            texts: TextSlots::default(),
            code: CodeShared::new(cx.entity_id()),
            reads: Default::default(),
            plugin_cards: Default::default(),
            diffs: DiffShared::new(cx.entity_id()),
            media: MediaShared::new(cx.entity_id()),
            viewer_focus: cx.focus_handle(),
            opener: None,
            scale: 1.,
            focus_handle: cx.focus_handle(),
            header: None,
            cursor: None,
            folds: Vec::new(),
            selection: None,
            drag: None,
            selected_rows: None,
            drawn: Rc::new(Cell::new(None)),
            frames: 0,
            focused: false,
            place_lost: false,
            probe: None,
            bench: None,
            tasks: crate::tasks_view::TasksPanel::new(cx.focus_handle()),
            background: false,
            own_header: false,
            parked: parked::ParkedPlace::default(),
            returning: false,
            go_to: None,
            agent_notes: crate::new_session::AgentNotes::default(),
            sandbox_help: false,
            masker,
            masks: crate::secrets::cache::MaskCache::new(masker_on),
            whole_masks: Default::default(),
            reveals: Default::default(),
            reveal_timer: None,
            _subscriptions,
        }
    }

    /// Arms the feed check (`--feed-act=…`) and the measurement
    /// (`--bench-feed`); both start once a feed with rows is shown.
    pub fn arm(
        &mut self,
        probe: Option<probe::FeedProbe>,
        bench: Option<(bench::FeedBench, Entity<crate::sidebar::Sidebar>)>,
    ) {
        self.probe = probe;
        self.bench = bench;
    }

    // --- From the window --------------------------------------------------

    /// Shows `session` (or nothing) with its header. The same session again
    /// only refreshes the header.
    pub fn select(&mut self, session: Option<(SessionId, Header)>, cx: &mut Context<Self>) {
        let (id, header) = match session {
            Some((id, header)) => (Some(id), Some(header)),
            None => (None, None),
        };
        if self.header != header {
            self.header = header;
            cx.emit(HeaderChanged);
            cx.notify();
        }
        let commands = self.model.select(id);
        if commands.is_empty() {
            return;
        }
        // A place read in the session left is not this one's to go back to.
        self.parked.select(self.model.session());
        if !self.parked.is_parked() {
            self.returning = false;
            self.go_to = None;
        }
        self.list_state.reset(0);
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.follow = Follow::Following;
        self.texts.clear();
        self.masks.clear();
        self.whole_masks.borrow_mut().clear();
        self.reveals.hide_all();
        self.code.lock().clear();
        self.reads.borrow_mut().clear();
        self.plugin_cards = Default::default();
        self.diffs.lock().clear();
        self.media.lock().clear();
        self.cursor = None;
        self.selection = None;
        self.drag = None;
        self.place_lost = false;
        self.drawn.set(None);
        self.tasks.reset();
        self.send(commands, cx);
        cx.notify();
    }

    /// Updates the header of the session shown.
    pub fn set_header(&mut self, header: Header, cx: &mut Context<Self>) {
        if self.header.as_ref() != Some(&header) {
            self.header = Some(header);
            cx.emit(HeaderChanged);
            cx.notify();
        }
    }

    /// Whether the feed draws its own header line (see
    /// [`crate::ui::title_bar::header_plan`]).
    pub fn set_own_header(&mut self, own: bool, cx: &mut Context<Self>) {
        if self.own_header != own {
            self.own_header = own;
            cx.notify();
        }
    }

    /// The header of the session shown, for the window's title bar.
    pub fn session_header(&self) -> Option<&Header> {
        self.header.as_ref()
    }

    /// The branch of the shown session's worktree changed.
    pub fn set_branch(&mut self, branch: Option<SharedString>, cx: &mut Context<Self>) {
        if let Some(header) = &mut self.header
            && header.branch != branch
        {
            header.branch = branch;
            cx.emit(HeaderChanged);
            cx.notify();
        }
    }

    /// The session the shown one took over from became known.
    pub fn set_handed_from(
        &mut self,
        from: Option<(navak_core::model::SessionId, SharedString)>,
        cx: &mut Context<Self>,
    ) {
        if let Some(header) = &mut self.header
            && header.handed_from != from
        {
            header.handed_from = from;
            cx.emit(HeaderChanged);
            cx.notify();
        }
    }

    /// Something a feed job brought.
    pub fn on_update(&mut self, ticket: FeedTicket, update: FeedUpdate, cx: &mut Context<Self>) {
        let update = match update {
            FeedUpdate::Image { image_id, result } => {
                if ticket == self.model.ticket() {
                    match result {
                        Ok(ImagePayload::File(file)) => {
                            let session = self
                                .model
                                .session()
                                .map(|id| id.as_str().to_owned())
                                .unwrap_or_default();
                            self.media.arrived(
                                image_id,
                                Source::File {
                                    path: file.path.into(),
                                    bytes: file.bytes,
                                    session,
                                },
                                cx,
                            );
                        }
                        Ok(ImagePayload::Bytes(data)) => {
                            self.media.arrived(image_id, Source::Base64(data.data), cx);
                        }
                        Err(refusal) => {
                            let why = match refusal {
                                ImageRefusal::TooLarge => ImageFailure::TooLarge,
                                ImageRefusal::NotFound => ImageFailure::Missing,
                                ImageRefusal::Other => ImageFailure::Failed,
                            };
                            self.media.lock().failed(&image_id, None, why);
                        }
                    }
                    cx.notify();
                }
                return;
            }
            FeedUpdate::Failed {
                job: FeedJobKind::Image,
                ..
            } => {
                self.media.lock().ask_again();
                cx.notify();
                return;
            }
            other => other,
        };
        let commands = self.model.on_update(ticket, update);
        self.send(commands, cx);
        cx.notify();
    }

    /// A live event of a session; only the shown session's count.
    pub fn on_event(
        &mut self,
        session: &SessionId,
        seq: Option<u64>,
        at: Option<Timestamp>,
        event: AgentEvent,
        cx: &mut Context<Self>,
    ) {
        if self.model.session() != Some(session) {
            return;
        }
        let commands = self.model.on_event(session, seq, at, event);
        self.send(commands, cx);
        // The changes are taken once, in the next frame.
        if self.model.feed().has_changes() {
            cx.notify();
        }
    }

    /// The link to the engine went down or came back.
    pub fn set_link_down(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.model.link_down() != down {
            self.model.set_link_down(down);
            cx.notify();
        }
    }

    /// A new connection after a lost one.
    pub fn on_reconnected(&mut self, cx: &mut Context<Self>) {
        let commands = self.model.on_reconnected();
        self.send(commands, cx);
        cx.notify();
    }

    /// Takes up the numbering of a slot of the split window after
    /// `ticket`, before any session is shown (see
    /// [`FeedSession::continue_after`]).
    pub fn continue_after(&mut self, ticket: FeedTicket) {
        self.model.continue_after(ticket);
    }

    /// The thumbnails' share of the window's picture memory.
    pub fn set_media_limit(&mut self, limit: usize, cx: &mut Context<Self>) {
        if self.media.lock().limit() != limit {
            self.media.lock().set_limit(limit);
            cx.notify();
        }
    }

    /// Puts the feed in the background of a split window (`true`) or in
    /// front. In the background it lets go at once, and after every frame,
    /// of what it can make again when scrolled: the laid-out text,
    /// highlights, reads and diffs of rows it does not draw, without the
    /// margin around the screen a focused feed keeps. Rows, their data and
    /// the open/closed state of blocks stay.
    pub fn set_background(&mut self, background: bool, cx: &mut Context<Self>) {
        self.background = background;
        if !background {
            // Back in front: the reader's place comes back, page by page.
            self.returning = self.parked.is_parked();
            if self.returning {
                cx.notify();
            }
            return;
        }
        self.returning = false;
        // The next frame lets the history go when the feed follows its end.
        cx.notify();
        let Some(keep) = self.drawn_rows() else {
            return;
        };
        self.texts.retain(self.model.feed(), keep.clone());
        let feed = self.model.feed();
        let kept = |entry| feed.index_of(entry).is_some_and(|i| keep.contains(&i));
        self.code.lock().retain(kept);
        self.reads.borrow_mut().retain(kept);
        self.diffs.lock().retain(kept);
    }

    /// Whether the feed is in the background of a split window.
    pub fn is_background(&self) -> bool {
        self.background
    }

    /// Whether the feed, in front again, is still on its way back to the
    /// place parked in the background.
    pub fn is_returning(&self) -> bool {
        self.returning
    }

    fn send(&mut self, commands: Vec<Command>, cx: &mut Context<Self>) {
        for command in commands {
            cx.emit(FeedRequest(command));
        }
    }

    /// The task strip and the suggestions.
    pub fn tasks(&self) -> &crate::tasks_view::TasksPanel {
        &self.tasks
    }

    /// The task strip and the suggestions, to change.
    pub fn tasks_mut(&mut self) -> &mut crate::tasks_view::TasksPanel {
        &mut self.tasks
    }

    /// The feed and the task strip at once: the strip reads the feed.
    pub fn feed_and_tasks(&mut self) -> (&crate::feed::Feed, &mut crate::tasks_view::TasksPanel) {
        (self.model.feed(), &mut self.tasks)
    }

    // --- For probes and measurements -----------------------------------------

    /// The model.
    pub fn model(&self) -> &FeedSession {
        &self.model
    }

    /// The virtual list.
    pub fn list_state(&self) -> &ListState {
        &self.list_state
    }

    /// Where the view stands.
    pub fn follow(&self) -> Follow {
        self.follow
    }

    /// Rows the list drew last frame.
    pub fn drawn_rows(&self) -> Option<Range<usize>> {
        self.drawn.get().map(|(low, high)| low..high + 1)
    }

    /// Rows that hold markdown state.
    pub fn text_states(&self) -> usize {
        self.texts.len()
    }

    /// Markdown operations handed out so far.
    pub fn text_ops(&self) -> u64 {
        self.texts.ops()
    }

    /// Code blocks holding a highlight, highlight jobs started and lines
    /// highlighted so far.
    pub fn code_counts(&self) -> (usize, u64, u64) {
        let store = self.code.lock();
        (store.len(), store.jobs(), store.lines_done())
    }

    /// Frames drawn so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Diffs held; diffs made in the background, in the frame, and stopped.
    pub fn diff_counts(&self) -> (usize, (u64, u64, u64)) {
        let store = self.diffs.lock();
        (store.len(), store.counters())
    }

    /// Bytes of thumbnails held; pictures asked for, decoded, let go.
    pub fn media_counts(&self) -> (usize, (u64, u64, u64)) {
        let store = self.media.lock();
        (store.bytes(), store.counters())
    }

    /// Who holds the feed's memory, in KiB, as `key=value` pairs: for the
    /// measurement and the feed check. Walks every item of the feed.
    pub fn owners(&self) -> String {
        let (items, item_bytes) = self.model.feed().item_bytes();
        let (code_blocks, code_bytes) = {
            let store = self.code.lock();
            (store.len(), store.held_bytes())
        };
        let (diffs, diff_bytes) = {
            let store = self.diffs.lock();
            (store.len(), store.held_bytes())
        };
        let (thumbs, thumb_bytes) = {
            let store = self.media.lock();
            (store.held_count(), store.bytes())
        };
        let kib = |bytes: usize| bytes / 1024;
        format!(
            "rows={} items={items} items_json_kib={} text_states={} code_blocks={code_blocks} code_kib={} reads={} diffs={diffs} diff_kib={} thumbs={thumbs} thumb_kib={} outputs_kib={}",
            self.model.feed().len(),
            kib(item_bytes),
            self.texts.len(),
            kib(code_bytes),
            self.reads.borrow().len(),
            kib(diff_bytes),
            kib(thumb_bytes),
            kib(self.model.output_bytes()),
        )
    }

    /// Opens the large view of the `nth` picture of the feed (from the end
    /// when negative); returns whether there was one.
    pub fn open_nth_image(
        &mut self,
        nth: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let feed = self.model.feed();
        let mut all = Vec::new();
        for index in 0..feed.len() {
            match feed.entry(index) {
                Some(EntryView::User { images, .. }) => all.extend(images.iter().cloned()),
                Some(EntryView::Tool(tool)) => {
                    if let Some(result) = &tool.result {
                        all.extend(result.images.iter().cloned());
                    }
                }
                _ => {}
            }
        }
        let index = if nth < 0 {
            all.len().checked_sub(nth.unsigned_abs())
        } else {
            Some(nth.unsigned_abs())
        };
        let Some(image) = index.and_then(|i| all.get(i)).cloned() else {
            return false;
        };
        self.open_image(image, window, cx);
        true
    }

    /// Puts row `index` at the top of the view, as reading would.
    pub fn show_row(&mut self, index: usize, cx: &mut Context<Self>) {
        self.list_state.pause_following_tail();
        self.list_state.scroll_to(ListOffset {
            item_ix: index,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    /// Opens every edit card that is closed: for the measurement.
    pub fn open_edit_cards(&mut self, cx: &mut Context<Self>) {
        let feed = self.model.feed_mut();
        let closed: Vec<usize> = (0..feed.len())
            .filter(|&i| {
                matches!(feed.entry(i), Some(EntryView::Tool(tool))
                    if tool.summary().kind == crate::feed::ToolKind::Edit)
                    && !feed.is_expanded(i)
            })
            .collect();
        for index in &closed {
            feed.toggle(*index);
        }
        if !closed.is_empty() {
            cx.notify();
        }
    }

    /// Opens or closes the first fold of the diff in the `nth` tool card
    /// (from the end when negative); returns whether there was one.
    pub fn toggle_nth_fold(&mut self, nth: isize, cx: &mut Context<Self>) -> bool {
        let feed = self.model.feed();
        let cards: Vec<usize> = (0..feed.len())
            .filter(|&i| matches!(feed.entry(i), Some(EntryView::Tool(_))))
            .collect();
        let index = if nth < 0 {
            cards.len().checked_sub(nth.unsigned_abs())
        } else {
            Some(nth.unsigned_abs())
        };
        let Some(entry) = index
            .and_then(|i| cards.get(i))
            .and_then(|&row| feed.id_at(row))
        else {
            return false;
        };
        self.diffs.change(|store| store.toggle_fold(entry, 0), cx);
        true
    }

    /// Opens the large view of `image` and asks for its bytes.
    fn open_image(
        &mut self,
        image: navak_core::event::ImageRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = image.id.clone();
        // Decoded to the room the window gives it, not larger.
        let room = window.viewport_size();
        let scale = window.scale_factor();
        let target = (
            (f32::from(room.width) * scale).ceil() as u32,
            (f32::from(room.height) * scale).ceil() as u32,
        );
        let ask = self.media.lock().open(image, target);
        if ask {
            let commands = self.model.ask_image(&id);
            self.send(commands, cx);
        }
        // Focus goes back where it came from when the view closes.
        self.opener = window.focused(cx);
        self.viewer_focus.focus(window, cx);
        cx.notify();
    }

    /// Tab and Shift+Tab stay inside the large view while it is open.
    fn viewer_tab(&mut self, _: &FeedViewerTab, window: &mut Window, cx: &mut Context<Self>) {
        self.viewer_focus.focus(window, cx);
    }

    /// Closes the large view of a picture, as Esc does.
    pub fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_image(window, cx);
    }

    fn close_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.media.lock().close();
        match self.opener.take() {
            Some(opener) => opener.focus(window, cx),
            None => self.focus_handle.focus(window, cx),
        }
        cx.notify();
    }

    fn close_image_action(
        &mut self,
        _: &FeedCloseImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_image(window, cx);
    }

    /// Opens or closes the `nth` tool card (from the end when negative);
    /// returns whether there was one.
    pub fn toggle_nth_card(&mut self, nth: isize, cx: &mut Context<Self>) -> bool {
        let feed = self.model.feed();
        let cards: Vec<usize> = (0..feed.len())
            .filter(|&i| matches!(feed.entry(i), Some(EntryView::Tool(_))))
            .collect();
        let index = if nth < 0 {
            cards.len().checked_sub(nth.unsigned_abs())
        } else {
            Some(nth.unsigned_abs())
        };
        let Some(&row) = index.and_then(|i| cards.get(i)) else {
            return false;
        };
        // A card folded away in its run is shown first, so opening it is
        // seen.
        self.model.feed_mut().open_run(row);
        self.toggle_card(row, cx);
        true
    }

    // --- Keyboard -----------------------------------------------------------------

    /// Gives the feed focus (`F6` from the panel).
    pub fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn viewport_px(&self) -> f32 {
        f32::from(self.list_state.viewport_bounds().size.height).max(LINE_PX)
    }

    fn page_up(&mut self, _: &FeedPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.list_state.scroll_by(px(-0.9 * self.viewport_px()));
        cx.notify();
    }

    fn page_down(&mut self, _: &FeedPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.list_state.scroll_by(px(0.9 * self.viewport_px()));
        cx.notify();
    }

    fn top(&mut self, _: &FeedTop, _: &mut Window, cx: &mut Context<Self>) {
        if !self.model.feed().is_empty() {
            self.list_state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            self.cursor = self.model.feed().id_at(0);
            cx.notify();
        }
    }

    /// Back to the newest entry: `End`, or the «to latest» button.
    pub fn latest(&mut self, _: &FeedLatest, _: &mut Window, cx: &mut Context<Self>) {
        self.jump_to_latest(cx);
    }

    /// Back to the newest entry, following it again.
    pub fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        let (next, out) = crate::feed::transition(self.follow, FollowInput::JumpToLatest);
        self.follow = next;
        self.place_lost = false;
        if out.scroll == Scroll::ToEnd {
            self.list_state.set_follow_mode(FollowMode::Tail);
        }
        self.cursor = None;
        cx.notify();
    }

    /// Scrolls up as far as the history goes and asks for older pages: the
    /// probe's way to the top.
    pub fn scroll_by(&mut self, distance: f32, cx: &mut Context<Self>) {
        self.list_state.scroll_by(px(distance));
        cx.notify();
    }

    fn move_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        let feed = self.model.feed();
        if feed.is_empty() {
            return;
        }
        let current = self.cursor.and_then(|id| feed.index_of(id)).or_else(|| {
            let top = self.list_state.logical_scroll_top().item_ix;
            Some(top.min(feed.len() - 1))
        });
        let Some(current) = current else {
            return;
        };
        // Rows folded away in a run take no room: the cursor passes them.
        let shown = |row: usize| self.folds.get(row).is_none_or(|(_, fold)| fold.is_shown());
        let next = if down {
            (current + 1..feed.len()).find(|&row| shown(row))
        } else {
            (0..current).rev().find(|&row| shown(row))
        }
        .unwrap_or(current);
        let next = if self.cursor.is_none() { current } else { next };
        self.cursor = feed.id_at(next);
        // The list snaps back to its end on every layout while it follows
        // the tail, which would undo the reveal and leave the cursor off
        // screen. Pausing keeps tail mode: back at the bottom it follows
        // again, and the view's state follows the list's.
        self.list_state.pause_following_tail();
        self.list_state.scroll_to_reveal_item(next);
        cx.notify();
    }

    /// The keyboard cursor's row, for the check.
    pub fn cursor_row(&self) -> Option<usize> {
        self.cursor.and_then(|id| self.model.feed().index_of(id))
    }

    /// Whether a rendered row is the current keyboard target.
    pub(crate) fn row_has_cursor(&self, id: EntryId) -> bool {
        self.focused && self.cursor == Some(id)
    }

    /// What the Up key does, for the check.
    pub fn cursor_up(&mut self, cx: &mut Context<Self>) {
        self.move_cursor(false, cx);
    }

    fn previous(&mut self, _: &FeedPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(false, cx);
    }

    fn next(&mut self, _: &FeedNext, _: &mut Window, cx: &mut Context<Self>) {
        self.move_cursor(true, cx);
    }

    fn toggle(&mut self, _: &FeedToggle, window: &mut Window, cx: &mut Context<Self>) {
        // A button inside the feed (copy, show all) has focus: Enter and
        // Space are its click, not the row's.
        if !self.focus_handle.is_focused(window) {
            cx.propagate();
            return;
        }
        if let Some(row) = self.cursor.and_then(|id| self.model.feed().index_of(id)) {
            self.toggle_row(row, cx);
        }
    }

    /// `Esc`: drops the selection first, then the keyboard cursor, and
    /// only then leaves the feed.
    fn leave(&mut self, _: &FeedLeave, window: &mut Window, cx: &mut Context<Self>) {
        if self.clear_focus(window, cx) {
            return;
        }
        cx.emit(FocusPanel);
    }

    /// Drops the selection, or else the keyboard cursor; whether there was
    /// either. What `Esc` does before it leaves the feed.
    pub fn clear_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.selection.take().is_some() {
            gpui_kit::base::TextSelection::clear(window, cx);
            cx.notify();
            return true;
        }
        if self.cursor.take().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    // --- Jumps, copying and selection -----------------------------------------

    /// The keyboard cursor's row, or the top row in view when there is no
    /// cursor yet.
    fn cursor_or_top(&self) -> Option<usize> {
        let feed = self.model.feed();
        let last = feed.len().checked_sub(1)?;
        Some(
            self.cursor
                .and_then(|id| feed.index_of(id))
                .unwrap_or_else(|| self.list_state.logical_scroll_top().item_ix.min(last)),
        )
    }

    /// Puts the keyboard cursor on `row` and scrolls it into view.
    fn reveal(&mut self, row: usize, cx: &mut Context<Self>) {
        self.cursor = self.model.feed().id_at(row);
        // As with the arrows: pausing keeps tail mode, so back at the
        // bottom the list follows again and the reading position holds.
        self.list_state.pause_following_tail();
        self.list_state.scroll_to_reveal_item(row);
        cx.notify();
    }

    /// Puts the keyboard cursor on row `row`, for the measurement.
    pub fn put_cursor(&mut self, row: usize, cx: &mut Context<Self>) {
        if row < self.model.feed().len() {
            self.reveal(row, cx);
        }
    }

    /// Drops the selection.
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.selection.take().is_some() {
            cx.notify();
        }
    }

    /// Moves the keyboard cursor by `jump`; returns the row it is on.
    pub fn jump(&mut self, jump: Jump, cx: &mut Context<Self>) -> Option<usize> {
        let from = self.cursor_or_top()?;
        match nav::target(self.model.feed(), from, jump) {
            Some(to) => self.reveal(to, cx),
            // Nothing that way: the first press still shows where the
            // cursor is.
            None if self.cursor.is_none() => self.reveal(from, cx),
            None => {}
        }
        self.cursor_row()
    }

    fn previous_message(
        &mut self,
        _: &FeedPreviousMessage,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.jump(Jump::PreviousMessage, cx);
    }

    fn next_message(&mut self, _: &FeedNextMessage, _: &mut Window, cx: &mut Context<Self>) {
        self.jump(Jump::NextMessage, cx);
    }

    fn previous_step(&mut self, _: &FeedPreviousStep, _: &mut Window, cx: &mut Context<Self>) {
        self.jump(Jump::PreviousStep, cx);
    }

    fn next_step(&mut self, _: &FeedNextStep, _: &mut Window, cx: &mut Context<Self>) {
        self.jump(Jump::NextStep, cx);
    }

    fn turn_start(&mut self, _: &FeedTurnStart, _: &mut Window, cx: &mut Context<Self>) {
        self.jump(Jump::TurnStart, cx);
    }

    /// Opens or closes the card under the keyboard cursor, as `Enter`
    /// does; whether there was one.
    pub fn toggle_cursor(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(row) = self.cursor_row() else {
            return false;
        };
        self.toggle_row(row, cx);
        true
    }

    /// What copying row `row`'s block gives: the whole output once read.
    fn block_at(&self, row: usize) -> Option<BlockCopy> {
        let feed = self.model.feed();
        let whole = match feed.entry(row) {
            Some(EntryView::Tool(tool)) => self.model.whole_output(tool.id),
            _ => None,
        };
        copy::block_text(feed, row, whole, &self.strings.feed, &self.masker)
    }

    /// Puts row `row`'s block on the clipboard and says so on its button.
    fn copy_row(&mut self, row: usize, cx: &mut Context<Self>) -> Option<BlockCopy> {
        let block = self.block_at(row)?;
        let entry = self.model.feed().id_at(row)?;
        self.code.copy(
            crate::code::CodeKey {
                entry,
                at: BLOCK_COPY_AT,
            },
            &block.text,
            cx,
        );
        cx.notify();
        Some(block)
    }

    /// Copies the block under the keyboard cursor, as `Ctrl+Shift+C` does.
    pub fn copy_block(&mut self, cx: &mut Context<Self>) -> Option<BlockCopy> {
        let row = self.cursor_row()?;
        self.copy_row(row, cx)
    }

    fn copy_block_action(&mut self, _: &FeedCopyBlock, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_block(cx);
    }

    /// The selection.
    pub fn selection(&self) -> Option<FeedSelection> {
        self.selection
    }

    /// The selected text, read from the model, as it goes on the
    /// clipboard; `None` without a selection.
    pub fn selected_text(&self) -> Option<String> {
        self.selection_copy().map(|copy| copy.text)
    }

    /// The selection for the clipboard: within [`copy::COPY_LIMIT_BYTES`],
    /// a tool's output as its card shows it.
    fn selection_copy(&self) -> Option<copy::SelectionCopy> {
        let selection = self.selection?;
        Some(copy::selection_copy(
            self.model.feed(),
            &selection,
            |tool| self.model.shown_output(tool),
            &self.strings.feed,
            copy::COPY_LIMIT_BYTES,
            &self.masker,
        ))
    }

    /// Selects from character `a` of row `n` to character `b` of row `m`;
    /// whether both rows exist.
    pub fn select_range(
        &mut self,
        (n, a): (usize, usize),
        (m, b): (usize, usize),
        cx: &mut Context<Self>,
    ) -> bool {
        let feed = self.model.feed();
        let (Some(from), Some(to)) = (feed.id_at(n), feed.id_at(m)) else {
            return false;
        };
        self.selection = FeedSelection::between(
            feed,
            FeedPoint {
                entry: from,
                offset: a,
            },
            FeedPoint {
                entry: to,
                offset: b,
            },
        );
        cx.notify();
        self.selection.is_some()
    }

    /// Selects everything loaded, as `Ctrl+A` does.
    pub fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.feed().is_empty() {
            return;
        }
        // One selection at a time: the window's own would otherwise stay
        // painted inside the answers.
        gpui_kit::base::TextSelection::clear(window, cx);
        self.selection = Some(FeedSelection::All);
        cx.notify();
    }

    fn select_all_action(
        &mut self,
        _: &FeedSelectAll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_all(window, cx);
    }

    /// `Ctrl+A` inside an answer that took focus: the feed's, not the
    /// answer's alone.
    fn capture_select_all(
        &mut self,
        _: &gpui_kit::base::input::SelectAll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_all(window, cx);
        cx.stop_propagation();
    }

    /// Puts the selection on the clipboard; returns what it put there.
    pub fn copy_selection(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let text = self.selected_text().filter(|text| !text.is_empty())?;
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
        Some(text)
    }

    /// The window's copy (`Ctrl+C`) on its way through the feed: with a
    /// selection of the feed it copies that, read from the model, so rows
    /// the list does not draw are in it; otherwise it goes on to the
    /// window's selection.
    fn capture_copy(
        &mut self,
        _: &gpui_kit::base::input::Copy,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.copy_selection(cx).is_some() {
            cx.stop_propagation();
        }
    }

    /// Grows the selection by a row from its anchor (the cursor's row when
    /// there is none), moving the cursor with it.
    fn extend(&mut self, down: bool, cx: &mut Context<Self>) {
        let top = self.list_state.logical_scroll_top().item_ix;
        let feed = self.model.feed();
        let Some((selection, head)) = select::extend(feed, self.selection, self.cursor, top, down)
        else {
            return;
        };
        self.selection = Some(selection);
        if let Some(row) = feed.index_of(head) {
            self.reveal(row, cx);
        }
        cx.notify();
    }

    /// What `Shift+Up` and `Shift+Down` do, for the check.
    pub fn extend_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        self.extend(down, cx);
    }

    fn select_previous(&mut self, _: &FeedSelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.extend(false, cx);
    }

    fn select_next(&mut self, _: &FeedSelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.extend(true, cx);
    }

    /// The button went down on row `entry`: a drag may start there, or
    /// with `Shift` the selection grows to it.
    fn press_row(&mut self, entry: crate::feed::EntryId, shift: bool, cx: &mut Context<Self>) {
        if shift {
            let anchor = self
                .selection
                .and_then(|selection| selection.anchor())
                .or(self.cursor);
            if let Some(anchor) = anchor {
                self.selection = FeedSelection::rows(self.model.feed(), anchor, entry);
                // The keyboard goes on from where the selection ends.
                self.cursor = Some(entry);
                cx.notify();
            }
            return;
        }
        self.drag = Some(select::Drag::new(entry));
        if self.selection.take().is_some() {
            cx.notify();
        }
    }

    /// The pointer moved over row `entry` with the button down. Inside the
    /// row the window's own selection works alone; once the drag leaves
    /// it, the feed selects across rows, ends taken from the window's
    /// selection inside an answer where it has them.
    fn drag_over(&mut self, entry: crate::feed::EntryId, cx: &mut Context<Self>) {
        let Some(mut drag) = self.drag else {
            return;
        };
        drag.over(entry);
        let selection = drag.selection(self.model.feed(), |row, start| {
            self.native_offset(row, start, cx)
        });
        self.drag = Some(drag);
        if selection != self.selection {
            self.selection = selection;
            cx.notify();
        }
    }

    /// The button went up (or the pointer moved without it): the drag
    /// settles over the next frames.
    fn release_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = &mut self.drag
            && !drag.released()
        {
            drag.release();
            cx.notify();
        }
    }

    /// Brings a drag's ends up to the window's own selection as it was
    /// last painted: a move reads it before the paint that follows the
    /// move, so the end it took can be a frame old.
    fn settle_drag(&mut self, cx: &mut Context<Self>) {
        let Some(mut drag) = self.drag else {
            return;
        };
        let settled = drag.settle(self.model.feed(), |row, start| {
            self.native_offset(row, start, cx)
        });
        if let Some(selection) = settled
            && Some(selection) != self.selection
        {
            self.selection = Some(selection);
            cx.notify();
        }
        if drag.finished() {
            self.drag = None;
            // The keyboard goes on from where the selection ends.
            if let Some(head) = self.selection.and_then(|selection| selection.head()) {
                self.cursor = Some(head);
            }
        } else {
            if drag.released() {
                // The settling frames come without any input.
                cx.notify();
            }
            self.drag = Some(drag);
        }
    }

    /// Where the window's selection starts (or ends) inside the answer of
    /// row `entry`, in characters of its text; `None` for other rows.
    fn native_offset(&self, entry: crate::feed::EntryId, start: bool, cx: &App) -> Option<usize> {
        let feed = self.model.feed();
        let Some(EntryView::AgentText { text, .. }) =
            feed.index_of(entry).and_then(|i| self.masks.view(feed, i))
        else {
            return None;
        };
        let range = self.texts.get(entry)?.read(cx).selected_source_range()?;
        if range.is_empty() || range.end > text.len() {
            return None;
        }
        Some(copy::chars_before(
            text,
            if start { range.start } else { range.end },
        ))
    }

    /// `Enter` on a row: the first row of a run of work opens or folds the
    /// run (its line is what the row shows first); any other card opens or
    /// closes itself.
    fn toggle_row(&mut self, row: usize, cx: &mut Context<Self>) {
        if matches!(self.model.feed().fold(row), crate::feed::Fold::Lead { .. }) {
            self.toggle_run(row, cx);
        } else {
            self.toggle_card(row, cx);
        }
    }

    /// Opens or closes the card (a tool call, reasoning) at `row`.
    fn toggle_card(&mut self, row: usize, cx: &mut Context<Self>) {
        let feed = self.model.feed_mut();
        let expandable = matches!(
            feed.entry(row),
            Some(EntryView::Tool(_) | EntryView::Thinking { .. })
        );
        if expandable {
            feed.toggle(row);
            self.cursor = feed.id_at(row);
            cx.notify();
        }
    }

    /// Opens or folds the run of work `row` belongs to; the cursor goes to
    /// its first row, which stays shown either way.
    fn toggle_run(&mut self, row: usize, cx: &mut Context<Self>) {
        let feed = self.model.feed_mut();
        if let Some(run) = feed.run_at(row)
            && feed.toggle_run(row)
        {
            self.cursor = feed.id_at(run.start);
            cx.notify();
        }
    }

    /// Brings the fold of every row up to the model and measures again the
    /// rows whose fold changed (a run opened, a call failed or finished).
    fn refold(&mut self) {
        let feed = self.model.feed();
        let before: std::collections::HashMap<crate::feed::EntryId, (u8, bool, bool)> = self
            .folds
            .iter()
            .map(|(id, fold)| (*id, fold.signature()))
            .collect();
        let folds: Vec<(crate::feed::EntryId, Fold)> = feed
            .folds()
            .into_iter()
            .enumerate()
            .filter_map(|(index, fold)| Some((feed.id_at(index)?, fold)))
            .collect();
        for (index, (id, fold)) in folds.iter().enumerate() {
            if before
                .get(id)
                .is_some_and(|signature| *signature != fold.signature())
            {
                self.list_state.remeasure_items(index..index + 1);
            }
        }
        self.folds = folds;
    }

    /// What the calls of the run over rows `run` did, for its line: how
    /// many calls, and those that did not fail by kind and file.
    fn run_items(&self, run: Range<usize>) -> (usize, Vec<row::RunItem>) {
        let feed = self.model.feed();
        let mut calls = 0;
        let mut items = Vec::new();
        for index in run {
            let Some(EntryView::Tool(tool)) = feed.entry(index) else {
                continue;
            };
            calls += 1;
            if tool.is_error() {
                continue;
            }
            let mut summary = tool.summary();
            if summary.kind == crate::feed::ToolKind::Edit
                && let Some(id) = feed.id_at(index)
                && let Some((added, removed)) = self.diffs.lock().counts(id, feed.revision(id))
            {
                summary.detail = Some(crate::feed::Detail::Changed { added, removed });
            }
            items.push(row::RunItem::of(&summary, tool.name.unwrap_or_default()));
        }
        (calls, items)
    }

    /// The line of a run of work: a chevron, how many calls, then what they
    /// did; a click or `Enter` opens the run. A failed call shows itself
    /// under the line.
    #[allow(clippy::too_many_arguments)]
    fn run_line(
        &self,
        t: &NavakTokens,
        id: crate::feed::EntryId,
        index: usize,
        open: bool,
        activity: &crate::feed::Activity,
        run: Range<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ink = ink::Ink::of(t);
        let (calls, items) = self.run_items(run);
        let (lead, tail) = row::run_line_text(&self.strings.feed, activity.thoughts, calls, &items);
        let view = cx.entity();
        h_flex()
            .id(("run", id.get()))
            .h(px_rems(row::RUN_LINE_PX))
            .gap(px_rems(8))
            .items_center()
            .cursor_pointer()
            .text_size(ink::px_f(13.))
            .line_height(ink::px_f(19.))
            .child(
                gpui_kit::component::Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px_rems(13))
                .text_color(ink.muted),
            )
            .child(div().flex_shrink_0().text_color(ink.text2).child(lead))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(ink.muted)
                    .child(tail),
            )
            .on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.toggle_run(index, cx));
            })
            .into_any_element()
    }

    fn show_output(&mut self, tool_use_id: &str, cut: bool, cx: &mut Context<Self>) {
        let commands = self.model.show_output(tool_use_id, cut);
        self.send(commands, cx);
        cx.notify();
    }

    fn hide_output(&mut self, cx: &mut Context<Self>) {
        self.model.hide_output();
        cx.notify();
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        let commands = self.model.retry();
        self.send(commands, cx);
        cx.notify();
    }

    // --- Once per frame -----------------------------------------------------------

    /// Brings the list, the markdown states and the reading position up to
    /// the model. Runs at the top of every render.
    fn sync(&mut self, cx: &mut Context<Self>) {
        // On the way to a parked place the list still stands at the end:
        // that is not the reader going there.
        let mut inputs = if self.go_to.is_some() {
            Vec::new()
        } else {
            self.user_scroll_inputs()
        };
        let changes = self.model.feed_mut().take_changes();
        let opened = self.model.take_opened();
        let reloaded = self.model.take_reloaded();
        if !changes.is_empty() || reloaded.is_some() {
            select::follow(&mut self.selection, self.model.feed(), reloaded);
            if reloaded == Some(Reloaded::Replaced) {
                self.drag = None;
            }
        }
        if !changes.is_empty() {
            splice::apply(&self.list_state, &changes.diff);
            for &index in &changes.diff.updated {
                self.list_state.remeasure_items(index..index + 1);
            }
            // A card joins the card above it into one frame, which changes
            // that row's bottom: measure the neighbours again.
            let len = self.model.feed().len();
            for splice in &changes.diff.splices {
                let above = splice.new.start.checked_sub(1);
                for index in above.into_iter().chain([splice.new.end]) {
                    if index < len {
                        self.list_state.remeasure_items(index..index + 1);
                    }
                }
            }
            let feed = self.model.feed();
            for &index in &changes.diff.updated {
                // A row whose text changed may hold its secrets elsewhere.
                if self.masks.prepare(feed, index, &self.masker)
                    && let Some(id) = feed.id_at(index)
                {
                    self.reveals.forget_row(id);
                }
            }
            let masks = &self.masks;
            self.texts.sync(
                feed,
                &changes.diff.updated,
                |index| masks.view(feed, index).as_ref().and_then(text::row_text),
                |state, op| {
                    state.update(cx, |state, cx| match op {
                        TextOp::Push(tail) => state.push_str(&tail, cx),
                        TextOp::Replace(text) => state.set_text(&text, cx),
                    });
                },
            );
        }
        if !changes.is_empty() || reloaded.is_some() || self.folds.len() != self.model.feed().len()
        {
            self.refold();
        }
        // The list holds the model's rows now: a place found among pages
        // read this frame lands where it is.
        if let Some(anchor) = self.go_to.take() {
            self.restore(anchor);
        }
        if opened {
            inputs.push(FollowInput::Opened);
        }
        let feed = self.model.feed();
        let first_visible = match self.follow {
            Follow::Reading { anchor, .. } => feed.locate(&anchor).map(|(index, _)| index),
            _ => None,
        };
        inputs.extend(changes.follow_inputs(feed.len(), first_visible));
        match reloaded {
            Some(Reloaded::Joined) => inputs.push(FollowInput::Prepended),
            // Nothing joined: the rows being read are gone. Show the end
            // rather than whatever now sits at the old index, and say why.
            Some(Reloaded::Replaced) => {
                // A place let go in the background is parked, not lost.
                if matches!(self.follow, Follow::Reading { .. }) && !self.parked.is_parked() {
                    self.place_lost = true;
                }
                inputs.push(FollowInput::Opened);
            }
            None => {}
        }
        if inputs
            .iter()
            .any(|input| matches!(input, FollowInput::UserScrolled { .. }))
        {
            self.place_lost = false;
        }
        if inputs.is_empty() {
            return;
        }
        let (next, out) = crate::feed::run(self.follow, inputs);
        self.follow = next;
        match out.scroll {
            Scroll::Stay => {}
            Scroll::ToEnd => {
                if !self.list_state.is_following_tail() || opened {
                    self.list_state.set_follow_mode(FollowMode::Tail);
                }
            }
            Scroll::ToAnchor(anchor) => self.restore(anchor),
        }
    }

    fn restore(&self, anchor: Anchor) {
        if let Some((index, offset)) = self.model.feed().locate(&anchor) {
            self.list_state.scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: px(offset),
            });
        }
    }

    /// What the user did to the scroll position since the last frame, read
    /// from the list: it stops following on the wheel, a drag of the bar or
    /// a key, and starts again at the bottom.
    fn user_scroll_inputs(&self) -> Vec<FollowInput> {
        let feed = self.model.feed();
        if feed.is_empty() {
            return Vec::new();
        }
        let following = self.list_state.is_following_tail();
        let top = self.list_state.logical_scroll_top();
        let anchor = scroll::top_anchor(feed, top.item_ix, f32::from(top.offset_in_item));
        scroll::inputs(self.follow, following, anchor)
    }

    /// Drops markdown state far from the view and asks for history near
    /// the top, from the rows the list drew last frame.
    fn after_frame(&mut self, cx: &mut Context<Self>) {
        let Some(drawn) = self.drawn_rows() else {
            return;
        };
        let residency = self.model.feed().residency(drawn.clone());
        // A feed in the background of a split window keeps only what it
        // draws: it is scrolled rarely, and four margins add up.
        let kept = if self.background {
            drawn
        } else {
            residency.keep.clone()
        };
        self.texts.retain(self.model.feed(), kept.clone());
        let feed = self.model.feed();
        let keep = |entry| {
            feed.index_of(entry)
                .is_some_and(|index| kept.contains(&index))
        };
        self.code.lock().retain(keep);
        self.reads.borrow_mut().retain(keep);
        self.diffs.lock().retain(keep);
        if residency.load_older {
            let commands = self.model.load_older();
            if !commands.is_empty() {
                self.send(commands, cx);
                cx.notify();
            }
        }
        if trim_in_background(self.background, self.model.feed().len())
            && !self.model.is_reloading()
        {
            self.let_history_go(cx);
        }
        if self.returning && !self.background {
            self.find_parked(cx);
        }
    }

    /// Reads the feed again from its newest page: a feed in the background
    /// lets its history go. The place being read, if any, is parked; ids
    /// of rows seen before survive, so it is found again once its page is
    /// read back.
    fn let_history_go(&mut self, cx: &mut Context<Self>) {
        if !self.parked.is_parked() {
            // The row at the top of the list as drawn now, not the last
            // place the reading state took down: that may be a few frames
            // old.
            // Kept by the row's key, not its id: ids of rows read again
            // are given anew.
            let anchor = match self.follow {
                Follow::Reading { anchor, .. } => {
                    let top = self.list_state.logical_scroll_top();
                    scroll::top_anchor(
                        self.model.feed(),
                        top.item_ix,
                        f32::from(top.offset_in_item),
                    )
                    .or(Some(anchor))
                }
                Follow::Following | Follow::Jumping => None,
            };
            let place = anchor.and_then(|anchor| {
                let key = self.model.feed().key(anchor.entry)?.clone();
                Some((key, anchor.offset))
            });
            self.parked.park(self.model.session(), place);
        }
        let commands = self.model.let_history_go();
        if !commands.is_empty() {
            tracing::debug!(
                rows = self.model.feed().len(),
                parked = self.parked.is_parked(),
                "a feed in the background lets its history go"
            );
            self.send(commands, cx);
        }
    }

    /// In front again: older pages load until the parked place is among
    /// the rows, then the view goes back there.
    fn find_parked(&mut self, cx: &mut Context<Self>) {
        let Some((key, offset)) = self.parked.for_session(self.model.session()) else {
            self.parked.clear();
            self.returning = false;
            return;
        };
        let feed = self.model.feed();
        let entry = feed.id_for(&key);
        // The entry itself, not `locate`'s fallback: a row near it may be in
        // long before the row is.
        let located = entry.and_then(|entry| feed.index_of(entry));
        match way_back(
            located,
            feed.older_cursor().is_some(),
            feed.is_loading_older() || self.model.is_reloading(),
        ) {
            WayBack::Found => {
                let Some(entry) = entry else {
                    return;
                };
                let anchor = Anchor {
                    entry,
                    offset,
                    fallback: None,
                };
                self.parked.clear();
                self.returning = false;
                self.list_state.pause_following_tail();
                self.follow = Follow::Reading { anchor, unseen: 0 };
                self.go_to = Some(anchor);
                cx.notify();
            }
            WayBack::LoadOlder => {
                let commands = self.model.load_older();
                self.send(commands, cx);
                cx.notify();
            }
            WayBack::Wait => cx.notify(),
            WayBack::Lost => {
                self.parked.clear();
                self.returning = false;
                self.place_lost = true;
                cx.notify();
            }
        }
    }

    // --- Drawing ------------------------------------------------------------------

    fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let drawn = match self.drawn.get() {
            Some((low, high)) => (low.min(index), high.max(index)),
            None => (index, index),
        };
        self.drawn.set(Some(drawn));
        let t = *cx.tokens();
        let ink = ink::Ink::of(&t);
        let s = &self.strings.feed;
        let feed = self.model.feed();
        if self.masks.prepare(feed, index, &self.masker)
            && let Some(id) = feed.id_at(index)
        {
            self.reveals.forget_row(id);
        }
        let fold = self
            .folds
            .get(index)
            .map_or(Fold::Plain, |(_, fold)| fold.clone());
        // A row of a folded run takes no room: its run's line speaks for it.
        if !fold.is_shown() {
            return div().into_any_element();
        }
        let (Some(view), Some(id)) = (self.masks.view(feed, index), feed.id_at(index)) else {
            return div().into_any_element();
        };
        let open = card_open(feed, index);
        let at_cursor = self.row_has_cursor(id);
        let selected = self
            .selected_rows
            .as_ref()
            .is_some_and(|rows| rows.contains(&index));
        let view_entity = cx.entity();
        // Secrets the row hides, as labels that show them on request.
        let has_strip = match view {
            EntryView::AgentText { .. } | EntryView::Tool(_) => true,
            EntryView::Thinking { .. } => open,
            _ => false,
        };
        let strip = has_strip.then(|| self.secret_strip(&t, id, cx)).flatten();
        let row: AnyElement = match view {
            EntryView::User {
                text,
                truncated,
                images: pictures,
            } => {
                let time = feed.time(index).map(|at| clock(at, now_ms()));
                let mut body = text.to_owned();
                if truncated.is_some() {
                    body.push_str(" …");
                }
                spaced(
                    &t,
                    true,
                    // The user's words as a bubble on the right, as in a
                    // chat: told apart from the agent's by place and tone,
                    // not by a label. The time sits beside it; copying
                    // waits under the pointer.
                    v_flex()
                        .gap(t.space.xs)
                        .items_end()
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .items_center()
                                .gap(px_rems(10))
                                .child(self.copy_button(id, index, at_cursor, cx))
                                .children(time.map(|time| {
                                    div()
                                        .flex_shrink_0()
                                        .text_size(ink::px_f(11.5))
                                        .tabular_figures()
                                        .text_color(ink.faint)
                                        .child(time)
                                }))
                                .child(
                                    div()
                                        .max_w(relative(0.78))
                                        .min_w_0()
                                        .px(px_rems(15))
                                        .py(px_rems(10))
                                        .rounded(px_rems(18))
                                        .bg(ink.raised)
                                        .text_size(t.font.prose.size)
                                        .line_height(t.font.prose.line_height)
                                        .text_color(ink.text)
                                        .child(body),
                                ),
                        )
                        .children(self.thumbnails(&t, id.get(), pictures, cx)),
                )
                .into_any_element()
            }
            EntryView::AgentText { text, .. } => {
                let extensions = || code_markdown::extensions(id, &t, s, &self.code);
                let state = self
                    .texts
                    .get_or_make(id, text, |text| text_state(text, extensions(), window, cx))
                    .clone();
                spaced(
                    &t,
                    true,
                    div()
                        .relative()
                        .child(
                            TextView::new(&state)
                                .markdown_extensions(extensions())
                                .style(answer_style(&ink))
                                .inline_code_style(inline_code(&ink, 14.))
                                .text_size(t.font.prose.size)
                                .line_height(t.font.prose.line_height)
                                .text_color(ink.text),
                        )
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .right_0()
                                .child(self.copy_button(id, index, at_cursor, cx)),
                        ),
                )
                .into_any_element()
            }
            EntryView::Thinking { text, .. } => {
                let header = h_flex()
                    .id(("thinking", id.get()))
                    .h(px_rems(20))
                    .gap(px_rems(8))
                    .items_center()
                    .cursor_pointer()
                    .text_size(px_rems(14))
                    .text_color(ink.muted)
                    .hover(|line| line.text_color(ink.text2))
                    .child(
                        gpui_kit::component::Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px_rems(13))
                        .text_color(ink.muted),
                    )
                    .child(s.thinking)
                    .on_click(move |_, _, cx| {
                        view_entity.update(cx, |this, cx| this.toggle_card(index, cx));
                    });
                let body = open.then(|| {
                    let extensions = || code_markdown::extensions(id, &t, s, &self.code);
                    let state = self
                        .texts
                        .get_or_make(id, text, |text| text_state(text, extensions(), window, cx))
                        .clone();
                    div()
                        .pl(px_rems(row::FAILED_INSET_PX))
                        .pt(px_rems(4))
                        .child(
                            TextView::new(&state)
                                .markdown_extensions(extensions())
                                .style(answer_style(&ink))
                                .inline_code_style(inline_code(&ink, 13.))
                                .text_size(px_rems(14))
                                .line_height(px_rems(21))
                                .text_color(ink.text2),
                        )
                });
                spaced(&t, true, v_flex().child(header).children(body)).into_any_element()
            }
            EntryView::Tool(tool) => {
                let last = index + 1 == feed.len();
                let running = tool.streaming || (tool.is_running() && last);
                // Rows of one run sit close; the run's last one keeps the
                // gap to what follows.
                let gap = !self
                    .folds
                    .iter()
                    .skip(index + 1)
                    .take_while(|(_, fold)| matches!(fold, Fold::Member { .. }))
                    .any(|(_, fold)| fold.is_shown());
                spaced(
                    &t,
                    gap,
                    self.tool_card(&t, index, &tool, (open, running), cx),
                )
                .into_any_element()
            }
            EntryView::TurnEnd(summary) => spaced(
                &t,
                true,
                crate::tasks_view::turn_end(self, self.strings, index, summary, &t, cx),
            )
            .into_any_element(),
            EntryView::Compacted => {
                spaced(&t, true, caption(&t, s.compacted, ink.muted).h(px_rems(22)))
                    .into_any_element()
            }
            EntryView::Unknown { wire_type } => spaced(
                &t,
                true,
                caption(&t, format!("{} · {wire_type}", s.unknown), ink.muted).h(px_rems(22)),
            )
            .into_any_element(),
        };
        let row = match strip {
            Some(strip) => v_flex().child(row).child(strip).into_any_element(),
            None => row,
        };
        // The first row of a run carries the run's line; folded, the row
        // itself shows only when it stands out (a failure, work under way).
        let row = match fold {
            Fold::Lead {
                open: run_open,
                activity,
                shows_self,
                run,
            } => {
                let line = self.run_line(&t, id, index, run_open, &activity, run, cx);
                // The line keeps the feed's gap below it unless a row of its
                // run shows under it (a failure, an opened run): that one
                // hangs from the line.
                let member_shown = shows_self
                    || self
                        .folds
                        .iter()
                        .skip(index + 1)
                        .take_while(|(_, fold)| matches!(fold, Fold::Member { .. }))
                        .any(|(_, fold)| fold.is_shown());
                v_flex()
                    .child(
                        div()
                            .pb(px_rems(if member_shown { 6 } else { row::ENTRY_GAP_PX }))
                            .child(line),
                    )
                    .when(shows_self, |lead| lead.child(row))
                    .into_any_element()
            }
            _ => row,
        };
        // The reading column, centred, as wide as the field under it; the
        // row's id is the model's.
        div()
            .id(("feed-row", id.get()))
            .group(ROW_GROUP)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.press_row(id, event.modifiers.shift, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.drag_over(id, cx);
                } else {
                    this.release_drag(cx);
                }
            }))
            .w_full()
            .flex()
            .justify_center()
            .px(px_rems(row::GUTTER_PX))
            // The start of the session clears the fade under the top edge.
            .when(index == 0, |row| row.pt(px_rems(TOP_FADE_PX - 16)))
            .child(
                div().w_full().max_w(px_rems(row::COLUMN_PX)).child(
                    div()
                        .w_full()
                        .rounded(px_rems(8))
                        .when(at_cursor, |row| row.border_1().border_color(t.border.focus))
                        .when(selected, |row| row.bg(selection_fill(&t)))
                        .child(row),
                ),
            )
            .into_any_element()
    }

    fn tool_card(
        &self,
        t: &NavakTokens,
        index: usize,
        tool: &ToolCard<'_>,
        (open, running): (bool, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry = self.model.feed().id_at(index);
        let key = entry.map_or(u32::MAX, |id| id.get());
        let s = &self.strings.feed;
        let mut summary = tool.summary();
        let view = cx.entity();
        // A `Read` is decoded once per revision of its row, not per frame.
        let revision = entry.map_or(0, |id| self.model.feed().revision(id));
        // Once compared, an edit counts the lines its diff changed.
        if summary.kind == crate::feed::ToolKind::Edit
            && let Some((added, removed)) =
                entry.and_then(|id| self.diffs.lock().counts(id, revision))
        {
            summary.detail = Some(crate::feed::Detail::Changed { added, removed });
        }
        let is_read = summary.kind == crate::feed::ToolKind::Read;
        let read = entry
            .filter(|_| is_read)
            .and_then(|id| self.reads.borrow_mut().range(id, revision, tool));
        let mut extras = tool_body::header_extras(s, &summary, tool, read);
        let failed = tool.is_error();
        // A failed command names what it ran on its own line, in the code
        // face; its body would only say the same again.
        let failed_command = failed && summary.kind == crate::feed::ToolKind::Command;
        if failed_command
            && let Some(command) = tool
                .input
                .and_then(|input| input.get("command"))
                .and_then(serde_json::Value::as_str)
        {
            extras.subject = Some(command.lines().next().unwrap_or_default().to_owned());
        }
        let header = card_header(
            t,
            s,
            &summary,
            tool.name.unwrap_or_default(),
            open,
            running,
            tool.is_error(),
            extras,
        )
        .id(("card", key))
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| this.toggle_card(index, cx));
        });
        let ink = ink::Ink::of(t);
        let mut frame = if failed {
            row::failed_card()
        } else {
            card(t, open)
        }
        .child(header);
        if open && let Some(panel) = entry.and_then(|id| self.plugin_cards.get(id)) {
            frame = frame.child(panel.clone());
        }
        if open
            && !failed_command
            && let Some(entry) = entry
            && let Some(body) = {
                let file = read.and_then(|_| self.reads.borrow_mut().file(entry, revision, tool));
                tool_body::body(
                    t,
                    s,
                    &self.code,
                    &self.diffs,
                    entry,
                    revision,
                    &summary,
                    tool,
                    file,
                    cx,
                )
            }
        {
            frame = frame.child(body);
        }
        if open && tool_body::shows_output(&summary, tool, read) {
            let (preview, error, cut) = match &tool.result {
                Some(result) => (result.content, result.is_error, result.truncated),
                None => (tool.partial_input.unwrap_or_default(), false, None),
            };
            let viewing = tool.result.is_some() && self.model.viewing() == Some(tool.id);
            let full = self.model.output(tool.id);
            let full_shown = match full {
                Some(FullOutput::Ready(text)) => Some(self.whole_masks.borrow_mut().get(
                    tool.id,
                    text,
                    &self.masker,
                )),
                _ => None,
            };
            // The whole output: fetched when the engine cut the preview,
            // otherwise the preview is all of it.
            let whole = match (viewing, cut, full) {
                (true, Some(_), Some(FullOutput::Ready(_))) => {
                    full_shown.as_deref().map(Whole::Fetched)
                }
                (true, None, _) => Some(Whole::Preview(preview)),
                _ => None,
            };
            let lines = match &whole {
                Some(Whole::Fetched(text)) => text.line_count(),
                _ => preview.lines().count(),
            };
            let plan = row::output_plan(lines, cut, whole.is_some());
            frame = match &whole {
                Some(whole) => frame.child(self.output_viewer(t, key, tool.id, whole, error, cx)),
                None => frame.child(output_body(t, s, preview, error)),
            };
            let loading = viewing && matches!(full, Some(FullOutput::Loading));
            let note = match &whole {
                Some(Whole::Fetched(text)) => text
                    .output()
                    .truncated
                    .map(|cut| cut_note(s, text.output().content.len(), cut)),
                Some(Whole::Preview(_)) => None,
                None => cut.map(|cut| cut_note(s, preview.len(), cut)),
            };
            {
                let tool_id = tool.id.to_owned();
                let view = cx.entity();
                let open_whole = whole.is_some();
                let has_cut = cut.is_some();
                let offer = plan.offer_full || open_whole || loading;
                // A failure's footer stays quiet: its copy button waits under
                // the pointer, and nothing frames it.
                let copy = entry.map(|entry| self.copy_button(entry, index, !failed, cx));
                let footer = !failed || note.is_some() || offer;
                frame = frame.when(footer, |frame| {
                    frame.child(
                        h_flex()
                            .gap(t.space.sm)
                            .items_center()
                            .when(failed, |footer| footer.ml(px_rems(row::FAILED_INSET_PX)))
                            .when(!failed, |footer| {
                                footer
                                    .px(px_rems(12))
                                    .py(px_rems(2))
                                    .border_t_1()
                                    .border_color(ink.line)
                            })
                            .children(note.map(|note| caption(t, note, ink.muted)))
                            .child(div().flex_1())
                            .children(copy)
                            .when(offer, |footer| {
                                footer.child(
                                    Button::new(("full-output", key))
                                        .ghost()
                                        .xsmall()
                                        .label(if loading {
                                            s.output_loading
                                        } else if open_whole {
                                            s.output_less
                                        } else {
                                            s.output_full
                                        })
                                        .disabled(loading)
                                        .on_click(move |_, _, cx| {
                                            view.update(cx, |this, cx| {
                                                if open_whole {
                                                    this.hide_output(cx);
                                                } else {
                                                    this.show_output(&tool_id, has_cut, cx);
                                                }
                                            });
                                        }),
                                )
                            }),
                    )
                });
            }
            if let Some(result) = &tool.result
                && let Some(pictures) = self.thumbnails(t, key, result.images, cx)
            {
                frame = frame.child(div().px(t.space.md).py(t.space.sm).child(pictures));
            }
        } else if open && let Some(entry) = entry {
            // A diff, a written file or a file read: no output footer, so
            // the copy button gets one of its own.
            frame = frame.child(
                h_flex()
                    .px(px_rems(12))
                    .py(px_rems(2))
                    .border_t_1()
                    .border_color(ink.line)
                    .child(div().flex_1())
                    .child(self.copy_button(entry, index, true, cx)),
            );
        }
        frame.into_any_element()
    }

    /// The button that copies row `index`'s block. Shown when `shown` (a
    /// card's footer, the row under the keyboard cursor), under the
    /// pointer, and while it says the block was copied.
    fn copy_button(
        &self,
        entry: crate::feed::EntryId,
        index: usize,
        shown: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.strings.feed;
        let key = crate::code::CodeKey {
            entry,
            at: BLOCK_COPY_AT,
        };
        let copied = self.code.lock().was_copied(key, std::time::Instant::now());
        let view = cx.entity();
        div()
            .flex_shrink_0()
            .when(!(shown || copied), |button| {
                button
                    .opacity(0.)
                    .group_hover(ROW_GROUP, |style| style.opacity(1.))
            })
            .child(
                Button::new(("row-copy", entry.get()))
                    .ghost()
                    .xsmall()
                    .icon(if copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    })
                    .label(if copied { s.code_copied } else { s.code_copy })
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| {
                            this.copy_row(index, cx);
                        });
                    }),
            )
            .into_any_element()
    }

    /// The thumbnails of `pictures` in row `key`.
    fn thumbnails(
        &self,
        t: &NavakTokens,
        key: u32,
        pictures: &[navak_core::event::ImageRef],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let view = cx.entity();
        let open: crate::media::view::OpenImage = Arc::new(move |image, window, cx| {
            view.update(cx, |this, cx| this.open_image(image, window, cx));
        });
        let element = crate::media::view::thumbnails(
            t,
            &self.strings.feed,
            &self.media,
            u64::from(key),
            pictures,
            self.scale,
            open,
        );
        // A thumbnail waiting to be asked for needs one more frame: the
        // asking happens at the top of a render.
        if self.media.lock().wants_frame() {
            let view = cx.entity_id();
            cx.defer(move |cx| cx.notify(view));
        }
        element
    }

    /// The whole output of a call, every line reachable: a virtual list of
    /// its lines that scrolls inside the card, so a long output costs the
    /// lines in view, not all of them.
    fn output_viewer(
        &self,
        t: &NavakTokens,
        key: u32,
        tool_id: &str,
        whole: &Whole<'_>,
        error: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (count, longest) = match whole {
            Whole::Fetched(text) => (text.line_count(), text.longest_line()),
            Whole::Preview(text) => {
                let starts = session::line_starts(text);
                let longest = longest_line(text, &starts);
                (starts.len(), longest)
            }
        };
        let line = t.font.code.line_height;
        let color = if error {
            t.session.error.label_text
        } else {
            t.text.secondary
        };
        let tool_id = tool_id.to_owned();
        let entry = crate::feed::EntryId(key);
        let lines = uniform_list(
            ("full-output-lines", key),
            count,
            cx.processor(move |this, range: Range<usize>, _, _| {
                let text = this.whole_text(&tool_id, entry);
                range
                    .map(|index| {
                        div()
                            .h(line)
                            .whitespace_nowrap()
                            .child(SharedString::from(text.line(index).to_owned()))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(Some(longest))
        .h(rems(line.0 * count.clamp(1, VIEWER_LINES) as f32))
        .w_full();
        div()
            .px(t.space.md)
            .py(t.space.sm)
            .bg(t.card.inset)
            .border_t_1()
            .border_color(t.card.border)
            .text_role(t.font.caption)
            .font_family(crate::theme::mono_font())
            .line_height(line)
            .text_color(color)
            .child(lines)
            .into_any_element()
    }

    /// The lines the viewer of `tool_id` shows, read again each time it
    /// draws: the fetched output, or the preview when it is all there is.
    fn whole_text(&self, tool_id: &str, entry: crate::feed::EntryId) -> WholeLines {
        if let Some(FullOutput::Ready(text)) = self.model.output(tool_id) {
            return WholeLines::Fetched(self.whole_masks.borrow_mut().get(
                tool_id,
                text,
                &self.masker,
            ));
        }
        let feed = self.model.feed();
        let preview = feed
            .index_of(entry)
            .and_then(|index| match self.masks.view(feed, index) {
                Some(EntryView::Tool(card)) => card.result.map(|result| result.content.to_owned()),
                _ => None,
            });
        let text = preview.unwrap_or_default();
        let starts = session::line_starts(&text);
        WholeLines::Preview(text, starts)
    }

    fn header(&self, t: &NavakTokens) -> Option<AnyElement> {
        if !self.own_header {
            return None;
        }
        let header = self.header.as_ref()?;
        let ink = ink::Ink::of(t);
        // One line: the project's mark and name, then the title; what the
        // session runs and its state on the right. No rule under it: the
        // feed fades in below.
        Some(
            h_flex()
                .h(px_rems(44))
                .flex_shrink_0()
                .pl(px_rems(20))
                .pr(px_rems(16))
                .gap(px_rems(9))
                .items_center()
                .bg(ink.canvas)
                .text_size(px_rems(15))
                .child(project_mark(&ink, &header.project))
                // Shrinks before the title does: a long project name ends
                // in "…" first.
                .child(
                    div()
                        .flex_shrink(1.)
                        .min_w(px_rems(40))
                        .truncate()
                        .text_color(ink.text2)
                        .child(header.project.clone()),
                )
                .child(div().flex_shrink_0().text_color(ink.faint).child("/"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(crate::theme::fonts::EMPHASIS)
                        .text_color(ink.text)
                        .child(header.title.clone()),
                )
                .children(self.header_details(t))
                .into_any_element(),
        )
    }

    /// What the session runs and its state: the right end of the feed's
    /// header, and of the window's bar while the window shows one pane.
    pub fn header_details(&self, t: &NavakTokens) -> Option<AnyElement> {
        let header = self.header.as_ref()?;
        let ink = ink::Ink::of(t);
        Some(
            h_flex()
                .flex_shrink_0()
                .gap(px_rems(9))
                .items_center()
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap(px_rems(8))
                        .items_center()
                        .child(agent::agent_line(t, self, header.agent))
                        .when_some(header.branch.clone(), |line, branch| {
                            line.child(
                                gpui_kit::component::Icon::new(
                                    gpui_kit::assets::IconName::GitBranch,
                                )
                                .size(px_rems(13))
                                .text_color(ink.faint),
                            )
                            .child(caption(t, branch, ink.muted).max_w(px_rems(180)).truncate())
                        })
                        .when_some(header.handed_from.clone(), |line, (_, title)| {
                            let words = self.strings.handoff.handed_from.replace("{title}", &title);
                            line.child(
                                div()
                                    .id("feed-handed-from")
                                    .max_w(px_rems(220))
                                    .truncate()
                                    .cursor_pointer()
                                    .text_size(px_rems(12))
                                    .text_color(ink.blue_text)
                                    .tooltip({
                                        let tip = self.strings.handoff.open_source;
                                        move |window, cx| {
                                            gpui_kit::component::tooltip::Tooltip::new(tip)
                                                .build(window, cx)
                                        }
                                    })
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(
                                            Box::new(crate::handoff::view::OpenHandoffSource),
                                            cx,
                                        );
                                    })
                                    .child(words),
                            )
                        }),
                )
                .children(agent::full_access_mark(t, self, header.agent))
                // The state as a turning (or still) mark and a word, no
                // plate: the list beside says it already.
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap(px_rems(6))
                        .items_center()
                        .child(session_status::glyph(
                            header.status,
                            header_label_color(&ink, header.status),
                        ))
                        .child(
                            div()
                                .text_size(px_rems(12))
                                .font_weight(crate::theme::fonts::EMPHASIS)
                                .text_color(header_label_color(&ink, header.status))
                                .child(header.status.label(self.strings)),
                        ),
                )
                .into_any_element(),
        )
    }

    fn message(
        &self,
        t: &NavakTokens,
        title: &'static str,
        hint: Option<&'static str>,
    ) -> AnyElement {
        let ink = ink::Ink::of(t);
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px_rems(6))
            .bg(ink.canvas)
            .child(
                div()
                    .text_size(ink::px_f(15.5))
                    .line_height(px_rems(22))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(ink.text)
                    .child(title),
            )
            .children(hint.map(|hint| {
                div()
                    .text_size(px_rems(13))
                    .text_color(ink.muted)
                    .child(hint)
            }))
            .into_any_element()
    }

    /// No session open: what this place is for, and the keys that fill it.
    fn no_session(&self, t: &NavakTokens) -> AnyElement {
        let ink = ink::Ink::of(t);
        let s = &self.strings.feed;
        let keys = [
            (s.empty_keys[0], crate::new_session::view::NEW_SESSION_KEYS),
            (s.empty_keys[1], crate::commands::keymap::PALETTE_KEYS),
            (s.empty_keys[2], NEXT_WAITING_KEYS),
        ];
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .bg(ink.canvas)
            .child(
                v_flex()
                    .w(px_rems(320))
                    .gap(px_rems(6))
                    .child(
                        div()
                            .size(px_rems(40))
                            .mb(px_rems(10))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px_rems(12))
                            .border_1()
                            .border_color(ink.line_strong)
                            .bg(ink.side)
                            .child(
                                gpui_kit::component::Icon::new(IconName::Inbox)
                                    .size(px_rems(18))
                                    .text_color(ink.muted),
                            ),
                    )
                    .child(
                        div()
                            .text_size(ink::px_f(15.5))
                            .line_height(px_rems(22))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(ink.text)
                            .child(self.strings.no_session),
                    )
                    .child(
                        div()
                            .text_size(px_rems(13))
                            .line_height(px_rems(19))
                            .text_color(ink.muted)
                            .child(self.strings.no_session_hint),
                    )
                    .child(
                        v_flex()
                            .mt(px_rems(14))
                            .pt(px_rems(6))
                            .border_t_1()
                            .border_color(ink.line)
                            .children(keys.into_iter().map(|(what, keys)| {
                                h_flex()
                                    .h(px_rems(30))
                                    .items_center()
                                    .gap(px_rems(8))
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(px_rems(13))
                                            .text_color(ink.text2)
                                            .child(what),
                                    )
                                    .children(
                                        key_caps(keys).into_iter().map(|cap| key_cap(&ink, cap)),
                                    )
                            })),
                    ),
            )
            .into_any_element()
    }

    fn body(&mut self, t: &NavakTokens, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.strings.feed;
        match self.model.phase() {
            Phase::NoSession => self.no_session(t),
            Phase::Loading => self.message(t, s.loading, None),
            Phase::Failed(error) => {
                let hint = match error {
                    FeedError::Unsupported => s.failed_unsupported,
                    FeedError::NotFound => s.failed_not_found,
                    FeedError::Stale | FeedError::Failed => s.failed_other,
                };
                let view = cx.entity();
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(t.space.sm)
                    .child(
                        div()
                            .text_role(t.font.strong)
                            .text_color(t.text.secondary)
                            .child(s.failed),
                    )
                    .child(caption(t, hint, t.text.tertiary))
                    .child(
                        Button::new("feed-retry")
                            .with_size(t.control)
                            .label(s.retry)
                            .on_click(move |_, _, cx| view.update(cx, |this, cx| this.retry(cx))),
                    )
                    .into_any_element()
            }
            Phase::Ready | Phase::Behind(_) if self.model.feed().is_empty() => {
                self.message(t, s.empty, Some(s.empty_hint))
            }
            Phase::Ready | Phase::Behind(_) => self.feed_list(t, cx),
        }
    }

    fn feed_list(&mut self, t: &NavakTokens, cx: &mut Context<Self>) -> AnyElement {
        let s = &self.strings.feed;
        let ink = ink::Ink::of(t);
        let jump = self.follow.jump_button().map(|unseen| {
            let view = cx.entity();
            let label = if unseen > 0 {
                format!(
                    "{} · {}",
                    s.to_latest,
                    crate::i18n::group_digits(unseen as u64)
                )
            } else {
                s.to_latest.to_owned()
            };
            div()
                .absolute()
                .bottom(px_rems(12))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    pill(&ink, "feed-latest", IconName::ArrowDown, label, None).on_click(
                        move |_, _, cx| {
                            view.update(cx, |this, cx| this.jump_to_latest(cx));
                        },
                    ),
                )
        });
        let feed = self.model.feed();
        let older_left = feed.older_cursor().is_some();
        let top = self.list_state.logical_scroll_top();
        // The start is above the screen: rows above the first in view, part
        // of the first scrolled away, or pages not read yet.
        let start_hidden = top.item_ix > 0 || f32::from(top.offset_in_item) > 0.5 || older_left;
        let start_time = (!older_left)
            .then(|| feed.time(0))
            .flatten()
            .map(|at| clock(at, now_ms()));
        let to_start = (start_hidden && !self.model.loading_older()).then(|| {
            let view = cx.entity();
            pill(
                &ink,
                "feed-to-start",
                IconName::ArrowUp,
                s.to_start.to_owned(),
                start_time,
            )
            .on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.go_to_start(cx));
            })
        });
        let older = self.model.loading_older().then(|| {
            h_flex()
                .h(px_rems(PILL_PX))
                .px(px_rems(11))
                .rounded(px_rems(13))
                .border_1()
                .border_color(ink.line_strong)
                .bg(ink.side)
                .text_size(px_rems(12))
                .text_color(ink.text2)
                .child(s.loading_older)
        });
        // What is above fades under the top edge; the way to the start
        // floats on it.
        let (solid, fading) = top_fade(older.is_some() || to_start.is_some());
        let fade = v_flex()
            .absolute()
            .top_0()
            .left_0()
            .right(px_rems(12))
            .child(div().h(px_rems(solid)).w_full().bg(ink.canvas))
            .child(
                div()
                    .h(px_rems(fading))
                    .w_full()
                    .bg(gpui_kit::linear_gradient(
                        180.,
                        gpui_kit::linear_color_stop(ink.canvas, 0.),
                        gpui_kit::linear_color_stop(ink.canvas.alpha(0.), 1.),
                    )),
            )
            .child(
                h_flex()
                    .absolute()
                    .top(px_rems(TOP_PILL_PX))
                    .left_0()
                    .right_0()
                    .justify_center()
                    .children(older)
                    .children(to_start),
            );
        let banner = |text: &'static str| {
            h_flex()
                .flex_shrink_0()
                .px(t.space.xl)
                .py(t.space.xs)
                .gap(t.space.sm)
                .items_center()
                .bg(ink.red_fill())
                .child(caption(t, text, ink.red))
        };
        let lost = self.model.link_down().then(|| banner(s.link_lost));
        // A feed known to miss events never looks current: while it is
        // read again, and after that failed, with a retry.
        let behind = if self.model.catching_up() {
            Some(banner(s.catching_up))
        } else if matches!(self.model.phase(), Phase::Behind(_)) {
            let view = cx.entity();
            Some(
                banner(s.behind).child(div().flex_1()).child(
                    Button::new("feed-catch-up")
                        .ghost()
                        .xsmall()
                        .label(s.retry)
                        .on_click(move |_, _, cx| view.update(cx, |this, cx| this.retry(cx))),
                ),
            )
        } else {
            None
        };
        let place = self.place_lost.then(|| banner(s.place_lost));
        let running = self.running_line(&ink, cx);
        v_flex()
            .flex_1()
            .min_h_0()
            .bg(ink.canvas)
            .children(lost)
            .children(behind)
            .children(place)
            .child(
                div()
                    .id("feed-list")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        list(self.list_state.clone(), cx.processor(Self::render_row)).size_full(),
                    )
                    .child(fade)
                    .children(jump)
                    .vertical_scrollbar(&self.list_state),
            )
            .children(running)
            .into_any_element()
    }

    /// The start of what is loaded; the list reads older pages from there
    /// as it does when scrolled up.
    fn go_to_start(&mut self, cx: &mut Context<Self>) {
        if !self.model.feed().is_empty() {
            self.list_state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            cx.notify();
        }
    }

    /// The line under the feed while a turn runs: what the agent does now
    /// and «Stop».
    fn running_line(&self, ink: &ink::Ink, cx: &mut Context<Self>) -> Option<AnyElement> {
        let header = self.header.as_ref()?;
        if header.status != SessionStatus::Working {
            return None;
        }
        let s = &self.strings.feed;
        let feed = self.model.feed();
        let what = feed
            .len()
            .checked_sub(1)
            .and_then(|last| self.masks.view(feed, last))
            .and_then(|view| doing_now(s, &view))
            .unwrap_or_else(|| s.turn_running.to_owned());
        let view = cx.entity();
        Some(
            div()
                .w_full()
                .flex()
                .justify_center()
                .px(px_rems(row::GUTTER_PX))
                .pb(px_rems(row::ENTRY_GAP_PX))
                .child(
                    h_flex()
                        .w_full()
                        .max_w(px_rems(row::COLUMN_PX))
                        .h(px_rems(20))
                        .gap(px_rems(9))
                        .items_center()
                        .child(session_status::glyph(SessionStatus::Working, ink.blue_text))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(ink::px_f(13.5))
                                .text_color(ink.text2)
                                .child(format!("{what}\u{2026}")),
                        )
                        .child(
                            div()
                                .id("feed-stop")
                                .flex_shrink_0()
                                .px(px_rems(6))
                                .rounded(px_rems(6))
                                .cursor_pointer()
                                .text_size(px_rems(13))
                                .font_weight(crate::theme::fonts::EMPHASIS)
                                .text_color(ink.text)
                                .hover(|stop| stop.bg(ink.raised))
                                .child(s.turn_stop)
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |_, cx| cx.emit(FeedStop));
                                }),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// What the last row says the agent does now, in a few words: the call it
/// runs, the first line of what it writes, its reasoning.
fn doing_now(s: &crate::i18n::FeedStrings, view: &EntryView<'_>) -> Option<String> {
    let text = match view {
        EntryView::Tool(tool) => {
            let summary = tool.summary();
            let verb = row::tool_verb(s, summary.kind, tool.name.unwrap_or_default());
            format!("{verb} {}", summary.subject)
        }
        EntryView::AgentText { text, .. } => text
            .lines()
            .map(|line| line.trim_start_matches(['#', '-', '*', ' ']).trim())
            .find(|line| !line.is_empty() && !line.starts_with("```"))?
            .to_owned(),
        EntryView::Thinking { .. } => s.thinking.to_owned(),
        _ => return None,
    };
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// A pill floating over the feed: an arrow, words, maybe a time.
fn pill(
    ink: &ink::Ink,
    id: &'static str,
    icon: IconName,
    label: String,
    time: Option<String>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    h_flex()
        .id(id)
        .h(px_rems(PILL_PX))
        .px(px_rems(11))
        .gap(px_rems(6))
        .items_center()
        .rounded(px_rems(13))
        .border_1()
        .border_color(ink.line_strong)
        .bg(ink.side)
        .cursor_pointer()
        .text_size(px_rems(12))
        .text_color(ink.text2)
        .hover(|pill| pill.text_color(ink.text))
        .child(
            gpui_kit::component::Icon::new(icon)
                .size(px_rems(12))
                .text_color(ink.text2),
        )
        .child(label)
        .children(time.map(|time| div().text_color(ink.faint).tabular_figures().child(time)))
}

/// The keys of the session panel's «next waiting session».
const NEXT_WAITING_KEYS: &str = "ctrl-alt-a";

/// The caps of keys as the key table writes them: `ctrl-n` → `Ctrl`, `N`.
pub fn key_caps(keys: &str) -> Vec<String> {
    keys.split('-')
        .map(|part| match part {
            "ctrl" => "Ctrl".to_owned(),
            "alt" => "Alt".to_owned(),
            "shift" => "Shift".to_owned(),
            "enter" => "Enter".to_owned(),
            "escape" => "Esc".to_owned(),
            other => other.to_uppercase(),
        })
        .collect()
}

/// One key cap.
fn key_cap(ink: &ink::Ink, label: String) -> AnyElement {
    div()
        .flex_none()
        .h(px_rems(17))
        .px(px_rems(5))
        .rounded(px_rems(4))
        .border_1()
        .border_color(ink.line_strong)
        .text_size(ink::px_f(10.5))
        .line_height(px_rems(15))
        .text_color(ink.muted)
        .child(label)
        .into_any_element()
}

impl Render for FeedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames += 1;
        if let Some((bench, _)) = &self.bench {
            bench.frame_begin(cx);
        }
        self.focused = self.focus_handle.contains_focused(window, cx);
        self.scale = window.scale_factor();
        for image in self.media.lock().take_released() {
            cx.drop_image(image, Some(window));
        }
        // Pictures drawn last frame and not asked for yet.
        let ask = self.media.lock().to_ask();
        if let Some(id) = ask {
            let commands = self.model.ask_image(&id);
            self.send(commands, cx);
        }
        self.media.lock().next_frame();
        self.after_frame(cx);
        self.sync(cx);
        crate::tasks_view::frame(self);
        self.settle_drag(cx);
        // Two lookups, not a walk of the selection.
        self.selected_rows = self
            .selection
            .and_then(|selection| selection.row_span(self.model.feed()));
        self.drawn.set(None);
        if self.model.phase().shows_rows() && !self.model.feed().is_empty() {
            if let Some(probe) = &self.probe {
                probe.start(cx.entity(), window);
            }
            if let Some((bench, sidebar)) = &self.bench {
                let rows = self.model.feed().len();
                bench.start(cx.entity(), sidebar.clone(), rows, window);
            }
        }
        let t = *cx.tokens();
        let viewer = self.media.lock().viewer().cloned().map(|viewer| {
            let view = cx.entity();
            let close: crate::media::view::CloseViewer = Arc::new(move |window, cx| {
                view.update(cx, |this, cx| this.close_image(window, cx));
            });
            crate::media::view::overlay(&t, &self.strings.feed, &viewer, close)
                .id("image-viewer")
                .key_context(VIEWER_CONTEXT)
                .track_focus(&self.viewer_focus)
                .on_action(cx.listener(Self::close_image_action))
                .on_action(cx.listener(Self::viewer_tab))
        });
        v_flex()
            .id("session-feed")
            .relative()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::top))
            .on_action(cx.listener(Self::latest))
            .on_action(cx.listener(Self::previous))
            .on_action(cx.listener(Self::next))
            .on_action(cx.listener(Self::toggle))
            .on_action(cx.listener(Self::leave))
            .on_action(cx.listener(Self::previous_message))
            .on_action(cx.listener(Self::next_message))
            .on_action(cx.listener(Self::previous_step))
            .on_action(cx.listener(Self::next_step))
            .on_action(cx.listener(Self::turn_start))
            .on_action(cx.listener(Self::copy_block_action))
            .on_action(cx.listener(Self::select_all_action))
            .on_action(cx.listener(Self::sandbox_help_action))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::reveal_secret_action))
            .on_action(cx.listener(Self::copy_secret_action))
            .on_action(cx.listener(Self::hide_secrets_action))
            .on_action(cx.listener(Self::toggle_redaction_action))
            .capture_action(cx.listener(Self::capture_copy))
            .capture_action(cx.listener(Self::capture_select_all))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.release_drag(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !this.focus_handle.contains_focused(window, cx) {
                        this.focus_handle.focus(window, cx);
                    }
                }),
            )
            .size_full()
            .bg(ink::Ink::of(&t).canvas)
            .text_color(ink::Ink::of(&t).text)
            .children(self.header(&t))
            .children(agent::sandbox_notice(&t, self, cx))
            .child(self.body(&t, cx))
            .children(crate::tasks_view::strip(self, self.strings, &t, window, cx))
            .children(viewer)
    }
}

/// The colour of a state in the feed's header, its mark and its word:
/// blue for work under way, amber for waiting on the user, red for a
/// failure; a sleeping session stays quiet.
fn header_label_color(ink: &ink::Ink, status: SessionStatus) -> gpui_kit::Hsla {
    match status {
        SessionStatus::Working => ink.blue_text,
        SessionStatus::Sleeping => ink.muted,
        SessionStatus::Waiting => ink.amber,
        SessionStatus::Error => ink.red,
    }
}

/// Height of the fade under the feed's top edge: a solid band, then the
/// canvas fading out.
const TOP_FADE_PX: u16 = 64;
/// The solid band at the top of the fade.
const TOP_FADE_SOLID_PX: u16 = 10;
/// Where a floating pill («To the start», «Loading older») sits under the
/// top edge, and its height.
const TOP_PILL_PX: u16 = 10;
const PILL_PX: u16 = 26;

/// The fade's solid band and its fading part. With a pill on it the band
/// reaches below the pill, so no row's text shows through around it.
fn top_fade(pill: bool) -> (u16, u16) {
    let fading = TOP_FADE_PX - TOP_FADE_SOLID_PX;
    if pill {
        (TOP_PILL_PX + PILL_PX + 6, fading / 2)
    } else {
        (TOP_FADE_SOLID_PX, fading)
    }
}

/// The colours a project's mark takes, by its name, round.
const PROJECT_COLORS: [u32; 6] = [0xf0609e, 0x3fa7f5, 0xf28a3c, 0x2fbf8f, 0xa78bfa, 0x9ca3af];

/// The two letters of a project's mark: the first letters of its first two
/// words («orbita-api» → «OA»), or its first two letters.
pub fn project_initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let letters: String = match words.as_slice() {
        [] => String::new(),
        [one] => one.chars().take(2).collect(),
        [first, second, ..] => first
            .chars()
            .take(1)
            .chain(second.chars().take(1))
            .collect(),
    };
    letters.to_uppercase()
}

/// The place of a project's colour in [`PROJECT_COLORS`]: the same name
/// always takes the same one.
pub fn project_color_index(name: &str) -> usize {
    let sum = name.bytes().fold(0u32, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    sum as usize % PROJECT_COLORS.len()
}

/// The two-letter mark of a project, in its colour on a tint of it.
fn project_mark(ink: &ink::Ink, name: &str) -> AnyElement {
    let base: gpui_kit::Hsla = gpui_kit::rgb(PROJECT_COLORS[project_color_index(name)]).into();
    let letters = if ink.dark {
        base
    } else {
        gpui_kit::Hsla {
            l: base.l * 0.78,
            ..base
        }
    };
    div()
        .flex_shrink_0()
        .w(px_rems(19))
        .h(px_rems(15))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px_rems(4))
        .bg(base.alpha(if ink.dark { 0.16 } else { 0.13 }))
        .text_size(ink::px_f(8.5))
        .line_height(px_rems(15))
        .font_weight(gpui_kit::FontWeight::BOLD)
        .text_color(letters)
        .child(project_initials(name))
        .into_any_element()
}

/// `at` on the local clock: `14:30` today, `06.12 14:30` another day.
fn clock(at: Timestamp, now: Timestamp) -> String {
    thread_local! {
        static ZONE: jiff::tz::TimeZone = jiff::tz::TimeZone::system();
    }
    ZONE.with(|zone| crate::limits::words::clock(at, now, zone))
}

/// Code inside a line of text: the code face at the text's size, no
/// plate around it, so it reads as part of the sentence.
fn inline_code(ink: &ink::Ink, size: f32) -> gpui_kit::StyleRefinement {
    gpui_kit::StyleRefinement::default()
        .font_family(crate::theme::mono_font())
        .text_size(ink::px_f(size))
        .text_color(ink.text)
        .bg(ink.canvas.alpha(0.))
        .px(px(0.))
        .py(px(0.))
        .border_0()
}

/// How an answer's markdown reads: blocks 8 px apart, headings at 16 px,
/// code in the text without a plate.
fn answer_style(ink: &ink::Ink) -> gpui_kit::component::text::TextViewStyle {
    gpui_kit::component::text::TextViewStyle::default()
        .paragraph_gap(ink::px_f(8.))
        .heading_font_size(|_, _| px(17.))
        .inline_code(gpui_kit::HighlightStyle {
            color: Some(ink.text),
            background_color: Some(ink.canvas.alpha(0.)),
            ..Default::default()
        })
}

/// A markdown state holding `text`, parsed once, with `extensions`.
///
/// The state takes its parser configuration when a `TextView` of it is
/// laid out; made with the text, it would parse it first with the default
/// parser and again on that layout, both on this thread for a text under
/// 4 KiB. So it is made empty, laid out empty once with the configuration,
/// and only then given the text.
fn text_state(
    text: &str,
    extensions: gpui_kit::component::text::MarkdownExtensions,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TextViewState> {
    let state = cx.new(|cx| TextViewState::markdown("", cx));
    TextView::new(&state)
        .markdown_extensions(extensions)
        .into_any_element()
        .layout_as_root(
            gpui_kit::size(
                gpui_kit::AvailableSpace::MinContent,
                gpui_kit::AvailableSpace::MinContent,
            ),
            window,
            cx,
        );
    state.update(cx, |state, cx| state.set_text(text, cx));
    state
}

/// The fill behind selected rows: the accent at the strength the window's
/// own text selection uses, so both read the same in either theme.
fn selection_fill(t: &NavakTokens) -> gpui_kit::Hsla {
    let mut fill = t.accent.solid;
    fill.a = 0.4;
    fill
}

/// The hover group of a row, which shows its copy button.
const ROW_GROUP: &str = "feed-row";

/// Whether the row at `index` draws open: the model's choice, in which a
/// failed call opens by itself unless the user chose otherwise.
pub(crate) fn card_open(feed: &crate::feed::Feed, index: usize) -> bool {
    feed.is_expanded(index)
}

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

/// What the whole-output viewer of a card shows.
enum Whole<'a> {
    /// The answer of `sessions.tool_output`.
    Fetched(&'a session::FullText),
    /// The preview, which the engine did not cut.
    Preview(&'a str),
}

/// The viewer's lines, owned for the list's row callback.
enum WholeLines {
    Fetched(Arc<session::FullText>),
    Preview(String, Vec<usize>),
}

impl WholeLines {
    fn line(&self, index: usize) -> &str {
        match self {
            Self::Fetched(text) => text.line(index),
            Self::Preview(text, starts) => session::line_at(text, starts, index),
        }
    }
}

/// The index of the longest line, by bytes: the viewer takes its width.
fn longest_line(text: &str, starts: &[usize]) -> usize {
    (0..starts.len())
        .max_by_key(|&index| session::line_at(text, starts, index).len())
        .unwrap_or(0)
}

/// Rows a feed in the background of a split window keeps, wherever it is
/// scrolled; past them it reads itself again from the newest page, and the
/// place being read is parked until the feed is in front again. Four feeds
/// then hold one feed's history and three newest pages.
pub const BACKGROUND_ROWS: usize = 1_000;

/// Whether a feed lets its history go: in the background and longer than
/// [`BACKGROUND_ROWS`], whether it follows its end or not (its place is
/// parked, see [`way_back`]).
pub fn trim_in_background(background: bool, rows: usize) -> bool {
    background && rows > BACKGROUND_ROWS
}

/// The next step back to a parked place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WayBack {
    /// The place is among the rows: go there.
    Found,
    /// Read the page before the oldest shown.
    LoadOlder,
    /// A page is on its way.
    Wait,
    /// The whole history is in and the place is not: it is gone (the
    /// transcript changed); say so.
    Lost,
}

/// The step back to a parked place, from whether it is `located` among the
/// rows, whether older pages are left and whether one is `loading`.
pub fn way_back(located: Option<usize>, older_left: bool, loading: bool) -> WayBack {
    match (located, loading, older_left) {
        (Some(_), _, _) => WayBack::Found,
        (None, true, _) => WayBack::Wait,
        (None, false, true) => WayBack::LoadOlder,
        (None, false, false) => WayBack::Lost,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        PILL_PX, PROJECT_COLORS, TOP_FADE_PX, TOP_PILL_PX, card_open, key_caps,
        project_color_index, project_initials, top_fade,
    };
    use crate::feed::EntryView;
    use crate::feed::tests::{call, live, opened, result, user};

    #[test]
    fn a_pill_on_the_fade_sits_on_solid_canvas() {
        // With «To the start» shown, no row's text may show through around
        // the pill: the solid band reaches below it.
        let (solid, fading) = top_fade(true);
        assert!(solid >= TOP_PILL_PX + PILL_PX, "{solid}");
        assert!(fading > 0, "the rows still fade in under the band");
        // Without a pill the band stays thin: the top row is not hidden.
        let (solid, fading) = top_fade(false);
        assert!(solid < TOP_PILL_PX + PILL_PX);
        assert_eq!(solid + fading, TOP_FADE_PX);
    }

    fn card_row(feed: &crate::feed::Feed) -> usize {
        (0..feed.len())
            .find(|&i| matches!(feed.entry(i), Some(EntryView::Tool(_))))
            .unwrap_or(usize::MAX)
    }

    /// The bindings of the window, the panel and the feed, as
    /// `(keys, context, action)`.
    fn all_bindings() -> Vec<(String, String, String)> {
        let mut all = super::bindings();
        all.extend(crate::sidebar::bindings());
        all.extend(crate::sidebar::search::bindings());
        all.extend(crate::sidebar::session_actions::bindings());
        all.iter()
            .map(|binding| {
                (
                    format!("{:?}", binding.keystrokes()),
                    binding
                        .predicate()
                        .map_or_else(String::new, |p| p.to_string()),
                    binding.action().name().to_owned(),
                )
            })
            .collect()
    }

    const NEW_ACTIONS: [&str; 9] = [
        "feed::FeedPreviousMessage",
        "feed::FeedNextMessage",
        "feed::FeedPreviousStep",
        "feed::FeedNextStep",
        "feed::FeedTurnStart",
        "feed::FeedCopyBlock",
        "feed::FeedSelectAll",
        "feed::FeedSelectPrevious",
        "feed::FeedSelectNext",
    ];

    #[test]
    fn the_feeds_new_keys_are_free_in_every_context_of_the_window() {
        let all = all_bindings();
        for action in NEW_ACTIONS {
            let mine: Vec<_> = all.iter().filter(|(_, _, a)| a == action).collect();
            assert_eq!(mine.len(), 1, "{action} has one binding");
            let (keys, context, _) = mine[0];
            assert_eq!(context, super::CONTEXT, "{action}");
            let clashes: Vec<_> = all
                .iter()
                .filter(|(k, _, a)| k == keys && a != action)
                .collect();
            assert!(
                clashes.is_empty(),
                "{action} on {keys} clashes with {clashes:?}"
            );
        }
    }

    #[test]
    fn no_two_bindings_share_keys_in_one_context() {
        let all = all_bindings();
        for (i, (keys, context, action)) in all.iter().enumerate() {
            for (other_keys, other_context, other) in &all[i + 1..] {
                // Enter and Space both open a card, Tab and Shift+Tab both
                // stay in the picture: one action on two keys is fine.
                assert!(
                    !(keys == other_keys && context == other_context && action != other),
                    "{keys} in {context}: {action} and {other}"
                );
            }
        }
    }

    #[test]
    fn the_new_keys_leave_the_librarys_keys_on_the_feeds_path_alone() {
        // `gpui-base` binds these where focus in the feed passes: copy and
        // focus traversal in the root, copy and select-all in an answer.
        // `Ctrl+A` is the answer's select-all on purpose: the feed catches
        // it on the way and selects everything loaded.
        let library = ["ctrl-c", "tab", "shift-tab"];
        let all = super::bindings();
        for binding in all
            .iter()
            .filter(|b| NEW_ACTIONS.contains(&b.action().name()))
        {
            for keys in library {
                let probe = gpui_kit::KeyBinding::new(keys, super::FeedTop, None);
                assert_ne!(
                    format!("{:?}", binding.keystrokes()),
                    format!("{:?}", probe.keystrokes()),
                    "{}",
                    binding.action().name()
                );
            }
        }
    }

    #[test]
    fn a_project_mark_takes_two_letters_and_a_steady_colour() {
        assert_eq!(project_initials("orbita-api"), "OA");
        assert_eq!(project_initials("лоция"), "ЛО");
        assert_eq!(project_initials("dock scripts 2"), "DS");
        assert_eq!(project_initials("--"), "");
        let index = project_color_index("orbita-api");
        assert_eq!(index, project_color_index("orbita-api"));
        assert!(index < PROJECT_COLORS.len());
    }

    #[test]
    fn key_caps_read_as_the_keys_screen_writes_them() {
        assert_eq!(key_caps("ctrl-alt-a"), ["Ctrl", "Alt", "A"]);
        assert_eq!(key_caps("ctrl-n"), ["Ctrl", "N"]);
    }

    #[test]
    fn a_card_opened_while_running_stays_open_when_its_tool_fails() {
        let mut feed = opened(vec![user("u1", "go")]);
        live(
            &mut feed,
            [call("m1", "t1", "Bash", json!({ "command": "cargo test" }))],
        );
        let row = card_row(&feed);
        assert!(!card_open(&feed, row), "a running card starts closed");
        feed.toggle(row);
        assert!(card_open(&feed, row));
        live(&mut feed, [result("t1", "error: could not compile", true)]);
        assert!(card_open(&feed, row), "the failure keeps it open");
    }

    #[test]
    fn a_failed_card_opens_by_itself_and_closes_on_a_toggle() {
        let mut feed = opened(vec![user("u1", "go")]);
        live(
            &mut feed,
            [
                call("m1", "t1", "Bash", json!({ "command": "cargo test" })),
                result("t1", "error", true),
            ],
        );
        let row = card_row(&feed);
        assert!(card_open(&feed, row));
        feed.toggle(row);
        assert!(!card_open(&feed, row));
        feed.toggle(row);
        assert!(card_open(&feed, row));
    }
}

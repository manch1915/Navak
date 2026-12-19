//! The session panel on the left of the main window.
//!
//! [`Sidebar`] is its own view, drawn by the window as a cached child: when
//! the panel redraws (a working arc steps, a row changes, the list scrolls)
//! the rest of the window is taken from the previous frame. It owns the list
//! model ([`SessionList`]), the virtual list's measured rows and scroll
//! position ([`ListState`]) and everything about interaction: selection,
//! the keyboard cursor, folding, and freezing the order under the pointer.
//!
//! Data flows one way: the window hands the bridge's updates to
//! [`Sidebar::apply_page`], [`Sidebar::apply_event`] and friends; each change
//! rebuilds the model's rows and applies the difference to the virtual list
//! as splices ([`splice::apply`]), so measured rows and the scroll position
//! survive. The panel never talks to the engine.
//!
//! - **Sticky heading.** GPUI's list has none, so the panel draws a copy of the
//!   current group's heading over the top of the list, and pushes it up as
//!   the next heading arrives.
//! - **Working arcs.** All arcs are driven by one clock of the panel, in
//!   [`SPIN_STEPS`](crate::session_status::SPIN_STEPS) jumps per turn, and
//!   only while a working row is on screen: five redraws of this view a
//!   second, whatever the number of arcs.
//! - **Actions.** Pin, archive, rename and mark read go to the engine as
//!   [`SessionRequest`]s the window passes on; see [`session_actions`].

pub mod age;
pub mod edit;
pub mod failure;
pub mod freeze;
pub mod persist;
pub mod read;
pub mod reveal;
pub mod row;
pub mod search;
pub mod session_actions;
pub mod splice;
pub mod strings;
pub mod tone;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::v_flex;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, Context, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, KeyBinding, ListAlignment, ListOffset, ListState, ParentElement as _, Pixels,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div, list, px,
};
use navak_core::model::{Project, ProjectId, Session, SessionId, SessionSummary, Timestamp};
use navak_ipc::{Event, SummaryPage};

use crate::i18n::Strings;
use crate::session_status::{self, SessionStatus};
use crate::sessions::search as search_marks;
use crate::sessions::{
    EventOutcome, GroupKey, Grouping, ListDiff, Row, SessionKey, SessionList, StateGroup, View,
    next_session, next_stop, previous_session, previous_stop, state_group,
};
use crate::theme::{ActiveTokens as _, TextRoleStyle as _, px_rems};

use edit::Undo;
use freeze::{FreezeGate, FreezeStep};
use read::ReadMarks;
use row::{
    GROUP_HEADING_PX, GroupHeading, HeadingKind, MEMBER_ROW_PX, MemberRow, MoreRow, PROJECT_ROW_PX,
    PlaceholderRow, ProjectHeading, SESSION_ROW_PX, SessionRow, Spin, row_state,
};
use search::SearchState;
pub use search::{
    FocusSearch, SEARCH_CONTEXT, SearchConfirm, SearchEscape, SearchNext, SearchPrevious, SearchRun,
};
use session_actions::{ActionState, Rename, RowMenu};
pub use session_actions::{
    MarkSessionRead, OpenBesideRequested, OpenSession, OpenSessionMenu, RenameCancel,
    RenameConfirm, RenameSession, SessionRequest, SessionSelected, ToggleArchive,
    ToggleArchiveView, ToggleGrouping, ToggleHiddenFolders, TogglePin, UndoArchive, failure_text,
};
use tone::{Tone, lp};

gpui_kit::actions!(
    sidebar,
    [
        /// Selects the next session in the list.
        SelectNextSession,
        /// Selects the previous session in the list.
        SelectPreviousSession,
        /// Selects the first session in the list.
        SelectFirstSession,
        /// Selects the last session in the list.
        SelectLastSession,
        /// Folds the group of the selected session.
        CollapseGroup,
        /// Unfolds the group under the keyboard cursor.
        ExpandGroup,
        /// Selects the next session that waits for the user, round the end.
        NextWaitingSession,
        /// Puts the list into its current order now, even under the pointer.
        ApplyOrder,
    ]
);

/// Key context of the whole window: the panel's shortcuts work from
/// anywhere in it, and move focus into the panel.
pub const WINDOW_CONTEXT: &str = "NavakWindow";
/// Key context of the panel itself.
pub const CONTEXT: &str = "SessionSidebar";

/// Registers the panel's shortcuts. Call once after `gpui_kit::init`.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
    search::bind_keys(cx);
    session_actions::bind_keys(cx);
}

/// The shortcuts [`bind_keys`] registers.
pub fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("down", SelectNextSession, Some(WINDOW_CONTEXT)),
        KeyBinding::new("up", SelectPreviousSession, Some(WINDOW_CONTEXT)),
        KeyBinding::new("home", SelectFirstSession, Some(WINDOW_CONTEXT)),
        KeyBinding::new("end", SelectLastSession, Some(WINDOW_CONTEXT)),
        KeyBinding::new("left", CollapseGroup, Some(WINDOW_CONTEXT)),
        KeyBinding::new("right", ExpandGroup, Some(WINDOW_CONTEXT)),
        // Codex's binding for the same command on Windows (research, answer 6).
        KeyBinding::new("ctrl-alt-a", NextWaitingSession, Some(WINDOW_CONTEXT)),
        KeyBinding::new("escape", ApplyOrder, Some(CONTEXT)),
    ]
}

/// Rows drawn beyond the visible part, so a fast wheel does not show gaps.
/// About eight session rows; each costs layout every frame.
const OVERDRAW_PX: f32 = 320.;
/// Placeholder rows while the first list is read.
const PLACEHOLDERS: usize = 8;
/// How often ages are redrawn when nothing else redraws the panel.
const AGE_REFRESH: Duration = Duration::from_secs(60);
/// Height of the fade over the bottom of the list, at 100 %.
const FADE_PX: f32 = 36.;

/// A project may contain several worktrees. The open panes' full session
/// records carry the working directories that a list summary omits.
#[derive(Default)]
struct SessionFolders(HashMap<SessionId, String>);

impl SessionFolders {
    fn get(&self, id: &SessionId) -> Option<&str> {
        self.0.get(id).map(String::as_str)
    }

    fn record(&mut self, layout: &crate::split::layout::Layout, id: &SessionId, cwd: &str) -> bool {
        self.0
            .retain(|session, _| layout.position_of(session).is_some());
        if layout.position_of(id).is_none() || self.get(id) == Some(cwd) {
            return false;
        }
        self.0.insert(id.clone(), cwd.to_owned());
        true
    }
}

/// The session panel.
pub struct Sidebar {
    strings: &'static Strings,
    list: SessionList,
    list_state: ListState,
    projects: HashMap<ProjectId, SharedString>,
    /// Project roots for grouping and project pickers.
    project_paths: HashMap<ProjectId, String>,
    session_folders: SessionFolders,
    /// Projects by last activity before the first summary page arrives.
    project_order: Vec<ProjectId>,
    /// Rows that are group headings, ascending: for the sticky heading.
    headings: Vec<usize>,
    /// A full list has been read at least once.
    loaded: bool,
    /// The engine is unavailable right now.
    engine_down: bool,
    /// Sessions that work in a worktree of their own: their rows are marked.
    worktrees: std::collections::HashSet<SessionId>,
    focus_handle: FocusHandle,
    /// The keyboard cursor stands on this heading instead of the selection.
    heading_cursor: Option<GroupKey>,
    /// The keyboard cursor stands on this project's "N more" row.
    more_cursor: Option<ProjectId>,
    /// The opened projects kept between runs.
    keep: persist::Keep,
    /// The panel's width in logical pixels at 100 %, for the window's size.
    panel_px: u16,
    gate: FreezeGate,
    release: Option<Task<()>>,
    /// Whether the clock of arcs and ages is running, and whether it wakes
    /// at the arcs' pace rather than once a minute.
    clock_running: bool,
    clock_fast: bool,
    /// Bumped to retire a running clock when a faster one replaces it.
    clock_generation: u64,
    clock_start: Instant,
    spin_step: u8,
    /// Whether the last frame drew a working row; set while drawing rows.
    drew_working: Rc<Cell<bool>>,
    /// When the ages on screen were computed.
    drawn_at: Instant,
    now_ms: Timestamp,
    /// Whether focus was in the panel when it was last drawn.
    panel_focused: bool,
    /// The selection last moved by keys, not by the pointer: only then does
    /// it wear the focus ring (a click is seen where it lands).
    moved_by_keys: bool,
    /// Heights of a heading row and a session row with their gaps, at the
    /// current zoom and density: what keyboard scrolling places rows by.
    heading_px: Pixels,
    session_px: Pixels,
    search: SearchState,
    /// The window the panel is in, for notices outside a window update.
    window_handle: AnyWindowHandle,
    /// Whether the window is in front: only then does resting on a waiting
    /// row count as reading it.
    window_active: bool,
    read: ReadMarks,
    undo: Undo,
    actions: ActionState,
    /// The title field, while a row is being renamed.
    rename: Option<Rename>,
    /// The action menu of a row, while open.
    row_menu: Option<RowMenu>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Sidebar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Sidebar {
    /// An empty panel waiting for the first page.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            cx.on_focus_in(&focus_handle, window, |this, _, cx| {
                let step = this.gate.set_focused(true);
                this.apply_freeze(step, cx);
                cx.notify();
            }),
            cx.on_focus_out(&focus_handle, window, |this, _, _, cx| {
                let step = this.gate.set_focused(false);
                this.apply_freeze(step, cx);
                cx.notify();
            }),
            // The preview line is masked: a new setting or new fingerprints mask it again.
            cx.observe_global::<crate::secrets::Redaction>(|_, cx| cx.notify()),
            cx.observe_window_activation(window, |this, window, cx| {
                let active = window.is_window_active();
                let step = this.gate.set_window_active(active);
                this.apply_freeze(step, cx);
                this.window_activation_changed(active, cx);
            }),
        ];
        let search = SearchState::new(strings.sidebar.search, window, cx);
        let keep = persist::Keep::new(
            navak_core::paths::Paths::from_env()
                .ok()
                .map(|paths| persist::path_in(paths.data_dir())),
        );
        if let Some(path) = keep.path().map(std::path::Path::to_path_buf) {
            cx.spawn(async move |this, cx| {
                let bytes = cx
                    .background_executor()
                    .spawn(async move { persist::read(&path) })
                    .await;
                let _ = this.update(cx, |this, cx| this.folds_read(bytes, cx));
            })
            .detach();
        }
        Self {
            strings,
            list: SessionList::default(),
            list_state: ListState::new(0, ListAlignment::Top, px(OVERDRAW_PX)),
            projects: HashMap::new(),
            project_paths: HashMap::new(),
            session_folders: SessionFolders::default(),
            project_order: Vec::new(),
            headings: Vec::new(),
            loaded: false,
            engine_down: false,
            worktrees: std::collections::HashSet::new(),
            focus_handle,
            heading_cursor: None,
            more_cursor: None,
            keep,
            panel_px: row::panel_px(f32::from(window.viewport_size().width)),
            gate: FreezeGate::new(window.is_window_active()),
            release: None,
            clock_running: false,
            clock_fast: false,
            clock_generation: 0,
            clock_start: Instant::now(),
            spin_step: 0,
            drew_working: Rc::new(Cell::new(false)),
            drawn_at: Instant::now(),
            now_ms: now_ms(),
            panel_focused: false,
            moved_by_keys: false,
            heading_px: px(f32::from(GROUP_HEADING_PX)),
            session_px: px(f32::from(SESSION_ROW_PX)),
            search,
            window_handle: window.window_handle(),
            window_active: window.is_window_active(),
            read: ReadMarks::default(),
            undo: Undo::default(),
            actions: ActionState::default(),
            rename: None,
            row_menu: None,
            _subscriptions: subscriptions,
        }
    }

    // --- Data from the engine ---------------------------------------------

    /// The project names for the rows.
    pub fn set_projects(&mut self, projects: Vec<Project>, cx: &mut Context<Self>) {
        self.project_order = projects.iter().map(|p| p.id).collect();
        self.project_paths = projects
            .iter()
            .map(|project| (project.id, project.path.clone()))
            .collect();
        self.list.set_hidden_projects(
            projects
                .iter()
                .filter(|project| project.hidden.is_some())
                .map(|project| project.id)
                .collect(),
        );
        self.projects = projects
            .into_iter()
            .map(|project| (project.id, SharedString::from(project.name)))
            .collect();
        if self.loaded {
            self.refresh_rows(cx);
        }
        self.search_data_changed(cx);
        cx.notify();
    }

    /// A full read of the list begins; rows already shown stay until it ends.
    pub fn begin_reload(&mut self) {
        self.list.begin_reload();
    }

    /// One page of the list. The last one replaces what is shown.
    pub fn apply_page(&mut self, page: SummaryPage, cx: &mut Context<Self>) {
        if self.list.apply_page(page) {
            self.loaded = true;
            self.refresh_rows(cx);
            self.search_data_changed(cx);
            // The empty and loading states change with `loaded` alone.
            cx.notify();
        }
    }

    /// A `summary.*` event; other events are ignored.
    pub fn apply_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match self.list.apply_event(event) {
            EventOutcome::Applied => {
                self.refresh_rows(cx);
                self.search_data_changed(cx);
            }
            // The bridge reads the list again on its own; nothing to show yet.
            EventOutcome::Ignored | EventOutcome::Deferred | EventOutcome::ReloadNeeded => {}
        }
    }

    /// Whether the engine is reachable; an unreachable engine keeps the list
    /// that was read and only changes what an empty panel says.
    pub fn set_engine_down(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.engine_down != down {
            self.engine_down = down;
            if self.list.is_empty() {
                cx.notify();
            }
        }
    }

    /// Marks the rows of the sessions that work in a worktree of their own.
    pub fn set_worktrees(&mut self, sessions: Vec<SessionId>, cx: &mut Context<Self>) {
        let sessions: std::collections::HashSet<SessionId> = sessions.into_iter().collect();
        if self.worktrees != sessions {
            self.worktrees = sessions;
            cx.notify();
        }
    }

    /// Whether the row of `session` is marked as working in a worktree.
    pub fn in_worktree(&self, session: &SessionId) -> bool {
        self.worktrees.contains(session)
    }

    /// How many sessions the panel holds.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Whether the panel holds no sessions.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Whether a full list has been read.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// The virtual list, for measurements that scroll it.
    pub fn list_state(&self) -> &ListState {
        &self.list_state
    }

    /// Groups the list by state or by project.
    pub fn set_grouping(&mut self, grouping: Grouping, cx: &mut Context<Self>) {
        self.list.set_grouping(grouping);
        self.heading_cursor = None;
        self.refresh_rows(cx);
    }

    /// The grouping shown.
    pub fn grouping(&self) -> Grouping {
        self.list.grouping()
    }

    /// The view shown: active sessions or the archive.
    pub fn view(&self) -> View {
        self.list.view()
    }

    /// The selected session's data.
    pub fn selected_summary(&self) -> Option<&SessionSummary> {
        self.list.summary_by_id(self.list.selected()?)
    }

    /// A session's data, in any view.
    pub fn summary_of(&self, id: &navak_core::model::SessionId) -> Option<&SessionSummary> {
        self.list.summary_by_id(id)
    }

    /// Every session the panel holds, in any view, with its project folder
    /// once the engine named it.
    pub fn listed(&self) -> Vec<crate::new_session::Listed> {
        self.list
            .summaries()
            .map(|(_, summary)| crate::new_session::Listed {
                id: summary.id.clone(),
                agent: summary.agent,
                folder: self.project_paths.get(&summary.project_id).cloned(),
            })
            .collect()
    }

    /// Whether the list is read in full and no new read is under way.
    pub fn is_current(&self) -> bool {
        self.loaded && !self.list.is_loading()
    }

    /// How many sessions of the current view wait for the owner (the
    /// taskbar badge).
    pub fn waiting_count(&self) -> usize {
        self.list
            .summaries()
            .filter(|(_, summary)| summary.attention.is_some())
            .count()
    }

    /// Every session of the current view, each once: in the order shown,
    /// then those inside folded groups, the most recent first.
    pub fn shown_sessions(&self) -> Vec<&SessionSummary> {
        let mut seen = std::collections::HashSet::new();
        let mut sessions: Vec<&SessionSummary> = self
            .list
            .rows()
            .iter()
            .filter_map(|row| row.session())
            .filter(|key| seen.insert(*key))
            .filter_map(|key| self.list.summary(key))
            .collect();
        if self.list.is_filtered() {
            return sessions;
        }
        let mut folded: Vec<&SessionSummary> = self
            .list
            .summaries()
            .filter(|(key, _)| !seen.contains(key))
            .map(|(_, summary)| summary)
            .collect();
        folded.sort_by_key(|summary| std::cmp::Reverse(summary.last_activity_at));
        sessions.extend(folded);
        sessions
    }

    /// Selects the first shown session whose title contains `text`, as a
    /// click on it would. Returns whether one was found.
    pub fn pick(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.pick_where(|summary| summary.title.contains(text), window, cx)
    }

    /// Selects the shown session with the id `id`, as a click on it would.
    /// Returns whether it was found. Measurements on a real history name a
    /// session by id: its title is the user's own text.
    pub fn pick_id(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.pick_where(|summary| summary.id.as_str() == id, window, cx)
    }

    /// Selects the latest shown session whose project is the folder
    /// `folder`, as a click on it would. Returns whether one was found.
    pub fn pick_latest_in_folder(
        &mut self,
        folder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let projects: Vec<ProjectId> = self
            .project_paths
            .iter()
            .filter(|(_, path)| crate::history_search::same_folder(folder, path))
            .map(|(id, _)| *id)
            .collect();
        let latest = self
            .shown_sessions()
            .into_iter()
            .filter(|summary| projects.contains(&summary.project_id))
            .max_by_key(|summary| summary.last_activity_at)
            .map(|summary| summary.id.clone());
        match latest {
            Some(id) => self.pick_id(id.as_str(), window, cx),
            None => false,
        }
    }

    fn pick_where(
        &mut self,
        matches: impl Fn(&SessionSummary) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let found = self.list.rows().iter().find_map(|row| {
            let key = row.session()?;
            self.list
                .summary(key)
                .filter(|summary| matches(summary))
                .map(|_| (key, matches!(row, Row::Member(_))))
        });
        match found {
            None if !self.list.is_filtered() => {
                // A session inside a folded group: its group opens.
                let Some((key, project, group)) = self
                    .list
                    .summaries()
                    .find(|(_, summary)| matches(summary))
                    .map(|(key, summary)| {
                        (key, summary.project_id, self.list.session_group(summary))
                    })
                else {
                    return false;
                };
                let grouping = self.list.grouping();
                self.list.set_collapsed(group, false);
                self.list.set_collapsed(GroupKey::Projects, false);
                if grouping == Grouping::Overview && group == GroupKey::Project(project) {
                    self.list.set_show_all(project, true);
                }
                self.refresh_rows(cx);
                self.click_session(key, grouping == Grouping::Overview, window, cx);
                if let Some(index) = self.list.selected_index() {
                    self.reveal(index);
                }
                true
            }
            Some((key, in_project)) => {
                self.click_session(key, in_project, window, cx);
                if let Some(index) = self.list.selected_index() {
                    self.reveal(index);
                }
                true
            }
            None => false,
        }
    }

    /// The row of the selected session, if it is shown.
    pub fn selected_row(&self) -> Option<usize> {
        self.list.selected_index()
    }

    /// How many rows the list shows, headings included.
    pub fn row_count(&self) -> usize {
        self.list.rows().len()
    }

    /// The rows wholly inside the list's viewport as of the last frame.
    pub fn visible_rows(&self) -> std::ops::Range<usize> {
        let viewport = self.list_state.viewport_bounds();
        let first = self.list_state.logical_scroll_top().item_ix;
        let mut start = None;
        let mut end = first;
        for index in first..self.list.rows().len() {
            let Some(bounds) = self.list_state.bounds_for_item(index) else {
                break;
            };
            if bounds.top() >= viewport.bottom() {
                break;
            }
            if bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom() {
                start.get_or_insert(index);
                end = index + 1;
            }
        }
        start.unwrap_or(end)..end
    }

    /// Rebuilds the rows and moves the virtual list along with them.
    fn refresh_rows(&mut self, cx: &mut Context<Self>) {
        let diff = self.list.update();
        self.apply_diff(&diff);
        if !diff.is_empty() {
            cx.notify();
        }
        self.ensure_clock(cx);
        self.check_rename(cx);
        self.reselect_returned(cx);
        self.selection_settled(cx);
    }

    fn apply_diff(&mut self, diff: &ListDiff) {
        splice::apply(&self.list_state, diff);
        if !diff.splices.is_empty() {
            self.headings = self
                .list
                .rows()
                .iter()
                .enumerate()
                .filter(|(_, row)| !row.is_session())
                .map(|(index, _)| index)
                .collect();
        }
    }

    // --- Freezing -----------------------------------------------------------

    fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        let step = self.gate.set_hovered(hovered);
        self.apply_freeze(step, cx);
    }

    fn apply_freeze(&mut self, step: FreezeStep, cx: &mut Context<Self>) {
        match step {
            FreezeStep::Freeze => {
                self.release = None;
                self.list.set_frozen(true);
            }
            FreezeStep::ReleaseAfter { token, delay } => {
                self.release = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.gate.release(token) {
                            this.unfreeze(cx);
                        }
                    });
                }));
            }
            FreezeStep::Nothing => {}
        }
    }

    fn unfreeze(&mut self, cx: &mut Context<Self>) {
        self.release = None;
        self.list.set_frozen(false);
        self.refresh_rows(cx);
    }

    // --- The clock of arcs and ages -------------------------------------------

    /// Starts the clock, or a faster one when a session started working
    /// while the clock slept for a minute. It stops by itself with an empty
    /// list.
    fn ensure_clock(&mut self, cx: &mut Context<Self>) {
        let fast = self.any_working() && !cx.reduce_motion();
        if self.clock_running && (self.clock_fast || !fast) {
            return;
        }
        self.clock_running = true;
        self.clock_fast = fast;
        self.clock_generation += 1;
        let generation = self.clock_generation;
        // Detached: it holds the panel weakly and ends with it, or when a
        // newer clock takes over.
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |this, cx| {
                    if this.clock_generation == generation {
                        this.tick(cx)
                    } else {
                        None
                    }
                });
                let Ok(Some(wait)) = next else {
                    break;
                };
                cx.background_executor().timer(wait).await;
            }
        })
        .detach();
    }

    /// One wake of the clock: redraws when an arc on screen moves or ages
    /// went stale, and says when to wake next; `None` ends the clock.
    fn tick(&mut self, cx: &mut Context<Self>) -> Option<Duration> {
        let animate = self.any_working() && !cx.reduce_motion();
        let elapsed = self.clock_start.elapsed();
        if animate {
            let step = session_status::spin_step(elapsed);
            if step != self.spin_step && self.drew_working.get() {
                self.spin_step = step;
                cx.notify();
            }
        } else if self.spin_step != 0 {
            self.spin_step = 0;
            cx.notify();
        }
        if self.drawn_at.elapsed() >= AGE_REFRESH {
            cx.notify();
        }
        self.clock_fast = animate;
        if animate {
            let step = session_status::SPIN_STEP.as_nanos();
            let into = elapsed.as_nanos() % step;
            return Some(Duration::from_nanos((step - into) as u64));
        }
        if self.list.is_empty() {
            self.clock_running = false;
            return None;
        }
        Some(AGE_REFRESH)
    }

    fn any_working(&self) -> bool {
        self.list.rows().iter().any(|row| match row {
            Row::Header { group, marks, .. } => {
                *group == GroupKey::State(StateGroup::Working) || marks.working > 0
            }
            Row::Session(key) | Row::Member(key) => self
                .list
                .summary(*key)
                .is_some_and(|summary| state_group(summary) == StateGroup::Working),
            Row::More { .. } => false,
        })
    }

    // --- Keyboard and pointer -------------------------------------------------

    /// Selects the next session (`Down`).
    pub fn select_next(
        &mut self,
        _: &SelectNextSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        if self.walks_stops() {
            let index = next_stop(self.list.rows(), self.cursor_row());
            self.move_keyboard_cursor(index, cx);
            return;
        }
        let index = match self.heading_cursor.take().and_then(|g| self.heading_row(g)) {
            Some(heading) => next_session(self.list.rows(), Some(heading))
                .inspect(|&index| self.select_row(index)),
            None => self.list.select_next(),
        };
        self.after_move(index, cx);
    }

    /// Selects the previous session (`Up`).
    pub fn select_previous(
        &mut self,
        _: &SelectPreviousSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        if self.walks_stops() {
            // From nothing, up starts at the top as it always did.
            let index = match self.cursor_row() {
                Some(from) => previous_stop(self.list.rows(), Some(from)),
                None => next_stop(self.list.rows(), None),
            };
            self.move_keyboard_cursor(index, cx);
            return;
        }
        let index = match self.heading_cursor.take().and_then(|g| self.heading_row(g)) {
            Some(heading) => previous_session(self.list.rows(), Some(heading))
                .inspect(|&index| self.select_row(index)),
            None => self.list.select_previous(),
        };
        self.after_move(index, cx);
    }

    /// Whether arrows walk the overview's stops (sessions, projects, "more"
    /// rows) rather than sessions only.
    fn walks_stops(&self) -> bool {
        self.list.grouping() == Grouping::Overview && !self.is_searching()
    }

    /// The row under the keyboard cursor: a heading, a "more" row or the
    /// selection.
    fn cursor_row(&self) -> Option<usize> {
        if let Some(group) = self.heading_cursor {
            return self.heading_row(group);
        }
        if let Some(project) = self.more_cursor {
            return self.more_row(project);
        }
        self.list.selected_index()
    }

    fn more_row(&self, project: ProjectId) -> Option<usize> {
        self.list
            .rows()
            .iter()
            .position(|row| matches!(row, Row::More { project: p, .. } if *p == project))
    }

    /// Puts the keyboard cursor on row `index`: a session is selected, a
    /// heading or a "more" row only holds the cursor.
    fn move_keyboard_cursor(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        let Some(index) = index else {
            return;
        };
        match self.list.rows().get(index).copied() {
            Some(Row::Header { group, .. }) => {
                self.heading_cursor = Some(group);
                self.more_cursor = None;
                self.reveal(index);
                cx.notify();
            }
            Some(Row::More { project, .. }) => {
                self.heading_cursor = None;
                self.more_cursor = Some(project);
                self.reveal(index);
                cx.notify();
            }
            Some(Row::Session(_) | Row::Member(_)) => {
                self.heading_cursor = None;
                self.more_cursor = None;
                self.list.select_row(index);
                self.after_move(Some(index), cx);
            }
            None => {}
        }
    }

    /// Lists every quiet session of `project`; the cursor moves to the
    /// first one that was hidden.
    fn show_all(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        let at = self.more_row(project);
        self.list.set_show_all(project, true);
        self.refresh_rows(cx);
        if self.more_cursor == Some(project) {
            self.more_cursor = None;
            self.move_keyboard_cursor(at, cx);
        }
        cx.notify();
    }

    /// The opened projects changed: kept for the next run.
    fn folds_changed(&mut self, cx: &mut Context<Self>) {
        let kept = persist::Kept {
            expanded: self.list.expanded_projects().clone(),
            show_hidden: self.list.show_hidden(),
        };
        if let Some((path, bytes)) = self.keep.changed(&kept) {
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = crate::composer::store::write(&path, &bytes) {
                        tracing::warn!(%error, "cannot save the opened projects");
                    }
                })
                .detach();
        }
    }

    /// The kept opened projects were read.
    fn folds_read(&mut self, bytes: Option<Vec<u8>>, cx: &mut Context<Self>) {
        if let Some(kept) = self.keep.arrived(bytes) {
            self.list.set_expanded_projects(kept.expanded);
            self.list.set_show_hidden(kept.show_hidden);
            self.refresh_rows(cx);
            self.search_data_changed(cx);
            cx.notify();
        }
    }

    /// Selects the first session and shows the top of the list (`Home`).
    pub fn select_first(
        &mut self,
        _: &SelectFirstSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        self.heading_cursor = None;
        let index = next_session(self.list.rows(), None).inspect(|&index| self.select_row(index));
        if index.is_some() {
            // The first heading too, not just the row under it.
            self.list_state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            self.selection_settled(cx);
            cx.notify();
        }
    }

    /// Selects the last session (`End`).
    pub fn select_last(
        &mut self,
        _: &SelectLastSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        self.heading_cursor = None;
        let index =
            previous_session(self.list.rows(), None).inspect(|&index| self.select_row(index));
        self.after_move(index, cx);
    }

    /// Folds the group under the keyboard cursor (`Left`); the cursor moves
    /// to its heading.
    pub fn collapse_group(
        &mut self,
        _: &CollapseGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        // Results have no groups to fold.
        if self.is_searching() {
            return;
        }
        let Some(group) = self.cursor_group() else {
            return;
        };
        self.heading_cursor = Some(group);
        self.more_cursor = None;
        if !self.list.is_collapsed(group) {
            self.list.set_collapsed(group, true);
            self.refresh_rows(cx);
            self.folds_changed(cx);
        }
        if let Some(heading) = self.heading_row(group) {
            self.reveal(heading);
        }
        cx.notify();
    }

    /// Unfolds the group under the keyboard cursor (`Right`).
    pub fn expand_group(&mut self, _: &ExpandGroup, window: &mut Window, cx: &mut Context<Self>) {
        self.take_focus(window, cx);
        if self.is_searching() {
            return;
        }
        let Some(group) = self.cursor_group() else {
            return;
        };
        if self.list.is_collapsed(group) {
            self.list.set_collapsed(group, false);
            self.refresh_rows(cx);
            self.folds_changed(cx);
            cx.notify();
        }
    }

    /// Selects the next session that waits for the user (`Ctrl+Alt+A`).
    pub fn next_waiting(
        &mut self,
        _: &NextWaitingSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        // Waiting sessions are found in the groups, not among results.
        if self.is_searching() {
            self.set_query("", window, cx);
        }
        if let Some(id) = self.list.select_next_waiting() {
            self.heading_cursor = None;
            // The model may have unfolded the group.
            self.refresh_rows(cx);
            let index = self.list.index_of(&id);
            self.after_move(index, cx);
        }
    }

    fn apply_order(&mut self, _: &ApplyOrder, _: &mut Window, cx: &mut Context<Self>) {
        if self.gate.release_now() {
            self.unfreeze(cx);
        }
    }

    /// Keyboard use from anywhere in the window lands in the panel; the
    /// selection shows the focus ring from now on.
    fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.moved_by_keys = true;
        if !self.focus_handle.is_focused(window) {
            self.focus_handle.focus(window, cx);
        }
    }

    fn select_row(&mut self, index: usize) {
        self.more_cursor = None;
        self.list.select_row(index);
    }

    fn after_move(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        if let Some(index) = index {
            self.reveal(index);
            self.selection_settled(cx);
            cx.notify();
        }
    }

    /// Scrolls `index` into view unless it is wholly visible: a row above
    /// goes near the top with the row above it (the sticky heading covers
    /// that one), a row below goes to the bottom. Positions come from the
    /// panel's own row heights ([`reveal`]), not from what the list has
    /// measured, so a row thousands of rows away lands exactly.
    fn reveal(&self, index: usize) {
        let viewport = self.list_state.viewport_bounds();
        let top = self.list_state.logical_scroll_top();
        let is_heading = !self.list.rows().get(index).is_some_and(Row::is_session);
        // Results have no sticky heading over them.
        let flat = self.list.is_filtered();
        let no_sticky = flat || self.list.grouping() == Grouping::Overview;
        let covered = if is_heading || no_sticky {
            px(0.)
        } else {
            self.heading_px
        };
        // The list's bottom edge fades into the footer: a row under the
        // fade is not quite visible.
        let faded = self.session_px * (FADE_PX / f32::from(SESSION_ROW_PX));
        let last = index + 1 >= self.list.rows().len();
        if let Some(bounds) = self.list_state.bounds_for_item(index)
            && bounds.top() >= viewport.top() + covered
            && (bounds.bottom() <= viewport.bottom() - faded
                || last && bounds.bottom() <= viewport.bottom())
        {
            return;
        }
        let place = if no_sticky && index <= top.item_ix {
            reveal::Placement {
                row: index,
                offset: 0.,
            }
        } else if index <= top.item_ix {
            reveal::top_aligned(index)
        } else {
            reveal::bottom_aligned(index, f32::from(viewport.size.height - faded), |row| {
                f32::from(self.row_height(row))
            })
        };
        self.list_state.scroll_to(ListOffset {
            item_ix: place.row,
            offset_in_item: px(place.offset),
        });
    }

    fn row_height(&self, row: usize) -> Pixels {
        let scale = self.session_px / px(f32::from(SESSION_ROW_PX));
        match self.list.rows().get(row) {
            Some(Row::Session(_)) => self.session_px,
            Some(Row::Member(_) | Row::More { .. }) => px(f32::from(MEMBER_ROW_PX)) * scale,
            Some(Row::Header {
                group: GroupKey::Project(_),
                ..
            }) if self.list.grouping() == Grouping::Overview => {
                px(f32::from(PROJECT_ROW_PX)) * scale
            }
            _ => self.heading_px,
        }
    }

    /// The group under the keyboard cursor: a heading, or the selection's.
    fn cursor_group(&self) -> Option<GroupKey> {
        if let Some(group) = self.heading_cursor {
            return Some(group);
        }
        if let Some(project) = self.more_cursor {
            return Some(GroupKey::Project(project));
        }
        let summary = self.list.summary_by_id(self.list.selected()?)?;
        let grouping = self.list.grouping();
        // In the overview a session on top folds its section; one inside a
        // project folds the project.
        let group = self.list.session_group(summary);
        if grouping == Grouping::Overview
            && group != GroupKey::Hidden
            && !self.list.is_selected_in_project()
        {
            return crate::sessions::top_group(summary).or(Some(group));
        }
        Some(group)
    }

    fn heading_row(&self, group: GroupKey) -> Option<usize> {
        self.headings
            .iter()
            .copied()
            .find(|&index| matches!(self.list.rows().get(index), Some(Row::Header { group: g, .. }) if *g == group))
    }

    fn toggle_group(&mut self, group: GroupKey, window: &mut Window, cx: &mut Context<Self>) {
        self.take_focus(window, cx);
        self.moved_by_keys = false;
        let collapsed = self.list.is_collapsed(group);
        self.list.set_collapsed(group, !collapsed);
        self.heading_cursor = Some(group);
        self.more_cursor = None;
        self.refresh_rows(cx);
        self.folds_changed(cx);
        cx.notify();
    }

    /// `Alt+click` on a row: the window opens the session in a pane beside
    /// the others; the selection stays where it is until the window says.
    fn click_beside(&mut self, key: SessionKey, cx: &mut Context<Self>) {
        if let Some(summary) = self.list.summary(key) {
            cx.emit(OpenBesideRequested(summary.id.clone()));
        }
    }

    /// Selects the session of the pane the user works in, without moving
    /// focus into the panel: the split window keeps its selection in step
    /// with the pane in front.
    pub fn follow_pane(&mut self, id: &navak_core::model::SessionId, cx: &mut Context<Self>) {
        if self.list.selected() == Some(id) || self.list.summary_by_id(id).is_none() {
            return;
        }
        self.list.select(Some(id.clone()));
        self.selection_settled(cx);
        if let Some(index) = self.list.selected_index() {
            self.reveal(index);
        }
        cx.notify();
    }

    fn click_session(
        &mut self,
        key: SessionKey,
        in_project: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take_focus(window, cx);
        self.moved_by_keys = false;
        self.heading_cursor = None;
        self.more_cursor = None;
        self.search_clicked(key);
        let id = self.list.summary(key).map(|summary| summary.id.clone());
        self.list.select_in_project(id, in_project);
        self.clicked_open(cx);
        cx.notify();
    }

    /// Whether the keyboard cursor wears the focus ring: focus is in the
    /// panel and the cursor got there by keys.
    fn ring_shown(&self) -> bool {
        ring_shown(self.panel_focused, self.moved_by_keys)
    }

    // --- Drawing --------------------------------------------------------------

    fn heading_label(&self, group: GroupKey) -> (HeadingKind, SharedString) {
        let s = &self.strings.sidebar;
        if self.list.grouping() == Grouping::Overview
            && let GroupKey::State(state) = group
        {
            let urgent = state == StateGroup::Waiting;
            let label = if urgent {
                s.group_attention
            } else {
                s.group_running
            };
            return (HeadingKind::Section { urgent }, label.into());
        }
        match group {
            GroupKey::Projects => (
                HeadingKind::Section { urgent: false },
                s.group_projects.into(),
            ),
            GroupKey::Hidden => (
                HeadingKind::Section { urgent: false },
                s.group_hidden.into(),
            ),
            GroupKey::State(state) => {
                let (status, label) = match state {
                    StateGroup::Waiting => (SessionStatus::Waiting, self.strings.group_waiting),
                    StateGroup::Working => (SessionStatus::Working, self.strings.group_working),
                    StateGroup::Failed => (SessionStatus::Error, self.strings.group_failed),
                    StateGroup::Resting => (SessionStatus::Sleeping, self.strings.group_resting),
                };
                (HeadingKind::State(status), label.into())
            }
            GroupKey::Project(project) => (HeadingKind::Project, self.project_name(project)),
        }
    }

    /// The session's working directory, once its stored record arrives.
    pub fn folder_of(&self, id: &SessionId) -> Option<&str> {
        self.session_folders.get(id)
    }

    /// Updates the path only for a session still open in the window.
    pub(crate) fn read_session_folder(
        &mut self,
        layout: &crate::split::layout::Layout,
        session: &Session,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self
            .session_folders
            .record(layout, &session.id, &session.cwd);
        if changed {
            cx.notify();
        }
        changed
    }

    /// Project folders for a new session, search or schedule, by freshness
    /// and with the same hidden-folder switch as the sidebar.
    pub fn project_folders(&self) -> Vec<(String, String)> {
        self.list
            .picker_projects(&self.project_order)
            .into_iter()
            .filter_map(|id| {
                let path = self.project_paths.get(&id)?.clone();
                Some((path, self.project_name(id).to_string()))
            })
            .collect()
    }

    /// The name of a project, or the placeholder before the engine named it.
    pub fn project_name(&self, project: ProjectId) -> SharedString {
        self.projects
            .get(&project)
            .cloned()
            .unwrap_or_else(|| self.strings.project_unknown.into())
    }

    fn heading(
        &self,
        group: GroupKey,
        count: usize,
        collapsed: bool,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> GroupHeading {
        let (kind, label) = self.heading_label(group);
        let focused = self.heading_cursor == Some(group) && self.ring_shown();
        let view = cx.entity();
        GroupHeading::new((id, heading_id(group)), kind, label, count)
            .collapsed(collapsed)
            .focused(focused)
            .on_click(move |window, cx| {
                view.update(cx, |this, cx| this.toggle_group(group, window, cx));
            })
    }

    /// The heading of an overview's project.
    fn project_heading(
        &self,
        project: ProjectId,
        count: usize,
        collapsed: bool,
        marks: crate::sessions::Marks,
        cx: &mut Context<Self>,
    ) -> ProjectHeading {
        let group = GroupKey::Project(project);
        let focused = self.heading_cursor == Some(group) && self.ring_shown();
        let s = &self.strings.sidebar;
        let tips = [
            s.sign_waiting
                .replace("{n}", &marks.waiting.to_string())
                .into(),
            s.sign_failed.into(),
            s.sign_working
                .replace("{n}", &marks.working.to_string())
                .into(),
        ];
        let view = cx.entity();
        ProjectHeading::new(
            ("project", heading_id(group)),
            project.0,
            self.project_name(project),
            count,
        )
        .collapsed(collapsed)
        .focused(focused)
        .marks(marks, tips)
        .spin(Spin::Step(self.spin_step))
        .on_click(move |window, cx| {
            view.update(cx, |this, cx| this.toggle_group(group, window, cx));
        })
    }

    fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.list.rows().get(index).copied() else {
            return div().into_any_element();
        };
        let overview = self.list.grouping() == Grouping::Overview;
        let element = match row {
            Row::Header {
                group: GroupKey::Project(project),
                count,
                collapsed,
                marks,
            } if overview => {
                if collapsed && marks.working > 0 {
                    self.drew_working.set(true);
                }
                self.project_heading(project, count, collapsed, marks, cx)
                    .into_any_element()
            }
            Row::Header {
                group,
                count,
                collapsed,
                ..
            } => self
                .heading(group, count, collapsed, "group", cx)
                .into_any_element(),
            Row::Session(key) => match self.list.summary(key) {
                Some(summary) => self
                    .session_row(key, index, summary, window, cx)
                    .into_any_element(),
                None => div().into_any_element(),
            },
            Row::Member(key) => match self.list.summary(key) {
                Some(summary) => self.member_row(key, index, summary, cx).into_any_element(),
                None => div().into_any_element(),
            },
            Row::More { project, hidden } => {
                let focused = self.more_cursor == Some(project) && self.ring_shown();
                let view = cx.entity();
                MoreRow::new(
                    ("more", heading_id(GroupKey::Project(project))),
                    self.strings
                        .sidebar
                        .more
                        .replace("{n}", &hidden.to_string()),
                )
                .focused(focused)
                .on_click(move |_, cx| {
                    view.update(cx, |this, cx| this.show_all(project, cx));
                })
                .into_any_element()
            }
        };
        div().px(lp(8.)).child(element).into_any_element()
    }

    /// A session inside an opened project.
    fn member_row(
        &self,
        key: SessionKey,
        index: usize,
        summary: &SessionSummary,
        cx: &mut Context<Self>,
    ) -> MemberRow {
        let state = row_state(summary);
        if state == row::RowState::Working {
            self.drew_working.set(true);
        }
        let selected = self.list.selected_index() == Some(index);
        let focused = selected
            && self.heading_cursor.is_none()
            && self.more_cursor.is_none()
            && self.ring_shown();
        let view = cx.entity();
        let menu_view = view.clone();
        let row = MemberRow::new(("member", key_id(key)), state, summary.title.clone())
            .time(
                age::age(self.now_ms, summary.last_activity_at, self.strings),
                state.label(self.strings),
            )
            .pinned(summary.pinned)
            .selected(selected)
            .focused(focused)
            .spin(Spin::Step(self.spin_step));
        let row = match self
            .rename
            .as_ref()
            .filter(|rename| rename.key == key && self.list.is_selected_in_project())
        {
            Some(rename) => row.editor(self.rename_field(rename, cx)),
            None => row,
        };
        row.on_click(move |window, cx| {
            if window.modifiers().alt {
                view.update(cx, |this, cx| this.click_beside(key, cx));
            } else {
                view.update(cx, |this, cx| this.click_session(key, true, window, cx));
            }
        })
        .on_menu(move |at, window, cx| {
            menu_view.update(cx, |this, cx| this.row_menu_requested(key, at, window, cx));
        })
    }

    fn session_row(
        &self,
        key: SessionKey,
        index: usize,
        summary: &SessionSummary,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> SessionRow {
        let status = match state_group(summary) {
            StateGroup::Waiting => SessionStatus::Waiting,
            StateGroup::Working => SessionStatus::Working,
            StateGroup::Failed => SessionStatus::Error,
            StateGroup::Resting => SessionStatus::Sleeping,
        };
        if status == SessionStatus::Working {
            self.drew_working.set(true);
        }
        let state = row_state(summary);
        // Of a session listed twice, only the row the user picked.
        let selected = self.list.selected_index() == Some(index);
        let project = self.project_name(summary.project_id);
        // Matched characters only for the rows being drawn: the background
        // search scored every session without them.
        let marks = self.search.query.as_ref().map(|query| {
            search_marks::with_matcher(|matcher| {
                search_marks::highlights(query, &summary.title, &project, matcher)
            })
        });
        let focused = if self.is_searching() {
            self.is_search_cursor(key) && self.search_focused(window, cx)
                || selected && self.ring_shown()
        } else {
            selected
                && self.heading_cursor.is_none()
                && self.more_cursor.is_none()
                && self.ring_shown()
        };
        let view = cx.entity();
        let menu_view = view.clone();
        let row = SessionRow::new(("session", key_id(key)), status, summary.title.clone())
            .state(state, state.label(self.strings));
        let row = match marks {
            Some(marks) => row.matches(marks.title, marks.project),
            None => row,
        };
        let row = match self
            .rename
            .as_ref()
            .filter(|rename| rename.key == key && !self.list.is_selected_in_project())
        {
            Some(rename) => row
                .editor(self.rename_field(rename, cx))
                .note(rename.error.clone()),
            None => row,
        };
        let age = age::age(self.now_ms, summary.last_activity_at, self.strings);
        // Without a last line a busy row says how long ago it was active,
        // rather than leave its third line empty; a quiet row shows the
        // age on top already.
        let masker = crate::secrets::Redaction::feed_masker(cx, self.strings.secrets.lang);
        let preview = row_line(self.strings, summary, &masker).or_else(|| {
            (state != row::RowState::Quiet).then(|| SharedString::from(age.to_string()))
        });
        row.project(project)
            .project_index(summary.project_id.0)
            .agent(summary.agent)
            .preview(preview)
            .time(age)
            .pinned(summary.pinned)
            .worktree(
                self.worktrees.contains(&summary.id),
                self.strings.changes.worktree_mark,
            )
            .selected(selected)
            .focused(focused)
            .spin(Spin::Step(self.spin_step))
            .on_click(move |window, cx| {
                if window.modifiers().alt {
                    // `Alt+click` opens the session beside the others.
                    view.update(cx, |this, cx| this.click_beside(key, cx));
                } else {
                    view.update(cx, |this, cx| this.click_session(key, false, window, cx));
                }
            })
            .on_menu(move |at, window, cx| {
                menu_view.update(cx, |this, cx| this.row_menu_requested(key, at, window, cx));
            })
    }

    /// The heading of the group the top row belongs to, pushed up by the
    /// next heading as it arrives.
    fn sticky_heading(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        // The overview's sections are short and its projects head
        // themselves: no heading stays on top.
        if self.list.grouping() == Grouping::Overview {
            return None;
        }
        let top = self.list_state.logical_scroll_top();
        let position = self.headings.partition_point(|&index| index <= top.item_ix);
        let heading = *self.headings.get(position.checked_sub(1)?)?;
        if heading == top.item_ix && top.offset_in_item <= px(0.) {
            // The real heading is fully in place.
            return None;
        }
        let Some(Row::Header {
            group,
            count,
            collapsed,
            ..
        }) = self.list.rows().get(heading).copied()
        else {
            return None;
        };
        let height = px_rems(GROUP_HEADING_PX).to_pixels(window.rem_size());
        let mut shift = px(0.);
        if let Some(&next) = self.headings.get(position)
            && let Some(bounds) = self.list_state.bounds_for_item(next)
        {
            let gap = bounds.top() - self.list_state.viewport_bounds().top();
            if gap < height {
                shift = gap - height;
            }
        }
        Some(
            div()
                .absolute()
                .top(shift)
                .left_0()
                .right_0()
                .px(lp(8.))
                .bg(Tone::of(cx).side)
                .child(self.heading(group, count, collapsed, "sticky-group", cx))
                .into_any_element(),
        )
    }

    fn placeholder(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = *cx.tokens();
        v_flex()
            .px(t.space.sm)
            .pt(t.space.xs)
            .gap(t.space.xxs)
            .children((0..PLACEHOLDERS).map(PlaceholderRow::new))
            .into_any_element()
    }

    fn message(
        &self,
        title: &'static str,
        hint: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = *cx.tokens();
        v_flex()
            .px(t.space.lg)
            .pt(t.space.xl)
            .gap(t.space.xs)
            .child(
                div()
                    .text_role(t.font.strong)
                    .text_color(t.text.secondary)
                    .child(title),
            )
            .child(
                div()
                    .text_role(t.font.caption)
                    .text_color(t.text.tertiary)
                    .child(hint),
            )
            .into_any_element()
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tone = Tone::of(cx);
        self.now_ms = now_ms();
        self.drawn_at = Instant::now();
        self.panel_focused = self.focus_handle.is_focused(window);
        self.panel_px = row::panel_px(f32::from(window.viewport_size().width));
        let rem = window.rem_size();
        self.heading_px = px_rems(GROUP_HEADING_PX).to_pixels(rem);
        self.session_px = px_rems(SESSION_ROW_PX).to_pixels(rem);
        self.drew_working.set(false);

        let body = if self.search_found_nothing() {
            self.message(
                self.strings.search_empty,
                self.strings.search_empty_hint,
                cx,
            )
        } else if !self.list.rows().is_empty() {
            let sticky = self.sticky_heading(window, cx);
            div()
                .id("session-list")
                .relative()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(list(self.list_state.clone(), cx.processor(Self::render_row)).size_full())
                .children(sticky)
                // The list scrolls on; its cut edge fades into the footer.
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(lp(FADE_PX))
                        .bg(gpui_kit::linear_gradient(
                            0.,
                            gpui_kit::linear_color_stop(tone.side, 0.),
                            gpui_kit::linear_color_stop(tone.side.alpha(0.), 1.),
                        )),
                )
                .vertical_scrollbar(&self.list_state)
                .into_any_element()
        } else if !self.loaded && self.engine_down {
            self.message(
                self.strings.sessions_unavailable,
                self.strings.sessions_unavailable_hint,
                cx,
            )
        } else if !self.loaded {
            self.placeholder(cx)
        } else if self.list.view() == View::Archived {
            self.message(
                self.strings.archive_empty,
                self.strings.archive_empty_hint,
                cx,
            )
        } else {
            self.message(
                self.strings.sessions_empty,
                self.strings.sessions_empty_hint,
                cx,
            )
        };

        v_flex()
            .id("session-sidebar")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::collapse_group))
            .on_action(cx.listener(Self::expand_group))
            .on_action(cx.listener(Self::next_waiting))
            .on_action(cx.listener(Self::apply_order))
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::toggle_pin))
            .on_action(cx.listener(Self::toggle_archive))
            .on_action(cx.listener(Self::rename_session))
            .on_action(cx.listener(Self::open_session))
            .on_action(cx.listener(Self::mark_session_read))
            .on_action(cx.listener(Self::undo_archive))
            .on_action(cx.listener(Self::toggle_grouping))
            .on_action(cx.listener(Self::toggle_archive_view))
            .on_action(cx.listener(Self::toggle_hidden_folders))
            .on_action(cx.listener(Self::open_session_menu))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.set_hovered(*hovered, cx)))
            .w(px_rems(self.panel_px))
            .h_full()
            .flex_shrink_0()
            .bg(tone.side)
            .border_r_1()
            .border_color(tone.line)
            .text_color(tone.text)
            .child(self.search_field(window, cx))
            .children(self.archive_bar(cx))
            .children(self.search_count(cx))
            .child(body)
            .child(self.footer(cx))
            .children(self.menu_layer())
    }
}

/// The element id number of a group's heading: stable across reorderings.
fn heading_id(group: GroupKey) -> u64 {
    match group {
        GroupKey::State(state) => state as u64,
        // Project ids are positive row ids; keep them clear of the four states.
        GroupKey::Project(project) => 16 + project.0.unsigned_abs(),
        GroupKey::Projects => 8,
        GroupKey::Hidden => 9,
    }
}

fn key_id(key: SessionKey) -> u64 {
    u64::from(key.0)
}

/// Whether the keyboard cursor wears the focus ring: only with focus in the
/// panel and after a key moved it. A click selects with the fill alone.
fn ring_shown(panel_focused: bool, moved_by_keys: bool) -> bool {
    panel_focused && moved_by_keys
}

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

/// The second line of a row: what the agent waits for while it asks the
/// user for a permission or an answer, otherwise the session's own line
/// (the start of the agent's last answer), its secrets masked by `masker`.
pub fn row_line(
    strings: &'static Strings,
    summary: &SessionSummary,
    masker: &crate::secrets::Masker,
) -> Option<SharedString> {
    use navak_core::model::AttentionReason;
    match summary
        .attention
        .as_ref()
        .map(|attention| &attention.reason)
    {
        Some(AttentionReason::Permission) => Some(strings.requests.row_permission.into()),
        Some(AttentionReason::Question) => Some(strings.requests.row_question.into()),
        _ => {
            let line = summary.preview.as_deref()?;
            // The engine's own reasons come in English: shown in the
            // window's language; the CLI's words stay as they came.
            match failure::localized(&strings.sidebar, summary.state, line) {
                Some(localized) => Some(localized.into()),
                None => Some(masker.mask_owned(line.to_owned()).into()),
            }
        }
    }
}

#[cfg(test)]
mod ring_tests {
    use super::ring_shown;

    #[test]
    fn the_focus_ring_follows_keys_not_clicks() {
        assert!(ring_shown(true, true));
        assert!(!ring_shown(true, false), "a click shows the fill alone");
        assert!(!ring_shown(false, true), "focus elsewhere");
    }
}

#[cfg(test)]
mod folder_tests {
    use super::{SessionFolders, SessionId};
    use crate::split::layout::Layout;

    #[test]
    fn two_worktrees_keep_their_own_cwd_and_a_late_reply_cannot_replace_it() {
        let root = SessionId("main".to_owned());
        let tree = SessionId("feature".to_owned());
        let cwd = r"C:\repo\.claude\worktrees\feature";
        let mut layout = Layout::new();
        layout.open(root.clone());
        layout.open_beside(tree.clone());
        let mut folders = SessionFolders::default();

        assert!(folders.record(&layout, &root, r"C:\repo"));
        assert_eq!(folders.get(&tree), None);
        assert!(folders.record(&layout, &tree, cwd));
        assert_eq!(folders.get(&root), Some(r"C:\repo"));
        assert_eq!(folders.get(&tree), Some(cwd));

        assert!(layout.close(0).is_some());
        assert!(!folders.record(&layout, &root, r"C:\repo"));
        assert_eq!(folders.get(&root), None);
        assert_eq!(folders.get(&tree), Some(cwd));
    }
}

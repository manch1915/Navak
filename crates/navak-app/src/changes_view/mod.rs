//! The changes panel as GPUI draws it, beside the feed: the diff of the
//! session in front by files and hunks, the git tab, and the removal of a
//! worktree. The models are [`crate::changes::Changes`] and
//! [`crate::changes::worktrees::Worktrees`]; this view turns keys and
//! clicks into their calls and passes what they ask of the engine out as
//! [`ChangesCommand`]s, which the window hands to the bridge.
//!
//! The component library's `Diff` is a read-only patch display: it has no
//! cursor over hunks, no actions keyed to the engine's hunk numbers and no
//! comment rows, so the diff is drawn here as a virtual list of rows of one
//! height ([`render`]).
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Alt+D` shows the changes, `Ctrl+Alt+C` the
//! git tab; in the diff `↑↓` lines, `Alt+↑↓` files, `N`/`P` hunks, `A`
//! accept, `Shift+A` accept the file, `X` and `Shift+X` reject (twice),
//! `C` comment, `Delete` remove a comment, `Ctrl+Enter` send the
//! comments, `S` working tree or index, `R` read again, `Tab` the other
//! tab, `Esc` close. `X` is read by the key handler, not bound: a binding
//! would turn a held key's repeats into fresh presses.

pub mod probe;
pub mod render;

use std::time::Instant;

use gpui_kit::component::input::{Escape, InputEvent, InputState, TextareaState};
use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    KeyBinding, KeyDownEvent, Render, Subscription, UniformListScrollHandle, Window,
};
use navak_core::model::SessionId;

use crate::changes::worktrees::{Press, Worktrees};
use crate::changes::{Changes, Scope, Tab};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::sidebar::WINDOW_CONTEXT;

gpui_kit::actions!(
    changes,
    [
        /// Shows the changes of the session in front, or closes the panel.
        ShowChanges,
        /// Shows the git tab, or closes the panel.
        ShowGitPanel,
        /// Removes the worktree of the session in front, after a report.
        RemoveWorktree,
        /// The next row of the diff.
        ChangesNext,
        /// The previous row.
        ChangesPrevious,
        /// A page down.
        ChangesPageDown,
        /// A page up.
        ChangesPageUp,
        /// The next file.
        ChangesNextFile,
        /// The previous file.
        ChangesPreviousFile,
        /// The next hunk.
        ChangesNextHunk,
        /// The previous hunk.
        ChangesPreviousHunk,
        /// Accepts the hunk under the cursor.
        AcceptHunk,
        /// Accepts the whole file.
        AcceptFile,
        /// Comments on the line under the cursor.
        CommentLine,
        /// Removes the comment under the cursor.
        RemoveComment,
        /// Sends the comments to the agent as one message.
        SendComments,
        /// The working tree or the index.
        ToggleIndex,
        /// Reads the changes again.
        ReloadChanges,
        /// The other tab.
        OtherTab,
        /// Closes the panel and gives focus back.
        CloseChanges,
        /// The next branch.
        BranchNext,
        /// The previous branch.
        BranchPrevious,
        /// Switches to the branch under the cursor.
        SwitchBranch,
        /// Focus to the new branch's name.
        NewBranch,
        /// Focus to the commit message.
        FocusMessage,
        /// Closes the removal.
        CancelRemoval,
        /// Reads the pull request of the session's branch.
        GhViewPr,
        /// Puts a new pull request in the outbox.
        GhCreatePr,
        /// Puts a push of the branch in the outbox.
        GhPush,
    ]
);

/// Key context of the whole panel.
pub const PANEL_CONTEXT: &str = "ChangesPanel";
/// Key context of the diff list while it holds focus.
pub const DIFF_CONTEXT: &str = "ChangesDiff";
/// Key context of the branch list while it holds focus.
pub const GIT_CONTEXT: &str = "GitBranches";
/// Key context of the removal's report.
pub const REMOVAL_CONTEXT: &str = "WorktreeRemoval";

/// The keys that reject (read by the key handler, see the module
/// documentation): the hunk, with `Shift` the file.
pub const REJECT_KEY: &str = "x";

/// Rows a page moves.
const PAGE_ROWS: usize = 20;

/// Every binding of the panel.
pub fn bindings() -> Vec<KeyBinding> {
    let window = Some(WINDOW_CONTEXT);
    let diff = Some(DIFF_CONTEXT);
    let git = Some(GIT_CONTEXT);
    let removal = Some(REMOVAL_CONTEXT);
    vec![
        KeyBinding::new("ctrl-alt-d", ShowChanges, window),
        KeyBinding::new("ctrl-alt-c", ShowGitPanel, window),
        KeyBinding::new("down", ChangesNext, diff),
        KeyBinding::new("up", ChangesPrevious, diff),
        KeyBinding::new("pagedown", ChangesPageDown, diff),
        KeyBinding::new("pageup", ChangesPageUp, diff),
        KeyBinding::new("alt-down", ChangesNextFile, diff),
        KeyBinding::new("alt-up", ChangesPreviousFile, diff),
        KeyBinding::new("n", ChangesNextHunk, diff),
        KeyBinding::new("p", ChangesPreviousHunk, diff),
        KeyBinding::new("a", AcceptHunk, diff),
        KeyBinding::new("shift-a", AcceptFile, diff),
        KeyBinding::new("c", CommentLine, diff),
        KeyBinding::new("delete", RemoveComment, diff),
        KeyBinding::new("ctrl-enter", SendComments, diff),
        KeyBinding::new("s", ToggleIndex, diff),
        KeyBinding::new("r", ReloadChanges, diff),
        KeyBinding::new("tab", OtherTab, diff),
        KeyBinding::new("escape", CloseChanges, diff),
        KeyBinding::new("down", BranchNext, git),
        KeyBinding::new("up", BranchPrevious, git),
        KeyBinding::new("enter", SwitchBranch, git),
        KeyBinding::new("b", NewBranch, git),
        KeyBinding::new("m", FocusMessage, git),
        KeyBinding::new("r", ReloadChanges, git),
        KeyBinding::new("tab", OtherTab, git),
        KeyBinding::new("escape", CloseChanges, git),
        KeyBinding::new("v", GhViewPr, git),
        KeyBinding::new("p", GhCreatePr, git),
        KeyBinding::new("u", GhPush, git),
        // The removal's button is pressed by the key handler (`Enter`),
        // which sees a held key.
        KeyBinding::new("escape", CancelRemoval, removal),
    ]
    .into_iter()
    .chain(crate::review::view::bindings())
    .collect()
}

/// Registers the panel's keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The panel's window-wide keys on `element`, the window's root.
pub fn window_keys(view: &Entity<ChangesView>, element: Div) -> Div {
    let changes = view.clone();
    let git = view.clone();
    let remove = view.clone();
    let check = view.clone();
    let cancel_check = view.clone();
    let gh_view = view.clone();
    let gh_create = view.clone();
    let gh_push = view.clone();
    element
        .on_action(move |_: &GhViewPr, window, cx| {
            gh_view.update(cx, |this, cx| this.gh_view(window, cx));
        })
        .on_action(move |_: &GhCreatePr, window, cx| {
            gh_create.update(cx, |this, cx| this.gh_create(window, cx));
        })
        .on_action(move |_: &GhPush, window, cx| {
            gh_push.update(cx, |this, cx| this.gh_push(window, cx));
        })
        .on_action(move |_: &ShowChanges, window, cx| {
            changes.update(cx, |this, cx| this.press_tab(Tab::Diff, window, cx));
        })
        .on_action(move |_: &ShowGitPanel, window, cx| {
            git.update(cx, |this, cx| this.press_tab(Tab::Git, window, cx));
        })
        .on_action(move |_: &RemoveWorktree, window, cx| {
            remove.update(cx, |this, cx| this.start_removal(window, cx));
        })
        .on_action(
            move |_: &crate::review::view::CheckWithTwoAgents, window, cx| {
                check.update(cx, |this, cx| this.check_with_two_agents(window, cx));
            },
        )
        .on_action(move |_: &crate::review::view::CancelCheck, _, cx| {
            cancel_check.update(cx, |this, cx| this.cancel_check(cx));
        })
}

/// A call for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct ChangesCommand(pub PanelRequest);

impl EventEmitter<ChangesCommand> for ChangesView {}

/// The worktree list changed: the window marks the session rows and the
/// feed's header again.
#[derive(Clone, Copy, Debug)]
pub struct WorktreesChanged;

impl EventEmitter<WorktreesChanged> for ChangesView {}

/// The panel. See the module documentation.
pub struct ChangesView {
    pub(crate) strings: &'static Strings,
    pub(crate) model: Changes,
    pub(crate) worktrees: Worktrees,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) list_focus: FocusHandle,
    pub(crate) git_focus: FocusHandle,
    pub(crate) removal_focus: FocusHandle,
    pub(crate) comment: Entity<InputState>,
    pub(crate) message: Entity<TextareaState>,
    pub(crate) branch_name: Entity<InputState>,
    pub(crate) rows_scroll: UniformListScrollHandle,
    pub(crate) files_scroll: UniformListScrollHandle,
    pub(crate) status_scroll: UniformListScrollHandle,
    pub(crate) branches_scroll: UniformListScrollHandle,
    /// The check by two agents, drawn in place of the diff.
    pub(crate) review: crate::review::Review,
    /// The GitHub row of the git tab.
    pub(crate) gh: crate::changes::gh::GhRow,
    pub(crate) review_focus: FocusHandle,
    pub(crate) findings_scroll: UniformListScrollHandle,
    return_focus: Option<FocusHandle>,
    focus_watch: Vec<Subscription>,
    _inputs: Vec<Subscription>,
    pub(crate) probe: Option<probe::ChangesProbe>,
}

impl ChangesView {
    /// A closed panel.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let s = &strings.changes;
        let comment = cx.new(|cx| InputState::new(window, cx).placeholder(s.comment_placeholder));
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .submit_on_enter(true)
                .placeholder(s.message_placeholder)
        });
        let branch_name =
            cx.new(|cx| InputState::new(window, cx).placeholder(s.new_branch_placeholder));
        let inputs = vec![
            cx.subscribe_in(&comment, window, Self::on_comment),
            cx.subscribe_in(&message, window, Self::on_message),
            cx.subscribe_in(&branch_name, window, Self::on_branch_name),
        ];
        Self {
            strings,
            model: Changes::new(),
            worktrees: Worktrees::new(),
            focus_handle: cx.focus_handle(),
            list_focus: cx.focus_handle(),
            git_focus: cx.focus_handle(),
            removal_focus: cx.focus_handle(),
            comment,
            message,
            branch_name,
            rows_scroll: UniformListScrollHandle::new(),
            files_scroll: UniformListScrollHandle::new(),
            status_scroll: UniformListScrollHandle::new(),
            branches_scroll: UniformListScrollHandle::new(),
            review: crate::review::Review::new(),
            gh: crate::changes::gh::GhRow::new(),
            review_focus: cx.focus_handle(),
            findings_scroll: UniformListScrollHandle::new(),
            return_focus: None,
            focus_watch: Vec::new(),
            _inputs: inputs,
            probe: None,
        }
    }

    /// Arms the check (`--changes-act=…`): it starts once a session shows.
    pub fn arm(&mut self, probe: Option<probe::ChangesProbe>) {
        self.probe = probe;
    }

    /// The diff and git model.
    pub fn model(&self) -> &Changes {
        &self.model
    }

    /// The worktrees.
    pub fn worktrees(&self) -> &Worktrees {
        &self.worktrees
    }

    /// Whether the panel or its parts hold focus.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    /// The panel's focus, where `F6` and the palette put it.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// Whether an answer is this panel's.
    pub fn owns(request: RequestId) -> bool {
        crate::review::Review::owns(request)
            || Changes::owns(request)
            || Worktrees::owns(request)
            || crate::changes::gh::GhRow::owns(request)
    }

    /// Whether the window should hand `event` over: a check's progress.
    pub fn wants(event: &navak_ipc::Event) -> bool {
        crate::review::Review::wants(event)
    }

    /// An event [`Self::wants`].
    pub fn on_event(&mut self, event: &navak_ipc::Event, cx: &mut Context<Self>) {
        let asks = self.review.on_event(event);
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// The check by two agents.
    pub fn review(&self) -> &crate::review::Review {
        &self.review
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            cx.emit(ChangesCommand(ask));
        }
    }

    /// Focus leaving the panel, or the window going to the back, drops an
    /// armed reject or force; hooked at the first showing, which has the
    /// window.
    fn watch_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_watch.is_empty() {
            return;
        }
        self.focus_watch = vec![
            cx.on_focus_out(&self.focus_handle, window, |this, _, _, cx| {
                this.disarm(cx);
            }),
            cx.on_focus_out(&self.list_focus, window, |this, _, _, cx| {
                this.disarm(cx);
            }),
            cx.on_focus_out(&self.removal_focus, window, |this, _, _, cx| {
                this.disarm(cx);
            }),
            cx.on_focus_out(&self.review_focus, window, |this, _, _, cx| {
                this.disarm(cx);
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.disarm(cx);
                }
            }),
        ];
    }

    fn disarm(&mut self, cx: &mut Context<Self>) {
        self.model.focus_left();
        self.worktrees.focus_left();
        self.review.focus_left();
        cx.notify();
    }

    // --- From the window -------------------------------------------------------

    /// The link to the engine is up: the worktree list is read.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        let ask = self.worktrees.refresh();
        self.emit_all(ask, cx);
        let asks = self.review.on_connected();
        self.emit_all(asks, cx);
        if self.model.is_open() {
            let asks = self.model.reload();
            self.emit_all(asks, cx);
        }
    }

    /// A session was created or its worktree may have changed: the list is
    /// read again.
    pub fn refresh_worktrees(&mut self, cx: &mut Context<Self>) {
        let ask = self.worktrees.refresh();
        self.emit_all(ask, cx);
    }

    /// The pane in front shows `session` now.
    pub fn follow(&mut self, session: Option<SessionId>, cx: &mut Context<Self>) {
        let checks = self.review.follow(session.clone());
        self.emit_all(checks, cx);
        self.gh.follow(session.clone());
        let asks = self.model.follow(session);
        if !asks.is_empty() {
            self.emit_all(asks, cx);
            self.rows_scroll
                .scroll_to_item(0, gpui_kit::ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        if crate::review::Review::owns(request) {
            let asks = self.review.on_answer(request, outcome);
            self.emit_all(asks, cx);
        } else if crate::changes::gh::GhRow::owns(request) {
            self.gh.on_answer(request, outcome);
        } else if Worktrees::owns(request) {
            let listed = matches!(outcome, Ok(PanelReply::Worktrees(_)));
            let ask = self.worktrees.on_answer(request, outcome);
            self.emit_all(ask, cx);
            if listed {
                cx.emit(WorktreesChanged);
            }
        } else {
            let asks = self.model.on_answer(request, outcome);
            self.emit_all(asks, cx);
            self.keep_cursor_in_view();
        }
        cx.notify();
    }

    // --- Showing ---------------------------------------------------------------

    /// The key of `tab`: shows it, or closes the panel when it shows.
    pub fn press_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.is_open() && self.model.tab() == tab {
            self.close(window, cx);
        } else {
            self.show(tab, window, cx);
        }
    }

    /// Shows `tab` with focus in it.
    pub fn show(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_focus(window, cx);
        // A tab key brings the diff or git back in place of the check.
        self.review.close();
        if !self.focus_handle.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
        }
        let asks = if self.model.is_open() {
            self.model.set_tab(tab)
        } else {
            let session = self.model.session().cloned();
            self.model.show(session, tab)
        };
        self.emit_all(asks, cx);
        self.focus_tab(window, cx);
        cx.notify();
    }

    pub(crate) fn focus_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = match self.model.tab() {
            Tab::Diff => self.list_focus.clone(),
            Tab::Git => self.git_focus.clone(),
        };
        window.focus(&handle, cx);
    }

    /// Closes the panel; focus goes back where it was.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.hide();
        self.worktrees.close_removal();
        self.review.close();
        let back = self.return_focus.take();
        if self.focus_handle.contains_focused(window, cx)
            && let Some(back) = back
        {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    fn other_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = match self.model.tab() {
            Tab::Diff => Tab::Git,
            Tab::Git => Tab::Diff,
        };
        self.show(tab, window, cx);
    }

    // --- The diff ----------------------------------------------------------------

    pub(crate) fn keep_cursor_in_view(&mut self) {
        self.rows_scroll
            .scroll_to_item(self.model.cursor(), gpui_kit::ScrollStrategy::Center);
        self.files_scroll
            .scroll_to_item(self.model.file_index(), gpui_kit::ScrollStrategy::Center);
        self.branches_scroll
            .scroll_to_item(self.model.branch_cursor(), gpui_kit::ScrollStrategy::Center);
    }

    fn moved(&mut self, cx: &mut Context<Self>) {
        self.keep_cursor_in_view();
        cx.notify();
    }

    /// Puts file `index` in front (a click).
    pub(crate) fn select_file(&mut self, index: usize, cx: &mut Context<Self>) {
        self.model.select_file(index);
        self.moved(cx);
    }

    /// Puts the cursor on `row` (a click).
    pub(crate) fn select_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.model.move_to(row);
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    /// Accepts the hunk or the file.
    pub(crate) fn accept(&mut self, scope: Scope, cx: &mut Context<Self>) {
        let ask = self.model.accept(scope);
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// Rejects the hunk or the file: the first press arms, the second
    /// rejects. `held` says the key repeats.
    pub(crate) fn reject(&mut self, scope: Scope, held: bool, cx: &mut Context<Self>) {
        let ask = self.model.reject(scope, held, Instant::now());
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn on_diff_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = &keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        if keystroke.key.eq_ignore_ascii_case(REJECT_KEY) {
            cx.stop_propagation();
            let scope = if modifiers.shift {
                Scope::File
            } else {
                Scope::Hunk
            };
            self.reject(scope, event.is_held, cx);
        }
    }

    /// Starts a comment on the line under the cursor, or in `row` (its
    /// `+`); focus goes to the comment's field.
    pub(crate) fn comment_line(
        &mut self,
        row: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let started = match row {
            Some(row) => self.model.start_comment_at(row),
            None => self.model.start_comment(),
        };
        if started {
            self.comment.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
            self.keep_cursor_in_view();
        }
        cx.notify();
    }

    fn on_comment(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let InputEvent::PressEnter { secondary, .. } = event else {
            return;
        };
        let text = self.comment.read(cx).value().to_string();
        self.model.add_comment(&text);
        if self.model.composing().is_none() {
            self.comment
                .update(cx, |input, cx| input.set_value("", window, cx));
            window.focus(&self.list_focus, cx);
        }
        if *secondary {
            self.send_comments(cx);
        }
        cx.notify();
    }

    fn cancel_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.cancel_comment();
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    /// Sends the comments as one message.
    pub(crate) fn send_comments(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.send_comments();
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// Removes the comment under the cursor.
    pub(crate) fn remove_comment(&mut self, cx: &mut Context<Self>) {
        self.model.remove_comment();
        cx.notify();
    }

    /// The working tree or the index.
    pub(crate) fn toggle_index(&mut self, cx: &mut Context<Self>) {
        let asks = self.model.toggle_target();
        self.emit_all(asks, cx);
        cx.notify();
    }

    /// Reads again.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        let asks = self.model.reload();
        self.emit_all(asks, cx);
        cx.notify();
    }

    // --- Git -----------------------------------------------------------------------

    fn on_message(
        &mut self,
        _: &Entity<TextareaState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `Shift+Enter` has already broken the line; `Enter` alone does
        // nothing, so a commit never goes by accident.
        if let InputEvent::PressEnter {
            secondary: true, ..
        } = event
        {
            self.commit(cx);
        }
    }

    /// Commits with the message in the field; the field empties once the
    /// engine made the commit.
    /// The git tab shows, so the GitHub row's answer is seen.
    fn gh_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_open() || self.model.tab() != Tab::Git {
            self.show(Tab::Git, window, cx);
        }
        let session = self.model.session().cloned();
        self.gh.follow(session);
    }

    /// Reads the pull request of the session's branch (`V`).
    pub(crate) fn gh_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gh_shown(window, cx);
        let ask = self.gh.view();
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// Puts a new pull request in the outbox (`P`): its title is the
    /// commit message's first line, or the branch's name.
    pub(crate) fn gh_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gh_shown(window, cx);
        let message = self.message.read(cx).value().to_string();
        let title = crate::changes::gh::title_of(&message, self.model.head());
        let ask = self.gh.create_pr(title);
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// Puts a push of the branch in the outbox (`U`).
    pub(crate) fn gh_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gh_shown(window, cx);
        let ask = self.gh.push();
        self.emit_all(ask, cx);
        cx.notify();
    }

    pub(crate) fn commit(&mut self, cx: &mut Context<Self>) {
        let message = self.message.read(cx).value().to_string();
        let ask = self.model.commit(&message);
        self.emit_all(ask, cx);
        cx.notify();
    }

    fn on_branch_name(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let InputEvent::PressEnter { .. } = event {
            self.create_branch(window, cx);
        }
    }

    /// Creates the branch named in the field.
    pub(crate) fn create_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.branch_name.read(cx).value().to_string();
        let ask = self.model.create_branch(&name);
        if ask.is_some() {
            self.branch_name
                .update(cx, |input, cx| input.set_value("", window, cx));
            window.focus(&self.git_focus, cx);
        }
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// Switches to the branch under the cursor.
    pub(crate) fn switch_branch(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.switch_branch();
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// Puts the branch cursor on `index` (a click).
    pub(crate) fn select_branch(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model.select_branch(index);
        window.focus(&self.git_focus, cx);
        cx.notify();
    }

    fn committed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Only a made commit empties the field: a refusal keeps the text.
        if matches!(
            self.model.notice(),
            Some(crate::changes::Notice::Committed(_))
        ) && !self.message.read(cx).value().is_empty()
        {
            self.message
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    // --- Worktree removal ------------------------------------------------------

    /// `Убрать worktree`: the report of the session in front's worktree.
    pub fn start_removal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch_focus(window, cx);
        let ask = self
            .model
            .session()
            .cloned()
            .and_then(|session| self.worktrees.start_removal(&session));
        if !self.focus_handle.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
        }
        if ask.is_none() {
            // Says so in the panel.
            self.model.no_worktree();
        }
        self.emit_all(ask, cx);
        if !self.model.is_open() {
            let session = self.model.session().cloned();
            let asks = self.model.show(session, self.model.tab());
            self.emit_all(asks, cx);
            if self.worktrees.removal().is_none() {
                self.model.no_worktree();
            }
        }
        if self.worktrees.removal().is_some() {
            window.focus(&self.removal_focus, cx);
        } else {
            self.focus_tab(window, cx);
        }
        cx.notify();
    }

    /// The removal's button.
    pub(crate) fn press_remove(&mut self, held: bool, cx: &mut Context<Self>) {
        match self.worktrees.press_remove(held, Instant::now()) {
            Press::Send(ask) => self.emit_all([ask], cx),
            Press::Armed | Press::Nothing => {}
        }
        cx.notify();
    }

    /// Closes the removal.
    pub(crate) fn cancel_removal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.worktrees.close_removal();
        self.focus_tab(window, cx);
        cx.notify();
    }

    fn on_removal_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        if keystroke.key == "enter" || keystroke.key == "space" {
            cx.stop_propagation();
            self.press_remove(event.is_held, cx);
        }
    }

    /// The other way the actions arrive: from the root of the panel.
    fn actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &OtherTab, window, cx| this.other_tab(window, cx)))
            .on_action(cx.listener(|this, _: &CloseChanges, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &ReloadChanges, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.model.composing().is_some() {
                    this.cancel_comment(window, cx);
                }
            }))
    }
}

impl Render for ChangesView {
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        if let Some(probe) = &self.probe
            && self.model.session().is_some()
        {
            probe.start(cx.entity(), window);
        }
        self.committed(window, cx);
        render::render(self, window, cx)
    }
}

impl ChangesView {
    /// The diff list's actions and its reject key.
    pub(crate) fn diff_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &ChangesNext, _, cx| {
                this.model.step(true);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &ChangesPrevious, _, cx| {
                this.model.step(false);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &ChangesPageDown, _, cx| {
                this.model.page(true, PAGE_ROWS);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &ChangesPageUp, _, cx| {
                this.model.page(false, PAGE_ROWS);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &ChangesNextFile, _, cx| {
                this.model.step_file(true);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &ChangesPreviousFile, _, cx| {
                this.model.step_file(false);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &ChangesNextHunk, _, cx| {
                this.model.step_hunk(true);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &ChangesPreviousHunk, _, cx| {
                this.model.step_hunk(false);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &AcceptHunk, _, cx| this.accept(Scope::Hunk, cx)))
            .on_action(cx.listener(|this, _: &AcceptFile, _, cx| this.accept(Scope::File, cx)))
            .on_action(cx.listener(|this, _: &CommentLine, window, cx| {
                this.comment_line(None, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RemoveComment, _, cx| this.remove_comment(cx)))
            .on_action(cx.listener(|this, _: &SendComments, _, cx| this.send_comments(cx)))
            .on_action(cx.listener(|this, _: &ToggleIndex, _, cx| this.toggle_index(cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.on_diff_key(event, cx);
            }))
    }

    /// The branch list's actions.
    pub(crate) fn git_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &BranchNext, _, cx| {
                this.model.step_branch(true);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &BranchPrevious, _, cx| {
                this.model.step_branch(false);
                this.moved(cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchBranch, _, cx| this.switch_branch(cx)))
            .on_action(cx.listener(|this, _: &NewBranch, window, cx| {
                let input = this.branch_name.clone();
                input.update(cx, |input, cx| input.focus(window, cx));
            }))
            .on_action(cx.listener(|this, _: &FocusMessage, window, cx| {
                let input = this.message.clone();
                input.update(cx, |input, cx| input.focus(window, cx));
            }))
    }

    /// The removal report's actions and its key.
    pub(crate) fn removal_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &CancelRemoval, window, cx| {
                this.cancel_removal(window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.on_removal_key(event, cx);
            }))
    }

    /// The panel's root actions.
    pub(crate) fn panel_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        self.actions(element, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_parses_and_rejecting_is_left_to_the_key_handler() {
        for binding in bindings() {
            let _ = binding.keystrokes();
        }
        for keys in ["a", "c", "n", "s", "alt-down", "ctrl-enter"] {
            assert!(gpui_kit::Keystroke::parse(keys).is_ok(), "{keys}");
        }
        // A binding would turn a held key's repeats into fresh presses,
        // and a held `X` must never confirm a reject.
        let bound_x = bindings().iter().any(|binding| {
            binding
                .keystrokes()
                .iter()
                .any(|stroke| stroke.key().eq_ignore_ascii_case(REJECT_KEY))
        });
        assert!(!bound_x, "X is bound as an action");
    }
}

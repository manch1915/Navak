//! The changes of a session, without the interface: the diff of its
//! working tree by files and hunks, accepting and rejecting, comments on
//! lines, and the git panel (branch, status, commit, branches).
//!
//! Everything comes from the engine (`git.*`, protocol 1.17); the window
//! runs no git. The model holds what the engine answered and turns the
//! user's keys into calls ([`PanelRequest`]s numbered in
//! [`CHANGES_REQUESTS`]); the view draws it ([`crate::changes_view`]).
//!
//! - **Rows.** The file in front is flattened into rows of one height:
//!   a hunk's header, its lines, and the comments written under a line.
//!   The view draws them as a virtual list, so a diff of many thousand
//!   lines costs only the rows on screen.
//! - **Accept** (`git.apply stage`, or `unstage` while the index is shown)
//!   goes at once. **Reject** (`discard`) rewrites the user's file, so it
//!   takes a second, deliberate press of the same key on the same hunk
//!   within [`ARM_TIMEOUT`]; a held key's repeats, focus leaving the panel
//!   or a move of the cursor disarm it, as with the dangerous modes of the
//!   switches. Only the armed press sends `confirmed: true`.
//! - One change at a time: while an apply, a commit or a switch is under
//!   way, the next one is refused with a note, never queued behind it.
//! - **"The file changed"** (`changed`): nothing was applied; the diff is
//!   read again and the note says so.
//! - **Comments** gather per session and go to the agent as one message
//!   (`sessions.send` with `comments`). They stay until the engine took
//!   them; an answer that never came leaves them in place with a note, so
//!   the user decides whether to send again.

pub mod gh;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod worktrees;

use std::collections::HashMap;
use std::time::Instant;

use navak_core::model::{HunkMark, SessionId};
use navak_core::review::{LineComment, LineSide, MAX_COMMENT_BYTES, MAX_COMMENTS, MAX_QUOTE_CHARS};
use navak_ipc::{
    ApplyAction, DiffTarget, GitApply, GitBranches, GitChange, GitContent, GitDiff, GitDiffQuery,
    GitFileDiff, GitFileStatus, GitHunk, GitStatus,
};

use crate::engine::{
    ActionError, CHANGES_REQUESTS, GitRefusal, PanelOp, PanelReply, PanelRequest, RequestId,
};
pub use crate::switches::ARM_TIMEOUT;

/// What the panel shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tab {
    /// The diff by files and hunks.
    #[default]
    Diff,
    /// Branch, status, commit and branches.
    Git,
}

/// What a row of the diff is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// A hunk's header: `@@ -a,b +c,d @@ section`.
    Hunk,
    /// A line without change.
    Context,
    /// An added line.
    Added,
    /// A removed line.
    Removed,
    /// A comment written under a line: its index among the session's.
    Comment(usize),
    /// The comment being written, under its line.
    Composing,
    /// The file has no lines to show (binary, a link, cut short).
    Note,
}

/// One row of the file in front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// What it is.
    pub kind: RowKind,
    /// Its hunk, an index into the file's `hunks`.
    pub hunk: Option<usize>,
    /// Its line, an index into the hunk's `lines`.
    pub line: Option<usize>,
    /// The line's number before the change.
    pub old: Option<u32>,
    /// The line's number after it.
    pub new: Option<u32>,
}

impl Row {
    fn of(kind: RowKind) -> Self {
        Self {
            kind,
            hunk: None,
            line: None,
            old: None,
            new: None,
        }
    }

    /// Whether it is a line of the file.
    pub fn is_line(&self) -> bool {
        matches!(
            self.kind,
            RowKind::Context | RowKind::Added | RowKind::Removed
        )
    }
}

/// How much an action takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The hunk under the cursor.
    Hunk,
    /// The whole file in front.
    File,
}

/// A reject waiting for its second press.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Armed {
    scope: Scope,
    path: String,
    /// The hunk's id; none for a file.
    hunk: Option<String>,
    revision: String,
    at: Instant,
}

/// What the line under the panel says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// A call did not go, and why.
    Refused(ActionError),
    /// Git or the engine refused (`changed` comes as [`Self::Changed`]).
    Git(GitRefusal, String),
    /// The file was not what the diff showed: nothing applied, read again.
    Changed,
    /// The reject is armed: the same key again rejects.
    ConfirmReject(Scope),
    /// Rejecting works on the changes of the working tree only.
    RejectUnstagedOnly,
    /// A renamed or binary file is accepted or rejected only whole.
    WholeFileOnly,
    /// Another change is under way.
    Busy,
    /// The comments went to the agent.
    Sent(usize),
    /// No answer came to the comments: they may have gone.
    SendUnknown,
    /// At most [`MAX_COMMENTS`] comments go in one message.
    TooManyComments,
    /// A comment is longer than the engine takes.
    CommentTooLong,
    /// A commit was made: its short hash.
    Committed(String),
    /// The message is empty.
    EmptyMessage,
    /// The index is empty: nothing to commit.
    NothingStaged,
    /// The branch is checked out now.
    Switched(String),
    /// The branch was created (not checked out).
    BranchCreated(String),
    /// The switch was refused while the working tree has changes: git's
    /// words.
    SwitchDirty(String),
    /// The agent is working: a reject or a switch waits for its turn to
    /// end.
    AgentWorking,
    /// The session in front has no worktree of its own to remove.
    NoWorktree,
}

/// A change under way.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    Apply { action: ApplyAction },
    Commit,
    Switch(String),
    Branch(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Diff,
    Status,
    Branches,
    Change(Change),
    Send(usize),
}

/// The changes panel's model. See the module documentation.
#[derive(Debug, Default)]
pub struct Changes {
    session: Option<SessionId>,
    open: bool,
    tab: Tab,
    target: DiffTarget,
    diff: Option<GitDiff>,
    /// The diff could not be read: why.
    diff_error: Option<Notice>,
    file: usize,
    rows: Vec<Row>,
    cursor: usize,
    armed: Option<Armed>,
    comments: HashMap<SessionId, Vec<LineComment>>,
    /// The line being commented: its row's place in the file.
    composing: Option<LineComment>,
    asked: Vec<(RequestId, Asked)>,
    notice: Option<Notice>,
    status: Option<GitStatus>,
    branches: Option<GitBranches>,
    branch_cursor: usize,
    next_request: u64,
}

/// The number of a diff line: counts both sides from the hunk's starts.
fn numbered(hunk: &GitHunk) -> Vec<(RowKind, Option<u32>, Option<u32>)> {
    let (mut old, mut new) = (hunk.old_start, hunk.new_start);
    hunk.lines
        .iter()
        .map(|line| match line.as_bytes().first() {
            Some(b'+') => {
                new += 1;
                (RowKind::Added, None, Some(new - 1))
            }
            Some(b'-') => {
                old += 1;
                (RowKind::Removed, Some(old - 1), None)
            }
            _ => {
                old += 1;
                new += 1;
                (RowKind::Context, Some(old - 1), Some(new - 1))
            }
        })
        .collect()
}

/// The text of a diff line without its sign.
pub fn line_text(line: &str) -> &str {
    line.get(1..).unwrap_or_default()
}

/// The header of a hunk: `@@ -a,b +c,d @@ section`.
pub fn hunk_header(hunk: &GitHunk) -> String {
    let mut text = format!(
        "@@ -{},{} +{},{} @@",
        hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
    );
    if !hunk.section.is_empty() {
        text.push(' ');
        text.push_str(&hunk.section);
    }
    text
}

/// Whether a file's hunks can be taken one by one: a renamed or binary
/// file goes whole (`bad_request` otherwise).
pub fn by_hunks(file: &GitFileDiff) -> bool {
    file.content == GitContent::Text
        && !matches!(file.status, GitFileStatus::Renamed | GitFileStatus::Copied)
        && file.old_path.is_none()
}

/// Whether a status entry leaves the working tree unsaved: anything but
/// untracked or ignored files. A switch over such changes may be refused.
fn unsaved(change: GitChange) -> bool {
    !matches!(
        change,
        GitChange::Unmodified | GitChange::Untracked | GitChange::Ignored
    )
}

/// The first eight characters of a commit hash.
pub fn short(oid: &str) -> String {
    oid.chars().take(8).collect()
}

impl Changes {
    /// Closed, no session.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether an answer is this model's.
    pub fn owns(request: RequestId) -> bool {
        (CHANGES_REQUESTS..crate::review::REVIEW_REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(CHANGES_REQUESTS + self.next_request);
        self.asked.push((request, asked));
        PanelRequest { request, op }
    }

    fn asking(&self, what: &Asked) -> bool {
        self.asked.iter().any(|(_, asked)| asked == what)
    }

    fn changing(&self) -> bool {
        self.asked
            .iter()
            .any(|(_, asked)| matches!(asked, Asked::Change(_)))
    }

    // --- Reading -------------------------------------------------------------

    /// Whether the panel shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The session whose changes these are.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// The tab in front.
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// What the diff compares.
    pub fn target(&self) -> DiffTarget {
        self.target
    }

    /// The diff, once read.
    pub fn diff(&self) -> Option<&GitDiff> {
        self.diff.as_ref()
    }

    /// Why the diff could not be read.
    pub fn diff_error(&self) -> Option<&Notice> {
        self.diff_error.as_ref()
    }

    /// Whether the diff is being read.
    pub fn loading(&self) -> bool {
        self.asking(&Asked::Diff)
    }

    /// The index of the file in front.
    pub fn file_index(&self) -> usize {
        self.file
    }

    /// The file in front.
    pub fn file(&self) -> Option<&GitFileDiff> {
        self.diff.as_ref()?.files.get(self.file)
    }

    /// The rows of the file in front.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The row under the cursor.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The hunk under the cursor.
    pub fn cursor_hunk(&self) -> Option<&GitHunk> {
        let hunk = self.rows.get(self.cursor)?.hunk?;
        self.file()?.hunks.get(hunk)
    }

    /// Whether a reject waits for its second press, and of what.
    pub fn armed(&self) -> Option<Scope> {
        self.armed.as_ref().map(|armed| armed.scope)
    }

    /// The comments of the session shown, in the order written.
    pub fn comments(&self) -> &[LineComment] {
        self.session
            .as_ref()
            .and_then(|id| self.comments.get(id))
            .map_or(&[], Vec::as_slice)
    }

    /// The line being commented.
    pub fn composing(&self) -> Option<&LineComment> {
        self.composing.as_ref()
    }

    /// Whether comments are on their way.
    pub fn sending(&self) -> bool {
        self.asked
            .iter()
            .any(|(_, asked)| matches!(asked, Asked::Send(_)))
    }

    /// Whether a change (apply, commit, switch, branch) is under way.
    pub fn busy(&self) -> bool {
        self.changing()
    }

    /// The line under the panel.
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// The status, once read.
    pub fn status(&self) -> Option<&GitStatus> {
        self.status.as_ref()
    }

    /// The branches, once read.
    pub fn branches(&self) -> Option<&GitBranches> {
        self.branches.as_ref()
    }

    /// The branch under the cursor of the git tab.
    pub fn branch_cursor(&self) -> usize {
        self.branch_cursor
    }

    /// The branch checked out, by the status.
    pub fn head(&self) -> Option<&str> {
        self.status.as_ref()?.branch.head.as_deref()
    }

    /// Whether the working tree has unsaved changes, by the status.
    pub fn dirty(&self) -> bool {
        self.status.as_ref().is_some_and(|status| {
            status
                .entries
                .iter()
                .any(|entry| unsaved(entry.index) || unsaved(entry.worktree))
        })
    }

    /// Whether the index holds anything to commit, by the status.
    pub fn staged(&self) -> bool {
        self.status.as_ref().is_some_and(|status| {
            status.entries.iter().any(|entry| {
                !matches!(
                    entry.index,
                    GitChange::Unmodified | GitChange::Untracked | GitChange::Ignored
                )
            })
        })
    }

    // --- Showing ---------------------------------------------------------------

    /// Shows the panel for `session` on `tab`: reads what the tab needs.
    pub fn show(&mut self, session: Option<SessionId>, tab: Tab) -> Vec<PanelRequest> {
        self.open = true;
        self.tab = tab;
        self.notice = None;
        self.set_session(session);
        self.reload()
    }

    /// Hides the panel; what was read stays for the next showing.
    pub fn hide(&mut self) {
        self.open = false;
        self.armed = None;
        self.composing = None;
    }

    /// The pane in front shows `session` now. Comments stay with their
    /// session.
    pub fn follow(&mut self, session: Option<SessionId>) -> Vec<PanelRequest> {
        if self.session == session {
            return Vec::new();
        }
        self.set_session(session);
        if self.open { self.reload() } else { Vec::new() }
    }

    fn set_session(&mut self, session: Option<SessionId>) {
        if self.session == session {
            return;
        }
        self.session = session;
        self.diff = None;
        self.diff_error = None;
        self.status = None;
        self.branches = None;
        self.rows.clear();
        self.file = 0;
        self.cursor = 0;
        self.branch_cursor = 0;
        self.armed = None;
        self.composing = None;
        self.notice = None;
        // Answers about the session left are of no use; a change under
        // way still reports, but to nobody.
        self.asked.clear();
    }

    /// Reads again what the tab shows.
    pub fn reload(&mut self) -> Vec<PanelRequest> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        let mut asks = Vec::new();
        if !self.asking(&Asked::Diff) && self.tab == Tab::Diff {
            let query = GitDiffQuery {
                session_id: session.clone(),
                target: self.target,
                base: None,
                untracked: None,
            };
            asks.push(self.ask(PanelOp::GitDiff(query), Asked::Diff));
        }
        if !self.asking(&Asked::Status) {
            asks.push(self.ask(PanelOp::GitStatus(session.clone()), Asked::Status));
        }
        if self.tab == Tab::Git && !self.asking(&Asked::Branches) {
            asks.push(self.ask(PanelOp::GitBranches(session), Asked::Branches));
        }
        asks
    }

    /// Shows `tab`.
    pub fn set_tab(&mut self, tab: Tab) -> Vec<PanelRequest> {
        if self.tab == tab {
            return Vec::new();
        }
        self.tab = tab;
        self.armed = None;
        self.reload()
    }

    /// The diff of the working tree, or of the index.
    pub fn toggle_target(&mut self) -> Vec<PanelRequest> {
        self.target = match self.target {
            DiffTarget::Unstaged => DiffTarget::Staged,
            _ => DiffTarget::Unstaged,
        };
        self.armed = None;
        self.diff = None;
        self.rows.clear();
        self.asked.retain(|(_, asked)| *asked != Asked::Diff);
        self.reload()
    }

    // --- Moving ----------------------------------------------------------------

    /// Puts file `index` in front.
    pub fn select_file(&mut self, index: usize) {
        let count = self.diff.as_ref().map_or(0, |diff| diff.files.len());
        if index >= count {
            return;
        }
        if index != self.file {
            self.file = index;
            self.cursor = 0;
            self.composing = None;
        }
        self.armed = None;
        self.build_rows();
    }

    /// The next or previous file, round.
    pub fn step_file(&mut self, forward: bool) {
        let count = self.diff.as_ref().map_or(0, |diff| diff.files.len());
        if count == 0 {
            return;
        }
        let next = if forward {
            (self.file + 1) % count
        } else {
            (self.file + count - 1) % count
        };
        self.select_file(next);
    }

    /// One row down or up.
    pub fn step(&mut self, forward: bool) {
        self.move_to(if forward {
            self.cursor.saturating_add(1)
        } else {
            self.cursor.saturating_sub(1)
        });
    }

    /// Many rows down or up (a page).
    pub fn page(&mut self, forward: bool, rows: usize) {
        self.move_to(if forward {
            self.cursor.saturating_add(rows)
        } else {
            self.cursor.saturating_sub(rows)
        });
    }

    /// Puts the cursor on `row` (a click).
    pub fn move_to(&mut self, row: usize) {
        let last = self.rows.len().saturating_sub(1);
        let row = row.min(last);
        if row != self.cursor {
            self.armed = None;
        }
        self.cursor = row;
    }

    /// The header of the next or previous hunk.
    pub fn step_hunk(&mut self, forward: bool) {
        let found = if forward {
            self.rows
                .iter()
                .enumerate()
                .skip(self.cursor + 1)
                .find(|(_, row)| row.kind == RowKind::Hunk)
                .map(|(at, _)| at)
        } else {
            self.rows
                .iter()
                .enumerate()
                .take(self.cursor)
                .rev()
                .find(|(_, row)| row.kind == RowKind::Hunk)
                .map(|(at, _)| at)
        };
        if let Some(at) = found {
            self.move_to(at);
        }
    }

    /// Focus left the panel, or the window went to the back: a reject
    /// waiting for its second press is dropped.
    pub fn focus_left(&mut self) {
        if self.armed.take().is_some() && matches!(self.notice, Some(Notice::ConfirmReject(_))) {
            self.notice = None;
        }
    }

    fn build_rows(&mut self) {
        self.rows.clear();
        let Some(file) = self
            .diff
            .as_ref()
            .and_then(|diff| diff.files.get(self.file))
        else {
            self.cursor = 0;
            return;
        };
        let comments: &[LineComment] = self
            .session
            .as_ref()
            .and_then(|id| self.comments.get(id))
            .map_or(&[], Vec::as_slice);
        let mut placed = vec![false; comments.len()];
        let composing = self
            .composing
            .as_ref()
            .filter(|comment| comment.path == file.path);
        let mut rows = Vec::new();
        if file.hunks.is_empty() || file.content != GitContent::Text {
            rows.push(Row::of(RowKind::Note));
        }
        for (hunk_at, hunk) in file.hunks.iter().enumerate() {
            rows.push(Row {
                hunk: Some(hunk_at),
                ..Row::of(RowKind::Hunk)
            });
            for (line_at, (kind, old, new)) in numbered(hunk).into_iter().enumerate() {
                rows.push(Row {
                    kind,
                    hunk: Some(hunk_at),
                    line: Some(line_at),
                    old,
                    new,
                });
                let (side, number) = match kind {
                    RowKind::Removed => (LineSide::Old, old),
                    _ => (LineSide::New, new),
                };
                let Some(number) = number else {
                    continue;
                };
                for (index, comment) in comments.iter().enumerate() {
                    if !placed[index]
                        && comment.path == file.path
                        && comment.side == side
                        && comment.line == number
                    {
                        placed[index] = true;
                        rows.push(Row {
                            hunk: Some(hunk_at),
                            ..Row::of(RowKind::Comment(index))
                        });
                    }
                }
                if composing.is_some_and(|c| c.side == side && c.line == number) {
                    rows.push(Row {
                        hunk: Some(hunk_at),
                        ..Row::of(RowKind::Composing)
                    });
                }
            }
        }
        // Comments on lines the diff no longer shows stay with the file.
        for (index, comment) in comments.iter().enumerate() {
            if !placed[index] && comment.path == file.path {
                rows.push(Row::of(RowKind::Comment(index)));
            }
        }
        self.rows = rows;
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    // --- Accept and reject -----------------------------------------------------

    fn apply_call(&self, scope: Scope, action: ApplyAction, confirmed: bool) -> Option<GitApply> {
        let session = self.session.clone()?;
        let file = self.file()?;
        let hunk = match scope {
            Scope::File => None,
            Scope::Hunk => Some(u32::try_from(self.rows.get(self.cursor)?.hunk?).ok()?),
        };
        Some(GitApply {
            session_id: session,
            target: self.target,
            path: file.path.clone(),
            hunk,
            revision: file.revision.clone(),
            action,
            confirmed,
        })
    }

    /// The hunk the scope means, or the file when it goes whole; `None`
    /// with a note when there is nothing under the cursor.
    fn scope_for(&mut self, scope: Scope) -> Option<Scope> {
        let file = self.file()?;
        if scope == Scope::File {
            return Some(Scope::File);
        }
        if !by_hunks(file) {
            self.notice = Some(Notice::WholeFileOnly);
            return None;
        }
        self.rows.get(self.cursor)?.hunk?;
        Some(Scope::Hunk)
    }

    /// Accepts the hunk under the cursor or the file: into the index
    /// (`stage`), or out of it while the index is shown (`unstage`).
    pub fn accept(&mut self, scope: Scope) -> Option<PanelRequest> {
        self.armed = None;
        if self.changing() {
            self.notice = Some(Notice::Busy);
            return None;
        }
        let scope = self.scope_for(scope)?;
        let action = match self.target {
            DiffTarget::Staged => ApplyAction::Unstage,
            _ => ApplyAction::Stage,
        };
        let call = self.apply_call(scope, action, false)?;
        self.notice = None;
        Some(self.ask(
            PanelOp::GitApply(Box::new(call)),
            Asked::Change(Change::Apply { action }),
        ))
    }

    /// Rejects the hunk under the cursor or the file: the first press arms,
    /// a second fresh press of the same within [`ARM_TIMEOUT`] sends the
    /// reject with `confirmed`. `held` says the key repeats.
    pub fn reject(&mut self, scope: Scope, held: bool, now: Instant) -> Option<PanelRequest> {
        if self.target != DiffTarget::Unstaged {
            self.notice = Some(Notice::RejectUnstagedOnly);
            return None;
        }
        if self.changing() {
            self.notice = Some(Notice::Busy);
            return None;
        }
        let scope = self.scope_for(scope)?;
        let file = self.file()?;
        let hunk = match scope {
            Scope::Hunk => Some(self.cursor_hunk()?.id.clone()),
            Scope::File => None,
        };
        let target = (scope, file.path.clone(), hunk, file.revision.clone());
        let confirms = self.armed.as_ref().is_some_and(|armed| {
            (armed.scope, &armed.path, &armed.hunk, &armed.revision)
                == (target.0, &target.1, &target.2, &target.3)
                && now.saturating_duration_since(armed.at) < ARM_TIMEOUT
        });
        if !confirms {
            // A held key arms with its first press only; its repeats
            // neither arm again nor confirm.
            if held && self.armed.is_some() {
                return None;
            }
            self.armed = Some(Armed {
                scope: target.0,
                path: target.1,
                hunk: target.2,
                revision: target.3,
                at: now,
            });
            self.notice = Some(Notice::ConfirmReject(scope));
            return None;
        }
        if held {
            return None;
        }
        self.armed = None;
        let call = self.apply_call(scope, ApplyAction::Discard, true)?;
        self.notice = None;
        Some(self.ask(
            PanelOp::GitApply(Box::new(call)),
            Asked::Change(Change::Apply {
                action: ApplyAction::Discard,
            }),
        ))
    }

    // --- Comments --------------------------------------------------------------

    /// Starts a comment on the line under the cursor; `false` when the
    /// cursor is not on a line.
    pub fn start_comment(&mut self) -> bool {
        let Some(row) = self.rows.get(self.cursor).copied() else {
            return false;
        };
        if !row.is_line() {
            return false;
        }
        self.start_comment_at(self.cursor)
    }

    /// Starts a comment on the line in `row` (its `+` button).
    pub fn start_comment_at(&mut self, row_at: usize) -> bool {
        let Some(row) = self.rows.get(row_at).copied() else {
            return false;
        };
        let (Some(file), Some(hunk), Some(line)) = (self.file(), row.hunk, row.line) else {
            return false;
        };
        let Some(text) = file.hunks.get(hunk).and_then(|h| h.lines.get(line)) else {
            return false;
        };
        let (side, number) = match row.kind {
            RowKind::Removed => (LineSide::Old, row.old),
            RowKind::Added | RowKind::Context => (LineSide::New, row.new),
            _ => return false,
        };
        let Some(number) = number else {
            return false;
        };
        let quote: String = line_text(text)
            .chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .take(MAX_QUOTE_CHARS)
            .collect();
        self.composing = Some(LineComment {
            path: file.path.clone(),
            line: number,
            side,
            quote: quote.trim().to_owned(),
            text: String::new(),
        });
        self.cursor = row_at;
        self.armed = None;
        self.build_rows();
        true
    }

    /// Drops the comment being written.
    pub fn cancel_comment(&mut self) {
        if self.composing.take().is_some() {
            self.build_rows();
        }
    }

    /// Keeps the comment being written with `text`; an empty text drops it.
    /// Returns whether it was kept.
    pub fn add_comment(&mut self, text: &str) -> bool {
        let Some(mut comment) = self.composing.take() else {
            return false;
        };
        let text = text.trim();
        let kept = if text.is_empty() {
            false
        } else if text.len() > MAX_COMMENT_BYTES {
            self.notice = Some(Notice::CommentTooLong);
            self.composing = Some(comment);
            false
        } else if self.comments().len() >= MAX_COMMENTS {
            self.notice = Some(Notice::TooManyComments);
            false
        } else if let Some(session) = self.session.clone() {
            comment.text = text.to_owned();
            self.comments.entry(session).or_default().push(comment);
            self.notice = None;
            true
        } else {
            false
        };
        self.build_rows();
        kept
    }

    /// Removes the comment under the cursor.
    pub fn remove_comment(&mut self) -> bool {
        let Some(RowKind::Comment(index)) = self.rows.get(self.cursor).map(|row| row.kind) else {
            return false;
        };
        let Some(session) = self.session.clone() else {
            return false;
        };
        if let Some(list) = self.comments.get_mut(&session)
            && index < list.len()
        {
            list.remove(index);
        }
        self.build_rows();
        true
    }

    /// Sends every comment of the session as one message.
    pub fn send_comments(&mut self) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        let comments = self.comments.get(&session).cloned().unwrap_or_default();
        if comments.is_empty() || self.sending() {
            return None;
        }
        let count = comments.len();
        Some(self.ask(
            PanelOp::SendComments { session, comments },
            Asked::Send(count),
        ))
    }

    // --- Git ---------------------------------------------------------------------

    /// Commits the index with `message`.
    pub fn commit(&mut self, message: &str) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        if self.changing() {
            self.notice = Some(Notice::Busy);
            return None;
        }
        if message.trim().is_empty() {
            self.notice = Some(Notice::EmptyMessage);
            return None;
        }
        if self.status.is_some() && !self.staged() {
            self.notice = Some(Notice::NothingStaged);
            return None;
        }
        self.notice = None;
        Some(self.ask(
            PanelOp::GitCommit {
                session,
                message: message.to_owned(),
            },
            Asked::Change(Change::Commit),
        ))
    }

    /// The next or previous branch.
    pub fn step_branch(&mut self, forward: bool) {
        let count = self.branches.as_ref().map_or(0, |b| b.branches.len());
        if count == 0 {
            return;
        }
        self.branch_cursor = if forward {
            (self.branch_cursor + 1).min(count - 1)
        } else {
            self.branch_cursor.saturating_sub(1)
        };
    }

    /// Puts the branch cursor on `index` (a click).
    pub fn select_branch(&mut self, index: usize) {
        let count = self.branches.as_ref().map_or(0, |b| b.branches.len());
        if index < count {
            self.branch_cursor = index;
        }
    }

    /// Switches to the branch under the cursor.
    pub fn switch_branch(&mut self) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        let branch = self
            .branches
            .as_ref()?
            .branches
            .get(self.branch_cursor)?
            .clone();
        if branch.current {
            return None;
        }
        if self.changing() {
            self.notice = Some(Notice::Busy);
            return None;
        }
        self.notice = None;
        Some(self.ask(
            PanelOp::GitSwitch {
                session,
                branch: branch.name.clone(),
            },
            Asked::Change(Change::Switch(branch.name)),
        ))
    }

    /// Creates a branch named `name` at the head; does not switch to it.
    pub fn create_branch(&mut self, name: &str) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        if self.changing() {
            self.notice = Some(Notice::Busy);
            return None;
        }
        self.notice = None;
        Some(self.ask(
            PanelOp::GitBranchCreate {
                session,
                name: name.to_owned(),
            },
            Asked::Change(Change::Branch(name.to_owned())),
        ))
    }

    // --- Answers ---------------------------------------------------------------

    /// The engine answered `request`; returns what to read next.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let Some(at) = self.asked.iter().position(|(r, _)| *r == request) else {
            return Vec::new();
        };
        let (_, asked) = self.asked.remove(at);
        match (asked, outcome) {
            (Asked::Diff, Ok(PanelReply::GitDiff(diff))) => {
                self.set_diff(*diff);
                Vec::new()
            }
            (Asked::Diff, Ok(PanelReply::GitRefused { refusal, detail })) => {
                self.diff_error = Some(Notice::Git(refusal, detail));
                Vec::new()
            }
            (Asked::Diff, Ok(_)) => Vec::new(),
            (Asked::Diff, Err(error)) => {
                self.diff_error = Some(Notice::Refused(error));
                Vec::new()
            }
            (Asked::Status, Ok(PanelReply::GitStatus(status))) => {
                self.status = Some(*status);
                Vec::new()
            }
            (Asked::Branches, Ok(PanelReply::GitBranches(branches))) => {
                let current = self
                    .branches
                    .as_ref()
                    .and_then(|b| b.branches.get(self.branch_cursor))
                    .map(|b| b.name.clone());
                self.branch_cursor = current
                    .and_then(|name| branches.branches.iter().position(|b| b.name == name))
                    .or_else(|| branches.branches.iter().position(|b| b.current))
                    .unwrap_or(0);
                self.branches = Some(*branches);
                Vec::new()
            }
            (Asked::Status | Asked::Branches, _) => Vec::new(),
            (Asked::Send(count), Ok(_)) => {
                if let Some(session) = &self.session
                    && let Some(list) = self.comments.get_mut(session)
                {
                    // Comments written while these were on their way stay.
                    list.drain(..count.min(list.len()));
                }
                self.notice = Some(Notice::Sent(count));
                self.build_rows();
                Vec::new()
            }
            (Asked::Send(_), Err(ActionError::Unknown)) => {
                self.notice = Some(Notice::SendUnknown);
                Vec::new()
            }
            (Asked::Send(_), Err(error)) => {
                self.notice = Some(Notice::Refused(error));
                Vec::new()
            }
            (Asked::Change(change), outcome) => self.changed(change, outcome),
        }
    }

    fn changed(
        &mut self,
        change: Change,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        match outcome {
            Ok(PanelReply::GitRefused {
                refusal: GitRefusal::Changed,
                ..
            }) => {
                self.notice = Some(Notice::Changed);
            }
            Ok(PanelReply::GitRefused { refusal, detail }) => {
                self.notice = Some(match change {
                    Change::Switch(_) if refusal == GitRefusal::GitFailed && self.dirty() => {
                        Notice::SwitchDirty(detail)
                    }
                    _ => Notice::Git(refusal, detail),
                });
            }
            Ok(PanelReply::GitCommitted(oid)) => {
                self.notice = Some(Notice::Committed(short(&oid)));
            }
            Ok(_) => {
                self.notice = match change {
                    Change::Switch(name) => Some(Notice::Switched(name)),
                    Change::Branch(name) => Some(Notice::BranchCreated(name)),
                    Change::Apply { .. } | Change::Commit => None,
                };
            }
            // `conflict` on a reject or a switch: the agent writes the
            // same files during its turn.
            Err(ActionError::Busy)
                if matches!(
                    change,
                    Change::Switch(_)
                        | Change::Apply {
                            action: ApplyAction::Discard
                        }
                ) =>
            {
                self.notice = Some(Notice::AgentWorking);
            }
            Err(error) => {
                self.notice = Some(Notice::Refused(error));
            }
        }
        // Whatever came of it, what shows is read again.
        self.reload()
    }

    fn set_diff(&mut self, diff: GitDiff) {
        let path = self.file().map(|file| file.path.clone());
        let cursor = self.cursor;
        self.diff_error = None;
        self.file = path
            .and_then(|path| diff.files.iter().position(|file| file.path == path))
            .unwrap_or_else(|| self.file.min(diff.files.len().saturating_sub(1)));
        self.diff = Some(diff);
        if let Some(composing) = &self.composing
            && self.file().is_none_or(|file| file.path != composing.path)
        {
            self.composing = None;
        }
        self.cursor = cursor;
        self.armed = None;
        self.build_rows();
    }

    /// The removal of a worktree was asked for a session without one.
    pub fn no_worktree(&mut self) {
        self.notice = Some(Notice::NoWorktree);
    }

    /// A mark of a hunk, from the engine.
    pub fn mark_of(&self, hunk: usize) -> Option<HunkMark> {
        self.file()?.hunks.get(hunk)?.mark
    }
}

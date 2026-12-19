//! Worktrees of sessions, the diff with accepting and rejecting hunks, and the git panel:
//! status, commit, branches. Added in protocol 1.17.
//!
//! Every `git.*` method names a session, never a folder: the engine runs git at the top of
//! that session's working tree, so a client cannot point git anywhere else. Nothing here
//! reaches a remote (no fetch, push or pull request).

use navak_core::model::{HunkMark, NewSession, SessionId, Timestamp};
use serde::{Deserialize, Serialize};

/// Most entries `git.status` returns; `truncated` says when there were more.
pub const MAX_STATUS_ENTRIES: usize = 10_000;
/// Most branches `git.branches` returns.
pub const MAX_BRANCHES: usize = 2_000;
/// Most sessions `worktrees.list` names per worktree.
pub const MAX_WORKTREE_SESSIONS: usize = 50;

/// Options of a new worktree, for `worktrees.create` and `sessions.create`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewWorktree {
    /// Short name for the branch (`a-z`, `0-9`, `-`); made from the title, or
    /// `task`, when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// Revision to start from; `HEAD` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Files to copy from the repository when they exist, e.g. `.env`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copy_files: Vec<String>,
    /// Ignored directories to share with the repository through a junction,
    /// e.g. `node_modules`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_dirs: Vec<String>,
}

/// Parameters of `sessions.create`: the session, and from 1.17 the worktree
/// to make for it. On the wire the worktree is one more optional key beside
/// the fields of [`NewSession`], so the parameters of 1.16 read unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSession {
    /// The session. With `worktree`, `cwd` names the repository and the
    /// session's `cwd` becomes the new worktree's folder.
    #[serde(flatten)]
    pub session: NewSession,
    /// Make a worktree of the repository at `cwd` and run the session there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<NewWorktree>,
}

impl From<NewSession> for CreateSession {
    fn from(session: NewSession) -> Self {
        Self {
            session,
            worktree: None,
        }
    }
}

/// Parameters of `worktrees.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateWorktree {
    /// Absolute path of any folder inside the repository.
    pub repo: String,
    /// The options.
    #[serde(flatten)]
    pub options: NewWorktree,
}

/// Where a worktree is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeState {
    /// Being made; seen after a crash until the next engine start removes it.
    Creating,
    /// Ready for work.
    Active,
    /// Removal started and did not finish; the next engine start finishes it.
    Removing,
}

/// A worktree made by Navak.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInfo {
    /// Its folder.
    pub path: String,
    /// Top folder of the repository it was made from.
    pub repo: String,
    /// Its branch, `navak/<id>-<slug>`.
    pub branch: String,
    /// Full hash of the commit it started from.
    pub base: String,
    /// When it was made (Unix ms).
    pub created_at: Timestamp,
    /// Where it is in its life.
    pub state: WorktreeState,
    /// Directories shared with the repository through junctions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// Files copied from the repository.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copied: Vec<String>,
    /// Sessions whose folder is this worktree or lies in it (`worktrees.list`
    /// only; at most [`MAX_WORKTREE_SESSIONS`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<SessionId>,
}

/// Why a listed file or directory was not copied or linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Not in the repository.
    Missing,
    /// Not a regular file (copies) or not a real directory (links).
    WrongKind,
    /// The worktree already has something at that path.
    Exists,
    /// Bigger than the copy limit (16 MiB).
    TooBig,
    /// Leads outside the repository or the worktree through a link.
    Outside,
    /// A directory git does not ignore: its files would show up as new.
    NotIgnored,
    /// A reason this build does not know.
    #[serde(other)]
    Other,
}

/// One listed entry that was left out of a new worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedEntry {
    /// The entry as listed.
    pub path: String,
    /// Why.
    pub reason: SkipReason,
}

/// Result of `worktrees.create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeCreated {
    /// The new worktree.
    #[serde(flatten)]
    pub worktree: WorktreeInfo,
    /// Listed entries left out, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedEntry>,
    /// Some file of the checkout has a path past 260 characters: tools that
    /// do not take long paths will fail on it.
    #[serde(default)]
    pub over_max_path: bool,
}

/// Result of `worktrees.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeList {
    /// Every worktree, oldest first.
    pub worktrees: Vec<WorktreeInfo>,
}

/// Parameters of `worktrees.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveWorktree {
    /// The worktree's folder, as `worktrees.list` or `Session.worktree` gives it.
    pub path: String,
    /// Remove even with changed or untracked files, which are lost. Only on
    /// the user's explicit request after seeing `pending`.
    #[serde(default)]
    pub force: bool,
    /// Only report the unsaved work; change nothing.
    #[serde(default)]
    pub dry_run: bool,
}

/// A commit of a worktree's branch that is on no remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRef {
    /// Full hash.
    pub oid: String,
    /// First line of the message.
    pub subject: String,
}

/// Work in a worktree that its removal could lose.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWork {
    /// Changed tracked files (the first 200).
    #[serde(default)]
    pub changed: Vec<String>,
    /// All of them.
    #[serde(default)]
    pub changed_total: u64,
    /// Untracked files that are not ignored (the first 200).
    #[serde(default)]
    pub untracked: Vec<String>,
    /// All of them.
    #[serde(default)]
    pub untracked_total: u64,
    /// Commits on no remote (the first 200). Removal keeps the branch while
    /// it has commits found nowhere else, so these are not lost.
    #[serde(default)]
    pub unpushed: Vec<CommitRef>,
    /// The branch has commits on no other branch and no remote.
    #[serde(default)]
    pub has_unique_commits: bool,
}

/// How `worktrees.remove` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemovalOutcome {
    /// The worktree is gone.
    Removed,
    /// A file was held; the worktree is removed on the next engine start.
    Deferred,
    /// It has unsaved files and `force` was not given; nothing changed.
    NotClean,
    /// `dry_run`: only the report.
    Checked,
    /// An outcome this build does not know.
    #[serde(other)]
    Other,
}

/// Result of `worktrees.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRemoval {
    /// What happened.
    pub outcome: RemovalOutcome,
    /// The unsaved work, for `not_clean` and `checked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingWork>,
    /// `removed`: the branch was kept because it has commits found nowhere else.
    #[serde(default)]
    pub branch_kept: bool,
    /// `deferred`: what held the removal up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Sessions working in the worktree whose processes were stopped first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped_sessions: Vec<SessionId>,
}

/// Parameters of git methods that need only the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSessionRef {
    /// The session whose working tree git runs in.
    pub session_id: SessionId,
}

/// Where `HEAD` is and how it relates to its upstream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchState {
    /// Commit of `HEAD`; absent in a repository without commits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oid: Option<String>,
    /// Current branch; absent when `HEAD` is detached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// Upstream, e.g. `origin/main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    /// Commits ahead of the upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u32>,
    /// Commits behind the upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<u32>,
}

/// The state of one side (index or working tree) of a status entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitChange {
    /// No change on this side.
    Unmodified,
    /// Content changed.
    Modified,
    /// The kind of file changed.
    TypeChanged,
    /// Added.
    Added,
    /// Deleted.
    Deleted,
    /// Renamed.
    Renamed,
    /// Copied.
    Copied,
    /// Part of an unresolved merge.
    Unmerged,
    /// Not tracked.
    Untracked,
    /// Ignored.
    Ignored,
    /// A state this build does not know.
    #[serde(other)]
    Other,
}

/// One path of `git.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusEntry {
    /// Path from the top of the working tree, `/`-separated; an untracked
    /// folder ends with `/`.
    pub path: String,
    /// The former path of a rename or the source of a copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orig_path: Option<String>,
    /// Change between `HEAD` and the index.
    pub index: GitChange,
    /// Change between the index and the working tree.
    pub worktree: GitChange,
}

/// Result of `git.status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatus {
    /// The working tree's top folder.
    pub root: String,
    /// Branch and upstream.
    pub branch: GitBranchState,
    /// Changed, untracked and conflicted paths, in git's order.
    pub entries: Vec<GitStatusEntry>,
    /// More than [`MAX_STATUS_ENTRIES`] paths: the rest were left out.
    #[serde(default)]
    pub truncated: bool,
}

/// What `git.diff` compares.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffTarget {
    /// The index against the working tree: changes not staged yet.
    #[default]
    Unstaged,
    /// `HEAD` against the index: staged changes.
    Staged,
    /// A revision against the working tree, for viewing only: `base`, or
    /// the base commit of the session's worktree.
    Base,
}

impl DiffTarget {
    fn is_unstaged(&self) -> bool {
        *self == Self::Unstaged
    }
}

/// Parameters of `git.diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiffQuery {
    /// The session.
    pub session_id: SessionId,
    /// What to compare; unstaged changes when absent.
    #[serde(default, skip_serializing_if = "DiffTarget::is_unstaged")]
    pub target: DiffTarget,
    /// For `target: base`: the revision; the worktree's base commit when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Show untracked files as added (not for `staged`); yes when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untracked: Option<bool>,
}

/// How a file changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitFileStatus {
    /// New.
    Added,
    /// Content or mode changed.
    Modified,
    /// Removed.
    Deleted,
    /// Moved; `similarity` says how alike.
    Renamed,
    /// Copied; `similarity` says how alike.
    Copied,
    /// Became a link, a file or a submodule.
    TypeChanged,
    /// Part of an unresolved merge; no hunks.
    Unmerged,
    /// Not tracked; shown as added.
    Untracked,
    /// A status this build does not know.
    #[serde(other)]
    Other,
}

/// What kind of content a file has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitContent {
    /// Text, in hunks.
    Text,
    /// Binary; no hunks.
    Binary,
    /// An untracked link or junction, not read.
    Link,
    /// A kind this build does not know.
    #[serde(other)]
    Other,
}

/// A run of changed lines with context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHunk {
    /// What the hunk changes (path and changed lines, not their position), as
    /// 16 hex digits: the same change keeps its id when lines above it move,
    /// across staging and engine restarts.
    pub id: String,
    /// First line on the old side (0 for an empty side).
    pub old_start: u32,
    /// Lines on the old side.
    pub old_lines: u32,
    /// First line on the new side.
    pub new_start: u32,
    /// Lines on the new side.
    pub new_lines: u32,
    /// The heading git printed after `@@` (function or section), if any.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub section: String,
    /// The lines, each a kind character and the text without its ending:
    /// `' '` unchanged, `'+'` added, `'-'` removed. Numbers follow from
    /// `old_start` and `new_start`: an unchanged line counts on both sides.
    pub lines: Vec<String>,
    /// The lines with a line ending end in CR LF.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub crlf: bool,
    /// Indexes (in `lines`) of lines that end their side without a line ending.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub no_newline: Vec<u32>,
    /// What the user decided about this change before, if anything; kept
    /// across engine restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<HunkMark>,
}

/// The changes of one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitFileDiff {
    /// Path from the top of the working tree, `/`-separated.
    pub path: String,
    /// The path before a rename or the source of a copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// How it changed.
    pub status: GitFileStatus,
    /// Renames and copies: how alike the two files are, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity: Option<u8>,
    /// Text, binary or not read.
    pub content: GitContent,
    /// Hunks, in order.
    #[serde(default)]
    pub hunks: Vec<GitHunk>,
    /// Hunks were left out because of a size limit.
    #[serde(default)]
    pub truncated: bool,
    /// Pass it back to `git.apply`: the action is refused with `changed` if
    /// the file no longer has this diff.
    pub revision: String,
}

/// Result of `git.diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiff {
    /// What was compared.
    pub target: DiffTarget,
    /// For `base`: the revision compared against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Changed files in git's order, then untracked ones.
    pub files: Vec<GitFileDiff>,
    /// The diff went past the size limit: some files have no or fewer hunks.
    #[serde(default)]
    pub truncated: bool,
}

/// What `git.apply` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyAction {
    /// Accept: put the change into the index (an `unstaged` diff).
    Stage,
    /// Take the change back out of the index; the file keeps it (a `staged` diff).
    Unstage,
    /// Reject: undo the change in the working tree (an `unstaged` diff). Needs
    /// `confirmed: true`.
    Discard,
}

/// Parameters of `git.apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitApply {
    /// The session.
    pub session_id: SessionId,
    /// The diff the file was shown in: `unstaged` (absent) or `staged`.
    #[serde(default, skip_serializing_if = "DiffTarget::is_unstaged")]
    pub target: DiffTarget,
    /// The file, as `git.diff` named it.
    pub path: String,
    /// One hunk, by its index in the file's `hunks`; the whole file when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk: Option<u32>,
    /// The file's `revision` from the diff that was shown.
    pub revision: String,
    /// What to do.
    pub action: ApplyAction,
    /// `discard` only: the user saw what will be lost and agreed.
    #[serde(default)]
    pub confirmed: bool,
}

/// Parameters of `git.commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommit {
    /// The session.
    pub session_id: SessionId,
    /// The commit message (up to 1 MiB).
    pub message: String,
}

/// Result of `git.commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitted {
    /// Full hash of the new commit.
    pub oid: String,
}

/// A local branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranch {
    /// Name without `refs/heads/`.
    pub name: String,
    /// Commit it points at.
    pub oid: String,
    /// Checked out in this working tree.
    #[serde(default)]
    pub current: bool,
    /// Upstream, e.g. `origin/main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
}

/// Result of `git.branches`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranches {
    /// Local branches by name.
    pub branches: Vec<GitBranch>,
    /// More than [`MAX_BRANCHES`]: the rest were left out.
    #[serde(default)]
    pub truncated: bool,
}

/// Parameters of `git.switch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitSwitch {
    /// The session.
    pub session_id: SessionId,
    /// A local branch.
    pub branch: String,
}

/// Parameters of `git.branch_create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchCreate {
    /// The session.
    pub session_id: SessionId,
    /// Name of the new branch.
    pub name: String,
    /// Where it starts; `HEAD` when absent. The working tree stays where it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

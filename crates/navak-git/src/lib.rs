//! Git worktrees for sessions, on Windows, through the system `git`.
//!
//! A session can work in its own worktree so that two sessions in one repository do not
//! touch each other's files. This crate makes and removes those worktrees; it does not know
//! about sessions, the protocol or the window.
//!
//! - [`env`]: checks before the first worktree: git version, `core.longpaths`, whether
//!   junctions and symbolic links can be made without administrator rights, path lengths.
//! - [`Worktrees`]: creation (`git worktree add --lock`, copied files, junctions for cache
//!   folders), the report of unsaved work, removal, the start-up sweep and the `keep_count`
//!   policy.
//! - [`names`]: the checks every outside name and relative path goes through.
//! - [`Repo`]: one working tree: [`Repo::status`], [`Repo::branches`], [`Repo::log`],
//!   [`Repo::diff`] split into files and hunks, [`Repo::apply`] to stage, unstage or discard
//!   a hunk or a file, [`Repo::commit`] with the message through stdin,
//!   [`Repo::create_branch`] and [`Repo::switch`]. Nothing here reaches a remote.
//!
//! Git always runs as a child process with its arguments as a list (no shell, no libgit2),
//! started through `navak_win::spawn` so no console window appears, with
//! `core.fsmonitor=false` so a repository's config cannot make Navak run a program. Every
//! call blocks until git exits or [`Git::timeout`] passes; then git and everything it
//! started are ended.

#![warn(missing_docs)]

mod apply;
mod diff;
pub mod env;
mod error;
mod git;
pub mod names;
mod repo;
mod worktree;

pub use apply::{Action, Part};
pub use diff::{
    Content, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_TOTAL_BYTES, Diff, DiffOptions, DiffTarget,
    FileDiff, FileStatus, Hunk, Line, LineKind,
};
pub use error::Error;
pub use git::{DEFAULT_COMMIT_TIMEOUT, DEFAULT_TIMEOUT, Git};
pub use names::RelPath;
pub use repo::{
    Branch, BranchState, Change, LogEntry, MAX_LOG, MAX_MESSAGE_BYTES, Repo, Status, StatusEntry,
};
pub use worktree::{
    Candidate, CleanupPlan, Commit, CreateRequest, Created, DEFAULT_KEEP_COUNT, MAX_COPY_BYTES,
    MAX_LISTED, PendingChanges, ProcessesStopped, RECORD_FILE, Removal, RemoveOptions, SkipReason,
    State, SweepReport, WORKTREES_DIR, Worktree, Worktrees,
};

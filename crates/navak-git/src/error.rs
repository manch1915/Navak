//! The one error type of the crate.

use std::io;
use std::path::{Path, PathBuf};

use crate::env::{GitVersion, PathTooLong};
use crate::worktree::PendingChanges;

/// Everything that can go wrong in this crate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The `git` program could not be started at all (not installed, not on `PATH`).
    #[error("could not start git: {0}")]
    Spawn(#[source] io::Error),
    /// `git` ran and reported failure.
    #[error("git {command} failed ({status}): {stderr}")]
    Git {
        /// The git subcommand, for example `worktree add`.
        command: String,
        /// Exit code, or `-1` when git was ended without one.
        status: i32,
        /// What git wrote to stderr, trimmed and shortened.
        stderr: String,
    },
    /// `git` printed something this crate does not understand.
    #[error("unexpected output from git {command}")]
    Parse {
        /// The git subcommand whose output did not parse.
        command: String,
    },
    /// The installed `git` lacks a feature this crate relies on.
    #[error("git {found} is too old, {required} or newer is needed")]
    GitTooOld {
        /// Version found on the machine.
        found: GitVersion,
        /// Oldest version this crate works with.
        required: GitVersion,
    },
    /// A name or relative path from outside failed validation; nothing was run.
    #[error("invalid {what}: {reason}")]
    InvalidInput {
        /// What was being checked: `"id"`, `"slug"`, `"path"`, `"base"`, `"branch"`,
        /// `"message"`, `"action"`, `"hunk"`.
        what: &'static str,
        /// Why it was refused.
        reason: &'static str,
    },
    /// The directory is not inside a git working tree.
    #[error("not a git working tree")]
    NotARepository,
    /// The repository has submodules, which `git worktree` supports only partly.
    #[error("the repository has submodules, which worktrees do not support well")]
    Submodules,
    /// The branch for this task exists already; branch names never repeat.
    #[error("branch {0} already exists")]
    BranchExists(String),
    /// Paths inside the future worktree would be longer than Windows allows.
    #[error(transparent)]
    PathTooLong(#[from] PathTooLong),
    /// The worktree has changed or untracked files and removal was not forced.
    #[error("the worktree has unsaved work")]
    NotClean(Box<PendingChanges>),
    /// The worktree directory is gone.
    #[error("the worktree directory no longer exists")]
    Missing,
    /// A directory under the worktree root is not one this crate created.
    #[error("not a worktree made by Navak: {0}")]
    NotOurs(PathBuf),
    /// Git ran past [`crate::Git::timeout`]; it and everything it started were ended.
    #[error("git {command} took longer than {seconds} s and was stopped")]
    Timeout {
        /// The git subcommand.
        command: String,
        /// The limit, in whole seconds.
        seconds: u64,
    },
    /// A commit ran past [`crate::Git::commit_timeout`], nearly always in a hook such as a
    /// `pre-commit` check; git and everything it started were ended.
    #[error(
        "the checks before the commit did not finish in {seconds} s and were stopped{}",
        lock_note(.lock_left.as_deref())
    )]
    CommitTimeout {
        /// The limit, in whole seconds.
        seconds: u64,
        /// An index lock still in place, which blocks git until it is deleted: one not
        /// certainly left by the stopped commit is never removed.
        lock_left: Option<PathBuf>,
    },
    /// The file is no longer what the diff showed; take the diff again before acting.
    #[error("{0} has changed since the diff was taken")]
    Changed(String),
    /// Discarding changes was asked for without the caller's confirmation; nothing was done.
    #[error("discarding changes needs confirmation")]
    NotConfirmed,
    /// Switching branches would overwrite these files' unsaved changes; git refused.
    #[error("unsaved changes would be overwritten: {}", .0.join(", "))]
    LocalChanges(Vec<String>),
    /// Nothing is staged, so there is nothing to commit.
    #[error("nothing is staged to commit")]
    NothingToCommit,
    /// No local branch has this name.
    #[error("no branch named {0}")]
    NoSuchBranch(String),
    /// A file system operation failed.
    #[error("{op} {path}: {source}")]
    Io {
        /// What was being done, for example `"create"` or `"copy"`.
        op: &'static str,
        /// The path it was done to.
        path: PathBuf,
        /// The OS error.
        #[source]
        source: io::Error,
    },
    /// Creating or removing a junction failed.
    #[error("junction {path}: {source}")]
    Link {
        /// The junction path.
        path: PathBuf,
        /// The Windows error.
        #[source]
        source: navak_win::Error,
    },
}

fn lock_note(lock: Option<&Path>) -> String {
    lock.map(|path| {
        format!(
            "; {} is still there and git in this folder fails until it is deleted",
            path.display()
        )
    })
    .unwrap_or_default()
}

impl Error {
    pub(crate) fn io(op: &'static str, path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            op,
            path: path.into(),
            source,
        }
    }

    pub(crate) fn invalid(what: &'static str, reason: &'static str) -> Self {
        Self::InvalidInput { what, reason }
    }
}

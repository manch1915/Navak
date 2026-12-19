//! One repository: status, branches, log, commit, creating and switching branches.
//!
//! Every call runs the system git at the top of the working tree. Names from outside
//! (branches, start points, commit messages) are checked before git sees them; nothing here
//! talks to a remote.

use std::fs;
use std::io;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::Error;
use crate::git::{Git, Input, Outcome, Stopped, failed};
use crate::names::{check_base, check_branch};

/// Longest commit message accepted, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
/// Most commits [`Repo::log`] returns.
pub const MAX_LOG: usize = 1000;
/// File times come from a clock that lags the precise one by up to a timer tick (about
/// 16 ms); a lock made just after the commit started may carry a slightly earlier time.
const CLOCK_SLACK: Duration = Duration::from_millis(50);

/// A git working tree, found from any directory inside it.
#[derive(Debug, Clone)]
pub struct Repo {
    pub(crate) git: Git,
    pub(crate) top: PathBuf,
}

/// Where `HEAD` is and how it relates to its upstream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct BranchState {
    /// The commit `HEAD` points at; `None` in a repository without commits.
    pub oid: Option<String>,
    /// The current branch; `None` when `HEAD` is detached.
    pub head: Option<String>,
    /// The upstream branch, such as `origin/main`, if one is set.
    pub upstream: Option<String>,
    /// Commits ahead of the upstream, when it exists.
    pub ahead: Option<u32>,
    /// Commits behind the upstream, when it exists.
    pub behind: Option<u32>,
}

/// The state of one side (index or working tree) of a status entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Change {
    /// No change on this side.
    Unmodified,
    /// Content changed.
    Modified,
    /// The kind of file changed (file, link, submodule).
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
    /// Not tracked and not ignored.
    Untracked,
    /// Ignored.
    Ignored,
}

impl Change {
    fn from_code(code: char) -> Self {
        match code {
            'M' => Self::Modified,
            'T' => Self::TypeChanged,
            'A' => Self::Added,
            'D' => Self::Deleted,
            'R' => Self::Renamed,
            'C' => Self::Copied,
            'U' => Self::Unmerged,
            _ => Self::Unmodified,
        }
    }
}

/// One path in [`Status`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StatusEntry {
    /// Path from the top of the working tree, `/`-separated; an untracked directory ends
    /// with `/`.
    pub path: String,
    /// The former path of a rename or the source of a copy.
    pub orig_path: Option<String>,
    /// Change between `HEAD` and the index.
    pub index: Change,
    /// Change between the index and the working tree.
    pub worktree: Change,
}

/// `git status`: the branch and every changed, untracked or conflicted path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Status {
    /// Branch and upstream.
    pub branch: BranchState,
    /// Paths in git's order.
    pub entries: Vec<StatusEntry>,
}

impl Status {
    /// Whether nothing is changed, staged, untracked or conflicted.
    pub fn is_clean(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A local branch.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Branch {
    /// Name without `refs/heads/`.
    pub name: String,
    /// Commit it points at.
    pub oid: String,
    /// Whether it is checked out here.
    pub current: bool,
    /// Upstream, such as `origin/main`.
    pub upstream: Option<String>,
}

/// One commit of [`Repo::log`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LogEntry {
    /// Full hash.
    pub oid: String,
    /// Author name.
    pub author: String,
    /// Author time, seconds since the Unix epoch.
    pub time: i64,
    /// First line of the message.
    pub subject: String,
}

impl Repo {
    /// The working tree that contains `dir`.
    pub fn open(git: Git, dir: &Path) -> Result<Self, Error> {
        if !dir.is_dir() {
            return Err(Error::NotARepository);
        }
        let run = git.run(Some(dir), &["rev-parse", "--show-toplevel"])?;
        let text = String::from_utf8_lossy(&run.stdout).trim().to_owned();
        if run.code != 0 || text.is_empty() {
            return Err(Error::NotARepository);
        }
        Ok(Self {
            git,
            top: PathBuf::from(text.replace('/', "\\")),
        })
    }

    /// The top directory of the working tree.
    pub fn root(&self) -> &Path {
        &self.top
    }

    pub(crate) fn ok(&self, args: &[&str]) -> Result<Vec<u8>, Error> {
        self.git.ok(Some(&self.top), args)
    }

    /// `git status --porcelain=v2 -z --branch`, untracked directories shown as one entry.
    pub fn status(&self) -> Result<Status, Error> {
        let out = self.ok(&[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=normal",
            "--find-renames",
        ])?;
        parse_status(&out).ok_or_else(|| Error::Parse {
            command: "status".to_owned(),
        })
    }

    /// Local branches, sorted by name.
    pub fn branches(&self) -> Result<Vec<Branch>, Error> {
        let out = self.ok(&[
            "for-each-ref",
            "--format=%(refname)%1f%(objectname)%1f%(HEAD)%1f%(upstream:short)%00",
            "refs/heads/",
        ])?;
        Ok(parse_branches(&out))
    }

    /// The last `count` commits of `HEAD` (at most [`MAX_LOG`]), newest first; empty in a
    /// repository without commits.
    pub fn log(&self, count: usize) -> Result<Vec<LogEntry>, Error> {
        if self.head_oid()?.is_none() || count == 0 {
            return Ok(Vec::new());
        }
        let limit = format!("--max-count={}", count.min(MAX_LOG));
        let out = self.ok(&[
            "log",
            "-z",
            "--no-show-signature",
            "--format=%H%x1f%an%x1f%at%x1f%s",
            &limit,
            "HEAD",
            "--",
        ])?;
        Ok(parse_log(&out))
    }

    /// The commit `HEAD` points at, `None` without commits.
    pub(crate) fn head_oid(&self) -> Result<Option<String>, Error> {
        let run = self.git.run(
            Some(&self.top),
            &["rev-parse", "--verify", "--quiet", "HEAD"],
        )?;
        let oid = String::from_utf8_lossy(&run.stdout).trim().to_owned();
        Ok((run.code == 0 && !oid.is_empty()).then_some(oid))
    }

    /// Commits what is staged with `message` and returns the new commit's hash.
    ///
    /// The message goes to git through stdin (`commit -F -`), never as an argument, so it
    /// does not show in the process list. Lines starting with `#` are kept; surrounding
    /// blank lines and trailing spaces are trimmed. The repository's hooks (`pre-commit`,
    /// `commit-msg`) run as they would for a commit made by hand, within
    /// [`Git::commit_timeout`]; past it they are ended with git, a `.git/index.lock` that
    /// they left is removed and the call fails with [`Error::CommitTimeout`].
    pub fn commit(&self, message: &str) -> Result<String, Error> {
        if message.trim().is_empty() {
            return Err(Error::invalid("message", "empty"));
        }
        if message.len() > MAX_MESSAGE_BYTES {
            return Err(Error::invalid("message", "too long"));
        }
        if message.contains('\0') {
            return Err(Error::invalid("message", "has a NUL character"));
        }
        let args = ["commit", "--quiet", "--cleanup=whitespace", "--file=-"];
        let limit = self.git.commit_limit();
        let started = SystemTime::now();
        let outcome = self.git.exec(
            Some(&self.top),
            &args,
            Input {
                stdin: Some(message.as_bytes()),
                max_stdout: None,
            },
            limit,
        )?;
        let run = match outcome {
            Outcome::Done(run) => run,
            Outcome::TimedOut(stopped) => {
                return Err(Error::CommitTimeout {
                    seconds: limit.as_secs(),
                    lock_left: self.clear_index_lock(started, &stopped),
                });
            }
        };
        if run.code != 0 {
            let staged = self
                .git
                .run(Some(&self.top), &["diff", "--cached", "--quiet", "--"])?;
            if staged.code == 0 {
                return Err(Error::NothingToCommit);
            }
            return Err(failed(&args, run));
        }
        self.head_oid()?.ok_or_else(|| Error::Parse {
            command: "commit".to_owned(),
        })
    }

    /// Removes the index lock that a commit ended at its time limit left behind (a hook's
    /// own `git add`, for example, dies holding it), so git keeps working in this tree.
    /// Returns the lock's path when one is still there.
    ///
    /// Only a lock that is certainly ours goes: the ended tree is confirmed gone, the file
    /// was made between the start of the commit and the moment the tree was ended, and no
    /// process has it open. Anything else may be a live git of the agent or the owner, and
    /// removing that lock could break its write of the index.
    fn clear_index_lock(&self, started: SystemTime, stopped: &Stopped) -> Option<PathBuf> {
        let rel = self
            .git
            .text(Some(&self.top), &["rev-parse", "--git-path", "index.lock"])
            .ok()?;
        let path = self.top.join(rel.replace('/', "\\"));
        let meta = fs::symlink_metadata(&path).ok()?;
        // The write time, not the creation time: NTFS hands a file re-created under a name
        // deleted moments before (git takes and drops this lock several times per commit)
        // the creation time of the old one.
        let made = meta.modified().ok();
        let ours = stopped.ended
            && meta.is_file()
            && made.is_some_and(|made| made_by_the_run(made, started, stopped.at))
            && !is_open(&path);
        if !ours {
            return Some(path);
        }
        match fs::remove_file(&path) {
            Ok(()) => None,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => Some(path),
        }
    }

    fn branch_exists(&self, name: &str) -> Result<bool, Error> {
        let reference = format!("refs/heads/{name}");
        let run = self.git.run(
            Some(&self.top),
            &["show-ref", "--verify", "--quiet", &reference],
        )?;
        Ok(run.code == 0)
    }

    /// Creates branch `name` at `start` (a revision; `HEAD` when `None`) without switching
    /// to it and without an upstream.
    pub fn create_branch(&self, name: &str, start: Option<&str>) -> Result<(), Error> {
        check_branch(name)?;
        if let Some(start) = start {
            check_base(start)?;
        }
        if self.branch_exists(name)? {
            return Err(Error::BranchExists(name.to_owned()));
        }
        let mut args = vec!["branch", "--no-track", name];
        args.extend(start);
        self.ok(&args)?;
        Ok(())
    }

    /// Switches the working tree to the local branch `name`.
    ///
    /// When git refuses because unsaved changes would be overwritten, the error is
    /// [`Error::LocalChanges`] with those files; nothing is changed.
    pub fn switch(&self, name: &str) -> Result<(), Error> {
        check_branch(name)?;
        if !self.branch_exists(name)? {
            return Err(Error::NoSuchBranch(name.to_owned()));
        }
        let args = ["switch", "--quiet", "--no-guess", name];
        let run = self.git.run(Some(&self.top), &args)?;
        if run.code == 0 {
            return Ok(());
        }
        let blocked = self.blocking_changes(name).unwrap_or_default();
        if blocked.is_empty() {
            return Err(failed(&args, run));
        }
        Err(Error::LocalChanges(blocked))
    }

    /// Changed or untracked files that the commit of `branch` would replace: why a switch
    /// was refused, worked out without reading git's (translated) message.
    fn blocking_changes(&self, branch: &str) -> Result<Vec<String>, Error> {
        let status = self.status()?;
        let target = format!("refs/heads/{branch}");
        let touched = match &status.branch.oid {
            Some(_) => self.ok(&[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "HEAD",
                &target,
                "--",
            ])?,
            None => self.ok(&["ls-tree", "-r", "-z", "--name-only", &target, "--"])?,
        };
        let touched: Vec<String> = touched
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
        let mut blocked = Vec::new();
        for entry in &status.entries {
            let hit = |file: &String| {
                file == &entry.path || (entry.path.ends_with('/') && file.starts_with(&entry.path))
            };
            for file in touched.iter().filter(|f| hit(f)) {
                if !blocked.contains(file) {
                    blocked.push(file.clone());
                }
            }
        }
        Ok(blocked)
    }
}

fn parse_status(out: &[u8]) -> Option<Status> {
    let mut status = Status::default();
    let mut records = out
        .split(|b| *b == 0)
        .filter(|r| !r.is_empty())
        .map(|r| String::from_utf8_lossy(r).into_owned());
    while let Some(record) = records.next() {
        if let Some(header) = record.strip_prefix("# ") {
            let (key, value) = header.split_once(' ')?;
            let branch = &mut status.branch;
            match key {
                "branch.oid" => branch.oid = (value != "(initial)").then(|| value.to_owned()),
                "branch.head" => branch.head = (value != "(detached)").then(|| value.to_owned()),
                "branch.upstream" => branch.upstream = Some(value.to_owned()),
                "branch.ab" => {
                    let (ahead, behind) = value.split_once(' ')?;
                    branch.ahead = ahead.strip_prefix('+')?.parse().ok();
                    branch.behind = behind.strip_prefix('-')?.parse().ok();
                }
                _ => {}
            }
            continue;
        }
        let kind = record.chars().next()?;
        let entry = match kind {
            '1' | '2' | 'u' => {
                let fields = match kind {
                    '1' => 9,
                    '2' => 10,
                    _ => 11,
                };
                let parts: Vec<&str> = record.splitn(fields, ' ').collect();
                if parts.len() != fields {
                    return None;
                }
                let mut xy = parts[1].chars();
                let (x, y) = (xy.next()?, xy.next()?);
                let path = parts[fields - 1].to_owned();
                let orig_path = if kind == '2' {
                    Some(records.next()?)
                } else {
                    None
                };
                StatusEntry {
                    path,
                    orig_path,
                    index: Change::from_code(x),
                    worktree: Change::from_code(y),
                }
            }
            '?' | '!' => {
                let change = if kind == '?' {
                    Change::Untracked
                } else {
                    Change::Ignored
                };
                StatusEntry {
                    path: record.get(2..)?.to_owned(),
                    orig_path: None,
                    index: change,
                    worktree: change,
                }
            }
            _ => return None,
        };
        status.entries.push(entry);
    }
    Some(status)
}

fn parse_branches(out: &[u8]) -> Vec<Branch> {
    out.split(|b| *b == 0)
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let record = record.trim_start_matches('\n');
            let mut fields = record.split('\u{1f}');
            let name = fields.next()?.strip_prefix("refs/heads/")?.to_owned();
            let oid = fields.next()?.to_owned();
            let current = fields.next()? == "*";
            let upstream = fields.next().filter(|u| !u.is_empty()).map(str::to_owned);
            Some(Branch {
                name,
                oid,
                current,
                upstream,
            })
        })
        .collect()
}

fn parse_log(out: &[u8]) -> Vec<LogEntry> {
    out.split(|b| *b == 0)
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let record = record.trim_start_matches('\n');
            let mut fields = record.splitn(4, '\u{1f}');
            Some(LogEntry {
                oid: fields.next()?.to_owned(),
                author: fields.next()?.to_owned(),
                time: fields.next()?.parse().ok()?,
                subject: fields.next()?.to_owned(),
            })
        })
        .collect()
}

/// Whether a file made at `made` falls inside a run that started at `started` and was
/// ended at `stopped`.
fn made_by_the_run(made: SystemTime, started: SystemTime, stopped: SystemTime) -> bool {
    let earliest = started.checked_sub(CLOCK_SLACK).unwrap_or(started);
    made >= earliest && made <= stopped
}

/// Whether some process holds `path` open: opening it with no sharing then fails.
fn is_open(path: &Path) -> bool {
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .is_err()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_lock_made_during_the_run_should_count_as_ours() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let stopped = started + Duration::from_secs(10);
        assert!(made_by_the_run(
            started + Duration::from_secs(1),
            started,
            stopped
        ));
        assert!(made_by_the_run(
            started - Duration::from_millis(20),
            started,
            stopped
        ));
        assert!(made_by_the_run(stopped, started, stopped));
        // Older than the run: another git's lock.
        assert!(!made_by_the_run(
            started - Duration::from_secs(1),
            started,
            stopped
        ));
        // Made after the tree was ended: another git's lock.
        assert!(!made_by_the_run(
            stopped + Duration::from_millis(1),
            started,
            stopped
        ));
    }

    #[test]
    fn a_held_file_should_be_seen_as_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.lock");
        fs::write(&path, b"").unwrap();
        assert!(!is_open(&path));
        let held = fs::File::open(&path).unwrap();
        assert!(is_open(&path));
        drop(held);
        assert!(!is_open(&path));
    }

    #[test]
    fn status_records_should_parse_with_spaces_and_renames() {
        let out = b"# branch.oid abc\0# branch.head main\0# branch.upstream origin/main\0\
# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 aaa aaa my file.txt\0\
2 R. N... 100644 100644 100644 aaa aaa R100 new name.txt\0old name.txt\0\
u UU N... 100644 100644 100644 100644 a b c conflict.txt\0? new dir/\0";
        let status = parse_status(out).unwrap();
        assert_eq!(status.branch.head.as_deref(), Some("main"));
        assert_eq!(status.branch.ahead, Some(2));
        assert_eq!(status.branch.behind, Some(1));
        assert_eq!(status.entries.len(), 4);
        assert_eq!(status.entries[0].path, "my file.txt");
        assert_eq!(status.entries[0].worktree, Change::Modified);
        assert_eq!(status.entries[1].path, "new name.txt");
        assert_eq!(status.entries[1].orig_path.as_deref(), Some("old name.txt"));
        assert_eq!(status.entries[1].index, Change::Renamed);
        assert_eq!(status.entries[2].index, Change::Unmerged);
        assert_eq!(status.entries[3].path, "new dir/");
        assert_eq!(status.entries[3].worktree, Change::Untracked);
    }

    #[test]
    fn a_status_without_commits_or_branch_should_say_so() {
        let status = parse_status(b"# branch.oid (initial)\0# branch.head (detached)\0").unwrap();
        assert_eq!(status.branch.oid, None);
        assert_eq!(status.branch.head, None);
        assert!(status.is_clean());
    }

    #[test]
    fn log_and_branch_records_should_parse() {
        let log = parse_log(b"abc\x1fA B\x1f1700000000\x1fsubj \x1f x\0\ndef\x1fC\x1f1\x1fs2\0");
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].subject, "subj \u{1f} x");
        assert_eq!(log[1].time, 1);
        let branches = parse_branches(
            b"refs/heads/main\x1fabc\x1f*\x1forigin/main\0\nrefs/heads/x\x1fdef\x1f \x1f\0\n",
        );
        assert_eq!(branches.len(), 2);
        assert!(branches[0].current);
        assert_eq!(branches[0].upstream.as_deref(), Some("origin/main"));
        assert!(!branches[1].current);
        assert_eq!(branches[1].upstream, None);
    }
}

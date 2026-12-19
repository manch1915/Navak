//! Worktrees for sessions: creation, listing, the report of unsaved work, and cleanup.
//!
//! Layout: `<data>\worktrees\<4 hex>\<repo>` holds the checkout, and
//! `<data>\worktrees\<4 hex>\navak-worktree.json` the record of what this crate did there
//! (repository, branch, base commit, junctions made, state). The short bucket keeps paths
//! far from `MAX_PATH`; the record lets cleanup find its junctions and finish an interrupted
//! removal on the next start.
//!
//! Life of a worktree:
//! 1. [`Worktrees::create`] runs `git worktree add --lock -b navak/<id>-<slug>`, copies the
//!    listed files and links the listed cache directories with junctions. The worktree stays
//!    locked so that a `git worktree prune` from anywhere cannot take it away mid-start.
//! 2. The caller starts the session there and then calls [`Worktrees::unlock`].
//! 3. [`Worktrees::pending`] reports changed and untracked files and commits not on any
//!    remote, for the owner to see before removal.
//! 4. [`Worktrees::remove`] needs the caller's word that the session's processes have
//!    stopped ([`ProcessesStopped`]). It removes the junctions without entering them, then
//!    runs `git worktree remove` (with `--force` only when asked). If a file is still held
//!    open, the worktree is left as a leftover and [`Worktrees::sweep`] finishes the job on
//!    the next start, together with `git worktree prune`, unless the leftover holds work
//!    made after the removal was decided: then it becomes active again.
//! 5. [`Worktrees::plan_cleanup`] applies the `keep_count` policy: it lists what is over
//!    the limit, split into clean worktrees and ones the owner has to decide about.

use std::collections::BTreeSet;
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::Read as _;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::Error;
use crate::env::{self, PathBudget};
use crate::git::Git;
use crate::names::{self, RelPath};

/// Name of the record file in each bucket.
pub const RECORD_FILE: &str = "navak-worktree.json";
/// Name of the folder under the data folder that holds all worktrees.
pub const WORKTREES_DIR: &str = "worktrees";
/// Default number of worktrees to keep, as Codex does.
pub const DEFAULT_KEEP_COUNT: usize = 15;
/// Largest file [`CreateRequest::copy_files`] copies; bigger ones are skipped.
pub const MAX_COPY_BYTES: u64 = 16 * 1024 * 1024;
/// Most entries of each kind kept in a [`PendingChanges`]; the totals count all.
pub const MAX_LISTED: usize = 200;
/// Largest record file read back.
const MAX_RECORD_BYTES: u64 = 64 * 1024;
/// Most entries the sweep looks at in a leftover git no longer reads before it treats the
/// leftover as holding new work.
const MAX_WALK: usize = 100_000;
/// Format of the record file.
const RECORD_VERSION: u32 = 1;
/// Tries at finding a free bucket before giving up.
const BUCKET_TRIES: usize = 64;

/// Four random hex digits.
pub(crate) fn random_hex() -> String {
    // `RandomState` is seeded from the OS per instance, which is all the randomness a
    // bucket name needs; the time keeps two calls in one instance apart anyway.
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
    );
    format!("{:04x}", hasher.finish() & 0xFFFF)
}

fn is_bucket_name(name: &str) -> bool {
    name.len() == 4 && name.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

/// Where a worktree is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Being created; seen at start only after a crash, and then cleaned up.
    Creating,
    /// Ready for a session (locked until [`Worktrees::unlock`]).
    Active,
    /// Removal started and did not finish; [`Worktrees::sweep`] retries it.
    Removing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    version: u32,
    repo: PathBuf,
    name: String,
    branch: String,
    base: String,
    links: Vec<String>,
    copied: Vec<String>,
    created_ms: u64,
    state: State,
    #[serde(default)]
    forced: bool,
    /// When the owner's removal was decided, milliseconds since the Unix epoch. A forced
    /// removal discards only what existed then; files written later stop the sweep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decided_ms: Option<u64>,
}

/// A worktree made by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Worktree {
    /// The checkout: `<root>\<bucket>\<repo>`.
    pub path: PathBuf,
    /// The bucket folder that holds the checkout and the record.
    pub bucket: PathBuf,
    /// Top folder of the repository it was made from.
    pub repo: PathBuf,
    /// Its branch, `navak/<id>-<slug>`.
    pub branch: String,
    /// Full hash of the commit it started from.
    pub base: String,
    /// Directories linked to the repository's own by junctions.
    pub links: Vec<RelPath>,
    /// Files copied from the repository.
    pub copied: Vec<RelPath>,
    /// Creation time, milliseconds since the Unix epoch.
    pub created_ms: u64,
    /// Where it is in its life.
    pub state: State,
}

/// What to create.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CreateRequest {
    /// Any folder inside the repository's working tree.
    pub repo: PathBuf,
    /// Task or session id; see [`names::check_id`].
    pub id: String,
    /// Short name for the branch; see [`names::check_slug`] and [`names::slugify`].
    pub slug: String,
    /// Revision to start from; `HEAD` when `None`.
    pub base: Option<String>,
    /// Files to copy from the repository when they exist, for example `.env`.
    pub copy_files: Vec<String>,
    /// Directories to link with a junction when they exist, for example `node_modules`.
    pub link_dirs: Vec<String>,
}

impl CreateRequest {
    /// A request with no base, no copies and no links.
    pub fn new(repo: impl Into<PathBuf>, id: impl Into<String>, slug: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            id: id.into(),
            slug: slug.into(),
            base: None,
            copy_files: Vec::new(),
            link_dirs: Vec::new(),
        }
    }

    /// Starts from `base` instead of `HEAD`.
    #[must_use]
    pub fn base(mut self, base: impl Into<String>) -> Self {
        self.base = Some(base.into());
        self
    }

    /// Files to copy.
    #[must_use]
    pub fn copy_files<S: Into<String>>(mut self, files: impl IntoIterator<Item = S>) -> Self {
        self.copy_files = files.into_iter().map(Into::into).collect();
        self
    }

    /// Directories to link.
    #[must_use]
    pub fn link_dirs<S: Into<String>>(mut self, dirs: impl IntoIterator<Item = S>) -> Self {
        self.link_dirs = dirs.into_iter().map(Into::into).collect();
        self
    }
}

/// Why a listed file or directory was not copied or linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Not in the repository.
    Missing,
    /// Not a regular file (for copies) or not a real directory (for links), for example a
    /// link itself.
    WrongKind,
    /// The checkout already has something at that path (a tracked file or folder).
    Exists,
    /// Bigger than [`MAX_COPY_BYTES`].
    TooBig,
    /// Leads outside the repository or the worktree through a link on the way.
    Outside,
    /// A directory to link that git does not ignore: git on Windows walks into a junction,
    /// so its files would show up as untracked and could be committed.
    NotIgnored,
}

/// Result of [`Worktrees::create`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Created {
    /// The new worktree, still locked.
    pub worktree: Worktree,
    /// Listed entries that were left out, and why.
    pub skipped: Vec<(RelPath, SkipReason)>,
    /// Path lengths of the checkout; [`PathBudget::over_max_path`] is worth a warning.
    pub budget: PathBudget,
}

/// A commit that exists only locally.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Commit {
    /// Full hash.
    pub sha: String,
    /// First line of the message.
    pub subject: String,
}

/// Work in a worktree that removal could lose, for the owner to see first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PendingChanges {
    /// Tracked files that are modified, added, deleted or renamed (first [`MAX_LISTED`]).
    pub changed: Vec<String>,
    /// All of them.
    pub changed_total: usize,
    /// Untracked files that are not ignored (first [`MAX_LISTED`]).
    pub untracked: Vec<String>,
    /// All of them.
    pub untracked_total: usize,
    /// Commits of the branch on no remote (first [`MAX_LISTED`]). Removing the worktree does
    /// not lose them: the branch is kept while it has commits found on no other branch.
    pub unpushed: Vec<Commit>,
    /// Whether the branch has commits on no other branch and no remote.
    pub has_unique_commits: bool,
}

impl PendingChanges {
    /// No changed and no untracked files: removal loses nothing.
    pub fn files_clean(&self) -> bool {
        self.changed_total == 0 && self.untracked_total == 0
    }

    /// Nothing at all to report: clean files and no unpushed commits.
    pub fn is_empty(&self) -> bool {
        self.files_clean() && self.unpushed.is_empty()
    }
}

/// The caller's statement that every process of the session using the worktree has
/// exited. Stopping them is the session manager's job (it owns their Job Object); this
/// crate only refuses to remove a worktree without the statement.
#[derive(Debug, Clone, Copy)]
pub struct ProcessesStopped {
    _private: (),
}

impl ProcessesStopped {
    /// States that the session's processes have stopped.
    pub fn confirmed() -> Self {
        Self { _private: () }
    }
}

/// How to remove.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct RemoveOptions {
    /// Remove even with changed or untracked files (`git worktree remove --force`). Only on
    /// the owner's explicit request.
    pub force: bool,
}

impl RemoveOptions {
    /// Removal of a clean worktree only.
    pub fn clean_only() -> Self {
        Self { force: false }
    }

    /// Removal that discards changed and untracked files.
    pub fn force() -> Self {
        Self { force: true }
    }
}

/// Result of [`Worktrees::remove`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Removal {
    /// The worktree and its bucket are gone.
    Removed {
        /// Whether the branch was kept because it has commits found nowhere else.
        branch_kept: bool,
    },
    /// Something held a file; the worktree stays a leftover and [`Worktrees::sweep`]
    /// finishes it on the next start.
    Deferred {
        /// What failed.
        reason: String,
    },
}

/// Result of [`Worktrees::sweep`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct SweepReport {
    /// Worktrees whose interrupted creation or removal was finished.
    pub finished: Vec<PathBuf>,
    /// Worktrees that still could not be removed, with the reason.
    pub leftovers: Vec<(PathBuf, String)>,
    /// Folders under the root that this crate does not recognise; left alone.
    pub unknown: Vec<PathBuf>,
    /// Repositories where `git worktree prune` ran.
    pub pruned: Vec<PathBuf>,
    /// Worktrees whose unfinished removal was called off because they hold work made
    /// after it was decided; they are active again for the owner to look at.
    pub returned: Vec<PathBuf>,
}

/// One worktree over the `keep_count` limit.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Candidate {
    /// The worktree.
    pub worktree: Worktree,
    /// Its unsaved work.
    pub pending: PendingChanges,
}

/// Result of [`Worktrees::plan_cleanup`]: nothing is removed by it.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct CleanupPlan {
    /// Over the limit and clean: safe to remove without `--force`.
    pub removable: Vec<Candidate>,
    /// Over the limit with unsaved files: the owner decides.
    pub needs_owner: Vec<Candidate>,
}

/// The worktrees under one data folder.
#[derive(Debug, Clone)]
pub struct Worktrees {
    git: Git,
    root: PathBuf,
}

impl Worktrees {
    /// Worktrees under `<data_dir>\worktrees`, using `git` to run git.
    pub fn new(git: Git, data_dir: &Path) -> Self {
        Self {
            git,
            root: data_dir.join(WORKTREES_DIR),
        }
    }

    /// The folder that holds the buckets.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Creates a worktree for a task; see the module documentation for the steps.
    ///
    /// Checks first, before anything is made: names and lists, git version, a working tree
    /// without submodules, a branch that does not exist yet, and path lengths. If a later
    /// step fails, everything made so far is taken back (junctions, worktree, branch, bucket).
    pub fn create(&self, request: &CreateRequest) -> Result<Created, Error> {
        let branch = names::branch_name(&request.id, &request.slug)?;
        let copies = parse_list(&request.copy_files)?;
        let links = parse_list(&request.link_dirs)?;
        if let Some(base) = &request.base {
            names::check_base(base)?;
        }
        env::git_version(&self.git)?;

        let top = self.toplevel(&request.repo)?;
        if top.join(".gitmodules").exists() {
            return Err(Error::Submodules);
        }
        let base = self.resolve_commit(&top, request.base.as_deref().unwrap_or("HEAD"))?;
        if self.branch_exists(&top, &branch)? {
            return Err(Error::BranchExists(branch));
        }
        let name = names::repo_dir_name(
            &top.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );

        // Path lengths with a placeholder bucket of the same length, before creating anything.
        let long_paths = env::long_paths(&self.git, &top)?;
        let files = self.git.ok(
            Some(&top),
            &["ls-tree", "-r", "-z", "--name-only", "--full-tree", &base],
        )?;
        let files = String::from_utf8_lossy(&files);
        let budget = PathBudget::measure(
            &self.root.join("0000").join(&name),
            files.split('\0').filter(|f| !f.is_empty()),
            long_paths,
        );
        budget.check()?;

        fs::create_dir_all(&self.root).map_err(|e| Error::io("create", &self.root, e))?;
        let bucket = self.new_bucket()?;
        let path = bucket.join(&name);
        let mut record = Record {
            version: RECORD_VERSION,
            repo: top.clone(),
            name,
            branch: branch.clone(),
            base: base.clone(),
            links: Vec::new(),
            copied: Vec::new(),
            created_ms: now_ms(),
            state: State::Creating,
            forced: false,
            decided_ms: None,
        };
        if let Err(error) = write_record(&bucket, &record) {
            let _ = fs::remove_dir_all(&bucket);
            return Err(error);
        }

        let made = self.populate(&top, &path, &branch, &base, &copies, &links, &mut record);
        match made {
            Ok(skipped) => {
                record.state = State::Active;
                if let Err(error) = write_record(&bucket, &record) {
                    self.take_back(&top, &bucket, &path, &branch, &base, &record.links);
                    return Err(error);
                }
                Ok(Created {
                    worktree: worktree_from(&bucket, record)?,
                    skipped,
                    budget,
                })
            }
            Err(error) => {
                self.take_back(&top, &bucket, &path, &branch, &base, &record.links);
                Err(error)
            }
        }
    }

    /// `git worktree add`, copies and links. Fills `record.links` and `record.copied` as it
    /// goes so that a failure can be taken back exactly.
    #[allow(clippy::too_many_arguments)]
    fn populate(
        &self,
        top: &Path,
        path: &Path,
        branch: &str,
        base: &str,
        copies: &[RelPath],
        links: &[RelPath],
        record: &mut Record,
    ) -> Result<Vec<(RelPath, SkipReason)>, Error> {
        let path_arg = path.as_os_str();
        self.git.ok(
            Some(top),
            &[
                "worktree".as_ref(),
                "add".as_ref(),
                "--lock".as_ref(),
                "-b".as_ref(),
                branch.as_ref(),
                "--".as_ref(),
                path_arg,
                base.as_ref(),
            ],
        )?;
        let top_real = canonical(top)?;
        let path_real = canonical(path)?;
        let mut skipped = Vec::new();

        for rel in links {
            let source = rel.under(&top_real);
            let target = rel.under(&path_real);
            if let Some(reason) = link_source_problem(&top_real, &source)? {
                skipped.push((rel.clone(), reason));
                continue;
            }
            if fs::symlink_metadata(&target).is_ok() {
                skipped.push((rel.clone(), SkipReason::Exists));
                continue;
            }
            if !self.is_ignored(&path_real, rel)? {
                skipped.push((rel.clone(), SkipReason::NotIgnored));
                continue;
            }
            if !make_parent_inside(&path_real, &target)? {
                skipped.push((rel.clone(), SkipReason::Outside));
                continue;
            }
            navak_win::junction::create(&target, &source).map_err(|source| Error::Link {
                path: target.clone(),
                source,
            })?;
            record.links.push(rel.as_git());
        }
        // Copies after links: a copy aimed into a linked folder resolves outside the
        // worktree and is skipped instead of writing into the shared cache.
        for rel in copies {
            match copy_one(&top_real, &path_real, rel)? {
                None => record.copied.push(rel.as_git()),
                Some(reason) => skipped.push((rel.clone(), reason)),
            }
        }
        Ok(skipped)
    }

    /// Whether the repository at `repo` still lists `path` as one of its worktrees.
    fn is_registered(&self, repo: &Path, path: &Path) -> bool {
        let Ok(list) = self
            .git
            .ok(Some(repo), &["worktree", "list", "--porcelain"])
        else {
            // Cannot tell: treat as registered, the cautious answer.
            return true;
        };
        let wanted = normalise(path);
        // One field per line; Windows paths cannot hold a line break (`-z` needs git 2.36).
        list.split(|b| *b == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .filter_map(|line| line.strip_prefix(b"worktree "))
            .any(|listed| normalise(Path::new(&*String::from_utf8_lossy(listed))) == wanted)
    }

    /// Whether git in `worktree` ignores the directory `rel`.
    fn is_ignored(&self, worktree: &Path, rel: &RelPath) -> Result<bool, Error> {
        // The trailing slash tells git it is a directory, so `/node_modules/` matches.
        let dir = format!("{}/", rel.as_git());
        let run = self
            .git
            .run(Some(worktree), &["check-ignore", "-q", "--", &dir])?;
        match run.code {
            0 => Ok(true),
            1 => Ok(false),
            status => Err(Error::Git {
                command: "check-ignore".to_owned(),
                status,
                stderr: run.stderr,
            }),
        }
    }

    /// Undoes a failed creation as far as possible; errors are ignored because the original
    /// error is the one worth reporting.
    fn take_back(
        &self,
        top: &Path,
        bucket: &Path,
        path: &Path,
        branch: &str,
        record_base: &str,
        links: &[String],
    ) {
        remove_links(path, links);
        let _ = self.git.run(
            Some(top),
            &[
                "worktree".as_ref(),
                "remove".as_ref(),
                "--force".as_ref(),
                "--force".as_ref(),
                "--".as_ref(),
                path.as_os_str(),
            ],
        );
        // Only the branch this creation made: it still points at the base. A branch that
        // appeared between the check and `worktree add` is someone else's.
        let tip = format!("refs/heads/{branch}");
        let at_base = self
            .git
            .text(Some(top), &["rev-parse", "--verify", "--quiet", &tip])
            .is_ok_and(|sha| sha == record_base);
        if at_base {
            let _ = self.git.run(Some(top), &["branch", "-D", branch]);
        }
        let _ = fs::remove_dir_all(bucket);
        let _ = self.git.run(Some(top), &["worktree", "prune"]);
    }

    /// Unlocks the worktree once its session has started.
    pub fn unlock(&self, worktree: &Worktree) -> Result<(), Error> {
        self.git
            .ok(
                Some(&worktree.repo),
                &[
                    "worktree".as_ref(),
                    "unlock".as_ref(),
                    "--".as_ref(),
                    worktree.path.as_os_str(),
                ],
            )
            .map(drop)
    }

    /// Every worktree with a readable record, oldest first. Folders without one are left
    /// out; [`Worktrees::sweep`] reports them.
    pub fn list(&self) -> Result<Vec<Worktree>, Error> {
        let mut found = Vec::new();
        for bucket in self.buckets()? {
            if let Ok(worktree) = read_record(&bucket).and_then(|r| worktree_from(&bucket, r)) {
                found.push(worktree);
            }
        }
        found.sort_by_key(|w| w.created_ms);
        Ok(found)
    }

    /// Changed and untracked files and unpushed commits of `worktree`. The junctions this
    /// crate made are not counted as untracked files.
    pub fn pending(&self, worktree: &Worktree) -> Result<PendingChanges, Error> {
        if !worktree.path.is_dir() {
            return Err(Error::Missing);
        }
        let mut pending = PendingChanges::default();
        for (code, file) in self.status_entries(worktree)? {
            if code == "?? " {
                pending.untracked_total += 1;
                if pending.untracked.len() < MAX_LISTED {
                    pending.untracked.push(file);
                }
            } else {
                pending.changed_total += 1;
                if pending.changed.len() < MAX_LISTED {
                    pending.changed.push(file);
                }
            }
        }

        let limit = format!("--max-count={}", MAX_LISTED);
        let log = self.git.ok(
            Some(&worktree.path),
            &[
                "log",
                "-z",
                "--format=%H%x1f%s",
                &limit,
                "HEAD",
                "--not",
                &worktree.base,
                "--remotes",
                "--",
            ],
        )?;
        pending.unpushed = parse_log(&log);
        pending.has_unique_commits = self.has_unique_commits(&worktree.path, worktree)?;
        Ok(pending)
    }

    /// Changed and untracked files of `worktree` as `(XY code with its space, path)`.
    /// Untracked entries below this crate's junctions are left out: git on Windows walks
    /// into a junction, and what it finds there is not this worktree's work.
    fn status_entries(&self, worktree: &Worktree) -> Result<Vec<(String, String)>, Error> {
        let status = self.git.ok(
            Some(&worktree.path),
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
        )?;
        let links: BTreeSet<String> = worktree.links.iter().map(RelPath::as_git).collect();
        let mut found = Vec::new();
        let mut entries = status.split(|b| *b == 0).filter(|e| !e.is_empty());
        while let Some(entry) = entries.next() {
            let entry = String::from_utf8_lossy(entry);
            let Some((code, file)) = entry.split_at_checked(3) else {
                continue;
            };
            if code.starts_with('R') || code.starts_with('C') {
                // The original name follows as its own entry.
                entries.next();
            }
            if code == "?? " && links.iter().any(|link| is_at_or_below(file, link)) {
                continue;
            }
            found.push((code.to_owned(), file.to_owned()));
        }
        Ok(found)
    }

    /// Whether a worktree whose removal did not finish holds work that finishing it would
    /// lose, judged by the rules the removal was decided by:
    ///
    /// - a plain removal was allowed only for a worktree without changed or untracked
    ///   files, so any such file now is new;
    /// - a forced one discards the files that existed when it was decided, so only files
    ///   written or created after that count (all of them if the time is not known);
    /// - deleted tracked files lose nothing, their content is in the repository;
    /// - commits that `HEAD` reaches and no branch or remote does (a detached `HEAD`) would
    ///   be lost with the worktree, whatever the decision said.
    ///
    /// When git can no longer read the folder (a failed `git worktree remove` drops it from
    /// git's list), every file left in it is compared with the time of the decision.
    /// Whatever cannot be read counts as new work.
    fn has_new_work(&self, worktree: &Worktree, record: &Record) -> bool {
        let Ok(entries) = self.status_entries(worktree) else {
            return has_file_newer_than(&worktree.path, record.decided_ms);
        };
        let new_file = entries
            .iter()
            .filter(|(code, _)| !is_deletion(code))
            .any(|(_, file)| {
                !record.forced || is_newer_than(&worktree.path.join(file), record.decided_ms)
            });
        if new_file {
            return true;
        }
        let stray = self.git.ok(
            Some(&worktree.path),
            &[
                "rev-list",
                "--max-count=1",
                "HEAD",
                "--not",
                "--branches",
                "--remotes",
                "--",
            ],
        );
        !matches!(stray, Ok(out) if String::from_utf8_lossy(&out).trim().is_empty())
    }

    /// Whether the branch has commits reachable from no other branch, no remote and not
    /// from its base.
    fn has_unique_commits(&self, cwd: &Path, worktree: &Worktree) -> Result<bool, Error> {
        let branch_ref = format!("refs/heads/{}", worktree.branch);
        let exclude = format!(
            "--exclude={}",
            worktree.branch.trim_start_matches("refs/heads/")
        );
        let out = self.git.ok(
            Some(cwd),
            &[
                "rev-list",
                "--max-count=1",
                &branch_ref,
                "--not",
                &worktree.base,
                "--remotes",
                &exclude,
                "--branches",
                "--",
            ],
        )?;
        Ok(!String::from_utf8_lossy(&out).trim().is_empty())
    }

    /// Removes `worktree`; see the module documentation. Without
    /// [`RemoveOptions::force`] a worktree with changed or untracked files is refused with
    /// [`Error::NotClean`], which carries the report. The branch is deleted unless it has
    /// commits found on no other branch and no remote.
    pub fn remove(
        &self,
        worktree: &Worktree,
        options: RemoveOptions,
        _stopped: ProcessesStopped,
    ) -> Result<Removal, Error> {
        let mut record = read_record(&worktree.bucket)?;
        let current = worktree_from(&worktree.bucket, record.clone())?;
        if current.path.is_dir() && !options.force {
            let pending = self.pending(&current)?;
            if !pending.files_clean() {
                return Err(Error::NotClean(Box::new(pending)));
            }
        }
        record.state = State::Removing;
        record.forced = options.force;
        record.decided_ms = Some(now_ms());
        write_record(&worktree.bucket, &record)?;
        let removal = self.finish_removal(&current, options.force);
        if matches!(removal, Removal::Deferred { .. })
            && !options.force
            && self.is_registered(&current.repo, &current.path)
        {
            // Git refused and the worktree is still whole: it stays in use rather than
            // being forced away by the next sweep.
            record.state = State::Active;
            record.decided_ms = None;
            write_record(&worktree.bucket, &record)?;
        }
        Ok(removal)
    }

    /// The part of removal that may be retried: links, `git worktree remove`, branch,
    /// bucket. The decision to remove has been taken and recorded already.
    fn finish_removal(&self, worktree: &Worktree, force: bool) -> Removal {
        let links: Vec<String> = worktree.links.iter().map(RelPath::as_git).collect();
        if let Some(reason) = remove_links(&worktree.path, &links) {
            return Removal::Deferred { reason };
        }
        let repo_ok = worktree.repo.is_dir();
        if worktree.path.exists() {
            if repo_ok {
                let _ = self.git.run(
                    Some(&worktree.repo),
                    &[
                        "worktree".as_ref(),
                        "unlock".as_ref(),
                        "--".as_ref(),
                        worktree.path.as_os_str(),
                    ],
                );
                let mut args: Vec<&std::ffi::OsStr> = vec!["worktree".as_ref(), "remove".as_ref()];
                if force {
                    args.push("--force".as_ref());
                }
                args.push("--".as_ref());
                args.push(worktree.path.as_os_str());
                if let Err(error) = self.git.ok(Some(&worktree.repo), &args)
                    && worktree.path.exists()
                {
                    // Git stops being able to help once a failed try has dropped the worktree
                    // from its list (it does, even when files stay behind). Finish by hand then, or when removal was forced;
                    // otherwise git's refusal (for example a file changed after the check)
                    // stands.
                    let unrecognised = !self.is_registered(&worktree.repo, &worktree.path);
                    if !(force || unrecognised) {
                        return Removal::Deferred {
                            reason: error.to_string(),
                        };
                    }
                    // The links are off, and `remove_dir_all` does not follow reparse points.
                    if let Err(io) = fs::remove_dir_all(&worktree.path) {
                        return Removal::Deferred {
                            reason: format!("{error}; {io}"),
                        };
                    }
                }
            } else if let Err(error) = fs::remove_dir_all(&worktree.path) {
                // The repository is gone, so git cannot help; the links are already off.
                return Removal::Deferred {
                    reason: error.to_string(),
                };
            }
        }
        let mut branch_kept = false;
        if repo_ok {
            let _ = self.git.run(Some(&worktree.repo), &["worktree", "prune"]);
            branch_kept = match self.has_unique_commits(&worktree.repo, worktree) {
                Ok(false) => {
                    let deleted = self
                        .git
                        .run(Some(&worktree.repo), &["branch", "-D", &worktree.branch]);
                    !matches!(deleted, Ok(run) if run.code == 0)
                }
                // Unique commits, or no way to tell: keep the branch.
                _ => true,
            };
        }
        let record = worktree.bucket.join(RECORD_FILE);
        if let Err(error) = fs::remove_file(&record)
            && record.exists()
        {
            return Removal::Deferred {
                reason: error.to_string(),
            };
        }
        // Empty now unless git left something behind; nothing in it is a link any more.
        let _ = fs::remove_dir_all(&worktree.bucket);
        Removal::Removed { branch_kept }
    }

    /// Run at engine start: finishes creations and removals that were interrupted, removes
    /// the records of worktrees whose folder was deleted by hand, and runs
    /// `git worktree prune` in every repository that has worktrees here.
    ///
    /// Before an interrupted removal is finished, the worktree is checked again: one with
    /// work made after the removal was decided is not touched but made active again and
    /// listed in [`SweepReport::returned`]. Junctions the failed attempt already took off
    /// are not put back.
    pub fn sweep(&self) -> Result<SweepReport, Error> {
        let mut report = SweepReport::default();
        let mut repos = BTreeSet::new();
        for bucket in self.buckets()? {
            let read = read_record(&bucket)
                .and_then(|record| Ok((worktree_from(&bucket, record.clone())?, record)));
            let (worktree, mut record) = match read {
                Ok(found) => found,
                Err(_) => {
                    report.unknown.push(bucket);
                    continue;
                }
            };
            if worktree.repo.is_dir() {
                repos.insert(worktree.repo.clone());
            }
            let finish = match worktree.state {
                State::Creating | State::Removing => true,
                State::Active => !worktree.path.exists(),
            };
            if !finish {
                continue;
            }
            // An unfinished removal was checked or forced when it was decided, but the
            // folder stayed and the owner may have worked in it since: look again.
            if worktree.state == State::Removing
                && worktree.path.is_dir()
                && self.has_new_work(&worktree, &record)
            {
                record.state = State::Active;
                record.forced = false;
                record.decided_ms = None;
                match write_record(&bucket, &record) {
                    Ok(()) => report.returned.push(worktree.path),
                    // Still marked for removal, so the next sweep looks again first.
                    Err(error) => report.leftovers.push((worktree.path, error.to_string())),
                }
                continue;
            }
            // A crashed creation never reached the owner; an unfinished removal has nothing
            // new in it. Either way the remaining files are not the owner's work.
            match self.finish_removal(&worktree, true) {
                Removal::Removed { .. } => report.finished.push(worktree.path),
                Removal::Deferred { reason } => {
                    if let Ok(mut record) = read_record(&bucket) {
                        if record.state != State::Removing {
                            record.state = State::Removing;
                            record.decided_ms = Some(now_ms());
                        }
                        let _ = write_record(&bucket, &record);
                    }
                    report.leftovers.push((worktree.path, reason));
                }
            }
        }
        for repo in repos {
            if self.git.ok(Some(&repo), &["worktree", "prune"]).is_ok() {
                report.pruned.push(repo);
            }
        }
        Ok(report)
    }

    /// Applies the `keep_count` policy without removing anything: of the active worktrees,
    /// the ones in `in_use` (paths of running sessions) and then the newest are kept, up to
    /// `keep_count` in all; the rest are returned, clean ones apart from ones with unsaved
    /// files. In-use worktrees are never returned, even past the limit.
    pub fn plan_cleanup(
        &self,
        keep_count: usize,
        in_use: &[PathBuf],
    ) -> Result<CleanupPlan, Error> {
        let mut active: Vec<Worktree> = self
            .list()?
            .into_iter()
            .filter(|w| w.state == State::Active)
            .collect();
        active.sort_by_key(|w| std::cmp::Reverse(w.created_ms));
        let used = active.iter().filter(|w| in_use.contains(&w.path)).count();
        let mut free_slots = keep_count.saturating_sub(used);
        let mut plan = CleanupPlan::default();
        for worktree in active {
            if in_use.contains(&worktree.path) {
                continue;
            }
            if free_slots > 0 {
                free_slots -= 1;
                continue;
            }
            let pending = match self.pending(&worktree) {
                Ok(pending) => pending,
                Err(Error::Missing) => PendingChanges::default(),
                Err(error) => return Err(error),
            };
            let candidate = Candidate { worktree, pending };
            if candidate.pending.files_clean() {
                plan.removable.push(candidate);
            } else {
                plan.needs_owner.push(candidate);
            }
        }
        Ok(plan)
    }

    fn buckets(&self) -> Result<Vec<PathBuf>, Error> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(Error::io("read", &self.root, e)),
        };
        let mut buckets = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| Error::io("read", &self.root, e))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            // A link in the root is never ours: do not enter it.
            let is_dir = entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink());
            if is_bucket_name(name) && is_dir {
                buckets.push(entry.path());
            }
        }
        Ok(buckets)
    }

    fn new_bucket(&self) -> Result<PathBuf, Error> {
        for _ in 0..BUCKET_TRIES {
            let bucket = self.root.join(random_hex());
            match fs::create_dir(&bucket) {
                Ok(()) => return Ok(bucket),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::io("create", bucket, e)),
            }
        }
        Err(Error::io(
            "create",
            &self.root,
            std::io::Error::other("no free bucket name"),
        ))
    }

    fn toplevel(&self, repo: &Path) -> Result<PathBuf, Error> {
        if !repo.is_dir() {
            return Err(Error::NotARepository);
        }
        let run = self
            .git
            .run(Some(repo), &["rev-parse", "--show-toplevel"])?;
        let text = String::from_utf8_lossy(&run.stdout).trim().to_owned();
        if run.code != 0 || text.is_empty() {
            return Err(Error::NotARepository);
        }
        Ok(PathBuf::from(text.replace('/', "\\")))
    }

    fn resolve_commit(&self, top: &Path, base: &str) -> Result<String, Error> {
        let spec = format!("{base}^{{commit}}");
        let run = self
            .git
            .run(Some(top), &["rev-parse", "--verify", "--quiet", &spec])?;
        let sha = String::from_utf8_lossy(&run.stdout).trim().to_owned();
        if run.code != 0 || sha.len() < 40 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::invalid("base", "not a commit in this repository"));
        }
        Ok(sha)
    }

    fn branch_exists(&self, top: &Path, branch: &str) -> Result<bool, Error> {
        let reference = format!("refs/heads/{branch}");
        let run = self
            .git
            .run(Some(top), &["show-ref", "--verify", "--quiet", &reference])?;
        Ok(run.code == 0)
    }
}

/// A path for comparison with one git printed: `\` separators, no trailing one, no
/// verbatim prefix, lower case (NTFS ignores case).
fn normalise(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\");
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    text.trim_end_matches('\\').to_lowercase()
}

/// Whether git's `/`-separated `file` is `dir` or lies below it.
fn is_at_or_below(file: &str, dir: &str) -> bool {
    let file = file.trim_end_matches('/');
    file == dir
        || file
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn parse_list(items: &[String]) -> Result<Vec<RelPath>, Error> {
    let mut parsed: Vec<RelPath> = Vec::with_capacity(items.len());
    for item in items {
        let rel = RelPath::parse(item)?;
        if !parsed.contains(&rel) {
            parsed.push(rel);
        }
    }
    Ok(parsed)
}

fn parse_log(log: &[u8]) -> Vec<Commit> {
    log.split(|b| *b == 0)
        .filter(|e| !e.is_empty())
        .filter_map(|entry| {
            let entry = String::from_utf8_lossy(entry);
            let entry = entry.trim_start_matches('\n');
            let (sha, subject) = entry.split_once('\u{1f}')?;
            Some(Commit {
                sha: sha.to_owned(),
                subject: subject.to_owned(),
            })
        })
        .collect()
}

fn canonical(path: &Path) -> Result<PathBuf, Error> {
    fs::canonicalize(path).map_err(|e| Error::io("resolve", path, e))
}

/// Copies `rel` from the repository to the worktree; `Some(reason)` when skipped.
fn copy_one(top: &Path, worktree: &Path, rel: &RelPath) -> Result<Option<SkipReason>, Error> {
    let source = rel.under(top);
    let meta = match fs::symlink_metadata(&source) {
        Ok(meta) => meta,
        Err(_) => return Ok(Some(SkipReason::Missing)),
    };
    if !meta.file_type().is_file() {
        return Ok(Some(SkipReason::WrongKind));
    }
    // A link on the way (a parent that is a junction) could lead out of the repository.
    match fs::canonicalize(&source) {
        Ok(real) if real.starts_with(top) => {}
        _ => return Ok(Some(SkipReason::Outside)),
    }
    if meta.len() > MAX_COPY_BYTES {
        return Ok(Some(SkipReason::TooBig));
    }
    let target = rel.under(worktree);
    if fs::symlink_metadata(&target).is_ok() {
        return Ok(Some(SkipReason::Exists));
    }
    if !make_parent_inside(worktree, &target)? {
        return Ok(Some(SkipReason::Outside));
    }
    // Bounded read, so a file that grows after the size check still stops at the limit.
    let mut bytes = Vec::new();
    fs::File::open(&source)
        .and_then(|file| file.take(MAX_COPY_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| Error::io("read", &source, e))?;
    if bytes.len() as u64 > MAX_COPY_BYTES {
        return Ok(Some(SkipReason::TooBig));
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .and_then(|mut file| std::io::Write::write_all(&mut file, &bytes))
        .map_err(|e| Error::io("write", &target, e))?;
    Ok(None)
}

/// Why `source` cannot be linked, if it cannot: it must be a real directory inside the
/// repository, reached without passing through a link.
fn link_source_problem(top: &Path, source: &Path) -> Result<Option<SkipReason>, Error> {
    let meta = match fs::symlink_metadata(source) {
        Ok(meta) => meta,
        Err(_) => return Ok(Some(SkipReason::Missing)),
    };
    if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
        return Ok(Some(SkipReason::WrongKind));
    }
    match fs::canonicalize(source) {
        Ok(real) if real.starts_with(top) && real != top => Ok(None),
        _ => Ok(Some(SkipReason::Outside)),
    }
}

/// Creates the parent folders of `target` and checks that, links resolved, the parent is
/// still inside `worktree`. `false` when it is not.
fn make_parent_inside(worktree: &Path, target: &Path) -> Result<bool, Error> {
    let Some(parent) = target.parent() else {
        return Ok(false);
    };
    fs::create_dir_all(parent).map_err(|e| Error::io("create", parent, e))?;
    Ok(fs::canonicalize(parent).is_ok_and(|real| real.starts_with(worktree)))
}

/// Removes the junctions at `links` below `path` without entering them. A path that is no
/// longer a link is left alone. Returns the first failure.
fn remove_links(path: &Path, links: &[String]) -> Option<String> {
    for link in links {
        let Ok(rel) = RelPath::parse(link) else {
            continue;
        };
        let at = rel.under(path);
        match navak_win::junction::is_link_dir(&at) {
            Ok(true) => {
                if let Err(error) = navak_win::junction::remove(&at) {
                    return Some(format!("junction {link}: {error}"));
                }
            }
            Ok(false) => {}
            Err(error) => return Some(format!("junction {link}: {error}")),
        }
    }
    None
}

/// A status entry that only deletes a tracked file: nothing in it is lost with the folder.
fn is_deletion(code: &str) -> bool {
    let mut xy = code.chars();
    matches!(
        (xy.next(), xy.next()),
        (Some(' '), Some('D')) | (Some('D'), Some(' ')) | (Some('D'), Some('D'))
    )
}

/// The later of a file's write and creation times, in milliseconds since the Unix epoch.
/// Creation counts too: a file copied in keeps its old write time but is created anew.
fn file_ms(meta: &fs::Metadata) -> Option<u64> {
    [meta.modified(), meta.created()]
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|time| time.duration_since(UNIX_EPOCH).ok())
        .filter_map(|since| u64::try_from(since.as_millis()).ok())
        .max()
}

/// Whether the file at `path` was written or created after `decided_ms`. An unknown
/// decision time or an unreadable file counts as newer.
fn is_newer_than(path: &Path, decided_ms: Option<u64>) -> bool {
    let Some(decided) = decided_ms else {
        return true;
    };
    match fs::symlink_metadata(path) {
        Ok(meta) => file_ms(&meta).is_none_or(|ms| ms > decided),
        // Gone since the status: nothing to lose.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}

/// Whether any file under `root` was written or created after `decided_ms`, without
/// entering links. Past [`MAX_WALK`] entries, or on anything unreadable, the answer is yes.
fn has_file_newer_than(root: &Path, decided_ms: Option<u64>) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    let Some(decided) = decided_ms else {
        return true;
    };
    let mut seen = 0_usize;
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            return true;
        };
        for entry in entries {
            seen += 1;
            if seen > MAX_WALK {
                return true;
            }
            let Ok(entry) = entry else {
                return true;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return true;
            };
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
            if meta.is_dir() {
                dirs.push(path);
            } else if file_ms(&meta).is_none_or(|ms| ms > decided) {
                return true;
            }
        }
    }
    false
}

fn write_record(bucket: &Path, record: &Record) -> Result<(), Error> {
    let path = bucket.join(RECORD_FILE);
    let temp = bucket.join(format!("{RECORD_FILE}.tmp"));
    let text =
        serde_json::to_vec_pretty(record).map_err(|e| Error::io("write", &path, e.into()))?;
    fs::write(&temp, text).map_err(|e| Error::io("write", &temp, e))?;
    fs::rename(&temp, &path).map_err(|e| Error::io("write", &path, e))
}

fn read_record(bucket: &Path) -> Result<Record, Error> {
    let path = bucket.join(RECORD_FILE);
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .and_then(|file| file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| Error::io("read", &path, e))?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(Error::NotOurs(bucket.to_path_buf()));
    }
    let record: Record =
        serde_json::from_slice(&bytes).map_err(|_| Error::NotOurs(bucket.to_path_buf()))?;
    if record.version != RECORD_VERSION {
        return Err(Error::NotOurs(bucket.to_path_buf()));
    }
    Ok(record)
}

/// Checks a record read from disk and turns it into a [`Worktree`]. The record is ours,
/// but it sits in a user-writable folder, so its names are checked like outside input
/// before cleanup acts on them.
fn worktree_from(bucket: &Path, record: Record) -> Result<Worktree, Error> {
    let not_ours = || Error::NotOurs(bucket.to_path_buf());
    if names::repo_dir_name(&record.name) != record.name
        || !names::is_our_branch(&record.branch)
        || !record.repo.is_absolute()
        || record.base.len() < 40
        || !record.base.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(not_ours());
    }
    let links = record
        .links
        .iter()
        .map(|l| RelPath::parse(l))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| not_ours())?;
    let copied = record
        .copied
        .iter()
        .map(|l| RelPath::parse(l))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| not_ours())?;
    Ok(Worktree {
        path: bucket.join(&record.name),
        bucket: bucket.to_path_buf(),
        repo: record.repo,
        branch: record.branch,
        base: record.base,
        links,
        copied,
        created_ms: record.created_ms,
        state: record.state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_from_git_should_compare_with_ours() {
        assert_eq!(
            normalise(Path::new("C:/Users/Me/data/worktrees/ab12/repo")),
            normalise(Path::new(r"c:\users\me\data\worktrees\ab12\repo\"))
        );
        assert_eq!(
            normalise(Path::new(r"\\?\C:\x")),
            normalise(Path::new("C:/x"))
        );
    }

    #[test]
    fn link_contents_should_be_matched_by_whole_parts() {
        assert!(is_at_or_below("node_modules", "node_modules"));
        assert!(is_at_or_below("node_modules/", "node_modules"));
        assert!(is_at_or_below("node_modules/a/b.js", "node_modules"));
        assert!(!is_at_or_below("node_modules2/a.js", "node_modules"));
        assert!(!is_at_or_below("web/node_modules/a.js", "node_modules"));
    }

    #[test]
    fn bucket_names_should_be_four_hex_digits() {
        for _ in 0..50 {
            assert!(is_bucket_name(&random_hex()));
        }
        assert!(!is_bucket_name("ABCD"));
        assert!(!is_bucket_name("abc"));
        assert!(!is_bucket_name("abcg"));
    }

    #[test]
    fn the_log_should_parse_hashes_and_subjects() {
        let log = b"aaaa\x1ffirst\0\nbbbb\x1fsecond: with colon\0";
        let commits = parse_log(log);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[1].sha, "bbbb");
        assert_eq!(commits[1].subject, "second: with colon");
    }

    #[test]
    fn a_tampered_record_should_not_be_acted_on() {
        let bucket = Path::new(r"C:\data\worktrees\ab12");
        let good = Record {
            version: RECORD_VERSION,
            repo: PathBuf::from(r"C:\src\repo"),
            name: "repo".to_owned(),
            branch: "navak/s1-fix".to_owned(),
            base: "a".repeat(40),
            links: vec!["node_modules".to_owned()],
            copied: vec![],
            created_ms: 1,
            state: State::Active,
            forced: false,
            decided_ms: None,
        };
        assert!(worktree_from(bucket, good.clone()).is_ok());
        type Change = Box<dyn Fn(&mut Record)>;
        let cases: Vec<Change> = vec![
            Box::new(|r| r.name = r"..\..\Windows".to_owned()),
            Box::new(|r| r.name = "con".to_owned()),
            Box::new(|r| r.branch = "main".to_owned()),
            Box::new(|r| r.links = vec![r"..\..\Users".to_owned()]),
            Box::new(|r| r.links = vec![r"C:\Users".to_owned()]),
            Box::new(|r| r.repo = PathBuf::from("relative")),
            Box::new(|r| r.base = "--all".to_owned()),
        ];
        for (n, change) in cases.iter().enumerate() {
            let mut record = good.clone();
            change(&mut record);
            assert!(worktree_from(bucket, record).is_err(), "case {n}");
        }
    }

    #[test]
    fn only_plain_deletions_should_lose_nothing() {
        for code in [" D ", "D  ", "DD "] {
            assert!(is_deletion(code), "{code:?}");
        }
        for code in ["?? ", " M ", "AD ", "MD ", "R  ", "A  "] {
            assert!(!is_deletion(code), "{code:?}");
        }
    }

    #[test]
    fn files_should_be_compared_with_the_decision_time() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub").join("old.txt"), "x").unwrap();
        let after_write = now_ms() + 1_000;
        assert!(!has_file_newer_than(dir.path(), Some(after_write)));
        assert!(has_file_newer_than(dir.path(), Some(0)));
        assert!(has_file_newer_than(dir.path(), None));
        let file = dir.path().join("sub").join("old.txt");
        assert!(!is_newer_than(&file, Some(after_write)));
        assert!(is_newer_than(&file, Some(0)));
        assert!(is_newer_than(&file, None));
        assert!(!is_newer_than(&dir.path().join("gone.txt"), Some(0)));
    }
}

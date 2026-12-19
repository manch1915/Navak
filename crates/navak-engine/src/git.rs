//! Worktrees of sessions and the `git.*` methods: status, diff, accepting and rejecting
//! hunks, commit and branches.
//!
//! Git runs through `navak-git` on blocking threads, never on the threads that serve
//! messages. Every `git.*` call names a session; the folder comes from the session
//! (its worktree, or its `cwd`), never from the client. Nothing is held between calls:
//! a diff is read again before a hunk is applied, and compared with the revision the
//! client was shown.

use std::collections::HashMap;
use std::hash::Hasher as _;
use std::path::{Path, PathBuf};

use navak_core::model::{HunkMark, Session, SessionId, SessionState, SessionWorktree, Timestamp};
use navak_ipc::{
    ApplyAction, CommitRef, CreateWorktree, DiffTarget, ErrorCode, GitApply, GitBranch,
    GitBranchState, GitBranches, GitChange, GitContent, GitDiff, GitDiffQuery, GitFileDiff,
    GitFileStatus, GitHunk, GitStatus, GitStatusEntry, MAX_BRANCHES, MAX_STATUS_ENTRIES,
    MAX_WORKTREE_SESSIONS, NewWorktree, PendingWork, RemovalOutcome, RemoveWorktree, RpcError,
    SkipReason, SkippedEntry, WorktreeCreated, WorktreeInfo, WorktreeList, WorktreeRemoval,
    WorktreeState,
};
use navak_sessions::SessionManager;
use navak_store::{MarkUpdate, Store};

use crate::handler::{sessions_error, store_error};
use crate::terminals::Terminals;

/// Patch text read for one diff; past it files get no hunks and the diff says so.
const MAX_DIFF_BYTES: usize = 3 * 1024 * 1024;
/// Patch text kept per file.
const MAX_FILE_DIFF_BYTES: usize = 512 * 1024;
/// What the hunks of one `git.diff` answer may take as JSON, by estimate: well under the
/// 8 MiB frame, since escaping can make a line several times longer than its text.
const MAX_DIFF_WIRE_BYTES: usize = 6 * 1024 * 1024;
/// Most sessions stopped before a worktree is removed.
const MAX_STOPPED_SESSIONS: u32 = 1000;

/// Git for the engine: where worktrees live, and the session manager and store that name
/// the folders. Cheap to clone; holds no repository state.
#[derive(Debug, Clone)]
pub(crate) struct GitOps {
    git: navak_git::Git,
    data_dir: PathBuf,
    manager: SessionManager,
    store: Store,
    /// The terminals, closed with the sessions a worktree removal stops.
    terminals: Terminals,
}

impl GitOps {
    pub(crate) fn new(
        data_dir: PathBuf,
        manager: SessionManager,
        store: Store,
        terminals: Terminals,
    ) -> Self {
        Self {
            git: navak_git::Git::new(),
            data_dir,
            manager,
            store,
            terminals,
        }
    }

    /// The folder a session works in, for starting something there: its `cwd`, or its
    /// worktree while that is still a worktree of Navak (an ordinary folder that appeared
    /// at the path of a removed one is not the session's).
    pub(crate) async fn live_session_dir(&self, session: &Session) -> Result<PathBuf, RpcError> {
        let Some(worktree) = &session.worktree else {
            return Ok(session_dir(session));
        };
        let wanted = normalise(&worktree.path);
        let worktrees = self.worktrees();
        let live = self
            .blocking(move || worktrees.list().map_err(git_error))
            .await?
            .into_iter()
            .any(|w| {
                w.state == navak_git::State::Active
                    && normalise(&w.path.display().to_string()) == wanted
            });
        if !live {
            return Err(RpcError::not_found(
                "the session's worktree was removed; it has no folder to work in",
            ));
        }
        Ok(session_dir(session))
    }

    fn worktrees(&self) -> navak_git::Worktrees {
        navak_git::Worktrees::new(self.git.clone(), &self.data_dir)
    }

    /// Runs `work` on a blocking thread.
    async fn blocking<T, F>(&self, work: F) -> Result<T, RpcError>
    where
        F: FnOnce() -> Result<T, RpcError> + Send + 'static,
        T: Send + 'static,
    {
        tokio::task::spawn_blocking(work)
            .await
            .map_err(|err| RpcError::internal(format!("a git task failed: {err}")))?
    }

    /// At engine start: finishes removals and creations that an earlier run left
    /// half done. Does nothing when no worktree was ever made.
    pub(crate) async fn sweep(&self) {
        let worktrees = self.worktrees();
        if !worktrees.root().is_dir() {
            return;
        }
        let swept = tokio::task::spawn_blocking(move || worktrees.sweep()).await;
        match swept {
            Ok(Ok(report)) => {
                if !report.finished.is_empty() || !report.leftovers.is_empty() {
                    tracing::info!(
                        finished = report.finished.len(),
                        leftovers = report.leftovers.len(),
                        unknown = report.unknown.len(),
                        "worktrees left from an earlier run were swept"
                    );
                }
                for (path, reason) in &report.leftovers {
                    tracing::warn!(path = %path.display(), %reason, "a worktree is still in use; the next start tries again");
                }
            }
            Ok(Err(err)) => tracing::warn!(%err, "could not sweep the worktrees"),
            Err(err) => tracing::warn!(%err, "the worktree sweep failed"),
        }
    }

    /// Makes a worktree of the repository at `repo` for a new session or by itself.
    async fn make(
        &self,
        repo: &str,
        options: &NewWorktree,
        title: Option<&str>,
    ) -> Result<navak_git::Created, RpcError> {
        let dir = Path::new(repo);
        if !dir.is_absolute() {
            return Err(RpcError::bad_request(format!(
                "the repository must be an absolute path: {repo}"
            )));
        }
        let slug = match &options.slug {
            Some(slug) => slug.clone(),
            None => navak_git::names::slugify(title.unwrap_or("task")),
        };
        // Short and lower case: it is part of the branch name and of no other record.
        let id: String = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
        let mut request = navak_git::CreateRequest::new(dir, id, slug)
            .copy_files(options.copy_files.clone())
            .link_dirs(options.link_dirs.clone());
        if let Some(base) = &options.base {
            request = request.base(base.clone());
        }
        let worktrees = self.worktrees();
        self.blocking(move || worktrees.create(&request).map_err(git_error))
            .await
    }

    /// `worktrees.create`.
    pub(crate) async fn create(&self, create: CreateWorktree) -> Result<WorktreeCreated, RpcError> {
        let created = self.make(&create.repo, &create.options, None).await?;
        let worktrees = self.worktrees();
        let worktree = created.worktree.clone();
        // Nothing starts in it yet; the lock only guards the creation.
        self.blocking(move || worktrees.unlock(&worktree).map_err(git_error))
            .await?;
        Ok(created_info(&created))
    }

    /// Makes the worktree of a new session: returns what the session stores and the
    /// worktree to take back if the session cannot be created.
    pub(crate) async fn make_for_session(
        &self,
        repo: &str,
        options: &NewWorktree,
        title: Option<&str>,
    ) -> Result<(SessionWorktree, navak_git::Worktree), RpcError> {
        let created = self.make(repo, options, title).await?;
        let worktree = created.worktree;
        Ok((
            SessionWorktree {
                path: worktree.path.display().to_string(),
                repo: worktree.repo.display().to_string(),
                branch: worktree.branch.clone(),
                base: worktree.base.clone(),
            },
            worktree,
        ))
    }

    /// The session is stored: the worktree no longer needs its lock.
    pub(crate) async fn session_created(&self, worktree: navak_git::Worktree) {
        let worktrees = self.worktrees();
        let path = worktree.path.clone();
        if let Err(err) = self
            .blocking(move || worktrees.unlock(&worktree).map_err(git_error))
            .await
        {
            tracing::warn!(path = %path.display(), error = %err.message, "could not unlock a new worktree");
        }
    }

    /// The session could not be stored: the worktree made for it goes. Nothing was ever
    /// started in it.
    pub(crate) async fn take_back(&self, worktree: navak_git::Worktree) {
        let worktrees = self.worktrees();
        let path = worktree.path.clone();
        let removed = self
            .blocking(move || {
                worktrees
                    .remove(
                        &worktree,
                        navak_git::RemoveOptions::force(),
                        navak_git::ProcessesStopped::confirmed(),
                    )
                    .map_err(git_error)
            })
            .await;
        if let Err(err) = removed {
            tracing::warn!(path = %path.display(), error = %err.message, "could not take back a worktree");
        }
    }

    /// `worktrees.list`.
    pub(crate) async fn list(&self) -> Result<WorktreeList, RpcError> {
        let worktrees = self.worktrees();
        let found = self
            .blocking(move || worktrees.list().map_err(git_error))
            .await?;
        let mut list = WorktreeList::default();
        for worktree in found {
            let mut info = worktree_info(&worktree);
            let path = info.path.clone();
            info.sessions = self
                .store
                .call(move |db| db.sessions_in_dir(&path, MAX_WORKTREE_SESSIONS as u32))
                .await
                .map_err(store_error)?
                .into_iter()
                .map(|s| s.id)
                .collect();
            list.worktrees.push(info);
        }
        Ok(list)
    }

    /// `worktrees.remove`: the report first; then, if it may go, the sessions working
    /// in it are stopped and it is removed.
    pub(crate) async fn remove(&self, remove: RemoveWorktree) -> Result<WorktreeRemoval, RpcError> {
        let worktrees = self.worktrees();
        let wanted = normalise(&remove.path);
        let found = self
            .blocking(move || worktrees.list().map_err(git_error))
            .await?
            .into_iter()
            .find(|w| normalise(&w.path.display().to_string()) == wanted)
            .ok_or_else(|| {
                RpcError::not_found(format!("no worktree of Navak at {}", remove.path))
            })?;
        let worktrees = self.worktrees();
        let checked = found.clone();
        let pending = self
            .blocking(move || match worktrees.pending(&checked) {
                Ok(pending) => Ok(pending),
                Err(navak_git::Error::Missing) => Ok(navak_git::PendingChanges::default()),
                Err(err) => Err(git_error(err)),
            })
            .await?;
        let report = pending_work(&pending);
        if remove.dry_run {
            return Ok(removal(RemovalOutcome::Checked, Some(report)));
        }
        if !remove.force && !pending.files_clean() {
            return Ok(removal(RemovalOutcome::NotClean, Some(report)));
        }

        // The crate needs our word that nothing runs there any more.
        let path = found.path.display().to_string();
        let sessions = self
            .store
            .call(move |db| db.sessions_in_dir(&path, MAX_STOPPED_SESSIONS))
            .await
            .map_err(store_error)?;
        let mut stopped = Vec::new();
        for session in sessions {
            match self.manager.kill(&session.id).await {
                Ok(_) | Err(navak_sessions::Error::Deleted(_)) => stopped.push(session.id),
                Err(err) => return Err(sessions_error(err)),
            }
        }
        // Their terminals too, and only then git: a shell working in the folder would keep
        // it in use or change it after the check.
        for id in &stopped {
            self.terminals.close_session(id).await;
        }

        let worktrees = self.worktrees();
        let options = if remove.force {
            navak_git::RemoveOptions::force()
        } else {
            navak_git::RemoveOptions::clean_only()
        };
        let result = self
            .blocking(move || {
                match worktrees.remove(&found, options, navak_git::ProcessesStopped::confirmed()) {
                    Ok(done) => Ok(Ok(done)),
                    // Changed between the report and the removal.
                    Err(navak_git::Error::NotClean(pending)) => Ok(Err(pending)),
                    Err(err) => Err(git_error(err)),
                }
            })
            .await?;
        let mut answer = match result {
            Ok(navak_git::Removal::Removed { branch_kept }) => WorktreeRemoval {
                branch_kept,
                ..removal(RemovalOutcome::Removed, None)
            },
            Ok(navak_git::Removal::Deferred { reason }) => WorktreeRemoval {
                reason: Some(reason),
                ..removal(RemovalOutcome::Deferred, None)
            },
            Ok(_) => removal(RemovalOutcome::Other, None),
            Err(pending) => removal(RemovalOutcome::NotClean, Some(pending_work(&pending))),
        };
        answer.stopped_sessions = stopped;
        Ok(answer)
    }

    /// The session and the working tree it works in.
    async fn session_repo(&self, id: &SessionId) -> Result<(Session, navak_git::Repo), RpcError> {
        let session = self.manager.session(id).await.map_err(sessions_error)?;
        let dir = session_dir(&session);
        let git = self.git.clone();
        let repo = self
            .blocking(move || navak_git::Repo::open(git, &dir).map_err(git_error))
            .await?;
        Ok((session, repo))
    }

    /// `git.status`.
    pub(crate) async fn status(&self, id: &SessionId) -> Result<GitStatus, RpcError> {
        let (_, repo) = self.session_repo(id).await?;
        let root = repo.root().display().to_string();
        let status = self
            .blocking(move || repo.status().map_err(git_error))
            .await?;
        let truncated = status.entries.len() > MAX_STATUS_ENTRIES;
        Ok(GitStatus {
            root,
            branch: GitBranchState {
                oid: status.branch.oid,
                head: status.branch.head,
                upstream: status.branch.upstream,
                ahead: status.branch.ahead,
                behind: status.branch.behind,
            },
            entries: status
                .entries
                .into_iter()
                .take(MAX_STATUS_ENTRIES)
                .map(|entry| GitStatusEntry {
                    path: entry.path,
                    orig_path: entry.orig_path,
                    index: change(entry.index),
                    worktree: change(entry.worktree),
                })
                .collect(),
            truncated,
        })
    }

    /// `git.diff`.
    pub(crate) async fn diff(&self, query: GitDiffQuery) -> Result<GitDiff, RpcError> {
        let (session, repo) = self.session_repo(&query.session_id).await?;
        let base = match query.target {
            DiffTarget::Base => Some(
                query
                    .base
                    .clone()
                    .or_else(|| session.worktree.as_ref().map(|w| w.base.clone()))
                    .ok_or_else(|| {
                        RpcError::bad_request(
                            "name the base revision: the session has no worktree to take it from",
                        )
                    })?,
            ),
            _ => None,
        };
        let target = crate_target(query.target, base.clone());
        let options = diff_options(query.untracked.unwrap_or(true));
        let diff = self
            .blocking(move || repo.diff(&target, &options).map_err(git_error))
            .await?;
        let id = query.session_id.clone();
        let marks: HashMap<(String, String), HunkMark> = self
            .store
            .call(move |db| db.review_marks(&id))
            .await
            .map_err(store_error)?
            .into_iter()
            .map(|m| ((m.path, m.hunk), m.mark))
            .collect();
        Ok(wire_diff(query.target, base, &diff, &marks))
    }

    /// The diff a review reads, as patch text: of `target` (with `base`, or the base of
    /// the session's worktree), untracked files as added. Refused with `too_large` past
    /// [`navak_ipc::MAX_REVIEW_DIFF_BYTES`], and with `bad_request` when empty.
    pub(crate) async fn review_diff(
        &self,
        id: &SessionId,
        target: navak_ipc::ReviewDiff,
        base: Option<String>,
    ) -> Result<ReviewDiffText, RpcError> {
        let (session, repo) = self.session_repo(id).await?;
        let target = match target {
            navak_ipc::ReviewDiff::Unstaged => DiffTarget::Unstaged,
            navak_ipc::ReviewDiff::Staged => DiffTarget::Staged,
            navak_ipc::ReviewDiff::Base => DiffTarget::Base,
        };
        let base = match target {
            DiffTarget::Base => Some(
                base.or_else(|| session.worktree.as_ref().map(|w| w.base.clone()))
                    .ok_or_else(|| {
                        RpcError::bad_request(
                            "name the base revision: the session has no worktree to take it from",
                        )
                    })?,
            ),
            _ => None,
        };
        let crate_target = crate_target(target, base.clone());
        let limit = navak_ipc::MAX_REVIEW_DIFF_BYTES;
        let options = navak_git::DiffOptions::default()
            .untracked(true)
            .max_file_bytes(limit)
            .max_total_bytes(limit);
        let diff = self
            .blocking(move || repo.diff(&crate_target, &options).map_err(git_error))
            .await?;
        let too_large = || {
            RpcError::new(
                ErrorCode::TooLarge,
                format!(
                    "the diff is larger than {} KiB; review a smaller part (stage some of it)",
                    limit / 1024
                ),
            )
        };
        if diff.truncated || diff.files.iter().any(|f| f.truncated) {
            return Err(too_large());
        }
        if diff.files.is_empty() {
            return Err(RpcError::bad_request(
                "the diff is empty: nothing to review",
            ));
        }
        let text = patch_text(&diff);
        if text.len() > limit {
            return Err(too_large());
        }
        Ok(ReviewDiffText {
            dir: session_dir(&session),
            base,
            files: diff.files.iter().map(|f| f.path.clone()).collect(),
            text,
        })
    }

    /// `git.apply`: the file is diffed again and must still be what the client saw.
    pub(crate) async fn apply(&self, apply: GitApply) -> Result<(), RpcError> {
        let action = match apply.action {
            ApplyAction::Stage => navak_git::Action::Stage,
            ApplyAction::Unstage => navak_git::Action::Unstage,
            ApplyAction::Discard if !apply.confirmed => {
                return Err(RpcError::new(
                    ErrorCode::ConfirmationRequired,
                    "discarding changes loses them: ask the user, then send confirmed: true",
                ));
            }
            ApplyAction::Discard => navak_git::Action::Discard { confirmed: true },
        };
        if apply.target == DiffTarget::Base {
            return Err(RpcError::bad_request(
                "a diff against a base revision is for viewing; act on the unstaged or staged diff",
            ));
        }
        let (session, repo) = self.session_repo(&apply.session_id).await?;
        if apply.action == ApplyAction::Discard {
            refuse_while_working(&session, "discard changes")?;
        }
        let target = crate_target(apply.target, None);
        let options = diff_options(apply.target == DiffTarget::Unstaged);
        let path = apply.path.clone();
        let revision = apply.revision.clone();
        let hunk = apply.hunk;
        let touched = self
            .blocking(move || {
                let diff = repo.diff(&target, &options).map_err(git_error)?;
                let changed = || {
                    RpcError::new(
                        ErrorCode::Changed,
                        format!("{path} has changed since the diff was taken; take it again"),
                    )
                };
                let file = diff
                    .files
                    .iter()
                    .find(|f| f.path == path)
                    .ok_or_else(changed)?;
                if file.revision() != revision {
                    return Err(changed());
                }
                let part = match hunk {
                    Some(index) => navak_git::Part::Hunk(index as usize),
                    None => navak_git::Part::File,
                };
                let ids: Vec<String> = match hunk {
                    Some(index) => file
                        .hunks
                        .get(index as usize)
                        .map(|h| hunk_id(&file.path, h))
                        .into_iter()
                        .collect(),
                    None => file.hunks.iter().map(|h| hunk_id(&file.path, h)).collect(),
                };
                repo.apply(file, part, action).map_err(git_error)?;
                Ok(ids)
            })
            .await?;
        let mark = match apply.action {
            ApplyAction::Stage => Some(HunkMark::Accepted),
            ApplyAction::Discard => Some(HunkMark::Rejected),
            ApplyAction::Unstage => None,
        };
        let updates: Vec<MarkUpdate> = touched
            .into_iter()
            .map(|hunk| MarkUpdate {
                path: apply.path.clone(),
                hunk,
                mark,
            })
            .collect();
        if !updates.is_empty() {
            let id = apply.session_id.clone();
            let at = now_ms();
            self.store
                .call(move |db| db.update_review_marks(&id, &updates, at))
                .await
                .map_err(store_error)?;
        }
        Ok(())
    }

    /// `git.commit`.
    pub(crate) async fn commit(&self, id: &SessionId, message: String) -> Result<String, RpcError> {
        let (_, repo) = self.session_repo(id).await?;
        self.blocking(move || repo.commit(&message).map_err(git_error))
            .await
    }

    /// `git.branches`.
    pub(crate) async fn branches(&self, id: &SessionId) -> Result<GitBranches, RpcError> {
        let (_, repo) = self.session_repo(id).await?;
        let branches = self
            .blocking(move || repo.branches().map_err(git_error))
            .await?;
        let truncated = branches.len() > MAX_BRANCHES;
        Ok(GitBranches {
            branches: branches
                .into_iter()
                .take(MAX_BRANCHES)
                .map(|b| GitBranch {
                    name: b.name,
                    oid: b.oid,
                    current: b.current,
                    upstream: b.upstream,
                })
                .collect(),
            truncated,
        })
    }

    /// `git.switch`: refused while the agent works in the folder.
    pub(crate) async fn switch(&self, id: &SessionId, branch: String) -> Result<(), RpcError> {
        let (session, repo) = self.session_repo(id).await?;
        refuse_while_working(&session, "switch branches")?;
        self.blocking(move || repo.switch(&branch).map_err(git_error))
            .await
    }

    /// `git.branch_create`.
    pub(crate) async fn branch_create(
        &self,
        id: &SessionId,
        name: String,
        start: Option<String>,
    ) -> Result<(), RpcError> {
        let (_, repo) = self.session_repo(id).await?;
        self.blocking(move || {
            repo.create_branch(&name, start.as_deref())
                .map_err(git_error)
        })
        .await
    }
}

/// Changing the files under a working agent races with it: it may write the file a
/// moment later, or read a branch that is no longer there.
fn refuse_while_working(session: &Session, what: &str) -> Result<(), RpcError> {
    if matches!(session.state, SessionState::Active | SessionState::Waking) {
        return Err(RpcError::conflict(format!(
            "the agent is working in this folder; stop its turn or wait before you {what}"
        )));
    }
    Ok(())
}

fn now_ms() -> Timestamp {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

/// A path for comparison: `\` separators, no trailing one, no verbatim prefix, lower case.
fn normalise(path: &str) -> String {
    let text = path.replace('/', "\\");
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    text.trim_end_matches('\\').to_lowercase()
}

fn diff_options(untracked: bool) -> navak_git::DiffOptions {
    navak_git::DiffOptions::default()
        .untracked(untracked)
        .max_file_bytes(MAX_FILE_DIFF_BYTES)
        .max_total_bytes(MAX_DIFF_BYTES)
}

fn crate_target(target: DiffTarget, base: Option<String>) -> navak_git::DiffTarget {
    match (target, base) {
        (DiffTarget::Staged, _) => navak_git::DiffTarget::Staged,
        (DiffTarget::Base, Some(base)) => navak_git::DiffTarget::Base(base),
        _ => navak_git::DiffTarget::Unstaged,
    }
}

fn removal(outcome: RemovalOutcome, pending: Option<PendingWork>) -> WorktreeRemoval {
    WorktreeRemoval {
        outcome,
        pending,
        branch_kept: false,
        reason: None,
        stopped_sessions: Vec::new(),
    }
}

fn pending_work(pending: &navak_git::PendingChanges) -> PendingWork {
    PendingWork {
        changed: pending.changed.clone(),
        changed_total: pending.changed_total as u64,
        untracked: pending.untracked.clone(),
        untracked_total: pending.untracked_total as u64,
        unpushed: pending
            .unpushed
            .iter()
            .map(|c| CommitRef {
                oid: c.sha.clone(),
                subject: c.subject.clone(),
            })
            .collect(),
        has_unique_commits: pending.has_unique_commits,
    }
}

fn worktree_info(worktree: &navak_git::Worktree) -> WorktreeInfo {
    WorktreeInfo {
        path: worktree.path.display().to_string(),
        repo: worktree.repo.display().to_string(),
        branch: worktree.branch.clone(),
        base: worktree.base.clone(),
        created_at: i64::try_from(worktree.created_ms).unwrap_or(i64::MAX),
        state: match worktree.state {
            navak_git::State::Creating => WorktreeState::Creating,
            navak_git::State::Active => WorktreeState::Active,
            navak_git::State::Removing => WorktreeState::Removing,
        },
        links: worktree.links.iter().map(|l| l.as_git()).collect(),
        copied: worktree.copied.iter().map(|c| c.as_git()).collect(),
        sessions: Vec::new(),
    }
}

fn created_info(created: &navak_git::Created) -> WorktreeCreated {
    WorktreeCreated {
        worktree: worktree_info(&created.worktree),
        skipped: created
            .skipped
            .iter()
            .map(|(path, reason)| SkippedEntry {
                path: path.as_git(),
                reason: match reason {
                    navak_git::SkipReason::Missing => SkipReason::Missing,
                    navak_git::SkipReason::WrongKind => SkipReason::WrongKind,
                    navak_git::SkipReason::Exists => SkipReason::Exists,
                    navak_git::SkipReason::TooBig => SkipReason::TooBig,
                    navak_git::SkipReason::Outside => SkipReason::Outside,
                    navak_git::SkipReason::NotIgnored => SkipReason::NotIgnored,
                },
            })
            .collect(),
        over_max_path: created.budget.over_max_path(),
    }
}

fn change(change: navak_git::Change) -> GitChange {
    use navak_git::Change as C;
    match change {
        C::Unmodified => GitChange::Unmodified,
        C::Modified => GitChange::Modified,
        C::TypeChanged => GitChange::TypeChanged,
        C::Added => GitChange::Added,
        C::Deleted => GitChange::Deleted,
        C::Renamed => GitChange::Renamed,
        C::Copied => GitChange::Copied,
        C::Unmerged => GitChange::Unmerged,
        C::Untracked => GitChange::Untracked,
        C::Ignored => GitChange::Ignored,
        _ => GitChange::Other,
    }
}

/// FNV-1a, 64 bits: a fixed function, so ids stay the same across builds and restarts
/// (the standard hasher promises neither).
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl std::hash::Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// What a hunk changes, not where: its path and its added and removed lines. The same
/// change keeps its id when lines above it move, and after it is staged.
pub(crate) fn hunk_id(path: &str, hunk: &navak_git::Hunk) -> String {
    let mut fnv = Fnv::new();
    fnv.write(path.as_bytes());
    fnv.write(&[0]);
    for line in &hunk.lines {
        let kind = match line.kind {
            navak_git::LineKind::Added => b'+',
            navak_git::LineKind::Removed => b'-',
            navak_git::LineKind::Context => continue,
        };
        fnv.write(&[kind]);
        fnv.write(line.text.as_bytes());
        fnv.write(b"\n");
    }
    format!("{:016x}", fnv.finish())
}

/// Bytes `text` takes inside a JSON string, roughly: escapes counted.
fn json_len(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'"' | b'\\' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

/// The diff as the protocol carries it, within [`MAX_DIFF_WIRE_BYTES`]: past it, the
/// remaining hunks are left out and their files and the diff are marked truncated.
fn wire_diff(
    target: DiffTarget,
    base: Option<String>,
    diff: &navak_git::Diff,
    marks: &HashMap<(String, String), HunkMark>,
) -> GitDiff {
    let mut used = 0_usize;
    let mut truncated = diff.truncated;
    let mut files = Vec::with_capacity(diff.files.len());
    for file in &diff.files {
        used += 256 + 2 * json_len(&file.path);
        let mut wire = GitFileDiff {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            status: file_status(file.status),
            similarity: match file.status {
                navak_git::FileStatus::Renamed(n) | navak_git::FileStatus::Copied(n) => Some(n),
                _ => None,
            },
            content: match file.content {
                navak_git::Content::Text => GitContent::Text,
                navak_git::Content::Binary => GitContent::Binary,
                navak_git::Content::Link => GitContent::Link,
                _ => GitContent::Other,
            },
            hunks: Vec::with_capacity(file.hunks.len()),
            truncated: file.truncated,
            revision: file.revision(),
        };
        for hunk in &file.hunks {
            let size: usize = 160
                + json_len(&hunk.section)
                + hunk
                    .lines
                    .iter()
                    .map(|l| json_len(&l.text) + 4)
                    .sum::<usize>();
            if used + size > MAX_DIFF_WIRE_BYTES {
                wire.truncated = true;
                truncated = true;
                break;
            }
            used += size;
            let id = hunk_id(&file.path, hunk);
            let mark = marks.get(&(file.path.clone(), id.clone())).copied();
            wire.hunks.push(wire_hunk(hunk, id, mark));
        }
        files.push(wire);
    }
    GitDiff {
        target,
        base,
        files,
        truncated,
    }
}

fn wire_hunk(hunk: &navak_git::Hunk, id: String, mark: Option<HunkMark>) -> GitHunk {
    let mut lines = Vec::with_capacity(hunk.lines.len());
    let mut no_newline = Vec::new();
    let mut ended = 0_usize;
    let mut crlf = 0_usize;
    for (index, line) in hunk.lines.iter().enumerate() {
        let kind = match line.kind {
            navak_git::LineKind::Context => ' ',
            navak_git::LineKind::Added => '+',
            navak_git::LineKind::Removed => '-',
        };
        let mut text = String::with_capacity(line.text.len() + 1);
        text.push(kind);
        text.push_str(&line.text);
        lines.push(text);
        if line.no_newline {
            no_newline.push(u32::try_from(index).unwrap_or(u32::MAX));
        } else {
            ended += 1;
            if line.crlf {
                crlf += 1;
            }
        }
    }
    GitHunk {
        id,
        old_start: hunk.old_start,
        old_lines: hunk.old_lines,
        new_start: hunk.new_start,
        new_lines: hunk.new_lines,
        section: hunk.section.clone(),
        lines,
        crlf: ended > 0 && crlf == ended,
        no_newline,
        mark,
    }
}

fn file_status(status: navak_git::FileStatus) -> GitFileStatus {
    use navak_git::FileStatus as S;
    match status {
        S::Added => GitFileStatus::Added,
        S::Modified => GitFileStatus::Modified,
        S::Deleted => GitFileStatus::Deleted,
        S::Renamed(_) => GitFileStatus::Renamed,
        S::Copied(_) => GitFileStatus::Copied,
        S::TypeChanged => GitFileStatus::TypeChanged,
        S::Unmerged => GitFileStatus::Unmerged,
        S::Untracked => GitFileStatus::Untracked,
        _ => GitFileStatus::Other,
    }
}

/// The diff of a review as text, and where it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewDiffText {
    /// The folder the agents read.
    pub(crate) dir: PathBuf,
    /// The base revision, for a diff against one.
    pub(crate) base: Option<String>,
    /// Paths of the diff's files.
    pub(crate) files: Vec<String>,
    /// The patch, in the unified form git prints.
    pub(crate) text: String,
}

/// `diff` as unified patch text, the way `git diff` prints it (without index lines).
pub(crate) fn patch_text(diff: &navak_git::Diff) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for file in &diff.files {
        let old = file.old_path.as_deref().unwrap_or(&file.path);
        let _ = writeln!(out, "diff --git a/{old} b/{}", file.path);
        let (from, to) = match file.status {
            navak_git::FileStatus::Added | navak_git::FileStatus::Untracked => {
                ("/dev/null".to_owned(), format!("b/{}", file.path))
            }
            navak_git::FileStatus::Deleted => (format!("a/{old}"), "/dev/null".to_owned()),
            _ => (format!("a/{old}"), format!("b/{}", file.path)),
        };
        if !matches!(file.content, navak_git::Content::Text) {
            let _ = writeln!(out, "Binary files {from} and {to} differ");
            continue;
        }
        let _ = writeln!(out, "--- {from}\n+++ {to}");
        for hunk in &file.hunks {
            let _ = write!(
                out,
                "@@ -{},{} +{},{} @@",
                hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
            );
            if !hunk.section.is_empty() {
                out.push(' ');
                out.push_str(&hunk.section);
            }
            out.push('\n');
            for line in &hunk.lines {
                out.push(match line.kind {
                    navak_git::LineKind::Added => '+',
                    navak_git::LineKind::Removed => '-',
                    navak_git::LineKind::Context => ' ',
                });
                out.push_str(&line.text);
                out.push('\n');
                if line.no_newline {
                    out.push_str("\\ No newline at end of file\n");
                }
            }
        }
    }
    out
}

/// The protocol error for a failure of `navak-git`: a code a client can act on, and the
/// crate's own words.
/// The folder a session works in: its worktree, or its `cwd`.
pub(crate) fn session_dir(session: &Session) -> PathBuf {
    PathBuf::from(
        session
            .worktree
            .as_ref()
            .map_or(session.cwd.as_str(), |w| w.path.as_str()),
    )
}

pub(crate) fn git_error(err: navak_git::Error) -> RpcError {
    use navak_git::Error as E;
    let code = match &err {
        E::Spawn(_) | E::GitTooOld { .. } | E::Timeout { .. } => ErrorCode::Unavailable,
        E::Git { .. } => ErrorCode::GitFailed,
        E::InvalidInput { .. } | E::Submodules | E::PathTooLong(_) => ErrorCode::BadRequest,
        E::NotARepository => ErrorCode::NotARepository,
        E::BranchExists(_) | E::NotClean(_) | E::LocalChanges(_) | E::NothingToCommit => {
            ErrorCode::Conflict
        }
        E::Missing | E::NotOurs(_) | E::NoSuchBranch(_) => ErrorCode::NotFound,
        E::Changed(_) => ErrorCode::Changed,
        E::NotConfirmed => ErrorCode::ConfirmationRequired,
        _ => ErrorCode::Internal,
    };
    RpcError::new(code, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunk_ids_should_be_fixed_values() {
        // A fixed function: these values must never change, or stored marks are lost.
        let mut fnv = Fnv::new();
        fnv.write(b"a");
        assert_eq!(fnv.finish(), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(json_len("a\"\\\n"), 1 + 2 + 2 + 6);
    }

    #[test]
    fn crate_errors_should_map_to_codes_a_client_can_act_on() {
        use navak_git::Error as E;
        let cases = [
            (E::Changed("a".to_owned()), ErrorCode::Changed),
            (E::NotConfirmed, ErrorCode::ConfirmationRequired),
            (E::NotARepository, ErrorCode::NotARepository),
            (E::NothingToCommit, ErrorCode::Conflict),
            (E::NoSuchBranch("x".to_owned()), ErrorCode::NotFound),
            (
                E::Git {
                    command: "commit".to_owned(),
                    status: 1,
                    stderr: "hook".to_owned(),
                },
                ErrorCode::GitFailed,
            ),
        ];
        for (err, code) in cases {
            assert_eq!(git_error(err).code, code);
        }
    }

    #[test]
    fn paths_should_compare_as_windows_compares_them() {
        assert_eq!(
            normalise(r"\\?\C:\Data\WT\ab12\Repo\"),
            normalise("c:/data/wt/ab12/repo")
        );
    }
}

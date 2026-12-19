//! The worktrees the engine made for sessions: which session works in
//! one (the mark in the session list, the branch in the feed's header),
//! and removing one.
//!
//! The session list's rows do not say whether a session has a worktree
//! (`SessionSummary` has no such field), so the window reads
//! `worktrees.list` on every connection and after it created or removed
//! one; each worktree names its sessions.
//!
//! Removing goes in two steps, as the engine offers it: a report first
//! (`dry_run`) that shows what would be lost, then the removal. A clean
//! worktree goes with one press of «Убрать»; one with changed or untracked
//! files goes only by force, and force takes a second, fresh press within
//! [`ARM_TIMEOUT`] — the files are deleted for good.

use std::time::Instant;

use navak_core::model::SessionId;
use navak_ipc::{PendingWork, RemovalOutcome, RemoveWorktree, WorktreeInfo, WorktreeState};

use super::ARM_TIMEOUT;
use crate::engine::{
    ActionError, CHANGES_REQUESTS, GitRefusal, PanelOp, PanelReply, PanelRequest, RequestId,
    WORKTREE_REQUESTS,
};

/// Where a removal is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removal {
    /// The report is being read.
    Checking {
        /// The worktree's folder.
        path: String,
        /// Its branch.
        branch: String,
    },
    /// The report came: what would be lost.
    Report {
        /// The worktree's folder.
        path: String,
        /// Its branch.
        branch: String,
        /// What is not saved elsewhere.
        pending: PendingWork,
        /// When the forced removal was armed, if it was.
        armed: Option<Instant>,
    },
    /// The removal is under way.
    Removing {
        /// The worktree's folder.
        path: String,
        /// Whether by force.
        force: bool,
    },
    /// The removal finished.
    Done {
        /// What came of it.
        outcome: RemovalOutcome,
        /// The branch stays: it has commits found nowhere else.
        branch_kept: bool,
        /// The branch.
        branch: String,
    },
    /// The engine refused or did not answer.
    Failed(RemovalError),
}

/// Why a removal did not go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemovalError {
    /// A call did not go.
    Refused(ActionError),
    /// Git refused: its words.
    Git(GitRefusal, String),
}

impl Removal {
    /// Whether the report shows files that would be lost.
    pub fn unclean(&self) -> bool {
        matches!(self, Self::Report { pending, .. } if lost_files(pending))
    }
}

/// Whether a report lists files that a removal deletes.
pub fn lost_files(pending: &PendingWork) -> bool {
    pending.changed_total > 0
        || pending.untracked_total > 0
        || !pending.changed.is_empty()
        || !pending.untracked.is_empty()
}

/// What a press of the removal's button did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Press {
    /// Nothing: no report, or a repeat of a held key.
    Nothing,
    /// The forced removal is armed: the same press again removes.
    Armed,
    /// The call to send.
    Send(PanelRequest),
}

/// The worktrees of sessions and the removal under way.
#[derive(Debug, Default)]
pub struct Worktrees {
    list: Vec<WorktreeInfo>,
    read: bool,
    asked_list: Option<RequestId>,
    asked_removal: Option<RequestId>,
    removal: Option<Removal>,
    next_request: u64,
}

impl Worktrees {
    /// Nothing read yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether an answer is this model's.
    pub fn owns(request: RequestId) -> bool {
        (WORKTREE_REQUESTS..CHANGES_REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp) -> PanelRequest {
        self.next_request += 1;
        PanelRequest {
            request: RequestId(WORKTREE_REQUESTS + self.next_request),
            op,
        }
    }

    /// Reads the list again (on a connection, after a creation or a
    /// removal); nothing while a read is under way.
    pub fn refresh(&mut self) -> Option<PanelRequest> {
        if self.asked_list.is_some() {
            return None;
        }
        let ask = self.ask(PanelOp::Worktrees);
        self.asked_list = Some(ask.request);
        Some(ask)
    }

    /// Whether the list was read once.
    pub fn is_read(&self) -> bool {
        self.read
    }

    /// Every worktree.
    pub fn list(&self) -> &[WorktreeInfo] {
        &self.list
    }

    /// The worktree `session` works in.
    pub fn of_session(&self, session: &SessionId) -> Option<&WorktreeInfo> {
        self.list
            .iter()
            .filter(|info| info.state != WorktreeState::Removing)
            .find(|info| info.sessions.contains(session))
    }

    /// The branch of `session`'s worktree.
    pub fn branch_of(&self, session: &SessionId) -> Option<&str> {
        self.of_session(session).map(|info| info.branch.as_str())
    }

    /// Every session that works in a worktree.
    pub fn sessions(&self) -> Vec<SessionId> {
        self.list
            .iter()
            .filter(|info| info.state != WorktreeState::Removing)
            .flat_map(|info| info.sessions.iter().cloned())
            .collect()
    }

    /// The removal under way or finished, while its panel shows.
    pub fn removal(&self) -> Option<&Removal> {
        self.removal.as_ref()
    }

    /// Starts removing `session`'s worktree: the report first. `None`
    /// when the session has none (or a removal is under way).
    pub fn start_removal(&mut self, session: &SessionId) -> Option<PanelRequest> {
        if matches!(self.removal, Some(Removal::Removing { .. })) {
            return None;
        }
        let info = self.of_session(session)?;
        let (path, branch) = (info.path.clone(), info.branch.clone());
        let ask = self.ask(PanelOp::RemoveWorktree(RemoveWorktree {
            path: path.clone(),
            force: false,
            dry_run: true,
        }));
        self.asked_removal = Some(ask.request);
        self.removal = Some(Removal::Checking { path, branch });
        Some(ask)
    }

    /// The removal's button: a clean worktree goes at once; one with files
    /// to lose arms first, and the second fresh press within
    /// [`ARM_TIMEOUT`] removes it by force. `held` says the key repeats.
    pub fn press_remove(&mut self, held: bool, now: Instant) -> Press {
        let Some(Removal::Report {
            path,
            pending,
            armed,
            ..
        }) = &mut self.removal
        else {
            return Press::Nothing;
        };
        let force = lost_files(pending);
        if force {
            let confirms = armed.is_some_and(|at| now.saturating_duration_since(at) < ARM_TIMEOUT);
            if !confirms {
                if held && armed.is_some() {
                    return Press::Nothing;
                }
                *armed = Some(now);
                return Press::Armed;
            }
            if held {
                return Press::Nothing;
            }
        }
        let path = path.clone();
        let ask = self.ask(PanelOp::RemoveWorktree(RemoveWorktree {
            path: path.clone(),
            force,
            dry_run: false,
        }));
        self.asked_removal = Some(ask.request);
        self.removal = Some(Removal::Removing { path, force });
        Press::Send(ask)
    }

    /// Focus left the removal: an armed force is dropped.
    pub fn focus_left(&mut self) {
        if let Some(Removal::Report { armed, .. }) = &mut self.removal {
            *armed = None;
        }
    }

    /// Whether the forced removal waits for its second press.
    pub fn force_armed(&self) -> bool {
        matches!(&self.removal, Some(Removal::Report { armed: Some(_), .. }))
    }

    /// Closes the removal's panel; a removal under way still finishes.
    pub fn close_removal(&mut self) {
        if !matches!(self.removal, Some(Removal::Removing { .. })) {
            self.removal = None;
            self.asked_removal = None;
        }
    }

    /// The engine answered; returns what to read next.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Option<PanelRequest> {
        if self.asked_list == Some(request) {
            self.asked_list = None;
            if let Ok(PanelReply::Worktrees(list)) = outcome {
                self.list = list.worktrees;
                self.read = true;
            }
            return None;
        }
        if self.asked_removal != Some(request) {
            return None;
        }
        self.asked_removal = None;
        let (path, branch) = match &self.removal {
            Some(Removal::Checking { path, branch }) => (path.clone(), branch.clone()),
            Some(Removal::Removing { path, .. }) => {
                let branch = self
                    .list
                    .iter()
                    .find(|info| info.path == *path)
                    .map(|info| info.branch.clone())
                    .unwrap_or_default();
                (path.clone(), branch)
            }
            _ => return None,
        };
        self.removal = Some(match outcome {
            Ok(PanelReply::WorktreeRemoval(removal)) => match removal.outcome {
                // A report, or files appeared since it: show what is left.
                RemovalOutcome::Checked | RemovalOutcome::NotClean => Removal::Report {
                    path,
                    branch,
                    pending: removal.pending.unwrap_or_default(),
                    armed: None,
                },
                outcome => Removal::Done {
                    outcome,
                    branch_kept: removal.branch_kept,
                    branch,
                },
            },
            Ok(PanelReply::GitRefused { refusal, detail }) => {
                Removal::Failed(RemovalError::Git(refusal, detail))
            }
            Ok(_) => Removal::Failed(RemovalError::Refused(ActionError::Failed)),
            Err(error) => Removal::Failed(RemovalError::Refused(error)),
        });
        if matches!(self.removal, Some(Removal::Done { .. })) {
            return self.refresh();
        }
        None
    }
}

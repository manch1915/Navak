//! Runs the command that the desktop selected and the outbox approved for this project.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use navak_core::model::SessionId;
use navak_ipc::{
    PreviewRestartTarget, PreviewServerReply as Reply, PreviewServerRequest as Request, RpcError,
};
use navak_preview::{
    Fingerprint, MemoryApprovals, Options, ReviewedRun, ServerState, StartError, Supervisor,
    SystemClock,
};

use crate::secrets::Masking;
use navak_store::Store;

mod agent;
pub(crate) use agent::AgentServers;

#[cfg(test)]
mod tests;

fn running(port: u16, reviewed: Option<ReviewedRun>, session: &SessionId) -> Reply {
    Reply::Running {
        port,
        restart: reviewed.and_then(|run| {
            Some(PreviewRestartTarget {
                selection: super::review::selection_for_digest(session, &run.digest.0)?,
                run_id: run.id,
            })
        }),
    }
}

async fn selected(
    session: &SessionId,
    root: &Path,
    selection: &str,
) -> Result<super::review::Launch, StartError> {
    let session = session.clone();
    let root = root.to_owned();
    let selection = selection.to_owned();
    tokio::task::spawn_blocking(move || super::review::selected_launch(&session, &root, &selection))
        .await
        .map_err(|_| StartError::Changed)?
        .map_err(|_| StartError::Changed)
}

/// Keeping the launch identity alongside its URL distinguishes restarts on the same port.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ViewOrigin {
    pub(super) url: String,
    root: PathBuf,
    reviewed: ReviewedRun,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct AgentRun {
    origin: ViewOrigin,
    listener: navak_win::socket::ListenerIdentity,
    pub(super) target: navak_store::PreviewTarget,
}

#[derive(Clone, Debug)]
pub(crate) struct Servers {
    supervisor: Option<Arc<Supervisor>>,
    stopping: Arc<AtomicBool>,
    // Resolve the stored cwd and register the project's control operations in arrival order.
    // Concurrent requests may otherwise resume out of order after their database lookups.
    launch_order: Arc<tokio::sync::Mutex<()>>,
}

impl Servers {
    pub(crate) fn new(data_dir: &Path, masking: &Masking) -> Self {
        let supervisor = masking.live().map(|mask| {
            Arc::new(Supervisor::new(
                Arc::new(MemoryApprovals::default()),
                mask,
                Arc::new(SystemClock::new()),
                Options {
                    log_dir: Some(data_dir.join("logs").join("preview")),
                    ..Options::default()
                },
            ))
        });
        Self {
            supervisor,
            stopping: Arc::default(),
            launch_order: Arc::default(),
        }
    }

    pub(crate) fn start_idle_timer(&self) -> tokio::task::JoinHandle<()> {
        let supervisor = self.supervisor.clone();
        tokio::spawn(async move {
            if let Some(supervisor) = supervisor {
                loop {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    supervisor.stop_idle().await;
                }
            }
        })
    }

    pub(crate) async fn shutdown(&self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(supervisor) = &self.supervisor {
            supervisor.stop_all().await;
        }
    }

    /// The page origin comes from the server whose readiness the supervisor verified.
    pub(super) fn view_origin(&self, root: PathBuf) -> Result<ViewOrigin, RpcError> {
        if self.stopping.load(Ordering::Acquire) {
            return Err(RpcError::conflict("engine is stopping"));
        }
        let supervisor = self
            .supervisor
            .as_ref()
            .ok_or_else(|| RpcError::internal("preview mask unavailable"))?;
        match supervisor.status(&root).state {
            ServerState::Running {
                url,
                reviewed: Some(run),
                ..
            } => Ok(ViewOrigin {
                url: url.to_url(),
                root,
                reviewed: run,
            }),
            _ => Err(RpcError::conflict("the preview server is not running")),
        }
    }

    pub(super) async fn check_agent_run(
        &self,
        store: &Store,
        session: &SessionId,
        expected: &ViewOrigin,
    ) -> Result<AgentRun, RpcError> {
        let fail = || RpcError::conflict("preview access expired");
        let run = &expected.reviewed;
        let selection =
            super::review::selection_for_digest(session, &run.digest.0).ok_or_else(fail)?;
        if run.selection.as_ref() != Some(&selection) {
            return Err(fail());
        }
        let (_, name, digest) = self
            .reviewed_launch(store, session, &expected.root, &selection, Some(run.digest))
            .await
            .map_err(|_| fail())?;
        if self.view_origin(expected.root.clone())? != *expected {
            return Err(fail());
        }
        let supervisor = self.supervisor.clone().ok_or_else(fail)?;
        let root = expected.root.clone();
        let id = run.id.clone();
        let listener =
            tokio::task::spawn_blocking(move || supervisor.listener_for_view(&root, &id))
                .await
                .map_err(|_| fail())?
                .ok_or_else(fail)?;
        Ok(AgentRun {
            origin: expected.clone(),
            listener,
            target: navak_store::PreviewTarget::new(
                expected.root.to_str().ok_or_else(fail)?,
                &name,
                digest.0,
            ),
        })
    }

    /// Pin this run and recheck its bound listener on the database worker before delivery.
    pub(super) fn current_agent_lease(&self, run: &AgentRun) -> Option<navak_preview::ViewLease> {
        let supervisor = self.supervisor.as_ref()?;
        let origin = &run.origin;
        let lease = self.lease_view(origin)?;
        let listener = supervisor.listener_for_view(&origin.root, &origin.reviewed.id)?;
        (listener == run.listener).then_some(lease)
    }

    pub(super) fn lease_view(&self, origin: &ViewOrigin) -> Option<navak_preview::ViewLease> {
        self.supervisor
            .as_ref()?
            .lease_view(&origin.root, &origin.reviewed.id)
    }

    pub(crate) async fn apply(
        &self,
        store: &Store,
        request: Request,
        desktop: bool,
    ) -> Result<Reply, RpcError> {
        if !desktop && !matches!(request, Request::Status { .. }) {
            return Err(navak_ipc::roles::forbidden("preview.server"));
        }
        if self.stopping.load(Ordering::Acquire) {
            return Err(RpcError::conflict("engine is stopping"));
        }
        let supervisor = self
            .supervisor
            .as_ref()
            .ok_or_else(|| RpcError::internal("preview mask unavailable"))?;
        let register = if matches!(request, Request::Status { .. }) {
            None
        } else {
            Some(self.launch_order.lock().await)
        };
        let session_id = request.session_id().clone();
        let root = PathBuf::from(super::session_cwd(store, &session_id).await?);
        if !root.is_absolute() {
            return Err(RpcError::bad_request(
                "preview requires a project directory",
            ));
        }
        let (selection, expected_id) = match request {
            Request::Status { .. } => {
                // The active Browser tab polls while its server is live. Once closed or
                // disconnected, its heartbeat ends without an extra disconnect hook.
                if desktop {
                    supervisor.touch(&root);
                }
                return Ok(match supervisor.status(&root).state {
                    ServerState::Stopped | ServerState::Exited { .. } => Reply::Stopped,
                    ServerState::Starting { .. } => Reply::Starting,
                    ServerState::Failed { .. } => Reply::Failed,
                    ServerState::Running { url, reviewed, .. } => {
                        running(url.port, reviewed.filter(|_| desktop), &session_id)
                    }
                });
            }
            Request::Stop { .. } => {
                let attempt = supervisor.reserve_stop(&root);
                drop(register);
                let stopped = match attempt {
                    Some(attempt) => attempt.stop().await,
                    None => false,
                };
                // An exited root can still have live descendants in its job.
                if !stopped && !matches!(supervisor.status(&root).state, ServerState::Stopped) {
                    return Err(RpcError::conflict(
                        "could not confirm preview server shutdown",
                    ));
                }
                return Ok(Reply::Stopped);
            }
            Request::Start { selection, .. } => (selection, None),
            Request::Restart { target, .. } => (target.selection, Some(target.run_id)),
        };
        let attempt = supervisor
            .reserve_start(&root)
            .map_err(|_| RpcError::conflict("preview is stopping"))?;
        drop(register);
        let review =
            |expected| self.reviewed_launch(store, &session_id, &root, &selection, expected);
        Ok(
            match attempt
                .start_for_session(
                    uuid::Uuid::new_v4().to_string(),
                    expected_id.as_deref(),
                    Some(selection.clone()),
                    review,
                )
                .await
            {
                Ok(started) => running(started.url.port, started.reviewed, &session_id),
                Err(StartError::NotApproved) => Reply::NeedsReview,
                Err(StartError::Changed) => {
                    return Err(RpcError::conflict(
                        "preview selection or running instance changed",
                    ));
                }
                Err(StartError::Cancelled) => Reply::Stopped,
                Err(_) => Reply::Failed,
            },
        )
    }

    async fn reviewed_launch(
        &self,
        store: &Store,
        session: &SessionId,
        root: &Path,
        selection: &str,
        expected: Option<Fingerprint>,
    ) -> Result<(navak_preview::LaunchFile, String, Fingerprint), StartError> {
        let launch = selected(session, root, selection).await?;
        if expected.is_some_and(|digest| digest != launch.digest) {
            return Err(StartError::Changed);
        }
        let owner = session.clone();
        let target = launch.target;
        if !store
            .call(move |db| db.preview_approved(&owner, &target))
            .await
            .unwrap_or(false)
        {
            return Err(StartError::NotApproved);
        }
        // Database work can queue. Resolve the same selection once more before replacing
        // a live process, and launch the snapshot that passed this check.
        let launch = if expected.is_some() {
            selected(session, root, selection).await?
        } else {
            launch
        };
        if self.stopping.load(Ordering::Acquire) {
            return Err(StartError::Cancelled);
        }
        Ok((launch.file, launch.name, launch.digest))
    }
}

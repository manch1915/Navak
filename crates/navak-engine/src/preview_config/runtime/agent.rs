//! Server control for one interactive gateway client. Only the desktop seals permission cards.
use super::super::review;
use super::{Servers, ViewOrigin};
use crate::outbox::Outbox;
use navak_core::{
    model::{SessionClass, SessionId},
    preview::DevserverRequest,
};
use navak_ipc::PREVIEW_CONFIG_ROWS;
use navak_mcp::ArtifactSession;
use navak_preview::{Fingerprint, ServerState, StartError, config};
use navak_store::{PreviewTarget, Store};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

mod logs;

const DENIED: &str = "devserver unavailable or permission expired";
use navak_store::PREVIEW_LOG_BYTES as LOG_BYTES;
use navak_store::PREVIEW_LOG_LINES as LOG_LINES;

/// A short response commit. Acquire the session grant before the run lease; never hold
/// a run's closing/exit guards while waiting for the session grant or SQLite.
pub(super) struct LogHandoff<P> {
    lease: navak_preview::ViewLease,
    _grant: P,
}
impl<P> LogHandoff<P> {
    pub(super) fn pin(
        supervisor: &navak_preview::Supervisor,
        root: &Path,
        run: &navak_preview::ReviewedRun,
        permit: impl FnOnce() -> Option<P>,
    ) -> Option<Self> {
        let grant = permit()?;
        let lease = supervisor.lease_view(root, &run.id)?;
        if !matches!(supervisor.status(root).state,ServerState::Running{reviewed:Some(r),..} if r==*run)
        {
            return None;
        }
        Some(Self {
            lease,
            _grant: grant,
        })
    }
    pub(super) fn publish<T>(self, commit: impl FnOnce() -> Option<T>) -> Option<T> {
        self.lease.if_current(commit).flatten()
    }
}

#[derive(Clone)]
pub(crate) struct AgentServers {
    servers: Servers,
    outbox: Outbox,
}

#[derive(Clone)]
struct Caller {
    store: Store,
    grant: ArtifactSession,
    session: SessionId,
    root: PathBuf,
}

impl Caller {
    async fn bind(store: Store, grant: ArtifactSession) -> Result<Self, &'static str> {
        let session = SessionId(grant.current().ok_or(DENIED)?.to_owned());
        let root = Self::directory(&store, &session).await?;
        grant.current().ok_or(DENIED)?;
        Ok(Self {
            store,
            grant,
            session,
            root,
        })
    }

    async fn directory(store: &Store, session: &SessionId) -> Result<PathBuf, &'static str> {
        let session = session.clone();
        let row = store
            .call(move |db| db.session(&session))
            .await
            .map_err(|_| DENIED)?;
        let root = PathBuf::from(row.cwd);
        if row.archived
            || row.class != SessionClass::Interactive
            || !row.state.has_process()
            || !root.is_absolute()
        {
            return Err(DENIED);
        }
        Ok(root)
    }

    async fn active(&self) -> bool {
        self.grant.current() == Some(self.session.as_str())
            && Self::directory(&self.store, &self.session)
                .await
                .is_ok_and(|root| root == self.root)
    }

    async fn approved(&self, target: PreviewTarget) -> bool {
        let id = self.session.clone();
        self.store
            .call(move |db| db.preview_approved(&id, &target))
            .await
            .unwrap_or(false)
    }
}

fn candidates(root: &Path, id: &SessionId) -> Result<Vec<(String, PreviewTarget)>, &'static str> {
    let Some(file) = config::load(root).map_err(|_| DENIED)? else {
        return Ok(Vec::new());
    };
    Ok(file
        .servers
        .iter()
        .take(PREVIEW_CONFIG_ROWS)
        .filter_map(|server| {
            Some((
                review::selection(id, root, file.source, server)?,
                review::launch_target(root, file.source, server)?,
            ))
        })
        .collect())
}

impl AgentServers {
    pub(crate) fn new(servers: Servers, outbox: Outbox) -> Self {
        Self { servers, outbox }
    }

    pub(crate) async fn call(
        &self,
        store: Store,
        grant: ArtifactSession,
        request: DevserverRequest,
    ) -> Result<Value, &'static str> {
        if !request.valid()
            || self
                .servers
                .stopping
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(DENIED);
        }
        let caller = Caller::bind(store, grant).await?;
        let supervisor = self.servers.supervisor.as_ref().ok_or(DENIED)?;
        match request {
            DevserverRequest::Status {} => {
                let root = caller.root.clone();
                let id = caller.session.clone();
                let rows = tokio::task::spawn_blocking(move || candidates(&root, &id))
                    .await
                    .map_err(|_| DENIED)??;
                let id = caller.session.clone();
                let approved = caller
                    .store
                    .call(move |db| {
                        let mut choices = Vec::new();
                        for (selection, target) in rows {
                            if db.preview_approved(&id, &target)? {
                                choices.push(selection);
                            }
                        }
                        Ok(choices)
                    })
                    .await
                    .map_err(|_| DENIED)?;
                let mut status = match supervisor.status(&caller.root).state {
                    ServerState::Running { .. } => {
                        let origin = self
                            .servers
                            .view_origin(caller.root.clone())
                            .map_err(|_| DENIED)?;
                        self.running(&caller, &origin).await?
                    }
                    ServerState::Starting { .. } => json!({"state":"unavailable"}),
                    ServerState::Exited { .. } => {
                        let run = supervisor
                            .tracked_reviewed_run(&caller.root)
                            .ok_or(DENIED)?;
                        let selection = run.selection.as_ref().ok_or(DENIED)?;
                        self.check(&caller, selection, Some(run.digest))
                            .await
                            .map_err(|_| DENIED)?;
                        json!({"state":"exited","selection":selection,"run_id":run.id})
                    }
                    ServerState::Failed { .. } | ServerState::Stopped => json!({"state":"stopped"}),
                };
                if !caller.active().await {
                    return Err(DENIED);
                }
                let _permit = caller.grant.write_permit().ok_or(DENIED)?;
                status["selections"] = json!(approved);
                Ok(status)
            }
            op @ (DevserverRequest::Start { .. } | DevserverRequest::Stop { .. }) => {
                // Finish post-spawn readiness and scoped cleanup even if the MCP client stops
                // polling. A withdrawn, still-waiting request cannot start a process later.
                let stop = tokio_util::sync::CancellationToken::new();
                let _waiting = stop.clone().drop_guard();
                let service = self.clone();
                tokio::spawn(async move { service.change(caller, op, stop).await })
                    .await
                    .map_err(|_| DENIED)?
            }
            DevserverRequest::Logs {
                selection,
                run_id,
                errors_only,
            } => {
                let origin = self.target(&caller, &selection, &run_id).await?;
                self.logs(&caller, &selection, &origin, errors_only).await
            }
        }
    }

    async fn change(
        &self,
        caller: Caller,
        op: DevserverRequest,
        stop: tokio_util::sync::CancellationToken,
    ) -> Result<Value, &'static str> {
        let supervisor = self.servers.supervisor.as_ref().ok_or(DENIED)?;
        let permit = || {
            if stop.is_cancelled() {
                None
            } else {
                caller.grant.write_permit()
            }
        };
        match op {
            DevserverRequest::Start { selection } => {
                let attempt = supervisor.reserve_start(&caller.root).map_err(|_| DENIED)?;
                let check = |expected| self.check(&caller, &selection, expected);
                let target = super::selected(&caller.session, &caller.root, &selection)
                    .await
                    .map_err(|_| DENIED)?
                    .target;
                let dispatch_grant = caller.grant.clone();
                let store = caller.store.clone();
                let session = caller.session.clone();
                let stopped = stop.clone();
                let runtime = tokio::runtime::Handle::current();
                let dispatch = move |action: navak_preview::PreparedSpawn| async move {
                    store
                        .call(move |db| {
                            db.with_preview_permissions(&session, &[target], || {
                                let _permit =
                                    dispatch_grant.write_permit().ok_or(StartError::Cancelled)?;
                                if stopped.is_cancelled() {
                                    return Err(StartError::Cancelled);
                                }
                                let _enter = runtime.enter();
                                action.execute()
                            })
                        })
                        .await
                        .map_err(|_| StartError::NotApproved)?
                        .ok_or(StartError::NotApproved)?
                };
                let grant = caller.grant.clone();
                let cancelled = stop.clone();
                let signal = async move {
                    tokio::select! {()=grant.invalidated()=>(), ()=cancelled.cancelled()=>()}
                };
                let started = attempt
                    .start_if_vacant(
                        uuid::Uuid::new_v4().to_string(),
                        selection.clone(),
                        check,
                        permit,
                        signal,
                        dispatch,
                    )
                    .await
                    .map_err(|_| DENIED)?;
                let new_run = started.reviewed.ok_or(DENIED)?;
                let result = async {
                    let origin = self
                        .servers
                        .view_origin(caller.root.clone())
                        .map_err(|_| DENIED)?;
                    if new_run != origin.reviewed || permit().is_none() {
                        return Err(DENIED);
                    }
                    self.running(&caller, &origin).await
                }
                .await;
                if result.is_err() || permit().is_none() {
                    // This newly launched child belongs to this operation. A later replacement
                    // must survive cancellation or failed listener attestation.
                    supervisor
                        .stop_reviewed_if(
                            &caller.root,
                            &new_run,
                            || std::future::ready(true),
                            || Some(()),
                        )
                        .await;
                    return Err(DENIED);
                }
                result
            }
            DevserverRequest::Stop { selection, run_id } => {
                let run = supervisor
                    .tracked_reviewed_run(&caller.root)
                    .filter(|run| {
                        run.id == run_id && run.selection.as_deref() == Some(selection.as_str())
                    })
                    .ok_or(DENIED)?;
                let target = super::selected(&caller.session, &caller.root, &selection)
                    .await
                    .map_err(|_| DENIED)?
                    .target;
                let check = || async {
                    if self
                        .check(&caller, &selection, Some(run.digest))
                        .await
                        .is_err()
                    {
                        return false;
                    }
                    let session = caller.session.clone();
                    let grant = caller.grant.clone();
                    let stop = stop.clone();
                    caller
                        .store
                        .call(move |db| {
                            db.with_preview_permissions(&session, &[target], || {
                                !stop.is_cancelled() && grant.write_permit().is_some()
                            })
                        })
                        .await
                        .is_ok_and(|result| result == Some(true))
                };
                if !supervisor
                    .stop_reviewed_if(&caller.root, &run, check, permit)
                    .await
                {
                    return Err(DENIED);
                }
                Ok(json!({"state":"stopped"}))
            }
            _ => Err(DENIED),
        }
    }

    async fn check(
        &self,
        caller: &Caller,
        selection: &str,
        expected: Option<Fingerprint>,
    ) -> Result<(config::LaunchFile, String, Fingerprint), StartError> {
        if !caller.active().await {
            return Err(StartError::Cancelled);
        }
        self.servers
            .reviewed_launch(
                &caller.store,
                &caller.session,
                &caller.root,
                selection,
                expected,
            )
            .await
    }

    async fn target(
        &self,
        caller: &Caller,
        selection: &str,
        id: &str,
    ) -> Result<ViewOrigin, &'static str> {
        let origin = self
            .servers
            .view_origin(caller.root.clone())
            .map_err(|_| DENIED)?;
        if origin.reviewed.id != id || origin.reviewed.selection.as_deref() != Some(selection) {
            return Err(DENIED);
        }
        self.servers
            .check_agent_run(&caller.store, &caller.session, &origin)
            .await
            .map_err(|_| DENIED)?;
        Ok(origin)
    }

    async fn running(&self, caller: &Caller, origin: &ViewOrigin) -> Result<Value, &'static str> {
        self.servers
            .check_agent_run(&caller.store, &caller.session, origin)
            .await
            .map_err(|_| DENIED)?;
        if !caller.active().await {
            return Err(DENIED);
        }
        let _permit = caller.grant.write_permit().ok_or(DENIED)?;
        if self.servers.view_origin(caller.root.clone()).as_ref().ok() != Some(origin) {
            return Err(DENIED);
        }
        let local = navak_preview::LocalUrl::parse(&origin.url).map_err(|_| DENIED)?;
        Ok(
            json!({"state":"running","selection":origin.reviewed.selection,"run_id":origin.reviewed.id,"port":local.port}),
        )
    }

    async fn logs(
        &self,
        caller: &Caller,
        selection: &str,
        origin: &ViewOrigin,
        errors: bool,
    ) -> Result<Value, &'static str> {
        let launch = super::selected(&caller.session, &caller.root, selection)
            .await
            .map_err(|_| DENIED)?;
        if launch.digest != origin.reviewed.digest {
            return Err(DENIED);
        }
        let id = uuid::Uuid::parse_str(&origin.reviewed.id).map_err(|_| DENIED)?;
        let target = launch.target.for_agent_logs(id, errors);
        if !caller.approved(target).await {
            if !caller.active().await {
                return Err(DENIED);
            }
            let id = caller.session.clone();
            let index = caller
                .store
                .call(move |db| db.preview_log_request_index(&id, &target))
                .await
                .map_err(|_| DENIED)?;
            let card =
                review::log_card(caller.session.clone(), target, index).map_err(|_| DENIED)?;
            let held = self
                .outbox
                .hold_preview(card, target)
                .await
                .map_err(|_| DENIED)?;
            let card_id = held.id.clone();
            let pending = caller
                .store
                .call(move |db| db.outbox_entry(&card_id))
                .await
                .map_err(|_| DENIED)?;
            if !caller.active().await {
                return Err(DENIED);
            }
            match pending.state {
                navak_core::outbox::OutboxState::Pending => {
                    return Ok(json!({"state":"needs_log_review","card_id":held.id}));
                }
                // An owner may approve after the initial lookup but before the response.
                navak_core::outbox::OutboxState::Approved if caller.approved(target).await => {}
                _ => return Err(DENIED),
            }
        }
        let live = self.outbox.masking().live().ok_or(DENIED)?;
        let read = logs::Read::begin(live.clone(), launch.file.project_mask(live));
        let supervisor = Arc::clone(self.servers.supervisor.as_ref().ok_or(DENIED)?);
        let rows = supervisor
            .reviewed_logs(&caller.root, &origin.reviewed, LOG_LINES, errors)
            .ok_or(DENIED)?;
        let value = read.project(rows)?;
        self.servers
            .check_agent_run(&caller.store, &caller.session, origin)
            .await
            .map_err(|_| DENIED)?;
        if !caller.active().await {
            return Err(DENIED);
        }
        let fresh = super::selected(&caller.session, &caller.root, selection)
            .await
            .map_err(|_| DENIED)?;
        if fresh.digest != origin.reviewed.digest || !read.fits_current_project(&value, &fresh.file)
        {
            return Err(DENIED);
        }
        let root = caller.root.clone();
        let run = origin.reviewed.clone();
        let session = caller.session.clone();
        let grant = caller.grant.clone();
        let publish = move |data| {
            let handoff = LogHandoff::pin(&supervisor, &root, &run, || grant.write_permit())?;
            handoff.publish(|| read.release(data))
        };
        let committing = publish.clone();
        let staged = caller
            .store
            .call(move |db| {
                db.release_preview_logs(&session, launch.target, target, || committing(value))
            })
            .await
            .map_err(|_| DENIED)?
            .ok_or(DENIED)?;
        // The database commit and waking the HTTP worker can take time. Revalidate
        // on that worker immediately before returning the already-assembled data.
        publish(staged).ok_or(DENIED)
    }
}

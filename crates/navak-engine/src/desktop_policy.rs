//! Installation-local policy. The service can present only an opaque reference to a
//! previously verified target. Owner cards bind issuance to a held process handle.

use navak_core::{
    config::Config,
    desktop::permissions::{AppId, Categorizer, Category, GrantAuthority},
    model::{SessionClass, SessionId},
};
use navak_ipc::{Call, ConnectionContext, DesktopCheck, ErrorCode, Reply, RpcError, roles};
use navak_sessions::PreviewSessionLease;
use std::{
    collections::HashMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Instant, SystemTime},
};

#[derive(Clone, Debug)]
pub(crate) struct DesktopPolicy {
    file: PathBuf,
    state: Arc<Mutex<State>>,
    snapshot_slots: Arc<tokio::sync::Semaphore>,
    inventory_slots: Arc<tokio::sync::Semaphore>,
}

#[derive(Clone, Debug)]
struct BoundProcesses {
    application: Arc<navak_win::pipe_peer::PeerProcess>,
    session_root: Arc<navak_win::pipe_peer::PeerProcess>,
}

impl BoundProcesses {
    fn live(&self) -> bool {
        self.session_root.is_running().unwrap_or(false)
            && self.application.is_running().unwrap_or(false)
    }
}

#[derive(Debug)]
struct Target {
    snapshot_generation: u64,
    session: SessionId,
    lifetime: PreviewSessionLease,
    app: AppId,
    processes: Option<BoundProcesses>,
    grants: GrantAuthority,
}

#[derive(Debug)]
struct SavedPolicy {
    categorizer: Categorizer,
    snapshot: [u8; 32],
    modified: SystemTime,
    bytes: u64,
}

#[derive(Debug)]
struct State {
    policy: Option<SavedPolicy>,
    pending: HashMap<SessionId, cards::Pending>,
    revision: u64,
    targets: HashMap<String, Target>,
}

fn unavailable() -> RpcError {
    RpcError::new(ErrorCode::Unavailable, "desktop policy unavailable")
}

fn read_policy(path: &Path) -> Option<SavedPolicy> {
    // Parse a single bounded snapshot without invoking Config::load's migration writes.
    const LIMIT: usize = 1024 * 1024;
    let mut text = String::new();
    let file = File::open(path).ok()?;
    let before = file.metadata().ok()?;
    let modified = before.modified().ok()?;
    if !before.is_file() || before.len() > LIMIT as u64 {
        return None;
    }
    (&file)
        .take((LIMIT + 1) as u64)
        .read_to_string(&mut text)
        .ok()?;
    let after = file.metadata().ok()?;
    if after.modified().ok()? != modified
        || before.len() != text.len() as u64
        || after.len() != before.len()
        || text.trim().is_empty()
    {
        return None;
    }
    let config = Config::parse(&text).ok()?.config;
    Some(SavedPolicy {
        categorizer: Categorizer::from(&config.desktop),
        snapshot: <sha2::Sha256 as sha2::Digest>::digest(text.as_bytes()).into(),
        modified,
        bytes: before.len(),
    })
}

impl State {
    fn apply(&mut self, policy: Option<SavedPolicy>) {
        if self.policy.as_ref().map(|p| (&p.snapshot, p.modified))
            != policy.as_ref().map(|p| (&p.snapshot, p.modified))
            || policy.is_none()
        {
            self.pending.clear();
        }
        self.targets.retain(|_, target| {
            policy
                .as_ref()
                .is_some_and(|p| p.categorizer.categorize(&target.app) != Category::Forbidden)
        });
        self.policy = policy;
    }

    fn app_for_reference(&self, session: &SessionId, reference: &str) -> Option<&AppId> {
        self.targets
            .get(reference)
            .filter(|t| &t.session == session)
            .map(|t| &t.app)
            .or_else(|| {
                self.pending
                    .get(session)
                    .filter(|p| p.reference == reference)
                    .map(|p| &p.app)
            })
    }

    fn reference_tags(&self, session: &SessionId, reference: &str) -> Option<audit::TargetTags> {
        self.app_for_reference(session, reference)
            .map(|a| audit::TargetTags::from_binding(session, a, reference))
    }

    fn revoke(&mut self, request: &navak_ipc::DesktopRevoke) -> audit::Outcome {
        let app = self
            .app_for_reference(&request.session_id, &request.target)
            .cloned();
        let Some(app) = app else {
            return audit::Outcome::Absent;
        };
        self.pending
            .retain(|id, p| id != &request.session_id || p.app != app);
        self.targets
            .retain(|_, entry| entry.session != request.session_id || entry.app != app);
        audit::Outcome::Revoked
    }

    // The caller holds the installation lock followed by the registration lease.
    // File IO has already completed; this commit only changes installation-local memory.
    fn owner(
        &mut self,
        call: &Call,
        policy: Option<SavedPolicy>,
    ) -> Result<audit::Outcome, RpcError> {
        match call {
            Call::DesktopRevoke(r) => Ok(self.revoke(r)),
            Call::DesktopReload => {
                self.pending.clear();
                self.apply(policy);
                self.policy
                    .as_ref()
                    .map(|_| audit::Outcome::Reloaded)
                    .ok_or_else(unavailable)
            }
            // No pending card and no engine-verified window identity exists yet.
            _ => Err(roles::forbidden(call.method())),
        }
    }

    fn check_saved(
        &mut self,
        file: &Path,
        request: &DesktopCheck,
        connected_at_check: impl FnOnce() -> Option<Instant>,
    ) -> Result<Reply, RpcError> {
        // Unrecognized references cannot make the service repeatedly parse the installation file.
        if self
            .targets
            .get(&request.target)
            .is_none_or(|t| t.session != request.session_id)
        {
            return Err(roles::forbidden("desktop.check"));
        }
        self.refresh(file);
        self.check(request, connected_at_check)
    }

    fn refresh(&mut self, file: &Path) {
        let saved = read_policy(file);
        // An edit without a coordinated reload may contain several saves, including a
        // ban since removed. Previously approved references cannot cross that gap.
        if let (Some(old), Some(new)) = (&self.policy, &saved)
            && (old.modified, old.bytes) != (new.modified, new.bytes)
        {
            self.targets.clear();
        }
        self.apply(saved);
    }

    fn check(
        &self,
        request: &DesktopCheck,
        connected_at_check: impl FnOnce() -> Option<Instant>,
    ) -> Result<Reply, RpcError> {
        let denied = || roles::forbidden("desktop.check");
        let target = self
            .targets
            .get(&request.target)
            .filter(|target| target.session == request.session_id)
            .ok_or_else(denied)?;
        let policy = self.policy.as_ref().ok_or_else(unavailable)?;
        if target.processes.as_ref().is_some_and(|p| !p.live()) {
            return Err(denied());
        }
        let needed = request.action.required_level();
        if policy
            .categorizer
            .categorize(&target.app)
            .ceiling()
            .is_none_or(|cap| needed > cap)
        {
            return Err(denied());
        }
        target
            .lifetime
            .if_current(|| {
                let now = connected_at_check().ok_or_else(denied)?;
                target
                    .grants
                    .reader()
                    .check(&target.app, needed, now)
                    .map(|_| Reply::Done)
                    .map_err(|_| denied())
            })
            .ok_or_else(denied)?
    }
}

impl DesktopPolicy {
    pub(crate) fn new(file: PathBuf) -> Self {
        let policy = read_policy(&file);
        Self {
            file,
            snapshot_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            inventory_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            state: Arc::new(Mutex::new(State {
                policy,
                pending: HashMap::new(),
                revision: 0,
                targets: HashMap::new(),
            })),
        }
    }

    pub(crate) async fn owner(
        &self,
        ctx: ConnectionContext,
        call: Call,
    ) -> Result<Reply, RpcError> {
        let event = match &call {
            Call::DesktopRevoke(r) => Some(audit::Event::new(&r.session_id, audit::Action::Revoke)),
            _ => None,
        };
        let service = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            let denied = || roles::forbidden(call.method());
            let pid = ctx
                .desktop_pid()
                .filter(|_| ctx.role().is_owner() && !ctx.is_closed())
                .ok_or_else(denied)?;
            let mut state = service.state.lock().map_err(|_| unavailable())?;
            let policy = if matches!(call, Call::DesktopReload) {
                read_policy(&service.file)
            } else {
                None
            };
            let tags = match &call {
                Call::DesktopRevoke(r) => state.reference_tags(&r.session_id, &r.target),
                _ => None,
            };
            let outcome = ctx
                .if_registered_desktop(pid, || state.owner(&call, policy))
                .ok_or_else(denied)??;
            Ok((outcome, tags))
        })
        .await
        .unwrap_or_else(|_| Err(unavailable()));
        if let Some(mut event) = event {
            event.bind(result.as_ref().ok().and_then(|(_, tags)| *tags));
            event.emit(match &result {
                Ok((outcome, _)) => *outcome,
                Err(e) => audit::Outcome::failure(&e.code),
            });
        }
        result.map(|_| Reply::Done)
    }

    async fn check_target(
        &self,
        ctx: ConnectionContext,
        request: DesktopCheck,
        event: &mut audit::Event,
    ) -> Result<Reply, RpcError> {
        let service = self.clone();
        let (result, tags) = tokio::task::spawn_blocking(move || {
            let mut state = service.state.lock().map_err(|_| unavailable())?;
            let result = state.check_saved(&service.file, &request, || {
                ctx.session_peer_live().then(Instant::now)
            });
            let tags = state.reference_tags(&request.session_id, &request.target);
            Ok::<_, RpcError>((result, tags))
        })
        .await
        .map_err(|_| unavailable())??;
        event.bind(tags);
        result
    }

    pub(super) async fn check(
        &self,
        manager: &navak_sessions::SessionManager,
        ctx: ConnectionContext,
        request: DesktopCheck,
    ) -> Result<Reply, RpcError> {
        let mut event =
            audit::Event::new(&request.session_id, audit::Action::Check(request.action));
        let result = self.checked_action(manager, ctx, request, &mut event).await;
        event.result(&result, audit::Outcome::Allowed);
        result
    }

    async fn checked_action(
        &self,
        manager: &navak_sessions::SessionManager,
        ctx: ConnectionContext,
        request: DesktopCheck,
        event: &mut audit::Event,
    ) -> Result<Reply, RpcError> {
        self.interactive_peer(manager, &ctx, &request.session_id, "desktop.check")
            .await?;
        self.check_target(ctx, request, event).await
    }

    async fn interactive_peer(
        &self,
        manager: &navak_sessions::SessionManager,
        ctx: &ConnectionContext,
        session: &SessionId,
        method: &'static str,
    ) -> Result<(), RpcError> {
        if ctx.role().own_session() != Some(session) || !ctx.session_peer_live() {
            return Err(roles::forbidden(method));
        }
        let row = manager
            .session(session)
            .await
            .map_err(|_| roles::forbidden(method))?;
        if row.class != SessionClass::Interactive
            || !row.state.has_process()
            || manager.runtime(&row.id).pid.is_none()
        {
            return Err(roles::forbidden(method));
        }
        Ok(())
    }
}
mod apps;
mod audit;
mod cards;
mod snapshot;
#[cfg(test)]
mod tests;

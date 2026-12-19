use super::*;
use navak_core::desktop::permissions::{DEFAULT_IDLE_LIMIT, grant_table};
use navak_ipc::{DesktopAccessRequest, DesktopCard, DesktopDecision};
use navak_win::pipe_peer::PeerProcess;
use std::time::Duration;

#[derive(Debug)]
pub(super) struct Pending {
    card: DesktopCard,
    pub(super) reference: String,
    tags: audit::TargetTags,
    answer: tokio::sync::oneshot::Sender<Option<(navak_ipc::DesktopAccess, audit::TargetTags)>>,
    pub(super) app: AppId,
    processes: BoundProcesses,
    session: PreviewSessionLease,
    requester: ConnectionContext,
    opened_by: Option<ConnectionContext>,
    created: Instant,
}

impl Pending {
    fn current(&self) -> bool {
        !self.answer.is_closed()
            && self.created.elapsed() < Duration::from_secs(120)
            && self.requester.session_peer_live()
            && self
                .opened_by
                .as_ref()
                .is_none_or(|owner| !owner.is_closed())
            && self.session.is_current()
            && self.processes.live()
    }
}

impl DesktopPolicy {
    pub(crate) async fn request(
        &self,
        manager: &navak_sessions::SessionManager,
        ctx: ConnectionContext,
        request: DesktopAccessRequest,
    ) -> Result<Reply, RpcError> {
        let mut event =
            audit::Event::new(&request.session_id, audit::Action::Request(request.level));
        let result = self.request_access(manager, ctx, request).await;
        if let Ok(Some((_, tags))) = &result {
            event.bind(Some(*tags));
        }
        let outcome = if matches!(result, Ok(Some(_))) {
            audit::Outcome::Allowed
        } else {
            audit::Outcome::Denied
        };
        event.result(&result, outcome);
        result.map(|access| Reply::DesktopAccess(access.map(|(v, _)| v)))
    }

    async fn request_access(
        &self,
        manager: &navak_sessions::SessionManager,
        ctx: ConnectionContext,
        request: DesktopAccessRequest,
    ) -> Result<Option<(navak_ipc::DesktopAccess, audit::TargetTags)>, RpcError> {
        let denied = || roles::forbidden("desktop.request_access");
        let id = request.session_id;
        if ctx.role().own_session() != Some(&id) || !ctx.session_peer_live() {
            return Err(denied());
        }
        let session = manager.preview_lease(&id).ok_or_else(denied)?;
        let row = manager.session(&id).await.map_err(|_| denied())?;
        if row.class != SessionClass::Interactive || !row.state.has_process() {
            return Err(denied());
        }
        let root_pid = manager.runtime(&id).pid.ok_or_else(denied)?;
        let service = self.clone();
        let generation = session.clone();
        let reply = tokio::task::spawn_blocking(move || {
            use navak_win::pipe_peer::{InstallDirs, PeerClass, agent_jobs};
            let root = Arc::new(PeerProcess::open(root_pid).map_err(|_| denied())?);
            if !matches!(agent_jobs().classify_opened(&root, SystemTime::now(), &InstallDirs::default()),
                PeerClass::Inside(Some(session)) if session == id.as_str()) {
                return Err(denied());
            }
            let process = Arc::new(PeerProcess::open(request.process_id).map_err(|_| denied())?);
            if !process.owned_by_current_user().unwrap_or(false) {
                return Err(denied());
            }
            let path = process.image_path().map_err(|_| denied())?;
            let path =
                path.to_str()
                    .filter(|p| {
                        p.len() < 4096 && !p.chars().any(|c| {
                            c.is_control()
                                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                        })
                    })
                    .ok_or_else(denied)?;
            let app = AppId::new(path, None);
            let mut state = service.state.lock().map_err(|_| unavailable())?;
            state.refresh(&service.file);
            let policy = state.policy.as_ref().ok_or_else(unavailable)?;
            let category = policy.categorizer.categorize(&app);
            let maximum = request.level.min(category.ceiling().ok_or_else(denied)?);
            state.pending.retain(|_, p| p.current());
            if state.pending.len() >= 32
                || state.pending.contains_key(&id)
                || !ctx.session_peer_live()
                || !session.is_current()
                || !process.is_running().unwrap_or(false)
            {
                return Err(denied());
            }
            state.revision = state.revision.checked_add(1).ok_or_else(unavailable)?;
            let card = DesktopCard {
                id: uuid::Uuid::new_v4().to_string(),
                revision: state.revision,
                session_id: id.clone(),
                path: path.to_owned(),
                process_id: process.pid(),
                category,
                requested: request.level,
                maximum,
            };
            let (answer, reply) = tokio::sync::oneshot::channel();
            let reference=uuid::Uuid::new_v4().to_string();
            let tags=audit::TargetTags::from_binding(&id,&app,&reference);
            state.pending.insert(
                id,
                Pending {
                    card,
                    reference,tags,
                    answer,
                    processes: BoundProcesses { application: process, session_root: root },
                    app,
                    session,
                    requester: ctx,
                    opened_by: None,
                    created: Instant::now(),
                },
            );
            Ok(reply)
        })
        .await
        .map_err(|_| unavailable())??;
        let result = tokio::select! {
            _ = generation.revoked() => None,
            answer = tokio::time::timeout(Duration::from_secs(120), reply) => answer.ok().and_then(Result::ok).flatten(),
        };
        Ok(result)
    }

    pub(crate) async fn card(&self, ctx: ConnectionContext, call: Call) -> Result<Reply, RpcError> {
        let event = match &call {
            Call::DesktopDecide(d) => Some((
                audit::Event::new(&d.session_id, audit::Action::Decide(d.level)),
                if d.level.is_some() {
                    audit::Outcome::Granted
                } else {
                    audit::Outcome::Declined
                },
            )),
            _ => None,
        };
        let service = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            let denied = || roles::forbidden(call.method());
            let pid = ctx
                .desktop_pid()
                .filter(|_| ctx.role().is_owner())
                .ok_or_else(denied)?;
            let mut state = service.state.lock().map_err(|_| unavailable())?;
            if !state.pending.is_empty() {
                state.refresh(&service.file);
                state.pending.retain(|_, p| p.current());
            }
            match &call {
                Call::DesktopCardNext => ctx
                    .if_registered_desktop(pid, || {
                        let next = state
                            .pending
                            .values_mut()
                            .filter(|p| {
                                p.opened_by
                                    .as_ref()
                                    .is_none_or(|owner| owner.id() == ctx.id())
                            })
                            .min_by_key(|p| p.card.revision);
                        Reply::DesktopCard(next.map(|p| {
                            p.opened_by = Some(ctx.clone());
                            p.card.clone()
                        }))
                    })
                    .ok_or_else(denied)
                    .map(|reply| (reply, None)),
                Call::DesktopDecide(decision) => {
                    let tags = state.pending.get(&decision.session_id).map(|p| p.tags);
                    state.decide(&ctx, pid, decision).map(|reply| (reply, tags))
                }
                _ => Err(denied()),
            }
        })
        .await
        .unwrap_or_else(|_| Err(unavailable()));
        if let Some((mut event, outcome)) = event {
            event.bind(result.as_ref().ok().and_then(|(_, tags)| *tags));
            event.result(&result, outcome);
        }
        result.map(|(reply, _)| reply)
    }
}

impl State {
    fn decide(
        &mut self,
        ctx: &ConnectionContext,
        pid: u32,
        d: &DesktopDecision,
    ) -> Result<Reply, RpcError> {
        let denied = || roles::forbidden("desktop.card.decide");
        let pending = self.pending.get(&d.session_id).ok_or_else(denied)?;
        if pending.opened_by.as_ref().map(ConnectionContext::id) != Some(ctx.id())
            || pending.card.id != d.id
            || pending.card.revision != d.revision
            || !pending.current()
        {
            return Err(denied());
        }
        let p = self.pending.remove(&d.session_id).ok_or_else(denied)?;
        let policy = self.policy.as_ref().ok_or_else(unavailable)?;
        let category = policy.categorizer.categorize(&p.app);
        let maximum = p.card.requested.min(category.ceiling().ok_or_else(denied)?);
        if category != p.card.category
            || maximum != p.card.maximum
            || d.level.is_some_and(|l| l > maximum)
        {
            return Err(denied());
        }
        let now = Instant::now();
        self.targets.retain(|_, t| {
            t.lifetime.is_current() && t.grants.reader().level(&t.app, now).is_some()
        });
        let target = if let Some(level) = d.level {
            if self.targets.len() >= 1024 {
                return Err(unavailable());
            }
            let (mut grants, _) = grant_table(policy.categorizer.clone(), DEFAULT_IDLE_LIMIT);
            grants.grant(&p.app, level, now).map_err(|_| denied())?;
            Some(Target {
                snapshot_generation: 0,
                session: d.session_id.clone(),
                lifetime: p.session.clone(),
                app: p.app.clone(),
                processes: Some(p.processes.clone()),
                grants,
            })
        } else {
            None
        };
        p.session
            .if_current(|| {
                ctx.if_registered_desktop(pid, || {
                    if p.created.elapsed() >= Duration::from_secs(120)
                        || !p.requester.session_peer_live()
                        || !p.processes.live()
                    {
                        return Err(denied());
                    }
                    let access = d.level.map(|level| navak_ipc::DesktopAccess {
                        target: p.reference.clone(),
                        level,
                    });
                    p.answer
                        .send(access.map(|v| (v, p.tags)))
                        .map_err(|_| denied())?;
                    if let Some(target) = target {
                        self.targets
                            .retain(|_, t| t.session != target.session || t.app != target.app);
                        self.targets.insert(p.reference, target);
                    }
                    Ok(Reply::Done)
                })
            })
            .flatten()
            .ok_or_else(denied)?
    }
}

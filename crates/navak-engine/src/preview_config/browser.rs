//! One hidden-then-visible, desktop-owned preview controller.

mod agent;
mod agent_wire;
mod picked;
mod process;
mod recording;
mod session;
mod snapshot_read;
#[allow(
    dead_code,
    reason = "the native helper constructs this shared schema and the engine renders it"
)]
mod snapshot_wire;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use navak_ipc::{
    ConnectionContext, ConnectionId, ErrorCode, PreviewNavigateAction, PreviewNavigateRequest,
    PreviewNavigation, PreviewPickAction, PreviewPickReply, PreviewPickRequest, PreviewTabAction,
    PreviewTabs, PreviewTabsRequest, PreviewViewRequest, RpcError,
};
use navak_sessions::SessionManager;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::runtime::{Servers, ViewOrigin};
use session::ViewSession;

type Outcome = Result<(), RpcError>;
const MAX_PEERS: usize = 8;
const HEARTBEAT: Duration = Duration::from_secs(3);

fn unavailable() -> RpcError {
    RpcError::new(ErrorCode::Unavailable, "preview window unavailable")
}
fn stale() -> RpcError {
    RpcError::conflict("preview window is no longer current")
}
fn denied() -> RpcError {
    navak_ipc::roles::forbidden("preview.view")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key(ConnectionId, u64);

enum Control {
    Agent(
        agent::Operation,
        oneshot::Sender<Result<serde_json::Value, RpcError>>,
    ),
    Record(
        recording::Operation,
        oneshot::Sender<Result<navak_ipc::PreviewRecordReply, RpcError>>,
    ),
    Page(PageCommand, oneshot::Sender<Outcome>),
    Pick(
        PreviewPickRequest,
        oneshot::Sender<Result<PreviewPickReply, RpcError>>,
    ),
    Navigate(
        PreviewNavigateAction,
        oneshot::Sender<Result<PreviewNavigation, RpcError>>,
    ),
    Tabs(
        PreviewTabAction,
        oneshot::Sender<Result<PreviewTabs, RpcError>>,
    ),
}

#[derive(Clone, Copy, Debug)]
enum PageCommand {
    Layout { rect: [i32; 4], visible: bool },
    Reload,
    Viewport(navak_ipc::PreviewViewport),
}

#[derive(Debug)]
struct View {
    key: Key,
    session: ViewSession,
    recorder: Mutex<recording::Recorder>,
    stop: CancellationToken,
    controls: mpsc::Sender<Control>,
    finished: watch::Receiver<Option<Outcome>>,
}

impl View {
    async fn wait(&self) -> Outcome {
        let mut done = self.finished.clone();
        done.wait_for(Option::is_some)
            .await
            .map_err(|_| unavailable())?
            .clone()
            .ok_or_else(unavailable)?
    }
}

#[derive(Debug, Default)]
struct State {
    // Closed IDs are tombstoned until their actual IPC connection goes away.
    peers: HashMap<ConnectionId, u64>,
    picks: picked::OwnerPicks,
    pick_masks: Option<(Key, u32, u64, u64)>,
    current: Option<Arc<View>>,
    // Retain the helper that actually owns the UDF until all its descendants leave.
    running: Option<Arc<View>>,
    ready: bool,
    helper_geometry: Option<bool>,
    helper_snapshot: bool,
    stopped: bool,
}

impl State {
    fn reserve(&mut self, view: Arc<View>) -> Outcome {
        let Key(peer, id) = view.key;
        if self.stopped || id == 0 || id <= self.peers.get(&peer).copied().unwrap_or(0) {
            return Err(stale());
        }
        if let Some(old) = &self.current {
            if old.key.0 != peer {
                return Err(RpcError::conflict(
                    "preview window belongs to another connection",
                ));
            }
            old.stop.cancel();
        }
        self.peers.insert(peer, id);
        self.ready = false;
        self.current = Some(view);
        Ok(())
    }

    fn close(&mut self, key: Key) -> Vec<Arc<View>> {
        let last = self.peers.entry(key.0).or_default();
        *last = (*last).max(key.1);
        let matches = |v: &View| v.key.0 == key.0 && v.key.1 <= key.1;
        let mut closing = Vec::new();
        if let Some(v) = &self.running
            && matches(v)
        {
            v.stop.cancel();
            closing.push(v.clone());
        }
        if self.current.as_ref().is_some_and(|v| matches(v))
            && let Some(v) = self.current.take()
        {
            self.ready = false;
            v.stop.cancel();
            if !closing.iter().any(|old| Arc::ptr_eq(old, &v)) {
                closing.push(v);
            }
        }
        closing
    }

    fn is_current(&self, key: Key) -> bool {
        !self.stopped
            && self.current.as_ref().is_some_and(|v| {
                v.key == key && !v.stop.is_cancelled() && v.session.lease.is_current()
            })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BrowserViews {
    state: Arc<Mutex<State>>,
    exclusive: Arc<Semaphore>,
    shutdown: CancellationToken,
    encoding: Arc<Semaphore>,
    records_dir: std::path::PathBuf,
}

impl BrowserViews {
    pub(crate) fn new(records_dir: std::path::PathBuf) -> Self {
        Self {
            state: Arc::default(),
            exclusive: Arc::new(Semaphore::new(1)),
            shutdown: CancellationToken::new(),
            encoding: Arc::new(Semaphore::new(1)),
            records_dir,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn track(&self, state: &mut State, ctx: &ConnectionContext) -> Outcome {
        if state.stopped {
            return Err(stale());
        }
        let peer = ctx.id();
        if state.peers.contains_key(&peer) {
            return Ok(());
        }
        if state.peers.len() >= MAX_PEERS {
            return Err(RpcError::conflict("too many preview connections"));
        }
        state.peers.insert(peer, 0);
        let ctx = ctx.clone();
        let views = self.clone();
        tokio::spawn(async move {
            tokio::select! { _ = ctx.closed() => {}, _ = views.shutdown.cancelled() => {} }
            let mut state = views.state();
            state.close(Key(peer, u64::MAX));
            state.peers.remove(&peer);
            state.picks.forget(peer);
        });
        Ok(())
    }

    pub(crate) async fn apply(
        &self,
        ctx: ConnectionContext,
        req: PreviewViewRequest,
        servers: &Servers,
        manager: &SessionManager,
    ) -> Outcome {
        let pid = ctx.desktop_pid().ok_or_else(denied)?;
        let peer = ctx.id();
        match req {
            PreviewViewRequest::Open {
                view_id,
                session_id,
                parent_hwnd,
                rect,
            } => {
                check_rect(rect)?;
                if parent_hwnd == 0 || view_id == 0 {
                    return Err(RpcError::bad_request("invalid preview window"));
                }
                let session = ViewSession::new(manager, session_id)?;
                let (sender, controls) = mpsc::channel(1);
                let (done, finished) = watch::channel(None);
                let (reply, ready) = oneshot::channel();
                let view = Arc::new(View {
                    key: Key(peer, view_id),
                    recorder: Mutex::default(),
                    session,
                    stop: CancellationToken::new(),
                    controls: sender,
                    finished,
                });
                {
                    let mut state = self.state();
                    self.track(&mut state, &ctx)?;
                    state.reserve(view.clone())?;
                }
                let open = Opening {
                    ctx,
                    pid,
                    view: view.clone(),
                    parent_hwnd,
                    rect,
                    servers: servers.clone(),
                    manager: manager.clone(),
                };
                let views = self.clone();
                tokio::spawn(async move {
                    let mut reply = Some(reply);
                    let result = view
                        .session
                        .while_open(&view.stop, views.drive(open, controls, &mut reply))
                        .await;
                    let mut state = views.state();
                    if state
                        .current
                        .as_ref()
                        .is_some_and(|v| Arc::ptr_eq(v, &view))
                    {
                        state.current = None;
                        state.ready = false;
                    }
                    if state
                        .running
                        .as_ref()
                        .is_some_and(|v| Arc::ptr_eq(v, &view))
                    {
                        state.running = None;
                    }
                    if let Some(reply) = reply {
                        let _ = reply.send(result.open);
                    }
                    done.send_replace(Some(result.clean));
                });
                ready.await.map_err(|_| unavailable())?
            }
            PreviewViewRequest::Layout {
                view_id,
                rect,
                visible,
            } => {
                check_rect(rect)?;
                self.control(Key(peer, view_id), PageCommand::Layout { rect, visible })
                    .await
            }
            PreviewViewRequest::Reload { view_id } => {
                self.control(Key(peer, view_id), PageCommand::Reload).await
            }
            PreviewViewRequest::Viewport { view_id, preset } => {
                self.control(Key(peer, view_id), PageCommand::Viewport(preset))
                    .await
            }
            PreviewViewRequest::Close { view_id } => {
                if view_id == 0 {
                    return Err(RpcError::bad_request("invalid preview window"));
                }
                let closing = {
                    let mut state = self.state();
                    self.track(&mut state, &ctx)?;
                    state.close(Key(peer, view_id))
                };
                for view in closing {
                    view.wait().await?;
                }
                Ok(())
            }
        }
    }

    async fn control(&self, key: Key, command: PageCommand) -> Outcome {
        self.request(key, |ack| Control::Page(command, ack)).await
    }

    pub(crate) async fn navigate(
        &self,
        ctx: &ConnectionContext,
        req: PreviewNavigateRequest,
    ) -> Result<PreviewNavigation, RpcError> {
        if !ctx.role().is_owner() || !ctx.is_desktop_window() {
            return Err(navak_ipc::roles::forbidden("preview.navigate"));
        }
        self.request(Key(ctx.id(), req.view_id), |ack| {
            Control::Navigate(req.action, ack)
        })
        .await
    }

    pub(crate) async fn tabs(
        &self,
        ctx: &ConnectionContext,
        req: PreviewTabsRequest,
    ) -> Result<PreviewTabs, RpcError> {
        if !ctx.role().is_owner() || !ctx.is_desktop_window() {
            return Err(navak_ipc::roles::forbidden("preview.tabs"));
        }
        self.request(Key(ctx.id(), req.view_id), |ack| {
            Control::Tabs(req.action, ack)
        })
        .await
    }

    pub(crate) async fn pick(
        &self,
        ctx: &ConnectionContext,
        req: PreviewPickRequest,
        masking: &crate::secrets::Masking,
    ) -> Result<PreviewPickReply, RpcError> {
        if !ctx.role().is_owner() || !ctx.is_desktop_window() || ctx.is_closed() {
            return Err(navak_ipc::roles::forbidden("preview.pick"));
        }
        let key = Key(ctx.id(), req.view_id.get());
        if req.retained.as_ref().is_some_and(|draft| {
            req.action != PreviewPickAction::Start
                || draft.len() >= navak_core::preview::MAX_PICKED_ELEMENTS
        }) {
            return Err(RpcError::bad_request("invalid preview draft"));
        }
        let generation = {
            let mut state = self.state();
            if !state.ready || !state.is_current(key) {
                return Err(stale());
            }
            let ticket = (key, req.tab.get(), req.ticket.get());
            // A repeated or out-of-order start cannot renew an existing gesture.
            if req.action == PreviewPickAction::Start
                && state
                    .pick_masks
                    .is_none_or(|(k, _, n, _)| k != key || n < ticket.2)
            {
                state.pick_masks = Some((key, ticket.1, ticket.2, masking.known().generation()));
            }
            state
                .pick_masks
                .filter(|(k, t, n, _)| (*k, *t, *n) == ticket)
                .map(|(_, _, _, gen_at_start)| gen_at_start)
        };
        let gesture = req.with_action(req.action);
        let mut reply = self.request(key, |ack| Control::Pick(gesture, ack)).await?;
        if let PreviewPickReply::Picked { element, .. } = &mut reply
            && element.has_details()
        {
            let redactor = masking.redactor();
            element.mask_selector(|s| {
                Some(masking.known().generation()) == generation
                    && redactor.as_ref().is_some_and(|r| r.find(s).is_empty())
            });
        }
        let reply = picked::accept_reply(&req, reply, ctx.protocol_minor(), |pick| {
            self.update_native_picks(
                ctx,
                key,
                pick,
                generation.unwrap_or_else(|| masking.known().generation()),
            )
        })?;
        if matches!(&reply, PreviewPickReply::Picked { element, .. } if element.has_named_selector())
        {
            return generation
                .and_then(|g| masking.known().at_generation(g, |_| reply))
                .ok_or_else(stale);
        }
        Ok(reply)
    }

    async fn request<T>(
        &self,
        key: Key,
        command: impl FnOnce(oneshot::Sender<Result<T, RpcError>>) -> Control,
    ) -> Result<T, RpcError> {
        let (ack, applied) = oneshot::channel();
        {
            let mut command = command(ack);
            // Another filesystem call may already hold the commit guards. A new
            // Save must be able to reject promptly without waiting for that disk.
            let state = if matches!(&command, Control::Record(op, _) if op.request.action == navak_ipc::PreviewRecordAction::Save)
            {
                self.state
                    .try_lock()
                    .map_err(|_| RpcError::conflict("preview action pending"))?
            } else {
                self.state()
            };
            if !state.is_current(key) || !state.ready {
                return Err(stale());
            }
            let view = state.current.as_ref().ok_or_else(stale)?;
            match &mut command {
                Control::Record(op, _) => op.epoch = view.recorder().epoch,
                Control::Navigate(
                    PreviewNavigateAction::Back
                    | PreviewNavigateAction::Forward
                    | PreviewNavigateAction::Visit { .. },
                    _,
                )
                | Control::Page(
                    PageCommand::Reload | PageCommand::Layout { visible: false, .. },
                    _,
                )
                | Control::Tabs(
                    PreviewTabAction::New
                    | PreviewTabAction::Select { .. }
                    | PreviewTabAction::Close { .. },
                    _,
                ) => view.recorder().invalidate(),
                _ => {}
            }
            view.controls
                .try_send(command)
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => {
                        RpcError::conflict("preview action pending")
                    }
                    mpsc::error::TrySendError::Closed(_) => stale(),
                })?;
        }
        applied.await.map_err(|_| stale())?
    }

    async fn run_view_action<T>(
        &self,
        key: Key,
        open: &Opening,
        origin: &ViewOrigin,
        operation: impl Future<Output = Result<T, RpcError>>,
        ack: oneshot::Sender<Result<T, RpcError>>,
    ) -> Outcome {
        open.verify(origin).await?;
        if !self.state().is_current(key) {
            return Err(stale());
        }
        let result = match operation.await {
            Ok(result) => result,
            Err(error) => {
                let _ = ack.send(Err(error.clone()));
                return Err(error);
            }
        };
        open.verify(origin).await?;
        self.return_current(key, result, ack)
    }

    fn return_current<T>(
        &self,
        key: Key,
        result: T,
        ack: oneshot::Sender<Result<T, RpcError>>,
    ) -> Outcome {
        let _ = self.publish_current(key, |session| {
            session.lease.send_if_current(ack, Ok(result))
        })?;
        Ok(())
    }

    fn publish_current<T>(
        &self,
        key: Key,
        publish: impl FnOnce(&ViewSession) -> Option<T>,
    ) -> Result<T, RpcError> {
        // Complete before a simultaneous close or replacement can take ownership.
        let state = self.state();
        if !state.is_current(key) || !state.ready {
            return Err(stale());
        }
        let view = state.current.as_ref().ok_or_else(stale)?;
        publish(&view.session).ok_or_else(stale)
    }

    async fn drive(
        &self,
        open: Opening,
        mut controls: mpsc::Receiver<Control>,
        ready: &mut Option<oneshot::Sender<Outcome>>,
    ) -> End {
        let view = open.view.clone();
        let ctx = open.ctx.clone();
        // Pin the session state and approved server before waiting for an older helper.
        let origin = tokio::select! {
            biased;
            _ = view.stop.cancelled() => return End::before(stale()),
            _ = ctx.closed() => return End::before(stale()),
            result = open.origin() => match result {
                Ok(origin) => origin,
                Err(err) => return End::before(err),
            },
        };
        // No detached spawn can outlive this permit. Replacement and engine shutdown wait
        // for confirmed job cleanup before opening another environment on the same UDF.
        let _permit = tokio::select! {
            biased;
            _ = view.stop.cancelled() => return End::before(stale()),
            permit = self.exclusive.acquire() => match permit { Ok(p) => p, Err(_) => return End::before(stale()) },
        };
        {
            let mut state = self.state();
            if !state.is_current(view.key) {
                return End::before(stale());
            }
            state.running = state.current.clone();
        }
        let rich = ctx.protocol_minor() >= navak_ipc::PICK_DETAILS_SINCE_MINOR;
        let prepared = match tokio::task::spawn_blocking(move || process::prepare(rich))
            .await
            .unwrap_or_else(|_| Err(unavailable()))
        {
            Ok(prepared) => prepared,
            Err(error) => {
                tracing::warn!(reason = "prepare", "preview: page could not open");
                return End::before(error);
            }
        };
        tokio::select! {
            biased;
            _ = view.stop.cancelled() => return End::before(stale()),
            _ = ctx.closed() => return End::before(stale()),
            result = open.verify(&origin) => {
                if let Err(err) = result {
                    tracing::warn!(reason = "server", "preview: page could not open");
                    return End::before(err);
                }
            },
        };
        let Some(lease) = open.servers.lease_view(&origin) else {
            return End::before(stale());
        };
        let mut helper = {
            // A close accepted during lookup or preparation must precede every spawn.
            let state = self.state();
            if !state.is_current(view.key) || open.ctx.desktop_pid() != Some(open.pid) {
                return End::before(stale());
            }
            match process::Helper::spawn(prepared) {
                Ok(helper) => helper,
                Err(err) => {
                    tracing::warn!(reason = "spawn", "preview: page could not open");
                    return End::before(err);
                }
            }
        };
        let mut page = ActivePageLease {
            lease: Arc::new(lease),
            clean: false,
        };
        let run = async {
            helper
                .open(open.parent_hwnd, open.pid, &origin.url, open.rect)
                .await?;
            open.verify(&origin).await.inspect_err(|_| {
                tracing::warn!(
                    reason = "server_after_navigation",
                    "preview: page could not open"
                )
            })?;
            {
                let mut state = self.state();
                if !state.is_current(view.key) {
                    return Err(stale());
                }
                let ack = ready.take().ok_or_else(stale)?;
                view.session
                    .lease
                    .send_if_current(ack, Ok(()))
                    .ok_or_else(stale)?
                    .map_err(|_| stale())?;
                state.ready = true;
                state.helper_geometry = Some(helper.supports_agent());
                state.helper_snapshot = helper.supports_snapshot();
            }
            let mut heartbeat =
                tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
            heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut shown = false;
            let mut agent: Option<agent::Access> = None;
            let mut next_snapshot_ref = 1u64;
            loop {
                tokio::select! {
                    // Check the server even if the desktop is continuously resizing the panel.
                    biased;
                    _ = agent::revoked(&agent) => { helper.close_agent().await?; agent = None; }
                    _ = heartbeat.tick() => {
                        if let Some(active) = &agent && active.verify(&open,&origin).await.is_err() {
                            helper.close_agent().await?;
                            agent = None;
                        }
                        open.verify(&origin).await?; Self::recording_heartbeat(&view,&mut helper).await?; }
                    next = controls.recv() => match next.ok_or_else(stale)? {
                        Control::Agent(op,ack) => {
                            self.run_agent_action(&open, &origin, &mut helper, &mut agent, &mut next_snapshot_ref, shown, op, ack).await?;
                        }
                        Control::Record(op,ack) => {
                            let req=op.request;
                            if ack.is_closed() && req.action==navak_ipc::PreviewRecordAction::Save {
                                let mut r=view.recorder();
                                if r.epoch==op.epoch {r.cancel(req.ticket.get());}
                                continue;
                            }
                            if !shown || view.recorder().epoch != op.epoch || ack.is_closed() {
                                let _=ack.send(Err(stale())); continue;
                            }
                            open.verify(&origin).await?;
                            let result=self.record_action(op,&open,&origin,&page.lease,&mut helper).await;
                            match result {
                                Ok(reply @ navak_ipc::PreviewRecordReply::SaveUncertain) if view.stop.is_cancelled() => {
                                    let _=ack.send(Ok(reply));
                                    return Err(stale());
                                }
                                Ok(reply) => {
                                    if req.action == navak_ipc::PreviewRecordAction::Save {
                                        view.recorder().cancel(req.ticket.get());
                                    }
                                    self.return_current(view.key,reply,ack)?;
                                }
                                Err(err) => { view.recorder().cancel(req.ticket.get()); let _=ack.send(Err(err)); }
                            }
                        }
                        Control::Pick(req, ack) => {
                            if !shown && req.action != PreviewPickAction::Cancel {
                                let _ = ack.send(Err(stale()));
                                continue;
                            }
                            self.run_view_action(view.key, &open, &origin, helper.pick(req), ack).await?;
                        }
                        Control::Navigate(action, ack) => {
                            self.run_view_action(view.key, &open, &origin, helper.navigate(&action, &origin.url), ack).await?;
                        }
                        Control::Tabs(action, ack) => {
                            self.run_view_action(view.key, &open, &origin, helper.tabs(action), ack).await?;
                        }
                        Control::Page(command, ack) => {
                            let verify = match command {
                                PageCommand::Layout { visible, .. } => visible && !shown,
                                PageCommand::Reload | PageCommand::Viewport(_) => true,
                            };
                            if verify { open.verify(&origin).await?; }
                            if view.stop.is_cancelled() { return Err(stale()); }
                            let applied = match command {
                                PageCommand::Layout { rect, visible } => {
                                    if !visible && agent.take().is_some() { helper.close_agent().await?; }
                                    shown = visible;
                                    helper.layout(rect, visible).await
                                }
                                PageCommand::Reload => helper.reload().await,
                                PageCommand::Viewport(preset) => helper.viewport(preset).await,
                            };
                            match applied {
                                Ok(()) => self.return_current(view.key, (), ack)?,
                                Err(err) => {
                                    let _ = ack.send(Err(err.clone()));
                                    return Err(err);
                                }
                            }
                        }
                    }
                }
            }
        };
        let result = tokio::select! {
            biased;
            _ = view.stop.cancelled() => Err(stale()),
            _ = ctx.closed() => Err(stale()),
            _ = page.lease.cancelled() => Err(stale()),
            result = run => result,
        };
        let end = End::after_run(result, ready, self.close_helper(helper)).await;
        page.clean = end.clean.is_ok();
        end
    }

    async fn close_helper(&self, helper: process::Helper) -> Outcome {
        let clean = helper.close().await;
        if clean.is_err() {
            // Subsequent opens must not reuse this UDF when cleanup could not be proven.
            self.state().stopped = true;
        }
        clean
    }

    pub(crate) async fn shutdown(&self) {
        {
            let mut state = self.state();
            state.stopped = true;
            if let Some(view) = state.current.take() {
                view.stop.cancel();
            }
            if let Some(view) = &state.running {
                view.stop.cancel();
            }
            state.picks = Default::default();
            self.shutdown.cancel();
        }
        let _permit = self.exclusive.acquire().await;
    }
}

fn check_rect([x, y, w, h]: [i32; 4]) -> Outcome {
    if (0..=65_535).contains(&w)
        && (0..=65_535).contains(&h)
        && x.checked_add(w).is_some()
        && y.checked_add(h).is_some()
    {
        Ok(())
    } else {
        Err(RpcError::bad_request("invalid preview rectangle"))
    }
}

/// A replacement can bind the project's address only after the helper and its browser exit.
/// A cancelled task or panic after spawn leaves the generation blocked.
struct ActivePageLease {
    lease: Arc<navak_preview::ViewLease>,
    clean: bool,
}

impl Drop for ActivePageLease {
    fn drop(&mut self) {
        if !self.clean {
            self.lease.cleanup_failed();
        }
    }
}

struct Opening {
    ctx: ConnectionContext,
    pid: u32,
    view: Arc<View>,
    parent_hwnd: u64,
    rect: [i32; 4],
    servers: Servers,
    manager: SessionManager,
}
impl Opening {
    async fn origin(&self) -> Result<ViewOrigin, RpcError> {
        let root = tokio::time::timeout(
            Duration::from_secs(3),
            self.view.session.project(&self.manager),
        )
        .await
        .map_err(|_| unavailable())??;
        self.servers.view_origin(root)
    }
    async fn verify(&self, expected: &ViewOrigin) -> Outcome {
        if self.ctx.desktop_pid() != Some(self.pid) || &self.origin().await? != expected {
            return Err(stale());
        }
        Ok(())
    }
}

struct End {
    open: Outcome,
    clean: Outcome,
}
impl End {
    fn before(err: RpcError) -> Self {
        Self {
            open: Err(err),
            clean: Ok(()),
        }
    }

    async fn after_run(
        open: Outcome,
        pending_open: &mut Option<oneshot::Sender<Outcome>>,
        cleanup: impl Future<Output = Outcome>,
    ) -> Self {
        // The window can display a known failure while the driver still holds the
        // profile permit. Close and replacement continue to wait for cleanup.
        if let Err(error) = &open
            && let Some(reply) = pending_open.take()
        {
            let _ = reply.send(Err(error.clone()));
        }
        Self {
            open,
            clean: cleanup.await,
        }
    }
}

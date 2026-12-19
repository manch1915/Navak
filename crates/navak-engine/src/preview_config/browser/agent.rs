//! The gateway can reach only this session's live local server and private controller.

use super::{
    agent_wire::{Data, Step},
    *,
};
use navak_browser_tools::{
    BrowserTab, CdpError, CdpEvent, CdpFuture, CdpTarget, SitePolicy, TabContext, ViewportPreset,
};
use navak_core::model::SessionId;
use navak_mcp::{ArtifactSession, PreviewPreset, PreviewTool};
use navak_store::Store;
use serde_json::{Value, json};
use std::num::NonZeroU64;

#[derive(Clone)]
pub(super) struct Access {
    pub(super) grant: ArtifactSession,
    store: Store,
    run: Arc<std::sync::OnceLock<crate::preview_config::runtime::AgentRun>>,
}
async fn until_cancelled<T>(
    work: impl Future<Output = T>,
    cancelled: impl Future<Output = ()>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = cancelled => None,
        value = work => Some(value),
    }
}

impl Access {
    /// A busy store must not keep the private controller open after gateway revocation.
    pub(super) async fn while_granted<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        until_cancelled(work, self.grant.invalidated()).await
    }

    pub(super) async fn verify(&self, open: &Opening, origin: &ViewOrigin) -> Outcome {
        self.while_granted(self.verify_current(open, origin))
            .await
            .ok_or_else(stale)?
    }

    async fn verify_current(&self, open: &Opening, origin: &ViewOrigin) -> Outcome {
        let session = &open.view.session.id;
        if self.grant.current() != Some(session.as_str()) {
            return Err(stale());
        }
        let row = open.manager.session(session).await.map_err(|_| stale())?;
        if row.class != navak_core::model::SessionClass::Interactive
            || !row.state.has_process()
            || open.manager.runtime(session).pid.is_none()
        {
            return Err(stale());
        }
        open.verify(origin).await?;
        let run = open
            .servers
            .check_agent_run(&self.store, session, origin)
            .await?;
        if self.run.get_or_init(|| run.clone()) != &run {
            return Err(stale());
        }
        self.grant.current().ok_or_else(stale)?;
        Ok(())
    }

    async fn publish(
        self,
        views: BrowserViews,
        open: &Opening,
        value: Value,
        snapshot: Option<(
            snapshot_read::Read,
            std::time::Instant,
            navak_mcp::SnapshotReply,
        )>,
        ack: oneshot::Sender<Result<Value, RpcError>>,
    ) -> bool {
        let Some(checked) = self.run.get().cloned() else {
            return false;
        };
        let owner = open.ctx.clone();
        let pid = open.pid;
        let key = open.view.key;
        let session = open.view.session.id.clone();
        let servers = open.servers.clone();
        let grant = self.grant.clone();
        // A rejected guard drops the reply. BrowserViews::request maps that to a stale call.
        // The original desktop registration is the last lock before the local handoff.
        let publication = self.store.call(move |db| {
            let delivered = db.with_preview_permissions(
                &session,
                std::slice::from_ref(&checked.target),
                || {
                    let run = servers.current_agent_lease(&checked)?;
                    let _grant = grant.write_permit()?;
                    let pinned_file = match &snapshot {
                        Some((read, _, _)) => Some(read.checked_file(&value)?),
                        None => None,
                    };
                    views
                        .publish_current(key, |view_session| {
                            view_session
                                .lease
                                .if_current(|| {
                                    run.if_current(|| {
                                        if let Some((read, deadline, output)) = snapshot {
                                            return read.release(deadline, || {
                                                owner
                                                    .if_registered_desktop(pid, || {
                                                        if !pinned_file.as_ref()?.current()
                                                            || ack.is_closed()
                                                            || std::time::Instant::now() >= deadline
                                                            || !output.finish(value.as_str()?)
                                                        {
                                                            return None;
                                                        }
                                                        let _ = ack.send(Ok(Value::Null));
                                                        Some(())
                                                    })
                                                    .flatten()
                                            });
                                        }
                                        owner
                                            .if_registered_desktop(pid, || ack.send(Ok(value)))
                                            .and_then(Result::ok)
                                    })
                                    .flatten()
                                })
                                .flatten()
                        })
                        .ok()
                },
            )?;
            Ok(delivered.flatten().is_some())
        });
        self.while_granted(publication)
            .await
            .and_then(Result::ok)
            .unwrap_or(false)
    }
}

pub(super) struct Operation {
    pub(super) access: Access,
    tool: PreviewTool,
    caller_gone: CancellationToken,
    snapshot: Option<SnapshotPhase>,
}

enum SnapshotPhase {
    Prepare(oneshot::Sender<(NonZeroU64, SessionManager)>),
    Read {
        document: NonZeroU64,
        policy: (crate::tool_rules::ToolRules, uuid::Uuid),
        live: Arc<navak_redact::LiveRedactor>,
        generation: u64,
        output: navak_mcp::SnapshotReply,
        decision: navak_sessions::BrowserSnapshotDecision,
    },
}

impl Operation {
    pub(super) fn is_current(&self) -> bool {
        !self.caller_gone.is_cancelled() && self.access.grant.current().is_some()
    }

    pub(super) async fn ended(&self) {
        tokio::select! {
            () = self.access.grant.invalidated() => (),
            () = self.caller_gone.cancelled() => (),
        }
    }
}

pub(super) async fn revoked(active: &Option<Access>) {
    if let Some(active) = active {
        active.grant.invalidated().await;
    } else {
        std::future::pending::<()>().await;
    }
}

impl BrowserViews {
    pub(crate) fn snapshot_supported(&self, session: Option<&str>) -> bool {
        let state = self.state();
        state.ready
            && state.helper_snapshot
            && state.current.as_ref().is_some_and(|v| {
                state.is_current(v.key) && session.is_none_or(|s| s == v.session.id.as_str())
            })
    }
    pub(crate) async fn snapshot_tool(
        &self,
        grant: ArtifactSession,
        options: navak_mcp::SnapshotArgs,
        store: Store,
        live: Arc<navak_redact::LiveRedactor>,
        output: navak_mcp::PendingSnapshot,
        rules: crate::tool_rules::ToolRules,
    ) -> Result<Value, RpcError> {
        let session = SessionId(grant.current().ok_or_else(stale)?.to_owned());
        let (key, closed, lease) = {
            let state = self.state();
            let view = state.current.as_ref().ok_or_else(stale)?;
            if !state.ready
                || !state.helper_snapshot
                || view.session.id != session
                || !state.is_current(view.key)
            {
                return Err(stale());
            }
            (view.key, view.stop.clone(), view.session.lease.clone())
        };
        let access = Access {
            grant,
            store,
            run: Arc::default(),
        };
        let tool = PreviewTool::Snapshot(options);
        let caller_gone = CancellationToken::new();
        let _cancel_on_return = caller_gone.clone().drop_guard();
        let (prepared, proof) = oneshot::channel();
        output
            .preflight(self.request(key, |ack| {
                Control::Agent(
                    Operation {
                        access: access.clone(),
                        tool,
                        caller_gone: caller_gone.clone(),
                        snapshot: Some(SnapshotPhase::Prepare(prepared)),
                    },
                    ack,
                )
            }))
            .await
            .ok_or_else(stale)??;
        let (document, manager) = proof.await.map_err(|_| stale())?;
        let (revision, _) = rules.checked_policy().ok_or_else(stale)?;
        let generation = live.known().generation();
        let accepted = output.wait_for_owner(async {tokio::select! {biased;
            ()=closed.cancelled()=>None,()=lease.revoked()=>None,()=access.grant.invalidated()=>None,
            answer=manager.confirm_browser_snapshot(&session,options)=>answer,
        }}).await.flatten();
        let decision = accepted.ok_or_else(stale)?;
        if live.known().generation() != generation {
            return Err(stale());
        }
        output
            .read(|reply| {
                self.request(key, move |ack| {
                    Control::Agent(
                        Operation {
                            access,
                            tool,
                            caller_gone,
                            snapshot: Some(SnapshotPhase::Read {
                                document,
                                policy: (rules, revision),
                                live,
                                generation,
                                output: reply,
                                decision,
                            }),
                        },
                        ack,
                    )
                })
            })
            .await
            .ok_or_else(stale)?
    }
    pub(crate) fn geometry_installed(&self) -> bool {
        self.state().helper_geometry != Some(false)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one serialized action on the currently presented preview"
    )]
    pub(super) async fn run_agent_action(
        &self,
        open: &Opening,
        origin: &ViewOrigin,
        helper: &mut process::Helper,
        active: &mut Option<Access>,
        next_ref: &mut u64,
        shown: bool,
        mut op: Operation,
        ack: oneshot::Sender<Result<Value, RpcError>>,
    ) -> Outcome {
        let mut replace_controller = false;
        // A read may inspect the identity of an existing private document, but
        // cannot create, replace or adopt a controller on its own.
        if op.snapshot.is_some()
            && !active
                .as_ref()
                .is_some_and(|a| a.grant.same_epoch(&op.access.grant))
        {
            let _ = ack.send(Err(stale()));
            return Ok(());
        }
        if let Some(prior) = active.as_ref() {
            if prior.grant.same_epoch(&op.access.grant) {
                op.access.run = prior.run.clone();
            } else if prior.grant.same_live_process(&op.access.grant) {
                // The same process can use either registered service. Start a new
                // private controller after checking the new permission and listener.
                replace_controller = true;
            } else {
                let _ = ack.send(Err(stale()));
                return Ok(());
            }
        }
        if !helper.supports_agent() {
            let _ = ack.send(Err(unavailable()));
            return Ok(());
        }
        if ack.is_closed() {
            return Ok(());
        }
        let checking = async { shown && op.access.verify(open, origin).await.is_ok() };
        let Some(verified) = until_cancelled(checking, op.ended()).await else {
            return Ok(());
        };
        if ack.is_closed() || !op.is_current() {
            return Ok(());
        }
        if !verified {
            if active.take().is_some() {
                helper.close_agent().await?;
            }
            let _ = ack.send(Err(stale()));
            return Ok(());
        }
        if replace_controller {
            helper.close_agent().await?;
            *active = None;
            if ack.is_closed() || !op.is_current() {
                return Ok(());
            }
        }
        *active = Some(op.access.clone());
        let mut read = None;
        let mut pinned = None;
        let mut output = None;
        if let Some(phase) = op.snapshot.take() {
            if !helper.supports_snapshot() {
                let _ = ack.send(Err(stale()));
                return Ok(());
            }
            let Ok(doc) = helper.agent_document(&op).await else {
                let _ = ack.send(Err(stale()));
                return Ok(());
            };
            match phase {
                SnapshotPhase::Prepare(tx) => {
                    if op.access.verify(open, origin).await.is_ok()
                        && !ack.is_closed()
                        && tx.send((doc, open.manager.clone())).is_ok()
                    {
                        let _ = ack.send(Ok(Value::Null));
                    }
                    return Ok(());
                }
                SnapshotPhase::Read {
                    document,
                    policy,
                    live,
                    generation,
                    output: pending,
                    decision,
                } => {
                    if doc != document {
                        let _ = ack.send(Err(stale()));
                        return Ok(());
                    }
                    let Ok(root) = open.view.session.project(&open.manager).await else {
                        let _ = ack.send(Err(stale()));
                        return Ok(());
                    };
                    let Some(run) = op.access.run.get() else {
                        let _ = ack.send(Err(stale()));
                        return Ok(());
                    };
                    let Ok(ready) =
                        snapshot_read::Read::new(root, live, generation, policy, run.target)
                    else {
                        let _ = ack.send(Err(stale()));
                        return Ok(());
                    };
                    if ack.is_closed()
                        || op.access.grant.current().is_none()
                        || helper.agent_document(&op).await.ok() != Some(document)
                        || !op.is_current()
                        || !decision.confirm()
                    {
                        let _ = ack.send(Err(stale()));
                        return Ok(());
                    }
                    read = Some(ready);
                    pinned = Some(doc);
                    output = Some(pending);
                }
            }
        }
        let result = execute_checked(helper, origin, &op, pinned, read.as_ref(), next_ref).await;
        if result.is_err() || op.access.verify(open, origin).await.is_err() {
            helper.close_agent().await?;
            *active = None;
            let _ = ack.send(Err(stale()));
            return Ok(());
        }
        if !op.is_current() || ack.is_closed() {
            return Ok(());
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        if let Some(doc) = pinned
            && !helper.pin_agent_snapshot(doc).await?
        {
            let _ = ack.send(Err(stale()));
            return Ok(());
        }
        let publish = op.access.publish(
            self.clone(),
            open,
            result?,
            read.zip(output).map(|(r, p)| (r, deadline, p)),
            ack,
        );
        let released = if pinned.is_some() {
            tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), publish)
                .await
                .unwrap_or(false)
        } else {
            publish.await
        };
        if let Some(doc) = pinned {
            helper.release_document(1, doc).await?;
        }
        if released {
            return Ok(());
        }
        helper.close_agent().await?;
        *active = None;
        Ok(())
    }

    pub(crate) async fn agent_tool(
        &self,
        grant: ArtifactSession,
        tool: PreviewTool,
        store: Store,
    ) -> Result<Value, RpcError> {
        if matches!(tool, PreviewTool::Snapshot(_)) {
            return Err(stale());
        }
        let key = {
            let state = self.state();
            let view = state.current.as_ref().ok_or_else(stale)?;
            if grant.current() != Some(view.session.id.as_str())
                || !state.ready
                || state.helper_geometry == Some(false)
                || !state.is_current(view.key)
            {
                return Err(stale());
            }
            view.key
        };
        let access = Access {
            grant,
            store,
            run: Arc::default(),
        };
        // Dropping the gateway call also cancels a command already accepted by the view.
        let caller_gone = CancellationToken::new();
        let _cancel_on_return = caller_gone.clone().drop_guard();
        self.request(key, |ack| {
            Control::Agent(
                Operation {
                    access,
                    tool,
                    snapshot: None,
                    caller_gone,
                },
                ack,
            )
        })
        .await
    }
}

struct Target<'a> {
    origin: &'a str,
    operation: &'a Operation,
    helper: &'a mut process::Helper,
    document: NonZeroU64,
    read: Option<&'a snapshot_read::Read>,
    layout: Option<Value>,
}

impl Step {
    fn for_read_scope(name: &str, params: &Value, reading: bool) -> Option<Self> {
        let op = Self::from_method(name, params)?;
        (!reading || matches!(op, Self::EnablePage | Self::EnableDom | Self::History)).then_some(op)
    }
    fn from_method(name: &str, params: &Value) -> Option<Self> {
        if *params == json!({}) {
            return match name {
                "Page.enable" => Some(Self::EnablePage),
                "DOM.enable" => Some(Self::EnableDom),
                "Page.getLayoutMetrics" => Some(Self::Layout),
                "Page.getNavigationHistory" => Some(Self::History),
                "Emulation.clearDeviceMetricsOverride" => Some(Self::Responsive),
                _ => None,
            };
        }
        if name == "Emulation.setTouchEmulationEnabled" {
            for (enabled, step) in [(true, Self::TouchOn), (false, Self::TouchOff)] {
                if *params == json!({"enabled":enabled}) {
                    return Some(step);
                }
            }
        }
        if name == "Emulation.setDeviceMetricsOverride" {
            for (preset, step) in [
                (ViewportPreset::Phone, Self::Phone),
                (ViewportPreset::Tablet, Self::Tablet),
            ] {
                let (width, height) = preset.dimensions()?;
                if *params
                    == json!({"width":width,"height":height,"deviceScaleFactor":1,"mobile":true})
                {
                    return Some(step);
                }
            }
        }
        None
    }
}

impl CdpTarget for Target<'_> {
    fn call<'a>(&'a mut self, name: &'a str, params: Value) -> CdpFuture<'a, Value> {
        Box::pin(async move {
            if let Some(read) = self.read {
                if name == "Accessibility.enable" && params == json!({}) {
                    return match self
                        .helper
                        .agent_step(self.operation, self.document, Step::EnableAccessibility)
                        .await
                    {
                        Ok(Data::Applied {}) => Ok(json!({})),
                        _ => Err(CdpError::Closed),
                    };
                }
                if name == "Accessibility.getFullAXTree" && params == json!({}) {
                    let Data::Snapshot { mut tree } = self
                        .helper
                        .agent_step(self.operation, self.document, Step::Snapshot)
                        .await
                        .map_err(|_| CdpError::Closed)?
                    else {
                        return Err(CdpError::Closed);
                    };
                    if !tree.valid() {
                        return Err(CdpError::Closed);
                    }
                    tree.mask_names(|name| read.project.mask_text(name));
                    self.layout = Some(tree.layout());
                    return Ok(tree.accessibility());
                }
                if name == "DOMSnapshot.captureSnapshot" && params == json!({"computedStyles":[]}) {
                    return self.layout.take().ok_or(CdpError::Closed);
                }
            }
            let step = Step::for_read_scope(name, &params, self.read.is_some())
                .ok_or_else(|| CdpError::Transport("unsupported preview operation".into()))?;
            match self
                .helper
                .agent_step(self.operation, self.document, step)
                .await
                .map_err(|_| CdpError::Closed)?
            {
                Data::Applied {} if !matches!(step, Step::History | Step::Layout) => Ok(json!({})),
                Data::History { entry, url }
                    if step == Step::History
                        && process::visit_path(&url, self.origin).is_some() =>
                {
                    Ok(json!({"entries":[{"id":entry,"url":url}],"currentIndex":0}))
                }
                Data::Layout { width, height } if step == Step::Layout => {
                    Ok(json!({"cssLayoutViewport":{"clientWidth":width,"clientHeight":height}}))
                }
                _ => Err(CdpError::Closed),
            }
        })
    }
    fn next_event(&mut self, wait: Duration) -> CdpFuture<'_, Option<CdpEvent>> {
        Box::pin(async move {
            let start = tokio::time::Instant::now();
            loop {
                let name = match self
                    .helper
                    .agent_step(self.operation, self.document, Step::NextEvent)
                    .await
                    .map_err(|_| CdpError::Closed)?
                {
                    Data::DocumentUpdated {} => Some("DOM.documentUpdated"),
                    Data::FrameResized {} => Some("Page.frameResized"),
                    Data::NoEvent {} => None,
                    _ => return Err(CdpError::Closed),
                };
                if let Some(name) = name {
                    return Ok(Some(CdpEvent::new(name, json!({}))));
                }
                let left = wait.saturating_sub(start.elapsed());
                if left.is_zero() {
                    return Ok(None);
                }
                tokio::select! {
                    () = self.operation.ended() => return Err(CdpError::Closed),
                    () = tokio::time::sleep(left.min(Duration::from_millis(30))) => {}
                }
            }
        })
    }
}

fn reviewed_origin_policy(session: &str, origin: &str) -> Result<SitePolicy, RpcError> {
    let local = navak_preview::LocalUrl::parse(origin).map_err(|_| stale())?;
    SitePolicy::for_reviewed_local_origin(session, &local.to_url()).ok_or_else(stale)
}
async fn execute_checked(
    helper: &mut process::Helper,
    origin: &ViewOrigin,
    op: &Operation,
    pinned: Option<NonZeroU64>,
    read: Option<&snapshot_read::Read>,
    next_ref: &mut u64,
) -> Result<Value, RpcError> {
    let session = op.access.grant.current().ok_or_else(stale)?.to_owned();
    let policy = reviewed_origin_policy(&session, &origin.url)?;
    let document = match pinned {
        Some(doc) => doc,
        None => helper.open_agent(op).await?,
    };
    let mut tab = BrowserTab::new(
        Target {
            helper,
            document,
            origin: &origin.url,
            operation: op,
            read,
            layout: None,
        },
        TabContext {
            session,
            autonomous: false,
        },
    );
    if let PreviewTool::Snapshot(options) = op.tool {
        let read = read.ok_or_else(stale)?;
        tab.set_redactor(read.live.clone());
        let text = tab
            .snapshot_continuing(
                &policy,
                options.interactive_only.unwrap_or(false),
                options.depth.map(usize::from),
                next_ref,
            )
            .await
            .map_err(|_| stale())?;
        let navak_browser_tools::ToolOutput::Text(text) = text else {
            return Err(stale());
        };
        return read.fit(&text);
    }
    if let PreviewTool::Viewport { preset } = op.tool {
        let preset = match preset {
            PreviewPreset::Phone => ViewportPreset::Phone,
            PreviewPreset::Tablet => ViewportPreset::Tablet,
            PreviewPreset::Responsive => ViewportPreset::Responsive,
        };
        tab.viewport(&policy, preset).await.map_err(|_| stale())?;
    }
    let (width, height) = tab.layout_dimensions(&policy).await.map_err(|_| stale())?;
    Ok(json!({"width":width,"height":height,"unit":"CSS pixels"}))
}

#[cfg(test)]
mod snapshot_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelling_during_verification_discards_the_pending_decision() {
        let (release, verified) = oneshot::channel::<bool>();
        let call = CancellationToken::new();
        let guard = call.clone().drop_guard();
        let mut checking = Box::pin(until_cancelled(verified, call.cancelled()));
        assert!(
            tokio::time::timeout(Duration::ZERO, checking.as_mut())
                .await
                .is_err()
        );
        drop(guard);
        assert!(checking.await.is_none());
        assert!(release.send(true).is_err());
    }

    #[test]
    fn devserver_policy_allows_the_reviewed_origin_but_not_a_neighbors_port_or_session() {
        use navak_browser_tools::Verdict;
        let origin = "http://127.0.0.1:31001/";
        let policy = reviewed_origin_policy("local-session", origin).unwrap();
        assert_eq!(policy.check(origin, "local-session", false), Verdict::Allow);
        assert_ne!(
            policy.check("http://127.0.0.1:31002/", "local-session", false),
            Verdict::Allow
        );
        assert_ne!(policy.check(origin, "other-session", false), Verdict::Allow);
        assert_eq!(
            policy.check("http://127.0.0.1:31001/app", "local-session", false),
            Verdict::Allow
        );
        for address in [
            "https://127.0.0.1:31001/",
            "http://localhost:31001/",
            "about:blank",
        ] {
            assert!(matches!(
                policy.check(address, "local-session", false),
                Verdict::Deny { .. }
            ));
        }
        assert!(matches!(
            policy.check(origin, "local-session", true),
            Verdict::Deny { .. }
        ));
    }

    #[test]
    fn forbidden_methods_and_unlisted_parameters_have_no_helper_frame() {
        for (name, params) in [
            ("Page.getLayoutMetrics", json!({})),
            ("Emulation.clearDeviceMetricsOverride", json!({})),
            (
                "Emulation.setTouchEmulationEnabled",
                json!({"enabled":true}),
            ),
            ("Runtime.evaluate", json!({"expression":"1"})),
            ("Network.enable", json!({})),
            (
                "Accessibility.getFullAXTree",
                json!({"frameId":"different"}),
            ),
            (
                "DOMSnapshot.captureSnapshot",
                json!({"computedStyles":["color"]}),
            ),
        ] {
            assert!(Step::for_read_scope(name, &params, true).is_none());
        }
        assert_eq!(
            Step::for_read_scope("Page.getNavigationHistory", &json!({}), true),
            Some(Step::History)
        );
        for method in [
            "Network.getCookies",
            "Network.getAllCookies",
            "Storage.getCookies",
            "Network.setCookie",
            "Storage.setCookies",
            "Browser.close",
            "Target.createTarget",
            "Page.setDownloadBehavior",
            "Runtime.evaluate",
            "Input.dispatchMouseEvent",
            "Page.navigate",
        ] {
            assert!(Step::from_method(method, &json!({})).is_none());
        }
        assert!(
            Step::from_method(
                "Emulation.setTouchEmulationEnabled",
                &json!({"enabled":true,"x":1})
            )
            .is_none()
        );
        assert!(
            Step::from_method(
                "Emulation.setDeviceMetricsOverride",
                &json!({"width":123,"height":456,"mobile":true,"deviceScaleFactor":1})
            )
            .is_none()
        );
        assert_eq!(
            Step::from_method("Page.getLayoutMetrics", &json!({})),
            Some(Step::Layout)
        );
    }
}

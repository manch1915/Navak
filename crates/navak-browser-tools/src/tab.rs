//! One tab under the agent's control: the tools themselves.
//!
//! Every tool that reads or acts on a page first drains pending events, reads the tab's
//! current address and checks it against the site policy. So a server redirect, a script
//! navigation or a click that led elsewhere is caught before the next action, and an
//! action that itself navigates is checked once more right after it.

mod screenshot;
mod viewport;
mod wait;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use navak_redact::{Lang, LiveRedactor, Redactor, Rules, SharedKnown};
use serde_json::{Value, json};

use crate::diagnostics::{self, DiagnosticRead};
use crate::error::ToolError;
use crate::fields::sensitive_reason;
use crate::keys;
use crate::logs::{ConsoleFrame, ConsoleLog, NetworkLog};
use crate::methods::{Caller, GuardedTarget};
use crate::picker::{PageElement, pick_for_tab};
use crate::policy::{SitePolicy, Verdict};
use crate::snapshot::{Rendered, SnapshotOptions, Visibility, render};
use crate::target::{CdpEvent, CdpTarget};

/// Most text the agent may type in one call, in characters.
pub const MAX_TYPE_CHARS: usize = 10_000;
/// Cap on a response body returned by `browser_network`, in bytes.
pub const MAX_BODY_BYTES: usize = 20 * 1024;
/// Cap on one screenshot, as base64 text.
pub const MAX_SCREENSHOT_BASE64: usize = 1024 * 1024;
/// Default width a screenshot is scaled down to, in CSS pixels.
pub const DEFAULT_SCREENSHOT_WIDTH: f64 = 1024.0;

/// Who the tab works for.
#[derive(Debug, Clone)]
pub struct TabContext {
    /// The session that owns the tab (see [`TabRegistry`](crate::TabRegistry)).
    pub session: String,
    /// An unattended run (schedule, bot): sites that need a question are refused.
    pub autonomous: bool,
}

/// Waits used by the tools.
#[derive(Debug, Clone, Copy)]
pub struct TabTimings {
    /// How long a navigation may take to fire `load`.
    pub load: Duration,
    /// How long to watch for a navigation after a click or a key press.
    pub settle: Duration,
}

impl Default for TabTimings {
    fn default() -> Self {
        Self {
            load: Duration::from_secs(15),
            settle: Duration::from_millis(400),
        }
    }
}

/// What a tool returns.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolOutput {
    /// Text for the agent.
    Text(String),
    /// A picture, base64-encoded.
    Image {
        /// MIME type, such as `image/jpeg`.
        mime: String,
        /// Base64 data.
        data: String,
    },
}

/// History moves for [`BrowserTab::history`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryMove {
    /// One step back.
    Back,
    /// One step forward.
    Forward,
    /// Reload the page.
    Reload,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PickDocument {
    mask_generation: u64,
    navigation: u64,
    fields: u64,
    entry: i32,
}

/// One tab and the state the tools keep about it.
pub struct BrowserTab<T> {
    target: GuardedTarget<T>,
    ctx: TabContext,
    timings: TabTimings,
    attached: bool,
    capture_events: bool,
    network_enabled: bool,
    console_enabled: bool,
    document_revision: u64,
    field_revision: u64,
    paint_revision: u64,
    current_entry: Option<i32>,
    viewport_preset: crate::ViewportPreset,
    viewport_incomplete: bool,
    ref_document: Option<(u64, i32)>,
    url: String,
    next_ref: u64,
    refs: HashMap<String, i64>,
    masks: Option<Arc<LiveRedactor>>,
    console: ConsoleLog,
    network: NetworkLog,
    picker_document: Option<PickDocument>,
    pending_pick: Option<i64>,
    picked: Option<String>,
}

impl<T: CdpTarget> BrowserTab<T> {
    /// A tab over `target` working for `ctx`.
    pub fn new(target: T, ctx: TabContext) -> Self {
        Self {
            target: GuardedTarget::new(target),
            ctx,
            timings: TabTimings::default(),
            attached: false,
            capture_events: false,
            network_enabled: false,
            console_enabled: false,
            document_revision: 0,
            field_revision: 0,
            paint_revision: 0,
            current_entry: None,
            viewport_preset: crate::ViewportPreset::Responsive,
            viewport_incomplete: false,
            ref_document: None,
            url: String::new(),
            next_ref: 1,
            refs: HashMap::new(),
            masks: Rules::builtin()
                .ok()
                .map(|rules| Arc::new(LiveRedactor::new(rules, SharedKnown::new(), Lang::En))),
            console: ConsoleLog::default(),
            network: NetworkLog::default(),
            picker_document: None,
            pending_pick: None,
            picked: None,
        }
    }

    /// Changes the waits (tests use zero).
    pub fn with_timings(mut self, timings: TabTimings) -> Self {
        self.timings = timings;
        self
    }

    /// The guarded target, for checks in tests.
    pub fn target(&self) -> &GuardedTarget<T> {
        &self.target
    }

    /// The context the tab works for.
    pub fn context(&self) -> &TabContext {
        &self.ctx
    }

    async fn ensure_attached(&mut self, policy: &SitePolicy) {
        if self.attached {
            return;
        }
        let mut capture_events = true;
        for m in [
            "Page.enable",
            "DOM.enable",
            "Network.enable",
            "Accessibility.enable",
        ] {
            // A domain that fails to enable only loses its events; the tools still work.
            let enabled = self.target.call(m, json!({})).await.is_ok();
            if m == "Network.enable" {
                self.network_enabled = enabled;
            }
            if !enabled && matches!(m, "Page.enable" | "DOM.enable") {
                capture_events = false;
            }
        }
        self.capture_events = capture_events;
        self.attached = true;
        self.console_enabled = capture_events;
        self.refresh_console(policy).await;
        // Establish the root frame before Runtime.enable announces existing contexts.
        self.console_enabled &= self.target.call("Runtime.enable", json!({})).await.is_ok();
        if !self.console_enabled {
            self.console.frame_changed(None);
        }
    }

    fn route(&mut self, ev: &CdpEvent, policy: Option<&SitePolicy>) {
        let p = &ev.params;
        if matches!(
            ev.method.as_str(),
            "DOM.characterDataModified"
                | "DOM.childNodeInserted"
                | "DOM.childNodeRemoved"
                | "DOM.childNodeCountUpdated"
                | "DOM.shadowRootPushed"
                | "DOM.shadowRootPopped"
                | "DOM.pseudoElementAdded"
                | "DOM.pseudoElementRemoved"
                | "DOM.distributedNodesUpdated"
                | "DOM.inlineStyleInvalidated"
                | "CSS.styleSheetChanged"
                | "CSS.styleSheetAdded"
                | "CSS.styleSheetRemoved"
        ) || (matches!(
            ev.method.as_str(),
            "DOM.attributeModified" | "DOM.attributeRemoved"
        ) && p["name"]
            .as_str()
            .is_none_or(|name| !name.eq_ignore_ascii_case("title")))
        {
            self.paint_revision = self.paint_revision.saturating_add(1);
        }

        match ev.method.as_str() {
            "Page.frameNavigated"
            | "Page.navigatedWithinDocument"
            | "Page.frameDetached"
            | "DOM.documentUpdated" => {
                self.clear_pick();
                self.document_revision = self.document_revision.saturating_add(1);
                self.network.invalidate();
            }
            "DOM.attributeModified" | "DOM.attributeRemoved"
                if p["name"].as_str().is_none_or(|name| {
                    let name = name.trim();
                    name.is_empty()
                        || ["type", "name", "id", "autocomplete"]
                            .iter()
                            .any(|attribute| name.eq_ignore_ascii_case(attribute))
                }) =>
            {
                self.clear_pick();
                self.field_revision = self.field_revision.saturating_add(1);
            }
            _ => {}
        }
        match ev.method.as_str() {
            "Page.navigatedWithinDocument" => self.console.history_event(&p["frameId"]),
            "DOM.documentUpdated" => self.console.invalidate_history(),
            "Page.frameDetached" => self.console.frame_detached(&p["frameId"]),
            "Page.frameNavigated" => {
                let main = p["frame"].get("parentId").is_none_or(Value::is_null);
                if main {
                    self.console
                        .frame_changed(ConsoleFrame::from_event(&p["frame"]));
                    self.url = p["frame"]["url"].as_str().unwrap_or_default().to_owned();
                    // The old page's nodes are gone; its refs must not be used.
                    self.refs.clear();
                }
            }
            "Overlay.inspectNodeRequested"
                if self.picker_document.is_some() && self.picked.is_none() =>
            {
                self.pending_pick = p["backendNodeId"].as_i64();
            }
            m => {
                self.console
                    .on_event(m, p, policy, &self.ctx, &self.url, self.masks.as_deref());
                self.network.on_event(m, p);
            }
        }
    }

    async fn next_event(&mut self, wait: Duration) -> Result<Option<CdpEvent>, ToolError> {
        let event = self.target.next_event(wait).await;
        if event.is_err() {
            self.console.frame_changed(None);
        }
        event
    }

    /// Drains lifecycle and network events. Console text requires the owner's policy.
    pub async fn pump(&mut self) -> Result<(), ToolError> {
        self.drain(None).await
    }

    /// Drains events for the current owner, including verified console messages.
    pub async fn pump_with_policy(&mut self, policy: &SitePolicy) -> Result<(), ToolError> {
        self.ensure_attached(policy).await;
        self.console.authorize(policy, self.masks.as_deref());
        let mut checked = false;
        let mut policy = Some(policy);
        while let Some(ev) = self.next_event(Duration::ZERO).await? {
            self.route_in_batch(&ev, &mut policy, &mut checked).await;
        }
        Ok(())
    }

    async fn route_in_batch(
        &mut self,
        event: &CdpEvent,
        policy: &mut Option<&SitePolicy>,
        checked: &mut bool,
    ) {
        if !*checked
            && matches!(
                event.method.as_str(),
                "Runtime.consoleAPICalled" | "Runtime.exceptionThrown"
            )
        {
            *checked = true;
            if let Some(owner) = *policy
                && self.refresh_console(owner).await
            {
                // A payload has no loader or history id. Events already in flight
                // across a change of proof cannot be rebound to the new document.
                *policy = None;
            }
        }
        self.route(event, *policy);
    }

    async fn drain(&mut self, policy: Option<&SitePolicy>) -> Result<(), ToolError> {
        while let Some(ev) = self.next_event(Duration::ZERO).await? {
            self.route(&ev, policy);
        }
        Ok(())
    }

    /// Takes in events until `stop` returns true for one or `wait` runs out.
    async fn pump_until(
        &mut self,
        wait: Duration,
        policy: Option<&SitePolicy>,
        stop: impl Fn(&CdpEvent) -> bool,
    ) -> Result<(), ToolError> {
        if let Some(owner) = policy {
            self.console.authorize(owner, self.masks.as_deref());
        }
        let mut policy = policy;
        let mut checked = false;
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next_event(left).await? {
                Some(ev) => {
                    self.route_in_batch(&ev, &mut policy, &mut checked).await;
                    if stop(&ev) {
                        return Ok(());
                    }
                }
                None => return Ok(()),
            }
            if left.is_zero() {
                return Ok(());
            }
        }
    }

    async fn current_url(&mut self) -> Result<String, ToolError> {
        let h = self
            .target
            .call("Page.getNavigationHistory", json!({}))
            .await?;
        let index = h["currentIndex"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok());
        let previous_entry = self.current_entry;
        self.current_entry = index
            .and_then(|i| h["entries"].as_array()?.get(i)?["id"].as_i64())
            .and_then(|id| i32::try_from(id).ok());
        let url = h["entries"][index.unwrap_or(0)]["url"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if self.current_entry.is_none() || previous_entry != self.current_entry || url != self.url {
            self.clear_pick();
            self.console.invalidate_history();
            self.network.invalidate();
        }
        if url != self.url {
            self.refs.clear();
        }
        self.url.clone_from(&url);
        Ok(url)
    }

    fn verdict(
        &self,
        policy: &SitePolicy,
        url: &str,
        after_redirect: bool,
    ) -> Result<(), ToolError> {
        match policy.check(url, &self.ctx.session, self.ctx.autonomous) {
            Verdict::Allow => Ok(()),
            Verdict::Ask { origin } => Err(ToolError::SiteNeedsApproval { origin }),
            Verdict::Deny { reason } => Err(ToolError::SiteDenied {
                url: url::Url::parse(url)
                    .ok()
                    .filter(|value| matches!(value.scheme(), "http" | "https") && value.has_host())
                    .map_or_else(
                        || "(unavailable)".to_owned(),
                        |value| value.origin().ascii_serialization(),
                    ),
                reason,
                after_redirect,
            }),
        }
    }

    /// Leaves a page the agent may not see, so nothing more is read from it.
    async fn leave(&mut self) {
        self.console.frame_changed(None);
        let _ = self
            .target
            .call("Page.navigate", json!({ "url": "about:blank" }))
            .await;
        let _ = self
            .pump_until(self.timings.load, None, |e| {
                e.method == "Page.loadEventFired"
            })
            .await;
        self.refs.clear();
    }

    /// Checks the page the tab is on now. Every tool calls this before touching the page.
    async fn guard(&mut self, policy: &SitePolicy) -> Result<String, ToolError> {
        if self.viewport_incomplete {
            self.check_current_page(policy).await?;
            self.apply_viewport(self.viewport_preset).await?;
            self.viewport_incomplete = false;
        }
        self.check_current_page(policy).await
    }

    async fn check_current_page(&mut self, policy: &SitePolicy) -> Result<String, ToolError> {
        self.ensure_attached(policy).await;
        self.pump_with_policy(policy).await?;
        let url = self.current_url().await?;
        self.check_landed(policy, &url).await?;
        Ok(url)
    }

    /// Checks a page the tab reached; a blocked one is left at once.
    async fn check_landed(&mut self, policy: &SitePolicy, url: &str) -> Result<(), ToolError> {
        let verdict = self.verdict(policy, url, true);
        if verdict.is_err() {
            self.console.frame_changed(None);
        }
        if let Err(ToolError::SiteDenied { .. }) = &verdict {
            self.leave().await;
        }
        verdict
    }

    /// After an action that may have navigated: watch for a moment, then check again.
    async fn settle(&mut self, policy: &SitePolicy, before: &str) -> Result<String, ToolError> {
        self.pump_until(self.timings.settle, Some(policy), |e| {
            e.method == "Page.loadEventFired"
        })
        .await?;
        let url = self.current_url().await?;
        if url != before {
            self.check_landed(policy, &url).await?;
        }
        Ok(url)
    }

    fn navigation_text(&self, url: &str) -> String {
        DiagnosticRead::begin(self.masks.as_ref())
            .and_then(|read| {
                read.publish(&format!("url: {}", diagnostics::address(url, &read.mask)))
            })
            .unwrap_or_else(|_| "Navigation complete.".into())
    }

    /// `browser_nav` with an address: checks it, goes there, checks where it landed.
    pub async fn navigate(
        &mut self,
        policy: &SitePolicy,
        url: &str,
    ) -> Result<ToolOutput, ToolError> {
        self.ensure_attached(policy).await;
        self.verdict(policy, url, false)?;
        self.pump_with_policy(policy).await?;
        let r = self
            .target
            .call("Page.navigate", json!({ "url": url }))
            .await?;
        self.refs.clear();
        if let Some(err) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
            return Ok(ToolOutput::Text(format!("navigation failed: {err}")));
        }
        self.pump_until(self.timings.load, Some(policy), |e| {
            e.method == "Page.loadEventFired"
        })
        .await?;
        let landed = self.guard(policy).await?;
        Ok(ToolOutput::Text(self.navigation_text(&landed)))
    }

    /// `browser_nav` with `back`, `forward` or `reload`.
    pub async fn history(
        &mut self,
        policy: &SitePolicy,
        mv: HistoryMove,
    ) -> Result<ToolOutput, ToolError> {
        self.guard(policy).await?;
        match mv {
            HistoryMove::Reload => {
                self.target.call("Page.reload", json!({})).await?;
            }
            HistoryMove::Back | HistoryMove::Forward => {
                let h = self
                    .target
                    .call("Page.getNavigationHistory", json!({}))
                    .await?;
                let i = h["currentIndex"].as_i64().unwrap_or(0);
                let j = if mv == HistoryMove::Back {
                    i - 1
                } else {
                    i + 1
                };
                let entry = usize::try_from(j).ok().and_then(|j| h["entries"].get(j));
                let Some(entry) = entry else {
                    return Err(ToolError::InvalidArgs(
                        "no history entry in that direction".into(),
                    ));
                };
                // The target of a history move is checked before going there.
                let to = entry["url"].as_str().unwrap_or_default().to_owned();
                self.verdict(policy, &to, false)?;
                self.target
                    .call(
                        "Page.navigateToHistoryEntry",
                        json!({ "entryId": entry["id"] }),
                    )
                    .await?;
            }
        }
        self.refs.clear();
        self.pump_until(self.timings.load, Some(policy), |e| {
            e.method == "Page.loadEventFired"
        })
        .await?;
        let landed = self.guard(policy).await?;
        Ok(ToolOutput::Text(self.navigation_text(&landed)))
    }

    /// `browser_snapshot`: the accessibility tree with refs, hidden content left out.
    pub async fn snapshot(
        &mut self,
        policy: &SitePolicy,
        interactive_only: bool,
        max_depth: Option<usize>,
    ) -> Result<ToolOutput, ToolError> {
        self.refs.clear();
        self.ref_document = None;
        let (snapshot, next) = self
            .read_snapshot(
                policy,
                SnapshotOptions {
                    interactive_only,
                    max_depth,
                    query: None,
                },
            )
            .await?;
        self.refs = snapshot.refs.into_iter().collect();
        self.next_ref = next;
        self.ref_document = self.current_entry.map(|id| (self.document_revision, id));
        Ok(ToolOutput::Text(snapshot.text))
    }

    /// Retain the reference sequence when a serialized native controller lends its
    /// transport to a fresh adapter for each call.
    pub async fn snapshot_continuing(
        &mut self,
        policy: &SitePolicy,
        interactive_only: bool,
        max_depth: Option<usize>,
        next_ref: &mut u64,
    ) -> Result<ToolOutput, ToolError> {
        if *next_ref == 0
            || next_ref
                .checked_add(crate::MAX_OUTPUT_BYTES as u64)
                .is_none()
        {
            return Err(ToolError::DiagnosticsUnavailable);
        }
        self.next_ref = self.next_ref.max(*next_ref);
        let output = self.snapshot(policy, interactive_only, max_depth).await;
        *next_ref = self.next_ref;
        output
    }

    async fn read_snapshot(
        &mut self,
        policy: &SitePolicy,
        options: SnapshotOptions<'_>,
    ) -> Result<(Rendered, u64), ToolError> {
        let url = self.guard(policy).await?;
        let read = DiagnosticRead::begin(self.masks.as_ref())?;
        let document = (
            self.document_revision,
            self.field_revision,
            self.current_entry,
        );
        let ax = self
            .target
            .call("Accessibility.getFullAXTree", json!({}))
            .await?;
        // Without layout data the ignored flags still hide most hidden content.
        let vis = self
            .target
            .call(
                "DOMSnapshot.captureSnapshot",
                json!({ "computedStyles": [] }),
            )
            .await
            .ok()
            .map(|s| Visibility::from_snapshot(&s));
        let location = diagnostics::address(&url, &read.mask);
        let mut next = self.next_ref;
        let mut r = render(
            &ax,
            vis.as_ref(),
            &mut next,
            options,
            &read.mask,
            &format!("url: {location}\n"),
        );
        let landed = self.current_url().await?;
        self.pump_with_policy(policy).await?;
        if !self.capture_events
            || document.2.is_none()
            || document
                != (
                    self.document_revision,
                    self.field_revision,
                    self.current_entry,
                )
            || self.url != url
            || landed != url
            || policy.check(&landed, &self.ctx.session, self.ctx.autonomous) != Verdict::Allow
        {
            self.refs.clear();
            self.ref_document = None;
            return Err(ToolError::DiagnosticsUnavailable);
        }
        r.text = read.publish_snapshot(&r.text)?;
        Ok((r, next))
    }

    fn resolve(&self, r: &str) -> Result<i64, ToolError> {
        if let Some((revision, entry)) = self.ref_document
            && revision != u64::MAX
            && revision == self.document_revision
            && self.current_entry == Some(entry)
            && let Some(&backend) = self.refs.get(r)
        {
            return Ok(backend);
        }
        let issued = r
            .strip_prefix('e')
            .and_then(|n| n.parse::<u64>().ok())
            .is_some_and(|n| n >= 1 && n < self.next_ref);
        if issued {
            Err(ToolError::StaleRef(r.to_owned()))
        } else {
            Err(ToolError::UnknownRef(r.to_owned()))
        }
    }

    async fn check_action_ref(
        &mut self,
        policy: &SitePolicy,
        r: &str,
        backend: i64,
    ) -> Result<(), ToolError> {
        self.guard(policy).await?;
        self.pump_with_policy(policy).await?;
        if self.resolve(r)? != backend {
            return Err(ToolError::StaleRef(r.to_owned()));
        }
        Ok(())
    }

    async fn center(
        &mut self,
        policy: &SitePolicy,
        r: &str,
        backend: i64,
    ) -> Result<(f64, f64), ToolError> {
        let _ = self
            .target
            .call(
                "DOM.scrollIntoViewIfNeeded",
                json!({ "backendNodeId": backend }),
            )
            .await;
        self.check_action_ref(policy, r, backend).await?;
        let m = self
            .target
            .call("DOM.getBoxModel", json!({ "backendNodeId": backend }))
            .await
            .map_err(|_| ToolError::StaleRef(r.to_owned()))?;
        let rect = crate::picker::quad_rect(&m["model"]["content"])
            .ok_or_else(|| ToolError::NotVisible(r.to_owned()))?;
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return Err(ToolError::NotVisible(r.to_owned()));
        }
        self.check_action_ref(policy, r, backend).await?;
        Ok((rect.x + rect.width / 2.0, rect.y + rect.height / 2.0))
    }

    async fn mouse(&mut self, kind: &str, x: f64, y: f64) -> Result<(), ToolError> {
        let mut p = json!({ "type": kind, "x": x, "y": y });
        if kind != "mouseMoved" {
            p["button"] = json!("left");
            p["clickCount"] = json!(1);
        }
        self.target.call("Input.dispatchMouseEvent", p).await?;
        Ok(())
    }

    fn after_action(&self, what: &str, before: &str, after: &str) -> ToolOutput {
        if before == after {
            ToolOutput::Text(what.to_owned())
        } else {
            ToolOutput::Text(format!("{what}\n{}", self.navigation_text(after)))
        }
    }

    /// `browser_click`: clicks the middle of the element.
    pub async fn click(&mut self, policy: &SitePolicy, r: &str) -> Result<ToolOutput, ToolError> {
        let before = self.guard(policy).await?;
        let backend = self.resolve(r)?;
        let (x, y) = self.center(policy, r, backend).await?;
        self.mouse("mouseMoved", x, y).await?;
        self.check_action_ref(policy, r, backend).await?;
        self.mouse("mousePressed", x, y).await?;
        self.mouse("mouseReleased", x, y).await?;
        let after = self.settle(policy, &before).await?;
        Ok(self.after_action(&format!("clicked {r}"), &before, &after))
    }

    /// `browser_hover`: moves the pointer over the element.
    pub async fn hover(&mut self, policy: &SitePolicy, r: &str) -> Result<ToolOutput, ToolError> {
        self.guard(policy).await?;
        let backend = self.resolve(r)?;
        let (x, y) = self.center(policy, r, backend).await?;
        self.mouse("mouseMoved", x, y).await?;
        Ok(ToolOutput::Text(format!("hovering {r}")))
    }

    /// `browser_type`: types into a field; passwords, cards and one-time codes are refused.
    pub async fn type_text(
        &mut self,
        policy: &SitePolicy,
        r: &str,
        text: &str,
        submit: bool,
    ) -> Result<ToolOutput, ToolError> {
        if text.chars().count() > MAX_TYPE_CHARS {
            return Err(ToolError::InvalidArgs(format!(
                "text longer than {MAX_TYPE_CHARS} characters"
            )));
        }
        let before = self.guard(policy).await?;
        let backend = self.resolve(r)?;
        let d = self
            .target
            .call("DOM.describeNode", json!({ "backendNodeId": backend }))
            .await
            .map_err(|_| ToolError::StaleRef(r.to_owned()))?;
        let node = &d["node"];
        let attrs: Vec<String> = node["attributes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|s| s.as_str().unwrap_or_default().to_owned())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(why) = sensitive_reason(node["nodeName"].as_str().unwrap_or_default(), &attrs) {
            return Err(ToolError::SensitiveField(why));
        }
        self.check_action_ref(policy, r, backend).await?;
        self.target
            .call("DOM.focus", json!({ "backendNodeId": backend }))
            .await?;
        self.check_action_ref(policy, r, backend).await?;
        self.target
            .call("Input.insertText", json!({ "text": text }))
            .await?;
        if submit {
            let k = keys::parse("Enter")?;
            self.target.call("Input.dispatchKeyEvent", k.down).await?;
            self.target.call("Input.dispatchKeyEvent", k.up).await?;
        }
        let after = self.settle(policy, &before).await?;
        let what = format!(
            "typed {} characters into {r}{}",
            text.chars().count(),
            if submit { " and pressed Enter" } else { "" }
        );
        Ok(self.after_action(&what, &before, &after))
    }

    /// `browser_key`: a named key or a shortcut.
    pub async fn press_key(
        &mut self,
        policy: &SitePolicy,
        spec: &str,
    ) -> Result<ToolOutput, ToolError> {
        let k = keys::parse(spec)?;
        let before = self.guard(policy).await?;
        self.target.call("Input.dispatchKeyEvent", k.down).await?;
        self.target.call("Input.dispatchKeyEvent", k.up).await?;
        let after = self.settle(policy, &before).await?;
        Ok(self.after_action(&format!("pressed {spec}"), &before, &after))
    }

    /// Install the owner's masking rules and live known values for this tab.
    /// Replacing the rules discards messages prepared under their previous version.
    pub fn set_console_redactor(&mut self, masks: std::sync::Arc<navak_redact::LiveRedactor>) {
        self.set_redactor(masks);
    }

    /// Applies the current owner masks to diagnostics from this tab.
    pub fn set_redactor(&mut self, masks: Arc<LiveRedactor>) {
        self.console.invalidate_history();
        if self
            .masks
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, &masks))
        {
            self.clear_pick();
        }
        self.masks = Some(masks);
    }

    async fn refresh_console(&mut self, policy: &SitePolicy) -> bool {
        self.console.authorize(policy, self.masks.as_deref());
        if !self.console_enabled {
            return false;
        }
        let tree = self.target.call("Page.getFrameTree", json!({})).await.ok();
        let frame = tree.as_ref().and_then(|t| t.pointer("/frameTree/frame"));
        let mut confirmed = None;
        if let Some(frame) = frame
            && let Ok(url) = self.current_url().await
            && self.current_entry.is_some()
            && self.verdict(policy, &url, false).is_ok()
        {
            confirmed = ConsoleFrame::from_frame(frame, &url);
        }
        self.console.confirm(confirmed, self.current_entry)
    }

    /// `browser_console`: messages since the previous call.
    pub async fn console(
        &mut self,
        policy: &SitePolicy,
        min_level: &str,
        limit: usize,
    ) -> Result<ToolOutput, ToolError> {
        if let Err(error) = self.guard(policy).await {
            self.console.invalidate_history();
            return Err(error);
        }
        let changed = self.refresh_console(policy).await;
        self.drain((!changed).then_some(policy)).await?;
        Ok(ToolOutput::Text(self.console.read_new(
            min_level,
            limit.clamp(1, 200),
            self.masks.as_deref(),
        )))
    }

    /// `browser_network`: the request list, or one request with headers and body by id.
    pub async fn network(
        &mut self,
        policy: &SitePolicy,
        id: Option<&str>,
        failed_only: bool,
        limit: usize,
    ) -> Result<ToolOutput, ToolError> {
        self.guard(policy).await?;
        let read = DiagnosticRead::begin(self.masks.as_ref())?;
        let revision = self.document_revision;
        self.pump_with_policy(policy).await?;
        if !self.network_enabled
            || !self.capture_events
            || self.current_entry.is_none()
            || revision != self.document_revision
        {
            self.network.invalidate();
        }
        let Some(id) = id else {
            let list = self.network.list(
                policy,
                &self.ctx,
                limit.clamp(1, 300),
                failed_only,
                &read.mask,
            );
            let t = if list.is_empty() {
                "(no requests)".to_owned()
            } else {
                list
            };
            return read.publish(&t).map(ToolOutput::Text);
        };
        if id.len() > 128 || !read.mask.find(id).is_empty() {
            return Err(ToolError::DiagnosticsUnavailable);
        }
        let e = self
            .network
            .get(id, policy, &self.ctx)
            .ok_or_else(|| ToolError::UnknownRequest(id.to_owned()))?;
        let mut t = String::new();
        let _ = writeln!(t, "{} {}", e.method, e.display_url(2000, &read.mask));
        let _ = writeln!(
            t,
            "status: {}",
            e.status.map_or("pending".into(), |s| s.to_string())
        );
        if e.failed {
            t.push_str("failed\n");
        }
        t.push_str("request headers:\n");
        for (k, v) in &e.request_headers {
            let _ = writeln!(t, "  {k}: {v}");
        }
        t.push_str("response headers:\n");
        for (k, v) in &e.response_headers {
            let _ = writeln!(t, "  {k}: {v}");
        }
        match self
            .target
            .call("Network.getResponseBody", json!({ "requestId": id }))
            .await
        {
            Ok(b) if b["base64Encoded"].as_bool() == Some(true) => {
                let n = b["body"].as_str().map_or(0, |s| s.len() / 4 * 3);
                let _ = writeln!(t, "body: [binary, about {n} bytes, {}]", e.mime);
            }
            Ok(b) if b["base64Encoded"].as_bool() == Some(false) && b["body"].is_string() => {
                let content = diagnostics::body(
                    b["body"].as_str().unwrap_or_default(),
                    &e.mime,
                    &read.mask,
                    MAX_BODY_BYTES,
                );
                let _ = writeln!(t, "body:\n{content}");
            }
            Ok(_) => t.push_str("body: not available\n"),
            Err(_) => t.push_str("body: not available\n"),
        }
        // A history or navigation event may have arrived while the body was in flight.
        let current = self.current_url().await?;
        self.pump_with_policy(policy).await?;
        if self.document_revision != revision
            || policy.check(&current, &self.ctx.session, self.ctx.autonomous) != Verdict::Allow
            || self.network.get(id, policy, &self.ctx).is_none()
        {
            return Err(ToolError::UnknownRequest(id.to_owned()));
        }
        read.publish(&t).map(ToolOutput::Text)
    }

    fn clear_pick(&mut self) {
        self.picker_document = None;
        self.pending_pick = None;
        self.picked = None;
    }

    async fn pick_document(&mut self, policy: &SitePolicy) -> Result<PickDocument, ToolError> {
        let document = self.read_pick_document(policy).await;
        if document.is_err() {
            self.clear_pick();
        }
        document
    }

    async fn read_pick_document(&mut self, policy: &SitePolicy) -> Result<PickDocument, ToolError> {
        self.ensure_attached(policy).await;
        self.pump_with_policy(policy).await?;
        let url = self.current_url().await?;
        self.pump_with_policy(policy).await?;
        if !self.capture_events
            || self.url != url
            || self.document_revision == u64::MAX
            || self.field_revision == u64::MAX
            || policy.check(&url, &self.ctx.session, self.ctx.autonomous) != Verdict::Allow
        {
            return Err(ToolError::NothingPicked);
        }
        Ok(PickDocument {
            mask_generation: self
                .masks
                .as_ref()
                .ok_or(ToolError::NothingPicked)?
                .known()
                .generation(),
            navigation: self.document_revision,
            fields: self.field_revision,
            entry: self.current_entry.ok_or(ToolError::NothingPicked)?,
        })
    }

    /// Turns on the picker overlay for the owner's current, permitted document.
    pub async fn start_picker(&mut self, policy: &SitePolicy) -> Result<(), ToolError> {
        self.clear_pick();
        if self.viewport_incomplete {
            self.guard(policy).await?;
        }
        let document = self.pick_document(policy).await?;
        let o = Caller::Owner;
        self.target.call_as(o, "DOM.enable", json!({})).await?;
        let _ = self.target.call_as(o, "CSS.enable", json!({})).await;
        self.target.call_as(o, "Overlay.enable", json!({})).await?;
        self.target
            .call_as(
                o,
                "Overlay.setInspectMode",
                json!({ "mode": "searchForNode", "highlightConfig": {
                    "showInfo": true,
                    "contentColor": { "r": 111, "g": 168, "b": 220, "a": 0.4 }
                } }),
            )
            .await?;
        self.picker_document = Some(document);
        if self.pick_document(policy).await.ok() != Some(document)
            || self.picker_document != Some(document)
        {
            self.stop_picker().await?;
            return Err(ToolError::NothingPicked);
        }
        Ok(())
    }

    /// Turns the picker overlay off.
    pub async fn stop_picker(&mut self) -> Result<(), ToolError> {
        if self.picked.is_none() {
            self.clear_pick();
        }
        self.target
            .call_as(
                Caller::Owner,
                "Overlay.setInspectMode",
                json!({ "mode": "none" }),
            )
            .await?;
        Ok(())
    }

    /// Builds an attachment for the confirmed click while the same document stays allowed.
    pub async fn complete_pick(
        &mut self,
        policy: &SitePolicy,
        redactor: Option<&Redactor>,
    ) -> Result<Option<PageElement>, ToolError> {
        let document = self.pick_document(policy).await?;
        let Some(backend) = self.pending_pick.take() else {
            return Ok(None);
        };
        if self.picker_document != Some(document) {
            self.stop_picker().await?;
            return Err(ToolError::NothingPicked);
        }
        let url = self.url.clone();
        let live = self.masks.clone().ok_or(ToolError::NothingPicked)?;
        let owner = live.get();
        let element = pick_for_tab(&mut self.target, backend, &url, &owner, redactor).await;
        self.stop_picker().await?;
        let (element, display) = element?;
        if self.pick_document(policy).await? != document || self.url != url {
            return Err(ToolError::NothingPicked);
        }
        live.known()
            .at_generation(document.mask_generation, |_| {
                self.picker_document = Some(document);
                self.picked = Some(display);
                Some(element)
            })
            .ok_or(ToolError::NothingPicked)
    }

    /// Returns the owner's last selection in the same permitted document.
    pub async fn picked(&mut self, policy: &SitePolicy) -> Result<ToolOutput, ToolError> {
        if self.picked.is_none() {
            return Err(ToolError::NothingPicked);
        }
        let document = self.pick_document(policy).await?;
        if self.picker_document != Some(document) {
            self.clear_pick();
            return Err(ToolError::NothingPicked);
        }
        let text = self.picked.as_ref().ok_or(ToolError::NothingPicked)?;
        self.masks
            .as_ref()
            .ok_or(ToolError::NothingPicked)?
            .known()
            .at_generation(document.mask_generation, |_| ToolOutput::Text(text.clone()))
            .ok_or(ToolError::NothingPicked)
    }
}

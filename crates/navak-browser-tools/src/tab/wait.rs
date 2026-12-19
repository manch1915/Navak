//! Wait for one observation of the authorized main document.
use super::{BrowserTab, ConsoleFrame, DiagnosticRead, SnapshotOptions, ToolOutput, diagnostics};
use crate::{CdpTarget, SitePolicy, ToolError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

const POLL: Duration = Duration::from_millis(100);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameters {
    text: Option<String>,
    url: Option<String>,
    network_idle: Option<bool>,
    timeout_ms: Option<u64>,
}

enum Condition {
    Text(String),
    Address(Url),
    NetworkIdle,
}

impl Parameters {
    fn parse(args: &Value) -> Result<(Condition, Duration), ToolError> {
        let p = Self::deserialize(args)
            .map_err(|_| ToolError::InvalidArgs("invalid browser_wait arguments".into()))?;
        let ms = p.timeout_ms.unwrap_or(5_000);
        if !(1..=10_000).contains(&ms) {
            return Err(ToolError::InvalidArgs(
                "timeout_ms must be 1 to 10000".into(),
            ));
        }
        let condition = match (p.text, p.url, p.network_idle) {
            (Some(text), None, None)
                if text.len() <= 800 && text.chars().count() <= 200 && !text.trim().is_empty() =>
            {
                Condition::Text(text)
            }
            (None, Some(raw), None) if raw.len() <= 2048 => {
                let url = Url::parse(&raw)
                    .ok()
                    .filter(|u| {
                        matches!(u.scheme(), "http" | "https")
                            && u.has_host()
                            && u.username().is_empty()
                            && u.password().is_none()
                            && u.query().is_none()
                            && u.fragment().is_none()
                    })
                    .ok_or_else(|| {
                        ToolError::InvalidArgs(
                            "give a public HTTP(S) address without credentials, query or fragment"
                                .into(),
                        )
                    })?;
                Condition::Address(url)
            }
            (None, None, Some(true)) => Condition::NetworkIdle,
            _ => {
                return Err(ToolError::InvalidArgs(
                    "choose text, url or network_idle".into(),
                ));
            }
        };
        Ok((condition, Duration::from_millis(ms)))
    }
}

impl<T: CdpTarget> BrowserTab<T> {
    pub(crate) async fn wait_for(
        &mut self,
        policy: &SitePolicy,
        args: &Value,
    ) -> Result<ToolOutput, ToolError> {
        let (condition, limit) = Parameters::parse(args)?;
        tokio::time::timeout(limit, self.observe_condition(policy, condition))
            .await
            .map_err(|_| ToolError::WaitTimedOut)??;
        Ok(ToolOutput::Text("ready".into()))
    }

    async fn observe_condition(
        &mut self,
        policy: &SitePolicy,
        condition: Condition,
    ) -> Result<(), ToolError> {
        match condition {
            Condition::NetworkIdle => self.wait_for_network_idle(policy).await,
            Condition::Text(query) => loop {
                let options = SnapshotOptions {
                    query: Some(&query),
                    ..Default::default()
                };
                let (snapshot, _) = self.read_snapshot(policy, options).await?;
                if snapshot.matched {
                    return Ok(());
                }
                tokio::time::sleep(POLL).await;
            },
            Condition::Address(expected) => {
                self.verdict(policy, expected.as_str(), false)?;
                loop {
                    let url = self.guard(policy).await?;
                    let entry = self.current_entry;
                    let revision = self.document_revision;
                    let read = DiagnosticRead::begin(self.masks.as_ref())?;
                    let public = diagnostics::address(&url, &read.mask);
                    let checked = self.current_url().await?;
                    self.pump_with_policy(policy).await?;
                    self.verdict(policy, &self.url, true)?;
                    if !self.capture_events || entry.is_none() {
                        return Err(ToolError::DiagnosticsUnavailable);
                    }
                    if checked == url
                        && self.url == url
                        && entry == self.current_entry
                        && revision == self.document_revision
                        && expected.as_str() == public
                    {
                        read.publish_snapshot(&public)?;
                        return Ok(());
                    }
                    tokio::time::sleep(POLL).await;
                }
            }
        }
    }

    async fn wait_frame(
        &mut self,
        policy: &SitePolicy,
    ) -> Result<(ConsoleFrame, u64, i32), ToolError> {
        let url = self.guard(policy).await?;
        let revision = self.document_revision;
        let entry = self
            .current_entry
            .ok_or(ToolError::DiagnosticsUnavailable)?;
        let tree = self.target.call("Page.getFrameTree", json!({})).await?;
        let frame = tree
            .pointer("/frameTree/frame")
            .and_then(|f| ConsoleFrame::from_frame(f, &url))
            .ok_or(ToolError::DiagnosticsUnavailable)?;
        let landed = self.current_url().await?;
        self.pump_with_policy(policy).await?;
        if !self.capture_events
            || revision == u64::MAX
            || self.document_revision != revision
            || landed != url
            || self.url != url
            || self.current_entry != Some(entry)
        {
            return Err(ToolError::DiagnosticsUnavailable);
        }
        self.verdict(policy, &url, true)?;
        Ok((frame, revision, entry))
    }

    async fn wait_for_network_idle(&mut self, policy: &SitePolicy) -> Result<(), ToolError> {
        let initial = self.wait_frame(policy).await?;
        self.target
            .call("Page.setLifecycleEventsEnabled", json!({"enabled":true}))
            .await?;
        loop {
            let next_poll = tokio::time::Instant::now() + POLL;
            let Some(event) = self.next_event(POLL).await? else {
                tokio::time::sleep_until(next_poll).await;
                continue;
            };
            let idle = event.method == "Page.lifecycleEvent"
                && initial.0.reached_network_idle(&event.params);
            let mut owner = Some(policy);
            let mut checked = false;
            self.route_in_batch(&event, &mut owner, &mut checked).await;
            if self.document_revision != initial.1 {
                self.verdict(policy, &self.url, true)?;
                return Err(ToolError::DiagnosticsUnavailable);
            }
            if idle {
                return if self.wait_frame(policy).await? == initial {
                    Ok(())
                } else {
                    Err(ToolError::DiagnosticsUnavailable)
                };
            }
            tokio::task::yield_now().await;
        }
    }
}

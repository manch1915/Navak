use super::{BrowserTab, CdpTarget, SitePolicy, ToolError, ToolOutput};
use crate::{CdpError, ViewportPreset};
use serde_json::{Value, json};

impl<T: CdpTarget> BrowserTab<T> {
    async fn viewport_setting(
        &mut self,
        method: &'static str,
        parameters: Value,
    ) -> Result<(), ToolError> {
        let result = self.target.call(method, parameters).await?;
        if result.as_object().is_some_and(|reply| reply.is_empty()) {
            Ok(())
        } else {
            Err(ToolError::Cdp {
                method: method.into(),
                source: CdpError::Transport("invalid viewport settings reply".into()),
            })
        }
    }

    pub(super) async fn apply_viewport(&mut self, preset: ViewportPreset) -> Result<(), ToolError> {
        let size = preset.dimensions();
        if let Some((width, height)) = size {
            self.viewport_setting(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width":width, "height":height, "deviceScaleFactor":1, "mobile":true,
                }),
            )
            .await?;
        } else {
            self.viewport_setting("Emulation.clearDeviceMetricsOverride", json!({}))
                .await?;
        }
        self.viewport_setting(
            "Emulation.setTouchEmulationEnabled",
            json!({"enabled":size.is_some()}),
        )
        .await
    }

    /// Reads the actual CSS viewport without returning page content or its address.
    pub async fn layout_dimensions(
        &mut self,
        policy: &SitePolicy,
    ) -> Result<(u32, u32), ToolError> {
        let url = self.guard(policy).await?;
        let revision = (self.document_revision, self.current_entry);
        let reply = self.target.call("Page.getLayoutMetrics", json!({})).await?;
        let dimension = |key: &str| {
            reply["cssLayoutViewport"][key]
                .as_u64()
                .filter(|n| (1..=65535).contains(n))
                .and_then(|n| u32::try_from(n).ok())
        };
        let dimensions = dimension("clientWidth").zip(dimension("clientHeight"));
        if self.check_current_page(policy).await? == url
            && (self.document_revision, self.current_entry) == revision
            && let Some(size) = dimensions
        {
            return Ok(size);
        }
        Err(ToolError::Cdp {
            method: "Page.getLayoutMetrics".into(),
            source: CdpError::Transport("layout changed or unavailable".into()),
        })
    }

    /// Applies the same phone and tablet sizes as the manual preview to the session's tab.
    pub async fn viewport(
        &mut self,
        policy: &SitePolicy,
        preset: ViewportPreset,
    ) -> Result<ToolOutput, ToolError> {
        self.guard(policy).await?;
        self.refs.clear();
        self.ref_document = None;
        self.clear_pick();

        // Both settings belong to the same requested mode. A dropped future leaves the
        // preceding mode recorded so the next authorized operation can restore it.
        self.viewport_incomplete = true;
        let changed = async {
            self.apply_viewport(preset).await?;
            self.check_current_page(policy).await
        }
        .await;
        if let Err(error) = changed {
            let _ = self.guard(policy).await;
            return Err(error);
        }
        self.viewport_preset = preset;
        self.viewport_incomplete = false;
        let message = match preset.dimensions() {
            Some((width, height)) => {
                format!("Viewport: {width} × {height} CSS pixels, touch enabled.")
            }
            None => "Responsive viewport restored.".into(),
        };
        Ok(ToolOutput::Text(message))
    }
}

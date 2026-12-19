//! Screen capture for one attached target and observed document.

mod description;
mod pixels;
mod privacy;

use super::{BrowserTab, DEFAULT_SCREENSHOT_WIDTH, ToolOutput};
use crate::fields::sensitive_reason;
use crate::picker::Rect;
use crate::{CdpTarget, SitePolicy, ToolError};
use serde_json::{Value, json};

type Check<T> = Result<T, ToolError>;
fn invalid() -> ToolError {
    ToolError::UnverifiableScreenshot
}

#[derive(serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct CaptureViewport {
    page_x: f64,
    page_y: f64,
    client_width: f64,
    client_height: f64,
    offset_x: Option<f64>,
    offset_y: Option<f64>,
    scale: Option<f64>,
    zoom: Option<f64>,
}

#[derive(PartialEq)]
struct CaptureArea {
    documents: Vec<(String, String, String)>,
    field_revision: u64,
    paint_revision: u64,
    plan: privacy::PixelPlan,
    viewport: CaptureViewport,
    // A changed quad matters even if its axis-aligned bounding rectangle is unchanged.
    border: Option<[f64; 8]>,
    clip: Rect,
}

impl<T: CdpTarget> BrowserTab<T> {
    async fn check_capture_field(&mut self, backend: i64) -> Result<(), ToolError> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Element {
            backend_node_id: i64,
            node_name: String,
            attributes: Vec<String>,
        }
        let mut reply = self
            .target
            .call(
                "DOM.describeNode",
                json!({"backendNodeId": backend, "depth": 0}),
            )
            .await?;
        let node = reply
            .get_mut("node")
            .map(Value::take)
            .ok_or(ToolError::ScreenshotChanged)?;
        let node: Element =
            serde_json::from_value(node).map_err(|_| ToolError::ScreenshotChanged)?;
        if node.backend_node_id != backend
            || node.node_name.is_empty()
            || !node.attributes.len().is_multiple_of(2)
        {
            return Err(ToolError::ScreenshotChanged);
        }
        if sensitive_reason(&node.node_name, &node.attributes).is_some() {
            return Err(ToolError::ProtectedScreenshot);
        }
        Ok(())
    }

    async fn check_capture(
        &mut self,
        policy: &SitePolicy,
        url: &str,
        document: (u64, i32),
        field: Option<(i64, u64)>,
    ) -> Result<(), ToolError> {
        self.guard(policy).await?;
        // The history query itself can yield while the target receives another event.
        self.pump().await?;
        if self.url != url
            || self.document_revision != document.0
            || self.current_entry != Some(document.1)
            || document.0 == u64::MAX
        {
            return Err(ToolError::ScreenshotChanged);
        }
        if let Some((backend, revision)) = field {
            self.check_capture_field(backend).await?;
            self.pump().await?;
            if self.document_revision != document.0
                || self.field_revision != revision
                || revision == u64::MAX
            {
                return Err(ToolError::ScreenshotChanged);
            }
        }
        Ok(())
    }

    async fn capture_area(
        &mut self,
        policy: &SitePolicy,
        url: &str,
        document: (u64, i32),
        field: Option<(i64, u64)>,
        mask: &navak_redact::Redactor,
        observed: &description::Observed,
    ) -> Result<CaptureArea, ToolError> {
        self.check_capture(policy, url, document, field).await?;
        let paint_revision = self.paint_revision;
        let field_revision = self.field_revision;
        let mut metrics = self.target.call("Page.getLayoutMetrics", json!({})).await?;
        let viewport: CaptureViewport = serde_json::from_value(
            metrics
                .get_mut("cssVisualViewport")
                .map(Value::take)
                .ok_or(ToolError::ScreenshotChanged)?,
        )
        .map_err(|_| ToolError::ScreenshotChanged)?;
        if viewport.client_width <= 0.0 || viewport.client_height <= 0.0 {
            return Err(ToolError::ScreenshotChanged);
        }
        let (border, clip) = if let Some((backend, _)) = field {
            let mut model = self
                .target
                .call("DOM.getBoxModel", json!({"backendNodeId":backend}))
                .await?;
            let border = model
                .get_mut("model")
                .and_then(|m| m.get_mut("border"))
                .ok_or(ToolError::ScreenshotChanged)?;
            let mut rect = crate::picker::quad_rect(border).ok_or(ToolError::ScreenshotChanged)?;
            let points = serde_json::from_value::<[f64; 8]>(border.take())
                .map_err(|_| ToolError::ScreenshotChanged)?;
            rect.x += viewport.page_x;
            rect.y += viewport.page_y;
            (Some(points), rect)
        } else {
            (
                None,
                Rect {
                    x: viewport.page_x,
                    y: viewport.page_y,
                    width: viewport.client_width,
                    height: viewport.client_height,
                },
            )
        };
        if clip.width <= 0.0
            || clip.height <= 0.0
            || ![clip.x, clip.y, clip.width, clip.height]
                .into_iter()
                .all(f64::is_finite)
        {
            return Err(ToolError::ScreenshotChanged);
        }
        self.check_capture(policy, url, document, field).await?;
        if self.field_revision == u64::MAX {
            return Err(ToolError::ScreenshotChanged);
        }
        let visible = Rect {
            x: viewport.page_x,
            y: viewport.page_y,
            width: viewport.client_width,
            height: viewport.client_height,
        };
        let clip = privacy::intersect(clip, visible).ok_or(ToolError::UnverifiableScreenshot)?;
        if viewport.scale != Some(1.0)
            || viewport.zoom != Some(1.0)
            || viewport.offset_x != Some(0.0)
            || viewport.offset_y != Some(0.0)
        {
            return Err(ToolError::UnverifiableScreenshot);
        }
        let tree = self.target.call("Page.getFrameTree", json!({})).await?;
        let frames = description::frames(&tree, url)?;
        let snapshot = self
            .target
            .call(
                "DOMSnapshot.captureSnapshot",
                json!({"computedStyles":privacy::STYLES,"includeDOMRects":true}),
            )
            .await?;
        let plan = privacy::PixelPlan::read(snapshot, mask, url, &frames, visible, clip, observed)?;
        self.check_capture(policy, url, document, field).await?;
        if self.field_revision != field_revision
            || self.paint_revision != paint_revision
            || paint_revision == u64::MAX
        {
            return Err(ToolError::ScreenshotChanged);
        }
        Ok(CaptureArea {
            documents: frames.documents,
            field_revision,
            paint_revision,
            plan,
            viewport,
            border,
            clip,
        })
    }

    /// `browser_screenshot`: release a JPEG only when document, selected field and
    /// geometry still match at both samples. Covered pixels are replaced in a
    /// lossless capture before JPEG encoding. Unsupported layouts return an error.
    pub async fn screenshot(
        &mut self,
        policy: &SitePolicy,
        r: Option<&str>,
        max_width: Option<f64>,
    ) -> Result<ToolOutput, ToolError> {
        let live = self
            .masks
            .as_ref()
            .ok_or(ToolError::ScreenshotChanged)?
            .clone();
        let masks = live.known().clone();
        let generation = masks.generation();
        let redactor = live.get();
        let url = self.guard(policy).await?;
        if !self.capture_events {
            // Other tools tolerate missing domains. A capture needs both sources of
            // invalidation, and refs issued before they were enabled cannot be trusted.
            self.target.call("Page.enable", json!({})).await?;
            self.target.call("DOM.enable", json!({})).await?;
            self.capture_events = true;
            self.ref_document = None;
        }
        let observed = description::observed(
            &self
                .target
                .call("DOM.getDocument", json!({"depth":-1,"pierce":true}))
                .await?,
            &url,
        )?;
        self.pump().await?;
        let document = (
            self.document_revision,
            self.current_entry.ok_or(ToolError::ScreenshotChanged)?,
        );
        let field = if let Some(r) = r {
            let backend = self.resolve(r)?;
            if self.ref_document != Some(document) {
                return Err(ToolError::StaleRef(r.to_owned()));
            }
            self.check_capture_field(backend).await?;
            self.target
                .call(
                    "DOM.scrollIntoViewIfNeeded",
                    json!({"backendNodeId": backend}),
                )
                .await?;
            Some((backend, self.field_revision))
        } else {
            None
        };
        if max_width.is_some_and(|v| !v.is_finite()) {
            return Err(ToolError::UnverifiableScreenshot);
        }
        let max_w = max_width
            .unwrap_or(DEFAULT_SCREENSHOT_WIDTH)
            .clamp(64.0, 4096.0);
        let mut selected = None;
        for (quality, reduction) in [(70, 1.0), (40, 0.5)] {
            let area = self
                .capture_area(policy, &url, document, field, &redactor, &observed)
                .await?;
            if masks.generation() != generation
                || selected.as_ref().is_some_and(|original| original != &area)
            {
                return Err(ToolError::ScreenshotChanged);
            }
            let Rect {
                x,
                y,
                width,
                height,
            } = area.clip;
            let output_base = (max_w / width).min(1.0);
            let source_base = if field.is_some() && !area.plan.boxes.is_empty() {
                pixels::selection_source_scale(area.clip, output_base)
            } else {
                output_base
            };
            let scale = source_base * reduction;
            // One lossless source for both ordinary and covered frames. Encode exactly
            // once and return only our bounded JPEG, including when the plan is empty.
            let params = json!({"format":"png","captureBeyondViewport":false,"clip":{"x":x,"y":y,"width":width,"height":height,"scale":scale}});
            let shot = self.target.call("Page.captureScreenshot", params).await?;
            if self
                .capture_area(policy, &url, document, field, &redactor, &observed)
                .await?
                != area
            {
                return Err(ToolError::ScreenshotChanged);
            }
            let raw = shot["data"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(ToolError::ScreenshotChanged)?;
            if masks.generation() != generation {
                return Err(ToolError::ScreenshotChanged);
            }
            let data = pixels::paint(
                raw,
                area.clip,
                scale,
                output_base / source_base,
                quality,
                &area.plan,
            )?;
            if let Some(data) = data {
                self.check_capture(policy, &url, document, field).await?;
                if self.field_revision != area.field_revision
                    || self.paint_revision != area.paint_revision
                {
                    return Err(ToolError::ScreenshotChanged);
                }
                let image = ToolOutput::Image {
                    mime: "image/jpeg".into(),
                    data,
                };
                return masks
                    .at_generation(generation, |_| image)
                    .ok_or(ToolError::ScreenshotChanged);
            }
            selected = Some(area);
        }
        Err(ToolError::InvalidArgs(
            "the screenshot is too large even scaled down; pick an element".into(),
        ))
    }
}

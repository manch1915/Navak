use std::sync::mpsc::channel;
use std::time::Instant;

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Controller3,
};
use windows::core::{HSTRING, Interface};

use super::{Refused, wait, wire::Preset};
use crate::{cdp_allowlist::Caller, cdp_method};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Metrics {
    width: u32,
    height: u32,
    scale: f64,
    raster: f64,
}

impl Metrics {
    fn fit(preset: Preset, rect: [i32; 4], pixels_per_dip: f64) -> Option<Self> {
        let (width, height) = preset.dimensions()?;
        // Chromium rounds the emulated layout width to an integer device pixel
        // before evaluating CSS media queries. Give that width an exact raster
        // without reducing pixel density, and keep the original physical fit.
        let raster = (f64::from(width) * pixels_per_dip).ceil() / f64::from(width);
        let pixels_per_css = (f64::from(rect[2].max(1)) / f64::from(width))
            .min(f64::from(rect[3].max(1)) / f64::from(height))
            .min(pixels_per_dip);
        Some(Self {
            width,
            height,
            scale: pixels_per_css / raster,
            raster,
        })
    }
}

enum Setting {
    Metrics(Option<Metrics>),
    Touch(bool),
}

impl Setting {
    fn parameters(self) -> (&'static str, Value) {
        match self {
            Self::Metrics(Some(m)) => (
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": m.width, "height": m.height, "deviceScaleFactor": 1,
                    "mobile": true, "scale": m.scale,
                }),
            ),
            Self::Metrics(None) => ("Emulation.clearDeviceMetricsOverride", json!({})),
            Self::Touch(enabled) => (
                "Emulation.setTouchEmulationEnabled",
                json!({"enabled": enabled}),
            ),
        }
    }

    fn apply(
        self,
        view: &ICoreWebView2,
        deadline: Instant,
        poll: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let (method, params) = self.parameters();
        let method = cdp_method::checked(Caller::Agent, method)?;
        let (tx, rx) = channel();
        let completed =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, json| {
                let empty_result = serde_json::from_str::<Value>(&json)
                    .is_ok_and(|v| v.as_object().is_some_and(|o| o.is_empty()));
                let _ = tx.send(result.is_ok() && empty_result);
                Ok(())
            }));
        // SAFETY: the STA owns the live view. Only the three settings above can reach it.
        unsafe {
            view.CallDevToolsProtocolMethod(
                &method,
                &HSTRING::from(params.to_string()),
                &completed,
            )?
        };
        ensure!(wait(&rx, deadline, poll)?, Refused("viewport"));
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Viewport {
    preset: Preset,
    applied: Option<Metrics>,
    incomplete: bool,
    // Present only while this controller carries our fractional-DPI adjustment.
    raster_override: Option<RasterOverride>,
}

#[derive(Clone, Copy)]
struct RasterOverride {
    source: f64,
    applied: f64,
}

impl Viewport {
    pub(super) fn matches(&self, preset: Preset) -> bool {
        !self.incomplete && self.preset == preset
    }

    fn metrics(
        &mut self,
        controller: &ICoreWebView2Controller,
        preset: Preset,
        rect: [i32; 4],
    ) -> Result<Option<Metrics>> {
        if preset == Preset::Responsive && self.raster_override.is_none() {
            return Ok(None);
        }
        let mut density = 0.0;
        let api = controller.cast::<ICoreWebView2Controller3>()?;
        // SAFETY: these operations affect this controller on its owning STA.
        unsafe { api.RasterizationScale(&mut density)? };
        ensure!(density.is_finite() && density > 0.0, Refused("viewport"));
        // Monitor and accessibility scale detection stays enabled. A change
        // supplied by WebView2 takes precedence over the previous source.
        let source = self
            .raster_override
            .filter(|r| r.applied == density)
            .map_or(density, |r| r.source);
        let next = Metrics::fit(preset, rect, source);
        let raster = next.map_or(source, |m| m.raster);
        if raster != density {
            unsafe {
                api.SetRasterizationScale(raster)?;
            }
        }
        self.raster_override = (raster != source).then_some(RasterOverride {
            source,
            applied: raster,
        });
        Ok(next)
    }

    pub(super) fn select(
        &mut self,
        preset: Preset,
        controller: &ICoreWebView2Controller,
        view: &ICoreWebView2,
        rect: [i32; 4],
        deadline: Instant,
        mut poll: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        // A failed touch command may follow a successful metrics command.
        // Retry both before the hidden controller can become active again.
        self.incomplete = true;
        let metrics = self.metrics(controller, preset, rect)?;
        Setting::Metrics(metrics).apply(view, deadline, &mut poll)?;
        Setting::Touch(metrics.is_some()).apply(view, deadline, &mut poll)?;
        self.preset = preset;
        self.applied = metrics;
        self.incomplete = false;
        Ok(())
    }

    pub(super) fn refit(
        &mut self,
        controller: &ICoreWebView2Controller,
        view: &ICoreWebView2,
        rect: [i32; 4],
        deadline: Instant,
        mut poll: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        if self.incomplete {
            return self.select(self.preset, controller, view, rect, deadline, poll);
        }
        let next = self.metrics(controller, self.preset, rect)?;
        if next != self.applied {
            self.incomplete = true;
            Setting::Metrics(next).apply(view, deadline, &mut poll)?;
            self.applied = next;
            self.incomplete = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_screens_fit_both_physical_panel_dimensions_at_monitor_density() {
        for (preset, width, height) in [(Preset::Phone, 375, 812), (Preset::Tablet, 768, 1024)] {
            for (w, h, dpi) in [
                (270, 900, 1.25),
                (546, 800, 1.5),
                (875, 720, 1.75),
                (1400, 220, 2.0),
                (2000, 2000, 1.0),
            ] {
                let metrics = Metrics::fit(preset, [15, 40, w, h], dpi).unwrap();
                assert_eq!((metrics.width, metrics.height), (width, height));
                assert!(metrics.scale > 0.0 && metrics.scale <= 1.0);
                let physical_width = f64::from(width) * metrics.scale * metrics.raster;
                let physical_height = f64::from(height) * metrics.scale * metrics.raster;
                assert!(physical_width <= f64::from(w) + 0.00001);
                assert!(physical_height <= f64::from(h) + 0.00001);
                let original = (f64::from(w) / f64::from(width))
                    .min(f64::from(h) / f64::from(height))
                    .min(dpi);
                assert!((physical_width - f64::from(width) * original).abs() < 0.00001);
                assert!(metrics.raster >= dpi && (metrics.raster - dpi) * f64::from(width) < 1.0);
                assert!(
                    (f64::from(width) * metrics.raster - (f64::from(width) * dpi).ceil()).abs()
                        < 0.00001
                );
            }
        }
        assert_eq!(
            Metrics::fit(Preset::Responsive, [0, 0, 300, 300], 1.0),
            None
        );
    }
}

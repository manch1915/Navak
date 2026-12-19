//! Screenshot downscaling and coordinate conversion between screenshot pixels, physical pixels,
//! logical (DPI-scaled) pixels and the `0..=65535` range absolute mouse input uses.
//!
//! The service runs per-monitor DPI aware (v2), so window rectangles and captured frames are in physical
//! pixels; the agent only ever sees screenshot pixels.

use crate::error::DesktopError;
use crate::tree::Rect;

use navak_core::config::DesktopConfig;
pub use navak_core::config::desktop::{
    DEFAULT_LONG_EDGE, DEFAULT_MAX_PIXELS, MAX_LONG_EDGE, MAX_PIXELS_CEILING, MIN_LONG_EDGE,
};

/// Side of the square one image token covers.
pub const TOKEN_TILE: u32 = 28;

/// Size limits for screenshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScaleLimits {
    long_edge: u32,
    max_pixels: u64,
}

impl Default for ScaleLimits {
    fn default() -> Self {
        Self::from(&DesktopConfig::default())
    }
}

impl From<&DesktopConfig> for ScaleLimits {
    fn from(settings: &DesktopConfig) -> Self {
        Self {
            long_edge: settings.long_edge(),
            max_pixels: settings.max_pixels(),
        }
    }
}

impl From<DesktopConfig> for ScaleLimits {
    fn from(settings: DesktopConfig) -> Self {
        Self::from(&settings)
    }
}

impl ScaleLimits {
    /// Limits from settings; values outside the supported range are refused.
    pub fn new(long_edge: u32, max_pixels: u64) -> Result<Self, DesktopError> {
        DesktopConfig::new(long_edge, max_pixels)
            .map(Self::from)
            .map_err(DesktopError::InvalidArgument)
    }

    /// Longest side.
    pub fn long_edge(&self) -> u32 {
        self.long_edge
    }

    /// Pixel budget.
    pub fn max_pixels(&self) -> u64 {
        self.max_pixels
    }
}

/// Factor in `(0, 1]` that fits a `width × height` frame into the limits; never enlarges.
pub fn scale_factor(width: u32, height: u32, limits: ScaleLimits) -> f64 {
    if width == 0 || height == 0 {
        return 1.0;
    }
    let long = f64::from(width.max(height));
    let area = f64::from(width) * f64::from(height);
    let by_edge = f64::from(limits.long_edge()) / long;
    let by_area = (limits.max_pixels() as f64 / area).sqrt();
    1.0_f64.min(by_edge).min(by_area)
}

/// Image tokens a picture of this size costs (`⌈w/28⌉ × ⌈h/28⌉`).
pub fn estimated_tokens(width: u32, height: u32) -> u64 {
    u64::from(width.div_ceil(TOKEN_TILE)) * u64::from(height.div_ceil(TOKEN_TILE))
}

/// Where a screenshot came from and how it was scaled; converts the agent's points back to the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenshotGeometry {
    /// Captured area in physical virtual-desktop pixels (the window's content rectangle).
    pub source: Rect,
    /// Factor applied to the source.
    pub scale: f64,
    /// Width of the image sent to the agent.
    pub image_width: u32,
    /// Height of the image sent to the agent.
    pub image_height: u32,
}

impl ScreenshotGeometry {
    /// Geometry for a capture of `source` (its size is the frame's content size, not the pool size).
    pub fn new(source: Rect, limits: ScaleLimits) -> Result<Self, DesktopError> {
        if source.is_empty() {
            return Err(DesktopError::InvalidArgument("empty capture area".into()));
        }
        let (w, h) = (source.width as u32, source.height as u32);
        let scale = scale_factor(w, h, limits);
        // The epsilon keeps 1920 × (1280 / 1920) from flooring to 1279.
        let fit = |side: u32| ((f64::from(side) * scale + 1e-9).floor() as u32).clamp(1, side);
        Ok(Self {
            source,
            scale,
            image_width: fit(w),
            image_height: fit(h),
        })
    }

    /// Tokens the scaled image costs.
    pub fn tokens(&self) -> u64 {
        estimated_tokens(self.image_width, self.image_height)
    }

    /// Screenshot pixel to the physical pixel whose centre it covers.
    pub fn to_physical(&self, x: i64, y: i64) -> Result<(i32, i32), DesktopError> {
        if x < 0 || y < 0 || x >= i64::from(self.image_width) || y >= i64::from(self.image_height) {
            return Err(DesktopError::PointOutsideImage { x, y });
        }
        let map = |v: i64, side: i32| {
            let p = ((v as f64 + 0.5) / self.scale).floor() as i64;
            p.clamp(0, i64::from(side) - 1) as i32
        };
        Ok((
            self.source.x + map(x, self.source.width),
            self.source.y + map(y, self.source.height),
        ))
    }

    /// Physical pixel to the screenshot pixel that shows it; `None` when it lies outside the capture.
    pub fn to_image(&self, px: i32, py: i32) -> Option<(u32, u32)> {
        if !self.source.contains(px, py) {
            return None;
        }
        let map = |offset: i64, side: u32| {
            let v = ((offset as f64 + 0.5) * self.scale).floor() as i64;
            v.clamp(0, i64::from(side) - 1) as u32
        };
        Some((
            map(i64::from(px) - i64::from(self.source.x), self.image_width),
            map(i64::from(py) - i64::from(self.source.y), self.image_height),
        ))
    }
}

/// Dots per inch at 100 % scaling.
pub const BASE_DPI: u32 = 96;

/// Logical (DPI-independent) length to physical pixels on a monitor with this DPI.
pub fn logical_to_physical(value: i32, dpi: u32) -> i32 {
    ((f64::from(value) * f64::from(dpi) / f64::from(BASE_DPI)).round()) as i32
}

/// Physical pixels to a logical length on a monitor with this DPI.
pub fn physical_to_logical(value: i32, dpi: u32) -> i32 {
    if dpi == 0 {
        return value;
    }
    ((f64::from(value) * f64::from(BASE_DPI) / f64::from(dpi)).round()) as i32
}

/// Physical point to the `0..=65535` pair absolute input uses across the whole virtual desktop.
///
/// The virtual desktop spans every monitor and can start at negative coordinates when a monitor sits
/// left of or above the primary one.
pub fn to_absolute_input(
    px: i32,
    py: i32,
    virtual_desktop: Rect,
) -> Result<(u16, u16), DesktopError> {
    if !virtual_desktop.contains(px, py) {
        return Err(DesktopError::InvalidArgument(format!(
            "point ({px}, {py}) is outside the virtual desktop"
        )));
    }
    let norm = |offset: i64, side: i32| -> u16 {
        if side <= 1 {
            return 0;
        }
        let v = (offset as f64 * 65535.0 / f64::from(side - 1)).round();
        v.clamp(0.0, 65535.0) as u16
    };
    Ok((
        norm(
            i64::from(px) - i64::from(virtual_desktop.x),
            virtual_desktop.width,
        ),
        norm(
            i64::from(py) - i64::from(virtual_desktop.y),
            virtual_desktop.height,
        ),
    ))
}

/// The physical point an absolute input pair lands on; inverse of [`to_absolute_input`].
pub fn from_absolute_input(nx: u16, ny: u16, virtual_desktop: Rect) -> (i32, i32) {
    let back = |n: u16, origin: i32, side: i32| {
        if side <= 1 {
            return origin;
        }
        origin + (f64::from(n) * f64::from(side - 1) / 65535.0).round() as i32
    };
    (
        back(nx, virtual_desktop.x, virtual_desktop.width),
        back(ny, virtual_desktop.y, virtual_desktop.height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn small_frames_are_never_enlarged() {
        let g = ScreenshotGeometry::new(rect(0, 0, 800, 600), ScaleLimits::default()).unwrap();
        assert_eq!(g.scale, 1.0);
        assert_eq!((g.image_width, g.image_height), (800, 600));
    }

    #[test]
    fn frames_fit_the_long_edge_and_the_pixel_budget() {
        let limits = ScaleLimits::default();
        // (frame, expected image size)
        let table = [
            ((1920, 1080), (1280, 720)),
            ((3840, 2160), (1280, 720)),
            ((2560, 1600), (1280, 800)),
            ((1080, 1920), (720, 1280)),
            // Square: the pixel budget wins over the long edge (1072² ≈ 1.15 Mpx).
            ((2000, 2000), (1072, 1072)),
        ];
        for ((w, h), expected) in table {
            let g = ScreenshotGeometry::new(rect(0, 0, w, h), limits).unwrap();
            assert_eq!((g.image_width, g.image_height), expected, "{w}x{h}");
            assert!(g.image_width.max(g.image_height) <= limits.long_edge());
            assert!(u64::from(g.image_width) * u64::from(g.image_height) <= limits.max_pixels());
        }
    }

    #[test]
    fn token_cost_stays_under_the_ceiling() {
        assert_eq!(estimated_tokens(28, 28), 1);
        assert_eq!(estimated_tokens(29, 28), 2);
        assert_eq!(estimated_tokens(1280, 720), 46 * 26);
        let big = ScaleLimits::new(MAX_LONG_EDGE, MAX_PIXELS_CEILING).unwrap();
        for (w, h) in [(7680, 4320), (5120, 1440), (3840, 2160), (2000, 8000)] {
            let g = ScreenshotGeometry::new(rect(0, 0, w, h), ScaleLimits::default()).unwrap();
            assert!(g.tokens() <= 1_600, "default {w}x{h}: {}", g.tokens());
            let g = ScreenshotGeometry::new(rect(0, 0, w, h), big).unwrap();
            assert!(g.tokens() <= 4_784, "large {w}x{h}: {}", g.tokens());
        }
    }

    #[test]
    fn limits_outside_the_supported_range_are_refused() {
        assert!(ScaleLimits::new(MAX_LONG_EDGE + 1, DEFAULT_MAX_PIXELS).is_err());
        assert!(ScaleLimits::new(MIN_LONG_EDGE - 1, DEFAULT_MAX_PIXELS).is_err());
        assert!(ScaleLimits::new(1280, MAX_PIXELS_CEILING + 1).is_err());
        assert!(ScaleLimits::new(1280, 10).is_err());
        assert!(ScaleLimits::new(2576, 3_750_000).is_ok());
        assert!(ScreenshotGeometry::new(rect(0, 0, 0, 10), ScaleLimits::default()).is_err());
    }

    #[test]
    fn screenshot_points_round_trip_through_physical_pixels() {
        // Second monitor left of and above the primary: negative origin.
        for source in [
            rect(0, 0, 1920, 1080),
            rect(-2560, -300, 2560, 1440),
            rect(100, 50, 3001, 1999),
        ] {
            let g = ScreenshotGeometry::new(source, ScaleLimits::default()).unwrap();
            for x in (0..g.image_width).step_by(37).chain([g.image_width - 1]) {
                for y in (0..g.image_height).step_by(41).chain([g.image_height - 1]) {
                    let (px, py) = g.to_physical(i64::from(x), i64::from(y)).unwrap();
                    assert!(source.contains(px, py));
                    assert_eq!(g.to_image(px, py), Some((x, y)), "{source:?} ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn corners_map_to_window_corners() {
        let g =
            ScreenshotGeometry::new(rect(-1920, 0, 1920, 1080), ScaleLimits::default()).unwrap();
        assert_eq!(g.scale, 1280.0 / 1920.0);
        assert_eq!(g.to_physical(0, 0).unwrap(), (-1920, 0));
        assert_eq!(g.to_physical(1279, 719).unwrap(), (-1, 1079));
        assert_eq!(g.to_physical(640, 360).unwrap(), (-1920 + 960, 540));
    }

    #[test]
    fn points_outside_the_image_are_refused() {
        let g = ScreenshotGeometry::new(rect(0, 0, 1920, 1080), ScaleLimits::default()).unwrap();
        for (x, y) in [(-1, 0), (0, -1), (1280, 0), (0, 720), (i64::MAX, 0)] {
            assert_eq!(
                g.to_physical(x, y),
                Err(DesktopError::PointOutsideImage { x, y })
            );
        }
        assert_eq!(g.to_image(1920, 0), None);
        assert_eq!(g.to_image(-1, 0), None);
    }

    #[test]
    fn dpi_conversion_at_common_scales() {
        // (dpi, logical, physical)
        let table = [
            (96, 100, 100),
            (120, 100, 125),
            (144, 100, 150),
            (192, 100, 200),
            (120, -800, -1000),
        ];
        for (dpi, logical, physical) in table {
            assert_eq!(logical_to_physical(logical, dpi), physical, "dpi {dpi}");
            assert_eq!(physical_to_logical(physical, dpi), logical, "dpi {dpi}");
        }
        // A window at 125 %: a 1280-wide logical window is 1600 physical, and the screenshot maths
        // works on the physical size.
        let width = logical_to_physical(1280, 120);
        let g = ScreenshotGeometry::new(
            rect(0, 0, width, logical_to_physical(720, 120)),
            ScaleLimits::default(),
        )
        .unwrap();
        assert_eq!((g.image_width, g.image_height), (1280, 720));
        assert_eq!(g.to_physical(1279, 719).unwrap(), (1599, 899));
    }

    #[test]
    fn absolute_input_covers_the_virtual_desktop_with_negative_origin() {
        // Primary 1920×1080 at 0,0 and a 1920×1080 monitor to its left.
        let vd = rect(-1920, 0, 3840, 1080);
        assert_eq!(to_absolute_input(-1920, 0, vd).unwrap(), (0, 0));
        assert_eq!(to_absolute_input(1919, 1079, vd).unwrap(), (65535, 65535));
        let (nx, _) = to_absolute_input(0, 0, vd).unwrap();
        assert!((32700..32800).contains(&nx), "{nx}");
        for (px, py) in [(-1920, 0), (-1, 500), (0, 0), (1234, 777), (1919, 1079)] {
            let (nx, ny) = to_absolute_input(px, py, vd).unwrap();
            assert_eq!(from_absolute_input(nx, ny, vd), (px, py));
        }
        assert!(to_absolute_input(1920, 0, vd).is_err());
        assert!(to_absolute_input(-1921, 0, vd).is_err());
    }

    #[test]
    fn full_chain_from_screenshot_to_input_on_a_150_percent_monitor() {
        // Monitor at 150 % above the primary; window 1000×700 logical = 1500×1050 physical.
        let vd = rect(0, -1620, 2880, 2700);
        let window = rect(
            200,
            -1500,
            logical_to_physical(1000, 144),
            logical_to_physical(700, 144),
        );
        let g = ScreenshotGeometry::new(window, ScaleLimits::default()).unwrap();
        let (px, py) = g.to_physical(0, 0).unwrap();
        assert_eq!((px, py), (200, -1500));
        let (nx, ny) = to_absolute_input(px, py, vd).unwrap();
        assert_eq!(from_absolute_input(nx, ny, vd), (px, py));
    }
}

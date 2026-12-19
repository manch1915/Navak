//! Physical coordinates shared by the desktop capture model and native adapters.

/// Largest accepted backing surface, including row padding. Fits an 8K UHD BGRA8 frame.
pub const MAX_SURFACE_BYTES: usize = 128 * 1024 * 1024;

/// Rectangle in physical screen pixels (left, top, width, height).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    /// Left edge, may be negative on a monitor left of the primary one.
    pub x: i32,
    /// Top edge, may be negative on a monitor above the primary one.
    pub y: i32,
    /// Width in pixels.
    pub width: i32,
    /// Height in pixels.
    pub height: i32,
}

impl Rect {
    /// Builds a rectangle from its edges; a reversed pair gives zero size.
    pub fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            x: left,
            y: top,
            width: right.saturating_sub(left).max(0),
            height: bottom.saturating_sub(top).max(0),
        }
    }

    /// Whether the point lies inside; the right and bottom edges are exclusive.
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x
            && py >= self.y
            && i64::from(px) < i64::from(self.x) + i64::from(self.width)
            && i64::from(py) < i64::from(self.y) + i64::from(self.height)
    }

    /// Whether the rectangle covers no pixels.
    pub fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }
}

//! PNG export of caller-supplied, top-down BGRA8 pixels.

use std::io::Write;
use std::ops::Range;

use crate::DesktopError;
use crate::ports::Frame;
use crate::scale::{ScaleLimits, ScreenshotGeometry};
use crate::tree::Rect;

pub use navak_core::desktop::geometry::MAX_SURFACE_BYTES;

/// Borrowed pixels from a single surface. Its content starts at the top-left.
pub struct BgraSurface<'a> {
    /// Allocated width in pixels, including unused columns.
    pub width: i32,
    /// Allocated height in pixels, including unused rows.
    pub height: i32,
    /// Bytes between consecutive row starts, including any alignment padding.
    pub stride: usize,
    /// Exactly `height * stride` bytes, in B, G, R, straight-alpha order.
    pub bytes: &'a [u8],
}

impl BgraSurface<'_> {
    /// Exports the top-left `content.width × content.height` pixels. The origin in
    /// `content` identifies the physical position of those pixels in the returned geometry.
    /// Each output sample preserves the four channels of its nearest source pixel.
    ///
    /// Invalid dimensions, pitch, byte length or coordinates are rejected before writing.
    /// If the destination fails, it may contain a partial PNG.
    pub fn write_png(
        &self,
        content: Rect,
        limits: impl Into<ScaleLimits>,
        output: impl Write,
    ) -> Result<ScreenshotGeometry, DesktopError> {
        self.write_masked_png(content, limits, &[], output)
    }

    /// Exports PNG with opaque black in place of every sample taken from a mask.
    /// Masks are rectangles in the physical coordinate system of `content`. Every
    /// rectangle must have positive dimensions and representable first and last pixels,
    /// including rectangles outside the frame. Invalid geometry writes nothing.
    pub fn write_masked_png(
        &self,
        content: Rect,
        limits: impl Into<ScaleLimits>,
        masks: &[Rect],
        output: impl Write,
    ) -> Result<ScreenshotGeometry, DesktopError> {
        self.validate(content)?;
        let geometry = ScreenshotGeometry::new(content, limits.into())?;
        // Both the mask and the sampler use the very same physical pixel centres.
        let columns = (0..geometry.image_width)
            .map(|x| geometry.to_physical(i64::from(x), 0).map(|(px, _)| px))
            .collect::<Result<Vec<_>, _>>()?;
        let rows = (0..geometry.image_height)
            .map(|y| geometry.to_physical(0, i64::from(y)).map(|(_, py)| py))
            .collect::<Result<Vec<_>, _>>()?;
        let events = mask_events(masks, &columns, &rows)?;
        let mut edges = if events.is_empty() {
            Vec::new()
        } else {
            vec![0_isize; columns.len() + 1]
        };
        let mut events = events.into_iter().peekable();
        let mut encoder = png::Encoder::new(output, geometry.image_width, geometry.image_height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut png = encoder.write_header().map_err(png_error)?;
        let mut stream = png.stream_writer().map_err(png_error)?;

        let mut rgba = vec![[0; 4]; columns.len()];
        for (y, py) in rows.into_iter().enumerate() {
            let start = (py - content.y) as usize * self.stride;
            let (row, _) = self.bytes[start..start + content.width as usize * 4].as_chunks::<4>();
            for (&px, dst) in columns.iter().zip(&mut rgba) {
                let [b, g, r, a] = row[(px - content.x) as usize];
                *dst = [r, g, b, a];
            }
            // The prefix sum is the number of active rectangles covering each column.
            while let Some(event) = events.next_if(|e| e.y == y) {
                edges[event.columns.start] += event.delta;
                edges[event.columns.end] -= event.delta;
            }
            let mut depth = 0;
            for (pixel, delta) in rgba.iter_mut().zip(&edges) {
                depth += delta;
                if depth > 0 {
                    *pixel = [0, 0, 0, 255];
                }
            }
            stream.write_all(rgba.as_flattened()).map_err(png_error)?;
        }
        stream.finish().map_err(png_error)?;
        png.finish().map_err(png_error)?;
        Ok(geometry)
    }

    fn validate(&self, content: Rect) -> Result<(), DesktopError> {
        if content.is_empty() || content.width > self.width || content.height > self.height {
            return Err(DesktopError::InvalidArgument(
                "content size must be positive and fit inside the surface".into(),
            ));
        }
        if content.x.checked_add(content.width - 1).is_none()
            || content.y.checked_add(content.height - 1).is_none()
        {
            return Err(DesktopError::InvalidArgument(
                "content position overflows".into(),
            ));
        }
        if self.stride < packed_stride(self.width)? {
            return Err(DesktopError::InvalidArgument(
                "surface stride is too short".into(),
            ));
        }
        let size = self
            .stride
            .checked_mul(self.height as usize)
            .filter(|&bytes| bytes <= MAX_SURFACE_BYTES)
            .ok_or_else(|| {
                DesktopError::InvalidArgument("surface exceeds the byte limit".into())
            })?;
        if self.bytes.len() != size {
            return Err(DesktopError::InvalidArgument(
                "surface byte length does not match its stride and height".into(),
            ));
        }
        Ok(())
    }
}

impl Frame {
    /// Writes this tightly packed, straight-alpha BGRA8 frame as a size-limited PNG.
    pub fn write_png(
        &self,
        limits: impl Into<ScaleLimits>,
        output: impl Write,
    ) -> Result<ScreenshotGeometry, DesktopError> {
        self.write_masked_png(limits, &[], output)
    }

    /// Writes the frame with the supplied physical rectangles covered.
    /// See [`BgraSurface::write_masked_png`] for geometry and error semantics.
    pub fn write_masked_png(
        &self,
        limits: impl Into<ScaleLimits>,
        masks: &[Rect],
        output: impl Write,
    ) -> Result<ScreenshotGeometry, DesktopError> {
        BgraSurface {
            width: self.source.width,
            height: self.source.height,
            stride: packed_stride(self.source.width)?,
            bytes: &self.bgra,
        }
        .write_masked_png(self.source, limits, masks, output)
    }
}

struct MaskEvent {
    y: usize,
    columns: Range<usize>,
    delta: isize,
}

fn sampled_range(axis: &[i32], first: i32, length: i32) -> Result<Range<usize>, DesktopError> {
    if length <= 0 {
        return Err(DesktopError::InvalidArgument(
            "empty screenshot mask".into(),
        ));
    }
    let last = first.checked_add(length - 1).ok_or_else(|| {
        DesktopError::InvalidArgument("screenshot mask position overflows".into())
    })?;
    Ok(axis.partition_point(|&v| v < first)..axis.partition_point(|&v| v <= last))
}

fn mask_events(
    masks: &[Rect],
    columns: &[i32],
    rows: &[i32],
) -> Result<Vec<MaskEvent>, DesktopError> {
    let mut events = Vec::new();
    for mask in masks {
        let x = sampled_range(columns, mask.x, mask.width)?;
        let y = sampled_range(rows, mask.y, mask.height)?;
        if !x.is_empty() && !y.is_empty() {
            events.push(MaskEvent {
                y: y.start,
                columns: x.clone(),
                delta: 1,
            });
            events.push(MaskEvent {
                y: y.end,
                columns: x,
                delta: -1,
            });
        }
    }
    events.sort_unstable_by_key(|event| event.y);
    Ok(events)
}

fn packed_stride(width: i32) -> Result<usize, DesktopError> {
    usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or_else(|| DesktopError::InvalidArgument("invalid BGRA8 row width".into()))
}

fn png_error(error: impl std::fmt::Display) -> DesktopError {
    DesktopError::ImageEncoding(error.to_string())
}

//! Repair pixels from a bounded lossless capture; only the newly encoded JPEG may leave.
use super::privacy::PixelPlan;
use crate::{MAX_SCREENSHOT_BASE64, ToolError, picker::Rect};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader, Limits, codecs::jpeg::JpegEncoder};
use std::io::{Cursor, Write};

const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 12 * 1024 * 1024;
const MAX_CAPTURE_BASE64: usize = 32 * 1024 * 1024;
const MAX_DEVICE_FACTOR: f64 = 8.0;

struct Output {
    data: Vec<u8>,
    full: bool,
}
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > (MAX_SCREENSHOT_BASE64 / 4 * 3).saturating_sub(self.data.len()) {
            self.full = true;
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn bad() -> ToolError {
    ToolError::UnverifiableScreenshot
}
fn raster_within_limits(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_SIDE
        && height <= MAX_SIDE
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
}
fn reader(bytes: &[u8]) -> ImageReader<Cursor<&[u8]>> {
    let mut r = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    r.limits(limits);
    r
}
// Keep the normal native-pixel budget even at the largest device factor accepted
// below. Small selections can afford to cover the original before reducing it.
pub(super) fn selection_source_scale(clip: Rect, output: f64) -> f64 {
    let preferred = (2.0 * output).min(1.0);
    let width = (clip.width * preferred * MAX_DEVICE_FACTOR).ceil();
    let height = (clip.height * preferred * MAX_DEVICE_FACTOR).ceil();
    // Include a PNG filter byte per row when estimating the uncompressed RGBA
    // payload. The actual encoded length is checked again before decoding.
    let rgba_bytes = (width * 4.0 + 1.0) * height;
    if width <= f64::from(MAX_SIDE)
        && height <= f64::from(MAX_SIDE)
        && width * height <= MAX_PIXELS as f64
        && rgba_bytes <= (MAX_CAPTURE_BASE64 / 4 * 3) as f64
    {
        preferred
    } else {
        output
    }
}

pub(super) fn paint(
    data: &str,
    clip: Rect,
    scale: f64,
    output_ratio: f64,
    quality: u8,
    plan: &PixelPlan,
) -> Result<Option<String>, ToolError> {
    if data.len() > MAX_CAPTURE_BASE64 {
        return Ok(None);
    }
    let bytes = STANDARD.decode(data).map_err(|_| bad())?;
    let (width, height) = reader(&bytes).into_dimensions().map_err(|_| bad())?;
    if !raster_within_limits(width, height) {
        return Err(bad());
    }
    // A clip can have fractional CSS edges. Both raster axes must admit the same
    // scale (up to one rounded pixel); cover the whole interval, not the nearest pixel.
    let low = ((f64::from(width) - 1.0) / clip.width)
        .max((f64::from(height) - 1.0) / clip.height)
        .max(scale * 0.25);
    let high = ((f64::from(width) + 1.0) / clip.width)
        .min((f64::from(height) + 1.0) / clip.height)
        .min(scale * MAX_DEVICE_FACTOR);
    if !low.is_finite() || !high.is_finite() || low > high || low <= 0.0 {
        return Err(bad());
    }
    let mut rgba = reader(&bytes).decode().map_err(|_| bad())?.into_rgba8();
    // Union scanline intervals; a page with thousands of overlapping private elements
    // must not cause the full image to be repainted thousands of times.
    let mut bands = vec![Vec::<(u32, u32)>::new(); height as usize];
    let mut work = 0usize;
    let near = |v: f64, base: f64, max: u32| {
        (((v - base) * low).floor() - 1.0).clamp(0.0, f64::from(max)) as u32
    };
    let far = |v: f64, base: f64, max: u32| {
        (((v - base) * high).ceil() + 1.0).clamp(0.0, f64::from(max)) as u32
    };
    for b in &plan.boxes {
        let (x0, x1) = (near(b.x, clip.x, width), far(b.x + b.width, clip.x, width));
        let (y0, y1) = (
            near(b.y, clip.y, height),
            far(b.y + b.height, clip.y, height),
        );
        if x1 <= x0 || y1 <= y0 {
            return Err(bad());
        }
        work += usize::try_from(y1 - y0).map_err(|_| bad())?;
        if work > 256 * 1024 {
            return Err(bad());
        }
        for line in &mut bands[y0 as usize..y1 as usize] {
            line.push((x0, x1));
        }
    }
    let stride = width as usize * 4;
    for (line, intervals) in rgba.as_mut().chunks_exact_mut(stride).zip(&mut bands) {
        intervals.sort_unstable();
        let mut right = 0;
        for &(left, end) in intervals.iter() {
            let start = left.max(right);
            if end > start {
                for px in line[start as usize * 4..end as usize * 4]
                    .as_chunks_mut::<4>()
                    .0
                {
                    px.copy_from_slice(&[0, 0, 0, 255]);
                }
            }
            right = right.max(end);
        }
    }
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for px in rgba.as_raw().as_chunks::<4>().0 {
        let alpha = u16::from(px[3]);
        for c in &px[..3] {
            let composited = (u16::from(*c) * alpha + 255 * (255 - alpha) + 127) / 255;
            rgb.push(composited as u8);
        }
    }
    let (rgb, width, height) = if output_ratio < 1.0 {
        let smaller = |side: u32| {
            (f64::from(side) * output_ratio)
                .round()
                .clamp(1.0, f64::from(side)) as u32
        };
        let width_out = smaller(width);
        let height_out = smaller(height);
        let safe = image::RgbImage::from_raw(width, height, rgb).ok_or_else(bad)?;
        let resized = image::imageops::resize(
            &safe,
            width_out,
            height_out,
            image::imageops::FilterType::Triangle,
        );
        (resized.into_raw(), width_out, height_out)
    } else {
        (rgb, width, height)
    };
    let mut out = Output {
        data: Vec::new(),
        full: false,
    };
    let encoded = JpegEncoder::new_with_quality(&mut out, quality).encode(
        &rgb,
        width,
        height,
        image::ExtendedColorType::Rgb8,
    );
    if out.full {
        return Ok(None);
    }
    encoded.map_err(|_| bad())?;
    Ok(Some(STANDARD.encode(out.data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_native_raster_caps_still_apply_to_the_received_png() {
        assert!(raster_within_limits(8192, 1536));
        assert!(!raster_within_limits(8192, 1537));
        assert!(!raster_within_limits(8193, 1));
        assert!(!raster_within_limits(1, 8193));
        assert!(!raster_within_limits(0, 1));
    }

    #[test]
    fn a_larger_source_stays_inside_existing_raster_limits() {
        let scale = |width, height, requested| {
            selection_source_scale(
                Rect {
                    x: 0.0,
                    y: 0.0,
                    width,
                    height,
                },
                requested,
            )
        };
        assert_eq!(scale(480.0, 188.0, 0.5), 1.0);
        assert_eq!(scale(245.0, 58.0, 160.0 / 245.0), 1.0);
        assert_eq!(scale(1024.0, 30.0, 0.5), 1.0);
        assert_eq!(scale(1024.01, 30.0, 0.5), 0.5);
        assert_eq!(scale(512.0, 150.0, 0.5), 1.0);
        assert_eq!(scale(512.0, 195.0, 0.5), 0.5);
        assert_eq!(scale(2048.0, 2048.0, 0.15), 0.15);
        // The original request can already be above this worst-case estimate. In
        // that case take its original scale and apply the normal decoder limits.
        assert_eq!(scale(8192.0, 8192.0, 0.20), 0.20);
    }
}

//! A single PNG from this WebView's presented viewport.
mod stream;

use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use webview2_com::CapturePreviewCompletedHandler;

const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Size {
    width: u32,
    height: u32,
    raster_scale: f64,
}

impl Size {
    fn valid_dimensions(width: u32, height: u32) -> bool {
        (1..=1920).contains(&width)
            && (1..=1200).contains(&height)
            && u64::from(width) * u64::from(height) <= 2_304_000
    }

    fn matches_png(self, width: u32, height: u32) -> bool {
        // CapturePreview rounds its rasterized edges at fractional display scales.
        // The live controller bounds and scale are still checked throughout the capture.
        let tolerance = u32::from(self.raster_scale.fract() != 0.0);
        Self::valid_dimensions(width, height)
            && self.width.abs_diff(width) <= tolerance
            && self.height.abs_diff(height) <= tolerance
    }

    pub(super) fn controller(controller: &ICoreWebView2Controller) -> Option<Self> {
        let mut visible = BOOL::default();
        let mut bounds = RECT::default();
        let mut mode = COREWEBVIEW2_BOUNDS_MODE::default();
        let mut raster_scale = 0.0_f64;
        // SAFETY: only queries the live controller on its owning STA.
        unsafe {
            controller.IsVisible(&mut visible).ok()?;
            let controller3 = controller.cast::<ICoreWebView2Controller3>().ok()?;
            controller3.BoundsMode(&mut mode).ok()?;
            controller3.RasterizationScale(&mut raster_scale).ok()?;
            controller.Bounds(&mut bounds).ok()?;
        }
        if !visible.as_bool() || mode != COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS {
            return None;
        }
        let width = bounds.right.checked_sub(bounds.left)?.try_into().ok()?;
        let height = bounds.bottom.checked_sub(bounds.top)?.try_into().ok()?;
        (Self::valid_dimensions(width, height) && raster_scale.is_finite() && raster_scale > 0.0)
            .then_some(Self {
                width,
                height,
                raster_scale,
            })
    }
}

fn complete_png(bytes: &[u8], expected: Size) -> bool {
    if bytes.len() > MAX_BYTES || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let mut pos = 8;
    let mut data = false;
    while let Some(header) = bytes.get(pos..pos + 8) {
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let Some(end) = (pos + 12)
            .checked_add(len)
            .filter(|&end| end <= bytes.len())
        else {
            return false;
        };
        match &header[4..] {
            b"IHDR" if pos == 8 && len == 13 => {
                let payload = &bytes[pos + 8..end - 4];
                if !expected.matches_png(
                    u32::from_be_bytes(payload[..4].try_into().unwrap()),
                    u32::from_be_bytes(payload[4..8].try_into().unwrap()),
                ) {
                    return false;
                }
            }
            _ if pos == 8 => return false,
            b"IHDR" => return false,
            b"IDAT" => data |= len != 0,
            b"IEND" => {
                return data
                    && len == 0
                    && end == bytes.len()
                    && bytes.ends_with(&[0xae, 0x42, 0x60, 0x82]);
            }
            _ => {}
        }
        pos = end;
    }
    false
}

pub(super) fn png(
    view: &ICoreWebView2,
    size: Size,
    poll: impl FnMut() -> Result<()>,
) -> Result<String> {
    let (sink, stream) = stream::Sink::new();
    let (tx, rx) = channel();
    let complete = CapturePreviewCompletedHandler::create(Box::new(move |status| {
        let _ = tx.send(status.is_ok());
        Ok(())
    }));
    // SAFETY: the view and completion handler run on the owning STA. The
    // encoder owns its COM stream for the duration of the call.
    unsafe {
        view.CapturePreview(
            COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
            &stream,
            &complete,
        )
    }
    .map_err(|_| Refused("capture"))?;
    ensure!(
        wait(&rx, Instant::now() + Duration::from_secs(2), poll)?,
        Refused("capture")
    );
    let bytes = sink.take().ok_or(Refused("capture"))?;
    ensure!(complete_png(&bytes, size), Refused("capture"));
    Ok(STANDARD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capture_frame_rejects_size_overflow_truncation_and_trailing_bytes() {
        assert!(Size::valid_dimensions(1920, 1200));
        for (w, h) in [(0, 20), (1921, 1), (1, 1201), (u32::MAX, u32::MAX)] {
            assert!(!Size::valid_dimensions(w, h));
        }
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[1, 2, 3, 4, 5, 6])
                .unwrap();
        }
        let size = Size {
            width: 2,
            height: 1,
            raster_scale: 1.0,
        };
        assert!(complete_png(&bytes, size));
        assert!(!complete_png(&bytes, Size { width: 1, ..size }));
        let fractional = Size {
            width: 3,
            raster_scale: 1.25,
            ..size
        };
        assert!(complete_png(&bytes, fractional));
        assert!(!complete_png(
            &bytes,
            Size {
                width: 4,
                ..fractional
            }
        ));
        assert!(
            !Size {
                width: 1920,
                height: 1200,
                ..fractional
            }
            .matches_png(1921, 1200)
        );
        assert!(!complete_png(&bytes[..bytes.len() - 1], size));
        bytes.push(0);
        assert!(!complete_png(&bytes, size));
    }

    #[test]
    fn capture_frame_stream_rejects_growth_before_copy_and_retires_late_writes() {
        let (sink, stream) = stream::Sink::new();
        let mut written = 0;
        unsafe {
            stream.SetSize(MAX_BYTES as u64).unwrap();
            stream
                .Seek(
                    MAX_BYTES as i64,
                    windows::Win32::System::Com::STREAM_SEEK_SET,
                    None,
                )
                .unwrap();
            assert!(
                stream
                    .Write([3u8].as_ptr().cast(), 1, Some(&mut written))
                    .is_err()
            );
            assert_eq!(written, 0);
            assert!(sink.take().is_none());
            assert!(stream.SetSize(0).is_err());
            let (sink, late) = super::stream::Sink::new();
            drop(sink);
            assert!(late.Write([3u8].as_ptr().cast(), 1, None).is_err());
        }
    }
}

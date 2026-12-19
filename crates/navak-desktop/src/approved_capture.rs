//! Owner-approved masked capture. Only an owner-controlled render provider can certify
//! all sensitive regions of an exact frame. The production worker has one PNG encoder.
use crate::{
    ports::Frame,
    scale::{ScaleLimits, ScreenshotGeometry},
};
pub use navak_win::approved_capture::{ApprovedRender, CaptureBackend, CaptureError};
use navak_win::{approved_capture::request_window_png, pipe_peer::PeerProcess};
use std::{
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
};

/// Only the masked, encoded PNG can leave the native capture boundary.
pub struct ApprovedPng {
    /// Opaque masks have already been applied to these PNG bytes.
    pub png: Vec<u8>,
    /// Scale and physical coordinates of this PNG.
    pub geometry: ScreenshotGeometry,
    /// Which native source supplied the matching frame.
    pub backend: CaptureBackend,
}

/// Captures a window of the granted process on a per-monitor-v2 background thread.
/// The trusted provider rechecks the owner's grant and supplies its current render
/// revision, independently computed pixel digest and complete physical masks.
pub fn capture_approved_png(
    granted: &PeerProcess,
    mut current: impl FnMut() -> Option<ApprovedRender>,
    limits: ScaleLimits,
    stop: &AtomicBool,
) -> Result<ApprovedPng, CaptureError> {
    if stop.load(Ordering::Acquire) {
        return Err(CaptureError::Cancelled);
    }
    let approved = current().ok_or(CaptureError::Unavailable)?;
    let geometry =
        ScreenshotGeometry::new(approved.bounds, limits).map_err(CaptureError::Encode)?;
    let max_output = u64::from(geometry.image_width) * u64::from(geometry.image_height) * 5 + 65536;
    let result = request_window_png(
        granted,
        &approved,
        (limits.long_edge(), limits.max_pixels()),
        max_output,
        || {
            if stop.load(Ordering::Acquire) {
                return Err(CaptureError::Cancelled);
            }
            if current().as_ref() != Some(&approved) {
                return Err(CaptureError::Unavailable);
            }
            if stop.load(Ordering::Acquire) {
                return Err(CaptureError::Cancelled);
            }
            Ok(())
        },
    )?;
    Ok(ApprovedPng {
        png: result.png,
        geometry,
        backend: result.backend,
    })
}

/// Dispatches the private child before ordinary host startup. The native layer supplies
/// attested pixels only to this encoder; no raw frame is copied to the parent pipe.
pub fn capture_worker_entry() -> Option<ExitCode> {
    navak_win::approved_capture::capture_worker_entry(|bgra, approved, limits| {
        let frame = Frame {
            source: approved.bounds,
            bgra,
        };
        let mut png = Vec::new();
        frame
            .write_masked_png(
                ScaleLimits::new(limits.0, limits.1).map_err(CaptureError::Encode)?,
                &approved.masks,
                &mut png,
            )
            .map_err(CaptureError::Encode)?;
        Ok(png)
    })
}

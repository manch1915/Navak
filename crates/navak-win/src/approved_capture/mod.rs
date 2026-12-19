//! One-shot, window-scoped capture with an owner-controlled frame attestation.
//!
//! The provider is trusted application code with independent knowledge of its render
//! and all sensitive regions. UIA samples and untrusted IPC requests cannot supply
//! this assurance. No frame is released for an application without such a provider.

mod graphics;
mod print;
mod wgc;
mod worker;
pub use worker::capture_worker_entry;

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

use navak_core::desktop::geometry::{MAX_SURFACE_BYTES, Rect};
use sha2::{Digest, Sha256};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    UI::{
        HiDpi::{
            AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            GetDpiForWindow, GetThreadDpiAwarenessContext,
        },
        WindowsAndMessaging::{
            GetWindowDisplayAffinity, GetWindowRect, GetWindowThreadProcessId, WDA_NONE,
        },
    },
};

use crate::{desktop_window::with_unique_process_window, pipe_peer::PeerProcess};

/// A trusted producer's statement about one render revision. The provider must
/// invalidate it on content, classification, window lifetime or geometry changes.
#[derive(Clone, PartialEq, Eq)]
pub struct ApprovedRender {
    /// PID of the process authorized by the owner.
    pub pid: u32,
    /// Creation time of that same process.
    pub created: SystemTime,
    /// Target top-level window.
    pub hwnd: isize,
    /// Thread owning that window.
    pub tid: u32,
    /// Physical screen origin and extent of the approved pixels.
    pub bounds: Rect,
    /// Effective window DPI.
    pub dpi: u32,
    /// Monotonic source revision, including changes to masks alone.
    pub revision: u64,
    /// SHA-256 of the entire approved opaque BGRA8 frame, top-down without padding.
    pub bgra_sha256: [u8; 32],
    /// Exhaustive sensitive regions, in physical screen coordinates.
    pub masks: Vec<Rect>,
}

/// Backend used to produce the attested pixels.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CaptureBackend {
    /// Windows Graphics Capture.
    GraphicsCapture,
    /// PrintWindow after Windows Graphics Capture was unavailable.
    PrintWindow {
        /// Operation at which the graphics capture attempt stopped.
        wgc_stage: String,
    },
}

/// Only the masked, encoded PNG can leave the native capture boundary.
pub struct EncodedWindow {
    /// Opaque masks have already been applied to these PNG bytes.
    pub png: Vec<u8>,
    /// Which native source supplied the matching frame.
    pub backend: CaptureBackend,
}

/// Reason no PNG could be released.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// Target, grant, frame, geometry or complete mask attestation unavailable or changed.
    #[error("approved frame unavailable")]
    Unavailable,
    /// Owner cancelled the request.
    #[error("window capture cancelled")]
    Cancelled,
    /// Windows could not complete the requested operation.
    #[error("window capture failed at {0}")]
    Native(&'static str),
    /// A WGC or Direct3D operation returned an HRESULT.
    #[error("window capture failed at {0} (HRESULT {1:#010x})")]
    Graphics(&'static str, i32),
    /// Masking or encoding failed.
    #[error("masked PNG export failed")]
    Encode(#[source] navak_core::desktop::DesktopError),
}

type Result<T> = std::result::Result<T, CaptureError>;

fn check_cancel(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Acquire) {
        Err(CaptureError::Cancelled)
    } else {
        Ok(())
    }
}

fn byte_len(bounds: Rect) -> Result<usize> {
    if !(1..=16_384).contains(&bounds.width) || !(1..=16_384).contains(&bounds.height) {
        return Err(CaptureError::Unavailable);
    }
    let n = usize::try_from(bounds.width)
        .ok()
        .and_then(|w| {
            usize::try_from(bounds.height)
                .ok()
                .and_then(|h| w.checked_mul(h))
        })
        .and_then(|n| n.checked_mul(4))
        .filter(|&n| (1..=MAX_SURFACE_BYTES).contains(&n));
    n.ok_or(CaptureError::Unavailable)
}

impl ApprovedRender {
    fn validate(&self, process: &PeerProcess, hwnd: isize) -> Result<()> {
        if hwnd != self.hwnd
            || self.pid != process.pid()
            || process.created_at().ok() != Some(self.created)
            || self.masks.len() > 8192
        {
            return Err(CaptureError::Unavailable);
        }
        let mut pid = 0;
        let mut affinity = 0;
        let mut r = RECT::default();
        let hwnd = hwnd as HWND;
        // SAFETY: Windows checks this bound HWND and writes the current display policy.
        // An unavailable policy cannot authorize either native backend.
        if unsafe { GetWindowDisplayAffinity(hwnd, &raw mut affinity) } == 0 || affinity != WDA_NONE
        {
            return Err(CaptureError::Unavailable);
        }
        // SAFETY: only OS queries of the selected HWND, with writable stack outputs.
        let (tid, dpi, ok, physical) = unsafe {
            (
                GetWindowThreadProcessId(hwnd, &raw mut pid),
                GetDpiForWindow(hwnd),
                GetWindowRect(hwnd, &raw mut r),
                AreDpiAwarenessContextsEqual(
                    GetThreadDpiAwarenessContext(),
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                ),
            )
        };
        if tid == 0
            || tid != self.tid
            || pid != self.pid
            || dpi == 0
            || dpi != self.dpi
            || ok == 0
            || physical == 0
        {
            return Err(CaptureError::Unavailable);
        }
        let b = self.bounds;
        if b.x != r.left
            || b.y != r.top
            || b.x.checked_add(b.width) != Some(r.right)
            || b.y.checked_add(b.height) != Some(r.bottom)
        {
            return Err(CaptureError::Unavailable);
        }
        byte_len(b)?;
        if self.masks.iter().any(|m| {
            m.is_empty()
                || m.x < r.left
                || m.y < r.top
                || m.x.checked_add(m.width).is_none_or(|v| v > r.right)
                || m.y.checked_add(m.height).is_none_or(|v| v > r.bottom)
        }) {
            return Err(CaptureError::Unavailable);
        }
        Ok(())
    }
}

/// Starts the private child after binding an owner-held process and this attestation
/// to the same unique current HWND. The trusted caller checks authorization and
/// revision while waiting. Only the encoder's PNG can leave the child.
pub fn request_window_png(
    granted: &PeerProcess,
    approved: &ApprovedRender,
    limits: (u32, u64),
    max_output: u64,
    active: impl FnMut() -> Result<()>,
) -> Result<EncodedWindow> {
    if max_output > (MAX_SURFACE_BYTES as u64) * 2 {
        return Err(CaptureError::Unavailable);
    }
    publish_after_window_checks(active, |active| {
        with_unique_process_window(granted, |hwnd| {
            approved.validate(granted, hwnd)?;
            let reply = worker::request(approved, limits, max_output, active)?;
            approved.validate(granted, hwnd)?;
            Ok(reply)
        })
        .map_err(|_| CaptureError::Unavailable)?
    })
}

fn publish_after_window_checks<T>(
    mut active: impl FnMut() -> Result<()>,
    read_checked: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<T>,
) -> Result<T> {
    let result = read_checked(&mut active)?;
    active()?;
    Ok(result)
}

/// In-process encoder registered by the trusted desktop host. Receives pixels only
/// in its disposable child after physical geometry and the full digest match.
pub type MaskedEncoder = fn(Vec<u8>, &ApprovedRender, (u32, u64)) -> Result<Vec<u8>>;

fn capture_in_worker(
    approved: &ApprovedRender,
    limits: (u32, u64),
    encode: MaskedEncoder,
) -> Result<EncodedWindow> {
    let granted = PeerProcess::open(approved.pid).map_err(|_| CaptureError::Unavailable)?;
    with_unique_process_window(&granted, |hwnd| {
        approved.validate(&granted, hwnd)?;
        let (bgra, backend) = match wgc::capture(hwnd, approved.bounds, &AtomicBool::new(false)) {
            Ok(pixels) => (pixels, CaptureBackend::GraphicsCapture),
            Err(CaptureError::Graphics(_, code))
                if code == windows::Win32::Foundation::E_ACCESSDENIED.0
                    || code == windows::Win32::Graphics::Dxgi::DXGI_ERROR_ACCESS_DENIED.0 =>
            {
                return Err(CaptureError::Unavailable);
            }
            Err(reason @ (CaptureError::Native(_) | CaptureError::Graphics(_, _))) => {
                approved.validate(&granted, hwnd)?;
                (
                    print::capture(hwnd, approved.bounds)?,
                    CaptureBackend::PrintWindow {
                        wgc_stage: reason.to_string(),
                    },
                )
            }
            Err(e) => return Err(e),
        };
        if <[u8; 32]>::from(Sha256::digest(&bgra)) != approved.bgra_sha256 {
            return Err(CaptureError::Unavailable);
        }
        let png = encode(bgra, approved, limits)?;
        approved.validate(&granted, hwnd)?;
        Ok(EncodedWindow { png, backend })
    })
    .map_err(|_| CaptureError::Unavailable)?
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn revocation_during_the_last_window_check_prevents_publication() {
        let live = Cell::new(true);
        let calls = Cell::new(0);
        let result = publish_after_window_checks(
            || {
                calls.set(calls.get() + 1);
                live.get().then_some(()).ok_or(CaptureError::Unavailable)
            },
            |active| {
                active()?;
                live.set(false);
                Ok(vec![1])
            },
        );
        assert!(matches!(result, Err(CaptureError::Unavailable)));
        assert_eq!(calls.get(), 2);
    }
}

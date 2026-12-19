//! Interfaces for the parts that act on the owner's real desktop: input, capture, the indicator bar and
//! the Esc hook. This crate defines them and drives them through fakes in tests; the implementations on
//! `SendInput`, Windows.Graphics.Capture, a topmost window and `WH_KEYBOARD_LL` come with the windowed
//! test series the owner agrees to (see `WIRING.md`).

use crate::error::DesktopError;
use crate::tree::Rect;

/// Mouse button for a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    /// Left button.
    Left,
    /// Right button.
    Right,
}

/// Synthetic input. Every call has already passed [`crate::gate::check_action`].
pub trait InputPort {
    /// Clicks at an absolute position in `0..=65535` across the virtual desktop.
    fn click(&self, x: u16, y: u16, button: MouseButton, count: u8) -> Result<(), DesktopError>;
    /// Types text as Unicode key events.
    fn type_text(&self, text: &str) -> Result<(), DesktopError>;
    /// Presses a chord such as `ctrl+s`.
    fn key(&self, chord: &str) -> Result<(), DesktopError>;
    /// Whether the person is holding a key or button right now (their input would mix with ours).
    fn user_input_held(&self) -> bool;
}

/// One captured frame, already cropped to its content size.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    /// Area captured, in physical virtual-desktop pixels.
    pub source: Rect,
    /// Pixels in BGRA order, `source.width × source.height × 4` bytes.
    pub bgra: Vec<u8>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// Window capture.
pub trait CapturePort {
    /// Captures one frame of a window; the capture session is closed before returning.
    fn capture_window(&self, hwnd: isize) -> Result<Frame, DesktopError>;
}

/// The bar that tells the owner a session is in control.
pub trait IndicatorPort {
    /// Shows or updates the bar, e.g. "Navak is controlling: Notepad · Esc to stop".
    fn show(&self, text: &str) -> Result<(), DesktopError>;
    /// Hides the bar.
    fn hide(&self) -> Result<(), DesktopError>;
}

/// The low-level keyboard hook that reports Esc.
pub trait KeyHookPort {
    /// Installs the hook on its own message-loop thread.
    fn install(&self) -> Result<(), DesktopError>;
    /// Removes the hook.
    fn uninstall(&self);
    /// Whether the hook is still installed (Windows can remove a slow hook silently).
    fn is_alive(&self) -> bool;
}

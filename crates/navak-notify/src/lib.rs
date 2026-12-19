//! Desktop notifications for Navak.
//!
//! The engine is a windowless background process, so it tells the user about sessions that
//! finished a turn, wait for an answer or failed with a standard Windows toast in the Action
//! Center. Notifications of one session replace each other instead of piling up.
//!
//! # Blocking
//!
//! [`notify`] is a **blocking** call: it may write the registry once and makes a few
//! cross-process COM calls to the notification platform. The first call in a process also
//! loads the WinRT notification DLLs (tens of milliseconds); later calls take a few
//! milliseconds. From async code call it on the blocking pool:
//!
//! ```ignore
//! let note = navak_notify::Notification { /* ... */ };
//! tokio::task::spawn_blocking(move || navak_notify::notify(&note)).await??;
//! ```
//!
//! # Cost
//!
//! Nothing is loaded until the first notification. On Windows, the first call initialises
//! the COM multithreaded apartment and keeps it for the rest of the process: the `windows`
//! crate caches WinRT activation factories process-wide, and tearing COM down under those
//! cached pointers would leave them dangling. No thread of our own is started.
//!
//! On other platforms [`notify`] does nothing and returns `Ok(())`, so the crate builds
//! everywhere.

mod content;
#[cfg(not(windows))]
mod fallback;
#[cfg(windows)]
mod platform;

#[cfg(not(windows))]
use fallback as backend;
#[cfg(windows)]
use platform as backend;

pub use content::{
    GROUP, MAX_ATTRIBUTION_CHARS, MAX_BODY_CHARS, MAX_PAYLOAD_BYTES, MAX_TITLE_CHARS, ToastContent,
    tag_for, toast_content, truncate,
};

/// AppUserModelID the toasts are sent under. Windows groups notifications, their settings
/// and the Action Center entry by this id.
pub const APP_ID: &str = "Navak.Engine";
/// Name Windows shows as the sender of the toasts.
pub const DISPLAY_NAME: &str = "Navak";
/// Registry key (under `HKEY_CURRENT_USER`) that registers [`APP_ID`] for an unpackaged app.
pub const REGISTRATION_KEY: &str = r"Software\Classes\AppUserModelId\Navak.Engine";

/// What happened in a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The agent finished its turn. Shown silently: it is the most frequent event.
    TurnCompleted,
    /// The agent asks the user something or waits for a permission answer.
    NeedsInput,
    /// The session or its turn failed.
    Failed,
}

/// One notification about a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// First, bold line. Flattened to one line, at most [`MAX_TITLE_CHARS`] characters.
    pub title: String,
    /// Main text. Keeps line breaks, at most [`MAX_BODY_CHARS`] characters. May be empty.
    pub body: String,
    /// Selects the sound.
    pub kind: Kind,
    /// Stable identity of the session (for example its id). A new notification with the same
    /// key replaces the previous one. Never shown.
    pub session_key: String,
    /// Human-readable session title, shown small under the text. May be empty.
    pub session_title: String,
}

/// Why a notification could not be shown. The caller is expected to log it and carry on.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Writing the AppUserModelID registration under `HKEY_CURRENT_USER` failed.
    #[error("could not register the notification app id: {message} (HRESULT {code:#010x})")]
    Register {
        /// Windows error code.
        code: i32,
        /// System message for the code.
        message: String,
    },
    /// A WinRT call failed while building or showing the toast.
    #[error("could not show the notification ({stage}): {message} (HRESULT {code:#010x})")]
    Show {
        /// Which step failed.
        stage: &'static str,
        /// Windows error code.
        code: i32,
        /// System message for the code.
        message: String,
    },
    /// The user or group policy turned notifications off for this app (or for all apps).
    /// The toast was not delivered. Focus Assist is not reported here: it only hides the
    /// banner, the toast still lands in the Action Center.
    #[error("notifications are disabled for {DISPLAY_NAME}: {0}")]
    Disabled(&'static str),
}

/// Shows `notification` as a toast, replacing the previous toast of the same session.
///
/// Blocking; see the crate docs for how to call it from async code. Registers the app id on
/// first use via [`ensure_registered`]. Never panics: every failure is an [`Error`].
pub fn notify(notification: &Notification) -> Result<(), Error> {
    backend::show(&toast_content(notification))
}

/// Registers [`APP_ID`] with display name [`DISPLAY_NAME`] for the current user, if it is
/// not registered yet. Idempotent and cheap after the first success in a process.
///
/// This is a persistent change: it writes the value `DisplayName` under
/// `HKEY_CURRENT_USER\`[`REGISTRATION_KEY`]. No administrator rights are needed.
pub fn ensure_registered() -> Result<(), Error> {
    backend::ensure_registered()
}

/// Whether a toast of the session `session_key` is currently in the Action Center.
///
/// Diagnostic: lets a health check or a test confirm that Windows accepted and kept the
/// toast, which `notify` returning `Ok` alone does not prove. Always `false` off Windows.
pub fn is_in_action_center(session_key: &str) -> Result<bool, Error> {
    backend::is_in_action_center(&tag_for(session_key))
}

//! Errors returned to the caller of a desktop tool.

use super::permissions::{AccessLevel, Category};

/// Why a desktop request was refused or failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DesktopError {
    /// The text does not look like `s<snapshot>e<element>`.
    #[error("malformed element ref `{0}`, expected the form s7e12")]
    MalformedRef(String),
    /// The ref belongs to an older snapshot than the latest one.
    #[error(
        "ref `{reference}` is from snapshot {got}, the latest is {latest}; take a new snapshot"
    )]
    StaleRef {
        /// The ref as given.
        reference: String,
        /// Snapshot number in the ref.
        got: u64,
        /// Latest snapshot number.
        latest: u64,
    },
    /// No snapshot was taken yet in this session.
    #[error("no snapshot yet; call desktop_snapshot first")]
    NoSnapshot,
    /// The element number is not in the snapshot.
    #[error("ref `{0}` is not in the snapshot")]
    UnknownRef(String),
    /// The window is gone or the handle is invalid.
    #[error("window is not available")]
    WindowUnavailable,
    /// The accessibility layer failed.
    #[error("UI Automation failed: {0}")]
    Automation(String),
    /// The application has no grant.
    #[error("no access granted to `{0}`; call desktop_request_access")]
    NotGranted(String),
    /// The grant expired after idle time.
    #[error("access to `{0}` expired after inactivity; request access again")]
    GrantExpired(String),
    /// The grant level is lower than the action needs.
    #[error("action needs level `{needed}`, access to this app is `{granted}`")]
    LevelTooLow {
        /// Level the action needs.
        needed: AccessLevel,
        /// Level granted.
        granted: AccessLevel,
    },
    /// The category of the app caps the level below what the action needs.
    #[error("apps in category `{category}` are limited to `{ceiling}`")]
    CategoryCeiling {
        /// Category of the app.
        category: Category,
        /// Highest level allowed for the category.
        ceiling: AccessLevel,
    },
    /// The app is on a built-in or user deny list.
    #[error("`{0}` is never controlled")]
    Forbidden(String),
    /// The point lands on a window other than the granted target.
    #[error("the point lands on another window; refusing to click through")]
    PointOutsideTarget,
    /// The window runs at a higher integrity level; input would be dropped silently.
    #[error("the window runs with higher rights than the service and cannot be controlled")]
    HigherIntegrity,
    /// Another session holds the desktop.
    #[error("another session is controlling the desktop")]
    Busy,
    /// The calling session does not hold the desktop.
    #[error("this session does not hold the desktop")]
    NotHolder,
    /// The owner stopped the session.
    #[error("stopped by the user")]
    StoppedByUser,
    /// The screen is locked or a secure desktop is shown.
    #[error("paused: the screen is locked or a system prompt is shown")]
    Paused,
    /// The coordinate lies outside the screenshot.
    #[error("point ({x}, {y}) is outside the screenshot")]
    PointOutsideImage {
        /// X in screenshot pixels.
        x: i64,
        /// Y in screenshot pixels.
        y: i64,
    },
    /// Encoding or writing a PNG failed.
    #[error("writing PNG failed: {0}")]
    ImageEncoding(String),
    /// A size or setting is outside the allowed range.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}

//! Errors of the browser tools. Their text goes to the agent, so it names what to do next.

use crate::target::CdpError;

/// Why a tool call did not happen or failed.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The method is not on the allowlist; nothing was sent to the browser.
    #[error("method {0} is not allowed")]
    MethodBlocked(String),
    /// The browser answered a method with an error.
    #[error("{method} failed: {source}")]
    Cdp {
        /// The method that failed.
        method: String,
        /// What the target reported.
        #[source]
        source: CdpError,
    },
    /// The site policy forbids this page.
    #[error("the site {url} is blocked: {reason}")]
    SiteDenied {
        /// The HTTP origin that was checked, or a placeholder for other addresses.
        url: String,
        /// Why it is blocked.
        reason: String,
        /// The page got there through a redirect or a script, not the address asked for.
        after_redirect: bool,
    },
    /// The owner has not decided about this site yet; the engine asks them.
    #[error("the owner has not allowed {origin} yet; wait for their answer")]
    SiteNeedsApproval {
        /// The origin to ask about, such as `https://example.com`.
        origin: String,
    },
    /// The reference comes from an older snapshot or the page changed since.
    #[error("ref {0} is from an outdated snapshot; take a new browser_snapshot")]
    StaleRef(String),
    /// The reference was never issued.
    #[error("unknown ref {0}; take a browser_snapshot to get refs")]
    UnknownRef(String),
    /// Typing into password, card or one-time-code fields is always refused.
    #[error("typing into this field is not allowed: {0}")]
    SensitiveField(String),

    /// The screenshot could not be tied to the same document throughout capture.
    #[error("the document changed or could not be verified during capture; take a new snapshot")]
    ScreenshotChanged,
    /// The renderer did not provide complete, supported geometry for private pixels.
    #[error("the visible pixels could not be verified for a redacted screenshot")]
    UnverifiableScreenshot,

    /// The selected element itself is a protected field.
    #[error("a screenshot of this protected field is not allowed")]
    ProtectedScreenshot,
    /// The element has no visible box to click.
    #[error("element {0} is not visible")]
    NotVisible(String),
    /// The arguments do not fit the tool.
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    /// A requested wait condition did not occur within the deadline.
    #[error("browser wait timed out")]
    WaitTimedOut,
    /// No such tool.
    #[error("unknown tool {0}")]
    UnknownTool(String),
    /// The current data protection settings could not be confirmed.
    #[error("browser diagnostics unavailable")]
    DiagnosticsUnavailable,
    /// No such request in the network log.
    #[error("no request with id {0} in the log")]
    UnknownRequest(String),
    /// The owner has not picked an element yet.
    #[error("no element has been picked")]
    NothingPicked,
}

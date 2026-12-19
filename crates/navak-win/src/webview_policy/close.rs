use std::time::Duration;

/// Covers the close frame, browser exit notification and helper exit in the engine.
/// The engine checks its job separately after this grace period.
pub const CLOSE_GRACE: Duration = Duration::from_secs(4);

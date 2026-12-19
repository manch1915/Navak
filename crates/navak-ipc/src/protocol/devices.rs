//! Owner-only management of paired devices (protocol 1.57).

use serde::{Deserialize, Serialize};

pub use navak_core::devices::{DevicePage, TrustedDevice};

#[cfg(windows)]
pub(crate) const SINCE_MINOR: u32 = 57;

/// An owner's request for a page of registered devices.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceList {
    /// Cursor from the preceding page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

/// A device identified in a previous page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRef {
    /// Device identifier as received from the engine.
    pub id: String,
}

/// Result of an idempotent local revocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRevoked {
    /// The owner revoked a previously active device.
    pub revoked: bool,
}

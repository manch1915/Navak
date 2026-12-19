//! Owner-only local exchange of one typed appearance preference.
use navak_core::appearance::ThemeRecord;
use serde::{Deserialize, Serialize};

/// First protocol minor supporting `sync.theme`.
pub const SINCE_MINOR: u32 = 63;

/// Read the local record or merge one incoming record before reading.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeExchange {
    /// Optional peer record for the saved theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming: Option<ThemeRecord>,
}

/// The authoritative record after the operation, absent before the first choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeExchangeResult {
    /// The theme, with the timestamp and installation that selected it.
    pub current: Option<ThemeRecord>,
}

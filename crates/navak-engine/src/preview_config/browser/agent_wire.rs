//! Private fixed operations shared by the engine and the installed helper.

use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;

/// The native controller may spend this long completing one private browser operation.
pub(crate) const ACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

pub(crate) const CAPABILITY_ENV: &str = "NAVAK_PREVIEW_AGENT_GEOMETRY_V1";
pub(crate) const SNAPSHOT_ENV: &str = "NAVAK_PREVIEW_AGENT_SNAPSHOT_V1";

// The marker is public. Its process stamp prevents stale inherited environment
// values from changing the reply format of a previous engine.
pub(crate) fn capability_marker(pid: u32, unix_ms: u128) -> String {
    format!("{pid}/{unix_ms}")
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Step {
    EnableAccessibility,
    Snapshot,
    PinSnapshot,
    EnablePage,
    EnableDom,
    History,
    Layout,
    Phone,
    Tablet,
    Responsive,
    TouchOn,
    TouchOff,
    NextEvent,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Data {
    Snapshot { tree: super::snapshot_wire::Tree },
    Document { revision: NonZeroU64 },
    Applied {},
    // Titles and other history entries never cross the private channel.
    History { entry: i32, url: String },
    Layout { width: u32, height: u32 },
    DocumentUpdated {},
    FrameResized {},
    NoEvent {},
    Expired {},
}

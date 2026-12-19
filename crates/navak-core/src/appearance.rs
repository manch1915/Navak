//! The one user preference that the local theme exchange can carry.

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

/// The saved preference. High contrast and transient command-line overrides are local.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiTheme {
    /// Follow the system's theme.
    System,
    /// Use the dark theme.
    Dark,
    /// Use the light theme.
    Light,
}

/// A hybrid timestamp, ordered by physical time, logical counter and installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeStamp {
    /// Milliseconds since the Unix epoch.
    pub wall: u64,
    /// Logical events in that millisecond.
    pub counter: u32,
    /// The installation that selected the theme.
    #[serde(deserialize_with = "canonical_machine")]
    pub machine: Uuid,
}

fn canonical_machine<'de, D: Deserializer<'de>>(de: D) -> Result<Uuid, D::Error> {
    let input = String::deserialize(de)?;
    installation_uuid(&input)
        .ok_or_else(|| serde::de::Error::custom("expected a canonical installation UUID"))
}

/// The canonical UUIDv4 accepted in both a saved clock and a peer record.
pub fn installation_uuid(input: &str) -> Option<Uuid> {
    Uuid::parse_str(input).ok().filter(|id| {
        id.get_version_num() == 4
            && id.get_variant() == uuid::Variant::RFC4122
            && id.hyphenated().to_string() == input
    })
}

/// A projection of the theme, with no other appearance or configuration fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeRecord {
    /// The chosen preference.
    pub theme: UiTheme,
    /// Clock and author of the choice.
    pub stamp: ThemeStamp,
}

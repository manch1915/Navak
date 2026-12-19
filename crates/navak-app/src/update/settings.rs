//! The `[update]` section of `config.toml`, as the window reads it.
//!
//! The window only reads the file (the engine owns its upgrades) and never before the
//! first frame. An address is accepted only over HTTPS; a build with the
//! `update-test-key` feature also takes plain HTTP to the loopback address, for the
//! installer's smoke test.

use std::path::Path;
use std::time::Duration;

use navak_core::config::{Config, UpdateConfig};

use super::Off;

/// Update settings as the window uses them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    manifest_url: String,
    check_hours: u32,
    unreadable: bool,
}

impl Settings {
    /// From the `[update]` section.
    pub fn from_config(update: &UpdateConfig) -> Self {
        Self {
            manifest_url: update.manifest_url.trim().to_owned(),
            check_hours: update.check_hours,
            unreadable: false,
        }
    }

    /// Settings of a `config.toml` that could not be read: updates off.
    pub fn unreadable() -> Self {
        Self {
            manifest_url: String::new(),
            check_hours: 0,
            unreadable: true,
        }
    }

    /// Reads `[update]` from the file at `path` without changing the file. A missing file
    /// means the defaults (updates off).
    pub fn read(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match Config::parse(&text) {
                Ok(loaded) => Self::from_config(&loaded.config.update),
                Err(error) => {
                    tracing::warn!(%error, "config.toml not read; updates are off");
                    Self::unreadable()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Self::from_config(&UpdateConfig::default())
            }
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "config.toml not read; updates are off");
                Self::unreadable()
            }
        }
    }

    /// Why updates are off, if they are (keys aside).
    pub fn off(&self) -> Option<Off> {
        if self.unreadable {
            Some(Off::BadSettings)
        } else if self.manifest_url.is_empty() {
            Some(Off::NoAddress)
        } else {
            None
        }
    }

    /// The manifest's address; empty when off.
    pub fn manifest_url(&self) -> &str {
        &self.manifest_url
    }

    /// Time between automatic checks; `None` checks only when asked.
    pub fn interval(&self) -> Option<Duration> {
        (self.check_hours > 0).then(|| Duration::from_secs(u64::from(self.check_hours) * 3600))
    }
}

/// Whether updates may be fetched from `url`: `https://`, or with `allow_loopback_http`
/// plain `http://` to 127.0.0.1, `localhost` or `[::1]`.
pub fn address_allowed(url: &str, allow_loopback_http: bool) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("https://") {
        return !rest.is_empty();
    }
    let Some(rest) = lower.strip_prefix("http://") else {
        return false;
    };
    if !allow_loopback_http {
        return false;
    }
    // The authority ends at the first `/`, `?` or `#`; no user part is allowed.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

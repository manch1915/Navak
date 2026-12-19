//! What the window finds after an update: did it take, and did the new engine come up?
//!
//! Before starting `Update.exe` the window writes a small marker into the updates folder
//! (from which version to which). The next window reads it after its first frame:
//!
//! - it runs the target version: it waits up to [`ENGINE_BACK_WAIT`] for an engine of
//!   that version to answer. It does: done, a short notice. It does not: the window
//!   says so and offers to go back if Velopack still keeps an older full package in
//!   `<root>\packages\` ([`find_rollback`]); otherwise it names `Update.exe`'s log.
//! - it still runs the old version: `Update.exe` failed; the window names its log.
//!
//! The marker is removed once read. A marker older than [`MARKER_MAX_AGE`] is ignored.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::Version;

/// The marker's name in the updates folder.
pub const MARKER_NAME: &str = "applying.json";

/// How long the new engine may take to answer after an update.
pub const ENGINE_BACK_WAIT: Duration = Duration::from_secs(60);

/// A marker older than this is left over from something else.
pub const MARKER_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Largest marker read.
const MARKER_MAX_BYTES: u64 = 1024;

/// The suffix Velopack gives full packages: `<id>-<version>-full.nupkg`.
const FULL_SUFFIX: &str = "-full.nupkg";

/// An update the previous window started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    /// The version that applied it.
    pub from: Version,
    /// The version it installs.
    pub to: Version,
    /// When, in seconds since 1970.
    pub at: u64,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes the marker for an update from `from` to `to`.
///
/// # Errors
/// The write error.
pub fn write_marker(updates_dir: &Path, from: &Version, to: &Version) -> std::io::Result<()> {
    std::fs::create_dir_all(updates_dir)?;
    let text = serde_json::json!({
        "from": from.to_string(),
        "to": to.to_string(),
        "at": unix_now(),
    })
    .to_string();
    std::fs::write(updates_dir.join(MARKER_NAME), text)
}

/// Removes the marker, if there is one.
pub fn clear_marker(updates_dir: &Path) {
    let path = updates_dir.join(MARKER_NAME);
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(kind = ?error.kind(), "cannot remove the update marker");
    }
}

/// Reads the marker and removes it. Anything but a small plain file of the right shape
/// counts as none.
pub fn take_marker(updates_dir: &Path) -> Option<Marker> {
    let path = updates_dir.join(MARKER_NAME);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MARKER_MAX_BYTES {
        clear_marker(updates_dir);
        return None;
    }
    let text = std::fs::read_to_string(&path).ok();
    clear_marker(updates_dir);
    parse_marker(&text?)
}

fn parse_marker(text: &str) -> Option<Marker> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let version = |key: &str| Version::parse(value.get(key)?.as_str()?).ok();
    Some(Marker {
        from: version("from")?,
        to: version("to")?,
        at: value.get("at")?.as_u64()?,
    })
}

/// What the window knows about the last update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum After {
    /// Nothing to report.
    Nothing,
    /// This window is the new version; waiting for its engine until `deadline`.
    Watching {
        /// The new version.
        to: Version,
        /// When to give up.
        deadline: Instant,
    },
    /// The update took and the new engine answers.
    Updated(Version),
    /// `Update.exe` did not install the version: the old one still runs.
    NotApplied(Version),
    /// The new version runs but its engine did not answer in time.
    EngineNotBack {
        /// The new version.
        to: Version,
        /// An older full package to go back to, if Velopack kept one.
        rollback: Option<PathBuf>,
    },
}

impl After {
    /// The state for a window of version `current` that found `marker`.
    pub fn classify(
        marker: Option<Marker>,
        current: &Version,
        now_unix: u64,
        now: Instant,
    ) -> Self {
        let Some(marker) = marker else {
            return Self::Nothing;
        };
        if now_unix.saturating_sub(marker.at) > MARKER_MAX_AGE.as_secs() {
            return Self::Nothing;
        }
        if *current == marker.to {
            Self::Watching {
                to: marker.to,
                deadline: now + ENGINE_BACK_WAIT,
            }
        } else if *current == marker.from {
            Self::NotApplied(marker.to)
        } else {
            Self::Nothing
        }
    }

    /// [`Self::classify`] with the clocks of now.
    pub fn classify_now(marker: Option<Marker>, current: &Version) -> Self {
        Self::classify(marker, current, unix_now(), Instant::now())
    }

    /// An engine of `engine_version` answered. Returns whether the state changed.
    pub fn engine_answered(&mut self, engine_version: &str) -> bool {
        match self {
            Self::Watching { to, .. } | Self::EngineNotBack { to, .. }
                if Version::parse(engine_version).is_ok_and(|v| v == *to) =>
            {
                *self = Self::Updated(to.clone());
                true
            }
            _ => false,
        }
    }

    /// Gives up waiting once `now` is past the deadline; `rollback` finds the package to
    /// offer. Returns whether the state changed.
    pub fn tick(&mut self, now: Instant, rollback: impl FnOnce() -> Option<PathBuf>) -> bool {
        match self {
            Self::Watching { to, deadline } if now >= *deadline => {
                *self = Self::EngineNotBack {
                    to: to.clone(),
                    rollback: rollback(),
                };
                true
            }
            _ => false,
        }
    }
}

/// The newest full package in `packages_dir` older than `current`, if any: what Setup
/// (or an earlier update through Velopack's own download) left there. `Update.exe apply`
/// takes an older package as well as a newer one; it checks no version order.
pub fn find_rollback(packages_dir: &Path, current: &Version) -> Option<PathBuf> {
    let entries = std::fs::read_dir(packages_dir).ok()?;
    let mut best: Option<(Version, PathBuf)> = None;
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(version) = name.to_str().and_then(full_package_version) else {
            continue;
        };
        if version.cmp_precedence(current) != std::cmp::Ordering::Less {
            continue;
        }
        if best.as_ref().is_none_or(|(have, _)| version > *have) {
            best = Some((version, entry.path()));
        }
    }
    best.map(|(_, path)| path)
}

/// The version in a full package's name, `<id>-<version>-full.nupkg`. The id may hold
/// dashes and the version too (a pre-release), so the first split that leaves a valid
/// version wins.
pub fn full_package_version(name: &str) -> Option<Version> {
    let stem = name.strip_suffix(FULL_SUFFIX)?;
    stem.char_indices()
        .filter(|(_, c)| *c == '-')
        .find_map(|(at, _)| Version::parse(&stem[at + 1..]).ok())
}

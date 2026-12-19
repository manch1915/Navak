//! Updates of Navak, as the window sees them: check, download, apply, and what
//! happened after a restart.
//!
//! The logic lives here without GPUI ([`UpdateModel`], [`settings`], [`service`],
//! [`apply`], [`after`]); [`view`] only draws it and turns commands into jobs.
//!
//! - **Off unless set up.** With an empty `[update] manifest_url` in `config.toml`, or a
//!   build without release keys ([`keys`]), the model is [`Phase::Off`] and no network
//!   call is ever made: the service thread is not even started.
//! - **Nothing blocks the interface.** The network, the disk and the engine census run on
//!   the service's own thread ([`service`]); the window only receives [`service::Event`]s.
//! - **Not too often.** Automatic checks come [`FIRST_CHECK_DELAY`] after start and then
//!   every `check_hours`; after a failure the next try waits [`FAILURE_RETRY`] (or the
//!   interval, if shorter). A check asked for by the user is refused within
//!   [`MIN_MANUAL_GAP`] of the last one.
//! - **Applying needs an installed copy** (`<root>\Update.exe`, [`crate::install_layout`]).
//!   Run from a build folder or `dist\`, the window only says that a version is available.

pub mod after;
pub mod apply;
pub mod census;
pub mod keys;
pub mod probe;
pub mod service;
pub mod settings;
pub mod strings;
pub mod view;

#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

pub use navak_update::{PreparedUpdate, Progress, Version};

use settings::Settings;

/// The release channel this build follows.
pub const CHANNEL: &str = "stable";

/// The first automatic check waits this long after the window starts: never at startup.
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(120);

/// After a failed check the next automatic one waits at least this long.
pub const FAILURE_RETRY: Duration = Duration::from_secs(60 * 60);

/// A check asked for by the user is refused this soon after the last one.
pub const MIN_MANUAL_GAP: Duration = Duration::from_secs(20);

/// The version of this build.
pub fn current_version() -> Version {
    // The package version is SemVer by Cargo's own rules.
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0))
}

/// Why updates are off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Off {
    /// No `manifest_url` in `[update]`.
    NoAddress,
    /// This build trusts no release key yet.
    NoKeys,
    /// `config.toml` could not be read; the engine reports the same file.
    BadSettings,
}

/// Why a check, a download or an apply failed, in terms a person can act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The address in `manifest_url` is not one updates may come from.
    Address,
    /// The network or the server is unavailable.
    Network,
    /// The server answered with this status.
    Server(u16),
    /// The manifest is not signed by a trusted key, or was altered.
    Signature,
    /// The detached signature is malformed or uses an unsupported format.
    SignatureFormat,
    /// The manifest is out of date (expired, or the clock is far off).
    Expired,
    /// The manifest is not one this version can read (or names another channel).
    Manifest,
    /// The package is larger than allowed.
    TooLarge,
    /// The package does not match the signed manifest: damaged or replaced.
    Damaged,
    /// The updates folder could not be read or written.
    Disk,
    /// `Update.exe` could not be started.
    UpdaterNotStarted,
    /// `Update.exe` ended with an error before applying; details in its log.
    UpdaterFailed {
        /// Its exit code, when there is one.
        code: Option<i32>,
    },
    /// The service thread is gone.
    Stopped,
}

/// Where the model is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Updates are off; nothing is checked.
    Off(Off),
    /// On, nothing checked yet.
    Idle,
    /// Reading the manifest.
    Checking,
    /// The running version is the newest one.
    UpToDate,
    /// Fetching the package of a newer version.
    Downloading {
        /// The version.
        version: Version,
        /// How far.
        progress: Progress,
    },
    /// A verified package waits to be applied.
    Ready(PreparedUpdate),
    /// `Update.exe` runs; the window is about to exit.
    Applying(Version),
    /// The last check or apply failed.
    Failed(Failure),
}

/// What came of a check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    /// No newer version.
    UpToDate,
    /// A newer version, downloaded and verified.
    Ready(PreparedUpdate),
}

/// Why a check was not started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckRefusal {
    /// Updates are off.
    Off(Off),
    /// One runs already (checking, downloading, applying).
    Busy,
    /// The last one was too recent; the next may start after this long.
    TooSoon(Duration),
}

/// Why the update cannot be applied now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyRefusal {
    /// No verified package yet.
    NotReady,
    /// The window does not run from an installed copy; the version is only reported.
    NotInstalled(Version),
    /// It is being applied.
    Busy,
}

/// The state machine of updates, without threads or GPUI.
#[derive(Debug)]
pub struct UpdateModel {
    phase: Phase,
    interval: Option<Duration>,
    started: Instant,
    last_check: Option<Instant>,
    installed: bool,
}

impl UpdateModel {
    /// A model for `settings`; `has_keys` says whether this build trusts any key and
    /// `installed` whether it runs from an installed copy.
    pub fn new(settings: &Settings, has_keys: bool, installed: bool, now: Instant) -> Self {
        // Without keys no setting can turn updates on, so that is the reason given:
        // pointing at `manifest_url` would send the user to a change that cannot help.
        let phase = if has_keys {
            settings.off().map_or(Phase::Idle, Phase::Off)
        } else {
            Phase::Off(Off::NoKeys)
        };
        Self {
            phase,
            interval: settings.interval(),
            started: now,
            last_check: None,
            installed,
        }
    }

    /// Where the model is.
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// Whether a job runs (check, download, apply).
    pub fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            Phase::Checking | Phase::Downloading { .. } | Phase::Applying(_)
        )
    }

    /// When the next automatic check is due; `None` when there is none.
    pub fn next_due(&self) -> Option<Instant> {
        if self.is_busy() {
            return None;
        }
        match (&self.phase, self.last_check) {
            (Phase::Off(_) | Phase::Ready(_), _) => None,
            (_, None) => Some(self.started + FIRST_CHECK_DELAY),
            (Phase::Failed(_), Some(last)) => {
                let wait = self
                    .interval
                    .map_or(FAILURE_RETRY, |every| every.min(FAILURE_RETRY));
                Some(last + wait)
            }
            (_, Some(last)) => self.interval.map(|every| last + every),
        }
    }

    /// Whether an automatic check is due at `now`.
    pub fn is_due(&self, now: Instant) -> bool {
        self.next_due().is_some_and(|due| now >= due)
    }

    /// Starts a check: automatic (`manual` false, only when due) or asked for.
    ///
    /// # Errors
    /// Why none was started.
    pub fn begin_check(&mut self, now: Instant, manual: bool) -> Result<(), CheckRefusal> {
        if let Phase::Off(off) = self.phase {
            return Err(CheckRefusal::Off(off));
        }
        if self.is_busy() {
            return Err(CheckRefusal::Busy);
        }
        if manual {
            if let Some(last) = self.last_check {
                let since = now.saturating_duration_since(last);
                if since < MIN_MANUAL_GAP {
                    return Err(CheckRefusal::TooSoon(MIN_MANUAL_GAP - since));
                }
            }
        } else if !self.is_due(now) {
            return Err(CheckRefusal::TooSoon(
                self.next_due()
                    .map_or(Duration::MAX, |due| due.saturating_duration_since(now)),
            ));
        }
        self.last_check = Some(now);
        self.phase = Phase::Checking;
        Ok(())
    }

    /// A newer version is being fetched.
    pub fn progress(&mut self, version: Version, progress: Progress) {
        if matches!(self.phase, Phase::Checking | Phase::Downloading { .. }) {
            self.phase = Phase::Downloading { version, progress };
        }
    }

    /// The check ended.
    pub fn checked(&mut self, outcome: Result<Checked, Failure>) {
        if !matches!(self.phase, Phase::Checking | Phase::Downloading { .. }) {
            return;
        }
        self.phase = match outcome {
            Ok(Checked::UpToDate) => Phase::UpToDate,
            Ok(Checked::Ready(prepared)) => Phase::Ready(prepared),
            Err(failure) => Phase::Failed(failure),
        };
    }

    /// The package to apply, if it may be applied now.
    ///
    /// # Errors
    /// Why not.
    pub fn ready_to_apply(&self) -> Result<&PreparedUpdate, ApplyRefusal> {
        match &self.phase {
            Phase::Ready(prepared) if self.installed => Ok(prepared),
            Phase::Ready(prepared) => Err(ApplyRefusal::NotInstalled(prepared.version.clone())),
            Phase::Applying(_) => Err(ApplyRefusal::Busy),
            _ => Err(ApplyRefusal::NotReady),
        }
    }

    /// `Update.exe` was asked to apply the ready package.
    pub fn applying(&mut self) {
        if let Phase::Ready(prepared) = &self.phase {
            self.phase = Phase::Applying(prepared.version.clone());
        }
    }

    /// Applying `prepared` failed before the window left; the old version keeps running.
    /// A damaged package is dropped (the next check fetches it again); after any other
    /// failure the package stays ready for another try.
    pub fn apply_failed(&mut self, failure: &Failure, prepared: PreparedUpdate) {
        self.phase = if *failure == Failure::Damaged {
            Phase::Failed(Failure::Damaged)
        } else {
            Phase::Ready(prepared)
        };
    }
}

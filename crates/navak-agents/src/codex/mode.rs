//! Permission modes of Codex sessions: three named presets over Codex's
//! sandbox and approval policy.
//!
//! Codex has no single permission mode like Claude Code's
//! `--permission-mode`; a thread runs under a `sandbox` (`read-only`,
//! `workspace-write`, `danger-full-access`) and an `approvalPolicy`
//! (`on-request`, `never`, …). Navak keeps the session's permission mode as
//! one string, so Codex sessions name one of these presets there. A name
//! Navak does not know is refused, never read as the widest mode.

use navak_core::model::{ModeDanger, ModeInfo};

/// A permission preset of a Codex session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Preset {
    /// Reads anything, writes nothing; a command that needs more asks.
    ReadOnly,
    /// Writes inside the working folder; anything beyond asks
    /// (`workspace-write` with `on-request`, as Codex's documentation
    /// recommends for folders under version control).
    #[default]
    Auto,
    /// No sandbox and no questions. Only for folders that may be lost.
    FullAccess,
}

/// Every preset, strictest first.
pub const PRESETS: [Preset; 3] = [Preset::ReadOnly, Preset::Auto, Preset::FullAccess];

/// A permission mode Codex sessions do not have.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown Codex permission mode {0:?}; one of read-only, auto, full-access")]
pub struct UnknownPreset(pub String);

impl Preset {
    /// The preset stored as `name`; absent means [`Preset::Auto`].
    ///
    /// # Errors
    /// [`UnknownPreset`] for any other name.
    pub fn parse(name: Option<&str>) -> Result<Self, UnknownPreset> {
        match name {
            None | Some("auto") => Ok(Self::Auto),
            Some("read-only") => Ok(Self::ReadOnly),
            Some("full-access") => Ok(Self::FullAccess),
            Some(other) => Err(UnknownPreset(other.to_owned())),
        }
    }

    /// The name stored in a session and shown to the user.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Auto => "auto",
            Self::FullAccess => "full-access",
        }
    }

    /// The `sandbox` of `thread/start` and `thread/resume`.
    pub fn sandbox(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Auto => "workspace-write",
            Self::FullAccess => "danger-full-access",
        }
    }

    /// The `approvalPolicy` of `thread/start` and `thread/resume`.
    pub fn approval_policy(self) -> &'static str {
        match self {
            Self::ReadOnly | Self::Auto => "on-request",
            Self::FullAccess => "never",
        }
    }

    /// Whether Codex runs commands in its Windows sandbox under this preset,
    /// so the sandbox must be set up first.
    pub fn needs_sandbox(self) -> bool {
        !matches!(self, Self::FullAccess)
    }

    /// How much the preset holds the agent back; higher is stricter.
    pub fn strictness(self) -> u8 {
        match self {
            Self::ReadOnly => 2,
            Self::Auto => 1,
            Self::FullAccess => 0,
        }
    }
}

impl Preset {
    /// What `modes.list` says about the preset.
    pub fn info(self) -> ModeInfo {
        let (description, danger) = match self {
            Self::ReadOnly => (
                "Reads anything and writes nothing; a command that needs more asks",
                ModeDanger::Safe,
            ),
            Self::Auto => (
                "Writes inside the working folder in Codex's sandbox; anything beyond asks",
                ModeDanger::Elevated,
            ),
            Self::FullAccess => (
                "No sandbox and no questions. Only for folders that may be lost",
                ModeDanger::Dangerous,
            ),
        };
        ModeInfo {
            name: self.as_str().to_owned(),
            description: description.to_owned(),
            danger,
            default: self == Self::default(),
        }
    }
}

/// Codex's permission presets as `modes.list` shows them, strictest first.
pub fn modes() -> Vec<ModeInfo> {
    PRESETS.into_iter().map(Preset::info).collect()
}

/// Effort levels Codex takes. The schema of 0.173.0 leaves `ReasoningEffort`
/// an open string; these are the ones its models listed (`model/list`,
/// 04.12.2026) and the older lower ones.
pub const EFFORT_LEVELS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_should_read_back_from_its_name() {
        for preset in PRESETS {
            assert_eq!(Preset::parse(Some(preset.as_str())), Ok(preset));
        }
    }

    #[test]
    fn modes_should_list_the_presets_strictest_first_with_auto_as_default() {
        let listed: Vec<_> = modes()
            .into_iter()
            .map(|m| (m.name, m.danger, m.default))
            .collect();

        assert_eq!(
            listed,
            [
                ("read-only".to_owned(), ModeDanger::Safe, false),
                ("auto".to_owned(), ModeDanger::Elevated, true),
                ("full-access".to_owned(), ModeDanger::Dangerous, false),
            ]
        );
    }

    #[test]
    fn no_name_should_mean_auto() {
        assert_eq!(Preset::parse(None), Ok(Preset::Auto));
    }

    #[test]
    fn an_unknown_name_should_be_refused_not_widened() {
        for name in [
            "bypassPermissions",
            "danger-full-access",
            "",
            "FULL-ACCESS",
            "granular",
        ] {
            assert!(Preset::parse(Some(name)).is_err(), "{name}");
        }
    }

    #[test]
    fn presets_should_map_to_codex_sandbox_and_policy() {
        let mapped: Vec<_> = PRESETS
            .iter()
            .map(|p| (p.sandbox(), p.approval_policy(), p.needs_sandbox()))
            .collect();
        assert_eq!(
            mapped,
            [
                ("read-only", "on-request", true),
                ("workspace-write", "on-request", true),
                ("danger-full-access", "never", false),
            ]
        );
        assert!(Preset::ReadOnly.strictness() > Preset::Auto.strictness());
        assert!(Preset::Auto.strictness() > Preset::FullAccess.strictness());
    }
}

//! `skills.*`: the skills of Claude Code and Codex, global and of a project. Added in
//! protocol 1.34.
//!
//! `skills.list` lists the skills both agents see for a folder with their state;
//! `skills.set_state` switches one through the agent's own settings. `skills.search`
//! searches the public catalog. Installing takes two calls: `skills.preview` downloads a
//! skill at one commit into a temporary folder and returns every file, the safety scan and
//! a content hash; `skills.install` puts that preview into place only when it repeats the
//! hash. Nothing from a skill is ever run by the engine. With `[skills] enabled = false`
//! every method is refused with `unavailable`.

use navak_core::model::AgentKind;
use serde::{Deserialize, Serialize};

/// Longest catalog search text the engine sends, in characters; the rest is ignored.
pub const MAX_SKILL_QUERY_CHARS: usize = 200;

/// Parameters of `skills.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSkills {
    /// The working folder whose project skills to list (absolute). Absent: only the
    /// global skills.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Where a skill comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    /// Managed by an administrator.
    Admin,
    /// The user's personal folder.
    User,
    /// Claude Code skills synced from the claude.ai account.
    Synced,
    /// A `.claude/skills` or `.agents/skills` folder of the project.
    Project,
    /// A Claude Code plugin: shown only, switched with the plugin as a whole.
    Plugin,
    /// A source this build does not know.
    #[serde(other)]
    Other,
}

/// One listed skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInfo {
    /// The agent that loads it.
    pub agent: AgentKind,
    /// Where it comes from.
    pub source: SkillSource,
    /// The folder that holds `.claude` or `.agents`, for a project skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<String>,
    /// The plugin, for a plugin skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// The skill folder.
    pub dir: String,
    /// Its `SKILL.md`.
    pub skill_md: String,
    /// The name the agent uses.
    pub name: String,
    /// The description.
    pub description: String,
    /// The state under the agent's settings: `on`, `name-only`, `user-invocable-only` or
    /// `off` for Claude Code; `on` or `off` for Codex.
    pub state: String,
    /// Whether `skills.set_state` may switch it.
    pub toggleable: bool,
    /// Whether the folder itself is a link.
    #[serde(default)]
    pub is_link: bool,
    /// The copy that hides this one, when another source has the same name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<String>,
    /// Characters spent in the agent's listing.
    #[serde(default)]
    pub listing_chars: u64,
    /// Characters of the body.
    #[serde(default)]
    pub body_chars: u64,
    /// What was malformed in `SKILL.md`, as short machine-readable codes
    /// (`name_missing`, `invalid_yaml`, …).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Result of `skills.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillList {
    /// Every skill, per agent in the order the agent gives precedence to.
    #[serde(default)]
    pub skills: Vec<SkillInfo>,
    /// Folders or settings files that could not be read, with the reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// Which settings file a switch is written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    /// The user's own settings (`~/.claude/settings.json`; Codex `config.toml`), or the
    /// user's personal skills folder for an install.
    User,
    /// The project's settings (`<cwd>/.claude/settings.local.json`), or the project's
    /// skills folder for an install. Needs `cwd`.
    Project,
}

/// Parameters of `skills.set_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetSkillState {
    /// The agent.
    pub agent: AgentKind,
    /// The skill's name; it must be listed for the agent (and `cwd`).
    pub name: String,
    /// The new state, as in [`SkillInfo::state`].
    pub state: String,
    /// Where Claude Code's switch is written; Codex has one file. Default: `user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<SkillScope>,
    /// The working folder, for project skills and a `project` scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Codex only: switch this one copy (its `SKILL.md` as listed) instead of every
    /// skill of the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_md: Option<String>,
}

/// Parameters of `skills.search`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSkills {
    /// What to look for; at most [`MAX_SKILL_QUERY_CHARS`] characters are sent.
    pub query: String,
}

/// One catalog result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillCatalogEntry {
    /// Catalog id, `owner/repo/skill`.
    pub id: String,
    /// The repository, `owner/repo`.
    pub repo: String,
    /// The skill's id within the repository.
    pub skill: String,
    /// Display name.
    pub name: String,
    /// Installs counted by the catalog.
    #[serde(default)]
    pub installs: u64,
}

/// Result of `skills.search`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillCatalog {
    /// The results, as the catalog ranks them.
    #[serde(default)]
    pub entries: Vec<SkillCatalogEntry>,
}

/// Parameters of `skills.preview`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewSkill {
    /// The repository, `owner/repo`.
    pub repo: String,
    /// The skill's id in the catalog: the folder that holds its `SKILL.md`. Needed when
    /// `path` is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    /// The skill folder inside the repository, `/`-separated (`skills/pdf`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// A full commit id; absent: the repository's current default branch, pinned to
    /// its commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The working folder whose project skills folders are checked for a skill of the
    /// same name (see [`SkillPreview::replaces`]); absent: only the personal folders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// One file of a previewed skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPreviewFile {
    /// Path relative to the skill folder, `/`-separated.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// The text, with invisible, bidirectional and control characters written out visibly
    /// (`⟨U+202E⟩`); line breaks (`\n`, `\r\n`) and tabs stay as they are. Absent for a
    /// binary file (then `binary` and `sha256`), or when text contains a known credential
    /// or exceeds the preview budget (then `text_omitted`). A file that should be text (`SKILL.md`, `.md`, `.json`, …)
    /// but is not UTF-8 makes the whole preview fail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The file is not UTF-8 text.
    #[serde(default)]
    pub binary: bool,
    /// The text was withheld; the owner must agree to installing unseen content.
    #[serde(default)]
    pub text_omitted: bool,
    /// SHA-256 of the file's bytes, 64 hex digits; set for a file whose text is not shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// How much attention a finding needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillRisk {
    /// Worth knowing.
    Low,
    /// Look at it.
    Medium,
    /// Read it before installing.
    High,
    /// A level this build does not know.
    #[serde(other)]
    Other,
}

/// One thing the safety scan found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillFinding {
    /// The kind of risk (`executable`, `load_time_execution`, `network`, …).
    pub category: String,
    /// How much attention it needs.
    pub severity: SkillRisk,
    /// Stable rule id; the window translates by it.
    pub rule: String,
    /// Short English description.
    pub message: String,
    /// File relative to the skill folder.
    pub file: String,
    /// 1-based line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    /// The text around it, invisible characters made visible and secrets masked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

/// Result of `skills.preview`: what `skills.install` would put in place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillPreview {
    /// Names this preview for `skills.install`.
    pub preview_id: String,
    /// The repository.
    pub repo: String,
    /// The folder inside it.
    pub path: String,
    /// The pinned commit.
    pub commit: String,
    /// The folder name it will get.
    pub name: String,
    /// The description.
    pub description: String,
    /// Content hash of every file; `skills.install` must repeat it.
    pub hash: String,
    /// Every file.
    pub files: Vec<SkillPreviewFile>,
    /// What the scan found, most severe first.
    #[serde(default)]
    pub findings: Vec<SkillFinding>,
    /// Findings left out of `findings` past the scan's caps.
    #[serde(default)]
    pub findings_suppressed: u64,
    /// The highest severity found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_risk: Option<SkillRisk>,
    /// What was malformed in the skill, as short codes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// `skills.install` needs `accept_risks`: a finding of high severity (a binary file
    /// is one), or text left out of this reply.
    #[serde(default)]
    pub needs_risk_consent: bool,
    /// Skill folders of the same name that an install with `overwrite` would replace:
    /// the personal folders of both agents, and the project folders of `cwd` when given.
    /// A replaced folder is kept in a backup, never deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<String>,
    /// Seconds the engine keeps the preview.
    pub expires_in_secs: u64,
}

/// Parameters of `skills.install`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallSkill {
    /// The preview.
    pub preview_id: String,
    /// The hash the preview showed.
    pub hash: String,
    /// The agent whose skills folder gets it.
    pub agent: AgentKind,
    /// The user's folder or the project's.
    pub scope: SkillScope,
    /// The working folder, for a `project` scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Replace a skill of the same name; the old folder is moved to a backup in the
    /// engine's data folder and its path returned.
    #[serde(default)]
    pub overwrite: bool,
    /// The person saw the high-severity findings (or that text was left out) and
    /// installs anyway.
    #[serde(default)]
    pub accept_risks: bool,
}

/// Result of `skills.install`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInstalled {
    /// The folder name.
    pub name: String,
    /// The installed folder.
    pub dir: String,
    /// The repository.
    pub repo: String,
    /// The folder inside it.
    pub path: String,
    /// The pinned commit.
    pub commit: String,
    /// Content hash.
    pub hash: String,
    /// Where the folder this install replaced was moved (with `overwrite`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_backup: Option<String>,
}

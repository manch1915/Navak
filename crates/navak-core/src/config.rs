//! User settings stored in `config.toml`.
//!
//! The file carries a `schema_version`. Older files are upgraded step by step on
//! load, so every other part of Navak only ever sees the current shape.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::{Error, Result};

pub mod desktop;
pub use desktop::DesktopConfig;

/// Schema version written by this build.
pub const CURRENT_SCHEMA: u32 = 14;

/// All user settings, in their current shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Version of the file layout. Always [`CURRENT_SCHEMA`] after loading.
    pub schema_version: u32,
    /// Lifecycle limits for agent sessions.
    pub sessions: SessionsConfig,
    /// Settings specific to the Claude Code CLI.
    pub claude: ClaudeConfig,
    /// Settings specific to the Codex CLI. Absent from a written file when
    /// nothing is set.
    #[serde(skip_serializing_if = "CodexConfig::is_empty")]
    pub codex: CodexConfig,
    /// Logging settings.
    pub log: LogConfig,
    /// Indexing of the agents' own history.
    pub history: HistoryConfig,
    /// Size limits for desktop PNG images and applications the owner forbids.
    #[serde(skip_serializing_if = "DesktopConfig::is_default")]
    pub desktop: DesktopConfig,
    /// Desktop notifications.
    pub notifications: NotificationsConfig,
    /// Opt-in polling of the bot whose token is in Windows Credential Manager.
    #[serde(skip_serializing_if = "TelegramConfig::disabled")]
    pub telegram: TelegramConfig,
    /// Optional HTTP service behind the owner's HTTPS reverse proxy.
    #[serde(skip_serializing_if = "RemoteConfig::is_default")]
    pub remote: RemoteConfig,
    /// How sessions use the shared MCP gateway. The servers themselves are in `mcp.toml`.
    pub mcp: McpSettings,
    /// The engine's notification-area icon.
    pub tray: TrayConfig,
    /// Where the window looks for new versions of Navak.
    pub update: UpdateConfig,
    /// The terminals of sessions.
    pub terminal: TerminalConfig,
    /// The outbox: actions that leave the machine wait for a person.
    pub outbox: OutboxConfig,
    /// Tasks that run on a schedule.
    pub schedule: ScheduleConfig,
    /// Searching the text of past sessions.
    pub search: SearchConfig,
    /// What the engine does as the agents' subscription limits run out.
    pub limits: LimitsConfig,
    /// The skills screen: listing, switching and installing the agents' skills.
    pub skills: SkillsConfig,
    /// The memory screen: a folder of markdown notes.
    pub notes: NotesConfig,
    /// Masking of secrets.
    pub redact: RedactConfig,
}

/// Phone access. The listener always binds to IPv4 loopback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RemoteConfig {
    /// Start the service when the engine starts.
    pub enabled: bool,
    /// Exact public HTTPS origin shown to the owner when pairing a phone.
    pub public_origin: String,
    /// Local port to which the external HTTPS proxy forwards HTTP requests.
    pub port: u16,
    /// Paired device IDs and the session IDs whose completed tool text the owner shares.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tool_results: std::collections::BTreeMap<String, Vec<String>>,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            public_origin: String::new(),
            port: 8749,
            tool_results: Default::default(),
        }
    }
}

impl RemoteConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// Telegram settings. The token lives exclusively in Windows Credential Manager.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TelegramConfig {
    /// Start the polling service when a token is present.
    pub enabled: bool,
}

impl TelegramConfig {
    fn disabled(&self) -> bool {
        !self.enabled
    }
}

/// Masking of secrets in what the engine sends to the window. Added in schema 11.
///
/// Today this reaches only events over the frame limit, which the engine masks before it
/// cuts them: known values (MCP secrets and provider keys from the Windows credential
/// store, values the MCP gateway hands to servers) always, the rules as set here. Events
/// under the limit go to the window as they are; the window masks the feed by the rules
/// whatever this says, and does not mask known values yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RedactConfig {
    /// Mask text the rules take for a secret (a key with a known prefix, a token after
    /// `password=`, a private key block) in an event over the frame limit before it is
    /// cut. Off: only the known values are masked there.
    pub feed_rules: bool,
}

impl Default for RedactConfig {
    fn default() -> Self {
        Self { feed_rules: true }
    }
}

/// The folder of markdown notes (the Basic Memory format) the memory screen shows. Added
/// in schema 10. Without a folder the screen is off and `notes.*` say so.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotesConfig {
    /// The notes folder (absolute). Absent: notes are off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
}

/// The skills of Claude Code and Codex. Added in schema 9.
///
/// Every folder and address is optional: absent, the agents' own places are used
/// (`CLAUDE_CONFIG_DIR` or `~/.claude`, `CODEX_HOME` or `~/.codex`, `~/.agents`) and the
/// public catalog and GitHub. The overrides exist so tests never touch the user's folders
/// or the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SkillsConfig {
    /// Answer `skills.*`. Off: every skills method is refused with a reason.
    pub enabled: bool,
    /// Claude Code's folder instead of `CLAUDE_CONFIG_DIR` or `~/.claude`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_dir: Option<PathBuf>,
    /// Codex's folder instead of `CODEX_HOME` or `~/.codex`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_dir: Option<PathBuf>,
    /// The folder that holds Codex's personal `skills` instead of `~/.agents`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents_dir: Option<PathBuf>,
    /// The catalog searched by `skills.search` instead of `https://skills.sh`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_url: Option<String>,
    /// GitHub's API instead of `https://api.github.com`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_api_url: Option<String>,
    /// Where file contents are read instead of `https://raw.githubusercontent.com`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_raw_url: Option<String>,
}

impl Default for SkillsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            claude_dir: None,
            codex_dir: None,
            agents_dir: None,
            catalog_url: None,
            github_api_url: None,
            github_raw_url: None,
        }
    }
}

/// What the engine does as the agents' subscription limits run out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    /// Percent of a usage window from which the user is warned.
    pub warn_percent: u8,
    /// Percent of a usage window from which queued messages of that agent wait for the
    /// window to reset. A running turn is never cut.
    pub pause_percent: u8,
    /// Hold queued messages at `pause_percent`. Off: the limits are only shown.
    pub pause_queue: bool,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            warn_percent: 80,
            pause_percent: 95,
            pause_queue: true,
        }
    }
}

impl LimitsConfig {
    /// The thresholds as shares of a window.
    pub fn thresholds(&self) -> crate::limits::Thresholds {
        crate::limits::Thresholds {
            warn_at: f64::from(self.warn_percent) / 100.0,
            pause_at: f64::from(self.pause_percent) / 100.0,
            ..crate::limits::Thresholds::default()
        }
    }

    fn check(&self) -> Result<()> {
        if self.warn_percent == 0
            || self.warn_percent > self.pause_percent
            || self.pause_percent > 100
        {
            return Err(Error::ConfigInvalid(
                "[limits] needs 0 < warn_percent <= pause_percent <= 100".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Tasks that run on a schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScheduleConfig {
    /// Start tasks at their times. Off: tasks are kept and can be edited and started by
    /// hand, but none starts on its own.
    pub enabled: bool,
    /// Where `schedule.import` looks for Claude Desktop's tasks instead of the Claude
    /// settings folder (`CLAUDE_CONFIG_DIR` or `~/.claude`). Meant for tests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import_claude_dir: Option<PathBuf>,
    /// Where `schedule.import` looks for Claude Desktop's data instead of its own
    /// folders (`%APPDATA%\Claude`, `%LOCALAPPDATA%\Claude-Data\*`). Meant for tests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import_desktop_dirs: Option<Vec<PathBuf>>,
    /// The largest share of the agent's five-hour limit one scheduled run may use, in
    /// percent (1 to 100); a run over it is stopped. Absent: no such budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_limit_percent: Option<u8>,
    /// The compatibility check run after the agent CLI's version changes, as a program
    /// and its arguments (for the owner's own build of Navak: `["just", "live"]`).
    /// Absent: the engine only notes the version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compat_command: Option<Vec<String>>,
    /// The folder the compatibility check runs in. Absent: the engine's data folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compat_dir: Option<PathBuf>,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            import_claude_dir: None,
            import_desktop_dirs: None,
            max_limit_percent: None,
            compat_command: None,
            compat_dir: None,
        }
    }
}

/// Searching the text of past sessions: the engine indexes the agents' history in the
/// background, with a low priority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SearchConfig {
    /// Index the history and answer searches. Off: nothing is indexed and searches are
    /// refused with a reason.
    pub enabled: bool,
    /// Seconds after the engine starts before the index opens and the first pass
    /// begins; a search opens it sooner.
    pub start_delay_secs: u64,
    /// Minutes between passes that pick up new and appended transcripts; 0: only the
    /// pass after the start and the ones a search or a rebuild asks for.
    pub rescan_minutes: u32,
    /// Codex's sessions folder. Absent: `$CODEX_HOME/sessions` or `~/.codex/sessions`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_sessions_dir: Option<PathBuf>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            start_delay_secs: 120,
            rescan_minutes: 10,
            codex_sessions_dir: None,
        }
    }
}

/// The outbox: what agents may not send on their own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutboxConfig {
    /// Hold outward commands agents ask to run (push, pull request, publish, deploy,
    /// message) in the outbox instead of letting a person allow them on the spot, and
    /// never let a command Navak cannot read be allowed for more than one call. Off: the
    /// requests of agents are shown as they come.
    pub enabled: bool,
    /// Let a session start, or switch, into a permission mode in which Navak cannot
    /// check its agent's commands before they run (when the agent's hook could not be
    /// set up). Off: such a session does not start and says why. On: it runs, and its
    /// runtime says it is not guarded by the outbox.
    pub allow_unguarded_modes: bool,
    /// Seconds an approved command may run, the check after it included; past it the
    /// command and everything it started are ended and the entry fails as timed out.
    /// At least 1.
    pub send_timeout_secs: u64,
    /// What the agent's hook does with a command Navak cannot read (class "unknown") in a
    /// permission mode where nobody is asked before a command runs (Claude Code's
    /// `bypassPermissions` and modes Navak does not know, Codex's `full-access`). Added in
    /// schema 12. Outward commands are held in the outbox and an owner's `deny` rule
    /// refuses whatever this says.
    pub unknown_when_unasked: UnknownWhenUnasked,
}

/// What happens to a command Navak cannot read where nobody would be asked about it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UnknownWhenUnasked {
    /// Refuse it; the agent is told to use plainer commands or a mode that asks.
    #[default]
    Deny,
    /// Ask the owner where the agent can wait for the answer; where it cannot, refuse it
    /// and say why.
    Ask,
    /// Let it run. Such a command may reach outside the machine in a way Navak could not
    /// see, so nobody sees it before it runs.
    Allow,
}

/// Default of [`OutboxConfig::send_timeout_secs`]: a push of a large repository over a
/// slow line fits, a command waiting for input it will never get does not wait long.
pub const DEFAULT_OUTBOX_SEND_TIMEOUT_SECS: u64 = 300;

impl Default for OutboxConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_unguarded_modes: false,
            send_timeout_secs: DEFAULT_OUTBOX_SEND_TIMEOUT_SECS,
            unknown_when_unasked: UnknownWhenUnasked::Deny,
        }
    }
}

impl OutboxConfig {
    /// How long an approved command may run.
    pub fn send_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.send_timeout_secs.max(1))
    }
}

/// The terminals of sessions: how many may run, and when an abandoned one goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalConfig {
    /// Most terminals one session may have at once.
    pub max_per_session: u32,
    /// Most terminals the engine runs at once, over all sessions.
    pub max_total: u32,
    /// Minutes a terminal whose shell has exited stays while no client is
    /// subscribed to it.
    pub idle_minutes: u32,
    /// Overrides `idle_minutes` with a finer unit. Meant for tests and tuning;
    /// absent in normal use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_seconds: Option<u32>,
    /// Scrollback lines each terminal keeps.
    pub history_lines: u32,
}

impl TerminalConfig {
    /// How long an exited terminal without subscribers is kept.
    pub fn idle(&self) -> Duration {
        match self.idle_seconds {
            Some(seconds) => Duration::from_secs(u64::from(seconds)),
            None => Duration::from_secs(u64::from(self.idle_minutes) * 60),
        }
    }
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            max_per_session: 4,
            max_total: 16,
            idle_minutes: 30,
            idle_seconds: None,
            history_lines: 2_000,
        }
    }
}

/// Lifecycle limits for agent sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionsConfig {
    /// Minutes without activity after which a session's process is put to sleep.
    pub idle_sleep_minutes: u32,
    /// Overrides `idle_sleep_minutes` with a finer unit. Meant for tests and
    /// tuning; absent in normal use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_sleep_seconds: Option<u32>,
    /// How many interactive session processes may be alive at once.
    pub max_live: u32,
    /// How many background session processes may be alive at once. Counted
    /// apart from `max_live`, so automation never starves interactive work.
    pub max_live_background: u32,
    /// Model for new sessions that do not choose one. Absent: the CLI's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
}

impl SessionsConfig {
    /// How long an idle session keeps its process.
    pub fn idle_sleep(&self) -> Duration {
        match self.idle_sleep_seconds {
            Some(seconds) => Duration::from_secs(u64::from(seconds)),
            None => Duration::from_secs(u64::from(self.idle_sleep_minutes) * 60),
        }
    }
}

/// Settings specific to the Claude Code CLI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClaudeConfig {
    /// Explicit path to the `claude` executable. Discovered automatically when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Ignore every MCP server not listed in `mcp_config` (`--strict-mcp-config`).
    pub strict_mcp_config: bool,
    /// `--mcp-config` values: paths of JSON files or inline JSON.
    pub mcp_config: Vec<String>,
    /// `--setting-sources`; an empty string loads no settings files (and no
    /// hooks). Absent: the CLI's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting_sources: Option<String>,
    /// Ask the CLI for a suggested next message after each turn. Off by
    /// default: each suggestion is an extra model request on the user's
    /// subscription.
    pub prompt_suggestions: bool,
}

/// Settings specific to the Codex CLI, applied to every `codex app-server`
/// the engine starts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CodexConfig {
    /// `-c key=value` overrides, in order; values are TOML, as on Codex's
    /// own command line. They come before the servers of a session's MCP
    /// profile.
    pub config: Vec<String>,
    /// Codex features switched off (`--disable <name>`).
    pub disable: Vec<String>,
}

/// Keys of Codex's configuration that `[codex] config` may not set: they
/// decide what a session's commands may touch (sandbox, network, approvals,
/// permission profiles, profiles that bundle them) and what environment they
/// inherit (the gateway's token is in Codex's). Each session's permission
/// preset owns them. The model provider keys decide where a session's
/// conversation and key go: a session's provider owns them.
pub const CODEX_RESERVED_KEYS: [&str; 15] = [
    "sandbox_mode",
    "sandbox_workspace_write",
    "approval_policy",
    "approvals_reviewer",
    "default_permissions",
    "permissions",
    "profile",
    "profiles",
    "shell_environment_policy",
    // The outbox's hook before every command, and the switch that turns hooks off.
    "hooks",
    "features.hooks",
    // Where the conversation and the key go: the session's provider decides.
    "model_provider",
    "model_providers",
    "openai_base_url",
    "chatgpt_base_url",
];

impl CodexConfig {
    /// Whether nothing is set.
    pub fn is_empty(&self) -> bool {
        self.config.is_empty() && self.disable.is_empty()
    }

    /// Refuses an override of a key in [`CODEX_RESERVED_KEYS`] (the key
    /// itself or anything under it).
    ///
    /// # Errors
    /// [`Error::ConfigInvalid`] naming the key.
    pub fn check(&self) -> Result<()> {
        for value in &self.config {
            let key = value.split('=').next().unwrap_or_default().trim();
            let key = key.trim_matches('"');
            if let Some(reserved) = CODEX_RESERVED_KEYS.iter().find(|reserved| {
                key == **reserved
                    || key
                        .strip_prefix(**reserved)
                        .is_some_and(|rest| rest.starts_with('.'))
            }) {
                return Err(Error::ConfigInvalid(format!(
                    "[codex] config may not set {reserved:?}: the permission mode and the                      provider of each session decide sandbox, network, approvals, the                      environment of commands and where the conversation goes"
                )));
            }
        }
        if self.disable.iter().any(|feature| feature.trim() == "hooks") {
            return Err(Error::ConfigInvalid(
                "[codex] disable may not switch off \"hooks\": the outbox checks every command \
                 of a session through Codex's hook"
                    .to_owned(),
            ));
        }
        Ok(())
    }
}

/// Logging settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogConfig {
    /// Minimum level written to the log file: `error`, `warn`, `info`, `debug` or `trace`.
    pub level: String,
}

/// Indexing of the agents' own history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryConfig {
    /// Minutes between rescans of the history on disk; 0 turns periodic rescans off.
    pub rescan_minutes: u32,
    /// Claude Code's projects directory. Absent: the CLI's own default
    /// (`$CLAUDE_CONFIG_DIR/projects` or `~/.claude/projects`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projects_dir: Option<PathBuf>,
}

/// Desktop notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotificationsConfig {
    /// Notify when a turn ends or a session fails while no client watches it.
    pub enabled: bool,
}

/// How sessions use the shared MCP gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpSettings {
    /// Profile of new sessions that do not choose one, and of sessions found
    /// in history. `all` is every enabled server.
    pub default_profile: String,
}

/// The engine's notification-area icon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TrayConfig {
    /// Show the icon. Off: the engine starts neither the icon's thread nor
    /// its hidden window.
    pub enabled: bool,
}

/// Where the window looks for new versions of Navak, and how often.
///
/// Off by default: with no `manifest_url` the window makes no network call
/// for updates at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    /// Address of the signed `latest.json`; its signature is read from the
    /// same address with `.minisig` appended. Empty: updates are off.
    pub manifest_url: String,
    /// Hours between automatic checks while the window is open; 0 checks
    /// only when asked.
    pub check_hours: u32,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            manifest_url: String::new(),
            check_hours: 24,
        }
    }
}

impl Default for TrayConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            default_profile: crate::mcp::ALL_PROFILE.to_owned(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA,
            sessions: SessionsConfig::default(),
            claude: ClaudeConfig::default(),
            codex: CodexConfig::default(),
            log: LogConfig::default(),
            history: HistoryConfig::default(),
            desktop: DesktopConfig::default(),
            notifications: NotificationsConfig::default(),
            telegram: TelegramConfig::default(),
            remote: RemoteConfig::default(),
            mcp: McpSettings::default(),
            tray: TrayConfig::default(),
            update: UpdateConfig::default(),
            terminal: TerminalConfig::default(),
            outbox: OutboxConfig::default(),
            schedule: ScheduleConfig::default(),
            search: SearchConfig::default(),
            limits: LimitsConfig::default(),
            skills: SkillsConfig::default(),
            notes: NotesConfig::default(),
            redact: RedactConfig::default(),
        }
    }
}

// Conservative for a 16 GB machine: one live `claude` tree costs a few hundred MB.
impl Default for SessionsConfig {
    fn default() -> Self {
        Self {
            idle_sleep_minutes: 10,
            idle_sleep_seconds: None,
            max_live: 3,
            max_live_background: 2,
            default_model: None,
        }
    }
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "info".to_owned(),
        }
    }
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            rescan_minutes: 15,
            projects_dir: None,
        }
    }
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// A configuration together with what happened while loading it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    /// The settings in their current shape.
    pub config: Config,
    /// Schema version the text was written in, before any upgrade.
    pub loaded_schema: u32,
}

impl Loaded {
    /// Whether the text was upgraded and should be written back.
    pub fn was_migrated(&self) -> bool {
        self.loaded_schema != CURRENT_SCHEMA
    }
}

impl Config {
    /// Parses settings from TOML text, upgrading older layouts.
    ///
    /// # Errors
    /// Fails when the text is not TOML, was written by a newer build, or does not
    /// match the schema after upgrading.
    pub fn parse(text: &str) -> Result<Loaded> {
        let mut table: Table = text.parse()?;
        let loaded_schema = schema_of(&table)?;
        if loaded_schema > CURRENT_SCHEMA {
            return Err(Error::ConfigTooNew {
                found: loaded_schema,
                supported: CURRENT_SCHEMA,
            });
        }
        for from in loaded_schema..CURRENT_SCHEMA {
            migrate_step(from, &mut table)?;
        }
        table.insert(
            "schema_version".to_owned(),
            Value::Integer(i64::from(CURRENT_SCHEMA)),
        );
        let config: Config = Value::Table(table)
            .try_into()
            .map_err(|e| Error::ConfigInvalid(e.to_string()))?;
        config.codex.check()?;
        config.limits.check()?;
        if config
            .schedule
            .max_limit_percent
            .is_some_and(|p| p == 0 || p > 100)
        {
            return Err(Error::ConfigInvalid(
                "[schedule] max_limit_percent must be 1 to 100".to_owned(),
            ));
        }
        if config
            .schedule
            .compat_command
            .as_ref()
            .is_some_and(|argv| argv.first().is_none_or(|p| p.trim().is_empty()))
        {
            return Err(Error::ConfigInvalid(
                "[schedule] compat_command needs a program".to_owned(),
            ));
        }
        Ok(Loaded {
            config,
            loaded_schema,
        })
    }

    /// Serializes the settings to TOML text.
    ///
    /// # Errors
    /// Fails only if the value cannot be represented in TOML.
    pub fn to_toml(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Loads settings from `path`. A missing file yields the defaults.
    ///
    /// A file written in an older layout is upgraded in memory and saved back,
    /// after the original has been copied next to it with a `.bak-v<N>` suffix.
    ///
    /// # Errors
    /// Fails when the file cannot be read or written, or its content is invalid.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(Error::io("read", path, e)),
        };
        let loaded = Self::parse(&text)?;
        if loaded.was_migrated() {
            let backup = backup_path(path, loaded.loaded_schema);
            std::fs::write(&backup, &text).map_err(|e| Error::io("write", &backup, e))?;
            loaded.config.save(path)?;
        }
        Ok(loaded.config)
    }

    /// Writes the settings to `path`, creating the parent directory when needed.
    ///
    /// # Errors
    /// Fails when the directory or file cannot be written.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io("create", parent, e))?;
        }
        std::fs::write(path, self.to_toml()?).map_err(|e| Error::io("write", path, e))
    }
}

fn backup_path(path: &Path, schema: u32) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".bak-v{schema}"));
    path.with_file_name(name)
}

/// Files without a version marker predate versioning and count as schema 1.
fn schema_of(table: &Table) -> Result<u32> {
    match table.get("schema_version") {
        None => Ok(1),
        Some(Value::Integer(v)) => u32::try_from(*v)
            .ok()
            .filter(|v| *v >= 1)
            .ok_or_else(|| Error::ConfigInvalid(format!("schema_version {v} is out of range"))),
        Some(other) => Err(Error::ConfigInvalid(format!(
            "schema_version must be an integer, found {}",
            other.type_str()
        ))),
    }
}

fn migrate_step(from: u32, table: &mut Table) -> Result<()> {
    match from {
        1 => {
            v1_to_v2(table);
            Ok(())
        }
        // Schemas 3 to 14 only added settings, all with defaults, so
        // nothing moves. The steps still exist: the file is rewritten under the new
        // number, and an older build then refuses it as "too new" instead of
        // failing on keys it has never heard of.
        2..=13 => Ok(()),
        other => Err(Error::ConfigInvalid(format!(
            "no migration from schema {other}"
        ))),
    }
}

/// Schema 1 kept every setting at the top level; schema 2 groups them into sections.
fn v1_to_v2(table: &mut Table) {
    move_key(table, "idle_minutes", "sessions", "idle_sleep_minutes");
    move_key(table, "max_live_sessions", "sessions", "max_live");
    move_key(table, "claude_path", "claude", "path");
    move_key(table, "log_level", "log", "level");
}

fn move_key(table: &mut Table, old_key: &str, section: &str, new_key: &str) {
    let Some(value) = table.remove(old_key) else {
        return;
    };
    let entry = table
        .entry(section.to_owned())
        .or_insert_with(|| Value::Table(Table::new()));
    if let Value::Table(section_table) = entry {
        section_table.entry(new_key.to_owned()).or_insert(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: &str = "idle_minutes = 25\nmax_live_sessions = 5\nlog_level = \"debug\"\n";

    const V2: &str = r#"schema_version = 2

[sessions]
idle_sleep_minutes = 7
max_live = 2

[claude]
path = 'C:\c.exe'
"#;

    #[test]
    fn parse_should_return_defaults_when_text_is_empty() {
        let loaded = Config::parse("").unwrap();

        assert_eq!(loaded.config, Config::default());
    }

    #[test]
    fn desktop_image_limits_validate_and_survive_upgrade_and_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let old = "schema_version = 13\n[sessions]\nmax_live = 7\n";
        std::fs::write(&path, old).unwrap();
        let migrated = Config::load(&path).unwrap();
        assert_eq!(migrated.schema_version, CURRENT_SCHEMA);
        assert_eq!(migrated.sessions.max_live, 7);
        assert_eq!(migrated.desktop, DesktopConfig::default());
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(!written.contains("[desktop]"));
        let config = Config::parse("[desktop]\nlong_edge=2576").unwrap().config;
        assert_eq!(config.desktop.max_pixels(), desktop::DEFAULT_MAX_PIXELS);
        assert_eq!(config.desktop.long_edge(), desktop::MAX_LONG_EDGE);
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        for invalid in [
            "long_edge=255",
            "long_edge=2577",
            "max_pixels=0",
            "max_pixels=3750001",
            "extra=true",
        ] {
            assert!(Config::parse(&format!("[desktop]\n{invalid}")).is_err());
        }
    }

    #[test]
    fn desktop_deny_entries_round_trip_and_invalid_paths_are_rejected() {
        let config = Config::parse(
            r#"[desktop]
forbidden_apps = ['Example.exe', 'C:/Fixture/Private.exe', '\\files\share\Vault.exe']
"#,
        )
        .unwrap()
        .config;
        assert_eq!(config.desktop.long_edge(), desktop::DEFAULT_LONG_EDGE);
        assert_eq!(config.desktop.forbidden_apps().len(), 3);
        assert_eq!(
            Config::parse(&config.to_toml().unwrap()).unwrap().config,
            config
        );
        for name in [
            "",
            ".",
            "..",
            "*.exe",
            r"relative\program.exe",
            "C:helper.exe",
            r"C:\a\..\b.exe",
            r"\\server\share",
            r"\\?\short.exe",
        ] {
            assert!(Config::parse(&format!("[desktop]\nforbidden_apps=['{name}']")).is_err());
        }
    }

    #[test]
    fn telegram_is_opt_in_and_the_config_accepts_only_its_switch() {
        assert!(!Config::default().telegram.enabled);
        assert!(
            Config::parse("[telegram]\nenabled = true")
                .unwrap()
                .config
                .telegram
                .enabled
        );
        assert!(Config::parse("[telegram]\ntoken = 'example'").is_err());
    }

    #[test]
    fn parse_should_move_v1_keys_into_sections() {
        let loaded = Config::parse(V1).unwrap();

        assert_eq!(
            loaded.config.sessions,
            SessionsConfig {
                idle_sleep_minutes: 25,
                max_live: 5,
                ..SessionsConfig::default()
            }
        );
    }

    #[test]
    fn parse_should_report_the_schema_it_was_loaded_from() {
        let loaded = Config::parse(V1).unwrap();

        assert_eq!(
            (loaded.loaded_schema, loaded.config.schema_version),
            (1, CURRENT_SCHEMA)
        );
    }

    #[test]
    fn parse_should_keep_v2_values_when_upgrading() {
        let loaded = Config::parse(V2).unwrap();

        assert_eq!(
            (
                loaded.loaded_schema,
                loaded.config.sessions.idle_sleep_minutes,
                loaded.config.sessions.max_live,
                loaded.config.claude.path
            ),
            (2, 7, 2, Some(PathBuf::from(r"C:\c.exe")))
        );
    }

    #[test]
    fn parse_should_give_v2_files_the_new_defaults() {
        let config = Config::parse(V2).unwrap().config;

        assert_eq!(
            (
                config.sessions.max_live_background,
                config.sessions.default_model,
                config.history,
                config.notifications
            ),
            (
                2,
                None,
                HistoryConfig::default(),
                NotificationsConfig { enabled: true }
            )
        );
    }

    #[test]
    fn parse_should_give_v3_files_the_all_mcp_profile() {
        let loaded = Config::parse(
            "schema_version = 3
[sessions]
max_live = 2
",
        )
        .unwrap();

        assert_eq!(
            (
                loaded.loaded_schema,
                loaded.config.sessions.max_live,
                loaded.config.mcp.default_profile.as_str()
            ),
            (3, 2, crate::mcp::ALL_PROFILE)
        );
    }

    #[test]
    fn parse_should_reject_a_newer_schema() {
        let error = Config::parse("schema_version = 99").unwrap_err();

        assert!(matches!(error, Error::ConfigTooNew { found: 99, .. }));
    }

    #[test]
    fn parse_should_reject_unknown_keys() {
        let error = Config::parse("schema_version = 3\nsurprise = true").unwrap_err();

        assert!(matches!(error, Error::ConfigInvalid(_)));
    }

    #[test]
    fn parse_should_reject_unknown_keys_in_a_new_section() {
        let error = Config::parse("[notifications]\nloud = true").unwrap_err();

        assert!(matches!(error, Error::ConfigInvalid(_)));
    }

    #[test]
    fn to_toml_should_round_trip() {
        let config = Config {
            claude: ClaudeConfig {
                path: Some("c.exe".into()),
                strict_mcp_config: true,
                mcp_config: vec!["{}".to_owned()],
                setting_sources: Some(String::new()),
                prompt_suggestions: true,
            },
            codex: CodexConfig {
                config: vec!["plugins={}".to_owned()],
                disable: vec!["apps".to_owned()],
            },
            sessions: SessionsConfig {
                idle_sleep_seconds: Some(2),
                default_model: Some("haiku".to_owned()),
                ..SessionsConfig::default()
            },
            history: HistoryConfig {
                rescan_minutes: 0,
                projects_dir: Some("p".into()),
            },
            notifications: NotificationsConfig { enabled: false },
            mcp: McpSettings {
                default_profile: "web".to_owned(),
            },
            tray: TrayConfig { enabled: false },
            update: UpdateConfig {
                manifest_url: "https://example.invalid/latest.json".to_owned(),
                check_hours: 0,
            },
            ..Config::default()
        };

        let reparsed = Config::parse(&config.to_toml().unwrap()).unwrap().config;

        assert_eq!(reparsed, config);
    }

    #[test]
    fn codex_settings_should_be_optional_and_left_out_of_a_written_file_when_empty() {
        let set = Config::parse(
            "schema_version = 5\n[codex]\nconfig = ['plugins={}']\ndisable = ['apps']\n",
        )
        .unwrap()
        .config;
        let unset = Config::parse("schema_version = 5").unwrap().config;

        assert_eq!(
            (set.codex.config, set.codex.disable),
            (vec!["plugins={}".to_owned()], vec!["apps".to_owned()])
        );
        assert!(unset.codex.is_empty());
        assert!(!unset.to_toml().unwrap().contains("[codex]"));
    }

    #[test]
    fn terminal_settings_should_default_and_a_schema_5_file_should_move_to_6() {
        let loaded = Config::parse("schema_version = 5\n[sessions]\nmax_live = 2\n").unwrap();
        let tuned = Config::parse(
            "schema_version = 6\n[terminal]\nmax_per_session = 2\nmax_total = 3\nidle_seconds = 5\n",
        )
        .unwrap()
        .config;

        assert!(loaded.was_migrated());
        assert_eq!(loaded.config.schema_version, CURRENT_SCHEMA);
        assert_eq!(loaded.config.terminal, TerminalConfig::default());
        assert_eq!(
            (
                loaded.config.terminal.max_per_session,
                loaded.config.terminal.max_total,
                loaded.config.terminal.idle(),
                loaded.config.terminal.history_lines
            ),
            (4, 16, Duration::from_secs(30 * 60), 2_000)
        );
        assert_eq!(
            (
                tuned.terminal.max_per_session,
                tuned.terminal.max_total,
                tuned.terminal.idle()
            ),
            (2, 3, Duration::from_secs(5))
        );
        assert!(
            Config::parse("schema_version = 6\n[terminal]\nshell = 'bash'\n").is_err(),
            "no setting names a program"
        );
    }

    #[test]
    fn codex_settings_that_widen_a_sessions_rights_should_be_refused_with_their_key() {
        let keys = [
            "sandbox_mode=\"danger-full-access\"",
            "sandbox_workspace_write.network_access=true",
            "sandbox_workspace_write={writable_roots=['C:/']}",
            "approval_policy=\"never\"",
            " approvals_reviewer = \"auto\"",
            "default_permissions=\"open\"",
            "permissions.open.network=true",
            "profile=\"wide\"",
            "profiles.wide.sandbox_mode=\"danger-full-access\"",
            "shell_environment_policy.inherit=\"all\"",
        ];
        let refused: Vec<String> = keys
            .iter()
            .filter_map(|value| {
                let text = format!("schema_version = 5\n[codex]\nconfig = [{value:?}]\n");
                Config::parse(&text).err().map(|err| err.to_string())
            })
            .collect();
        let kept = Config::parse(
            "schema_version = 5\n[codex]\nconfig = ['plugins={}', 'mcp_servers.x={command=\"cmd.exe\", enabled=false}', 'sandbox_modes_note=1']\n",
        );

        assert_eq!(refused.len(), keys.len(), "{refused:?}");
        assert!(
            refused[0].contains("sandbox_mode") && refused[0].contains("[codex]"),
            "{}",
            refused[0]
        );
        assert!(kept.is_ok(), "{kept:?}");
    }

    #[test]
    fn codex_settings_that_redirect_the_conversation_should_be_refused_with_their_key() {
        let keys = [
            "model_provider=\"elsewhere\"",
            "model_providers.elsewhere={base_url=\"https://example.test\"}",
            "model_providers={}",
            "openai_base_url=\"https://example.test/v1\"",
            "chatgpt_base_url=\"https://example.test/\"",
        ];
        let refused: Vec<String> = keys
            .iter()
            .filter_map(|value| {
                let text = format!(
                    "schema_version = 5
[codex]
config = [{value:?}]
"
                );
                Config::parse(&text).err().map(|err| err.to_string())
            })
            .collect();
        let kept = Config::parse(
            "schema_version = 5
[codex]
config = ['model_provider_note=1', 'model=\"o3\"']
",
        );

        assert_eq!(refused.len(), keys.len(), "{refused:?}");
        assert!(refused[0].contains("model_provider"), "{}", refused[0]);
        assert!(kept.is_ok(), "{kept:?}");
    }

    #[test]
    fn the_tray_should_be_on_by_default_and_off_when_the_file_says_so() {
        let default = Config::parse("schema_version = 4").unwrap().config;
        let off = Config::parse("schema_version = 4\n[tray]\nenabled = false\n")
            .unwrap()
            .config;

        assert_eq!((default.tray.enabled, off.tray.enabled), (true, false));
    }

    #[test]
    fn updates_should_be_off_by_default_and_a_v4_file_should_load() {
        let loaded = Config::parse(
            "schema_version = 4
[tray]
enabled = false
",
        )
        .unwrap();

        assert_eq!(
            (
                loaded.loaded_schema,
                loaded.config.update.manifest_url.as_str(),
                loaded.config.update.check_hours
            ),
            (4, "", 24)
        );
    }

    #[test]
    fn idle_sleep_should_prefer_seconds_when_set() {
        let sessions = SessionsConfig {
            idle_sleep_seconds: Some(3),
            ..SessionsConfig::default()
        };

        assert_eq!(sessions.idle_sleep(), Duration::from_secs(3));
    }

    #[test]
    fn idle_sleep_should_default_to_ten_minutes() {
        assert_eq!(
            SessionsConfig::default().idle_sleep(),
            Duration::from_secs(600)
        );
    }

    #[test]
    fn load_should_return_defaults_when_file_is_missing() {
        let dir = tempfile::tempdir().unwrap();

        let config = Config::load(&dir.path().join("config.toml")).unwrap();

        assert_eq!(config, Config::default());
    }

    #[test]
    fn load_should_rewrite_an_old_file_in_the_current_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, V1).unwrap();

        Config::load(&path).unwrap();

        let rewritten = Config::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(!rewritten.was_migrated());
    }

    #[test]
    fn unguarded_modes_should_be_off_by_default_and_codex_hooks_should_stay_on() {
        let default = Config::default();
        let allowed = Config::parse(
            "schema_version = 7
[outbox]
allow_unguarded_modes = true
",
        )
        .unwrap()
        .config;

        assert!(!default.outbox.allow_unguarded_modes);
        assert!(allowed.outbox.allow_unguarded_modes);
        for refused in [
            "schema_version = 7\n[codex]\ndisable = [\"hooks\"]\n",
            "schema_version = 7\n[codex]\nconfig = ['features.hooks=false']\n",
            "schema_version = 7\n[codex]\nconfig = ['hooks.PreToolUse=[]']\n",
        ] {
            assert!(Config::parse(refused).is_err(), "{refused}");
        }
        assert!(
            Config::parse("schema_version = 7\n[codex]\nconfig = ['features.apps=false']\n")
                .is_ok()
        );
    }

    #[test]
    fn the_outbox_should_be_on_by_default_and_a_schema_6_file_should_move_to_7() {
        let loaded = Config::parse(
            "schema_version = 6
[tray]
enabled = false
",
        )
        .unwrap();
        let off = Config::parse(
            "schema_version = 7
[outbox]
enabled = false
",
        )
        .unwrap()
        .config;

        assert!(loaded.was_migrated());
        assert_eq!(loaded.config.schema_version, CURRENT_SCHEMA);
        assert!(loaded.config.outbox.enabled);
        assert!(!off.outbox.enabled);
        assert_eq!(
            loaded.config.outbox.send_timeout(),
            std::time::Duration::from_secs(DEFAULT_OUTBOX_SEND_TIMEOUT_SECS)
        );
        let quick = Config::parse(
            "schema_version = 7
[outbox]
send_timeout_secs = 0
",
        )
        .unwrap()
        .config;
        assert_eq!(
            quick.outbox.send_timeout(),
            std::time::Duration::from_secs(1),
            "a zero limit still lets the command start"
        );
        assert!(
            Config::parse(
                "schema_version = 7
[outbox]
surprise = 1
"
            )
            .is_err(),
            "an unknown outbox setting is refused"
        );
    }

    #[test]
    fn search_should_be_on_by_default_and_a_schema_7_file_should_move_to_8() {
        let loaded = Config::parse("schema_version = 7\n").unwrap();
        let off = Config::parse(
            "schema_version = 8\n[search]\nenabled = false\ncodex_sessions_dir = 'D:/c'\n",
        )
        .unwrap()
        .config;

        assert!(loaded.was_migrated());
        assert_eq!(loaded.config.schema_version, CURRENT_SCHEMA);
        assert!(loaded.config.search.enabled);
        assert_eq!(loaded.config.search.start_delay_secs, 120);
        assert!(!off.search.enabled);
        assert_eq!(
            off.search.codex_sessions_dir.as_deref(),
            Some(Path::new("D:/c"))
        );
        assert!(Config::parse("schema_version = 8\n[search]\nsurprise = 1\n").is_err());
    }

    #[test]
    fn load_should_rewrite_a_v2_file_in_the_current_schema_and_back_it_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, V2).unwrap();

        Config::load(&path).unwrap();

        let rewritten = Config::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let backup = std::fs::read_to_string(dir.path().join("config.toml.bak-v2")).unwrap();
        assert_eq!(
            (rewritten.loaded_schema, backup.as_str()),
            (CURRENT_SCHEMA, V2)
        );
    }

    #[test]
    fn load_should_keep_a_backup_of_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, V1).unwrap();

        Config::load(&path).unwrap();

        let backup = std::fs::read_to_string(dir.path().join("config.toml.bak-v1")).unwrap();
        assert_eq!(backup, V1);
    }

    #[test]
    fn the_schedule_should_be_on_by_default_and_switch_off_without_a_schema_step() {
        let default = Config::parse("schema_version = 7\n").unwrap().config;
        let off = Config::parse("schema_version = 7\n[schedule]\nenabled = false\n")
            .unwrap()
            .config;

        assert!(default.schedule.enabled);
        assert!(!off.schedule.enabled);
        assert!(
            Config::parse("schema_version = 7\n[schedule]\nsurprise = 1\n").is_err(),
            "an unknown schedule setting is refused"
        );
    }

    #[test]
    fn the_limits_should_warn_at_80_and_pause_at_95_by_default() {
        let default = Config::parse(
            "schema_version = 7
",
        )
        .unwrap()
        .config;
        let custom = Config::parse(
            "schema_version = 7
[limits]
warn_percent = 50
pause_percent = 90
pause_queue = false
",
        )
        .unwrap()
        .config;

        assert_eq!(
            (
                default.limits.warn_percent,
                default.limits.pause_percent,
                default.limits.pause_queue
            ),
            (80, 95, true)
        );
        assert_eq!(
            (
                custom.limits.thresholds().warn_at,
                custom.limits.thresholds().pause_at,
                custom.limits.pause_queue
            ),
            (0.5, 0.9, false)
        );
    }

    #[test]
    fn limits_with_the_warning_above_the_pause_should_be_refused() {
        for text in [
            "[limits]
warn_percent = 96
",
            "[limits]
pause_percent = 101
",
            "[limits]
warn_percent = 0
",
            "[limits]
surprise = 1
",
        ] {
            assert!(
                Config::parse(&format!(
                    "schema_version = 7
{text}"
                ))
                .is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn skills_should_be_on_by_default_and_a_schema_8_file_should_move_to_9() {
        let loaded = Config::parse("schema_version = 8\n").unwrap();
        let custom = Config::parse(
            "schema_version = 9\n[skills]\nenabled = false\nclaude_dir = 'D:/c'\n\
             catalog_url = 'http://127.0.0.1:9/'\n",
        )
        .unwrap()
        .config;

        assert!(loaded.was_migrated());
        assert_eq!(loaded.config.schema_version, CURRENT_SCHEMA);
        assert!(loaded.config.skills.enabled);
        assert_eq!(loaded.config.skills.claude_dir, None);
        assert!(!custom.skills.enabled);
        assert_eq!(custom.skills.claude_dir.as_deref(), Some(Path::new("D:/c")));
        assert_eq!(
            custom.skills.catalog_url.as_deref(),
            Some("http://127.0.0.1:9/")
        );
        assert!(Config::parse("schema_version = 9\n[skills]\nsurprise = 1\n").is_err());
    }

    #[test]
    fn notes_should_be_off_without_a_folder_and_a_schema_9_file_should_move_to_10() {
        let loaded = Config::parse("schema_version = 9\n").unwrap();
        let set = Config::parse("schema_version = 10\n[notes]\nfolder = 'D:/notes'\n")
            .unwrap()
            .config;

        assert!(loaded.was_migrated());
        assert_eq!(loaded.config.schema_version, CURRENT_SCHEMA);
        assert_eq!(loaded.config.notes.folder, None);
        assert_eq!(set.notes.folder.as_deref(), Some(Path::new("D:/notes")));
        assert!(Config::parse("schema_version = 10\n[notes]\nsurprise = 1\n").is_err());
    }

    #[test]
    fn feed_rules_should_be_on_by_default_and_a_schema_10_file_should_move_to_11() {
        let loaded = Config::parse("schema_version = 10\n").unwrap();
        let off = Config::parse("schema_version = 11\n[redact]\nfeed_rules = false\n")
            .unwrap()
            .config;

        assert!(loaded.was_migrated());
        assert_eq!(loaded.config.schema_version, CURRENT_SCHEMA);
        assert!(loaded.config.redact.feed_rules);
        assert!(!off.redact.feed_rules);
        assert!(Config::parse("schema_version = 11\n[redact]\nsurprise = 1\n").is_err());
        assert!(Config::parse("schema_version = 11\n[redact]\nfeed_rules = 'no'\n").is_err());
        let written = off.to_toml().unwrap();
        assert_eq!(Config::parse(&written).unwrap().config, off);
    }

    #[test]
    fn migrating_schema_11_keeps_unknown_unattended_operations_denied() {
        let loaded = Config::parse("schema_version = 11\n").unwrap();

        assert!(loaded.was_migrated());
        assert_eq!(loaded.config.schema_version, CURRENT_SCHEMA);
        assert!(!loaded.config.remote.enabled);
        assert_eq!(
            loaded.config.outbox.unknown_when_unasked,
            UnknownWhenUnasked::Deny
        );
        assert_eq!(
            Config::default().outbox.unknown_when_unasked,
            UnknownWhenUnasked::Deny
        );
        for (word, value) in [
            ("deny", UnknownWhenUnasked::Deny),
            ("ask", UnknownWhenUnasked::Ask),
            ("allow", UnknownWhenUnasked::Allow),
        ] {
            let config = Config::parse(&format!(
                "schema_version = 12\n[outbox]\nunknown_when_unasked = '{word}'\n"
            ))
            .unwrap()
            .config;
            assert_eq!(config.outbox.unknown_when_unasked, value, "{word}");
            let written = config.to_toml().unwrap();
            assert!(written.contains(&format!("unknown_when_unasked = \"{word}\"")));
            assert_eq!(Config::parse(&written).unwrap().config, config);
        }
        for wrong in ["'Allow'", "'yes'", "''", "true", "1"] {
            assert!(
                Config::parse(&format!(
                    "schema_version = 12\n[outbox]\nunknown_when_unasked = {wrong}\n"
                ))
                .is_err(),
                "{wrong} is refused"
            );
        }
    }
}

//! What a message composer needs from the engine: the session's slash
//! commands and skills, attachments, and what the agent can do. Added in
//! protocol 1.6.

use navak_core::model::{
    AgentCapabilities, AgentKind, CommandEntry, CommandsOrigin, ModeInfo, ModelInfo, Session,
    SessionId, SessionSettings, SettingsApplied, Timestamp,
};
use navak_core::provider::ProviderId;
use serde::{Deserialize, Serialize};

/// Largest piece of an upload in `attachments.put`, in bytes before base64:
/// its base64 (4/3 larger) and the JSON around it stay well inside the
/// 8 MiB frame.
pub const MAX_ATTACHMENT_PIECE_BYTES: usize = 4 * 1024 * 1024;

/// Parameters of `commands.list`: a session, or a working directory for a
/// session that does not exist yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandsQuery {
    /// The session. Takes precedence over `cwd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// A project directory, read without a session (a new one being composed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Result of `commands.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandList {
    /// Where the list was learned.
    pub origin: CommandsOrigin,
    /// The entries, terminal-only ones included (marked).
    pub commands: Vec<CommandEntry>,
    /// What the session's agent can do.
    pub capabilities: AgentCapabilities,
}

/// Parameters of `attachments.put`: either `path` of an existing file, or a
/// piece of an upload in `data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutAttachment {
    /// The session the file is for.
    pub session_id: SessionId,
    /// Absolute path of a file the engine copies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// File name; for a `path`, its own name when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A piece of the file in standard base64, at most
    /// [`MAX_ATTACHMENT_PIECE_BYTES`] decoded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// The upload a piece continues: the `id` the first piece returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<String>,
    /// Bytes of the file before this piece; checked by the engine.
    #[serde(default)]
    pub offset: u64,
    /// This piece completes the file.
    #[serde(default = "yes")]
    pub last: bool,
}

fn yes() -> bool {
    true
}

/// Parameters of `attachments.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    /// The session.
    pub session_id: SessionId,
    /// The attachment.
    pub id: String,
}

/// One agent and what Navak can do with it; element of `agents.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// The agent.
    pub agent: AgentKind,
    /// What this engine can do with its sessions.
    pub capabilities: AgentCapabilities,
    /// Whether the engine found the agent's CLI on this machine, looked up
    /// again at every `agents.list` while it is missing. Absent from an
    /// engine older than protocol 1.15: unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_found: Option<bool>,
    /// Why the CLI is not there, when `cli_found` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_problem: Option<CliProblem>,
    /// The name to show for an agent the user added (ACP); absent for the
    /// built-in ones, whose names a client knows. Added in protocol 1.41.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The command that starts an agent the user added, as typed. Added in
    /// protocol 1.41.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// For an agent the user added (ACP): whether the owner allowed it to run where
    /// the outbox cannot check every command. An added agent without it never starts.
    /// Absent for the built-in agents and from an engine older than protocol 1.42.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unguarded: Option<bool>,
}

/// Parameters of `agents.acp_remove`: forget an agent the user added. Its stored
/// sessions stay and no longer start. Answered with `true` when it was kept. Added
/// in protocol 1.42.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAgentRemove {
    /// The added agent; a built-in one is refused.
    pub agent: AgentKind,
}

/// Parameters of `agents.acp_check`: start a command as an ACP agent, ask
/// `initialize`, end it. Added in protocol 1.41.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAgentCheck {
    /// The command line, as typed: the program, then its arguments
    /// (`opencode acp`). A program with spaces in its path is quoted.
    pub command: String,
}

/// Result of `agents.acp_check`: what the agent said in its answer to
/// `initialize`. Added in protocol 1.41.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpChecked {
    /// The agent's own name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether it reads pictures.
    #[serde(default)]
    pub images: bool,
    /// Whether a stored conversation can be continued after the process ends.
    #[serde(default)]
    pub resume: bool,
    /// The id the agent would get from `agents.acp_add`.
    pub id: AgentKind,
    /// The agent may run commands without asking: ACP has no hook for Navak's
    /// outbox, so only the commands it asks about are checked. Then
    /// `agents.acp_add` needs `allow_unguarded`. Absent: assumed so.
    #[serde(default = "assumed_unasked")]
    pub runs_unasked: bool,
}

fn assumed_unasked() -> bool {
    true
}

/// Parameters of `agents.acp_add`: the command is checked again and the
/// agent kept under the id the check gave. Answered with its [`AgentInfo`].
/// Added in protocol 1.41.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAgentAdd {
    /// The command line, as in [`AcpAgentCheck`].
    pub command: String,
    /// The name to show; the agent's own name without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The owner's explicit word that the agent may run where the outbox cannot
    /// check every command ([`AcpChecked::runs_unasked`]). Without it such an agent
    /// is refused.
    #[serde(default)]
    pub allow_unguarded: bool,
}

/// Why an agent's CLI cannot be used; element of [`AgentInfo`]. Added in
/// protocol 1.15.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliProblem {
    /// Not in any of the places its installers use.
    NotFound,
    /// The path set in the engine's configuration does not point at a file.
    ConfiguredPathMissing,
    /// A reason a newer engine names and this build does not know.
    #[serde(other)]
    Other,
}

/// Parameters of `modes.list`. Added in protocol 1.15.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModesQuery {
    /// The agent.
    pub agent: AgentKind,
}

/// Result of `modes.list`: the permission modes of an agent, strictest
/// first. Added in protocol 1.15.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeList {
    /// The agent.
    pub agent: AgentKind,
    /// The modes.
    pub modes: Vec<ModeInfo>,
}

/// Parameters of `sessions.interrupt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterruptSession {
    /// The session.
    pub id: SessionId,
    /// After the stop, go on with the queue at once instead of pausing it.
    /// Added in protocol 1.7; an older engine ignores it and pauses.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resume_queue: bool,
}

/// Parameters of `sessions.configure`: the settings to change; absent ones
/// stay. Added in protocol 1.7.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigureSession {
    /// The session.
    pub id: SessionId,
    /// What to change.
    #[serde(flatten)]
    pub settings: SessionSettings,
}

/// Result of `sessions.configure`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Configured {
    /// The session as stored after the change.
    pub session: Box<Session>,
    /// For each setting named: taken by the live process now, stored for the
    /// next start, or not usable with this agent.
    pub applied: SettingsApplied,
}

/// A setting the live process of a session runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingName {
    /// The model.
    Model,
    /// The effort level.
    Effort,
    /// The permission mode.
    PermissionMode,
    /// A setting this build does not know.
    #[serde(other)]
    Other,
}

/// The settings the live process of a session runs with, beside the stored
/// ones (protocol 1.14). Present only while the session has a process.
///
/// The process starts with the stored settings; they part only after
/// `sessions.configure` changed something the process did not take at once
/// (`applied` said `next_start` or `unknown`). Then the stored value applies
/// from the next start, and this is what holds until then.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSettings {
    /// The values, in the vocabulary of the stored ones; absent means the
    /// agent's own default, as for a stored setting.
    #[serde(flatten)]
    pub settings: SessionSettings,
    /// Settings whose change the process was asked for and did not confirm:
    /// it may run under the value above or under the stored one. A client
    /// shows the stricter of the two for a permission mode.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unconfirmed: Vec<SettingName>,
}

/// Parameters of `models.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelsQuery {
    /// The agent.
    pub agent: AgentKind,
    /// The models of this provider instead of the agent's own; its runtime must be
    /// `agent`. Added in protocol 1.33: an older engine ignores it and lists the agent's
    /// models, so a client checks the version first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
}

/// Where a model list comes from.
///
/// The enum has no catch-all, so a client of 1.32 or older cannot read a word it does
/// not know: the engine sends [`ModelsSource::Provider`] and [`ModelsSource::Manual`]
/// only in answer to a query with `provider`, which such a client never sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelsSource {
    /// The agent's CLI listed them (Claude Code: the answer to `initialize`).
    Cli,
    /// A list built into the engine, used when the CLI could not be asked;
    /// `note` says why and from when the list is.
    BuiltIn,
    /// The custom provider's own model list, read from its API. Added in protocol 1.33.
    Provider,
    /// The models typed into the custom provider's description. Added in protocol 1.33.
    Manual,
}

/// Result of `models.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelList {
    /// The agent.
    pub agent: AgentKind,
    /// Where the list comes from.
    pub source: ModelsSource,
    /// When the CLI was asked (Unix ms), for a list from the CLI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<Timestamp>,
    /// Why the built-in list is used, for one that is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The models, in the agent's order.
    pub models: Vec<ModelInfo>,
    /// The provider the list is of, when the query named one. Added in protocol 1.33.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
}

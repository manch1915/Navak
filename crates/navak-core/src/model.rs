//! The domain model shared by the store, the session manager, the IPC protocol and every client.
//!
//! These types are the contract between crates: they carry no behaviour beyond
//! small conversions, and every one of them is serializable as-is.
//! Timestamps are Unix time in milliseconds, UTC.

use serde::{Deserialize, Serialize};

use crate::provider::ProviderId;

/// Unix time in milliseconds, UTC.
pub type Timestamp = i64;

/// Identifier of a Navak session. A UUID in text form, assigned by Navak.
///
/// It is not the agent's own session id: one Navak session keeps its identity
/// even when the agent forks or replaces the conversation behind it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub String);

impl SessionId {
    /// The identifier as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Identifier of a project row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectId(pub i64);

/// Identifier of a queued message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct QueueItemId(pub i64);

/// Longest agent id, in bytes.
pub const MAX_AGENT_ID_LEN: usize = 32;

/// Most distinct ids of agents other than the built-in ones one engine or
/// client process keeps; see [`AgentId`].
pub const MAX_OTHER_AGENTS: usize = 256;

/// Identifier of an agent that is not built in: an ACP agent the user added
/// (`opencode`, `gemini`). `^[a-z][a-z0-9-]{0,31}$`, never `claude`, `codex`
/// or a custom provider's `p-…`.
///
/// The text is interned once per process, so the id is a small `Copy` value
/// like the rest of [`AgentKind`] (an index into the interned names); at
/// most [`MAX_OTHER_AGENTS`] distinct ids are kept, which bounds what a
/// stream of made-up ids can hold.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AgentId(u16);

impl std::fmt::Debug for AgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a text is not an agent id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AgentIdError {
    /// Not `^[a-z][a-z0-9-]{0,31}$`, or a custom provider's `p-…`.
    #[error(
        "an agent id is 1 to 32 characters: a lower-case Latin letter, then letters, digits and `-`, not starting with `p-`"
    )]
    Malformed,
    /// More distinct ids than [`MAX_OTHER_AGENTS`].
    #[error("too many different agents")]
    TooMany,
}

static AGENT_IDS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

impl AgentId {
    /// Checks and interns `text`. The built-in names are refused: they are
    /// [`AgentKind::Claude`] and [`AgentKind::Codex`].
    ///
    /// # Errors
    /// [`AgentIdError`] when `text` is not an id, or too many ids are kept.
    pub fn parse(text: &str) -> Result<Self, AgentIdError> {
        let mut chars = text.chars();
        let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
        let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !first_ok
            || !rest_ok
            || text.len() > MAX_AGENT_ID_LEN
            || text.starts_with("p-")
            || text == "claude"
            || text == "codex"
        {
            return Err(AgentIdError::Malformed);
        }
        let mut ids = agent_ids();
        if let Some(at) = ids.iter().position(|known| *known == text) {
            return Ok(Self(at as u16));
        }
        if ids.len() >= MAX_OTHER_AGENTS {
            return Err(AgentIdError::TooMany);
        }
        // Bounded by `MAX_OTHER_AGENTS` short names for the life of the process.
        let interned: &'static str = Box::leak(text.to_owned().into_boxed_str());
        ids.push(interned);
        Ok(Self((ids.len() - 1) as u16))
    }

    /// The id as text.
    pub fn as_str(self) -> &'static str {
        // Every value was made by `parse`, which pushed its name first.
        agent_ids().get(usize::from(self.0)).copied().unwrap_or("")
    }
}

fn agent_ids() -> std::sync::MutexGuard<'static, Vec<&'static str>> {
    // A plain push: a panic cannot leave the list half-written.
    AGENT_IDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl std::fmt::Display for AgentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which agent CLI drives a session: one of the two built in, or another
/// agent that speaks ACP ([`AgentId`]). On the wire and in the store it is
/// the agent's id as text (`claude`, `codex`, `opencode`), so a third agent
/// changes neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind {
    /// Anthropic's Claude Code CLI.
    Claude,
    /// OpenAI's Codex CLI.
    Codex,
    /// Any other agent, run through ACP; what it can do comes from its
    /// answer to `initialize`.
    Other(AgentId),
}

impl Serialize for AgentKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AgentKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<'de, str>::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

impl std::fmt::Display for AgentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AgentKind {
    /// The agent's id as text: what the wire and the store carry.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Other(id) => id.as_str(),
        }
    }

    /// The agent of an id.
    ///
    /// # Errors
    /// [`AgentIdError`] when `text` is neither built in nor an [`AgentId`].
    pub fn parse(text: &str) -> Result<Self, AgentIdError> {
        match text {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            other => AgentId::parse(other).map(Self::Other),
        }
    }

    /// Whether this is Claude Code or Codex, which Navak drives through
    /// their own adapters.
    pub fn is_builtin(self) -> bool {
        !matches!(self, Self::Other(_))
    }

    /// What this build of Navak can do with sessions of this agent; a client
    /// hides what is not there. For another agent: nothing beyond a turn,
    /// until its answer to `initialize` says more (the engine's
    /// `agents.list`).
    pub fn capabilities(self) -> AgentCapabilities {
        match self {
            Self::Other(_) => AgentCapabilities::default(),
            Self::Claude => AgentCapabilities {
                steer: true,
                images: true,
                files: true,
                live_model_switch: true,
                commands: true,
            },
            // Checked live with Codex 0.173.0 (`docs/protocol-codex.md`):
            // `turn/steer` and pictures as `localImage`. Codex has no list
            // of commands Navak reads, and other files are not sent to it.
            Self::Codex => AgentCapabilities {
                steer: true,
                images: true,
                ..AgentCapabilities::default()
            },
        }
    }
}

/// What Navak can do with an agent's sessions. Every flag describes this
/// engine together with the agent, not the agent alone: a feature the CLI has
/// and the engine does not drive yet is `false`. Added in protocol 1.6.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentCapabilities {
    /// A message can be delivered into the running turn (`sessions.send`
    /// with `steer`).
    pub steer: bool,
    /// Pictures can be attached to a message.
    pub images: bool,
    /// Other files can be attached to a message.
    pub files: bool,
    /// The model of a live session can be changed without restarting it.
    pub live_model_switch: bool,
    /// `commands.list` knows the agent's slash commands and skills.
    pub commands: bool,
}

/// Settings of a session that can change after it was created. `None`
/// leaves a value as it is. Added in protocol 1.7.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSettings {
    /// Model alias or id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Effort level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Permission mode in the agent's vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// MCP profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_profile: Option<String>,
}

impl SessionSettings {
    /// Nothing to change.
    pub fn is_empty(&self) -> bool {
        self.model.is_none()
            && self.effort.is_none()
            && self.permission_mode.is_none()
            && self.mcp_profile.is_none()
    }
}

/// How much a permission mode lets the agent do without asking; element of
/// [`ModeInfo`]. Added in protocol 1.15.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeDanger {
    /// Asks before it changes files or runs a command that is not settled.
    Safe,
    /// Changes files or decides on commands without asking, within limits.
    Elevated,
    /// Anything, without asking and without a sandbox. Only for folders that
    /// may be lost.
    Dangerous,
    /// A level a newer engine names and this build does not know; a client
    /// shows it like [`ModeDanger::Dangerous`].
    #[serde(other)]
    Unknown,
}

/// One permission mode of an agent; element of `modes.list`. Added in
/// protocol 1.15.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeInfo {
    /// The name stored as a session's `permission_mode` and sent to
    /// `sessions.configure`, in the agent's vocabulary.
    pub name: String,
    /// One line on what the mode lets the agent do, in English; a client
    /// with its own wording picks it by `name`.
    pub description: String,
    /// How much it lets the agent do without asking.
    pub danger: ModeDanger,
    /// The mode a session without a chosen one runs in.
    #[serde(default, skip_serializing_if = "is_false")]
    pub default: bool,
}

/// When a changed setting takes effect. Added in protocol 1.7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingApplied {
    /// The live process took it now.
    Now,
    /// Stored; the next process of the session starts with it.
    NextStart,
    /// Sent to the live process, which did not answer in time: it may or may
    /// not be in effect there. The stored value applies from the next start.
    Unknown,
    /// This agent cannot use it.
    Unsupported,
}

/// What happened to each setting a change named; absent for those it did
/// not name. Added in protocol 1.7.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsApplied {
    /// The model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<SettingApplied>,
    /// The effort level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<SettingApplied>,
    /// The permission mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<SettingApplied>,
    /// The MCP profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_profile: Option<SettingApplied>,
}

/// How far a request to stop the running turn got. Added in protocol 1.7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptState {
    /// Written to the agent; the turn has not ended yet.
    Requested,
    /// The turn ended (or the process did).
    Confirmed,
    /// The turn did not end within the engine's wait (10 s); it may still.
    TimedOut,
}

/// One model an agent offers, and the effort levels it takes. Added in
/// protocol 1.7.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// What to pass as `model` (`sessions.create`, `sessions.configure`):
    /// an alias such as `sonnet`, or a full model id.
    pub value: String,
    /// Name to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// The model id the alias stands for today, when the agent said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    /// One line about it, in the agent's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Effort levels the model takes; empty when it takes none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<String>,
}

/// What an attachment becomes for the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    /// A picture the model sees: PNG, JPEG, GIF or WebP, told by its bytes.
    Image,
    /// Any other file; the agent gets its path and reads it itself.
    File,
}

/// A file a client handed to the engine for a later message. The bytes stay
/// in the engine's attachment store; messages and events carry this
/// reference only. Added in protocol 1.6.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Opaque id within its session.
    pub id: String,
    /// File name, as given and cleaned of characters Windows forbids.
    pub name: String,
    /// Picture or other file.
    pub kind: AttachmentKind,
    /// MIME type: from the signature for pictures, from the extension otherwise.
    pub media_type: String,
    /// Size in bytes (received so far, while `pending`).
    pub bytes: u64,
    /// Width in pixels of a picture, when its header could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height in pixels of a picture, when its header could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// The upload is not finished; the attachment cannot be sent yet.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending: bool,
}

impl Attachment {
    /// Id of the one reference that stands for attachments the engine could
    /// not read back from its database: the message keeps it, so it is not
    /// sent without the files it was meant to carry.
    pub const UNREADABLE_ID: &'static str = "unreadable";

    /// The stand-in for unreadable attachment references.
    pub fn unreadable() -> Self {
        Self {
            id: Self::UNREADABLE_ID.to_owned(),
            name: "attachments that could not be read".to_owned(),
            kind: AttachmentKind::File,
            media_type: "application/octet-stream".to_owned(),
            bytes: 0,
            width: None,
            height: None,
            pending: false,
        }
    }
}

/// Whether a menu entry is a command or a skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandKind {
    /// A slash command: built in, from a plugin, or a command file.
    Command,
    /// A skill (`SKILL.md`).
    Skill,
}

/// Where a command or skill comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandSource {
    /// The project's `.claude` directory.
    Project,
    /// The user's agent configuration directory.
    User,
    /// Reported by the agent without a file Navak could find: built in, or
    /// from a plugin.
    Agent,
    /// A source this build does not know, kept verbatim.
    #[serde(untagged)]
    Other(String),
}

/// One entry of the `/` menu. Added in protocol 1.6.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandEntry {
    /// What the user types after `/`.
    pub name: String,
    /// Command or skill.
    pub kind: CommandKind,
    /// One line about what it does, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Hint for the arguments, e.g. `[issue-number]`, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    /// Where it comes from.
    pub source: CommandSource,
    /// Works only in the agent's own terminal interface; a client hides it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub terminal_only: bool,
}

/// Where a list of commands was learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandsOrigin {
    /// From the running agent process.
    Live,
    /// From the last process of the session in this engine run; the process
    /// is gone, so the list may be stale.
    Remembered,
    /// Read from the command and skill directories, without a process:
    /// built-in and plugin commands are missing.
    Scanned,
}

/// Where a session is in its lifecycle.
///
/// ```text
/// Asleep --message--> Waking --ready--> Active --turn ends--> Idle --timeout--> Asleep
///                                          ^------message-------'
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// No process exists. The conversation lives in the agent's files and costs no memory.
    Asleep,
    /// A process is starting in order to deliver a message.
    Waking,
    /// A process is alive and a turn is running.
    Active,
    /// A process is alive and waiting for the next message.
    Idle,
    /// The last attempt to start or use the process failed; see the session's last error.
    Failed,
}

impl SessionState {
    /// Whether an agent process exists (or is being created) in this state.
    pub fn has_process(self) -> bool {
        matches!(self, Self::Waking | Self::Active | Self::Idle)
    }
}

/// How a session competes for the limited number of live processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionClass {
    /// Started and watched by the user.
    Interactive,
    /// Started by automation; throttled separately so it never starves interactive work.
    Background,
}

/// How Navak came to know about a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOrigin {
    /// Created through Navak.
    Navak,
    /// Found in the agent's own history on disk.
    Imported,
}

/// A directory that sessions run in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Row identifier.
    pub id: ProjectId,
    /// Absolute path of the directory, as the agent reported it.
    pub path: String,
    /// Short display name, by default the last path component.
    pub name: String,
    /// Why the list keeps the project out of sight by default; `None` for a
    /// real project. Absent from an engine older than protocol 1.43.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<HiddenReason>,
}

impl Project {
    /// Qualify duplicate project names within each visibility group with their parent folder.
    pub fn qualify_names(projects: &mut [Self]) {
        let mut seen: std::collections::HashMap<(bool, String), usize> =
            std::collections::HashMap::new();
        for project in projects.iter() {
            *seen
                .entry((project.hidden.is_some(), project.name.to_lowercase()))
                .or_default() += 1;
        }
        for project in projects {
            let shared = seen
                .get(&(project.hidden.is_some(), project.name.to_lowercase()))
                .is_some_and(|n| *n > 1);
            if shared && let Some(parent) = parent_name(&project.path) {
                project.name = format!("{} ({parent})", project.name);
            }
        }
    }
}

/// The name of the folder that holds `path`.
fn parent_name(path: &str) -> Option<&str> {
    let mut parts = path.split(['\\', '/']).filter(|part| !part.is_empty());
    parts.next_back()?;
    parts.next_back()
}

/// Why a project folder is noise rather than a project of the user's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HiddenReason {
    /// The folder no longer exists.
    Missing,
    /// The folder is under a temporary directory (`%TEMP%`, a `.tmp*`
    /// folder of a test run).
    Temporary,
    /// An agent's scratch workspace.
    Scratch,
}

/// Everything Navak knows about one session without reading its transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// Navak's identifier of the session.
    pub id: SessionId,
    /// Agent CLI that drives the session.
    pub agent: AgentKind,
    /// The agent's own identifier, used to resume. Absent until the agent reports it.
    pub agent_session_id: Option<String>,
    /// Project the session belongs to.
    pub project_id: ProjectId,
    /// Working directory of the agent process.
    pub cwd: String,
    /// Display title.
    pub title: String,
    /// Lifecycle state.
    pub state: SessionState,
    /// Scheduling class.
    pub class: SessionClass,
    /// How Navak learned about the session.
    pub origin: SessionOrigin,
    /// Model alias or id, when chosen explicitly.
    pub model: Option<String>,
    /// Effort level, when chosen explicitly.
    pub effort: Option<String>,
    /// Permission mode in the agent's vocabulary, when chosen explicitly.
    pub permission_mode: Option<String>,
    /// Path of the agent's transcript file, when known.
    pub transcript_path: Option<String>,
    /// Message of the failure that put the session into [`SessionState::Failed`].
    pub last_error: Option<String>,
    /// What `last_error` is about, as a code a client can act on; absent when
    /// there is no error or it has no code. Read from `last_error` itself
    /// ([`FailureCode::of_last_error`]), so it lives exactly as long as the
    /// text. Added in protocol 1.15.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureCode>,
    /// When the session was created.
    pub created_at: Timestamp,
    /// When the last message was sent or received.
    pub last_activity_at: Timestamp,
    /// How many messages wait in the queue.
    pub queued: u32,
    /// MCP profile: which of the gateway's servers the session sees. Absent:
    /// the engine's default profile (sessions found in history, and rows
    /// stored before profiles existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_profile: Option<String>,
    /// The title the user gave the session; while set, it is also `title`.
    /// Absent: `title` is the automatic one (from the first message or the
    /// agent's history). Added in protocol 1.4, like the fields below.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    /// Kept at the top of the list by the user.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    /// Moved out of the everyday list by the user.
    #[serde(default, skip_serializing_if = "is_false")]
    pub archived: bool,
    /// When a turn finished that the user has not looked at yet; absent once
    /// the session is marked read or gets a new message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_since: Option<Timestamp>,
    /// The git worktree the session was created in; its `path` is also the
    /// session's `cwd`. Absent for a session that works in a folder of its
    /// own choosing. Added in protocol 1.17.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<SessionWorktree>,
    /// The session this one took over through `sessions.handoff`; absent for
    /// any other. Added in protocol 1.18.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_from: Option<SessionId>,
    /// The custom provider the session runs on; its runtime is `agent`.
    /// Absent: the built-in provider of `agent` (the user's own sign-in).
    /// Added in protocol 1.33.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
}

impl Session {
    /// The provider the session runs on: its custom one, or the built-in
    /// provider of its agent.
    pub fn effective_provider(&self) -> ProviderId {
        self.provider
            .clone()
            .unwrap_or_else(|| ProviderId::builtin(self.agent))
    }
}

/// The git worktree a session was created in. Added in protocol 1.17.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionWorktree {
    /// The worktree's folder; the session's `cwd`.
    pub path: String,
    /// Top folder of the repository it was made from.
    pub repo: String,
    /// Its branch, `navak/<id>-<slug>`.
    pub branch: String,
    /// Full hash of the commit it started from: the base of its review diff.
    pub base: String,
}

/// What the user decided about one hunk of a diff. Added in protocol 1.17.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HunkMark {
    /// Accepted: put into the index.
    Accepted,
    /// Rejected: taken out of the working tree.
    Rejected,
}

/// What a session's failure is about, beside the text of its `last_error`,
/// so a client can offer the fix without reading the words. Added in
/// protocol 1.15.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCode {
    /// Codex's Windows sandbox is not set up, so a session whose mode runs
    /// commands in it cannot start; the full-access mode or Codex's own
    /// setup helps.
    CodexSandboxNotReady,
    /// The agent's CLI was not found on this machine, or not at the
    /// configured path.
    AgentNotFound,
    /// The session's custom provider was deleted; it does not start until it
    /// is moved to another provider (`sessions.set_provider`) or handed over.
    /// Added in protocol 1.33.
    ProviderRemoved,
    /// No key is stored for the session's custom provider. Added in protocol
    /// 1.33.
    ProviderKeyMissing,
    /// The stored key of the session's custom provider was entered for
    /// another address; the key must be entered again. Added in protocol 1.33.
    ProviderAddressChanged,
    /// The installed Claude Code is too old to keep a custom provider's key from
    /// the commands it runs; it must be updated. Added in protocol 1.33.
    ProviderCliTooOld,
    /// A code a newer engine names and this build does not know.
    #[serde(other)]
    Other,
}

/// Words of `navak_agents::Error::SandboxNotReady`. The engine writes that
/// text itself, and a test there pins it to [`FailureCode::of_last_error`].
pub const SANDBOX_NOT_READY_WORDS: &str = "Windows sandbox is not set up";

/// Words of `navak_agents::Error::NotFound` (looked in the usual places).
pub const AGENT_NOT_FOUND_WORDS: &str = "executable not found; looked in";

/// Words of `navak_agents::Error::ExplicitPathMissing` (a configured path).
pub const CONFIGURED_PATH_MISSING_WORDS: &str = "configured executable";

/// Words of the failure of a session whose custom provider was deleted. The
/// engine writes that text itself.
pub const PROVIDER_REMOVED_WORDS: &str = "the session's provider was removed";

/// Words of the failure of a session whose custom provider has no key.
pub const PROVIDER_KEY_MISSING_WORDS: &str = "no key is stored for the session's provider";

/// Words of the failure of a session whose provider's key was entered for
/// another address.
pub const PROVIDER_ADDRESS_CHANGED_WORDS: &str =
    "the key of the session's provider was entered for another address";

/// Words of the failure of a session on a custom provider whose agent CLI is
/// too old to keep the key from the commands it runs.
pub const PROVIDER_CLI_TOO_OLD_WORDS: &str = "is too old to run a custom provider safely";

/// Words of a refused handoff: the custom provider of the session handed over does not
/// run the agent it goes to. Nothing is handed over to the agent's own sign-in instead.
pub const PROVIDER_OTHER_AGENT_WORDS: &str = "the session's provider does not run this agent";

impl FailureCode {
    /// The code of a session's `last_error`, which the engine wrote from
    /// its own error; `None` for an error without one.
    ///
    /// # Examples
    /// ```
    /// use navak_core::model::FailureCode;
    ///
    /// let text = "Codex's Windows sandbox is not set up (status notConfigured); …";
    /// assert_eq!(FailureCode::of_last_error(Some(text)), Some(FailureCode::CodexSandboxNotReady));
    /// assert_eq!(FailureCode::of_last_error(Some("exited with code 1")), None);
    /// ```
    pub fn of_last_error(last_error: Option<&str>) -> Option<Self> {
        let text = last_error?;
        if text.contains(SANDBOX_NOT_READY_WORDS) {
            Some(Self::CodexSandboxNotReady)
        } else if text.contains(PROVIDER_REMOVED_WORDS) {
            Some(Self::ProviderRemoved)
        } else if text.contains(PROVIDER_KEY_MISSING_WORDS) {
            Some(Self::ProviderKeyMissing)
        } else if text.contains(PROVIDER_ADDRESS_CHANGED_WORDS) {
            Some(Self::ProviderAddressChanged)
        } else if text.contains(PROVIDER_CLI_TOO_OLD_WORDS) {
            Some(Self::ProviderCliTooOld)
        } else if text.contains(AGENT_NOT_FOUND_WORDS)
            || (text.contains(CONFIGURED_PATH_MISSING_WORDS) && text.contains("does not exist"))
        {
            Some(Self::AgentNotFound)
        } else {
            None
        }
    }
}

// Skipping `false` keeps the rows of 1.3 peers byte-for-byte what they were.
fn is_false(value: &bool) -> bool {
    !*value
}

/// Why a session wants the user. Unknown reasons from a newer engine are kept
/// verbatim, so adding one (an agent question, a permission request) does not
/// break older clients.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionReason {
    /// A turn finished and the user has not looked at the session since.
    TurnFinished,
    /// A turn or the session's process ended in a failure the user did not
    /// ask for (the agent reported a failed turn, the process died or could
    /// not start).
    Failed,
    /// A turn waits for the user to allow a tool or approve a plan. Added in
    /// protocol 1.8; a 1.7 client reads it as an unknown reason.
    Permission,
    /// A turn waits for the user to answer a question. Added in protocol 1.8.
    Question,
    /// A reason this build does not know.
    #[serde(untagged)]
    Other(String),
}

/// The session wants the user: why, and since when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attention {
    /// Why.
    pub reason: AttentionReason,
    /// Since when; the list shows the longest-waiting first.
    pub since: Timestamp,
}

/// What one row of the session list needs, and nothing more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    /// Navak's identifier of the session.
    pub id: SessionId,
    /// Agent CLI that drives the session.
    pub agent: AgentKind,
    /// Project the session belongs to.
    pub project_id: ProjectId,
    /// Display title: the user's own when set, otherwise the automatic one.
    pub title: String,
    /// Lifecycle state.
    pub state: SessionState,
    /// Present when the session wants the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<Attention>,
    /// Kept at the top of the list by the user.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    /// Moved out of the everyday list by the user.
    #[serde(default, skip_serializing_if = "is_false")]
    pub archived: bool,
    /// When the session was created.
    pub created_at: Timestamp,
    /// When the last message was sent or received.
    pub last_activity_at: Timestamp,
    /// One short line for the row: the error of a failed session, otherwise
    /// the start of the last finished answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// The custom provider the session runs on; absent: the built-in one of
    /// `agent`. Added in protocol 1.33.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
}

/// The order of the session list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryOrder {
    /// Most recently active first. A session that becomes active while a
    /// client pages through the list moves ahead of the cursor; its change
    /// arrives as an event instead.
    #[default]
    Activity,
    /// Most recently created first. The key never changes, so a walk over
    /// the pages visits every session that existed when it began exactly once.
    Created,
}

/// What is needed to create a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSession {
    /// Agent CLI to drive.
    pub agent: AgentKind,
    /// Working directory; its project is created on demand.
    pub cwd: String,
    /// Display title. Derived from the first message when absent.
    pub title: Option<String>,
    /// Scheduling class.
    pub class: SessionClass,
    /// Model alias or id.
    pub model: Option<String>,
    /// Effort level.
    pub effort: Option<String>,
    /// Permission mode in the agent's vocabulary.
    pub permission_mode: Option<String>,
    /// MCP profile. Absent: the engine's default profile (`mcp.default_profile`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_profile: Option<String>,
    /// The custom provider to run on; its runtime must be `agent`. Absent: the
    /// built-in provider of `agent`. Added in protocol 1.33: an older engine
    /// ignores it and would run the session on the user's own sign-in, so a
    /// client checks the version first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderId>,
}

/// Delivery state of a queued message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueStatus {
    /// Waiting for its turn.
    Queued,
    /// Handed to the agent; its turn is running.
    Sending,
    /// The turn it started has finished.
    Done,
    /// The engine stopped while the turn was running. Never re-sent automatically,
    /// because the agent may already have acted on it.
    Interrupted,
    /// Removed by the user before it was sent.
    Cancelled,
}

/// How a queued message reaches the agent. Added in protocol 1.7.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    /// Waits for the running turn to end and starts a turn of its own.
    #[default]
    AfterTurn,
    /// Goes into the running turn: the agent reads it once its current tool
    /// calls finish (Claude Code), or in a turn of its own if the turn ends
    /// first.
    Steer,
}

impl DeliveryMode {
    /// `true` for [`DeliveryMode::Steer`].
    pub fn is_steer(self) -> bool {
        self == Self::Steer
    }
}

/// One message waiting to be (or already) delivered to a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    /// Row identifier.
    pub id: QueueItemId,
    /// Session the message is for.
    pub session_id: SessionId,
    /// Order within the session's queue; lower goes first.
    pub position: i64,
    /// The message text.
    pub text: String,
    /// Delivery state.
    pub status: QueueStatus,
    /// When the message was queued.
    pub created_at: Timestamp,
    /// Files sent with the message, by reference. Added in protocol 1.6.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    /// After the running turn, or into it. Added in protocol 1.7; an older
    /// engine does not send it, which means `after_turn`.
    #[serde(default)]
    pub delivery: DeliveryMode,
    /// When the message was written to the agent's input. Added in protocol 1.7.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<Timestamp>,
    /// When the agent reported taking the message into a turn (Claude Code's
    /// `command_lifecycle` `started`). Added in protocol 1.7.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<Timestamp>,
}

/// One operating-system process that belongs to a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    /// Process identifier.
    pub pid: u32,
    /// Identifier of the parent process.
    pub parent_pid: u32,
    /// Executable file name.
    pub name: String,
    /// Physical memory in use, in bytes.
    pub working_set_bytes: u64,
    /// Memory committed privately to the process, in bytes.
    pub private_bytes: u64,
    /// Physical memory only this process uses (its working set without pages
    /// shared with other processes), in bytes. Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_working_set_bytes: Option<u64>,
    /// Processor time the process has used so far, user and kernel together,
    /// in milliseconds. Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_time_ms: Option<u64>,
    /// When the process was created, as `FILETIME` ticks (100 ns since 1601): with the pid,
    /// what names this process and no later one that reuses its pid. Added in protocol 1.41.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<u64>,
}

/// What `sessions.kill` did. Added in protocol 1.11.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KillOutcome {
    /// The session's processes were terminated and are gone.
    Killed,
    /// The session had no process: asleep, failed, or already killed.
    /// Nothing changed.
    NotRunning,
    /// The session had no process yet but waited for a process slot to
    /// start one; the wait ended and its queue is paused.
    StartCancelled,
}

/// What a set of processes costs together. Added in protocol 1.11.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceTotals {
    /// Number of processes counted.
    pub processes: u32,
    /// Sum of their working sets, in bytes. Pages shared between them are
    /// counted once per process.
    pub working_set_bytes: u64,
    /// Sum of their private working sets, in bytes: what closing all of them
    /// would give back at least.
    pub private_working_set_bytes: u64,
    /// Sum of their private commit, in bytes.
    pub private_bytes: u64,
    /// Sum of their processor time so far, in milliseconds.
    pub cpu_time_ms: u64,
}

impl ResourceTotals {
    /// The totals of `processes`. A process without a private working set
    /// counts with none.
    pub fn of<'a>(processes: impl IntoIterator<Item = &'a ProcessInfo>) -> Self {
        processes
            .into_iter()
            .fold(Self::default(), |mut totals, process| {
                totals.add_process(process);
                totals
            })
    }

    /// Counts one more process.
    pub fn add_process(&mut self, process: &ProcessInfo) {
        self.processes = self.processes.saturating_add(1);
        self.working_set_bytes = self
            .working_set_bytes
            .saturating_add(process.working_set_bytes);
        self.private_working_set_bytes = self
            .private_working_set_bytes
            .saturating_add(process.private_working_set_bytes.unwrap_or(0));
        self.private_bytes = self.private_bytes.saturating_add(process.private_bytes);
        self.cpu_time_ms = self
            .cpu_time_ms
            .saturating_add(process.cpu_time_ms.unwrap_or(0));
    }

    /// Adds `other` to these totals.
    pub fn add(&mut self, other: &Self) {
        self.processes = self.processes.saturating_add(other.processes);
        self.working_set_bytes = self
            .working_set_bytes
            .saturating_add(other.working_set_bytes);
        self.private_working_set_bytes = self
            .private_working_set_bytes
            .saturating_add(other.private_working_set_bytes);
        self.private_bytes = self.private_bytes.saturating_add(other.private_bytes);
        self.cpu_time_ms = self.cpu_time_ms.saturating_add(other.cpu_time_ms);
    }
}

/// Processor accounting of a session's job object: every process that ever
/// ran in it, including those that have exited. Added in protocol 1.11.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobAccounting {
    /// Processor time of every process the job ever held, user and kernel,
    /// in milliseconds.
    pub cpu_time_ms: u64,
    /// Processes in the job right now.
    pub active_processes: u32,
    /// Processes the job has held since it was created.
    pub total_processes: u32,
}

/// The process tree of one session and what it costs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionResources {
    /// Session the processes belong to.
    pub session_id: SessionId,
    /// Every process in the session's tree, root first.
    pub processes: Vec<ProcessInfo>,
    /// What the session's job object counted, when the session's process
    /// runs in one. Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobAccounting>,
}

impl SessionResources {
    /// Total physical memory of the tree, in bytes.
    pub fn working_set_bytes(&self) -> u64 {
        self.processes.iter().map(|p| p.working_set_bytes).sum()
    }

    /// Totals of the tree.
    pub fn totals(&self) -> ResourceTotals {
        ResourceTotals::of(&self.processes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_process_should_be_false_only_when_no_process_can_exist() {
        let without: Vec<_> = [
            SessionState::Asleep,
            SessionState::Waking,
            SessionState::Active,
            SessionState::Idle,
            SessionState::Failed,
        ]
        .into_iter()
        .filter(|state| !state.has_process())
        .collect();

        assert_eq!(without, [SessionState::Asleep, SessionState::Failed]);
    }

    #[test]
    fn session_id_should_serialize_as_a_plain_string() {
        let json = serde_json::to_string(&SessionId("abc".to_owned())).unwrap();

        assert_eq!(json, "\"abc\"");
    }

    #[test]
    fn an_unknown_attention_reason_should_be_kept_verbatim() {
        let parsed: AttentionReason = serde_json::from_str("\"agent_question\"").unwrap();

        assert_eq!(parsed, AttentionReason::Other("agent_question".to_owned()));
    }

    #[test]
    fn a_session_from_a_1_3_engine_should_read_with_list_defaults() {
        let line = serde_json::json!({
            "id": "s", "agent": "claude", "agent_session_id": null, "project_id": 1,
            "cwd": "C:\\p", "title": "t", "state": "idle", "class": "interactive",
            "origin": "navak", "model": null, "effort": null, "permission_mode": null,
            "transcript_path": null, "last_error": null, "created_at": 1,
            "last_activity_at": 2, "queued": 0
        });

        let session: Session = serde_json::from_value(line).unwrap();

        assert_eq!(
            (
                session.pinned,
                session.archived,
                session.custom_title,
                session.unread_since
            ),
            (false, false, None, None)
        );
    }

    fn session_line() -> serde_json::Value {
        serde_json::json!({
            "id": "s", "agent": "claude", "agent_session_id": null, "project_id": 1,
            "cwd": "C:\\p", "title": "t", "state": "idle", "class": "interactive",
            "origin": "navak", "model": null, "effort": null, "permission_mode": null,
            "transcript_path": null, "last_error": null, "created_at": 1,
            "last_activity_at": 2, "queued": 0
        })
    }

    #[test]
    fn a_session_from_a_1_32_engine_should_run_on_the_built_in_provider() {
        let line = session_line();

        let session: Session = serde_json::from_value(line.clone()).unwrap();

        assert_eq!(session.provider, None);
        assert_eq!(session.effective_provider().as_str(), "claude");
        assert_eq!(serde_json::to_value(&session).unwrap(), line);
    }

    #[test]
    fn a_session_on_a_custom_provider_should_name_it() {
        let mut line = session_line();
        line["provider"] = serde_json::json!("p-deepseek");

        let session: Session = serde_json::from_value(line.clone()).unwrap();

        assert_eq!(session.effective_provider().as_str(), "p-deepseek");
        assert_eq!(serde_json::to_value(&session).unwrap(), line);
    }

    #[test]
    fn provider_failures_should_be_read_from_their_words_and_unknown_codes_kept_apart() {
        let cases = [
            (PROVIDER_REMOVED_WORDS, FailureCode::ProviderRemoved),
            (PROVIDER_KEY_MISSING_WORDS, FailureCode::ProviderKeyMissing),
            (
                PROVIDER_ADDRESS_CHANGED_WORDS,
                FailureCode::ProviderAddressChanged,
            ),
            (PROVIDER_CLI_TOO_OLD_WORDS, FailureCode::ProviderCliTooOld),
        ];

        for (words, code) in cases {
            let text = format!("cannot start: {words} (p-x)");
            assert_eq!(FailureCode::of_last_error(Some(&text)), Some(code));
        }
        assert_eq!(
            serde_json::to_value(FailureCode::ProviderAddressChanged).unwrap(),
            "provider_address_changed"
        );
        assert_eq!(
            serde_json::to_value(FailureCode::ProviderCliTooOld).unwrap(),
            "provider_cli_too_old"
        );
        let later: FailureCode = serde_json::from_str("\"provider_suspended\"").unwrap();
        assert_eq!(later, FailureCode::Other);
    }

    #[test]
    fn working_set_bytes_should_sum_the_tree() {
        let process = |bytes| ProcessInfo {
            pid: 1,
            parent_pid: 0,
            name: "p".to_owned(),
            working_set_bytes: bytes,
            private_bytes: 0,
            private_working_set_bytes: None,
            cpu_time_ms: None,
            created_at: None,
        };
        let resources = SessionResources {
            session_id: SessionId("s".to_owned()),
            processes: vec![process(10), process(32)],
            job: None,
        };

        assert_eq!(resources.working_set_bytes(), 42);
    }

    #[test]
    fn totals_should_sum_every_field_and_count_missing_values_as_zero() {
        let process = |ws, pws, cpu| ProcessInfo {
            pid: 1,
            parent_pid: 0,
            name: "p".to_owned(),
            working_set_bytes: ws,
            private_bytes: ws * 2,
            private_working_set_bytes: pws,
            cpu_time_ms: cpu,
            created_at: None,
        };

        let totals = ResourceTotals::of(&[process(10, Some(4), Some(7)), process(5, None, None)]);

        assert_eq!(
            totals,
            ResourceTotals {
                processes: 2,
                working_set_bytes: 15,
                private_working_set_bytes: 4,
                private_bytes: 30,
                cpu_time_ms: 7,
            }
        );
    }

    #[test]
    fn a_process_from_a_1_10_engine_should_read_without_the_new_fields() {
        let line = serde_json::json!({
            "pid": 1, "parent_pid": 0, "name": "claude.exe",
            "working_set_bytes": 10, "private_bytes": 20
        });

        let process: ProcessInfo = serde_json::from_value(line).unwrap();

        assert_eq!(
            (process.private_working_set_bytes, process.cpu_time_ms),
            (None, None)
        );
    }

    #[test]
    fn an_agent_should_be_its_id_as_text_on_the_wire_built_in_or_not() {
        for text in ["claude", "codex", "opencode"] {
            let agent: AgentKind = serde_json::from_value(serde_json::json!(text)).unwrap();
            assert_eq!(
                serde_json::to_value(agent).unwrap(),
                serde_json::json!(text)
            );
            assert_eq!(agent.as_str(), text);
        }
        assert_eq!(AgentKind::parse("claude"), Ok(AgentKind::Claude));
        let other = AgentKind::parse("opencode").unwrap();
        assert!(!other.is_builtin());
        assert_eq!(AgentKind::parse("opencode"), Ok(other));
        assert_eq!(other.capabilities(), AgentCapabilities::default());
        for bad in ["", "Open", "p-deepseek", "a b", &"x".repeat(33)] {
            assert!(AgentKind::parse(bad).is_err(), "{bad}");
        }
    }
}

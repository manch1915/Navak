//! The outbox: actions that leave the machine on the owner's behalf (a push, a pull
//! request, a message, a deploy) wait here until a person decides.
//!
//! An [`OutboxEntry`] goes through [`OutboxState`]s by [`OutboxStep`]s, and only along
//! the table in [`next_state`]: waiting → approved → sending → sent or failed; waiting →
//! rejected; waiting → expired; failed → approved again, only by a person's retry. The text can be edited only while the entry waits, and the
//! entry then remembers that it was edited. Any other step is a [`TransitionError`], never
//! a silent no-op.
//!
//! Only the engine creates entries. The text, the recipient and the translation are the
//! owner's data: [`OutboxEntry`]'s `Debug` shows their sizes, never their contents, and no
//! error of this module carries them.

use serde::{Deserialize, Serialize};

use crate::model::{SessionId, Timestamp};

/// A desktop-reviewed upload of one immutable artifact version.
pub const ARTIFACT_PUBLISH_CLASS: &str = "artifact_publish";
/// Desktop review of one session's access to a specific development server log.
pub const PREVIEW_LOG_CLASS: &str = "preview_log_read";

/// Longest text (a message, a command line) an entry holds, in bytes.
pub const MAX_OUTBOX_TEXT_BYTES: usize = 256 * 1024;
/// Longest recipient (an address, a remote, a chat) an entry holds, in bytes.
pub const MAX_OUTBOX_RECIPIENT_BYTES: usize = 4 * 1024;
/// Longest working folder of a command an entry holds, in bytes.
pub const MAX_OUTBOX_CWD_BYTES: usize = 4 * 1024;
/// Longest class name, in bytes.
pub const MAX_OUTBOX_CLASS_BYTES: usize = 64;
/// Longest idempotency key or operation id, in bytes.
pub const MAX_OUTBOX_KEY_BYTES: usize = 128;
/// How long an entry may wait for a decision, in milliseconds; an older waiting entry
/// expires instead of being approved.
pub const OUTBOX_PENDING_TTL_MS: Timestamp = 7 * 24 * 60 * 60 * 1000;

/// Where an entry stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxState {
    /// Waits for a person's decision.
    Pending,
    /// Approved; nothing has been sent yet.
    Approved,
    /// Marked as being sent before the send began. An entry the engine finds in this
    /// state after a restart is not sent again: it becomes failed (`interrupted`).
    Sending,
    /// Sent.
    Sent,
    /// The send failed, or its outcome is unknown; see [`OutboxEntry::failure`].
    Failed,
    /// Rejected by a person.
    Rejected,
    /// Waited longer than [`OUTBOX_PENDING_TTL_MS`].
    Expired,
    /// A state of a later engine.
    #[serde(other)]
    Other,
}

impl OutboxState {
    /// The stored and wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
            Self::Other => "other",
        }
    }

    /// The state of a name; [`OutboxState::Other`] for a name this build does not know.
    pub fn parse(text: &str) -> Self {
        match text {
            "pending" => Self::Pending,
            "approved" => Self::Approved,
            "sending" => Self::Sending,
            "sent" => Self::Sent,
            "failed" => Self::Failed,
            "rejected" => Self::Rejected,
            "expired" => Self::Expired,
            _ => Self::Other,
        }
    }

    /// Whether no step leads out of this state.
    pub fn is_final(self) -> bool {
        !TRANSITIONS.iter().any(|(from, _, _)| *from == self)
    }
}

/// What moves an entry from one state to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxStep {
    /// The engine put the entry in the outbox. Only in the log: it has no `from` state.
    Create,
    /// A person approved it.
    Approve,
    /// A person rejected it.
    Reject,
    /// It waited too long.
    Expire,
    /// A person changed its text; the state stays.
    Edit,
    /// The engine marks it as being sent, right before sending.
    Send,
    /// The engine saw it sent.
    Sent,
    /// The send failed, or was cut short.
    Fail,
    /// A person asked to carry out a failed entry once more. Added in protocol 1.28.
    Retry,
    /// A person dismissed the prompt in Telegram. Log only; the entry still waits.
    Postpone,
    /// A step of a later engine.
    #[serde(other)]
    Other,
}

impl OutboxStep {
    /// The stored and wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Approve => "approve",
            Self::Reject => "reject",
            Self::Expire => "expire",
            Self::Edit => "edit",
            Self::Send => "send",
            Self::Sent => "sent",
            Self::Fail => "fail",
            Self::Retry => "retry",
            Self::Postpone => "postpone",
            Self::Other => "other",
        }
    }

    /// The step of a name; [`OutboxStep::Other`] for a name this build does not know.
    pub fn parse(text: &str) -> Self {
        match text {
            "create" => Self::Create,
            "approve" => Self::Approve,
            "reject" => Self::Reject,
            "expire" => Self::Expire,
            "edit" => Self::Edit,
            "send" => Self::Send,
            "sent" => Self::Sent,
            "fail" => Self::Fail,
            "retry" => Self::Retry,
            "postpone" => Self::Postpone,
            _ => Self::Other,
        }
    }
}

/// Every allowed step: from, step, to. Anything not listed is refused.
const TRANSITIONS: &[(OutboxState, OutboxStep, OutboxState)] = &[
    (
        OutboxState::Pending,
        OutboxStep::Approve,
        OutboxState::Approved,
    ),
    (
        OutboxState::Pending,
        OutboxStep::Reject,
        OutboxState::Rejected,
    ),
    (
        OutboxState::Pending,
        OutboxStep::Expire,
        OutboxState::Expired,
    ),
    (OutboxState::Pending, OutboxStep::Edit, OutboxState::Pending),
    (
        OutboxState::Approved,
        OutboxStep::Send,
        OutboxState::Sending,
    ),
    (OutboxState::Sending, OutboxStep::Sent, OutboxState::Sent),
    (OutboxState::Sending, OutboxStep::Fail, OutboxState::Failed),
    // Only a person's explicit retry, never the engine on its own: whether a failed
    // action may have left is for the person to weigh (see `OutboxFailure::may_have_left`).
    (
        OutboxState::Failed,
        OutboxStep::Retry,
        OutboxState::Approved,
    ),
];

/// A step the state does not allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("an outbox entry that is {} cannot take the step `{}`", from.as_str(), step.as_str())]
pub struct TransitionError {
    /// The state the entry is in.
    pub from: OutboxState,
    /// The step that was asked.
    pub step: OutboxStep,
}

/// The state `step` leads to from `from`.
///
/// # Errors
/// [`TransitionError`] for every pair the table does not list.
pub fn next_state(from: OutboxState, step: OutboxStep) -> Result<OutboxState, TransitionError> {
    TRANSITIONS
        .iter()
        .find(|(f, s, _)| *f == from && *s == step)
        .map(|(_, _, to)| *to)
        .ok_or(TransitionError { from, step })
}

/// Where the text of an entry came from, for the card: the owner's own words read
/// differently from text an agent put together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSource {
    /// The owner's own words.
    Owner,
    /// Written by the agent.
    Agent,
    /// Put together by the agent from a file.
    AgentFile,
    /// Put together by the agent from a mail.
    AgentMail,
    /// Put together by the agent from a web page.
    AgentPage,
    /// A source of a later engine.
    #[serde(other)]
    Other,
}

impl TextSource {
    /// The stored and wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Agent => "agent",
            Self::AgentFile => "agent_file",
            Self::AgentMail => "agent_mail",
            Self::AgentPage => "agent_page",
            Self::Other => "other",
        }
    }

    /// The source of a name; [`TextSource::Other`] for a name this build does not know.
    pub fn parse(text: &str) -> Self {
        match text {
            "owner" => Self::Owner,
            "agent" => Self::Agent,
            "agent_file" => Self::AgentFile,
            "agent_mail" => Self::AgentMail,
            "agent_page" => Self::AgentPage,
            _ => Self::Other,
        }
    }
}

/// Why an entry failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxFailure {
    /// The engine stopped while the entry was being sent: whether it left is unknown,
    /// check by hand. Never sent again on its own.
    Interrupted,
    /// The send was refused or went wrong: the command ran and ended with an error, or
    /// could not be started.
    SendFailed,
    /// The command ran longer than the limit and was ended with everything it started;
    /// whether it got out is unknown. Added in protocol 1.22.
    TimedOut,
    /// Read again before running, the command is no longer of the class that was
    /// approved: an edit made it something else, or it can no longer be read with
    /// certainty. Nothing ran. Added in protocol 1.22.
    ClassChanged,
    /// The folder the command runs in no longer exists or is not a folder. Nothing ran.
    /// Added in protocol 1.22.
    FolderMissing,
    /// The entry does not say which shell the command was written for. Nothing ran.
    /// Added in protocol 1.22.
    ShellUnknown,
    /// The shell the command was written for is not on this computer. Nothing ran.
    /// Added in protocol 1.22.
    ShellMissing,
    /// This engine cannot carry out this kind of action yet (a message of an MCP tool).
    /// Nothing ran. Added in protocol 1.22.
    Unsupported,
    /// The command reported success, but the check afterwards did not find the result
    /// (the remote branch is not what was pushed): check by hand. Added in protocol 1.22.
    NotVerified,
    /// The MCP server of a held call is no longer served, or its tool is gone or takes
    /// other arguments than when the call was held. Nothing was sent. Added in protocol
    /// 1.29.
    ToolChanged,
    /// The MCP server could not be started or reached, or turned the call away before it
    /// was sent (a full queue). Nothing was sent. Added in protocol 1.29.
    ServerUnavailable,
    /// The MCP call was sent, but no answer came back (the connection broke, the server
    /// stopped): it may have gone out. Never repeated on its own. Added in protocol 1.29.
    OutcomeUnknown,
    /// Checked again right before it would run, the push no longer goes where it went when
    /// it was approved: the address of the remote, the commits it sends or the repository
    /// of its folder changed. Nothing ran; the entry now shows the new target, so a person
    /// can look at it and retry. Added in protocol 1.31.
    TargetChanged,
    /// A rule of the owner's denies the action, checked again when it was approved, sent or
    /// retried: the rule may be newer than the entry, or the entry was edited into what it
    /// denies. Nothing ran; the result names the rule. Added in protocol 1.31.
    DeniedByRule,
    /// A reason of a later engine.
    #[serde(other)]
    Other,
}

impl OutboxFailure {
    /// Whether the action may have left the machine before it failed: the command ran,
    /// or may have run, or its outcome is unknown. A retry of such an entry needs the
    /// person's word that they know it may have gone already. A failure of a later engine
    /// counts as "may have left": in doubt, ask.
    pub fn may_have_left(self) -> bool {
        match self {
            Self::ClassChanged
            | Self::FolderMissing
            | Self::ShellUnknown
            | Self::ShellMissing
            | Self::Unsupported
            | Self::ToolChanged
            | Self::ServerUnavailable
            | Self::TargetChanged
            | Self::DeniedByRule => false,
            // `SendFailed` also covers a command that ran and failed half-way (a push of
            // several refs of which some went out), and a tool that answered with an error
            // after doing part of its work.
            Self::Interrupted
            | Self::SendFailed
            | Self::TimedOut
            | Self::NotVerified
            | Self::OutcomeUnknown
            | Self::Other => true,
        }
    }

    /// The stored and wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interrupted => "interrupted",
            Self::SendFailed => "send_failed",
            Self::TimedOut => "timed_out",
            Self::ClassChanged => "class_changed",
            Self::FolderMissing => "folder_missing",
            Self::ShellUnknown => "shell_unknown",
            Self::ShellMissing => "shell_missing",
            Self::Unsupported => "unsupported",
            Self::NotVerified => "not_verified",
            Self::ToolChanged => "tool_changed",
            Self::ServerUnavailable => "server_unavailable",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::TargetChanged => "target_changed",
            Self::DeniedByRule => "denied_by_rule",
            Self::Other => "other",
        }
    }

    /// The reason of a name; [`OutboxFailure::Other`] for a name this build does not know.
    pub fn parse(text: &str) -> Self {
        match text {
            "tool_changed" => Self::ToolChanged,
            "server_unavailable" => Self::ServerUnavailable,
            "outcome_unknown" => Self::OutcomeUnknown,
            "interrupted" => Self::Interrupted,
            "send_failed" => Self::SendFailed,
            "timed_out" => Self::TimedOut,
            "class_changed" => Self::ClassChanged,
            "folder_missing" => Self::FolderMissing,
            "shell_unknown" => Self::ShellUnknown,
            "shell_missing" => Self::ShellMissing,
            "unsupported" => Self::Unsupported,
            "not_verified" => Self::NotVerified,
            "target_changed" => Self::TargetChanged,
            "denied_by_rule" => Self::DeniedByRule,
            _ => Self::Other,
        }
    }

    /// Whether the engine refused the entry before starting anything.
    pub fn nothing_ran(self) -> bool {
        matches!(
            self,
            Self::ClassChanged
                | Self::FolderMissing
                | Self::ShellUnknown
                | Self::ShellMissing
                | Self::Unsupported
                | Self::ToolChanged
                | Self::ServerUnavailable
                | Self::TargetChanged
                | Self::DeniedByRule
        )
    }
}

/// The shell a command line of an entry was written for. Kept with the entry so the
/// engine runs the text with that shell and reads it the same way it was read when it
/// was held. Not sent over the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxShell {
    /// `bash` (Git Bash on Windows).
    Posix,
    /// `cmd.exe`.
    Cmd,
    /// PowerShell.
    #[serde(rename = "powershell")]
    PowerShell,
    /// A shell of a later engine.
    #[serde(other)]
    Other,
}

impl OutboxShell {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Posix => "posix",
            Self::Cmd => "cmd",
            Self::PowerShell => "powershell",
            Self::Other => "other",
        }
    }

    /// The shell of a name; [`OutboxShell::Other`] for a name this build does not know.
    pub fn parse(text: &str) -> Self {
        match text {
            "posix" => Self::Posix,
            "cmd" => Self::Cmd,
            "powershell" => Self::PowerShell,
            _ => Self::Other,
        }
    }
}

/// Longest tail of a command's output an entry keeps, in bytes.
pub const MAX_OUTBOX_OUTPUT_TAIL_BYTES: usize = 8 * 1024;

/// How the engine checked that an action went out once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxCheck {
    /// After a push, the remote branch holds exactly what the local one does.
    RemoteMatches,
    /// After a push, the remote branch holds something else, or is missing.
    RemoteDiffers,
    /// Only the exit code was looked at: the class has no check of its own, or the
    /// command does not say plainly what it pushed where (`--all`, a variable).
    ExitCode,
    /// Nothing was checked: nothing ran, or the command did not finish.
    NotChecked,
    /// The MCP server's answer names what it sent ([`OutboxResult::sent_id`]: a
    /// Message-ID, the id of a message or post): look it up there to see it went once.
    /// Added in protocol 1.29.
    ServerId,
    /// The MCP server answered the call, without an id of what it sent: only its answer
    /// was looked at. Added in protocol 1.29.
    ToolResult,
    /// The configured WebDAV destination accepted the reviewed file (protocol 1.51).
    UploadAccepted,
    /// A check of a later engine.
    #[serde(other)]
    Other,
}

/// What came of carrying out an approved entry. Added in protocol 1.22: an engine
/// without the sender sends none.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxResult {
    /// The revision of the text that ran ([`OutboxEntry::revision`]).
    pub revision: u32,
    /// When the engine began (Unix ms).
    pub started_at: Timestamp,
    /// How long it took, checks included, in milliseconds.
    pub duration_ms: u64,
    /// The exit code; none when nothing ran or the command was ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The end of what the command printed (both streams, in the order they came),
    /// with secrets masked, at most [`MAX_OUTBOX_OUTPUT_TAIL_BYTES`]. Empty when nothing
    /// ran.
    #[serde(default)]
    pub output_tail: String,
    /// The command printed more than the tail holds.
    #[serde(default)]
    pub output_cut: bool,
    /// How the outcome was checked.
    pub check: OutboxCheck,
    /// For a call of an MCP tool: the id the server gave what it sent (a Message-ID, a
    /// message or post id), with secrets masked, at most [`MAX_OUTBOX_SENT_ID_BYTES`].
    /// Added in protocol 1.29.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_id: Option<String>,
}

impl OutboxResult {
    /// Apply the current masks to a display copy of a stored receipt. A partial URL
    /// or identifier cannot stand in for the destination that actually accepted the send.
    pub fn mask_for_display(&mut self, mask: impl Fn(&str) -> Option<String>) {
        if self.sent_id.as_deref().is_some_and(|id| mask(id).is_some()) {
            self.sent_id = None;
        }
        let Some(mut text) = mask(&self.output_tail) else {
            return;
        };
        if self.check == OutboxCheck::UploadAccepted {
            // Older windows also withhold the copy-link control for an incomplete URL.
            self.output_cut = true;
        }
        if text.len() > MAX_OUTBOX_OUTPUT_TAIL_BYTES {
            let start = text.ceil_char_boundary(text.len() - MAX_OUTBOX_OUTPUT_TAIL_BYTES);
            text.replace_range(..start, "");
            self.output_cut = true;
        }
        self.output_tail = text;
    }
}

/// Longest id of a sent item an entry keeps, in bytes.
pub const MAX_OUTBOX_SENT_ID_BYTES: usize = 512;

// The output may hold the owner's data: `Debug` shows its size only.
impl std::fmt::Debug for OutboxResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxResult")
            .field("revision", &self.revision)
            .field("started_at", &self.started_at)
            .field("duration_ms", &self.duration_ms)
            .field("exit_code", &self.exit_code)
            .field("output_tail_bytes", &self.output_tail.len())
            .field("output_cut", &self.output_cut)
            .field("check", &self.check)
            .field("sent_id_bytes", &self.sent_id.as_ref().map(String::len))
            .finish()
    }
}

/// Who took a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxActor {
    /// A person, through a client.
    Owner,
    /// The engine itself.
    Engine,
    /// The owner of the linked private Telegram chat.
    Telegram,
    /// An actor of a later engine.
    #[serde(other)]
    Other,
}

impl OutboxActor {
    /// The stored and wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Engine => "engine",
            Self::Telegram => "telegram",
            Self::Other => "other",
        }
    }

    /// The actor of a name; [`OutboxActor::Other`] for a name this build does not know.
    pub fn parse(text: &str) -> Self {
        match text {
            "owner" => Self::Owner,
            "engine" => Self::Engine,
            "telegram" => Self::Telegram,
            _ => Self::Other,
        }
    }
}

/// One action waiting for, or past, a person's decision.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxEntry {
    /// Its id.
    pub id: String,
    /// The session whose agent asked for the action.
    pub session_id: SessionId,
    /// The class of the action: `git_push`, `pull_request`, `publish`, `deploy`,
    /// `message`, `unknown` or a class of the owner's rules.
    pub class: String,
    /// Who or what it goes to: an address, a chat, a remote, a host.
    pub recipient: String,
    /// What goes out: the message, or the command line, whole.
    pub text: String,
    /// Where the text came from.
    pub source: TextSource,
    /// A translation of the text for the owner; never sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<String>,
    /// The key the engine gave the action when it put it in the outbox: putting it in
    /// again with the same key finds this entry.
    pub idempotency_key: String,
    /// Where it stands.
    pub state: OutboxState,
    /// The folder a command runs in, for an entry that is a command line. Added in
    /// protocol 1.22.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// A person changed the text.
    #[serde(default)]
    pub edited: bool,
    /// How many times the text was changed: 0 as the engine put it in, one more with
    /// every edit. A decision may name the revision it was made on
    /// (`expected_revision`); an entry changed since is not decided. Added in protocol
    /// 1.22.
    #[serde(default)]
    pub revision: u32,
    /// Why it failed, for [`OutboxState::Failed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<OutboxFailure>,
    /// When it was put in the outbox (Unix ms).
    pub created_at: Timestamp,
    /// When it was approved, rejected or expired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<Timestamp>,
    /// When it was sent or failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// What came of carrying it out, once the engine tried. Added in protocol 1.22.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<OutboxResult>,
    /// For a call of an MCP tool held at the gateway: which server and tool it goes to.
    /// `text` is then the call's arguments as a JSON object, with secrets masked; the
    /// engine keeps the arguments as they were (or as a person edited them) and sends
    /// those. Added in protocol 1.29.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<OutboxMcp>,
}

/// The MCP server and tool of an entry that is a call of an MCP tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxMcp {
    /// The server's name in the owner's MCP configuration.
    pub server: String,
    /// The tool, without a client's `mcp__<server>__` prefix.
    pub tool: String,
}

mod display;
pub use display::{HIDDEN_OUTBOX_JSON, project_outbox_json};

/// A held call of an MCP tool, as the engine keeps it with its entry: what it sends once
/// the entry is approved. Not sent over the protocol.
#[derive(Clone, PartialEq, Eq)]
pub struct OutboxMcpCall {
    /// The server.
    pub server: String,
    /// The tool.
    pub tool: String,
    /// The arguments as a JSON object, unmasked: these are sent.
    pub arguments: String,
    /// The tool's definition as the server listed it when the call was held
    /// (a fingerprint of its name and input schema); none when it was not listed.
    pub fingerprint: Option<String>,
}

// The arguments are the owner's data: `Debug` shows their size only.
impl std::fmt::Debug for OutboxMcpCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxMcpCall")
            .field("server", &self.server)
            .field("tool", &self.tool)
            .field("arguments_bytes", &self.arguments.len())
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

/// `value` as compact JSON with the keys of every object in sorted order: the same
/// arguments give the same text whatever order a client wrote them in.
pub fn canonical_json(value: &serde_json::Value) -> String {
    fn write(value: &serde_json::Value, out: &mut String) {
        match value {
            serde_json::Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push('{');
                for (index, key) in keys.into_iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::Value::String(key.clone()).to_string());
                    out.push(':');
                    if let Some(inner) = map.get(key) {
                        write(inner, out);
                    }
                }
                out.push('}');
            }
            serde_json::Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, &mut out);
    out
}

// The text, the recipient and the translation stay out of logs: `Debug` shows how
// long they are, not what they say.
impl std::fmt::Debug for OutboxEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxEntry")
            .field("id", &self.id)
            .field("session_id", &self.session_id)
            .field("class", &self.class)
            .field("recipient_bytes", &self.recipient.len())
            .field("text_bytes", &self.text.len())
            .field("source", &self.source)
            .field(
                "translation_bytes",
                &self.translation.as_ref().map(String::len),
            )
            .field("cwd_bytes", &self.cwd.as_ref().map(String::len))
            .field("state", &self.state)
            .field("edited", &self.edited)
            .field("revision", &self.revision)
            .field("failure", &self.failure)
            .field("created_at", &self.created_at)
            .field("decided_at", &self.decided_at)
            .field("finished_at", &self.finished_at)
            .field("result", &self.result)
            .field("mcp", &self.mcp)
            .finish_non_exhaustive()
    }
}

/// One step in an entry's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxLogRecord {
    /// When (Unix ms).
    pub at: Timestamp,
    /// Who.
    pub actor: OutboxActor,
    /// Account verified by the bot when a decision was made in the linked private chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_user_id: Option<i64>,
    /// What.
    pub step: OutboxStep,
    /// The state before; none for [`OutboxStep::Create`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<OutboxState>,
    /// The state after.
    pub to: OutboxState,
}

/// An action the engine puts in the outbox.
#[derive(Clone, PartialEq, Eq)]
pub struct NewOutboxEntry {
    /// The session whose agent asked for it.
    pub session_id: SessionId,
    /// Its class ([`OutboxEntry::class`]).
    pub class: String,
    /// Who or what it goes to.
    pub recipient: String,
    /// What goes out, whole.
    pub text: String,
    /// Where the text came from.
    pub source: TextSource,
    /// A translation for the owner.
    pub translation: Option<String>,
    /// The action's own key: the same action put in twice is one entry.
    pub idempotency_key: String,
    /// The folder a command runs in, for a command line.
    pub cwd: Option<String>,
    /// When (Unix ms).
    pub created_at: Timestamp,
}

impl std::fmt::Debug for NewOutboxEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewOutboxEntry")
            .field("session_id", &self.session_id)
            .field("class", &self.class)
            .field("recipient_bytes", &self.recipient.len())
            .field("text_bytes", &self.text.len())
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// Why an entry, or a change of its text, is refused. Carries no part of the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OutboxLimit {
    /// The text is empty.
    #[error("the text is empty")]
    EmptyText,
    /// The text is longer than [`MAX_OUTBOX_TEXT_BYTES`]; so is a translation.
    #[error("the text is longer than {MAX_OUTBOX_TEXT_BYTES} bytes")]
    TextTooLarge,
    /// The recipient is longer than [`MAX_OUTBOX_RECIPIENT_BYTES`].
    #[error("the recipient is longer than {MAX_OUTBOX_RECIPIENT_BYTES} bytes")]
    RecipientTooLarge,
    /// The working folder is empty or longer than [`MAX_OUTBOX_CWD_BYTES`].
    #[error("the working folder is empty or longer than {MAX_OUTBOX_CWD_BYTES} bytes")]
    BadCwd,
    /// The class is not a short lower-case name.
    #[error("the class must be 1 to {MAX_OUTBOX_CLASS_BYTES} bytes of a-z, 0-9 and _")]
    BadClass,
    /// The key or operation id is empty, too long or not plain.
    #[error(
        "a key must be 1 to {MAX_OUTBOX_KEY_BYTES} bytes of letters, digits, `-`, `_`, `.` and `:`"
    )]
    BadKey,
    /// The text of a call of an MCP tool is not a JSON object of its arguments, or an edit
    /// changed a masked secret in place. Added in protocol 1.29.
    #[error(
        "the text of an MCP call must be a JSON object of its arguments, with every masked secret left as shown or replaced whole"
    )]
    BadArguments,
}

/// Whether `key` has the accepted form of an idempotency key or an operation id.
pub fn is_outbox_key(key: &str) -> bool {
    (1..=MAX_OUTBOX_KEY_BYTES).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Checks the text, and the translation with it, of an entry or of an edit.
///
/// # Errors
/// [`OutboxLimit::EmptyText`] or [`OutboxLimit::TextTooLarge`].
pub fn check_text(text: &str, translation: Option<&str>) -> Result<(), OutboxLimit> {
    if text.is_empty() {
        return Err(OutboxLimit::EmptyText);
    }
    if text.len() > MAX_OUTBOX_TEXT_BYTES
        || translation.is_some_and(|t| t.len() > MAX_OUTBOX_TEXT_BYTES)
    {
        return Err(OutboxLimit::TextTooLarge);
    }
    Ok(())
}

impl NewOutboxEntry {
    /// Checks every limit.
    ///
    /// # Errors
    /// The first [`OutboxLimit`] the entry breaks.
    pub fn check(&self) -> Result<(), OutboxLimit> {
        check_text(&self.text, self.translation.as_deref())?;
        if self.recipient.len() > MAX_OUTBOX_RECIPIENT_BYTES {
            return Err(OutboxLimit::RecipientTooLarge);
        }
        if self
            .cwd
            .as_ref()
            .is_some_and(|cwd| !(1..=MAX_OUTBOX_CWD_BYTES).contains(&cwd.len()))
        {
            return Err(OutboxLimit::BadCwd);
        }
        if !(1..=MAX_OUTBOX_CLASS_BYTES).contains(&self.class.len())
            || !self
                .class
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(OutboxLimit::BadClass);
        }
        if !is_outbox_key(&self.idempotency_key) {
            return Err(OutboxLimit::BadKey);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remasked_receipt_keeps_a_utf8_tail_within_the_wire_limit() {
        let mut receipt = OutboxResult {
            revision: 1,
            started_at: 0,
            duration_ms: 1,
            exit_code: Some(0),
            output_tail: "fixture ".repeat(1000),
            output_cut: false,
            check: OutboxCheck::ExitCode,
            sent_id: Some("keep-id".into()),
        };
        receipt.mask_for_display(|s| {
            s.contains("fixture")
                .then(|| s.replace("fixture", "‹секрет›"))
        });
        assert!(receipt.output_cut);
        assert!(receipt.output_tail.len() <= MAX_OUTBOX_OUTPUT_TAIL_BYTES);
        assert!(receipt.output_tail.ends_with("‹секрет› "));
        assert!(!receipt.output_tail.contains("fixture"));
        assert_eq!(receipt.sent_id.as_deref(), Some("keep-id"));
    }

    const STATES: [OutboxState; 7] = [
        OutboxState::Pending,
        OutboxState::Approved,
        OutboxState::Sending,
        OutboxState::Sent,
        OutboxState::Failed,
        OutboxState::Rejected,
        OutboxState::Expired,
    ];
    const STEPS: [OutboxStep; 10] = [
        OutboxStep::Create,
        OutboxStep::Approve,
        OutboxStep::Reject,
        OutboxStep::Expire,
        OutboxStep::Edit,
        OutboxStep::Send,
        OutboxStep::Sent,
        OutboxStep::Fail,
        OutboxStep::Retry,
        OutboxStep::Postpone,
    ];

    #[test]
    fn every_pair_of_state_and_step_should_follow_the_table() {
        use OutboxState as S;
        use OutboxStep as T;
        let allowed = [
            (S::Pending, T::Approve, S::Approved),
            (S::Pending, T::Reject, S::Rejected),
            (S::Pending, T::Expire, S::Expired),
            (S::Pending, T::Edit, S::Pending),
            (S::Approved, T::Send, S::Sending),
            (S::Sending, T::Sent, S::Sent),
            (S::Sending, T::Fail, S::Failed),
            (S::Failed, T::Retry, S::Approved),
        ];
        for from in STATES {
            for step in STEPS {
                let expected = allowed
                    .iter()
                    .find(|(f, s, _)| *f == from && *s == step)
                    .map(|(_, _, to)| *to);
                match expected {
                    Some(to) => assert_eq!(next_state(from, step), Ok(to), "{from:?} {step:?}"),
                    None => assert_eq!(
                        next_state(from, step),
                        Err(TransitionError { from, step }),
                        "{from:?} {step:?}"
                    ),
                }
            }
        }
    }

    #[test]
    fn approving_twice_or_after_a_rejection_should_be_refused() {
        assert!(next_state(OutboxState::Approved, OutboxStep::Approve).is_err());
        assert!(next_state(OutboxState::Rejected, OutboxStep::Approve).is_err());
        assert!(next_state(OutboxState::Expired, OutboxStep::Approve).is_err());
        assert!(next_state(OutboxState::Sending, OutboxStep::Send).is_err());
        assert!(next_state(OutboxState::Approved, OutboxStep::Edit).is_err());
    }

    #[test]
    fn a_state_of_a_later_engine_should_take_no_step() {
        for step in STEPS {
            assert!(next_state(OutboxState::Other, step).is_err());
        }
        assert!(OutboxState::Other.is_final());
    }

    #[test]
    fn final_states_should_be_the_ones_no_step_leaves() {
        let finals: Vec<_> = STATES.into_iter().filter(|s| s.is_final()).collect();
        assert_eq!(
            finals,
            [
                OutboxState::Sent,
                OutboxState::Rejected,
                OutboxState::Expired
            ]
        );
    }

    #[test]
    fn only_a_failed_entry_should_be_retried_and_a_sent_one_never() {
        assert_eq!(
            next_state(OutboxState::Failed, OutboxStep::Retry),
            Ok(OutboxState::Approved)
        );
        for from in [
            OutboxState::Pending,
            OutboxState::Approved,
            OutboxState::Sending,
            OutboxState::Sent,
            OutboxState::Rejected,
            OutboxState::Expired,
            OutboxState::Other,
        ] {
            assert!(next_state(from, OutboxStep::Retry).is_err(), "{from:?}");
        }
    }

    #[test]
    fn a_failure_after_the_command_may_have_run_should_count_as_may_have_left() {
        let left: Vec<_> = [
            OutboxFailure::Interrupted,
            OutboxFailure::SendFailed,
            OutboxFailure::TimedOut,
            OutboxFailure::ClassChanged,
            OutboxFailure::FolderMissing,
            OutboxFailure::ShellUnknown,
            OutboxFailure::ShellMissing,
            OutboxFailure::Unsupported,
            OutboxFailure::NotVerified,
            OutboxFailure::ToolChanged,
            OutboxFailure::ServerUnavailable,
            OutboxFailure::OutcomeUnknown,
            OutboxFailure::TargetChanged,
            OutboxFailure::DeniedByRule,
            OutboxFailure::Other,
        ]
        .into_iter()
        .filter(|f| f.may_have_left())
        .collect();
        assert_eq!(
            left,
            [
                OutboxFailure::Interrupted,
                OutboxFailure::SendFailed,
                OutboxFailure::TimedOut,
                OutboxFailure::NotVerified,
                OutboxFailure::OutcomeUnknown,
                OutboxFailure::Other
            ]
        );
    }

    #[test]
    fn names_should_read_back() {
        for state in STATES {
            assert_eq!(OutboxState::parse(state.as_str()), state);
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::json!(state.as_str())
            );
        }
        for step in STEPS {
            assert_eq!(OutboxStep::parse(step.as_str()), step);
        }
        for source in [
            TextSource::Owner,
            TextSource::Agent,
            TextSource::AgentFile,
            TextSource::AgentMail,
            TextSource::AgentPage,
        ] {
            assert_eq!(TextSource::parse(source.as_str()), source);
        }
        assert_eq!(OutboxState::parse("queued_later"), OutboxState::Other);
        for failure in [
            OutboxFailure::Interrupted,
            OutboxFailure::SendFailed,
            OutboxFailure::TimedOut,
            OutboxFailure::ClassChanged,
            OutboxFailure::FolderMissing,
            OutboxFailure::ShellUnknown,
            OutboxFailure::ShellMissing,
            OutboxFailure::Unsupported,
            OutboxFailure::NotVerified,
            OutboxFailure::ToolChanged,
            OutboxFailure::ServerUnavailable,
            OutboxFailure::OutcomeUnknown,
            OutboxFailure::TargetChanged,
            OutboxFailure::DeniedByRule,
        ] {
            assert_eq!(OutboxFailure::parse(failure.as_str()), failure);
            assert_eq!(
                serde_json::to_value(failure).unwrap(),
                serde_json::json!(failure.as_str())
            );
        }
        for shell in [
            OutboxShell::Posix,
            OutboxShell::Cmd,
            OutboxShell::PowerShell,
        ] {
            assert_eq!(OutboxShell::parse(shell.as_str()), shell);
            assert_eq!(
                serde_json::to_value(shell).unwrap(),
                serde_json::json!(shell.as_str())
            );
        }
    }

    fn entry() -> NewOutboxEntry {
        NewOutboxEntry {
            session_id: SessionId("s1".to_owned()),
            class: "git_push".to_owned(),
            recipient: "origin secret-recipient".to_owned(),
            text: "git push origin secret-text".to_owned(),
            source: TextSource::Agent,
            translation: Some("secret-translation".to_owned()),
            idempotency_key: "req:1".to_owned(),
            cwd: Some(r"C:\secret-folder".to_owned()),
            created_at: 1,
        }
    }

    #[test]
    fn debug_should_not_show_the_text_the_recipient_or_the_translation() {
        let new = entry();
        let stored = OutboxEntry {
            id: "o1".to_owned(),
            session_id: new.session_id.clone(),
            class: new.class.clone(),
            recipient: new.recipient.clone(),
            text: new.text.clone(),
            source: new.source,
            translation: new.translation.clone(),
            idempotency_key: new.idempotency_key.clone(),
            cwd: new.cwd.clone(),
            state: OutboxState::Pending,
            edited: false,
            revision: 0,
            failure: None,
            created_at: 1,
            decided_at: None,
            finished_at: None,
            result: Some(OutboxResult {
                revision: 0,
                started_at: 1,
                duration_ms: 2,
                exit_code: Some(1),
                output_tail: "secret-output".to_owned(),
                output_cut: false,
                check: OutboxCheck::ExitCode,
                sent_id: Some("secret-id".to_owned()),
            }),
            mcp: None,
        };
        let call = OutboxMcpCall {
            server: "mail".to_owned(),
            tool: "send".to_owned(),
            arguments: r#"{"body":"secret-body"}"#.to_owned(),
            fingerprint: None,
        };
        for shown in [
            format!("{new:?}"),
            format!("{stored:?}"),
            format!("{call:?}"),
        ] {
            assert!(!shown.contains("secret"), "{shown}");
        }
    }

    #[test]
    fn canonical_json_should_sort_keys_at_every_level() {
        let a = serde_json::json!({"b": 1, "a": {"y": [1, {"d": 2, "c": "x"}], "x": null}});
        let b: serde_json::Value =
            serde_json::from_str(r#"{"a":{"x":null,"y":[1,{"c":"x","d":2}]},"b":1}"#).unwrap();
        assert_eq!(canonical_json(&a), canonical_json(&b));
        assert_eq!(
            canonical_json(&a),
            r#"{"a":{"x":null,"y":[1,{"c":"x","d":2}]},"b":1}"#
        );
    }

    #[test]
    fn a_changed_tool_or_an_unreachable_server_sent_nothing_and_an_unknown_outcome_may_have_left() {
        for failure in [
            OutboxFailure::ToolChanged,
            OutboxFailure::ServerUnavailable,
            OutboxFailure::TargetChanged,
            OutboxFailure::DeniedByRule,
        ] {
            assert!(
                failure.nothing_ran() && !failure.may_have_left(),
                "{failure:?}"
            );
        }
        assert!(OutboxFailure::OutcomeUnknown.may_have_left());
        assert!(!OutboxFailure::OutcomeUnknown.nothing_ran());
    }

    #[test]
    fn limits_should_be_checked() {
        assert_eq!(entry().check(), Ok(()));
        let mut e = entry();
        e.text = String::new();
        assert_eq!(e.check(), Err(OutboxLimit::EmptyText));
        let mut e = entry();
        e.text = "x".repeat(MAX_OUTBOX_TEXT_BYTES + 1);
        assert_eq!(e.check(), Err(OutboxLimit::TextTooLarge));
        let mut e = entry();
        e.translation = Some("x".repeat(MAX_OUTBOX_TEXT_BYTES + 1));
        assert_eq!(e.check(), Err(OutboxLimit::TextTooLarge));
        let mut e = entry();
        e.recipient = "x".repeat(MAX_OUTBOX_RECIPIENT_BYTES + 1);
        assert_eq!(e.check(), Err(OutboxLimit::RecipientTooLarge));
        let mut e = entry();
        e.class = "Git Push".to_owned();
        assert_eq!(e.check(), Err(OutboxLimit::BadClass));
        let mut e = entry();
        e.idempotency_key = "a b".to_owned();
        assert_eq!(e.check(), Err(OutboxLimit::BadKey));
        let mut e = entry();
        e.cwd = Some(String::new());
        assert_eq!(e.check(), Err(OutboxLimit::BadCwd));
        let mut e = entry();
        e.cwd = Some("x".repeat(MAX_OUTBOX_CWD_BYTES + 1));
        assert_eq!(e.check(), Err(OutboxLimit::BadCwd));
    }
}

//! Engine → client: method results and the response envelope.

use navak_core::mcp::{CallRecord, ServerName};
use navak_core::model::{
    Attachment, KillOutcome, ProcessInfo, Project, QueueItem, ResourceTotals, Session, SessionId,
    SessionResources, SessionSummary, Timestamp,
};
use serde::{Deserialize, Serialize};

use super::call::Call;
use super::composer::{AgentInfo, CommandList, Configured, LiveSettings, ModeList, ModelList};
use super::error::RpcError;
use super::feed::{ImageData, ImageFile, Resumed, ToolOutput, TranscriptPage};
use super::files::{FileListing, FilePage};
use super::git::{
    GitBranches, GitCommitted, GitDiff, GitStatus, WorktreeCreated, WorktreeList, WorktreeRemoval,
};
use super::handoff::{HandoffDone, HandoffMode, HandoffPreview};
use super::hook::HookVerdict;
use super::mcp::{
    McpConfigApplied, McpConfigView, McpImportSummary, McpProfiles, McpReloadSummary,
    McpSecretName, McpSessionApplied, McpSessionView, McpStatus,
};
use super::outbox::{OutboxDecided, OutboxDetail, OutboxEntry, OutboxPage};
use super::providers::{
    ProviderCheck, ProviderDeletion, ProviderList, ProviderModels, ProviderSaved,
};
use super::reviews::{ReviewEstimate, ReviewList, ReviewReport, ReviewRun, ReviewStarted};
use super::schedule::{
    ScheduleImportPreview, ScheduleImported, ScheduleRun, ScheduleRunPage, ScheduleTaskDetail,
    ScheduleTaskList, ScheduleTaskView,
};
use super::search::{SearchResults, SearchStatus};
use super::terminal::{TerminalInfo, TerminalList, TerminalSnapshot};
use crate::version::ProtocolVersion;

/// Result of `queue.list` with `open_only` (protocol 1.13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueList {
    /// The items: those that left the queue first (by when they were
    /// queued), then the waiting ones in queue order.
    pub items: Vec<QueueItem>,
    /// Whether older history was left out to keep the reply small; never
    /// with `open_only: true`.
    #[serde(default)]
    pub truncated: bool,
}

/// Result of `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    /// The protocol version the engine speaks.
    pub protocol_version: ProtocolVersion,
    /// Version of the engine program.
    pub engine_version: String,
    /// Process id of the engine.
    pub pid: u32,
}

/// How many sessions are in each state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionCounts {
    /// Sessions without a process.
    pub asleep: u32,
    /// Sessions whose process is starting.
    pub waking: u32,
    /// Sessions running a turn.
    pub active: u32,
    /// Sessions with a live process waiting for a message.
    pub idle: u32,
    /// Sessions whose last start or use failed.
    pub failed: u32,
}

/// Result of `engine.status`.
///
/// Fields after `live_process_limit` arrived in protocol 1.1; an older engine
/// leaves them out and they read as `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineStatus {
    /// Version of the engine program.
    pub engine_version: String,
    /// Process id of the engine.
    pub pid: u32,
    /// Time since the engine started, in milliseconds.
    pub uptime_ms: u64,
    /// Sessions by state.
    pub sessions: SessionCounts,
    /// How many agent processes may be alive at once.
    pub live_process_limit: u32,
    /// Of `live_process_limit`: processes allowed for interactive sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_interactive: Option<u32>,
    /// Of `live_process_limit`: processes allowed for background sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_background: Option<u32>,
    /// How long an idle session keeps its process, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_sleep_secs: Option<u64>,
    /// The agent CLI the engine starts, and whether it was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_cli: Option<AgentCliStatus>,
    /// Explicitly supported methods on a restricted endpoint. Older engines omit this list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_methods: Option<Vec<String>>,
    /// Whether this endpoint serves sessions. Absent in earlier status responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_service: Option<bool>,
}

/// Where the engine found the agent CLI, or why it could not.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCliStatus {
    /// Full path of the executable, when it was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Why sessions cannot start, e.g. the CLI is not installed. Absent when all is well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Result of `sessions.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPage {
    /// The requested page.
    pub sessions: Vec<Session>,
    /// How many sessions match the filters in total, ignoring `limit` and `offset`.
    pub total: u64,
    /// Sessions of the page whose queue is paused or that wait for a process
    /// slot; every other session of the page has neither. Added in protocol
    /// 1.2: absent from older engines and when no session of the page has
    /// either.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtime: Vec<SessionRuntime>,
}

/// Result of `sessions.summaries`; added in protocol 1.4.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryPage {
    /// The page, in the requested order.
    pub summaries: Vec<SessionSummary>,
    /// Pass it as `cursor` for the next page; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// How many sessions match the view and filters, over all pages.
    pub total: u64,
    /// Revision of the session list when the page was read. It grows with
    /// every stored change of any session's summary, survives engine
    /// restarts, and is the one `summary.*` events carry.
    pub revision: u64,
}

/// What the engine knows about a session beyond its stored row: why its queue
/// may not be moving. Result of `sessions.runtime`; added in protocol 1.2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRuntime {
    /// The session.
    pub session_id: SessionId,
    /// Queued messages are held until the next send or `queue.resume` (after
    /// an interrupt, a failure or an engine restart).
    #[serde(default)]
    pub queue_paused: bool,
    /// The session needs a process and waits for a free slot of its class.
    #[serde(default)]
    pub waiting_for_slot: bool,
    /// The session's agent runs in a mode where its commands are not checked for the
    /// outbox: `[outbox] allow_unguarded_modes` let it start without the check. Added in
    /// protocol 1.23; absent means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outbox_unguarded: bool,
    /// Queued messages wait because the subscription limit of the session's agent is
    /// almost used up; they go on by themselves when it resets or fresh data shows room.
    /// Apart from `queue_paused`: each is lifted by its own cause. Added in protocol
    /// 1.26; absent means false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub limit_paused: bool,
    /// While `limit_paused`: whose limit holds the queue and when the hold ends by itself.
    /// Added in protocol 1.28; absent without a hold, and from an older engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_hold: Option<LimitHold>,
}

/// Why and until when a session's queue waits for a subscription limit (protocol 1.28).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitHold {
    /// The agent whose limit is almost used up.
    pub agent: navak_core::model::AgentKind,
    /// When the hold ends by itself (Unix ms), as `limits.get` gives it for the
    /// agent; absent when only fresh data can end it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_at: Option<Timestamp>,
}

/// Result of `history.rescan`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RescanSummary {
    /// Transcripts examined.
    pub scanned: u32,
    /// Sessions seen for the first time.
    pub added: u32,
    /// Known sessions whose metadata changed.
    pub updated: u32,
}

/// Result of `resources.snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    /// The engine process itself.
    pub engine: ProcessInfo,
    /// Every session that has processes.
    pub sessions: Vec<SessionResources>,
    /// Every MCP server of the gateway that runs a process, with its tree.
    /// Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<McpServerResources>,
    /// The engine, every session and every MCP server together: what Navak
    /// costs besides its windows. Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<ResourceTotals>,
    /// When the process list was read (Unix ms). Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_at: Option<Timestamp>,
    /// How long the engine took to build this answer, in microseconds: what
    /// one snapshot costs, to decide how often to ask. Added in protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub took_us: Option<u64>,
    /// How many processes the system listed, all users included. Added in
    /// protocol 1.11.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_processes: Option<u32>,
}

/// The process tree of one MCP server. Added in protocol 1.11.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerResources {
    /// The server.
    pub server: ServerName,
    /// Its process and every process it started, root first.
    pub processes: Vec<ProcessInfo>,
}

impl McpServerResources {
    /// Totals of the tree.
    pub fn totals(&self) -> ResourceTotals {
        ResourceTotals::of(&self.processes)
    }
}

/// Result of `sessions.send`: the queue item, plus whether the message had
/// already been accepted under its `client_message_id` (protocol 1.12). On
/// the wire it is the queue item with one more field, written only when
/// true, so a first send answers exactly as before 1.12.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentItem {
    /// The message as stored now; for a repeat, the first send's message,
    /// which may have moved on (sending, done) since.
    #[serde(flatten)]
    pub item: QueueItem,
    /// The send was a repeat: nothing new was queued.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub already_accepted: bool,
}

/// Result of `sessions.get` from engine 1.14: the session as stored, plus
/// the settings its live process runs with. On the wire it is the session
/// with one more field, written only while there is a process, so an older
/// client reads it as before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    /// The session as stored.
    #[serde(flatten)]
    pub session: Session,
    /// What the live process runs with; absent without a process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_settings: Option<LiveSettings>,
}

/// Result of `engine.prepare_update` (protocol 1.14): everything is saved,
/// and the engine exits right after this answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateReady {
    /// Sessions whose turn was still running when the wait ran out: it was
    /// stopped, and its message ends `interrupted` as on any shutdown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub interrupted: Vec<SessionId>,
    /// Sessions that could not be put to sleep in time: their processes may
    /// still be ending (their job objects end them with the engine).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_asleep: Vec<SessionId>,
}

/// A successful result as the engine's [`crate::Handler`] produces it.
///
/// On the wire only the inner value is sent (`Done` becomes `null`); the client
/// already knows which type to expect from the method it called.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Reply {
    /// Browser stop or status result.
    BrowserStop(crate::BrowserStopStatus),
    /// Outstanding native stop.
    HostStop(crate::HostStopPoll),
    /// Native polling result with a connection-bound offer.
    BrowserHostSync(crate::BrowserHostSyncReply),
    /// Browser pairing snapshot for the owner window.
    BrowserPairs(crate::BrowserPairPorts),
    /// The initiating desktop may open the returned URL.
    ConnectorStarted(crate::ConnectorStarted),
    /// A public connector status.
    ConnectorStatus(crate::ConnectorStatus),
    /// The call succeeded and has nothing to return.
    Done,
    /// Result of `hello`.
    Welcome(Welcome),
    /// Result of `engine.status`.
    EngineStatus(EngineStatus),
    /// Result of `projects.list`.
    Projects(Vec<Project>),
    /// Result of `projects.page` on the Linux diagnostic endpoint.
    #[cfg(target_os = "linux")]
    ProjectPage(crate::ProjectPage),
    /// Result of `sessions.list`.
    SessionPage(SessionPage),
    /// Result of `sessions.get` and `sessions.create`.
    Session(Box<Session>),
    /// Result of `sessions.send`, `queue.edit`, `queue.move` and `queue.cancel`.
    QueueItem(QueueItem),
    /// Result of `queue.list`.
    QueueItems(Vec<QueueItem>),
    /// Result of `history.rescan`.
    Rescan(RescanSummary),
    /// Result of `resources.snapshot`.
    Resources(ResourceSnapshot),
    /// Result of `sessions.runtime`.
    SessionRuntime(SessionRuntime),
    /// Result of `sessions.summaries`.
    SummaryPage(SummaryPage),
    /// Result of `mcp.release`, `mcp.secret.remove` and `attachments.delete`.
    Flag(bool),
    /// Result of `mcp.status`.
    McpStatus(McpStatus),
    /// Result of `mcp.calls`.
    McpCalls(Vec<CallRecord>),
    /// Result of `mcp.reload`.
    McpReload(McpReloadSummary),
    /// Result of `mcp.profiles`.
    McpProfiles(McpProfiles),
    /// Result of `mcp.import`.
    McpImport(McpImportSummary),
    /// Result of `mcp.secret.list`.
    McpSecretNames(Vec<McpSecretName>),
    /// Result of `mcp.config`.
    McpConfig(McpConfigView),
    /// Result of `mcp.server.*` and `mcp.profile.*`.
    McpApplied(McpConfigApplied),
    /// Result of `mcp.session.profile`.
    McpSessionApplied(McpSessionApplied),
    /// Result of `mcp.sessions`.
    McpSessions(Vec<McpSessionView>),
    /// Result of `events.resume`.
    Resumed(Resumed),
    /// Result of `sessions.transcript`.
    Transcript(TranscriptPage),
    /// Result of `sessions.tool_output`.
    ToolOutput(ToolOutput),
    /// Result of `sessions.image`.
    Image(ImageData),
    /// Result of `sessions.image` with `as_file` (protocol 1.10).
    ImageFile(ImageFile),
    /// Result of `commands.list`.
    Commands(CommandList),
    /// Result of `attachments.put`.
    Attachment(Attachment),
    /// Result of `agents.list`.
    Agents(Vec<AgentInfo>),
    /// Result of `sessions.configure`.
    Configured(Configured),
    /// Result of `models.list`.
    Models(ModelList),
    /// Result of `requests.list`.
    Requests(Vec<navak_core::request::PendingRequest>),
    /// Result of `queue.list` with `open_only` (protocol 1.13).
    QueueList(QueueList),
    /// Result of `requests.input` (protocol 1.13).
    RequestInput(super::requests::RequestInput),
    /// Result of `sessions.kill` (protocol 1.11).
    Killed(KillOutcome),
    /// Result of `sessions.send` from engine 1.12: the queue item, with
    /// `already_accepted` when it was a repeat.
    Sent(SentItem),
    /// Result of `sessions.get` from engine 1.14.
    SessionView(Box<SessionView>),
    /// Result of `engine.prepare_update` (protocol 1.14).
    UpdateReady(UpdateReady),
    /// Result of `modes.list` (protocol 1.15).
    Modes(ModeList),
    /// Result of `worktrees.create` (protocol 1.17).
    WorktreeCreated(Box<WorktreeCreated>),
    /// Result of `worktrees.list` (protocol 1.17).
    Worktrees(WorktreeList),
    /// Result of `worktrees.remove` (protocol 1.17).
    WorktreeRemoval(Box<WorktreeRemoval>),
    /// Result of `git.status` (protocol 1.17).
    GitStatus(GitStatus),
    /// Result of `git.diff` (protocol 1.17).
    GitDiff(GitDiff),
    /// Result of `git.commit` (protocol 1.17).
    GitCommitted(GitCommitted),
    /// Result of `git.branches` (protocol 1.17).
    GitBranches(GitBranches),
    /// Result of `files.list` (protocol 1.18).
    FileListing(FileListing),
    /// Result of `files.read` (protocol 1.18).
    FilePage(FilePage),
    /// Result of `sessions.handoff` with `mode: preview` (protocol 1.18).
    HandoffPreview(HandoffPreview),
    /// Result of `sessions.handoff` with `mode: create` (protocol 1.18).
    HandoffDone(Box<HandoffDone>),
    /// Result of `terminals.open` (protocol 1.19).
    Terminal(TerminalInfo),
    /// Result of `terminals.list` (protocol 1.19).
    Terminals(TerminalList),
    /// Result of `terminals.snapshot` (protocol 1.19).
    TerminalSnapshot(Box<TerminalSnapshot>),
    /// Result of `reviews.estimate` (protocol 1.20).
    ReviewEstimate(ReviewEstimate),
    /// Result of `reviews.start` (protocol 1.20).
    ReviewStarted(Box<ReviewStarted>),
    /// Result of `reviews.get` (protocol 1.20).
    ReviewReport(Box<ReviewReport>),
    /// Result of `reviews.list` (protocol 1.20).
    ReviewList(ReviewList),
    /// Result of `reviews.cancel` (protocol 1.20).
    ReviewRun(Box<ReviewRun>),
    /// Result of `outbox.list` (protocol 1.21).
    OutboxPage(OutboxPage),
    /// Result of `outbox.get` (protocol 1.21).
    OutboxDetail(Box<OutboxDetail>),
    /// Result of `outbox.decide` (protocol 1.21).
    OutboxDecided(Box<OutboxDecided>),
    /// Result of `outbox.edit` (protocol 1.21).
    OutboxEntry(Box<OutboxEntry>),
    /// Result of `hook.check` (protocol 1.23).
    HookVerdict(HookVerdict),
    /// Result of `schedule.list` (protocol 1.24).
    ScheduleTasks(ScheduleTaskList),
    /// Result of `schedule.get` (protocol 1.24).
    ScheduleTaskDetail(Box<ScheduleTaskDetail>),
    /// Result of `schedule.save` and `schedule.set_enabled` (protocol 1.24).
    ScheduleTask(Box<ScheduleTaskView>),
    /// Result of `schedule.run_now` (protocol 1.24).
    ScheduleRun(Box<ScheduleRun>),
    /// Result of `schedule.runs` (protocol 1.24).
    ScheduleRunPage(ScheduleRunPage),
    /// Result of `schedule.import_preview` (protocol 1.24).
    ScheduleImportPreview(Box<ScheduleImportPreview>),
    /// Result of `schedule.import` (protocol 1.24).
    ScheduleImported(Box<ScheduleImported>),
    /// Result of `search.query` (protocol 1.25).
    SearchResults(SearchResults),
    /// Result of `search.status` and `search.rebuild` (protocol 1.25).
    SearchStatus(SearchStatus),
    /// Result of `limits.get` (protocol 1.26).
    Limits(Box<super::limits::LimitsView>),
    /// Result of `rules.list` (protocol 1.27).
    Rules(super::rules::RuleList),
    /// Result of `rules.save` (protocol 1.27).
    RulesSaved(super::rules::RulesSaved),
    /// Result of `rules.test` (protocol 1.27).
    RuleTest(super::rules::RuleTestResult),
    /// Result of `providers.list` and `providers.refresh` (protocol 1.33).
    Providers(ProviderList),
    /// Result of `preview.config` (protocol 1.47).
    PreviewConfig(Box<crate::PreviewConfigReply>),
    /// Result of a preview review request (protocol 1.49).
    PreviewReview(crate::PreviewReviewReply),
    /// Result of a preview server action (protocol 1.50).
    PreviewServer(crate::PreviewServerReply),
    /// Owner-only navigation state of the current preview (protocol 1.53).
    PreviewNavigation(crate::PreviewNavigation),
    /// Owner-only tab selection and order of the current preview (protocol 1.54).
    PreviewTabs(crate::PreviewTabs),
    /// Owner's manual selection in the local project view.
    PreviewPick(crate::PreviewPickReply),
    /// Status of the desktop preview recording.
    PreviewRecord(crate::PreviewRecordReply),
    /// Local-only recording state or a transcript for the draft.
    Dictation(crate::DictationReply),
    /// Public settings or the receipt for a pending artifact publication.
    ArtifactPublication(crate::PublicationReply),
    /// Result of `artifacts.library` (protocol 1.46).
    ArtifactLibrary(Box<crate::ArtifactLibraryReply>),
    /// Bounded page of local device metadata.
    Devices(crate::DevicePage),
    /// The saved preference after a local `sync.theme` read or merge.
    Theme(crate::ThemeExchangeResult),
    /// Opaque target returned to the requesting session.
    DesktopAccess(Option<crate::DesktopAccess>),
    /// A pending owner card, if present.
    DesktopCard(Option<crate::DesktopCard>),
    /// Masked textual content from the authorized desktop target.
    DesktopSnapshot(crate::DesktopSnapshotText),
    /// Bounded inventory from the caller's own local desktop (IPC 1.78).
    DesktopApps(crate::DesktopApps),
    /// Local theme peer settings.
    ThemePeer(Box<crate::ThemePeerState>),
    /// Result of a local signed-plugin library operation.
    Plugins(Box<crate::PluginResult>),
    /// Result of revoking one local device grant.
    DeviceRevoked(crate::DeviceRevoked),
    /// One-time QR and manual code for the initiating desktop.
    PairingOffered(crate::PairingOffered),
    /// Current origin and public pending pairings.
    PairingList(crate::PairingList),
    /// Result of `telegram.settings` (protocol 1.45).
    Telegram(Box<crate::TelegramStatus>),
    /// Result of `providers.save` (protocol 1.33).
    ProviderSaved(Box<ProviderSaved>),
    /// Result of `providers.delete` (protocol 1.33).
    ProviderDeletion(ProviderDeletion),
    /// Result of `providers.test` (protocol 1.33).
    ProviderCheck(ProviderCheck),
    /// Result of `providers.models` (protocol 1.33).
    ProviderModels(ProviderModels),
    /// Result of `skills.list` (protocol 1.34).
    Skills(super::skills::SkillList),
    /// Result of `skills.search` (protocol 1.34).
    SkillCatalog(super::skills::SkillCatalog),
    /// Result of `skills.preview` (protocol 1.34).
    SkillPreview(Box<super::skills::SkillPreview>),
    /// Result of `skills.install` (protocol 1.34).
    SkillInstalled(super::skills::SkillInstalled),
    /// Result of `notes.list` (protocol 1.35).
    Notes(super::notes::NoteList),
    /// Result of `notes.search` (protocol 1.35).
    NoteHits(super::notes::NoteHits),
    /// Result of `notes.read` (protocol 1.35).
    Note(Box<super::notes::NoteView>),
    /// Result of `notes.capture` (protocol 1.35).
    NoteCaptured(super::notes::NoteCaptured),
    /// Result of `replies.start`, `replies.advance` and `replies.get` (protocol 1.38).
    ReplyView(Box<super::answers::ReplyView>),
    /// Result of `replies.list` (protocol 1.38).
    Replies(Vec<super::answers::ReplyView>),
    /// Result of `compat.status` and `compat.check` (protocol 1.40).
    CompatStatus(Box<super::tails::CompatStatus>),
    /// Result of `gh.pr_view` (protocol 1.40).
    GhPr(Box<super::tails::GhPr>),
    /// Result of `codex.config.write` (protocol 1.40).
    CodexConfigWritten(Box<super::tails::CodexConfigWritten>),
    /// Result of `instructions.read` (protocol 1.39).
    Instructions(Box<super::instructions::InstructionsView>),
    /// Result of `instructions.write` (protocol 1.39).
    InstructionsWritten(super::instructions::InstructionsWritten),
    /// Result of `agents.acp_check` (protocol 1.41).
    AcpChecked(Box<super::composer::AcpChecked>),
    /// Result of `agents.acp_add` (protocol 1.41).
    Agent(Box<super::composer::AgentInfo>),
}

impl Reply {
    /// Whether this reply has the type the protocol promises for `call`.
    ///
    /// The server checks this before sending, so a handler bug surfaces as an
    /// `internal` error instead of a client failing to decode the result.
    pub fn fits(&self, call: &Call) -> bool {
        match call {
            Call::BrowserStop | Call::BrowserStatus => matches!(self, Self::BrowserStop(_)),
            Call::BrowserHostState(_) => matches!(self, Self::HostStop(_)),
            Call::BrowserHostSync(_) => matches!(self, Self::BrowserHostSync(_)),
            Call::BrowserPair(_) => matches!(self, Self::BrowserPairs(_)),
            Call::Hello(_) => matches!(self, Self::Welcome(_)),
            Call::EngineStatus => matches!(self, Self::EngineStatus(_)),
            Call::ProjectsList => matches!(self, Self::Projects(_)),
            #[cfg(target_os = "linux")]
            Call::ProjectsPage(_) => matches!(self, Self::ProjectPage(_)),
            Call::SessionsList(_) => matches!(self, Self::SessionPage(_)),
            Call::SessionsGet(_) => matches!(self, Self::Session(_) | Self::SessionView(_)),
            Call::EnginePrepareUpdate(_) => matches!(self, Self::UpdateReady(_)),
            Call::SessionsCreate(_)
            | Call::SessionsPin(_)
            | Call::SessionsArchive(_)
            | Call::SessionsRename(_)
            | Call::SessionsMarkRead(_)
            | Call::SessionsSetProvider(_) => matches!(self, Self::Session(_)),
            Call::SessionsSummaries(_) => matches!(self, Self::SummaryPage(_)),
            Call::SessionsSend(_) => matches!(self, Self::QueueItem(_) | Self::Sent(_)),
            Call::SessionsSendPicked(_) => matches!(self, Self::Sent(_)),
            Call::QueueSteer(_)
            | Call::QueueEdit(_)
            | Call::QueueMove(_)
            | Call::QueueCancel(_) => matches!(self, Self::QueueItem(_)),
            Call::QueueList(query) if query.open_only.is_some() => {
                matches!(self, Self::QueueList(_))
            }
            Call::QueueList(_) => matches!(self, Self::QueueItems(_)),
            Call::HistoryRescan => matches!(self, Self::Rescan(_)),
            Call::ResourcesSnapshot => matches!(self, Self::Resources(_)),
            Call::SessionsRuntime(_) => matches!(self, Self::SessionRuntime(_)),
            Call::McpStatus => matches!(self, Self::McpStatus(_)),
            Call::McpRelease(_)
            | Call::McpSecretRemove(_)
            | Call::AttachmentsDelete(_)
            | Call::AgentsAcpRemove(_) => {
                matches!(self, Self::Flag(_))
            }
            Call::CommandsList(_) => matches!(self, Self::Commands(_)),
            Call::AttachmentsPut(_) => matches!(self, Self::Attachment(_)),
            Call::AgentsList => matches!(self, Self::Agents(_)),
            Call::SessionsConfigure(_) => matches!(self, Self::Configured(_)),
            Call::ModelsList(_) => matches!(self, Self::Models(_)),
            Call::ModesList(_) => matches!(self, Self::Modes(_)),
            Call::WorktreesCreate(_) => matches!(self, Self::WorktreeCreated(_)),
            Call::WorktreesList => matches!(self, Self::Worktrees(_)),
            Call::WorktreesRemove(_) => matches!(self, Self::WorktreeRemoval(_)),
            Call::GitStatus(_) => matches!(self, Self::GitStatus(_)),
            Call::GitDiff(_) => matches!(self, Self::GitDiff(_)),
            Call::GitCommit(_) => matches!(self, Self::GitCommitted(_)),
            Call::GitBranches(_) => matches!(self, Self::GitBranches(_)),
            Call::FilesList(_) => matches!(self, Self::FileListing(_)),
            Call::FilesRead(_) => matches!(self, Self::FilePage(_)),
            Call::SessionsHandoff(h) if h.mode == Some(HandoffMode::Create) => {
                matches!(self, Self::HandoffDone(_))
            }
            Call::SessionsHandoff(_) => matches!(self, Self::HandoffPreview(_)),
            Call::TerminalsOpen(_) => matches!(self, Self::Terminal(_)),
            Call::TerminalsList(_) => matches!(self, Self::Terminals(_)),
            Call::TerminalsSnapshot(_) => matches!(self, Self::TerminalSnapshot(_)),
            Call::ReviewsEstimate(_) => matches!(self, Self::ReviewEstimate(_)),
            Call::ReviewsStart(_) => matches!(self, Self::ReviewStarted(_)),
            Call::ReviewsGet(_) => matches!(self, Self::ReviewReport(_)),
            Call::ReviewsList(_) => matches!(self, Self::ReviewList(_)),
            Call::ReviewsCancel(_) => matches!(self, Self::ReviewRun(_)),
            Call::OutboxList(_) => matches!(self, Self::OutboxPage(_)),
            Call::OutboxGet(_) => matches!(self, Self::OutboxDetail(_)),
            Call::OutboxDecide(_) | Call::OutboxRetry(_) => matches!(self, Self::OutboxDecided(_)),
            Call::OutboxEdit(_) => matches!(self, Self::OutboxEntry(_)),
            Call::HookCheck(_) => matches!(self, Self::HookVerdict(_)),
            Call::ScheduleList => matches!(self, Self::ScheduleTasks(_)),
            Call::ScheduleGet(_) => matches!(self, Self::ScheduleTaskDetail(_)),
            Call::ScheduleSave(_) | Call::ScheduleSetEnabled(_) => {
                matches!(self, Self::ScheduleTask(_))
            }
            Call::ScheduleRunNow(_) => matches!(self, Self::ScheduleRun(_)),
            Call::ScheduleRuns(_) => matches!(self, Self::ScheduleRunPage(_)),
            Call::ScheduleImportPreview | Call::ScheduleImportPreviewSelected(_) => {
                matches!(self, Self::ScheduleImportPreview(_))
            }
            Call::ScheduleImport(_) => matches!(self, Self::ScheduleImported(_)),
            Call::SearchQuery(_) => matches!(self, Self::SearchResults(_)),
            Call::SearchStatus | Call::SearchRebuild => matches!(self, Self::SearchStatus(_)),
            Call::LimitsGet => matches!(self, Self::Limits(_)),
            Call::RulesList => matches!(self, Self::Rules(_)),
            Call::RulesSave(_) => matches!(self, Self::RulesSaved(_)),
            Call::RulesTest(_) => matches!(self, Self::RuleTest(_)),
            Call::ArtifactLibrary(_) => matches!(self, Self::ArtifactLibrary(_)),
            Call::PreviewConfig(_) => matches!(self, Self::PreviewConfig(_)),
            Call::PreviewReview(_) => matches!(self, Self::PreviewReview(_)),
            Call::PreviewServer(_) => matches!(self, Self::PreviewServer(_)),
            Call::PreviewView(_) => matches!(self, Self::Done),
            Call::PreviewNavigate(_) => matches!(self, Self::PreviewNavigation(_)),
            Call::PreviewTabs(_) => matches!(self, Self::PreviewTabs(_)),
            Call::PreviewPick(_) => matches!(self, Self::PreviewPick(_)),
            Call::PreviewRecord(_) => matches!(self, Self::PreviewRecord(_)),
            Call::Dictate(_) => matches!(self, Self::Dictation(_)),
            Call::ArtifactPublication(_) => matches!(self, Self::ArtifactPublication(_)),
            Call::SyncTheme(_) => matches!(self, Self::Theme(_)),
            Call::ThemePeer(_) => matches!(self, Self::ThemePeer(_)),
            Call::DesktopRequestAccess(_) => matches!(self, Self::DesktopAccess(_)),
            Call::DesktopCardNext => matches!(self, Self::DesktopCard(_)),
            Call::DesktopSnapshot(_) => matches!(self, Self::DesktopSnapshot(_)),
            Call::DesktopApps(_) => matches!(self, Self::DesktopApps(_)),
            Call::DesktopDecide(_) => matches!(self, Self::Done),
            Call::DesktopCheck(_)
            | Call::DesktopGrant(_)
            | Call::DesktopRevoke(_)
            | Call::DesktopReload => matches!(self, Self::Done),
            Call::Plugins(_) => matches!(self, Self::Plugins(_)),
            Call::DevicesList(_) => matches!(self, Self::Devices(_)),
            Call::DevicesRevoke(_) => matches!(self, Self::DeviceRevoked(_)),
            Call::PairingOffer(_) => matches!(self, Self::PairingOffered(_)),
            Call::PairingList => matches!(self, Self::PairingList(_)),
            Call::PairingConfirm(_) | Call::PairingRefuse(_) => matches!(self, Self::Done),
            Call::TelegramSettings(_) => matches!(self, Self::Telegram(_)),
            Call::ProvidersList | Call::ProvidersRefresh(_) => {
                matches!(self, Self::Providers(_))
            }
            Call::ProvidersSave(_) => matches!(self, Self::ProviderSaved(_)),
            Call::ProvidersDelete(_) => matches!(self, Self::ProviderDeletion(_)),
            Call::ProvidersTest(_) => matches!(self, Self::ProviderCheck(_)),
            Call::ProvidersModels(_) => matches!(self, Self::ProviderModels(_)),
            Call::SkillsList(_) => matches!(self, Self::Skills(_)),
            Call::SkillsSearch(_) => matches!(self, Self::SkillCatalog(_)),
            Call::SkillsPreview(_) => matches!(self, Self::SkillPreview(_)),
            Call::SkillsInstall(_) => matches!(self, Self::SkillInstalled(_)),
            Call::NotesList(_) => matches!(self, Self::Notes(_)),
            Call::NotesSearch(_) => matches!(self, Self::NoteHits(_)),
            Call::NotesRead(_) => matches!(self, Self::Note(_)),
            Call::NotesCapture(_) => matches!(self, Self::NoteCaptured(_)),
            Call::RepliesStart(_) | Call::RepliesAdvance(_) | Call::RepliesGet(_) => {
                matches!(self, Self::ReplyView(_))
            }
            Call::RepliesList(_) => matches!(self, Self::Replies(_)),
            Call::CompatStatus | Call::CompatCheck => matches!(self, Self::CompatStatus(_)),
            Call::GhPrView(_) => matches!(self, Self::GhPr(_)),
            Call::GhPrCreate(_) | Call::GhPush(_) => matches!(self, Self::OutboxEntry(_)),
            Call::CodexConfigWrite(_) => matches!(self, Self::CodexConfigWritten(_)),
            Call::InstructionsRead(_) => matches!(self, Self::Instructions(_)),
            Call::InstructionsWrite(_) => matches!(self, Self::InstructionsWritten(_)),
            Call::AgentsAcpCheck(_) => matches!(self, Self::AcpChecked(_)),
            Call::AgentsAcpAdd(_) => matches!(self, Self::Agent(_)),
            Call::RequestsList(_) => matches!(self, Self::Requests(_)),
            Call::RequestsInput(_) => matches!(self, Self::RequestInput(_)),
            Call::SessionsKill(_) => matches!(self, Self::Killed(_)),
            Call::McpCalls(_) => matches!(self, Self::McpCalls(_)),
            Call::McpReload(_) => matches!(self, Self::McpReload(_)),
            Call::McpProfiles => matches!(self, Self::McpProfiles(_)),
            Call::McpImport(_) => matches!(self, Self::McpImport(_)),
            Call::McpSecretList(_) => matches!(self, Self::McpSecretNames(_)),
            Call::ConnectorStart(_) => matches!(self, Self::ConnectorStarted(_)),
            Call::ConfigureSlack(_) | Call::ConnectorStatus(_) | Call::ConnectorCancel(_) => {
                matches!(self, Self::ConnectorStatus(_))
            }
            Call::McpConfig => matches!(self, Self::McpConfig(_)),
            Call::McpServerAdd(_)
            | Call::McpServerUpdate(_)
            | Call::McpServerRemove(_)
            | Call::McpProfileSet(_)
            | Call::McpProfileRemove(_) => matches!(self, Self::McpApplied(_)),
            Call::McpSessionProfile(_) => matches!(self, Self::McpSessionApplied(_)),
            Call::McpSessions => matches!(self, Self::McpSessions(_)),
            Call::EventsResume(_) => matches!(self, Self::Resumed(_)),
            Call::SessionsTranscript(_) => matches!(self, Self::Transcript(_)),
            Call::SessionsToolOutput(_) => matches!(self, Self::ToolOutput(_)),
            Call::SessionsImage(query) if query.as_file => matches!(self, Self::ImageFile(_)),
            Call::SessionsImage(_) => matches!(self, Self::Image(_)),
            Call::EngineShutdown
            | Call::McpRestart(_)
            | Call::McpStop(_)
            | Call::McpSecretSet(_)
            | Call::SessionsInterrupt(_)
            | Call::RequestsAnswer(_)
            | Call::SessionsSleep(_)
            | Call::SessionsDelete(_)
            | Call::QueueResume(_)
            | Call::EventsSubscribe(_)
            | Call::EventsUnsubscribe(_)
            | Call::SummariesSubscribe
            | Call::SummariesUnsubscribe
            | Call::EngineSubscribe
            | Call::EngineUnsubscribe
            | Call::GitApply(_)
            | Call::GitSwitch(_)
            | Call::GitBranchCreate(_)
            | Call::FilesWatch(_)
            | Call::FilesUnwatch(_)
            | Call::TerminalsInput(_)
            | Call::TerminalsResize(_)
            | Call::TerminalsClose(_)
            | Call::TerminalsSubscribe(_)
            | Call::TerminalsUnsubscribe(_)
            | Call::ScheduleDelete(_)
            | Call::RulesDelete(_)
            | Call::ProvidersSetKey(_)
            | Call::ProvidersClearKey(_)
            | Call::ProvidersSetDefault(_)
            | Call::SkillsSetState(_)
            | Call::ResourcesKill(_)
            | Call::ResourcesSubscribe(_)
            | Call::ResourcesUnsubscribe => matches!(self, Self::Done),
        }
    }
}

/// How a call ended.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Success, with the method's result (`null` for methods without one).
    Result(serde_json::Value),
    /// Failure.
    Error(RpcError),
}

// The untyped result can contain private paths, including the owner's current page.
impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Result(_) => f.write_str("Result(..)"),
            Self::Error(error) => f.debug_tuple("Error").field(error).finish(),
        }
    }
}

/// The answer to one request: `{"id":7,"result":…}` or `{"id":7,"error":{"code":…,"message":…}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// The id of the request this answers; `0` when the request could not be identified.
    pub id: u64,
    /// Result or error.
    #[serde(flatten)]
    pub outcome: Outcome,
}

impl Response {
    /// A successful response.
    pub fn ok(id: u64, reply: &Reply) -> Result<Self, serde_json::Error> {
        Ok(Self {
            id,
            outcome: Outcome::Result(serde_json::to_value(reply)?),
        })
    }

    /// A failed response.
    pub fn error(id: u64, error: RpcError) -> Self {
        Self {
            id,
            outcome: Outcome::Error(error),
        }
    }
}

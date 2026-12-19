//! Client → engine: requests and the parameters of every method.

use navak_core::model::{
    ProjectId, QueueItemId, SessionClass, SessionId, SessionOrigin, SessionState, SummaryOrder,
};
use navak_core::review::LineComment;
use serde::{Deserialize, Serialize};

use super::composer::{
    AttachmentRef, CommandsQuery, ConfigureSession, InterruptSession, ModelsQuery, ModesQuery,
    PutAttachment,
};
use super::feed::{ImageQuery, ResumeEvents, ToolOutputQuery, TranscriptQuery};
use super::files::{FilesList, FilesRead, FilesWatch};
use super::git::{
    CreateSession, CreateWorktree, GitApply, GitBranchCreate, GitCommit, GitDiffQuery,
    GitSessionRef, GitSwitch, RemoveWorktree,
};
use super::handoff::HandoffSession;
use super::hook::HookCheck;
use super::instructions::{ReadInstructions, WriteInstructions};
use super::mcp::{
    McpCalls, McpImport, McpProfileRemove, McpProfileSet, McpRelease, McpReloadParams,
    McpSecretList, McpSecretName, McpSecretSet, McpServerRef, McpServerRemove, McpServerSave,
    McpSessionProfile,
};
use super::notes::{CaptureNote, ListNotes, ReadNote, SearchNotes};
use super::outbox::{DecideOutbox, EditOutbox, OutboxQuery, OutboxRef, RetryOutbox};
use super::providers::{
    DeleteProvider, ProviderRef, ProviderTarget, RefreshProviders, SaveProvider, SetProviderKey,
    SetSessionProvider,
};
use super::requests::{AnswerRequest, RequestInputQuery, RequestsQuery};
use super::reviews::{ReviewEstimateQuery, ReviewRef, ReviewsQuery, StartReview};
use super::rules::{DeleteRule, SaveRules, TestRule};
use super::schedule::{
    ImportSchedule, SaveScheduleTask, ScheduleRunsQuery, ScheduleTaskRef, SetScheduleEnabled,
};
use super::search::SearchQuery;
use super::skills::{InstallSkill, ListSkills, PreviewSkill, SearchSkills, SetSkillState};
use super::terminal::{
    OpenTerminal, ResizeTerminal, TerminalInput, TerminalRef, TerminalSnapshotQuery, TerminalsQuery,
};
use crate::version::ProtocolVersion;

/// One request line: an id chosen by the client plus the method and its parameters.
///
/// On the wire: `{"id":7,"method":"sessions.get","params":{"id":"…"}}`.
/// Ids are echoed in the response, so a client may have many calls in flight.
/// Id `0` is reserved: the engine uses it to answer lines it could not attribute to a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Client-chosen identifier, unique among the client's calls in flight.
    pub id: u64,
    /// The method and its parameters.
    #[serde(flatten)]
    pub call: Call,
}

/// Every method of the protocol with its parameters.
///
/// Methods without parameters have no `params` key on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params")]
pub enum Call {
    /// Set the browser stop latch.
    #[serde(rename = "browser.stop")]
    BrowserStop,
    /// Read the current latch and live counts.
    #[serde(rename = "browser.status")]
    BrowserStatus,
    /// Report native state and check for an outstanding stop.
    #[serde(rename = "browser.host_state")]
    BrowserHostState(crate::HostStopState),
    /// Stop and pairing state of one installed native host (IPC 1.81).
    #[serde(rename = "browser.host_sync")]
    BrowserHostSync(crate::BrowserHostSync),
    /// Inspect and manage current browser offers from the registered owner window.
    #[serde(rename = "browser.pair")]
    BrowserPair(crate::BrowserPairRequest),
    /// Provision the registered Slack app from the owner desktop.
    #[serde(rename = "mcp.connector.slack.configure")]
    ConfigureSlack(crate::SlackApplication),
    /// Prepare a built-in connector for explicit browser authorization.
    #[serde(rename = "mcp.connector.start")]
    ConnectorStart(crate::ConnectorRef),
    /// Read a connector's public status.
    #[serde(rename = "mcp.connector.status")]
    ConnectorStatus(crate::ConnectorRef),
    /// Cancel the displayed interactive login.
    #[serde(rename = "mcp.connector.cancel")]
    ConnectorCancel(crate::ConnectorCancel),
    /// Handshake; must be the first request on a connection. Answered with [`crate::Welcome`].
    #[serde(rename = "hello")]
    Hello(Hello),
    /// Engine version, uptime and session counts. Answered with [`crate::EngineStatus`].
    #[serde(rename = "engine.status")]
    EngineStatus,
    /// Read or merge the saved theme on the owner's local machine.
    #[serde(rename = "sync.theme")]
    SyncTheme(crate::ThemeExchange),
    /// Manage theme links from the registered owner window.
    #[serde(rename = "sync.theme_peer")]
    ThemePeer(crate::ThemePeerRequest),
    /// Local desktop consent (protocol 1.70).
    #[serde(rename = "desktop.request_access")]
    DesktopRequestAccess(crate::DesktopAccessRequest),
    /// Local desktop consent (protocol 1.70).
    #[serde(rename = "desktop.card.next")]
    DesktopCardNext,
    /// Local desktop consent (protocol 1.70).
    #[serde(rename = "desktop.card.decide")]
    DesktopDecide(crate::DesktopDecision),
    /// Check a desktop action for a session-bound target.
    #[serde(rename = "desktop.check")]
    DesktopCheck(crate::DesktopCheck),
    /// Read masked text from one owner-approved interactive target (1.77).
    #[serde(rename = "desktop.snapshot")]
    DesktopSnapshot(crate::DesktopSnapshotRequest),
    /// Read-only application inventory (IPC 1.78).
    #[serde(rename = "desktop.apps")]
    DesktopApps(crate::DesktopAppsRequest),
    /// Confirm a pending owner card. Closed until verified cards are available.
    #[serde(rename = "desktop.grant")]
    DesktopGrant(crate::DesktopGrant),
    /// Revoke the selected application in this session.
    #[serde(rename = "desktop.revoke")]
    DesktopRevoke(crate::DesktopRevoke),
    /// Apply the desktop policy after saving the installation configuration.
    #[serde(rename = "desktop.reload")]
    DesktopReload,
    /// Manage the local signed plugin library.
    #[serde(rename = "plugins.manage")]
    Plugins(crate::PluginRequest),
    /// Page through paired device metadata from the owner's machine.
    #[serde(rename = "devices.list")]
    DevicesList(crate::DeviceList),
    /// Permanently revoke one trusted device from the owner's machine.
    #[serde(rename = "devices.revoke")]
    DevicesRevoke(crate::DeviceRef),
    /// Create a one-time QR for the local desktop.
    #[serde(rename = "pairing.offer")]
    PairingOffer(crate::PairingOfferRequest),
    /// Read open pairings without their one-time credentials.
    #[serde(rename = "pairing.list")]
    PairingList,
    /// Approve the phone the owner checked.
    #[serde(rename = "pairing.confirm")]
    PairingConfirm(crate::PairingConfirm),
    /// Refuse a pending phone or cancel an open offer.
    #[serde(rename = "pairing.refuse")]
    PairingRefuse(crate::PairingRef),
    /// Read or change Telegram settings from the owner's local window.
    #[serde(rename = "telegram.settings")]
    TelegramSettings(crate::TelegramSettings),
    /// Show checked preview configurations for the selected session.
    #[serde(rename = "preview.config")]
    PreviewConfig(crate::PreviewConfigRequest),
    /// Prepare a masked local launch review.
    #[serde(rename = "preview.review")]
    PreviewReview(crate::PreviewReviewRequest),
    /// Control a desktop-approved local preview.
    #[serde(rename = "preview.server")]
    PreviewServer(crate::PreviewServerRequest),
    /// Show, position or close a manual local preview on the desktop.
    #[serde(rename = "preview.view")]
    PreviewView(crate::PreviewViewRequest),
    /// Navigate the installed owner's current view of an approved local server.
    #[serde(rename = "preview.navigate")]
    PreviewNavigate(crate::PreviewNavigateRequest),
    /// Manage tabs in the installed owner's current view of an approved local server.
    #[serde(rename = "preview.tabs")]
    PreviewTabs(crate::PreviewTabsRequest),
    /// Read a structural element chosen by the owner in a local preview.
    #[serde(rename = "preview.pick")]
    PreviewPick(crate::PreviewPickRequest),
    /// Record explicit frames of the registered desktop preview (1.58).
    #[serde(rename = "preview.record")]
    PreviewRecord(crate::PreviewRecordRequest),
    /// Local microphone controls from a confirmed desktop.
    #[serde(rename = "voice.dictate")]
    Dictate(crate::DictationRequest),
    /// Configure or hold publication of an artifact from the desktop.
    #[serde(rename = "artifacts.publication")]
    ArtifactPublication(crate::PublicationRequest),
    /// Open the owner's local artifact library.
    #[serde(rename = "artifacts.library")]
    ArtifactLibrary(crate::ArtifactLibraryRequest),
    /// Ask the engine to stop. Answered with `null` before the engine begins to stop.
    #[serde(rename = "engine.shutdown")]
    EngineShutdown,
    /// All known projects. Answered with `Vec<Project>`.
    #[serde(rename = "projects.list")]
    ProjectsList,
    /// A bounded page of the Linux diagnostic catalog (1.75).
    #[cfg(target_os = "linux")]
    #[serde(rename = "projects.page")]
    ProjectsPage(crate::ProjectPageRequest),
    /// A filtered page of sessions. Answered with [`crate::SessionPage`].
    #[serde(rename = "sessions.list")]
    SessionsList(ListSessions),
    /// One session. Answered with `Session`.
    #[serde(rename = "sessions.get")]
    SessionsGet(SessionRef),
    /// Create a session. Answered with the new `Session`. With `worktree`
    /// (protocol 1.17) the session runs in a new git worktree of its `cwd`.
    #[serde(rename = "sessions.create")]
    SessionsCreate(CreateSession),
    /// Queue a message for a session. Answered with the new `QueueItem`.
    #[serde(rename = "sessions.send")]
    SessionsSend(SendMessage),
    /// Queue a message with elements explicitly selected on the local desktop (1.60).
    #[serde(rename = "sessions.send_picked")]
    SessionsSendPicked(SendPicked),
    /// Stop the running turn. Answered with `null`. `resume_queue` since
    /// protocol 1.7; the parameters of 1.6 (`{id}`) still read.
    #[serde(rename = "sessions.interrupt")]
    SessionsInterrupt(InterruptSession),
    /// Stop the session's process now; the conversation stays resumable. Answered with `null`.
    #[serde(rename = "sessions.sleep")]
    SessionsSleep(SessionRef),
    /// Forget a session. Answered with `null`.
    #[serde(rename = "sessions.delete")]
    SessionsDelete(SessionRef),
    /// Whether the session's queue is paused and whether it waits for a
    /// process slot. Answered with [`crate::SessionRuntime`]. Added in protocol 1.2.
    #[serde(rename = "sessions.runtime")]
    SessionsRuntime(SessionRef),
    /// The queue of one session in delivery order. Answered with `Vec<QueueItem>`.
    #[serde(rename = "queue.list")]
    QueueList(QueueRef),
    /// Replace the text of a message that has not been sent yet. Answered with the `QueueItem`.
    #[serde(rename = "queue.edit")]
    QueueEdit(EditQueueItem),
    /// Move a message within its queue. Answered with the `QueueItem`.
    #[serde(rename = "queue.move")]
    QueueMove(MoveQueueItem),
    /// Withdraw a message that has not been sent yet. Answered with the `QueueItem`.
    #[serde(rename = "queue.cancel")]
    QueueCancel(QueueItemRef),
    /// A page of the session list in its light form. Answered with
    /// [`crate::SummaryPage`]. Added in protocol 1.4, like every method and
    /// event about the session list.
    #[serde(rename = "sessions.summaries")]
    SessionsSummaries(ListSummaries),
    /// Pin or unpin a session. Answered with the `Session` as stored.
    #[serde(rename = "sessions.pin")]
    SessionsPin(PinSession),
    /// Move a session to the archive or back. Answered with the `Session` as
    /// stored. Refused with `conflict` while a turn runs or messages wait.
    #[serde(rename = "sessions.archive")]
    SessionsArchive(ArchiveSession),
    /// Give a session the user's own title, or return to the automatic one.
    /// Answered with the `Session` as stored.
    #[serde(rename = "sessions.rename")]
    SessionsRename(RenameSession),
    /// The user has seen the session's last turn. Answered with the `Session` as stored.
    #[serde(rename = "sessions.mark_read")]
    SessionsMarkRead(SessionRef),
    /// Start receiving changes of the session list (`summary.*` events) and
    /// nothing else. Answered with `null`.
    #[serde(rename = "summaries.subscribe")]
    SummariesSubscribe,
    /// Stop receiving changes of the session list. Answered with `null`.
    #[serde(rename = "summaries.unsubscribe")]
    SummariesUnsubscribe,
    /// Resume delivery of a paused queue. Answered with `null`. Added in protocol 1.2.
    #[serde(rename = "queue.resume")]
    QueueResume(SessionRef),
    /// Start receiving events of one session, or of all sessions. Answered with `null`.
    #[serde(rename = "events.subscribe")]
    EventsSubscribe(Subscription),
    /// Stop receiving events of one session, or every event. Answered with `null`.
    #[serde(rename = "events.unsubscribe")]
    EventsUnsubscribe(Subscription),
    /// Re-read the agents' history on disk. Answered with [`crate::RescanSummary`].
    #[serde(rename = "history.rescan")]
    HistoryRescan,
    /// Memory of every live session and of the engine. Answered with [`crate::ResourceSnapshot`].
    #[serde(rename = "resources.snapshot")]
    ResourcesSnapshot,
    /// The MCP gateway and every served server. Answered with
    /// [`crate::McpStatus`]. Added in protocol 1.3, like every `mcp.*` method.
    #[serde(rename = "mcp.status")]
    McpStatus,
    /// Stop a server and start it again, forgetting its failures. Answered with `null`.
    #[serde(rename = "mcp.restart")]
    McpRestart(McpServerRef),
    /// Stop a server now; the next call starts it. Answered with `null`.
    #[serde(rename = "mcp.stop")]
    McpStop(McpServerRef),
    /// End the lease a client holds on an `exclusive` server. Answered with
    /// `true` when it held one.
    #[serde(rename = "mcp.release")]
    McpRelease(McpRelease),
    /// The newest call records. Answered with `Vec<CallRecord>`, newest first.
    #[serde(rename = "mcp.calls")]
    McpCalls(McpCalls),
    /// Re-read `mcp.toml` and apply it. Answered with [`crate::McpReloadSummary`].
    /// Parameters since protocol 1.37; `null` (as an older client sends) is no parameters.
    #[serde(rename = "mcp.reload")]
    McpReload(Option<McpReloadParams>),
    /// Profiles and the default one. Answered with [`crate::McpProfiles`].
    #[serde(rename = "mcp.profiles")]
    McpProfiles,
    /// Import servers from Claude Code and `mcp-proxy` configurations.
    /// Answered with [`crate::McpImportSummary`].
    #[serde(rename = "mcp.import")]
    McpImport(McpImport),
    /// Store a server secret in the Windows credential store. Answered with `null`.
    #[serde(rename = "mcp.secret.set")]
    McpSecretSet(McpSecretSet),
    /// Delete a server secret. Answered with `true` when it existed.
    #[serde(rename = "mcp.secret.remove")]
    McpSecretRemove(McpSecretName),
    /// Names of the stored secrets, never values. Answered with `Vec<McpSecretName>`.
    #[serde(rename = "mcp.secret.list")]
    McpSecretList(McpSecretList),
    /// `mcp.toml` as written, with its fingerprint. Answered with [`crate::McpConfigView`].
    /// Added in protocol 1.37, like the methods below up to `mcp.sessions`.
    #[serde(rename = "mcp.config")]
    McpConfig,
    /// Add a server to `mcp.toml` and serve it at once. Answered with
    /// [`crate::McpConfigApplied`].
    #[serde(rename = "mcp.server.add")]
    McpServerAdd(McpServerSave),
    /// Replace a server's definition and apply it at once. Answered with
    /// [`crate::McpConfigApplied`].
    #[serde(rename = "mcp.server.update")]
    McpServerUpdate(McpServerSave),
    /// Remove a server no profile names; its process ends. Answered with
    /// [`crate::McpConfigApplied`].
    #[serde(rename = "mcp.server.remove")]
    McpServerRemove(McpServerRemove),
    /// Create or replace a profile. Answered with [`crate::McpConfigApplied`].
    #[serde(rename = "mcp.profile.set")]
    McpProfileSet(McpProfileSet),
    /// Remove a profile no session uses. Answered with [`crate::McpConfigApplied`].
    #[serde(rename = "mcp.profile.remove")]
    McpProfileRemove(McpProfileRemove),
    /// Move a session, running or not, to another profile. Answered with
    /// [`crate::McpSessionApplied`].
    #[serde(rename = "mcp.session.profile")]
    McpSessionProfile(McpSessionProfile),
    /// The servers of every session with a running process. Answered with
    /// `Vec<McpSessionView>`.
    #[serde(rename = "mcp.sessions")]
    McpSessions,
    /// Receive one session's events from a stream position on, after sending
    /// again those the connection missed. Answered with [`crate::Resumed`].
    /// Added in protocol 1.5, like the other feed methods below.
    #[serde(rename = "events.resume")]
    EventsResume(ResumeEvents),
    /// A page of a session's transcript, newest first. Answered with
    /// [`crate::TranscriptPage`].
    #[serde(rename = "sessions.transcript")]
    SessionsTranscript(TranscriptQuery),
    /// The whole output of one tool call. Answered with [`crate::ToolOutput`].
    #[serde(rename = "sessions.tool_output")]
    SessionsToolOutput(ToolOutputQuery),
    /// The bytes of one picture. Answered with [`crate::ImageData`], or with
    /// [`crate::ImageFile`] when `as_file` is set (protocol 1.10).
    #[serde(rename = "sessions.image")]
    SessionsImage(ImageQuery),
    /// The slash commands and skills of a session (or of a project directory)
    /// and what its agent can do. Answered with [`crate::CommandList`].
    /// Added in protocol 1.6, like the methods below.
    #[serde(rename = "commands.list")]
    CommandsList(CommandsQuery),
    /// Store a file, or a piece of one, for a later message. Answered with
    /// the `Attachment`.
    #[serde(rename = "attachments.put")]
    AttachmentsPut(PutAttachment),
    /// Delete an attachment that is no longer wanted. Answered with `true`
    /// when it existed.
    #[serde(rename = "attachments.delete")]
    AttachmentsDelete(AttachmentRef),
    /// The agents this engine knows and what it can do with each. Answered
    /// with `Vec<AgentInfo>`.
    #[serde(rename = "agents.list")]
    AgentsList,
    /// Make a waiting message go into the running turn. Answered with the
    /// `QueueItem`. Added in protocol 1.7, like the methods below.
    #[serde(rename = "queue.steer")]
    QueueSteer(QueueItemRef),
    /// Change model, effort, permission mode or MCP profile of a session.
    /// Answered with [`crate::Configured`].
    #[serde(rename = "sessions.configure")]
    SessionsConfigure(ConfigureSession),
    /// The models of an agent and their effort levels. Answered with
    /// [`crate::ModelList`].
    #[serde(rename = "models.list")]
    ModelsList(ModelsQuery),
    /// Requests of agents waiting for the user, oldest first. Answered with
    /// a list of [`navak_core::request::PendingRequest`]. Added in protocol
    /// 1.8, like `requests.answer`.
    #[serde(rename = "requests.list")]
    RequestsList(RequestsQuery),
    /// Answer a request of an agent. Answered with `null`.
    #[serde(rename = "requests.answer")]
    RequestsAnswer(AnswerRequest),
    /// Kill the session's processes now, without the graceful exit of
    /// `sessions.sleep`. Answered with [`navak_core::model::KillOutcome`] once
    /// they are gone. Added in protocol 1.11.
    #[serde(rename = "sessions.kill")]
    SessionsKill(SessionRef),
    /// The whole tool input of a waiting request, when the announcement
    /// left it out. Answered with [`crate::RequestInput`]. Added in protocol
    /// 1.13.
    #[serde(rename = "requests.input")]
    RequestsInput(RequestInputQuery),
    /// Get ready to be replaced by a new version: stop starting turns, let
    /// a running one finish within `turn_wait_ms`, put every session to
    /// sleep, save, then answer and exit. Answered with
    /// [`crate::UpdateReady`] once everything is saved. Added in protocol
    /// 1.14.
    #[serde(rename = "engine.prepare_update")]
    EnginePrepareUpdate(PrepareUpdate),
    /// The permission modes of an agent: name, description, how dangerous.
    /// Answered with [`crate::ModeList`]. Added in protocol 1.15.
    #[serde(rename = "modes.list")]
    ModesList(ModesQuery),
    /// Make a git worktree of a repository. Answered with
    /// [`crate::WorktreeCreated`]. Added in protocol 1.17, like every
    /// `worktrees.*` and `git.*` method.
    #[serde(rename = "worktrees.create")]
    WorktreesCreate(CreateWorktree),
    /// The worktrees Navak made, with the sessions working in each.
    /// Answered with [`crate::WorktreeList`].
    #[serde(rename = "worktrees.list")]
    WorktreesList,
    /// Report a worktree's unsaved work, or remove it. Answered with
    /// [`crate::WorktreeRemoval`].
    #[serde(rename = "worktrees.remove")]
    WorktreesRemove(RemoveWorktree),
    /// Branch and changed paths of a session's working tree. Answered with
    /// [`crate::GitStatus`].
    #[serde(rename = "git.status")]
    GitStatus(GitSessionRef),
    /// The diff of a session's working tree by file and hunk. Answered with
    /// [`crate::GitDiff`].
    #[serde(rename = "git.diff")]
    GitDiff(GitDiffQuery),
    /// Stage, unstage or discard a hunk or a file. Answered with `null`.
    #[serde(rename = "git.apply")]
    GitApply(GitApply),
    /// Commit what is staged. Answered with [`crate::GitCommitted`].
    #[serde(rename = "git.commit")]
    GitCommit(GitCommit),
    /// Local branches. Answered with [`crate::GitBranches`].
    #[serde(rename = "git.branches")]
    GitBranches(GitSessionRef),
    /// Switch the working tree to a local branch. Answered with `null`.
    #[serde(rename = "git.switch")]
    GitSwitch(GitSwitch),
    /// Create a local branch without switching to it. Answered with `null`.
    #[serde(rename = "git.branch_create")]
    GitBranchCreate(GitBranchCreate),
    /// One page of a directory of a session's folder. Answered with
    /// [`crate::FileListing`]. Added in protocol 1.18, like every `files.*`
    /// method and `sessions.handoff`.
    #[serde(rename = "files.list")]
    FilesList(FilesList),
    /// One page of a file of a session's folder. Answered with
    /// [`crate::FilePage`].
    #[serde(rename = "files.read")]
    FilesRead(FilesRead),
    /// Start receiving `files.changed` for a directory of a session's folder
    /// on this connection. Answered with `null`.
    #[serde(rename = "files.watch")]
    FilesWatch(FilesWatch),
    /// Stop receiving `files.changed` for a directory. Answered with `null`.
    #[serde(rename = "files.unwatch")]
    FilesUnwatch(FilesWatch),
    /// Hand a session over to another agent: the summary first, then the new
    /// session. Answered with [`crate::HandoffPreview`] or
    /// [`crate::HandoffDone`], by `mode`.
    #[serde(rename = "sessions.handoff")]
    SessionsHandoff(HandoffSession),
    /// Start a shell on a terminal in a session's folder and subscribe this
    /// connection to it. Answered with [`crate::TerminalInfo`]. Added in
    /// protocol 1.19, like every `terminals.*` method.
    #[serde(rename = "terminals.open")]
    TerminalsOpen(OpenTerminal),
    /// Type into a terminal. Answered with `null`.
    #[serde(rename = "terminals.input")]
    TerminalsInput(TerminalInput),
    /// Change the size of a terminal. Answered with `null`.
    #[serde(rename = "terminals.resize")]
    TerminalsResize(ResizeTerminal),
    /// Kill a terminal's shell with everything it started, and forget the
    /// terminal. Answered with `null`.
    #[serde(rename = "terminals.close")]
    TerminalsClose(TerminalRef),
    /// The terminals and the shells this machine has. Answered with
    /// [`crate::TerminalList`].
    #[serde(rename = "terminals.list")]
    TerminalsList(TerminalsQuery),
    /// The whole screen of a terminal and a page of its scrollback.
    /// Answered with [`crate::TerminalSnapshot`].
    #[serde(rename = "terminals.snapshot")]
    TerminalsSnapshot(TerminalSnapshotQuery),
    /// Receive `terminal.output` and `terminal.exited` of a terminal on this
    /// connection. Answered with `null`.
    #[serde(rename = "terminals.subscribe")]
    TerminalsSubscribe(TerminalRef),
    /// Stop receiving a terminal's events. Answered with `null`.
    #[serde(rename = "terminals.unsubscribe")]
    TerminalsUnsubscribe(TerminalRef),
    /// What a review of a session's diff by two agents would take; nothing runs.
    /// Answered with [`crate::ReviewEstimate`]. Added in protocol 1.20, like every
    /// `reviews.*` method.
    #[serde(rename = "reviews.estimate")]
    ReviewsEstimate(ReviewEstimateQuery),
    /// Start the review of an estimate. Answered with [`crate::ReviewStarted`].
    #[serde(rename = "reviews.start")]
    ReviewsStart(StartReview),
    /// A review with its findings. Answered with [`crate::ReviewReport`].
    #[serde(rename = "reviews.get")]
    ReviewsGet(ReviewRef),
    /// Reviews, newest first. Answered with [`crate::ReviewList`].
    #[serde(rename = "reviews.list")]
    ReviewsList(ReviewsQuery),
    /// Stop a review; its agents' processes are killed. Answered with
    /// [`crate::ReviewRun`].
    #[serde(rename = "reviews.cancel")]
    ReviewsCancel(ReviewRef),
    /// Entries of the outbox, newest first. Answered with [`crate::OutboxPage`].
    /// Added in protocol 1.21, like every `outbox.*` method.
    #[serde(rename = "outbox.list")]
    OutboxList(OutboxQuery),
    /// An entry with its log. Answered with [`crate::OutboxDetail`].
    #[serde(rename = "outbox.get")]
    OutboxGet(OutboxRef),
    /// Approve or reject an entry. Answered with [`crate::OutboxDecided`].
    #[serde(rename = "outbox.decide")]
    OutboxDecide(DecideOutbox),
    /// Change the text of an entry that still waits. Answered with
    /// [`crate::OutboxEntry`].
    #[serde(rename = "outbox.edit")]
    OutboxEdit(EditOutbox),
    /// Check a command an agent of a Navak session is about to run, from the agent's
    /// own hook. Answered with [`crate::HookVerdict`]. Added in protocol 1.23.
    #[serde(rename = "hook.check")]
    HookCheck(HookCheck),
    /// Every scheduled task. Answered with [`crate::ScheduleTaskList`]. Added in protocol
    /// 1.24, like every `schedule.*` method.
    #[serde(rename = "schedule.list")]
    ScheduleList,
    /// A task with its latest runs. Answered with [`crate::ScheduleTaskDetail`].
    #[serde(rename = "schedule.get")]
    ScheduleGet(ScheduleTaskRef),
    /// Create or replace a task. Answered with [`crate::ScheduleTaskView`].
    #[serde(rename = "schedule.save")]
    ScheduleSave(SaveScheduleTask),
    /// Delete a task and its runs; refused while a run goes.
    #[serde(rename = "schedule.delete")]
    ScheduleDelete(ScheduleTaskRef),
    /// Switch a task on or off. Answered with [`crate::ScheduleTaskView`].
    #[serde(rename = "schedule.set_enabled")]
    ScheduleSetEnabled(SetScheduleEnabled),
    /// Start a task now. Answered with [`crate::ScheduleRun`].
    #[serde(rename = "schedule.run_now")]
    ScheduleRunNow(ScheduleTaskRef),
    /// Runs, newest first. Answered with [`crate::ScheduleRunPage`].
    #[serde(rename = "schedule.runs")]
    ScheduleRuns(ScheduleRunsQuery),
    /// Claude Desktop's tasks, read for import. Answered with
    /// [`crate::ScheduleImportPreview`].
    #[serde(rename = "schedule.import_preview")]
    ScheduleImportPreview,
    /// Preview only the named task folders (1.74). Same reply as full discovery.
    #[serde(rename = "schedule.import_preview_selected")]
    ScheduleImportPreviewSelected(ImportSchedule),
    /// Import Claude Desktop's tasks, switched off. Answered with
    /// [`crate::ScheduleImported`].
    #[serde(rename = "schedule.import")]
    ScheduleImport(ImportSchedule),
    /// Find places in the text of past sessions. Answered with [`crate::SearchResults`].
    /// Added in protocol 1.25, like every `search.*` method.
    #[serde(rename = "search.query")]
    SearchQuery(SearchQuery),
    /// How far indexing of the history got. Answered with [`crate::SearchStatus`].
    #[serde(rename = "search.status")]
    SearchStatus,
    /// Throw the search index away and build it again from the history. Answered with
    /// [`crate::SearchStatus`] once the new pass is asked for.
    #[serde(rename = "search.rebuild")]
    SearchRebuild,
    /// The agents' subscription limits as last seen. Answered with
    /// [`crate::LimitsView`]. Added in protocol 1.26.
    #[serde(rename = "limits.get")]
    LimitsGet,
    /// Every tool rule, built-in and the owner's, broken ones with their problem.
    /// Answered with [`crate::RuleList`]. Added in protocol 1.27, like every `rules.*`
    /// method.
    #[serde(rename = "rules.list")]
    RulesList,
    /// Add or replace the owner's tool rules. Answered with [`crate::RulesSaved`].
    #[serde(rename = "rules.save")]
    RulesSave(SaveRules),
    /// Delete one of the owner's tool rules. Answered with `null`.
    #[serde(rename = "rules.delete")]
    RulesDelete(DeleteRule),
    /// What would happen to a call and why, without anything running. Answered with
    /// [`crate::RuleTestResult`].
    #[serde(rename = "rules.test")]
    RulesTest(Box<TestRule>),
    /// Start receiving the engine-wide events (the outbox, limits, schedule, rules, notices,
    /// MCP servers) without subscribing to any session. Answered with `null`. Added in
    /// protocol 1.28, like `engine.unsubscribe` and `outbox.retry`.
    #[serde(rename = "engine.subscribe")]
    EngineSubscribe,
    /// Stop receiving the engine-wide events this connection asked for with
    /// `engine.subscribe`. Answered with `null`.
    #[serde(rename = "engine.unsubscribe")]
    EngineUnsubscribe,
    /// Carry out a failed outbox entry once more, by a person's explicit action. Answered
    /// with [`crate::OutboxDecided`].
    #[serde(rename = "outbox.retry")]
    OutboxRetry(RetryOutbox),
    /// Every provider, built-in and custom, with its state, and the default one.
    /// Answered with [`crate::ProviderList`]. Added in protocol 1.33, like every
    /// `providers.*` method and `sessions.set_provider`.
    #[serde(rename = "providers.list")]
    ProvidersList,
    /// Work out the state of one provider or of all again (a built-in one's sign-in at
    /// most once in five minutes). Answered with [`crate::ProviderList`], holding only
    /// the provider named when `id` is given.
    #[serde(rename = "providers.refresh")]
    ProvidersRefresh(RefreshProviders),
    /// Add or change a custom provider. Answered with [`crate::ProviderSaved`].
    #[serde(rename = "providers.save")]
    ProvidersSave(Box<SaveProvider>),
    /// Store the key of a custom provider, bound to its address. Answered with `null`.
    #[serde(rename = "providers.set_key")]
    ProvidersSetKey(SetProviderKey),
    /// Forget the key of a custom provider. Answered with `null`.
    #[serde(rename = "providers.clear_key")]
    ProvidersClearKey(ProviderRef),
    /// Count what a custom provider's deletion touches, or delete it with `confirm`.
    /// Answered with [`crate::ProviderDeletion`]; refused with `conflict` while a
    /// session of it has a process.
    #[serde(rename = "providers.delete")]
    ProvidersDelete(DeleteProvider),
    /// Check that a provider answers: a built-in one by its CLI's sign-in, a custom one
    /// with a request of one token. Answered with [`crate::ProviderCheck`].
    #[serde(rename = "providers.test")]
    ProvidersTest(ProviderTarget),
    /// Read a custom provider's own model list, storing nothing. Answered with
    /// [`crate::ProviderModels`].
    #[serde(rename = "providers.models")]
    ProvidersModels(ProviderTarget),
    /// Choose the provider new sessions get. Answered with `null`.
    #[serde(rename = "providers.set_default")]
    ProvidersSetDefault(ProviderRef),
    /// Move a session without a process to another provider of the same agent, with the
    /// user's confirmation. Answered with the `Session` as stored.
    #[serde(rename = "sessions.set_provider")]
    SessionsSetProvider(SetSessionProvider),
    /// The skills of both agents for a folder, with their state. Answered with
    /// [`crate::SkillList`]. Added in protocol 1.34, like every `skills.*` method.
    #[serde(rename = "skills.list")]
    SkillsList(ListSkills),
    /// Switch one listed skill through its agent's own settings. Answered with `null`.
    #[serde(rename = "skills.set_state")]
    SkillsSetState(SetSkillState),
    /// Search the public skill catalog. Answered with [`crate::SkillCatalog`].
    #[serde(rename = "skills.search")]
    SkillsSearch(SearchSkills),
    /// Download a skill at one commit and check it, writing nothing to any skills
    /// folder. Answered with [`crate::SkillPreview`].
    #[serde(rename = "skills.preview")]
    SkillsPreview(PreviewSkill),
    /// Put a previewed skill into place, when the hash matches. Answered with
    /// [`crate::SkillInstalled`].
    #[serde(rename = "skills.install")]
    SkillsInstall(InstallSkill),
    /// The notes of the notes folder, newest first. Answered with [`crate::NoteList`].
    /// Added in protocol 1.35, like every `notes.*` method.
    #[serde(rename = "notes.list")]
    NotesList(ListNotes),
    /// Find notes by words. Answered with [`crate::NoteHits`].
    #[serde(rename = "notes.search")]
    NotesSearch(SearchNotes),
    /// One note with its text and fingerprint. Answered with [`crate::NoteView`].
    #[serde(rename = "notes.read")]
    NotesRead(ReadNote),
    /// Write a quick note from a session as a new file, or show it with `preview`.
    /// Answered with [`crate::NoteCaptured`].
    #[serde(rename = "notes.capture")]
    NotesCapture(CaptureNote),
    /// End one process of a session's tree, only if it is still the process the snapshot
    /// showed. Answered with `null`. Added in protocol 1.38, like the `replies.*` methods.
    #[serde(rename = "resources.kill")]
    ResourcesKill(crate::KillProcess),
    /// Start a reply to a client from a draft. Answered with [`crate::ReplyView`].
    #[serde(rename = "replies.start")]
    RepliesStart(crate::StartReply),
    /// Take one step of a reply. Answered with [`crate::ReplyView`].
    #[serde(rename = "replies.advance")]
    RepliesAdvance(crate::AdvanceReply),
    /// One reply. Answered with [`crate::ReplyView`].
    #[serde(rename = "replies.get")]
    RepliesGet(crate::ReplyRef),
    /// The replies, newest first. Answered with `Vec<ReplyView>`.
    #[serde(rename = "replies.list")]
    RepliesList(crate::ListReplies),
    /// Receive `resources.update` with a snapshot every interval, from one timer the engine
    /// keeps while at least one connection subscribes. Answered with `null`. Added in
    /// protocol 1.40, like the `compat.*`, `gh.*` and `codex.config.write` methods.
    #[serde(rename = "resources.subscribe")]
    ResourcesSubscribe(crate::ResourcesSubscribe),
    /// Stop the snapshots of `resources.subscribe`. Answered with `null`.
    #[serde(rename = "resources.unsubscribe")]
    ResourcesUnsubscribe,
    /// The last compatibility check of the agent CLI. Answered with [`crate::CompatStatus`].
    #[serde(rename = "compat.status")]
    CompatStatus,
    /// Run the compatibility check now, whatever the CLI's version. Answered with
    /// [`crate::CompatStatus`] once it ended.
    #[serde(rename = "compat.check")]
    CompatCheck,
    /// Read a pull request with `gh pr view`. Answered with [`crate::GhPr`].
    #[serde(rename = "gh.pr_view")]
    GhPrView(crate::GhPrView),
    /// Put `gh pr create` in the outbox. Answered with the entry
    /// ([`navak_core::outbox::OutboxEntry`]); nothing runs before the owner approves it.
    #[serde(rename = "gh.pr_create")]
    GhPrCreate(crate::GhPrCreate),
    /// Put `git push` in the outbox. Answered with the entry; nothing runs before the
    /// owner approves it.
    #[serde(rename = "gh.push")]
    GhPush(crate::GhPush),
    /// Write the owner's edits into Codex's own `config.toml` through Codex. Answered with
    /// [`crate::CodexConfigWritten`].
    #[serde(rename = "codex.config.write")]
    CodexConfigWrite(crate::CodexConfigWrite),
    /// An agent's instruction file of a session's project or of the agent's global folder.
    /// Answered with [`crate::InstructionsView`]. Added in protocol 1.39.
    #[serde(rename = "instructions.read")]
    InstructionsRead(ReadInstructions),
    /// Replace an instruction file, keeping the previous text as `.bak`. Answered with
    /// [`crate::InstructionsWritten`]. Added in protocol 1.39.
    #[serde(rename = "instructions.write")]
    InstructionsWrite(WriteInstructions),
    /// Start a command as an ACP agent and ask `initialize`. Answered with
    /// [`crate::AcpChecked`] (protocol 1.41).
    #[serde(rename = "agents.acp_check")]
    AgentsAcpCheck(crate::AcpAgentCheck),
    /// Check a command again and keep it as an agent. Answered with its
    /// [`crate::AgentInfo`] (protocol 1.41).
    #[serde(rename = "agents.acp_add")]
    AgentsAcpAdd(crate::AcpAgentAdd),
    /// Forget an agent the user added. Answered with `true` when it was kept
    /// (protocol 1.42).
    #[serde(rename = "agents.acp_remove")]
    AgentsAcpRemove(crate::AcpAgentRemove),
}

impl Call {
    /// Every method name this build understands, in declaration order.
    pub const METHODS: &'static [&'static str] = &[
        "hello",
        "engine.status",
        "engine.shutdown",
        "browser.stop",
        "browser.status",
        "browser.host_state",
        "browser.host_sync",
        "browser.pair",
        "projects.list",
        #[cfg(target_os = "linux")]
        "projects.page",
        "sessions.list",
        "sessions.get",
        "sessions.create",
        "sessions.send",
        "sessions.send_picked",
        "sessions.interrupt",
        "sessions.sleep",
        "sessions.delete",
        "sessions.runtime",
        "sessions.summaries",
        "sessions.pin",
        "sessions.archive",
        "sessions.rename",
        "sessions.mark_read",
        "summaries.subscribe",
        "summaries.unsubscribe",
        "queue.list",
        "queue.edit",
        "queue.move",
        "queue.cancel",
        "queue.resume",
        "events.subscribe",
        "events.unsubscribe",
        "history.rescan",
        "resources.snapshot",
        "mcp.status",
        "mcp.connector.slack.configure",
        "mcp.connector.start",
        "mcp.connector.status",
        "mcp.connector.cancel",
        "mcp.restart",
        "mcp.stop",
        "mcp.release",
        "mcp.calls",
        "mcp.reload",
        "mcp.profiles",
        "mcp.import",
        "mcp.secret.set",
        "mcp.secret.remove",
        "mcp.secret.list",
        "mcp.config",
        "mcp.server.add",
        "mcp.server.update",
        "mcp.server.remove",
        "mcp.profile.set",
        "mcp.profile.remove",
        "mcp.session.profile",
        "mcp.sessions",
        "events.resume",
        "sessions.transcript",
        "sessions.tool_output",
        "sessions.image",
        "commands.list",
        "attachments.put",
        "attachments.delete",
        "agents.list",
        "queue.steer",
        "sessions.configure",
        "models.list",
        "requests.list",
        "requests.answer",
        "sessions.kill",
        "requests.input",
        "engine.prepare_update",
        "modes.list",
        "worktrees.create",
        "worktrees.list",
        "worktrees.remove",
        "git.status",
        "git.diff",
        "git.apply",
        "git.commit",
        "git.branches",
        "git.switch",
        "git.branch_create",
        "files.list",
        "files.read",
        "files.watch",
        "files.unwatch",
        "sessions.handoff",
        "terminals.open",
        "terminals.input",
        "terminals.resize",
        "terminals.close",
        "terminals.list",
        "terminals.snapshot",
        "terminals.subscribe",
        "terminals.unsubscribe",
        "reviews.estimate",
        "reviews.start",
        "reviews.get",
        "reviews.list",
        "reviews.cancel",
        "outbox.list",
        "outbox.get",
        "outbox.decide",
        "outbox.edit",
        "hook.check",
        "schedule.list",
        "schedule.get",
        "schedule.save",
        "schedule.delete",
        "schedule.set_enabled",
        "schedule.run_now",
        "schedule.runs",
        "schedule.import_preview",
        "schedule.import_preview_selected",
        "schedule.import",
        "search.query",
        "search.status",
        "search.rebuild",
        "limits.get",
        "rules.list",
        "rules.save",
        "rules.delete",
        "rules.test",
        "engine.subscribe",
        "engine.unsubscribe",
        "outbox.retry",
        "providers.list",
        "artifacts.library",
        "preview.config",
        "preview.review",
        "preview.server",
        "preview.view",
        "preview.navigate",
        "preview.tabs",
        "preview.pick",
        "preview.record",
        "voice.dictate",
        "artifacts.publication",
        "telegram.settings",
        "sync.theme",
        "sync.theme_peer",
        "desktop.request_access",
        "desktop.card.next",
        "desktop.card.decide",
        "desktop.check",
        "desktop.snapshot",
        "desktop.apps",
        "desktop.grant",
        "desktop.revoke",
        "desktop.reload",
        "plugins.manage",
        "devices.list",
        "devices.revoke",
        "pairing.offer",
        "pairing.list",
        "pairing.confirm",
        "pairing.refuse",
        "providers.refresh",
        "providers.save",
        "providers.set_key",
        "providers.clear_key",
        "providers.delete",
        "providers.test",
        "providers.models",
        "providers.set_default",
        "sessions.set_provider",
        "skills.list",
        "skills.set_state",
        "skills.search",
        "skills.preview",
        "skills.install",
        "notes.list",
        "notes.search",
        "notes.read",
        "notes.capture",
        "resources.kill",
        "replies.start",
        "replies.advance",
        "replies.get",
        "replies.list",
        "resources.subscribe",
        "resources.unsubscribe",
        "compat.status",
        "compat.check",
        "gh.pr_view",
        "gh.pr_create",
        "gh.push",
        "codex.config.write",
        "instructions.read",
        "instructions.write",
        "agents.acp_check",
        "agents.acp_add",
        "agents.acp_remove",
    ];

    /// The wire name of the method.
    pub fn method(&self) -> &'static str {
        match self {
            Self::Hello(_) => "hello",
            Self::EngineStatus => "engine.status",
            Self::BrowserStop => "browser.stop",
            Self::BrowserStatus => "browser.status",
            Self::BrowserHostState(_) => "browser.host_state",
            Self::BrowserHostSync(_) => "browser.host_sync",
            Self::BrowserPair(_) => "browser.pair",
            Self::EngineShutdown => "engine.shutdown",
            Self::ProjectsList => "projects.list",
            #[cfg(target_os = "linux")]
            Self::ProjectsPage(_) => "projects.page",
            Self::SessionsList(_) => "sessions.list",
            Self::SessionsGet(_) => "sessions.get",
            Self::SessionsCreate(_) => "sessions.create",
            Self::SessionsSend(_) => "sessions.send",
            Self::SessionsSendPicked(_) => "sessions.send_picked",
            Self::SessionsInterrupt(_) => "sessions.interrupt",
            Self::SessionsSleep(_) => "sessions.sleep",
            Self::SessionsDelete(_) => "sessions.delete",
            Self::SessionsRuntime(_) => "sessions.runtime",
            Self::SessionsSummaries(_) => "sessions.summaries",
            Self::SessionsPin(_) => "sessions.pin",
            Self::SessionsArchive(_) => "sessions.archive",
            Self::SessionsRename(_) => "sessions.rename",
            Self::SessionsMarkRead(_) => "sessions.mark_read",
            Self::SummariesSubscribe => "summaries.subscribe",
            Self::SummariesUnsubscribe => "summaries.unsubscribe",
            Self::QueueList(_) => "queue.list",
            Self::QueueEdit(_) => "queue.edit",
            Self::QueueMove(_) => "queue.move",
            Self::QueueCancel(_) => "queue.cancel",
            Self::QueueResume(_) => "queue.resume",
            Self::EventsSubscribe(_) => "events.subscribe",
            Self::EventsUnsubscribe(_) => "events.unsubscribe",
            Self::HistoryRescan => "history.rescan",
            Self::ResourcesSnapshot => "resources.snapshot",
            Self::McpStatus => "mcp.status",
            Self::McpRestart(_) => "mcp.restart",
            Self::McpStop(_) => "mcp.stop",
            Self::McpRelease(_) => "mcp.release",
            Self::McpCalls(_) => "mcp.calls",
            Self::McpReload(_) => "mcp.reload",
            Self::McpProfiles => "mcp.profiles",
            Self::McpImport(_) => "mcp.import",
            Self::McpSecretSet(_) => "mcp.secret.set",
            Self::ConfigureSlack(_) => "mcp.connector.slack.configure",
            Self::ConnectorStart(_) => "mcp.connector.start",
            Self::ConnectorStatus(_) => "mcp.connector.status",
            Self::ConnectorCancel(_) => "mcp.connector.cancel",
            Self::McpSecretRemove(_) => "mcp.secret.remove",
            Self::McpSecretList(_) => "mcp.secret.list",
            Self::McpConfig => "mcp.config",
            Self::McpServerAdd(_) => "mcp.server.add",
            Self::McpServerUpdate(_) => "mcp.server.update",
            Self::McpServerRemove(_) => "mcp.server.remove",
            Self::McpProfileSet(_) => "mcp.profile.set",
            Self::McpProfileRemove(_) => "mcp.profile.remove",
            Self::McpSessionProfile(_) => "mcp.session.profile",
            Self::McpSessions => "mcp.sessions",
            Self::EventsResume(_) => "events.resume",
            Self::SessionsTranscript(_) => "sessions.transcript",
            Self::SessionsToolOutput(_) => "sessions.tool_output",
            Self::SessionsImage(_) => "sessions.image",
            Self::CommandsList(_) => "commands.list",
            Self::AttachmentsPut(_) => "attachments.put",
            Self::AttachmentsDelete(_) => "attachments.delete",
            Self::AgentsList => "agents.list",
            Self::QueueSteer(_) => "queue.steer",
            Self::SessionsConfigure(_) => "sessions.configure",
            Self::ModelsList(_) => "models.list",
            Self::RequestsList(_) => "requests.list",
            Self::RequestsAnswer(_) => "requests.answer",
            Self::SessionsKill(_) => "sessions.kill",
            Self::RequestsInput(_) => "requests.input",
            Self::EnginePrepareUpdate(_) => "engine.prepare_update",
            Self::ModesList(_) => "modes.list",
            Self::WorktreesCreate(_) => "worktrees.create",
            Self::WorktreesList => "worktrees.list",
            Self::WorktreesRemove(_) => "worktrees.remove",
            Self::GitStatus(_) => "git.status",
            Self::GitDiff(_) => "git.diff",
            Self::GitApply(_) => "git.apply",
            Self::GitCommit(_) => "git.commit",
            Self::GitBranches(_) => "git.branches",
            Self::GitSwitch(_) => "git.switch",
            Self::GitBranchCreate(_) => "git.branch_create",
            Self::FilesList(_) => "files.list",
            Self::FilesRead(_) => "files.read",
            Self::FilesWatch(_) => "files.watch",
            Self::FilesUnwatch(_) => "files.unwatch",
            Self::SessionsHandoff(_) => "sessions.handoff",
            Self::TerminalsOpen(_) => "terminals.open",
            Self::TerminalsInput(_) => "terminals.input",
            Self::TerminalsResize(_) => "terminals.resize",
            Self::TerminalsClose(_) => "terminals.close",
            Self::TerminalsList(_) => "terminals.list",
            Self::TerminalsSnapshot(_) => "terminals.snapshot",
            Self::TerminalsSubscribe(_) => "terminals.subscribe",
            Self::TerminalsUnsubscribe(_) => "terminals.unsubscribe",
            Self::ReviewsEstimate(_) => "reviews.estimate",
            Self::ReviewsStart(_) => "reviews.start",
            Self::ReviewsGet(_) => "reviews.get",
            Self::ReviewsList(_) => "reviews.list",
            Self::ReviewsCancel(_) => "reviews.cancel",
            Self::OutboxList(_) => "outbox.list",
            Self::OutboxGet(_) => "outbox.get",
            Self::OutboxDecide(_) => "outbox.decide",
            Self::OutboxEdit(_) => "outbox.edit",
            Self::HookCheck(_) => "hook.check",
            Self::ScheduleList => "schedule.list",
            Self::ScheduleGet(_) => "schedule.get",
            Self::ScheduleSave(_) => "schedule.save",
            Self::ScheduleDelete(_) => "schedule.delete",
            Self::ScheduleSetEnabled(_) => "schedule.set_enabled",
            Self::ScheduleRunNow(_) => "schedule.run_now",
            Self::ScheduleRuns(_) => "schedule.runs",
            Self::ScheduleImportPreview => "schedule.import_preview",
            Self::ScheduleImportPreviewSelected(_) => "schedule.import_preview_selected",
            Self::ScheduleImport(_) => "schedule.import",
            Self::SearchQuery(_) => "search.query",
            Self::SearchStatus => "search.status",
            Self::SearchRebuild => "search.rebuild",
            Self::LimitsGet => "limits.get",
            Self::RulesList => "rules.list",
            Self::RulesSave(_) => "rules.save",
            Self::RulesDelete(_) => "rules.delete",
            Self::RulesTest(_) => "rules.test",
            Self::EngineSubscribe => "engine.subscribe",
            Self::EngineUnsubscribe => "engine.unsubscribe",
            Self::OutboxRetry(_) => "outbox.retry",
            Self::ProvidersList => "providers.list",
            Self::ArtifactLibrary(_) => "artifacts.library",
            Self::PreviewConfig(_) => "preview.config",
            Self::PreviewReview(_) => "preview.review",
            Self::PreviewServer(_) => "preview.server",
            Self::PreviewView(_) => "preview.view",
            Self::PreviewNavigate(_) => "preview.navigate",
            Self::PreviewTabs(_) => "preview.tabs",
            Self::PreviewPick(_) => "preview.pick",
            Self::PreviewRecord(_) => "preview.record",
            Self::Dictate(_) => "voice.dictate",
            Self::ArtifactPublication(_) => "artifacts.publication",
            Self::TelegramSettings(_) => "telegram.settings",
            Self::SyncTheme(_) => "sync.theme",
            Self::ThemePeer(_) => "sync.theme_peer",
            Self::DesktopRequestAccess(_) => "desktop.request_access",
            Self::DesktopCardNext => "desktop.card.next",
            Self::DesktopDecide(_) => "desktop.card.decide",
            Self::DesktopCheck(_) => "desktop.check",
            Self::DesktopSnapshot(_) => "desktop.snapshot",
            Self::DesktopApps(_) => "desktop.apps",
            Self::DesktopGrant(_) => "desktop.grant",
            Self::DesktopRevoke(_) => "desktop.revoke",
            Self::DesktopReload => "desktop.reload",
            Self::Plugins(_) => "plugins.manage",
            Self::DevicesList(_) => "devices.list",
            Self::DevicesRevoke(_) => "devices.revoke",
            Self::PairingOffer(_) => "pairing.offer",
            Self::PairingList => "pairing.list",
            Self::PairingConfirm(_) => "pairing.confirm",
            Self::PairingRefuse(_) => "pairing.refuse",
            Self::ProvidersRefresh(_) => "providers.refresh",
            Self::ProvidersSave(_) => "providers.save",
            Self::ProvidersSetKey(_) => "providers.set_key",
            Self::ProvidersClearKey(_) => "providers.clear_key",
            Self::ProvidersDelete(_) => "providers.delete",
            Self::ProvidersTest(_) => "providers.test",
            Self::ProvidersModels(_) => "providers.models",
            Self::ProvidersSetDefault(_) => "providers.set_default",
            Self::SessionsSetProvider(_) => "sessions.set_provider",
            Self::SkillsList(_) => "skills.list",
            Self::SkillsSetState(_) => "skills.set_state",
            Self::SkillsSearch(_) => "skills.search",
            Self::SkillsPreview(_) => "skills.preview",
            Self::SkillsInstall(_) => "skills.install",
            Self::NotesList(_) => "notes.list",
            Self::NotesSearch(_) => "notes.search",
            Self::NotesRead(_) => "notes.read",
            Self::NotesCapture(_) => "notes.capture",
            Self::ResourcesKill(_) => "resources.kill",
            Self::RepliesStart(_) => "replies.start",
            Self::RepliesAdvance(_) => "replies.advance",
            Self::RepliesGet(_) => "replies.get",
            Self::RepliesList(_) => "replies.list",
            Self::ResourcesSubscribe(_) => "resources.subscribe",
            Self::ResourcesUnsubscribe => "resources.unsubscribe",
            Self::CompatStatus => "compat.status",
            Self::CompatCheck => "compat.check",
            Self::GhPrView(_) => "gh.pr_view",
            Self::GhPrCreate(_) => "gh.pr_create",
            Self::GhPush(_) => "gh.push",
            Self::CodexConfigWrite(_) => "codex.config.write",
            Self::InstructionsRead(_) => "instructions.read",
            Self::InstructionsWrite(_) => "instructions.write",
            Self::AgentsAcpCheck(_) => "agents.acp_check",
            Self::AgentsAcpAdd(_) => "agents.acp_add",
            Self::AgentsAcpRemove(_) => "agents.acp_remove",
        }
    }

    /// Rebuild a call from a method name and its raw parameters.
    ///
    /// The engine reads `method` first so that an unknown method can be told
    /// apart from known method with bad parameters.
    pub fn from_parts(
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<Self, crate::RpcError> {
        if !Self::METHODS.contains(&method) {
            return Err(crate::RpcError::new(
                crate::ErrorCode::UnknownMethod,
                format!("unknown method `{method}`"),
            ));
        }
        let build = |params: Option<serde_json::Value>| {
            let mut object = serde_json::Map::new();
            object.insert("method".to_owned(), method.into());
            if let Some(params) = params {
                object.insert("params".to_owned(), params);
            }
            serde_json::from_value::<Self>(serde_json::Value::Object(object))
        };
        // `null` is treated like an absent key, and an absent key like `{}` for
        // methods whose parameters are all optional (`events.subscribe`,
        // `sessions.list`), so hand-written requests stay short.
        let call = match params.filter(|p| !p.is_null()) {
            Some(params) => build(Some(params)),
            None => build(None).or_else(|_| build(Some(serde_json::json!({})))),
        }
        .map_err(|err| {
            if matches!(
                method,
                "preview.navigate"
                    | "preview.tabs"
                    | "preview.pick"
                    | "sessions.send_picked"
                    | "preview.record"
                    | "voice.dictate"
                    | "sync.theme"
                    | "sync.theme_peer"
                    | "desktop.request_access"
                    | "desktop.card.decide"
                    | "desktop.check"
                    | "desktop.snapshot"
                    | "desktop.apps"
                    | "desktop.grant"
                    | "desktop.revoke"
                    | "plugins.manage"
                    | "devices.list"
                    | "devices.revoke"
                    | "pairing.offer"
                    | "pairing.list"
                    | "pairing.confirm"
                    | "pairing.refuse"
            ) {
                return crate::RpcError::bad_request(format!("invalid params for {method}"));
            }
            crate::RpcError::bad_request(format!(
                "invalid params for `{method}`: {}",
                without_quoted_values(&err.to_string())
            ))
        })?;
        if let Self::SessionsSendPicked(ref request) = call {
            request.operation_id()?;
        }
        Ok(call)
    }
}

/// A decoding error without the string values it quotes (`invalid type: string "…"`): they
/// came from the client and can be anything it sent, typed text or a secret, and an error
/// is shown and logged. What was expected and where stays.
fn without_quoted_values(message: &str) -> String {
    // Quoted values are written with escapes, so the first and the last quote of the
    // message bound every one of them; the rest of serde's wording uses backticks.
    match (message.find('"'), message.rfind('"')) {
        (Some(first), Some(last)) if first < last => {
            format!("{}…{}", &message[..first], &message[last + 1..])
        }
        _ => message.to_owned(),
    }
}

/// Parameters of `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// The protocol version the client speaks.
    pub protocol_version: ProtocolVersion,
    /// Short client name for logs, e.g. `navak-cli`.
    pub client_name: String,
    /// Version of the client program.
    pub client_version: String,
}

impl Hello {
    /// The engine version advertised in a compatible peer's welcome frame.
    pub fn accepted_protocol(&self) -> Option<ProtocolVersion> {
        let engine = crate::version::PROTOCOL_VERSION;
        engine
            .is_compatible_with(self.protocol_version)
            .then_some(engine)
    }
}

/// Longest `turn_wait_ms` the engine accepts: ten minutes. A client's call
/// must outlast the wait, and a longer one is better done by the user.
pub const MAX_TURN_WAIT_MS: u64 = 10 * 60 * 1000;

/// Parameters of `engine.prepare_update` (protocol 1.14); all optional.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepareUpdate {
    /// How long a running turn may go on before it is stopped, in
    /// milliseconds. Absent: as long as a session's process gets to exit on
    /// a normal shutdown (10 s). At most [`MAX_TURN_WAIT_MS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_wait_ms: Option<u64>,
}

/// Parameters of methods that address one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    /// The session.
    pub id: SessionId,
}

/// Parameters of `queue.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueRef {
    /// Session whose queue to list.
    pub session_id: SessionId,
    /// Protocol 1.13. `true`: only the open items (sending, waiting),
    /// answered with [`crate::QueueList`]. `false`: the queue with recent
    /// history, also as [`crate::QueueList`], saying whether older history
    /// was left out. Absent: a bare list of items as before 1.13 (bounded
    /// the same way, without saying so).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_only: Option<bool>,
}

/// Parameters of methods that address one queued message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItemRef {
    /// The queued message.
    pub item_id: QueueItemId,
}

/// Default page size of `sessions.list`.
pub const DEFAULT_LIST_LIMIT: u32 = 100;

fn default_limit() -> u32 {
    DEFAULT_LIST_LIMIT
}

/// Parameters of `sessions.list`. Every filter is optional; filters combine with AND.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSessions {
    /// Only sessions of this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Only sessions in this state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<SessionState>,
    /// Only sessions of this class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<SessionClass>,
    /// Only sessions with this origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
    /// Free-text search over titles and paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Only sessions whose id starts with this text, compared in lower case.
    /// Added in protocol 1.2; an older engine ignores it and lists everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_prefix: Option<String>,
    /// Only archived sessions (`true`) or only the others (`false`). Added in
    /// protocol 1.4; absent, and with an older engine, both are listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    /// Only the session that wraps this conversation of its agent (the agent's own id
    /// of it, as `search.query` names it). Added in protocol 1.28: an older engine
    /// ignores it and lists everything, so `Client::list_sessions` does not send it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
    /// Page size.
    #[serde(default = "default_limit")]
    pub limit: u32,
    /// Number of matching sessions to skip.
    #[serde(default)]
    pub offset: u32,
}

impl Default for ListSessions {
    fn default() -> Self {
        Self {
            project_id: None,
            state: None,
            class: None,
            origin: None,
            query: None,
            id_prefix: None,
            archived: None,
            agent_session_id: None,
            limit: DEFAULT_LIST_LIMIT,
            offset: 0,
        }
    }
}

/// Default page size of `sessions.summaries`.
pub const DEFAULT_SUMMARY_LIMIT: u32 = 500;

/// Largest page of `sessions.summaries`; a larger `limit` is cut to it, so a
/// page of summaries stays far below the frame limit.
pub const MAX_SUMMARY_LIMIT: u32 = 2_000;

fn default_summary_limit() -> u32 {
    DEFAULT_SUMMARY_LIMIT
}

/// Which part of the session list `sessions.summaries` covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryView {
    /// Sessions that are not archived.
    #[default]
    Active,
    /// Archived sessions only.
    Archived,
    /// Both.
    All,
}

/// Parameters of `sessions.summaries`. Every field is optional.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSummaries {
    /// Archived, not archived, or both.
    #[serde(default)]
    pub view: SummaryView,
    /// Order of the pages. A cursor belongs to the order it was made in.
    #[serde(default)]
    pub order: SummaryOrder,
    /// Only sessions of this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    /// Only sessions whose display title contains this text, in any letter case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// `next_cursor` of the previous page; absent for the first page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Page size, at most [`MAX_SUMMARY_LIMIT`]. `0` returns no rows, only
    /// `total` and `revision`: a cheap check whether the list changed.
    #[serde(default = "default_summary_limit")]
    pub limit: u32,
}

impl Default for ListSummaries {
    fn default() -> Self {
        Self {
            view: SummaryView::default(),
            order: SummaryOrder::default(),
            project_id: None,
            query: None,
            cursor: None,
            limit: DEFAULT_SUMMARY_LIMIT,
        }
    }
}

/// Parameters of `sessions.pin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinSession {
    /// The session.
    pub id: SessionId,
    /// Pin (`true`) or unpin.
    pub pinned: bool,
}

/// Parameters of `sessions.archive`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveSession {
    /// The session.
    pub id: SessionId,
    /// Into the archive (`true`) or back.
    pub archived: bool,
}

/// Parameters of `sessions.rename`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameSession {
    /// The session.
    pub id: SessionId,
    /// The user's title. Absent, `null` or blank: back to the automatic title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Parameters of `sessions.send`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendMessage {
    /// The session.
    pub id: SessionId,
    /// Message text.
    pub text: String,
    /// Deliver into the running turn instead of waiting for it to finish.
    /// The same as `delivery: "steer"`, which takes precedence when given.
    #[serde(default)]
    pub steer: bool,
    /// After the running turn, or into it. Added in protocol 1.7: an older
    /// engine ignores it, so a client sends `steer` along.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<navak_core::model::DeliveryMode>,
    /// Ids of attachments (from `attachments.put`) to send with the text; the
    /// text may then be empty. Added in protocol 1.6: an older engine ignores
    /// them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// The client's own id of this message (a UUID; 1 to 64 letters, digits,
    /// `-` and `_`). A repeat with the same id queues nothing and is answered
    /// with the message already stored, `already_accepted: true`. Added in
    /// protocol 1.12: an older engine ignores it and would queue the repeat,
    /// so `Client::send_once` does not send it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_message_id: Option<String>,
    /// Comments on lines of the session's diff (up to 100). The engine puts
    /// them after `text` as `file:line — text` with the line quoted, one
    /// message in all; `text` may then be empty. Added in protocol 1.17: an
    /// older engine ignores them, so a client checks the version first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<LineComment>,
}

/// Whether a client's message id has the accepted form: it is stored with the
/// message and must stay short and plain.
pub fn is_client_message_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// First protocol minor supporting `sessions.send_picked`.
#[cfg(windows)]
pub(crate) const SEND_PICKED_SINCE_MINOR: u32 = 60;

/// A desktop send carrying the ordered structural elements from its draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendPicked {
    /// The same message and delivery controls used by `sessions.send`.
    pub message: SendMessage,
    /// Structural metadata from individual native selections, in draft order.
    pub picks: Vec<crate::PreviewPickedElement>,
}

impl SendPicked {
    /// The operation key for this bounded selection.
    ///
    /// # Errors
    /// Returns `bad_request` for an empty or excessive selection or an invalid key.
    pub fn operation_id(&self) -> Result<&str, crate::RpcError> {
        if !(1..=navak_core::preview::MAX_PICKED_ELEMENTS).contains(&self.picks.len()) {
            return Err(crate::RpcError::bad_request(
                "a picked send needs 1 to 8 elements",
            ));
        }
        self.message
            .client_message_id
            .as_deref()
            .filter(|id| is_client_message_id(id))
            .ok_or_else(|| {
                crate::RpcError::bad_request(
                    "client_message_id must be 1 to 64 letters, digits, '-' or '_'",
                )
            })
    }
}

/// Parameters of `queue.edit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditQueueItem {
    /// The queued message.
    pub item_id: QueueItemId,
    /// Replacement text.
    pub text: String,
}

/// Parameters of `queue.move`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveQueueItem {
    /// The queued message.
    pub item_id: QueueItemId,
    /// New zero-based position among the messages still waiting.
    pub position: i64,
}

/// Parameters of `events.subscribe` and `events.unsubscribe`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    /// One session, or every session when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

//! The protocol and transport between the Navak engine and its clients.
//!
//! - [`protocol`]: message types. Newline-delimited JSON, one message per line,
//!   independent of how lines are carried.
//! - [`framing`]: reading and writing lines with a size limit.
//! - [`EventBus`]: how the engine pushes events to subscribed connections.
//! - [`Server`] / [`serve`] and [`Client`]: the Windows named-pipe transport.
//!
//! The full description of the protocol is in `docs/ipc.md`.

pub mod bus;
mod client_kind;
pub mod feed;
pub mod framing;
pub mod pipe;
pub mod protocol;
pub mod roles;
pub mod version;

/// Filesystem endpoint of the local Unix engine.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn unix_socket_path(paths: &navak_core::paths::Paths) -> std::path::PathBuf {
    paths.runtime_dir().join("engine.sock")
}

/// Maximum length of a frame on the read-only Unix diagnostics socket.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub const LINUX_DIAGNOSTIC_FRAME_BYTES: usize = 64 * 1024;

#[cfg(windows)]
pub mod client;
#[cfg(windows)]
pub mod hook_client;
#[cfg(windows)]
pub mod server;

pub use bus::{
    ConnectionId, EventBus, LiveTail, OFFER_MAX_QUEUED_BYTES, Offered, REPLAY_MAX_BYTES,
    REPLAY_MAX_EVENTS, ReplayLimits, ResumePlan,
};
pub use client_kind::{ClientKind, PhoneRead};
pub use feed::{Applied, FeedState, merge_live_tail};
pub use framing::{
    ByteCutter, DEFAULT_MAX_FRAME_BYTES, FrameError, TextCutter, encode_frame_fitting,
    encode_frame_fitting_with, floor_char_boundary,
};
pub use pipe::{PIPE_ENV, default_pipe_name, pipe_name};
pub use protocol::answers::{
    AdvanceReply, KillProcess, ListReplies, ReplyAction, ReplyDraft, ReplyFact, ReplyRef,
    ReplyStep, ReplyView, StartReply,
};
pub use protocol::appearance::{ThemeExchange, ThemeExchangeResult};
pub use protocol::artifacts::{
    ARTIFACTS_PER_PAGE, ArtifactDiagramFormat, ArtifactLibraryReply, ArtifactLibraryRequest,
    ArtifactPageTheme, ArtifactRow, PublicationHeld, PublicationReply, PublicationRequest,
    PublicationStatus,
};
pub use protocol::browser_pair::{
    BROWSER_PAIR_MINOR, BROWSER_RESUME_MINOR, BrowserHostRecovery, BrowserHostSync,
    BrowserHostSyncReply, BrowserPairPort, BrowserPairPorts, BrowserPairRequest, BrowserPairState,
    BrowserPairTicket, BrowserResumeDecision, BrowserResumePhase,
};
pub use protocol::browser_stop::{
    BrowserStopStatus, HostStopPoll, HostStopState, NativeBrowserFamily, NativePortCapability,
    NativePortStatus,
};
pub use protocol::browser_tabs::{
    BROWSER_TABS_MINOR, BrowserTabAction, BrowserTabCommand, BrowserTabEvent, BrowserTabReport,
};
pub use protocol::call::{
    ArchiveSession, Call, DEFAULT_SUMMARY_LIMIT, EditQueueItem, Hello, ListSessions, ListSummaries,
    MAX_SUMMARY_LIMIT, MAX_TURN_WAIT_MS, MoveQueueItem, PinSession, PrepareUpdate, QueueItemRef,
    QueueRef, RenameSession, Request, SendMessage, SendPicked, SessionRef, Subscription,
    SummaryView, is_client_message_id,
};
pub use protocol::composer::{
    AcpAgentAdd, AcpAgentCheck, AcpAgentRemove, AcpChecked, AgentInfo, AttachmentRef, CliProblem,
    CommandList, CommandsQuery, ConfigureSession, Configured, InterruptSession, LiveSettings,
    MAX_ATTACHMENT_PIECE_BYTES, ModeList, ModelList, ModelsQuery, ModelsSource, ModesQuery,
    PutAttachment, SettingName,
};
pub use protocol::connectors::{
    Connector, ConnectorCancel, ConnectorPhase, ConnectorRef, ConnectorStarted, ConnectorStatus,
    SlackApplication,
};
pub use protocol::desktop::{
    APPS_MINOR, CARD_MINOR, DesktopAccess, DesktopAccessRequest, DesktopApp, DesktopApps,
    DesktopAppsRequest, DesktopCard, DesktopCheck, DesktopDecision, DesktopGrant, DesktopRevoke,
    DesktopSnapshotRequest, DesktopSnapshotText,
};
pub use protocol::devices::{DeviceList, DevicePage, DeviceRef, DeviceRevoked, TrustedDevice};
pub use protocol::dictation::{DictationModel, DictationProblem, DictationReply, DictationRequest};
pub use protocol::error::{ErrorCode, PreviewBlock, RpcError};
pub use protocol::event::{
    Event, NoticeLevel, QueueTransition, ServerMessage, TerminalOutput, UnknownEvent,
};
pub use protocol::feed::{
    DEFAULT_TRANSCRIPT_LIMIT, ImageData, ImageFile, ImageQuery, MAX_IMAGE_BYTES,
    MAX_TOOL_OUTPUT_BYTES, MAX_TRANSCRIPT_LIMIT, ResumeEvents, Resumed, StreamPosition, ToolOutput,
    ToolOutputQuery, TranscriptPage, TranscriptQuery,
};
pub use protocol::files::{
    DEFAULT_FILES_PAGE, DEFAULT_READ_PAGE_BYTES, FileContent, FileEncoding, FileKind, FileListing,
    FileMark, FileNode, FilePage, FilesList, FilesRead, FilesWatch, MAX_FILES_PAGE,
    MAX_READ_PAGE_BYTES,
};
pub use protocol::git::{
    ApplyAction, CommitRef, CreateSession, CreateWorktree, DiffTarget, GitApply, GitBranch,
    GitBranchCreate, GitBranchState, GitBranches, GitChange, GitCommit, GitCommitted, GitContent,
    GitDiff, GitDiffQuery, GitFileDiff, GitFileStatus, GitHunk, GitSessionRef, GitStatus,
    GitStatusEntry, GitSwitch, MAX_BRANCHES, MAX_STATUS_ENTRIES, MAX_WORKTREE_SESSIONS,
    NewWorktree, PendingWork, RemovalOutcome, RemoveWorktree, SkipReason, SkippedEntry,
    WorktreeCreated, WorktreeInfo, WorktreeList, WorktreeRemoval, WorktreeState,
};
pub use protocol::handoff::{
    HandoffDone, HandoffMode, HandoffPreview, HandoffSession, MAX_HANDOFF_SUMMARY_BYTES,
    MAX_HANDOFF_TEXT_BYTES,
};
pub use protocol::hook::{
    HOOK_SESSION_ENV, HOOK_TICKET_ENV, HOOK_TOKEN_ENV, HookCheck, HookDecision, HookVerdict,
};
pub use protocol::instructions::{
    InstructionsFile, InstructionsPlace, InstructionsView, InstructionsWritten,
    MAX_INSTRUCTIONS_BYTES, ReadInstructions, WriteInstructions,
};
pub use protocol::limits::{
    AgentLimits, LIMITS_PROFILE, LimitWindowView, LimitsProvider, LimitsView,
};
pub use protocol::mcp::{
    CodexUnmanagedServers, DEFAULT_CALLS_LIMIT, McpApply, McpCalls, McpConfigApplied,
    McpConfigView, McpHeldServer, McpImport, McpImportAction, McpImportSummary, McpImportedServer,
    McpNotImported, McpProfileRemove, McpProfileSet, McpProfiles, McpRelease, McpReloadParams,
    McpReloadSummary, McpSecretInput, McpSecretList, McpSecretName, McpSecretSet, McpServerRef,
    McpServerRemove, McpServerSave, McpSessionApplied, McpSessionProfile, McpSessionView,
    McpStatus, SecretValue,
};
pub use protocol::notes::{
    CaptureNote, DEFAULT_NOTE_HITS, DEFAULT_NOTES_LIMIT, ListNotes, MAX_CAPTURE_BYTES,
    MAX_NOTE_HITS, MAX_NOTES_LIMIT, NoteCaptured, NoteHit, NoteHits, NoteList, NoteObservation,
    NoteRelation, NoteSummary, NoteView, ReadNote, SearchNotes,
};
pub use protocol::outbox::{
    DEFAULT_OUTBOX_LIMIT, DecideOutbox, EditOutbox, MAX_OUTBOX_KEY_BYTES, MAX_OUTBOX_LIMIT,
    MAX_OUTBOX_OUTPUT_TAIL_BYTES, MAX_OUTBOX_RECIPIENT_BYTES, MAX_OUTBOX_SENT_ID_BYTES,
    MAX_OUTBOX_TEXT_BYTES, OutboxActor, OutboxCheck, OutboxDecided, OutboxDecision, OutboxDetail,
    OutboxEntry, OutboxFailure, OutboxLogRecord, OutboxMcp, OutboxPage, OutboxQuery, OutboxRef,
    OutboxResult, OutboxState, OutboxStep, RetryOutbox, TextSource,
};
pub use protocol::pairing::{
    PairingConfirm, PairingList, PairingOfferRequest, PairingOffered, PairingPhase, PairingRef,
    PairingScope, PairingSummary,
};
pub use protocol::plugins::{PluginInfo, PluginRequest, PluginResult, SessionPluginAction};
pub use protocol::preview::picker::{
    PICK_DETAILS_SINCE_MINOR, PICK_FRAGMENT_SINCE_MINOR, PreviewPickAction, PreviewPickReply,
    PreviewPickRequest, PreviewPickedElement,
};
pub use protocol::preview::recording::{
    PreviewRecordAction, PreviewRecordReply, PreviewRecordRequest,
};
pub use protocol::preview::{
    PREVIEW_ADDRESS_BYTES, PREVIEW_CONFIG_ROWS, PREVIEW_MAX_TABS, PREVIEW_NAME_CHARS,
    PreviewConfigReply, PreviewConfigRequest, PreviewEntry, PreviewIssue, PreviewNavigateAction,
    PreviewNavigateRequest, PreviewNavigation, PreviewProblem, PreviewRestartTarget,
    PreviewReviewReply, PreviewReviewRequest, PreviewServerReply, PreviewServerRequest,
    PreviewSource, PreviewTabAction, PreviewTabs, PreviewTabsRequest, PreviewViewRequest,
    PreviewViewport,
};
pub use protocol::projects::{
    MAX_PROJECT_PAGE_ROWS, PROJECTS_PAGE_MINOR, ProjectPage, ProjectPageCursor, ProjectPageRequest,
};
pub use protocol::providers::{
    AddressRefusal, DeleteProvider, MAX_PROVIDER_MODELS, MAX_PROVIDER_NAME_CHARS, ProviderCheck,
    ProviderDeletion, ProviderInfo, ProviderList, ProviderModels, ProviderRef, ProviderSaved,
    ProviderTarget, RefreshProviders, SaveProvider, SetProviderKey, SetSessionProvider,
    refuse_secret_in_address,
};
pub use protocol::reply::{
    AgentCliStatus, EngineStatus, LimitHold, McpServerResources, Outcome, QueueList, Reply,
    RescanSummary, ResourceSnapshot, Response, SentItem, SessionCounts, SessionPage,
    SessionRuntime, SessionView, SummaryPage, UpdateReady, Welcome,
};
pub use protocol::requests::{AnswerRequest, RequestInput, RequestInputQuery, RequestsQuery};
pub use protocol::reviews::{
    DEFAULT_REVIEW_TIMEOUT_SECONDS, FindingStatus, MAX_REVIEW_DIFF_BYTES, NoteKind,
    REVIEW_ESTIMATE_TTL_SECONDS, REVIEW_TIMEOUT_SECONDS, ReviewDiff, ReviewEstimate,
    ReviewEstimateQuery, ReviewFinding, ReviewList, ReviewNote, ReviewPicks, ReviewProgress,
    ReviewProviders, ReviewRef, ReviewReport, ReviewRun, ReviewSide, ReviewStage, ReviewStarted,
    ReviewState, ReviewerPick, ReviewsQuery, Severity, StartReview, Verdict,
};
pub use protocol::rules::{
    DeleteRule, RememberScope, RuleInfo, RuleList, RuleOrigin, RuleOutcome, RuleTestResult,
    RulesSaved, SaveRules, TestRule,
};
pub use protocol::schedule::{
    DEFAULT_SCHEDULE_RUNS_LIMIT, ImportCandidateView, ImportSchedule, ImportScheduleSource,
    ImportSkippedView, MAX_SCHEDULE_RUNS_LIMIT, RunReason, RunStatus, SCHEDULE_GET_RUNS,
    SaveScheduleTask, ScheduleImportPreview, ScheduleImported, ScheduleRun, ScheduleRunPage,
    ScheduleRunsQuery, ScheduleTaskDetail, ScheduleTaskList, ScheduleTaskRef, ScheduleTaskView,
    ScheduleWhen, ScheduledTask, SetScheduleEnabled, TaskDraft,
};
pub use protocol::search::{
    DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT, MAX_SEARCH_TEXT_CHARS, SearchHighlight, SearchHit,
    SearchQuery, SearchResults, SearchRole, SearchStatus,
};
pub use protocol::secrets::{FingerprintData, KnownFingerprints};
pub use protocol::skills::{
    InstallSkill, ListSkills, MAX_SKILL_QUERY_CHARS, PreviewSkill, SearchSkills, SetSkillState,
    SkillCatalog, SkillCatalogEntry, SkillFinding, SkillInfo, SkillInstalled, SkillList,
    SkillPreview, SkillPreviewFile, SkillRisk, SkillScope, SkillSource,
};
pub use protocol::tails::{
    CodexConfigEdit, CodexConfigWrite, CodexConfigWritten, CodexMerge, CompatRun, CompatStatus,
    DEFAULT_RESOURCES_INTERVAL_MS, GhPr, GhPrCreate, GhPrView, GhPush, MIN_RESOURCES_INTERVAL_MS,
    ResourcesSubscribe,
};
pub use protocol::telegram::{
    TelegramPairing, TelegramSettings, TelegramStatus, TelegramVoiceRoute,
};
pub use protocol::terminal::{
    MAX_TERMINAL_COLUMNS, MAX_TERMINAL_HISTORY_PAGE, MAX_TERMINAL_INPUT_BYTES, MAX_TERMINAL_ROWS,
    OpenTerminal, ResizeTerminal, TermColor, TermCursor, TermLine, TermModes, TermRow, TermRun,
    TerminalId, TerminalInfo, TerminalInput, TerminalList, TerminalRef, TerminalShell,
    TerminalSnapshot, TerminalSnapshotQuery, TerminalsQuery,
};
pub use protocol::theme_peer::{
    ThemePeerInfo, ThemePeerOffer, ThemePeerPhase, ThemePeerPreview, ThemePeerRequest,
    ThemePeerState,
};
pub use version::{PROTOCOL_VERSION, ProtocolVersion};

#[cfg(windows)]
pub use client::{Client, ClientConfig, ClientError, EventStream, MCP_RESTART_TIMEOUT};
#[cfg(windows)]
pub use server::{
    ConnectionContext, Handler, ServeError, Server, ServerConfig, encode_response, serve,
};

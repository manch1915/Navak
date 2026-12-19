//! The side panels' calls: the MCP gateway (`mcp.status`, `mcp.calls`,
//! `mcp.profiles`, `mcp.restart`, `mcp.stop`, `mcp.release`) and the
//! resources (`resources.snapshot`, `sessions.sleep`, `sessions.kill`).
//!
//! Unlike the queue's or the switches' operations these do not wait for one
//! another: `mcp.restart` may take up to 200 s (an `npx` server starting) and
//! `sessions.kill` answers only once the processes are gone, so the bridge
//! runs every panel call as its own task next to the connection loop (see
//! [`super::link`]). Messages, answers and the feed never wait behind them.

use std::sync::Arc;

use navak_core::mcp::{CallRecord, ServerName};
use navak_core::model::{AgentKind, KillOutcome, NewSession, Session, SessionId};
use navak_ipc::{
    AgentInfo, Client, ClientError, ErrorCode, McpCalls, McpProfiles, McpStatus, ModelList,
    ResourceSnapshot,
};

use super::actions::{ActionError, RequestId};

/// Panel calls the bridge runs at once; more wait their turn. A panel asks
/// for a handful at most (a read, a journal, a restart or two).
pub const PANEL_CALLS_IN_FLIGHT: usize = 8;

/// Requests of the MCP panel are numbered from here, so the window tells
/// their answers from the resource panel's.
pub const MCP_PANEL_REQUESTS: u64 = 1 << 59;

/// Requests of the resource panel are numbered from here.
pub const RESOURCE_PANEL_REQUESTS: u64 = 1 << 58;

/// Requests of a new session (agents, models, creation) are numbered from
/// here, below the panels'.
pub const NEW_SESSION_REQUESTS: u64 = 1 << 57;

/// Requests of the changes panel (diff and git) are numbered from here,
/// below a new session's.
pub const CHANGES_REQUESTS: u64 = 1 << 56;

/// Requests about worktrees (the list, removal) are numbered from here,
/// below the changes panel's and above every pane's.
pub const WORKTREE_REQUESTS: u64 = 1 << 55;

/// Requests of the file tree and the file viewer are numbered from here,
/// below the worktrees' (protocol 1.18).
pub const FILES_REQUESTS: u64 = 1 << 54;

/// Requests of a handoff to another agent and of the sessions' lineage
/// (`sessions.get` for `handoff_from`) are numbered from here, below the
/// file tree's and above every pane's.
pub const HANDOFF_REQUESTS: u64 = 1 << 53;

/// Requests of the terminal panel are numbered from here, below the
/// handoff's and above every pane's (protocol 1.19); a pane's ids end at
/// `1 << 52`.
pub const TERMINAL_REQUESTS: u64 = (1 << 52) + (1 << 51);

/// What to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelOp {
    /// Request protective stop on all native hosts.
    BrowserStop,
    /// `mcp.status`: every server of the gateway.
    McpStatus,
    /// `mcp.calls` of one server, newest first.
    McpCalls {
        /// The server.
        server: ServerName,
        /// At most this many.
        limit: u32,
    },
    /// `mcp.profiles`.
    McpProfiles,
    /// `mcp.restart`: answers once the server runs again (up to 200 s).
    McpRestart(ServerName),
    /// `mcp.stop`.
    McpStop(ServerName),
    /// `mcp.release`: lets go of an `exclusive` server's lease.
    McpRelease {
        /// The server.
        server: ServerName,
        /// The client holding it.
        client: String,
    },
    /// `resources.snapshot`.
    Resources,
    /// `sessions.sleep`: the session's process ends the normal way.
    Sleep(SessionId),
    /// `sessions.kill`: the session's processes are killed now.
    Kill(SessionId),
    /// `agents.list`: the agents the engine runs sessions of (new session).
    Agents,
    /// `agents.acp_check` of a typed command (protocol 1.41).
    AcpCheck(String),
    /// `agents.acp_add` of a checked command (protocol 1.41).
    AcpAdd(String),
    /// `agents.acp_remove` of an added agent (protocol 1.42).
    AcpRemove(AgentKind),
    /// `models.list` of an agent: also whether the engine found its CLI on
    /// this computer (new session). May take seconds the first time: the
    /// engine asks the CLI.
    Models(AgentKind),
    /// `sessions.create` (new session).
    Create(Box<NewSession>),
    /// `sessions.create` in a new git worktree of the repository at the
    /// session's `cwd` (protocol 1.17).
    CreateInWorktree(Box<NewSession>, Box<navak_ipc::NewWorktree>),
    /// `worktrees.list`.
    Worktrees,
    /// `worktrees.remove`: a report first (`dry_run`), then the removal.
    RemoveWorktree(navak_ipc::RemoveWorktree),
    /// `git.status` of a session's working tree.
    GitStatus(SessionId),
    /// `git.diff`.
    GitDiff(navak_ipc::GitDiffQuery),
    /// `git.apply`: accept, unaccept or reject a hunk or a file.
    GitApply(Box<navak_ipc::GitApply>),
    /// `git.commit`.
    GitCommit {
        /// The session.
        session: SessionId,
        /// The message; git reads it from stdin.
        message: String,
    },
    /// `git.branches`.
    GitBranches(SessionId),
    /// `git.switch`.
    GitSwitch {
        /// The session.
        session: SessionId,
        /// The branch.
        branch: String,
    },
    /// `git.branch_create`; does not switch to it.
    GitBranchCreate {
        /// The session.
        session: SessionId,
        /// The new branch's name.
        name: String,
    },
    /// `sessions.send` with comments on lines of the diff: one message.
    SendComments {
        /// The session.
        session: SessionId,
        /// The comments.
        comments: Vec<navak_core::review::LineComment>,
    },
    /// `files.list`: one page of a directory of a session's folder.
    FilesList(navak_ipc::FilesList),
    /// `files.read`: one page of a file.
    FilesRead(navak_ipc::FilesRead),
    /// `files.watch`: `files.changed` for the directory from now on.
    FilesWatch(navak_ipc::FilesWatch),
    /// `files.unwatch`.
    FilesUnwatch(navak_ipc::FilesWatch),
    /// `sessions.handoff`, first step: the summary. Creates nothing.
    HandoffPreview {
        /// The session to hand over.
        session: SessionId,
        /// The agent of the new session.
        to: AgentKind,
        /// The account selected in the picker.
        provider: Option<navak_core::provider::ProviderId>,
    },
    /// `sessions.handoff`, second step: the new session with the
    /// confirmed text; a repeat under the same operation creates nothing.
    HandoffCreate {
        /// The session to hand over.
        session: SessionId,
        /// The agent of the new session.
        to: AgentKind,
        /// The account confirmed in the preview.
        provider: Option<navak_core::provider::ProviderId>,
        /// The summary as the user confirmed it.
        text: String,
        /// The client's id of this handoff.
        operation: String,
    },
    /// `sessions.handoff`, first step with the text as the user edited
    /// it: whether it holds values like secrets. Creates nothing.
    HandoffCheck {
        /// The session to hand over.
        session: SessionId,
        /// The agent of the new session.
        to: AgentKind,
        /// The account selected in the picker.
        provider: Option<navak_core::provider::ProviderId>,
        /// The text to check.
        text: String,
    },
    /// `sessions.get`: the session's stored record (for `handoff_from`).
    SessionGet(SessionId),
    /// `terminals.list` of a session (or all).
    TerminalsList(Option<SessionId>),
    /// `terminals.open`: this connection is subscribed to the new one.
    TerminalOpen(navak_ipc::OpenTerminal),
    /// `terminals.input`.
    TerminalInput {
        /// The terminal.
        id: navak_ipc::TerminalId,
        /// Text and key sequences.
        data: String,
    },
    /// `terminals.resize`.
    TerminalResize(navak_ipc::ResizeTerminal),
    /// `terminals.close`: the shell and its processes are killed.
    TerminalClose(navak_ipc::TerminalId),
    /// `terminals.snapshot`: the screen, and a page of scrollback.
    TerminalSnapshot(navak_ipc::TerminalSnapshotQuery),
    /// `terminals.subscribe`.
    TerminalSubscribe(navak_ipc::TerminalId),
    /// `terminals.unsubscribe`.
    TerminalUnsubscribe(navak_ipc::TerminalId),
    /// `reviews.estimate`: what a review of the diff by two agents would
    /// take; nothing runs (protocol 1.20).
    ReviewEstimate(navak_ipc::ReviewEstimateQuery),
    /// `reviews.start` of a confirmed estimate; the same estimate again
    /// returns the same run.
    ReviewStart(String),
    /// `reviews.get`: a run with its findings.
    ReviewGet(String),
    /// `reviews.list`: runs, newest first.
    ReviewList(navak_ipc::ReviewsQuery),
    /// `reviews.cancel`: stops a run.
    ReviewCancel(String),
    /// `outbox.list`: a page of the outbox (protocol 1.21).
    OutboxList(navak_ipc::OutboxQuery),
    /// `outbox.get`: an entry with its log.
    OutboxGet(String),
    /// `outbox.decide`: approves or rejects an entry; the same operation id
    /// again finds the first decision. Its `expected_revision` is dropped for
    /// an engine of 1.21, which has none.
    OutboxDecide(navak_ipc::DecideOutbox),
    /// `outbox.edit`: the new text of an entry that still waits.
    OutboxEdit(navak_ipc::EditOutbox),
    /// `outbox.retry`: carries out a failed entry once more, on a person's
    /// press (protocol 1.28); the same operation id again finds the first.
    OutboxRetry(navak_ipc::RetryOutbox),
    /// `schedule.list`: every scheduled task (protocol 1.24).
    ScheduleList,
    /// `schedule.get`: a task with its latest runs.
    ScheduleGet(i64),
    /// `schedule.save`: creates a task, or replaces the one its id names.
    ScheduleSave(Box<navak_ipc::TaskDraft>),
    /// `schedule.delete`.
    ScheduleDelete(i64),
    /// `schedule.set_enabled`.
    ScheduleSetEnabled(navak_ipc::SetScheduleEnabled),
    /// `schedule.run_now`.
    ScheduleRunNow(i64),
    /// `schedule.runs`: a page of runs, newest first.
    ScheduleRuns(navak_ipc::ScheduleRunsQuery),
    /// `schedule.import_preview`: Claude Desktop's tasks; nothing changes.
    ScheduleImportPreview,
    /// `schedule.import`: moves the named tasks in, switched off.
    ScheduleImport(navak_ipc::ImportSchedule),
    /// `search.query`: a page of places in past sessions (protocol 1.25).
    SearchQuery(Box<navak_ipc::SearchQuery>),
    /// `search.status`: how far indexing got.
    SearchStatus,
    /// `search.rebuild`: the index is built again in the background.
    SearchRebuild,
    /// The Navak session holding an agent's conversation: `sessions.list`
    /// with the `agent_session_id` filter (protocol 1.28). An older engine
    /// has no such filter and is not asked: the answer is "none".
    SearchFindSession {
        /// The agent of the conversation.
        agent: AgentKind,
        /// The agent's own id of the conversation.
        agent_session_id: String,
    },
    /// `limits.get`: the agents' subscription limits (protocol 1.26).
    LimitsGet,
    /// `rules.list`: every tool rule (protocol 1.27).
    RulesList,
    /// `rules.save`: a rule file of the owner's rules.
    RulesSave(String),
    /// `rules.delete`: one of the owner's rules.
    RulesDelete(String),
    /// `rules.test`: what would happen to a call, nothing run.
    RulesTest(Box<crate::rules::TestCall>),
    /// `providers.list`: every provider with its state (protocol 1.33).
    ProvidersList,
    /// `providers.save`: add or change a custom provider. The key inside
    /// never shows in `Debug`.
    ProvidersSave(Box<navak_ipc::SaveProvider>),
    /// `providers.delete`: count what it touches, or delete with `confirm`.
    ProvidersDelete {
        /// The custom provider.
        id: navak_core::provider::ProviderId,
        /// Delete it.
        confirm: bool,
    },
    /// `providers.test`: check a stored provider or a draft.
    ProvidersTest(Box<navak_ipc::ProviderTarget>),
    /// `providers.set_default`: the provider new sessions get.
    ProvidersSetDefault(navak_core::provider::ProviderId),
    /// `mcp.config`: `mcp.toml` as the engine decided it (protocol 1.37).
    McpConfig,
    /// Start a login from this desktop and return its browser address once.
    ConnectorStart(navak_ipc::Connector),
    /// Store an owner-supplied Slack app in the isolated OAuth vault.
    ConfigureSlack(navak_ipc::SlackApplication),
    /// Read the current account connection state.
    ConnectorStatus(navak_ipc::Connector),
    /// Stop the attempt the owner is looking at.
    ConnectorCancel(navak_ipc::Connector, String),
    /// `mcp.server.add` (`update` false) or `mcp.server.update`. Secret
    /// values inside never show in `Debug`.
    McpServerSave {
        /// The definition, its secrets and the confirmations.
        save: Box<navak_ipc::McpServerSave>,
        /// Replace the server of that name.
        update: bool,
    },
    /// `mcp.server.remove`: also deletes its stored secrets.
    McpServerRemove(navak_ipc::McpServerRemove),
    /// `mcp.profile.set`.
    McpProfileSet(navak_ipc::McpProfileSet),
    /// `mcp.profile.remove`.
    McpProfileRemove(navak_ipc::McpProfileRemove),
    /// `mcp.session.profile`: a session's profile, its live process too.
    McpSessionProfile {
        /// The session.
        session: SessionId,
        /// The profile.
        profile: String,
    },
    /// `mcp.sessions`: what each live session may call now.
    McpSessions,
    /// `mcp.reload`; with a base, `confirm` of the held servers listed
    /// for that file.
    McpReload(Option<String>),
    /// `mcp.import` of Claude Code's servers (protocol 1.43): the list
    /// first (`dry_run`), then the import the owner confirmed.
    McpImportClaude {
        /// None requests a preview; only its returned token can confirm it.
        preview_token: Option<String>,
    },
    /// `skills.list` for a folder (protocol 1.34).
    SkillsList(Option<String>),
    /// `skills.set_state`.
    SkillsSetState(Box<navak_ipc::SetSkillState>),
    /// `skills.search` in the public catalog.
    SkillsSearch(String),
    /// `skills.preview`: download and check, nothing installed.
    SkillsPreview(Box<navak_ipc::PreviewSkill>),
    /// `skills.install` of a preview.
    SkillsInstall(Box<navak_ipc::InstallSkill>),
    /// Read preview configurations of the selected session (protocol 1.47).
    PreviewConfig(SessionId),
    /// Hold the selected launch for the owner's review in the outbox.
    PreviewReview(navak_ipc::PreviewReviewRequest),
    /// Desktop control of the selected project server (protocol 1.50).
    PreviewServer(navak_ipc::PreviewServerRequest),
    /// Native page of the focused session, owned by this connection.
    PreviewView(navak_ipc::PreviewViewRequest),
    /// Read or navigate the current owner's preview.
    PreviewNavigate(navak_ipc::PreviewNavigateRequest),
    /// Tabs kept inside the owner's active project preview.
    PreviewTabs(navak_ipc::PreviewTabsRequest),
    /// Manual element choice in the owner's visible local tab.
    PreviewPick(navak_ipc::PreviewPickRequest),
    /// One recording control in the registered desktop.
    PreviewRecord(navak_ipc::PreviewRecordRequest),
    /// Control a take owned by this local desktop connection.
    Dictate(navak_ipc::DictationRequest),
    /// Configure WebDAV or prepare a review for the displayed version.
    Publication(navak_ipc::PublicationRequest),
    /// Owner artifact library (protocol 1.46).
    Artifacts(navak_ipc::ArtifactLibraryRequest),
    /// `notes.list` (protocol 1.35).
    NotesList(navak_ipc::ListNotes),
    /// `notes.search`.
    NotesSearch(navak_ipc::SearchNotes),
    /// `notes.read` of a path from the notes folder.
    NotesRead(String),
    /// `notes.capture`.
    NotesCapture(Box<navak_ipc::CaptureNote>),
    /// `instructions.read` (protocol 1.39).
    InstructionsRead(navak_ipc::ReadInstructions),
    /// `instructions.write`.
    InstructionsWrite(Box<navak_ipc::WriteInstructions>),
    /// `resources.kill`: one process of a session's tree, as the last
    /// snapshot showed it (protocol 1.38).
    KillProcess {
        /// The session whose tree holds it.
        session: SessionId,
        /// The process.
        pid: u32,
        /// When it was created, as the snapshot showed it.
        created_at: Option<u64>,
    },
    /// `resources.subscribe` with this interval in milliseconds (1.40).
    ResourcesSubscribe(u32),
    /// `resources.unsubscribe`.
    ResourcesUnsubscribe,
    /// `replies.list` of a session, or of every session (protocol 1.38).
    RepliesList(Option<SessionId>),
    /// `replies.get`.
    RepliesGet(String),
    /// `replies.start`: the owner's draft.
    RepliesStart {
        /// The session the reply belongs to.
        session: SessionId,
        /// The draft.
        draft: Box<navak_ipc::ReplyDraft>,
    },
    /// `replies.advance`: one step of the owner's.
    RepliesAdvance {
        /// The reply.
        reply: String,
        /// The step.
        action: Box<navak_ipc::ReplyAction>,
    },
    /// `gh.pr_view` of the session's current branch (protocol 1.40).
    GhPrView(SessionId),
    /// `gh.pr_create`: only an outbox entry.
    GhPrCreate(Box<navak_ipc::GhPrCreate>),
    /// `gh.push`: only an outbox entry.
    GhPush(navak_ipc::GhPush),
    /// `compat.status` (protocol 1.40).
    CompatStatus,
    /// Read the installed plugin library or a reviewed panel.
    Plugins(navak_ipc::PluginRequest),
    /// Local owner settings and pairing of a Telegram bot.
    Telegram(navak_ipc::TelegramSettings),
    /// One page of devices paired with this engine.
    DevicesList(Option<String>),
    /// Revoke the device confirmed in local settings.
    DevicesRevoke(String),
    /// Read a native browser port or decide its exact pairing offer.
    BrowserPair(navak_ipc::BrowserPairRequest),
    /// Decision bound to the currently open consent card.
    DesktopDecide(navak_ipc::DesktopDecision),
    /// Theme pairing.
    ThemePeer(navak_ipc::ThemePeerRequest),
    /// Address and active offers reported by the listener.
    PairingList,
    /// Start a grant at the origin displayed to the owner.
    PairingOffer(String),
    /// Approve exactly the claim shown in the window.
    PairingConfirm(navak_ipc::PairingConfirm),
    /// Cancel the window's offer.
    PairingRefuse(String),
    /// `compat.check`: answers once the check ended, or times out while it
    /// still runs; `compat.checked` brings the end.
    CompatCheck,
}

impl PanelOp {
    /// The engine method the operation calls.
    pub fn method(&self) -> &'static str {
        match self {
            Self::McpStatus => "mcp.status",
            Self::McpCalls { .. } => "mcp.calls",
            Self::McpProfiles => "mcp.profiles",
            Self::McpRestart(_) => "mcp.restart",
            Self::McpStop(_) => "mcp.stop",
            Self::McpRelease { .. } => "mcp.release",
            Self::Resources => "resources.snapshot",
            Self::Sleep(_) => "sessions.sleep",
            Self::Kill(_) => "sessions.kill",
            Self::Agents => "agents.list",
            Self::AcpCheck(_) => "agents.acp_check",
            Self::AcpAdd(_) => "agents.acp_add",
            Self::AcpRemove(_) => "agents.acp_remove",
            Self::Models(_) => "models.list",
            Self::Create(_) | Self::CreateInWorktree(..) => "sessions.create",
            Self::Worktrees => "worktrees.list",
            Self::RemoveWorktree(_) => "worktrees.remove",
            Self::GitStatus(_) => "git.status",
            Self::GitDiff(_) => "git.diff",
            Self::GitApply(_) => "git.apply",
            Self::GitCommit { .. } => "git.commit",
            Self::GitBranches(_) => "git.branches",
            Self::GitSwitch { .. } => "git.switch",
            Self::GitBranchCreate { .. } => "git.branch_create",
            Self::SendComments { .. } => "sessions.send",
            Self::FilesList(_) => "files.list",
            Self::FilesRead(_) => "files.read",
            Self::FilesWatch(_) => "files.watch",
            Self::FilesUnwatch(_) => "files.unwatch",
            Self::HandoffPreview { .. }
            | Self::HandoffCreate { .. }
            | Self::HandoffCheck { .. } => "sessions.handoff",
            Self::SessionGet(_) => "sessions.get",
            Self::TerminalsList(_) => "terminals.list",
            Self::TerminalOpen(_) => "terminals.open",
            Self::TerminalInput { .. } => "terminals.input",
            Self::TerminalResize(_) => "terminals.resize",
            Self::TerminalClose(_) => "terminals.close",
            Self::TerminalSnapshot(_) => "terminals.snapshot",
            Self::TerminalSubscribe(_) => "terminals.subscribe",
            Self::TerminalUnsubscribe(_) => "terminals.unsubscribe",
            Self::ReviewEstimate(_) => "reviews.estimate",
            Self::ReviewStart(_) => "reviews.start",
            Self::ReviewGet(_) => "reviews.get",
            Self::ReviewList(_) => "reviews.list",
            Self::ReviewCancel(_) => "reviews.cancel",
            Self::OutboxList(_) => "outbox.list",
            Self::OutboxGet(_) => "outbox.get",
            Self::OutboxDecide(_) => "outbox.decide",
            Self::OutboxEdit(_) => "outbox.edit",
            Self::OutboxRetry(_) => "outbox.retry",
            Self::ScheduleList => "schedule.list",
            Self::ScheduleGet(_) => "schedule.get",
            Self::ScheduleSave(_) => "schedule.save",
            Self::ScheduleDelete(_) => "schedule.delete",
            Self::ScheduleSetEnabled(_) => "schedule.set_enabled",
            Self::ScheduleRunNow(_) => "schedule.run_now",
            Self::ScheduleRuns(_) => "schedule.runs",
            Self::ScheduleImportPreview => "schedule.import_preview",
            Self::ScheduleImport(_) => "schedule.import",
            Self::SearchQuery(_) => "search.query",
            Self::SearchStatus => "search.status",
            Self::SearchRebuild => "search.rebuild",
            Self::SearchFindSession { .. } => "sessions.list",
            Self::LimitsGet => "limits.get",
            Self::RulesList => "rules.list",
            Self::RulesSave(_) => "rules.save",
            Self::RulesDelete(_) => "rules.delete",
            Self::RulesTest(_) => "rules.test",
            Self::ProvidersList => "providers.list",
            Self::ProvidersSave(_) => "providers.save",
            Self::ProvidersDelete { .. } => "providers.delete",
            Self::ProvidersTest(_) => "providers.test",
            Self::ProvidersSetDefault(_) => "providers.set_default",
            Self::McpConfig => "mcp.config",
            Self::McpServerSave { update: false, .. } => "mcp.server.add",
            Self::McpServerSave { update: true, .. } => "mcp.server.update",
            Self::McpServerRemove(_) => "mcp.server.remove",
            Self::McpProfileSet(_) => "mcp.profile.set",
            Self::McpProfileRemove(_) => "mcp.profile.remove",
            Self::McpSessionProfile { .. } => "mcp.session.profile",
            Self::McpSessions => "mcp.sessions",
            Self::McpReload(_) => "mcp.reload",
            Self::McpImportClaude { .. } => "mcp.import",
            Self::SkillsList(_) => "skills.list",
            Self::SkillsSetState(_) => "skills.set_state",
            Self::SkillsSearch(_) => "skills.search",
            Self::SkillsPreview(_) => "skills.preview",
            Self::SkillsInstall(_) => "skills.install",
            Self::Artifacts(_) => "artifacts.library",
            Self::PreviewConfig(_) => "preview.config",
            Self::PreviewReview(_) => "preview.review",
            Self::PreviewServer(_) => "preview.server",
            Self::PreviewView(_) => "preview.view",
            Self::PreviewNavigate(_) => "preview.navigate",
            Self::PreviewTabs(_) => "preview.tabs",
            Self::PreviewPick(_) => "preview.pick",
            Self::PreviewRecord(_) => "preview.record",
            Self::Dictate(_) => "voice.dictate",
            Self::Publication(_) => "artifacts.publication",
            Self::NotesList(_) => "notes.list",
            Self::NotesSearch(_) => "notes.search",
            Self::NotesRead(_) => "notes.read",
            Self::NotesCapture(_) => "notes.capture",
            Self::InstructionsRead(_) => "instructions.read",
            Self::InstructionsWrite(_) => "instructions.write",
            Self::KillProcess { .. } => "resources.kill",
            Self::ResourcesSubscribe(_) => "resources.subscribe",
            Self::ResourcesUnsubscribe => "resources.unsubscribe",
            Self::RepliesList(_) => "replies.list",
            Self::RepliesGet(_) => "replies.get",
            Self::RepliesStart { .. } => "replies.start",
            Self::RepliesAdvance { .. } => "replies.advance",
            Self::GhPrView(_) => "gh.pr_view",
            Self::GhPrCreate(_) => "gh.pr_create",
            Self::GhPush(_) => "gh.push",
            Self::CompatStatus => "compat.status",
            Self::Plugins(_) => "plugins.manage",
            Self::Telegram(_) => "telegram.settings",
            Self::DevicesList(_) => "devices.list",
            Self::BrowserPair(_) => "browser.pair",
            Self::BrowserStop => "browser.stop",
            Self::DesktopDecide(_) => "desktop.card.decide",
            Self::ThemePeer(_) => "sync.theme_peer",
            Self::ConfigureSlack(_) => "mcp.connector.slack.configure",
            Self::ConnectorStart(_) => "mcp.connector.start",
            Self::ConnectorStatus(_) => "mcp.connector.status",
            Self::ConnectorCancel(..) => "mcp.connector.cancel",
            Self::DevicesRevoke(_) => "devices.revoke",
            Self::PairingList => "pairing.list",
            Self::PairingOffer(_) => "pairing.offer",
            Self::PairingConfirm(_) => "pairing.confirm",
            Self::PairingRefuse(_) => "pairing.refuse",
            Self::CompatCheck => "compat.check",
        }
    }
}

/// One call for the bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelRequest {
    /// Matches the answer to the request.
    pub request: RequestId,
    /// What to do.
    pub op: PanelOp,
}

/// The answer to a [`PanelRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelReply {
    /// Current browser protective state.
    BrowserStop(navak_ipc::BrowserStopStatus),
    /// Only a reply to the owner's explicit login action contains a private browser address.
    ConnectorStarted(navak_ipc::ConnectorStarted),
    /// Read and cancellation replies contain no private address.
    ConnectorStatus(navak_ipc::ConnectorStatus),
    /// `mcp.status`.
    McpStatus(Box<McpStatus>),
    /// `mcp.calls`, with the server they are of.
    McpCalls {
        /// The server.
        server: ServerName,
        /// Its calls, newest first.
        calls: Vec<CallRecord>,
    },
    /// `mcp.profiles`.
    McpProfiles(Box<McpProfiles>),
    /// `mcp.restart`, `mcp.stop` or `sessions.sleep` went through.
    Done,
    /// `mcp.release`: whether the client held the server.
    Released(bool),
    /// `resources.snapshot`.
    Resources(Box<ResourceSnapshot>),
    /// `sessions.kill`.
    Killed(KillOutcome),
    /// `agents.list`.
    Agents(Vec<AgentInfo>),
    /// `agents.acp_check`.
    AcpChecked(Box<navak_ipc::AcpChecked>),
    /// `agents.acp_add`: the agent added.
    AgentAdded(Box<AgentInfo>),
    /// `agents.acp_remove`: whether the engine kept the agent.
    AgentRemoved(bool),
    /// `models.list`.
    Models(Box<ModelList>),
    /// `sessions.create`: the new session.
    Created(Box<Session>),
    /// `worktrees.list`.
    Worktrees(Box<navak_ipc::WorktreeList>),
    /// `worktrees.remove`.
    WorktreeRemoval(Box<navak_ipc::WorktreeRemoval>),
    /// `git.status`.
    GitStatus(Box<navak_ipc::GitStatus>),
    /// `git.diff`.
    GitDiff(Box<navak_ipc::GitDiff>),
    /// `git.commit`: the new commit.
    GitCommitted(String),
    /// `git.branches`.
    GitBranches(Box<navak_ipc::GitBranches>),
    /// The comments went into the queue as one message.
    CommentsQueued,
    /// Git or the engine refused a `git.*` call for a reason the panel
    /// tells apart (protocol 1.17 codes); nothing was done.
    GitRefused {
        /// Why.
        refusal: GitRefusal,
        /// Git's own words for [`GitRefusal::GitFailed`], without control
        /// characters and cut short; empty otherwise.
        detail: String,
    },
    /// `files.list`.
    FileListing(Box<navak_ipc::FileListing>),
    /// `files.read`.
    FilePage(Box<navak_ipc::FilePage>),
    /// The engine refused a `files.*` call for a reason the tree tells
    /// apart; nothing was read.
    FileRefused(FileRefusal),
    /// `sessions.handoff`, first step.
    HandoffPreview(Box<navak_ipc::HandoffPreview>),
    /// `sessions.handoff`, second step.
    HandedOff(Box<navak_ipc::HandoffDone>),
    /// The second step's operation id was used before with another text
    /// (`conflict`): an earlier handoff of this operation went through.
    HandoffConflict,
    /// `sessions.get`.
    Session(Box<Session>),
    /// `terminals.open`.
    Terminal(Box<navak_ipc::TerminalInfo>),
    /// `terminals.list`.
    Terminals(Box<navak_ipc::TerminalList>),
    /// `terminals.snapshot`.
    TerminalSnapshot(Box<navak_ipc::TerminalSnapshot>),
    /// The engine refused a `terminals.*` call for a reason the panel
    /// tells apart; nothing was done.
    TerminalRefused(TerminalRefusal),
    /// `reviews.estimate`.
    ReviewEstimate(Box<navak_ipc::ReviewEstimate>),
    /// `reviews.start`.
    ReviewStarted(Box<navak_ipc::ReviewStarted>),
    /// `reviews.get`.
    ReviewReport(Box<navak_ipc::ReviewReport>),
    /// `reviews.list`.
    ReviewList(Box<navak_ipc::ReviewList>),
    /// `reviews.cancel`: the run as it stands now.
    ReviewRun(Box<navak_ipc::ReviewRun>),
    /// The engine (or this client, for an engine older than 1.20) refused a
    /// `reviews.*` call for a reason the panel tells apart; nothing ran.
    ReviewRefused(ReviewRefusal),
    /// `outbox.list`.
    OutboxPage(Box<navak_ipc::OutboxPage>),
    /// `outbox.get`.
    OutboxDetail(Box<navak_ipc::OutboxDetail>),
    /// `outbox.decide`.
    OutboxDecided(Box<navak_ipc::OutboxDecided>),
    /// `outbox.edit`: the entry with its new text.
    OutboxEdited(Box<navak_ipc::OutboxEntry>),
    /// The engine (or this client, for an engine older than 1.21) refused
    /// an `outbox.*` call for a reason the panel tells apart.
    OutboxRefused(crate::outbox::OutboxRefusal),
    /// `schedule.list`.
    ScheduleList(Box<navak_ipc::ScheduleTaskList>),
    /// `schedule.get`.
    ScheduleDetail(Box<navak_ipc::ScheduleTaskDetail>),
    /// `schedule.save` or `schedule.set_enabled`: the task as it is now.
    ScheduleTask(Box<navak_ipc::ScheduleTaskView>),
    /// `schedule.delete`.
    ScheduleDeleted,
    /// `schedule.run_now`: the run that started.
    ScheduleRunStarted(Box<navak_ipc::ScheduleRun>),
    /// `schedule.runs`.
    ScheduleRuns(Box<navak_ipc::ScheduleRunPage>),
    /// `schedule.import_preview`.
    ScheduleImportPreview(Box<navak_ipc::ScheduleImportPreview>),
    /// `schedule.import`.
    ScheduleImported(Box<navak_ipc::ScheduleImported>),
    /// The engine (or this client, for an engine older than 1.24) refused a
    /// `schedule.*` call for a reason the panel tells apart.
    ScheduleRefused(crate::schedule::ScheduleRefusal),
    /// `search.query`.
    SearchResults(Box<crate::history_search::Found>),
    /// `search.status` or `search.rebuild`.
    SearchStatus(Box<navak_ipc::SearchStatus>),
    /// The session holding a found conversation, if Navak knows one.
    SearchSession(Option<SessionId>),
    /// The engine (or this client, for an engine older than 1.25) refused a
    /// `search.*` call for a reason the panel tells apart.
    SearchRefused(crate::history_search::SearchRefusal),
    /// `limits.get`.
    Limits(Box<crate::limits::Read>),
    /// The engine is older than 1.26 and has no limits; nothing was sent.
    LimitsUnsupported,
    /// `rules.list`.
    RulesList(Box<navak_ipc::RuleList>),
    /// `rules.save`: the ids saved.
    RulesSaved(Vec<String>),
    /// `rules.delete`.
    RulesDeleted,
    /// `rules.test`.
    RulesTested(Box<navak_ipc::RuleTestResult>),
    /// The engine (or this client, for an engine older than 1.27) refused a
    /// `rules.*` call for a reason the panel tells apart.
    RulesRefused(crate::rules::RulesRefusal),
    /// `providers.list`.
    Providers(Box<navak_ipc::ProviderList>),
    /// `providers.save`.
    ProviderSaved(Box<navak_ipc::ProviderSaved>),
    /// `providers.delete`.
    ProviderDeletion(navak_ipc::ProviderDeletion),
    /// `providers.test`.
    ProviderCheck(Box<navak_ipc::ProviderCheck>),
    /// The engine (or this client, for an engine older than 1.33) refused a
    /// `providers.*` call for a reason the screen tells apart.
    ProvidersRefused(crate::providers::ProviderRefusal),
    /// `mcp.config`.
    McpConfig(Box<navak_ipc::McpConfigView>),
    /// A change of `mcp.toml` went through.
    McpApplied(Box<navak_ipc::McpConfigApplied>),
    /// `mcp.session.profile`.
    McpSessionApplied(Box<navak_ipc::McpSessionApplied>),
    /// `mcp.sessions`.
    McpSessions(Vec<navak_ipc::McpSessionView>),
    /// `mcp.reload`.
    McpReloaded(Box<navak_ipc::McpReloadSummary>),
    /// `mcp.import` of Claude Code's servers: names only.
    McpImported(Box<navak_ipc::McpImportSummary>),
    /// The engine (or this client, for an engine older than 1.37) refused
    /// an MCP change for a reason the panel tells apart; nothing was written.
    McpEditRefused {
        /// Why.
        refusal: crate::mcp_panel::edit::McpRefusal,
        /// The engine's words, controls removed and cut short.
        message: String,
    },
    /// `skills.list`.
    Skills(Box<navak_ipc::SkillList>),
    /// `skills.search`.
    SkillCatalog(Box<navak_ipc::SkillCatalog>),
    /// `skills.preview`.
    SkillPreview(Box<navak_ipc::SkillPreview>),
    /// `skills.install`.
    SkillInstalled(Box<navak_ipc::SkillInstalled>),
    /// A bounded library page, version preview, comparison or recycle receipt.
    Artifacts(Box<navak_ipc::ArtifactLibraryReply>),
    /// Masked preview configurations.
    PreviewConfig(Box<navak_ipc::PreviewConfigReply>),
    /// Identity of the held review.
    PreviewReview(navak_ipc::PreviewReviewReply),
    /// Project server state after a desktop control request.
    PreviewServer(navak_ipc::PreviewServerReply),
    /// The engine kept the embedded browser closed after checking its startup settings.
    PreviewBlocked(navak_ipc::PreviewBlock),
    /// Committed location and available history from the current page.
    PreviewNavigation(navak_ipc::PreviewNavigation),
    /// Current tab and the ordered list of tabs on this view.
    PreviewTabs(navak_ipc::PreviewTabs),
    /// A pending, cancelled or completed manual choice.
    PreviewPick(navak_ipc::PreviewPickReply),
    /// Status or saved local path without image data.
    PreviewRecord(navak_ipc::PreviewRecordReply),
    /// Unsent local dictation for its originating composer.
    Dictation(navak_ipc::DictationReply),
    /// The active destination or held publication.
    Publication(navak_ipc::PublicationReply),
    /// `notes.list`.
    Notes(Box<navak_ipc::NoteList>),
    /// `notes.search`.
    NoteHits(Box<navak_ipc::NoteHits>),
    /// `notes.read`.
    Note(Box<navak_ipc::NoteView>),
    /// `notes.capture`.
    NoteCaptured(Box<navak_ipc::NoteCaptured>),
    /// `instructions.read`.
    Instructions(Box<navak_ipc::InstructionsView>),
    /// `instructions.write`.
    InstructionsWritten(Box<navak_ipc::InstructionsWritten>),
    /// The engine (or this client, for an older engine) refused a call of the
    /// skills, memory or instructions screen.
    KnowledgeRefused(crate::knowledge::Refusal),
    /// `resources.kill` ended the process.
    ProcessEnded,
    /// `replies.list`.
    Replies(Vec<navak_ipc::ReplyView>),
    /// `replies.start`, `replies.advance` or `replies.get`.
    Reply(Box<navak_ipc::ReplyView>),
    /// `gh.pr_view`.
    GhPr(Box<navak_ipc::GhPr>),
    /// `gh.pr_create` or `gh.push`: the id of the outbox entry that waits.
    OutboxQueued(String),
    /// `compat.status` or `compat.check`.
    Compat(Box<navak_ipc::CompatStatus>),
    /// Signed installation or declarative panel from the local engine.
    Plugins(Box<navak_ipc::PluginResult>),
    /// Current Telegram settings, including a pairing code only when requested.
    Telegram(Box<navak_ipc::TelegramStatus>),
    /// The requested page of public device details.
    Devices(navak_ipc::DevicePage),
    /// Whether this call changed the state of the device.
    DeviceRevoked(navak_ipc::DeviceRevoked),
    /// Listener availability and current claims.
    PairingList(navak_ipc::PairingList),
    /// The open owner card, or its removal.
    DesktopCard(Option<navak_ipc::DesktopCard>),
    /// Theme pairing.
    ThemePeer(Box<navak_ipc::ThemePeerState>),
    /// Current local browser connections and their two-sided pairing state.
    BrowserPairs(navak_ipc::BrowserPairPorts),
    /// One-time code and its QR symbol.
    PairingOffered(navak_ipc::PairingOffered),
    /// The engine (or this client, for an engine without the method)
    /// refused a call of protocol 1.38 or 1.40 for a reason the window
    /// tells apart.
    TailRefused {
        /// Why.
        refusal: TailRefusal,
        /// The engine's words, controls removed and cut short.
        message: String,
    },
}

/// Why a call of protocol 1.38 or 1.40 (`resources.kill`, `replies.*`,
/// `gh.*`, `compat.*`) was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TailRefusal {
    /// The engine is older than the method; nothing was sent.
    Unsupported,
    /// `bad_request`: the engine refused the parameters.
    BadRequest,
    /// `not_found`.
    NotFound,
    /// `conflict`.
    Conflict,
    /// `unavailable`: a tool (`gh`) did not start, or the engine stops.
    Unavailable,
}

/// A refusal of a call of protocol 1.38 or 1.40, or `None`.
pub(crate) fn tail_refusal(error: &ClientError) -> Option<PanelReply> {
    let (refusal, message) = match error {
        ClientError::UnsupportedVersion { .. } => (TailRefusal::Unsupported, String::new()),
        ClientError::Rpc(refused) => {
            let refusal = match refused.code {
                ErrorCode::UnknownMethod => TailRefusal::Unsupported,
                ErrorCode::BadRequest => TailRefusal::BadRequest,
                ErrorCode::NotFound => TailRefusal::NotFound,
                ErrorCode::Conflict => TailRefusal::Conflict,
                ErrorCode::Unavailable => TailRefusal::Unavailable,
                _ => return None,
            };
            (refusal, clean_detail(&refused.message))
        }
        _ => return None,
    };
    Some(PanelReply::TailRefused { refusal, message })
}

/// Runs a call of protocol 1.38 or 1.40, turning the refusals the window
/// tells apart into an answer.
async fn tail<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => tail_refusal(&error).ok_or(error),
    }
}

/// Why a `reviews.*` call was refused, by the codes of protocol 1.20.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewRefusal {
    /// The engine is older than 1.20: it has no reviews. Nothing was sent.
    Unsupported,
    /// No such session, estimate or run: the estimate expired or the
    /// engine restarted (`not_found`).
    Gone,
    /// The diff changed since the estimate (`conflict`).
    Changed,
    /// Two reviews already run (`limit_reached`).
    Limit,
    /// The diff is larger than the engine reviews (`too_large`).
    TooLarge,
    /// Nothing to review: the diff is empty, or the engine refused the
    /// parameters (`bad_request`).
    Empty,
    /// The session's folder is not in git (`not_a_repository`).
    NotARepository,
    /// The CLI of one of the agents is missing, or the engine is stopping
    /// (`unavailable`).
    AgentMissing,
}

/// A refusal of a `reviews.*` call the panel tells apart, or `None`.
pub(crate) fn review_refusal(error: &ClientError) -> Option<PanelReply> {
    let refusal = match error {
        ClientError::UnsupportedVersion { .. } => ReviewRefusal::Unsupported,
        ClientError::Rpc(refused) => match refused.code {
            ErrorCode::UnknownMethod => ReviewRefusal::Unsupported,
            ErrorCode::NotFound => ReviewRefusal::Gone,
            ErrorCode::Conflict => ReviewRefusal::Changed,
            ErrorCode::LimitReached => ReviewRefusal::Limit,
            ErrorCode::TooLarge => ReviewRefusal::TooLarge,
            ErrorCode::BadRequest => ReviewRefusal::Empty,
            ErrorCode::NotARepository => ReviewRefusal::NotARepository,
            ErrorCode::Unavailable => ReviewRefusal::AgentMissing,
            _ => return None,
        },
        _ => return None,
    };
    Some(PanelReply::ReviewRefused(refusal))
}

/// Runs a `reviews.*` call, turning the refusals the panel tells apart
/// into an answer.
async fn review<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => review_refusal(&error).ok_or(error),
    }
}

/// Why a `terminals.*` call was refused, by the codes of protocol 1.19.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalRefusal {
    /// As many terminals run as the engine allows (`limit_reached`).
    Limit,
    /// The shell exited: it takes no input (`conflict`).
    Exited,
    /// No such terminal any more (`not_found`).
    Gone,
}

/// A refusal of a `terminals.*` call the panel tells apart, or `None`.
fn terminal_refusal(error: &ClientError) -> Option<PanelReply> {
    let ClientError::Rpc(refused) = error else {
        return None;
    };
    let refusal = match refused.code {
        ErrorCode::LimitReached => TerminalRefusal::Limit,
        ErrorCode::Conflict => TerminalRefusal::Exited,
        ErrorCode::NotFound => TerminalRefusal::Gone,
        _ => return None,
    };
    Some(PanelReply::TerminalRefused(refusal))
}

/// Runs a `terminals.*` call, turning the refusals the panel tells apart
/// into an answer.
async fn terminal<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => terminal_refusal(&error).ok_or(error),
    }
}

/// Why a `files.*` call was refused, by the codes of protocol 1.18.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileRefusal {
    /// The file is larger than the engine reads (`too_large`), or too many
    /// directories are watched.
    TooLarge,
    /// Windows denied access (`conflict`).
    Denied,
    /// No such file or directory any more (`not_found`).
    Gone,
    /// Not a file or directory the engine serves: a link, a device, a name
    /// it refuses (`bad_request`).
    Refused,
}

/// A refusal of a `files.*` call the tree tells apart, or `None`.
fn file_refusal(error: &ClientError) -> Option<PanelReply> {
    let ClientError::Rpc(refused) = error else {
        return None;
    };
    let refusal = match refused.code {
        ErrorCode::TooLarge => FileRefusal::TooLarge,
        ErrorCode::Conflict => FileRefusal::Denied,
        ErrorCode::NotFound => FileRefusal::Gone,
        ErrorCode::BadRequest => FileRefusal::Refused,
        _ => return None,
    };
    Some(PanelReply::FileRefused(refusal))
}

/// Runs a `files.*` call, turning the refusals the tree tells apart into an
/// answer.
async fn files<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => file_refusal(&error).ok_or(error),
    }
}

/// Why a `git.*` call was refused, by the codes of protocol 1.17.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitRefusal {
    /// The file is not what the diff showed (`changed`): read it again.
    Changed,
    /// A loss of work came without confirmation (`confirmation_required`).
    ConfirmationRequired,
    /// The session's folder is not in a git working tree.
    NotARepository,
    /// Git refused itself (`git_failed`): a hook, a switch over unsaved
    /// changes.
    GitFailed,
}

/// The most characters of git's words a refusal carries.
pub(crate) const GIT_DETAIL_CHARS: usize = 400;

/// A refusal of a `git.*` call the panel tells apart, or `None`.
fn git_refusal(error: &ClientError) -> Option<PanelReply> {
    let ClientError::Rpc(refused) = error else {
        return None;
    };
    let refusal = match refused.code {
        ErrorCode::Changed => GitRefusal::Changed,
        ErrorCode::ConfirmationRequired => GitRefusal::ConfirmationRequired,
        ErrorCode::NotARepository => GitRefusal::NotARepository,
        ErrorCode::GitFailed => GitRefusal::GitFailed,
        _ => return None,
    };
    let detail = if refusal == GitRefusal::GitFailed {
        clean_detail(&refused.message)
    } else {
        String::new()
    };
    Some(PanelReply::GitRefused { refusal, detail })
}

/// Git's words fit for a line of the panel: control and direction marks
/// and line breaks become one space, at most [`GIT_DETAIL_CHARS`]
/// characters.
pub(crate) fn clean_detail(text: &str) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut space = false;
    for ch in text.chars() {
        let hidden = ch.is_control()
            || matches!(
                ch,
                '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
            );
        if hidden || ch.is_whitespace() {
            space = count > 0;
            continue;
        }
        if count >= GIT_DETAIL_CHARS {
            out.push('…');
            break;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(ch);
        count += 1;
    }
    out
}

/// Runs a `git.*` call, turning the refusals the panel tells apart into
/// an answer.
async fn git<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => git_refusal(&error).ok_or(error),
    }
}

/// Runs one call on `client`. Owns what it needs, so it runs as a task of
/// its own.
pub(crate) async fn perform(client: Arc<Client>, op: PanelOp) -> Result<PanelReply, ClientError> {
    match op {
        PanelOp::McpStatus => client
            .mcp_status()
            .await
            .map(|status| PanelReply::McpStatus(Box::new(status))),
        PanelOp::McpCalls { server, limit } => {
            let filter = McpCalls {
                server: Some(server.clone()),
                limit,
                ..McpCalls::default()
            };
            client
                .mcp_calls(filter)
                .await
                .map(|calls| PanelReply::McpCalls { server, calls })
        }
        PanelOp::McpProfiles => client
            .mcp_profiles()
            .await
            .map(|profiles| PanelReply::McpProfiles(Box::new(profiles))),
        PanelOp::McpRestart(server) => client.mcp_restart(server).await.map(|()| PanelReply::Done),
        PanelOp::McpStop(server) => client.mcp_stop(server).await.map(|()| PanelReply::Done),
        PanelOp::McpRelease {
            server,
            client: holder,
        } => client
            .mcp_release(server, holder)
            .await
            .map(PanelReply::Released),
        PanelOp::Resources => client
            .resources()
            .await
            .map(|snapshot| PanelReply::Resources(Box::new(snapshot))),
        PanelOp::Sleep(session) => client.sleep(session).await.map(|()| PanelReply::Done),
        PanelOp::Kill(session) => client.kill(session).await.map(PanelReply::Killed),
        PanelOp::Agents => client.agents().await.map(PanelReply::Agents),
        PanelOp::AcpCheck(command) => client
            .agents_acp_check(command)
            .await
            .map(|checked| PanelReply::AcpChecked(Box::new(checked))),
        PanelOp::AcpAdd(command) => client
            // The window's "Add" row says in plain words that the agent may run
            // commands without asking: choosing it is the owner's word.
            .agents_acp_add(command, None, true)
            .await
            .map(|info| PanelReply::AgentAdded(Box::new(info))),
        PanelOp::AcpRemove(agent) => client
            .agents_acp_remove(agent)
            .await
            .map(PanelReply::AgentRemoved),
        PanelOp::Models(agent) => client
            .models(agent)
            .await
            .map(|list| PanelReply::Models(Box::new(list))),
        PanelOp::Create(new) => client
            .create_session(*new)
            .await
            .map(|session| PanelReply::Created(Box::new(session))),
        PanelOp::CreateInWorktree(new, worktree) => {
            git(client.create_session_in_worktree(*new, *worktree), |s| {
                PanelReply::Created(Box::new(s))
            })
            .await
        }
        PanelOp::Worktrees => client
            .worktrees()
            .await
            .map(|list| PanelReply::Worktrees(Box::new(list))),
        PanelOp::RemoveWorktree(remove) => {
            git(client.remove_worktree(remove), |removal| {
                PanelReply::WorktreeRemoval(Box::new(removal))
            })
            .await
        }
        PanelOp::GitStatus(session) => {
            git(client.git_status(session), |status| {
                PanelReply::GitStatus(Box::new(status))
            })
            .await
        }
        PanelOp::GitDiff(query) => {
            git(client.git_diff(query), |diff| {
                PanelReply::GitDiff(Box::new(diff))
            })
            .await
        }
        PanelOp::GitApply(apply) => git(client.git_apply(*apply), |()| PanelReply::Done).await,
        PanelOp::GitCommit { session, message } => {
            git(client.git_commit(session, message), |done| {
                PanelReply::GitCommitted(done.oid)
            })
            .await
        }
        PanelOp::GitBranches(session) => {
            git(client.git_branches(session), |branches| {
                PanelReply::GitBranches(Box::new(branches))
            })
            .await
        }
        PanelOp::GitSwitch { session, branch } => {
            git(client.git_switch(session, branch), |()| PanelReply::Done).await
        }
        PanelOp::GitBranchCreate { session, name } => {
            git(client.git_branch_create(session, name, None), |()| {
                PanelReply::Done
            })
            .await
        }
        PanelOp::SendComments { session, comments } => client
            .send_comments(session, String::new(), comments)
            .await
            .map(|_| PanelReply::CommentsQueued),
        PanelOp::FilesList(query) => {
            files(client.files_list(query), |listing| {
                PanelReply::FileListing(Box::new(listing))
            })
            .await
        }
        PanelOp::FilesRead(query) => {
            files(client.files_read(query), |page| {
                PanelReply::FilePage(Box::new(page))
            })
            .await
        }
        PanelOp::FilesWatch(watch) => {
            files(client.files_watch(watch.session_id, watch.path), |()| {
                PanelReply::Done
            })
            .await
        }
        PanelOp::FilesUnwatch(watch) => {
            files(client.files_unwatch(watch.session_id, watch.path), |()| {
                PanelReply::Done
            })
            .await
        }
        PanelOp::HandoffPreview {
            session,
            to,
            provider,
        } => client
            .handoff(navak_ipc::HandoffSession {
                id: session,
                to_agent: to,
                to_provider: provider,
                mode: Some(navak_ipc::HandoffMode::Preview),
                operation_id: None,
                text: None,
            })
            .await
            .map(|preview| PanelReply::HandoffPreview(Box::new(preview))),
        PanelOp::HandoffCreate {
            session,
            to,
            provider,
            text,
            operation,
        } => match client
            .handoff(navak_ipc::HandoffSession {
                id: session,
                to_agent: to,
                to_provider: provider,
                mode: Some(navak_ipc::HandoffMode::Create),
                operation_id: Some(operation),
                text: Some(text),
            })
            .await
        {
            Ok(done) => Ok(PanelReply::HandedOff(Box::new(done))),
            Err(ClientError::Rpc(refused)) if refused.code == ErrorCode::Conflict => {
                Ok(PanelReply::HandoffConflict)
            }
            Err(error) => Err(error),
        },
        PanelOp::HandoffCheck {
            session,
            to,
            provider,
            text,
        } => client
            .handoff(navak_ipc::HandoffSession {
                id: session,
                to_agent: to,
                to_provider: provider,
                mode: Some(navak_ipc::HandoffMode::Preview),
                operation_id: None,
                text: Some(text),
            })
            .await
            .map(|preview| PanelReply::HandoffPreview(Box::new(preview))),
        PanelOp::SessionGet(session) => client
            .session(session)
            .await
            .map(|session| PanelReply::Session(Box::new(session))),
        PanelOp::TerminalsList(session) => {
            terminal(client.terminals(session), |list| {
                PanelReply::Terminals(Box::new(list))
            })
            .await
        }
        PanelOp::TerminalOpen(open) => {
            terminal(client.terminal_open(open), |info| {
                PanelReply::Terminal(Box::new(info))
            })
            .await
        }
        PanelOp::TerminalInput { id, data } => {
            terminal(client.terminal_input(id, data), |()| PanelReply::Done).await
        }
        PanelOp::TerminalResize(resize) => {
            terminal(
                client.terminal_resize(resize.id, resize.cols, resize.rows),
                |()| PanelReply::Done,
            )
            .await
        }
        PanelOp::TerminalClose(id) => {
            terminal(client.terminal_close(id), |()| PanelReply::Done).await
        }
        PanelOp::TerminalSnapshot(query) => {
            terminal(client.terminal_snapshot(query), |snapshot| {
                PanelReply::TerminalSnapshot(Box::new(snapshot))
            })
            .await
        }
        PanelOp::TerminalSubscribe(id) => {
            terminal(client.terminal_subscribe(id), |()| PanelReply::Done).await
        }
        PanelOp::TerminalUnsubscribe(id) => {
            terminal(client.terminal_unsubscribe(id), |()| PanelReply::Done).await
        }
        PanelOp::ReviewEstimate(query) => {
            review(client.review_estimate(query), |estimate| {
                PanelReply::ReviewEstimate(Box::new(estimate))
            })
            .await
        }
        PanelOp::ReviewStart(estimate) => {
            review(client.review_start(estimate), |started| {
                PanelReply::ReviewStarted(Box::new(started))
            })
            .await
        }
        PanelOp::ReviewGet(id) => {
            review(client.review(id), |report| {
                PanelReply::ReviewReport(Box::new(report))
            })
            .await
        }
        PanelOp::ReviewList(query) => {
            review(client.reviews(query), |list| {
                PanelReply::ReviewList(Box::new(list))
            })
            .await
        }
        PanelOp::ReviewCancel(id) => {
            review(client.review_cancel(id), |run| {
                PanelReply::ReviewRun(Box::new(run))
            })
            .await
        }
        PanelOp::OutboxList(query) => {
            outbox(client.outbox(query), |page| {
                PanelReply::OutboxPage(Box::new(page))
            })
            .await
        }
        PanelOp::OutboxGet(id) => {
            outbox(client.outbox_entry(id), |detail| {
                PanelReply::OutboxDetail(Box::new(detail))
            })
            .await
        }
        PanelOp::OutboxDecide(mut decide) => {
            // An engine of 1.21 has no revisions: the decision goes without
            // one rather than not at all.
            if client.welcome().protocol_version.minor < 22 {
                decide.expected_revision = None;
            }
            outbox(client.outbox_decide(decide), |decided| {
                PanelReply::OutboxDecided(Box::new(decided))
            })
            .await
        }
        PanelOp::OutboxEdit(edit) => {
            outbox(client.outbox_edit(edit), |entry| {
                PanelReply::OutboxEdited(Box::new(entry))
            })
            .await
        }
        PanelOp::OutboxRetry(retry) => match client.outbox_retry(retry).await {
            Ok(decided) => Ok(PanelReply::OutboxDecided(Box::new(decided))),
            // An engine without the retry is told apart from an engine
            // without the outbox, for which the panel empties itself.
            Err(ClientError::UnsupportedVersion { .. }) => Ok(PanelReply::OutboxRefused(
                crate::outbox::OutboxRefusal::RetryUnsupported,
            )),
            Err(ClientError::Rpc(refused)) if refused.code == ErrorCode::UnknownMethod => Ok(
                PanelReply::OutboxRefused(crate::outbox::OutboxRefusal::RetryUnsupported),
            ),
            Err(error) => crate::outbox::refusal(&error)
                .map(PanelReply::OutboxRefused)
                .ok_or(error),
        },
        PanelOp::ScheduleList => {
            schedule(client.schedule_list(), |list| {
                PanelReply::ScheduleList(Box::new(list))
            })
            .await
        }
        PanelOp::ScheduleGet(id) => {
            schedule(client.schedule_get(id), |detail| {
                PanelReply::ScheduleDetail(Box::new(detail))
            })
            .await
        }
        PanelOp::ScheduleSave(draft) => {
            schedule(client.schedule_save(*draft), |task| {
                PanelReply::ScheduleTask(Box::new(task))
            })
            .await
        }
        PanelOp::ScheduleDelete(id) => {
            schedule(client.schedule_delete(id), |()| PanelReply::ScheduleDeleted).await
        }
        PanelOp::ScheduleSetEnabled(set) => {
            schedule(client.schedule_set_enabled(set.id, set.enabled), |task| {
                PanelReply::ScheduleTask(Box::new(task))
            })
            .await
        }
        PanelOp::ScheduleRunNow(id) => {
            schedule(client.schedule_run_now(id), |run| {
                PanelReply::ScheduleRunStarted(Box::new(run))
            })
            .await
        }
        PanelOp::ScheduleRuns(query) => {
            schedule(client.schedule_runs(query), |page| {
                PanelReply::ScheduleRuns(Box::new(page))
            })
            .await
        }
        PanelOp::ScheduleImportPreview => {
            schedule(client.schedule_import_preview(), |preview| {
                PanelReply::ScheduleImportPreview(Box::new(preview))
            })
            .await
        }
        PanelOp::ScheduleImport(import) => {
            schedule(client.schedule_import(import), |imported| {
                PanelReply::ScheduleImported(Box::new(imported))
            })
            .await
        }
        PanelOp::SearchQuery(query) => {
            search(client.search(*query), |results| {
                PanelReply::SearchResults(Box::new(crate::history_search::Found(results)))
            })
            .await
        }
        PanelOp::SearchStatus => {
            search(client.search_status(), |status| {
                PanelReply::SearchStatus(Box::new(status))
            })
            .await
        }
        PanelOp::SearchRebuild => {
            search(client.search_rebuild(), |status| {
                PanelReply::SearchStatus(Box::new(status))
            })
            .await
        }
        PanelOp::SearchFindSession {
            agent,
            agent_session_id,
        } => find_session(&client, agent, agent_session_id)
            .await
            .map(PanelReply::SearchSession),
        PanelOp::LimitsGet => match client.limits_get().await {
            Ok(view) => Ok(PanelReply::Limits(Box::new(crate::limits::Read(view)))),
            Err(ClientError::UnsupportedVersion { .. }) => Ok(PanelReply::LimitsUnsupported),
            Err(ClientError::Rpc(refused)) if refused.code == ErrorCode::UnknownMethod => {
                Ok(PanelReply::LimitsUnsupported)
            }
            Err(error) => Err(error),
        },
        PanelOp::RulesList => {
            rules(client.rules_list(), |list| {
                PanelReply::RulesList(Box::new(list))
            })
            .await
        }
        PanelOp::RulesSave(text) => {
            rules(client.rules_save(text), |saved| {
                PanelReply::RulesSaved(saved.ids)
            })
            .await
        }
        PanelOp::RulesDelete(id) => {
            rules(client.rules_delete(id), |()| PanelReply::RulesDeleted).await
        }
        PanelOp::RulesTest(call) => {
            let call = *call;
            rules(
                client.rules_test(navak_ipc::TestRule {
                    agent: call.agent,
                    tool: call.tool,
                    input: call.input,
                    session_id: call.session,
                    project: call.project,
                    lang: Some(call.lang.to_owned()),
                }),
                |result| PanelReply::RulesTested(Box::new(result)),
            )
            .await
        }
        PanelOp::ProvidersList => {
            providers(client.providers_list(), |list| {
                PanelReply::Providers(Box::new(list))
            })
            .await
        }
        PanelOp::ProvidersSave(save) => {
            providers(client.providers_save(*save), |saved| {
                PanelReply::ProviderSaved(Box::new(saved))
            })
            .await
        }
        PanelOp::ProvidersDelete { id, confirm } => {
            providers(
                client.providers_delete(id, confirm),
                PanelReply::ProviderDeletion,
            )
            .await
        }
        PanelOp::ProvidersTest(target) => {
            providers(client.providers_test(*target), |check| {
                PanelReply::ProviderCheck(Box::new(check))
            })
            .await
        }
        PanelOp::ProvidersSetDefault(id) => {
            providers(client.providers_set_default(id), |()| PanelReply::Done).await
        }
        PanelOp::McpConfig => {
            mcp_edit(client.mcp_config(), |view| {
                PanelReply::McpConfig(Box::new(view))
            })
            .await
        }
        PanelOp::McpServerSave { save, update } => {
            let applied = |applied| PanelReply::McpApplied(Box::new(applied));
            if update {
                mcp_edit(client.mcp_server_update(*save), applied).await
            } else {
                mcp_edit(client.mcp_server_add(*save), applied).await
            }
        }
        PanelOp::McpServerRemove(remove) => {
            mcp_edit(client.mcp_server_remove(remove), |applied| {
                PanelReply::McpApplied(Box::new(applied))
            })
            .await
        }
        PanelOp::McpProfileSet(set) => {
            mcp_edit(client.mcp_profile_set(set), |applied| {
                PanelReply::McpApplied(Box::new(applied))
            })
            .await
        }
        PanelOp::McpProfileRemove(remove) => {
            mcp_edit(client.mcp_profile_remove(remove), |applied| {
                PanelReply::McpApplied(Box::new(applied))
            })
            .await
        }
        PanelOp::McpSessionProfile { session, profile } => {
            mcp_edit(client.mcp_session_profile(session, profile), |applied| {
                PanelReply::McpSessionApplied(Box::new(applied))
            })
            .await
        }
        PanelOp::McpSessions => mcp_edit(client.mcp_sessions(), PanelReply::McpSessions).await,
        PanelOp::McpReload(base) => match base {
            Some(base) => {
                mcp_edit(client.mcp_reload_confirmed(base), |summary| {
                    PanelReply::McpReloaded(Box::new(summary))
                })
                .await
            }
            None => {
                mcp_edit(client.mcp_reload(), |summary| {
                    PanelReply::McpReloaded(Box::new(summary))
                })
                .await
            }
        },
        PanelOp::McpImportClaude { preview_token } => {
            let import = navak_ipc::McpImport {
                dry_run: preview_token.is_none(),
                claude_code: true,
                preview_token,
                ..navak_ipc::McpImport::default()
            };
            mcp_edit(client.mcp_import(import), |summary| {
                PanelReply::McpImported(Box::new(summary))
            })
            .await
        }
        PanelOp::SkillsList(cwd) => {
            knowledge(client.skills_list(cwd), |list| {
                PanelReply::Skills(Box::new(list))
            })
            .await
        }
        PanelOp::SkillsSetState(set) => {
            knowledge(client.skills_set_state(*set), |()| PanelReply::Done).await
        }
        PanelOp::SkillsSearch(query) => {
            knowledge(client.skills_search(query), |found| {
                PanelReply::SkillCatalog(Box::new(found))
            })
            .await
        }
        PanelOp::SkillsPreview(preview) => {
            knowledge(client.skills_preview(*preview), |shown| {
                PanelReply::SkillPreview(Box::new(shown))
            })
            .await
        }
        PanelOp::SkillsInstall(install) => {
            knowledge(client.skills_install(*install), |done| {
                PanelReply::SkillInstalled(Box::new(done))
            })
            .await
        }
        PanelOp::PreviewNavigate(request) => {
            tail(
                client.preview_navigate(request),
                PanelReply::PreviewNavigation,
            )
            .await
        }
        PanelOp::Dictate(request) => tail(client.dictate(request), PanelReply::Dictation).await,
        PanelOp::PreviewRecord(request) => {
            tail(client.preview_record(request), PanelReply::PreviewRecord).await
        }
        PanelOp::PreviewPick(request) => {
            tail(client.preview_pick(request), PanelReply::PreviewPick).await
        }
        PanelOp::PreviewTabs(request) => {
            tail(client.preview_tabs(request), PanelReply::PreviewTabs).await
        }
        PanelOp::PreviewView(request) => match client.preview_view(request).await {
            Ok(()) => Ok(PanelReply::Done),
            Err(ClientError::Rpc(navak_ipc::RpcError {
                code: ErrorCode::PreviewBlocked(reason),
                ..
            })) => Ok(PanelReply::PreviewBlocked(reason)),
            Err(error) => tail_refusal(&error).ok_or(error),
        },
        PanelOp::Publication(request) => {
            tail(
                client.artifact_publication(request),
                PanelReply::Publication,
            )
            .await
        }
        PanelOp::PreviewServer(request) => {
            tail(client.preview_server(request), PanelReply::PreviewServer).await
        }
        PanelOp::PreviewReview(request) => {
            tail(client.preview_review(request), PanelReply::PreviewReview).await
        }
        PanelOp::PreviewConfig(session) => {
            tail(client.preview_config(session), |config| {
                PanelReply::PreviewConfig(Box::new(config))
            })
            .await
        }
        PanelOp::Artifacts(request) => {
            knowledge(client.artifact_library(request), |view| {
                PanelReply::Artifacts(Box::new(view))
            })
            .await
        }
        PanelOp::NotesList(query) => {
            knowledge(client.notes_list(query), |list| {
                PanelReply::Notes(Box::new(list))
            })
            .await
        }
        PanelOp::NotesSearch(query) => {
            knowledge(client.notes_search(query), |hits| {
                PanelReply::NoteHits(Box::new(hits))
            })
            .await
        }
        PanelOp::NotesRead(path) => {
            knowledge(client.notes_read(path), |note| {
                PanelReply::Note(Box::new(note))
            })
            .await
        }
        PanelOp::NotesCapture(capture) => {
            knowledge(client.notes_capture(*capture), |done| {
                PanelReply::NoteCaptured(Box::new(done))
            })
            .await
        }
        PanelOp::InstructionsRead(read) => {
            knowledge(client.instructions_read(read), |view| {
                PanelReply::Instructions(Box::new(view))
            })
            .await
        }
        PanelOp::InstructionsWrite(write) => {
            knowledge(client.instructions_write(*write), |done| {
                PanelReply::InstructionsWritten(Box::new(done))
            })
            .await
        }
        PanelOp::KillProcess {
            session,
            pid,
            created_at,
        } => {
            // Named by its creation time as this window showed it: a process that only
            // reuses the pid is not ended.
            tail(client.kill_process(session, pid, created_at), |()| {
                PanelReply::ProcessEnded
            })
            .await
        }
        PanelOp::ResourcesSubscribe(interval) => {
            tail(client.resources_subscribe(Some(interval)), |()| {
                PanelReply::Done
            })
            .await
        }
        PanelOp::ResourcesUnsubscribe => {
            tail(client.resources_unsubscribe(), |()| PanelReply::Done).await
        }
        PanelOp::RepliesList(session) => {
            tail(client.replies_list(session), PanelReply::Replies).await
        }
        PanelOp::RepliesGet(reply) => {
            tail(client.replies_get(reply), |view| {
                PanelReply::Reply(Box::new(view))
            })
            .await
        }
        PanelOp::RepliesStart { session, draft } => {
            tail(client.replies_start(session, *draft), |view| {
                PanelReply::Reply(Box::new(view))
            })
            .await
        }
        PanelOp::RepliesAdvance { reply, action } => {
            tail(client.replies_advance(reply, *action), |view| {
                PanelReply::Reply(Box::new(view))
            })
            .await
        }
        PanelOp::GhPrView(session) => {
            tail(client.gh_pr_view(session, None), |pr| {
                PanelReply::GhPr(Box::new(pr))
            })
            .await
        }
        PanelOp::GhPrCreate(create) => {
            tail(client.gh_pr_create(*create), |entry| {
                PanelReply::OutboxQueued(entry.id)
            })
            .await
        }
        PanelOp::GhPush(push) => {
            tail(client.gh_push(push), |entry| {
                PanelReply::OutboxQueued(entry.id)
            })
            .await
        }
        PanelOp::PairingList => tail(client.pairing_list(), PanelReply::PairingList).await,
        PanelOp::BrowserStop => tail(client.browser_stop(), PanelReply::BrowserStop).await,
        PanelOp::BrowserPair(request) => {
            tail(client.browser_pair(request), PanelReply::BrowserPairs).await
        }
        PanelOp::DesktopDecide(d) => tail(client.desktop_decide(d), |()| PanelReply::Done).await,
        PanelOp::ThemePeer(request) => {
            tail(client.theme_peer(request), |state| {
                PanelReply::ThemePeer(Box::new(state))
            })
            .await
        }
        PanelOp::PairingOffer(origin) => {
            tail(client.pairing_offer(&origin), PanelReply::PairingOffered).await
        }
        PanelOp::PairingConfirm(grant) => {
            tail(client.pairing_confirm(grant), |()| PanelReply::Done).await
        }
        PanelOp::PairingRefuse(id) => tail(client.pairing_refuse(&id), |()| PanelReply::Done).await,
        PanelOp::ConfigureSlack(app) => client
            .configure_slack(app)
            .await
            .map(PanelReply::ConnectorStatus),
        PanelOp::ConnectorStart(entry) => client
            .connector_start(entry)
            .await
            .map(PanelReply::ConnectorStarted),
        PanelOp::ConnectorStatus(entry) => client
            .connector_status(entry)
            .await
            .map(PanelReply::ConnectorStatus),
        PanelOp::ConnectorCancel(entry, attempt) => client
            .connector_cancel(entry, &attempt)
            .await
            .map(PanelReply::ConnectorStatus),
        PanelOp::DevicesList(after) => {
            tail(client.devices_list(after.as_deref()), PanelReply::Devices).await
        }
        PanelOp::DevicesRevoke(id) => {
            tail(client.devices_revoke(&id), PanelReply::DeviceRevoked).await
        }
        PanelOp::Plugins(request) => {
            tail(client.plugins(request), |value| {
                PanelReply::Plugins(Box::new(value))
            })
            .await
        }
        PanelOp::Telegram(action) => {
            tail(client.telegram_settings(action), |value| {
                PanelReply::Telegram(Box::new(value))
            })
            .await
        }
        PanelOp::CompatStatus => {
            tail(client.compat_status(), |status| {
                PanelReply::Compat(Box::new(status))
            })
            .await
        }
        PanelOp::CompatCheck => {
            tail(client.compat_check(), |status| {
                PanelReply::Compat(Box::new(status))
            })
            .await
        }
    }
}

/// Runs a call of the skills, memory or instructions screen, turning the
/// refusals they tell apart into an answer.
async fn knowledge<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => crate::knowledge::refusal(&error)
            .map(PanelReply::KnowledgeRefused)
            .ok_or(error),
    }
}

/// Runs an MCP change, turning the refusals the panel tells apart into an
/// answer.
async fn mcp_edit<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => crate::mcp_panel::edit::refusal(&error)
            .map(|(refusal, message)| PanelReply::McpEditRefused { refusal, message })
            .ok_or(error),
    }
}

/// Runs a `providers.*` call, turning the refusals the screen tells apart
/// into an answer.
async fn providers<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => crate::providers::refusal(&error)
            .map(PanelReply::ProvidersRefused)
            .ok_or(error),
    }
}

/// Runs a `rules.*` call, turning the refusals the panel tells apart into
/// an answer.
async fn rules<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => crate::rules::refusal(&error)
            .map(PanelReply::RulesRefused)
            .ok_or(error),
    }
}

/// Sessions asked for when looking for a conversation's session: the
/// filter matches one id exactly, so more than one is a rare double import.
const FIND_LIMIT: u32 = 10;

/// The Navak session whose agent conversation is `agent_session_id`, by the
/// `agent_session_id` filter of `sessions.list` (protocol 1.28). An older
/// engine would ignore the filter and list everything, so it is not asked:
/// the answer is "none", and the window opens the hit's project instead.
async fn find_session(
    client: &Client,
    agent: AgentKind,
    agent_session_id: String,
) -> Result<Option<SessionId>, ClientError> {
    if !client.has_engine_events() {
        return Ok(None);
    }
    let found = client
        .list_sessions(navak_ipc::ListSessions {
            agent_session_id: Some(agent_session_id.clone()),
            limit: FIND_LIMIT,
            ..navak_ipc::ListSessions::default()
        })
        .await?;
    Ok(found
        .sessions
        .into_iter()
        .find(|session| {
            session.agent == agent
                && session.agent_session_id.as_deref() == Some(agent_session_id.as_str())
        })
        .map(|session| session.id))
}

/// Runs a `search.*` call, turning the refusals the panel tells apart into
/// an answer.
async fn search<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => crate::history_search::refusal(&error)
            .map(PanelReply::SearchRefused)
            .ok_or(error),
    }
}

/// Runs a `schedule.*` call, turning the refusals the panel tells apart
/// into an answer.
async fn schedule<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => crate::schedule::refusal(&error)
            .map(PanelReply::ScheduleRefused)
            .ok_or(error),
    }
}

/// Runs an `outbox.*` call, turning the refusals the panel tells apart
/// into an answer.
async fn outbox<T>(
    call: impl std::future::Future<Output = Result<T, ClientError>>,
    reply: impl FnOnce(T) -> PanelReply,
) -> Result<PanelReply, ClientError> {
    match call.await {
        Ok(value) => Ok(reply(value)),
        Err(error) => crate::outbox::refusal(&error)
            .map(PanelReply::OutboxRefused)
            .ok_or(error),
    }
}

/// Classifies a failed call; the error itself is logged by the caller. A
/// call whose answer never came (the link broke, the time ran out) reads as
/// [`ActionError::Unknown`]: a restart or a kill may well have happened, and
/// the panel reads the state again rather than saying it failed.
pub(crate) fn classify(error: &ClientError) -> ActionError {
    match error {
        ClientError::Disconnected | ClientError::Timeout { .. } => ActionError::Unknown,
        ClientError::UnsupportedVersion { .. } => ActionError::Rejected,
        other => ActionError::from_error(other),
    }
}

/// Logs a failed call of `method` and classifies it.
pub(super) fn log_failure(method: &'static str, error: &ClientError) -> ActionError {
    let kind = classify(error);
    // The engine's words can carry a private path (a server that failed to
    // start) and control characters; the method and the kind are enough
    // to tell what failed.
    tracing::warn!(method, ?kind, "the engine did not do a panel call");
    kind
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::sync::{Arc, Mutex};

    use navak_ipc::RpcError;
    use tracing::field::{Field, Visit};
    use tracing::span;

    use super::*;

    /// Writes every event's fields into one string.
    struct Capture(Arc<Mutex<String>>);

    struct Fields<'a>(&'a mut String);

    impl Visit for Fields<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            let _ = write!(self.0, "{}={value} ", field.name());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let _ = write!(self.0, "{}={value:?} ", field.name());
        }
    }

    impl tracing::Subscriber for Capture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }

        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut text = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            event.record(&mut Fields(&mut text));
            text.push('\n');
        }

        fn enter(&self, _: &span::Id) {}

        fn exit(&self, _: &span::Id) {}
    }

    #[test]
    fn a_failed_panel_call_is_logged_without_its_raw_text() {
        let text = Arc::new(Mutex::new(String::new()));
        let failure = ClientError::Rpc(RpcError::new(
            ErrorCode::Unavailable,
            "cannot spawn C:\\Users\\PRIVATE-MARKER\\server.exe\u{202E}\u{7}",
        ));
        let kind = tracing::subscriber::with_default(Capture(Arc::clone(&text)), || {
            log_failure("mcp.restart", &failure)
        });
        assert_eq!(kind, ActionError::Unavailable);
        let logged = text
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(logged.contains("mcp.restart"), "{logged}");
        assert!(
            logged.contains("Unavailable"),
            "the category is gone: {logged}"
        );
        assert!(
            !logged.contains("PRIVATE-MARKER"),
            "a private path reached the log: {logged}"
        );
        assert!(
            !logged.contains('\u{202E}') && !logged.contains('\u{7}'),
            "{logged:?}"
        );
    }

    fn server() -> ServerName {
        match ServerName::new("github") {
            Ok(name) => name,
            Err(error) => panic!("{error}"),
        }
    }

    #[test]
    fn every_operation_names_its_method() {
        let session = SessionId("s".to_owned());
        let methods = [
            PanelOp::McpStatus,
            PanelOp::McpCalls {
                server: server(),
                limit: 20,
            },
            PanelOp::McpProfiles,
            PanelOp::McpRestart(server()),
            PanelOp::McpStop(server()),
            PanelOp::McpRelease {
                server: server(),
                client: "anonymous".to_owned(),
            },
            PanelOp::Resources,
            PanelOp::Sleep(session.clone()),
            PanelOp::Kill(session),
            PanelOp::Agents,
            PanelOp::Models(AgentKind::Codex),
            PanelOp::Create(Box::new(NewSession {
                provider: None,
                agent: AgentKind::Codex,
                cwd: "C:\\work".to_owned(),
                title: None,
                class: navak_core::model::SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            })),
        ]
        .map(|op| op.method());
        assert_eq!(
            methods,
            [
                "mcp.status",
                "mcp.calls",
                "mcp.profiles",
                "mcp.restart",
                "mcp.stop",
                "mcp.release",
                "resources.snapshot",
                "sessions.sleep",
                "sessions.kill",
                "agents.list",
                "models.list",
                "sessions.create"
            ]
        );
    }

    #[test]
    fn a_lost_answer_reads_as_unknown_and_a_refusal_as_such() {
        assert_eq!(classify(&ClientError::Disconnected), ActionError::Unknown);
        let missing = ClientError::Rpc(RpcError::new(ErrorCode::NotFound, "raw"));
        assert_eq!(classify(&missing), ActionError::NotFound);
        let down = ClientError::Rpc(RpcError::new(ErrorCode::Unavailable, "raw"));
        assert_eq!(classify(&down), ActionError::Unavailable);
    }

    #[test]
    fn the_two_panels_number_their_requests_apart_from_the_rest() {
        use super::super::actions::{ANSWER_REQUESTS, MESSAGE_REQUESTS};
        // Above every id a pane draws (slot and generation at their top).
        let panes_top = crate::split::request_base(15, (1 << 12) - 1) + (1 << 36);
        let ranges = [
            panes_top,
            TERMINAL_REQUESTS,
            HANDOFF_REQUESTS,
            FILES_REQUESTS,
            WORKTREE_REQUESTS,
            CHANGES_REQUESTS,
            NEW_SESSION_REQUESTS,
            RESOURCE_PANEL_REQUESTS,
            MCP_PANEL_REQUESTS,
            ANSWER_REQUESTS,
            MESSAGE_REQUESTS,
        ];
        assert!(ranges.windows(2).all(|pair| pair[0] < pair[1]));
    }

    type PanelOwner = (&'static str, fn(RequestId) -> bool, u64);

    /// Every model that answers panel calls, by name, with the first id it
    /// numbers its requests from.
    fn panel_owners() -> Vec<PanelOwner> {
        use crate::{
            changes, files, handoff, history_search, limits, mcp_panel, new_session, outbox,
            providers, resources, review, rules, schedule, side_panel, terminal,
        };
        vec![
            ("outbox", outbox::Outbox::owns, outbox::OUTBOX_REQUESTS),
            (
                "schedule",
                schedule::SchedulePanel::owns,
                schedule::SCHEDULE_REQUESTS,
            ),
            (
                "history search",
                history_search::HistorySearch::owns,
                history_search::SEARCH_REQUESTS,
            ),
            ("limits", limits::LimitsBoard::owns, limits::LIMITS_REQUESTS),
            ("rules", rules::RulesPanel::owns, rules::RULES_REQUESTS),
            (
                "knowledge",
                crate::knowledge::owns,
                crate::knowledge::SKILLS_REQUESTS,
            ),
            (
                "providers",
                providers::ProvidersBoard::owns,
                providers::PROVIDERS_REQUESTS,
            ),
            ("terminal", terminal::Terminals::owns, TERMINAL_REQUESTS),
            ("handoff", handoff::Handoff::owns, HANDOFF_REQUESTS),
            ("lineage", handoff::Lineage::owns, handoff::LINEAGE_REQUESTS),
            ("files", files::FileTree::owns, FILES_REQUESTS),
            (
                "viewer",
                files::viewer::Viewer::owns,
                files::viewer::VIEWER_REQUESTS,
            ),
            (
                "worktrees",
                changes::worktrees::Worktrees::owns,
                WORKTREE_REQUESTS,
            ),
            ("changes", changes::Changes::owns, CHANGES_REQUESTS),
            ("review", review::Review::owns, review::REVIEW_REQUESTS),
            (
                "new session",
                new_session::NewSession::owns,
                NEW_SESSION_REQUESTS,
            ),
            (
                "resources",
                resources::ResourcesPanel::owns,
                RESOURCE_PANEL_REQUESTS,
            ),
            (
                "cards",
                side_panel::cards::CardsModel::owns,
                side_panel::cards::CARDS_REQUESTS,
            ),
            (
                "preview",
                side_panel::preview::Preview::owns,
                side_panel::preview::PREVIEW_REQUESTS,
            ),
            ("mcp", mcp_panel::McpPanel::owns, MCP_PANEL_REQUESTS),
            (
                "replies",
                crate::replies::Replies::owns,
                resources::REPLIES_REQUESTS,
            ),
            ("gh", changes::gh::GhRow::owns, resources::GH_REQUESTS),
            (
                "compat",
                crate::compat::Compat::owns,
                resources::COMPAT_REQUESTS,
            ),
        ]
    }

    #[test]
    fn no_two_panels_claim_the_same_request() {
        let owners = panel_owners();
        // Each range's first ids and the ids just under the next one up.
        let mut probes: Vec<u64> = Vec::new();
        for (_, _, start) in &owners {
            probes.extend([*start, start + 1, start + 2, start.saturating_sub(1)]);
        }
        for (name, owns, start) in &owners {
            assert!(owns(RequestId(start + 1)), "{name} owns its own requests");
        }
        for probe in probes {
            let claimed: Vec<&str> = owners
                .iter()
                .filter(|(_, owns, _)| owns(RequestId(probe)))
                .map(|(name, _, _)| *name)
                .collect();
            assert!(claimed.len() <= 1, "{probe:#x} is claimed by {claimed:?}");
        }
    }

    #[test]
    fn a_review_refusal_is_told_apart_and_an_old_engine_reads_as_unsupported() {
        let old = ClientError::UnsupportedVersion {
            message: "raw".to_owned(),
        };
        assert_eq!(
            review_refusal(&old),
            Some(PanelReply::ReviewRefused(ReviewRefusal::Unsupported))
        );
        for (code, refusal) in [
            (ErrorCode::NotFound, ReviewRefusal::Gone),
            (ErrorCode::Conflict, ReviewRefusal::Changed),
            (ErrorCode::LimitReached, ReviewRefusal::Limit),
            (ErrorCode::TooLarge, ReviewRefusal::TooLarge),
            (ErrorCode::BadRequest, ReviewRefusal::Empty),
            (ErrorCode::NotARepository, ReviewRefusal::NotARepository),
            (ErrorCode::Unavailable, ReviewRefusal::AgentMissing),
        ] {
            let error = ClientError::Rpc(RpcError::new(code, "raw"));
            assert_eq!(
                review_refusal(&error),
                Some(PanelReply::ReviewRefused(refusal))
            );
        }
        assert_eq!(review_refusal(&ClientError::Disconnected), None);
        let methods = [
            PanelOp::ReviewEstimate(navak_ipc::ReviewEstimateQuery {
                provider: None,
                session_id: SessionId("s".to_owned()),
                target: None,
                base: None,
                agent_a: None,
                agent_b: None,
                timeout_seconds: None,
            }),
            PanelOp::ReviewStart("e".to_owned()),
            PanelOp::ReviewGet("r".to_owned()),
            PanelOp::ReviewList(navak_ipc::ReviewsQuery::default()),
            PanelOp::ReviewCancel("r".to_owned()),
        ]
        .map(|op| op.method());
        assert_eq!(
            methods,
            [
                "reviews.estimate",
                "reviews.start",
                "reviews.get",
                "reviews.list",
                "reviews.cancel"
            ]
        );
    }

    #[test]
    fn a_terminal_refusal_is_told_apart() {
        let limit = ClientError::Rpc(RpcError::new(ErrorCode::LimitReached, "raw"));
        assert_eq!(
            terminal_refusal(&limit),
            Some(PanelReply::TerminalRefused(TerminalRefusal::Limit))
        );
        let exited = ClientError::Rpc(RpcError::new(ErrorCode::Conflict, "raw"));
        assert_eq!(
            terminal_refusal(&exited),
            Some(PanelReply::TerminalRefused(TerminalRefusal::Exited))
        );
        let gone = ClientError::Rpc(RpcError::new(ErrorCode::NotFound, "raw"));
        assert_eq!(
            terminal_refusal(&gone),
            Some(PanelReply::TerminalRefused(TerminalRefusal::Gone))
        );
        assert_eq!(terminal_refusal(&ClientError::Disconnected), None);
        let id = navak_ipc::TerminalId("t".to_owned());
        let methods = [
            PanelOp::TerminalsList(None),
            PanelOp::TerminalInput {
                id: id.clone(),
                data: String::new(),
            },
            PanelOp::TerminalClose(id.clone()),
            PanelOp::TerminalSubscribe(id.clone()),
            PanelOp::TerminalUnsubscribe(id),
        ]
        .map(|op| op.method());
        assert_eq!(
            methods,
            [
                "terminals.list",
                "terminals.input",
                "terminals.close",
                "terminals.subscribe",
                "terminals.unsubscribe"
            ]
        );
    }

    #[test]
    fn a_git_refusal_is_told_apart_and_git_words_are_cleaned() {
        let changed = ClientError::Rpc(RpcError::new(ErrorCode::Changed, "raw"));
        assert_eq!(
            git_refusal(&changed),
            Some(PanelReply::GitRefused {
                refusal: GitRefusal::Changed,
                detail: String::new()
            })
        );
        let hook = ClientError::Rpc(RpcError::new(
            ErrorCode::GitFailed,
            "hook\n\u{202E}declined\u{7}  the   commit\n",
        ));
        assert_eq!(
            git_refusal(&hook),
            Some(PanelReply::GitRefused {
                refusal: GitRefusal::GitFailed,
                detail: "hook declined the commit".to_owned()
            })
        );
        let busy = ClientError::Rpc(RpcError::new(ErrorCode::Conflict, "raw"));
        assert_eq!(git_refusal(&busy), None);
        let large = ClientError::Rpc(RpcError::new(ErrorCode::TooLarge, "raw"));
        assert_eq!(
            file_refusal(&large),
            Some(PanelReply::FileRefused(FileRefusal::TooLarge))
        );
        assert_eq!(
            file_refusal(&busy),
            Some(PanelReply::FileRefused(FileRefusal::Denied))
        );
        assert_eq!(file_refusal(&ClientError::Disconnected), None);
        let long = "x".repeat(GIT_DETAIL_CHARS * 2);
        assert_eq!(clean_detail(&long).chars().count(), GIT_DETAIL_CHARS + 1);
    }
}

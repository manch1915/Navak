//! Engine → client: pushed events and the envelope that tells them from responses.

use navak_core::event::AgentEvent;
use navak_core::mcp::{QueuedCall, ServerName, ServerState};
use navak_core::model::{
    InterruptState, Session, SessionId, SessionState, SessionSummary, Timestamp,
};
use navak_core::request::{PendingRequest, RequestClosed, RequestId};
use serde::{Deserialize, Serialize};

use super::outbox::OutboxEntry;
use super::reply::Response;
use super::reviews::{ReviewProgress, ReviewRun};
use super::schedule::{ScheduleRun, ScheduleTaskView};
use super::terminal::{TermCursor, TermModes, TermRow, TerminalId};

/// Data of [`Event::TerminalOutput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalOutput {
    /// The terminal.
    pub id: TerminalId,
    /// The session it belongs to.
    pub session_id: SessionId,
    /// Number of this change, one more than the previous one of the terminal. A gap means
    /// the connection missed changes: take `terminals.snapshot`.
    pub seq: u64,
    /// Screen width now.
    pub cols: u16,
    /// Screen height now.
    pub rows: u16,
    /// The rows that changed, whole; every row after a change of size.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<TermRow>,
    /// The cursor now.
    pub cursor: TermCursor,
    /// What the program asks of the terminal now.
    #[serde(default)]
    pub modes: TermModes,
    /// Scrollback lines kept above the screen now.
    pub history_len: u64,
    /// This connection missed changes (it read too slowly, or the change was too big for
    /// one event): `lines` is empty, take `terminals.snapshot` and apply the outputs after
    /// its `seq`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub resync: bool,
}

// `skip_serializing_if` passes a reference.
fn is_false(value: &bool) -> bool {
    !*value
}

/// Severity of an [`Event::EngineNotice`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeLevel {
    /// For information only.
    Info,
    /// Something degraded but keeps working.
    Warning,
    /// Something failed.
    Error,
    /// A level this build does not know, kept verbatim.
    #[serde(untagged)]
    Other(String),
}

/// The change to one queue entry at the instant the engine announced it (1.73).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueTransition {
    /// Queue entry in this session.
    pub id: navak_core::model::QueueItemId,
    /// Status at this transition.
    pub status: navak_core::model::QueueStatus,
    /// The following stream belongs to the turn that accepted this entry.
    #[serde(default, skip_serializing_if = "is_false")]
    pub answer_starts: bool,
    /// Known outcome of this entry when it became terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<navak_core::event::TurnOutcome>,
}

/// An event the engine pushes to subscribed clients. Events carry no id.
///
/// On the wire: `{"event":"session.state","data":{…}}`.
///
/// Forward compatibility: an event whose name this build does not know, or whose
/// data no longer matches, deserializes into [`Event::Unknown`] instead of failing,
/// so an older client can skip it and keep reading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data")]
pub enum Event {
    /// Something the agent of a session reported.
    #[serde(rename = "session.event")]
    SessionEvent {
        /// The session.
        session_id: SessionId,
        /// What the agent reported.
        event: AgentEvent,
        /// Number of the event in the session's live stream: one more than
        /// the previous event of the session sent by this engine run. Set by
        /// the [`crate::EventBus`] when it publishes. Added in protocol 1.5.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        /// When the engine received the event (Unix ms). Added in protocol 1.5.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<Timestamp>,
    },
    /// A session changed lifecycle state.
    #[serde(rename = "session.state")]
    SessionState {
        /// The session.
        session_id: SessionId,
        /// The new state.
        state: SessionState,
        /// Why the session failed, when `state` is `failed`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_error: Option<String>,
        /// What `last_error` is about, as a code; absent when it has none.
        /// Added in protocol 1.15.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<navak_core::model::FailureCode>,
    },
    /// A session appeared, created through Navak or found in history.
    #[serde(rename = "session.created")]
    SessionCreated {
        /// The new session.
        session: Box<Session>,
    },
    /// A session was deleted.
    #[serde(rename = "session.deleted")]
    SessionDeleted {
        /// The deleted session.
        session_id: SessionId,
    },
    /// The queue of a session changed; re-read it with `queue.list`.
    #[serde(rename = "queue.changed")]
    QueueChanged {
        /// Details of an individual change, absent for a queue-wide notification or before 1.73.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transition: Option<QueueTransition>,
        /// The session.
        session_id: SessionId,
    },
    /// An engine-wide message for the user.
    #[serde(rename = "engine.notice")]
    EngineNotice {
        /// The engine lost session events before broadcasting them (1.73).
        #[serde(default, skip_serializing_if = "is_false")]
        missed_session_events: bool,
        /// Severity.
        level: NoticeLevel,
        /// The message.
        message: String,
    },
    /// A session's title or agent session id changed; the full row as stored.
    /// Added in protocol 1.1.
    #[serde(rename = "session.updated")]
    SessionUpdated {
        /// The session after the change.
        session: Box<Session>,
        /// What its live process runs with when the event was sent; absent
        /// without a process. Added in protocol 1.14.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        live_settings: Option<super::composer::LiveSettings>,
    },
    /// A session's queue was paused or resumed, or it started or stopped
    /// waiting for a process slot; both flags as they are now. Added in
    /// protocol 1.2.
    #[serde(rename = "session.runtime")]
    SessionRuntime {
        /// The session.
        session_id: SessionId,
        /// Queued messages are held until the next send or `queue.resume`.
        queue_paused: bool,
        /// The session waits for a free process slot.
        waiting_for_slot: bool,
        /// Queued messages wait for the agent's subscription limits. Added in protocol
        /// 1.26; absent means false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        limit_paused: bool,
        /// The session's agent runs without the outbox check of its commands, as in
        /// `sessions.runtime`. Added in protocol 1.28; absent means false (and an engine
        /// before 1.28 never sends it: read `sessions.runtime` there).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        outbox_unguarded: bool,
        /// While `limit_paused`: whose limit holds the queue and when the hold ends by
        /// itself. Added in protocol 1.28.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_hold: Option<super::reply::LimitHold>,
    },
    /// An MCP server moved to a new lifecycle state. Added in protocol 1.3.
    #[serde(rename = "mcp.server.state")]
    McpServerState {
        /// The server.
        server: ServerName,
        /// Its new state.
        state: ServerState,
    },
    /// An MCP server's tool catalog was read or re-read. Added in protocol 1.3.
    #[serde(rename = "mcp.server.catalog")]
    McpServerCatalog {
        /// The server.
        server: ServerName,
        /// Tools it offers now.
        tool_count: u32,
    },
    /// The lease holder or the queue of a `serial` or `exclusive` MCP server
    /// changed. Added in protocol 1.3.
    #[serde(rename = "mcp.server.queue")]
    McpServerQueue {
        /// The server.
        server: ServerName,
        /// Client holding an `exclusive` server, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holder: Option<String>,
        /// Waiting requests, oldest first.
        #[serde(default)]
        queue: Vec<QueuedCall>,
    },
    /// `mcp.toml` was changed from a client, or reloaded or imported, and applied: what
    /// changed in the gateway and for which running sessions. Engine-wide. Added in
    /// protocol 1.37.
    #[serde(rename = "mcp.config.changed")]
    McpConfigChanged(Box<super::mcp::McpConfigApplied>),
    /// The servers of one running session changed, or a replacement of its process that was
    /// pending for them happened. Engine-wide, so only the owner's connections get it.
    /// Added in protocol 1.37.
    #[serde(rename = "mcp.session.view")]
    McpSessionView(super::mcp::McpSessionView),
    /// A session appeared in the list or its row changed: the whole row as
    /// stored. Only connections that called `summaries.subscribe` get it.
    /// Added in protocol 1.4, like the other `summary.*` events.
    #[serde(rename = "summary.changed")]
    SummaryChanged {
        /// Revision of the list after the change.
        revision: u64,
        /// The row.
        summary: Box<SessionSummary>,
    },
    /// A session left the list because it was deleted.
    #[serde(rename = "summary.removed")]
    SummaryRemoved {
        /// Revision of the list after the change.
        revision: u64,
        /// The session that is gone.
        session_id: SessionId,
    },
    /// Many rows may have changed (the agents' history was re-read, or the
    /// engine fell behind): read the list again.
    #[serde(rename = "summary.reset")]
    SummaryReset {
        /// Revision of the list now.
        revision: u64,
    },
    /// The slash commands or skills of a session changed (its agent reported
    /// a different set); read them again with `commands.list`. Added in
    /// protocol 1.6.
    #[serde(rename = "session.commands")]
    SessionCommands {
        /// The session.
        session_id: SessionId,
    },
    /// A stop request of `sessions.interrupt` was written to the agent
    /// (`requested`), its turn ended (`confirmed`), or the turn did not end
    /// within 10 s (`timed_out`; it may still). Added in protocol 1.7.
    #[serde(rename = "session.interrupt")]
    SessionInterrupt {
        /// The session.
        session_id: SessionId,
        /// How far the stop got.
        state: InterruptState,
    },
    /// An agent asks the user something; its turn waits for
    /// `requests.answer`. Added in protocol 1.8.
    #[serde(rename = "request.opened")]
    RequestOpened {
        /// The request.
        request: Box<PendingRequest>,
    },
    /// A request stopped waiting, answered or not. Added in protocol 1.8.
    #[serde(rename = "request.closed")]
    RequestClosed {
        /// The session.
        session_id: SessionId,
        /// The request.
        request_id: RequestId,
        /// Why.
        reason: RequestClosed,
    },
    /// The agent of a session suggests what the user might send next; sent
    /// after a turn ends, only when the engine runs with suggestions on
    /// (`[claude] prompt_suggestions`). Not a feed item and not kept for
    /// catch-up: a client that was not connected misses it. The suggestion
    /// is stale once the session starts another turn; one that arrives after
    /// the next message was sent is not passed on. Added in protocol 1.9.
    #[serde(rename = "session.prompt_suggestion")]
    SessionPromptSuggestion {
        /// The session.
        session_id: SessionId,
        /// The suggested message, at most 2 KiB.
        text: String,
        /// The `id` of the `turn_completed` the suggestion follows, when the
        /// agent gave the turn one: a client keeps the suggestion only while
        /// that is the session's latest turn. Added in protocol 1.11.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    /// Entries of a watched directory changed. Sent only to the connection
    /// that called `files.watch` for it. Added in protocol 1.18.
    #[serde(rename = "files.changed")]
    FilesChanged {
        /// The session whose folder holds the directory.
        session_id: SessionId,
        /// The watched directory, as given to `files.watch`.
        path: String,
        /// Names of the entries created, changed, removed or renamed, sorted;
        /// empty with `rescan`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        names: Vec<String>,
        /// Read the directory again with `files.list`: too many changes to
        /// name, events were lost, or the directory itself went away.
        #[serde(default)]
        rescan: bool,
    },
    /// The screen of a terminal changed: the rows that changed since the previous
    /// output, whole. Sent only to connections subscribed to the terminal, at most
    /// once a frame. Added in protocol 1.19.
    #[serde(rename = "terminal.output")]
    TerminalOutput(Box<TerminalOutput>),
    /// The shell of a terminal exited or was killed; always the terminal's last
    /// event. Sent only to connections subscribed to it. Added in protocol 1.19.
    #[serde(rename = "terminal.exited")]
    TerminalExited {
        /// The terminal.
        id: TerminalId,
        /// The session it belongs to.
        session_id: SessionId,
        /// The shell's exit code.
        code: u32,
    },
    /// A review of a session's diff moved to its next step. Sent like the session's
    /// other events. Added in protocol 1.20.
    #[serde(rename = "review.progress")]
    ReviewProgress(ReviewProgress),
    /// A review ended: done, partial, failed or cancelled; read the report with
    /// `reviews.get`. Added in protocol 1.20.
    #[serde(rename = "review.done")]
    ReviewDone {
        /// The run as it ended.
        run: Box<ReviewRun>,
    },
    /// The engine put an action in the outbox; it waits for a decision. Sent like the
    /// session's other events. Added in protocol 1.21.
    #[serde(rename = "outbox.added")]
    OutboxAdded {
        /// The entry, whole.
        entry: Box<OutboxEntry>,
    },
    /// An entry of the outbox changed: decided, edited, being sent, sent, failed or
    /// expired. Sent like the session's other events. Added in protocol 1.21.
    #[serde(rename = "outbox.changed")]
    OutboxChanged {
        /// The entry after the change, whole.
        entry: Box<OutboxEntry>,
    },
    /// A scheduled task was created, changed, switched on or off, or deleted. Engine-wide.
    /// Added in protocol 1.24.
    #[serde(rename = "schedule.changed")]
    ScheduleChanged {
        /// The task.
        task_id: i64,
        /// The task after the change, whole; absent when it was deleted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<Box<ScheduleTaskView>>,
    },
    /// A run of a scheduled task was recorded or changed: started, skipped, overlapped,
    /// done, failed or stopped. Engine-wide. Added in protocol 1.24.
    #[serde(rename = "schedule.run")]
    ScheduleRun {
        /// The run as it is now.
        run: Box<ScheduleRun>,
        /// The task's next start time now (Unix ms), as `schedule.list` would give it;
        /// absent when there is none (switched off, no schedule) or the task is gone.
        /// Added in protocol 1.28.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_run_at: Option<Timestamp>,
    },
    /// What the engine knows about an agent's limits changed: new data, a
    /// threshold crossed, a pause set or lifted. Engine-wide. Added in protocol 1.26.
    #[serde(rename = "limits.changed")]
    LimitsChanged {
        /// The agent's limits as they are now.
        limits: Box<super::limits::AgentLimits>,
    },
    /// The tool rules changed: saved, deleted, or remembered from a request card. Read
    /// them again with `rules.list`. Engine-wide. Added in protocol 1.27.
    #[serde(rename = "rules.changed")]
    RulesChanged {
        /// The ids of the rules saved or deleted.
        #[serde(default)]
        ids: Vec<String>,
    },
    /// A provider was added or changed, or its state changed (signed in, out of a limit,
    /// unreachable). Engine-wide; never carries a key. Added in protocol 1.33.
    #[serde(rename = "providers.changed")]
    ProvidersChanged {
        /// The provider as it is now.
        provider: Box<super::providers::ProviderInfo>,
    },
    /// A custom provider was deleted. Engine-wide. Added in protocol 1.33.
    #[serde(rename = "providers.removed")]
    ProvidersRemoved {
        /// The provider.
        id: navak_core::provider::ProviderId,
    },
    /// What the window needs to mask the secret values the engine knows, without the
    /// values: their keyed fingerprints and whether the feed is masked by the rules too.
    /// Sent only to connections of the owner subscribed with `engine.subscribe`: the
    /// newest one at once when they subscribe, and again whenever the engine learns a
    /// value. Never to an agent's connection. Added in protocol 1.36.
    #[serde(rename = "secrets.fingerprints")]
    SecretsFingerprints(Box<super::secrets::KnownFingerprints>),
    /// A reply to a client was started or moved on a step. Engine-wide, so only the
    /// owner's connections get it. Added in protocol 1.38.
    #[serde(rename = "reply.changed")]
    ReplyChanged(Box<super::answers::ReplyView>),
    /// A snapshot of the engine's processes for a connection that called `resources.subscribe`,
    /// sent to that connection alone; a slow connection misses one and gets the next.
    /// Added in protocol 1.40.
    #[serde(rename = "resources.update")]
    ResourcesUpdate(Box<crate::ResourceSnapshot>),
    /// A compatibility check of the agent CLI ended. Engine-wide, so only the owner's
    /// connections get it. Added in protocol 1.40.
    #[serde(rename = "compat.checked")]
    CompatChecked(Box<super::tails::CompatStatus>),
    /// An event this build does not understand. Skip it.
    #[serde(untagged)]
    Unknown(UnknownEvent),
}

/// The raw form of an event this build does not understand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnknownEvent {
    /// The event name as sent.
    pub event: String,
    /// The event data as sent.
    #[serde(default)]
    pub data: serde_json::Value,
}

impl Event {
    /// The wire name of the event.
    pub fn name(&self) -> &str {
        match self {
            Self::SessionEvent { .. } => "session.event",
            Self::SessionState { .. } => "session.state",
            Self::SessionCreated { .. } => "session.created",
            Self::SessionDeleted { .. } => "session.deleted",
            Self::SessionUpdated { .. } => "session.updated",
            Self::QueueChanged { .. } => "queue.changed",
            Self::EngineNotice { .. } => "engine.notice",
            Self::SessionRuntime { .. } => "session.runtime",
            Self::McpServerState { .. } => "mcp.server.state",
            Self::McpServerCatalog { .. } => "mcp.server.catalog",
            Self::McpServerQueue { .. } => "mcp.server.queue",
            Self::SummaryChanged { .. } => "summary.changed",
            Self::SummaryRemoved { .. } => "summary.removed",
            Self::SummaryReset { .. } => "summary.reset",
            Self::SessionCommands { .. } => "session.commands",
            Self::SessionInterrupt { .. } => "session.interrupt",
            Self::RequestOpened { .. } => "request.opened",
            Self::RequestClosed { .. } => "request.closed",
            Self::SessionPromptSuggestion { .. } => "session.prompt_suggestion",
            Self::FilesChanged { .. } => "files.changed",
            Self::TerminalOutput(_) => "terminal.output",
            Self::TerminalExited { .. } => "terminal.exited",
            Self::ReviewProgress(_) => "review.progress",
            Self::ReviewDone { .. } => "review.done",
            Self::OutboxAdded { .. } => "outbox.added",
            Self::OutboxChanged { .. } => "outbox.changed",
            Self::ScheduleChanged { .. } => "schedule.changed",
            Self::ScheduleRun { .. } => "schedule.run",
            Self::LimitsChanged { .. } => "limits.changed",
            Self::RulesChanged { .. } => "rules.changed",
            Self::ProvidersChanged { .. } => "providers.changed",
            Self::ProvidersRemoved { .. } => "providers.removed",
            Self::SecretsFingerprints(_) => "secrets.fingerprints",
            Self::McpConfigChanged(_) => "mcp.config.changed",
            Self::McpSessionView(_) => "mcp.session.view",
            Self::ReplyChanged(_) => "reply.changed",
            Self::ResourcesUpdate(_) => "resources.update",
            Self::CompatChecked(_) => "compat.checked",
            Self::Unknown(raw) => &raw.event,
        }
    }

    /// Whether the event is a change of the session list, which only
    /// `summaries.subscribe` delivers.
    pub fn is_summary(&self) -> bool {
        matches!(
            self,
            Self::SummaryChanged { .. } | Self::SummaryRemoved { .. } | Self::SummaryReset { .. }
        )
    }

    /// Whether `engine.subscribe` (protocol 1.28) delivers the event: the engine-wide
    /// events, and the outbox's, which a panel of every session's outward actions needs
    /// whichever session put them there. Changes of the session list and the events sent
    /// to one connection alone are not among them.
    pub fn is_engine_wide(&self) -> bool {
        matches!(
            self,
            Self::EngineNotice { .. }
                | Self::McpServerState { .. }
                | Self::McpServerCatalog { .. }
                | Self::McpServerQueue { .. }
                | Self::McpConfigChanged(_)
                | Self::McpSessionView(_)
                | Self::ReplyChanged(_)
                | Self::CompatChecked(_)
                | Self::OutboxAdded { .. }
                | Self::OutboxChanged { .. }
                | Self::ScheduleChanged { .. }
                | Self::ScheduleRun { .. }
                | Self::LimitsChanged { .. }
                | Self::RulesChanged { .. }
                | Self::ProvidersChanged { .. }
                | Self::ProvidersRemoved { .. }
        )
    }

    /// Whether the event is engine state kept by the bus and sent only to the owner's
    /// connections subscribed with `engine.subscribe`: at once when they subscribe, then
    /// on every change (see [`crate::EventBus::publish`]). Not among
    /// [`Self::is_engine_wide`]: a subscription to sessions alone does not bring it.
    pub fn is_engine_state(&self) -> bool {
        matches!(self, Self::SecretsFingerprints(_))
    }

    /// The session this event is about, or `None` for engine-wide events and
    /// changes of the session list.
    ///
    /// Session subscriptions filter on this value.
    pub fn session_id(&self) -> Option<&SessionId> {
        match self {
            Self::SessionEvent { session_id, .. }
            | Self::SessionState { session_id, .. }
            | Self::SessionDeleted { session_id }
            | Self::QueueChanged { session_id, .. }
            | Self::SessionRuntime { session_id, .. }
            | Self::SessionCommands { session_id }
            | Self::SessionInterrupt { session_id, .. }
            | Self::RequestClosed { session_id, .. }
            | Self::SessionPromptSuggestion { session_id, .. } => Some(session_id),
            Self::RequestOpened { request } => Some(&request.session_id),
            Self::ReviewProgress(progress) => Some(&progress.session_id),
            Self::ReviewDone { run } => Some(&run.session_id),
            Self::OutboxAdded { entry } | Self::OutboxChanged { entry } => Some(&entry.session_id),
            Self::SessionCreated { session } | Self::SessionUpdated { session, .. } => {
                Some(&session.id)
            }
            Self::EngineNotice { .. }
            | Self::McpServerState { .. }
            | Self::McpServerCatalog { .. }
            | Self::McpServerQueue { .. }
            // About a session, but engine-wide: an agent's connection never gets it.
            | Self::McpConfigChanged(_)
            | Self::McpSessionView(_)
            | Self::ReplyChanged(_)
            | Self::CompatChecked(_)
            | Self::SummaryChanged { .. }
            | Self::SummaryRemoved { .. }
            | Self::SummaryReset { .. }
            | Self::ScheduleChanged { .. }
            | Self::ScheduleRun { .. }
            | Self::LimitsChanged { .. }
            | Self::RulesChanged { .. }
            | Self::ProvidersChanged { .. }
            | Self::ProvidersRemoved { .. }
            | Self::SecretsFingerprints(_)
            | Self::Unknown(_) => None,
            // Sent only to the connection that watches the directory, never through
            // session subscriptions.
            Self::FilesChanged { .. }
            | Self::TerminalOutput(_)
            | Self::TerminalExited { .. }
            | Self::ResourcesUpdate(_) => {
                None
            }
        }
    }
}

/// Anything the engine writes to a client: a response or an event.
#[derive(Debug, Clone, PartialEq)]
// `allow`, not `expect`: whether the lint fires depends on features other
// crates of a build turn on (the size of `serde_json::Value`).
#[allow(
    clippy::large_enum_variant,
    reason = "one message lives at a time, while its frame is read; boxing the event would add an allocation to every event"
)]
pub enum ServerMessage {
    /// The answer to a request.
    Response(Response),
    /// A pushed event.
    Event(Event),
}

impl ServerMessage {
    /// Parse one line from the engine.
    ///
    /// A line with an `event` key is an event; anything else must be a response.
    pub fn from_json(line: &[u8]) -> Result<Self, serde_json::Error> {
        let value: serde_json::Value = serde_json::from_slice(line)?;
        if value.get("event").is_some() {
            serde_json::from_value(value).map(Self::Event)
        } else {
            serde_json::from_value(value).map(Self::Response)
        }
    }
}

//! Client side: connect to the engine, call methods, receive events.

use std::collections::HashMap;
use std::io;
use std::os::windows::io::{AsHandle, BorrowedHandle};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use navak_core::mcp::{CallRecord, ServerName};
use navak_core::model::{
    AgentKind, Attachment, DeliveryMode, KillOutcome, NewSession, Project, QueueItem, QueueItemId,
    Session, SessionId, SessionSettings,
};
use navak_win::pipe_owner::Sid;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::NamedPipeClient;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::framing::{
    DEFAULT_MAX_FRAME_BYTES, FrameError, encode_frame, read_frame, release_long_frame,
};
use crate::protocol::call::Request;
use crate::protocol::call::{
    ArchiveSession, Call, EditQueueItem, Hello, ListSessions, ListSummaries, MoveQueueItem,
    PinSession, QueueItemRef, QueueRef, RenameSession, SendMessage, SessionRef, Subscription,
};
use crate::protocol::composer::{
    AgentInfo, AttachmentRef, CommandList, CommandsQuery, ConfigureSession, Configured,
    InterruptSession, ModeList, ModelList, ModelsQuery, ModesQuery, PutAttachment,
};
use crate::protocol::error::{ErrorCode, RpcError};
use crate::protocol::event::{Event, ServerMessage};
use crate::protocol::feed::{
    ImageData, ImageFile, ImageQuery, ResumeEvents, Resumed, StreamPosition, ToolOutput,
    ToolOutputQuery, TranscriptPage, TranscriptQuery,
};
use crate::protocol::mcp::{
    McpCalls, McpImport, McpImportSummary, McpProfiles, McpRelease, McpReloadSummary,
    McpSecretList, McpSecretName, McpSecretSet, McpServerRef, McpStatus, SecretValue,
};
use crate::protocol::reply::{
    EngineStatus, Outcome, RescanSummary, ResourceSnapshot, SentItem, SessionPage, SessionRuntime,
    SummaryPage, Welcome,
};
use crate::version::PROTOCOL_VERSION;

/// The protocol minor version that added attachments to `sessions.send`.
const ATTACHMENTS_SINCE_MINOR: u32 = 6;

/// The protocol minor version that added `queue.steer`, `sessions.configure`,
/// `models.list` and `resume_queue`.
const STEER_SINCE_MINOR: u32 = 7;

/// First minor version with `requests.list` and `requests.answer`.
const REQUESTS_SINCE_MINOR: u32 = 8;

/// First minor version that answers `sessions.image` with a file.
const IMAGE_FILE_SINCE_MINOR: u32 = 10;

/// First minor version with `sessions.kill`.
const KILL_SINCE_MINOR: u32 = 11;

/// First minor version that writes `mcp.toml` (`mcp.config`, `mcp.server.*`, `mcp.profile.*`,
/// `mcp.session.profile`, `mcp.sessions`).
const MCP_EDIT_SINCE_MINOR: u32 = 37;

/// First minor version with `resources.kill` and `replies.*`.
const REPLIES_SINCE_MINOR: u32 = 38;

/// First minor version with `resources.subscribe`, `compat.*`, `gh.*` and
/// `codex.config.write`.
const TAILS_SINCE_MINOR: u32 = 40;

/// First minor version that recognizes a repeated `sessions.send`.
const SEND_ONCE_SINCE_MINOR: u32 = 12;

/// First minor version with `requests.input`.
const REQUEST_INPUT_SINCE_MINOR: u32 = 13;

/// First minor version that filters `queue.list` and says when it cut it.
const QUEUE_VIEW_SINCE_MINOR: u32 = 13;

/// First minor version with `engine.prepare_update` and the live settings of
/// a session.
const PREPARE_UPDATE_SINCE_MINOR: u32 = 14;

/// First minor version with `modes.list`.
const MODES_SINCE_MINOR: u32 = 15;

/// First minor version with worktrees, the `git.*` methods and comments on
/// lines in `sessions.send`.
const GIT_SINCE_MINOR: u32 = 17;

/// First minor version with the `files.*` methods and `sessions.handoff`.
const FILES_SINCE_MINOR: u32 = 18;

/// First minor version with the `terminals.*` methods.
const TERMINALS_SINCE_MINOR: u32 = 19;

/// First minor version with the `reviews.*` methods.
const REVIEWS_SINCE_MINOR: u32 = 20;

/// First minor version with the `outbox.*` methods.
const OUTBOX_SINCE_MINOR: u32 = 21;
/// First minor version whose `outbox.decide` checks `expected_revision`.
const OUTBOX_REVISION_SINCE_MINOR: u32 = 22;
/// First minor version with `hook.check`.
const HOOK_SINCE_MINOR: u32 = 23;
/// First minor version with the `schedule.*` methods.
const SCHEDULE_SINCE_MINOR: u32 = 24;
/// First minor version with the `search.*` methods.
const SEARCH_SINCE_MINOR: u32 = 25;
/// First minor version with `limits.get`.
const LIMITS_SINCE_MINOR: u32 = 26;
/// First minor version with the `rules.*` methods and `remember` on `requests.answer`.
const RULES_SINCE_MINOR: u32 = 27;
/// First minor version with `engine.subscribe`, `outbox.retry`, the `agent_session_id`
/// filter of `sessions.list`, and the details of `session.runtime`, schedule runs and
/// search hits that come with them.
const ENGINE_EVENTS_SINCE_MINOR: u32 = 28;
/// First minor version with model providers: the `providers.*` methods,
/// `sessions.set_provider`, and `provider` on sessions, tasks, handoffs, reviews and
/// model lists. An older engine ignores a provider it is sent and would run the work on
/// the user's own sign-in, so every call that names one checks this first.
const PROVIDERS_SINCE_MINOR: u32 = 33;
/// First minor version with the `skills.*` methods.
const SKILLS_SINCE_MINOR: u32 = 34;
/// How long a catalog search, a skill download or an install may take: the engine gives
/// a download two minutes.
const SKILLS_NET_TIMEOUT: Duration = Duration::from_secs(150);
/// First minor version with the `notes.*` methods.
const NOTES_SINCE_MINOR: u32 = 35;
/// First minor version with the `instructions.*` methods.
const INSTRUCTIONS_SINCE_MINOR: u32 = 39;
/// First minor version with `agents.acp_check` and `agents.acp_add`.
const ACP_AGENTS_SINCE_MINOR: u32 = 41;
/// First minor version with `agents.acp_remove`.
const ACP_REMOVE_SINCE_MINOR: u32 = 42;
/// First minor version with `mcp.import` of Claude Code's servers (`claude_code`).
const MCP_IMPORT_CLAUDE_SINCE_MINOR: u32 = 43;
/// How long checking an ACP agent may take: the engine gives its start a minute.
const ACP_CHECK_TIMEOUT: Duration = Duration::from_secs(90);

const DICTATION_START_TIMEOUT: Duration = Duration::from_secs(90);
const DICTATION_FINISH_TIMEOUT: Duration = Duration::from_secs(180);
const DICTATION_CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a git call may take: the engine gives git itself two minutes.
const GIT_TIMEOUT: Duration = Duration::from_secs(150);

/// What `engine.prepare_update` may take beyond the turn wait: every
/// session's process gets 10 s to exit plus a margin, then the last writes.
const PREPARE_UPDATE_MARGIN: Duration = Duration::from_secs(60);

/// How long `mcp.restart` may take: a server's start is allowed three minutes
/// by default (`npx` with a cold cache).
pub const MCP_RESTART_TIMEOUT: Duration = Duration::from_secs(200);

const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PIPE_BUSY: i32 = 231;

/// Settings of a client. Start from [`ClientConfig::new`] and adjust fields.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Full pipe name, `\\.\pipe\…`. Defaults to [`crate::pipe_name`].
    pub pipe_name: String,
    /// Client name sent in `hello`, e.g. `navak-cli`.
    pub client_name: String,
    /// Client version sent in `hello`.
    pub client_version: String,
    /// Time to open the pipe and finish the handshake.
    pub connect_timeout: Duration,
    /// Default time a call may take before [`ClientError::Timeout`].
    pub call_timeout: Duration,
    /// Longest accepted line from the engine.
    pub max_frame_bytes: usize,
    /// Events buffered between the connection and [`EventStream`].
    pub event_buffer: usize,
}

impl ClientConfig {
    /// Defaults with the per-user pipe name (or `NAVAK_PIPE`).
    pub fn new(client_name: impl Into<String>, client_version: impl Into<String>) -> Self {
        Self {
            pipe_name: crate::pipe::pipe_name(),
            client_name: client_name.into(),
            client_version: client_version.into(),
            connect_timeout: Duration::from_secs(5),
            call_timeout: Duration::from_secs(30),
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            event_buffer: 1024,
        }
    }
}

/// Why a connection or a call failed.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Nobody listens on the pipe: the engine is not started.
    #[error("the Navak engine is not running (pipe {pipe} does not exist)")]
    EngineNotRunning {
        /// The pipe name.
        pipe: String,
    },
    /// The engine exists but did not accept the connection in time.
    #[error("the Navak engine on {pipe} is busy and did not accept the connection in time")]
    Busy {
        /// The pipe name.
        pipe: String,
    },
    /// Opening the pipe failed for another reason.
    #[error("cannot connect to the Navak engine on {pipe}: {source}")]
    Connect {
        /// The pipe name.
        pipe: String,
        /// The operating-system error.
        source: io::Error,
    },
    /// The pipe was made by another Windows user, not by this user's engine. The connection
    /// was closed before anything was sent.
    #[error(
        "the pipe {pipe} belongs to another Windows user ({owner}), not to your Navak engine; nothing was sent"
    )]
    ForeignServer {
        /// The pipe name.
        pipe: String,
        /// The SID of the pipe's owner.
        owner: String,
    },
    /// Which user owns the pipe could not be found out, so the connection was closed
    /// before anything was sent.
    #[error("cannot tell which user owns the pipe {pipe}, so nothing was sent: {source}")]
    ServerUnverified {
        /// The pipe name.
        pipe: String,
        /// The failed lookup.
        source: navak_win::Error,
    },
    /// The engine speaks an incompatible protocol version.
    #[error("the Navak engine rejected this client: {message}")]
    UnsupportedVersion {
        /// The engine's explanation.
        message: String,
    },
    /// The engine answered with an error.
    #[error("engine error: {0}")]
    Rpc(#[from] RpcError),
    /// No answer in time. The call may still complete in the engine.
    #[error("`{method}` got no answer within {timeout:?}")]
    Timeout {
        /// The method called.
        method: &'static str,
        /// The time waited.
        timeout: Duration,
    },
    /// The connection to the engine is closed.
    #[error("the connection to the Navak engine is closed")]
    Disconnected,
    /// The request could not be framed, e.g. it is larger than the limit.
    #[error(transparent)]
    Frame(#[from] FrameError),
    /// The result did not have the expected shape.
    #[error("unexpected result for `{method}`: {source}")]
    Decode {
        /// The method called.
        method: &'static str,
        /// The decoding error.
        source: serde_json::Error,
    },
}

#[derive(Default)]
struct State {
    pending: HashMap<u64, oneshot::Sender<Outcome>>,
    events: Option<mpsc::Sender<(Event, usize)>>,
    closed: bool,
}

struct Shared {
    state: Mutex<State>,
    outgoing: mpsc::Sender<Vec<u8>>,
    next_id: AtomicU64,
    max_frame_bytes: usize,
}

impl Shared {
    // Never held across an await; a poisoned lock still holds consistent data.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.pending.clear();
        state.events = None;
    }

    async fn call_value(
        &self,
        call: Call,
        timeout: Duration,
    ) -> Result<serde_json::Value, ClientError> {
        let method = call.method();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let line = encode_frame(&Request { id, call }, self.max_frame_bytes)?;
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.lock();
            if state.closed {
                return Err(ClientError::Disconnected);
            }
            state.pending.insert(id, tx);
        }
        let exchange = async {
            self.outgoing
                .send(line)
                .await
                .map_err(|_| ClientError::Disconnected)?;
            rx.await.map_err(|_| ClientError::Disconnected)
        };
        let outcome = match tokio::time::timeout(timeout, exchange).await {
            Ok(outcome) => outcome,
            Err(_) => Err(ClientError::Timeout { method, timeout }),
        };
        if outcome.is_err() {
            self.lock().pending.remove(&id);
        }
        match outcome? {
            Outcome::Result(value) => Ok(value),
            Outcome::Error(err) => Err(ClientError::Rpc(err)),
        }
    }
}

/// A connection to the engine. Calls may be made concurrently from many tasks
/// through `&Client`; share it with an `Arc`.
pub struct Client {
    shared: Arc<Shared>,
    welcome: Welcome,
    call_timeout: Duration,
    event_buffer: usize,
    tasks: [JoinHandle<()>; 2],
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("welcome", &self.welcome)
            .finish_non_exhaustive()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.disconnect();
    }
}

// If a caller abandons the exchange while a microphone operation is outstanding,
// losing this exact transport also revokes the take on the engine.
struct DictationGuard<'a> {
    client: &'a Client,
    confirmed: bool,
}

impl Drop for DictationGuard<'_> {
    fn drop(&mut self) {
        if !self.confirmed {
            self.client.disconnect();
        }
    }
}

/// Events pushed by the engine, in arrival order.
#[derive(Debug)]
pub struct EventStream {
    rx: mpsc::Receiver<(Event, usize)>,
}

impl EventStream {
    /// The next event, or `None` once the connection is closed or another
    /// stream replaced this one.
    pub async fn next(&mut self) -> Option<Event> {
        self.next_with_frame_size().await.map(|(event, _)| event)
    }

    /// The next event and its wire size, for consumers that retain a bounded
    /// backlog while an RPC response is outstanding on this connection.
    pub async fn next_with_frame_size(&mut self) -> Option<(Event, usize)> {
        self.rx.recv().await
    }

    /// A stream that is already closed: `next` returns `None`. For callers
    /// and tests that need a stream before they have a connection.
    pub fn detached() -> Self {
        let (_tx, rx) = mpsc::channel(1);
        Self { rx }
    }
}

impl Client {
    fn disconnect(&self) {
        self.shared.close();
        for task in &self.tasks {
            task.abort();
        }
    }

    /// Connect with defaults: the per-user pipe (or `NAVAK_PIPE`).
    pub async fn connect(
        client_name: impl Into<String>,
        client_version: impl Into<String>,
    ) -> Result<Self, ClientError> {
        Self::connect_with(ClientConfig::new(client_name, client_version)).await
    }

    /// Open the pipe and perform the handshake.
    pub async fn connect_with(config: ClientConfig) -> Result<Self, ClientError> {
        let pipe = open_pipe(&config.pipe_name, config.connect_timeout).await?;
        Self::handshake(config, pipe).await
    }

    /// Connect only to the live engine executable beside this process.
    pub async fn connect_installed(config: ClientConfig) -> Result<Self, ClientError> {
        use navak_win::pipe_peer::{InstallDirs, PeerProcess};
        let before = std::time::SystemTime::now();
        let pipe = open_pipe(&config.pipe_name, config.connect_timeout).await?;
        let untrusted = || ClientError::Connect {
            pipe: config.pipe_name.clone(),
            source: io::Error::new(io::ErrorKind::PermissionDenied, "unverified engine process"),
        };
        let pid = navak_win::pipe_owner::pipe_server_process_id(pipe.as_handle())
            .map_err(|_| untrusted())?;
        let process = PeerProcess::open(pid).map_err(|_| untrusted())?;
        let peer_user = navak_win::pipe_owner::process_handle_user(process.as_handle())
            .map_err(|_| untrusted())?;
        if !navak_win::pipe_owner::is_owned_by_current_user(&peer_user).map_err(|_| untrusted())?
            || !process.created_at().is_ok_and(|t| t <= before)
            || !process.image_path().is_ok_and(|path| {
                InstallDirs::of_current_exe().direct_program(&path, "navak-engine.exe")
            })
        {
            return Err(untrusted());
        }
        let client = Self::handshake(config, pipe).await?;
        if client.welcome.pid != pid || !process.is_running().unwrap_or(false) {
            return Err(ClientError::Disconnected);
        }
        Ok(client)
    }

    async fn handshake(config: ClientConfig, pipe: NamedPipeClient) -> Result<Self, ClientError> {
        let (read_half, write_half) = tokio::io::split(pipe);
        let (outgoing, outgoing_rx) = mpsc::channel(64);
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            outgoing,
            next_id: AtomicU64::new(1),
            max_frame_bytes: config.max_frame_bytes,
        });
        let writer = tokio::spawn(write_loop(write_half, outgoing_rx));
        let reader = tokio::spawn(read_loop(read_half, Arc::clone(&shared)));
        let mut client = Self {
            shared,
            welcome: Welcome {
                protocol_version: PROTOCOL_VERSION,
                engine_version: String::new(),
                pid: 0,
            },
            call_timeout: config.call_timeout,
            event_buffer: config.event_buffer.max(1),
            tasks: [writer, reader],
        };
        let hello = Call::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: config.client_name,
            client_version: config.client_version,
        });
        client.welcome = match client
            .call_with_timeout(hello, config.connect_timeout)
            .await
        {
            Ok(welcome) => welcome,
            Err(ClientError::Rpc(err)) if err.code == ErrorCode::UnsupportedVersion => {
                return Err(ClientError::UnsupportedVersion {
                    message: err.message,
                });
            }
            Err(err) => return Err(err),
        };
        Ok(client)
    }

    /// Latch a protective stop for all native hosts.
    pub async fn browser_stop(&self) -> Result<crate::BrowserStopStatus, ClientError> {
        self.require_minor(71, "browser.stop")?;
        self.call(Call::BrowserStop).await
    }

    /// Read the browser latch and live counts.
    pub async fn browser_status(&self) -> Result<crate::BrowserStopStatus, ClientError> {
        self.require_minor(71, "browser.status")?;
        self.call(Call::BrowserStatus).await
    }

    /// Exchange protective state on an authenticated native connection.
    pub async fn browser_host_state(
        &self,
        state: crate::HostStopState,
    ) -> Result<crate::HostStopPoll, ClientError> {
        self.require_minor(71, "browser.host_state")?;
        self.call(Call::BrowserHostState(
            state.for_minor(self.welcome.protocol_version.minor),
        ))
        .await
    }

    /// Report this native port's protective state and its popup's exact confirmation.
    ///
    /// # Errors
    /// Returns a version, authorization, or transport error.
    pub async fn browser_host_sync(
        &self,
        report: crate::BrowserHostSync,
    ) -> Result<crate::BrowserHostSyncReply, ClientError> {
        let minor = if report.recovery.is_some() {
            crate::BROWSER_RESUME_MINOR
        } else if report.tabs_capable || report.tab_event.is_some() {
            crate::BROWSER_TABS_MINOR
        } else {
            crate::BROWSER_PAIR_MINOR
        };
        self.require_minor(minor, "browser.host_sync")?;
        self.call(Call::BrowserHostSync(report)).await
    }

    /// Inspect or decide a browser pairing from the local desktop.
    ///
    /// # Errors
    /// Returns a version, authorization, expiry, or transport error.
    pub async fn browser_pair(
        &self,
        request: crate::BrowserPairRequest,
    ) -> Result<crate::BrowserPairPorts, ClientError> {
        let minor = if matches!(&request, crate::BrowserPairRequest::Resume { .. }) {
            crate::BROWSER_RESUME_MINOR
        } else {
            crate::BROWSER_PAIR_MINOR
        };
        self.require_minor(minor, "browser.pair")?;
        self.call(Call::BrowserPair(request)).await
    }

    /// What the engine said in the handshake.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Whether the connection is still open.
    pub fn is_connected(&self) -> bool {
        !self.shared.lock().closed
    }

    /// Receive pushed events. Only events the connection subscribed to arrive
    /// (see [`Client::subscribe`]). Calling this again replaces the previous
    /// stream. Events that arrive while no stream exists are discarded.
    ///
    /// Consume the stream promptly: when it is full the connection stops
    /// reading, and the engine disconnects clients that fall behind.
    pub fn events(&self) -> EventStream {
        let (tx, rx) = mpsc::channel(self.event_buffer);
        let mut state = self.shared.lock();
        if !state.closed {
            state.events = Some(tx);
        }
        EventStream { rx }
    }

    /// Call any method with the default timeout and decode its result.
    pub async fn call<T: DeserializeOwned>(&self, call: Call) -> Result<T, ClientError> {
        self.call_with_timeout(call, self.call_timeout).await
    }

    /// Call any method with an explicit timeout and decode its result.
    pub async fn call_with_timeout<T: DeserializeOwned>(
        &self,
        call: Call,
        timeout: Duration,
    ) -> Result<T, ClientError> {
        let method = call.method();
        let value = self.shared.call_value(call, timeout).await?;
        serde_json::from_value(value).map_err(|source| ClientError::Decode { method, source })
    }

    /// `engine.status`.
    pub async fn status(&self) -> Result<EngineStatus, ClientError> {
        self.call(Call::EngineStatus).await
    }

    /// `engine.shutdown`.
    pub async fn shutdown_engine(&self) -> Result<(), ClientError> {
        self.call(Call::EngineShutdown).await
    }

    /// `engine.prepare_update`: the engine stops starting turns, lets a
    /// running one finish within `turn_wait` (absent: its default, 10 s),
    /// puts every session to sleep and saves, answers, then exits. A second
    /// call while it prepares gets the same answer.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when the
    /// engine is older than 1.14; `bad_request` for a wait over
    /// [`crate::MAX_TURN_WAIT_MS`].
    pub async fn prepare_update(
        &self,
        turn_wait: Option<Duration>,
    ) -> Result<crate::UpdateReady, ClientError> {
        self.require_minor(PREPARE_UPDATE_SINCE_MINOR, "engine.prepare_update")?;
        let turn_wait_ms =
            turn_wait.map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX));
        let wait = turn_wait.unwrap_or(Duration::from_secs(10));
        self.call_with_timeout(
            Call::EnginePrepareUpdate(crate::PrepareUpdate { turn_wait_ms }),
            wait.saturating_add(PREPARE_UPDATE_MARGIN),
        )
        .await
    }

    /// `projects.list`.
    pub async fn projects(&self) -> Result<Vec<Project>, ClientError> {
        self.call(Call::ProjectsList).await
    }

    /// `sessions.list`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] when `agent_session_id` is set and the engine is
    /// older than 1.28: such an engine would ignore the filter and list every session.
    pub async fn list_sessions(&self, filter: ListSessions) -> Result<SessionPage, ClientError> {
        if filter.agent_session_id.is_some() {
            self.require_minor(ENGINE_EVENTS_SINCE_MINOR, "sessions.list agent_session_id")?;
        }
        self.call(Call::SessionsList(filter)).await
    }

    /// Whether the engine speaks 1.28: engine-wide subscription, `outbox.retry`, and
    /// `session.runtime`, `schedule.run`, task views and search hits with their 1.28
    /// details. An older engine leaves those details out, which reads as "none".
    pub fn has_engine_events(&self) -> bool {
        self.welcome.protocol_version.minor >= ENGINE_EVENTS_SINCE_MINOR
    }

    /// `sessions.get`.
    pub async fn session(&self, id: SessionId) -> Result<Session, ClientError> {
        self.call(Call::SessionsGet(SessionRef { id })).await
    }

    /// `sessions.get` with the settings the session's live process runs
    /// with (protocol 1.14). An older engine answers without them, read as
    /// `None`: it cannot tell.
    pub async fn session_view(&self, id: SessionId) -> Result<crate::SessionView, ClientError> {
        self.call(Call::SessionsGet(SessionRef { id })).await
    }

    /// Whether the engine reports the settings of live processes (1.14).
    pub fn has_live_settings(&self) -> bool {
        self.welcome.protocol_version.minor >= PREPARE_UPDATE_SINCE_MINOR
    }

    /// `sessions.create`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when `new` names a
    /// provider and the engine is older than 1.33; otherwise whatever the engine answers.
    pub async fn create_session(&self, new: NewSession) -> Result<Session, ClientError> {
        if new.provider.is_some() {
            self.require_minor(PROVIDERS_SINCE_MINOR, "a session on a custom provider")?;
        }
        self.call(Call::SessionsCreate(new.into())).await
    }

    /// `sessions.create` in a new git worktree of the repository at
    /// `new.cwd`; the session's `cwd` is the worktree's folder.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when the
    /// engine is older than 1.17 (it would create the session in the
    /// repository itself).
    pub async fn create_session_in_worktree(
        &self,
        new: NewSession,
        worktree: crate::NewWorktree,
    ) -> Result<Session, ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "a session in a worktree")?;
        if new.provider.is_some() {
            self.require_minor(PROVIDERS_SINCE_MINOR, "a session on a custom provider")?;
        }
        self.call_with_timeout(
            Call::SessionsCreate(crate::CreateSession {
                session: new,
                worktree: Some(worktree),
            }),
            GIT_TIMEOUT,
        )
        .await
    }

    /// `sessions.send` with comments on lines of the diff (protocol 1.17):
    /// one message, `text` first, then each comment.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when the
    /// engine is older than 1.17 (it would drop the comments).
    pub async fn send_comments(
        &self,
        id: SessionId,
        text: impl Into<String>,
        comments: Vec<navak_core::review::LineComment>,
    ) -> Result<QueueItem, ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "comments on lines")?;
        self.call(Call::SessionsSend(SendMessage {
            id,
            text: text.into(),
            steer: false,
            delivery: None,
            attachments: Vec::new(),
            client_message_id: None,
            comments,
        }))
        .await
    }

    /// Whether the engine has worktrees and the `git.*` methods (1.17).
    pub fn has_git(&self) -> bool {
        self.welcome.protocol_version.minor >= GIT_SINCE_MINOR
    }

    /// `worktrees.create`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn create_worktree(
        &self,
        create: crate::CreateWorktree,
    ) -> Result<crate::WorktreeCreated, ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "worktrees.create")?;
        self.call_with_timeout(Call::WorktreesCreate(create), GIT_TIMEOUT)
            .await
    }

    /// `worktrees.list`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn worktrees(&self) -> Result<crate::WorktreeList, ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "worktrees.list")?;
        self.call(Call::WorktreesList).await
    }

    /// `worktrees.remove`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn remove_worktree(
        &self,
        remove: crate::RemoveWorktree,
    ) -> Result<crate::WorktreeRemoval, ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "worktrees.remove")?;
        self.call_with_timeout(Call::WorktreesRemove(remove), GIT_TIMEOUT)
            .await
    }

    /// `git.status` of a session's working tree.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn git_status(&self, session_id: SessionId) -> Result<crate::GitStatus, ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "git.status")?;
        self.call_with_timeout(
            Call::GitStatus(crate::GitSessionRef { session_id }),
            GIT_TIMEOUT,
        )
        .await
    }

    /// `git.diff`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn git_diff(
        &self,
        query: crate::GitDiffQuery,
    ) -> Result<crate::GitDiff, ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "git.diff")?;
        self.call_with_timeout(Call::GitDiff(query), GIT_TIMEOUT)
            .await
    }

    /// `git.apply`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn git_apply(&self, apply: crate::GitApply) -> Result<(), ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "git.apply")?;
        self.call_with_timeout(Call::GitApply(apply), GIT_TIMEOUT)
            .await
    }

    /// `git.commit`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn git_commit(
        &self,
        session_id: SessionId,
        message: impl Into<String>,
    ) -> Result<crate::GitCommitted, ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "git.commit")?;
        self.call_with_timeout(
            Call::GitCommit(crate::GitCommit {
                session_id,
                message: message.into(),
            }),
            GIT_TIMEOUT,
        )
        .await
    }

    /// `git.branches`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn git_branches(
        &self,
        session_id: SessionId,
    ) -> Result<crate::GitBranches, ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "git.branches")?;
        self.call_with_timeout(
            Call::GitBranches(crate::GitSessionRef { session_id }),
            GIT_TIMEOUT,
        )
        .await
    }

    /// `git.switch`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn git_switch(
        &self,
        session_id: SessionId,
        branch: impl Into<String>,
    ) -> Result<(), ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "git.switch")?;
        self.call_with_timeout(
            Call::GitSwitch(crate::GitSwitch {
                session_id,
                branch: branch.into(),
            }),
            GIT_TIMEOUT,
        )
        .await
    }

    /// `git.branch_create`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.17.
    pub async fn git_branch_create(
        &self,
        session_id: SessionId,
        name: impl Into<String>,
        start: Option<String>,
    ) -> Result<(), ClientError> {
        self.require_minor(GIT_SINCE_MINOR, "git.branch_create")?;
        self.call_with_timeout(
            Call::GitBranchCreate(crate::GitBranchCreate {
                session_id,
                name: name.into(),
                start,
            }),
            GIT_TIMEOUT,
        )
        .await
    }

    /// `files.list`: one page of a directory of a session's folder.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.18.
    pub async fn files_list(
        &self,
        query: crate::FilesList,
    ) -> Result<crate::FileListing, ClientError> {
        self.require_minor(FILES_SINCE_MINOR, "files.list")?;
        // The listing asks git for the marks.
        self.call_with_timeout(Call::FilesList(query), GIT_TIMEOUT)
            .await
    }

    /// `files.read`: one page of a file of a session's folder.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.18.
    pub async fn files_read(
        &self,
        query: crate::FilesRead,
    ) -> Result<crate::FilePage, ClientError> {
        self.require_minor(FILES_SINCE_MINOR, "files.read")?;
        self.call(Call::FilesRead(query)).await
    }

    /// `files.watch`: `files.changed` events for the directory come to this
    /// connection until `files.unwatch` or the connection ends.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.18.
    pub async fn files_watch(
        &self,
        session_id: SessionId,
        path: impl Into<String>,
    ) -> Result<(), ClientError> {
        self.require_minor(FILES_SINCE_MINOR, "files.watch")?;
        self.call(Call::FilesWatch(crate::FilesWatch {
            session_id,
            path: path.into(),
        }))
        .await
    }

    /// `files.unwatch`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.18.
    pub async fn files_unwatch(
        &self,
        session_id: SessionId,
        path: impl Into<String>,
    ) -> Result<(), ClientError> {
        self.require_minor(FILES_SINCE_MINOR, "files.unwatch")?;
        self.call(Call::FilesUnwatch(crate::FilesWatch {
            session_id,
            path: path.into(),
        }))
        .await
    }

    /// `terminals.open`: a shell in the session's folder; this connection is
    /// subscribed to its events.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.19.
    pub async fn terminal_open(
        &self,
        open: crate::OpenTerminal,
    ) -> Result<crate::TerminalInfo, ClientError> {
        self.require_minor(TERMINALS_SINCE_MINOR, "terminals.open")?;
        self.call(Call::TerminalsOpen(open)).await
    }

    /// `terminals.input`: text and key sequences for the terminal's shell.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.19.
    pub async fn terminal_input(
        &self,
        id: crate::TerminalId,
        data: impl Into<String>,
    ) -> Result<(), ClientError> {
        self.require_minor(TERMINALS_SINCE_MINOR, "terminals.input")?;
        self.call(Call::TerminalsInput(crate::TerminalInput {
            id,
            data: data.into(),
        }))
        .await
    }

    /// `terminals.resize`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.19.
    pub async fn terminal_resize(
        &self,
        id: crate::TerminalId,
        cols: u16,
        rows: u16,
    ) -> Result<(), ClientError> {
        self.require_minor(TERMINALS_SINCE_MINOR, "terminals.resize")?;
        self.call(Call::TerminalsResize(crate::ResizeTerminal {
            id,
            cols,
            rows,
        }))
        .await
    }

    /// `terminals.close`: kills the shell and everything it started.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.19.
    pub async fn terminal_close(&self, id: crate::TerminalId) -> Result<(), ClientError> {
        self.require_minor(TERMINALS_SINCE_MINOR, "terminals.close")?;
        self.call(Call::TerminalsClose(crate::TerminalRef { id }))
            .await
    }

    /// `terminals.list`: the terminals (of one session, or all) and the shells.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.19.
    pub async fn terminals(
        &self,
        session_id: Option<SessionId>,
    ) -> Result<crate::TerminalList, ClientError> {
        self.require_minor(TERMINALS_SINCE_MINOR, "terminals.list")?;
        self.call(Call::TerminalsList(crate::TerminalsQuery { session_id }))
            .await
    }

    /// `terminals.snapshot`: the whole screen and a page of scrollback.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.19.
    pub async fn terminal_snapshot(
        &self,
        query: crate::TerminalSnapshotQuery,
    ) -> Result<crate::TerminalSnapshot, ClientError> {
        self.require_minor(TERMINALS_SINCE_MINOR, "terminals.snapshot")?;
        self.call(Call::TerminalsSnapshot(query)).await
    }

    /// `terminals.subscribe`: the terminal's events come to this connection
    /// until `terminals.unsubscribe` or the connection ends.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.19.
    pub async fn terminal_subscribe(&self, id: crate::TerminalId) -> Result<(), ClientError> {
        self.require_minor(TERMINALS_SINCE_MINOR, "terminals.subscribe")?;
        self.call(Call::TerminalsSubscribe(crate::TerminalRef { id }))
            .await
    }

    /// `terminals.unsubscribe`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.19.
    pub async fn terminal_unsubscribe(&self, id: crate::TerminalId) -> Result<(), ClientError> {
        self.require_minor(TERMINALS_SINCE_MINOR, "terminals.unsubscribe")?;
        self.call(Call::TerminalsUnsubscribe(crate::TerminalRef { id }))
            .await
    }

    /// `reviews.estimate`: what a review of the session's diff by two agents would
    /// take. Nothing runs.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.20.
    pub async fn review_estimate(
        &self,
        query: crate::ReviewEstimateQuery,
    ) -> Result<crate::ReviewEstimate, ClientError> {
        self.require_minor(REVIEWS_SINCE_MINOR, "reviews.estimate")?;
        if query.provider.is_some() {
            self.require_minor(PROVIDERS_SINCE_MINOR, "a review with chosen providers")?;
        }
        self.call_with_timeout(Call::ReviewsEstimate(query), GIT_TIMEOUT)
            .await
    }

    /// `reviews.start`: starts the review of a confirmed estimate; the same estimate
    /// again returns the same run.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.20.
    pub async fn review_start(
        &self,
        estimate_id: impl Into<String>,
    ) -> Result<crate::ReviewStarted, ClientError> {
        self.require_minor(REVIEWS_SINCE_MINOR, "reviews.start")?;
        self.call_with_timeout(
            Call::ReviewsStart(crate::StartReview {
                estimate_id: estimate_id.into(),
            }),
            GIT_TIMEOUT,
        )
        .await
    }

    /// `reviews.get`: a review with its findings.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.20.
    pub async fn review(&self, id: impl Into<String>) -> Result<crate::ReviewReport, ClientError> {
        self.require_minor(REVIEWS_SINCE_MINOR, "reviews.get")?;
        self.call(Call::ReviewsGet(crate::ReviewRef { id: id.into() }))
            .await
    }

    /// `reviews.list`: reviews, newest first.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.20.
    pub async fn reviews(
        &self,
        query: crate::ReviewsQuery,
    ) -> Result<crate::ReviewList, ClientError> {
        self.require_minor(REVIEWS_SINCE_MINOR, "reviews.list")?;
        self.call(Call::ReviewsList(query)).await
    }

    /// `reviews.cancel`: stops a review and kills its agents' processes.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.20.
    pub async fn review_cancel(
        &self,
        id: impl Into<String>,
    ) -> Result<crate::ReviewRun, ClientError> {
        self.require_minor(REVIEWS_SINCE_MINOR, "reviews.cancel")?;
        self.call(Call::ReviewsCancel(crate::ReviewRef { id: id.into() }))
            .await
    }

    /// `outbox.list`: entries of the outbox, newest first.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.21.
    pub async fn outbox(
        &self,
        query: crate::OutboxQuery,
    ) -> Result<crate::OutboxPage, ClientError> {
        self.require_minor(OUTBOX_SINCE_MINOR, "outbox.list")?;
        self.call(Call::OutboxList(query)).await
    }

    /// `outbox.get`: an entry with its log.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.21.
    pub async fn outbox_entry(
        &self,
        id: impl Into<String>,
    ) -> Result<crate::OutboxDetail, ClientError> {
        self.require_minor(OUTBOX_SINCE_MINOR, "outbox.get")?;
        self.call(Call::OutboxGet(crate::OutboxRef { id: id.into() }))
            .await
    }

    /// `outbox.decide`: approves or rejects an entry. `operation_id` is made once per
    /// press, so a repeated press finds the first decision.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.21, and for an
    /// engine older than 1.22 when `expected_revision` is set: such an engine would
    /// ignore it and decide on a text the person may not have seen.
    pub async fn outbox_decide(
        &self,
        decide: crate::DecideOutbox,
    ) -> Result<crate::OutboxDecided, ClientError> {
        self.require_minor(OUTBOX_SINCE_MINOR, "outbox.decide")?;
        if decide.expected_revision.is_some() {
            self.require_minor(
                OUTBOX_REVISION_SINCE_MINOR,
                "outbox.decide expected_revision",
            )?;
        }
        self.call(Call::OutboxDecide(decide)).await
    }

    /// `outbox.retry`: carry out a failed entry once more, on a person's press
    /// (`operation_id` made once per press). `may_have_left_ok` is the person's word that
    /// they know the action may have gone out already; without it such an entry is refused
    /// with `confirmation_required`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.28.
    pub async fn outbox_retry(
        &self,
        retry: crate::RetryOutbox,
    ) -> Result<crate::OutboxDecided, ClientError> {
        self.require_minor(ENGINE_EVENTS_SINCE_MINOR, "outbox.retry")?;
        self.call(Call::OutboxRetry(retry)).await
    }

    /// `outbox.edit`: the new text of an entry that still waits.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.21.
    pub async fn outbox_edit(
        &self,
        edit: crate::EditOutbox,
    ) -> Result<crate::OutboxEntry, ClientError> {
        self.require_minor(OUTBOX_SINCE_MINOR, "outbox.edit")?;
        self.call(Call::OutboxEdit(edit)).await
    }

    /// `hook.check`: what the hook of a session's agent tells the agent about a command
    /// it is about to run.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.23; the engine's
    /// error for a token it does not know.
    pub async fn hook_check(
        &self,
        check: crate::HookCheck,
    ) -> Result<crate::HookVerdict, ClientError> {
        self.require_minor(HOOK_SINCE_MINOR, "hook.check")?;
        self.call(Call::HookCheck(check)).await
    }

    /// `schedule.list`: every scheduled task.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.24.
    pub async fn schedule_list(&self) -> Result<crate::ScheduleTaskList, ClientError> {
        self.require_minor(SCHEDULE_SINCE_MINOR, "schedule.list")?;
        self.call(Call::ScheduleList).await
    }

    /// Whether the engine knows model providers (1.33).
    pub fn has_providers(&self) -> bool {
        self.welcome.protocol_version.minor >= PROVIDERS_SINCE_MINOR
    }

    /// Read a selected project's checked preview configurations (protocol 1.47).
    ///
    /// # Errors
    /// A connection, protocol-version or engine error.
    pub async fn preview_config(
        &self,
        session_id: SessionId,
    ) -> Result<crate::PreviewConfigReply, ClientError> {
        self.require_minor(47, "preview.config")?;
        self.call(Call::PreviewConfig(crate::PreviewConfigRequest {
            session_id,
        }))
        .await
    }

    /// Create or retrieve a local outbox card for the selected preview server (protocol 1.49).
    ///
    /// # Errors
    /// A connection, protocol-version, stale selection or engine error.
    pub async fn preview_review(
        &self,
        request: crate::PreviewReviewRequest,
    ) -> Result<crate::PreviewReviewReply, ClientError> {
        self.require_minor(49, "preview.review")?;
        self.call(Call::PreviewReview(request)).await
    }

    /// Read, start or stop a local desktop preview (protocol 1.50).
    ///
    /// # Errors
    /// A connection, protocol-version or engine error.
    pub async fn preview_server(
        &self,
        request: crate::PreviewServerRequest,
    ) -> Result<crate::PreviewServerReply, ClientError> {
        let minor = if matches!(request, crate::PreviewServerRequest::Restart { .. }) {
            51
        } else {
            50
        };
        self.require_minor(minor, "preview.server")?;
        // A server may spend a minute becoming ready, followed by job cleanup.
        let timeout = if matches!(
            request,
            crate::PreviewServerRequest::Start { .. } | crate::PreviewServerRequest::Restart { .. }
        ) {
            self.call_timeout.max(Duration::from_secs(90))
        } else {
            self.call_timeout
        };
        self.call_with_timeout(Call::PreviewServer(request), timeout)
            .await
    }

    /// Show, position or close a manual embedded page on the installed desktop.
    ///
    /// # Errors
    /// A connection, protocol-version or engine error.
    pub async fn preview_view(
        &self,
        request: crate::PreviewViewRequest,
    ) -> Result<(), ClientError> {
        self.require_minor(51, "preview.view")?;
        let timeout = if matches!(
            request,
            crate::PreviewViewRequest::Open { .. } | crate::PreviewViewRequest::Reload { .. }
        ) {
            self.call_timeout.max(Duration::from_secs(90))
        } else {
            self.call_timeout
        };
        self.call_with_timeout(Call::PreviewView(request), timeout)
            .await
    }

    /// Read or change navigation on the installed desktop's current project view.
    ///
    /// # Errors
    /// A connection, protocol-version, stale view or engine error.
    pub async fn preview_navigate(
        &self,
        request: crate::PreviewNavigateRequest,
    ) -> Result<crate::PreviewNavigation, ClientError> {
        self.require_minor(
            crate::protocol::preview::NAVIGATE_SINCE_MINOR,
            "preview.navigate",
        )?;
        let result = self
            .shared
            .call_value(Call::PreviewNavigate(request), self.call_timeout)
            .await?;
        serde_json::from_value(result).map_err(|_| ClientError::Decode {
            method: "preview.navigate",
            source: serde::de::Error::custom("invalid preview navigation state"),
        })
    }

    /// Read or change the tabs of the installed desktop's current project view.
    ///
    /// # Errors
    /// A connection, protocol-version, stale view or engine error.
    pub async fn preview_tabs(
        &self,
        request: crate::PreviewTabsRequest,
    ) -> Result<crate::PreviewTabs, ClientError> {
        self.require_minor(crate::protocol::preview::TABS_SINCE_MINOR, "preview.tabs")?;
        let result = self
            .shared
            .call_value(Call::PreviewTabs(request), self.call_timeout)
            .await?;
        serde_json::from_value(result).map_err(|_| ClientError::Decode {
            method: "preview.tabs",
            source: serde::de::Error::custom("invalid preview tabs"),
        })
    }

    /// Start or collect a manual element choice on this desktop's current preview.
    ///
    /// # Errors
    /// Returns a connection, version, permission or stale-view error.
    pub async fn preview_pick(
        &self,
        mut request: crate::PreviewPickRequest,
    ) -> Result<crate::PreviewPickReply, ClientError> {
        const METHOD: &str = "preview.pick";
        self.require_minor(crate::protocol::preview::picker::SINCE_MINOR, METHOD)?;
        if self.welcome.protocol_version.minor < crate::protocol::call::SEND_PICKED_SINCE_MINOR {
            request.retained = None;
        } else if let Some(retained) = &mut request.retained {
            for pick in retained {
                if self.welcome.protocol_version.minor < crate::PICK_DETAILS_SINCE_MINOR {
                    pick.omit_details();
                }
                if self.welcome.protocol_version.minor < crate::PICK_FRAGMENT_SINCE_MINOR {
                    pick.omit_fragment();
                }
            }
        }
        let gesture = request.with_action(request.action);
        let result = self
            .shared
            .call_value(Call::PreviewPick(request), self.call_timeout)
            .await?;
        serde_json::from_value::<crate::PreviewPickReply>(result)
            .ok()
            .filter(|reply| reply.answers(&gesture))
            .ok_or_else(|| ClientError::Decode {
                method: METHOD,
                source: serde::de::Error::custom("invalid preview selection"),
            })
    }

    /// Apply one local owner gesture to a preview recording.
    pub async fn preview_record(
        &self,
        request: crate::PreviewRecordRequest,
    ) -> Result<crate::PreviewRecordReply, ClientError> {
        const METHOD: &str = "preview.record";
        self.require_minor(crate::protocol::preview::recording::SINCE_MINOR, METHOD)?;
        let value = self
            .shared
            .call_value(
                Call::PreviewRecord(request),
                if request.action == crate::PreviewRecordAction::Save {
                    self.call_timeout.max(Duration::from_secs(150))
                } else {
                    self.call_timeout
                },
            )
            .await?;
        serde_json::from_value::<crate::PreviewRecordReply>(value)
            .ok()
            .filter(|r| r.answers(request))
            .ok_or_else(|| ClientError::Decode {
                method: METHOD,
                source: serde::de::Error::custom("invalid recording status"),
            })
    }

    /// Control local dictation from the desktop that owns the take.
    ///
    /// # Errors
    /// Connection, timeout, unsupported protocol or permission errors.
    pub async fn dictate(
        &self,
        request: crate::DictationRequest,
    ) -> Result<crate::DictationReply, ClientError> {
        self.require_minor(crate::protocol::dictation::SINCE_MINOR, "voice.dictate")?;
        let cancel_wait = self.call_timeout.min(DICTATION_CANCEL_TIMEOUT);
        let wait = match request {
            crate::DictationRequest::Start { .. } => self.call_timeout.max(DICTATION_START_TIMEOUT),
            crate::DictationRequest::Finish { .. } => {
                self.call_timeout.max(DICTATION_FINISH_TIMEOUT)
            }
            crate::DictationRequest::Cancel { .. } => cancel_wait,
        };
        self.dictate_with_timeouts(request, wait, cancel_wait).await
    }

    async fn dictate_with_timeouts(
        &self,
        request: crate::DictationRequest,
        wait: Duration,
        cancel_wait: Duration,
    ) -> Result<crate::DictationReply, ClientError> {
        use crate::{DictationReply as Reply, DictationRequest as Request};

        let mut guard = DictationGuard {
            client: self,
            confirmed: false,
        };
        let result = self.dictation_exchange(request, wait).await;
        match (request, &result) {
            (_, Ok(Reply::Cancelled))
            | (Request::Start { .. }, Ok(Reply::Recording | Reply::Unavailable { .. }))
            | (Request::Finish { .. }, Ok(Reply::Finished { .. } | Reply::Unavailable { .. }))
            | (Request::Start { .. }, Err(ClientError::Frame(_)))
            | (
                Request::Start { .. },
                Err(ClientError::Rpc(RpcError {
                    code:
                        ErrorCode::BadRequest
                        | ErrorCode::UnknownMethod
                        | ErrorCode::HandshakeRequired
                        | ErrorCode::UnsupportedVersion,
                    ..
                })),
            ) => {
                guard.confirmed = true;
                return result;
            }
            (Request::Start { take, .. } | Request::Finish { take }, _) => {
                // The action may have completed even though its reply did not arrive.
                // The same take on a new connection cannot revoke that microphone.
                let cancel = self
                    .dictation_exchange(Request::Cancel { take }, cancel_wait)
                    .await;
                guard.confirmed = matches!(cancel, Ok(Reply::Cancelled));
            }
            (Request::Cancel { .. }, _) => {}
        }
        match result {
            Err(error) => Err(error),
            Ok(reply @ Reply::Unavailable { .. }) => Ok(reply),
            Ok(_) => Err(invalid_dictation_reply()),
        }
    }

    async fn dictation_exchange(
        &self,
        request: crate::DictationRequest,
        wait: Duration,
    ) -> Result<crate::DictationReply, ClientError> {
        let value = self.shared.call_value(Call::Dictate(request), wait).await?;
        // Serde accepts surplus fields on internally tagged unit variants. An acknowledgement
        // has exactly one field; a conflicting payload cannot confirm a live microphone.
        if matches!(
            value.get("state").and_then(|v| v.as_str()),
            Some("recording" | "cancelled")
        ) && value.as_object().is_some_and(|fields| fields.len() != 1)
        {
            return Err(invalid_dictation_reply());
        }
        serde_json::from_value(value).map_err(|_| invalid_dictation_reply())
    }

    /// Configure a publication destination or hold a version in the outbox from the desktop.
    ///
    /// # Errors
    /// A connection, protocol-version or engine error.
    pub async fn artifact_publication(
        &self,
        request: crate::PublicationRequest,
    ) -> Result<crate::PublicationReply, ClientError> {
        self.require_minor(51, "artifacts.publication")?;
        self.call(Call::ArtifactPublication(request)).await
    }

    /// Read, compare or recycle artifacts in the local owner's library.
    ///
    /// # Errors
    /// Returns a connection, protocol-version or engine error.
    pub async fn artifact_library(
        &self,
        mut request: crate::ArtifactLibraryRequest,
    ) -> Result<crate::ArtifactLibraryReply, ClientError> {
        // A cold renderer has to open WebView2 and dispose of its private profile.
        let render_timeout = self.call_timeout.max(Duration::from_secs(90));
        let (minor, timeout) = match &mut request {
            crate::ArtifactLibraryRequest::RenderPage { theme, .. } => {
                if self.welcome.protocol_version.minor < 53 {
                    *theme = None;
                }
                (52, render_timeout)
            }
            crate::ArtifactLibraryRequest::ExportDiagram { .. } => (48, render_timeout),
            _ => (46, self.call_timeout),
        };
        self.require_minor(minor, "artifacts.library")?;
        self.call_with_timeout(Call::ArtifactLibrary(request), timeout)
            .await
    }

    /// Owner-only Telegram pairing and settings (protocol 1.45).
    ///
    /// # Errors
    /// A connection, protocol-version or engine error.
    pub async fn telegram_settings(
        &self,
        action: crate::TelegramSettings,
    ) -> Result<crate::TelegramStatus, ClientError> {
        self.require_minor(45, "telegram.settings")?;
        self.call(Call::TelegramSettings(action)).await
    }

    /// Read or merge the one saved theme through the owner's local pipe.
    pub async fn sync_theme(
        &self,
        request: crate::ThemeExchange,
    ) -> Result<crate::ThemeExchangeResult, ClientError> {
        self.require_minor(crate::protocol::appearance::SINCE_MINOR, "sync.theme")?;
        self.call(Call::SyncTheme(request)).await
    }

    /// Manage mutually approved theme peers from the registered owner desktop.
    pub async fn theme_peer(
        &self,
        request: crate::ThemePeerRequest,
    ) -> Result<crate::ThemePeerState, ClientError> {
        self.require_minor(request.since_minor(), "sync.theme_peer")?;
        self.call(Call::ThemePeer(request)).await
    }

    /// Request a card for the calling service's interactive session.
    pub async fn desktop_request_access(
        &self,
        request: crate::DesktopAccessRequest,
    ) -> Result<Option<crate::DesktopAccess>, ClientError> {
        self.require_minor(crate::CARD_MINOR, "desktop consent cards")?;
        self.call_with_timeout(
            Call::DesktopRequestAccess(request),
            Duration::from_secs(130),
        )
        .await
    }

    /// Read the next card on this registered window connection.
    pub async fn desktop_card(&self) -> Result<Option<crate::DesktopCard>, ClientError> {
        self.require_minor(crate::CARD_MINOR, "desktop consent cards")?;
        self.call(Call::DesktopCardNext).await
    }

    /// Decide the card shown to this connection.
    pub async fn desktop_decide(
        &self,
        decision: crate::DesktopDecision,
    ) -> Result<(), ClientError> {
        self.require_minor(crate::CARD_MINOR, "desktop consent cards")?;
        self.call(Call::DesktopDecide(decision)).await
    }

    /// Check an action on a verified reference.
    pub async fn desktop_check(&self, request: crate::DesktopCheck) -> Result<(), ClientError> {
        self.require_minor(crate::protocol::desktop::SINCE_MINOR, "desktop.check")?;
        self.call(Call::DesktopCheck(request)).await
    }

    /// List eligible applications on the engine's desktop (IPC 1.78).
    pub async fn desktop_apps(
        &self,
        request: crate::DesktopAppsRequest,
    ) -> Result<crate::DesktopApps, ClientError> {
        self.require_minor(crate::APPS_MINOR, "desktop.apps")?;
        self.call(Call::DesktopApps(request)).await
    }

    /// Read a bounded masked snapshot of this session's owner-approved target.
    pub async fn desktop_snapshot(
        &self,
        request: crate::DesktopSnapshotRequest,
    ) -> Result<crate::DesktopSnapshotText, ClientError> {
        self.require_minor(77, "desktop.snapshot")?;
        self.call(Call::DesktopSnapshot(request)).await
    }

    /// Submit the registered owner's decision on one pending card.
    pub async fn desktop_grant(&self, request: crate::DesktopGrant) -> Result<(), ClientError> {
        self.require_minor(crate::protocol::desktop::SINCE_MINOR, "desktop.grant")?;
        self.call(Call::DesktopGrant(request)).await
    }

    /// Revoke the selected application's grant in one session.
    pub async fn desktop_revoke(&self, request: crate::DesktopRevoke) -> Result<(), ClientError> {
        self.require_minor(crate::protocol::desktop::SINCE_MINOR, "desktop.revoke")?;
        self.call(Call::DesktopRevoke(request)).await
    }

    /// Apply the saved desktop policy to the running installation.
    pub async fn desktop_reload(&self) -> Result<(), ClientError> {
        self.require_minor(crate::protocol::desktop::SINCE_MINOR, "desktop.reload")?;
        self.call(Call::DesktopReload).await
    }

    /// Inspect or change the local owner's signed plugin library.
    pub async fn plugins(
        &self,
        request: crate::PluginRequest,
    ) -> Result<crate::PluginResult, ClientError> {
        self.require_minor(request.since_minor(), "plugins.manage")?;
        self.call(Call::Plugins(request)).await
    }

    /// Read paired device metadata from the local owner's pipe.
    pub async fn devices_list(
        &self,
        after: Option<&str>,
    ) -> Result<crate::DevicePage, ClientError> {
        self.require_minor(crate::protocol::devices::SINCE_MINOR, "devices.list")?;
        self.call(Call::DevicesList(crate::DeviceList {
            after: after.map(str::to_owned),
        }))
        .await
    }

    /// Provision a Slack application on the registered desktop connection.
    pub async fn configure_slack(
        &self,
        app: crate::SlackApplication,
    ) -> Result<crate::ConnectorStatus, ClientError> {
        self.require_minor(68, "mcp.connector.slack.configure")?;
        self.call(Call::ConfigureSlack(app)).await
    }

    /// Prepare the catalog login on the registered desktop connection.
    pub async fn connector_start(
        &self,
        connector: crate::Connector,
    ) -> Result<crate::ConnectorStarted, ClientError> {
        self.require_minor(
            if connector == crate::Connector::Slack {
                68
            } else {
                61
            },
            "mcp.connector.start",
        )?;
        self.call_with_timeout(
            Call::ConnectorStart(crate::ConnectorRef { connector }),
            Duration::from_secs(60),
        )
        .await
    }

    /// Read the connector's status without exposing an authorization URL.
    pub async fn connector_status(
        &self,
        connector: crate::Connector,
    ) -> Result<crate::ConnectorStatus, ClientError> {
        self.require_minor(61, "mcp.connector.status")?;
        self.call(Call::ConnectorStatus(crate::ConnectorRef { connector }))
            .await
    }

    /// Cancel the displayed attempt on the desktop that started it.
    pub async fn connector_cancel(
        &self,
        connector: crate::Connector,
        attempt: &str,
    ) -> Result<crate::ConnectorStatus, ClientError> {
        self.require_minor(61, "mcp.connector.cancel")?;
        self.call(Call::ConnectorCancel(crate::ConnectorCancel {
            connector,
            attempt: attempt.to_owned(),
        }))
        .await
    }

    /// Request a one-time code and QR for the active HTTPS origin.
    pub async fn pairing_offer(&self, origin: &str) -> Result<crate::PairingOffered, ClientError> {
        self.require_minor(crate::protocol::pairing::SINCE_MINOR, "pairing.offer")?;
        self.call(Call::PairingOffer(crate::PairingOfferRequest {
            origin: origin.to_owned(),
        }))
        .await
    }

    /// Inspect the listener and open pairings on the local desktop.
    pub async fn pairing_list(&self) -> Result<crate::PairingList, ClientError> {
        self.require_minor(crate::protocol::pairing::SINCE_MINOR, "pairing.list")?;
        self.call(Call::PairingList).await
    }

    /// Grant the selected scopes to the claim displayed on the desktop.
    pub async fn pairing_confirm(&self, claim: crate::PairingConfirm) -> Result<(), ClientError> {
        self.require_minor(crate::protocol::pairing::SINCE_MINOR, "pairing.confirm")?;
        self.call(Call::PairingConfirm(claim)).await
    }

    /// Cancel or refuse one open pairing.
    pub async fn pairing_refuse(&self, id: &str) -> Result<(), ClientError> {
        self.require_minor(crate::protocol::pairing::SINCE_MINOR, "pairing.refuse")?;
        self.call(Call::PairingRefuse(crate::PairingRef { id: id.to_owned() }))
            .await
    }

    /// Revoke one device. Repeating the operation is safe.
    pub async fn devices_revoke(&self, id: &str) -> Result<crate::DeviceRevoked, ClientError> {
        self.require_minor(crate::protocol::devices::SINCE_MINOR, "devices.revoke")?;
        self.call(Call::DevicesRevoke(crate::DeviceRef { id: id.to_owned() }))
            .await
    }

    /// `providers.list`: every provider with its state, and the default one.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn providers_list(&self) -> Result<crate::ProviderList, ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "providers.list")?;
        self.call(Call::ProvidersList).await
    }

    /// `providers.refresh`: the state of one provider (`id`) or of all, worked out again.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn providers_refresh(
        &self,
        id: Option<navak_core::provider::ProviderId>,
    ) -> Result<crate::ProviderList, ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "providers.refresh")?;
        self.call(Call::ProvidersRefresh(crate::RefreshProviders { id }))
            .await
    }

    /// `providers.save`: add or change a custom provider.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn providers_save(
        &self,
        save: crate::SaveProvider,
    ) -> Result<crate::ProviderSaved, ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "providers.save")?;
        self.call(Call::ProvidersSave(Box::new(save))).await
    }

    /// `providers.set_key`: store the key of a custom provider.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn providers_set_key(
        &self,
        id: navak_core::provider::ProviderId,
        key: crate::SecretValue,
    ) -> Result<(), ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "providers.set_key")?;
        self.call(Call::ProvidersSetKey(crate::SetProviderKey { id, key }))
            .await
    }

    /// `providers.clear_key`: forget the key of a custom provider.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn providers_clear_key(
        &self,
        id: navak_core::provider::ProviderId,
    ) -> Result<(), ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "providers.clear_key")?;
        self.call(Call::ProvidersClearKey(crate::ProviderRef { id }))
            .await
    }

    /// `providers.delete`: count what the deletion touches, or delete with `confirm`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn providers_delete(
        &self,
        id: navak_core::provider::ProviderId,
        confirm: bool,
    ) -> Result<crate::ProviderDeletion, ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "providers.delete")?;
        self.call(Call::ProvidersDelete(crate::DeleteProvider { id, confirm }))
            .await
    }

    /// `providers.test`: check a stored provider or a draft.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn providers_test(
        &self,
        target: crate::ProviderTarget,
    ) -> Result<crate::ProviderCheck, ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "providers.test")?;
        self.call(Call::ProvidersTest(target)).await
    }

    /// `providers.models`: a custom provider's own model list, not stored.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn providers_models(
        &self,
        target: crate::ProviderTarget,
    ) -> Result<crate::ProviderModels, ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "providers.models")?;
        self.call(Call::ProvidersModels(target)).await
    }

    /// Whether the engine knows notes (1.35).
    pub fn has_notes(&self) -> bool {
        self.welcome.protocol_version.minor >= NOTES_SINCE_MINOR
    }

    /// `notes.list`: the notes of the notes folder, newest first.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.35.
    pub async fn notes_list(
        &self,
        query: crate::ListNotes,
    ) -> Result<crate::NoteList, ClientError> {
        self.require_minor(NOTES_SINCE_MINOR, "notes.list")?;
        self.call(Call::NotesList(query)).await
    }

    /// `notes.search`: notes by words.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.35.
    pub async fn notes_search(
        &self,
        query: crate::SearchNotes,
    ) -> Result<crate::NoteHits, ClientError> {
        self.require_minor(NOTES_SINCE_MINOR, "notes.search")?;
        self.call(Call::NotesSearch(query)).await
    }

    /// `notes.read`: one note with its text and fingerprint.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.35.
    pub async fn notes_read(&self, path: String) -> Result<crate::NoteView, ClientError> {
        self.require_minor(NOTES_SINCE_MINOR, "notes.read")?;
        self.call(Call::NotesRead(crate::ReadNote { path })).await
    }

    /// `notes.capture`: write a quick note, or show it with `preview`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.35.
    pub async fn notes_capture(
        &self,
        capture: crate::CaptureNote,
    ) -> Result<crate::NoteCaptured, ClientError> {
        self.require_minor(NOTES_SINCE_MINOR, "notes.capture")?;
        self.call(Call::NotesCapture(capture)).await
    }

    /// Whether the engine knows the instruction files (1.39).
    pub fn has_instructions(&self) -> bool {
        self.welcome.protocol_version.minor >= INSTRUCTIONS_SINCE_MINOR
    }

    /// `instructions.read`: an agent's instruction file of a project or the global one.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.39.
    pub async fn instructions_read(
        &self,
        read: crate::ReadInstructions,
    ) -> Result<crate::InstructionsView, ClientError> {
        self.require_minor(INSTRUCTIONS_SINCE_MINOR, "instructions.read")?;
        self.call(Call::InstructionsRead(read)).await
    }

    /// `instructions.write`: replace an instruction file, keeping a `.bak`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.39.
    pub async fn instructions_write(
        &self,
        write: crate::WriteInstructions,
    ) -> Result<crate::InstructionsWritten, ClientError> {
        self.require_minor(INSTRUCTIONS_SINCE_MINOR, "instructions.write")?;
        self.call(Call::InstructionsWrite(write)).await
    }

    /// Whether the engine takes agents the user adds (ACP, 1.41).
    pub fn has_acp_agents(&self) -> bool {
        self.welcome.protocol_version.minor >= ACP_AGENTS_SINCE_MINOR
    }

    /// `agents.acp_check`: start `command` as an ACP agent and read its
    /// answer to `initialize`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.41.
    pub async fn agents_acp_check(
        &self,
        command: String,
    ) -> Result<crate::AcpChecked, ClientError> {
        self.require_minor(ACP_AGENTS_SINCE_MINOR, "agents.acp_check")?;
        self.call_with_timeout(
            Call::AgentsAcpCheck(crate::AcpAgentCheck { command }),
            ACP_CHECK_TIMEOUT,
        )
        .await
    }

    /// `agents.acp_add`: check `command` again and keep it as an agent.
    /// `allow_unguarded` is the owner's word for an agent that may run commands
    /// without asking; without it such an agent is refused.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.41.
    pub async fn agents_acp_add(
        &self,
        command: String,
        name: Option<String>,
        allow_unguarded: bool,
    ) -> Result<crate::AgentInfo, ClientError> {
        self.require_minor(ACP_AGENTS_SINCE_MINOR, "agents.acp_add")?;
        self.call_with_timeout(
            Call::AgentsAcpAdd(crate::AcpAgentAdd {
                command,
                name,
                allow_unguarded,
            }),
            ACP_CHECK_TIMEOUT,
        )
        .await
    }

    /// `agents.acp_remove`: forget an agent the user added; `true` when it was kept.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.42.
    pub async fn agents_acp_remove(&self, agent: AgentKind) -> Result<bool, ClientError> {
        self.require_minor(ACP_REMOVE_SINCE_MINOR, "agents.acp_remove")?;
        self.call(Call::AgentsAcpRemove(crate::AcpAgentRemove { agent }))
            .await
    }

    /// Whether the engine knows skills (1.34).
    pub fn has_skills(&self) -> bool {
        self.welcome.protocol_version.minor >= SKILLS_SINCE_MINOR
    }

    /// `skills.list`: the skills of both agents for `cwd` (global ones only without it).
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.34.
    pub async fn skills_list(&self, cwd: Option<String>) -> Result<crate::SkillList, ClientError> {
        self.require_minor(SKILLS_SINCE_MINOR, "skills.list")?;
        self.call(Call::SkillsList(crate::ListSkills { cwd })).await
    }

    /// `skills.set_state`: switch one listed skill through its agent's settings.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.34.
    pub async fn skills_set_state(&self, set: crate::SetSkillState) -> Result<(), ClientError> {
        self.require_minor(SKILLS_SINCE_MINOR, "skills.set_state")?;
        self.call(Call::SkillsSetState(set)).await
    }

    /// `skills.search`: search the public skill catalog.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.34.
    pub async fn skills_search(&self, query: String) -> Result<crate::SkillCatalog, ClientError> {
        self.require_minor(SKILLS_SINCE_MINOR, "skills.search")?;
        self.call_with_timeout(
            Call::SkillsSearch(crate::SearchSkills { query }),
            SKILLS_NET_TIMEOUT,
        )
        .await
    }

    /// `skills.preview`: download a skill at one commit and check it.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.34.
    pub async fn skills_preview(
        &self,
        preview: crate::PreviewSkill,
    ) -> Result<crate::SkillPreview, ClientError> {
        self.require_minor(SKILLS_SINCE_MINOR, "skills.preview")?;
        self.call_with_timeout(Call::SkillsPreview(preview), SKILLS_NET_TIMEOUT)
            .await
    }

    /// `skills.install`: put a previewed skill into place.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.34.
    pub async fn skills_install(
        &self,
        install: crate::InstallSkill,
    ) -> Result<crate::SkillInstalled, ClientError> {
        self.require_minor(SKILLS_SINCE_MINOR, "skills.install")?;
        self.call_with_timeout(Call::SkillsInstall(install), SKILLS_NET_TIMEOUT)
            .await
    }

    /// `providers.set_default`: the provider new sessions get.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn providers_set_default(
        &self,
        id: navak_core::provider::ProviderId,
    ) -> Result<(), ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "providers.set_default")?;
        self.call(Call::ProvidersSetDefault(crate::ProviderRef { id }))
            .await
    }

    /// `sessions.set_provider`: move a session without a process to another provider of
    /// its agent, with the user's confirmation.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn set_session_provider(
        &self,
        change: crate::SetSessionProvider,
    ) -> Result<Session, ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "sessions.set_provider")?;
        self.call(Call::SessionsSetProvider(change)).await
    }

    /// `models.list` of a provider instead of the agent's own.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.33.
    pub async fn provider_models_list(
        &self,
        agent: AgentKind,
        provider: navak_core::provider::ProviderId,
    ) -> Result<ModelList, ClientError> {
        self.require_minor(PROVIDERS_SINCE_MINOR, "models of a provider")?;
        self.call(Call::ModelsList(ModelsQuery {
            agent,
            provider: Some(provider),
        }))
        .await
    }

    /// `limits.get`: the agents' subscription limits as the engine last saw them.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.26.
    pub async fn limits_get(&self) -> Result<crate::LimitsView, ClientError> {
        self.require_minor(LIMITS_SINCE_MINOR, "limits.get")?;
        self.call(Call::LimitsGet).await
    }

    /// `schedule.get`: a task with its latest runs.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.24.
    pub async fn schedule_get(&self, id: i64) -> Result<crate::ScheduleTaskDetail, ClientError> {
        self.require_minor(SCHEDULE_SINCE_MINOR, "schedule.get")?;
        self.call(Call::ScheduleGet(crate::ScheduleTaskRef { id }))
            .await
    }

    /// `schedule.save`: creates a task, or replaces the one `task.id` names.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.24.
    pub async fn schedule_save(
        &self,
        task: crate::TaskDraft,
    ) -> Result<crate::ScheduleTaskView, ClientError> {
        self.require_minor(SCHEDULE_SINCE_MINOR, "schedule.save")?;
        if task.provider.is_some() {
            self.require_minor(PROVIDERS_SINCE_MINOR, "a task on a custom provider")?;
        }
        self.call(Call::ScheduleSave(crate::SaveScheduleTask { task }))
            .await
    }

    /// `schedule.delete`: deletes a task and its runs.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.24.
    pub async fn schedule_delete(&self, id: i64) -> Result<(), ClientError> {
        self.require_minor(SCHEDULE_SINCE_MINOR, "schedule.delete")?;
        self.call(Call::ScheduleDelete(crate::ScheduleTaskRef { id }))
            .await
    }

    /// `schedule.set_enabled`: switches a task on or off.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.24.
    pub async fn schedule_set_enabled(
        &self,
        id: i64,
        enabled: bool,
    ) -> Result<crate::ScheduleTaskView, ClientError> {
        self.require_minor(SCHEDULE_SINCE_MINOR, "schedule.set_enabled")?;
        self.call(Call::ScheduleSetEnabled(crate::SetScheduleEnabled {
            id,
            enabled,
        }))
        .await
    }

    /// `schedule.run_now`: starts a task now.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.24.
    pub async fn schedule_run_now(&self, id: i64) -> Result<crate::ScheduleRun, ClientError> {
        self.require_minor(SCHEDULE_SINCE_MINOR, "schedule.run_now")?;
        self.call(Call::ScheduleRunNow(crate::ScheduleTaskRef { id }))
            .await
    }

    /// `schedule.runs`: runs, newest first.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.24.
    pub async fn schedule_runs(
        &self,
        query: crate::ScheduleRunsQuery,
    ) -> Result<crate::ScheduleRunPage, ClientError> {
        self.require_minor(SCHEDULE_SINCE_MINOR, "schedule.runs")?;
        self.call(Call::ScheduleRuns(query)).await
    }

    /// `schedule.import_preview`: Claude Desktop's tasks, read for import.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.24.
    pub async fn schedule_import_preview(
        &self,
    ) -> Result<crate::ScheduleImportPreview, ClientError> {
        self.require_minor(SCHEDULE_SINCE_MINOR, "schedule.import_preview")?;
        self.call(Call::ScheduleImportPreview).await
    }

    /// Preview named task folders without opening unrelated task files.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.74.
    pub async fn schedule_import_preview_selected(
        &self,
        selection: crate::ImportSchedule,
    ) -> Result<crate::ScheduleImportPreview, ClientError> {
        self.require_minor(74, "schedule.import_preview_selected")?;
        self.call(Call::ScheduleImportPreviewSelected(selection))
            .await
    }

    /// `schedule.import`: imports Claude Desktop's tasks, switched off.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.24.
    pub async fn schedule_import(
        &self,
        import: crate::ImportSchedule,
    ) -> Result<crate::ScheduleImported, ClientError> {
        self.require_minor(SCHEDULE_SINCE_MINOR, "schedule.import")?;
        self.call(Call::ScheduleImport(import)).await
    }
    /// `search.query`: places in the text of past sessions, best first.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.25; `unavailable`
    /// from the engine when the search is off in its settings.
    pub async fn search(
        &self,
        query: crate::SearchQuery,
    ) -> Result<crate::SearchResults, ClientError> {
        self.require_minor(SEARCH_SINCE_MINOR, "search.query")?;
        self.call(Call::SearchQuery(query)).await
    }

    /// `search.status`: how far indexing of the history got.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.25.
    pub async fn search_status(&self) -> Result<crate::SearchStatus, ClientError> {
        self.require_minor(SEARCH_SINCE_MINOR, "search.status")?;
        self.call(Call::SearchStatus).await
    }

    /// `search.rebuild`: throws the index away and builds it again in the background.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.25; `unavailable`
    /// from the engine when the search is off in its settings.
    pub async fn search_rebuild(&self) -> Result<crate::SearchStatus, ClientError> {
        self.require_minor(SEARCH_SINCE_MINOR, "search.rebuild")?;
        self.call(Call::SearchRebuild).await
    }

    /// `sessions.handoff`, first step: the summary for handing `id` over to
    /// `to_agent`. Creates nothing.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.18.
    pub async fn handoff_preview(
        &self,
        id: SessionId,
        to_agent: navak_core::model::AgentKind,
    ) -> Result<crate::HandoffPreview, ClientError> {
        self.require_minor(FILES_SINCE_MINOR, "sessions.handoff")?;
        // The summary reads the history and runs git.
        self.call_with_timeout(
            Call::SessionsHandoff(crate::HandoffSession {
                id,
                to_agent,
                mode: Some(crate::HandoffMode::Preview),
                text: None,
                operation_id: None,
                to_provider: None,
            }),
            GIT_TIMEOUT,
        )
        .await
    }

    /// [`handoff_preview`](Self::handoff_preview) that also checks `text` (the summary as
    /// the user edited it) for values that look like secrets:
    /// [`crate::HandoffPreview::secret_like`] answers for `text`. An engine that does not
    /// check answers `false`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.18.
    pub async fn handoff_preview_text(
        &self,
        id: SessionId,
        to_agent: navak_core::model::AgentKind,
        text: impl Into<String>,
    ) -> Result<crate::HandoffPreview, ClientError> {
        self.require_minor(FILES_SINCE_MINOR, "sessions.handoff")?;
        self.call_with_timeout(
            Call::SessionsHandoff(crate::HandoffSession {
                id,
                to_agent,
                mode: Some(crate::HandoffMode::Preview),
                text: Some(text.into()),
                operation_id: None,
                to_provider: None,
            }),
            GIT_TIMEOUT,
        )
        .await
    }

    /// `sessions.handoff`, second step: the new session with `text` as its
    /// first message. A repeat with the same `operation_id` creates nothing.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.18.
    pub async fn handoff_create(
        &self,
        id: SessionId,
        to_agent: navak_core::model::AgentKind,
        text: impl Into<String>,
        operation_id: impl Into<String>,
    ) -> Result<crate::HandoffDone, ClientError> {
        self.require_minor(FILES_SINCE_MINOR, "sessions.handoff")?;
        self.call(Call::SessionsHandoff(crate::HandoffSession {
            id,
            to_agent,
            mode: Some(crate::HandoffMode::Create),
            text: Some(text.into()),
            operation_id: Some(operation_id.into()),
            to_provider: None,
        }))
        .await
    }

    /// `sessions.handoff` with the exact destination and text the owner chose.
    ///
    /// # Errors
    /// Returns `UnsupportedVersion` before sending a provider to an engine that
    /// would ignore it, or the engine's refusal.
    pub async fn handoff<T: DeserializeOwned>(
        &self,
        request: crate::HandoffSession,
    ) -> Result<T, ClientError> {
        self.require_minor(
            if request.to_provider.is_some() {
                PROVIDERS_SINCE_MINOR
            } else {
                FILES_SINCE_MINOR
            },
            "sessions.handoff",
        )?;
        let timeout = if request.mode == Some(crate::HandoffMode::Create) {
            self.call_timeout
        } else {
            GIT_TIMEOUT
        };
        self.call_with_timeout(Call::SessionsHandoff(request), timeout)
            .await
    }

    /// `sessions.send`. With `steer` the text goes into the running turn.
    pub async fn send(
        &self,
        id: SessionId,
        text: impl Into<String>,
        steer: bool,
    ) -> Result<QueueItem, ClientError> {
        self.send_with(id, text, steer, Vec::new()).await
    }

    /// `sessions.send` with attachments (ids from `attachments.put`).
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when there
    /// are attachments and the engine speaks a protocol older than 1.6: such
    /// an engine would ignore them and send the text alone.
    pub async fn send_with(
        &self,
        id: SessionId,
        text: impl Into<String>,
        steer: bool,
        attachments: Vec<String>,
    ) -> Result<QueueItem, ClientError> {
        let engine = self.welcome.protocol_version;
        if !attachments.is_empty() && engine.minor < ATTACHMENTS_SINCE_MINOR {
            return Err(ClientError::UnsupportedVersion {
                message: format!(
                    "the engine speaks protocol {engine}; attachments need 1.{ATTACHMENTS_SINCE_MINOR} or newer"
                ),
            });
        }
        self.call(Call::SessionsSend(SendMessage {
            id,
            text: text.into(),
            steer,
            delivery: None,
            attachments,
            client_message_id: None,
            comments: Vec::new(),
        }))
        .await
    }

    /// `sessions.send` with the delivery mode named. `steer` goes along, so
    /// an engine older than 1.7 delivers the same way.
    ///
    /// # Errors
    /// As [`send_with`](Self::send_with).
    pub async fn send_as(
        &self,
        id: SessionId,
        text: impl Into<String>,
        delivery: DeliveryMode,
        attachments: Vec<String>,
    ) -> Result<QueueItem, ClientError> {
        let engine = self.welcome.protocol_version;
        if !attachments.is_empty() && engine.minor < ATTACHMENTS_SINCE_MINOR {
            return Err(ClientError::UnsupportedVersion {
                message: format!(
                    "the engine speaks protocol {engine}; attachments need 1.{ATTACHMENTS_SINCE_MINOR} or newer"
                ),
            });
        }
        self.call(Call::SessionsSend(SendMessage {
            id,
            text: text.into(),
            steer: delivery.is_steer(),
            delivery: Some(delivery),
            attachments,
            client_message_id: None,
            comments: Vec::new(),
        }))
        .await
    }

    /// [`send_as`](Self::send_as) under the client's own id of the message
    /// (protocol 1.12). Safe to repeat after a lost answer, a timeout or a
    /// reconnect: the same `client_message_id` for the same session queues
    /// the message once, and a repeat is answered with the stored message and
    /// `already_accepted: true`. Make one id per message (a new UUID) and
    /// keep it for its repeats.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when the
    /// engine is older than 1.12 (it would queue a repeat again); `conflict`
    /// when the id already names another message of the session.
    pub async fn send_once(
        &self,
        id: SessionId,
        text: impl Into<String>,
        delivery: DeliveryMode,
        attachments: Vec<String>,
        client_message_id: impl Into<String>,
    ) -> Result<SentItem, ClientError> {
        self.require_minor(SEND_ONCE_SINCE_MINOR, "a repeatable sessions.send")?;
        self.call(Call::SessionsSend(SendMessage {
            id,
            text: text.into(),
            steer: delivery.is_steer(),
            delivery: Some(delivery),
            attachments,
            client_message_id: Some(client_message_id.into()),
            comments: Vec::new(),
        }))
        .await
    }

    /// Send the desktop draft and its ordered native selections under one repeatable id (1.60).
    ///
    /// # Errors
    /// Fails before sending for an old engine, an invalid operation id, or an invalid pick count.
    pub async fn send_picked(
        &self,
        message: SendMessage,
        picks: Vec<crate::PreviewPickedElement>,
    ) -> Result<SentItem, ClientError> {
        self.require_minor(
            crate::protocol::call::SEND_PICKED_SINCE_MINOR,
            "sessions.send_picked",
        )?;
        if picks.iter().any(crate::PreviewPickedElement::has_details) {
            self.require_minor(
                crate::PICK_DETAILS_SINCE_MINOR,
                "sessions.send_picked with selected markup",
            )?;
        }
        if picks.iter().any(|pick| pick.inner().is_some()) {
            self.require_minor(
                crate::PICK_FRAGMENT_SINCE_MINOR,
                "sessions.send_picked with a fragment",
            )?;
        }
        let request = crate::SendPicked { message, picks };
        request.operation_id().map_err(ClientError::Rpc)?;
        self.call(Call::SessionsSendPicked(request)).await
    }

    /// Fails before anything is sent when the engine is older than 1.`minor`.
    fn require_minor(&self, minor: u32, what: &str) -> Result<(), ClientError> {
        let engine = self.welcome.protocol_version;
        if engine.minor < minor {
            return Err(ClientError::UnsupportedVersion {
                message: format!(
                    "the engine speaks protocol {engine}; {what} needs 1.{minor} or newer"
                ),
            });
        }
        Ok(())
    }

    /// `queue.steer`: make a waiting message go into the running turn.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.7.
    pub async fn steer_queued(&self, item_id: QueueItemId) -> Result<QueueItem, ClientError> {
        self.require_minor(STEER_SINCE_MINOR, "queue.steer")?;
        self.call(Call::QueueSteer(QueueItemRef { item_id })).await
    }

    /// `sessions.configure`: change model, effort, permission mode or MCP profile.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.7.
    pub async fn configure(
        &self,
        id: SessionId,
        settings: SessionSettings,
    ) -> Result<Configured, ClientError> {
        self.require_minor(STEER_SINCE_MINOR, "sessions.configure")?;
        self.call(Call::SessionsConfigure(ConfigureSession { id, settings }))
            .await
    }

    /// `models.list`: the models of `agent` and their effort levels.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.7.
    pub async fn models(&self, agent: AgentKind) -> Result<ModelList, ClientError> {
        self.require_minor(STEER_SINCE_MINOR, "models.list")?;
        self.call(Call::ModelsList(ModelsQuery {
            agent,
            provider: None,
        }))
        .await
    }

    /// `modes.list`: the permission modes of `agent`, strictest first.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.15,
    /// before anything is sent.
    pub async fn modes(&self, agent: AgentKind) -> Result<ModeList, ClientError> {
        self.require_minor(MODES_SINCE_MINOR, "modes.list")?;
        self.call(Call::ModesList(ModesQuery { agent })).await
    }

    /// `commands.list` for a session.
    pub async fn commands(&self, session_id: SessionId) -> Result<CommandList, ClientError> {
        self.call(Call::CommandsList(CommandsQuery {
            session_id: Some(session_id),
            cwd: None,
        }))
        .await
    }

    /// `attachments.put`.
    pub async fn put_attachment(&self, put: PutAttachment) -> Result<Attachment, ClientError> {
        self.call(Call::AttachmentsPut(put)).await
    }

    /// `attachments.delete`.
    pub async fn delete_attachment(
        &self,
        session_id: SessionId,
        id: String,
    ) -> Result<bool, ClientError> {
        self.call(Call::AttachmentsDelete(AttachmentRef { session_id, id }))
            .await
    }

    /// `agents.list`.
    pub async fn agents(&self) -> Result<Vec<AgentInfo>, ClientError> {
        self.call(Call::AgentsList).await
    }

    /// `sessions.interrupt`.
    pub async fn interrupt(&self, id: SessionId) -> Result<(), ClientError> {
        self.interrupt_with(id, false).await
    }

    /// `sessions.interrupt`, with the queue going on after the stop when
    /// `resume_queue` is set.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent for
    /// `resume_queue` and an engine older than 1.7: it would pause the
    /// queue instead.
    pub async fn interrupt_with(
        &self,
        id: SessionId,
        resume_queue: bool,
    ) -> Result<(), ClientError> {
        if resume_queue {
            self.require_minor(STEER_SINCE_MINOR, "resume_queue")?;
        }
        self.call(Call::SessionsInterrupt(InterruptSession {
            id,
            resume_queue,
        }))
        .await
    }

    /// `requests.list`: requests of agents waiting for the user, oldest
    /// first; only those of `session_id` when given.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.8.
    pub async fn requests(
        &self,
        session_id: Option<SessionId>,
    ) -> Result<Vec<navak_core::request::PendingRequest>, ClientError> {
        self.require_minor(REQUESTS_SINCE_MINOR, "requests.list")?;
        self.call(Call::RequestsList(crate::RequestsQuery { session_id }))
            .await
    }

    /// `requests.answer`: answer a request of an agent. A request answered
    /// or closed meanwhile fails with `conflict`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.8.
    pub async fn answer_request(
        &self,
        request_id: navak_core::request::RequestId,
        answer: navak_core::request::RequestAnswer,
    ) -> Result<(), ClientError> {
        self.require_minor(REQUESTS_SINCE_MINOR, "requests.answer")?;
        self.call(Call::RequestsAnswer(crate::AnswerRequest {
            request_id,
            answer,
            remember: None,
        }))
        .await
    }

    /// `requests.answer` that also keeps a tool rule of Navak's for calls like this
    /// one, in `scope`: the narrowest rule that covers the request. A request no narrow
    /// rule can cover (an outward command, one Navak cannot read) fails with
    /// `bad_request` and stays open.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.27.
    pub async fn answer_request_remembering(
        &self,
        request_id: navak_core::request::RequestId,
        answer: navak_core::request::RequestAnswer,
        scope: crate::RememberScope,
    ) -> Result<(), ClientError> {
        self.require_minor(RULES_SINCE_MINOR, "requests.answer with remember")?;
        self.call(Call::RequestsAnswer(crate::AnswerRequest {
            request_id,
            answer,
            remember: Some(scope),
        }))
        .await
    }

    /// `rules.list`: every tool rule, broken ones with their problem.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.27.
    pub async fn rules_list(&self) -> Result<crate::RuleList, ClientError> {
        self.require_minor(RULES_SINCE_MINOR, "rules.list")?;
        self.call(Call::RulesList).await
    }

    /// `rules.save`: add or replace the owner's tool rules from a rule file.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.27; the engine's
    /// `bad_request` for a text that does not load whole.
    pub async fn rules_save(&self, text: String) -> Result<crate::RulesSaved, ClientError> {
        self.require_minor(RULES_SINCE_MINOR, "rules.save")?;
        self.call(Call::RulesSave(crate::SaveRules { text })).await
    }

    /// `rules.delete`: delete one of the owner's tool rules.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.27; `not_found`
    /// for an id the owner's rules do not have.
    pub async fn rules_delete(&self, id: String) -> Result<(), ClientError> {
        self.require_minor(RULES_SINCE_MINOR, "rules.delete")?;
        self.call(Call::RulesDelete(crate::DeleteRule { id })).await
    }

    /// `rules.test`: what would happen to a call and why.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.27.
    pub async fn rules_test(
        &self,
        test: crate::TestRule,
    ) -> Result<crate::RuleTestResult, ClientError> {
        self.require_minor(RULES_SINCE_MINOR, "rules.test")?;
        self.call(Call::RulesTest(Box::new(test))).await
    }

    /// `requests.input`: the whole tool input of a waiting request, for one
    /// whose announcement left it out (`input: null`). Added in protocol
    /// 1.13.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when the
    /// engine is older than 1.13; the engine's `not_found` when the request
    /// is not waiting any more, `too_large` when the input is larger than
    /// [`navak_core::request::MAX_REQUEST_FULL_INPUT_BYTES`].
    pub async fn request_input(
        &self,
        request_id: navak_core::request::RequestId,
    ) -> Result<crate::RequestInput, ClientError> {
        self.require_minor(REQUEST_INPUT_SINCE_MINOR, "requests.input")?;
        self.call(Call::RequestsInput(crate::RequestInputQuery { request_id }))
            .await
    }

    /// `sessions.sleep`.
    pub async fn sleep(&self, id: SessionId) -> Result<(), ClientError> {
        self.call(Call::SessionsSleep(SessionRef { id })).await
    }

    /// `sessions.kill`: kills the session's processes now and answers once
    /// they are gone. Added in protocol 1.11.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when the
    /// engine is older than 1.11.
    pub async fn kill(&self, id: SessionId) -> Result<KillOutcome, ClientError> {
        self.require_minor(KILL_SINCE_MINOR, "sessions.kill")?;
        self.call(Call::SessionsKill(SessionRef { id })).await
    }

    /// `sessions.delete`.
    pub async fn delete_session(&self, id: SessionId) -> Result<(), ClientError> {
        self.call(Call::SessionsDelete(SessionRef { id })).await
    }

    /// `queue.list`: the queue with its history. From an engine 1.13 on,
    /// only the newest history that fits one reply (see
    /// [`queue_recent`](Self::queue_recent), which says when some was left
    /// out).
    pub async fn queue(&self, session_id: SessionId) -> Result<Vec<QueueItem>, ClientError> {
        self.call(Call::QueueList(QueueRef {
            session_id,
            open_only: None,
        }))
        .await
    }

    /// `queue.list` with `open_only: true`: only the items still open
    /// (sending, waiting), the engine reading nothing else. Added in
    /// protocol 1.13.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when the
    /// engine is older than 1.13 (it would send the whole history).
    pub async fn queue_open(&self, session_id: SessionId) -> Result<Vec<QueueItem>, ClientError> {
        self.require_minor(QUEUE_VIEW_SINCE_MINOR, "queue.list with open_only")?;
        let list: crate::QueueList = self
            .call(Call::QueueList(QueueRef {
                session_id,
                open_only: Some(true),
            }))
            .await?;
        Ok(list.items)
    }

    /// `queue.list` with `open_only: false`: the queue with as much recent
    /// history as one reply carries, and whether older history was left
    /// out. Added in protocol 1.13.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when the
    /// engine is older than 1.13.
    pub async fn queue_recent(
        &self,
        session_id: SessionId,
    ) -> Result<crate::QueueList, ClientError> {
        self.require_minor(QUEUE_VIEW_SINCE_MINOR, "queue.list with open_only")?;
        self.call(Call::QueueList(QueueRef {
            session_id,
            open_only: Some(false),
        }))
        .await
    }

    /// `queue.edit`.
    pub async fn edit_queued(
        &self,
        item_id: QueueItemId,
        text: impl Into<String>,
    ) -> Result<QueueItem, ClientError> {
        self.call(Call::QueueEdit(EditQueueItem {
            item_id,
            text: text.into(),
        }))
        .await
    }

    /// `queue.move`.
    pub async fn move_queued(
        &self,
        item_id: QueueItemId,
        position: i64,
    ) -> Result<QueueItem, ClientError> {
        self.call(Call::QueueMove(MoveQueueItem { item_id, position }))
            .await
    }

    /// `queue.cancel`.
    pub async fn cancel_queued(&self, item_id: QueueItemId) -> Result<QueueItem, ClientError> {
        self.call(Call::QueueCancel(QueueItemRef { item_id })).await
    }

    /// `queue.resume`: resume delivery of a paused queue.
    pub async fn resume_queue(&self, id: SessionId) -> Result<(), ClientError> {
        self.call(Call::QueueResume(SessionRef { id })).await
    }

    /// `sessions.runtime`: whether the queue is paused and whether the session
    /// waits for a process slot.
    pub async fn session_runtime(&self, id: SessionId) -> Result<SessionRuntime, ClientError> {
        self.call(Call::SessionsRuntime(SessionRef { id })).await
    }

    /// `sessions.summaries`: one page of the session list.
    pub async fn session_summaries(
        &self,
        query: ListSummaries,
    ) -> Result<SummaryPage, ClientError> {
        self.call(Call::SessionsSummaries(query)).await
    }

    /// `sessions.pin`: pin or unpin.
    pub async fn pin_session(&self, id: SessionId, pinned: bool) -> Result<Session, ClientError> {
        self.call(Call::SessionsPin(PinSession { id, pinned }))
            .await
    }

    /// `sessions.archive`: into the archive or back.
    pub async fn archive_session(
        &self,
        id: SessionId,
        archived: bool,
    ) -> Result<Session, ClientError> {
        self.call(Call::SessionsArchive(ArchiveSession { id, archived }))
            .await
    }

    /// `sessions.rename`: the user's own title, or `None` for the automatic one.
    pub async fn rename_session(
        &self,
        id: SessionId,
        title: Option<String>,
    ) -> Result<Session, ClientError> {
        self.call(Call::SessionsRename(RenameSession { id, title }))
            .await
    }

    /// `sessions.mark_read`: the user has seen the last turn.
    pub async fn mark_read(&self, id: SessionId) -> Result<Session, ClientError> {
        self.call(Call::SessionsMarkRead(SessionRef { id })).await
    }

    /// `summaries.subscribe`: receive changes of the session list.
    pub async fn subscribe_summaries(&self) -> Result<(), ClientError> {
        self.call(Call::SummariesSubscribe).await
    }

    /// `summaries.unsubscribe`.
    pub async fn unsubscribe_summaries(&self) -> Result<(), ClientError> {
        self.call(Call::SummariesUnsubscribe).await
    }

    /// `engine.subscribe`: receive the engine-wide events (the outbox of every session,
    /// limits, schedule, rules, notices, MCP servers) without an open feed.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.28.
    pub async fn subscribe_engine(&self) -> Result<(), ClientError> {
        self.require_minor(ENGINE_EVENTS_SINCE_MINOR, "engine.subscribe")?;
        self.call(Call::EngineSubscribe).await
    }

    /// `engine.unsubscribe`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.28.
    pub async fn unsubscribe_engine(&self) -> Result<(), ClientError> {
        self.require_minor(ENGINE_EVENTS_SINCE_MINOR, "engine.unsubscribe")?;
        self.call(Call::EngineUnsubscribe).await
    }

    /// `events.subscribe`: one session, or every session when `None`.
    pub async fn subscribe(&self, session_id: Option<SessionId>) -> Result<(), ClientError> {
        self.call(Call::EventsSubscribe(Subscription { session_id }))
            .await
    }

    /// `events.unsubscribe`: one session, or every session when `None`.
    /// Changes of the session list keep coming until `summaries.unsubscribe`.
    pub async fn unsubscribe(&self, session_id: Option<SessionId>) -> Result<(), ClientError> {
        self.call(Call::EventsUnsubscribe(Subscription { session_id }))
            .await
    }

    /// `events.resume`: receive `session_id`'s events after `after` (from
    /// now when `None`), the missed ones first. Added in protocol 1.5.
    pub async fn resume_events(
        &self,
        session_id: SessionId,
        after: Option<StreamPosition>,
    ) -> Result<Resumed, ClientError> {
        self.call(Call::EventsResume(ResumeEvents { session_id, after }))
            .await
    }

    /// [`Client::resume_events`] that keeps reading `events` while it waits,
    /// and returns the events that arrived meanwhile in order.
    ///
    /// The replay comes before the answer on the same connection, so a
    /// replay longer than the event buffer would stall the plain call: the
    /// buffer fills, the reader waits, and the answer is never read.
    pub async fn resume_events_draining(
        &self,
        events: &mut EventStream,
        session_id: SessionId,
        after: Option<StreamPosition>,
    ) -> Result<(Resumed, Vec<Event>), ClientError> {
        let call = self.resume_events(session_id, after);
        tokio::pin!(call);
        let mut arrived = Vec::new();
        let mut open = true;
        loop {
            tokio::select! {
                biased;
                event = events.next(), if open => match event {
                    Some(event) => arrived.push(event),
                    None => open = false,
                },
                resumed = &mut call => {
                    // Whatever was queued before the answer belongs to the
                    // replay; take it now so the caller sees it in order.
                    while let Ok((event, _)) = events.rx.try_recv() {
                        arrived.push(event);
                    }
                    return resumed.map(|resumed| (resumed, arrived));
                }
            }
        }
    }

    /// `sessions.transcript`: the page before `before`, or the newest page.
    /// Added in protocol 1.5.
    pub async fn transcript(
        &self,
        id: SessionId,
        before: Option<String>,
        limit: u32,
    ) -> Result<TranscriptPage, ClientError> {
        self.call(Call::SessionsTranscript(TranscriptQuery {
            id,
            before,
            limit,
        }))
        .await
    }

    /// `sessions.tool_output`: the whole output of one tool call. Added in protocol 1.5.
    pub async fn tool_output(
        &self,
        id: SessionId,
        tool_use_id: String,
    ) -> Result<ToolOutput, ClientError> {
        self.call(Call::SessionsToolOutput(ToolOutputQuery {
            id,
            tool_use_id,
        }))
        .await
    }

    /// `sessions.image`: the bytes of one picture. Added in protocol 1.5.
    pub async fn image(&self, id: SessionId, image_id: String) -> Result<ImageData, ClientError> {
        self.call(Call::SessionsImage(ImageQuery {
            id,
            image_id,
            as_file: false,
        }))
        .await
    }

    /// `sessions.image` with `as_file`: where the picture lies on the
    /// engine's disk, instead of its bytes. Only for a client on the same
    /// machine and user as the engine. Added in protocol 1.10.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] before anything is sent when the
    /// engine is older than 1.10 (it would send the bytes instead).
    pub async fn image_file(
        &self,
        id: SessionId,
        image_id: String,
    ) -> Result<ImageFile, ClientError> {
        self.require_minor(IMAGE_FILE_SINCE_MINOR, "sessions.image as a file")?;
        self.call(Call::SessionsImage(ImageQuery {
            id,
            image_id,
            as_file: true,
        }))
        .await
    }

    /// `history.rescan`.
    pub async fn rescan_history(&self) -> Result<RescanSummary, ClientError> {
        self.call(Call::HistoryRescan).await
    }

    /// `resources.snapshot`.
    pub async fn resources(&self) -> Result<ResourceSnapshot, ClientError> {
        self.call(Call::ResourcesSnapshot).await
    }

    /// `mcp.status`.
    pub async fn mcp_status(&self) -> Result<McpStatus, ClientError> {
        self.call(Call::McpStatus).await
    }

    /// `mcp.restart`, waiting up to [`MCP_RESTART_TIMEOUT`] for the server to start.
    pub async fn mcp_restart(&self, server: ServerName) -> Result<(), ClientError> {
        self.call_with_timeout(
            Call::McpRestart(McpServerRef { server }),
            MCP_RESTART_TIMEOUT,
        )
        .await
    }

    /// `mcp.stop`.
    pub async fn mcp_stop(&self, server: ServerName) -> Result<(), ClientError> {
        self.call(Call::McpStop(McpServerRef { server })).await
    }

    /// `mcp.release`: whether `client` held the server.
    pub async fn mcp_release(
        &self,
        server: ServerName,
        client: impl Into<String>,
    ) -> Result<bool, ClientError> {
        self.call(Call::McpRelease(McpRelease {
            server,
            client: client.into(),
        }))
        .await
    }

    /// `mcp.calls`.
    pub async fn mcp_calls(&self, filter: McpCalls) -> Result<Vec<CallRecord>, ClientError> {
        self.call(Call::McpCalls(filter)).await
    }

    /// `mcp.reload`.
    pub async fn mcp_reload(&self) -> Result<McpReloadSummary, ClientError> {
        self.call(Call::McpReload(None)).await
    }

    /// `mcp.reload` with `confirm`: the servers the last reload held are approved, their
    /// rules and secrets carry over to the new program. `base` is the `fingerprint` of the
    /// summary that listed them; refused with `changed` if the file is no longer that one.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.37.
    pub async fn mcp_reload_confirmed(
        &self,
        base: impl Into<String>,
    ) -> Result<McpReloadSummary, ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.reload with confirm")?;
        self.call(Call::McpReload(Some(crate::McpReloadParams {
            confirm: true,
            base: Some(base.into()),
        })))
        .await
    }

    /// `mcp.profiles`.
    pub async fn mcp_profiles(&self) -> Result<McpProfiles, ClientError> {
        self.call(Call::McpProfiles).await
    }

    /// `mcp.import`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] with `claude_code` for an engine older than 1.43:
    /// it would ignore the flag and run the plain import.
    pub async fn mcp_import(&self, import: McpImport) -> Result<McpImportSummary, ClientError> {
        if import.claude_code || import.preview_token.is_some() {
            self.require_minor(MCP_IMPORT_CLAUDE_SINCE_MINOR, "mcp.import")?;
        }
        self.call(Call::McpImport(import)).await
    }

    /// `mcp.secret.set`.
    pub async fn mcp_secret_set(
        &self,
        server: ServerName,
        name: impl Into<String>,
        value: SecretValue,
    ) -> Result<(), ClientError> {
        self.call(Call::McpSecretSet(McpSecretSet {
            server,
            name: name.into(),
            value,
            confirm: false,
        }))
        .await
    }

    /// `mcp.secret.set` with `confirm`: the owner approves the server's program, which was
    /// approved automatically, and the secret is stored for it.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.37.
    pub async fn mcp_secret_set_confirmed(
        &self,
        server: ServerName,
        name: impl Into<String>,
        value: SecretValue,
    ) -> Result<(), ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.secret.set with confirm")?;
        self.call(Call::McpSecretSet(McpSecretSet {
            server,
            name: name.into(),
            value,
            confirm: true,
        }))
        .await
    }

    /// `mcp.secret.remove`: whether the secret existed.
    pub async fn mcp_secret_remove(
        &self,
        server: ServerName,
        name: impl Into<String>,
    ) -> Result<bool, ClientError> {
        self.call(Call::McpSecretRemove(McpSecretName {
            server,
            name: name.into(),
        }))
        .await
    }

    /// `mcp.config`.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.37, like the
    /// methods below up to [`Self::mcp_sessions`].
    pub async fn mcp_config(&self) -> Result<crate::McpConfigView, ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.config")?;
        self.call(Call::McpConfig).await
    }

    /// `mcp.server.add`. Waits as long as [`Self::mcp_restart`]: a server being replaced
    /// lets its running calls finish first.
    pub async fn mcp_server_add(
        &self,
        save: crate::McpServerSave,
    ) -> Result<crate::McpConfigApplied, ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.server.add")?;
        self.call_with_timeout(Call::McpServerAdd(save), MCP_RESTART_TIMEOUT)
            .await
    }

    /// `mcp.server.update`.
    pub async fn mcp_server_update(
        &self,
        save: crate::McpServerSave,
    ) -> Result<crate::McpConfigApplied, ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.server.update")?;
        self.call_with_timeout(Call::McpServerUpdate(save), MCP_RESTART_TIMEOUT)
            .await
    }

    /// `mcp.server.remove`.
    pub async fn mcp_server_remove(
        &self,
        remove: crate::McpServerRemove,
    ) -> Result<crate::McpConfigApplied, ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.server.remove")?;
        self.call_with_timeout(Call::McpServerRemove(remove), MCP_RESTART_TIMEOUT)
            .await
    }

    /// `mcp.profile.set`.
    pub async fn mcp_profile_set(
        &self,
        set: crate::McpProfileSet,
    ) -> Result<crate::McpConfigApplied, ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.profile.set")?;
        self.call_with_timeout(Call::McpProfileSet(set), MCP_RESTART_TIMEOUT)
            .await
    }

    /// `mcp.profile.remove`.
    pub async fn mcp_profile_remove(
        &self,
        remove: crate::McpProfileRemove,
    ) -> Result<crate::McpConfigApplied, ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.profile.remove")?;
        self.call_with_timeout(Call::McpProfileRemove(remove), MCP_RESTART_TIMEOUT)
            .await
    }

    /// `mcp.session.profile`.
    pub async fn mcp_session_profile(
        &self,
        session_id: SessionId,
        profile: impl Into<String>,
    ) -> Result<crate::McpSessionApplied, ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.session.profile")?;
        self.call(Call::McpSessionProfile(crate::McpSessionProfile {
            session_id,
            profile: profile.into(),
        }))
        .await
    }

    /// `mcp.sessions`.
    pub async fn mcp_sessions(&self) -> Result<Vec<crate::McpSessionView>, ClientError> {
        self.require_minor(MCP_EDIT_SINCE_MINOR, "mcp.sessions")?;
        self.call(Call::McpSessions).await
    }

    /// `resources.kill`: end one process of a session's tree. `created_at` as the
    /// snapshot reported it; `None` uses the engine's last snapshot.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.38, like the
    /// `replies_*` methods below.
    pub async fn kill_process(
        &self,
        session_id: SessionId,
        pid: u32,
        created_at: Option<u64>,
    ) -> Result<(), ClientError> {
        self.require_minor(REPLIES_SINCE_MINOR, "resources.kill")?;
        self.call(Call::ResourcesKill(crate::KillProcess {
            session_id,
            pid,
            created_at,
        }))
        .await
    }

    /// `replies.start`.
    pub async fn replies_start(
        &self,
        session_id: SessionId,
        draft: crate::ReplyDraft,
    ) -> Result<crate::ReplyView, ClientError> {
        self.require_minor(REPLIES_SINCE_MINOR, "replies.start")?;
        self.call(Call::RepliesStart(crate::StartReply { session_id, draft }))
            .await
    }

    /// `replies.advance`.
    pub async fn replies_advance(
        &self,
        reply_id: String,
        action: crate::ReplyAction,
    ) -> Result<crate::ReplyView, ClientError> {
        self.require_minor(REPLIES_SINCE_MINOR, "replies.advance")?;
        self.call(Call::RepliesAdvance(crate::AdvanceReply {
            reply_id,
            action,
        }))
        .await
    }

    /// `replies.get`.
    pub async fn replies_get(&self, reply_id: String) -> Result<crate::ReplyView, ClientError> {
        self.require_minor(REPLIES_SINCE_MINOR, "replies.get")?;
        self.call(Call::RepliesGet(crate::ReplyRef { reply_id }))
            .await
    }

    /// `replies.list`.
    pub async fn replies_list(
        &self,
        session_id: Option<SessionId>,
    ) -> Result<Vec<crate::ReplyView>, ClientError> {
        self.require_minor(REPLIES_SINCE_MINOR, "replies.list")?;
        self.call(Call::RepliesList(crate::ListReplies { session_id }))
            .await
    }

    /// `resources.subscribe`: `resources.update` events every `interval_ms` (the
    /// engine's default when `None`) until `resources.unsubscribe` or the connection ends.
    ///
    /// # Errors
    /// [`ClientError::UnsupportedVersion`] for an engine older than 1.40, like the
    /// `compat_*`, `gh_*` and `codex_config_write` methods below.
    pub async fn resources_subscribe(&self, interval_ms: Option<u32>) -> Result<(), ClientError> {
        self.require_minor(TAILS_SINCE_MINOR, "resources.subscribe")?;
        self.call(Call::ResourcesSubscribe(crate::ResourcesSubscribe {
            interval_ms,
        }))
        .await
    }

    /// `resources.unsubscribe`.
    pub async fn resources_unsubscribe(&self) -> Result<(), ClientError> {
        self.require_minor(TAILS_SINCE_MINOR, "resources.unsubscribe")?;
        self.call(Call::ResourcesUnsubscribe).await
    }

    /// `compat.status`.
    pub async fn compat_status(&self) -> Result<crate::CompatStatus, ClientError> {
        self.require_minor(TAILS_SINCE_MINOR, "compat.status")?;
        self.call(Call::CompatStatus).await
    }

    /// `compat.check`: runs the check now and answers once it ended.
    pub async fn compat_check(&self) -> Result<crate::CompatStatus, ClientError> {
        self.require_minor(TAILS_SINCE_MINOR, "compat.check")?;
        self.call(Call::CompatCheck).await
    }

    /// `gh.pr_view`.
    pub async fn gh_pr_view(
        &self,
        session_id: SessionId,
        number: Option<u32>,
    ) -> Result<crate::GhPr, ClientError> {
        self.require_minor(TAILS_SINCE_MINOR, "gh.pr_view")?;
        self.call(Call::GhPrView(crate::GhPrView { session_id, number }))
            .await
    }

    /// `gh.pr_create`: the entry that waits in the outbox.
    pub async fn gh_pr_create(
        &self,
        create: crate::GhPrCreate,
    ) -> Result<navak_core::outbox::OutboxEntry, ClientError> {
        self.require_minor(TAILS_SINCE_MINOR, "gh.pr_create")?;
        self.call(Call::GhPrCreate(create)).await
    }

    /// `gh.push`: the entry that waits in the outbox.
    pub async fn gh_push(
        &self,
        push: crate::GhPush,
    ) -> Result<navak_core::outbox::OutboxEntry, ClientError> {
        self.require_minor(TAILS_SINCE_MINOR, "gh.push")?;
        self.call(Call::GhPush(push)).await
    }

    /// `codex.config.write`.
    pub async fn codex_config_write(
        &self,
        edits: Vec<crate::CodexConfigEdit>,
    ) -> Result<crate::CodexConfigWritten, ClientError> {
        self.require_minor(TAILS_SINCE_MINOR, "codex.config.write")?;
        self.call(Call::CodexConfigWrite(crate::CodexConfigWrite { edits }))
            .await
    }

    /// `mcp.secret.list`.
    pub async fn mcp_secret_list(
        &self,
        server: Option<ServerName>,
    ) -> Result<Vec<McpSecretName>, ClientError> {
        self.call(Call::McpSecretList(McpSecretList { server }))
            .await
    }
}

/// Who owns the object behind a handle; replaced in tests.
type ObjectOwner = fn(BorrowedHandle<'_>) -> Result<Sid, navak_win::Error>;

async fn open_pipe(pipe: &str, timeout: Duration) -> Result<NamedPipeClient, ClientError> {
    open_pipe_checked(pipe, timeout, navak_win::pipe_owner::object_owner).await
}

/// Opens the pipe and makes sure this user made it before the caller sends anything: the
/// pipe name is predictable, and another user of the machine could create it first to
/// collect what the window sends, secrets included.
async fn open_pipe_checked(
    pipe: &str,
    timeout: Duration,
    owner_of: ObjectOwner,
) -> Result<NamedPipeClient, ClientError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match navak_win::pipe_owner::client_options().open(pipe) {
            Ok(client) => {
                check_owner(pipe, client.as_handle(), owner_of)?;
                return Ok(client);
            }
            Err(err) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => {
                return Err(ClientError::EngineNotRunning {
                    pipe: pipe.to_owned(),
                });
            }
            // Every instance is taken for a moment; the engine creates the next
            // one right after accepting, so a short retry is enough.
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(ClientError::Busy {
                        pipe: pipe.to_owned(),
                    });
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(source) => {
                return Err(ClientError::Connect {
                    pipe: pipe.to_owned(),
                    source,
                });
            }
        }
    }
}

/// Fails unless the pipe behind `handle` is owned by this user. On failure the caller drops
/// the pipe, closing it with nothing written.
///
/// The owner of the pipe object is checked, not the user of the process the system names as
/// the server: that process id can outlive the process that created the pipe and be reused
/// by any process of this user, while another user cannot make this user the owner.
fn check_owner(
    pipe: &str,
    handle: BorrowedHandle<'_>,
    owner_of: ObjectOwner,
) -> Result<(), ClientError> {
    let unverified = |source| ClientError::ServerUnverified {
        pipe: pipe.to_owned(),
        source,
    };
    let owner = owner_of(handle).map_err(unverified)?;
    if !navak_win::pipe_owner::is_owned_by_current_user(&owner).map_err(unverified)? {
        return Err(ClientError::ForeignServer {
            pipe: pipe.to_owned(),
            owner: owner.to_string(),
        });
    }
    Ok(())
}

/// The only writer of the pipe, so concurrent calls never interleave lines and a
/// cancelled call never leaves half a line behind.
async fn write_loop(mut writer: WriteHalf<NamedPipeClient>, mut rx: mpsc::Receiver<Vec<u8>>) {
    while let Some(line) = rx.recv().await {
        if let Err(err) = writer.write_all(&line).await {
            tracing::debug!(error = %err, "engine write failed");
            return;
        }
    }
}

async fn read_loop(read_half: ReadHalf<NamedPipeClient>, shared: Arc<Shared>) {
    let mut reader = BufReader::new(read_half);
    let mut buf = Vec::new();
    loop {
        match read_frame(&mut reader, &mut buf, shared.max_frame_bytes).await {
            Ok(true) => {}
            Ok(false) => break,
            Err(err) => {
                tracing::warn!(error = %err, "engine connection failed");
                break;
            }
        }
        let frame_size = buf.len();
        let parsed = ServerMessage::from_json(&buf);
        release_long_frame(&mut buf);
        let message = match parsed {
            Ok(message) => message,
            Err(err) => {
                tracing::warn!(error = %err, "skipping a line the client cannot parse");
                continue;
            }
        };
        match message {
            ServerMessage::Response(response) => {
                let waiter = shared.lock().pending.remove(&response.id);
                match waiter {
                    // The caller may have timed out meanwhile; nothing to do then.
                    Some(waiter) => {
                        let _ = waiter.send(response.outcome);
                    }
                    None => {
                        tracing::warn!(
                            id = response.id,
                            outcome = late_outcome(&response.outcome),
                            "response without a pending call"
                        );
                    }
                }
            }
            ServerMessage::Event(event) => {
                let sink = shared.lock().events.clone();
                if let Some(sink) = sink
                    && sink.send((event, frame_size)).await.is_err()
                {
                    // The stream was dropped; stop forwarding until a new one appears.
                    let mut state = shared.lock();
                    if state.events.as_ref().is_some_and(|s| s.same_channel(&sink)) {
                        state.events = None;
                    }
                }
            }
        }
    }
    shared.close();
}

fn invalid_dictation_reply() -> ClientError {
    ClientError::Decode {
        method: "voice.dictate",
        source: serde::de::Error::custom("invalid state of local dictation"),
    }
}

#[cfg(test)]
#[path = "client/dictation_tests.rs"]
mod dictation_tests;

/// What the log says about a response nobody waits for any more (its call
/// timed out): only whether it succeeded and the error code. Its body may be
/// a transcript, a tool's output or a picture, which stay out of logs.
fn late_outcome(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Result(_) => "result".to_owned(),
        Outcome::Error(err) => format!("error {:?}", err.code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `S-1-5-18`, LocalSystem: an owner no test pipe has.
    fn local_system(_: BorrowedHandle<'_>) -> Result<Sid, navak_win::Error> {
        Ok(Sid::from_bytes(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]).unwrap())
    }

    /// `S-1-5-32-544`, BUILTIN\Administrators.
    fn administrators(_: BorrowedHandle<'_>) -> Result<Sid, navak_win::Error> {
        Ok(Sid::from_bytes(&[1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x20, 2, 0, 0]).unwrap())
    }

    fn unique_pipe(test: &str) -> String {
        format!(r"\\.\pipe\navak-ipc-client-{}-{test}", std::process::id())
    }

    #[tokio::test]
    async fn a_client_should_refuse_a_pipe_served_by_another_user_and_send_nothing() {
        use tokio::io::AsyncReadExt as _;

        let name = unique_pipe("foreign");
        let mut server = crate::server::create_instance(&name, true).unwrap();
        let received = tokio::spawn(async move {
            server.connect().await.unwrap();
            let mut got = Vec::new();
            // A closed client reads as the end of the pipe or as a broken pipe.
            let _ = server.read_to_end(&mut got).await;
            got
        });

        let err = open_pipe_checked(&name, Duration::from_secs(1), local_system)
            .await
            .map(drop)
            .unwrap_err();
        let got = tokio::time::timeout(Duration::from_secs(5), received)
            .await
            .unwrap()
            .unwrap();

        assert!(
            matches!(&err, ClientError::ForeignServer { owner, .. } if owner == "S-1-5-18"),
            "{err}"
        );
        assert!(got.is_empty(), "the server got {} bytes", got.len());
    }

    /// The Administrators group is the default owner of everything an elevated process of
    /// any administrator creates, so a pipe it owns is refused like any other user's.
    #[tokio::test]
    async fn a_client_should_refuse_a_pipe_owned_by_the_administrators_group() {
        let name = unique_pipe("administrators");
        let _server = crate::server::create_instance(&name, true).unwrap();

        let err = open_pipe_checked(&name, Duration::from_secs(1), administrators)
            .await
            .map(drop)
            .unwrap_err();

        assert!(
            matches!(&err, ClientError::ForeignServer { owner, .. } if owner == "S-1-5-32-544"),
            "{err}"
        );
    }

    /// The check reads the owner of the object itself. A test cannot create a pipe owned by
    /// another user, so a system file stands in: it belongs to TrustedInstaller and, having
    /// no server process at all, shows that no process id is consulted.
    #[test]
    fn the_check_should_refuse_an_object_another_user_owns() {
        let root = std::env::var_os("SystemRoot").unwrap();
        let file = std::fs::File::open(std::path::Path::new(&root).join(r"System32\kernel32.dll"))
            .unwrap();

        let err = check_owner(
            "test",
            file.as_handle(),
            navak_win::pipe_owner::object_owner,
        )
        .unwrap_err();

        assert!(
            matches!(&err, ClientError::ForeignServer { owner, .. } if owner.starts_with("S-1-5-80-")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_client_should_accept_a_pipe_its_own_engine_serves() {
        let name = unique_pipe("engine");
        let _server = crate::server::create_instance(&name, true).unwrap();

        let opened = open_pipe(&name, Duration::from_secs(1)).await;

        assert!(opened.is_ok(), "{:?}", opened.err());
    }

    #[test]
    fn a_late_response_should_be_logged_without_its_body() {
        let body = Outcome::Result(serde_json::json!({"items": [{"text": "SENTINEL-73"}]}));
        let failed = Outcome::Error(RpcError::not_found("SENTINEL-74"));
        assert_eq!(late_outcome(&body), "result");
        assert!(!late_outcome(&failed).contains("SENTINEL"));
    }
}

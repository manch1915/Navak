//! One ACP conversation over a pair of pipes, one session per process.
//!
//! Independent of the process, so tests drive it over in-memory pipes;
//! [`super::session::AcpSession`] puts a real process behind it.
//!
//! Everything bound for stdin goes through one queue kept with the
//! session's state, so a line is queued in the same step as the change of
//! state it stands for: a prompt and the turn it opens, an answer and the
//! closing of its request, `session/cancel` and the `cancelled` answers to
//! every open request. The order of lines on the wire is the order of those
//! steps, and a future dropped at any point leaves no half-done change. The
//! queue holds at most [`OUTBOX_LINES`] lines; a caller waits for room
//! within its own timeout.
//!
//! Two tasks run per connection:
//! - the writer takes lines from the queue and writes them to stdin in
//!   order; it ends, closing stdin, when the [`Connection`] is dropped or
//!   shut down and the queue is empty;
//! - the reader owns stdout and is the only place where the agent's side of
//!   the state changes, in the order the agent wrote it: it hands answers to
//!   the requests waiting for them (by RPC id), ends the turn when the
//!   answer to `session/prompt` comes (whether or not anyone still waits for
//!   it), translates `session/update`, opens permission requests and refuses
//!   every other request of the agent on the spot. It never waits for room
//!   in the queue: when the agent stops reading stdin and the queue is full,
//!   the connection is closed as stalled ([`STALLED`]). When stdout closes
//!   or the connection stalls, every waiting call fails, every open request
//!   is closed and a turn in progress ends, so nothing waits forever.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use navak_core::event::{AgentEvent, McpServerState, SessionInfo, clip};
use navak_core::request::{
    MAX_OPEN_REQUESTS_PER_SESSION, RequestAnswer, RequestClosed, RequestDecision,
};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, Semaphore, SemaphorePermit, mpsc, oneshot};
use tokio::task::JoinHandle;

use super::config::{Category, SessionConfig};
use super::parse::{AGENT_NOT_READING, Output, Translator};
use super::permission::{AnswerRefused, PermissionRequest, cancelled};
use super::wire::{
    AgentCapabilities, McpServer, StopReason, initialize_params, notification_line, reply_line,
    request_line,
};
use crate::codex::rpc::{
    Incoming, LineRead, Reply, RpcError, RpcId, classify, head_fields, read_bounded_line,
};
use crate::{Error, Result};

/// Largest line read from the agent by default, in bytes. A longer one is
/// skipped; its request, if any, fails or is refused.
pub const DEFAULT_MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Lines that may wait for the writer. Answers to the agent's own requests
/// that do not fit close the connection ([`STALLED`]); callers wait.
pub const OUTBOX_LINES: usize = 64;

/// Why a connection was closed when the agent stopped reading its stdin;
/// the text of the [`Error::Stdin`] calls fail with afterwards.
pub const STALLED: &str = "the agent stopped reading its input; the connection was closed";

/// Capacity of the output channel; a stalled consumer slows the reader
/// down instead of growing memory.
const OUTPUT_CHANNEL_CAPACITY: usize = 256;

/// Bytes of the stdout read buffer.
const READ_BUFFER_BYTES: usize = 64 * 1024;

/// Bytes of a method name kept in an [`Output::RequestRefused`].
const MAX_METHOD_BYTES: usize = 64;

/// JSON-RPC "invalid request".
const INVALID_REQUEST: i64 = -32600;
/// JSON-RPC "method not found".
const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC "invalid params".
const INVALID_PARAMS: i64 = -32602;

/// Why a request got no result.
#[derive(Debug)]
enum Failure {
    Rpc(RpcError),
    TooLong(usize),
}

type Waiter = oneshot::Sender<std::result::Result<Value, Failure>>;

/// What an answer means to the reader besides its result.
#[derive(Debug)]
enum Watch {
    Plain,
    /// `session/new` (no id yet), `session/load` (replay ends with the
    /// answer) or `session/resume`: the session is open.
    Opened {
        session_id: Option<String>,
        replayed: bool,
        base: Box<SessionInfo>,
    },
    /// `session/set_config_option`: the full new settings.
    Config,
}

/// A line for the writer.
struct Queued {
    line: String,
    /// Holds a place of [`OUTBOX_LINES`]; the `cancelled` answers that go
    /// with `session/cancel` do not (there are at most
    /// [`MAX_OPEN_REQUESTS_PER_SESSION`] of them).
    counted: bool,
}

/// Lines on their way to stdin.
#[derive(Default)]
struct Outbox {
    lines: VecDeque<Queued>,
    /// The connection was dropped or shut down: nothing more is queued.
    input_closed: bool,
    /// Writing failed: stdin is gone.
    writer_gone: bool,
}

// Lines carry credentials (an MCP server's token in `session/new`): only
// their count shows.
impl std::fmt::Debug for Outbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outbox")
            .field("lines", &self.lines.len())
            .field("input_closed", &self.input_closed)
            .field("writer_gone", &self.writer_gone)
            .finish()
    }
}

#[derive(Debug, Default)]
struct Shared {
    waiters: HashMap<RpcId, (Waiter, Watch)>,
    open: HashMap<RpcId, PermissionRequest>,
    translator: Translator,
    /// The id of the `session/prompt` in progress.
    prompt: Option<RpcId>,
    capabilities: Option<AgentCapabilities>,
    /// Stdout closed or the connection stalled: no answer can come any more.
    closed: bool,
    /// The agent stopped reading its stdin.
    stalled: bool,
    outbox: Outbox,
}

impl Shared {
    /// The error of a call that cannot go on.
    fn gone(&self) -> Error {
        if self.stalled {
            Error::Stdin(std::io::Error::other(STALLED))
        } else {
            Error::SessionClosed
        }
    }

    /// Whether nothing more can be sent.
    fn shut(&self) -> bool {
        self.closed || self.outbox.input_closed || self.outbox.writer_gone
    }

    fn push(&mut self, line: String, counted: bool) {
        self.outbox.lines.push_back(Queued { line, counted });
    }
}

type SharedState = Arc<Mutex<Shared>>;

fn lock(shared: &SharedState) -> std::sync::MutexGuard<'_, Shared> {
    // A panic while holding this lock cannot leave the state invalid: each
    // change is a few inserts and removes with no call that can panic.
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the callers, the reader and the writer share.
#[derive(Debug)]
struct Link {
    shared: SharedState,
    /// Free places in the queue.
    room: Semaphore,
    /// Wakes the writer.
    wake: Notify,
}

impl Link {
    /// Waits for a place in the queue.
    async fn room(&self) -> Result<SemaphorePermit<'_>> {
        match self.room.acquire().await {
            Ok(permit) => Ok(permit),
            Err(_closed) => Err(lock(&self.shared).gone()),
        }
    }

    /// Closes the input: the writer ends once the queue is written, and
    /// every caller waiting for room gives up.
    fn close_input(&self) {
        lock(&self.shared).outbox.input_closed = true;
        self.room.close();
        self.wake.notify_one();
    }
}

/// Forgets a waiter however the call ends.
struct Waiting<'a> {
    shared: &'a SharedState,
    id: RpcId,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        lock(self.shared).waiters.remove(&self.id);
    }
}

/// Closes the input when the [`Connection`] goes.
#[derive(Debug)]
struct Closer(Arc<Link>);

impl Drop for Closer {
    fn drop(&mut self) {
        self.0.close_input();
    }
}

/// A running ACP conversation.
#[derive(Debug)]
pub struct Connection {
    requester: Requester,
    reader: JoinHandle<()>,
    writer_task: JoinHandle<()>,
    closer: Closer,
}

/// Sends requests and answers on a [`Connection`] without owning it, so a
/// caller can hold it in a `'static` future. It does not keep stdin open:
/// once the connection is shut down or dropped, every call fails with
/// [`Error::SessionClosed`].
#[derive(Debug, Clone)]
pub struct Requester {
    link: Arc<Link>,
    shared: SharedState,
    outputs: mpsc::WeakSender<Output>,
    next_id: Arc<AtomicI64>,
}

/// A session the agent opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedSession {
    /// The agent's id of the session: what `session/load` and
    /// `session/resume` name later.
    pub session_id: String,
    /// Its settings.
    pub config: SessionConfig,
}

impl Connection {
    /// Starts the reader and writer tasks on the current Tokio runtime.
    /// Lines longer than `max_line_bytes` are skipped.
    pub fn start(
        stdin: impl AsyncWrite + Unpin + Send + 'static,
        stdout: impl AsyncRead + Unpin + Send + 'static,
        max_line_bytes: usize,
    ) -> (Self, mpsc::Receiver<Output>) {
        let (outputs_tx, outputs_rx) = mpsc::channel(OUTPUT_CHANNEL_CAPACITY);
        let shared = SharedState::default();
        let link = Arc::new(Link {
            shared: shared.clone(),
            room: Semaphore::new(OUTBOX_LINES),
            wake: Notify::new(),
        });
        let requester = Requester {
            link: link.clone(),
            shared: shared.clone(),
            outputs: outputs_tx.downgrade(),
            next_id: Arc::new(AtomicI64::new(1)),
        };
        let reader = Reader {
            outputs: outputs_tx,
            consumer_alive: true,
            link: link.clone(),
            shared,
            stalled: false,
        };
        let connection = Self {
            requester,
            reader: tokio::spawn(reader.run(stdout, max_line_bytes)),
            writer_task: tokio::spawn(write_lines(stdin, link.clone())),
            closer: Closer(link),
        };
        (connection, outputs_rx)
    }

    /// A handle that sends requests and answers on this connection.
    pub fn requester(&self) -> Requester {
        self.requester.clone()
    }

    /// Closes stdin and waits up to `grace` for the reader to see stdout
    /// close, so every output was delivered. After `grace` both tasks are
    /// stopped, so neither holds a pipe once this returns.
    pub async fn shutdown(self, grace: Duration) {
        let (writer_task, reader) = self.close_input();
        finish_tasks(writer_task, reader, grace).await;
    }

    pub(crate) fn close_input(self) -> (JoinHandle<()>, JoinHandle<()>) {
        let Self {
            reader,
            writer_task,
            closer,
            ..
        } = self;
        drop(closer);
        (writer_task, reader)
    }
}

impl std::ops::Deref for Connection {
    type Target = Requester;

    fn deref(&self) -> &Requester {
        &self.requester
    }
}

pub(crate) async fn finish_tasks(
    mut writer_task: JoinHandle<()>,
    mut reader: JoinHandle<()>,
    grace: Duration,
) {
    let mut writer_done = false;
    let mut reader_done = false;
    let _ = tokio::time::timeout(grace, async {
        let _ = (&mut writer_task).await;
        writer_done = true;
        let _ = (&mut reader).await;
        reader_done = true;
    })
    .await;
    for (task, done) in [(writer_task, writer_done), (reader, reader_done)] {
        if !done {
            task.abort();
            let _ = task.await;
        }
    }
}

/// Runs `work` within `timeout`, when there is one.
async fn within<T>(
    timeout: Option<Duration>,
    work: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    match timeout {
        Some(timeout) => tokio::time::timeout(timeout, work)
            .await
            .map_err(|_| Error::ControlTimeout)?,
        None => work.await,
    }
}

impl Requester {
    /// Queues `line` once there is room; nothing is queued when the
    /// connection is closed.
    async fn send_line(&self, line: String) -> Result<()> {
        let permit = self.link.room().await?;
        {
            let mut shared = lock(&self.shared);
            if shared.shut() {
                return Err(shared.gone());
            }
            shared.push(line, true);
        }
        permit.forget();
        self.link.wake.notify_one();
        Ok(())
    }

    /// The result of a call from its answer.
    fn answer_of(
        &self,
        answer: std::result::Result<std::result::Result<Value, Failure>, oneshot::error::RecvError>,
    ) -> Result<Value> {
        match answer {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(Failure::Rpc(error))) => Err(Error::Rpc {
                code: error.code,
                message: error.message,
            }),
            Ok(Err(Failure::TooLong(bytes))) => Err(Error::LineTooLong(bytes)),
            Err(_closed) => Err(lock(&self.shared).gone()),
        }
    }

    async fn call(
        &self,
        method: &str,
        params: Value,
        watch: Watch,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let id = RpcId::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let line = request_line(&id, method, &params).map_err(Error::Encode)?;
        within(timeout, async {
            let permit = self.link.room().await?;
            let receiver = {
                let mut shared = lock(&self.shared);
                if shared.shut() {
                    return Err(shared.gone());
                }
                let (tx, rx) = oneshot::channel();
                shared.waiters.insert(id.clone(), (tx, watch));
                shared.push(line, true);
                rx
            };
            let _waiting = Waiting {
                shared: &self.shared,
                id: id.clone(),
            };
            permit.forget();
            self.link.wake.notify_one();
            self.answer_of(receiver.await)
        })
        .await
    }

    /// Sends any request and waits up to `timeout` for room in the queue
    /// and for its result.
    ///
    /// # Errors
    /// [`Error::SessionClosed`] when the process is gone,
    /// [`Error::ControlTimeout`] when no answer came in time,
    /// [`Error::Rpc`] when the agent answered with an error,
    /// [`Error::Stdin`] when the agent stopped reading ([`STALLED`]).
    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        self.call(method, params, Watch::Plain, Some(timeout)).await
    }

    /// Sends a notification; waits for room in the queue.
    ///
    /// # Errors
    /// [`Error::SessionClosed`] when the process is gone,
    /// [`Error::Stdin`] when the agent stopped reading ([`STALLED`]).
    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let line = notification_line(method, &params).map_err(Error::Encode)?;
        self.send_line(line).await
    }

    /// `initialize` with protocol version 1. An agent that answers with
    /// another version is refused: v1 is all this client speaks.
    ///
    /// # Errors
    /// As [`Self::request`]; [`Error::Unsupported`] for another version.
    pub async fn initialize(
        &self,
        client_name: &str,
        client_version: &str,
        timeout: Duration,
    ) -> Result<AgentCapabilities> {
        let result = self
            .request(
                "initialize",
                initialize_params(client_name, client_version),
                timeout,
            )
            .await?;
        let capabilities = AgentCapabilities::from_result(&result);
        if capabilities.protocol_version != super::wire::PROTOCOL_VERSION {
            return Err(Error::Unsupported("the agent speaks another ACP version"));
        }
        lock(&self.shared).capabilities = Some(capabilities.clone());
        Ok(capabilities)
    }

    /// What the agent said in its answer to `initialize`.
    pub fn capabilities(&self) -> Option<AgentCapabilities> {
        lock(&self.shared).capabilities.clone()
    }

    fn check_servers(&self, servers: &[McpServer]) -> Result<()> {
        let capabilities = self.capabilities().unwrap_or_default();
        let http = servers
            .iter()
            .any(|server| matches!(server, McpServer::Http { .. }));
        if http && !capabilities.mcp_http {
            return Err(Error::Unsupported(
                "the agent takes no MCP server over HTTP",
            ));
        }
        Ok(())
    }

    fn base_info(&self, cwd: &Path, servers: &[McpServer]) -> Box<SessionInfo> {
        Box::new(SessionInfo {
            cwd: cwd.to_string_lossy().into_owned(),
            cli_version: self
                .capabilities()
                .and_then(|caps| caps.version)
                .unwrap_or_default(),
            mcp_servers: servers
                .iter()
                .map(|server| McpServerState {
                    name: server.name().to_owned(),
                    // ACP does not report whether a server connected.
                    status: "requested".to_owned(),
                })
                .collect(),
            ..SessionInfo::default()
        })
    }

    fn session_params(session_id: Option<&str>, cwd: &Path, servers: &[McpServer]) -> Value {
        let mut params = json!({
            "cwd": cwd.to_string_lossy(),
            "mcpServers": servers.iter().map(McpServer::to_wire).collect::<Vec<_>>(),
        });
        if let Some(id) = session_id {
            params["sessionId"] = id.into();
        }
        params
    }

    /// `session/new` in `cwd` (an absolute path) with these MCP servers.
    ///
    /// # Errors
    /// As [`Self::request`]; [`Error::Unsupported`] for an HTTP server when
    /// the agent takes none.
    pub async fn new_session(
        &self,
        cwd: &Path,
        servers: &[McpServer],
        timeout: Duration,
    ) -> Result<OpenedSession> {
        self.check_servers(servers)?;
        let watch = Watch::Opened {
            session_id: None,
            replayed: false,
            base: self.base_info(cwd, servers),
        };
        let params = Self::session_params(None, cwd, servers);
        let result = self
            .call("session/new", params, watch, Some(timeout))
            .await?;
        let session_id = result["sessionId"].as_str().ok_or(Error::Unsupported(
            "the agent opened a session without an id",
        ))?;
        Ok(OpenedSession {
            session_id: session_id.to_owned(),
            config: SessionConfig::from_value(&result).unwrap_or_default(),
        })
    }

    /// `session/load`: opens a saved session; its history comes first, as
    /// events, before this returns.
    ///
    /// # Errors
    /// As [`Self::new_session`]; [`Error::Unsupported`] when the agent
    /// cannot load sessions.
    pub async fn load_session(
        &self,
        session_id: &str,
        cwd: &Path,
        servers: &[McpServer],
        timeout: Duration,
    ) -> Result<OpenedSession> {
        if !self.capabilities().is_some_and(|caps| caps.load_session) {
            return Err(Error::Unsupported("the agent cannot load sessions"));
        }
        self.open_saved("session/load", true, session_id, cwd, servers, timeout)
            .await
    }

    /// `session/resume`: opens a saved session without replaying it.
    ///
    /// # Errors
    /// As [`Self::new_session`]; [`Error::Unsupported`] when the agent
    /// cannot resume sessions.
    pub async fn resume_session(
        &self,
        session_id: &str,
        cwd: &Path,
        servers: &[McpServer],
        timeout: Duration,
    ) -> Result<OpenedSession> {
        if !self.capabilities().is_some_and(|caps| caps.resume_session) {
            return Err(Error::Unsupported("the agent cannot resume sessions"));
        }
        self.open_saved("session/resume", false, session_id, cwd, servers, timeout)
            .await
    }

    async fn open_saved(
        &self,
        method: &str,
        replayed: bool,
        session_id: &str,
        cwd: &Path,
        servers: &[McpServer],
        timeout: Duration,
    ) -> Result<OpenedSession> {
        self.check_servers(servers)?;
        let watch = Watch::Opened {
            session_id: Some(session_id.to_owned()),
            replayed,
            base: self.base_info(cwd, servers),
        };
        let params = Self::session_params(Some(session_id), cwd, servers);
        let result = self.call(method, params, watch, Some(timeout)).await?;
        Ok(OpenedSession {
            session_id: session_id.to_owned(),
            config: SessionConfig::from_value(&result).unwrap_or_default(),
        })
    }

    /// The agent's id of the open session.
    pub fn session_id(&self) -> Option<String> {
        lock(&self.shared)
            .translator
            .session_id()
            .map(str::to_owned)
    }

    fn require_session(&self) -> Result<String> {
        self.session_id()
            .ok_or(Error::InvalidOptions("no session is open"))
    }

    /// The session's settings as last reported.
    pub fn config(&self) -> SessionConfig {
        lock(&self.shared).translator.config().clone()
    }

    /// Sends a message and waits for the turn to end. `timeout` bounds
    /// waiting for room in the queue and for the answer, not the turn:
    /// when it runs out after the message was queued, the turn goes on and
    /// its end still comes as [`AgentEvent::TurnCompleted`]; when it runs
    /// out before, no turn was started. The turn begins in the same step
    /// as the message is queued, so a dropped call never leaves a turn
    /// that the agent knows nothing of. Every output of the turn, its end
    /// included, is sent before this returns.
    ///
    /// # Errors
    /// [`Error::Unsupported`] while another turn runs (ACP v1 takes one
    /// prompt at a time), otherwise as [`Self::request`].
    pub async fn prompt(
        &self,
        blocks: Vec<Value>,
        timeout: Option<Duration>,
    ) -> Result<StopReason> {
        let session_id = self.require_session()?;
        if self.in_turn() {
            return Err(Error::Unsupported("ACP v1 takes one prompt at a time"));
        }
        let id = RpcId::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let params = json!({ "sessionId": session_id, "prompt": blocks });
        let line = request_line(&id, "session/prompt", &params).map_err(Error::Encode)?;
        let result = within(timeout, async {
            let permit = self.link.room().await?;
            let receiver = {
                let mut shared = lock(&self.shared);
                if shared.shut() {
                    return Err(shared.gone());
                }
                if shared.prompt.is_some() {
                    return Err(Error::Unsupported("ACP v1 takes one prompt at a time"));
                }
                let (tx, rx) = oneshot::channel();
                shared.waiters.insert(id.clone(), (tx, Watch::Plain));
                shared.prompt = Some(id.clone());
                shared.translator.turn_began();
                shared.push(line, true);
                rx
            };
            let _waiting = Waiting {
                shared: &self.shared,
                id: id.clone(),
            };
            permit.forget();
            self.link.wake.notify_one();
            self.answer_of(receiver.await)
        })
        .await?;
        Ok(StopReason::from_wire(
            result["stopReason"].as_str().unwrap_or(""),
        ))
    }

    /// Sends a text message; see [`Self::prompt`].
    ///
    /// # Errors
    /// As [`Self::prompt`].
    pub async fn send_text(&self, text: &str, timeout: Option<Duration>) -> Result<StopReason> {
        self.prompt(vec![super::wire::text_block(text)], timeout)
            .await
    }

    /// Whether a turn is in progress.
    pub fn in_turn(&self) -> bool {
        lock(&self.shared).prompt.is_some()
    }

    /// Stops the turn in progress: `session/cancel`, then the `cancelled`
    /// answer to every open permission request, as ACP requires, all
    /// queued in one step. A request closed so is closed for good: a later
    /// [`Self::answer`] to it is refused and sends nothing. The turn's end
    /// comes as usual, with the outcome
    /// [`navak_core::event::TurnOutcome::Interrupted`].
    ///
    /// # Errors
    /// [`Error::SessionClosed`] when the process is gone,
    /// [`Error::Stdin`] when the agent stopped reading ([`STALLED`]).
    pub async fn cancel(&self) -> Result<()> {
        let session_id = self.require_session()?;
        let cancel = notification_line("session/cancel", &json!({ "sessionId": session_id }))
            .map_err(Error::Encode)?;
        let permit = self.link.room().await?;
        let closed: Vec<RpcId> = {
            let mut shared = lock(&self.shared);
            if shared.shut() {
                return Err(shared.gone());
            }
            shared.push(cancel, true);
            let open: Vec<RpcId> = shared.open.drain().map(|(id, _)| id).collect();
            for id in &open {
                let line = reply_line(id, &Reply::Result(cancelled())).map_err(Error::Encode)?;
                shared.push(line, false);
            }
            open
        };
        permit.forget();
        self.link.wake.notify_one();
        for id in closed {
            self.emit(Output::RequestClosed {
                id,
                reason: RequestClosed::TurnStopped,
            })
            .await;
        }
        Ok(())
    }

    async fn emit(&self, output: Output) {
        if let Some(outputs) = self.outputs.upgrade() {
            let _ = outputs.send(output).await;
        }
    }

    /// Answers the open permission request `id`. A [`RequestDecision::Cancel`]
    /// stops the turn ([`Self::cancel`]), which answers the request
    /// `cancelled`. The answer is queued in the same step as the request
    /// is closed, so it never follows a `session/cancel` that closed it.
    ///
    /// # Errors
    /// [`Error::AcpAnswer`] when no such request is open (answered, closed
    /// by a cancel, or never opened) or the answer does not fit it; nothing
    /// is sent then, and an open request stays open.
    /// [`Error::SessionClosed`] when the process is gone.
    pub async fn answer(&self, id: &RpcId, answer: &RequestAnswer) -> Result<()> {
        self.answer_with(id, answer, false).await
    }

    /// [`Self::answer`] for this call only
    /// ([`PermissionRequest::result_once`](super::PermissionRequest::result_once)):
    /// nothing the agent would remember is sent.
    ///
    /// # Errors
    /// As [`Self::answer`].
    pub async fn answer_once(&self, id: &RpcId, answer: &RequestAnswer) -> Result<()> {
        self.answer_with(id, answer, true).await
    }

    async fn answer_with(&self, id: &RpcId, answer: &RequestAnswer, once: bool) -> Result<()> {
        let check = |shared: &Shared| -> Result<Value> {
            let request = shared
                .open
                .get(id)
                .ok_or_else(|| AnswerRefused::NotOpen(id.clone()))?;
            let result = if once {
                request.result_once(answer)
            } else {
                request.result(answer)
            };
            Ok(result.map_err(AnswerRefused::from)?)
        };
        // Refused at once, without waiting for room, when it cannot fit.
        check(&lock(&self.shared))?;
        if answer.decision == RequestDecision::Cancel {
            return self.cancel().await;
        }
        let permit = self.link.room().await?;
        {
            let mut shared = lock(&self.shared);
            // Checked again: a cancel may have closed it meanwhile.
            let result = check(&shared)?;
            if shared.shut() {
                return Err(shared.gone());
            }
            let line = reply_line(id, &Reply::Result(result)).map_err(Error::Encode)?;
            shared.open.remove(id);
            shared.push(line, true);
        }
        permit.forget();
        self.link.wake.notify_one();
        Ok(())
    }

    /// How many permission requests wait for the user.
    pub fn open_requests(&self) -> usize {
        lock(&self.shared).open.len()
    }

    /// The open permission request `id`.
    pub fn open_request(&self, id: &RpcId) -> Option<PermissionRequest> {
        lock(&self.shared).open.get(id).cloned()
    }

    /// `session/set_config_option`: sets option `config_id` to `value` and
    /// returns the full new settings.
    ///
    /// # Errors
    /// As [`Self::request`].
    pub async fn set_config_option(
        &self,
        config_id: &str,
        value: &str,
        timeout: Duration,
    ) -> Result<SessionConfig> {
        let session_id = self.require_session()?;
        let params = json!({ "sessionId": session_id, "configId": config_id, "value": value });
        let result = self
            .call(
                "session/set_config_option",
                params,
                Watch::Config,
                Some(timeout),
            )
            .await?;
        Ok(SessionConfig::from_value(&result).unwrap_or_else(|| self.config()))
    }

    /// Sets the option of `category` (the model, the mode) to `value`.
    ///
    /// # Errors
    /// [`Error::Unsupported`] when the agent has no such option, otherwise
    /// as [`Self::set_config_option`].
    pub async fn set_category(
        &self,
        category: &Category,
        value: &str,
        timeout: Duration,
    ) -> Result<SessionConfig> {
        let id = self
            .config()
            .by_category(category)
            .map(|option| option.id.clone())
            .ok_or(Error::Unsupported("the agent has no such setting"))?;
        self.set_config_option(&id, value, timeout).await
    }

    /// Sets the model; see [`Self::set_category`].
    ///
    /// # Errors
    /// As [`Self::set_category`].
    pub async fn set_model(&self, model: &str, timeout: Duration) -> Result<SessionConfig> {
        self.set_category(&Category::Model, model, timeout).await
    }

    /// Sets the mode; see [`Self::set_category`].
    ///
    /// # Errors
    /// As [`Self::set_category`].
    pub async fn set_mode(&self, mode: &str, timeout: Duration) -> Result<SessionConfig> {
        self.set_category(&Category::Mode, mode, timeout).await
    }
}

/// Writes queued lines to stdin in order; ends, closing stdin, when the
/// input is closed and the queue is empty, or when a write fails.
async fn write_lines(mut stdin: impl AsyncWrite + Unpin, link: Arc<Link>) {
    loop {
        let (next, closed) = {
            let mut shared = lock(&link.shared);
            (shared.outbox.lines.pop_front(), shared.outbox.input_closed)
        };
        let Some(Queued { mut line, counted }) = next else {
            if closed {
                break;
            }
            link.wake.notified().await;
            continue;
        };
        if counted {
            link.room.add_permits(1);
        }
        line.push('\n');
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            tracing::debug!("the agent's stdin closed");
            lock(&link.shared).outbox.writer_gone = true;
            link.room.close();
            break;
        }
    }
    let _ = stdin.shutdown().await;
}

struct Reader {
    outputs: mpsc::Sender<Output>,
    consumer_alive: bool,
    link: Arc<Link>,
    shared: SharedState,
    /// The agent stopped reading: the reader stops too.
    stalled: bool,
}

impl Reader {
    async fn run(mut self, stdout: impl AsyncRead + Unpin, max_line_bytes: usize) {
        let mut stdout = BufReader::with_capacity(READ_BUFFER_BYTES, stdout);
        let mut buf = Vec::new();
        while !self.stalled {
            match read_bounded_line(&mut stdout, &mut buf, max_line_bytes).await {
                Ok(LineRead::Eof) => break,
                Err(err) => {
                    tracing::debug!(%err, "reading the agent's stdout failed");
                    break;
                }
                Ok(LineRead::TooLong { bytes }) => self.too_long(bytes, &buf).await,
                Ok(LineRead::Line) => {
                    let line = String::from_utf8_lossy(&buf);
                    match classify(&line) {
                        Ok(incoming) => self.incoming(incoming).await,
                        Err(err) => {
                            tracing::debug!(%err, bytes = buf.len(), "a line that is not JSON-RPC")
                        }
                    }
                }
            }
        }
        self.ended().await;
    }

    async fn emit(&mut self, outputs: Vec<Output>) {
        for output in outputs {
            if self.consumer_alive && self.outputs.send(output).await.is_err() {
                self.consumer_alive = false;
            }
        }
    }

    /// Queues an answer to a request of the agent without waiting: when
    /// the queue is full the agent is not reading, and the connection is
    /// closed as stalled.
    fn reply(&mut self, id: &RpcId, reply: Reply) {
        let Ok(line) = reply_line(id, &reply) else {
            return;
        };
        let permit = match self.link.room.try_acquire() {
            Ok(permit) => permit,
            Err(tokio::sync::TryAcquireError::Closed) => return,
            Err(tokio::sync::TryAcquireError::NoPermits) => {
                tracing::warn!("the agent stopped reading its input; closing the connection");
                lock(&self.shared).stalled = true;
                self.link.room.close();
                self.stalled = true;
                return;
            }
        };
        {
            let mut shared = lock(&self.shared);
            if shared.shut() {
                return;
            }
            shared.push(line, true);
        }
        permit.forget();
        self.link.wake.notify_one();
    }

    async fn too_long(&mut self, bytes: usize, head: &[u8]) {
        tracing::warn!(bytes, "skipped a line longer than the limit");
        let fields = head_fields(head);
        match (fields.id, fields.method) {
            (Some(id), Some(method)) => {
                self.reply(
                    &id,
                    Reply::Error {
                        code: INVALID_PARAMS,
                        message: "request too large".to_owned(),
                    },
                );
                self.emit(vec![Output::RequestRefused {
                    id,
                    method: clip(&method, MAX_METHOD_BYTES),
                }])
                .await;
            }
            (Some(id), None) if fields.is_answer => {
                self.answered(id, Err(Failure::TooLong(bytes))).await;
            }
            _ => {}
        }
    }

    async fn incoming(&mut self, incoming: Incoming) {
        match incoming {
            Incoming::Response { id, result } => self.answered(id, Ok(result)).await,
            Incoming::Error {
                id: Some(id),
                error,
            } => self.answered(id, Err(Failure::Rpc(error))).await,
            Incoming::Error { id: None, error } => {
                tracing::debug!(code = error.code, "an error answer without an id");
            }
            Incoming::Notification { method, params } => {
                let outputs = if method == "session/update" {
                    lock(&self.shared).translator.session_update(&params)
                } else {
                    vec![Output::Event(AgentEvent::Unknown {
                        wire_type: clip(&method, MAX_METHOD_BYTES),
                    })]
                };
                self.emit(outputs).await;
            }
            Incoming::Request { id, method, params } => self.request(id, method, &params).await,
        }
    }

    async fn request(&mut self, id: RpcId, method: String, params: &Value) {
        if method == "session/request_permission" {
            let opened = {
                let mut shared = lock(&self.shared);
                match PermissionRequest::from_params(id.clone(), params) {
                    // The id names a request still open: the answer to it
                    // must not land on another one.
                    _ if shared.open.contains_key(&id) => Err((
                        INVALID_REQUEST,
                        "a permission request with this id is already open",
                    )),
                    None => Err((INVALID_PARAMS, "unreadable permission request")),
                    Some(_) if shared.open.len() >= MAX_OPEN_REQUESTS_PER_SESSION => Ok(None),
                    Some(request) => {
                        shared.open.insert(id.clone(), request.clone());
                        Ok(Some(request))
                    }
                }
            };
            match opened {
                Ok(Some(request)) => {
                    self.emit(vec![Output::Permission(Box::new(request))]).await;
                    return;
                }
                // Too many open: the call does not run.
                Ok(None) => self.reply(&id, Reply::Result(cancelled())),
                Err((code, message)) => self.reply(
                    &id,
                    Reply::Error {
                        code,
                        message: message.to_owned(),
                    },
                ),
            }
        } else {
            self.reply(
                &id,
                Reply::Error {
                    code: METHOD_NOT_FOUND,
                    message: "method not supported by this client".to_owned(),
                },
            );
        }
        self.emit(vec![Output::RequestRefused {
            id,
            method: clip(&method, MAX_METHOD_BYTES),
        }])
        .await;
    }

    async fn answered(&mut self, id: RpcId, answer: std::result::Result<Value, Failure>) {
        let (waiter, outputs) = {
            let mut shared = lock(&self.shared);
            let waiter = shared.waiters.remove(&id);
            let mut outputs = Vec::new();
            if shared.prompt.as_ref() == Some(&id) {
                shared.prompt = None;
                // Whatever still waits belongs to a turn that is over.
                for (request_id, _) in shared.open.drain() {
                    outputs.push(Output::RequestClosed {
                        id: request_id,
                        reason: RequestClosed::TurnStopped,
                    });
                }
                let ended = match &answer {
                    Ok(result) => shared.translator.turn_ended(Ok(result)),
                    Err(Failure::Rpc(error)) => shared.translator.turn_ended(Err(error)),
                    Err(Failure::TooLong(_)) => shared.translator.turn_ended(Err(&RpcError {
                        code: 0,
                        message: "the answer was too long to read".to_owned(),
                    })),
                };
                outputs.extend(ended);
            }
            let (waiter, watch) = match waiter {
                Some((waiter, watch)) => (Some(waiter), watch),
                None => (None, Watch::Plain),
            };
            if let Ok(result) = &answer {
                match watch {
                    Watch::Plain => {}
                    Watch::Config => outputs.extend(shared.translator.config_changed(result)),
                    Watch::Opened {
                        session_id,
                        replayed,
                        base,
                    } => {
                        if replayed {
                            outputs.extend(shared.translator.replay_ended());
                        }
                        let session_id =
                            session_id.or_else(|| result["sessionId"].as_str().map(str::to_owned));
                        if let Some(session_id) = session_id {
                            outputs.extend(shared.translator.session_opened(
                                &session_id,
                                result,
                                *base,
                            ));
                        }
                    }
                }
            }
            (waiter, outputs)
        };
        // Outputs first: a caller woken by the answer sees the turn's end
        // already delivered.
        self.emit(outputs).await;
        if let Some(waiter) = waiter {
            let _ = waiter.send(answer);
        }
    }

    async fn ended(&mut self) {
        let outputs = {
            let mut shared = lock(&self.shared);
            shared.closed = true;
            shared.waiters.clear();
            shared.prompt = None;
            let reason = if shared.stalled {
                RequestClosed::Other
            } else {
                RequestClosed::ProcessEnded
            };
            let mut outputs: Vec<Output> = shared
                .open
                .drain()
                .map(|(id, _)| Output::RequestClosed { id, reason })
                .collect();
            outputs.extend(if shared.stalled {
                shared.translator.connection_lost(AGENT_NOT_READING)
            } else {
                shared.translator.process_ended()
            });
            outputs
        };
        // Callers waiting for room learn the connection is gone.
        self.link.room.close();
        self.emit(outputs).await;
    }
}

impl From<AnswerRefused> for Error {
    fn from(refused: AnswerRefused) -> Self {
        Error::AcpAnswer(refused)
    }
}

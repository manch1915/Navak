//! One JSON-RPC conversation with `codex app-server` over a pair of pipes.
//!
//! Independent of the process, so it can be driven by in-memory pipes in
//! tests; [`super::session::CodexSession`] puts a real process behind it.
//!
//! Two tasks run per connection:
//! - the writer owns stdin and writes whole lines one at a time; it ends,
//!   closing stdin, when the [`Connection`] is dropped or shut down. A line
//!   is either written or, if its caller gave up first, never written: the
//!   caller always learns which (see [`Connection::answer`]);
//! - the reader owns stdout and is the only place where state changes, in
//!   the order Codex wrote it: it hands answers to the requests waiting for
//!   them (by RPC id), records the thread and turn Codex acknowledged, turns
//!   notifications into [`Output`]s, opens approval requests and refuses
//!   every other server request on the spot. When stdout closes it fails
//!   every waiting request, closes every open approval and ends a turn in
//!   progress, so nothing waits forever.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use navak_core::event::{AgentEvent, clip};
use navak_core::request::{MAX_OPEN_REQUESTS_PER_SESSION, RequestAnswer, RequestClosed};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;

use super::approval::{
    ApprovalKey, ApprovalRequest, Approvals, COMMAND_APPROVAL, FILE_CHANGE_APPROVAL, decline,
    refusal,
};
use super::parse::{Output, RequestAction, Translator, UNREADABLE_TURN_END};
use super::rpc::{
    HeadFields, Incoming, LineRead, Reply, RpcError, RpcId, classify, head_fields,
    notification_line, read_bounded_line, reply_line, request_line,
};
use super::wire;
use crate::{Error, Result};

/// Capacity of the output channel; a stalled consumer slows the reader down
/// instead of growing memory.
const OUTPUT_CHANNEL_CAPACITY: usize = 256;

/// How many lines may wait for the writer task.
const WRITE_QUEUE_CAPACITY: usize = 16;

/// Requests of ours that may wait for an answer at once; further callers
/// wait for a place until their own deadline.
pub const MAX_REQUESTS_IN_FLIGHT: usize = 64;

/// Largest line read from Codex by default, in bytes. A longer one is
/// skipped; its request, if any, fails or is refused.
pub const DEFAULT_MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Bytes of the stdout read buffer.
const READ_BUFFER_BYTES: usize = 64 * 1024;

/// Bytes of a method name kept in an [`Output::RequestRefused`].
const MAX_METHOD_BYTES: usize = 64;

/// How long the reader waits to write a refusal before giving up on it.
const REFUSAL_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// A queued line not yet taken by the writer.
const QUEUED: u8 = 0;
/// The writer took the line: it is being written or was written.
const WRITING: u8 = 1;
/// The caller gave up first: the line will never be written.
const CANCELLED: u8 = 2;

/// A line for the writer task and where to report the write.
struct WriteRequest {
    line: String,
    /// For the answer to an approval request: the request it answers. The
    /// writer writes it only while that very request still waits for this
    /// answer (see `Shared::answering`).
    approval: Option<ApprovalKey>,
    done: oneshot::Sender<std::io::Result<()>>,
    /// [`QUEUED`], then [`WRITING`] (set by the writer) or [`CANCELLED`]
    /// (set by the caller or by the writer at the deadline); whoever moves
    /// it first decides whether the line is written.
    state: Arc<AtomicU8>,
    deadline: tokio::time::Instant,
}

impl std::fmt::Debug for WriteRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteRequest")
            .field("bytes", &self.line.len())
            .finish_non_exhaustive()
    }
}

/// Why a line did not go out cleanly.
enum WriteError {
    /// It was never written and never will be.
    NotWritten(Error),
    /// The writer took it; it may have reached the process.
    Uncertain(Error),
}

/// Why a request got no result.
#[derive(Debug)]
enum Failure {
    Rpc(RpcError),
    TooLong(usize),
    /// `turn/steer` was answered with a turn that is not the one in
    /// progress (by stream order).
    SteeredElsewhere,
}

type Waiter = oneshot::Sender<std::result::Result<Value, Failure>>;

/// What an answer tells the reader besides the result.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Watch {
    Nothing,
    /// `thread/start`, `thread/resume`, `thread/fork`: the thread to follow.
    Thread,
    /// `turn/start`: the turn now in progress.
    Turn,
    /// `turn/steer` of the message with this tag into the turn Navak
    /// named: reported as [`Output::Steered`].
    Steer {
        /// The caller's tag of the message.
        tag: String,
        /// The turn the message was sent to.
        expected: String,
    },
}

/// Requests of ours waiting for their answer, by RPC id.
#[derive(Debug, Clone, Default)]
struct Pending(Arc<Mutex<PendingState>>);

#[derive(Debug, Default)]
struct PendingState {
    waiters: HashMap<RpcId, (Waiter, Watch)>,
    /// Stdout closed: no answer can come any more.
    closed: bool,
}

impl Pending {
    /// Registers a request; `None` once stdout has closed, since its
    /// answer could never be read (the pipe to the process may still take
    /// the line for a while after the process is gone).
    fn add(
        &self,
        id: RpcId,
        watch: Watch,
    ) -> Option<oneshot::Receiver<std::result::Result<Value, Failure>>> {
        let mut state = self.lock();
        if state.closed {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        state.waiters.insert(id, (tx, watch));
        Some(rx)
    }

    fn take(&self, id: &RpcId) -> Option<(Waiter, Watch)> {
        let taken = self.lock().waiters.remove(id);
        if taken.is_none() {
            tracing::trace!("an answer nobody waits for");
        }
        taken
    }

    fn forget(&self, id: &RpcId) {
        self.lock().waiters.remove(id);
    }

    /// Fails every waiting request and every later one: dropping a sender
    /// wakes its receiver.
    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.waiters.clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PendingState> {
        // A panic while holding this lock cannot leave the map invalid.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Forgets a waiter however the request ends.
struct Waiting<'a> {
    pending: &'a Pending,
    id: RpcId,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.pending.forget(&self.id);
    }
}

/// What the reader and the callers share. Only the reader changes the
/// thread and the turn.
#[derive(Debug, Default)]
struct Shared {
    approvals: Approvals,
    /// Requests whose answer was taken and is on its way to stdin, with
    /// their thread. Codex withdrawing one, asking again under its id, its
    /// turn ending or stdout closing removes it, and then the queued answer
    /// is never written.
    answering: HashMap<RpcId, WritingApproval>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    /// Stdout closed.
    ended: bool,
}

type SharedState = Arc<Mutex<Shared>>;

fn lock(shared: &SharedState) -> std::sync::MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Puts an approval request back when its answer was never written, so the
/// same key can answer it again; does nothing once the line went out.
struct Reopen<'a> {
    shared: &'a SharedState,
    request: Option<ApprovalRequest>,
    state: Arc<AtomicU8>,
}

impl Reopen<'_> {
    fn sent(mut self) {
        self.request = None;
    }
}

impl Drop for Reopen<'_> {
    fn drop(&mut self) {
        let Some(request) = self.request.take() else {
            return;
        };
        let unwritten = self
            .state
            .compare_exchange(QUEUED, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            .map_or_else(|now| now == CANCELLED, |_| true);
        if !unwritten {
            return;
        }
        let mut shared = lock(self.shared);
        // Gone from `answering`: the request was closed meanwhile.
        let ours = shared
            .answering
            .get(&request.id)
            .is_some_and(|answer| answer.key == request.key());
        if ours {
            shared.answering.remove(&request.id);
        }
        let still_waits = ours
            && !shared.ended
            && shared.turn_id.as_deref() == Some(request.turn_id.as_str())
            && !shared.approvals.contains(&request.id);
        if still_waits {
            shared.approvals.reopen(request);
        }
    }
}

/// A running conversation with `codex app-server`.
#[derive(Debug)]
pub struct Connection {
    writer: mpsc::Sender<WriteRequest>,
    requester: Requester,
    pub(crate) reader: JoinHandle<()>,
    pub(crate) writer_task: JoinHandle<()>,
}

/// Sends requests and answers on a [`Connection`] without owning it, so a
/// caller can hold it in a `'static` future. It does not keep stdin open:
/// once the connection is shut down or dropped, every call fails with
/// [`Error::SessionClosed`].
#[derive(Debug, Clone)]
pub struct Requester {
    writer: mpsc::WeakSender<WriteRequest>,
    pending: Pending,
    shared: SharedState,
    next_id: Arc<AtomicI64>,
    in_flight: Arc<Semaphore>,
}

impl Connection {
    /// Starts the reader and writer tasks on the current Tokio runtime.
    /// Lines longer than `max_line_bytes` are skipped.
    pub fn start(
        stdin: impl AsyncWrite + Unpin + Send + 'static,
        stdout: impl AsyncRead + Unpin + Send + 'static,
        max_line_bytes: usize,
    ) -> (Self, mpsc::Receiver<Output>) {
        Self::start_with_preview(stdin, stdout, max_line_bytes, None)
    }

    pub(super) fn start_with_preview(
        stdin: impl AsyncWrite + Unpin + Send + 'static,
        stdout: impl AsyncRead + Unpin + Send + 'static,
        max_line_bytes: usize,
        preview_servers: impl IntoIterator<Item = String>,
    ) -> (Self, mpsc::Receiver<Output>) {
        let (writer, write_rx) = mpsc::channel(WRITE_QUEUE_CAPACITY);
        let (outputs_tx, outputs_rx) = mpsc::channel(OUTPUT_CHANNEL_CAPACITY);
        let pending = Pending::default();
        let shared = SharedState::default();
        let shared_for_writer = shared.clone();
        let reader = Reader {
            outputs: outputs_tx,
            consumer_alive: true,
            // Weak: the reader must not keep stdin open, or the process
            // would never see it close.
            writer: writer.downgrade(),
            pending: pending.clone(),
            shared: shared.clone(),
            translator: Translator::with_preview(preview_servers),
        };
        let requester = Requester {
            writer: writer.downgrade(),
            pending,
            shared,
            next_id: Arc::new(AtomicI64::new(1)),
            in_flight: Arc::new(Semaphore::new(MAX_REQUESTS_IN_FLIGHT)),
        };
        let connection = Self {
            writer,
            requester,
            reader: tokio::spawn(reader.run(stdout, max_line_bytes)),
            writer_task: tokio::spawn(write_lines(stdin, write_rx, shared_for_writer)),
        };
        (connection, outputs_rx)
    }

    /// A handle that sends requests and answers on this connection
    /// without owning it.
    pub fn requester(&self) -> Requester {
        self.requester.clone()
    }

    /// See [`Requester::request`].
    ///
    /// # Errors
    /// As [`Requester::request`].
    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        self.requester.request(method, params, timeout).await
    }

    /// See [`Requester::notify`].
    ///
    /// # Errors
    /// As [`Requester::notify`].
    pub async fn notify(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<()> {
        self.requester.notify(method, params, timeout).await
    }

    /// See [`Requester::initialize`].
    ///
    /// # Errors
    /// As [`Requester::request`].
    pub async fn initialize(&self, client_version: &str, timeout: Duration) -> Result<Value> {
        self.requester.initialize(client_version, timeout).await
    }

    /// See [`Requester::start_thread`].
    ///
    /// # Errors
    /// As [`Requester::start_thread`].
    pub async fn start_thread(&self, params: Value, timeout: Duration) -> Result<String> {
        self.requester.start_thread(params, timeout).await
    }

    /// See [`Requester::resume_thread`].
    ///
    /// # Errors
    /// As [`Requester::start_thread`].
    pub async fn resume_thread(
        &self,
        thread_id: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<String> {
        self.requester
            .resume_thread(thread_id, params, timeout)
            .await
    }

    /// See [`Requester::fork_thread`].
    ///
    /// # Errors
    /// As [`Requester::start_thread`].
    pub async fn fork_thread(
        &self,
        thread_id: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<String> {
        self.requester.fork_thread(thread_id, params, timeout).await
    }

    /// See [`Requester::start_turn`].
    ///
    /// # Errors
    /// As [`Requester::start_turn`].
    pub async fn start_turn(
        &self,
        input: Vec<Value>,
        params: Value,
        timeout: Duration,
    ) -> Result<String> {
        self.requester.start_turn(input, params, timeout).await
    }

    /// See [`Requester::send_text`].
    ///
    /// # Errors
    /// As [`Requester::start_turn`].
    pub async fn send_text(&self, text: &str, params: Value, timeout: Duration) -> Result<String> {
        self.requester.send_text(text, params, timeout).await
    }

    /// See [`Requester::interrupt`].
    ///
    /// # Errors
    /// As [`Requester::request`].
    pub async fn interrupt(&self, timeout: Duration) -> Result<()> {
        self.requester.interrupt(timeout).await
    }

    /// See [`Requester::answer`].
    ///
    /// # Errors
    /// As [`Requester::answer`].
    pub async fn answer(
        &self,
        key: &ApprovalKey,
        answer: &RequestAnswer,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        self.requester.answer(key, answer, deadline).await
    }

    /// The thread this connection works on.
    pub fn thread_id(&self) -> Option<String> {
        self.requester.thread_id()
    }

    /// The turn in progress.
    pub fn turn_id(&self) -> Option<String> {
        self.requester.turn_id()
    }

    /// How many approval requests wait for the user.
    pub fn open_requests(&self) -> usize {
        self.requester.open_requests()
    }

    /// How many requests of ours wait for an answer.
    pub fn pending_requests(&self) -> usize {
        self.requester.pending_requests()
    }

    /// Closes stdin and waits up to `grace` for the reader to see stdout
    /// close, so every output was delivered. After `grace` both tasks are
    /// stopped, so neither holds a pipe or output once this returns.
    pub async fn shutdown(self, grace: Duration) {
        let (writer_task, reader) = self.close_input();
        finish_tasks(writer_task, reader, grace).await;
    }

    pub(crate) fn close_input(self) -> (JoinHandle<()>, JoinHandle<()>) {
        let Self {
            writer,
            reader,
            writer_task,
            ..
        } = self;
        drop(writer);
        (writer_task, reader)
    }
}

impl Requester {
    /// The writer, while the connection is open.
    fn writer(&self) -> Result<mpsc::Sender<WriteRequest>> {
        self.writer.upgrade().ok_or(Error::SessionClosed)
    }

    /// Sends a request and waits up to `timeout` for its result. At most
    /// [`MAX_REQUESTS_IN_FLIGHT`] wait at once; a further caller waits for a
    /// place within the same timeout.
    ///
    /// # Errors
    /// [`Error::Rpc`] when Codex answered with an error, [`Error::ControlTimeout`]
    /// when it did not answer in time, [`Error::LineTooLong`] when the answer
    /// was too long to read, [`Error::Stdin`] when the line was not written
    /// by the deadline, [`Error::SessionClosed`] when the process is gone.
    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let watch = match method {
            "thread/start" | "thread/resume" | "thread/fork" => Watch::Thread,
            "turn/start" => Watch::Turn,
            _ => Watch::Nothing,
        };
        self.request_watched(method, params, timeout, watch).await
    }

    async fn request_watched(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        watch: Watch,
    ) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + timeout;
        let _place = match tokio::time::timeout_at(deadline, self.in_flight.acquire()).await {
            Ok(Ok(place)) => place,
            Ok(Err(_)) => return Err(Error::SessionClosed),
            Err(_) => return Err(Error::ControlTimeout),
        };
        let id = RpcId::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let answer = self
            .pending
            .add(id.clone(), watch)
            .ok_or(Error::SessionClosed)?;
        let _waiting = Waiting {
            pending: &self.pending,
            id: id.clone(),
        };
        let line = request_line(&id, method, Some(&params)).map_err(Error::Encode)?;
        let state = Arc::new(AtomicU8::new(QUEUED));
        match write_with(&self.writer()?, line, deadline, state, None).await {
            Ok(()) => {}
            Err(WriteError::NotWritten(err)) => return Err(err),
            // It may have gone out: the answer may still come.
            Err(WriteError::Uncertain(_)) => {}
        }
        match tokio::time::timeout_at(deadline, answer).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(Failure::Rpc(error)))) => Err(Error::Rpc {
                code: error.code,
                message: error.message,
            }),
            Ok(Ok(Err(Failure::TooLong(bytes)))) => Err(Error::LineTooLong(bytes)),
            Ok(Ok(Err(Failure::SteeredElsewhere))) => Err(Error::Unsupported(
                "Codex took the message into a turn that is not running",
            )),
            Ok(Err(_)) => Err(Error::SessionClosed),
            Err(_) => Err(Error::ControlTimeout),
        }
    }

    /// Sends a notification.
    ///
    /// # Errors
    /// [`Error::Stdin`] or [`Error::SessionClosed`] when it was not written;
    /// [`Error::WriteUncertain`] when its writing did not finish in time.
    pub async fn notify(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<()> {
        let line = notification_line(method, params.as_ref()).map_err(Error::Encode)?;
        let deadline = tokio::time::Instant::now() + timeout;
        write_with(
            &self.writer()?,
            line,
            deadline,
            Arc::new(AtomicU8::new(QUEUED)),
            None,
        )
        .await
        .map_err(|err| match err {
            WriteError::NotWritten(err) | WriteError::Uncertain(err) => err,
        })
    }

    /// The handshake: `initialize` with Navak's client name, then
    /// `initialized`. Returns the server's answer (`userAgent`, `codexHome`,
    /// platform). Experimental API is on: approval requests carry
    /// `availableDecisions` only then.
    ///
    /// # Errors
    /// As [`Self::request`].
    pub async fn initialize(&self, client_version: &str, timeout: Duration) -> Result<Value> {
        let params = json!({
            "clientInfo": { "name": "navak", "version": client_version },
            "capabilities": { "experimentalApi": true },
        });
        let result = self.request("initialize", params, timeout).await?;
        self.notify("initialized", None, timeout).await?;
        Ok(result)
    }

    /// Starts a thread (`thread/start`) and returns its id. `params` are
    /// passed as they are (`cwd`, `model`, `sandbox`, `approvalPolicy`, …).
    ///
    /// # Errors
    /// As [`Self::request`]; [`Error::Unsupported`] when the answer names no
    /// thread.
    pub async fn start_thread(&self, params: Value, timeout: Duration) -> Result<String> {
        let result = self.request("thread/start", params, timeout).await?;
        thread_of(&result)
    }

    /// Loads a saved thread into this process (`thread/resume`) and returns
    /// its id. An unknown id fails with [`Error::Rpc`] (`-32600`, "no
    /// rollout found for thread id …").
    ///
    /// # Errors
    /// As [`Self::start_thread`].
    pub async fn resume_thread(
        &self,
        thread_id: &str,
        mut params: Value,
        timeout: Duration,
    ) -> Result<String> {
        set(&mut params, "threadId", json!(thread_id));
        let result = self.request("thread/resume", params, timeout).await?;
        thread_of(&result)
    }

    /// Copies a saved thread into a new one (`thread/fork`) and makes it
    /// this connection's thread. Codex 0.173.0 refuses to fork an
    /// ephemeral thread ("no rollout found").
    ///
    /// # Errors
    /// As [`Self::start_thread`].
    pub async fn fork_thread(
        &self,
        thread_id: &str,
        mut params: Value,
        timeout: Duration,
    ) -> Result<String> {
        set(&mut params, "threadId", json!(thread_id));
        let result = self.request("thread/fork", params, timeout).await?;
        thread_of(&result)
    }

    /// Starts a turn of the current thread with `input` (a list of Codex
    /// `UserInput` objects) and returns the turn's id. `params` may add
    /// fields of `turn/start` (`effort`, `model`, `clientUserMessageId`, …).
    /// From Codex's answer on the turn counts as in progress: it ends with a
    /// [`AgentEvent::TurnCompleted`] even if the process dies first.
    ///
    /// # Errors
    /// As [`Self::request`]; [`Error::InvalidOptions`] when no thread was
    /// started or resumed.
    pub async fn start_turn(
        &self,
        input: Vec<Value>,
        mut params: Value,
        timeout: Duration,
    ) -> Result<String> {
        let thread_id = self
            .thread_id()
            .ok_or(Error::InvalidOptions("start or resume a thread first"))?;
        set(&mut params, "threadId", json!(thread_id));
        set(&mut params, "input", Value::Array(input));
        let result = self.request("turn/start", params, timeout).await?;
        Ok(result
            .pointer("/turn/id")
            .and_then(Value::as_str)
            .ok_or(Error::Unsupported("the answer names no turn"))?
            .to_owned())
    }

    /// Starts a turn with one text message.
    ///
    /// # Errors
    /// As [`Self::start_turn`].
    pub async fn send_text(&self, text: &str, params: Value, timeout: Duration) -> Result<String> {
        self.start_turn(vec![text_input(text)], params, timeout)
            .await
    }

    /// Puts `input` (Codex `UserInput` objects) into the turn in progress
    /// (`turn/steer`), which must be `expected_turn_id`. When Codex takes
    /// it, an [`Output::Steered`] carrying `tag` comes out before that
    /// turn's end, in stream order; the turn's id is returned.
    ///
    /// # Errors
    /// As [`Self::request`]: Codex refuses with [`Error::Rpc`] (`-32600`,
    /// "no active turn to steer" or "expected active turn id …") when the
    /// turn ended or another one runs, and nothing of `input` was taken in
    /// then; [`Error::InvalidOptions`] when no thread was started or resumed;
    /// [`Error::Unsupported`] when Codex named a turn that is not in progress.
    pub async fn steer_turn(
        &self,
        expected_turn_id: &str,
        input: Vec<Value>,
        tag: &str,
        timeout: Duration,
    ) -> Result<String> {
        let thread_id = self
            .thread_id()
            .ok_or(Error::InvalidOptions("start or resume a thread first"))?;
        let params = json!({
            "threadId": thread_id,
            "expectedTurnId": expected_turn_id,
            "input": input,
        });
        let result = self
            .request_watched(
                "turn/steer",
                params,
                timeout,
                Watch::Steer {
                    tag: tag.to_owned(),
                    expected: expected_turn_id.to_owned(),
                },
            )
            .await?;
        Ok(result
            .get("turnId")
            .and_then(Value::as_str)
            .unwrap_or(expected_turn_id)
            .to_owned())
    }

    /// Stops the turn in progress (`turn/interrupt`); the turn then ends
    /// with [`navak_core::event::TurnOutcome::Interrupted`]. Nothing is sent
    /// when no turn is in progress.
    ///
    /// # Errors
    /// As [`Self::request`].
    pub async fn interrupt(&self, timeout: Duration) -> Result<()> {
        let (thread_id, turn_id) = {
            let shared = lock(&self.shared);
            (shared.thread_id.clone(), shared.turn_id.clone())
        };
        let (Some(thread_id), Some(turn_id)) = (thread_id, turn_id) else {
            return Ok(());
        };
        self.request(
            "turn/interrupt",
            json!({ "threadId": thread_id, "turnId": turn_id }),
            timeout,
        )
        .await
        .map(drop)
    }

    /// Stops turn `turn_id` if it is still the one in progress; nothing is
    /// sent otherwise, so a stop meant for one turn never stops the next.
    ///
    /// # Errors
    /// As [`Self::request`].
    pub async fn interrupt_turn(&self, turn_id: &str, timeout: Duration) -> Result<()> {
        let thread_id = {
            let shared = lock(&self.shared);
            if shared.turn_id.as_deref() != Some(turn_id) {
                return Ok(());
            }
            shared.thread_id.clone()
        };
        let Some(thread_id) = thread_id else {
            return Ok(());
        };
        self.request(
            "turn/interrupt",
            json!({ "threadId": thread_id, "turnId": turn_id }),
            timeout,
        )
        .await
        .map(drop)
    }

    /// Answers the open approval request `key` names with the user's
    /// `answer`. This is the only way an approval leaves Navak: the request
    /// must still be open under that key (id, turn and serial number), and
    /// the answer must fit it.
    ///
    /// When the answer could not be written by `deadline` (or this future is
    /// dropped first) and it is certain it never will be, the request stays
    /// open and the same key can answer it again.
    ///
    /// # Errors
    /// [`Error::CodexAnswer`] when no such request is open or the answer
    /// does not fit (nothing is written then); [`Error::Stdin`] or
    /// [`Error::SessionClosed`] when the line was not written (the request
    /// is open again while its turn goes on); [`Error::WriteUncertain`] when
    /// the writing started but did not finish by `deadline` (the request is
    /// not reopened: Codex may have its answer).
    pub async fn answer(
        &self,
        key: &ApprovalKey,
        answer: &RequestAnswer,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        let (request, result) = {
            let mut shared = lock(&self.shared);
            let (request, result) = shared.approvals.take(key, answer)?;
            shared.answering.insert(
                request.id.clone(),
                WritingApproval {
                    key: request.key(),
                    thread: request.thread_id.clone(),
                    preview_item: request
                        .kind
                        .is_local_preview()
                        .then(|| request.item_id.clone()),
                },
            );
            (request, result)
        };
        let id = request.id.clone();
        let state = Arc::new(AtomicU8::new(QUEUED));
        let line = reply_line(&request.id, &Reply::Result(result));
        let guard = Reopen {
            shared: &self.shared,
            request: Some(request),
            state: Arc::clone(&state),
        };
        let line = line.map_err(Error::Encode)?;
        match write_with(&self.writer()?, line, deadline, state, Some(key.clone())).await {
            Ok(()) => {
                guard.sent();
                Ok(())
            }
            Err(WriteError::NotWritten(err)) => {
                let closed = !lock(&self.shared)
                    .answering
                    .get(&id)
                    .is_some_and(|answer| &answer.key == key);
                drop(guard);
                if closed {
                    // Withdrawn, asked again, or its turn or process ended
                    // before the answer went out.
                    return Err(Error::CodexAnswer(super::AnswerRefused::NotOpen(id)));
                }
                Err(err)
            }
            Err(WriteError::Uncertain(err)) => {
                guard.sent();
                Err(err)
            }
        }
    }

    /// The thread this connection works on.
    pub fn thread_id(&self) -> Option<String> {
        lock(&self.shared).thread_id.clone()
    }

    /// The turn in progress.
    pub fn turn_id(&self) -> Option<String> {
        lock(&self.shared).turn_id.clone()
    }

    /// How many approval requests wait for the user.
    pub fn open_requests(&self) -> usize {
        lock(&self.shared).approvals.len()
    }

    /// How many requests of ours wait for an answer.
    pub fn pending_requests(&self) -> usize {
        self.pending.lock().waiters.len()
    }
}

/// Waits up to `grace` for both tasks to end on their own, then stops them
/// and waits until they are gone.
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
    // A handle may be awaited only until it completes.
    for (task, done) in [(writer_task, writer_done), (reader, reader_done)] {
        if !done {
            task.abort();
            let _ = task.await;
        }
    }
}

fn thread_of(result: &Value) -> Result<String> {
    Ok(result
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .ok_or(Error::Unsupported("the answer names no thread"))?
        .to_owned())
}

/// A text `UserInput`.
pub fn text_input(text: &str) -> Value {
    json!({ "type": "text", "text": text, "text_elements": [] })
}

/// A picture `UserInput` Codex reads from a file (`localImage`). The file
/// is kept until the turn that took it in has ended.
pub fn local_image_input(path: &std::path::Path) -> Value {
    json!({ "type": "localImage", "path": path.to_string_lossy() })
}

fn set(params: &mut Value, key: &str, value: Value) {
    if !params.is_object() {
        *params = json!({});
    }
    if let Some(object) = params.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
}

fn timed_out(what: &'static str) -> Error {
    Error::Stdin(std::io::Error::new(std::io::ErrorKind::TimedOut, what))
}

/// Hands `line` to the writer and waits for it by `deadline`, telling a
/// line that was never written from one that may have been.
async fn write_with(
    writer: &mpsc::Sender<WriteRequest>,
    mut line: String,
    deadline: tokio::time::Instant,
    state: Arc<AtomicU8>,
    approval: Option<ApprovalKey>,
) -> std::result::Result<(), WriteError> {
    line.push('\n');
    let (done, written) = oneshot::channel();
    let request = WriteRequest {
        line,
        approval,
        done,
        state: Arc::clone(&state),
        deadline,
    };
    match tokio::time::timeout_at(deadline, writer.send(request)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return Err(WriteError::NotWritten(Error::SessionClosed)),
        Err(_) => {
            return Err(WriteError::NotWritten(timed_out(
                "the agent stopped reading its input",
            )));
        }
    }
    let cancel = || {
        state
            .compare_exchange(QUEUED, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            .map_or_else(|now| now == CANCELLED, |_| true)
    };
    match tokio::time::timeout_at(deadline, written).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(err))) if state.load(Ordering::Acquire) == CANCELLED => {
            Err(WriteError::NotWritten(Error::Stdin(err)))
        }
        Ok(Ok(Err(err))) => Err(WriteError::Uncertain(Error::Stdin(err))),
        Ok(Err(_)) if cancel() => Err(WriteError::NotWritten(Error::SessionClosed)),
        Ok(Err(_)) => Err(WriteError::Uncertain(Error::SessionClosed)),
        Err(_) if cancel() => Err(WriteError::NotWritten(timed_out(
            "the agent stopped reading its input",
        ))),
        Err(_) => Err(WriteError::Uncertain(Error::WriteUncertain)),
    }
}

/// Owns stdin and writes queued lines whole, one at a time. Ends, closing
/// stdin, when every strong sender is gone.
async fn write_lines(
    mut stdin: impl AsyncWrite + Unpin,
    mut requests: mpsc::Receiver<WriteRequest>,
    shared: SharedState,
) {
    while let Some(WriteRequest {
        line,
        approval,
        done,
        state,
        deadline,
    }) = requests.recv().await
    {
        if tokio::time::Instant::now() >= deadline {
            // Nothing of it was written, and nothing will be.
            let _ = state.compare_exchange(QUEUED, CANCELLED, Ordering::AcqRel, Ordering::Acquire);
        }
        let claimed = match &approval {
            None => state
                .compare_exchange(QUEUED, WRITING, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            // Under the lock the reader takes to close a request: either the
            // request is still the one answered and the line goes out, or
            // it was closed and the line never does.
            Some(key) => {
                let mut shared = lock(&shared);
                let current = shared
                    .answering
                    .get(&key.id)
                    .is_some_and(|answer| &answer.key == key);
                if current
                    && state
                        .compare_exchange(QUEUED, WRITING, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    shared.answering.remove(&key.id);
                    true
                } else {
                    let _ = state.compare_exchange(
                        QUEUED,
                        CANCELLED,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    false
                }
            }
        };
        if !claimed {
            let _ = done.send(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the line was given up before it was written",
            )));
            continue;
        }
        let written = async {
            stdin.write_all(line.as_bytes()).await?;
            stdin.flush().await
        }
        .await;
        let failed = written.is_err();
        let _ = done.send(written);
        if failed {
            break;
        }
    }
    let _ = stdin.shutdown().await;
}

#[derive(Debug)]
struct WritingApproval {
    key: ApprovalKey,
    thread: String,
    preview_item: Option<String>,
}

struct Reader {
    outputs: mpsc::Sender<Output>,
    consumer_alive: bool,
    writer: mpsc::WeakSender<WriteRequest>,
    pending: Pending,
    shared: SharedState,
    translator: Translator,
}

impl Reader {
    async fn run(mut self, stdout: impl AsyncRead + Unpin, max_line_bytes: usize) {
        let mut reader = BufReader::with_capacity(READ_BUFFER_BYTES, stdout);
        let mut buf = Vec::new();
        loop {
            let read = match read_bounded_line(&mut reader, &mut buf, max_line_bytes).await {
                Ok(read) => read,
                Err(err) => {
                    tracing::warn!(%err, "reading codex stdout failed");
                    break;
                }
            };
            match read {
                LineRead::Eof => break,
                LineRead::TooLong { bytes } => self.too_long(&buf, bytes).await,
                LineRead::Line => {
                    let line = String::from_utf8_lossy(&buf);
                    match classify(&line) {
                        Ok(incoming) => self.incoming(incoming).await,
                        Err(err) => {
                            // Only the category: the line is the agent's text.
                            tracing::warn!(%err, bytes = buf.len(), "skipping a codex line");
                            let head = head_fields(&buf[..buf.len().min(super::rpc::HEAD_BYTES)]);
                            self.unreadable(head, false).await;
                        }
                    }
                }
            }
        }
        self.ended().await;
    }

    async fn incoming(&mut self, incoming: Incoming) {
        match incoming {
            Incoming::Response { id, result } => {
                let Some((waiter, watch)) = self.pending.take(&id) else {
                    return;
                };
                // The thread or turn Codex acknowledged is recorded before
                // the caller wakes up, in stream order.
                match watch {
                    Watch::Thread => {
                        if let Some(thread) = result.pointer("/thread/id").and_then(Value::as_str) {
                            self.translator.thread_acknowledged(thread);
                        }
                    }
                    Watch::Turn => {
                        if let Some(turn) = result.pointer("/turn/id").and_then(Value::as_str) {
                            self.translator.turn_acknowledged(turn);
                        }
                    }
                    Watch::Steer { tag, expected } => {
                        // Without a turn id the message went into the turn
                        // it was sent to.
                        let turn = result
                            .get("turnId")
                            .and_then(Value::as_str)
                            .unwrap_or(&expected);
                        let current = self.translator.turn_id();
                        // The turn in progress, or the one it was sent to
                        // that ended before the answer was read: Codex took
                        // the message either way, and says so once.
                        if current == Some(turn) || turn == expected {
                            let turn_id = turn.to_owned();
                            self.deliver(Output::Steered { turn_id, tag }).await;
                        } else {
                            let _ = waiter.send(Err(Failure::SteeredElsewhere));
                            return;
                        }
                    }
                    Watch::Nothing => {}
                }
                self.sync_shared();
                let _ = waiter.send(Ok(result));
            }
            Incoming::Error {
                id: Some(id),
                error,
            } => {
                if let Some((waiter, _)) = self.pending.take(&id) {
                    let _ = waiter.send(Err(Failure::Rpc(error)));
                }
            }
            Incoming::Error { id: None, error } => {
                tracing::warn!(code = error.code, "codex reported an error without an id");
            }
            Incoming::Notification { method, params } => {
                self.notification(&method, params).await;
            }
            Incoming::Request { id, method, params } => {
                self.server_request(id, &method, params).await;
            }
        }
    }

    /// Mirrors the translator's thread and turn for the callers.
    fn sync_shared(&self) {
        let mut shared = lock(&self.shared);
        if let Some(thread) = self.translator.thread_id() {
            shared.thread_id = Some(thread.to_owned());
        }
        shared.turn_id = self.translator.turn_id().map(str::to_owned);
    }

    async fn notification(&mut self, method: &str, params: Value) {
        if matches!(method, "item/started" | "item/completed")
            && let (Some(thread), Some(turn), Some(item)) = (
                params["threadId"].as_str(),
                params["turnId"].as_str(),
                params["item"]["id"].as_str(),
            )
        {
            let closed = {
                let mut shared = lock(&self.shared);
                let mut closed: Vec<_> = shared
                    .approvals
                    .withdraw_preview_item(thread, turn, item)
                    .into_iter()
                    .map(|r| (r.id, r.turn_id))
                    .collect();
                closed.extend(
                    shared
                        .answering
                        .extract_if(|_, a| {
                            a.thread == thread
                                && a.key.turn_id == turn
                                && a.preview_item.as_deref() == Some(item)
                        })
                        .map(|(_, a)| (a.key.id, a.key.turn_id)),
                );
                closed
            };
            for (id, turn_id) in closed {
                self.deliver(Output::RequestClosed {
                    id,
                    turn_id,
                    reason: RequestClosed::CancelledByAgent,
                })
                .await;
            }
        }
        if method == "serverRequest/resolved" {
            let resolved = serde_json::from_value::<wire::RequestResolved>(params.clone()).ok();
            let closed = resolved.and_then(|resolved| {
                let mut shared = lock(&self.shared);
                // Only a resolution from the request's own thread closes it.
                let ours = shared
                    .approvals
                    .peek(&resolved.request_id)
                    .is_some_and(|request| {
                        resolved.thread_id.as_deref() == Some(request.thread_id.as_str())
                    });
                if ours {
                    return shared
                        .approvals
                        .resolved(&resolved.request_id)
                        .map(|request| (request.id, request.turn_id));
                }
                // An answer still on its way to stdin: Codex withdrew the
                // request first, so the answer must not go out.
                let answering = shared
                    .answering
                    .get(&resolved.request_id)
                    .is_some_and(|answer| {
                        resolved.thread_id.as_deref() == Some(answer.thread.as_str())
                    });
                if answering {
                    return shared
                        .answering
                        .remove(&resolved.request_id)
                        .map(|answer| (answer.key.id, answer.key.turn_id));
                }
                None
            });
            if let Some((id, turn_id)) = closed {
                // The user's answer never reached Codex: the agent withdrew it.
                self.deliver(Output::RequestClosed {
                    id,
                    turn_id,
                    reason: RequestClosed::CancelledByAgent,
                })
                .await;
            }
        }
        let outputs = self.translator.notification(method, params);
        self.forward(outputs).await;
    }

    /// Delivers translated outputs; the requests of a turn that ended are
    /// closed before its end is delivered.
    async fn forward(&mut self, outputs: Vec<Output>) {
        self.sync_shared();
        for output in outputs {
            if let Output::Event(AgentEvent::TurnCompleted(summary)) = &output {
                let closed = summary
                    .id
                    .as_deref()
                    .map(|turn| {
                        let mut shared = lock(&self.shared);
                        // An answer not yet written belongs to the ended turn.
                        shared
                            .answering
                            .retain(|_, answer| answer.key.turn_id != turn);
                        shared.approvals.turn_ended(turn)
                    })
                    .unwrap_or_default();
                for request in closed {
                    self.deliver(Output::RequestClosed {
                        id: request.id,
                        turn_id: request.turn_id,
                        reason: RequestClosed::TurnStopped,
                    })
                    .await;
                }
            }
            self.deliver(output).await;
        }
    }

    async fn server_request(&mut self, id: RpcId, method: &str, params: Value) {
        let action = self.translator.server_request(id.clone(), method, params);
        let recognized = matches!(&action, RequestAction::Ask(_));
        // A malformed replacement must not leave a prior preview approval
        // writable under the same RPC id.
        let replaced = {
            let mut shared = lock(&self.shared);
            if recognized
                || shared
                    .answering
                    .get(&id)
                    .is_some_and(|a| a.preview_item.is_some())
            {
                shared.answering.remove(&id);
            }
            if recognized || shared.approvals.peek(&id).is_some_and(|r| r.is_preview()) {
                shared.approvals.resolved(&id)
            } else {
                None
            }
        };
        if let Some(old) = replaced {
            self.deliver(Output::RequestClosed {
                id: old.id,
                turn_id: old.turn_id,
                reason: RequestClosed::CancelledByAgent,
            })
            .await;
        }
        let request = match action {
            RequestAction::Ask(request) => request,
            RequestAction::Refuse(reply) => {
                self.refuse(id, method, reply).await;
                return;
            }
        };
        // Nobody to ask, or too many open: refuse, never allow.
        let listening = self.consumer_alive && !self.outputs.is_closed();
        let opened = {
            let mut shared = lock(&self.shared);
            if !listening || shared.approvals.len() >= MAX_OPEN_REQUESTS_PER_SESSION {
                None
            } else {
                Some(shared.approvals.open(*request))
            }
        };
        let Some(opened) = opened else {
            self.refuse(id, method, super::approval::decline_request(method))
                .await;
            return;
        };
        let key = opened.key();
        self.deliver(Output::Request(Box::new(opened))).await;
        if !self.consumer_alive {
            // The listener left while the request was being delivered: nobody
            // saw it, so it is refused rather than left waiting.
            let unseen = {
                let mut shared = lock(&self.shared);
                shared.approvals.get(&key).is_some() && shared.approvals.resolved(&key.id).is_some()
            };
            if unseen {
                self.refuse(id, method, super::approval::decline_request(method))
                    .await;
            }
        }
    }

    async fn refuse(&mut self, id: RpcId, method: &str, reply: Reply) {
        tracing::info!(
            method = clip(method, MAX_METHOD_BYTES),
            "refusing a codex request"
        );
        match reply_line(&id, &reply) {
            Ok(line) => {
                if let Some(writer) = self.writer.upgrade() {
                    let deadline = tokio::time::Instant::now() + REFUSAL_WRITE_TIMEOUT;
                    let state = Arc::new(AtomicU8::new(QUEUED));
                    if write_with(&writer, line, deadline, state, None)
                        .await
                        .is_err()
                    {
                        tracing::warn!("could not refuse a codex request");
                    }
                }
            }
            Err(err) => tracing::warn!(%err, "could not encode a refusal"),
        }
        self.deliver(Output::RequestRefused {
            id,
            method: clip(method, MAX_METHOD_BYTES),
        })
        .await;
    }

    async fn too_long(&mut self, head: &[u8], bytes: usize) {
        let head = head_fields(head);
        tracing::warn!(
            bytes,
            method = head.method.as_deref().map(|m| clip(m, MAX_METHOD_BYTES)),
            "skipping an over-long codex line"
        );
        if head.is_answer
            && let Some(id) = &head.id
        {
            if let Some((waiter, _)) = self.pending.take(id) {
                let _ = waiter.send(Err(Failure::TooLong(bytes)));
            }
            return;
        }
        if let (Some(id), Some(method)) = (head.id.clone(), head.method.clone()) {
            let reply = if method == COMMAND_APPROVAL || method == FILE_CHANGE_APPROVAL {
                decline()
            } else {
                refusal(&method)
            };
            self.refuse(id, &method, reply).await;
            return;
        }
        self.unreadable(head, true).await;
    }

    /// A notification that could not be read: a lost turn end still ends
    /// the turn; with `report`, any other kind is reported as unknown.
    async fn unreadable(&mut self, head: HeadFields, report: bool) {
        if head.id.is_some() {
            return;
        }
        match head.method.as_deref() {
            Some("turn/completed") => {
                let outputs = self.translator.turn_lost(UNREADABLE_TURN_END);
                self.forward(outputs).await;
            }
            Some(method) if report => {
                let wire_type = clip(method, MAX_METHOD_BYTES);
                self.deliver(Output::Event(AgentEvent::Unknown { wire_type }))
                    .await;
            }
            _ => {}
        }
    }

    /// Stdout closed: the process is gone or going.
    async fn ended(mut self) {
        // No answer can come any more.
        self.pending.close();
        let open = {
            let mut shared = lock(&self.shared);
            shared.ended = true;
            shared.answering.clear();
            shared.approvals.clear()
        };
        for request in open {
            self.deliver(Output::RequestClosed {
                id: request.id,
                turn_id: request.turn_id,
                reason: RequestClosed::ProcessEnded,
            })
            .await;
        }
        let outputs = self.translator.process_ended();
        self.forward(outputs).await;
    }

    async fn deliver(&mut self, output: Output) {
        // Once the consumer is gone, keep reading: a full pipe would stall
        // Codex mid-turn.
        if self.consumer_alive && self.outputs.send(output).await.is_err() {
            self.consumer_alive = false;
        }
    }
}

#[cfg(test)]
mod preview_wire_tests {
    use super::*;
    use navak_core::request::{RequestAnswer, RequestDecision};
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt as _, BufReader, DuplexStream};

    async fn send(server: &mut DuplexStream, message: Value) {
        server
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn next_card(outputs: &mut mpsc::Receiver<Output>) -> ApprovalKey {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Output::Request(request) = outputs.recv().await.expect("fixture closed") {
                    return request.key();
                }
            }
        })
        .await
        .unwrap()
    }
    #[tokio::test]
    async fn replaced_preview_item_or_rpc_never_dispatches_a_late_owner_answer() {
        let (input, lines) = tokio::io::duplex(16384);
        let (mut server, output) = tokio::io::duplex(16384);
        let (client, mut events) =
            Connection::start_with_preview(input, output, 16384, Some("navak_artifacts".into()));
        send(
            &mut server,
            json!({"method":"thread/started","params":{"thread":{"id":"t","model":"fixture"}}}),
        )
        .await;
        send(&mut server,json!({"method":"turn/started","params":{"threadId":"t","turn":{"id":"r","status":"inProgress"}}})).await;
        let item = |id: &str, preset: &str| json!({"method":"item/started","params":{"threadId":"t","turnId":"r","item":{"type":"mcpToolCall","id":id,"server":"navak_artifacts","tool":"browser_viewport","arguments":{"preset":preset}}}});
        let form = json!({"id":7,"method":"mcpServer/elicitation/request","params":{"threadId":"t","turnId":"r","serverName":"navak_artifacts","environmentId":null,"mode":"form","message":"fixture","requestedSchema":{"type":"object","properties":{}},"_meta":{"codex_approval_kind":"mcp_tool_call","tool_name":"browser_viewport","tool_params":{"preset":"phone"},"tool_params_display":[{"name":"preset","value":"phone","display_name":"preset"}]}}});
        send(&mut server, item("first", "phone")).await;
        send(&mut server, form.clone()).await;
        let old = next_card(&mut events).await;
        send(&mut server, item("first", "tablet")).await;
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Output::RequestClosed { id, .. } =
                    events.recv().await.expect("fixture closed")
                    && id == old.id
                {
                    break;
                }
            }
        })
        .await
        .unwrap();
        let allow = RequestAnswer::new(RequestDecision::AllowOnce);
        assert!(
            client
                .answer(
                    &old,
                    &allow,
                    tokio::time::Instant::now() + Duration::from_secs(2)
                )
                .await
                .is_err()
        );
        send(&mut server, item("second", "phone")).await;
        send(&mut server, form.clone()).await;
        let valid = next_card(&mut events).await;
        let mut wrong = form;
        wrong["params"]["_meta"]["tool_params"] = json!({"preset":"tablet"});
        send(&mut server, wrong).await;
        let mut lines = BufReader::new(lines).lines();
        let decline = tokio::time::timeout(Duration::from_secs(3), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&decline).unwrap()["result"]["action"],
            "decline"
        );
        assert!(
            client
                .answer(
                    &valid,
                    &allow,
                    tokio::time::Instant::now() + Duration::from_secs(2)
                )
                .await
                .is_err()
        );
    }
}

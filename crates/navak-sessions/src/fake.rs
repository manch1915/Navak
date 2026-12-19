//! A scripted stand-in for the agent CLI, for offline tests.
//!
//! In automatic mode every message gets a whole turn at once, in the order
//! the real CLI uses for a message sent while idle: acknowledgment `started`,
//! turn start, an echo of the text, turn end, acknowledgment `completed`.
//! In manual mode the test drives each process through its [`FakeControl`]:
//! start turns, take messages in, end turns, or let the process die.
//!
//! Faults: a message whose text is [`PANIC_TEXT`], or an answer with that
//! message, panics the session task that writes it; [`FakeSpawner::stall_writes`] makes writes hang like a CLI
//! that stopped reading stdin; spawns can be delayed, and
//! shutdowns held until the test lets them finish.

use std::collections::VecDeque;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(windows)]
use std::os::windows::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use navak_agents::claude::{
    Delivery, Output, ShutdownOutcome, SpawnOptions, StderrTail, UserAck, UserBlock,
};
use navak_core::event::{AgentEvent, SessionInfo, TurnOutcome, TurnSummary};
use tokio::sync::mpsc;

use navak_agents::claude::ToolRequest;
use navak_agents::claude::answer::{Asked, response};
use navak_core::request::RequestAnswer;

use crate::agent::{
    AgentError, AgentProcess, AgentSpawner, AnsweredRequest, BoxFuture, LiveChange, ProcessControl,
    Spawned,
};
use navak_core::model::JobAccounting;

/// Processor time every fake job reports, so tests can tell it arrived.
pub(crate) const FAKE_JOB_CPU_MS: u64 = 42;

/// Writing a message with this text panics the task that writes it.
pub(crate) const PANIC_TEXT: &str = "__panic__";

/// What a fake process received on its stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Input {
    User(String),
    Interrupt,
    /// A live change, as the agent would have been asked.
    Change(LiveChange),
    /// The answer to a request, as Claude Code would have been sent it.
    Answer(String, serde_json::Value),
}

#[derive(Debug, Default)]
struct State {
    spawns: Vec<SpawnOptions>,
    fail_next: VecDeque<String>,
    live: usize,
    max_live: usize,
    processes: Vec<FakeControl>,
    spawn_delay: Duration,
    stall_writes: bool,
    /// Interrupts are taken in but never answered, like a CLI stuck in a call.
    ignore_interrupts: bool,
    /// Writing an interrupt fails, like a process that closed its input.
    fail_interrupts: bool,
    /// How live changes are answered.
    changes: Changes,
    /// While set and not opened, every shutdown waits on it.
    shutdown_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Pid every process spawned from now on reports, instead of a made-up one.
    pid: Option<u32>,
    /// After a kill, a descendant of processes spawned from now on stays in
    /// the job this long (`None`: for good), like one that ignores its pipes.
    linger: Option<Option<Duration>>,
}

/// How a fake process answers live changes.
#[derive(Debug, Clone, Default)]
pub(crate) enum Changes {
    /// Confirmed at once.
    #[default]
    Confirm,
    /// Confirmed once the gate opens.
    Held(Arc<tokio::sync::Semaphore>),
    /// Refused, with these words.
    Refuse(String),
    /// Never answered, never failed: the line never left.
    Stall,
    /// Answered in this order, one answer per change; confirmed once used up.
    Scripted(Arc<Mutex<VecDeque<ChangeAnswer>>>),
}

/// A scripted answer to one live change.
#[derive(Debug, Clone)]
pub(crate) enum ChangeAnswer {
    /// Not answered in time: the change may or may not have taken.
    TimedOut,
    /// Refused, with these words.
    Refused(String),
}

/// Holds every fake shutdown until [`ShutdownGate::open`]: a test can act
/// while a process is still on its way out, without depending on timing.
#[derive(Debug, Clone)]
pub(crate) struct ShutdownGate(Arc<tokio::sync::Semaphore>);

impl ShutdownGate {
    /// Lets every held and future shutdown finish.
    pub(crate) fn open(&self) {
        // A closed semaphore fails every acquire at once, which is the release.
        self.0.close();
    }
}

/// The fake spawner; cheap to share between the manager and the test.
#[derive(Debug, Clone)]
pub(crate) struct FakeSpawner {
    manual: bool,
    state: Arc<Mutex<State>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FakeSpawner {
    pub(crate) fn new(manual: bool) -> Self {
        Self {
            manual,
            state: Arc::default(),
        }
    }

    /// Makes the next spawn fail with `message`.
    pub(crate) fn fail_next(&self, message: &str) {
        lock(&self.state).fail_next.push_back(message.to_owned());
    }

    /// Spawns take this long.
    pub(crate) fn set_spawn_delay(&self, delay: Duration) {
        lock(&self.state).spawn_delay = delay;
    }

    /// Shutdowns from now on wait until the returned gate is opened.
    pub(crate) fn hold_shutdowns(&self) -> ShutdownGate {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        lock(&self.state).shutdown_gate = Some(Arc::clone(&gate));
        ShutdownGate(gate)
    }

    /// Processes spawned from now on report `pid`, so the process list finds
    /// a real process under them.
    #[cfg(windows)]
    pub(crate) fn use_pid(&self, pid: u32) {
        lock(&self.state).pid = Some(pid);
    }

    /// After a kill, processes spawned from now on keep a descendant in their
    /// job for `linger` (`None`: for good).
    pub(crate) fn linger_after_kill(&self, linger: Option<Duration>) {
        lock(&self.state).linger = Some(linger);
    }

    /// Processes spawned from now on never answer an interrupt.
    pub(crate) fn ignore_interrupts(&self) {
        lock(&self.state).ignore_interrupts = true;
    }

    /// Processes spawned from now on fail to take an interrupt.
    pub(crate) fn fail_interrupts(&self) {
        lock(&self.state).fail_interrupts = true;
    }

    /// Live changes of processes spawned from now on wait until the returned
    /// gate opens (the change is in effect at once, only the answer waits).
    pub(crate) fn hold_changes(&self) -> ShutdownGate {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        lock(&self.state).changes = Changes::Held(Arc::clone(&gate));
        ShutdownGate(gate)
    }

    /// Live changes of processes spawned from now on are refused with `words`.
    pub(crate) fn refuse_changes(&self, words: &str) {
        lock(&self.state).changes = Changes::Refuse(words.to_owned());
    }

    /// Live changes of processes spawned from now on get `answers`, in order.
    pub(crate) fn script_changes(&self, answers: Vec<ChangeAnswer>) {
        lock(&self.state).changes = Changes::Scripted(Arc::new(Mutex::new(answers.into())));
    }

    /// Live changes of processes spawned from now on never finish.
    pub(crate) fn stall_changes(&self) {
        lock(&self.state).changes = Changes::Stall;
    }

    /// Writes to processes spawned from now on never complete.
    pub(crate) fn stall_writes(&self) {
        lock(&self.state).stall_writes = true;
    }

    /// Options of every spawn so far, in order.
    pub(crate) fn spawns(&self) -> Vec<SpawnOptions> {
        lock(&self.state).spawns.clone()
    }

    /// Fake processes alive right now.
    pub(crate) fn live(&self) -> usize {
        lock(&self.state).live
    }

    /// The most fake processes that were ever alive at once.
    pub(crate) fn max_live(&self) -> usize {
        lock(&self.state).max_live
    }

    /// Control of the `n`th successfully spawned process.
    pub(crate) fn process(&self, n: usize) -> FakeControl {
        match lock(&self.state).processes.get(n) {
            Some(control) => control.clone(),
            None => panic!("process {n} was never spawned"),
        }
    }

    /// How many processes were spawned successfully.
    pub(crate) fn spawned(&self) -> usize {
        lock(&self.state).processes.len()
    }
}

impl AgentSpawner for FakeSpawner {
    fn spawn(
        &self,
        options: crate::agent::SpawnOptions,
    ) -> BoxFuture<'static, Result<Spawned, AgentError>> {
        let manual = self.manual;
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            // What the real Claude Code spawner would start, through the
            // same conversion.
            let options = options.claude_cli()?;
            let delay = {
                let mut guard = lock(&state);
                guard.spawns.push(options.clone());
                guard.spawn_delay
            };
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let mut guard = lock(&state);
            if let Some(message) = guard.fail_next.pop_front() {
                return Err(AgentError::Spawn {
                    program: options.executable,
                    source: std::io::Error::other(message),
                });
            }
            let n = guard.processes.len();
            let (tx, rx) = mpsc::channel(64);
            let inner = Arc::new(Inner {
                pid: guard.pid.unwrap_or(10_000 + u32::try_from(n).unwrap_or(0)),
                session_id: options.resume.unwrap_or_else(|| format!("agent-{n}")),
                manual,
                stall_writes: guard.stall_writes,
                ignore_interrupts: guard.ignore_interrupts,
                fail_interrupts: guard.fail_interrupts,
                changes: guard.changes.clone(),
                events: Mutex::new(Some(tx)),
                script: Mutex::new(Script::default()),
                written: tokio::sync::Notify::new(),
                tail: StderrTail::new(20),
                alive: AtomicBool::new(true),
                killed: tokio::sync::Notify::new(),
                terminated: AtomicBool::new(false),
                announced: Mutex::new(None),
                linger: guard.linger,
                killed_at: Mutex::new(None),
                spawner: Arc::clone(&state),
            });
            guard.live += 1;
            guard.max_live = guard.max_live.max(guard.live);
            guard.processes.push(FakeControl(Arc::clone(&inner)));
            Ok(Spawned {
                process: Box::new(FakeProcess(inner)),
                events: rx,
            })
        })
    }
}

/// What a process received, and how far its turns got.
#[derive(Debug, Default)]
struct Script {
    lose_answer_receipt: bool,
    inputs: Vec<Input>,
    /// Uuids of the user messages, in arrival order.
    uuids: Vec<String>,
    /// How many user messages a turn has taken in.
    taken: usize,
    /// How many taken messages were acknowledged as finished.
    finished: usize,
    /// Messages written as blocks, in arrival order.
    blocks: Vec<Vec<UserBlock>>,
    /// Requests asked and not answered or withdrawn, with what answering
    /// them needs.
    asking: Vec<(String, String, serde_json::Value)>,
    /// Requests asked so far, for their ids.
    asked: usize,
}

#[derive(Debug)]
struct Inner {
    pid: u32,
    session_id: String,
    manual: bool,
    stall_writes: bool,
    ignore_interrupts: bool,
    fail_interrupts: bool,
    changes: Changes,
    events: Mutex<Option<mpsc::Sender<Output>>>,
    script: Mutex<Script>,
    /// Signalled on every message written, so a turn can wait for its input.
    written: tokio::sync::Notify,
    tail: StderrTail,
    alive: AtomicBool,
    /// Signalled when the tree is killed from outside, ending a held shutdown.
    killed: tokio::sync::Notify,
    /// Killed through its [`ProcessControl`], like a terminated job.
    terminated: AtomicBool,
    /// The conversation id the adapter has seen, delivered or not.
    announced: Mutex<Option<String>>,
    /// See [`FakeSpawner::linger_after_kill`].
    linger: Option<Option<Duration>>,
    /// When the tree was killed through its [`ProcessControl`].
    killed_at: Mutex<Option<std::time::Instant>>,
    spawner: Arc<Mutex<State>>,
}

impl Inner {
    async fn emit(&self, output: Output) {
        let tx = lock(&self.events).clone();
        if let Some(tx) = tx {
            let _ = tx.send(output).await;
        }
    }

    async fn ack(&self, uuid: String, delivery: Delivery) {
        self.emit(Output::Ack(UserAck { uuid, delivery })).await;
    }

    /// Ends the process: its event stream closes once buffered events are read.
    fn kill(&self) {
        lock(&self.events).take();
        if self.alive.swap(false, Ordering::AcqRel) {
            lock(&self.spawner).live -= 1;
        }
    }

    /// Whether a descendant is still in the job after the kill.
    fn descendant_alive(&self) -> bool {
        let Some(linger) = self.linger else {
            return false;
        };
        match *lock(&self.killed_at) {
            None => self.alive.load(Ordering::Acquire),
            Some(at) => linger.is_none_or(|linger| at.elapsed() < linger),
        }
    }

    /// Processes in the job right now.
    fn active(&self) -> u32 {
        u32::from(self.alive.load(Ordering::Acquire) || self.descendant_alive())
    }

    fn started(&self) -> Output {
        // Like the adapter, which remembers the id before it delivers the event.
        *lock(&self.announced) = Some(self.session_id.clone());
        Output::Event(AgentEvent::SessionStarted(Box::new(SessionInfo {
            session_id: self.session_id.clone(),
            ..SessionInfo::default()
        })))
    }

    fn completed(&self, outcome: TurnOutcome, result: Option<String>) -> Output {
        Output::Event(AgentEvent::TurnCompleted(TurnSummary {
            outcome,
            result,
            terminal_reason: None,
            duration_ms: 1,
            total_cost_usd: None,
            session_id: Some(self.session_id.clone()),
            turn_id: None,
            usage: None,
            duration_api_ms: None,
            num_turns: None,
            id: None,
        }))
    }

    /// Takes the next waiting message into the turn; its uuid, if any.
    fn take_next(&self) -> Option<String> {
        let mut script = lock(&self.script);
        let uuid = script.uuids.get(script.taken).cloned()?;
        script.taken += 1;
        Some(uuid)
    }

    /// Uuids of taken messages not yet acknowledged as finished.
    fn finish_taken(&self) -> Vec<String> {
        let mut script = lock(&self.script);
        let pending = script.uuids[script.finished..script.taken].to_vec();
        script.finished = script.taken;
        pending
    }
}

/// The test's handle on one fake process.
#[derive(Debug, Clone)]
pub(crate) struct FakeControl(Arc<Inner>);

impl FakeControl {
    /// Simulate a transport failure after the peer may already have read the answer.
    pub(crate) fn lose_next_answer_receipt(&self) {
        lock(&self.0.script).lose_answer_receipt = true;
    }

    /// Everything written to the process so far.
    pub(crate) fn inputs(&self) -> Vec<Input> {
        lock(&self.0.script).inputs.clone()
    }

    /// The messages written as blocks (those with attachments).
    pub(crate) fn blocks(&self) -> Vec<Vec<UserBlock>> {
        lock(&self.0.script).blocks.clone()
    }

    /// Just the user messages.
    pub(crate) fn texts(&self) -> Vec<String> {
        self.inputs()
            .into_iter()
            .filter_map(|input| match input {
                Input::User(text) => Some(text),
                Input::Interrupt | Input::Change(_) | Input::Answer(..) => None,
            })
            .collect()
    }

    /// A turn starts and takes in the next waiting message. Like the CLI, it
    /// waits for that message to arrive on stdin first.
    pub(crate) async fn start_turn(&self) {
        loop {
            let notified = self.0.written.notified();
            {
                let script = lock(&self.0.script);
                if script.taken < script.uuids.len() {
                    break;
                }
            }
            notified.await;
        }
        let uuid = self.0.take_next();
        if let Some(uuid) = uuid.clone() {
            self.0.ack(uuid, Delivery::Started).await;
        }
        self.0.emit(self.0.started()).await;
    }

    /// A turn starts without taking in any message of ours.
    pub(crate) async fn bare_turn(&self) {
        self.0.emit(self.0.started()).await;
    }

    /// The running turn takes in the next waiting message (one sent mid-turn).
    pub(crate) async fn take_in(&self) {
        if let Some(uuid) = self.0.take_next() {
            self.0.ack(uuid, Delivery::Started).await;
        }
    }

    /// The turn ends, then the messages it took in are acknowledged (the
    /// order seen for a turn that started idle).
    pub(crate) async fn complete_turn(&self) {
        self.0
            .emit(self.0.completed(TurnOutcome::Completed, Some("ok".into())))
            .await;
        for uuid in self.0.finish_taken() {
            self.0.ack(uuid, Delivery::Completed).await;
        }
    }

    /// [`FakeControl::complete_turn`] with the agent's record id `id` on
    /// the turn's end, as Claude Code gives it.
    pub(crate) async fn complete_turn_as(&self, id: &str) {
        let Output::Event(AgentEvent::TurnCompleted(mut summary)) =
            self.0.completed(TurnOutcome::Completed, Some("ok".into()))
        else {
            unreachable!("a completed turn is a turn end")
        };
        summary.id = Some(id.to_owned());
        self.0
            .emit(Output::Event(AgentEvent::TurnCompleted(summary)))
            .await;
        for uuid in self.0.finish_taken() {
            self.0.ack(uuid, Delivery::Completed).await;
        }
    }

    /// The agent reports its subscription limits.
    pub(crate) async fn report_limits(&self, update: navak_core::limits::LimitsUpdate) {
        self.0
            .emit(Output::Event(AgentEvent::LimitsUpdated(update)))
            .await;
    }

    /// The agent offers `text` as the user's next message.
    pub(crate) async fn suggest(&self, text: &str) {
        self.0
            .emit(Output::Event(AgentEvent::PromptSuggestion {
                text: text.to_owned(),
                turn_id: None,
            }))
            .await;
    }

    /// The messages the turn took in are acknowledged, then the turn ends
    /// (the order seen when a message was folded into a running turn).
    pub(crate) async fn complete_turn_acks_first(&self) {
        for uuid in self.0.finish_taken() {
            self.0.ack(uuid, Delivery::Completed).await;
        }
        self.0
            .emit(self.0.completed(TurnOutcome::Completed, Some("ok".into())))
            .await;
    }

    /// Writes `lines` to the fake stderr and exits on its own.
    pub(crate) fn die(&self, lines: &[&str]) {
        for line in lines {
            self.0.tail.push((*line).to_owned());
        }
        self.0.kill();
    }

    /// The running turn asks the user about `tool` with `input`, like a
    /// `can_use_tool` request; returns the request's id.
    pub(crate) async fn ask(&self, tool: &str, input: serde_json::Value) -> String {
        let id = {
            let mut script = lock(&self.0.script);
            script.asked += 1;
            format!("{}-request-{}", self.0.pid, script.asked)
        };
        self.ask_as(&id, tool, input).await
    }

    /// [`FakeControl::ask`] under the agent's own request id `id`.
    pub(crate) async fn ask_as(&self, id: &str, tool: &str, input: serde_json::Value) -> String {
        self.ask_with(
            id,
            serde_json::json!({
                "tool_name": tool,
                "display_name": tool,
                "input": input,
                "tool_use_id": format!("toolu_{id}"),
                "permission_suggestions": [{"type": "addRules", "rules": [{"toolName": tool}],
                                            "behavior": "allow", "destination": "localSettings"}],
            }),
        )
        .await
    }

    /// The running turn asks under `id` with the `can_use_tool` body `body`.
    pub(crate) async fn ask_with(&self, id: &str, body: serde_json::Value) -> String {
        let id = id.to_owned();
        let request: ToolRequest =
            serde_json::from_value(body).unwrap_or_else(|err| panic!("fake request: {err}"));
        lock(&self.0.script).asking.push((
            id.clone(),
            request.tool_name.clone(),
            request.input.clone(),
        ));
        let request = ToolRequest {
            request_id: id.clone(),
            ..request
        }
        .described();
        self.0.emit(Output::Request(Box::new(request))).await;
        id
    }

    /// The process asks under `id` with a request that cannot be read.
    pub(crate) async fn ask_malformed(&self, id: &str) {
        self.0.emit(Output::MalformedRequest(id.to_owned())).await;
    }

    /// The process withdraws request `id` on its own.
    pub(crate) async fn withdraw(&self, id: &str) {
        lock(&self.0.script)
            .asking
            .retain(|(open, _, _)| open != id);
        self.0.emit(Output::RequestCancelled(id.to_owned())).await;
    }

    /// The process prints the echo of something it did on its own (a
    /// settings change) under a uuid nobody sent.
    pub(crate) async fn echo_own_line(&self) {
        self.0.ack("cli-own".to_owned(), Delivery::Started).await;
    }

    /// The process tells its adapter its conversation id (written to its
    /// transcript) without the event reaching the session yet.
    pub(crate) fn announce_id(&self) {
        *lock(&self.0.announced) = Some(self.0.session_id.clone());
    }

    /// Whether anything of the process's tree is still in its job.
    pub(crate) fn tree_active(&self) -> bool {
        self.0.active() > 0
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.0.alive.load(Ordering::Acquire)
    }
}

/// The fake's [`ProcessControl`]: kills like a terminated job object.
#[derive(Debug)]
struct FakeTree(Weak<Inner>);

impl ProcessControl for FakeTree {
    fn terminate(&self) -> bool {
        let Some(inner) = self.0.upgrade() else {
            return false;
        };
        let was_alive = inner.alive.load(Ordering::Acquire);
        lock(&inner.killed_at).get_or_insert_with(std::time::Instant::now);
        inner.terminated.store(true, Ordering::Release);
        inner.kill();
        // A permit is kept if no shutdown waits yet.
        inner.killed.notify_one();
        was_alive
    }

    fn accounting(&self) -> Option<JobAccounting> {
        let inner = self.0.upgrade()?;
        Some(JobAccounting {
            cpu_time_ms: FAKE_JOB_CPU_MS,
            active_processes: inner.active(),
            total_processes: 1,
        })
    }

    fn hold(&self) -> Option<Arc<dyn ProcessControl>> {
        Some(Arc::new(Self(Weak::clone(&self.0))))
    }
}

struct FakeProcess(Arc<Inner>);

impl Drop for FakeProcess {
    fn drop(&mut self) {
        // Like the job object: dropping the handle kills the process.
        self.0.kill();
    }
}

impl AgentProcess for FakeProcess {
    fn pid(&self) -> u32 {
        self.0.pid
    }

    fn send_user_text<'a>(
        &'a self,
        text: &'a str,
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            if !self.0.alive.load(Ordering::Acquire) {
                return Err(AgentError::SessionClosed);
            }
            if text == PANIC_TEXT {
                panic!("injected panic while writing a message");
            }
            if self.0.stall_writes {
                std::future::pending::<()>().await;
            }
            {
                let mut script = lock(&self.0.script);
                script.inputs.push(Input::User(text.to_owned()));
                script.uuids.push(uuid.to_owned());
            }
            self.0.written.notify_waiters();
            if !self.0.manual {
                let control = FakeControl(Arc::clone(&self.0));
                control.start_turn().await;
                self.0
                    .emit(Output::Event(AgentEvent::TextDelta {
                        text: format!("re: {text}"),
                        parent_tool_use_id: None,
                    }))
                    .await;
                control.complete_turn().await;
            }
            Ok(())
        })
    }

    fn send_user_blocks<'a>(
        &'a self,
        blocks: &'a [UserBlock],
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            lock(&self.0.script).blocks.push(blocks.to_vec());
            let text = blocks
                .iter()
                .filter_map(|block| match block {
                    UserBlock::Text(text) => Some(text.as_str()),
                    UserBlock::Image { .. } => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            self.send_user_text(&text, uuid).await
        })
    }

    fn interrupt(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async move {
            if !self.0.alive.load(Ordering::Acquire) {
                return Err(AgentError::SessionClosed);
            }
            if self.0.fail_interrupts {
                return Err(AgentError::Stdin(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "the pipe is being closed",
                )));
            }
            lock(&self.0.script).inputs.push(Input::Interrupt);
            if self.0.ignore_interrupts {
                return Ok(());
            }
            // Like the CLI: what the turn was asking is withdrawn first.
            let asking = std::mem::take(&mut lock(&self.0.script).asking);
            for (id, _, _) in asking {
                self.0.emit(Output::RequestCancelled(id)).await;
            }
            // Like the CLI: the turn ends interrupted, then what it took in is
            // reported cancelled.
            self.0
                .emit(self.0.completed(TurnOutcome::Interrupted, None))
                .await;
            for uuid in self.0.finish_taken() {
                self.0.ack(uuid, Delivery::Cancelled).await;
            }
            Ok(())
        })
    }

    fn answer(
        &self,
        request: AnsweredRequest,
        answer: RequestAnswer,
        _deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let inner = Arc::clone(&self.0);
        Box::pin(async move {
            if !inner.alive.load(Ordering::Acquire) {
                return Err(AgentError::SessionClosed);
            }
            if answer.message.as_deref() == Some(PANIC_TEXT) {
                panic!("injected panic while writing an answer");
            }
            // The same body the real process gets.
            let body = response(
                Asked {
                    tool_name: &request.tool_name,
                    input: &request.input,
                    suggestions: &request.suggestions,
                },
                &answer,
            )?;
            let mut script = lock(&inner.script);
            script.asking.retain(|(open, _, _)| *open != request.id);
            script.inputs.push(Input::Answer(request.id, body));
            if std::mem::take(&mut script.lose_answer_receipt) {
                return Err(AgentError::ControlTimeout);
            }
            Ok(())
        })
    }

    fn change(
        &self,
        change: LiveChange,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let inner = Arc::clone(&self.0);
        Box::pin(async move {
            if !inner.alive.load(Ordering::Acquire) {
                return Err(AgentError::SessionClosed);
            }
            lock(&inner.script).inputs.push(Input::Change(change));
            match inner.changes.clone() {
                Changes::Confirm => Ok(()),
                Changes::Held(gate) => {
                    // A closed gate is the release.
                    match tokio::time::timeout_at(deadline, gate.acquire()).await {
                        Ok(_) => Ok(()),
                        Err(_) => Err(AgentError::ControlTimeout),
                    }
                }
                Changes::Refuse(words) => Err(AgentError::Control(words)),
                Changes::Scripted(answers) => match lock(&answers).pop_front() {
                    None => Ok(()),
                    Some(ChangeAnswer::TimedOut) => Err(AgentError::ControlTimeout),
                    Some(ChangeAnswer::Refused(words)) => Err(AgentError::Control(words)),
                },
                // Like a line the process never took: it fails by the deadline.
                Changes::Stall => {
                    tokio::time::sleep_until(deadline).await;
                    Err(AgentError::Stdin(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "the agent stopped reading its input",
                    )))
                }
            }
        })
    }

    fn stderr_tail(&self) -> StderrTail {
        self.0.tail.clone()
    }

    fn control(&self) -> Arc<dyn ProcessControl> {
        Arc::new(FakeTree(Arc::downgrade(&self.0)))
    }

    fn session_id(&self) -> Option<String> {
        lock(&self.0.announced).clone()
    }

    fn shutdown(
        self: Box<Self>,
        _grace: Duration,
    ) -> BoxFuture<'static, Result<ShutdownOutcome, AgentError>> {
        Box::pin(async move {
            let gate = lock(&self.0.spawner).shutdown_gate.clone();
            if let Some(gate) = gate
                && !self.0.terminated.load(Ordering::Acquire)
            {
                // Never granted a permit: this returns once the gate is closed, or once
                // the tree is killed from outside, like a real process that cannot outlive
                // its terminated job.
                tokio::select! {
                    _ = gate.acquire() => {}
                    () = self.0.killed.notified() => {}
                }
            }
            self.0.kill();
            if self.0.terminated.load(Ordering::Acquire) {
                return Ok(ShutdownOutcome::Exited(ExitStatus::from_raw(1)));
            }
            Ok(ShutdownOutcome::Exited(ExitStatus::from_raw(0)))
        })
    }
}

//! One task per active session: the only owner of that session's process,
//! turn accounting, timers and paused flag.
//!
//! Everything about a session happens in order inside its actor, so there is
//! no lock around session state at all. Slow work never runs inline: a
//! process shutdown (up to the grace period) runs in its own task and the
//! actor keeps serving commands meanwhile; writes to the agent's stdin are
//! bounded by [`ManagerConfig::write_timeout`](crate::ManagerConfig). Store
//! calls are short and awaited inline, which also makes "persist, then
//! announce" trivially ordered.
//!
//! An actor exists only while its session has something going on (a process,
//! a wait for a slot, a queue to deliver); otherwise it retires and is started
//! again on the next request. The paused flag outlives it in the manager. An actor that ends any other way (a panic)
//! hands its session to a replacement that repairs the stored state first;
//! see [`Actor`]'s `Drop`.
//!
//! # Which turn answers which message
//!
//! Every message is written with its own `uuid`, and the CLI reports what it
//! did with it (see [`navak_agents::claude::UserAck`]): `started` when a turn
//! takes it in, `completed` or `cancelled` when that turn is over. A message is
//! `Done` when its own acknowledgment says so, or when a turn ends after the
//! message was taken in, whichever comes first. A message the CLI has not
//! taken in yet keeps the session busy, however long that takes: no timer
//! ever decides that a message was answered.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::manager::PickedSend;
use navak_agents::claude::{
    Delivery, Output, PermissionMode, ShutdownOutcome, StderrTail, UserAck, UserBlock,
};
use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::model::{
    AgentKind, Attachment, AttachmentKind, AttentionReason, DeliveryMode, InterruptState,
    KillOutcome, QueueItem, QueueItemId, QueueStatus, Session, SessionClass, SessionId,
    SessionSettings, SessionState, SettingApplied, SettingsApplied, Timestamp,
};
use navak_core::provider::ProviderId;
use navak_store::Db;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::Instant;

use crate::agent::{
    AgentError, AgentOptions, AgentProcess, ClaudeOptions, CodexOptions, LiveChange,
    ProcessControl, SpawnOptions,
};
use crate::attachments::AttachmentStore;
use crate::error::{Error, Result};
use crate::event::ManagerEvent;
use crate::manager::{ActorStatus, LiveSetting, LiveSettings, Shared};
use crate::mcp::McpAttachment;
use crate::slots::{Acquired, Eviction, SlotPermit};
use crate::title::derive_title;
use navak_agents::codex::Preset;
use navak_agents::codex::mode::EFFORT_LEVELS as CODEX_EFFORT_LEVELS;

mod requests;

/// Commands waiting for one actor. Requests from the public API wait for room
/// (back-pressure on callers); scheduler evictions never wait (see
/// [`Eviction::deliver`]).
pub(crate) const INBOX_CAPACITY: usize = 32;

/// How long a process that already died gets to be reaped and to finish
/// writing stderr before it is killed outright.
const DEAD_PROCESS_GRACE: Duration = Duration::from_secs(2);

/// Stderr lines kept in a session's `last_error`.
const ERROR_TAIL_LINES: usize = 8;

/// Upper bound on queue items skipped in a row because they left the queue
/// between being read and being claimed. Each skip means another writer
/// changed the queue; this only guards against a store that never settles.
const MAX_SKIPS: usize = 64;

/// How long a stop request waits for its turn to end before the engine says
/// it was not confirmed.
pub(crate) const INTERRUPT_CONFIRM_WAIT: Duration = Duration::from_secs(10);

/// How long a live process gets to confirm the settings of one
/// `configure`, all of them together: well inside a client's 30 s call.
pub(crate) const CONFIGURE_WAIT: Duration = Duration::from_secs(8);

/// Which turn a stop is aimed at: the session's turn counter when it was
/// asked for, and whether that turn was running then.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TurnMark {
    pub(crate) turn: u64,
    pub(crate) running: bool,
}

/// A setting a live process is asked to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Model,
    Effort,
    PermissionMode,
}

/// A `configure` whose live changes wait for the agent's answers.
struct Configuring {
    reply: oneshot::Sender<Result<(Session, SettingsApplied)>>,
    /// The row as this `configure` stored it.
    session: Session,
    applied: SettingsApplied,
    pending: Vec<Field>,
    /// The permission mode asked for, if any.
    mode: Option<PermissionMode>,
    /// The values asked for, as stored: what the live process runs with
    /// once it confirms a change.
    asked: SessionSettings,
}

/// How much a permission mode holds the agent back; higher is stricter.
fn strictness(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::Plan => 4,
        PermissionMode::Default => 3,
        PermissionMode::AcceptEdits => 2,
        PermissionMode::Auto => 1,
        PermissionMode::BypassPermissions => 0,
    }
}

impl Field {
    fn live(self) -> LiveSetting {
        match self {
            Self::Model => LiveSetting::Model,
            Self::Effort => LiveSetting::Effort,
            Self::PermissionMode => LiveSetting::PermissionMode,
        }
    }
}

/// Copies the confirmed value of `field` from `asked` into `live`.
fn take_confirmed(live: &mut LiveSettings, field: Field, asked: &SessionSettings) {
    let (to, from) = match field {
        Field::Model => (&mut live.settings.model, &asked.model),
        Field::Effort => (&mut live.settings.effort, &asked.effort),
        Field::PermissionMode => (&mut live.settings.permission_mode, &asked.permission_mode),
    };
    if from.is_some() {
        to.clone_from(from);
    }
    live.unconfirmed.retain(|s| *s != field.live());
}

fn slot(applied: &mut SettingsApplied, field: Field) -> &mut Option<SettingApplied> {
    match field {
        Field::Model => &mut applied.model,
        Field::Effort => &mut applied.effort,
        Field::PermissionMode => &mut applied.permission_mode,
    }
}

/// Effort levels Claude Code takes (`--effort`, `effortLevel`).
pub(crate) const EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Whether `text` would run as a slash command rather than reach the model
/// as a message: such a message cannot go into a running turn.
pub(crate) fn is_slash_command(text: &str) -> bool {
    text.trim_start().starts_with('/')
}

/// `last_error` of a session whose processes the user killed. The session is
/// asleep, not failed: nothing went wrong, and the next message starts it.
pub(crate) const KILLED_BY_USER: &str =
    "the session's processes were killed on request; the next message starts it again";

/// `last_error` of a session whose actor stopped unexpectedly.
const ACTOR_LOST: &str =
    "the session stopped unexpectedly inside Navak (see the engine log); send again to retry";

/// How the actor admits the message to its ordinary queue.
pub(crate) enum SendAdmission {
    Ordinary(Option<String>),
    Picker(PickedSend),
    Plugin(crate::manager::CommitQueue),
    Phone(Box<navak_store::PhoneSend>),
}

/// Requests to an actor.
pub(crate) enum Command {
    Send {
        text: String,
        delivery: DeliveryMode,
        attachments: Vec<Attachment>,
        admission: SendAdmission,
        reply: oneshot::Sender<Result<navak_store::Pushed>>,
    },
    /// Turn a waiting message into one that goes into the running turn.
    Steer {
        item: QueueItemId,
        reply: oneshot::Sender<Result<QueueItem>>,
    },
    /// Change model, effort, permission mode or MCP profile.
    Configure {
        settings: SessionSettings,
        reply: oneshot::Sender<Result<(Session, SettingsApplied)>>,
    },
    ResumeQueue {
        reply: oneshot::Sender<Result<()>>,
    },
    /// Interrupt the turn `mark` names. Ignored once that turn is over.
    Interrupt {
        mark: TurnMark,
        /// Keep delivering the queue after the stop instead of pausing it.
        resume_queue: bool,
        reply: oneshot::Sender<Result<bool>>,
    },
    Sleep {
        reply: oneshot::Sender<Result<()>>,
    },
    /// The MCP servers of the live process changed in a way it cannot take while it runs:
    /// replace it before its next turn. Answers whether there was a process to replace.
    ReplaceForMcp {
        reply: oneshot::Sender<Result<bool>>,
    },
    /// Kill the process tree now, without the graceful exit of `Sleep`.
    Kill {
        reply: oneshot::Sender<Result<KillOutcome>>,
    },
    Delete {
        reply: oneshot::Sender<Result<()>>,
    },
    /// Answer a request of the agent.
    Answer {
        id: navak_core::request::RequestId,
        answer: navak_core::request::RequestAnswer,
        phone: Option<Box<(navak_store::PhoneReject, navak_store::PhoneDecision)>>,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Reply is dropped, not sent, once the actor has ended.
    Shutdown {
        reply: oneshot::Sender<()>,
    },
    /// From the slot scheduler: sleep if idle and the ticket still stands.
    Evict {
        ticket: u64,
    },
    /// The limit hold of `agent` changed: announce the runtime again and move the
    /// queue on if it may. Ignored by a session of another agent.
    LimitHold {
        agent: AgentKind,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Edit, move or cancel a message that still waits. Runs in the actor so
    /// it cannot slip between picking the next message and marking it sent.
    Queue {
        op: QueueOp,
        reply: oneshot::Sender<Result<QueueItem>>,
    },
    /// Move the session to another provider of its agent; only without a process.
    SetProvider {
        provider: Option<ProviderId>,
        model: Option<String>,
        effort: Option<String>,
        reply: oneshot::Sender<Result<Session>>,
    },
}

/// A change to one waiting message.
#[derive(Debug, Clone)]
pub(crate) enum QueueOp {
    Edit(QueueItemId, String),
    Move(QueueItemId, i64),
    Cancel(QueueItemId),
}

impl Command {
    /// Answers the command with an error without carrying it out.
    pub(crate) fn refuse(self, error: impl Fn() -> Error) {
        match self {
            Self::Send { reply, .. } => {
                let _ = reply.send(Err(error()));
            }
            Self::Steer { reply, .. } => {
                let _ = reply.send(Err(error()));
            }
            Self::Configure { reply, .. } => {
                let _ = reply.send(Err(error()));
            }
            Self::ResumeQueue { reply }
            | Self::LimitHold { reply, .. }
            | Self::Sleep { reply }
            | Self::Delete { reply }
            | Self::Answer { reply, .. } => {
                let _ = reply.send(Err(error()));
            }
            Self::Interrupt { reply, .. } => {
                let _ = reply.send(Err(error()));
            }
            Self::Queue { reply, .. } => {
                let _ = reply.send(Err(error()));
            }
            Self::SetProvider { reply, .. } => {
                let _ = reply.send(Err(error()));
            }
            Self::Kill { reply } => {
                let _ = reply.send(Err(error()));
            }
            Self::ReplaceForMcp { reply } => {
                let _ = reply.send(Err(error()));
            }
            Self::Shutdown { .. } | Self::Evict { .. } => {}
        }
    }
}

/// What an actor needs to know about its session to start.
#[derive(Debug, Clone)]
pub(crate) struct Seed {
    pub(crate) id: SessionId,
    pub(crate) class: SessionClass,
    pub(crate) state: SessionState,
    pub(crate) agent_session_id: Option<String>,
    pub(crate) agent: AgentKind,
    /// The session's provider when it is not the built-in one of its agent.
    pub(crate) provider: Option<ProviderId>,
}

impl From<&Session> for Seed {
    fn from(session: &Session) -> Self {
        Self {
            id: session.id.clone(),
            class: session.class,
            state: session.state,
            agent_session_id: session.agent_session_id.clone(),
            agent: session.agent,
            provider: other_provider(session),
        }
    }
}

/// The session's provider when it is not the built-in one of its agent: a custom one,
/// or (written by hand) the built-in one of another agent, which never starts.
fn other_provider(session: &Session) -> Option<ProviderId> {
    session
        .provider
        .clone()
        .filter(|provider| provider.builtin_agent() != Some(session.agent))
}

/// The custom provider a session's process runs on; `None` for the built-in provider of
/// its agent; why not, for the built-in provider of another agent.
fn custom_provider(session: &Session) -> std::result::Result<Option<ProviderId>, String> {
    match other_provider(session) {
        Some(provider) if provider.builtin_agent().is_some() => Err(format!(
            "the session's provider `{provider}` does not run {} sessions; move it to another provider",
            agent_name(session.agent)
        )),
        other => Ok(other),
    }
}

fn agent_name(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => "Claude Code",
        AgentKind::Codex => "Codex",
        AgentKind::Other(id) => id.as_str(),
    }
}

/// Why a permission mode other than `default` is refused for a session on a custom
/// provider.
pub(crate) const CUSTOM_PROVIDER_MODE: &str = "a session on a custom provider runs only in the default permission mode: Claude Code forces it while it keeps the provider's key from the commands it runs";

/// Outputs a write to the process may read ahead while it waits, at most.
/// Past it the process is held back again, the way a full channel holds it;
/// a write waits [`ManagerConfig::write_timeout`](crate::ManagerConfig) at
/// most, so this is only reached by a process that floods its output.
const MAX_READ_AHEAD: usize = 16 * 1024;

/// A live agent process and the slot it occupies.
struct Live {
    process: Box<dyn AgentProcess>,
    events: mpsc::Receiver<Output>,
    /// Outputs read while a write to the process waited for it, oldest
    /// first; handled before anything newer from `events`.
    read_ahead: VecDeque<Output>,
    permit: SlotPermit,
    /// The process's MCP servers; released once the process is gone.
    mcp: Option<McpAttachment>,
    /// What the outbox's check of the process needs; released once the process is gone.
    hold: Option<crate::ProcessHold>,
    /// What the process needs from its provider plan while it runs
    /// ([`ProviderPlan::holding`](crate::ProviderPlan::holding)); released once the
    /// process is gone.
    plan_hold: Option<crate::ProcessHold>,
}

/// One message written to the agent and not finished.
#[derive(Debug)]
struct Flight {
    item: QueueItemId,
    uuid: String,
    /// Written into a running turn, which may finish before taking it in.
    steered: bool,
    /// The CLI has taken the message into a turn.
    started: bool,
}

/// Why a process is being stopped, i.e. what state follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterStop {
    Sleep,
    Fail,
    /// Killed on request: asleep, with [`KILLED_BY_USER`] as the reason.
    Kill,
}

/// A process shutdown running in the background. The slot stays taken until
/// the process is really gone.
struct Stopping {
    task: JoinHandle<std::result::Result<ShutdownOutcome, AgentError>>,
    /// Kills the tree while `task` owns the process, for a kill that arrives
    /// during a graceful stop.
    control: Arc<dyn ProcessControl>,
    /// Set by a kill: keeps the job open until it counts no process, so the
    /// kill is answered (and the slot freed) only then.
    held: Option<Arc<dyn ProcessControl>>,
    permit: SlotPermit,
    mcp: Option<McpAttachment>,
    hold: Option<crate::ProcessHold>,
    plan_hold: Option<crate::ProcessHold>,
    tail: StderrTail,
    then: AfterStop,
}

/// The actor is on its way out.
enum Exit {
    Delete(
        oneshot::Sender<Result<()>>,
        crate::preview_lease::DeletingPreview,
    ),
    Shutdown,
}

/// Outcome of handing one message to the agent.
enum Sent {
    /// Claimed and written (or the write failed and the process is being failed).
    Written(QueueItem),
    /// The message left the queue before it could be claimed.
    Skipped,
    /// The store could not record the claim; the queue is paused.
    StoreFailed,
    /// The engine is draining for a shutdown: the message stays queued.
    Held,
    /// Meant for the running turn, which the agent no longer had: back at
    /// the head of the queue, to go as a turn of its own.
    Requeued(QueueItem),
}

pub(crate) struct Actor {
    id: SessionId,
    class: SessionClass,
    state: SessionState,
    agent_session_id: Option<String>,
    agent: AgentKind,
    /// The session's provider when it is not the built-in one of its agent (see
    /// [`Seed::provider`]); read again at every wake.
    provider: Option<ProviderId>,
    /// The preset the live Codex process runs under; `None` without one.
    codex_preset: Option<Preset>,
    shared: Arc<Shared>,
    inbox: mpsc::Receiver<Command>,
    /// Own sender, handed to the scheduler while idle so it can ask us to sleep.
    me: mpsc::Sender<Command>,
    status: Arc<ActorStatus>,
    live: Option<Live>,
    stopping: Option<Stopping>,
    waiting: Option<oneshot::Receiver<SlotPermit>>,
    /// Messages written to the agent and not finished, oldest first. More than
    /// one only after steering.
    in_flight: VecDeque<Flight>,
    /// The agent is in a turn: from a turn start (or a message being taken
    /// in) until `TurnCompleted`. Covers turns the manager did not expect.
    turn_running: bool,
    /// The agent's record id of the last turn's end, for the suggestion that
    /// follows it.
    last_turn_id: Option<String>,
    last_outcome: Option<TurnOutcome>,
    idle_at: Option<Instant>,
    /// A stop request waits for its turn to end until then.
    interrupt_until: Option<Instant>,
    /// The turn the pending stop request was written for.
    interrupt_turn: u64,
    /// Turns started by this actor's processes so far.
    turn: u64,
    /// A `configure` waiting for the live process's answers; no turn starts
    /// meanwhile.
    configuring: Option<Configuring>,
    /// The live changes of `configuring`, answered in any order.
    changes: JoinSet<(Field, std::result::Result<(), AgentError>)>,
    /// The live process may run under another permission mode than the
    /// stored one: it is replaced before it starts another turn.
    retire_process: bool,
    /// The permission mode the live process is known to run under: the one
    /// it started with, or the last change it confirmed.
    process_mode: PermissionMode,
    /// The loosest permission mode the live process may run under: its
    /// confirmed one, or a looser change it never confirmed. A later change
    /// that is not confirmed either does not take this back.
    loosest_mode: PermissionMode,
    /// Requests of the agent waiting for the user, oldest first.
    requests: Vec<requests::OpenRequest>,
    /// Requests closed with the process; their attention mark is cleared
    /// once the process is gone.
    clear_waiting: bool,
    paused: bool,
    exit: Option<Exit>,
    sleep_replies: Vec<oneshot::Sender<Result<()>>>,
    /// Kill requests waiting for the process to be gone.
    kill_replies: Vec<oneshot::Sender<Result<KillOutcome>>>,
    /// Shutdown replies are never sent: they drop when the actor ends.
    shutdown_replies: Vec<oneshot::Sender<()>>,
    done: bool,
    /// Messages a crashed predecessor left `Sending`; repaired before anything else.
    recover: Option<Vec<QueueItemId>>,
    /// Set on every orderly end; `Drop` without it means the task died.
    finished: bool,
    /// The provider plan's hold of the process being started, from the plan until the
    /// process is live (then [`Live::plan_hold`] keeps it) or the start fails.
    starting_plan_hold: Option<crate::ProcessHold>,
}

/// Gives the next process what the outbox's guard asks for; what must live with the
/// process is returned.
fn apply_guard(
    launch: &mut SpawnOptions,
    guard: crate::CommandGuard,
) -> Option<crate::ProcessHold> {
    let hold = guard.hold;
    match &mut launch.agent {
        AgentOptions::Claude(options) => {
            options.settings = guard.claude_settings;
            options.env.0.extend(guard.env.0);
        }
        AgentOptions::Codex(options) => {
            options.guard_config = guard.codex_config;
            options.env.0.extend(guard.env.0);
        }
        // ACP has no hook to put the guard in: the agent's own permission
        // requests are what the user answers (docs/DEBT.md).
        AgentOptions::Acp(_) => {}
    }
    hold
}

pub(crate) fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Maps the stored permission mode (the agent's vocabulary) to the CLI flag.
fn permission_mode(stored: Option<&str>) -> std::result::Result<PermissionMode, String> {
    PermissionMode::parse(stored).map_err(|err| err.to_string())
}

async fn join_stopping(
    stopping: &mut Option<Stopping>,
) -> std::result::Result<std::result::Result<ShutdownOutcome, AgentError>, JoinError> {
    match stopping {
        Some(stopping) => (&mut stopping.task).await,
        None => std::future::pending().await,
    }
}

async fn next_output(live: &mut Option<Live>) -> Option<Output> {
    match live {
        Some(live) => match live.read_ahead.pop_front() {
            Some(output) => Some(output),
            None => live.events.recv().await,
        },
        None => std::future::pending().await,
    }
}

/// Waits up to `timeout` for `write` while reading the process's outputs
/// into `read_ahead`, to be handled once the write is over, in the order
/// they came. `None` when the deadline passed first.
///
/// An agent may answer a write only after more output than the channels
/// between it and the session hold: Codex answers `turn/steer` and
/// `turn/interrupt` in stream order, behind whatever the turn streamed
/// first. A session that stopped reading while it waited would hold the
/// reader of the process's stdout back, never see the answer, and fail the
/// process at the deadline, losing the turn.
async fn write_reading_ahead(
    write: impl std::future::Future<Output = std::result::Result<(), AgentError>>,
    events: &mut mpsc::Receiver<Output>,
    read_ahead: &mut VecDeque<Output>,
    timeout: Duration,
) -> Option<std::result::Result<(), AgentError>> {
    let deadline = Instant::now() + timeout;
    tokio::pin!(write);
    let mut open = true;
    loop {
        tokio::select! {
            biased;
            written = &mut write => return Some(written),
            () = tokio::time::sleep_until(deadline) => return None,
            output = events.recv(), if open && read_ahead.len() < MAX_READ_AHEAD => match output {
                Some(output) => read_ahead.push_back(output),
                // The end stays in `events`, behind the outputs read ahead.
                None => open = false,
            },
        }
    }
}

async fn next_permit(waiting: &mut Option<oneshot::Receiver<SlotPermit>>) -> Option<SlotPermit> {
    match waiting {
        Some(rx) => rx.await.ok(),
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// The blocks of a message with attachments; see [`Actor::blocks_of`].
/// Blocking: checks the files. Pictures stay on disk; the agent's writer
/// encodes them from there while it writes the line. Also returns the ids of
/// the attachments that went as pictures, in order.
pub(crate) fn message_parts(
    store: Option<&AttachmentStore>,
    session: &SessionId,
    text: &str,
    attachments: &[Attachment],
) -> (Vec<UserBlock>, Vec<String>) {
    let mut files = Vec::new();
    let mut missing = Vec::new();
    let mut images = Vec::new();
    let mut pictures = Vec::new();
    let mut image_bytes = 0u64;
    for attachment in attachments {
        let Some((store, stored)) =
            store.and_then(|store| Some((store, store.get(session, &attachment.id).ok()?)))
        else {
            missing.push(attachment.name.as_str());
            continue;
        };
        let limits = store.limits();
        match stored.info.kind {
            AttachmentKind::Image => {
                // Checked when the message was queued; checked again, because
                // only this bounds the line the agent reads.
                image_bytes += stored.info.bytes;
                if stored.info.bytes > limits.max_image_bytes
                    || image_bytes > limits.max_image_bytes_per_message
                {
                    missing.push(attachment.name.as_str());
                    continue;
                }
                pictures.push(stored.info.id.clone());
                images.push(UserBlock::Image {
                    media_type: stored.info.media_type,
                    path: stored.path,
                    bytes: stored.info.bytes,
                });
            }
            AttachmentKind::File => files.push((stored.info.name, stored.path)),
        }
    }
    let mut full = text.to_owned();
    let mut note = |line: String| {
        if !full.is_empty() {
            full.push_str(if full.ends_with('\n') { "\n" } else { "\n\n" });
        }
        full.push_str(&line);
    };
    if !files.is_empty() {
        let list: Vec<String> = files
            .iter()
            .map(|(name, path)| format!("- {name}: {}", path.display()))
            .collect();
        note(format!("Attached files:\n{}", list.join("\n")));
    }
    if !missing.is_empty() {
        note(format!(
            "(Attachments no longer available: {})",
            missing.join(", ")
        ));
    }
    let mut blocks = Vec::with_capacity(images.len() + 1);
    if !full.is_empty() {
        blocks.push(UserBlock::Text(full));
    }
    blocks.extend(images);
    (blocks, pictures)
}

fn deliver_all(evictions: Vec<Eviction>) {
    for eviction in evictions {
        eviction.deliver();
    }
}

impl Actor {
    pub(crate) fn new(
        shared: Arc<Shared>,
        seed: Seed,
        inbox: mpsc::Receiver<Command>,
        me: mpsc::Sender<Command>,
        status: Arc<ActorStatus>,
        paused: bool,
        recover: Option<Vec<QueueItemId>>,
    ) -> Self {
        shared.remember_pause(&seed.id, paused);
        Self {
            id: seed.id,
            class: seed.class,
            state: seed.state,
            agent_session_id: seed.agent_session_id,
            agent: seed.agent,
            provider: seed.provider,
            codex_preset: None,
            shared,
            inbox,
            me,
            status,
            live: None,
            stopping: None,
            waiting: None,
            in_flight: VecDeque::new(),
            turn_running: false,
            last_turn_id: None,
            last_outcome: None,
            idle_at: None,
            interrupt_until: None,
            interrupt_turn: 0,
            turn: 0,
            configuring: None,
            changes: JoinSet::new(),
            retire_process: false,
            process_mode: PermissionMode::Default,
            loosest_mode: PermissionMode::Default,
            requests: Vec::new(),
            clear_waiting: false,
            paused,
            exit: None,
            sleep_replies: Vec::new(),
            kill_replies: Vec::new(),
            shutdown_replies: Vec::new(),
            done: false,
            recover,
            finished: false,
            starting_plan_hold: None,
        }
    }

    fn seed(&self) -> Seed {
        Seed {
            id: self.id.clone(),
            class: self.class,
            state: self.state,
            agent_session_id: self.agent_session_id.clone(),
            agent: self.agent,
            provider: self.provider.clone(),
        }
    }

    /// Whether the queue waits for the limits of the session's agent. Those are the
    /// limits of the user's own sign-in: a session on another provider never waits for
    /// them.
    fn limit_held(&self) -> bool {
        self.provider.is_none() && self.shared.is_limit_held(self.agent)
    }

    pub(crate) async fn run(mut self) {
        if let Some(items) = self.recover.take() {
            self.repair(items).await;
        }
        loop {
            tokio::select! {
                joined = join_stopping(&mut self.stopping) => self.on_stopped(joined).await,
                output = next_output(&mut self.live) => self.on_output(output).await,
                command = self.inbox.recv() => match command {
                    Some(command) => self.on_command(command).await,
                    // Unreachable while `me` is held; ends the actor if it ever happens.
                    None => self.done = true,
                },
                permit = next_permit(&mut self.waiting) => self.on_permit(permit).await,
                () = sleep_until(self.idle_at) => self.on_idle_timeout().await,
                () = sleep_until(self.interrupt_until) => self.settle_interrupt(InterruptState::TimedOut),
                Some(answered) = self.changes.join_next(), if !self.changes.is_empty() => {
                    self.on_change(answered).await;
                }
            }
            self.publish_busy();
            if self.done {
                self.unregister();
                return;
            }
            if self.retirable().await && self.try_retire() {
                return;
            }
        }
    }

    /// Publishes whether the agent is busy, and wakes a shutdown waiting for
    /// turns to end when it no longer is.
    fn publish_busy(&self) {
        let busy = self.busy();
        if self.status.busy.swap(busy, Ordering::AcqRel) && !busy {
            self.shared.settled.notify_waiters();
        }
    }

    /// Repairs what a predecessor that died left behind: its messages in
    /// flight become `Interrupted` (the agent may have acted on them) and the
    /// session `Failed`, with the queue paused, as after a process death.
    async fn repair(&mut self, items: Vec<QueueItemId>) {
        for item in items {
            match self.db(move |db| db.queue_item(item)).await {
                Ok(stored) if stored.status == QueueStatus::Sending => {
                    self.set_item(item, QueueStatus::Interrupted, None).await;
                }
                Ok(_) => {}
                Err(err) => tracing::error!(session = %self.id, %err, "could not repair a message"),
            }
        }
        let _ = self
            .set_state(SessionState::Failed, Some(ACTOR_LOST.to_owned()))
            .await;
        // Requests of the dead task were closed with it.
        self.mark_waiting(None).await;
        // Announce the pause, which the constructor set silently.
        self.emit(ManagerEvent::QueuePaused {
            session_id: self.id.clone(),
            paused: true,
        });
        self.emit_runtime();
    }

    // ----- store and announcements -----

    async fn db<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Db) -> navak_store::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        Ok(self.shared.store.call(f).await?)
    }

    fn emit(&self, event: ManagerEvent) {
        self.shared.emit(event);
    }

    /// Persists a state change, then announces it. The in-memory state follows
    /// even when the store fails, so timers and limits keep working on what is
    /// really happening; the failure is returned (and nothing is announced).
    async fn set_state(&mut self, state: SessionState, last_error: Option<String>) -> Result<()> {
        if self.state == state && state != SessionState::Failed {
            return Ok(());
        }
        self.state = state;
        let id = self.id.clone();
        let error = last_error.clone();
        match self
            .db(move |db| db.set_session_state(&id, state, error.as_deref()))
            .await
        {
            Ok(()) => {
                self.emit(ManagerEvent::StateChanged {
                    session_id: self.id.clone(),
                    state,
                    last_error,
                });
                Ok(())
            }
            Err(err) => {
                tracing::error!(session = %self.id, %err, ?state, "could not store state");
                Err(err)
            }
        }
    }

    /// Persists an item's status, then announces it.
    async fn set_item(
        &self,
        item: QueueItemId,
        status: QueueStatus,
        outcome: Option<TurnOutcome>,
    ) -> Option<QueueItem> {
        match self.db(move |db| db.set_queue_status(item, status)).await {
            Ok(stored) => {
                self.emit(ManagerEvent::QueueChanged {
                    answer_starts: false,
                    session_id: self.id.clone(),
                    item: stored.clone(),
                    outcome,
                });
                Some(stored)
            }
            Err(err) => {
                tracing::error!(session = %self.id, %err, ?status, "could not store queue item");
                None
            }
        }
    }

    fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        self.shared.remember_pause(&self.id, paused);
        self.emit(ManagerEvent::QueuePaused {
            session_id: self.id.clone(),
            paused,
        });
        self.emit_runtime();
    }

    async fn touch(&self) {
        let id = self.id.clone();
        let at = now_ms();
        if let Err(err) = self.db(move |db| db.touch_session(&id, at)).await {
            tracing::warn!(session = %self.id, %err, "could not record activity");
        }
    }

    // ----- commands -----

    async fn on_command(&mut self, command: Command) {
        if let Command::Shutdown { reply } = command {
            self.shutdown_replies.push(reply);
            self.begin_shutdown().await;
            return;
        }
        if self.exit.is_some() {
            let id = self.id.clone();
            let deleting = matches!(self.exit, Some(Exit::Delete(..)));
            command.refuse(|| {
                if deleting {
                    Error::Deleted(id.clone())
                } else {
                    Error::ShuttingDown
                }
            });
            return;
        }
        match command {
            Command::Send {
                text,
                delivery,
                attachments,
                admission,
                reply,
            } => {
                let result = self
                    .handle_send(text, delivery, attachments, admission)
                    .await;
                let stored = result.as_ref().is_ok_and(|pushed| !pushed.already_accepted);
                // Answered as soon as the message is stored: waking the
                // session can take a while and the caller should not wait.
                let _ = reply.send(result);
                if stored {
                    self.pump().await;
                }
            }
            Command::ResumeQueue { reply } => {
                self.set_paused(false);
                self.pump().await;
                let _ = reply.send(Ok(()));
            }
            Command::Interrupt {
                mark,
                resume_queue,
                reply,
            } => {
                let result = self.handle_interrupt(mark, resume_queue).await;
                let _ = reply.send(result);
            }
            Command::Steer { item, reply } => {
                let result = self.handle_steer(item).await;
                let stored = result.is_ok();
                let _ = reply.send(result);
                if stored {
                    self.pump().await;
                }
            }
            Command::Configure { settings, reply } => {
                self.handle_configure(settings, reply).await;
            }
            Command::Answer {
                id,
                answer,
                phone,
                reply,
            } => {
                let result = self.handle_answer(id, answer, phone).await;
                let _ = reply.send(result);
            }
            Command::LimitHold { agent, reply } => {
                if agent == self.agent && self.provider.is_none() {
                    self.emit_runtime();
                    self.pump().await;
                }
                let _ = reply.send(Ok(()));
            }
            Command::Sleep { reply } => self.handle_sleep(reply),
            Command::ReplaceForMcp { reply } => {
                // Like a stricter permission mode: the running turn finishes, the queue waits,
                // and the next message goes to a new process started with the new servers.
                let replace = self.live.is_some() || self.state == SessionState::Waking;
                if replace {
                    tracing::debug!(session = %self.id, "MCP servers changed; replacing the process before the next turn");
                    self.retire_process = true;
                }
                let _ = reply.send(Ok(replace));
            }
            Command::Kill { reply } => self.handle_kill(reply).await,
            Command::Delete { reply } => self.begin_delete(reply).await,
            Command::Evict { ticket } => self.handle_evict(ticket),
            Command::Queue { op, reply } => {
                let result = self.handle_queue_op(op).await;
                let _ = reply.send(result);
            }
            Command::SetProvider {
                provider,
                model,
                effort,
                reply,
            } => {
                let result = self.handle_set_provider(provider, model, effort).await;
                let _ = reply.send(result);
            }
            Command::Shutdown { .. } => {}
        }
    }

    /// Moves the session to `provider` (`None`: the built-in one of its agent) with
    /// `model` and `effort` as given (`None`: the agent's default). Only without a
    /// process: a live one would keep talking to the provider it started on.
    async fn handle_set_provider(
        &mut self,
        provider: Option<ProviderId>,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<Session> {
        if self.live.is_some() || self.stopping.is_some() || self.waiting.is_some() {
            return Err(Error::Live(self.id.clone()));
        }
        let id = self.id.clone();
        let session = self
            .db(move |db| {
                let current = db.session(&id)?;
                if current.agent == AgentKind::Codex
                    && current.agent_session_id.is_some()
                    && current.provider.as_ref().is_some_and(ProviderId::is_custom)
                        != provider.as_ref().is_some_and(ProviderId::is_custom)
                {
                    return Ok(None);
                }
                db.move_session_to_provider(
                    &id,
                    provider.as_ref(),
                    model.as_deref(),
                    effort.as_deref(),
                )?;
                db.session(&id).map(Some)
            })
            .await?
            .ok_or_else(|| Error::BadRequest(
                "this Codex thread belongs to another profile; use session handoff to continue it on this account".to_owned()
            ))?;
        self.provider = other_provider(&session);
        self.emit(ManagerEvent::SessionUpdated(session.clone()));
        Ok(session)
    }

    async fn handle_queue_op(&mut self, op: QueueOp) -> Result<QueueItem> {
        let item = self
            .db(move |db| match op {
                QueueOp::Edit(id, text) => db.edit_queue_item(id, &text),
                QueueOp::Move(id, position) => db.move_queue_item(id, position),
                QueueOp::Cancel(id) => db.cancel_queue_item(id),
            })
            .await?;
        self.emit(ManagerEvent::QueueChanged {
            answer_starts: false,
            session_id: self.id.clone(),
            item: item.clone(),
            outcome: None,
        });
        Ok(item)
    }

    async fn handle_send(
        &mut self,
        text: String,
        delivery: DeliveryMode,
        attachments: Vec<Attachment>,
        admission: SendAdmission,
    ) -> Result<navak_store::Pushed> {
        if delivery.is_steer() && is_slash_command(&text) {
            return Err(Error::BadRequest(
                "a slash command cannot go into a running turn; send it after the turn".to_owned(),
            ));
        }
        let steer = delivery.is_steer();
        let id = self.id.clone();
        let message = text.clone();
        let window = self.shared.config.repeat_window;
        let pushed = self
            .db(move |db| match admission {
                SendAdmission::Phone(proof) => db.push_phone_text(&proof, &message),
                SendAdmission::Plugin(commit) => db.push_queue_item_once_with_picks_guarded(
                    &id,
                    &message,
                    &[],
                    &[],
                    DeliveryMode::AfterTurn,
                    None,
                    commit,
                ),
                SendAdmission::Picker(proof) => {
                    proof.enqueue(db, &message, &attachments, delivery, window)
                }
                SendAdmission::Ordinary(client_message_id) => db.push_queue_item_once(
                    &id,
                    &message,
                    &attachments,
                    delivery,
                    client_message_id.as_deref(),
                    window,
                ),
            })
            .await?;
        if pushed.already_accepted {
            // A repeat of a message already taken: nothing new happens.
            return Ok(pushed);
        }
        let item = pushed.item;
        self.emit(ManagerEvent::QueueChanged {
            answer_starts: false,
            session_id: self.id.clone(),
            item: item.clone(),
            outcome: None,
        });
        self.title_from(&text).await;
        self.note_user_message().await;
        self.set_paused(false);
        let item = if steer && self.can_steer_now() {
            match self.deliver(item.clone()).await {
                Sent::Written(sent) | Sent::Requeued(sent) => sent,
                Sent::Skipped | Sent::StoreFailed | Sent::Held => item,
            }
        } else {
            item
        };
        Ok(navak_store::Pushed {
            item,
            already_accepted: false,
        })
    }

    /// Gives an untitled session the first line of its first message as title.
    async fn title_from(&self, text: &str) {
        let id = self.id.clone();
        let Some(title) = derive_title(text) else {
            return;
        };
        // The automatic title is checked, not the displayed one: a title the
        // user gave before the first message hides it, and would otherwise
        // leave the session without one when the user takes it back.
        let updated = self
            .db(move |db| {
                if db.set_auto_title_if_blank(&id, &title)? {
                    db.session(&id).map(Some)
                } else {
                    Ok(None)
                }
            })
            .await;
        match updated {
            Ok(Some(session)) => self.emit(ManagerEvent::SessionUpdated(session)),
            Ok(None) => {}
            Err(err) => tracing::warn!(session = %self.id, %err, "could not set the title"),
        }
    }

    /// Makes a waiting message go into the running turn: marked and put
    /// first in one store change, then written at once if a turn runs. A
    /// message already taken for delivery is refused (`NotQueued`), so it
    /// is never sent twice.
    async fn handle_steer(&mut self, item: QueueItemId) -> Result<QueueItem> {
        let current = self.db(move |db| db.queue_item(item)).await?;
        if is_slash_command(&current.text) {
            return Err(Error::BadRequest(
                "a slash command cannot go into a running turn; send it after the turn".to_owned(),
            ));
        }
        let steered = self.db(move |db| db.steer_queue_item(item)).await?;
        self.emit(ManagerEvent::QueueChanged {
            answer_starts: false,
            session_id: self.id.clone(),
            item: steered.clone(),
            outcome: None,
        });
        self.set_paused(false);
        if self.can_steer_now() {
            return Ok(match self.deliver(steered.clone()).await {
                Sent::Written(sent) | Sent::Requeued(sent) => sent,
                Sent::Skipped | Sent::StoreFailed | Sent::Held => steered,
            });
        }
        Ok(steered)
    }

    /// Whether a message may be written into the running turn now. Not
    /// while settings wait for their answers or the process is to be
    /// replaced: if the turn ended first, the message would start a turn of
    /// its own under settings nobody confirmed. Not while the agent waits
    /// for the user's decision on a request either: the message would reach
    /// the agent beside that decision, and must not stand in for it.
    fn can_steer_now(&self) -> bool {
        self.live.is_some()
            && self.busy()
            && self.configuring.is_none()
            && !self.retire_process
            && self.requests.is_empty()
    }

    /// Once the last open request closed and the turn goes on, a steered
    /// message that waited for it goes into the turn.
    pub(super) async fn steer_waiting(&mut self) {
        if self.paused || !self.can_steer_now() {
            return;
        }
        let Some(item) = self.next_item().await else {
            return;
        };
        if item.delivery.is_steer() && !is_slash_command(&item.text) {
            let _ = self.deliver(item).await;
        }
    }

    /// Stores the settings, then asks the live process to take what it can.
    /// The answers come back through `changes`; the caller is answered once
    /// all are in, or by [`CONFIGURE_WAIT`]. Meanwhile no turn starts.
    async fn handle_configure(
        &mut self,
        settings: SessionSettings,
        reply: oneshot::Sender<Result<(Session, SettingsApplied)>>,
    ) {
        if self.configuring.is_some() {
            // One change at a time: each answer then describes its own row.
            let _ = reply.send(Err(Error::Busy(self.id.clone())));
            return;
        }
        let codex = self.agent == AgentKind::Codex;
        if self.agent == AgentKind::Claude
            && self.provider.is_some()
            && let Some(mode) = settings.permission_mode.as_deref()
            && mode != PermissionMode::Default.as_cli_str()
        {
            let _ = reply.send(Err(Error::BadRequest(CUSTOM_PROVIDER_MODE.to_owned())));
            return;
        }
        let mut codex_preset = None;
        let mode = match settings.permission_mode.as_deref() {
            Some(stored) if codex => match Preset::parse(Some(stored)) {
                Ok(preset) => {
                    codex_preset = Some(preset);
                    None
                }
                Err(err) => {
                    let _ = reply.send(Err(Error::BadRequest(err.to_string())));
                    return;
                }
            },
            Some(stored) => match permission_mode(Some(stored)) {
                Ok(mode) => Some(mode),
                Err(message) => {
                    let _ = reply.send(Err(Error::BadRequest(message)));
                    return;
                }
            },
            None => None,
        };
        let levels = if codex {
            CODEX_EFFORT_LEVELS
        } else {
            EFFORT_LEVELS
        };
        if let Some(effort) = settings.effort.as_deref()
            && !levels.contains(&effort)
        {
            let _ = reply.send(Err(Error::BadRequest(format!(
                "unknown effort level {effort:?}; one of {}",
                levels.join(", ")
            ))));
            return;
        }
        if let Some(model) = settings.model.as_deref() {
            let valid = if codex && self.provider.is_some() {
                navak_core::provider::valid_model_id(model)
            } else {
                !model.is_empty() && model.len() <= 100 && !model.chars().any(char::is_whitespace)
            };
            if !valid {
                let _ = reply.send(Err(Error::BadRequest(format!(
                    "{model:?} is not a model name"
                ))));
                return;
            }
        }
        if let Some(mode) = settings.permission_mode.clone()
            && let Some(guard) = self.shared.launch_guard()
            && let Err(message) = guard.check_mode(self.agent, Some(mode)).await
        {
            // Nothing is stored: the session keeps the mode it has.
            let _ = reply.send(Err(Error::BadRequest(message)));
            return;
        }
        let id = self.id.clone();
        let stored = settings.clone();
        let asked = settings.clone();
        let provider = self.provider.clone().filter(|_| codex);
        let session = match self
            .db(move |db| {
                // The session actor serializes moves between accounts. Checking and storing
                // in one database call also excludes an intervening provider settings write.
                if let (Some(provider), Some(model)) = (provider.as_ref(), stored.model.as_deref())
                    && !db
                        .provider(provider)?
                        .is_some_and(|spec| spec.offers(model))
                {
                    return Ok(None);
                }
                db.set_session_settings(
                    &id,
                    stored.model.as_deref(),
                    stored.effort.as_deref(),
                    stored.permission_mode.as_deref(),
                    stored.mcp_profile.as_deref(),
                )?;
                db.session(&id).map(Some)
            })
            .await
        {
            Ok(Some(session)) => session,
            Ok(None) => {
                let _ = reply.send(Err(Error::BadRequest(
                    "the session's provider does not offer the selected model".into(),
                )));
                return;
            }
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };
        let mut applied = SettingsApplied {
            // The MCP servers are flags of the process, for Claude Code and
            // Codex alike: only a new one gets them.
            mcp_profile: settings
                .mcp_profile
                .as_ref()
                .map(|_| SettingApplied::NextStart),
            ..SettingsApplied::default()
        };
        if codex && let Some(preset) = codex_preset {
            // A Codex thread's sandbox is set when its process starts: a
            // live process under another preset is replaced before its
            // next turn, and a looser one stops its turn now.
            applied.permission_mode = Some(SettingApplied::NextStart);
            if let Some(running) = self.codex_preset.filter(|_| self.live.is_some())
                && running != preset
            {
                self.retire_process = true;
                if preset.strictness() > running.strictness() && self.busy() {
                    // Killed, not asked to exit: a graceful stop would
                    // leave the turn's commands running under the looser
                    // rights after the change is confirmed. The reply
                    // waits until the tree holds no process.
                    let held = self.live.as_ref().and_then(|live| {
                        let control = live.process.control();
                        let held = control.hold();
                        control.terminate();
                        held
                    });
                    self.end_looser_turn().await;
                    if !self.drain(held.as_ref()).await {
                        // Stored, but not confirmed: something of the
                        // looser tree may still run.
                        tracing::warn!(session = %self.id, "the looser process tree did not end in time");
                        self.emit(ManagerEvent::SessionUpdated(session.clone()));
                        let _ = reply.send(Err(Error::StillRunning(self.id.clone())));
                        return;
                    }
                }
            }
        }
        if self.provider.is_some() {
            // A custom provider's model and effort are flags of the process (the CLI's own
            // switch knows only its own models): the live process is replaced before its
            // next turn.
            let fields = [
                (settings.model.is_some(), Field::Model),
                (settings.effort.is_some(), Field::Effort),
                (settings.permission_mode.is_some(), Field::PermissionMode),
            ];
            for (_, field) in fields.into_iter().filter(|(asked, _)| *asked) {
                *slot(&mut applied, field) = Some(SettingApplied::NextStart);
            }
            if self.live.is_some() && (settings.model.is_some() || settings.effort.is_some()) {
                self.retire_process = true;
            }
            self.emit(ManagerEvent::SessionUpdated(session.clone()));
            let _ = reply.send(Ok((session, applied)));
            return;
        }
        let mut changes = Vec::new();
        if let Some(model) = settings.model {
            changes.push((Field::Model, LiveChange::Model(model)));
        }
        if let Some(effort) = settings.effort {
            changes.push((Field::Effort, LiveChange::Effort(effort)));
        }
        if let Some(mode) = mode {
            changes.push((
                Field::PermissionMode,
                LiveChange::PermissionMode(mode.as_cli_str().to_owned()),
            ));
        }
        let live = match (&self.live, &self.stopping) {
            (Some(live), None) => Some(live),
            _ => None,
        };
        let Some(live) = live.filter(|_| !changes.is_empty()) else {
            for (field, _) in changes {
                *slot(&mut applied, field) = Some(SettingApplied::NextStart);
            }
            self.emit(ManagerEvent::SessionUpdated(session.clone()));
            let _ = reply.send(Ok((session, applied)));
            return;
        };
        let deadline = Instant::now() + CONFIGURE_WAIT;
        let mut pending = Vec::new();
        for (field, change) in changes {
            let answer = live.process.change(change, deadline);
            self.changes.spawn(async move { (field, answer.await) });
            pending.push(field);
        }
        self.configuring = Some(Configuring {
            reply,
            session,
            applied,
            pending,
            mode,
            asked,
        });
    }

    /// One live change was answered (or failed, or ran out of time).
    async fn on_change(
        &mut self,
        answered: std::result::Result<(Field, std::result::Result<(), AgentError>), JoinError>,
    ) {
        let Ok((field, result)) = answered else {
            // Only an abort ends a change task early; `finish_changes` handled it.
            return;
        };
        let outcome = match &result {
            Ok(()) => SettingApplied::Now,
            Err(AgentError::ControlTimeout) => SettingApplied::Unknown,
            Err(_) => SettingApplied::NextStart,
        };
        if let Err(err) = &result {
            // Only the kind of failure: the agent's own words may name files.
            let kind = match err {
                AgentError::ControlTimeout => "not answered in time",
                AgentError::Control(_) => "refused by the agent",
                AgentError::Stdin(_) => "not written",
                AgentError::SessionClosed => "the process is gone",
                _ => "failed",
            };
            tracing::warn!(session = %self.id, ?field, kind, "a live setting change did not take");
        }
        if let Some(configuring) = self.configuring.as_mut() {
            *slot(&mut configuring.applied, field) = Some(outcome);
            configuring.pending.retain(|pending| *pending != field);
            // Published before the change is announced, so the announcement
            // carries it.
            match outcome {
                SettingApplied::Now => {
                    let asked = &configuring.asked;
                    self.status
                        .update_live(|live| take_confirmed(live, field, asked));
                }
                SettingApplied::Unknown => {
                    self.status.update_live(|live| live.unconfirm(field.live()));
                }
                SettingApplied::NextStart | SettingApplied::Unsupported => {}
            }
        }
        let asked = self.configuring.as_ref().and_then(|c| c.mode);
        if field == Field::PermissionMode
            && let Some(asked) = asked
        {
            if outcome == SettingApplied::Now {
                self.process_mode = asked;
                self.loosest_mode = asked;
            } else {
                let loosest = self.loosest_mode;
                if outcome == SettingApplied::Unknown && strictness(asked) < strictness(loosest) {
                    self.loosest_mode = asked;
                }
                // The stored row now names `asked`; when the process may
                // still run under a looser mode, the read shows that one as
                // the other possibility, so no answer hides it.
                if asked != self.loosest_mode && self.loosest_mode != self.process_mode {
                    let shown = self.loosest_mode.as_cli_str().to_owned();
                    self.status.update_live(|live| {
                        live.settings.permission_mode = Some(shown);
                        live.unconfirm(LiveSetting::PermissionMode);
                    });
                }
                // The process may still run under the old mode, or under the
                // new one without saying so: it is not trusted with another
                // turn. Until it is replaced the stricter of the two counts,
                // so a turn that may run looser than asked does not go on.
                self.retire_process = true;
                if strictness(asked) > strictness(loosest) && self.busy() {
                    self.end_looser_turn().await;
                }
            }
        }
        let stalled = matches!(&result, Err(AgentError::Stdin(err)) if err.kind() == std::io::ErrorKind::TimedOut);
        if stalled {
            tracing::warn!(session = %self.id, "the agent stopped reading its input");
            self.fail().await;
        }
        if self
            .configuring
            .as_ref()
            .is_some_and(|configuring| configuring.pending.is_empty())
        {
            self.finish_configuring();
            self.pump().await;
        }
    }

    /// Stops a process that may run under a looser permission mode than the
    /// session's: what it was answering is interrupted and the queue pauses,
    /// as after a failure, so the user decides what runs next.
    async fn end_looser_turn(&mut self) {
        tracing::warn!(session = %self.id, "the agent did not confirm a stricter permission mode; stopping its turn");
        self.set_turn_running(false);
        while let Some(flight) = self.in_flight.pop_front() {
            self.set_item(flight.item, QueueStatus::Interrupted, None)
                .await;
        }
        self.set_paused(true);
        self.begin_stop(AfterStop::Sleep);
    }

    /// Answers the waiting `configure` with what is known, the rest as
    /// `next_start` (the process is going away).
    fn finish_configuring(&mut self) {
        let Some(mut configuring) = self.configuring.take() else {
            return;
        };
        for field in std::mem::take(&mut configuring.pending) {
            if field == Field::PermissionMode {
                self.retire_process = true;
            }
            // Asked and never answered: the process may have taken it.
            self.status.update_live(|live| live.unconfirm(field.live()));
            *slot(&mut configuring.applied, field) = Some(SettingApplied::NextStart);
        }
        self.emit(ManagerEvent::SessionUpdated(configuring.session.clone()));
        let _ = configuring
            .reply
            .send(Ok((configuring.session, configuring.applied)));
    }

    /// Ends the wait for a stop request's turn, announcing how it ended.
    fn settle_interrupt(&mut self, state: InterruptState) {
        if self.interrupt_until.take().is_some() {
            self.emit(ManagerEvent::InterruptChanged {
                session_id: self.id.clone(),
                state,
            });
        }
    }

    /// Records whether a turn runs; a new one counts up the turn counter
    /// that stop requests are aimed with.
    fn set_turn_running(&mut self, running: bool) {
        if running && !self.turn_running {
            self.turn += 1;
            self.status.turn.store(self.turn, Ordering::Release);
        }
        self.turn_running = running;
        self.status.running.store(running, Ordering::Release);
    }

    /// Stops the turn `mark` names, if it is still the one running (or, for
    /// a mark taken before any turn took the message in, the first turn
    /// after it). `Ok(false)` when that turn is over: stopping now would stop
    /// the next one.
    async fn handle_interrupt(&mut self, mark: TurnMark, resume_queue: bool) -> Result<bool> {
        if self.waiting.is_some() {
            // Ending a wait for a slot always holds the queue: going on would
            // only start the same wait again.
            self.cancel_wait();
            self.set_paused(true);
            return Ok(true);
        }
        let aimed = if mark.running {
            self.turn_running && self.turn == mark.turn
        } else {
            self.busy() && self.turn <= mark.turn + 1
        };
        if self.live.is_none() || !aimed {
            return Ok(false);
        }
        // Set first, so the turn end that the stop causes does what the
        // caller asked: hold the queue, or go on with it.
        self.set_paused(!resume_queue);
        if self.interrupt_until.is_some() && self.interrupt_turn == self.turn {
            // Already asked for this turn; asking twice changes nothing.
            return Ok(true);
        }
        let timeout = self.shared.config.write_timeout;
        let written = match &mut self.live {
            Some(Live {
                process,
                events,
                read_ahead,
                ..
            }) => write_reading_ahead(process.interrupt(), events, read_ahead, timeout).await,
            None => return Ok(false),
        };
        match written {
            Some(Ok(())) => {
                if self.busy() {
                    self.interrupt_until = Some(Instant::now() + INTERRUPT_CONFIRM_WAIT);
                    self.interrupt_turn = self.turn;
                    // The agent has the stop: whatever its turn asked is moot,
                    // and an answer now would race the stop.
                    self.close_requests(navak_core::request::RequestClosed::TurnStopped)
                        .await;
                    self.emit(ManagerEvent::InterruptChanged {
                        session_id: self.id.clone(),
                        state: InterruptState::Requested,
                    });
                }
                Ok(true)
            }
            // A dead process also shows up as a closed event stream, handled there.
            Some(Err(err)) => Err(Error::AgentWrite(err)),
            None => {
                tracing::warn!(session = %self.id, "the agent stopped reading its input");
                self.fail().await;
                Err(Error::AgentWrite(AgentError::Stdin(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "the agent stopped reading its input",
                ))))
            }
        }
    }

    fn handle_sleep(&mut self, reply: oneshot::Sender<Result<()>>) {
        if self.busy() || self.state == SessionState::Waking {
            let _ = reply.send(Err(Error::Busy(self.id.clone())));
            return;
        }
        if self.waiting.is_some() {
            // Asleep already, but about to wake: the user wants it to stay
            // down, so the wait ends and the queue holds.
            self.cancel_wait();
            self.set_paused(true);
            let _ = reply.send(Ok(()));
            return;
        }
        if self.stopping.is_some() {
            self.sleep_replies.push(reply);
            return;
        }
        if self.live.is_some() {
            self.sleep_replies.push(reply);
            self.begin_stop(AfterStop::Sleep);
            return;
        }
        let _ = reply.send(Ok(()));
    }

    /// Kills the process tree at once. What the running turn was answering
    /// ends `Interrupted`, open requests close with the process, the queue
    /// pauses; the session ends asleep with [`KILLED_BY_USER`] as its reason.
    /// Answered once the process is gone.
    async fn handle_kill(&mut self, reply: oneshot::Sender<Result<KillOutcome>>) {
        if self.waiting.is_some() {
            // No process yet, only a wait for one: ending the wait is all there
            // is to stop, and the queue holds so it does not start again.
            self.cancel_wait();
            self.set_paused(true);
            let _ = reply.send(Ok(KillOutcome::StartCancelled));
            return;
        }
        if let Some(stopping) = &mut self.stopping {
            // A graceful stop is under way: cut its grace short. A failure
            // stays a failure; a sleep becomes a kill.
            if stopping.held.is_none() {
                stopping.held = stopping.control.hold();
            }
            stopping.control.terminate();
            if stopping.then == AfterStop::Sleep {
                stopping.then = AfterStop::Kill;
            }
            self.kill_replies.push(reply);
            // Whatever waits (a message that came during the stop, or the one
            // that asked for a new process) waits for the user, as after any kill.
            self.set_paused(true);
            return;
        }
        let Some(live) = &self.live else {
            let _ = reply.send(Ok(KillOutcome::NotRunning));
            return;
        };
        tracing::info!(session = %self.id, "killing the session's processes on request");
        let control = live.process.control();
        let held = control.hold();
        // The process may have written its conversation and told the adapter
        // its id before the session read the event that carries it.
        let announced = live.process.session_id();
        let turn_running = self.turn_running;
        // Killed before any bookkeeping: nothing the process does from here on
        // counts, and its output is no longer read.
        control.terminate();
        self.kill_replies.push(reply);
        self.set_paused(true);
        self.begin_stop(AfterStop::Kill);
        if let Some(stopping) = &mut self.stopping {
            stopping.held = held;
        }
        if let Some(agent_id) = announced {
            self.capture_agent_id(&agent_id).await;
        }
        if turn_running {
            // The process will not end its turn any more: the feed gets the end.
            self.emit(ManagerEvent::Agent {
                session_id: self.id.clone(),
                event: AgentEvent::TurnCompleted(navak_core::event::TurnSummary {
                    outcome: TurnOutcome::Interrupted,
                    result: None,
                    terminal_reason: Some("killed".to_owned()),
                    duration_ms: 0,
                    total_cost_usd: None,
                    session_id: self.agent_session_id.clone(),
                    turn_id: None,
                    usage: None,
                    duration_api_ms: None,
                    num_turns: None,
                    id: None,
                }),
            });
        }
        while let Some(flight) = self.in_flight.pop_front() {
            self.set_item(
                flight.item,
                QueueStatus::Interrupted,
                Some(TurnOutcome::Interrupted),
            )
            .await;
        }
    }

    /// Waits, at most [`ManagerConfig::kill_drain`], until the killed job
    /// counts no process; whether it got there. A job that can no longer be
    /// asked is gone.
    async fn drain(&self, held: Option<&Arc<dyn ProcessControl>>) -> bool {
        let Some(held) = held else {
            return true;
        };
        let deadline = Instant::now() + self.shared.config.kill_drain;
        loop {
            if held.is_drained() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn handle_evict(&mut self, ticket: u64) {
        let idle = self.state == SessionState::Idle
            && self.live.is_some()
            && self.stopping.is_none()
            && !self.busy();
        if idle
            && self
                .shared
                .slots
                .eviction_wanted(self.class, &self.id, ticket)
        {
            tracing::debug!(session = %self.id, "sleeping to free a process slot");
            self.begin_stop(AfterStop::Sleep);
        }
    }

    async fn begin_delete(&mut self, reply: oneshot::Sender<Result<()>>) {
        self.exit = Some(Exit::Delete(
            reply,
            self.shared.preview_leases.deleting(&self.id),
        ));
        self.cancel_wait();
        if self.stopping.is_none() && self.live.is_some() {
            self.begin_stop(AfterStop::Sleep);
        }
        if self.stopping.is_none() {
            self.finish_exit().await;
        }
    }

    async fn begin_shutdown(&mut self) {
        if self.exit.is_none() {
            self.exit = Some(Exit::Shutdown);
        }
        self.cancel_wait();
        // The engine is stopping mid-turn: the agent may have acted on these,
        // so they are never re-sent automatically.
        self.set_turn_running(false);
        while let Some(flight) = self.in_flight.pop_front() {
            self.set_item(flight.item, QueueStatus::Interrupted, None)
                .await;
        }
        if self.stopping.is_none() && self.live.is_some() {
            self.begin_stop(AfterStop::Sleep);
        }
        if self.stopping.is_none() {
            self.finish_exit().await;
        }
    }

    fn cancel_wait(&mut self) {
        if self.waiting.take().is_some() {
            self.shared.slots.cancel_wait(self.class, &self.id);
            self.set_waiting(false);
        }
    }

    /// Publishes whether the session waits for a process slot.
    fn set_waiting(&self, waiting: bool) {
        if self.status.waiting.swap(waiting, Ordering::AcqRel) != waiting {
            self.emit_runtime();
        }
    }

    /// Announces the paused and waiting flags as they are now.
    fn emit_runtime(&self) {
        let limit_paused = self.limit_held();
        let pid = self.status.pid.load(Ordering::Acquire);
        self.emit(ManagerEvent::RuntimeChanged {
            session_id: self.id.clone(),
            queue_paused: self.paused,
            waiting_for_slot: self.status.waiting.load(Ordering::Acquire),
            limit_paused,
            agent: self.agent,
            // As `SessionManager::runtime` reads it: only a live process can be unguarded.
            outbox_unguarded: pid != 0 && self.status.unguarded.load(Ordering::Acquire),
            limit_resume_at: if limit_paused {
                self.shared.limit_resume_at(self.agent)
            } else {
                None
            },
        });
    }

    /// Deletes the files attached to the session and its cached feed
    /// pictures; a failure is only logged, the age sweep (attachments) and
    /// the next start (pictures) remove what is left.
    async fn remove_attachments(&self) {
        if let Some(cache) = self.shared.feed_images.clone() {
            let id = self.id.clone();
            match tokio::task::spawn_blocking(move || cache.remove_session(&id)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => tracing::warn!(session = %self.id, %err, "pictures not deleted"),
                Err(err) => tracing::warn!(session = %self.id, %err, "pictures not deleted"),
            }
        }
        let Some(store) = self.shared.attachments.clone() else {
            return;
        };
        let id = self.id.clone();
        match tokio::task::spawn_blocking(move || store.remove_session(&id)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::warn!(session = %self.id, %err, "attachments not deleted"),
            Err(err) => tracing::warn!(session = %self.id, %err, "attachments not deleted"),
        }
    }

    /// Completes a delete or shutdown once no process is left.
    async fn finish_exit(&mut self) {
        match self.exit.take() {
            Some(Exit::Delete(reply, deleting)) => {
                let id = self.id.clone();
                let result = self.db(move |db| db.delete_session(&id)).await;
                if result.is_ok() {
                    self.shared.remember_pause(&self.id, false);
                    self.remove_attachments().await;
                    self.emit(ManagerEvent::SessionDeleted(self.id.clone()));
                }
                drop(deleting);
                let _ = reply.send(result.map(|_| ()));
                self.exit = Some(Exit::Shutdown);
            }
            Some(Exit::Shutdown) => {
                if self.state.has_process() {
                    self.shared.preview_leases.retire(&self.id);
                    let _ = self.set_state(SessionState::Asleep, None).await;
                }
                self.exit = Some(Exit::Shutdown);
            }
            None => return,
        }
        self.done = true;
    }

    // ----- delivery -----

    /// Whether the agent is (or may still be) working: a message of ours is
    /// unfinished, or a turn is running, expected or not.
    fn busy(&self) -> bool {
        !self.in_flight.is_empty() || self.turn_running
    }

    /// Moves the queue forward: sends the next message, wakes the session for
    /// it, or lets the session go idle. Does nothing while anything is in progress.
    async fn pump(&mut self) {
        if self.exit.is_some()
            || self.stopping.is_some()
            || self.waiting.is_some()
            || self.configuring.is_some()
            || self.busy()
            // Shutting down for an update: no new turn, no new process.
            || self.shared.is_draining()
        {
            return;
        }
        if self.live.is_some() {
            self.send_next_or_idle().await;
            return;
        }
        if self.next_item().await.is_some() {
            self.request_slot().await;
        }
    }

    /// The next message to send, unless the queue is paused. A store failure
    /// pauses the queue: nothing is lost, and nothing waits unseen.
    async fn next_item(&mut self) -> Option<QueueItem> {
        if self.paused || self.limit_held() {
            return None;
        }
        let id = self.id.clone();
        match self.db(move |db| db.next_queued(&id)).await {
            // Sent without its files, the message would mean something else:
            // it waits, visible in the queue, until the user edits or cancels it.
            Ok(Some(item))
                if item
                    .attachments
                    .iter()
                    .any(|a| a.id == Attachment::UNREADABLE_ID) =>
            {
                tracing::warn!(session = %self.id, item = item.id.0, "the attachments of a queued message cannot be read; pausing the queue");
                self.set_paused(true);
                None
            }
            Ok(next) => next,
            Err(err) => {
                tracing::error!(session = %self.id, %err, "could not read the queue; pausing it");
                self.set_paused(true);
                None
            }
        }
    }

    /// With a live process and no turn running: send the next message, or idle.
    async fn send_next_or_idle(&mut self) {
        if self.shared.is_draining() {
            return;
        }
        for _ in 0..MAX_SKIPS {
            let Some(item) = self.next_item().await else {
                if self.state != SessionState::Idle {
                    self.become_idle().await;
                }
                return;
            };
            #[cfg(test)]
            self.hold_after_queue_read().await;
            if self.retire_process {
                // A new process starts with the stored permission mode; the
                // next message waits for it.
                tracing::debug!(session = %self.id, "replacing the process before the next turn");
                self.begin_stop(AfterStop::Sleep);
                return;
            }
            match self.deliver(item).await {
                Sent::Written(_) | Sent::Held | Sent::Requeued(_) => return,
                // Cancelled or edited away meanwhile: take the next one.
                Sent::Skipped => {}
                // The queue is paused now; the next round goes idle.
                Sent::StoreFailed => {}
            }
        }
        tracing::error!(session = %self.id, "the queue keeps changing under delivery; pausing it");
        self.set_paused(true);
        if !self.busy() && self.state != SessionState::Idle {
            self.become_idle().await;
        }
    }

    #[cfg(test)]
    async fn hold_after_queue_read(&self) {
        let hold = self
            .shared
            .queue_read_hold
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(hold) = hold {
            let _ = hold.reached.send(());
            let _ = hold.release.await;
        }
    }

    async fn become_idle(&mut self) {
        // The state is idle in memory even if the store fails, so the timer
        // and the scheduler still treat it as idle.
        let _ = self.set_state(SessionState::Idle, None).await;
        self.idle_at = Some(Instant::now() + self.shared.config.idle_timeout);
        let evictions = self
            .shared
            .slots
            .set_idle(self.class, &self.id, self.me.clone());
        deliver_all(evictions);
    }

    /// Claims one item and writes it to the live process: into the running
    /// turn when there is one (only a steered message is delivered then),
    /// as a new turn otherwise.
    async fn deliver(&mut self, item: QueueItem) -> Sent {
        let item_id = item.id;
        let steering = self.busy();
        // Busy before the claim makes the message `sending` for anyone to
        // see: whoever saw that and waits for turns to end (an update)
        // must find this one. A claim that loses is undone after the step.
        self.status.busy.store(true, Ordering::SeqCst);
        // A drain that began after this actor last looked has already seen
        // it idle and may have finished waiting: it must not get a new turn.
        // Busy and draining are both sequentially consistent, so either the
        // drain sees busy or this sees draining.
        if self.shared.is_draining() {
            self.publish_busy();
            return Sent::Held;
        }
        // The claim is a compare-and-set: a cancel that landed first wins.
        let claimed = match self.db(move |db| db.claim_queue_item(item_id)).await {
            Ok(Some(claimed)) => claimed,
            Ok(None) => return Sent::Skipped,
            Err(err) => {
                tracing::error!(session = %self.id, %err, "could not mark a message as sent; pausing the queue");
                self.set_paused(true);
                return Sent::StoreFailed;
            }
        };
        self.emit(ManagerEvent::QueueChanged {
            answer_starts: false,
            session_id: self.id.clone(),
            item: claimed.clone(),
            outcome: None,
        });
        if self.state == SessionState::Idle {
            self.idle_at = None;
            deliver_all(self.shared.slots.set_busy(self.class, &self.id));
            let _ = self.set_state(SessionState::Active, None).await;
        }
        let uuid = uuid::Uuid::new_v4().to_string();
        self.in_flight.push_back(Flight {
            item: item_id,
            uuid: uuid.clone(),
            steered: steering,
            started: false,
        });
        self.touch().await;
        let timeout = self.shared.config.write_timeout;
        // Pictures are read only now, and dropped as soon as they are written.
        let blocks = if claimed.attachments.is_empty() {
            None
        } else {
            Some(self.blocks_of(&claimed, &uuid).await)
        };
        let written = match &mut self.live {
            Some(Live {
                process,
                events,
                read_ahead,
                ..
            }) => {
                let write = match &blocks {
                    _ if steering => process.steer(&claimed.text, blocks.as_deref(), &uuid),
                    Some(blocks) => process.send_user_blocks(blocks, &uuid),
                    None => process.send_user_text(&claimed.text, &uuid),
                };
                write_reading_ahead(write, events, read_ahead, timeout)
                    .await
                    .unwrap_or_else(|| {
                        Err(AgentError::Stdin(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "the agent stopped reading its input",
                        )))
                    })
            }
            None => Err(AgentError::SessionClosed),
        };
        if let Err(AgentError::SteerRefused) = written {
            return self.requeue(item_id, &uuid).await;
        }
        if let Err(err) = written {
            tracing::warn!(session = %self.id, %err, "message could not be written");
            self.fail().await;
            return Sent::Written(
                self.db(move |db| db.queue_item(item_id))
                    .await
                    .unwrap_or(claimed),
            );
        }
        // Stamped only now: the time says when the agent had the message.
        let at = now_ms();
        let stored = self
            .db(move |db| db.mark_queue_item_delivered(item_id, at))
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(session = %self.id, %err, "could not record when a message was written");
                claimed
            });
        self.emit(ManagerEvent::QueueChanged {
            answer_starts: !steering,
            session_id: self.id.clone(),
            item: stored.clone(),
            outcome: None,
        });
        Sent::Written(stored)
    }

    /// Puts a message the agent did not take into its turn back at the head
    /// of the queue: nothing of it reached the agent, so it goes again, once,
    /// as the next turn, the way a steered message waits while no turn runs.
    async fn requeue(&mut self, item_id: QueueItemId, uuid: &str) -> Sent {
        tracing::debug!(session = %self.id, "the turn ended before the message could join it; it goes next");
        self.in_flight.retain(|flight| flight.uuid != uuid);
        self.publish_busy();
        let requeued = self.db(move |db| db.requeue_steered_item(item_id)).await;
        match requeued {
            Ok(item) => {
                self.emit(ManagerEvent::QueueChanged {
                    answer_starts: false,
                    session_id: self.id.clone(),
                    item: item.clone(),
                    outcome: None,
                });
                Sent::Requeued(item)
            }
            Err(err) => {
                // Not sent and not queued: shown interrupted, never re-sent
                // behind the user's back, with the queue paused.
                tracing::error!(session = %self.id, %err, "could not put a message back in the queue; pausing it");
                self.set_paused(true);
                self.set_item(item_id, QueueStatus::Interrupted, None).await;
                Sent::StoreFailed
            }
        }
    }

    /// The blocks of a message with attachments: the text with a list of the
    /// attached files (their paths, which the agent may read through
    /// `--add-dir`), then every picture as an image block. An attachment that
    /// is gone by now (deleted, expired) is named in the text instead.
    async fn blocks_of(&self, item: &QueueItem, uuid: &str) -> Vec<UserBlock> {
        let store = self.shared.attachments.clone();
        let session = self.id.clone();
        let attachments = item.attachments.clone();
        let text = item.text.clone();
        let uuid = uuid.to_owned();
        let built = tokio::task::spawn_blocking(move || {
            let (blocks, pictures) = message_parts(store.as_deref(), &session, &text, &attachments);
            // Marked before the write: a marker of a message that never
            // reached the agent names a uuid no transcript holds.
            if let Some(store) = store.as_deref()
                && !pictures.is_empty()
                && let Err(err) = store.mark_sent(&session, &uuid, &pictures)
            {
                tracing::warn!(%session, %err, "could not remember the sent pictures");
            }
            blocks
        })
        .await;
        match built {
            Ok(blocks) => blocks,
            Err(err) => {
                tracing::warn!(session = %self.id, %err, "could not read the attachments");
                vec![UserBlock::Text(item.text.clone())]
            }
        }
    }

    async fn request_slot(&mut self) {
        if self.shared.is_closed() {
            return;
        }
        let (acquired, evictions) = self.shared.slots.acquire(self.class, &self.id);
        deliver_all(evictions);
        match acquired {
            Acquired::Granted(permit) => self.wake(permit).await,
            Acquired::Waiting(rx) => {
                tracing::debug!(session = %self.id, "waiting for a process slot");
                self.waiting = Some(rx);
                self.set_waiting(true);
            }
        }
    }

    async fn on_permit(&mut self, permit: Option<SlotPermit>) {
        self.waiting = None;
        self.set_waiting(false);
        // `None`: the scheduler closed; there is nothing to wait for any more.
        if let Some(permit) = permit {
            // Dropping the permit gives the slot back; the hold's end asks again.
            if self.exit.is_some() || self.paused || self.limit_held() || self.shared.is_draining()
            {
                return;
            }
            self.wake(permit).await;
        }
    }

    /// How the session's next process starts. The stored mode is checked
    /// here first, so an unknown one fails the wake with the same words
    /// whatever the spawner.
    fn launch(&self, session: &Session) -> std::result::Result<SpawnOptions, String> {
        let agent = match session.agent {
            AgentKind::Claude => {
                permission_mode(session.permission_mode.as_deref())?;
                AgentOptions::Claude(self.claude_options(session))
            }
            AgentKind::Codex => {
                Preset::parse(session.permission_mode.as_deref()).map_err(|err| err.to_string())?;
                AgentOptions::Codex(CodexOptions {
                    provider: None,
                    inputs_dir: self.shared.config.codex_inputs_dir.clone(),
                    // Filled from the provider when the process starts.
                    mcp: None,
                    oneshot: None,
                    // Filled from the launch guard when the process starts.
                    guard_config: Vec::new(),
                    env: crate::SecretEnv::default(),
                    // The user's own `CODEX_HOME`.
                    home: None,
                })
            }
            // The engine's spawner fills in how the agent starts.
            AgentKind::Other(id) => AgentOptions::Acp(crate::acp::AcpOptions {
                agent: id.as_str().to_owned(),
                ..Default::default()
            }),
        };
        Ok(SpawnOptions {
            cwd: session.cwd.clone().into(),
            model: session.model.clone(),
            effort: session.effort.clone(),
            permission_mode: session.permission_mode.clone(),
            // Every known conversation is resumed, including imported ones
            // that Navak has never run.
            resume: session.agent_session_id.clone(),
            agent,
            session: Some(session.id.clone()),
        })
    }

    fn claude_options(&self, session: &Session) -> ClaudeOptions {
        let config = &self.shared.config;
        let mut options = ClaudeOptions {
            executable: config.agent_executable.clone(),
            strict_mcp_config: config.spawn.strict_mcp_config,
            mcp_config: config.spawn.mcp_config.clone(),
            setting_sources: config.spawn.setting_sources.clone(),
            extra_args: config.spawn.extra_args.clone(),
            prompt_suggestions: config.spawn.prompt_suggestions,
            // The echo of each message is how turns are matched to messages.
            replay_user_messages: true,
            // Without it the CLI refuses on its own every call the mode does
            // not settle, and every question, without the user seeing them.
            permission_prompts: true,
            add_dirs: Vec::new(),
            // Filled from the launch guard when the process starts.
            settings: None,
            env: crate::SecretEnv::default(),
            // Filled from the provider's plan when the process starts.
            provider: None,
        };
        if let Some(store) = &self.shared.attachments {
            // Created now, so a file attached while the process runs is
            // already inside a directory the agent may read; never a link.
            match store.agent_dir(&session.id) {
                Ok(dir) => options.add_dirs.push(dir),
                Err(err) => {
                    tracing::warn!(session = %self.id, %err, "no attachment directory for the agent")
                }
            }
        }
        options
    }

    /// Ends a wake that never got a process: the queue pauses and the session
    /// fails with `message`, so the next explicit send retries from scratch.
    async fn fail_without_process(&mut self, permit: SlotPermit, message: String) {
        self.shared.preview_leases.retire(&self.id);
        // Nothing runs that could use it; let go before anyone hears of the failure.
        drop(self.starting_plan_hold.take());
        drop(permit);
        self.set_paused(true);
        let _ = self.set_state(SessionState::Failed, Some(message)).await;
    }

    /// Starts the process for the next queued message.
    async fn wake(&mut self, permit: SlotPermit) {
        if self.shared.is_closed() {
            return;
        }
        let id = self.id.clone();
        let session = match self.db(move |db| db.session(&id)).await {
            Ok(session) => session,
            Err(err) => {
                let message = format!("could not read the session to start it: {err}");
                self.fail_without_process(permit, message).await;
                return;
            }
        };
        self.agent_session_id.clone_from(&session.agent_session_id);
        self.provider = other_provider(&session);
        let mut launch = match self.launch(&session) {
            Ok(launch) => launch,
            Err(message) => {
                self.fail_without_process(permit, message).await;
                return;
            }
        };
        // Before anything else is prepared: a session whose provider cannot run fails
        // here, and never starts on the agent's own sign-in instead.
        let plan = match custom_provider(&session) {
            Err(message) => {
                self.fail_without_process(permit, message).await;
                return;
            }
            Ok(None) => None,
            Ok(Some(provider)) => match self.shared.provider_planner() {
                None => {
                    let message = format!(
                        "this engine cannot run the session's provider `{provider}`; move the session to another provider"
                    );
                    self.fail_without_process(permit, message).await;
                    return;
                }
                Some(planner) => match planner.plan(&session).await {
                    Ok(plan) => {
                        // Out of the plan at once: the plan itself goes to the spawner,
                        // which may keep it for any time; the hold must follow the
                        // process only.
                        self.starting_plan_hold = plan.take_hold();
                        Some(plan)
                    }
                    Err(message) => {
                        self.fail_without_process(permit, message).await;
                        return;
                    }
                },
            },
        };
        if matches!(plan, Some(crate::ProviderPlan::Claude(..))) {
            // Claude Code forces this mode while it keeps the key from its commands.
            launch.permission_mode = Some(PermissionMode::Default.as_cli_str().to_owned());
        }
        let mcp = match &self.shared.mcp {
            None => None,
            Some(provider) => match provider.attach(&session).await {
                Ok(attachment) => {
                    match &mut launch.agent {
                        AgentOptions::Claude(options) => {
                            // The session sees its provider's servers and the
                            // configured extras, nothing the CLI would find
                            // on its own.
                            let mut values = attachment.mcp_config().to_vec();
                            values.append(&mut options.mcp_config);
                            options.mcp_config = values;
                            options.strict_mcp_config = true;
                        }
                        // Added to the servers of Codex's own configuration,
                        // which Codex keeps loading: it has no strict mode.
                        AgentOptions::Codex(options) => {
                            options.mcp = attachment.codex_servers().cloned();
                        }
                        // ACP agents get no servers of Navak's yet (docs/DEBT.md).
                        AgentOptions::Acp(_) => {}
                    }
                    Some(attachment)
                }
                Err(message) => {
                    let message = format!("could not prepare the MCP servers: {message}");
                    self.fail_without_process(permit, message).await;
                    return;
                }
            },
        };
        let (unguarded, hold) = match self.shared.launch_guard() {
            None => (false, None),
            Some(guard) => match guard.guard(&session).await {
                Ok(guard) => {
                    let unguarded = guard.unguarded;
                    let hold = apply_guard(&mut launch, guard);
                    (unguarded, hold)
                }
                Err(message) => {
                    self.fail_without_process(permit, message).await;
                    return;
                }
            },
        };
        // The plan is checked again right before the process starts: a provider deleted,
        // changed or left without its key while the session prepared fails it here. The
        // hold keeps the provider as it is until the process counts as live.
        let mut starting = None;
        if let Some(plan) = &plan {
            let Some(planner) = self.shared.provider_planner() else {
                let message = "this engine cannot run the session's provider".to_owned();
                self.fail_without_process(permit, message).await;
                return;
            };
            match planner.confirm(&session, plan).await {
                Ok(hold) => starting = Some(hold),
                Err(message) => {
                    self.fail_without_process(permit, message).await;
                    return;
                }
            }
        }
        match (&mut launch.agent, plan) {
            (_, None) => {}
            (AgentOptions::Claude(options), Some(plan @ crate::ProviderPlan::Claude(..))) => {
                options.provider = Some(plan);
            }
            (AgentOptions::Codex(options), Some(plan @ crate::ProviderPlan::Codex(..))) => {
                options.provider = Some(plan);
            }
            (_, Some(_)) => {
                let message = format!(
                    "the session's provider does not run {} sessions",
                    agent_name(session.agent)
                );
                self.fail_without_process(permit, message).await;
                return;
            }
        }
        if let Err(err) = self.set_state(SessionState::Waking, None).await {
            let message = format!("could not record the start of the session: {err}");
            self.fail_without_process(permit, message).await;
            return;
        }
        let started = Instant::now();
        // Both were checked by `launch`.
        let (mode, preset) = match &launch.agent {
            AgentOptions::Claude(_) => (
                permission_mode(launch.permission_mode.as_deref()).unwrap_or_default(),
                None,
            ),
            AgentOptions::Codex(_) => (
                PermissionMode::Default,
                Preset::parse(launch.permission_mode.as_deref()).ok(),
            ),
            AgentOptions::Acp(_) => (PermissionMode::Default, None),
        };
        match self.shared.spawner.spawn(launch).await {
            Ok(spawned) => {
                let pid = spawned.process.pid();
                tracing::debug!(session = %self.id, pid, took = ?started.elapsed(), "agent started");
                self.process_mode = mode;
                self.loosest_mode = mode;
                self.codex_preset = preset;
                // Codex names the thread when it starts it, before any turn:
                // kept now, so a process that dies before its first turn is
                // reported still leaves the thread to resume.
                let announced = (self.agent != AgentKind::Claude)
                    .then(|| spawned.process.session_id())
                    .flatten();
                if let Some(thread) = announced {
                    self.capture_agent_id(&thread).await;
                }
                self.status.set_live(Some(LiveSettings {
                    settings: SessionSettings {
                        model: session.model.clone(),
                        effort: session.effort.clone(),
                        permission_mode: session.permission_mode.clone(),
                        mcp_profile: session.mcp_profile.clone(),
                    },
                    unconfirmed: Vec::new(),
                }));
                self.status.unguarded.store(unguarded, Ordering::Release);
                self.status.pid.store(pid, Ordering::Release);
                // Counted as live now: the provider may be changed again (a delete
                // sees this session's process and refuses).
                drop(starting.take());
                self.status
                    .set_control(Some((pid, spawned.process.control())));
                self.live = Some(Live {
                    process: spawned.process,
                    events: spawned.events,
                    read_ahead: VecDeque::new(),
                    permit,
                    mcp,
                    hold,
                    plan_hold: self.starting_plan_hold.take(),
                });
                if self.shared.is_closed() || self.exit.is_some() {
                    // Shutdown arrived while spawning; its command stops the
                    // process without anything being sent.
                    return;
                }
                // Not `pump`: that would make the async fns recursive.
                self.send_next_or_idle().await;
            }
            Err(err) => self.fail_without_process(permit, err.to_string()).await,
        }
    }

    // ----- agent output -----

    async fn on_output(&mut self, output: Option<Output>) {
        match output {
            // The process closed its output without being asked to stop.
            None => {
                tracing::warn!(session = %self.id, "agent process ended on its own");
                self.fail().await;
            }
            Some(Output::Ack(ack)) => self.on_ack(ack).await,
            Some(Output::Event(event)) => self.on_event(event).await,
            Some(Output::Request(request)) => self.open_request(*request).await,
            Some(Output::MalformedRequest(id)) => self.refuse_malformed(id).await,
            Some(Output::RequestCancelled(id)) => {
                // After a stop the CLI withdraws what its turn was asking.
                let reason = if self.interrupt_until.is_some() {
                    navak_core::request::RequestClosed::TurnStopped
                } else {
                    navak_core::request::RequestClosed::CancelledByAgent
                };
                self.close_request(&id, reason).await;
            }
        }
    }

    /// The agent is working on something: the session is active, not idle.
    async fn mark_turn_running(&mut self) {
        self.set_turn_running(true);
        if self.state == SessionState::Idle {
            // A turn the manager did not start (a message the CLI held back):
            // never idle while it runs, so no sleep and no eviction.
            self.idle_at = None;
            deliver_all(self.shared.slots.set_busy(self.class, &self.id));
        }
        if matches!(self.state, SessionState::Waking | SessionState::Idle) {
            let _ = self.set_state(SessionState::Active, None).await;
        }
    }

    async fn on_ack(&mut self, ack: UserAck) {
        let position = self.in_flight.iter().position(|f| f.uuid == ack.uuid);
        match ack.delivery {
            Delivery::Queued => {}
            Delivery::Started => {
                let Some(flight) = position.and_then(|i| self.in_flight.get_mut(i)) else {
                    // Not one of ours: the agent echoes lines of its own (the
                    // note after a model change) under its own ids. A turn
                    // nobody asked for shows up as its start event instead.
                    tracing::debug!(session = %self.id, "the agent took in a line that is not ours");
                    return;
                };
                flight.started = true;
                let item = flight.item;
                let steered = flight.steered;
                self.note_taken(item, steered).await;
                self.mark_turn_running().await;
            }
            Delivery::Completed | Delivery::Cancelled => {
                let outcome = if ack.delivery == Delivery::Cancelled {
                    TurnOutcome::Interrupted
                } else {
                    TurnOutcome::Completed
                };
                if let Some(flight) = position.and_then(|i| self.in_flight.remove(i)) {
                    if !flight.started && ack.delivery == Delivery::Completed {
                        // Answered without its start reported first (a
                        // steer read after the end of the turn that took it).
                        self.note_taken(flight.item, false).await;
                    }
                    self.set_item(flight.item, QueueStatus::Done, Some(outcome))
                        .await;
                }
                self.pump().await;
            }
            // Unknown progress says nothing for sure: the message stays busy.
            Delivery::Other(state) => {
                tracing::debug!(session = %self.id, state, "unknown message state from the agent");
            }
        }
    }

    async fn on_event(&mut self, mut event: AgentEvent) {
        if let AgentEvent::LimitsUpdated(update) = &mut event {
            // Engine-wide, not part of the feed; handed over before anything else of
            // this session happens, so a hold it causes stops the next message.
            // The agent's own `RateLimit` events still go out as before. Marked with the
            // session's provider: another provider's limits say nothing of the user's
            // own subscription.
            update.provider.clone_from(&self.provider);
            self.shared.report_limits(update);
            return;
        }
        if let AgentEvent::PromptSuggestion { turn_id, .. } = &mut event {
            // The CLI sends it a moment after the turn's end, and does not say
            // which turn. Once the next message went, it can only be stale.
            if self.turn_running || !self.in_flight.is_empty() {
                tracing::debug!(session = %self.id, "dropped a suggestion that came after the next message");
                return;
            }
            turn_id.clone_from(&self.last_turn_id);
        }
        if let AgentEvent::TurnCompleted(summary) = &event {
            self.last_turn_id.clone_from(&summary.id);
        }
        if let AgentEvent::SessionStarted(info) = &event {
            self.capture_agent_id(&info.session_id).await;
            self.mark_turn_running().await;
        } else if self.state == SessionState::Waking && self.busy() {
            // Any output while starting means the process is up.
            let _ = self.set_state(SessionState::Active, None).await;
        }
        let completed = match &event {
            AgentEvent::TurnCompleted(summary) => Some(summary.outcome),
            _ => None,
        };
        // Stored before the turn end is announced, so a client that marks the
        // session read when it sees the turn end is never overtaken by the
        // unread mark.
        let finished = match &event {
            AgentEvent::TurnCompleted(summary) => {
                self.record_turn_end(summary.outcome, summary.result.as_deref())
                    .await
            }
            _ => None,
        };
        self.emit(ManagerEvent::Agent {
            session_id: self.id.clone(),
            event,
        });
        if let Some(session) = finished {
            self.emit(ManagerEvent::SessionUpdated(session));
        }
        if let Some(outcome) = completed {
            self.on_turn_completed(outcome).await;
        }
    }

    /// Stores what the list shows about a finished turn: when it ended, the
    /// start of its answer, and that the user has not seen it yet. A turn the
    /// user interrupted has nothing new for them, so it is not unread.
    async fn record_turn_end(&self, outcome: TurnOutcome, result: Option<&str>) -> Option<Session> {
        let id = self.id.clone();
        let attention = match outcome {
            TurnOutcome::Completed => Some(AttentionReason::TurnFinished),
            TurnOutcome::Failed => Some(AttentionReason::Failed),
            TurnOutcome::Interrupted => None,
        };
        let preview = result.and_then(derive_title);
        let at = now_ms();
        match self
            .db(move |db| {
                db.record_turn_end(&id, attention.as_ref(), preview.as_deref(), at)?;
                db.session(&id)
            })
            .await
        {
            Ok(session) => Some(session),
            Err(err) => {
                tracing::warn!(session = %self.id, %err, "could not record the end of the turn");
                None
            }
        }
    }

    /// A new message from the user: whatever was unread has been answered by
    /// it, and a session the user writes to is no longer archived.
    async fn note_user_message(&self) {
        let id = self.id.clone();
        let updated = self
            .db(move |db| {
                if db.note_user_message(&id)? {
                    db.session(&id).map(Some)
                } else {
                    Ok(None)
                }
            })
            .await;
        match updated {
            Ok(Some(session)) => self.emit(ManagerEvent::SessionUpdated(session)),
            Ok(None) => {}
            Err(err) => tracing::warn!(session = %self.id, %err, "could not clear the unread mark"),
        }
    }

    async fn capture_agent_id(&mut self, agent_id: &str) {
        if self.agent_session_id.as_deref() == Some(agent_id) {
            return;
        }
        let id = self.id.clone();
        let value = agent_id.to_owned();
        let previews = self.shared.preview_leases.clone();
        let agent = self.agent;
        match self
            .db(move |db| {
                // Binding a discovered conversation can delete its imported
                // duplicate in the same store call.
                let _duplicate = db
                    .session_by_agent_id(agent, &value)?
                    .filter(|row| {
                        row.id != id && row.origin == navak_core::model::SessionOrigin::Imported
                    })
                    .map(|row| previews.deleting(&row.id));
                let duplicate = db.set_agent_session_id(&id, &value)?;
                Ok((duplicate, db.session(&id)?))
            })
            .await
        {
            Ok((duplicate, session)) => {
                self.agent_session_id = Some(agent_id.to_owned());
                if let Some(duplicate) = duplicate {
                    self.emit(ManagerEvent::SessionDeleted(duplicate));
                }
                self.emit(ManagerEvent::SessionUpdated(session));
            }
            Err(err) => {
                tracing::error!(session = %self.id, %err, "could not store the agent session id");
            }
        }
    }

    /// Records when the agent took a message in, and announces it.
    async fn note_taken(&self, item: QueueItemId, answer_starts: bool) {
        let at = now_ms();
        match self.db(move |db| db.mark_queue_item_taken(item, at)).await {
            Ok(Some(stored)) => self.emit(ManagerEvent::QueueChanged {
                answer_starts,
                session_id: self.id.clone(),
                item: stored,
                outcome: None,
            }),
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(session = %self.id, %err, "could not record a taken message")
            }
        }
    }

    async fn on_turn_completed(&mut self, outcome: TurnOutcome) {
        self.set_turn_running(false);
        // Nothing waits for an answer once the turn is over.
        self.close_requests(navak_core::request::RequestClosed::TurnStopped)
            .await;
        self.settle_interrupt(InterruptState::Confirmed);
        self.last_outcome = Some(outcome);
        // Everything the turn took in is answered. Messages it did not take in
        // are still waiting inside the CLI and keep the session busy.
        let mut finished = Vec::new();
        self.in_flight.retain(|flight| {
            if flight.started {
                finished.push(flight.item);
            }
            !flight.started
        });
        for item in finished {
            self.set_item(item, QueueStatus::Done, Some(outcome)).await;
        }
        // The activity time was stored with the end of the turn.
        self.pump().await;
    }

    async fn on_idle_timeout(&mut self) {
        self.idle_at = None;
        if self.state == SessionState::Idle && self.live.is_some() && !self.busy() {
            tracing::debug!(session = %self.id, "idle timeout; going to sleep");
            self.begin_stop(AfterStop::Sleep);
        }
    }

    // ----- stopping -----

    /// The process failed (died, or stopped reading its input): the messages
    /// it was answering are interrupted, the queue pauses, the session fails
    /// once the process is reaped.
    async fn fail(&mut self) {
        self.set_turn_running(false);
        self.set_paused(true);
        // Shut the process down before any store work: a line it stopped
        // reading may still be half written, and must not take effect later.
        self.begin_stop(AfterStop::Fail);
        while let Some(flight) = self.in_flight.pop_front() {
            self.set_item(flight.item, QueueStatus::Interrupted, None)
                .await;
        }
    }

    /// Starts shutting the live process down in the background.
    fn begin_stop(&mut self, then: AfterStop) {
        let Some(live) = self.live.take() else {
            return;
        };
        // No turn outlives its process.
        self.settle_interrupt(InterruptState::Confirmed);
        self.idle_at = None;
        self.set_turn_running(false);
        // Whatever the process was asked to change goes with it; the next
        // one starts from the stored settings.
        self.changes.abort_all();
        self.finish_configuring();
        self.retire_process = false;
        let reason = if matches!(self.exit, Some(Exit::Delete(..))) {
            navak_core::request::RequestClosed::SessionDeleted
        } else {
            navak_core::request::RequestClosed::ProcessEnded
        };
        if self.drop_requests(reason) {
            self.clear_waiting = true;
        }
        // Not an eviction candidate any more; an eviction under way stays
        // recorded until the slot is released.
        self.shared.slots.stop_idle(self.class, &self.id);
        // What was read ahead goes unhandled, like the rest of `events`.
        let Live {
            process,
            events,
            read_ahead: _,
            permit,
            mcp,
            hold,
            plan_hold,
        } = live;
        let tail = process.stderr_tail();
        let control = process.control();
        let grace = match then {
            AfterStop::Sleep => self.shared.config.shutdown_grace,
            // A killed process is already on its way out; only reaping is left.
            AfterStop::Fail | AfterStop::Kill => DEAD_PROCESS_GRACE,
        };
        let task = tokio::spawn(async move {
            // Nobody reads the rest; the adapter keeps draining the pipe itself.
            drop(events);
            process.shutdown(grace).await
        });
        self.stopping = Some(Stopping {
            task,
            control,
            held: None,
            permit,
            mcp,
            hold,
            plan_hold,
            tail,
            then,
        });
    }

    async fn on_stopped(
        &mut self,
        joined: std::result::Result<std::result::Result<ShutdownOutcome, AgentError>, JoinError>,
    ) {
        let Some(stopping) = self.stopping.take() else {
            return;
        };
        // The process stop completed. Revoke before releasing its slot or
        // awaiting any further cleanup or persistence.
        self.shared.preview_leases.retire(&self.id);
        let Stopping {
            permit,
            mcp,
            hold,
            plan_hold,
            tail,
            then,
            held,
            ..
        } = stopping;
        // A kill is answered, and the slot freed, only once its job is empty.
        let drained = self.drain(held.as_ref()).await;
        drop(held);
        // The process is gone: forget its pid, let go of its MCP servers,
        // then free the slot so a waiter can start (in this order, so no
        // observer sees two owners of one slot).
        self.status.pid.store(0, Ordering::Release);
        self.status.set_control(None);
        self.status.set_live(None);
        drop(mcp);
        drop(hold);
        drop(plan_hold);
        drop(permit);
        if std::mem::take(&mut self.clear_waiting) && !matches!(self.exit, Some(Exit::Delete(..))) {
            self.mark_waiting(None).await;
        }
        match then {
            AfterStop::Sleep => {
                match &joined {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(session = %self.id, %err, "agent did not shut down cleanly");
                    }
                    Err(err) => {
                        tracing::warn!(session = %self.id, %err, "agent shutdown task failed");
                    }
                }
                let _ = self.set_state(SessionState::Asleep, None).await;
            }
            AfterStop::Fail => {
                let message = failure_message(&tail, &joined);
                let _ = self.set_state(SessionState::Failed, Some(message)).await;
            }
            AfterStop::Kill => {
                if let Ok(Err(err)) = &joined {
                    tracing::warn!(session = %self.id, %err, "killed agent was not reaped cleanly");
                }
                let _ = self
                    .set_state(SessionState::Asleep, Some(KILLED_BY_USER.to_owned()))
                    .await;
            }
        }
        for reply in self.sleep_replies.drain(..) {
            let _ = reply.send(Ok(()));
        }
        for reply in self.kill_replies.drain(..) {
            let answer = if drained {
                Ok(KillOutcome::Killed)
            } else {
                Err(Error::StillRunning(self.id.clone()))
            };
            let _ = reply.send(answer);
        }
        if self.exit.is_some() {
            self.finish_exit().await;
        } else {
            self.pump().await;
        }
    }

    // ----- lifetime -----

    /// Whether nothing is going on and nothing waits in the queue: then the
    /// actor holds no state worth keeping. A store error keeps it alive.
    async fn retirable(&self) -> bool {
        let quiet = self.exit.is_none()
            && self.live.is_none()
            && self.stopping.is_none()
            && self.waiting.is_none()
            && self.configuring.is_none()
            && !self.busy();
        if !quiet {
            return false;
        }
        if self.paused || self.limit_held() {
            // The pause and the limit hold are kept by the manager, not by this
            // actor: a held queue does not move, so there is nothing left to watch.
            // Lifting the hold starts the actors of sessions with queued messages.
            return true;
        }
        let id = self.id.clone();
        matches!(self.db(move |db| db.next_queued(&id)).await, Ok(None))
    }

    /// Leaves the registry if no command is pending. Commands that slip in
    /// between the check and closing the inbox are passed to a fresh actor.
    fn try_retire(&mut self) -> bool {
        {
            let mut registry = self.shared.registry();
            if !self.inbox.is_empty() {
                return false;
            }
            if registry
                .get(&self.id)
                .is_some_and(|entry| entry.tx.same_channel(&self.me))
            {
                registry.remove(&self.id);
            }
        }
        self.finished = true;
        self.inbox.close();
        while let Ok(command) = self.inbox.try_recv() {
            if !matches!(command, Command::Evict { .. }) {
                self.shared.forward(self.id.clone(), command);
            }
        }
        true
    }

    fn unregister(&mut self) {
        {
            let mut registry = self.shared.registry();
            if registry
                .get(&self.id)
                .is_some_and(|entry| entry.tx.same_channel(&self.me))
            {
                registry.remove(&self.id);
            }
        }
        self.finished = true;
        self.inbox.close();
        let deleted = !self.shared.is_closed();
        while let Ok(command) = self.inbox.try_recv() {
            let id = self.id.clone();
            command.refuse(|| {
                if deleted {
                    Error::Deleted(id.clone())
                } else {
                    Error::ShuttingDown
                }
            });
        }
    }
}

/// The guard for an actor that ends without saying so: a panic in its task.
///
/// Without it the registry would keep the dead actor's channel, and every
/// later request would fail to send to it and retry forever. Here the session
/// is handed to a replacement actor, in the registry under the same lock that
/// removes the dead one, so no request can slip in between and start an
/// unrepaired actor. The replacement starts paused and first marks the
/// messages in flight `Interrupted` and the session `Failed`.
///
/// The process dies with the dead actor's fields (dropping the handle kills
/// the tree); a slot is freed only once the process is gone.
impl Drop for Actor {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        tracing::error!(session = %self.id, "session task ended unexpectedly; recovering");
        self.shared.preview_leases.retire(&self.id);
        self.status.pid.store(0, Ordering::Release);
        self.status.set_control(None);
        self.status.set_live(None);
        self.status.busy.store(false, Ordering::Release);
        self.shared.settled.notify_waiters();
        self.status.waiting.store(false, Ordering::Release);
        if self.waiting.take().is_some() {
            self.shared.slots.cancel_wait(self.class, &self.id);
        }
        if let Some(stopping) = self.stopping.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            // Keep the slot until the shutdown under way has finished.
            runtime.spawn(async move {
                let _ = stopping.task.await;
                drop(stopping.permit);
            });
        }
        // Nobody can answer them any more; the replacement clears the mark.
        self.drop_requests(navak_core::request::RequestClosed::ProcessEnded);
        // One taken on the engine's list but not yet announced dies too.
        self.shared.forget_requests_of(&self.id);
        let in_flight: Vec<QueueItemId> = self.in_flight.iter().map(|f| f.item).collect();
        // A replacement that died before repairing would only die again.
        let replace = self.recover.is_none();
        self.shared
            .replace_actor(self.seed(), &self.me, &mut self.inbox, in_flight, replace);
    }
}

/// `last_error` for a process that died: the end of what it wrote to stderr,
/// else how it exited.
fn failure_message(
    tail: &StderrTail,
    joined: &std::result::Result<std::result::Result<ShutdownOutcome, AgentError>, JoinError>,
) -> String {
    let lines = tail.lines();
    if !lines.is_empty() {
        let start = lines.len().saturating_sub(ERROR_TAIL_LINES);
        return lines[start..].join("\n");
    }
    match joined {
        Ok(Ok(ShutdownOutcome::Exited(status))) => {
            format!("the agent process exited unexpectedly ({status})")
        }
        Ok(Ok(ShutdownOutcome::Killed)) => {
            "the agent process stopped responding and was killed".to_owned()
        }
        Ok(Err(err)) => format!("the agent process failed: {err}"),
        Err(err) => format!("the agent process could not be reaped: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_mode_should_accept_the_cli_vocabulary() {
        let parsed: Vec<_> = [None, Some("manual"), Some("acceptEdits"), Some("plan")]
            .into_iter()
            .map(|m| permission_mode(m).ok())
            .collect();

        assert_eq!(
            parsed,
            [
                Some(PermissionMode::Default),
                Some(PermissionMode::Default),
                Some(PermissionMode::AcceptEdits),
                Some(PermissionMode::Plan)
            ]
        );
    }

    #[test]
    fn permission_mode_should_reject_unknown_values() {
        assert!(permission_mode(Some("yolo")).is_err());
    }

    #[test]
    fn failure_message_should_prefer_the_stderr_tail() {
        let tail = StderrTail::new(20);
        for i in 0..10 {
            tail.push(format!("line {i}"));
        }

        let message = failure_message(&tail, &Ok(Ok(ShutdownOutcome::Killed)));

        assert_eq!(message.lines().count(), ERROR_TAIL_LINES);
    }
}

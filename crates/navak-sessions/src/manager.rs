//! [`SessionManager`]: the public handle, and the state its actors share.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use navak_core::model::{
    AgentKind, AttachmentKind, DeliveryMode, KillOutcome, NewSession, Project, QueueItem,
    QueueItemId, Session, SessionId, SessionSettings, SessionState, SettingsApplied, Timestamp,
};
use navak_core::preview::PreviewPickedElement;
use navak_core::request::{MAX_REQUEST_FULL_INPUT_BYTES, PendingRequest, RequestAnswer, RequestId};
use navak_store::{Db, Recovery, SessionFilter, Store};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot};

mod browser_snapshot;
pub use browser_snapshot::BrowserSnapshotDecision;

use crate::actor::{Actor, Command, INBOX_CAPACITY, QueueOp, Seed, SendAdmission, TurnMark};
use crate::agent::{AgentSpawner, ClaudeSpawner};
use crate::agent_history::{
    AgentHistory, ClaudeHistory, CodexHistory, HistoryPage, HistoryRequest,
};
use crate::attachments::{AttachmentError, AttachmentStore};
use crate::config::ManagerConfig;
use crate::error::{Error, Result};
use crate::event::ManagerEvent;
use crate::feed_images::FeedImageCache;
use crate::history::{self, RescanStats};
use crate::mcp::McpProvider;
use crate::slots::Slots;
use crate::title::derive_title;

pub(crate) type CommitQueue = Box<
    dyn FnOnce(navak_store::PickedQueueWrite<'_>) -> navak_store::Result<navak_store::Pushed>
        + Send,
>;

/// One admitted native selection for an owner send. The session, operation and ordered
/// occurrences travel together to the store worker. Its final gate runs once, synchronously.
pub struct PickedSend {
    session: SessionId,
    operation: String,
    elements: Vec<PreviewPickedElement>,
    commit: CommitQueue,
}

impl PickedSend {
    /// Bind native gestures to their session generation and authenticated desktop connection.
    /// `commit_if_connected` must keep that connection registered through `write.commit()`.
    pub fn new(
        session: SessionId,
        operation: String,
        elements: Vec<PreviewPickedElement>,
        lease: crate::PreviewSessionLease,
        commit_if_connected: impl FnOnce(
            navak_store::PickedQueueWrite<'_>,
        ) -> navak_store::Result<navak_store::Pushed>
        + Send
        + 'static,
    ) -> Self {
        Self {
            session,
            operation,
            elements,
            commit: Box::new(move |write| {
                lease
                    .if_current(|| commit_if_connected(write))
                    .ok_or(navak_store::Error::PickedSendExpired)?
            }),
        }
    }

    pub(crate) fn enqueue(
        self,
        db: &mut Db,
        text: &str,
        attachments: &[navak_core::model::Attachment],
        delivery: DeliveryMode,
        window: navak_store::RepeatWindow,
    ) -> navak_store::Result<navak_store::Pushed> {
        db.push_queue_item_once_with_picks_guarded(
            &self.session,
            text,
            attachments,
            &self.elements,
            delivery,
            Some((&self.operation, window)),
            self.commit,
        )
    }
}

/// Extra time [`SessionManager::shutdown`] allows beyond the shutdown grace:
/// the kill itself, reaping, and the final store writes.
const SHUTDOWN_MARGIN: std::time::Duration = std::time::Duration::from_secs(15);

/// What an actor publishes about itself without a round trip.
#[derive(Debug, Default)]
pub(crate) struct ActorStatus {
    pub(crate) waiting: AtomicBool,
    /// Root pid of the live process; 0 for none.
    pub(crate) pid: AtomicU32,
    /// Turns started so far; see [`TurnMark`].
    pub(crate) turn: AtomicU64,
    /// A turn is running.
    pub(crate) running: AtomicBool,
    /// The live process's root pid and tree, published together so a reader
    /// never pairs one process's pid with another's job; `None` without a
    /// process. Read by the resource snapshot without waiting for the actor.
    pub(crate) control: std::sync::Mutex<Option<(u32, Arc<dyn crate::agent::ProcessControl>)>>,
    /// The agent has a message of ours or a turn going; see `Actor::busy`.
    pub(crate) busy: AtomicBool,
    /// What the live process runs with; `None` without a process.
    pub(crate) live: std::sync::Mutex<Option<LiveSettings>>,
    /// The live process runs without the outbox's check of its commands.
    pub(crate) unguarded: AtomicBool,
}

impl ActorStatus {
    /// Records what the live process runs with, or that there is none.
    pub(crate) fn set_live(&self, live: Option<LiveSettings>) {
        *self.live.lock().unwrap_or_else(PoisonError::into_inner) = live;
    }

    /// Changes what the live process runs with, if there is one.
    pub(crate) fn update_live(&self, change: impl FnOnce(&mut LiveSettings)) {
        if let Some(live) = self
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            change(live);
        }
    }

    /// What the live process runs with, if there is one.
    pub(crate) fn live(&self) -> Option<LiveSettings> {
        self.live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Records the live process's root pid and tree, or that there is none.
    pub(crate) fn set_control(
        &self,
        control: Option<(u32, Arc<dyn crate::agent::ProcessControl>)>,
    ) {
        *self
            .control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = control;
    }

    /// The live process's root pid and tree, if any.
    pub(crate) fn control(&self) -> Option<(u32, Arc<dyn crate::agent::ProcessControl>)> {
        self.control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// A session with a live process: its id, root pid and the tree's handle.
type LiveRoot = (SessionId, u32, Arc<dyn crate::agent::ProcessControl>);

/// The sessions that had a process when they were read, for a resource
/// snapshot taken afterwards (see [`SessionManager::session_roots`]).
#[derive(Clone)]
pub struct SessionRoots {
    roots: Vec<LiveRoot>,
    read_at: std::time::SystemTime,
}

impl std::fmt::Debug for SessionRoots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRoots")
            .field("sessions", &self.roots.len())
            .field("read_at", &self.read_at)
            .finish()
    }
}

#[cfg(windows)]
use navak_core::model::SessionResources;

impl SessionRoots {
    /// Whether no session had a process.
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// The process tree and memory of every session, out of a snapshot taken
    /// after these roots were read, with each session's job accounting. A
    /// process younger than the reading only reuses the pid of a session
    /// process that has ended since, and is left out.
    #[cfg(windows)]
    pub fn resources_in(&self, snapshot: &navak_win::process::Snapshot) -> Vec<SessionResources> {
        self.roots
            .iter()
            .filter_map(|(session_id, pid, control)| {
                let processes = snapshot.tree_created_by(*pid, self.read_at);
                (!processes.is_empty()).then(|| SessionResources {
                    session_id: session_id.clone(),
                    processes,
                    job: control.accounting(),
                })
            })
            .collect()
    }
}

/// Who could answer a request of an agent right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerRoute {
    /// A client that can answer requests is connected.
    Available,
    /// No client is connected; one that can answer may come back (a window
    /// reopened), so the request waits.
    Nobody,
    /// Only clients too old to see requests are connected: a request would
    /// hold their turn with no way to answer it.
    OnlyOlderClients,
}

/// Tells the manager who could answer a request; see
/// [`SessionManager::set_answer_route`].
pub type AnswerRouteFn = Arc<dyn Fn() -> AnswerRoute + Send + Sync>;

/// A registered actor.
#[derive(Debug, Clone)]
pub(crate) struct ActorEntry {
    pub(crate) tx: mpsc::Sender<Command>,
    pub(crate) status: Arc<ActorStatus>,
}

/// State shared by the handle and every actor.
pub(crate) struct Shared {
    pub(crate) store: Store,
    pub(crate) preview_leases: crate::preview_lease::PreviewLeases,
    pub(crate) config: ManagerConfig,
    pub(crate) spawner: Arc<dyn AgentSpawner>,
    /// Gives each process its MCP servers; `None` leaves `--mcp-config` to
    /// [`ManagerConfig::spawn`] alone.
    pub(crate) mcp: Option<Arc<dyn McpProvider>>,
    /// Files waiting to be sent with messages; `None` refuses attachments.
    pub(crate) attachments: Option<Arc<AttachmentStore>>,
    /// Feed pictures decoded into files; `None` when turned off.
    pub(crate) feed_images: Option<Arc<FeedImageCache>>,
    pub(crate) events: broadcast::Sender<ManagerEvent>,
    pub(crate) slots: Arc<Slots>,
    /// Actors of sessions with something going on. Locked only for map
    /// operations, never across an `.await`.
    registry: Mutex<HashMap<SessionId, ActorEntry>>,
    /// Sessions whose queue is paused. Kept here rather than by their
    /// actors, so a paused session with nothing to do lets its actor go and
    /// stays paused until the next send or resume.
    paused: Mutex<HashSet<SessionId>>,
    /// Requests of agents waiting for the user, so they can be listed,
    /// shown in full and answered without asking every actor. Written only
    /// by the actors.
    requests: Mutex<HashMap<RequestId, HeldRequest>>,
    /// Numbers requests in the order they were announced; the list follows
    /// it (two requests may share a millisecond).
    request_seq: AtomicU64,
    /// Who could answer a request; unset means somebody can.
    answer_route: Mutex<Option<AnswerRouteFn>>,
    /// Checks every request of an agent before it is shown; unset shows them all.
    request_gate: Mutex<Option<Arc<dyn crate::gate::RequestGate>>>,
    /// Gives every agent process the check before its commands; unset starts them as
    /// they are.
    launch_guard: Mutex<Option<Arc<dyn crate::gate::LaunchGuard>>>,
    /// Plans every process of a session on a custom provider; unset, such a session
    /// does not start.
    provider_planner: Mutex<Option<Arc<dyn crate::gate::ProviderPlanner>>>,
    pub(crate) closed: AtomicBool,
    /// No turn starts any more (see [`SessionManager::begin_drain`]); what
    /// runs may finish.
    draining: AtomicBool,
    /// Woken whenever an actor stops being busy, for [`SessionManager::wait_for_turns`].
    pub(crate) settled: tokio::sync::Notify,
    /// Agents whose queued messages wait for their subscription limits; see
    /// [`SessionManager::hold_for_limits`]. Apart from `paused`: a person's pause and a
    /// limit's hold are lifted by different things.
    /// Each held agent with when the hold ends by itself (`None`: only fresh data
    /// ends it).
    limit_holds: Mutex<HashMap<AgentKind, Option<Timestamp>>>,
    /// Told about every limits update an agent reports; unset drops them.
    limits_sink: Mutex<Option<LimitsSink>>,
    /// Serializes history rescans, and nothing else: two overlapping scans
    /// would read the same files twice and race on the import.
    rescan: tokio::sync::Mutex<()>,
    /// What each project folder is: a worktree of another, noise or real.
    /// Cleared on every rescan; read on a blocking thread.
    pub(crate) folders: Arc<Mutex<crate::folders::FolderCache>>,
    /// Stops an actor right after it read the next queued message (for tests).
    #[cfg(test)]
    pub(crate) queue_read_hold: Mutex<Option<QueueReadHold>>,
}

/// Where an actor that read its next queued message waits (for tests): it
/// says so through `reached`, then waits for `release`.
#[cfg(test)]
pub(crate) struct QueueReadHold {
    pub(crate) reached: tokio::sync::oneshot::Sender<()>,
    pub(crate) release: tokio::sync::oneshot::Receiver<()>,
}

/// Why a request of an agent was not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotKept {
    /// The engine holds as many open requests as it may.
    TooMany,
    /// Its input does not fit beside the inputs already held.
    InputTooLarge {
        /// Bytes of input the open requests hold.
        held: u64,
        /// The most they may hold.
        max: u64,
    },
}

/// A request waiting for the user, as the manager lists it.
#[derive(Debug)]
struct HeldRequest {
    // Only the waiting authenticated browser call receives this decision.
    snapshot: Option<oneshot::Sender<Option<BrowserSnapshotDecision>>>,
    agent: AgentKind,
    /// Announcement order; the list follows it.
    seq: u64,
    /// The request as announced.
    pending: PendingRequest,
    /// The whole input, shared with the session's actor.
    input: Arc<Value>,
}

impl Shared {
    pub(crate) fn emit(&self, event: ManagerEvent) {
        // An error only means nobody is subscribed right now.
        let _ = self.events.send(event);
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Whether new turns are held back for a shutdown.
    pub(crate) fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    pub(crate) fn registry(&self) -> MutexGuard<'_, HashMap<SessionId, ActorEntry>> {
        // Map operations cannot leave the map half-changed, so poison is harmless.
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pauses(&self) -> MutexGuard<'_, HashSet<SessionId>> {
        self.paused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records whether the queue of `id` is paused.
    pub(crate) fn remember_pause(&self, id: &SessionId, paused: bool) {
        let mut pauses = self.pauses();
        if paused {
            pauses.insert(id.clone());
        } else {
            pauses.remove(id);
        }
    }

    fn open_requests(&self) -> MutexGuard<'_, HashMap<RequestId, HeldRequest>> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Who could answer a request now.
    pub(crate) fn answer_route(&self) -> AnswerRoute {
        let route = self
            .answer_route
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        route.map_or(AnswerRoute::Available, |route| route())
    }

    /// The gate every request of an agent passes, when one is set.
    pub(crate) fn request_gate(&self) -> Option<Arc<dyn crate::gate::RequestGate>> {
        self.request_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The guard every agent process starts with, when one is set.
    pub(crate) fn launch_guard(&self) -> Option<Arc<dyn crate::gate::LaunchGuard>> {
        self.launch_guard
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// What plans a process on a custom provider, when one is set.
    pub(crate) fn provider_planner(&self) -> Option<Arc<dyn crate::gate::ProviderPlanner>> {
        self.provider_planner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Puts `request` on the list unless the engine already holds as many
    /// requests, or as much of their input, as it may.
    /// Checked and added under one lock, so two sessions cannot both take
    /// the last place.
    /// `input` is the actor's own copy of the whole input, shared rather
    /// than copied: it is held for the answer anyway, and dropped with the
    /// actor's when the request closes.
    pub(crate) fn remember_request(
        &self,
        request: &PendingRequest,
        input: &Arc<Value>,
        agent: AgentKind,
    ) -> std::result::Result<(), NotKept> {
        self.remember_with_snapshot(request, input, agent, None)
    }

    fn remember_with_snapshot(
        &self,
        request: &PendingRequest,
        input: &Arc<Value>,
        agent: AgentKind,
        snapshot: Option<oneshot::Sender<Option<BrowserSnapshotDecision>>>,
    ) -> std::result::Result<(), NotKept> {
        let limits = self.config.request_limits;
        let mut open = self.open_requests();
        if open.len() >= limits.total
            || snapshot.is_some()
                && open
                    .values()
                    .filter(|r| r.pending.session_id == request.session_id)
                    .count()
                    >= limits.per_session
        {
            return Err(NotKept::TooMany);
        }
        let held: u64 = open.values().map(|r| r.pending.input_bytes).sum();
        if held.saturating_add(request.input_bytes) > limits.held_input_bytes {
            return Err(NotKept::InputTooLarge {
                held,
                max: limits.held_input_bytes,
            });
        }
        let publish_now = snapshot.is_some();
        let seq = self.request_seq.fetch_add(1, Ordering::Relaxed);
        open.insert(
            request.id.clone(),
            HeldRequest {
                snapshot,
                agent,
                seq,
                pending: request.clone(),
                input: Arc::clone(input),
            },
        );
        if publish_now {
            self.emit(ManagerEvent::RequestOpened(Box::new(request.clone())));
        }
        Ok(())
    }

    /// Takes request `id` off the list.
    pub(crate) fn forget_request(&self, id: &RequestId) {
        self.open_requests().remove(id);
    }

    /// Takes every request of session `id` off the list.
    pub(crate) fn forget_requests_of(&self, id: &SessionId) {
        let mut withdrawn = Vec::new();
        self.open_requests().retain(|key, r| {
            if &r.pending.session_id != id {
                return true;
            }
            if r.snapshot.is_some() {
                withdrawn.push(key.clone());
            }
            false
        });
        for request_id in withdrawn {
            self.emit(ManagerEvent::RequestClosed {
                session_id: id.clone(),
                request_id,
                reason: navak_core::request::RequestClosed::ProcessEnded,
            });
        }
    }

    /// Whether queued messages of `agent` wait for its limits.
    pub(crate) fn is_limit_held(&self, agent: AgentKind) -> bool {
        self.limit_holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&agent)
    }

    /// When the hold of `agent` ends by itself; `None` without a hold or without a
    /// time.
    pub(crate) fn limit_resume_at(&self, agent: AgentKind) -> Option<Timestamp> {
        self.limit_holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&agent)
            .copied()
            .flatten()
    }

    /// Hands a limits update to the sink, if one is set.
    pub(crate) fn report_limits(&self, update: &navak_core::limits::LimitsUpdate) {
        let sink = self
            .limits_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink {
            sink(update);
        }
    }

    /// Whether the queue of `id` is paused.
    pub(crate) fn is_paused(&self, id: &SessionId) -> bool {
        self.pauses().contains(id)
    }

    /// The actor of `id`, started on demand from the stored row.
    async fn actor(self: &Arc<Self>, id: &SessionId) -> Result<ActorEntry> {
        if self.is_closed() {
            return Err(Error::ShuttingDown);
        }
        if let Some(entry) = self.registry().get(id) {
            return Ok(entry.clone());
        }
        let key = id.clone();
        let session = self.store.call(move |db| db.session(&key)).await?;
        let paused = self.is_paused(id);
        Ok(self.start_actor(Seed::from(&session), paused))
    }

    /// Registers and starts an actor, unless one appeared in the meantime.
    fn start_actor(self: &Arc<Self>, seed: Seed, paused: bool) -> ActorEntry {
        let mut registry = self.registry();
        if let Some(entry) = registry.get(&seed.id) {
            return entry.clone();
        }
        let (entry, rx) = new_entry();
        registry.insert(seed.id.clone(), entry.clone());
        drop(registry);
        let actor = Actor::new(
            Arc::clone(self),
            seed,
            rx,
            entry.tx.clone(),
            Arc::clone(&entry.status),
            paused,
            None,
        );
        tokio::spawn(actor.run());
        entry
    }

    /// Hands the session of an actor whose task died to a paused replacement
    /// that first repairs `in_flight`. Swapped in under one registry lock, so
    /// no request can reach the session in between. Commands still waiting in
    /// the dead actor's inbox move to the replacement.
    ///
    /// With `replace` false (the dead actor was itself a replacement that
    /// died while repairing) the entry is only removed: starting yet another
    /// one would most likely die the same way.
    pub(crate) fn replace_actor(
        self: &Arc<Self>,
        seed: Seed,
        dead: &mpsc::Sender<Command>,
        inbox: &mut mpsc::Receiver<Command>,
        in_flight: Vec<QueueItemId>,
        replace: bool,
    ) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let replacement = {
            let mut registry = self.registry();
            let ours = registry
                .get(&seed.id)
                .is_none_or(|entry| entry.tx.same_channel(dead));
            if !ours {
                None
            } else if replace && !self.is_closed() {
                let (entry, rx) = new_entry();
                registry.insert(seed.id.clone(), entry.clone());
                Some((entry, rx))
            } else {
                registry.remove(&seed.id);
                None
            }
        };
        inbox.close();
        match replacement {
            Some((entry, rx)) => {
                while let Ok(command) = inbox.try_recv() {
                    if let Err(err) = entry.tx.try_send(command) {
                        let id = seed.id.clone();
                        err.into_inner().refuse(|| Error::Deleted(id.clone()));
                    }
                }
                let actor = Actor::new(
                    Arc::clone(self),
                    seed,
                    rx,
                    entry.tx.clone(),
                    Arc::clone(&entry.status),
                    true,
                    Some(in_flight),
                );
                runtime.spawn(actor.run());
            }
            None => {
                let id = seed.id;
                while let Ok(command) = inbox.try_recv() {
                    command.refuse(|| Error::Deleted(id.clone()));
                }
            }
        }
    }

    /// Sends a command to the actor of `id` and waits for its reply.
    ///
    /// Cancel safe: once the command is in the actor's inbox it is carried out
    /// whether or not anyone still waits for the reply.
    pub(crate) async fn request<R>(
        self: &Arc<Self>,
        id: &SessionId,
        make: impl FnOnce(oneshot::Sender<R>) -> Command,
    ) -> Result<R> {
        let (tx, rx) = oneshot::channel();
        let mut command = make(tx);
        loop {
            let entry = self.actor(id).await?;
            match entry.tx.send(command).await {
                Ok(()) => break,
                // The actor retired (or died) between lookup and send: drop
                // its entry if it is still there, then start a fresh one.
                Err(mpsc::error::SendError(back)) => {
                    command = back;
                    self.forget_if_closed(id, &entry.tx);
                    tokio::task::yield_now().await;
                }
            }
        }
        rx.await.map_err(|_| {
            if self.is_closed() {
                Error::ShuttingDown
            } else {
                Error::Deleted(id.clone())
            }
        })
    }

    /// Re-sends a command that reached an actor just as it retired.
    pub(crate) fn forward(self: &Arc<Self>, id: SessionId, mut command: Command) {
        let shared = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let entry = match shared.actor(&id).await {
                    Ok(entry) => entry,
                    Err(err) => {
                        command.refuse(|| clone_error(&err, &id));
                        return;
                    }
                };
                match entry.tx.send(command).await {
                    Ok(()) => return,
                    Err(mpsc::error::SendError(back)) => {
                        command = back;
                        shared.forget_if_closed(&id, &entry.tx);
                        tokio::task::yield_now().await;
                    }
                }
            }
        });
    }

    /// Removes the registry entry of `id` if it is still `tx` and its actor
    /// is gone, so the next lookup starts a fresh actor instead of finding the
    /// same dead channel again.
    fn forget_if_closed(&self, id: &SessionId, tx: &mpsc::Sender<Command>) {
        let mut registry = self.registry();
        if registry
            .get(id)
            .is_some_and(|entry| entry.tx.same_channel(tx) && entry.tx.is_closed())
        {
            registry.remove(id);
        }
    }
}

/// A fresh registry entry and the inbox for its actor.
fn new_entry() -> (ActorEntry, mpsc::Receiver<Command>) {
    let (tx, rx) = mpsc::channel(INBOX_CAPACITY);
    let status = Arc::new(ActorStatus::default());
    (ActorEntry { tx, status }, rx)
}

/// A substitute for an error that cannot be cloned, for the second and later
/// waiters of a failed request.
fn clone_error(err: &Error, id: &SessionId) -> Error {
    match err {
        Error::ShuttingDown => Error::ShuttingDown,
        Error::Store(navak_store::Error::SessionNotFound(_)) => {
            Error::Store(navak_store::Error::SessionNotFound(id.clone()))
        }
        _ => Error::Deleted(id.clone()),
    }
}

/// A setting a live process was asked to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiveSetting {
    /// The model.
    Model,
    /// The effort level.
    Effort,
    /// The permission mode.
    PermissionMode,
}

/// What the live process of a session runs with: the stored settings it
/// started with, changed by what it confirmed since.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveSettings {
    /// The values, as stored settings name them (`None`: the agent's default).
    pub settings: SessionSettings,
    /// Changes the process was asked for and did not confirm: it may run
    /// under the value in `settings` or under the stored one.
    pub unconfirmed: Vec<LiveSetting>,
}

impl LiveSettings {
    /// Notes that a change of `setting` was not confirmed.
    pub(crate) fn unconfirm(&mut self, setting: LiveSetting) {
        if !self.unconfirmed.contains(&setting) {
            self.unconfirmed.push(setting);
        }
    }
}

/// Receives the limits updates agents report; see [`SessionManager::set_limits_sink`].
pub type LimitsSink = Arc<dyn Fn(&navak_core::limits::LimitsUpdate) + Send + Sync>;

/// How [`SessionManager::shutdown`] ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Sessions whose actor had not stopped by the deadline: their
    /// processes may still be ending.
    pub not_stopped: Vec<SessionId>,
}

/// What the manager knows about a session beyond its stored row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeStatus {
    /// Queued messages are not delivered automatically until the next send or
    /// [`SessionManager::resume_queue`] (after an interrupt, a failure or an
    /// engine restart).
    pub paused: bool,
    /// The session needs a process and waits for a free slot of its class.
    pub waiting_for_slot: bool,
    /// Root pid of the session's agent process, if one exists.
    pub pid: Option<u32>,
    /// The live process runs without the outbox's check of its commands
    /// ([`CommandGuard::unguarded`](crate::CommandGuard::unguarded)).
    pub outbox_unguarded: bool,
}

/// Owns the lifecycle of every session: queue delivery, sleeping and waking,
/// process limits, and the event stream.
///
/// Cheap to clone; every clone drives the same sessions.
#[derive(Clone)]
pub struct SessionManager {
    shared: Arc<Shared>,
    recovery: Arc<Recovery>,
}

impl std::fmt::Debug for SessionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionManager")
            .field("config", &self.shared.config)
            .finish_non_exhaustive()
    }
}

impl SessionManager {
    /// Starts the manager with the real `claude` CLI.
    ///
    /// Runs the store's crash recovery first. Queues left over from an
    /// earlier run start paused: nothing is sent until the user sends again or
    /// calls [`resume_queue`](Self::resume_queue).
    ///
    /// # Errors
    /// [`Error::InvalidConfig`] for a zero limit, or a store error.
    pub async fn new(store: Store, config: ManagerConfig) -> Result<Self> {
        Self::with_spawner(store, config, Arc::new(ClaudeSpawner)).await
    }

    /// [`new`](Self::new) with another way of starting agent processes (tests use a fake).
    ///
    /// # Errors
    /// As [`new`](Self::new).
    pub async fn with_spawner(
        store: Store,
        config: ManagerConfig,
        spawner: Arc<dyn AgentSpawner>,
    ) -> Result<Self> {
        Self::with_mcp(store, config, spawner, None).await
    }

    /// [`with_spawner`](Self::with_spawner) whose processes get their MCP
    /// servers from `mcp`: every process runs with the provider's
    /// `--mcp-config` values first, then those of [`ManagerConfig::spawn`],
    /// and with `--strict-mcp-config`.
    ///
    /// # Errors
    /// As [`new`](Self::new).
    pub async fn with_mcp(
        store: Store,
        config: ManagerConfig,
        spawner: Arc<dyn AgentSpawner>,
        mcp: Option<Arc<dyn McpProvider>>,
    ) -> Result<Self> {
        if config.max_interactive == 0 || config.max_background == 0 {
            return Err(Error::InvalidConfig("process limits must be at least 1"));
        }
        if config.event_capacity == 0 {
            return Err(Error::InvalidConfig("event capacity must be at least 1"));
        }
        let recovery = store.call(|db| db.recover_after_crash()).await?;
        if !recovery.interrupted.is_empty() || !recovery.slept.is_empty() {
            tracing::warn!(
                interrupted = recovery.interrupted.len(),
                slept = recovery.slept.len(),
                "recovered state left by an engine that did not shut down cleanly"
            );
        }
        let (events, _) = broadcast::channel(config.event_capacity);
        let attachments = config
            .attachments_dir
            .clone()
            .map(|dir| Arc::new(AttachmentStore::new(dir, config.attachment_limits)));
        let feed_images = match config.feed_images_dir.clone() {
            Some(dir) => {
                let cache = Arc::new(FeedImageCache::new(dir, config.feed_image_limits));
                // What a previous run decoded is not indexed any more.
                let cleared = Arc::clone(&cache);
                match tokio::task::spawn_blocking(move || cleared.clear()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => tracing::warn!(%err, "the picture cache was not emptied"),
                    Err(err) => tracing::warn!(%err, "the picture cache was not emptied"),
                }
                Some(cache)
            }
            None => None,
        };
        if let Some(dir) = config.codex_inputs_dir.clone() {
            // No Codex process outlives the engine: what is there was left
            // by one that stopped abruptly.
            match tokio::task::spawn_blocking(move || crate::codex_inputs::clear(&dir)).await {
                Ok(Ok(0)) => {}
                Ok(Ok(removed)) => {
                    tracing::debug!(removed, "removed picture copies a previous engine left")
                }
                Ok(Err(err)) => {
                    tracing::warn!(kind = ?err.kind(), "the picture copies for Codex were not cleared")
                }
                Err(err) => tracing::warn!(%err, "the picture copies for Codex were not cleared"),
            }
        }
        let shared = Arc::new(Shared {
            store,
            preview_leases: Default::default(),
            attachments,
            feed_images,
            slots: Slots::new(config.max_interactive, config.max_background),
            config,
            spawner,
            mcp,
            events,
            registry: Mutex::new(HashMap::new()),
            paused: Mutex::new(HashSet::new()),
            requests: Mutex::new(HashMap::new()),
            request_seq: AtomicU64::new(0),
            answer_route: Mutex::new(None),
            request_gate: Mutex::new(None),
            launch_guard: Mutex::new(None),
            provider_planner: Mutex::new(None),
            closed: AtomicBool::new(false),
            draining: AtomicBool::new(false),
            settled: tokio::sync::Notify::new(),
            limit_holds: Mutex::new(HashMap::new()),
            limits_sink: Mutex::new(None),
            rescan: tokio::sync::Mutex::new(()),
            folders: Arc::new(Mutex::new(crate::folders::FolderCache::system())),
            #[cfg(test)]
            queue_read_hold: Mutex::new(None),
        });
        let pending = shared.store.call(|db| db.sessions_with_queued()).await?;
        for session in pending {
            shared.start_actor(Seed::from(&session), true);
        }
        Ok(Self {
            shared,
            recovery: Arc::new(recovery),
        })
    }

    /// What crash recovery changed when this manager started.
    pub fn recovery(&self) -> &Recovery {
        &self.recovery
    }

    /// A new subscription to the event stream.
    ///
    /// Overflow policy: the stream is a bounded broadcast
    /// ([`ManagerConfig::event_capacity`]). The manager never waits for a
    /// subscriber; one that falls behind loses the oldest events, learns how
    /// many through `RecvError::Lagged`, and should re-read the store.
    pub fn subscribe(&self) -> broadcast::Receiver<ManagerEvent> {
        self.shared.events.subscribe()
    }

    /// Captures the local preview lifetime at the owner's Open gesture. A sleeping
    /// session can own a new view. The caller still verifies that its row exists.
    pub fn preview_lease(&self, id: &SessionId) -> Option<crate::PreviewSessionLease> {
        if self.shared.is_closed() {
            return None;
        }
        self.shared.preview_leases.open(id)
    }

    /// Resolves the owner's preview project. During
    /// an import merge a publication can keep the superseded row temporarily.
    ///
    /// # Errors
    /// A store error, including a missing or superseded session.
    pub async fn preview_project(&self, id: &SessionId) -> Result<std::path::PathBuf> {
        let id = id.clone();
        Ok(self
            .shared
            .store
            .call(move |db| {
                let row = db.session(&id)?;
                if row.origin == navak_core::model::SessionOrigin::Imported
                    && let Some(agent_id) = row.agent_session_id.as_deref()
                    && db
                        .session_by_agent_id(row.agent, agent_id)?
                        .is_none_or(|owner| owner.id != id)
                {
                    return Err(navak_store::Error::SessionNotFound(id));
                }
                Ok(row.cwd.into())
            })
            .await?)
    }

    /// Creates a session (asleep, no process until the first message).
    ///
    /// # Errors
    /// [`Error::UnsupportedAgent`] for an agent without an adapter,
    /// [`Error::ShuttingDown`], or a store error.
    pub async fn create(&self, new: NewSession) -> Result<Session> {
        self.create_in(new, None).await
    }

    /// [`create`](Self::create) for a session that works in a git worktree
    /// the caller has made; `new.cwd` is the worktree's folder. The worktree
    /// is stored with the session, so the creation event already carries it.
    ///
    /// # Errors
    /// As [`create`](Self::create).
    pub async fn create_in(
        &self,
        new: NewSession,
        worktree: Option<navak_core::model::SessionWorktree>,
    ) -> Result<Session> {
        if self.shared.is_closed() {
            return Err(Error::ShuttingDown);
        }
        if new.agent == AgentKind::Codex {
            // Refused now rather than at the first message: an unknown
            // mode is never read as a wider one.
            navak_agents::codex::Preset::parse(new.permission_mode.as_deref())
                .map_err(|err| Error::BadRequest(err.to_string()))?;
            if let Some(effort) = new.effort.as_deref()
                && !navak_agents::codex::mode::EFFORT_LEVELS.contains(&effort)
            {
                return Err(Error::BadRequest(format!(
                    "unknown effort level {effort:?} for Codex; one of {}",
                    navak_agents::codex::mode::EFFORT_LEVELS.join(", ")
                )));
            }
        }
        let session = self
            .shared
            .store
            .call(move |db| db.create_session_in(&new, worktree.as_ref()))
            .await?;
        self.shared
            .emit(ManagerEvent::SessionCreated(session.clone()));
        Ok(session)
    }

    /// Creates the session that takes over `from` (`sessions.handoff`): checked like
    /// [`create_in`](Self::create_in), stored with a record that names `from` and with
    /// `text` queued as its first message, in one store transaction. Its title is the
    /// first line of `new.title` (the caller masks it); a blank one stays blank and is not
    /// taken from `text`.
    ///
    /// A repeat of the same `operation` (same agent, same text) creates nothing and
    /// returns what the first call made, with `created: false`; only a new session is
    /// announced. Delivery of the first message starts at once, and a repeat starts it
    /// again if it still waits and its queue is not paused (after a stop of the engine
    /// between the two).
    ///
    /// # Errors
    /// As [`create`](Self::create); [`navak_store::Error::HandoffConflict`] and
    /// [`navak_store::Error::HandoffDeleted`] (inside [`Error::Store`]).
    pub async fn create_handoff(
        &self,
        mut new: NewSession,
        worktree: Option<navak_core::model::SessionWorktree>,
        from: SessionId,
        operation: String,
        text: String,
    ) -> Result<navak_store::Handoff> {
        if self.shared.is_closed() {
            return Err(Error::ShuttingDown);
        }
        if new.agent == AgentKind::Codex {
            navak_agents::codex::Preset::parse(new.permission_mode.as_deref())
                .map_err(|err| Error::BadRequest(err.to_string()))?;
        }
        new.title = new.title.as_deref().and_then(derive_title);
        let handoff = self
            .shared
            .store
            .call(move |db| {
                db.create_handoff_session(&navak_store::NewHandoff {
                    session: &new,
                    worktree: worktree.as_ref(),
                    from: &from,
                    operation: &operation,
                    text: &text,
                })
            })
            .await?;
        let id = handoff.session.id.clone();
        if handoff.created {
            self.shared
                .emit(ManagerEvent::SessionCreated(handoff.session.clone()));
            self.shared.emit(ManagerEvent::QueueChanged {
                answer_starts: false,
                session_id: id.clone(),
                item: handoff.item.clone(),
                outcome: None,
            });
        }
        let waiting = handoff.item.status == navak_core::model::QueueStatus::Queued;
        if waiting && (handoff.created || !self.runtime(&id).paused) {
            // The message is stored either way; a failure to start delivery leaves it
            // waiting in the queue, where the user sees it.
            if let Err(err) = self.resume_queue(&id).await {
                tracing::warn!(session = %id, %err, "could not start the first message of a handoff");
            }
        }
        Ok(handoff)
    }

    /// Deletes a session and its queue, shutting its process down first. The
    /// agent's own transcript stays on disk.
    ///
    /// # Errors
    /// A store error (including an unknown session) or [`Error::ShuttingDown`].
    pub async fn delete(&self, id: &SessionId) -> Result<()> {
        self.shared
            .request(id, |reply| Command::Delete { reply })
            .await?
    }

    /// Queues a message and returns it as stored. Delivery happens in the
    /// background: the session is woken if needed, and queued messages are
    /// sent one turn at a time, in order.
    ///
    /// With `steer` and a turn running, the message is written to the agent
    /// at once instead of waiting; see the crate docs for what the CLI does
    /// with it. Without a running turn `steer` makes no difference.
    ///
    /// Any send resumes a paused queue.
    ///
    /// # Errors
    /// A store error (including an unknown session), [`Error::Deleted`] or
    /// [`Error::ShuttingDown`].
    pub async fn send(&self, id: &SessionId, text: &str, steer: bool) -> Result<QueueItem> {
        self.send_with(id, text, steer, &[]).await
    }

    /// [`send`](Self::send) with attachments, by the ids the attachment store
    /// gave them. The references are stored with the message; the files are
    /// read only when the message is delivered.
    ///
    /// # Errors
    /// As [`send`](Self::send), and [`Error::Attachment`] when an attachment
    /// is unknown, unfinished, or there are too many, or attachments are off.
    pub async fn send_with(
        &self,
        id: &SessionId,
        text: &str,
        steer: bool,
        attachment_ids: &[String],
    ) -> Result<QueueItem> {
        let delivery = if steer {
            DeliveryMode::Steer
        } else {
            DeliveryMode::AfterTurn
        };
        self.send_as(id, text, delivery, attachment_ids).await
    }

    /// [`send_with`](Self::send_with) with the delivery mode named. A
    /// message to [`DeliveryMode::Steer`] goes into the running turn when
    /// there is one, otherwise it waits like any other.
    ///
    /// # Errors
    /// As [`send_with`](Self::send_with), and [`Error::BadRequest`] for a
    /// slash command to steer.
    pub async fn send_as(
        &self,
        id: &SessionId,
        text: &str,
        delivery: DeliveryMode,
        attachment_ids: &[String],
    ) -> Result<QueueItem> {
        self.send_once(id, text, delivery, attachment_ids, None)
            .await
            .map(|pushed| pushed.item)
    }

    /// [`send_as`](Self::send_as) under the client's own id of the message:
    /// a repeat (the same id, text and attachments, within
    /// [`ManagerConfig::repeat_window`]) queues nothing and returns the first
    /// message as it is now, with `already_accepted` set. The ids are kept
    /// with the queue in the store, so a repeat is recognized after the
    /// client reconnects and after the engine restarts.
    ///
    /// # Errors
    /// As [`send_as`](Self::send_as); [`Error::Store`] with
    /// [`navak_store::Error::ClientMessageIdReused`] when the id already names
    /// another message of the session.
    pub async fn send_once(
        &self,
        id: &SessionId,
        text: &str,
        delivery: DeliveryMode,
        attachment_ids: &[String],
        client_message_id: Option<&str>,
    ) -> Result<navak_store::Pushed> {
        if let Some(client_id) = client_message_id
            && let Some(receipt) = self
                .repeated_send(id, client_id, text, attachment_ids, &[])
                .await?
        {
            return Ok(receipt);
        }
        self.enqueue_send(
            id,
            text,
            delivery,
            attachment_ids,
            SendAdmission::Ordinary(client_message_id.map(str::to_owned)),
        )
        .await
    }

    /// Looks up an identical accepted send before validating transient files or native pick gestures.
    ///
    /// # Errors
    /// Returns a store conflict when this key names different contents in the same session.
    pub async fn repeated_send(
        &self,
        id: &SessionId,
        client_id: &str,
        text: &str,
        attachment_ids: &[String],
        picks: &[PreviewPickedElement],
    ) -> Result<Option<navak_store::Pushed>> {
        let session = id.clone();
        let client_id = client_id.to_owned();
        let text = text.to_owned();
        let ids = attachment_ids.to_vec();
        let picks = picks.to_vec();
        let window = self.shared.config.repeat_window;
        let item = self
            .shared
            .store
            .call(move |db| {
                db.repeated_queue_item_with_picks(&session, &client_id, &text, &ids, &picks, window)
            })
            .await?;
        Ok(item.map(|item| navak_store::Pushed {
            item,
            already_accepted: true,
        }))
    }

    /// Enqueue an admitted selection for its original session and operation. The store
    /// checks the session generation and the desktop registration at commit.
    ///
    /// # Errors
    /// As [`Self::send_once`], or [`navak_store::Error::PickedSendExpired`] when revoked.
    pub async fn enqueue_picked(
        &self,
        picked: PickedSend,
        text: &str,
        delivery: DeliveryMode,
        attachment_ids: &[String],
    ) -> Result<navak_store::Pushed> {
        let session = picked.session.clone();
        self.enqueue_send(
            &session,
            text,
            delivery,
            attachment_ids,
            SendAdmission::Picker(picked),
        )
        .await
    }

    /// Queue an ordinary text message from a phone. The actor checks the device and
    /// commits its receipt together with the queue item before starting delivery.
    ///
    /// # Errors
    /// Refuses empty input, CLI slash commands, revoked grants and unavailable sessions.
    pub async fn send_phone_text(&self, proof: navak_store::PhoneSend, text: &str) -> Result<()> {
        if text.trim().is_empty() || crate::actor::is_slash_command(text) {
            return Err(Error::BadRequest("expected a plain text message".into()));
        }
        let id = proof.session.id.clone();
        self.enqueue_send(
            &id,
            text,
            DeliveryMode::AfterTurn,
            &[],
            SendAdmission::Phone(Box::new(proof)),
        )
        .await?;
        Ok(())
    }

    /// Queue one plain message after the current turn. The installed-plugin bridge
    /// supplies the final authorization, which must cover the SQLite commit.
    ///
    /// # Errors
    /// Refuses empty text, CLI slash commands, a withdrawn authorization or a failed write.
    pub async fn send_plugin_text(
        &self,
        session: &SessionId,
        text: &str,
        commit: impl FnOnce(
            navak_store::PickedQueueWrite<'_>,
        ) -> navak_store::Result<navak_store::Pushed>
        + Send
        + 'static,
    ) -> Result<()> {
        if text.trim().is_empty() || crate::actor::is_slash_command(text) {
            return Err(Error::BadRequest("expected a plain text message".into()));
        }
        self.enqueue_send(
            session,
            text,
            DeliveryMode::AfterTurn,
            &[],
            SendAdmission::Plugin(Box::new(commit)),
        )
        .await?;
        Ok(())
    }

    async fn enqueue_send(
        &self,
        id: &SessionId,
        text: &str,
        delivery: DeliveryMode,
        attachment_ids: &[String],
        admission: SendAdmission,
    ) -> Result<navak_store::Pushed> {
        // A repeat above is still answered: it queues nothing.
        if self.shared.is_draining() {
            return Err(Error::ShuttingDown);
        }
        let attachments = if attachment_ids.is_empty() {
            Vec::new()
        } else {
            let store = self.attachment_store()?;
            if attachment_ids.len() > store.limits().max_per_message {
                return Err(AttachmentError::BadRequest(format!(
                    "a message may carry at most {} attachments",
                    store.limits().max_per_message
                ))
                .into());
            }
            // An unknown session fails here rather than after the files are read.
            let agent = self.session(id).await?.agent;
            let session = id.clone();
            let ids = attachment_ids.to_vec();
            let found = tokio::task::spawn_blocking(move || {
                ids.iter()
                    .map(|attachment| store.get(&session, attachment).map(|s| s.info))
                    .collect::<std::result::Result<Vec<_>, _>>()
            })
            .await??;
            // Every picture of a message goes into one line of the agent's
            // input; a repeated id counts every time it is sent.
            let pictures: u64 = found
                .iter()
                .filter(|a| a.kind == AttachmentKind::Image)
                .map(|a| a.bytes)
                .sum();
            if agent == AgentKind::Codex && found.iter().any(|a| a.kind != AttachmentKind::Image) {
                // Codex is handed pictures only (`files` is off for it):
                // other files are refused before anything is queued.
                return Err(AttachmentError::BadRequest(
                    "a Codex session takes pictures only, not other files".to_owned(),
                )
                .into());
            }
            let limit = self
                .attachment_store()?
                .limits()
                .max_image_bytes_per_message;
            if pictures > limit {
                return Err(AttachmentError::TooLarge(format!(
                    "the pictures of one message may have at most {limit} bytes together, these have {pictures}"
                ))
                .into());
            }
            found
        };
        let text = text.to_owned();
        self.shared
            .request(id, |reply| Command::Send {
                text,
                delivery,
                attachments,
                admission,
                reply,
            })
            .await?
    }

    /// The attachment store, when attachments are enabled.
    ///
    /// # Errors
    /// [`Error::Attachment`] when [`ManagerConfig::attachments_dir`] is not set.
    pub fn attachment_store(&self) -> Result<Arc<AttachmentStore>> {
        self.shared.attachments.clone().ok_or_else(|| {
            AttachmentError::BadRequest("attachments are not enabled".to_owned()).into()
        })
    }

    /// The cache of feed pictures decoded into files, when it is on
    /// ([`ManagerConfig::feed_images_dir`]).
    pub fn feed_images(&self) -> Option<Arc<FeedImageCache>> {
        self.shared.feed_images.clone()
    }

    /// Resumes automatic delivery of a paused queue.
    ///
    /// # Errors
    /// As [`send`](Self::send).
    pub async fn resume_queue(&self, id: &SessionId) -> Result<()> {
        self.shared
            .request(id, |reply| Command::ResumeQueue { reply })
            .await?
    }

    /// Stops the running turn and pauses the queue: the message being answered
    /// ends `Done` (its turn outcome `Interrupted`), the rest stays queued.
    /// Also cancels a wait for a process slot. Returns whether anything was
    /// interrupted or cancelled.
    ///
    /// The interrupt is aimed at the messages that are being sent when this
    /// is called. If their turn ends before the interrupt reaches the session,
    /// it is dropped (and `false` returned) rather than stopping the message
    /// that comes next.
    ///
    /// # Errors
    /// As [`send`](Self::send).
    pub async fn interrupt(&self, id: &SessionId) -> Result<bool> {
        self.interrupt_with(id, false).await
    }

    /// [`interrupt`](Self::interrupt), with the queue going on after the
    /// stop when `resume_queue` is set instead of pausing. Whether the stop
    /// took is announced as [`ManagerEvent::InterruptChanged`].
    ///
    /// # Errors
    /// As [`send`](Self::send).
    pub async fn interrupt_with(&self, id: &SessionId, resume_queue: bool) -> Result<bool> {
        let mark = self.turn_mark(id);
        self.interrupt_at(id, mark, resume_queue).await
    }

    /// Tells the manager how to learn who could answer a request. With only
    /// clients connected that cannot see requests, a new request is refused
    /// at once (the agent reads why) instead of holding the turn forever.
    pub fn set_answer_route(&self, route: AnswerRouteFn) {
        *self
            .shared
            .answer_route
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(route);
    }

    /// Sets the check every request of an agent passes before it is shown
    /// ([`RequestGate`](crate::RequestGate)). Set it before the first session starts:
    /// a request opened earlier was not checked.
    pub fn set_request_gate(&self, gate: Arc<dyn crate::gate::RequestGate>) {
        *self
            .shared
            .request_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(gate);
    }

    /// Sets what every agent process starts with so its commands are checked before they
    /// run ([`LaunchGuard`](crate::LaunchGuard)), and which permission modes a session may
    /// be set to. Set it before the first session starts.
    pub fn set_launch_guard(&self, guard: Arc<dyn crate::gate::LaunchGuard>) {
        *self
            .shared
            .launch_guard
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(guard);
    }

    /// Sets what plans every process of a session on a custom provider
    /// ([`ProviderPlanner`](crate::ProviderPlanner)). Without one such a session fails
    /// to start; it never starts on the agent's own sign-in.
    pub fn set_provider_planner(&self, planner: Arc<dyn crate::gate::ProviderPlanner>) {
        *self
            .shared
            .provider_planner
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(planner);
    }

    /// Moves a session without a process to `provider` (`None`: the built-in provider of
    /// its agent) with `model` and `effort` as given (`None`: the agent's default). The
    /// caller checks that the provider runs the session's agent, that the model is one of
    /// it, and that the user agreed. Returns the row as stored.
    ///
    /// # Errors
    /// [`Error::Live`] while the session has a process (or waits for one);
    /// [`Error::BadRequest`] when an existing Codex thread belongs to another home;
    /// or a store error, including an unknown id.
    pub async fn set_provider(
        &self,
        id: &SessionId,
        provider: Option<navak_core::provider::ProviderId>,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<Session> {
        self.shared
            .request(id, |reply| Command::SetProvider {
                provider,
                model,
                effort,
                reply,
            })
            .await?
    }

    /// Identities of outstanding requests, newest first. A background notification
    /// can check session visibility without copying prompts, tool names or arguments.
    pub fn waiting_request_ids(&self) -> Vec<(SessionId, RequestId)> {
        let mut keys: Vec<_> = self
            .shared
            .open_requests()
            .values()
            .map(|r| (r.seq, r.pending.session_id.clone(), r.pending.id.clone()))
            .collect();
        keys.sort_unstable_by_key(|(seq, _, _)| std::cmp::Reverse(*seq));
        keys.into_iter()
            .map(|(_, session, request)| (session, request))
            .collect()
    }

    /// Metadata from the permission DTOs, without cloning inputs or agent-provided labels.
    /// The manager bounds the live registry at admission, including under concurrent opens.
    pub fn phone_permissions(&self) -> Vec<(u64, SessionId, i64)> {
        self.shared
            .open_requests()
            .values()
            .filter(|r| r.pending.kind == navak_core::request::RequestKind::Permission)
            .map(|r| (r.seq, r.pending.session_id.clone(), r.pending.opened_at))
            .collect()
    }

    /// Resolve only an ordinary, deniable request. Its public ID is generated by the manager.
    pub fn phone_permission(&self, sequence: u64) -> Option<navak_store::PhoneCard> {
        let open = self.shared.open_requests();
        let request = &open.values().find(|r| r.seq == sequence)?.pending;
        (request.kind == navak_core::request::RequestKind::Permission
            && request
                .allowed_decisions
                .contains(&navak_core::request::RequestDecision::Deny))
        .then(|| {
            navak_store::PhoneCard::Permission(
                request.session_id.clone(),
                request.id.0.clone(),
                request.tool_name.clone(),
            )
        })
    }

    /// The original, immutable arguments of a permission offering a one-time grant.
    pub fn phone_approval_input(&self, id: &RequestId) -> Option<(AgentKind, Arc<Value>)> {
        let open = self.shared.open_requests();
        let held = open.get(id)?;
        (held.pending.kind == navak_core::request::RequestKind::Permission
            && held
                .pending
                .allowed_decisions
                .contains(&navak_core::request::RequestDecision::AllowOnce))
        .then(|| (held.agent, held.input.clone()))
    }

    /// Submit a fixed denial to the actor which owns this exact request.
    pub async fn deny_phone_request(&self, proof: navak_store::PhoneReject) -> Result<()> {
        self.decide_phone_request(proof, navak_store::PhoneDecision::Deny)
            .await
    }

    /// Submit a fixed decision through the actor holding the reviewed request.
    pub async fn decide_phone_request(
        &self,
        proof: navak_store::PhoneReject,
        decision: navak_store::PhoneDecision,
    ) -> Result<()> {
        use navak_core::request::RequestDecision;
        let answer = RequestAnswer::new(match decision {
            navak_store::PhoneDecision::Deny => RequestDecision::Deny,
            navak_store::PhoneDecision::AllowOnce { .. } => RequestDecision::AllowOnce,
            navak_store::PhoneDecision::ApproveOutgoing { .. } => {
                return Err(navak_store::Error::PhoneTargetChanged.into());
            }
        });
        let navak_store::PhoneCard::Permission(session, id, _) = &proof.card else {
            return Err(navak_store::Error::PhoneTargetChanged.into());
        };
        let session = session.clone();
        let id = RequestId(id.clone());
        self.shared
            .request(&session, |reply| Command::Answer {
                id,
                answer,
                phone: Some(Box::new((proof, decision))),
                reply,
            })
            .await?
    }

    /// Whether this exact session still has the given request outstanding.
    pub fn request_is_pending(&self, session: &SessionId, id: &RequestId) -> bool {
        self.shared
            .open_requests()
            .get(id)
            .is_some_and(|r| &r.pending.session_id == session)
    }

    /// Requests of agents waiting for the user, oldest first; only those of
    /// `session` when given.
    pub fn requests(&self, session: Option<&SessionId>) -> Vec<PendingRequest> {
        let mut list: Vec<(u64, PendingRequest)> = self
            .shared
            .open_requests()
            .values()
            .filter(|r| session.is_none_or(|s| &r.pending.session_id == s))
            .map(|r| (r.seq, r.pending.clone()))
            .collect();
        list.sort_by_key(|(seq, _)| *seq);
        list.into_iter().map(|(_, request)| request).collect()
    }

    /// The whole tool input of request `id`, as the agent sent it, and its
    /// size in bytes of JSON (as announced), for a client that could not be
    /// shown it in the announcement. Shared with
    /// the session's actor, not copied: it lives only while the request
    /// waits, and closing the request lets it go.
    ///
    /// # Errors
    /// [`Error::RequestNotOpen`] when the request is not waiting (answered,
    /// withdrawn, closed with its turn or process, or never existed);
    /// [`Error::RequestInputTooLarge`] when the input is larger than
    /// [`MAX_REQUEST_FULL_INPUT_BYTES`].
    pub fn request_input(&self, id: &RequestId) -> Result<(Arc<Value>, u64)> {
        let open = self.shared.open_requests();
        let held = open
            .get(id)
            .ok_or_else(|| Error::RequestNotOpen(id.clone()))?;
        let bytes = held.pending.input_bytes;
        if bytes > MAX_REQUEST_FULL_INPUT_BYTES as u64 {
            return Err(Error::RequestInputTooLarge {
                id: id.clone(),
                bytes,
                max: MAX_REQUEST_FULL_INPUT_BYTES as u64,
            });
        }
        Ok((Arc::clone(&held.input), bytes))
    }

    /// A waiting request as announced, with its whole input; `None` when it is not
    /// waiting.
    pub fn open_request(&self, id: &RequestId) -> Option<(PendingRequest, Arc<Value>)> {
        self.shared
            .open_requests()
            .get(id)
            .map(|held| (held.pending.clone(), Arc::clone(&held.input)))
    }

    /// Answers a request of an agent. Exactly one answer counts: whoever comes
    /// second, or after the request closed, gets [`Error::RequestNotOpen`].
    ///
    /// # Errors
    /// [`Error::RequestNotOpen`]; [`Error::BadRequest`] for an answer that
    /// does not fit the request (it stays open); [`Error::AgentWrite`] when the
    /// answer could not be written; as [`send`](Self::send).
    pub async fn answer_request(&self, id: &RequestId, answer: RequestAnswer) -> Result<()> {
        if let Some(result) = self.answer_browser_snapshot(id, &answer).await {
            return result;
        }
        let session = self
            .shared
            .open_requests()
            .get(id)
            .map(|r| r.pending.session_id.clone())
            .ok_or_else(|| Error::RequestNotOpen(id.clone()))?;
        let id = id.clone();
        self.shared
            .request(&session, |reply| Command::Answer {
                id,
                answer,
                phone: None,
                reply,
            })
            .await?
    }

    /// The turn a stop asked for now is aimed at.
    pub(crate) fn turn_mark(&self, id: &SessionId) -> TurnMark {
        let Some(entry) = self.shared.registry().get(id).cloned() else {
            return TurnMark::default();
        };
        // `running` first: it is published after `turn`.
        let running = entry.status.running.load(Ordering::Acquire);
        TurnMark {
            turn: entry.status.turn.load(Ordering::Acquire),
            running,
        }
    }

    /// [`interrupt`](Self::interrupt) aimed at the turn `mark` names.
    pub(crate) async fn interrupt_at(
        &self,
        id: &SessionId,
        mark: TurnMark,
        resume_queue: bool,
    ) -> Result<bool> {
        self.shared
            .request(id, |reply| Command::Interrupt {
                mark,
                resume_queue,
                reply,
            })
            .await?
    }

    /// Makes a waiting message go into the running turn now (or first, when
    /// no turn runs), in one step: there is no moment when it is neither
    /// queued nor sent.
    ///
    /// # Errors
    /// [`navak_store::Error::NotQueued`] when it was taken or cancelled
    /// first, [`Error::BadRequest`] for a slash command, and as
    /// [`edit_queued`](Self::edit_queued).
    pub async fn steer_queued(&self, item: QueueItemId) -> Result<QueueItem> {
        if self.shared.is_draining() {
            return Err(Error::ShuttingDown);
        }
        let session = self
            .shared
            .store
            .call(move |db| db.queue_item(item))
            .await?
            .session_id;
        self.shared
            .request(&session, |reply| Command::Steer { item, reply })
            .await?
    }

    /// Changes the model, effort, permission mode or MCP profile of a
    /// session. A live process takes what it can at once; everything is
    /// stored, so the next process starts with it. The row is announced as
    /// [`ManagerEvent::SessionUpdated`].
    ///
    /// # Errors
    /// [`Error::BadRequest`] for an unknown permission mode or effort level,
    /// and as [`send`](Self::send).
    pub async fn configure(
        &self,
        id: &SessionId,
        settings: SessionSettings,
    ) -> Result<(Session, SettingsApplied)> {
        // The row comes from the actor as this change stored it, not read
        // again here, where a later change may already have replaced it.
        self.shared
            .request(id, |reply| Command::Configure { settings, reply })
            .await?
    }

    /// Replaces the text of a message that still waits in its queue.
    ///
    /// # Errors
    /// [`navak_store::Error::NotQueued`] once the message was sent or
    /// cancelled, [`navak_store::Error::QueueItemNotFound`] for an unknown id,
    /// and as [`send`](Self::send).
    pub async fn edit_queued(&self, item: QueueItemId, text: &str) -> Result<QueueItem> {
        self.queue_op(QueueOp::Edit(item, text.to_owned())).await
    }

    /// Moves a waiting message to `position` among the waiting ones (clamped).
    ///
    /// # Errors
    /// As [`edit_queued`](Self::edit_queued).
    pub async fn move_queued(&self, item: QueueItemId, position: i64) -> Result<QueueItem> {
        self.queue_op(QueueOp::Move(item, position)).await
    }

    /// Withdraws a message that still waits.
    ///
    /// # Errors
    /// As [`edit_queued`](Self::edit_queued).
    pub async fn cancel_queued(&self, item: QueueItemId) -> Result<QueueItem> {
        self.queue_op(QueueOp::Cancel(item)).await
    }

    /// Routes a queue change through the actor of the item's session, which
    /// orders it against delivery: a message cannot be cancelled or edited
    /// between being picked as the next one and being marked as sent.
    async fn queue_op(&self, op: QueueOp) -> Result<QueueItem> {
        let id = match &op {
            QueueOp::Edit(id, _) | QueueOp::Move(id, _) | QueueOp::Cancel(id) => *id,
        };
        let session = self
            .shared
            .store
            .call(move |db| db.queue_item(id))
            .await?
            .session_id;
        self.shared
            .request(&session, |reply| Command::Queue { op, reply })
            .await?
    }

    /// Puts the session to sleep now: its process exits gracefully (killed
    /// after the configured grace). Returns once the process is gone.
    ///
    /// # Errors
    /// [`Error::Busy`] while a turn runs or the process is starting, and as
    /// [`send`](Self::send).
    pub async fn sleep(&self, id: &SessionId) -> Result<()> {
        self.shared
            .request(id, |reply| Command::Sleep { reply })
            .await?
    }

    /// The MCP servers given to the session's live process changed in a way it cannot take
    /// while it runs (a server it was never told about): the process is replaced before its
    /// next turn, as for a stricter permission mode. A running turn is not interrupted, the
    /// queue and the conversation stay; the next message starts a new process, which resumes
    /// the conversation with the session's servers as they are then. Returns whether there
    /// was a process to replace (an asleep session gets the servers when it wakes anyway).
    ///
    /// # Errors
    /// As [`send`](Self::send), including an unknown id.
    pub async fn replace_for_mcp(&self, id: &SessionId) -> Result<bool> {
        self.shared
            .request(id, |reply| Command::ReplaceForMcp { reply })
            .await?
    }

    /// Kills the session's process tree now, without the graceful exit of
    /// [`sleep`](Self::sleep): what the running turn was answering ends
    /// interrupted, open requests close, the queue pauses, and the session
    /// ends asleep with the kill as its `last_error`. The next message starts
    /// it again; history and queue stay. Returns once the processes are gone.
    ///
    /// # Errors
    /// As [`send`](Self::send), including an unknown id.
    pub async fn kill(&self, id: &SessionId) -> Result<KillOutcome> {
        self.shared
            .request(id, |reply| Command::Kill { reply })
            .await?
    }

    /// One session as stored.
    ///
    /// # Errors
    /// A store error, including an unknown id.
    pub async fn session(&self, id: &SessionId) -> Result<Session> {
        let id = id.clone();
        Ok(self.shared.store.call(move |db| db.session(&id)).await?)
    }

    /// A page of a Codex session's feed, read through Codex: from the
    /// session's live process, or, while it sleeps, from a short-lived one
    /// that ends with the read. `Ok(None)` while the session has no thread
    /// yet. `cursor` is the `next_cursor` of the newer page.
    ///
    /// # Errors
    /// [`Error::BadRequest`] for a session of another agent,
    /// [`Error::AgentHistory`] when Codex could not be asked, or a store error.
    pub async fn codex_history_page(
        &self,
        id: &SessionId,
        cursor: Option<String>,
        limit: usize,
    ) -> Result<Option<navak_agents::codex::history::Page>> {
        let session = self.session(id).await?;
        if session.agent != AgentKind::Codex {
            return Err(Error::BadRequest(format!(
                "session {id} is not a Codex session"
            )));
        }
        let Some(thread_id) = session.agent_session_id.clone() else {
            return Ok(None);
        };
        let query = navak_agents::codex::history::PageQuery {
            thread_id,
            cursor,
            limit,
        };
        self.codex_history()
            .codex_page(self.live_control(id), &session, query)
            .await
            .map(Some)
            .map_err(Error::AgentHistory)
    }

    /// A page of the session's feed from its agent's own history, through
    /// that agent's [`AgentHistory`]: Claude Code's transcript file, or
    /// Codex asked through a process. `Ok(None)` while the session has no
    /// history yet. `cursor` is the `before` of the newer page.
    ///
    /// # Errors
    /// [`Error::Transcript`] when the page cannot be read, or a store error.
    pub async fn history_page(
        &self,
        id: &SessionId,
        cursor: Option<String>,
        limit: usize,
    ) -> Result<Option<HistoryPage>> {
        let session = self.session(id).await?;
        let reader = self.history_of(session.agent);
        let request = HistoryRequest {
            session,
            cursor,
            limit,
            live: self.live_control(id),
        };
        reader.page(request).await.map_err(Error::Transcript)
    }

    /// The reader of `agent`'s history.
    pub fn history_of(&self, agent: AgentKind) -> Arc<dyn AgentHistory> {
        match agent {
            AgentKind::Claude => {
                Arc::new(ClaudeHistory::new(self.shared.config.history_dir.clone()))
            }
            AgentKind::Codex => Arc::new(self.codex_history()),
            // An ACP agent's history is not read back yet: the feed shows what
            // the engine recorded of its turns.
            AgentKind::Other(_) => Arc::new(crate::agent_history::NoHistory),
        }
    }

    /// The live process of a session, when it has one.
    fn live_control(&self, id: &SessionId) -> Option<Arc<dyn crate::agent::ProcessControl>> {
        self.shared
            .registry()
            .get(id)
            .and_then(|entry| entry.status.control())
            .map(|(_, control)| control)
    }

    fn codex_history(&self) -> CodexHistory {
        CodexHistory::new(Arc::clone(&self.shared.spawner))
            .with_paths(self.shared.config.provider_paths.clone())
    }

    /// Sessions matching `filter`, most recently active first.
    ///
    /// # Errors
    /// A store error.
    pub async fn sessions(&self, filter: SessionFilter) -> Result<Vec<Session>> {
        Ok(self
            .shared
            .store
            .call(move |db| db.sessions(&filter))
            .await?)
    }

    /// The session's open items (sending, then waiting), without reading
    /// its history.
    ///
    /// # Errors
    /// A store error.
    pub async fn open_queue(&self, id: &SessionId) -> Result<Vec<QueueItem>> {
        let id = id.clone();
        Ok(self.shared.store.call(move |db| db.open_queue(&id)).await?)
    }

    /// The session's queue with only as much recent history as one reply
    /// carries (`queue.list` without a filter).
    ///
    /// # Errors
    /// A store error.
    pub async fn recent_queue(&self, id: &SessionId) -> Result<navak_store::QueuePage> {
        let id = id.clone();
        Ok(self
            .shared
            .store
            .call(move |db| db.recent_queue(&id, navak_store::QueueListLimits::default()))
            .await?)
    }

    /// The session's queue, history first.
    ///
    /// # Errors
    /// A store error.
    pub async fn queue(&self, id: &SessionId) -> Result<Vec<QueueItem>> {
        let id = id.clone();
        Ok(self.shared.store.call(move |db| db.queue(&id)).await?)
    }

    /// Gives every limits update an agent reports to `sink`. Called on the session's
    /// own task, before the next message could go: a sink that decides to hold the
    /// queue calls [`hold_for_limits`](Self::hold_for_limits) right there, and must not
    /// wait for anything.
    pub fn set_limits_sink(&self, sink: LimitsSink) {
        *self
            .shared
            .limits_sink
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    /// Holds (or stops holding) the queued messages of every session of `agent`
    /// because of its subscription limits. A running turn goes on; no new message is written while held. Independent
    /// of the per-session pause: lifting the hold does not resume a queue a person or
    /// a failure paused, and `resume_queue` does not lift the hold. Returns whether the
    /// hold changed; the sessions learn of it from
    /// [`announce_limit_hold`](Self::announce_limit_hold).
    pub fn hold_for_limits(&self, agent: AgentKind, held: bool) -> bool {
        self.hold_for_limits_until(agent, held, None)
    }

    /// [`hold_for_limits`](Self::hold_for_limits) with when the hold ends by itself
    /// (`resume_at`, Unix ms; ignored when not held), which the sessions announce with
    /// their runtime. Returns whether the hold or its end time changed.
    pub fn hold_for_limits_until(
        &self,
        agent: AgentKind,
        held: bool,
        resume_at: Option<Timestamp>,
    ) -> bool {
        let mut holds = self
            .shared
            .limit_holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if held {
            holds.insert(agent, resume_at) != Some(resume_at)
        } else {
            holds.remove(&agent).is_some()
        }
    }

    /// Whether queued messages of `agent` are held for its limits.
    pub fn is_limit_held(&self, agent: AgentKind) -> bool {
        self.shared.is_limit_held(agent)
    }

    /// When the limit hold of `agent` ends by itself; `None` without a hold or when
    /// only fresh data can end it.
    pub fn limit_resume_at(&self, agent: AgentKind) -> Option<Timestamp> {
        self.shared.limit_resume_at(agent)
    }

    /// Tells the sessions of `agent` that its hold changed: each announces its
    /// runtime again, and once the hold is lifted, every session of the agent with
    /// queued messages moves its queue on (unless its own pause holds it). Returns the
    /// sessions told; a session with nothing going on is not among them.
    ///
    /// # Errors
    /// A store error while listing the sessions with queued messages.
    pub async fn announce_limit_hold(&self, agent: AgentKind) -> Result<Vec<SessionId>> {
        let mut ids: Vec<SessionId> = self.shared.registry().keys().cloned().collect();
        if !self.shared.is_limit_held(agent) {
            let queued = self
                .shared
                .store
                .call(|db| db.sessions_with_queued())
                .await?;
            for session in queued {
                if session.agent == agent && !ids.contains(&session.id) {
                    ids.push(session.id);
                }
            }
        }
        let mut told = Vec::with_capacity(ids.len());
        for id in ids {
            let result = self
                .shared
                .request(&id, |reply| Command::LimitHold { agent, reply })
                .await;
            match result {
                Ok(_) => told.push(id),
                Err(Error::Deleted(_)) => {}
                Err(Error::ShuttingDown) => return Ok(told),
                Err(err) => {
                    tracing::warn!(session = %id, %err, "a session did not hear of the limit hold")
                }
            }
        }
        Ok(told)
    }

    /// Paused flag, slot wait and pid of a session; all false/`None` for a
    /// session with nothing going on.
    pub fn runtime(&self, id: &SessionId) -> RuntimeStatus {
        let paused = self.shared.is_paused(id);
        let Some(entry) = self.shared.registry().get(id).cloned() else {
            return RuntimeStatus {
                paused,
                ..RuntimeStatus::default()
            };
        };
        let pid = entry.status.pid.load(Ordering::Acquire);
        RuntimeStatus {
            paused,
            waiting_for_slot: entry.status.waiting.load(Ordering::Acquire),
            pid: (pid != 0).then_some(pid),
            outbox_unguarded: pid != 0 && entry.status.unguarded.load(Ordering::Acquire),
        }
    }

    /// Sessions that have an agent process now.
    pub fn live_session_ids(&self) -> Vec<SessionId> {
        self.shared
            .registry()
            .iter()
            .filter(|(_, entry)| entry.status.pid.load(Ordering::Acquire) != 0)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// What the live process of a session runs with; `None` when it has no
    /// process (or Navak does not know the session).
    pub fn live_settings(&self, id: &SessionId) -> Option<LiveSettings> {
        let entry = self.shared.registry().get(id).cloned()?;
        entry.status.live()
    }

    /// How long a session's process gets to exit on [`shutdown`](Self::shutdown).
    pub fn shutdown_grace(&self) -> std::time::Duration {
        self.shared.config.shutdown_grace
    }

    /// Holds back every turn that has not started: no message is written to
    /// an agent and no session wakes, while running turns go on. Sends and
    /// steering are refused with [`Error::ShuttingDown`]; what was queued
    /// stays in the store. For a shutdown that lets running turns finish
    /// first (see [`wait_for_turns`](Self::wait_for_turns)); there is no way
    /// back.
    pub fn begin_drain(&self) {
        // Sequentially consistent with an actor's busy flag: see `Actor::deliver`.
        self.shared.draining.store(true, Ordering::SeqCst);
    }

    /// Sessions whose agent has a message of ours or a turn going.
    pub fn busy_sessions(&self) -> Vec<SessionId> {
        let mut busy: Vec<SessionId> = self
            .shared
            .registry()
            .iter()
            .filter(|(_, entry)| entry.status.busy.load(Ordering::SeqCst))
            .map(|(id, _)| id.clone())
            .collect();
        busy.sort_by(|a, b| a.0.cmp(&b.0));
        busy
    }

    /// Waits until no session is busy, or until `deadline`. Returns the
    /// sessions still busy then (empty when every turn ended).
    pub async fn wait_for_turns(&self, deadline: tokio::time::Instant) -> Vec<SessionId> {
        loop {
            // Registered before the check, so a turn that ends in between
            // still wakes this wait.
            let settled = self.shared.settled.notified();
            tokio::pin!(settled);
            settled.as_mut().enable();
            let busy = self.busy_sessions();
            if busy.is_empty() {
                return busy;
            }
            tokio::select! {
                () = settled => {}
                () = tokio::time::sleep_until(deadline) => return self.busy_sessions(),
            }
        }
    }

    /// Stops the next actor that reads a queued message right after the read
    /// (for tests).
    #[cfg(test)]
    pub(crate) fn hold_after_queue_read(&self, hold: QueueReadHold) {
        *self
            .shared
            .queue_read_hold
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hold);
    }

    /// How many actors are registered (for tests).
    #[cfg(test)]
    pub(crate) fn registered(&self) -> usize {
        self.shared.registry().len()
    }

    /// Registers a channel nobody reads for `id`, as an actor that ended
    /// without cleaning up would leave it (for tests).
    #[cfg(test)]
    pub(crate) fn plant_dead_actor(&self, id: &SessionId) {
        let (entry, rx) = new_entry();
        drop(rx);
        self.shared.registry().insert(id.clone(), entry);
    }

    /// The process-slot scheduler, so a test can queue for a slot at an
    /// exact moment instead of through an actor (for tests).
    #[cfg(test)]
    pub(crate) fn slots(&self) -> &Arc<Slots> {
        &self.shared.slots
    }

    /// The process tree and memory of every session that has a process, from
    /// one snapshot of the system's process list.
    ///
    /// # Errors
    /// [`Error::Processes`] when the process list cannot be read.
    #[cfg(windows)]
    pub async fn resources(&self) -> Result<Vec<SessionResources>> {
        let roots = self.session_roots();
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        // Tens of milliseconds of system calls: kept off the async workers.
        let snapshot = tokio::task::spawn_blocking(navak_win::process::snapshot)
            .await?
            .map_err(Error::Processes)?;
        Ok(roots.resources_in(&snapshot))
    }

    /// Every session that has a process, read now: take the process list
    /// after this, then [`SessionRoots::resources_in`].
    ///
    /// Reads only what the actors publish (pid and job, together), so it
    /// never waits for an actor: a session busy with a long write does not
    /// hold the snapshot up, and the snapshot does not hold the session up.
    pub fn session_roots(&self) -> SessionRoots {
        let roots = self
            .shared
            .registry()
            .iter()
            .filter_map(|(id, entry)| {
                entry
                    .status
                    .control()
                    .map(|(pid, control)| (id.clone(), pid, control))
            })
            .collect();
        SessionRoots {
            roots,
            read_at: std::time::SystemTime::now(),
        }
    }

    /// Every session whose live process loads MCP servers of its own beside
    /// Navak's (Codex, from its configuration), with their number, by
    /// session id. Sessions whose number is not known yet are left out.
    /// Reads what the actors publish; waits for none of them.
    pub fn unmanaged_mcp_servers(&self) -> Vec<(SessionId, u32)> {
        let mut found: Vec<(SessionId, u32)> = self
            .shared
            .registry()
            .iter()
            .filter_map(|(id, entry)| {
                let (_, control) = entry.status.control()?;
                control
                    .unmanaged_mcp_servers()
                    .map(|count| (id.clone(), count))
            })
            .collect();
        found.sort_by(|a, b| a.0.0.cmp(&b.0.0));
        found
    }

    /// Indexes new and changed transcripts of Claude Code's history. Cheap
    /// when little changed: unchanged files are not opened. The scan runs on
    /// a blocking thread; concurrent calls run one after another.
    ///
    /// # Errors
    /// [`Error::NoHistoryDir`], [`Error::History`] or a store error.
    pub async fn rescan_history(&self) -> Result<RescanStats> {
        let dir = match &self.shared.config.history_dir {
            Some(dir) => dir.clone(),
            None => {
                navak_agents::claude::history::default_projects_dir().ok_or(Error::NoHistoryDir)?
            }
        };
        let _one_at_a_time = self.shared.rescan.lock().await;
        let stats = history::rescan(&self.shared.store, &dir).await?;
        history::rehome_worktrees(&self.shared.store, &self.shared.folders).await?;
        Ok(stats)
    }

    /// Every project with sessions, as the list shows it: the newest
    /// activity first, noise marked [`Project::hidden`], names two visible
    /// projects share told apart by their parent folder. Folders are looked
    /// at on a blocking thread, each once until the next rescan.
    ///
    /// # Errors
    /// A store error.
    pub async fn projects(&self) -> Result<Vec<Project>> {
        let rows = self
            .shared
            .store
            .call(|db| db.projects_with_activity())
            .await?;
        let folders = Arc::clone(&self.shared.folders);
        let projects = tokio::task::spawn_blocking(move || {
            let mut cache = folders.lock().unwrap_or_else(PoisonError::into_inner);
            crate::folders::present(rows, &mut cache)
        })
        .await?;
        Ok(projects)
    }

    /// Pins or unpins a session. Returns the row as stored.
    ///
    /// # Errors
    /// A store error, including an unknown id.
    pub async fn set_pinned(&self, id: &SessionId, pinned: bool) -> Result<Session> {
        self.update_row(id, move |db, id| db.set_session_pinned(id, pinned))
            .await
    }

    /// Gives the session the user's own title, or with `None` (or a blank
    /// title) returns it to the automatic one. Returns the row as stored.
    ///
    /// # Errors
    /// A store error, including an unknown id.
    pub async fn rename(&self, id: &SessionId, title: Option<String>) -> Result<Session> {
        let title = title
            .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|t| !t.is_empty());
        self.update_row(id, move |db, id| db.set_custom_title(id, title.as_deref()))
            .await
    }

    /// The user has seen the session's last turn. Returns the row as stored.
    ///
    /// # Errors
    /// A store error, including an unknown id.
    pub async fn mark_read(&self, id: &SessionId) -> Result<Session> {
        self.update_row(id, |db, id| db.mark_session_read(id)).await
    }

    /// Moves a session to the archive. An idle session is put to sleep first:
    /// its process has nothing left to do. A session that is starting,
    /// running a turn or has messages waiting is refused with
    /// [`navak_store::Error::SessionBusy`] instead of being stopped behind
    /// the user's back. Returns the row as stored.
    ///
    /// # Errors
    /// [`navak_store::Error::SessionBusy`] (inside [`Error::Store`]),
    /// [`Error::Busy`] when a turn starts while the idle process stops, or a
    /// store error.
    pub async fn archive(&self, id: &SessionId) -> Result<Session> {
        let session = self.session(id).await?;
        if session.archived {
            return Ok(session);
        }
        if session.state == SessionState::Idle
            && session.queued == 0
            && !self.runtime(id).waiting_for_slot
        {
            self.sleep(id).await?;
        }
        // The store re-checks state and queue in the same write, so a message
        // that arrived meanwhile wins over the archive.
        self.update_row(id, |db, id| db.archive_session(id)).await
    }

    /// Takes a session out of the archive. Returns the row as stored.
    ///
    /// # Errors
    /// A store error, including an unknown id.
    pub async fn unarchive(&self, id: &SessionId) -> Result<Session> {
        self.update_row(id, |db, id| db.unarchive_session(id)).await
    }

    /// Runs `change` on the row, reads it back, and announces it when
    /// `change` reports that something changed.
    async fn update_row<F>(&self, id: &SessionId, change: F) -> Result<Session>
    where
        F: FnOnce(&mut Db, &SessionId) -> navak_store::Result<bool> + Send + 'static,
    {
        let id = id.clone();
        let (changed, session) = self
            .shared
            .store
            .call(move |db| {
                let changed = change(db, &id)?;
                Ok((changed, db.session(&id)?))
            })
            .await?;
        if changed {
            self.shared
                .emit(ManagerEvent::SessionUpdated(session.clone()));
        }
        Ok(session)
    }

    /// Stops accepting work and puts every live session to sleep: each process
    /// gets the shutdown grace to exit, then is killed. Messages that were being
    /// answered end `Interrupted`. Returns when every session has stopped, or
    /// after the grace plus a margin, saying which sessions had not stopped
    /// by then. A second call returns at once with an empty report.
    pub async fn shutdown(&self) -> ShutdownReport {
        // The deadline comes first and bounds every step, including handing
        // the command to an actor whose inbox is full.
        let deadline =
            tokio::time::Instant::now() + self.shared.config.shutdown_grace + SHUTDOWN_MARGIN;
        if self.shared.closed.swap(true, Ordering::AcqRel) {
            return ShutdownReport::default();
        }
        self.shared.slots.close();
        let actors: Vec<(SessionId, ActorEntry)> = self
            .shared
            .registry()
            .iter()
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect();
        let mut waiting: HashSet<SessionId> = actors.iter().map(|(id, _)| id.clone()).collect();
        let mut stopping = tokio::task::JoinSet::new();
        for (id, entry) in actors {
            stopping.spawn(async move {
                let (reply, ended) = oneshot::channel();
                if entry.tx.send(Command::Shutdown { reply }).await.is_ok() {
                    // A dropped reply means the actor ended, which is what we wait for.
                    let _ = ended.await;
                }
                id
            });
        }
        let all = async {
            while let Some(joined) = stopping.join_next().await {
                if let Ok(id) = joined {
                    waiting.remove(&id);
                }
            }
        };
        if tokio::time::timeout_at(deadline, all).await.is_err() {
            tracing::warn!("session shutdown did not finish in time");
        }
        // Dropping the set aborts whatever still waits; the actors themselves
        // keep stopping their processes, which their job objects bound.
        let mut not_stopped: Vec<SessionId> = waiting.into_iter().collect();
        not_stopped.sort_by(|a, b| a.0.cmp(&b.0));
        ShutdownReport { not_stopped }
    }
}

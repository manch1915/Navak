//! Fan-out of engine events to connected clients.
//!
//! The engine calls [`EventBus::publish`] from anywhere, sync or async. Publishing
//! never waits: each connection has a bounded outgoing queue, and a connection
//! whose queue is full is disconnected rather than allowed to slow the engine or
//! other clients down. A client that lost events cannot know what it missed, so
//! dropping it and letting it reconnect and re-read state is the honest option.
//!
//! Since protocol 1.5 the bus also numbers every `session.event` per session
//! and keeps the newest ones (at most [`REPLAY_MAX_EVENTS`] and
//! [`REPLAY_MAX_BYTES`] per session, while the session has a process), so a
//! client that reconnects gets exactly what it missed with
//! [`ConnectionContext::begin_resume`](crate::ConnectionContext::begin_resume).
//! Numbering, buffering, queueing and subscribing all happen under one lock:
//! an event is either replayed to a resuming connection or delivered live,
//! never both and never neither.
//!
//! Continuity is decided in one place, the numbering itself. Whatever the
//! engine loses on the way to a client (the session manager's broadcast
//! outran the bridge, an event could not be encoded) consumes a number and
//! moves the stream's loss mark: a resume from before the mark is a `gap`,
//! and a live subscriber sees the skipped number.

use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(any(windows, test))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use navak_core::model::{SessionId, Timestamp};
#[cfg(windows)]
use tokio::sync::watch;
use tokio::sync::{Notify, mpsc};

use crate::framing::{
    ByteCutter, DEFAULT_MAX_FRAME_BYTES, TextCutter, encode_frame, encode_frame_fitting_with,
};
use crate::protocol::event::Event;
use crate::protocol::feed::{Resumed, StreamPosition};

/// One encoded line, shared between every connection it is queued on.
pub(crate) type Line = Arc<[u8]>;

/// Most events of one session kept for catch-up.
///
/// A turn of the recordings streams 20 to 60 events per answer; with tool
/// calls a long turn reaches a few thousand. Keeping one long turn lets a
/// window that lost its connection mid-turn continue without re-reading.
pub const REPLAY_MAX_EVENTS: usize = 4096;
/// Most bytes of encoded events of one session kept for catch-up. Deltas are
/// 150 to 300 bytes, tool results at most 16 KiB plus their envelope, so
/// this holds about one long turn. With the default four live sessions the
/// buffers stay under 4 MiB, and they are emptied when a session goes to sleep.
pub const REPLAY_MAX_BYTES: usize = 1024 * 1024;

/// Identifier of a client connection, unique within one [`EventBus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnectionId(pub u64);

impl std::fmt::Display for ConnectionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// What became of an event offered with [`EventBus::offer_to`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offered {
    /// Queued for the connection.
    Sent,
    /// Not queued: the connection is behind. It stays connected.
    NoRoom,
    /// The connection is gone.
    Gone,
}

/// What a connection has asked to receive.
#[derive(Debug, Default, Clone)]
struct Subscriptions {
    all: bool,
    sessions: HashSet<SessionId>,
    /// Changes of the session list; kept apart so a list does not receive
    /// every session's streamed output, and a session view not the list.
    summaries: bool,
    /// The engine-wide events ([`Event::is_engine_wide`]) whichever session they
    /// are about (protocol 1.28): a panel of the outbox, the limits or the schedule
    /// needs them without an open feed.
    engine: bool,
    /// The client is a process acting for an agent: it gets the events of the sessions it
    /// subscribed to (its own, see [`crate::roles`]) and nothing that is about no session.
    agent: bool,
}

impl Subscriptions {
    /// Whether the connection gets `event`. One answer per event and connection,
    /// so a connection that asked for an event in two ways still gets it once.
    fn wants(&self, event: &Event) -> bool {
        if event.is_engine_state() {
            return !self.agent && self.engine;
        }
        if self.agent {
            return !event.is_summary()
                && !event.is_engine_wide()
                && event
                    .session_id()
                    .is_some_and(|id| self.sessions.contains(id));
        }
        if event.is_summary() {
            return self.summaries;
        }
        if self.engine && event.is_engine_wide() {
            return true;
        }
        match event.session_id() {
            Some(id) => self.all || self.sessions.contains(id),
            // Engine-wide events go to anyone who listens to a session. A
            // connection that only shows the list asked for the list alone.
            None => self.all || !self.sessions.is_empty(),
        }
    }

    #[cfg(any(windows, test))]
    fn clear_sessions(&mut self) {
        self.all = false;
        self.sessions.clear();
    }
}

/// A final local side effect and retirement of its connection are mutually exclusive.
#[cfg(any(windows, test))]
#[derive(Debug, Clone)]
pub(crate) struct RegistrationLease(Arc<Mutex<bool>>);

#[cfg(any(windows, test))]
impl RegistrationLease {
    pub(crate) fn if_registered<T>(&self, commit: impl FnOnce() -> T) -> Option<T> {
        let active = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        (*active).then(commit)
    }
}

struct Entry {
    #[cfg(any(windows, test))]
    registration: RegistrationLease,
    tx: mpsc::Sender<Line>,
    subscriptions: Subscriptions,
    overflow: Arc<Notify>,
    /// The newest number of each session queued for this connection, so a
    /// resume never queues an event twice.
    sent: HashMap<SessionId, u64>,
    /// While a resume's catch-up is being written: live lines wait here, so
    /// none overtakes the catch-up or the answer.
    staging: Option<Vec<Line>>,
    /// The protocol the client declared in `hello`.
    protocol: Option<crate::ProtocolVersion>,
    /// Offered lines possibly still in the queue: a line the writer has dropped
    /// is the only holder left here. Kept within [`OFFER_MAX_QUEUED_BYTES`].
    offered: VecDeque<Line>,
}

#[cfg(any(windows, test))]
impl Drop for Entry {
    fn drop(&mut self) {
        *self
            .registration
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = false;
    }
}

impl Entry {
    /// Bytes of offered lines still waiting to be written; forgets the rest.
    fn offered_bytes(&mut self) -> usize {
        self.offered.retain(|line| Arc::strong_count(line) > 1);
        self.offered.iter().map(|line| line.len()).sum()
    }
}

/// Bytes of offered events ([`EventBus::offer_to`]) a connection may have
/// waiting in its queue: past it, offers find no room. A slow reader of a busy
/// terminal then holds a few MiB, not hundreds.
pub const OFFER_MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;

/// Lines a connection may hold back while its catch-up is written; more
/// means the client cannot keep up and is disconnected, as with a full queue.
const STAGING_MAX_LINES: usize = REPLAY_MAX_EVENTS;

/// One kept event of a session's stream.
struct Buffered {
    seq: u64,
    line: Line,
    /// Whether the event is a finished feed item, the kind a transcript page
    /// may need from memory.
    feed_item: bool,
    complete_shell_text: bool,
}

/// The numbering and the newest events of one session.
#[derive(Default)]
struct Stream {
    last_seq: u64,
    /// The newest number given to something lost; `0` while nothing was.
    lost_through: u64,
    kept: VecDeque<Buffered>,
    bytes: usize,
}

impl Stream {
    fn keep(&mut self, buffered: Buffered, limits: ReplayLimits) {
        self.bytes += buffered.line.len();
        self.kept.push_back(buffered);
        // The newest event always stays: every session event is encoded
        // within `max_bytes`, so it alone never breaks the budget.
        while self.kept.len() > 1
            && (self.kept.len() > limits.max_events || self.bytes > limits.max_bytes)
        {
            match self.kept.pop_front() {
                Some(old) => self.bytes -= old.line.len(),
                None => break,
            }
        }
    }

    /// Gives the next number to something lost.
    fn lose(&mut self) {
        self.last_seq += 1;
        self.lost_through = self.last_seq;
    }

    /// The first number still kept; one past the last when nothing is.
    fn first_kept(&self) -> u64 {
        self.kept.front().map_or(self.last_seq + 1, |b| b.seq)
    }
}

/// How much of each session's stream the bus keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayLimits {
    /// Most events per session.
    pub max_events: usize,
    /// Most encoded bytes per session.
    pub max_bytes: usize,
}

impl Default for ReplayLimits {
    fn default() -> Self {
        Self {
            max_events: REPLAY_MAX_EVENTS,
            max_bytes: REPLAY_MAX_BYTES,
        }
    }
}

/// What the bus still holds of a session: the newest position and the kept
/// finished feed items, encoded as they were sent.
#[derive(Debug, Clone)]
pub struct LiveTail {
    /// The newest event of the session.
    pub position: StreamPosition,
    /// Kept `session.event` lines of finished feed items, oldest first.
    pub lines: Vec<Arc<[u8]>>,
}

#[derive(Default)]
struct Registry {
    connections: HashMap<ConnectionId, Entry>,
    streams: HashMap<SessionId, Stream>,
    /// Events of unknown sessions were lost in this run: a stream that
    /// starts later may have lost its first events, so it starts with a loss.
    lost_unattributed: bool,
    /// The newest line of each engine state event ([`Event::is_engine_state`]) by name,
    /// for connections that subscribe later.
    engine_state: HashMap<String, Line>,
}

impl Registry {
    fn stream(&mut self, session: &SessionId) -> &mut Stream {
        let lost = self.lost_unattributed;
        self.streams.entry(session.clone()).or_insert_with(|| {
            let mut stream = Stream::default();
            if lost {
                stream.lose();
            }
            stream
        })
    }
}

/// A resume prepared by [`EventBus::begin_resume`]: the server writes
/// `replay`, then the answer, then calls [`EventBus::finish_resume`].
#[derive(Debug)]
pub struct ResumePlan {
    /// Kept events after the client's position, in order.
    pub replay: Vec<Arc<[u8]>>,
    /// The answer.
    pub resumed: Resumed,
}

/// Handle the engine publishes events through. Cheap to clone.
#[derive(Clone)]
pub struct EventBus {
    registry: Arc<Mutex<Registry>>,
    // Only the named-pipe server and in-memory tests register connections.
    #[cfg(any(windows, test))]
    next_id: Arc<AtomicU64>,
    max_frame_bytes: usize,
    epoch: Arc<str>,
    limits: ReplayLimits,
    /// Cuts the strings of an event over the frame limit.
    cutter: Arc<dyn TextCutter>,
    /// Whether the owner was told, in this run, that engine state could not be sent:
    /// told once, logged every time.
    state_dropped_told: Arc<std::sync::atomic::AtomicBool>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for EventBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventBus")
            .field("connections", &self.connection_count())
            .field("epoch", &self.epoch)
            .finish()
    }
}

pub(crate) fn now_ms() -> Timestamp {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| {
        Timestamp::try_from(d.as_millis()).unwrap_or(Timestamp::MAX)
    })
}

impl EventBus {
    /// An empty bus with the default catch-up limits.
    pub fn new() -> Self {
        Self::with_replay_limits(ReplayLimits::default())
    }

    /// An empty bus keeping at most `limits` of each session's stream.
    pub fn with_replay_limits(limits: ReplayLimits) -> Self {
        // Unique per engine run on this machine: the start time, and the pid
        // for two runs started within the same millisecond.
        let epoch = format!("{:x}-{:x}", now_ms(), std::process::id());
        Self {
            registry: Arc::default(),
            #[cfg(any(windows, test))]
            next_id: Arc::new(AtomicU64::new(1)),
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            epoch: epoch.into(),
            limits,
            cutter: Arc::new(ByteCutter),
            state_dropped_told: Arc::default(),
        }
    }

    /// This bus with the strings of an event over the frame limit cut by `cutter` (the
    /// engine's masks secrets first). Set before the bus is cloned: clones made earlier
    /// keep the cutter they had.
    #[must_use]
    pub fn with_text_cutter(mut self, cutter: Arc<dyn TextCutter>) -> Self {
        self.cutter = cutter;
        self
    }

    fn encode_fitting<T: serde::Serialize>(
        &self,
        message: &T,
        max_bytes: usize,
    ) -> Result<Vec<u8>, crate::FrameError> {
        encode_frame_fitting_with(message, max_bytes, self.cutter.as_ref())
    }

    /// Identifier of this run's numbering, the `epoch` of every [`StreamPosition`].
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// Send `event` to every connection subscribed to it.
    ///
    /// A `session.event` is numbered and stamped here (its `seq` and `at` are
    /// replaced) and kept for catch-up. An event too large for a frame has
    /// its longest strings cut until it fits (see
    /// [`crate::encode_frame_fitting`] and [`EventBus::with_text_cutter`]).
    ///
    /// An engine state event ([`Event::is_engine_state`]) is also kept, the newest of
    /// each name, and queued for every connection of the owner when it subscribes with
    /// `engine.subscribe`, so it never waits for the next change.
    ///
    /// Never blocks. Returns how many connections it was queued for. Connections
    /// whose queue is full are told to disconnect and no longer receive events.
    pub fn publish(&self, event: &Event) -> usize {
        let mut registry = self.lock();
        let mut numbered: Option<(SessionId, u64)> = None;
        let line: Line = match event {
            Event::SessionEvent {
                session_id, event, ..
            } => {
                let limit = self.max_frame_bytes.min(self.limits.max_bytes);
                let stream = registry.stream(session_id);
                let seq = stream.last_seq + 1;
                let stamped = Event::SessionEvent {
                    session_id: session_id.clone(),
                    event: event.clone(),
                    seq: Some(seq),
                    at: Some(now_ms()),
                };
                // The phone may project only a complete shell result. A frame fitted
                // for desktop delivery may already have lost part of a secret.
                let whole = match event {
                    navak_core::event::AgentEvent::ToolResult {
                        tool_kind: Some(navak_core::event::ToolKind::Shell),
                        content,
                        truncated: None,
                        images,
                        parent_tool_use_id: None,
                        tasks: None,
                        is_error: false,
                        ..
                    } if images.is_empty()
                        && !content.is_empty()
                        && content.len() <= 16384
                        && !content.ends_with('…') =>
                    {
                        encode_frame(&stamped, limit).ok()
                    }
                    _ => None,
                };
                let complete_shell_text = whole.is_some();
                let line: Line =
                    match whole.map_or_else(|| self.encode_fitting(&stamped, limit), Ok) {
                        Ok(line) => line.into(),
                        Err(err) => {
                            // The number is spent anyway: a resume across it is a
                            // gap, and live subscribers see the skip.
                            tracing::warn!(seq, error = %err, "session event lost: cannot encode");
                            stream.lose();
                            return 0;
                        }
                    };
                numbered = Some((session_id.clone(), seq));
                stream.last_seq = seq;
                stream.keep(
                    Buffered {
                        seq,
                        line: Arc::clone(&line),
                        feed_item: event.is_feed_item(),
                        complete_shell_text,
                    },
                    self.limits,
                );
                line
            }
            // Engine state goes whole or not at all: cutting its arrays to fit would hand
            // out a broken or partial state.
            other if other.is_engine_state() => match encode_frame(other, self.max_frame_bytes) {
                Ok(line) => {
                    let line: Line = line.into();
                    registry
                        .engine_state
                        .insert(other.name().to_owned(), Arc::clone(&line));
                    line
                }
                Err(err) => {
                    // The set only grows, so the state kept before is a part of this one:
                    // it keeps going to new subscribers, which masks less than it should
                    // but never nothing. Logged every time; the owner is told once a run
                    // (the set grows often, the notice would repeat with each value).
                    drop(registry);
                    tracing::error!(event = other.name(), error = %err, "engine state dropped: cannot encode; the previous one stays");
                    if self.state_dropped_told.swap(true, Ordering::AcqRel) {
                        return 0;
                    }
                    self.publish(&Event::EngineNotice {
                        missed_session_events: false,
                        level: crate::NoticeLevel::Error,
                        message: format!(
                            "{} could not be sent ({err}); windows keep the previous one",
                            other.name()
                        ),
                    });
                    return 0;
                }
            },
            other => match self.encode_fitting(other, self.max_frame_bytes) {
                Ok(line) => line.into(),
                Err(err) => {
                    tracing::warn!(event = other.name(), error = %err, "event dropped: cannot encode");
                    return 0;
                }
            },
        };
        let mut delivered = 0;
        let mut dropped = Vec::new();
        for (id, entry) in &mut registry.connections {
            if !entry.subscriptions.wants(event) {
                continue;
            }
            if let Some(staging) = &mut entry.staging {
                if staging.len() >= STAGING_MAX_LINES {
                    tracing::warn!(connection = %id, "client too slow during catch-up, disconnecting");
                    entry.overflow.notify_one();
                    dropped.push(*id);
                    continue;
                }
                staging.push(Arc::clone(&line));
                delivered += 1;
            } else {
                match entry.tx.try_send(Arc::clone(&line)) {
                    Ok(()) => delivered += 1,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        tracing::warn!(connection = %id, "client too slow: outgoing queue full, disconnecting");
                        entry.overflow.notify_one();
                        dropped.push(*id);
                        continue;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        dropped.push(*id);
                        continue;
                    }
                }
            }
            if let Some((session, seq)) = &numbered {
                entry.sent.insert(session.clone(), *seq);
            }
        }
        for id in dropped {
            registry.connections.remove(&id);
        }
        delivered
    }

    /// Release the kept events of a session whose process ended: its
    /// transcript is complete, and a client that missed events reads it.
    /// The numbering continues, so a client that is up to date resumes
    /// without a gap. With `deleted` the session is forgotten entirely.
    pub fn release_session(&self, session: &SessionId, deleted: bool) {
        let mut registry = self.lock();
        if deleted {
            registry.streams.remove(session);
        } else if let Some(stream) = registry.streams.get_mut(session) {
            // A new deque: `clear` would keep the allocation of the old one.
            stream.kept = VecDeque::new();
            stream.bytes = 0;
        }
    }

    /// Record that events were lost before reaching the bus: those of
    /// `session`, or of any session when `None` (the session manager's
    /// broadcast outran the bridge and the lost events cannot be told apart).
    /// Each affected stream spends a number on the loss, so resuming across it
    /// reports a gap and live subscribers see the skipped number.
    pub fn mark_loss(&self, session: Option<&SessionId>) {
        let mut registry = self.lock();
        match session {
            Some(session) => registry.stream(session).lose(),
            None => {
                registry.lost_unattributed = true;
                for stream in registry.streams.values_mut() {
                    stream.lose();
                }
            }
        }
    }

    /// Bytes of encoded events kept for catch-up over every session.
    pub fn replay_bytes(&self) -> usize {
        self.lock().streams.values().map(|s| s.bytes).sum()
    }

    /// The newest position of `session` and the finished feed items still
    /// kept, for a transcript page to add what the file does not have yet.
    pub fn live_tail(&self, session: &SessionId) -> LiveTail {
        let registry = self.lock();
        let stream = registry.streams.get(session);
        LiveTail {
            position: StreamPosition {
                epoch: self.epoch.to_string(),
                seq: stream.map_or(0, |s| s.last_seq),
            },
            lines: stream
                .map(|s| {
                    s.kept
                        .iter()
                        .filter(|b| b.feed_item)
                        .map(|b| Arc::clone(&b.line))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// The newest complete top-level shell result still in this session's replay buffer.
    /// Only the output text crosses this boundary. The engine authorizes and masks it.
    pub fn latest_shell_result(&self, session: &SessionId) -> Option<String> {
        let line = self
            .lock()
            .streams
            .get(session)?
            .kept
            .iter()
            .rev()
            .find(|entry| entry.complete_shell_text)?
            .line
            .clone();
        match serde_json::from_slice::<Event>(&line).ok()? {
            Event::SessionEvent {
                event: navak_core::event::AgentEvent::ToolResult { content, .. },
                ..
            } => Some(content),
            _ => None,
        }
    }

    /// Start resuming connection `id` on `session` after `after`: subscribe
    /// it, and hold its live lines back until [`Self::finish_resume`]. The
    /// caller writes [`ResumePlan::replay`] and then the answer, with flow
    /// control, so a catch-up of any kept length fits a bounded queue.
    ///
    /// A gap is reported when the bus cannot prove continuity after `after`:
    /// another engine run, a number it never issued, events no longer kept,
    /// or a loss marked after `after`. Events already queued for this
    /// connection are not replayed again.
    pub fn begin_resume(
        &self,
        id: ConnectionId,
        session: SessionId,
        after: Option<&StreamPosition>,
    ) -> Option<ResumePlan> {
        let mut guard = self.lock();
        let registry = &mut *guard;
        let stream = registry.streams.get(&session);
        let last = stream.map_or(0, |s| s.last_seq);
        let lost_through = stream.map_or(0, |s| s.lost_through);
        let entry = registry.connections.get_mut(&id)?;
        let already_sent = entry.sent.get(&session).copied().unwrap_or(0);
        let (from, gap) = match after {
            None => (last, false),
            Some(p) if *p.epoch != *self.epoch || p.seq > last || p.seq < lost_through => {
                (last, true)
            }
            Some(p) => {
                let first = stream.map_or(last + 1, Stream::first_kept);
                if p.seq + 1 >= first {
                    (p.seq.max(already_sent), false)
                } else {
                    (last, true)
                }
            }
        };
        let replay: Vec<Line> = stream
            .map(|s| {
                s.kept
                    .iter()
                    .filter(|b| b.seq > from)
                    .map(|b| Arc::clone(&b.line))
                    .collect()
            })
            .unwrap_or_default();
        entry.subscriptions.sessions.insert(session.clone());
        if after.is_some() && !gap {
            // Everything up to `last` is now queued for the connection.
            entry.sent.insert(session, last.max(already_sent));
        }
        if entry.staging.is_none() {
            entry.staging = Some(Vec::new());
        }
        Some(ResumePlan {
            resumed: Resumed {
                position: StreamPosition {
                    epoch: self.epoch.to_string(),
                    seq: last,
                },
                replayed: u32::try_from(replay.len()).unwrap_or(u32::MAX),
                gap,
            },
            replay,
        })
    }

    /// The answer to a resume of `id` is queued: release its held-back live
    /// lines behind it. Returns `false` when the connection had to be
    /// disconnected because its queue is full.
    pub fn finish_resume(&self, id: ConnectionId) -> bool {
        let mut registry = self.lock();
        let Some(entry) = registry.connections.get_mut(&id) else {
            return false;
        };
        let staged = entry.staging.take().unwrap_or_default();
        let fits = staged
            .into_iter()
            .all(|line| entry.tx.try_send(line).is_ok());
        if !fits {
            tracing::warn!(connection = %id, "client too slow after its catch-up, disconnecting");
            entry.overflow.notify_one();
            registry.connections.remove(&id);
        }
        fits
    }

    /// Resume in one step, queueing the catch-up without flow control; for
    /// tests of the numbering rules.
    #[cfg(test)]
    pub(crate) fn resume(
        &self,
        id: ConnectionId,
        session: SessionId,
        after: Option<&StreamPosition>,
    ) -> Option<Resumed> {
        let plan = self.begin_resume(id, session, after)?;
        {
            let registry = self.lock();
            let entry = registry.connections.get(&id)?;
            for line in plan.replay {
                entry.tx.try_send(line).ok()?;
            }
        }
        self.finish_resume(id).then_some(plan.resumed)
    }

    /// Whether any connection receives changes of the session list, so the
    /// engine can skip reading rows nobody would get.
    pub fn has_summary_subscribers(&self) -> bool {
        self.lock()
            .connections
            .values()
            .any(|entry| entry.subscriptions.summaries)
    }

    /// How many connections currently receive events or may subscribe.
    pub fn connection_count(&self) -> usize {
        self.lock().connections.len()
    }

    /// Records the protocol connection `id` declared in `hello`.
    #[cfg(test)]
    pub(crate) fn note_protocol(&self, id: ConnectionId, protocol: crate::ProtocolVersion) {
        if let Some(entry) = self.lock().connections.get_mut(&id) {
            entry.protocol = Some(protocol);
        }
    }

    /// How many connected clients of the owner speak protocol 1.`minor` or newer, and
    /// how many an older one. Connections of agent processes count as neither: none of
    /// them can answer a request.
    pub fn clients_by_minor(&self, minor: u32) -> (usize, usize) {
        let registry = self.lock();
        let (newer, older) = registry
            .connections
            .values()
            .filter(|e| !e.subscriptions.agent)
            .fold((0, 0), |(newer, older), e| {
                if e.protocol.is_some_and(|p| p.minor >= minor) {
                    (newer + 1, older)
                } else {
                    (newer, older + 1)
                }
            });
        (newer, older)
    }

    /// A connection of the owner whose protocol is not known yet.
    #[cfg(test)]
    pub(crate) fn register(&self, tx: mpsc::Sender<Line>, overflow: Arc<Notify>) -> Registration {
        self.register_client(tx, overflow, None, false)
    }

    /// [`Self::register`] with what the handshake told: the client's protocol, and whether it
    /// is a process acting for an agent, which is left out of [`Self::clients_by_minor`] and
    /// receives only events of the sessions it subscribed to. Both are in place before the
    /// connection is visible, so no count ever sees it half-known.
    #[cfg(any(windows, test))]
    pub(crate) fn register_client(
        &self,
        tx: mpsc::Sender<Line>,
        overflow: Arc<Notify>,
        protocol: Option<crate::ProtocolVersion>,
        agent: bool,
    ) -> Registration {
        let id = ConnectionId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let lease = RegistrationLease(Arc::new(Mutex::new(true)));
        self.lock().connections.insert(
            id,
            Entry {
                registration: lease.clone(),
                tx,
                subscriptions: Subscriptions {
                    agent,
                    ..Subscriptions::default()
                },
                overflow,
                sent: HashMap::new(),
                staging: None,
                protocol,
                offered: VecDeque::new(),
            },
        );
        Registration {
            lease,
            bus: self.clone(),
            id,
            #[cfg(windows)]
            closed: watch::Sender::new(()),
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn subscribe(&self, id: ConnectionId, session: Option<SessionId>) {
        if let Some(entry) = self.lock().connections.get_mut(&id) {
            match session {
                Some(session) => {
                    entry.subscriptions.sessions.insert(session);
                }
                None => entry.subscriptions.all = true,
            }
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn unsubscribe(&self, id: ConnectionId, session: Option<&SessionId>) {
        if let Some(entry) = self.lock().connections.get_mut(&id) {
            match session {
                Some(session) => {
                    entry.subscriptions.sessions.remove(session);
                }
                None => entry.subscriptions.clear_sessions(),
            }
        }
    }

    /// Send `event` to the connection `id` alone, whatever it subscribed to:
    /// for events that only the connection that asked for them should get
    /// (`files.changed`, protocol 1.18). Never blocks; a connection whose
    /// queue is full is told to disconnect, as in [`Self::publish`].
    ///
    /// Returns whether the event was queued: `false` when the connection is
    /// gone or could not take it.
    pub fn send_to(&self, id: ConnectionId, event: &Event) -> bool {
        let line: Line = match self.encode_fitting(event, self.max_frame_bytes) {
            Ok(line) => line.into(),
            Err(err) => {
                tracing::warn!(event = event.name(), error = %err, "event dropped: cannot encode");
                return false;
            }
        };
        let mut registry = self.lock();
        let Some(entry) = registry.connections.get_mut(&id) else {
            return false;
        };
        if let Some(staging) = &mut entry.staging {
            if staging.len() >= STAGING_MAX_LINES {
                tracing::warn!(connection = %id, "client too slow during catch-up, disconnecting");
                entry.overflow.notify_one();
                registry.connections.remove(&id);
                return false;
            }
            staging.push(line);
            return true;
        }
        match entry.tx.try_send(line) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tracing::warn!(connection = %id, "client too slow: outgoing queue full, disconnecting");
                entry.overflow.notify_one();
                registry.connections.remove(&id);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                registry.connections.remove(&id);
                false
            }
        }
    }

    /// Send `event` to the connection `id` alone, but only while at least half
    /// of its outgoing queue is free and its offered events still waiting
    /// take less than [`OFFER_MAX_QUEUED_BYTES`] (one is always let through
    /// when none waits): for events a slow client may miss and make up for
    /// later (`terminal.output`, protocol 1.19). Never blocks and never
    /// disconnects; the free half stays for answers and other events.
    pub fn offer_to(&self, id: ConnectionId, event: &Event) -> Offered {
        let line: Line = match self.encode_fitting(event, self.max_frame_bytes) {
            Ok(line) => line.into(),
            Err(err) => {
                tracing::warn!(event = event.name(), error = %err, "event dropped: cannot encode");
                return Offered::NoRoom;
            }
        };
        let mut registry = self.lock();
        let Some(entry) = registry.connections.get_mut(&id) else {
            return Offered::Gone;
        };
        // During a catch-up the client is behind already.
        if entry.staging.is_some() || entry.tx.capacity() * 2 < entry.tx.max_capacity() {
            return Offered::NoRoom;
        }
        let waiting = entry.offered_bytes();
        if waiting > 0 && waiting + line.len() > OFFER_MAX_QUEUED_BYTES {
            return Offered::NoRoom;
        }
        match entry.tx.try_send(Arc::clone(&line)) {
            Ok(()) => {
                entry.offered.push_back(line);
                Offered::Sent
            }
            Err(mpsc::error::TrySendError::Full(_)) => Offered::NoRoom,
            Err(mpsc::error::TrySendError::Closed(_)) => {
                registry.connections.remove(&id);
                Offered::Gone
            }
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn subscribe_summaries(&self, id: ConnectionId, on: bool) {
        if let Some(entry) = self.lock().connections.get_mut(&id) {
            entry.subscriptions.summaries = on;
        }
    }

    /// Turns the engine-wide events of `id` on or off. Turned on, the connection is
    /// queued the kept engine state ([`Event::is_engine_state`]) at once.
    #[cfg(any(windows, test))]
    pub(crate) fn subscribe_engine(&self, id: ConnectionId, on: bool) {
        let mut guard = self.lock();
        let registry = &mut *guard;
        let Some(entry) = registry.connections.get_mut(&id) else {
            return;
        };
        let was = entry.subscriptions.engine;
        entry.subscriptions.engine = on;
        if !on || was || entry.subscriptions.agent {
            return;
        }
        for line in registry.engine_state.values() {
            let line = Arc::clone(line);
            let queued = match &mut entry.staging {
                Some(staging) if staging.len() < STAGING_MAX_LINES => {
                    staging.push(line);
                    true
                }
                Some(_) => false,
                None => entry.tx.try_send(line).is_ok(),
            };
            if !queued {
                tracing::warn!(connection = %id, "client too slow: outgoing queue full, disconnecting");
                entry.overflow.notify_one();
                registry.connections.remove(&id);
                return;
            }
        }
    }

    /// The sessions some connection subscribed to one by one (not through a
    /// subscription to every session), each once: the sessions a client shows now.
    pub fn watched_sessions(&self) -> Vec<SessionId> {
        let registry = self.lock();
        let mut watched: Vec<SessionId> = registry
            .connections
            .values()
            .flat_map(|entry| entry.subscriptions.sessions.iter().cloned())
            .collect();
        watched.sort_unstable();
        watched.dedup();
        watched
    }

    // The lock is held only for map operations and `try_send`, never across an
    // await, so a poisoned lock can only mean a panic in that code; the map is
    // still consistent, so keep using it.
    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Keeps a connection registered on the bus; unregisters on drop.
#[cfg(any(windows, test))]
pub(crate) struct Registration {
    pub(crate) lease: RegistrationLease,
    bus: EventBus,
    id: ConnectionId,
    /// Dropped with the registration, which ends every receiver's wait.
    #[cfg(windows)]
    closed: watch::Sender<()>,
}

#[cfg(any(windows, test))]
impl Registration {
    pub(crate) fn id(&self) -> ConnectionId {
        self.id
    }

    /// A receiver whose `changed()` fails once the connection is unregistered.
    #[cfg(windows)]
    pub(crate) fn closed(&self) -> watch::Receiver<()> {
        self.closed.subscribe()
    }
}

#[cfg(any(windows, test))]
impl Drop for Registration {
    fn drop(&mut self) {
        self.bus.lock().connections.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::event::NoticeLevel;

    fn queue_changed(id: &str) -> Event {
        Event::QueueChanged {
            transition: None,
            session_id: SessionId(id.to_owned()),
        }
    }

    fn notice() -> Event {
        Event::EngineNotice {
            missed_session_events: false,
            level: NoticeLevel::Info,
            message: "hi".to_owned(),
        }
    }

    #[test]
    fn clients_should_be_counted_by_the_protocol_they_declared() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(8);
        let new = bus.register(tx.clone(), Arc::default());
        let old = bus.register(tx, Arc::default());
        bus.note_protocol(new.id(), crate::ProtocolVersion { major: 1, minor: 8 });
        bus.note_protocol(old.id(), crate::ProtocolVersion { major: 1, minor: 7 });

        let both = bus.clients_by_minor(8);
        drop(new);
        let only_old = bus.clients_by_minor(8);

        assert_eq!((both, only_old), ((1, 1), (0, 1)));
    }

    #[test]
    fn an_agent_connection_should_count_as_no_client_that_answers() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(8);
        let new = Some(crate::ProtocolVersion { major: 1, minor: 8 });
        let _agent_new = bus.register_client(tx.clone(), Arc::default(), new, true);
        let _agent_old = bus.register_client(tx.clone(), Arc::default(), None, true);

        let agents_only = bus.clients_by_minor(8);
        let _owner = bus.register_client(tx, Arc::default(), new, false);
        let with_owner = bus.clients_by_minor(8);

        assert_eq!((agents_only, with_owner), ((0, 0), (1, 0)));
    }

    #[test]
    fn an_agent_connection_should_get_only_events_of_its_own_session() {
        let bus = EventBus::new();
        let (tx, mut rx) = mpsc::channel(16);
        let agent = bus.register_client(tx, Arc::default(), None, true);
        bus.subscribe(agent.id(), Some(SessionId("s1".to_owned())));
        bus.subscribe_summaries(agent.id(), true);
        bus.subscribe_engine(agent.id(), true);

        bus.publish(&queue_changed("s2"));
        bus.publish(&notice());
        bus.publish(&outbox_added("s1"));
        bus.publish(&queue_changed("s1"));

        let mut got = Vec::new();
        while let Ok(line) = rx.try_recv() {
            got.push(String::from_utf8_lossy(&line).into_owned());
        }
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("\"s1\""), "{got:?}");
        assert!(got[0].contains("queue"), "{got:?}");
    }

    fn outbox_added(session: &str) -> Event {
        let entry: crate::OutboxEntry = serde_json::from_value(serde_json::json!({
            "id": "o1", "session_id": session, "class": "git_push", "recipient": "origin",
            "text": "git push", "source": "agent", "idempotency_key": "k", "state": "pending",
            "edited": false, "revision": 0, "created_at": 1
        }))
        .unwrap();
        Event::OutboxAdded {
            entry: Box::new(entry),
        }
    }

    fn lines(rx: &mut mpsc::Receiver<Line>) -> Vec<String> {
        let mut lines = Vec::new();
        while let Ok(line) = rx.try_recv() {
            lines.push(String::from_utf8_lossy(&line).into_owned());
        }
        lines
    }

    #[test]
    fn an_engine_subscriber_without_a_feed_should_get_the_outbox_and_engine_events_only() {
        let bus = EventBus::new();
        let (tx, mut rx) = mpsc::channel(16);
        let reg = bus.register(tx, Arc::default());
        bus.subscribe_engine(reg.id(), true);

        bus.publish(&outbox_added("s1"));
        bus.publish(&notice());
        bus.publish(&queue_changed("s1"));
        bus.publish(&Event::SummaryReset { revision: 1 });
        bus.publish(&Event::SessionEvent {
            session_id: SessionId("s1".to_owned()),
            event: navak_core::event::AgentEvent::Status {
                status: "x".to_owned(),
            },
            seq: None,
            at: None,
        });
        bus.subscribe_engine(reg.id(), false);
        bus.publish(&outbox_added("s2"));

        let got = lines(&mut rx);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].contains("\"outbox.added\""), "{got:?}");
        assert!(got[1].contains("\"engine.notice\""), "{got:?}");
    }

    fn fingerprints(marker: u64) -> Event {
        Event::SecretsFingerprints(Box::new(crate::KnownFingerprints {
            feed_rules: true,
            fingerprints: crate::FingerprintData(
                serde_json::json!({"salt": vec![0u8; 32], "marker": marker, "entries": []}),
            ),
        }))
    }

    #[test]
    fn engine_state_should_reach_only_owner_engine_subscribers_now_and_when_they_subscribe() {
        let bus = EventBus::new();
        let (tx, mut early_rx) = mpsc::channel(16);
        let early = bus.register(tx, Arc::default());
        bus.subscribe_engine(early.id(), true);
        let (tx, mut sessions_rx) = mpsc::channel(16);
        let sessions = bus.register(tx, Arc::default());
        bus.subscribe(sessions.id(), None);
        bus.subscribe(sessions.id(), Some(SessionId("s1".to_owned())));
        let (tx, mut agent_rx) = mpsc::channel(16);
        let agent = bus.register_client(tx, Arc::default(), None, true);
        bus.subscribe(agent.id(), Some(SessionId("s1".to_owned())));
        // The server refuses `engine.subscribe` to an agent; the bus holds too.
        bus.subscribe_engine(agent.id(), true);

        let first = bus.publish(&fingerprints(11));
        bus.publish(&fingerprints(12));
        let (tx, mut late_rx) = mpsc::channel(16);
        let late = bus.register(tx, Arc::default());
        bus.subscribe_engine(late.id(), true);
        // Subscribing again sends nothing twice.
        bus.subscribe_engine(late.id(), true);

        assert_eq!(first, 1);
        let early_lines = lines(&mut early_rx);
        assert_eq!(early_lines.len(), 2, "{early_lines:?}");
        assert!(early_lines[1].contains("\"marker\":12"), "{early_lines:?}");
        assert!(lines(&mut sessions_rx).is_empty());
        assert!(lines(&mut agent_rx).is_empty());
        let late_lines = lines(&mut late_rx);
        assert_eq!(late_lines.len(), 1, "{late_lines:?}");
        assert!(late_lines[0].contains("\"secrets.fingerprints\""));
        assert!(
            late_lines[0].contains("\"marker\":12"),
            "the newest is kept"
        );
    }

    #[test]
    fn engine_state_too_large_to_send_should_keep_the_previous_one_and_say_so() {
        let mut bus = EventBus::new();
        bus.max_frame_bytes = 4_096;
        let (tx, mut early_rx) = mpsc::channel(16);
        let early = bus.register(tx, Arc::default());
        bus.subscribe_engine(early.id(), true);
        bus.publish(&fingerprints(11));
        let entries: Vec<serde_json::Value> = (0..400)
            .map(|len| serde_json::json!({"probe": 1, "len": len, "tag": vec![7u8; 16], "kind": 0}))
            .collect();
        let huge = Event::SecretsFingerprints(Box::new(crate::KnownFingerprints {
            feed_rules: true,
            fingerprints: crate::FingerprintData(
                serde_json::json!({"salt": vec![0u8; 32], "entries": entries}),
            ),
        }));

        let sent = bus.publish(&huge);
        // Growing again past the limit: logged, but the owner is not told twice.
        let again = bus.publish(&huge);
        let (tx, mut late_rx) = mpsc::channel(16);
        let late = bus.register(tx, Arc::default());
        bus.subscribe_engine(late.id(), true);

        assert_eq!((sent, again), (0, 0));
        let early_lines = lines(&mut early_rx);
        assert_eq!(early_lines.len(), 2, "{early_lines:?}");
        assert!(
            early_lines[1].contains("\"engine.notice\""),
            "{early_lines:?}"
        );
        assert!(early_lines[1].contains("\"error\""), "{early_lines:?}");
        let late_lines = lines(&mut late_rx);
        assert_eq!(late_lines.len(), 1, "{late_lines:?}");
        assert!(
            late_lines[0].contains("\"marker\":11"),
            "the previous set stays"
        );
    }

    #[test]
    fn an_event_wanted_two_ways_should_reach_a_connection_once() {
        let bus = EventBus::new();
        let (tx, mut rx) = mpsc::channel(16);
        let reg = bus.register(tx, Arc::default());
        bus.subscribe(reg.id(), Some(SessionId("s1".to_owned())));
        bus.subscribe(reg.id(), None);
        bus.subscribe_engine(reg.id(), true);

        let delivered = bus.publish(&outbox_added("s1"));
        bus.publish(&notice());

        assert_eq!(delivered, 1);
        assert_eq!(lines(&mut rx).len(), 2);
    }

    #[test]
    fn a_slow_engine_subscriber_should_be_dropped_without_holding_up_the_others() {
        let bus = EventBus::new();
        let (slow_tx, _slow_rx) = mpsc::channel(1);
        let (tx, mut rx) = mpsc::channel(16);
        let slow = bus.register(slow_tx, Arc::default());
        let fast = bus.register(tx, Arc::default());
        bus.subscribe_engine(slow.id(), true);
        bus.subscribe_engine(fast.id(), true);

        let first = bus.publish(&outbox_added("s1"));
        let second = bus.publish(&outbox_added("s1"));
        let third = bus.publish(&outbox_added("s1"));

        assert_eq!((first, second, third), (2, 1, 1));
        assert_eq!(lines(&mut rx).len(), 3);
        assert_eq!(bus.connection_count(), 1);
    }

    #[test]
    fn watched_sessions_should_name_each_session_subscribed_one_by_one_once() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(4);
        let a = bus.register(tx.clone(), Arc::default());
        let b = bus.register(tx.clone(), Arc::default());
        let all = bus.register(tx, Arc::default());
        bus.subscribe(a.id(), Some(SessionId("s2".to_owned())));
        bus.subscribe(a.id(), Some(SessionId("s1".to_owned())));
        bus.subscribe(b.id(), Some(SessionId("s1".to_owned())));
        bus.subscribe(all.id(), None);

        assert_eq!(
            bus.watched_sessions(),
            [SessionId("s1".to_owned()), SessionId("s2".to_owned())]
        );
    }

    #[test]
    fn publish_should_skip_connections_without_a_subscription() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(4);
        let _reg = bus.register(tx, Arc::default());

        assert_eq!(bus.publish(&notice()), 0);
    }

    #[test]
    fn publish_should_deliver_only_the_subscribed_session() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(4);
        let reg = bus.register(tx, Arc::default());
        bus.subscribe(reg.id(), Some(SessionId("a".to_owned())));

        let delivered = [
            bus.publish(&queue_changed("a")),
            bus.publish(&queue_changed("b")),
        ];

        assert_eq!(delivered, [1, 0]);
    }

    #[test]
    fn publish_should_deliver_engine_notices_to_any_subscriber() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(4);
        let reg = bus.register(tx, Arc::default());
        bus.subscribe(reg.id(), Some(SessionId("a".to_owned())));

        assert_eq!(bus.publish(&notice()), 1);
    }

    #[test]
    fn unsubscribe_without_session_should_drop_every_subscription() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(4);
        let reg = bus.register(tx, Arc::default());
        bus.subscribe(reg.id(), None);
        bus.subscribe(reg.id(), Some(SessionId("a".to_owned())));
        bus.unsubscribe(reg.id(), None);

        assert_eq!(bus.publish(&queue_changed("a")), 0);
    }

    fn summary_reset() -> Event {
        Event::SummaryReset { revision: 7 }
    }

    #[test]
    fn summary_events_should_reach_only_summary_subscribers() {
        let bus = EventBus::new();
        let (tx_all, _rx_all) = mpsc::channel(4);
        let (tx_list, _rx_list) = mpsc::channel(4);
        let all = bus.register(tx_all, Arc::default());
        let list = bus.register(tx_list, Arc::default());
        bus.subscribe(all.id(), None);
        bus.subscribe_summaries(list.id(), true);

        let delivered = [
            bus.publish(&summary_reset()),
            bus.publish(&queue_changed("a")),
            bus.publish(&notice()),
        ];

        assert_eq!(delivered, [1, 1, 1]);
    }

    #[test]
    fn unsubscribing_sessions_should_keep_the_summary_subscription() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(4);
        let reg = bus.register(tx, Arc::default());
        bus.subscribe(reg.id(), None);
        bus.subscribe_summaries(reg.id(), true);
        bus.unsubscribe(reg.id(), None);

        assert_eq!(
            (
                bus.publish(&summary_reset()),
                bus.publish(&queue_changed("a")),
                bus.has_summary_subscribers()
            ),
            (1, 0, true)
        );
    }

    #[test]
    fn publish_should_signal_and_drop_a_connection_whose_queue_is_full() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(1);
        let overflow = Arc::new(Notify::new());
        let reg = bus.register(tx, Arc::clone(&overflow));
        bus.subscribe(reg.id(), None);

        bus.publish(&notice());
        bus.publish(&notice());

        assert_eq!(bus.connection_count(), 0);
    }

    #[test]
    fn an_offer_should_keep_half_the_queue_free_and_never_disconnect() {
        let bus = EventBus::new();
        let (tx, mut rx) = mpsc::channel(4);
        let reg = bus.register(tx, Arc::default());

        let offers: Vec<Offered> = (0..4).map(|_| bus.offer_to(reg.id(), &notice())).collect();
        let sent_anyway = bus.send_to(reg.id(), &notice());
        let mut drained = 0;
        while rx.try_recv().is_ok() {
            drained += 1;
        }
        let after_drain = bus.offer_to(reg.id(), &notice());
        drop(reg);
        let gone = bus.offer_to(ConnectionId(u64::MAX), &notice());

        assert_eq!(
            offers,
            [Offered::Sent, Offered::Sent, Offered::Sent, Offered::NoRoom],
            "offers stop once less than half of the queue is free"
        );
        assert!(
            sent_anyway,
            "a regular event still finds room and the client stays"
        );
        assert_eq!(drained, 4);
        assert_eq!(after_drain, Offered::Sent);
        assert_eq!(gone, Offered::Gone);
    }

    #[test]
    fn offers_should_stop_at_a_byte_budget_however_few_slots_they_take() {
        let bus = EventBus::new();
        let (tx, mut rx) = mpsc::channel(1024);
        let reg = bus.register(tx, Arc::default());
        let big = |size: usize| Event::EngineNotice {
            missed_session_events: false,
            level: NoticeLevel::Info,
            message: "x".repeat(size),
        };

        // Large and small offers mixed, while the client reads nothing.
        let mut queued = 0;
        let mut refused = 0;
        for n in 0..300 {
            let size = if n % 3 == 0 { 1_000_000 } else { 50_000 };
            match bus.offer_to(reg.id(), &big(size)) {
                Offered::Sent => queued += size,
                Offered::NoRoom => refused += 1,
                Offered::Gone => panic!("the client was dropped"),
            }
        }
        while rx.try_recv().is_ok() {}
        let after_drain = bus.offer_to(reg.id(), &big(1_000_000));

        assert!(
            queued <= OFFER_MAX_QUEUED_BYTES + 1_000_000,
            "{} MiB of offers were queued",
            queued / 1024 / 1024
        );
        assert!(refused > 0);
        assert_eq!(after_drain, Offered::Sent, "room comes back once read");
    }

    #[test]
    fn unregister_waits_for_the_atomic_commit_and_rejects_a_later_one() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(1);
        let registration = bus.register(tx, Arc::default());
        let lease = registration.lease.clone();
        let (started, entered) = std::sync::mpsc::sync_channel(0);
        let (finished, done) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            lease
                .if_registered(|| {
                    scope.spawn(move || {
                        started.send(()).unwrap();
                        drop(registration);
                        finished.send(()).unwrap();
                    });
                    entered.recv().unwrap();
                    // The real Drop has now taken the registry mutex and reached this permit.
                    let watchdog = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    while bus.registry.try_lock().is_ok() {
                        assert!(done.try_recv().is_err(), "unregistered during the commit");
                        assert!(std::time::Instant::now() < watchdog);
                        std::thread::yield_now();
                    }
                    assert!(done.try_recv().is_err());
                })
                .unwrap();
        });
        done.recv().unwrap();
        assert!(lease.if_registered(|| panic!("late publish")).is_none());
    }

    #[test]
    fn event_bus_eviction_revokes_publication_before_the_pipe_registration_drops() {
        let bus = EventBus::new();
        let (tx, rx) = mpsc::channel(1);
        let registration = bus.register(tx, Arc::default());
        drop(rx);
        assert!(!bus.send_to(registration.id(), &queue_changed("fixture")));
        assert!(
            registration
                .lease
                .if_registered(|| panic!("evicted owner"))
                .is_none()
        );
    }

    #[test]
    fn dropping_the_registration_should_unregister() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(1);
        drop(bus.register(tx, Arc::default()));

        assert_eq!(bus.connection_count(), 0);
    }

    fn text(session: &str, n: usize) -> Event {
        Event::SessionEvent {
            session_id: SessionId(session.to_owned()),
            event: navak_core::event::AgentEvent::TextDelta {
                text: format!("t{n}"),
                parent_tool_use_id: None,
            },
            seq: None,
            at: None,
        }
    }

    fn seqs(rx: &mut mpsc::Receiver<Line>) -> Vec<u64> {
        let mut out = Vec::new();
        while let Ok(line) = rx.try_recv() {
            let value: serde_json::Value = serde_json::from_slice(&line).unwrap();
            out.push(value["data"]["seq"].as_u64().unwrap());
        }
        out
    }

    fn position(bus: &EventBus, seq: u64) -> StreamPosition {
        StreamPosition {
            epoch: bus.epoch().to_owned(),
            seq,
        }
    }

    #[test]
    fn session_events_should_be_numbered_per_session_from_one() {
        let bus = EventBus::new();
        let (tx, mut rx) = mpsc::channel(16);
        let reg = bus.register(tx, Arc::default());
        bus.subscribe(reg.id(), None);
        for n in 0..3 {
            bus.publish(&text("a", n));
        }
        bus.publish(&text("b", 0));
        bus.publish(&text("a", 3));
        assert_eq!(seqs(&mut rx), [1, 2, 3, 1, 4]);
    }

    #[test]
    fn resume_should_replay_exactly_the_missed_events_at_any_point() {
        for missed_after in 0..=5u64 {
            let bus = EventBus::new();
            for n in 0..5 {
                bus.publish(&text("a", n));
            }
            let (tx, mut rx) = mpsc::channel(16);
            let reg = bus.register(tx, Arc::default());
            let resumed = bus
                .resume(
                    reg.id(),
                    SessionId("a".to_owned()),
                    Some(&position(&bus, missed_after)),
                )
                .unwrap();
            bus.publish(&text("a", 5));
            let expected: Vec<u64> = (missed_after + 1..=6).collect();
            assert_eq!(seqs(&mut rx), expected, "after {missed_after}");
            assert_eq!(
                (resumed.gap, resumed.replayed, resumed.position.seq),
                (false, (5 - missed_after) as u32, 5)
            );
        }
    }

    #[test]
    fn resume_should_report_a_gap_for_numbers_it_cannot_serve() {
        let bus = EventBus::with_replay_limits(ReplayLimits {
            max_events: 2,
            max_bytes: usize::MAX,
        });
        for n in 0..5 {
            bus.publish(&text("a", n));
        }
        let (tx, mut rx) = mpsc::channel(16);
        let reg = bus.register(tx, Arc::default());
        let session = SessionId("a".to_owned());
        let other_run = StreamPosition {
            epoch: "earlier".to_owned(),
            seq: 3,
        };
        let gaps = [
            bus.resume(reg.id(), session.clone(), Some(&position(&bus, 2))),
            bus.resume(reg.id(), session.clone(), Some(&position(&bus, 9))),
            bus.resume(reg.id(), session.clone(), Some(&other_run)),
        ]
        .map(|r| r.unwrap().gap);
        let kept = bus
            .resume(reg.id(), session, Some(&position(&bus, 3)))
            .unwrap();
        assert_eq!(gaps, [true, true, true]);
        assert_eq!((kept.gap, seqs(&mut rx)), (false, vec![4, 5]));
    }

    #[test]
    fn releasing_a_session_should_free_its_events_but_keep_the_numbering() {
        let bus = EventBus::new();
        for n in 0..3 {
            bus.publish(&text("a", n));
        }
        assert!(bus.replay_bytes() > 0);
        bus.release_session(&SessionId("a".to_owned()), false);
        let (tx, _rx) = mpsc::channel(16);
        let reg = bus.register(tx, Arc::default());
        let up_to_date = bus
            .resume(
                reg.id(),
                SessionId("a".to_owned()),
                Some(&position(&bus, 3)),
            )
            .unwrap();
        let behind = bus
            .resume(
                reg.id(),
                SessionId("a".to_owned()),
                Some(&position(&bus, 2)),
            )
            .unwrap();
        assert_eq!(
            (bus.replay_bytes(), up_to_date.gap, behind.gap),
            (0, false, true)
        );
        bus.publish(&text("a", 3));
        assert_eq!(bus.live_tail(&SessionId("a".to_owned())).position.seq, 4);
    }

    #[test]
    fn kept_events_should_stay_within_the_byte_limit() {
        let bus = EventBus::with_replay_limits(ReplayLimits {
            max_events: usize::MAX,
            max_bytes: 2_000,
        });
        for n in 0..100 {
            bus.publish(&text("a", n));
        }
        assert!(bus.replay_bytes() <= 2_000 && bus.replay_bytes() > 1_000);
    }

    /// Resume as the server does, answering at once.
    fn resume_now(
        bus: &EventBus,
        reg: &Registration,
        session: &str,
        after: Option<&StreamPosition>,
    ) -> Resumed {
        bus.resume(reg.id(), SessionId(session.to_owned()), after)
            .unwrap()
    }

    // ----- review round: each test names its finding -----

    fn session_event(session: &str, event: navak_core::event::AgentEvent) -> Event {
        Event::SessionEvent {
            session_id: SessionId(session.to_owned()),
            event,
            seq: None,
            at: None,
        }
    }

    fn big_user_message(bytes: usize) -> navak_core::event::AgentEvent {
        navak_core::event::AgentEvent::UserMessage {
            id: Some("big".to_owned()),
            text: "u".repeat(bytes),
            truncated: None,
            images: Vec::new(),
        }
    }

    #[test]
    fn resuming_a_subscribed_connection_should_not_repeat_queued_events() {
        let bus = EventBus::new();
        let (tx, mut rx) = mpsc::channel(64);
        let reg = bus.register(tx, Arc::default());
        bus.subscribe(reg.id(), Some(SessionId("a".to_owned())));
        for n in 0..3 {
            bus.publish(&text("a", n));
        }
        let _ = resume_now(&bus, &reg, "a", Some(&position(&bus, 0)));
        let got = seqs(&mut rx);
        let unique: std::collections::BTreeSet<u64> = got.iter().copied().collect();
        assert_eq!(
            got.len(),
            unique.len(),
            "a sequence number arrived twice: {got:?}"
        );
    }

    #[test]
    fn an_event_that_cannot_be_encoded_should_leave_a_visible_gap() {
        let bus = EventBus::new();
        bus.publish(&text("a", 0));
        let huge = navak_core::event::AgentEvent::AssistantMessage {
            blocks: vec![navak_core::event::ContentBlock::ToolUse {
                id: "t".to_owned(),
                name: "Write".to_owned(),
                tool_kind: None,
                canonical: None,
                input: serde_json::Value::Array(
                    (0..1_200_000u64)
                        .map(|n| serde_json::json!(n * 1000))
                        .collect(),
                ),
            }],
            parent_tool_use_id: None,
            id: Some("m".to_owned()),
            usage: None,
        };
        bus.publish(&session_event("a", huge));
        bus.publish(&text("a", 2));
        let (tx, mut rx) = mpsc::channel(64);
        let reg = bus.register(tx, Arc::default());
        let resumed = resume_now(&bus, &reg, "a", Some(&position(&bus, 1)));
        let got = seqs(&mut rx);
        assert!(
            resumed.gap || got.len() == 2,
            "after seq 1 two events were published, {} arrived and no gap: {got:?}",
            got.len()
        );
    }

    #[test]
    fn releasing_a_session_should_free_its_buffer_allocation() {
        let bus = EventBus::new();
        for n in 0..500 {
            bus.publish(&text("a", n));
        }
        bus.release_session(&SessionId("a".to_owned()), false);
        let capacity = bus.lock().streams[&SessionId("a".to_owned())]
            .kept
            .capacity();
        assert_eq!(
            capacity, 0,
            "the released buffer still holds {capacity} slots"
        );
    }

    #[test]
    fn no_live_event_should_precede_the_answer_to_resume() {
        let bus = EventBus::new();
        bus.publish(&text("a", 0));
        let (tx, mut rx) = mpsc::channel(64);
        let reg = bus.register(tx, Arc::default());
        let plan = bus
            .begin_resume(
                reg.id(),
                SessionId("a".to_owned()),
                Some(&position(&bus, 0)),
            )
            .unwrap();
        // The server writes the catch-up and the answer now; a publisher runs
        // in between.
        bus.publish(&text("a", 1));
        let before_answer = seqs(&mut rx);
        assert!(bus.finish_resume(reg.id()));
        assert_eq!(
            (plan.replay.len(), before_answer, seqs(&mut rx)),
            (1, vec![], vec![2]),
            "a live event was queued before the answer"
        );
    }

    #[test]
    fn a_loss_should_spend_a_number_and_make_resumes_across_it_a_gap() {
        let bus = EventBus::new();
        bus.publish(&text("a", 0));
        bus.mark_loss(None);
        bus.publish(&text("a", 1));
        bus.publish(&text("b", 0));
        let (tx, mut rx) = mpsc::channel(64);
        let reg = bus.register(tx, Arc::default());
        let across = resume_now(&bus, &reg, "a", Some(&position(&bus, 1)));
        let after = resume_now(&bus, &reg, "a", Some(&position(&bus, 2)));
        let late_stream = resume_now(&bus, &reg, "b", Some(&position(&bus, 0)));
        assert_eq!(
            (across.gap, after.gap, late_stream.gap),
            (true, false, true),
            "a stream started after an unattributed loss may lack its first events"
        );
        assert_eq!(seqs(&mut rx), [3]);
    }

    #[test]
    fn a_finished_item_larger_than_the_buffer_should_stay_covered() {
        let bus = EventBus::with_replay_limits(ReplayLimits {
            max_events: 100,
            max_bytes: 2_000,
        });
        bus.publish(&session_event("a", big_user_message(5_000)));
        let tail = bus.live_tail(&SessionId("a".to_owned()));
        assert!(
            tail.position.seq == 0 || !tail.lines.is_empty(),
            "the tail claims seq {} but holds nothing",
            tail.position.seq
        );
    }
}

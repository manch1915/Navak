//! The bridge between the window and the background engine.
//!
//! The window never talks to the engine pipe itself. A dedicated OS thread
//! runs a single-threaded tokio runtime with the `navak-ipc` client; the window
//! and the bridge talk only through two bounded channels:
//!
//! - bridge → window ([`Update`]): link state changes, engine events and the
//!   session list's pages, in the order they happened;
//! - window → bridge ([`Command`]): what the window wants from the engine.
//!
//! This module knows nothing about GPUI, so it is tested on its own: the
//! receiving end of [`Update`]s is a plain tokio receiver, which any executor
//! (GPUI's foreground executor included) can await.
//!
//! # When a channel is full
//!
//! Session events must never be lost silently, so the bridge → window channel
//! applies back-pressure instead of dropping: when it is full the bridge waits
//! (still listening for [`Command::Stop`]) and stops reading engine events. The
//! client's own event buffer then fills, the client stops reading the pipe,
//! and the engine disconnects a client that falls behind (`docs/ipc.md`,
//! "Медленные клиенты"). The bridge delivers what it already holds and then
//! reports [`LinkState::Unavailable`] with [`UnavailableReason::ConnectionLost`]:
//! the window knows the event stream has a gap and must re-read state after
//! reconnecting. Nothing between the last delivered event and that state change
//! is dropped by the bridge.
//!
//! The window → bridge channel is small and never blocks the interface thread:
//! [`Bridge::send`] fails with [`SendError::Full`] instead of waiting. Stopping
//! does not depend on free space: dropping or shutting down the [`Bridge`]
//! closes the channel, which the bridge treats as [`Command::Stop`]. Feed
//! requests do not use the channel: the view has marked them pending
//! (loading, reloading) when it sends them, so losing one would leave it
//! waiting for good. They go to a mailbox that never refuses and keeps only
//! the newest ticket's requests ([`FeedInbox`]).
//!
//! Every call the bridge makes on a connection keeps reading engine events
//! meanwhile ([`drain`]): an answer can come behind more live output than the
//! client buffers, and a reader stopped on a full buffer would never see it.
//!
//! # Outages
//!
//! After a failed attempt or a lost connection the bridge retries with a
//! growing, randomised pause ([`retry`]) and, when nobody listens on the pipe,
//! starts the engine once per outage ([`launch`]). Short outages are not shown
//! at all. After a reconnection the subscription is restored and the window
//! gets [`Update::Gap`]: events may have been missed in between.
//!
//! # The session list
//!
//! With [`Command::FollowSummaries`] the bridge keeps the window's session
//! list in step with the engine (`docs/ipc.md`, «Список сессий»): on every
//! connection it subscribes to `summary.*` events only, reads the project
//! names and, unless a `limit: 0` read shows the window already has the
//! engine's revision, reads the whole list in pages ([`Update::SummariesReload`]
//! followed by [`Update::SummaryPage`]s). Events that arrive meanwhile wait in
//! the client and follow the last page. A `summary.reset` newer than the
//! window's list starts a new read instead of being forwarded.
//!
//! # The session feed
//!
//! [`Command::Feed`] reads the feed of the session the window shows: the
//! newest transcript page and the live stream after it, older pages and
//! whole tool outputs. Each opening has a [`FeedTicket`]; the bridge keeps
//! the newest ticket's jobs only, and abandons a call of an older one.
//!
//! # Actions on sessions
//!
//! [`Command::Act`] asks the engine to pin, archive, rename or mark a session
//! read. The bridge runs actions in the order they came, one at a time, on
//! the live connection, and answers each with [`Update::ActionDone`]. Success
//! carries nothing: the row itself changes through the `summary.changed` the
//! engine sends after the change, so the window never draws a guess. While
//! there is no connection an action is refused at once with
//! [`ActionError::Unavailable`] rather than kept for later: the user acted on
//! what they saw, and a pin that lands a minute later surprises more than a
//! short "the engine is unavailable". Raw error texts go to the log only.

mod actions;
mod dictation;
mod drain;
mod feed;
mod launch;
mod link;
mod panels;
mod queue;
mod retry;
mod summaries;
mod switches;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use navak_core::model::Project;
use navak_ipc::{ClientConfig, ClientError, Event, SummaryPage};
use tokio::sync::mpsc;

pub use actions::{
    ANSWER_REQUESTS, ActionError, ActionRequest, Answer, MESSAGE_REQUESTS, Message, RequestId,
    SessionAction, Upload, UploadSource,
};
pub use dictation::DictationConnection;
pub(crate) use dictation::Input as DictationInput;
pub use feed::{
    FEED_SLOTS, FeedError, FeedJob, FeedJobKind, FeedTicket, FeedUpdate, ImagePayload,
    ImageRefusal, PAGE_LIMIT,
};
pub use launch::{Launcher, engine_launcher};
#[cfg(test)]
pub(crate) use panels::perform as perform_panel_fixture;
pub use panels::{
    CHANGES_REQUESTS, FILES_REQUESTS, FileRefusal, GitRefusal, HANDOFF_REQUESTS,
    MCP_PANEL_REQUESTS, NEW_SESSION_REQUESTS, PANEL_CALLS_IN_FLIGHT, PanelOp, PanelReply,
    PanelRequest, RESOURCE_PANEL_REQUESTS, ReviewRefusal, TERMINAL_REQUESTS, TailRefusal,
    TerminalRefusal, WORKTREE_REQUESTS,
};
pub use queue::{QueueOp, QueueReply, QueueRequest, QueueSnapshot};
pub(crate) use retry::Jitter;
pub use switches::{SwitchOp, SwitchReply, SwitchRequest, SwitchSnapshot};

/// Updates buffered between the bridge and the window. Large enough to absorb
/// a burst of streamed output between two frames; beyond that, back-pressure.
pub const UPDATE_CAPACITY: usize = 256;

/// Commands buffered between the window and the bridge. Commands are rare and
/// tiny; a full queue means the bridge is stuck, which the caller should see.
pub const COMMAND_CAPACITY: usize = 16;

/// How long closing the window waits for the bridge thread. GPUI itself gives
/// quit handlers the same 200 ms.
pub const SHUTDOWN_WAIT: Duration = Duration::from_millis(200);

/// The state of the link to the engine, as the window shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// Opening the pipe and performing the handshake.
    Connecting,
    /// Handshake done.
    Connected {
        /// The engine program's version from `welcome`.
        engine_version: String,
    },
    /// An established connection was lost a while ago and the bridge is
    /// getting it back (starting the engine if needed).
    Reconnecting,
    /// No working link; the bridge keeps retrying. The raw error text goes to the log, never here.
    Unavailable(UnavailableReason),
}

/// The version the stand-in engine (`examples/fake_engine.rs`) gives in its
/// `welcome`. A real engine never names itself so.
pub const STAND_IN_ENGINE: &str = "0.0.0-fake";

/// Whether the window is connected to the stand-in engine, not a real one.
pub fn is_stand_in(link: &LinkState) -> bool {
    matches!(link, LinkState::Connected { engine_version } if engine_version == STAND_IN_ENGINE)
}

/// Why the engine is unavailable, in terms a person can act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnavailableReason {
    /// Nobody listens on the pipe.
    NotRunning,
    /// The engine did not accept the connection in time.
    Busy,
    /// The engine speaks an incompatible protocol version.
    Incompatible,
    /// An established connection closed, so events may have been missed.
    ConnectionLost,
    /// The window tried to start the engine and could not.
    LaunchFailed,
    /// Anything else; details are in the log.
    Failed,
}

impl UnavailableReason {
    /// Classifies a client error. The error itself is logged by the caller.
    pub fn from_error(error: &ClientError) -> Self {
        match error {
            ClientError::EngineNotRunning { .. } => Self::NotRunning,
            ClientError::Busy { .. } => Self::Busy,
            ClientError::UnsupportedVersion { .. } => Self::Incompatible,
            ClientError::Disconnected => Self::ConnectionLost,
            _ => Self::Failed,
        }
    }
}

/// What the bridge tells the window.
#[derive(Debug)]
pub enum Update {
    /// Live protective state on this connection.
    BrowserStatus(Option<navak_ipc::BrowserStopStatus>),
    /// The new connection can take dictation after the window has applied any preceding gap.
    DictationReady(DictationConnection),
    /// The link changed state.
    State(LinkState),
    /// The engine pushed an event.
    Event(Event),
    /// The link is back after a lost connection and the subscription is
    /// restored; events of the outage may be missing. Comes once per
    /// reconnection, before any event of the new connection.
    Gap,
    /// Every project the engine knows, for the names in list rows. Comes on
    /// every connection and whenever a row names a project not seen before.
    Projects(Vec<Project>),
    /// A full read of the session list begins: forget the pages of any read
    /// that did not finish. [`Update::SummaryPage`]s follow.
    SummariesReload,
    /// One page of the session list; the one without `next_cursor` is the
    /// last. Summary events after it continue the list.
    SummaryPage(SummaryPage),
    /// The engine answered an action ([`Command::Act`]). On success the
    /// changed row follows as a `summary.changed` event.
    ActionDone {
        /// The action's request.
        request: RequestId,
        /// What came of it.
        outcome: Result<(), ActionError>,
    },
    /// The commands and skills of a session, asked for by
    /// [`SessionAction::ListCommands`]; a failure comes as
    /// [`Update::ActionDone`].
    Commands {
        /// The action's request.
        request: RequestId,
        /// The session they belong to.
        session: navak_core::model::SessionId,
        /// The list.
        list: Box<navak_ipc::CommandList>,
    },
    /// The engine stored an upload of [`SessionAction::Upload`]; a failure
    /// comes as [`Update::ActionDone`].
    Attachment {
        /// The action's request.
        request: RequestId,
        /// The session it belongs to.
        session: navak_core::model::SessionId,
        /// What the engine keeps.
        attachment: Box<navak_core::model::Attachment>,
    },
    /// A feed job ([`Command::Feed`]) brought something. The live events of
    /// the feed's session come as ordinary [`Update::Event`]s, in order with
    /// these.
    Feed {
        /// The opening it belongs to; older ones are stale.
        ticket: FeedTicket,
        /// What came.
        update: FeedUpdate,
    },
    /// The whole input of a request, asked for by
    /// [`SessionAction::RequestInput`]; a failure comes as
    /// [`Update::ActionDone`].
    RequestInput {
        /// The action's request.
        request: RequestId,
        /// The session the request belongs to.
        session: navak_core::model::SessionId,
        /// The input, with the id of the request it is for.
        input: Box<navak_ipc::RequestInput>,
    },
    /// The engine answered a queue operation ([`Command::Queue`]).
    Queue {
        /// The operation's request.
        request: RequestId,
        /// What came of it.
        outcome: Result<QueueReply, ActionError>,
    },
    /// Every request of an agent waiting for the user (`requests.list`,
    /// oldest first): what the window knows of them is replaced by it. Comes
    /// on every connection after [`Command::FollowRequests`] and after each
    /// [`Command::ReadRequests`]; an engine older than 1.8 sends none.
    Requests(Vec<navak_core::request::PendingRequest>),
    /// The engine answered an operation of the switches under the field
    /// ([`Command::Switches`]).
    Switches {
        /// The operation's request.
        request: RequestId,
        /// What came of it.
        outcome: Result<SwitchReply, ActionError>,
    },
    /// The engine answered a call of a side panel ([`Command::Panel`]).
    Panel {
        /// The call's request.
        request: RequestId,
        /// What came of it.
        outcome: Result<PanelReply, ActionError>,
    },
    /// Whether this connection receives the engine-wide events (the outbox
    /// of every session, limits, schedule, rules) without an open feed:
    /// `true` once `engine.subscribe` (protocol 1.28) was answered, `false`
    /// for an older engine or one that refused it. Comes once per
    /// connection after [`Command::FollowEngine`], before the connection
    /// shows as [`LinkState::Connected`] when the command came early enough.
    EngineEvents(bool),
}

/// Everything the bridge needs; tests swap the timing and the launcher.
pub struct Options {
    /// The pipe and client settings.
    pub client: ClientConfig,
    /// Enables connection-scoped microphone controls for the desktop subscriber.
    pub(crate) dictation: DictationInput,
    /// Picks each pause within its ceiling.
    pub(crate) jitter: Jitter,
    /// First pause ceiling.
    pub backoff_base: Duration,
    /// Largest pause ceiling.
    pub backoff_cap: Duration,
    /// A connection living this long resets the pause.
    pub stable_after: Duration,
    /// Outages shorter than this are not shown.
    pub show_outage_after: Duration,
    /// Time a started engine gets before the window says it is unavailable.
    pub launch_grace: Duration,
    /// Starts the engine; `None` never starts it.
    pub launcher: Option<Launcher>,
}

impl Options {
    /// Production settings: full jitter between 100 ms and 5 s, outages under
    /// a second hidden, the engine started from the window's folder when
    /// `launch` is set.
    pub fn new(client: ClientConfig, launch: bool) -> Self {
        Self {
            client,
            dictation: DictationInput::Disabled,
            jitter: retry::full_jitter(),
            backoff_base: retry::BACKOFF_BASE,
            backoff_cap: retry::BACKOFF_CAP,
            stable_after: retry::STABLE_AFTER,
            show_outage_after: retry::SHOW_OUTAGE_AFTER,
            launch_grace: retry::LAUNCH_GRACE,
            launcher: launch.then(engine_launcher),
        }
    }
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("client", &self.client)
            .field("backoff_base", &self.backoff_base)
            .field("backoff_cap", &self.backoff_cap)
            .field("launcher", &self.launcher.is_some())
            .finish_non_exhaustive()
    }
}

/// What the window asks of the bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Receive events of every session. Remembered, so it also applies to a
    /// connection that is not established yet.
    SubscribeAll,
    /// Receive the engine-wide events on every connection (`engine.subscribe`,
    /// protocol 1.28), each connection answered by one
    /// [`Update::EngineEvents`]. Remembered like [`Command::SubscribeAll`].
    FollowEngine,
    /// Keep the session list current: summary events and pages (see the
    /// module documentation). Remembered like [`Command::SubscribeAll`].
    FollowSummaries,
    /// Change one session (see "Actions on sessions" in the module
    /// documentation). Answered by one [`Update::ActionDone`].
    Act(ActionRequest),
    /// Read something for the feed the window shows. A newer ticket drops
    /// the jobs of older ones and abandons the one under way. Jobs survive
    /// a lost connection and run on the next one.
    Feed {
        /// The opening the job belongs to.
        ticket: FeedTicket,
        /// What to read.
        job: FeedJob,
    },
    /// The window shows no feed any more: drop its jobs and stop its live
    /// events.
    CloseFeed(FeedTicket),
    /// Close the connection and end the bridge thread. Sessions in the engine
    /// are not touched.
    Stop,
    /// Read or change the queue of the session the window shows. Run in
    /// order with [`Command::Act`]s and answered by one [`Update::Queue`];
    /// refused at once while there is no connection, like an action.
    Queue(QueueRequest),
    /// Read every open request of the agents ([`Update::Requests`]) on every
    /// connection. Remembered like [`Command::SubscribeAll`].
    FollowRequests,
    /// Read the open requests again now (on the next connection when there
    /// is none). Several before the read make one read.
    ReadRequests,
    /// Read or change the settings of a session (the switches under the
    /// field). Run in order with the queue's operations and answered by one
    /// [`Update::Switches`]; refused at once while there is no connection.
    Switches(SwitchRequest),
    /// A call of a side panel (MCP, resources). Runs next to everything
    /// else, never in its way: a restart may take minutes. Answered by one
    /// [`Update::Panel`]; refused at once while there is no connection, and
    /// answered [`ActionError::Unknown`] when the link breaks under it.
    Panel(PanelRequest),
}

/// Why a command could not be queued.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SendError {
    /// The command queue is full.
    #[error("the engine bridge is not keeping up with commands")]
    Full,
    /// The bridge thread has ended.
    #[error("the engine bridge has stopped")]
    Stopped,
}

/// Feed requests on their way to the bridge. Only the newest ticket's are
/// kept, as the bridge itself would keep them, so what waits here is bounded
/// by what one opening asks for (one page, one reload, outputs the user
/// opened).
#[derive(Debug, Default)]
pub(crate) struct FeedInbox {
    commands: Mutex<VecDeque<Command>>,
    wake: tokio::sync::Notify,
}

impl FeedInbox {
    /// Takes a [`Command::Feed`] or [`Command::CloseFeed`].
    fn put(&self, command: Command) {
        let ticket = feed_ticket(&command);
        {
            let mut commands = self.commands.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(ticket) = ticket {
                // Slots keep their own tickets: only the same slot's older
                // openings are dropped.
                commands
                    .retain(|queued| feed_ticket(queued).is_none_or(|old| !ticket.supersedes(old)));
            }
            commands.push_back(command);
        }
        self.wake.notify_one();
    }

    /// The oldest waiting request.
    pub(crate) fn take(&self) -> Option<Command> {
        self.commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    /// Waits until a request may be waiting.
    pub(crate) async fn wait(&self) {
        self.wake.notified().await;
    }
}

fn feed_ticket(command: &Command) -> Option<FeedTicket> {
    match command {
        Command::Feed { ticket, .. } | Command::CloseFeed(ticket) => Some(*ticket),
        _ => None,
    }
}

/// Handle to the bridge thread. Dropping it stops the thread, waiting at most
/// [`SHUTDOWN_WAIT`].
#[derive(Debug)]
pub struct Bridge {
    commands: Option<mpsc::Sender<Command>>,
    feed: Arc<FeedInbox>,
    voice: DictationConnection,
    /// Disconnects when the thread ends, however it ends (a panic included).
    finished: std_mpsc::Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl Bridge {
    #[cfg(test)]
    pub(crate) fn command_sink() -> (Self, mpsc::Receiver<Command>) {
        let (tx, rx) = mpsc::channel(COMMAND_CAPACITY);
        let (_, finished) = std_mpsc::channel();
        (
            Self {
                commands: Some(tx),
                feed: Arc::default(),
                voice: Default::default(),
                finished,
                thread: None,
            },
            rx,
        )
    }

    /// Starts the bridge thread and returns it with the receiving end of its
    /// updates. The first update is always [`LinkState::Connecting`].
    pub fn spawn(options: Options) -> std::io::Result<(Self, mpsc::Receiver<Update>)> {
        let (commands_tx, commands_rx) = mpsc::channel(COMMAND_CAPACITY);
        let (updates_tx, updates_rx) = mpsc::channel(UPDATE_CAPACITY);
        let (finished_tx, finished_rx) = std_mpsc::channel::<()>();
        let feed = Arc::new(FeedInbox::default());
        let inbox = Arc::clone(&feed);
        let thread = std::thread::Builder::new()
            .name("navak-engine-bridge".to_owned())
            .spawn(move || {
                // Dropped when this closure returns or unwinds.
                let _finished = finished_tx;
                link::run_thread(options, commands_rx, inbox, updates_tx);
            })?;
        Ok((
            Self {
                commands: Some(commands_tx),
                feed,
                voice: DictationConnection::default(),
                finished: finished_rx,
                thread: Some(thread),
            },
            updates_rx,
        ))
    }

    /// Apply the connection notification on the window thread, in update order.
    pub(crate) fn enable_dictation(&mut self, connection: DictationConnection) {
        self.voice = connection;
    }

    /// Queues a command without blocking. Feed requests are never refused
    /// while the bridge runs.
    pub fn send(&self, command: Command) -> Result<(), SendError> {
        let Some(commands) = &self.commands else {
            return Err(SendError::Stopped);
        };
        if let Command::Panel(PanelRequest {
            request,
            op: PanelOp::Dictate(control),
        }) = command
        {
            return self.voice.send(request, control);
        }
        if feed_ticket(&command).is_some() {
            if commands.is_closed() {
                return Err(SendError::Stopped);
            }
            self.feed.put(command);
            return Ok(());
        }
        commands.try_send(command).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => SendError::Full,
            mpsc::error::TrySendError::Closed(_) => SendError::Stopped,
        })
    }

    /// Whether the bridge thread is still running.
    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        matches!(self.finished.try_recv(), Err(std_mpsc::TryRecvError::Empty))
    }

    /// Stops the bridge and waits up to `wait` for its thread to end.
    ///
    /// Returns whether the thread ended in time. A thread that did not is left
    /// to finish on its own; it holds nothing the window needs.
    pub fn shutdown(&mut self, wait: Duration) -> bool {
        let Some(commands) = self.commands.take() else {
            return self.thread.is_none();
        };
        // Best effort: closing the channel below stops the bridge as well.
        let _ = commands.try_send(Command::Stop);
        drop(commands);
        match self.finished.recv_timeout(wait) {
            Ok(()) | Err(std_mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(thread) = self.thread.take()
                    && thread.join().is_err()
                {
                    tracing::error!("the engine bridge thread panicked");
                }
                true
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                tracing::warn!(
                    ?wait,
                    "the engine bridge did not stop in time; detaching it"
                );
                self.thread = None;
                false
            }
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.shutdown(SHUTDOWN_WAIT);
    }
}

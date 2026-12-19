//! What the manager announces.

use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::model::{InterruptState, QueueItem, Session, SessionId, SessionState};
use navak_core::request::{PendingRequest, RequestClosed, RequestId};

/// One announcement of the session manager.
///
/// Every change is written to the store before it is announced, so a
/// subscriber that reads the store on an event sees at least that change.
/// Events of one session arrive in the order they happened.
#[derive(Debug, Clone, PartialEq)]
pub enum ManagerEvent {
    /// A session was created through the manager.
    SessionCreated(Session),
    /// A session and its queue were deleted.
    SessionDeleted(SessionId),
    /// Something in the row changed other than its state: the title (the
    /// automatic one or the user's), the agent session id, pinning, the
    /// archive, the unread mark, or the end of a turn. The full row as stored.
    SessionUpdated(Session),
    /// The lifecycle state changed.
    StateChanged {
        /// The session.
        session_id: SessionId,
        /// The new state.
        state: SessionState,
        /// Why the session failed, for [`SessionState::Failed`].
        last_error: Option<String>,
    },
    /// A queue item was added or changed status.
    QueueChanged {
        /// The session.
        session_id: SessionId,
        /// The following agent output belongs to the turn that took this item.
        answer_starts: bool,
        /// The item as stored.
        item: QueueItem,
        /// For an item that just became `Done`: how its turn ended. A user
        /// interrupt ends the item `Done` with [`TurnOutcome::Interrupted`].
        outcome: Option<TurnOutcome>,
    },
    /// Automatic delivery of the queue was paused (after an interrupt, a
    /// failure or an engine restart) or resumed.
    QueuePaused {
        /// The session.
        session_id: SessionId,
        /// Whether the queue is now paused.
        paused: bool,
    },
    /// The queue was paused or resumed, or the session started or stopped
    /// waiting for a free process slot of its class (the limit is reached and
    /// every live session of it is busy). Both flags as they are now; the
    /// same values [`SessionManager::runtime`](crate::SessionManager::runtime)
    /// reports.
    RuntimeChanged {
        /// The session.
        session_id: SessionId,
        /// Queued messages are held until the next send or `resume_queue`.
        queue_paused: bool,
        /// The session waits for a free process slot.
        waiting_for_slot: bool,
        /// Queued messages wait because the agent's subscription limit is almost
        /// used up; see [`SessionManager::hold_for_limits`](crate::SessionManager::hold_for_limits).
        limit_paused: bool,
        /// The session's agent, whose limit `limit_paused` is about.
        agent: navak_core::model::AgentKind,
        /// The live process runs without the outbox's check of its commands, as
        /// [`RuntimeStatus::outbox_unguarded`](crate::RuntimeStatus::outbox_unguarded).
        outbox_unguarded: bool,
        /// While `limit_paused`: when the hold ends by itself (Unix ms); `None` when
        /// only fresh data can end it.
        limit_resume_at: Option<navak_core::model::Timestamp>,
    },
    /// A request to stop the running turn was written, confirmed by the
    /// turn's end, or not confirmed within the wait.
    InterruptChanged {
        /// The session.
        session_id: SessionId,
        /// How far it got.
        state: InterruptState,
    },
    /// The agent asks the user something; its turn waits for the answer.
    RequestOpened(Box<PendingRequest>),
    /// A request stopped waiting.
    RequestClosed {
        /// The session.
        session_id: SessionId,
        /// The request.
        request_id: RequestId,
        /// Why.
        reason: RequestClosed,
    },
    /// Something the session's agent reported.
    Agent {
        /// The session.
        session_id: SessionId,
        /// The event.
        event: AgentEvent,
    },
}

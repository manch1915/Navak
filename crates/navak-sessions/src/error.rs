//! The error type of the session manager.

use navak_core::model::{AgentKind, SessionId};

/// Convenience alias for results produced by this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything the session manager can refuse or fail with.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The owner decision was recorded durably. Delivery has no confirmed receipt.
    #[error("decision recorded, delivery unconfirmed")]
    PhoneDeliveryUnconfirmed,
    /// The database failed or the session does not exist there.
    #[error(transparent)]
    Store(#[from] navak_store::Error),

    /// The request cannot be carried out as asked; the text says why.
    #[error("{0}")]
    BadRequest(String),

    /// A request could not be written to the agent process (it closed its
    /// input or stopped reading it).
    #[error("could not reach the agent: {0}")]
    AgentWrite(#[source] crate::agent::AgentError),

    /// The request is not waiting for an answer: it was answered (perhaps
    /// by another client), withdrawn, or never existed.
    #[error("request {0} is not waiting for an answer")]
    RequestNotOpen(navak_core::request::RequestId),

    /// The request's input is larger than a client is sent whole; the
    /// request can still be refused.
    #[error(
        "the input of request {id} is {bytes} bytes, more than the {max} a client is sent; it can only be refused"
    )]
    RequestInputTooLarge {
        /// The request.
        id: navak_core::request::RequestId,
        /// Size of the input in bytes of JSON.
        bytes: u64,
        /// The most a client is sent.
        max: u64,
    },

    /// The operation needs the session to be between turns.
    #[error("session {0} is running a turn")]
    Busy(SessionId),

    /// The operation needs the session without an agent process.
    #[error("session {0} has an agent process; put it to sleep first")]
    Live(SessionId),

    /// The session was deleted while the request was pending.
    #[error("session {0} was deleted")]
    Deleted(SessionId),

    /// A kill terminated the session's processes, but its job still held one
    /// when the wait for it ran out.
    #[error("the processes of session {0} did not end in time after the kill")]
    StillRunning(SessionId),

    /// The manager is shutting down and accepts no more work.
    #[error("the session manager is shutting down")]
    ShuttingDown,

    /// No adapter drives this agent yet.
    #[error("{0:?} sessions are not supported")]
    UnsupportedAgent(AgentKind),

    /// The configuration cannot work.
    #[error("invalid configuration: {0}")]
    InvalidConfig(&'static str),

    /// No history directory is configured and the default cannot be determined.
    #[error("the agent's history directory is unknown")]
    NoHistoryDir,

    /// Listing the history directory failed.
    #[error("could not scan the agent's history: {0}")]
    History(#[source] std::io::Error),

    /// The agent could not be asked for the session's history.
    #[error("could not read the agent's history: {0}")]
    AgentHistory(#[source] crate::agent::AgentError),

    /// A page of a session's feed could not be read from the agent's history.
    #[error(transparent)]
    Transcript(crate::agent_history::HistoryError),

    /// The process list could not be read.
    #[cfg(windows)]
    #[error("could not read the process list: {0}")]
    Processes(#[source] navak_win::Error),

    /// An attachment could not be stored, found or sent.
    #[error(transparent)]
    Attachment(#[from] crate::attachments::AttachmentError),

    /// A blocking helper task panicked or was cancelled.
    #[error("a background task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

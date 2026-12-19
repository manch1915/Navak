//! The error type of the store.

use navak_core::model::{ProjectId, QueueItemId, QueueStatus, SessionId};
use navak_core::outbox::{OutboxFailure, OutboxLimit, OutboxState, OutboxStep};

/// Convenience alias for results produced by this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything that can go wrong while reading or writing Navak's database.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The local marker does not contain a valid stable installation identity.
    #[error("invalid local installation identity")]
    InstallationIdentity,
    /// A security-sensitive peer operation requires a writable disk WAL with FULL synchronization.
    #[error("theme peer durability is unavailable")]
    ThemePeerDurability,
    /// The local credential store could not finish a peer key operation.
    #[error("theme peer credential store unavailable")]
    ThemePeerCredential,
    /// The installed revision changed before a storage operation.
    #[error("plugin storage permission expired")]
    PluginStorageDenied,
    /// The selected session or the reviewed permission changed before enqueue.
    #[error("plugin session send is no longer authorized")]
    PluginSendDenied,
    /// The operation exceeds a private plugin storage limit.
    #[error("plugin storage limit exceeded")]
    PluginStorageLimit,
    /// SQLite reported an error.
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// The database was written by a newer build of Navak. Opening it would risk
    /// writing rows that the newer schema does not expect, so it is refused.
    #[error("database schema version {found} is newer than this build supports ({supported})")]
    SchemaTooNew {
        /// Version stored in the database.
        found: i64,
        /// Highest version this build knows.
        supported: i64,
    },

    /// No session has this id.
    #[error("session {0} not found")]
    SessionNotFound(SessionId),

    /// No project has this id.
    #[error("project {} not found", .0.0)]
    ProjectNotFound(ProjectId),

    /// No queue item has this id.
    #[error("queue item {} not found", .0.0)]
    QueueItemNotFound(QueueItemId),

    /// The operation is only allowed while the item waits in the queue.
    #[error("queue item {} is {status:?}, not queued", id.0)]
    NotQueued {
        /// The item.
        id: QueueItemId,
        /// Its current status.
        status: QueueStatus,
    },

    /// The session is starting, running a turn or has messages waiting, so it
    /// cannot be archived now.
    #[error(
        "session {0} is working or has messages waiting; interrupt it, cancel its queue or wait for it to finish"
    )]
    SessionBusy(SessionId),

    /// A cursor of the session list that this build did not make, or that
    /// belongs to another order.
    #[error("invalid cursor: {0}")]
    BadCursor(String),

    /// The thread that owns the connection could not be started.
    #[error("could not start the store thread: {0}")]
    Thread(#[source] std::io::Error),

    /// The store thread has stopped, so the request could not be served.
    #[error("the store is closed")]
    Closed,

    /// A request panicked on the store thread; its transaction was rolled back.
    #[error("a store request panicked")]
    Panicked,

    /// A message was sent again under a client message id that already names
    /// a different message of the session. The id is kept for the caller but
    /// left out of the message: clients choose it, and it is not shown back.
    #[error(
        "the client message id already names another message of this session (other text or attachments)"
    )]
    ClientMessageIdReused(String),

    /// The grant expired, was revoked, or its credential changed before a phone send committed.
    #[error("the device is no longer authenticated")]
    PhoneUnauthorized,

    /// The current device grant does not permit sending into a visible conversation.
    #[error("the device is not permitted to send")]
    PhoneForbidden,

    /// The agent, provider, or known agent thread changed between phone admission and enqueue.
    #[error("the conversation changed before the message was accepted")]
    PhoneTargetChanged,

    /// This agent and account have no supported passive phone history reader.
    #[error("this conversation is available for messaging on the desktop only")]
    PhoneChatUnsupported,

    /// An owner send exceeds the number of manually selected elements it can carry.
    #[error(
        "too many picked preview elements (maximum {})",
        navak_core::preview::MAX_PICKED_ELEMENTS
    )]
    TooManyPickedElements,

    /// The desktop connection or preview generation was revoked before the queue commit.
    #[error("preview selection expired. Remove or pick the element again")]
    PickedSendExpired,

    /// A handoff was asked again under an operation id that already names a
    /// handoff of the same session to another agent or with another text.
    #[error("the operation id already names a handoff to another agent or with another text")]
    HandoffConflict,

    /// A handoff was asked again after the session it made was deleted.
    #[error("the session made by this handoff was deleted")]
    HandoffDeleted,

    /// No review of a diff has this id.
    #[error("review {0} not found")]
    ReviewNotFound(String),

    /// No outbox entry has this id.
    #[error("outbox entry {0} not found")]
    OutboxNotFound(String),

    /// The entry's state does not allow the step: approving twice, approving a
    /// rejected entry, sending twice, editing an entry that no longer waits.
    #[error("outbox entry {id} is {}, so it cannot take the step `{}`", from.as_str(), step.as_str())]
    OutboxTransition {
        /// The entry.
        id: String,
        /// Its state when the step was asked.
        from: OutboxState,
        /// The step.
        step: OutboxStep,
    },

    /// A preview review does not describe the selected session's stored launch target.
    #[error("preview card or project does not match the selected launch target")]
    PreviewCardMismatch,

    /// The card cannot describe or modify the supplied immutable artifact publication.
    #[error("artifact publication does not match its review card")]
    ArtifactPublicationMismatch,

    /// The idempotency key already names an outbox entry for a different action.
    #[error("the idempotency key already names another outbox entry")]
    OutboxKeyReused,

    /// The outbox entry was edited after the decision's revision was shown.
    #[error(
        "outbox entry {id} changed since it was shown (revision {found}, the decision was made on {expected})"
    )]
    OutboxRevision {
        /// The entry.
        id: String,
        /// The revision the decision was made on.
        expected: u32,
        /// The entry's revision now.
        found: u32,
    },

    /// A person's approval of an outbox entry that does not name the revision it was made
    /// on: it could apply to a text nobody saw.
    #[error("an approval of outbox entry {0} must name the revision it was made on")]
    OutboxRevisionRequired(String),

    /// A retry of an outbox entry whose action may have left already, asked without the
    /// person's word that they know it may have gone.
    #[error("outbox entry {id} failed as `{}`, so it may have gone out already; a retry needs the confirmation that this is understood", failure.as_str())]
    OutboxRetryUnconfirmed {
        /// The entry.
        id: String,
        /// How it failed.
        failure: OutboxFailure,
    },

    /// The operation id already names another step of the same outbox entry.
    #[error("the operation id already names another decision on this outbox entry")]
    OutboxOperationReused,

    /// An outbox entry, or a change of its text, breaks a limit.
    #[error("invalid outbox entry: {0}")]
    OutboxInvalid(OutboxLimit),

    /// A value could not be written in its stored form.
    #[error("could not encode a value for the database: {0}")]
    Encode(String),

    /// No scheduled task has this id.
    #[error("scheduled task {0} not found")]
    ScheduleTaskNotFound(i64),

    /// No run of a scheduled task has this id.
    #[error("scheduled run {0} not found")]
    ScheduleRunNotFound(i64),

    /// A scheduled task breaks a limit.
    #[error("invalid scheduled task: {0}")]
    ScheduleInvalid(navak_core::schedule::TaskLimit),

    /// Another import already saved this name and prompt digest.
    #[error("scheduled task already imported")]
    ScheduleAlreadyImported,

    /// There are already as many scheduled tasks as the engine keeps.
    #[error(
        "there are already {} scheduled tasks; delete one first",
        navak_core::schedule::MAX_TASKS
    )]
    ScheduleFull,

    /// A run of the scheduled task is still going.
    #[error("scheduled task {0} has a run going; wait for it or stop its session first")]
    ScheduleTaskBusy(i64),

    /// The owner changed the task or its catch-up cursor before a run was claimed.
    #[error("scheduled task {0} changed before this run was recorded")]
    ScheduleTaskChanged(i64),

    /// The task has no execution ownership on this installation.
    #[error("this installation does not own scheduled task {0}")]
    ScheduleNotOwned(i64),

    /// No custom provider has this id.
    #[error("provider {0} not found")]
    ProviderNotFound(navak_core::provider::ProviderId),

    /// The provider changed since the copy a change was made on, or a provider of the
    /// id already exists where a new one was expected (`expected` 0).
    #[error(
        "provider {id} changed since it was shown (revision {found}, the change was made on {expected})"
    )]
    ProviderRevision {
        /// The provider.
        id: navak_core::provider::ProviderId,
        /// The revision the change was made on; 0 for a new provider.
        expected: u64,
        /// The stored revision.
        found: u64,
    },

    /// The id belonged to a provider that was deleted. Ids are never given out again:
    /// sessions and tasks that named the old provider, and anything left under its
    /// name in the credential store, would quietly belong to the new one.
    #[error("the provider id {0} was used before; a new provider gets another")]
    ProviderIdRetired(navak_core::provider::ProviderId),

    /// There are already as many custom providers as the engine keeps.
    #[error(
        "there are already {} custom providers; delete one first",
        crate::providers::MAX_PROVIDERS
    )]
    ProvidersFull,
}

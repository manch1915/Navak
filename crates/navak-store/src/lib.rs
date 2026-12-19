//! Durable state of Navak in SQLite: projects, sessions, the message queue and settings.
//!
//! [`Db`] is the synchronous core: one connection, every query, easy to test.
//! [`Store`] is the handle the engine uses from async code; it runs closures
//! over a [`Db`] on a dedicated thread.
//!
//! The database also indexes the agents' own history ([`HistoryRecord`]);
//! transcripts themselves stay in the agents' files.

/// Read-only access to the existing session catalog.
pub mod catalog;
mod codec;
mod db;
mod devices;
mod error;
mod handle;
mod import;
mod installation;
mod limits;
mod migrate;
mod outbox;
mod phone_reject;
mod phone_send;
pub use phone_reject::{PhoneCard, PhoneDecision, PhoneOutgoing, PhoneReject, PhoneReview};
/// Transactional storage of locally approved plugin packages.
pub mod plugins;
mod projects;
mod providers;
mod queue;
mod replies;
mod review_runs;
mod reviews;
mod schedule;
mod sessions;
mod settings;
mod summaries;
mod telegram;

pub use db::Db;
pub use error::{Error, Result};
pub use handle::Store;
pub use import::{HistoryRecord, ImportStats};
pub use outbox::{
    ARTIFACT_PUBLISH_CLASS, ArtifactPublication, MAX_OUTBOX_LISTED, MAX_OUTBOX_PAGE_BYTES,
    McpDedupe, OutboxChange, OutboxFilter, OutboxRows, PREVIEW_LAUNCH_CLASS, PREVIEW_LOG_BYTES,
    PREVIEW_LOG_CLASS, PREVIEW_LOG_LINES, PreviewTarget, Stepped, is_preview_permission,
    mcp_call_digest,
};
pub use phone_send::PhoneSend;
pub use projects::ProjectActivity;
pub use providers::{DEFAULT_PROVIDER_KEY, MAX_PROVIDERS, ProviderWrite, REVIEWER_PROVIDER_KEY};
pub use queue::{
    OpenQueuePreview, PickedQueueWrite, Pushed, QueueListLimits, QueuePage, Recovery, RepeatWindow,
};
pub use replies::{MAX_REPLIES_LISTED, StoredReply};
pub use review_runs::{MAX_RUNS_LISTED, MAX_RUNS_PER_SESSION, NewReviewRun, StoredVerdict};
pub use reviews::{MAX_REVIEW_MARKS, MarkUpdate, ReviewMark};
pub use schedule::{
    MAX_RUNS_LISTED as MAX_SCHEDULE_RUNS_LISTED, RunFilter, RunRows, ScheduleIdentity,
    ScheduleSlot, SkippedSlots,
};
pub use sessions::{Handoff, NewHandoff, PhoneHistorySource, PhoneSessionRow, SessionFilter};
pub use summaries::{ListChange, ListChanges, SummaryCursor, SummaryFilter, SummaryRows};
pub use telegram::{
    TelegramBranchGrant, TelegramButton, TelegramClaim, TelegramOwnerLink, TelegramPushDispatch,
};

/// Durable owner-approved theme links and replay counters.
pub mod theme_peers;

//! Lifecycle of agent sessions: the message queue, sleeping and waking.
//!
//! An idle session has no process. [`SessionManager`] starts the agent CLI
//! when a message arrives (with `--resume` once the conversation has an id),
//! delivers the session's queue one turn at a time, and shuts the process
//! down after [`ManagerConfig::idle_timeout`] or when its slot is needed.
//!
//! # Lifecycle
//!
//! ```text
//! Asleep/Failed --send--> (wait for a slot) --> Waking --first event--> Active
//!   Active --turn ends, queue empty--> Idle --idle timeout / evicted / sleep()--> Asleep
//!   Idle --send--> Active
//!   any live state --process dies--> Failed (message Interrupted, queue paused)
//! ```
//!
//! # Concurrency
//!
//! One actor task per session that has something going on owns all of that
//! session's runtime state; public calls are messages to it with a oneshot
//! reply. Per-session ordering ("persist, then announce", "one turn at a
//! time") is therefore sequential code, and sessions never wait on each
//! other. The only shared structures are the actor registry and the slot
//! scheduler, each behind a mutex that is held for a few map operations and
//! never across an `.await`. Slow work (shutting a process down) runs in its
//! own task while the actor keeps serving commands.
//!
//! # Queue statuses
//!
//! - A message being answered is `Sending`; when its turn ends it is `Done`,
//!   whatever the outcome. A user interrupt therefore ends it `Done`, and the
//!   [`ManagerEvent::QueueChanged`] carries `outcome: Interrupted`.
//! - `Interrupted` is reserved for messages whose answer was cut short by
//!   something other than the user: the process died, or the engine stopped.
//!   They are never re-sent automatically, because the agent may already have
//!   acted on them.
//! - After a user interrupt, a failure, an engine restart, or `sleep()` while
//!   waiting for a slot, the remaining queue is paused
//!   ([`RuntimeStatus::paused`]) until the next send or
//!   [`SessionManager::resume_queue`].
//!
//! # Steering: what the CLI does with a message sent mid-turn
//!
//! Observed with Claude Code 2.1 in stream-json mode (recordings in
//! `navak-agents/tests/fixtures/claude/replay_*.jsonl`). The CLI queues a
//! user line that arrives while a turn runs and picks it up at its next model
//! request:
//!
//! - while a tool runs, the line is folded into the running turn: the model
//!   sees it after the tool result and one `result` answers both messages;
//! - while the model writes its final text, the turn finishes unchanged and
//!   the CLI starts a new turn for the line right after;
//! - an interrupt does not discard a line that is already queued: it runs as
//!   the next turn (`control_response` lists it in `still_queued`).
//!
//! Guessing which of these happened is not needed. Each message is written
//! with its own `uuid`, the CLI runs with `--replay-user-messages`, and it
//! reports per message when a turn takes it in (`started`) and when that turn
//! is over (`completed` or `cancelled`). A message becomes `Done` when its
//! acknowledgment says so, or when a turn ends after it was taken in. One the
//! CLI has not taken in yet keeps the session busy: no idle timer, no
//! eviction and no next message until it is answered. A steered message
//! cannot be held back by an interrupt.
//!
//! Codex (`codex app-server`) does not queue lines: a message for the running
//! turn goes as `turn/steer` naming that turn, and counts as taken in when
//! Codex accepts it. If Codex refuses (the turn ended meanwhile, or another
//! runs), nothing of the message reached it: it goes back to the head of the
//! queue and is sent as the next turn.
//!
//! # Failures inside Navak
//!
//! Every error path ends in a defined state: idle with its timer running, or
//! `Failed` with the queue paused. A store write that fails while a message is
//! being claimed pauses the queue (the message stays `Queued`); a failure while
//! waking fails the session and frees its slot; a write to the agent that does
//! not complete within [`ManagerConfig::write_timeout`] is a process failure.
//! If a session's task itself dies (a bug), a replacement takes over its
//! session, marks the messages it had in flight `Interrupted` and fails the
//! session with the queue paused.

#![cfg(any(windows, target_os = "linux"))]

mod acp;
mod actor;
mod agent;
mod agent_history;
mod attachments;
mod codex;
mod codex_inputs;
mod config;
mod error;
mod event;
mod feed_images;
pub mod folders;
mod gate;
mod history;
mod manager;
mod mcp;
mod oneshot;
mod preview_lease;
mod slots;
mod title;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use acp::{
    ACP_EXECUTE_TOOL, ACP_UNCLEAR_TOOL, ACP_UNREADABLE_TOOL, AcpHandshake, AcpOptions, AcpSpawner,
    check_agent as check_acp_agent,
};
pub use agent::{
    AgentError, AgentOptions, AgentProcess, AgentSpawner, AnsweredRequest, BoxFuture,
    ClaudeOptions, ClaudeSpawner, CodexOptions, LiveChange, ProcessControl, SpawnOptions, Spawned,
};
pub use agent_history::{
    AgentHistory, ClaudeHistory, CodexHistory, HistoryError, HistoryPage, HistoryRequest,
};
pub use attachments::{
    AttachmentError, AttachmentLimits, AttachmentStore, Piece, StoredAttachment, clean_name,
};
pub use codex::{
    CodexDefaults, CodexLaunch, CodexOneShot, CodexSpawner, ConfigWriteError, ConfigWritten,
    KEPT_BACKUPS as CODEX_CONFIG_BACKUPS, READ_TIMEOUT as CODEX_READ_TIMEOUT,
};
pub use config::{HELD_INPUT_BYTES, ManagerConfig, RequestLimits, SpawnDefaults};
pub use error::{Error, Result};
pub use event::ManagerEvent;
pub use feed_images::{CachedImage, FeedImageCache, FeedImageError, FeedImageLimits, WorkGuard};
pub use gate::{
    CommandGuard, GateRequest, GateVerdict, LaunchGuard, PlanBasis, ProcessHold, ProviderPlan,
    ProviderPlanner, RequestGate, SecretEnv,
};
pub use history::RescanStats;
pub use manager::{
    AnswerRoute, AnswerRouteFn, BrowserSnapshotDecision, LimitsSink, LiveSetting, LiveSettings,
    PickedSend, RuntimeStatus, SessionManager, SessionRoots, ShutdownReport,
};
pub use mcp::{CodexMcp, DesktopMcp, McpAttachment, McpProvider};
pub use oneshot::{OneShot, OneShotError, OneShotReply, oneshot_options, run_oneshot};
pub use preview_lease::PreviewSessionLease;

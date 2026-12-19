//! Runs a project's dev server for the preview panel.
//!
//! - [`config`] reads `.navak/launch.toml` or `.claude/launch.json` (JSON with comments, the
//!   format Claude Code Desktop writes) and checks every entry: command, arguments, port,
//!   `autoPort`, and a `url` that may only point at this machine.
//! - [`approval`] turns a command into a [`Fingerprint`]. A command from a repository is code
//!   that runs on the owner's machine, so a command whose fingerprint the owner has not
//!   approved yet is never started: [`Supervisor::start`] returns an [`ApprovalRequest`]
//!   instead, and only [`Supervisor::approve`], called after the owner said yes, lets it run.
//! - [`port`] picks the port (`autoPort`, `PORT`, rewriting `--port`/`-p`).
//! - [`logbuf`] keeps the last lines of the server's output with secrets masked by
//!   `navak-redact`.
//! - [`readiness`] waits for the server in three steps: a line in the log, a TCP connection,
//!   an HTTP answer, all under one deadline.
//! - [`Supervisor`] (Windows) starts the server in its own job object without a console
//!   window, keeps one server per project, restarts it, stops it with its whole process tree
//!   and stops it when it has been idle.

#![warn(missing_docs)]

pub mod approval;
pub mod config;
mod jsonc;
pub mod logbuf;
pub mod port;
pub mod readiness;

#[cfg(windows)]
mod process;
#[cfg(windows)]
mod supervisor;
#[cfg(windows)]
mod view_lease;
#[cfg(windows)]
pub use view_lease::ViewLease;

pub use approval::{ApprovalRequest, ApprovalStore, Fingerprint, MemoryApprovals};
pub use config::{AutoPort, ConfigError, LaunchFile, LocalUrl, ServerCommand, ServerConfig};
pub use logbuf::{LogLine, LogSink, LogStream, PreviewMask};
pub use port::{PortError, PortPlan};
pub use readiness::{Probe, Ready, ReadyError, Stage};
#[cfg(windows)]
pub use supervisor::{
    Clock, DispatchedSpawn, Options, PreparedSpawn, ReviewedRun, ServerState, StartAttempt,
    StartError, Started, Status, StopAttempt, Supervisor, SystemClock,
};

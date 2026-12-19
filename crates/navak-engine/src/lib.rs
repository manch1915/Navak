//! The Navak engine: the one background process that owns every session.
//!
//! Clients (the `navak` console, later the window and the bots) connect over
//! the named pipe of [`navak_ipc`]; the engine keeps sessions running when they
//! disconnect. The binary in `main.rs` is a thin wrapper around [`run`]; tests
//! can also drive the engine in-process through [`Engine`].
//!
//! # Start-up order
//!
//! [`run`]: paths → configuration → file logging → the engine-wide job object
//! → [`Engine::bind`]: the pipe → the store → the MCP gateway → the agent
//! CLI → the session manager (which runs crash recovery) → [`Engine::run`]:
//! serve.
//!
//! The pipe is claimed before the store is opened. A second engine must fail
//! without touching the running engine's database: opening it would run the
//! store's crash recovery, which marks every message being answered as
//! interrupted and every live session as asleep, i.e. it would corrupt the
//! state of the engine that is still running. Claiming the pipe is the
//! single-instance lock; everything after it can assume it is alone.

#![cfg(windows)]

#[cfg(test)]
#[path = "../../navak-mcp/src/upstream/oauth/tests/certificates.rs"]
mod test_certificates;

mod acp_agents;
mod agent_cli;
mod artifacts;
mod attachments;
mod bridge;
mod browser_stop;
mod commands;
mod compat;
mod desktop_policy;
mod devices;
mod engine;
mod error;
mod feed;
mod files;
mod gh;
mod git;
mod handler;
mod handoff;
mod history;
mod hook_guard;
mod instructions;
mod local_voice;
mod logging;
mod mcp;
mod mcp_approval;
mod mcp_claude_import;
mod mcp_edit;
mod mcp_outbox;
mod models;
mod notes;
mod notifier;
mod outbox;
mod outbox_exec;
mod permission_gate;
mod plugins;
mod preview_config;
mod protected;
mod providers;
mod rate_limits;
mod redact;
mod remote_http;
mod replies;
mod resource_feed;
mod reviews;
mod schedule;
mod search;
mod secrets;
mod session_filter;
mod signals;
mod skills;
mod startup;
mod summaries;
mod telegram;
mod terminals;
mod theme_peers;
mod tool_rules;
mod tray;
mod update;

pub use agent_cli::CODEX_PATH_ENV;
pub use engine::{Engine, EngineOptions, ShutdownHandle, run};
pub use error::EngineError;
pub use gh::GH_PATH_ENV;
pub use hook_guard::HOOK_ARGS;
pub use mcp::SECRET_PREFIX_ENV;
pub use tray::{MenuAction, TRAY_WINDOW_CLASS, TrayControl, TrayOutcome, TrayStatus};

/// Exit code of an engine that found another engine already running.
pub const EXIT_ALREADY_RUNNING: u8 = 3;

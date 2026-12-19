//! A client of the Agent Client Protocol, version 1: one path for every
//! agent that speaks ACP over stdio (OpenCode's `opencode acp`, Gemini CLI's
//! `gemini --acp` and others), so a new agent needs a command line, not an
//! adapter.
//!
//! ACP is JSON-RPC 2.0, one message per line. One process serves one Navak
//! session: `initialize`, then `session/new` (or `session/load`,
//! `session/resume`), then one `session/prompt` per turn, whose answer ends
//! the turn. Built from the ACP v1 schema and recordings of OpenCode 1.19.6
//! (`tests/fixtures/acp/`, `docs/protocol-acp.md`); unknown updates, fields
//! and stop reasons are tolerated, never fatal.
//!
//! Layers, from the wire up:
//! - [`wire`]: framing, prompt blocks, MCP servers, capabilities, stop
//!   reasons, token counts;
//! - [`config`]: the session's settings (models, modes) from `configOptions`;
//! - [`permission`]: `session/request_permission` and the answers to it;
//! - [`parse`]: `session/update` → [`parse::Output`];
//! - [`connection`]: the reader and writer tasks, request routing by id;
//! - `session` (Windows): the agent's process in its job object.

pub mod config;
pub mod connection;
pub mod parse;
pub mod permission;
#[cfg(any(windows, target_os = "linux"))]
pub mod session;
pub mod wire;

pub use config::{Category, Choice, ConfigOption, OptionValue, SessionConfig};
pub use connection::{
    Connection, DEFAULT_MAX_LINE_BYTES, OUTBOX_LINES, OpenedSession, Requester, STALLED,
};
pub use parse::{AgentCommand, Output, Translator};
pub use permission::{
    AnswerRefused, DecisionError, OptionKind, PermissionOption, PermissionRequest,
};
#[cfg(any(windows, target_os = "linux"))]
pub use session::{AcpSession, SpawnOptions, system_env};
pub use wire::{
    AgentCapabilities, ContextUsage, Cost, McpServer, StopReason, file_link_block, image_block,
    text_block,
};

pub use crate::codex::rpc::RpcId;

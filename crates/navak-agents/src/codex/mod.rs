//! Adapter for the Codex CLI through `codex app-server`.
//!
//! `codex app-server` speaks JSON-RPC over stdio, one JSON object per line
//! (see [`rpc`]). One process serves one Navak session: a thread
//! (`thread/start`, `thread/resume`), its turns (`turn/start`,
//! `turn/interrupt`) and the approval requests Codex puts to the user in
//! the middle of a turn ([`approval`]). The protocol is marked experimental
//! by Codex itself, so everything here is built from recordings of the
//! installed version (`tests/fixtures/codex/`, `docs/protocol-codex.md`) and
//! tolerates unknown messages and fields.
//!
//! Layers, from the wire up:
//! - [`rpc`]: framing, bounded line reading, ids;
//! - [`parse`]: notifications and server requests → [`parse::Output`];
//! - [`approval`]: approval requests, the answers to them and the refusal of
//!   everything else;
//! - [`connection`]: the reader and writer tasks, request routing by id;
//! - [`mcp`]: the MCP servers a thread has;
//! - [`limits`]: the account's subscription limits;
//! - `session`: the child process, streams and cancellation handle.

pub mod approval;
pub mod connection;
pub mod history;
pub mod limits;
pub mod locate;
pub mod mcp;
pub mod mode;
pub mod models;
pub mod parse;
pub mod provider;
pub mod rpc;
#[cfg(any(windows, target_os = "linux"))]
pub mod session;
mod wire;

pub use approval::{
    AnswerRefused, ApprovalKey, ApprovalKind, ApprovalRequest, Approvals, DecisionError,
};
pub use connection::{
    Connection, DEFAULT_MAX_LINE_BYTES, Requester, local_image_input, text_input,
};
pub use locate::{LocateEnv, locate, locate_with};
pub use mode::{Preset, UnknownPreset};
pub use parse::{Output, RequestAction, Translator};
pub use rpc::{Incoming, RpcError, RpcId, classify};
#[cfg(any(windows, target_os = "linux"))]
pub use session::{CodexSession, SpawnOptions};

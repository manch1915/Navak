//! Adapter for the Claude Code CLI (`claude`).
//!
//! The CLI runs as `claude -p --input-format stream-json --output-format stream-json
//! --verbose --include-partial-messages` and prints one JSON object per line. The
//! format is not fully documented, so the parser is built from real recordings
//! (see `tests/fixtures/claude/`) and tolerates unknown messages and fields.

pub mod answer;
pub mod commands;
pub mod doctor;
pub mod env;
pub mod history;
pub mod limits;
pub mod locate;
pub mod models;
pub mod modes;
pub mod parse;
pub mod provider_env;
#[cfg(any(windows, target_os = "linux"))]
pub mod session;
pub mod tasks;
pub mod tools;
pub mod transcript;
mod wire;

pub use doctor::{AuthStatus, DoctorReport, doctor};
pub use locate::{LocateEnv, locate, locate_with};
pub use parse::{
    Delivery, Output, ParseError, ToolRequest, UserAck, parse_line, parse_output_line,
    parse_output_value, parse_value,
};
#[cfg(any(windows, target_os = "linux"))]
pub use session::{
    ClaudeSession, Controls, PermissionMode, ShutdownOutcome, SpawnOptions, StderrTail, Terminator,
    UserBlock,
};

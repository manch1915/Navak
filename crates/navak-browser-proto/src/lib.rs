//! Browser bridge wire protocol. Command fragments are a transport envelope:
//! receivers only deliver the reconstructed command to the ordinary command handler.

pub mod chunks;
pub mod frame;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Correlation identifier echoed by the browser.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    /// A numeric identifier.
    Number(u64),
    /// An opaque identifier.
    Text(String),
}

impl Id {
    /// Fragment headers are small and numeric identifiers must survive JavaScript.
    pub fn fits_header(&self) -> bool {
        match self {
            Self::Number(n) => *n < (1 << 53),
            Self::Text(s) => !s.is_empty() && s.len() <= 128,
        }
    }
}

/// A command remains subject to the receiving extension's normal policy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Command {
    /// Identifier of the reply.
    pub id: Id,
    /// Session on whose behalf the engine issued the command.
    pub session: String,
    /// Existing bridge or browser method.
    pub method: String,
    /// Target tab, if the command acts on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<u32>,
    /// Method arguments.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

/// Core application messages. Host-local transport frames never enter this enum.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// Extension identification and optional transport capabilities.
    Hello {
        /// Bridge version.
        proto: u32,
        /// Installed extension version.
        ext_version: String,
        /// Browser family.
        browser: String,
        /// Omitted by older extensions.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
        /// Saved Stop reported during handshake. Older clients omit this field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stopped: Option<bool>,
    },
    /// Engine handshake.
    Welcome {
        /// Bridge version.
        proto: u32,
        /// Whether this browser is paired with the engine.
        paired: bool,
    },
    /// Engine command for an owning session.
    Cmd(Command),
    /// Reply to one command.
    Res {
        /// Original command identifier.
        id: Id,
        /// Whether the command succeeded.
        ok: bool,
        /// Returned value on success.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        /// Error object on failure.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Value>,
    },
    /// Browser event for a tab.
    Event {
        /// Tab that originated the event.
        tab: u32,
        /// Event kind.
        kind: String,
        /// Event-specific body.
        data: Value,
    },
    /// Stop browser actions.
    Stop {
        /// Scope of the stop.
        scope: String,
        /// Who initiated it.
        reason: String,
    },
    /// A current owner decision validated by the native host.
    Resume {
        /// The extension popup that authorized control.
        by: String,
    },
    /// Port keepalive.
    Ping {
        /// Returned in the pong.
        id: Id,
    },
}

use navak_core::{mcp::ServerName, model::SessionId};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// A session-local desktop reader selected by the engine after binding its IPC endpoint.
#[derive(Clone, PartialEq, Eq)]
pub struct DesktopMcp {
    name: ServerName,
    command: String,
    session: SessionId,
    pipe: String,
}

impl DesktopMcp {
    /// The caller supplies the installed executable, the bound pipe and the current session.
    pub fn new(name: ServerName, command: String, session: SessionId, pipe: String) -> Self {
        Self {
            name,
            command,
            session,
            pipe,
        }
    }

    /// A free tool-server name in the agent's own configuration.
    pub fn available_name(&self, prefix: &str, occupied: &BTreeSet<String>) -> String {
        let base = format!("{prefix}{}", self.name);
        let mut name = base.clone();
        let mut suffix = 2;
        while occupied.contains(&name) {
            name = format!("{base}-{suffix}");
            suffix += 1;
        }
        name
    }

    /// Both supported CLIs accept this stdio declaration. It carries no gateway bearer.
    pub fn descriptor(&self) -> Value {
        json!({
            "command": self.command,
            "args": ["desktop-mcp", "--session", self.session.as_str()],
            "env": {"NAVAK_PIPE": self.pipe}
        })
    }
}

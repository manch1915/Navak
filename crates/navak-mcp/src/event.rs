//! Notifications the gateway sends to the engine about its servers.

use navak_core::mcp::{QueuedCall, ServerName, ServerState};

/// Something changed about one server.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum GatewayEvent {
    /// The server moved to a new lifecycle state.
    StateChanged {
        /// Which server.
        server: ServerName,
        /// Its new state.
        state: ServerState,
    },
    /// The server's catalog was read or re-read.
    CatalogUpdated {
        /// Which server.
        server: ServerName,
        /// Tools it offers now.
        tool_count: u32,
    },
    /// The lease holder or the queue of a `serial` or `exclusive` server changed.
    QueueChanged {
        /// Which server.
        server: ServerName,
        /// Client holding an `exclusive` server, if any.
        holder: Option<String>,
        /// Waiting requests, oldest first.
        queue: Vec<QueuedCall>,
    },
}

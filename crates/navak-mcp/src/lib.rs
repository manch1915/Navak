//! Shared MCP gateway.
//!
//! Runs each configured MCP server once, inside the engine, and serves it to every agent
//! session at `http://127.0.0.1:<port>/<server>/mcp` over MCP streamable HTTP.
//!
//! - **Lazy.** `initialize` and every `*/list` are answered from a cached catalog, so a
//!   session that starts and lists tools starts no server. Calls start the server on demand;
//!   it stops again after its idle time. A gateway without calls holds no child process.
//! - **Contained.** Each stdio server runs in its own job object, started suspended, so
//!   stopping it (or the engine dying) ends its whole process tree, `npx` grandchildren
//!   included.
//! - **Stable address.** Client sessions belong to the gateway, not to the server: a server
//!   stopping and starting again is invisible to connected clients.
//! - **Guarded.** A credential per agent process that opens only the servers of its profile
//!   and carries its session's identity, an operator token per instance, a loopback-only
//!   listener and an `Origin` check.
//!
//! - **Checked.** With [`OutboundOptions::enabled`], every `tools/call` is classified by the
//!   outward action it takes and handed to an [`OutboundGate`] before it runs; a failure
//!   there refuses the call.
//!
//! Every upstream request goes through one function (`Slot::forward`), where the scheduler
//! for the `serial` and `exclusive` policies will sit.

mod approved;
mod artifacts;
mod audience;
mod calllog;
mod catalog;
mod claude;
mod config;
mod credential;
mod desktop;
mod edit;
mod error;
mod event;
mod front;
mod gateway;
mod grant;
mod import;
pub mod oauth;
mod outbound;
mod proxy;
mod redact;
mod registry;
mod schedule;
mod secret;
mod slot;
mod spec;
mod tls;
mod upstream;

pub use approved::{ApprovedCall, ApprovedError, DispatchPolicy, OUTBOX_CLIENT, PinnedTool};
pub use artifacts::{
    ArtifactBackend, ArtifactFuture, ArtifactRequest, ArtifactSession, ArtifactWritePermit,
    DeliveredPickReader, LocalPreview, NativeBrowser, NativeBrowserRequest, PendingSnapshot,
    PreviewPreset, PreviewTool, SnapshotArgs, SnapshotReply, snapshot_result_bytes,
    snapshot_result_json,
};
pub use calllog::{CallFilter, DEFAULT_MAX_LOG_BYTES};
pub use claude::{
    CLASH_SUFFIX, ClaudeMerge, ClaudePlan, ClaudeSources, ClaudeTexts, EnvLookup, MergeAction,
    MergedServer, NotImported, PROJECT_PROFILE_PREFIX, PlannedServer, merge_claude_import,
    merge_claude_import_with_store, plan_claude_import, plan_from_texts,
};
pub use config::{ClientMcpConfig, load_config, parse_config, save_config};
pub use credential::{CredentialSecrets, DEFAULT_PREFIX};
pub use desktop::{DesktopReadPermit, DesktopSlot};
pub use edit::{
    ConfigEdit, ConfigFingerprint, apply_edit, backup_path, check_profile_name, check_server_spec,
    fingerprint_file, is_setup_only_fingerprint_of, program_fingerprint, read_config_file,
    restore_backup, write_config_file,
};
pub use error::{Error, Result};
pub use event::GatewayEvent;
pub use front::ConnectionLimits;
pub use gateway::{
    ClientChange, DEFAULT_SESSION_KEEP_ALIVE, Gateway, GatewayOptions, ReloadReport, Supervision,
};
pub use grant::GrantId;
pub use import::{
    ImportPlan, ImportReport, ImportSource, ImportSources, ImportedSecret, OLD_PROXY_PORT,
    SourceKind, apply_import, import_from_files, plan_import,
};
pub use navak_outbox::{Class as OutboundClass, McpVerdict, OutboundCard};
pub use outbound::{
    AllowAll, DEFAULT_GATE_TIMEOUT, GateDecision, GateError, GateFuture, OutboundCall,
    OutboundGate, OutboundOptions, held_call_fingerprint, tool_fingerprint,
};
pub use rmcp::model::CallToolResult;
pub use secret::{MemorySecrets, NoSecrets, Secret, SecretError, SecretSink, SecretSource};
pub use spec::fetches_at_start;

/// Unix time in milliseconds.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

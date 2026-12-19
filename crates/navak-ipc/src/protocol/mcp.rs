//! Parameters and results of the `mcp.*` methods (added in protocol 1.3).
//!
//! Server state, call records and profiles reuse the contract types of
//! [`navak_core::mcp`]. Secret values travel in one direction only, client to
//! engine, inside [`SecretValue`], which never prints its content.

use std::fmt;

use navak_core::mcp::{Profile, ServerName, ServerSpec, ServerStatus};
use navak_core::model::SessionId;
use serde::{Deserialize, Serialize};

/// Parameters of methods that address one MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerRef {
    /// The server.
    pub server: ServerName,
}

/// Parameters of `mcp.release`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRelease {
    /// An `exclusive` server.
    pub server: ServerName,
    /// The client holding it: a Navak session id, or `anonymous`.
    pub client: String,
}

/// Default number of records `mcp.calls` returns.
pub const DEFAULT_CALLS_LIMIT: u32 = 50;

fn default_calls_limit() -> u32 {
    DEFAULT_CALLS_LIMIT
}

/// Parameters of `mcp.calls`. Every filter is optional; filters combine with AND.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCalls {
    /// Only calls to this server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerName>,
    /// Only calls from this client (a Navak session id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// Only calls that did not end `ok`.
    #[serde(default)]
    pub failures_only: bool,
    /// Most records to return, newest first.
    #[serde(default = "default_calls_limit")]
    pub limit: u32,
}

impl Default for McpCalls {
    fn default() -> Self {
        Self {
            server: None,
            client: None,
            failures_only: false,
            limit: DEFAULT_CALLS_LIMIT,
        }
    }
}

/// Parameters of `mcp.import`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpImport {
    /// Report what would be imported without writing `mcp.toml` or any secret.
    /// Required, so a hand-written request never imports by accident.
    pub dry_run: bool,
    /// Claude Code's `~/.claude.json`; the engine user's own file when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_json: Option<String>,
    /// Project `.mcp.json` files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_json: Vec<String>,
    /// The old `mcp-proxy` `config.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_proxy: Option<String>,
    /// Import everything Claude Code (and Codex) run, with their scopes: user-wide
    /// servers, enabled plugins, `~/.codex/config.toml`, and each project's servers into a
    /// `claude-<folder>` profile. `mcp_json` is ignored. Added in protocol 1.43; an older
    /// engine would ignore it and run the plain import, so the client refuses first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claude_code: bool,
    /// Echo the opaque token of a Claude Code preview to apply exactly that plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_token: Option<String>,
}

/// What an import of Claude Code's servers did with one server (protocol 1.43).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpImportAction {
    /// Added under its own name.
    Added,
    /// Added as `<name>-claude`: Navak has another server of that name.
    Renamed,
    /// Navak already has this definition; nothing changed.
    Present,
}

/// One server of an import of Claude Code's servers. Names only, never a value or a URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpImportedServer {
    /// Its name in Navak.
    pub name: ServerName,
    /// Its name in Claude Code's (or Codex's) configuration.
    pub source_name: String,
    /// Where it was found: a file, a plugin, a project.
    pub origin: String,
    /// `stdio` or `http`.
    pub transport: String,
    /// Profiles that serve it.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// What the import did.
    pub action: McpImportAction,
    /// Names of its secret variables and headers.
    #[serde(default)]
    pub secrets: Vec<String>,
}

/// A server an import left out, and why (protocol 1.43).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpNotImported {
    /// Its name in the source.
    pub name: String,
    /// Where it was found.
    pub origin: String,
    /// Why.
    pub reason: String,
}

/// A secret value sent to the engine by `mcp.secret.set`.
///
/// Serialized as a plain string; `Debug` prints a redaction, so logging a
/// call never reveals it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretValue(String);

impl SecretValue {
    /// Wraps a value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value, to hand to the secret store.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The value, moved out without a copy.
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(<redacted>)")
    }
}

/// Parameters of `mcp.secret.set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSecretSet {
    /// Server the secret belongs to.
    pub server: ServerName,
    /// Environment variable or header name.
    pub name: String,
    /// The value.
    pub value: SecretValue,
    /// The owner confirms the server's program, which was approved automatically (nothing
    /// named it when it was applied): without it such a server's secret is refused with
    /// `confirmation_required` naming the program. Added in protocol 1.37.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm: bool,
}

/// Parameters of `mcp.secret.remove`; also one entry of `mcp.secret.list`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct McpSecretName {
    /// Server the secret belongs to.
    pub server: ServerName,
    /// Environment variable or header name.
    pub name: String,
}

/// Parameters of `mcp.secret.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSecretList {
    /// Only secrets of this server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerName>,
}

/// Result of `mcp.status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpStatus {
    /// Base address of the gateway, `http://127.0.0.1:<port>`; servers are at
    /// `<address>/<server>/mcp`. Clients still need the per-run token, which
    /// is never reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Every served server, ordered by name.
    #[serde(default)]
    pub servers: Vec<ServerStatus>,
    /// Why `mcp.toml` could not be used: the gateway then keeps the last
    /// configuration that worked (none after a failed start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    /// Codex sessions with a live process, and how many MCP servers Codex
    /// loads there on its own (from its configuration, beside the session's
    /// profile, which it gets through the gateway). Those servers are not
    /// under Navak's control; only their number is reported. A session
    /// appears once the number is known. Empty and absent when there is none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub codex_unmanaged: Vec<CodexUnmanagedServers>,
}

/// One entry of [`McpStatus::codex_unmanaged`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexUnmanagedServers {
    /// The Codex session.
    pub session_id: SessionId,
    /// MCP servers of Codex's own configuration in its process.
    pub servers: u32,
}

/// Result of `mcp.reload`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpReloadSummary {
    /// Servers served now that were not before.
    #[serde(default)]
    pub added: Vec<ServerName>,
    /// Servers no longer served; they were stopped.
    #[serde(default)]
    pub removed: Vec<ServerName>,
    /// Servers whose settings changed; stopped, they start again on the next call.
    #[serde(default)]
    pub changed: Vec<ServerName>,
    /// Servers left untouched.
    #[serde(default)]
    pub unchanged: Vec<ServerName>,
    /// Servers whose program is not the one the owner approved for their name (a changed or
    /// new program) while an owner's tool rule allows them by name or secrets they list are
    /// stored under their name: kept as they were (one never approved is not served) until
    /// `mcp.reload` with `confirm`. Added in protocol 1.37.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<McpHeldServer>,
    /// Fingerprint of the file this reload read: what `confirm` sends back as `base` to
    /// approve the servers listed in `held`. Added in protocol 1.37; absent from older engines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}

/// A server a reload did not apply: what would carry over to its new program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpHeldServer {
    /// The server.
    pub server: ServerName,
    /// Ids of the owner's tool rules that allow it by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<String>,
    /// Names of the secrets stored for it that its new definition lists.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    /// The program in effect for the name before (command and arguments, or the URL), known
    /// secret values masked; absent for a server that was never approved. Added in 1.37.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_program: Option<String>,
    /// The program the file gives the name now, masked the same way. Added in 1.37.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_program: Option<String>,
}

/// Parameters of `mcp.reload` (added in protocol 1.37; before, it had none).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpReloadParams {
    /// Approve the servers the last reload held (`held` of its summary, also in
    /// `mcp.config`): their rules and secrets carry over to the new program. Needs `base`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm: bool,
    /// With `confirm`: the `fingerprint` of the summary that listed the held servers. Refused
    /// with `changed` if `mcp.toml` is no longer that file, so only what the owner saw is
    /// approved; servers held for another reason since stay held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// Result of `mcp.profiles`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpProfiles {
    /// Profile of sessions that do not choose one.
    pub default_profile: String,
    /// Every profile with its enabled servers, the built-in `all` first.
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

/// Result of `mcp.import`. Holds names only, never a value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpImportSummary {
    /// Whether nothing was written.
    pub dry_run: bool,
    /// An opaque token for confirming this Claude Code dry run in the same engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_token: Option<String>,
    /// Servers found in the sources, in source order.
    #[serde(default)]
    pub found: Vec<ServerName>,
    /// Servers added to `mcp.toml` (with `dry_run`: that would be added).
    #[serde(default)]
    pub added: Vec<ServerName>,
    /// Servers left out because `mcp.toml` already has that name.
    #[serde(default)]
    pub skipped: Vec<ServerName>,
    /// Secrets moved (or to be moved) into the Windows credential store.
    #[serde(default)]
    pub secrets: Vec<McpSecretName>,
    /// Everything skipped or suspicious, one line each.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// With `claude_code`: every server found, with its profiles (protocol 1.43).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<McpImportedServer>,
    /// With `claude_code`: servers left out, with the reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_imported: Vec<McpNotImported>,
    /// With `claude_code`: profiles created or extended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>,
}

// ----- writing the configuration, added in protocol 1.37 -----

/// A secret value given together with a server definition, for one name the definition lists
/// in `secret_env` or `secret_headers`. Stored like `mcp.secret.set`, never in `mcp.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSecretInput {
    /// The environment variable or header name.
    pub name: String,
    /// The value.
    pub value: SecretValue,
}

/// Parameters of `mcp.server.add` and `mcp.server.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSave {
    /// The whole definition. Secret values never go here: name them in `secret_env` /
    /// `secret_headers` and send the values in `secrets`.
    pub spec: ServerSpec,
    /// Secret values to store for names the definition lists.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<McpSecretInput>,
    /// The [`McpConfigView::fingerprint`] the change was made against. When given and
    /// `mcp.toml` is no longer that file, nothing is written (error `changed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The owner confirms that tool rules allowing this server by name may apply to the
    /// program the update gives it. Without it, an update that changes the program of a
    /// server such a rule names is refused (error `confirmation_required`) and nothing is
    /// written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_rules: bool,
    /// The owner confirms that secrets stored under this server's name may go to the
    /// program the change gives it. Without it, such a change while secrets are stored that
    /// `secrets` does not replace is refused (error `confirmation_required`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_secrets: bool,
}

/// Parameters of `mcp.server.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerRemove {
    /// The server.
    pub server: ServerName,
    /// As [`McpServerSave::base`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// Parameters of `mcp.profile.set`: creates the profile or replaces the one of that name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpProfileSet {
    /// The profile with all its servers.
    pub profile: Profile,
    /// As [`McpServerSave::base`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// Parameters of `mcp.profile.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpProfileRemove {
    /// The profile.
    pub name: String,
    /// As [`McpServerSave::base`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// Parameters of `mcp.session.profile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSessionProfile {
    /// The session.
    pub session_id: SessionId,
    /// Its new profile; `all` for every enabled server.
    pub profile: String,
}

/// Result of `mcp.config`: the configuration as written in `mcp.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfigView {
    /// Every server, disabled ones included, in file order. Values of `env`, `headers`
    /// and `args` are shown with known secret values masked.
    #[serde(default)]
    pub servers: Vec<ServerSpec>,
    /// The profiles of the file; the built-in `all` is not among them.
    #[serde(default)]
    pub profiles: Vec<Profile>,
    /// Profile of sessions that do not choose one.
    pub default_profile: String,
    /// What the file held when it was read; send it back as `base` with a change. While
    /// servers are held, the file that held them: `base` of `mcp.reload` with `confirm`.
    pub fingerprint: String,
    /// Why `mcp.toml` cannot be used; changes are refused until it is fixed by hand and
    /// reloaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    /// Servers the last reload (or the engine's start) held for confirmation; while there are
    /// any, the file is not fully in effect and changes are refused (`changed`) until
    /// `mcp.reload` with `confirm` and `base`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<McpHeldServer>,
}

/// When a running session gets a change of its servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpApply {
    /// In effect now in the running process: the agent was told to re-read its tool lists,
    /// servers it lost refuse its calls.
    Live,
    /// The agent cannot see this change while its process runs. The engine replaces the
    /// process before the next turn (a running turn finishes first; the queue and the
    /// conversation stay). Servers it lost refuse its calls already now.
    NextTurn,
    /// The session has no running process; it starts with its servers as they are then.
    NextStart,
}

/// How one session's servers changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSessionApplied {
    /// The session.
    pub session_id: SessionId,
    /// Its profile now.
    pub profile: String,
    /// Servers it may use now and could not before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<ServerName>,
    /// Servers it could use and may not now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<ServerName>,
    /// Servers it keeps whose definition changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<ServerName>,
    /// When the session gets the change.
    pub apply: McpApply,
}

/// Result of the methods that change `mcp.toml`, and the data of `mcp.config.changed`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfigApplied {
    /// What `mcp.toml` holds now.
    pub fingerprint: String,
    /// What the gateway changed.
    pub reload: McpReloadSummary,
    /// Every session with a running process whose servers changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<McpSessionApplied>,
}

/// One running session's MCP servers: an entry of `mcp.sessions` and the data of
/// `mcp.session.view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpSessionView {
    /// The session.
    pub session_id: SessionId,
    /// Its profile.
    pub profile: String,
    /// The servers it may use now.
    #[serde(default)]
    pub servers: Vec<ServerName>,
    /// The process will be replaced before the next turn so the agent sees servers it was
    /// not started with ([`McpApply::NextTurn`]); `false` again once the new process runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restart_pending: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_value_should_not_show_in_debug_output() {
        let set = McpSecretSet {
            server: ServerName::new("gh").unwrap_or_else(|e| panic!("{e}")),
            name: "TOKEN".to_owned(),
            value: SecretValue::new("hunter2-value"),
            confirm: false,
        };

        let debug = format!("{set:?}");

        assert!(!debug.contains("hunter2-value"), "{debug}");
    }
}

//! The MCP servers a session's process gets, behind a small trait.
//!
//! The engine implements [`McpProvider`] with the shared gateway; the manager
//! only knows that a process about to start asks for its servers (Claude
//! Code's `--mcp-config` values, or the servers and token of a Codex
//! process, [`CodexMcp`]) and gives them back when it is gone. Tests use a recording fake, so
//! no gateway has to run for the session logic to be tested.

mod desktop;
pub use desktop::DesktopMcp;

use crate::agent::BoxFuture;
use navak_core::model::Session;

/// Gives each agent process the MCP servers of its session.
pub trait McpProvider: Send + Sync + 'static {
    /// Prepares the MCP servers for a process of `session` that is about to
    /// start. The returned attachment lives exactly as long as that process:
    /// it is dropped once the process is gone (sleep, failure, deletion,
    /// engine shutdown) or when the start fails.
    ///
    /// # Errors
    /// A message for the user, e.g. an unknown profile. The session fails
    /// with it and no process is started.
    fn attach(&self, session: &Session) -> BoxFuture<'static, Result<McpAttachment, String>>;
}

/// What one agent process got from the [`McpProvider`].
///
/// Dropping it runs the provider's clean-up (removing a per-process file,
/// releasing what the session held), so it must outlive the process.
pub struct McpAttachment {
    mcp_config: Vec<String>,
    codex: Option<CodexMcp>,
    on_detach: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl McpAttachment {
    /// An attachment that adds these `--mcp-config` values (paths of JSON
    /// files or inline JSON). They come before the values of
    /// [`SpawnDefaults::mcp_config`](crate::SpawnDefaults::mcp_config), and
    /// the process runs with `--strict-mcp-config`.
    pub fn new(mcp_config: Vec<String>) -> Self {
        Self {
            mcp_config,
            codex: None,
            on_detach: None,
        }
    }

    /// An attachment for a Codex process: these servers, each passed with
    /// `-c mcp_servers.<name>={url, bearer_token_env_var}`, and the token in
    /// the process's environment.
    pub fn codex(servers: CodexMcp) -> Self {
        Self {
            mcp_config: Vec::new(),
            codex: Some(servers),
            on_detach: None,
        }
    }

    /// Runs `clean_up` when the attachment is dropped.
    #[must_use]
    pub fn on_detach(mut self, clean_up: impl FnOnce() + Send + Sync + 'static) -> Self {
        self.on_detach = Some(Box::new(clean_up));
        self
    }

    /// The `--mcp-config` values; none for a Codex process.
    pub fn mcp_config(&self) -> &[String] {
        &self.mcp_config
    }

    /// The servers of a Codex process, if it is one.
    pub fn codex_servers(&self) -> Option<&CodexMcp> {
        self.codex.as_ref()
    }
}

impl Drop for McpAttachment {
    fn drop(&mut self) {
        if let Some(clean_up) = self.on_detach.take() {
            clean_up();
        }
    }
}

impl std::fmt::Debug for McpAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Inline values may carry credentials; only their number is shown.
        f.debug_struct("McpAttachment")
            .field("mcp_config", &self.mcp_config.len())
            .field("codex", &self.codex)
            .finish_non_exhaustive()
    }
}

/// The MCP servers a Codex process gets: names and addresses, and the one
/// bearer token they all expect.
///
/// The token goes only into the process's environment. `Debug` leaves it
/// out, so the value cannot reach a log through this type.
#[derive(Clone, PartialEq, Eq)]
pub struct CodexMcp {
    servers: Vec<(String, String)>,
    token: String,
    pub(crate) desktop: Option<DesktopMcp>,
    pub(crate) preview_servers: Vec<String>,
}

impl CodexMcp {
    /// Servers as `(name, url)` and their bearer token.
    pub fn new(servers: Vec<(String, String)>, token: String) -> Self {
        Self {
            servers,
            token,
            desktop: None,
            preview_servers: Vec::new(),
        }
    }

    /// Marks the server that the gateway attached as its own local preview endpoint.
    #[must_use]
    pub fn with_preview_server(mut self, name: Option<&str>) -> Self {
        if let Some(name) = name
            && !self.preview_servers.iter().any(|s| s == name)
        {
            self.preview_servers.push(name.to_owned());
        }
        self
    }

    /// Adds the local reader for an interactive session.
    #[must_use]
    pub fn with_desktop(mut self, desktop: Option<DesktopMcp>) -> Self {
        self.desktop = desktop;
        self
    }

    /// The servers as `(name, url)`.
    pub fn servers(&self) -> &[(String, String)] {
        &self.servers
    }

    /// The bearer token; only for the process's environment.
    pub fn expose_token(&self) -> &str {
        &self.token
    }
}

impl std::fmt::Debug for CodexMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.servers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("CodexMcp")
            .field("servers", &names)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_of_codex_servers_should_leave_the_token_out() {
        let servers = CodexMcp::new(
            vec![("docs".to_owned(), "http://127.0.0.1:1/docs/mcp".to_owned())],
            "token-value-9f1c".to_owned(),
        );
        let shown = format!("{:?}", McpAttachment::codex(servers));

        assert!(
            shown.contains("docs") && !shown.contains("token-value-9f1c"),
            "{shown}"
        );
    }
}

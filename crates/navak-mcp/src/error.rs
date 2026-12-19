//! The error type of the gateway.

use std::path::PathBuf;

use navak_core::mcp::{ConfigError, ServerName};

/// Convenience alias for results produced by this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything the gateway can refuse or fail with.
///
/// No variant carries a secret value: secrets are referred to by name only.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The configuration cannot work.
    #[error("invalid gateway configuration: {0}")]
    InvalidConfig(String),

    /// The HTTP listener could not be bound.
    #[error("could not listen on {addr}: {source}")]
    Bind {
        /// The address that was asked for.
        addr: std::net::SocketAddr,
        /// What the OS reported.
        #[source]
        source: std::io::Error,
    },

    /// No enabled server has this name.
    #[error("unknown MCP server {0}")]
    UnknownServer(ServerName),

    /// The server process could not be started.
    #[error("could not start {program}: {source}")]
    Spawn {
        /// The program that was run.
        program: String,
        /// What the OS reported.
        #[source]
        source: std::io::Error,
    },

    /// The server's process tree could not be put into a job object.
    #[error("could not contain the server's process tree: {0}")]
    Job(#[source] navak_win::Error),

    /// The secret store failed.
    #[error("could not read secret {name} of server {server}: {message}")]
    Secret {
        /// Server the secret belongs to.
        server: ServerName,
        /// Name of the secret (never its value).
        name: String,
        /// What the store reported.
        message: String,
    },

    /// A secret the server needs is not in the store.
    #[error("secret {name} of server {server} is not set")]
    MissingSecret {
        /// Server the secret belongs to.
        server: ServerName,
        /// Name of the secret.
        name: String,
    },

    /// A header name or non-secret value is not valid in HTTP.
    #[error("invalid HTTP header {0}")]
    InvalidHeader(String),

    /// The MCP handshake with the server failed.
    #[error("could not connect to MCP server {server}: {message}")]
    Connect {
        /// Server that failed.
        server: ServerName,
        /// Description of the failure.
        message: String,
    },

    /// The server did not finish its handshake in time.
    #[error("MCP server {0} did not answer the handshake in time")]
    ConnectTimeout(ServerName),

    /// A request to the server failed.
    #[error("request to MCP server {server} failed: {message}")]
    Upstream {
        /// Server that failed.
        server: ServerName,
        /// Description of the failure.
        message: String,
    },

    /// Reading or writing the catalog cache failed.
    #[error("catalog cache of {server}: {source}")]
    Catalog {
        /// Server whose catalog failed.
        server: ServerName,
        /// The I/O or format error.
        #[source]
        source: std::io::Error,
    },

    /// The gateway is shutting down and accepts no more work.
    #[error("the MCP gateway is shutting down")]
    ShuttingDown,

    /// The server is being replaced or removed by a reload; a retry reaches its new version.
    #[error(
        "MCP server {0} is being reloaded with a changed definition; the request was not sent. \
         Try again in a moment"
    )]
    Reloading(ServerName),

    /// The server was removed from the configuration (or disabled) by a reload.
    #[error("MCP server {0} was removed from the MCP configuration")]
    Removed(ServerName),

    /// The program of a stdio server, or a file its arguments name, is not what it was when
    /// its definition was applied: it is not started until a reload judges it again.
    #[error(
        "MCP server {0} was not started: its program or a script it runs changed since its \
         setup was applied. Reload the MCP configuration to review and confirm it"
    )]
    ProgramChanged(ServerName),

    /// The configuration is inconsistent.
    #[error(transparent)]
    Config(#[from] ConfigError),

    /// A configuration or import file could not be read or written.
    #[error("{path}: {source}")]
    File {
        /// The file.
        path: PathBuf,
        /// What the OS reported.
        #[source]
        source: std::io::Error,
    },

    /// A configuration or import file is malformed.
    #[error("{path}: {message}")]
    Parse {
        /// The file, or a description of the source.
        path: PathBuf,
        /// What is wrong.
        message: String,
    },

    /// The client cancelled while the request was waiting.
    #[error("request cancelled")]
    Cancelled,

    /// The server keeps failing and its next start attempt is too far away to wait for.
    #[error(
        "MCP server {server} is failing and will be tried again in {retry_in_seconds}s;          last error: {last_error}"
    )]
    Backoff {
        /// Server that is failing.
        server: ServerName,
        /// Seconds until the next attempt.
        retry_in_seconds: u64,
        /// Why it failed last time.
        last_error: String,
    },

    /// A change to the configuration is not accepted: a name, a definition or a value.
    #[error("{0}")]
    Edit(String),

    /// A change clashes with the configuration as it is: a duplicate name, or a server a
    /// profile still names.
    #[error("{0}")]
    EditConflict(String),

    /// The configuration file changed on disk since it was read (by hand, or by another
    /// program); nothing was written. Reload it and make the change again.
    #[error(
        "{} was changed on disk since Navak read it, or a reload held servers for \
         confirmation; nothing was written. Reload the MCP configuration (`navak mcp reload`; \
         `--confirm` if it holds servers) to take the edit in, then repeat the change",
        .0.display()
    )]
    FileChanged(PathBuf),

    /// Writing a secret to the store failed.
    #[error("could not store secret {name} of server {server}: {message}")]
    SecretWrite {
        /// Server the secret belongs to.
        server: ServerName,
        /// Name of the secret (never its value).
        name: String,
        /// What the store reported.
        message: String,
    },
}

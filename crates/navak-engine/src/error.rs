//! Why the engine could not start or had to stop.

/// Everything that stops the engine from starting or serving.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// Another engine owns the pipe. Nothing was touched.
    #[error("a Navak engine is already running (pipe {pipe})")]
    AlreadyRunning {
        /// The pipe name.
        pipe: String,
    },

    /// The configuration file could not be read or is invalid.
    #[error("cannot load the configuration: {0}")]
    Config(#[source] navak_core::Error),

    /// File logging could not be started.
    #[error("cannot start logging: {0}")]
    Logging(#[source] navak_core::Error),

    /// The async runtime could not be built.
    #[error("cannot start the async runtime: {0}")]
    Runtime(#[source] std::io::Error),

    /// The data directory could not be created.
    #[error("cannot create the data directory {path}: {source}")]
    DataDir {
        /// The directory.
        path: String,
        /// The operating-system error.
        source: std::io::Error,
    },

    /// The pipe could not be created or stopped accepting clients.
    #[error(transparent)]
    Pipe(navak_ipc::ServeError),

    /// The database could not be opened.
    #[error("cannot open the database: {0}")]
    Store(#[source] navak_store::Error),

    /// The engine could not load every value required for text masking.
    #[error("cannot load all masking credentials ({0})")]
    CredentialsUnavailable(&'static str),

    /// The owner stopped the diagnostic endpoint before normal startup.
    #[error("shutdown requested while waiting for credentials")]
    StartupStopped,

    /// The MCP gateway could not start.
    #[error("cannot start the MCP gateway: {0}")]
    Mcp(#[source] navak_mcp::Error),

    /// The session manager refused to start.
    #[error("cannot start the session manager: {0}")]
    Sessions(#[source] navak_sessions::Error),

    /// A background task of the engine failed.
    #[error("an engine task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

impl From<navak_ipc::ServeError> for EngineError {
    fn from(error: navak_ipc::ServeError) -> Self {
        match error {
            navak_ipc::ServeError::AlreadyRunning { pipe } => Self::AlreadyRunning { pipe },
            other => Self::Pipe(other),
        }
    }
}

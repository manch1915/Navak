//! The error type shared by the foundation crate.

use std::path::PathBuf;

/// Convenience alias for results produced by this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything that can go wrong in the foundation layer.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file or directory could not be read, written or created.
    #[error("{action} {}: {source}", path.display())]
    Io {
        /// What was being attempted, phrased as a verb: "read", "create".
        action: &'static str,
        /// The path the operation was aimed at.
        path: PathBuf,
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },

    /// A required environment variable is missing, so a standard directory cannot be resolved.
    #[error("environment variable {0} is not set")]
    MissingEnv(&'static str),

    /// The configuration file is not valid TOML.
    #[error("configuration is not valid TOML: {0}")]
    ConfigSyntax(#[from] toml::de::Error),

    /// The configuration was written by a newer Navak and cannot be downgraded.
    #[error("configuration schema {found} is newer than the supported {supported}")]
    ConfigTooNew {
        /// Schema version found in the file.
        found: u32,
        /// Newest schema version this build understands.
        supported: u32,
    },

    /// The configuration is valid TOML but does not match the schema.
    #[error("configuration is invalid: {0}")]
    ConfigInvalid(String),

    /// The configuration could not be serialized back to TOML.
    #[error("configuration could not be serialized: {0}")]
    ConfigSerialize(#[from] toml::ser::Error),

    /// The logging backend could not be started.
    #[error("logging could not be initialized: {0}")]
    Logging(String),
}

impl Error {
    /// Wraps an I/O error with the action and path it belongs to.
    pub fn io(action: &'static str, path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            action,
            path: path.into(),
            source,
        }
    }
}

//! The error type of the crate.

use std::path::PathBuf;

/// Everything that can go wrong in this crate.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Reading or writing a file or folder failed.
    #[error("{path}: {source}")]
    Io {
        /// The file or folder.
        path: PathBuf,
        /// What the system said.
        #[source]
        source: std::io::Error,
    },
    /// The folder has no `SKILL.md` at its top.
    #[error("no SKILL.md in {0}")]
    MissingSkillMd(PathBuf),
    /// A relative path could leave its folder or is not a valid Windows name.
    #[error("unsafe path {path:?}: {reason}")]
    UnsafePath {
        /// The path as given.
        path: String,
        /// Why it was refused.
        reason: &'static str,
    },
    /// A size or count limit was exceeded.
    #[error("limit exceeded: {0}")]
    Limit(String),
    /// A settings file could not be read as JSON or TOML, or has an unexpected shape.
    #[error("settings file: {0}")]
    Settings(String),
    /// A settings file is a link that cannot be written through; nothing was written.
    #[error("{path}: {reason}")]
    LinkedFile {
        /// The settings file.
        path: PathBuf,
        /// Why it was refused.
        reason: &'static str,
    },
    /// The file changed on disk after it was read; nothing was written.
    #[error("{0} changed since it was read")]
    Conflict(PathBuf),
    /// The HTTP request failed before a status arrived.
    #[error("network: {0}")]
    Network(String),
    /// The server answered with a status other than 200.
    #[error("HTTP status {0}")]
    Status(u16),
    /// A catalog address or answer was not acceptable.
    #[error("catalog: {0}")]
    Catalog(String),
    /// The target skill folder exists and overwriting was not asked for.
    #[error("{0} already exists")]
    AlreadyExists(PathBuf),
    /// Replacing a skill failed and its previous version could not be put back; it is kept
    /// at `kept` and is not removed by `cleanup_leftovers`.
    #[error("could not replace {target}: {source}; the previous version is kept at {kept}")]
    RestoreFailed {
        /// The skill folder, now missing.
        target: PathBuf,
        /// Where the previous version is.
        kept: PathBuf,
        /// Why the new version could not be moved in.
        #[source]
        source: std::io::Error,
    },
    /// The staged files no longer match the hash that was shown.
    #[error("staged files changed after they were checked")]
    HashMismatch,
    /// A skill name is not usable as a folder name or a settings key.
    #[error("invalid skill name {name:?}: {reason}")]
    InvalidName {
        /// The name as given.
        name: String,
        /// Why it was refused.
        reason: &'static str,
    },
    /// A commit id is not a full hexadecimal object id.
    #[error("invalid commit id {0:?}")]
    InvalidCommit(String),
    /// The scan rules could not be loaded.
    #[error("scan rules: {0}")]
    Rules(String),
}

/// A result with this crate's [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

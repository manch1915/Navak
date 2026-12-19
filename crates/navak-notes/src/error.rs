//! The crate's error type.

use std::io;
use std::path::PathBuf;

/// Why reading or saving a file failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The file changed on disk since it was read (or appeared, when it was expected to be
    /// new); nothing was written.
    #[error("{0} changed on disk since it was read")]
    Conflict(PathBuf),
    /// The path leaves the folders the operation may touch, or names something that is not
    /// allowed there (a link, a device name, a parent step).
    #[error("{path} is not allowed: {reason}")]
    PathNotAllowed {
        /// The path as given.
        path: PathBuf,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// The file is larger than the limit for this operation.
    #[error("{path} is {size} bytes, over the limit of {limit}")]
    TooLarge {
        /// The file.
        path: PathBuf,
        /// Its size in bytes.
        size: u64,
        /// The limit in bytes.
        limit: u64,
    },
    /// The file is not valid UTF-8 text.
    #[error("{0} is not UTF-8 text")]
    NotUtf8(PathBuf),
    /// The file does not exist.
    #[error("{0} does not exist")]
    NotFound(PathBuf),
    /// A note title or text that cannot be used.
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    /// Any other input or output failure.
    #[error("{path}: {source}")]
    Io {
        /// The path being read or written.
        path: PathBuf,
        /// The underlying failure.
        #[source]
        source: io::Error,
    },
}

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        let path = path.into();
        if source.kind() == io::ErrorKind::NotFound {
            Self::NotFound(path)
        } else {
            Self::Io { path, source }
        }
    }

    pub(crate) fn not_allowed(path: impl Into<PathBuf>, reason: &'static str) -> Self {
        Self::PathNotAllowed {
            path: path.into(),
            reason,
        }
    }
}

//! The one error type of the crate.
//!
//! Error text never carries a file name or a full path: callers log it, and the names come
//! from the user's project.

use std::io;

/// Everything that can go wrong in this crate.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A relative path from outside failed validation; nothing was opened.
    #[error("invalid path: {0}")]
    InvalidPath(&'static str),
    /// The project root is not an existing local directory.
    #[error("invalid root: {0}")]
    InvalidRoot(&'static str),
    /// A part of the path is a symbolic link or a junction; links are never followed.
    #[error("the path goes through a link, which is not followed")]
    Link,
    /// Nothing exists at the path.
    #[error("not found")]
    NotFound,
    /// The path names a file where a directory is needed.
    #[error("not a directory")]
    NotADirectory,
    /// The path names a directory or something other than a plain file.
    #[error("not a regular file")]
    NotAFile,
    /// Windows refused access.
    #[error("access denied")]
    Denied,
    /// The file is larger than the limit given in [`crate::ReadOptions`].
    #[error("file of {len} bytes is over the limit of {max} bytes")]
    TooLarge {
        /// Size of the file.
        len: u64,
        /// The limit.
        max: u64,
    },
    /// The cursor did not come from [`crate::list`].
    #[error("invalid cursor")]
    InvalidCursor,
    /// Starting or changing a watch failed.
    #[error("watch: {0}")]
    Watch(String),
    /// Any other file system error.
    #[error("{op}: {source}")]
    Io {
        /// What was being done, for example `"list"` or `"read"`.
        op: &'static str,
        /// The OS error.
        #[source]
        source: io::Error,
    },
}

impl Error {
    /// Maps an OS error, turning the common kinds into their own variants.
    pub(crate) fn io(op: &'static str, source: io::Error) -> Self {
        match source.kind() {
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::PermissionDenied => Self::Denied,
            io::ErrorKind::NotADirectory => Self::NotADirectory,
            _ => Self::Io { op, source },
        }
    }
}

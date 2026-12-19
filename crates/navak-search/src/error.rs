//! Errors of the search index.
//!
//! Messages never hold a path, a project name or the text of a query: tantivy's own
//! errors can carry file paths and query patterns, so they are sorted into the kinds
//! below and their text is dropped.

use std::io;

use tantivy::TantivyError;
use tantivy::directory::error::{LockError, OpenDirectoryError, OpenReadError, OpenWriteError};

/// What went wrong with the search index.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SearchError {
    /// A masking transaction requires recovery before the index can answer.
    #[error("{0}")]
    MaskingIncomplete(&'static str),
    /// The folder holds an index of another schema version.
    #[error(
        "the search index has schema version {found}, this build uses {expected}: rebuild the index"
    )]
    SchemaVersion {
        /// Version written in the folder.
        found: u32,
        /// Version this build writes.
        expected: u32,
    },
    /// The folder is not empty and holds no Navak search index.
    #[error("the index folder holds files that are not a Navak search index")]
    Foreign,
    /// The index files are damaged or written by an incompatible tantivy: rebuild.
    #[error("the search index is damaged or unreadable: rebuild the index")]
    Corrupt,
    /// Another writer (usually another process) holds the index lock.
    #[error("another process is writing to the search index")]
    Locked,
    /// The disk is full.
    #[error("not enough disk space for the search index")]
    DiskFull,
    /// Any other input or output failure.
    #[error("search index input or output failed: {0}")]
    Io(io::ErrorKind),
    /// A failure inside the search engine that is none of the above.
    #[error("search engine error: {0}")]
    Engine(&'static str),
}

/// Result of the search index.
pub type Result<T> = std::result::Result<T, SearchError>;

fn is_disk_full(e: &io::Error) -> bool {
    // ERROR_HANDLE_DISK_FULL (39), ERROR_DISK_FULL (112); ENOSPC (28) elsewhere.
    matches!(e.kind(), io::ErrorKind::StorageFull)
        || matches!(e.raw_os_error(), Some(39 | 112))
        || (cfg!(unix) && e.raw_os_error() == Some(28))
}

impl From<&io::Error> for SearchError {
    fn from(e: &io::Error) -> Self {
        if is_disk_full(e) {
            Self::DiskFull
        } else if e.kind() == io::ErrorKind::InvalidData {
            Self::Corrupt
        } else {
            Self::Io(e.kind())
        }
    }
}

impl From<io::Error> for SearchError {
    fn from(e: io::Error) -> Self {
        Self::from(&e)
    }
}

impl From<TantivyError> for SearchError {
    fn from(e: TantivyError) -> Self {
        match e {
            TantivyError::IoError(io) => Self::from(&*io),
            TantivyError::LockFailure(LockError::LockBusy, _) => Self::Locked,
            TantivyError::LockFailure(LockError::IoError(io), _) => Self::from(&*io),
            TantivyError::OpenDirectoryError(d) => match d {
                OpenDirectoryError::DoesNotExist(_) => Self::Io(io::ErrorKind::NotFound),
                OpenDirectoryError::NotADirectory(_) => Self::Foreign,
                OpenDirectoryError::FailedToCreateTempDir(io)
                | OpenDirectoryError::IoError { io_error: io, .. } => Self::from(&*io),
            },
            TantivyError::OpenReadError(r) => match r {
                OpenReadError::FileDoesNotExist(_) | OpenReadError::IncompatibleIndex(_) => {
                    Self::Corrupt
                }
                OpenReadError::IoError { io_error, .. } => Self::from(&*io_error),
            },
            TantivyError::OpenWriteError(w) => match w {
                OpenWriteError::FileAlreadyExists(_) => Self::Corrupt,
                OpenWriteError::IoError { io_error, .. } => Self::from(&*io_error),
            },
            TantivyError::DataCorruption(_)
            | TantivyError::IncompatibleIndex(_)
            | TantivyError::DeserializeError(_)
            | TantivyError::FieldNotFound(_)
            | TantivyError::SchemaError(_)
            | TantivyError::IndexAlreadyExists => Self::Corrupt,
            TantivyError::Poisoned => Self::Engine("a lock was poisoned"),
            TantivyError::ErrorInThread(_) => Self::Engine("an indexing thread failed"),
            TantivyError::SystemError(_) => Self::Engine("system error"),
            TantivyError::InvalidArgument(_) => Self::Engine("invalid argument"),
            _ => Self::Engine("internal error"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_full_disk_is_named() {
        let full = io::Error::from_raw_os_error(112);
        assert!(matches!(SearchError::from(&full), SearchError::DiskFull));
        let full = TantivyError::IoError(Arc::new(io::Error::from_raw_os_error(39)));
        assert!(matches!(SearchError::from(full), SearchError::DiskFull));
        let full = io::Error::from(io::ErrorKind::StorageFull);
        assert!(matches!(SearchError::from(full), SearchError::DiskFull));
    }

    #[test]
    fn messages_hold_no_paths() {
        let e = TantivyError::OpenWriteError(OpenWriteError::IoError {
            io_error: Arc::new(io::Error::other("boom")),
            filepath: "C:\\Users\\someone\\secret-project\\x".into(),
        });
        let text = SearchError::from(e).to_string();
        assert!(!text.contains("secret-project"), "{text}");
    }
}

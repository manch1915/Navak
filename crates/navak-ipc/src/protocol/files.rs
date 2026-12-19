//! The file tree of a session's folder: listing, reading and watching. Added in protocol 1.18.
//!
//! Every `files.*` method names a session, never a folder: paths are relative to the
//! session's working tree (its worktree, or its `cwd`), so a client cannot point the engine
//! anywhere else. A path is `/`-separated (`\` reads the same); the empty path is the folder
//! itself. Links and junctions are shown but never followed.

use navak_core::model::SessionId;
use serde::{Deserialize, Serialize};

/// Entries per `files.list` page when `limit` is absent.
pub const DEFAULT_FILES_PAGE: u32 = 200;
/// Largest `files.list` page; a larger `limit` is cut to it.
pub const MAX_FILES_PAGE: u32 = 2000;
/// Bytes per `files.read` page when `page_bytes` is absent.
pub const DEFAULT_READ_PAGE_BYTES: u32 = 256 * 1024;
/// Largest `files.read` page: escaped as JSON (or as base64) it stays far below a frame.
pub const MAX_READ_PAGE_BYTES: u32 = 1024 * 1024;

/// Parameters of `files.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesList {
    /// The session whose folder is listed.
    pub session_id: SessionId,
    /// The directory, relative to the folder; empty for the folder itself.
    #[serde(default)]
    pub path: String,
    /// `next_cursor` of the previous page; absent for the first page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Page size, at most [`MAX_FILES_PAGE`]; absent: [`DEFAULT_FILES_PAGE`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// What an entry of a directory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    /// A directory.
    Dir,
    /// A regular file.
    File,
    /// A symbolic link to a file; not followed.
    Link,
    /// A symbolic link or junction to a directory; not followed.
    DirLink,
    /// A kind this build does not know.
    #[serde(other)]
    Other,
}

/// The git state of a path, one word for the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileMark {
    /// Content changed (staged or not).
    Modified,
    /// Added to the index.
    Added,
    /// Deleted.
    Deleted,
    /// Renamed; the mark is on the new path.
    Renamed,
    /// Copied; the mark is on the new path.
    Copied,
    /// The kind of file changed.
    TypeChanged,
    /// Not tracked.
    Untracked,
    /// Part of an unresolved merge.
    Conflicted,
    /// A mark this build does not know.
    #[serde(other)]
    Other,
}

/// One entry of a directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileNode {
    /// The entry's name.
    pub name: String,
    /// Its path from the session's folder, `/`-separated.
    pub path: String,
    /// Directory, file or link.
    pub kind: FileKind,
    /// Size in bytes, for files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Git ignore rules exclude it (or a directory above it).
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignored: bool,
    /// Its git state; absent when unchanged or outside a repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<FileMark>,
    /// For directories: some path below it has a git mark.
    #[serde(default, skip_serializing_if = "is_false")]
    pub marks_inside: bool,
}

/// Result of `files.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListing {
    /// The session's folder, as the engine resolved it.
    pub root: String,
    /// The directory listed, as asked.
    pub path: String,
    /// Entries of this page: directories first, then by name.
    pub nodes: Vec<FileNode>,
    /// Pass it as `cursor` for the next page; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Entries in the whole directory.
    pub total: u64,
    /// The directory had more entries than the engine reads (100 000).
    #[serde(default)]
    pub truncated: bool,
    /// Entries left out because their names are not valid Unicode.
    #[serde(default)]
    pub skipped: u64,
    /// Whether git marks were filled in: false outside a repository or when git failed.
    #[serde(default)]
    pub git: bool,
}

/// Parameters of `files.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesRead {
    /// The session whose folder holds the file.
    pub session_id: SessionId,
    /// The file, relative to the folder.
    pub path: String,
    /// Byte offset to start at: `0` or a `next_offset` of the previous page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    /// Bytes per page, at most [`MAX_READ_PAGE_BYTES`]; absent:
    /// [`DEFAULT_READ_PAGE_BYTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_bytes: Option<u32>,
}

/// The text encoding of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileEncoding {
    /// UTF-8 without a BOM.
    Utf8,
    /// UTF-8 with a BOM.
    Utf8Bom,
    /// UTF-16 little-endian, with a BOM.
    Utf16Le,
    /// UTF-16 big-endian, with a BOM.
    Utf16Be,
    /// An encoding this build does not know.
    #[serde(other)]
    Other,
}

/// What a page of a file holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileContent {
    /// Decoded text.
    Text {
        /// Encoding of the file.
        encoding: FileEncoding,
        /// The text of this page, BOM left out.
        text: String,
        /// Some bytes were not valid in the encoding and became `U+FFFD`.
        #[serde(default, skip_serializing_if = "is_false")]
        lossy: bool,
    },
    /// Raw bytes of a file that is not text.
    Binary {
        /// The bytes of this page, base64-encoded.
        data: String,
    },
}

/// Result of `files.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePage {
    /// The file, as asked.
    pub path: String,
    /// Where the page actually starts (past a BOM, or at a character start).
    pub offset: u64,
    /// Offset of the next page; absent when this page reaches the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
    /// Size of the whole file when it was opened.
    pub len: u64,
    /// What was read.
    pub content: FileContent,
}

/// Parameters of `files.watch` and `files.unwatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesWatch {
    /// The session whose folder holds the directory.
    pub session_id: SessionId,
    /// The directory, relative to the folder; empty for the folder itself.
    #[serde(default)]
    pub path: String,
}

// `skip_serializing_if` passes a reference.
fn is_false(value: &bool) -> bool {
    !*value
}

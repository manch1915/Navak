//! The file tree of a project: listing, watching and reading files below one root.
//!
//! Everything starts from a [`Root`] (an absolute local directory) and a [`RelPath`] below
//! it. Relative paths come from outside (a client asks for them), so they are checked as
//! text and then walked part by part; nothing outside the root is ever opened, and links and
//! junctions are reported but never followed.
//!
//! - [`list`]: one directory in pages, directories first, with ignore rules (`.gitignore`
//!   and friends, through the `ignore` crate) and the caller's [`GitMarks`].
//! - [`Watcher`]: changes in the directories open in the tree, merged for [`DEBOUNCE`], a
//!   [`Change::Rescan`] when too much changed or events were lost; holds nothing while
//!   nothing is watched.
//! - [`read`]: a file in pages with a size limit; text (UTF-8, UTF-16 with a BOM) or binary.
//!
//! Git status itself and opening a file in an external editor are not part of this crate.

#![warn(missing_docs)]

mod error;
mod list;
mod path;
mod read;
mod watch;

#[cfg(test)]
mod containment_tests;

pub use error::Error;
pub use list::{
    Cursor, DEFAULT_PAGE, GitMarks, IGNORE_WALK_BUDGET, MAX_DIR_ENTRIES, MAX_IGNORE_DEPTH,
    MAX_PAGE, Node, NodeKind, Page, list,
};
pub use path::{HeldRoot, MAX_NAME_LEN, MAX_REL_PATH_LEN, PinnedLocalFile, RelPath, Root};
pub use read::{
    Content, DEFAULT_MAX_FILE_BYTES, DEFAULT_PAGE_BYTES, Encoding, FilePage, MAX_PAGE_BYTES,
    MIN_PAGE_BYTES, ReadOptions, SNIFF_BYTES, read,
};
pub use watch::{Change, DEBOUNCE, MAX_NAMES_PER_DIR, MAX_WATCHED, Sink, Watcher};

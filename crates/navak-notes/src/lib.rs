//! Agent instruction files and a folder of markdown memory notes.
//!
//! Two screens are built on this crate; it has no engine, window or async of its own and
//! reads only the paths it is given.
//!
//! - [`instructions`]: which instruction files (`CLAUDE.md`, `AGENTS.md` and friends) Claude
//!   Code or Codex loads for a folder, in which order and when ([`instructions::resolve`]);
//!   the merged text the agent gets, with the source of every piece, expanded `@` imports,
//!   stripped HTML comments and the cut-off point ([`instructions::preview`]); reading and
//!   saving one file ([`instructions::read_file`], [`instructions::save_file`]).
//! - [`memory`]: notes in the Basic Memory format (front matter, observations, relations,
//!   `[[wikilinks]]`): walking a folder with limits, a plain search that an index can
//!   replace, creating and editing notes without losing front matter fields, drafts that
//!   reach the disk only when committed, and a read-only list of the agents' own memory
//!   files.
//!
//! Every write is atomic (a temporary file in the same folder, then a rename), refuses to
//! leave the folders it was given, and goes through only if the file on disk still has the
//! [`Fingerprint`] the caller read. Line endings and a byte order mark are kept as found.

#![warn(missing_docs)]

mod error;
mod filter;
mod frontmatter;
pub mod instructions;
pub mod memory;
mod text;

pub use error::Error;
pub use filter::{NoFilter, Replacement, TextFilter};
pub use frontmatter::{Field, FrontMatter, Value};
pub use text::{Fingerprint, LineEnding, TextDoc};

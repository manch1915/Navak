//! Skills of Claude Code and Codex: reading, checking, listing, switching and installing.
//!
//! A skill is a folder with a `SKILL.md` (YAML front matter between `---` lines, then a
//! markdown body) and any files next to it. This crate never runs anything from a skill.
//!
//! - [`skill`] parses a skill folder into a [`Skill`]: front matter fields that matter for
//!   the screen, the file list with sizes, and [`ParseNote`]s for whatever was malformed.
//!   Broken YAML, missing fields, huge files and text that is not UTF-8 give notes, not
//!   errors.
//! - [`scan`] looks for risky content ([`Finding`]s with a [`Severity`], file, line and a
//!   short excerpt): scripts and binaries, commands run when Claude Code loads a skill,
//!   `allowed-tools`, `hooks`, `shell`, a plugin manifest in the folder, network
//!   addresses, secrets and sign-in files, writes to rule and memory files, invisible and
//!   bidirectional characters, HTML comments, long base64 runs. Text rules are data in
//!   `rules/scan.toml`.
//! - [`hash`] computes the content hash of a skill folder with the algorithm of the
//!   `skills` CLI lock file (version 2), so installs can be compared and updated later.
//! - [`inventory`] lists the skills of both agents from roots the caller passes: personal,
//!   project folders from the working folder up to the repository root, plugins (read
//!   only). Nothing under the user's home folder is read unless the caller names it.
//! - [`state`] reads and writes the agents' own switches without deleting anything:
//!   `skillOverrides` in Claude Code settings, `[[skills.config]]` in Codex `config.toml`.
//!   Edits are pure text-to-text functions; [`state::write_atomic`] puts the result on disk.
//! - [`catalog`] searches a skill catalog over HTTP and defines how a skill folder is
//!   fetched at a fixed commit.
//! - [`install`] stages a fetched skill in a temporary folder, checks it and returns an
//!   [`install::InstallCard`]; a second, explicit step moves it into place atomically.
//! - [`paths`] refuses paths that could leave a target folder on Windows.

pub mod catalog;
mod error;
mod fsutil;
pub mod hash;
pub mod install;
pub mod inventory;
pub mod paths;
pub mod scan;
pub mod skill;
pub mod state;

pub use error::{Error, Result};
pub use scan::{Category, Finding, ScanReport, Scanner, Severity};
pub use skill::{Frontmatter, ParseNote, ReadLimits, Skill, SkillFile};

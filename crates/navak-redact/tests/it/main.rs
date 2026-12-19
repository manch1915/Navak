//! Integration tests of `navak-redact`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

#[path = "../common/mod.rs"]
mod common;

mod known_forms;
mod rules;
mod stream;
mod table;

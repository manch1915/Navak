//! Integration tests of `navak-mcp`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

#[path = "../common/mod.rs"]
mod common;

mod approved;
mod live_edit;
mod local_browser;
mod operations;
mod outbound;
mod resilience;

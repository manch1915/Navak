//! Integration tests of `navak-sessions`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

mod agent_table;
mod codex_fake;
mod codex_live;
mod live;

//! Integration tests of `navak-win`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

#[path = "../common/mod.rs"]
mod common;

mod autostart;
mod detach;
mod job;
mod junction;
mod pipe_peer;
mod process;
mod spawn;
mod suspend;

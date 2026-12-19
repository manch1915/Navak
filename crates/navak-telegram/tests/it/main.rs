//! Integration tests of `navak-telegram`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

#[path = "../common/mod.rs"]
#[allow(
    clippy::unwrap_used,
    reason = "shared test helpers fail the test by panicking; each test file allowed this for them"
)]
mod common;

mod api;
mod poll;
mod send;
mod service;

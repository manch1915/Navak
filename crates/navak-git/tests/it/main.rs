//! Integration tests of `navak-git`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

#[path = "../common/mod.rs"]
mod common;

mod apply;
mod cleanup;
mod create;
mod diff;
mod env;
mod repo;

//! Integration tests of `navak-skills`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

mod catalog;
mod fixes;
mod hash_and_paths;
mod install;
mod inventory;
mod parse;
mod scan;
mod state;

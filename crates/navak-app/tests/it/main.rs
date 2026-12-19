//! Integration tests of `navak-app`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

mod bench_scripts;
mod install_hooks;
mod spawn_guard;

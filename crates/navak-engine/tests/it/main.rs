//! Integration tests of `navak-engine`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

#![cfg(windows)]

#[path = "../common/mod.rs"]
mod common;

mod acp;
mod artifacts;
mod codex;
mod composer;
mod devices;
mod e2e;
mod feed;
mod files;
mod instructions;
mod limits;
mod live;
mod live_v1;
mod mcp;
mod mcp_edit;
mod notes;
mod outbox;
mod outbox_gate;
mod outbox_hook;
mod outbox_hook_live;
mod phone_send;
mod plugins;
mod preview_config;
mod preview_window;
mod providers;
mod providers_live;
mod requests;
mod resources_kill;
mod reviews;
mod rules;
mod schedule;
mod search;
mod secrets;
mod session_list;
mod skills;
mod switches;
mod terminals;
mod theme_sync;
mod worktrees;

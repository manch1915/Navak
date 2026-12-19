//! Integration tests of `navak-agents`, linked into one test binary: an edit in the crate
//! relinks this one executable instead of one per file. Files that need a process of
//! their own stay next to this folder as separate test binaries.

mod acp_connection;
mod acp_fixtures;
mod acp_live;
mod acp_process;
mod claude_fixtures;
mod claude_live;
mod claude_requests;
mod claude_tasks;
mod codex_connection;
mod codex_connection_edges;
mod codex_fixtures;
mod codex_history;
mod codex_live;
mod codex_mcp;
mod codex_translator;
mod provider_live;

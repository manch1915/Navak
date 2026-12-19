//! Message types of the protocol, independent of any transport.
//!
//! Every message is one JSON object on one line. These types only describe the
//! objects; how lines are carried (a named pipe today, other transports later)
//! lives elsewhere.

pub mod answers;
pub mod appearance;
pub mod artifacts;
pub mod browser_pair;
pub mod browser_stop;
pub mod browser_tabs;
pub mod call;
pub mod composer;
pub mod connectors;
pub mod desktop;
pub mod devices;
pub mod dictation;
pub mod error;
pub mod event;
pub mod feed;
pub mod files;
pub mod git;
pub mod handoff;
pub mod hook;
pub mod instructions;
pub mod limits;
pub mod mcp;
pub mod notes;
pub mod outbox;
pub mod pairing;
pub mod plugins;
pub mod preview;
pub mod projects;
pub mod providers;
pub mod reply;
pub mod requests;
pub mod reviews;
pub mod rules;
pub mod schedule;
pub mod search;
pub mod secrets;
pub mod skills;
pub mod tails;
pub mod telegram;
pub mod terminal;
pub mod theme_peer;

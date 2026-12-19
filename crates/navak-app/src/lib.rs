//! The window half of Navak that is shared between binaries.
//!
//! `navak-app` (the desktop window) and `navak-gallery` (the component
//! gallery, a development tool) build on the same theme, strings and
//! components from here, so the gallery shows exactly what the window paints.
//! The gallery's own code lives in its binary and never reaches the window's
//! executable.

pub mod act_probe;
pub mod agent_mark;
pub mod assets;
pub mod changes;
pub mod changes_view;
pub mod code;
pub mod commands;
pub mod compat;
pub mod composer;
pub mod composer_view;
pub mod diff;
pub mod engine;
pub mod feed;
pub mod feed_view;
pub mod files;
pub mod files_view;
pub mod handoff;
pub mod history_search;
pub mod i18n;
pub mod install_hooks;
pub mod install_layout;
pub mod knowledge;
pub mod limits;
pub mod look;
pub mod mcp_panel;
pub mod media;
pub mod new_session;
pub mod outbox;
pub mod palette_view;
pub mod panel_frame;
pub mod plugin_panel;
pub mod providers;
pub mod queue;
pub mod queue_view;
pub mod replies;
pub mod requests;
pub mod requests_view;
pub mod resources;
pub mod review;
pub mod rules;
pub mod schedule;
pub mod scroll_bench;
pub mod search_probe;
pub mod secrets;
pub mod select_probe;
pub mod session_status;
pub mod sessions;
pub mod settings_view;
pub mod side_panel;
pub mod sidebar;
pub mod split;
pub mod startup;
pub mod switches;
pub mod switches_view;
pub mod taskbar_badge;
pub mod tasks_view;
pub mod terminal;
pub mod terminal_view;
pub mod theme;
pub mod ui;
pub mod update;
mod voice_models;
pub mod welcome;
pub mod window;
pub mod window_request;

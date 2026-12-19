//! Browser tools for agents, shared by the embedded browser and the browser extension.
//!
//! The crate knows nothing about WebView2 or `chrome.debugger`: both sit behind
//! [`CdpTarget`], a tab that accepts DevTools protocol methods and yields events. On top of
//! it:
//!
//! - [`GuardedTarget`] lets through only an allowlist of methods ([`is_allowed`]); cookies,
//!   storage, `Browser.*`, target creation, downloads and running script text are closed.
//! - [`SitePolicy`] decides `allow`, `ask` or `deny` per site, with a default block list,
//!   and is re-checked after every navigation, redirects included.
//! - [`BrowserTab`] implements the tools: navigation, an accessibility snapshot with refs
//!   (refs of older snapshots are refused), click, hover, typing (never into password, card
//!   or one-time-code fields), key presses, scaled-down screenshots, console and network
//!   logs with limits, and the element picker ([`PageElement`]).
//! - Page content reaches the agent inside page-data markers ([`wrap_page_data`]) and
//!   without hidden elements.
//! - [`tool_list`] and [`call_tool`] expose the tools in MCP form; [`TabRegistry`] binds tabs
//!   to sessions.
//!
//! [`FakeTarget`] is a scripted target for tests here and in the gateway.

#![warn(missing_docs)]

mod binding;
mod diagnostics;
mod error;
mod fake;
mod fields;
mod keys;
mod logs;
mod markers;
mod methods;
mod picker;
mod policy;
mod snapshot;
mod tab;
mod target;
mod tools;
mod viewport_preset;

pub use binding::{BindingError, Profile, TabRecord, TabRegistry};
pub use error::ToolError;
pub use fake::{FakeHandle, FakeTarget};
pub use logs::{CONSOLE_CAPACITY, NETWORK_CAPACITY};
pub use markers::{
    MAX_OUTPUT_BYTES, fit_marked_snapshot, is_marked_page_data, truncate, wrap_page_data,
};
pub use methods::{Caller, GuardedTarget, is_allowed};
pub use picker::{
    CssDeclaration, MASK, MAX_HTML_BYTES, MAX_RULES, PageElement, Rect, pick_element,
};
pub use policy::{DEFAULT_BLOCKED, Decision, Scope, SitePattern, SitePolicy, SiteRule, Verdict};
pub use tab::{
    BrowserTab, DEFAULT_SCREENSHOT_WIDTH, HistoryMove, MAX_BODY_BYTES, MAX_SCREENSHOT_BASE64,
    MAX_TYPE_CHARS, TabContext, TabTimings, ToolOutput,
};
pub use target::{CdpError, CdpEvent, CdpFuture, CdpTarget};
pub use tools::{TOOL_NAMES, call_tool, to_call_result, tool_list};
pub use viewport_preset::ViewportPreset;

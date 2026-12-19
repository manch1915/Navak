//! Desktop control for agent CLIs on Windows: the model and checks behind the `desktop_*` MCP tools.
//!
//! - [`tree`] and [`snapshot`]: a window's UI tree and its text form with refs like `s7e12`.
//! - [`uia`]: reading the tree behind a port; the real reader uses UI Automation and only reads.
//! - [`scale`]: screenshot downscaling and coordinate conversion with DPI.
//! - [`image`]: export an in-memory BGRA surface as a bounded PNG.
//! - [`permissions`]: per-application grants that only the engine can issue.
//! - [`gate`]: the check every action passes.
//! - [`control`]: one session at a time, stop on Esc, pause on lock.
//! - [`tools`]: MCP tool descriptions.
//! - [`ports`]: interfaces for input, capture, the indicator and the Esc hook.

#![warn(missing_docs)]

#[cfg(all(windows, feature = "approved-window-capture"))]
pub mod approved_capture;
pub mod control;
pub use navak_core::desktop::error;
pub mod gate;
pub mod image;
pub use navak_core::desktop::permissions;
pub mod ports;
pub mod scale;
pub mod snapshot;
#[cfg(all(windows, feature = "mcp-server"))]
pub mod stdio;
pub mod tools;
pub mod tree;
pub mod uia;

pub use error::DesktopError;

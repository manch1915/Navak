//! Native messaging host for the Navak browser extensions (Chrome, Edge and Firefox).
//!
//! The browser starts `navak-browser-host.exe` when the extension calls
//! `runtime.connectNative`. The host knows no browser tools: it checks who started it,
//! moves length-prefixed JSON frames between the browser (stdin/stdout) and the engine,
//! answers `ping` itself and exits when the browser closes stdin or the engine is gone.
//!
//! - [`frame`]: reading and writing frames with size limits in both directions.
//! - [`caller`]: checking the extension origin the browser passes on the command line.
//! - [`manifest`]: the host manifest the browser reads, and the extension ID derived from
//!   the extension's public key.
//! - [`registry`]: which registry values must point at the manifest, as plain data; the
//!   crate itself never touches the registry.
//! - [`relay`]: the relay loop, with the engine behind the [`relay::EnginePort`] trait.

#![warn(missing_docs)]

pub mod caller;
pub mod frame;
#[cfg(windows)]
pub mod installation;
pub mod manifest;
pub mod registry;
pub mod relay;

/// Name the extension passes to `runtime.connectNative`; also the registry key name.
pub const HOST_NAME: &str = "dev.navak.browser";

/// ID of the unpacked extension, fixed by the `key` in `extension/chromium/manifest.json`.
///
/// A test recomputes it from that key, so the two cannot drift apart.
pub const EXTENSION_ID: &str = "fbgdepconpdgemkhmnlfjfadpbhelilk";

/// Fixed add-on ID in the Firefox extension manifest.
pub const FIREFOX_EXTENSION_ID: &str = "{89e85fd0-3806-53cc-9572-139cd38d00b0}";

/// Bridge protocol version; the extension sends it in `hello` and must match.
pub const PROTOCOL_VERSION: u32 = 1;

/// Origin the browser passes to the host for our extension.
pub fn extension_origin() -> String {
    format!("chrome-extension://{EXTENSION_ID}/")
}

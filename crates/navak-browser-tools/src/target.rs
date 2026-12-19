//! The "CDP target" abstraction: something that accepts protocol methods and yields events.
//!
//! The embedded browser (a WebView2 controller in the helper process) and the browser
//! extension (`chrome.debugger` behind native messaging) both implement this trait, so the
//! tools in this crate are written once.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde_json::Value;

/// A boxed future returned by [`CdpTarget`] methods.
pub type CdpFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, CdpError>> + Send + 'a>>;

/// One protocol event, such as `Page.loadEventFired`.
#[derive(Debug, Clone, PartialEq)]
pub struct CdpEvent {
    /// Event name, `Domain.event`.
    pub method: String,
    /// Event parameters as sent by the browser.
    pub params: Value,
}

impl CdpEvent {
    /// Builds an event from its name and parameters.
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            method: method.into(),
            params,
        }
    }
}

/// A failure reported by the target itself (not by the allowlist or the site policy).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CdpError {
    /// The browser answered with a protocol error.
    #[error("protocol error {code}: {message}")]
    Protocol {
        /// Error code from the protocol response.
        code: i64,
        /// Error message from the protocol response.
        message: String,
    },
    /// The tab or the connection is gone.
    #[error("the tab is closed")]
    Closed,
    /// The browser did not answer in time.
    #[error("the browser did not answer in time")]
    Timeout,
    /// The bridge to the browser failed.
    #[error("bridge failure: {0}")]
    Transport(String),
}

/// One attached tab that speaks the DevTools protocol.
///
/// Implementations must not filter or rewrite methods: filtering is done by
/// [`GuardedTarget`](crate::GuardedTarget) before a call ever reaches the target.
pub trait CdpTarget: Send {
    /// Sends one method and returns its `result` object.
    fn call<'a>(&'a mut self, method: &'a str, params: Value) -> CdpFuture<'a, Value>;

    /// Returns the next buffered event, waiting at most `wait` for one to arrive.
    ///
    /// `Ok(None)` means no event arrived in time; a zero `wait` only drains the buffer.
    fn next_event(&mut self, wait: Duration) -> CdpFuture<'_, Option<CdpEvent>>;
}

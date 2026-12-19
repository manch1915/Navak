//! The allowlist of protocol methods and the guard that enforces it.
//!
//! The list names what may pass, not what is forbidden: a method added to the protocol
//! later is closed until someone opens it here. Cookies and storage, `Browser.*`, target
//! creation, download behaviour and every way of running script text (`Runtime.evaluate`,
//! `Runtime.callFunctionOn`, `Debugger.*`) are absent on purpose.

use std::time::Duration;

use serde_json::Value;

use crate::error::ToolError;
use crate::target::{CdpEvent, CdpTarget};

mod allowlist;

pub use allowlist::{Caller, is_allowed};

/// A [`CdpTarget`] behind the allowlist. All tools talk to the browser through this.
pub struct GuardedTarget<T> {
    inner: T,
}

impl<T: CdpTarget> GuardedTarget<T> {
    /// Wraps a target.
    pub fn new(inner: T) -> Self {
        Self { inner }
    }

    /// Sends `method` for the agent; a method off the list never reaches the target.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, ToolError> {
        self.call_as(Caller::Agent, method, params).await
    }

    /// Sends `method` for `caller`; a method off the list never reaches the target.
    pub async fn call_as(
        &mut self,
        caller: Caller,
        method: &str,
        params: Value,
    ) -> Result<Value, ToolError> {
        if !is_allowed(caller, method) {
            return Err(ToolError::MethodBlocked(method.to_owned()));
        }
        self.inner
            .call(method, params)
            .await
            .map_err(|source| ToolError::Cdp {
                method: method.to_owned(),
                source,
            })
    }

    /// The next event from the target, waiting at most `wait`.
    pub async fn next_event(&mut self, wait: Duration) -> Result<Option<CdpEvent>, ToolError> {
        self.inner
            .next_event(wait)
            .await
            .map_err(|source| ToolError::Cdp {
                method: "event".to_owned(),
                source,
            })
    }

    /// The wrapped target.
    pub fn inner(&self) -> &T {
        &self.inner
    }
}

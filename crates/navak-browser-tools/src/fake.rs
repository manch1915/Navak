//! A scripted [`CdpTarget`] for tests of this crate and of the gateway.
//!
//! It keeps a tiny model of one page (its URL and redirects), records every call that
//! reached it and serves canned answers. Methods without an answer return `{}`, so the
//! many `*.enable` calls need no setup.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};

use crate::target::{CdpError, CdpEvent, CdpFuture, CdpTarget};

type Handler = Box<dyn FnMut(&Value) -> Result<Value, CdpError> + Send>;

#[derive(Default)]
struct Shared {
    calls: Vec<(String, Value)>,
    events: VecDeque<CdpEvent>,
    url: String,
    redirects: HashMap<String, String>,
}

/// A shared view into a [`FakeTarget`] that stays usable after the target moved into a tab.
#[derive(Clone, Default)]
pub struct FakeHandle {
    shared: Arc<Mutex<Shared>>,
}

impl FakeHandle {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        // A panic inside a test handler poisons the lock; the data is still fine to read.
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Every call that reached the target, in order: method and parameters.
    pub fn calls(&self) -> Vec<(String, Value)> {
        self.lock().calls.clone()
    }

    /// Names of the methods that reached the target, in order.
    pub fn methods(&self) -> Vec<String> {
        self.lock().calls.iter().map(|(m, _)| m.clone()).collect()
    }

    /// Whether `method` reached the target at least once.
    pub fn was_called(&self, method: &str) -> bool {
        self.lock().calls.iter().any(|(m, _)| m == method)
    }

    /// Queues an event as if the browser sent it.
    pub fn push_event(&self, method: &str, params: Value) {
        self.lock().events.push_back(CdpEvent::new(method, params));
    }

    /// The URL the fake page is on now.
    pub fn url(&self) -> String {
        self.lock().url.clone()
    }

    /// Moves the fake page to `url` without a navigation call, as a script on the page
    /// would, and sends the matching `Page.frameNavigated` event.
    pub fn client_redirect(&self, url: &str) {
        let mut s = self.lock();
        s.url = url.to_owned();
        s.events
            .push_back(CdpEvent::new("Page.frameNavigated", main_frame(url)));
    }
}

fn main_frame(url: &str) -> Value {
    json!({ "frame": { "id": "main", "loaderId": "l1", "url": url } })
}

/// A scripted target. See the module documentation.
pub struct FakeTarget {
    handle: FakeHandle,
    handlers: HashMap<String, Handler>,
}

impl Default for FakeTarget {
    fn default() -> Self {
        Self::new("about:blank")
    }
}

impl FakeTarget {
    /// A fake tab whose page is at `url`.
    pub fn new(url: &str) -> Self {
        let handle = FakeHandle::default();
        handle.lock().url = url.to_owned();
        Self {
            handle,
            handlers: HashMap::new(),
        }
    }

    /// A handle for inspecting calls and pushing events after the target is moved.
    pub fn handle(&self) -> FakeHandle {
        self.handle.clone()
    }

    /// Answers every call of `method` with `result`.
    pub fn on(mut self, method: &str, result: Value) -> Self {
        self.handlers
            .insert(method.to_owned(), Box::new(move |_| Ok(result.clone())));
        self
    }

    /// Answers every call of `method` with an error.
    pub fn fail(mut self, method: &str, error: CdpError) -> Self {
        self.handlers
            .insert(method.to_owned(), Box::new(move |_| Err(error.clone())));
        self
    }

    /// Answers every call of `method` by running `f` on the parameters.
    pub fn on_fn(
        mut self,
        method: &str,
        f: impl FnMut(&Value) -> Result<Value, CdpError> + Send + 'static,
    ) -> Self {
        self.handlers.insert(method.to_owned(), Box::new(f));
        self
    }

    /// Makes a navigation to `from` land on `to`, as a server redirect would.
    pub fn redirect(self, from: &str, to: &str) -> Self {
        self.handle
            .lock()
            .redirects
            .insert(from.to_owned(), to.to_owned());
        self
    }

    fn builtin(&mut self, method: &str, params: &Value) -> Value {
        let mut s = self.handle.lock();
        match method {
            "Page.navigate" => {
                let asked = params["url"].as_str().unwrap_or_default().to_owned();
                let landed = s.redirects.get(&asked).cloned().unwrap_or(asked);
                s.url = landed.clone();
                s.events
                    .push_back(CdpEvent::new("Page.frameNavigated", main_frame(&landed)));
                s.events
                    .push_back(CdpEvent::new("Page.loadEventFired", json!({})));
                json!({ "frameId": "main", "loaderId": "l2" })
            }
            "Page.reload" | "Page.navigateToHistoryEntry" => {
                let url = s.url.clone();
                s.events
                    .push_back(CdpEvent::new("Page.frameNavigated", main_frame(&url)));
                s.events
                    .push_back(CdpEvent::new("Page.loadEventFired", json!({})));
                json!({})
            }
            "Page.getNavigationHistory" => json!({
                "currentIndex": 0,
                "entries": [ { "id": 1, "url": s.url, "title": "" } ]
            }),
            _ => json!({}),
        }
    }
}

impl CdpTarget for FakeTarget {
    fn call<'a>(&'a mut self, method: &'a str, params: Value) -> CdpFuture<'a, Value> {
        self.handle
            .lock()
            .calls
            .push((method.to_owned(), params.clone()));
        let result = match self.handlers.get_mut(method) {
            Some(h) => h(&params),
            None => Ok(self.builtin(method, &params)),
        };
        Box::pin(async move { result })
    }

    fn next_event(&mut self, _wait: Duration) -> CdpFuture<'_, Option<CdpEvent>> {
        let ev = self.handle.lock().events.pop_front();
        Box::pin(async move { Ok(ev) })
    }
}

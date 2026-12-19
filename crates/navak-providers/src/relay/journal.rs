//! One log line per request, and the lease's counters.
//!
//! A line holds only the lease id, the session id, the method, the path (one of the listed
//! routes, never a query), the status, the duration, the body bytes each way and the kind of
//! failure. Never headers, bodies, the key, a token, the provider's URL or its error body. A
//! `reqwest` error is written by its kind, not its text: the text can hold a URL. A method
//! or path outside the lists is written as `other`, since a client can put anything there.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use http::Method;

use super::LeaseEntry;
use super::route::Route;

/// Why a request did not end with the provider's whole answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// No connection to the provider.
    Connect,
    /// The secure connection to the provider failed.
    Tls,
    /// No response headers in time, or the answer stalled for too long.
    Timeout,
    /// The request body went over the limit.
    BodyLimit,
    /// The lease was dropped while the request was in flight.
    Revoked,
    /// The client went away or broke off its request body.
    ClientGone,
    /// The provider answered with a redirect.
    Redirect,
    /// The provider's answer broke off, or another failure on the provider's side.
    Provider,
}

impl Failure {
    fn as_str(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Tls => "tls",
            Self::Timeout => "timeout",
            Self::BodyLimit => "body_limit",
            Self::Revoked => "revoked",
            Self::ClientGone => "client_gone",
            Self::Redirect => "redirect",
            Self::Provider => "provider",
        }
    }
}

/// The log line of one request, written when it is dropped: at once for an answer the
/// relay gives itself, at the end of the stream for a forwarded one.
pub(crate) struct Journal {
    lease: Option<Arc<LeaseEntry>>,
    method: &'static str,
    path: &'static str,
    started: Instant,
    status: u16,
    /// Request body bytes sent on; shared with the body that counts them.
    up: Arc<AtomicU64>,
    down: u64,
    failure: Option<Failure>,
}

impl Journal {
    pub(crate) fn start(method: &Method, route: Option<Route>) -> Self {
        Self {
            lease: None,
            method: method_name(method),
            path: route.map_or("other", Route::path),
            started: Instant::now(),
            status: 0,
            up: Arc::new(AtomicU64::new(0)),
            down: 0,
            failure: None,
        }
    }

    pub(crate) fn set_lease(&mut self, entry: &Arc<LeaseEntry>) {
        self.lease = Some(Arc::clone(entry));
    }

    pub(crate) fn set_status(&mut self, status: u16) {
        self.status = status;
    }

    /// Keeps the first failure: later ones are consequences of it.
    pub(crate) fn fail(&mut self, failure: Failure) {
        self.failure.get_or_insert(failure);
    }

    pub(crate) fn has_failed(&self) -> bool {
        self.failure.is_some()
    }

    pub(crate) fn up_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.up)
    }

    pub(crate) fn add_down(&mut self, bytes: usize) {
        self.down = self
            .down
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let up = self.up.load(Ordering::Relaxed);
        let error = self.failure.map_or("none", Failure::as_str);
        match &self.lease {
            Some(entry) => {
                let counters = &entry.counters;
                counters.bytes_up.fetch_add(up, Ordering::Relaxed);
                counters.bytes_down.fetch_add(self.down, Ordering::Relaxed);
                let class = match self.status {
                    200..=299 => Some(&counters.ok),
                    400..=499 => Some(&counters.client_errors),
                    500..=599 => Some(&counters.server_errors),
                    _ => None,
                };
                if let Some(class) = class {
                    class.fetch_add(1, Ordering::Relaxed);
                }
                tracing::info!(
                    lease = entry.id,
                    session = entry.session.as_str(),
                    method = self.method,
                    path = self.path,
                    status = self.status,
                    ms,
                    bytes_up = up,
                    bytes_down = self.down,
                    error,
                    "relay request"
                );
            }
            None => tracing::info!(
                method = self.method,
                path = self.path,
                status = self.status,
                ms,
                error,
                "relay request refused"
            ),
        }
    }
}

fn method_name(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::HEAD => "HEAD",
        Method::OPTIONS => "OPTIONS",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::PATCH => "PATCH",
        _ => "other",
    }
}

//! A local relay that keeps the provider key in this process.
//!
//! A CLI started on a custom provider does not get the provider's key. It gets the relay's
//! address (`http://127.0.0.1:<port>`) and a token of its own, valid for as long as its
//! [`RelayLease`] is held. The relay checks the token, puts the real key on the request and
//! passes it on to the provider. So the key never sits in the environment of the CLI or of
//! the programs the CLI starts (`git` with settings from the project, hooks, MCP servers).
//!
//! - One relay serves many leases. It starts listening on the first lease, on a port the
//!   system picks, and only on `127.0.0.1`. When the last lease is gone and none comes for
//!   [`RelayConfig::idle_shutdown`], it closes the port and every open connection; the next
//!   lease opens a new port.
//! - Tokens are random and per lease. The lease table holds only their SHA-256.
//! - Dropping a lease revokes its token at once.
//! - Every request is checked before anything is sent: the peer, the `Host` header, the
//!   method and path against a closed list for the lease's wire API, the query and the token.
//! - Each lease has at most [`RelayConfig::max_in_flight`] requests in flight and bodies of
//!   at most [`RelayConfig::max_request_body`] bytes. Timeouts bound connecting, the wait for
//!   response headers and silences inside a stream, never a stream's total length.
//! - Every request leaves one log line (lease, session, method, path, status, time, bytes,
//!   failure kind) and counts in [`RelayLease::stats`].
//!
//! Neither the key nor a token is ever part of a `Debug` or `Display` output or an error.

mod forward;
mod headers;
mod journal;
mod reply;
mod route;
mod serve;
mod token;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::Secret;
use ring::rand::SystemRandom;
use tokio::runtime::Handle;
use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::JoinHandle;

use crate::key::{BoundKey, check_key};
use crate::net::Endpoint;

use token::TokenHash;

/// How long the relay keeps its port after the last lease is gone.
pub const DEFAULT_IDLE_SHUTDOWN: Duration = Duration::from_secs(60);

/// Most requests one lease may have in flight at once.
pub const DEFAULT_MAX_IN_FLIGHT: usize = 32;

/// Largest request body, in bytes. A turn with pictures can run to tens of megabytes.
pub const DEFAULT_MAX_REQUEST_BODY: u64 = 64 * 1024 * 1024;

/// Time to connect to the provider.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Time from sending a request to the provider's response headers. Ten seconds above the
/// CLI's own default wait (`API_TIMEOUT_MS`, 600 s), so the CLI is the one to report it.
pub const DEFAULT_HEADERS_TIMEOUT: Duration = Duration::from_secs(610);

/// Longest silence inside a streamed answer: the upper end of the CLI's own stream
/// watchdogs. There is no limit on a stream's total length.
pub const DEFAULT_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Settings of a [`Relay`]. The defaults are never stricter than the CLI's own limits.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RelayConfig {
    /// How long the relay keeps listening once no lease is held.
    pub idle_shutdown: Duration,
    /// Most requests in flight per lease; more get `429` with `retry-after: 1`.
    pub max_in_flight: usize,
    /// Largest request body in bytes, counted as it streams; more gets `413`.
    pub max_request_body: u64,
    /// Time to connect to the provider.
    pub connect_timeout: Duration,
    /// Time to the provider's response headers; past it the client gets `504`.
    pub headers_timeout: Duration,
    /// Longest silence while reading the provider's answer.
    pub stream_idle_timeout: Duration,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            idle_shutdown: DEFAULT_IDLE_SHUTDOWN,
            max_in_flight: DEFAULT_MAX_IN_FLIGHT,
            max_request_body: DEFAULT_MAX_REQUEST_BODY,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            headers_timeout: DEFAULT_HEADERS_TIMEOUT,
            stream_idle_timeout: DEFAULT_STREAM_IDLE_TIMEOUT,
        }
    }
}

impl RelayConfig {
    /// The default settings with another idle time.
    #[must_use]
    pub fn with_idle_shutdown(mut self, idle: Duration) -> Self {
        self.idle_shutdown = idle;
        self
    }
}

/// Why a relay or a lease could not be set up. Never carries a key, a token or an address.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RelayError {
    /// [`Relay::lease`] was called outside a Tokio runtime.
    #[error("the relay needs a Tokio runtime")]
    NoRuntime,
    /// No port on `127.0.0.1` could be opened.
    #[error("the relay could not open a local port: {0}")]
    Listen(std::io::ErrorKind),
    /// The system random generator failed.
    #[error("the system random generator failed")]
    Random,
    /// The key belongs to another origin than the provider's address.
    #[error("the key belongs to another address")]
    KeyAddressMismatch,
    /// The key cannot be sent in a header.
    #[error("the key cannot be sent")]
    KeyNotSendable,
    /// The HTTP client towards providers could not be set up (TLS setup).
    #[error("could not set up the HTTP client")]
    Client,
}

/// What a lease is for.
#[derive(Debug)]
pub struct LeaseRequest {
    /// The session the CLI process runs for; written to the log next to the lease id.
    pub session: String,
    /// The provider: wire API, address and the header the key goes in.
    pub endpoint: Endpoint,
    /// The provider's key, bound to the endpoint's origin.
    pub key: BoundKey,
}

/// A new lease: what the CLI is started with, and the lease itself.
#[derive(Debug)]
pub struct RelayGrant {
    /// The relay's address, `http://127.0.0.1:<port>`, without a trailing `/`. Anthropic
    /// clients use it as is; an OpenAI Responses client gets `<base_url>/v1`.
    pub base_url: String,
    /// The token the CLI presents, as `Authorization: Bearer` or `x-api-key`.
    pub token: Secret,
    /// The lease; dropping it revokes the token.
    pub lease: RelayLease,
}

/// A held lease. Dropping it revokes its token and ends the requests in flight with it.
pub struct RelayLease {
    shared: Arc<Shared>,
    hash: TokenHash,
    id: u64,
    addr: SocketAddr,
    entry: Arc<LeaseEntry>,
    /// Dropped together with the lease: every request in flight for the lease waits on the
    /// other end and stops when it closes.
    _revoke: watch::Sender<()>,
}

/// What a lease has done so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LeaseStats {
    /// Requests passed on to the provider (finished or not).
    pub requests: u64,
    /// Requests in flight right now.
    pub in_flight: usize,
    /// Request body bytes sent to the provider.
    pub bytes_up: u64,
    /// Answer body bytes sent back to the client.
    pub bytes_down: u64,
    /// Finished requests answered `2xx`.
    pub ok: u64,
    /// Finished requests answered `4xx`, by the provider or by the relay.
    pub client_errors: u64,
    /// Finished requests answered `5xx`, by the provider or by the relay.
    pub server_errors: u64,
}

impl RelayLease {
    /// The lease's id, for logs. Unique within this process.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The address of the relay this lease was given for.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// What the lease has done so far.
    pub fn stats(&self) -> LeaseStats {
        self.entry.stats()
    }
}

impl fmt::Debug for RelayLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayLease")
            .field("id", &self.id)
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl Drop for RelayLease {
    fn drop(&mut self) {
        let removed = self.shared.lock().leases.remove(&self.hash);
        drop(removed);
        // Wake the accept loop so it starts counting idle time.
        self.shared.changed.notify_one();
    }
}

/// The local relay. Cheap to clone; every clone is the same relay.
#[derive(Clone)]
pub struct Relay {
    shared: Arc<Shared>,
}

impl fmt::Debug for Relay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Relay")
            .field("addr", &self.local_addr())
            .finish_non_exhaustive()
    }
}

/// One lease as the request handlers see it.
pub(crate) struct LeaseEntry {
    pub(crate) id: u64,
    pub(crate) session: String,
    pub(crate) endpoint: Endpoint,
    pub(crate) key: BoundKey,
    /// One permit per request in flight.
    pub(crate) permits: Arc<Semaphore>,
    max_in_flight: usize,
    /// Closes when the lease is dropped.
    pub(crate) revoked: watch::Receiver<()>,
    pub(crate) counters: Counters,
}

/// The atomics behind [`LeaseStats`].
#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) requests: AtomicU64,
    pub(crate) bytes_up: AtomicU64,
    pub(crate) bytes_down: AtomicU64,
    pub(crate) ok: AtomicU64,
    pub(crate) client_errors: AtomicU64,
    pub(crate) server_errors: AtomicU64,
}

impl LeaseEntry {
    fn new(
        id: u64,
        session: String,
        endpoint: Endpoint,
        key: BoundKey,
        max_in_flight: usize,
        revoked: watch::Receiver<()>,
    ) -> Self {
        Self {
            id,
            session,
            endpoint,
            key,
            permits: Arc::new(Semaphore::new(max_in_flight)),
            max_in_flight,
            revoked,
            counters: Counters::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(endpoint: Endpoint, key: BoundKey) -> Self {
        let (revoke, revoked) = watch::channel(());
        drop(revoke);
        Self::new(0, String::new(), endpoint, key, 1, revoked)
    }

    fn stats(&self) -> LeaseStats {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let counters = &self.counters;
        LeaseStats {
            requests: load(&counters.requests),
            in_flight: self
                .max_in_flight
                .saturating_sub(self.permits.available_permits()),
            bytes_up: load(&counters.bytes_up),
            bytes_down: load(&counters.bytes_down),
            ok: load(&counters.ok),
            client_errors: load(&counters.client_errors),
            server_errors: load(&counters.server_errors),
        }
    }
}

pub(crate) struct Shared {
    config: RelayConfig,
    upstream: forward::Upstream,
    rng: SystemRandom,
    state: Mutex<State>,
    /// Signalled whenever the lease table changes.
    changed: Notify,
    next_lease: AtomicU64,
    next_generation: AtomicU64,
}

#[derive(Default)]
struct State {
    leases: HashMap<TokenHash, Arc<LeaseEntry>>,
    running: Option<Running>,
}

/// The accept loop that currently owns the port.
struct Running {
    addr: SocketAddr,
    generation: u64,
    task: JoinHandle<()>,
}

impl Relay {
    /// A relay with `config`. It does not listen until the first [`Relay::lease`].
    ///
    /// # Errors
    ///
    /// [`RelayError::Client`] when the HTTP client towards providers cannot be set up.
    pub fn new(config: RelayConfig) -> Result<Self, RelayError> {
        let upstream = forward::Upstream::new(&config)?;
        Ok(Self {
            shared: Arc::new(Shared {
                config,
                upstream,
                rng: SystemRandom::new(),
                state: Mutex::new(State::default()),
                changed: Notify::new(),
                next_lease: AtomicU64::new(1),
                next_generation: AtomicU64::new(1),
            }),
        })
    }

    /// Issues a token for `request`, opening the port first if the relay is not listening.
    ///
    /// Must be called inside a Tokio runtime; the relay's tasks run on that runtime.
    ///
    /// # Errors
    ///
    /// A [`RelayError`]: the key does not belong to the endpoint's origin or cannot be sent,
    /// there is no runtime, no port could be opened or the random generator failed.
    pub fn lease(&self, request: LeaseRequest) -> Result<RelayGrant, RelayError> {
        let LeaseRequest {
            session,
            endpoint,
            key,
        } = request;
        if key.origin() != endpoint.origin() {
            return Err(RelayError::KeyAddressMismatch);
        }
        check_key(key.secret()).map_err(|_| RelayError::KeyNotSendable)?;
        let runtime = Handle::try_current().map_err(|_| RelayError::NoRuntime)?;
        let (token, hash) = token::issue(&self.shared.rng).map_err(|_| RelayError::Random)?;
        let id = self.shared.next_lease.fetch_add(1, Ordering::Relaxed);
        let (revoke, revoked) = watch::channel(());
        let entry = Arc::new(LeaseEntry::new(
            id,
            session,
            endpoint,
            key,
            self.shared.config.max_in_flight,
            revoked,
        ));
        let addr = {
            let mut state = self.shared.lock();
            let addr = Shared::ensure_running(&self.shared, &mut state, &runtime)?;
            state.leases.insert(hash, Arc::clone(&entry));
            addr
        };
        self.shared.changed.notify_one();
        Ok(RelayGrant {
            base_url: format!("http://{addr}"),
            token,
            lease: RelayLease {
                shared: Arc::clone(&self.shared),
                hash,
                id,
                addr,
                entry,
                _revoke: revoke,
            },
        })
    }

    /// The address the relay listens on, or `None` while it is stopped.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.shared
            .lock()
            .running
            .as_ref()
            .filter(|running| !running.task.is_finished())
            .map(|running| running.addr)
    }

    /// How many leases are held.
    pub fn lease_count(&self) -> usize {
        self.shared.lock().leases.len()
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lease a token hash belongs to.
    pub(crate) fn find(&self, hash: &TokenHash) -> Option<Arc<LeaseEntry>> {
        self.lock().leases.get(hash).cloned()
    }

    /// The listening address, starting the accept loop when none runs. An accept loop that
    /// ended on its own (its runtime went away) is replaced, on the same port when it is
    /// still free, so processes started with that address keep working.
    fn ensure_running(
        shared: &Arc<Self>,
        state: &mut State,
        runtime: &Handle,
    ) -> Result<SocketAddr, RelayError> {
        let previous = match &state.running {
            Some(running) if !running.task.is_finished() => return Ok(running.addr),
            Some(running) => Some(running.addr.port()),
            None => None,
        };
        let listener = previous
            .and_then(|port| bind(port, runtime).ok())
            .map_or_else(|| bind(0, runtime), Ok)
            .map_err(|error| RelayError::Listen(error.kind()))?;
        let addr = listener
            .local_addr()
            .map_err(|error| RelayError::Listen(error.kind()))?;
        let generation = shared.next_generation.fetch_add(1, Ordering::Relaxed);
        let task = runtime.spawn(serve::accept_loop(
            Arc::clone(shared),
            listener,
            addr.port(),
            generation,
        ));
        state.running = Some(Running {
            addr,
            generation,
            task,
        });
        Ok(addr)
    }

    /// Stops the accept loop `generation` when no lease is held. Under the same lock as
    /// [`Relay::lease`], so a lease taken at this moment either keeps the loop or finds it
    /// gone and starts a new one.
    pub(crate) fn stop_if_idle(&self, generation: u64) -> bool {
        let mut state = self.lock();
        let idle = state.leases.is_empty()
            && state
                .running
                .as_ref()
                .is_some_and(|running| running.generation == generation);
        if idle {
            state.running = None;
        }
        idle
    }

    pub(crate) fn has_leases(&self) -> bool {
        !self.lock().leases.is_empty()
    }

    pub(crate) fn idle_shutdown(&self) -> Duration {
        self.config.idle_shutdown
    }

    pub(crate) fn changed(&self) -> &Notify {
        &self.changed
    }

    pub(crate) fn upstream(&self) -> &forward::Upstream {
        &self.upstream
    }

    pub(crate) fn config(&self) -> &RelayConfig {
        &self.config
    }
}

/// A listener on `127.0.0.1:<port>`. Never `localhost` (it may resolve to `::1`) and never
/// a wildcard address: nothing off this machine may connect.
fn bind(port: u16, runtime: &Handle) -> std::io::Result<tokio::net::TcpListener> {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    listener.set_nonblocking(true)?;
    let _entered = runtime.enter();
    tokio::net::TcpListener::from_std(listener)
}

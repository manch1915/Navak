//! One configured server inside the gateway: its lifecycle, its supervision, its catalog and
//! the single path every upstream request takes.
//!
//! # Locking
//!
//! `run` is an async mutex around the connection. It is held while a server starts and while
//! it stops, so concurrent first calls start it exactly once and a call that arrives while the
//! server is stopping waits and then starts it again. A request holds the lock only long
//! enough to take a [`Lease`]; the in-flight count is raised under the lock, and the idle
//! check reads it under the same lock, so an idle stop can never cut a request that already
//! has its lease.
//!
//! # Supervision
//!
//! While a server runs, a probe sends it a real request (`ping`, or `tools/list` for servers
//! without ping) every `probe_interval`. Two misses in a row, or a dead process, count as a
//! crash: the server is stopped, goes to [`ServerState::Backoff`] and is started again after
//! a delay that doubles with every consecutive failure, up to `backoff_max`. A server that
//! stayed up for `healthy_after` starts over at `backoff_base`. After `max_failures`
//! consecutive failures it is left [`ServerState::Failed`] until a call or a manual restart.
//! Probes never count as activity, so they do not keep an idle server alive, and stopped
//! servers are never probed. No miss is counted while a request is in flight on the server: a
//! server that handles one request at a time cannot answer a probe during a long call, and a
//! call that hangs is bounded by `call_timeout` anyway. A dead process is noticed at once all
//! the same.
//!
//! Only calls count as activity. A restart after a crash does not, nor does a catalog read, so
//! a server that keeps exiting on its own, or whose catalog cannot be read, still reaches its
//! idle stop; a crash after the idle time is not restarted at all.
//!
//! A start that fails because of the configuration (missing secret, bad header, program not
//! found) goes straight to `Failed`: waiting would not fix it. A call that arrives during
//! `Backoff` waits for the next attempt if that falls within its queue timeout, and fails at
//! once with the reason otherwise.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use navak_core::mcp::{
    ANONYMOUS_CLIENT, CallKind, CallOutcome, CallRecord, Policy, ServerName, ServerSpec,
    ServerState, ServerStatus,
};
use rmcp::ErrorData as McpError;
use rmcp::model::{
    CancelledNotificationParam, ClientNotification, ClientRequest, CustomNotification, ErrorCode,
    PingRequest, ProgressNotificationParam, ProgressToken, RequestId, ServerResult,
};
use rmcp::service::{
    Peer, PeerRequestOptions, RequestContext, RequestHandle, RoleClient, RoleServer,
};
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

use crate::audience::Audience;
use crate::calllog::CallLog;
use crate::catalog::{Catalog, CatalogStore, Changes};
use crate::event::GatewayEvent;
use crate::gateway::Supervision;
use crate::grant::Caller;
use crate::outbound::Outbound;
use crate::redact::LogRedactor;
use crate::schedule::{PositionSink, Refusal, Scheduler, Ticket};
use crate::secret::SecretSource;
use crate::spec::{describe, identity_hash};
use crate::upstream::{Upstream, client_for, service_error_text};
use crate::{Error, Result, now_ms};

/// Longest a progress notification waits for the route of a request that is being sent.
const ROUTE_WAIT: Duration = Duration::from_secs(2);
/// How soon a server that was busy at its idle check is checked again.
const BUSY_RECHECK: Duration = Duration::from_secs(1);
const REFRESH_RUNNING: u8 = 1;
const REFRESH_REQUESTED: u8 = 2;
/// Least time given to sending a cancellation, even with no grace at all.
const CANCEL_SEND_BUDGET: Duration = Duration::from_millis(100);
/// The standard MCP cancellation method.
const CANCELLED_METHOD: &str = "notifications/cancelled";

/// What every slot of a gateway shares.
pub(crate) struct Shared {
    pub(crate) secrets: Arc<dyn SecretSource>,
    pub(crate) store: CatalogStore,
    pub(crate) events: broadcast::Sender<GatewayEvent>,
    pub(crate) closing: CancellationToken,
    pub(crate) calls: CallLog,
    /// Masks secrets in every text this gateway logs or shows about a server.
    pub(crate) redact: Arc<LogRedactor>,
    pub(crate) supervision: Supervision,
    /// The decision point before `tools/call`; none when it is off.
    pub(crate) outbound: Option<Arc<Outbound>>,
}

/// Bookkeeping shown in [`ServerStatus`].
#[derive(Debug, Default)]
struct Info {
    state: Option<ServerState>,
    pid: Option<u32>,
    starts: u32,
    /// Increases with every start; timers and probes of an older start see it and quit.
    generation: u64,
    last_error: Option<String>,
    last_used_at: Option<i64>,
    /// Consecutive failed starts or crashes.
    failures: u32,
    next_attempt: Option<Instant>,
    next_attempt_at: Option<i64>,
    /// When the current run started, to reset the backoff after a healthy stretch.
    running_since: Option<Instant>,
    /// A start whose cancelled call was never confirmed while other calls of the exclusive
    /// holder still ran on it: it is replaced once nothing is in flight.
    stale_generation: Option<u64>,
    /// Calls since the last start, whatever their outcome. Plain counters: they cost the
    /// same memory after a million calls as after one, and change only when a call ends.
    calls: u64,
    /// Failed calls since the last start; see [`is_failure`].
    errors: u64,
    /// When the last failed call ended.
    last_error_at: Option<i64>,
}

/// Whether a call counts as failed in [`ServerStatus::errors`]: a cancelled call is the
/// client's choice, not a problem of the server.
fn is_failure(outcome: CallOutcome) -> bool {
    match outcome {
        CallOutcome::Ok | CallOutcome::Cancelled => false,
        CallOutcome::ToolError
        | CallOutcome::Timeout
        | CallOutcome::Rejected
        | CallOutcome::UpstreamFailure => true,
    }
}

/// Who asked for an upstream request: the Navak session of the client's credential (or, for
/// the operator credential, its `X-Navak-Session` header), if any.
pub(crate) type ClientId = Option<String>;

/// A request failed before or instead of an answer from the server.
pub(crate) enum Failure {
    /// Refused or failed by the gateway, with a message meant for the model to read: a full
    /// queue, a timeout, a failing server.
    Gateway(String),
    /// A JSON-RPC error, passed on as it is.
    Protocol(McpError),
}

/// What a scheduled request is, for the call log.
pub(crate) struct CallInfo {
    pub(crate) kind: CallKind,
    pub(crate) name: Option<String>,
}

/// What became of a request the gateway made itself.
#[derive(Debug, Default)]
pub(crate) struct Dispatch {
    /// The request was handed to the server (it may have reached it, whatever came back).
    pub(crate) sent: bool,
    /// How the call log recorded it.
    pub(crate) outcome: Option<CallOutcome>,
}

/// Where a request comes from: a client session, or the gateway itself.
struct Origin<'a> {
    /// Cancels the request (the client went away, or the gateway gave up).
    ct: CancellationToken,
    /// The client's request metadata, with its progress token.
    meta: rmcp::model::RequestMetaObject,
    /// The client session that hears progress and queue positions; none for the gateway.
    peer: Option<Peer<RoleServer>>,
    /// The credential of an agent process, whose revocation also cancels the request.
    grant: Option<&'a crate::grant::Grant>,
    /// A previously approved reply must still be allowed when it leaves the queue.
    scope: Option<crate::approved::ApprovedScope<'a>>,
    catalog: Option<&'a CatalogPin>,
}

/// The published catalog and the OAuth installation under which it was read.
#[derive(Clone)]
pub(crate) struct CatalogPin {
    pub(crate) catalog: Arc<Catalog>,
    pub(crate) account: Option<uuid::Uuid>,
}

impl CatalogPin {
    pub(crate) fn held_fingerprint(&self, spec: &ServerSpec, tool: &rmcp::model::Tool) -> String {
        let setup_and_tool = crate::outbound::held_call_fingerprint(spec, tool);
        match self.account {
            Some(account) => {
                let hints = crate::outbound::hints_of(&self.catalog.tools, &tool.name);
                format!(
                    "oauth-v1:{account}:{setup_and_tool}:{}",
                    crate::approved::hint_bits(hints)
                )
            }
            None => setup_and_tool,
        }
    }
}

/// One server of the gateway.
pub(crate) struct Slot {
    spec: ServerSpec,
    spec_hash: String,
    oauth: Mutex<Option<crate::upstream::oauth::OAuthHttp>>,
    /// The files the server runs as they were when its definition was applied
    /// ([`crate::spec::program_content`]); a start finds the same or refuses.
    program_content: String,
    /// How long a cancelled or timed-out ordered call keeps the server reserved.
    cancel_grace: Duration,
    shared: Arc<Shared>,
    me: Weak<Slot>,
    scheduler: Arc<Scheduler>,
    run: tokio::sync::Mutex<Option<Upstream>>,
    /// An unresolved ordered call pauses new sends, including the exclusive holder's calls.
    recovery: tokio::sync::RwLock<()>,
    catalog: RwLock<Option<Arc<Catalog>>>,
    discovery: tokio::sync::Mutex<()>,
    refresh_state: AtomicU8,
    info: Mutex<Info>,
    in_flight: AtomicU32,
    /// Leases of calls (not catalog reads) per connection generation.
    calls: Mutex<HashMap<u64, u32>>,
    last_activity: Mutex<Instant>,
    /// Clients that hear about list changes. Shared by every slot of this server name.
    audience: Arc<Audience>,
    /// The catalog of the slot this one replaced in a reload, until the first catalog of the
    /// new spec is compared with it: connected clients listed that one.
    baseline: Mutex<Option<Arc<Catalog>>>,
    /// Upstream progress token -> the client session and the token it chose.
    progress: Mutex<HashMap<ProgressToken, (Peer<RoleServer>, ProgressToken)>>,
    /// Requests sent upstream whose progress route is not registered yet.
    routes_pending: AtomicU32,
    routes_ready: Notify,
    /// Woken when the last lease ends, for a reload waiting for calls to finish.
    drained: Notify,
    /// Replaced by a reload or removed: never start again.
    retired: CancellationToken,
    /// Retired because the server left the configuration, not because it was replaced.
    removed: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    hooks: TestHooks,
}

/// Points of a catalog refresh that tests wait for, as semaphore permits.
#[cfg(test)]
struct TestHooks {
    /// A refresh is about to wait for `discovery`.
    refresh_waiting: tokio::sync::Semaphore,
    /// A refresh is about to send its listing requests.
    refresh_listing: tokio::sync::Semaphore,
    /// A call is about to wait out a backoff.
    backoff_sleeping: tokio::sync::Semaphore,
}

/// Permission to send requests to a running server. While any lease is alive the server is
/// not stopped for idleness.
pub(crate) struct Lease {
    slot: Arc<Slot>,
    peer: Peer<RoleClient>,
    generation: u64,
    pub(crate) credential_revision: Option<String>,
    pub(crate) oauth_generation: Option<uuid::Uuid>,
    /// Whether this lease is a use of the server that restarts its idle clock: true for
    /// calls, false for catalog reads.
    activity: bool,
}

impl Drop for Lease {
    fn drop(&mut self) {
        // Activity first, then the count: an idle check that sees zero also sees the time.
        if self.activity {
            *lock(&self.slot.last_activity) = Instant::now();
            lock(&self.slot.info).last_used_at = Some(now_ms());
            let mut calls = lock(&self.slot.calls);
            if let Some(count) = calls.get_mut(&self.generation) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    calls.remove(&self.generation);
                }
            }
        }
        if self.slot.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.slot.drained.notify_waiters();
        }
    }
}

impl Slot {
    pub(crate) fn new(
        spec: ServerSpec,
        shared: Arc<Shared>,
        audience: Arc<Audience>,
        catalog: Option<Catalog>,
    ) -> Arc<Self> {
        let spec_hash = identity_hash(&spec);
        let program_content = crate::spec::program_content(&spec);
        let cancel_grace = Duration::from_secs(spec.cancel_grace_seconds);
        let events = shared.events.clone();
        let server = spec.name.clone();
        let scheduler = Scheduler::new(
            spec.policy,
            usize::try_from(spec.queue_limit).unwrap_or(usize::MAX),
            (spec.lease_idle_seconds > 0).then(|| Duration::from_secs(spec.lease_idle_seconds)),
            Box::new(move |holder, queue| {
                let _ = events.send(GatewayEvent::QueueChanged {
                    server: server.clone(),
                    holder,
                    queue,
                });
            }),
        );
        Arc::new_cyclic(|me| Self {
            spec,
            spec_hash,
            oauth: Mutex::new(None),
            program_content,
            cancel_grace,
            shared,
            me: me.clone(),
            scheduler,
            run: tokio::sync::Mutex::new(None),
            recovery: tokio::sync::RwLock::new(()),
            catalog: RwLock::new(catalog.map(Arc::new)),
            discovery: tokio::sync::Mutex::new(()),
            refresh_state: AtomicU8::new(0),
            info: Mutex::new(Info::default()),
            in_flight: AtomicU32::new(0),
            calls: Mutex::new(HashMap::new()),
            last_activity: Mutex::new(Instant::now()),
            audience,
            baseline: Mutex::new(None),
            progress: Mutex::new(HashMap::new()),
            routes_pending: AtomicU32::new(0),
            routes_ready: Notify::new(),
            drained: Notify::new(),
            retired: CancellationToken::new(),
            removed: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            hooks: TestHooks {
                refresh_waiting: tokio::sync::Semaphore::new(0),
                refresh_listing: tokio::sync::Semaphore::new(0),
                backoff_sleeping: tokio::sync::Semaphore::new(0),
            },
        })
    }

    pub(crate) fn name(&self) -> &ServerName {
        &self.spec.name
    }

    /// Whether the files the server runs are still those of when its definition was applied
    /// ([`crate::spec::program_content`]). Reads them all: blocking.
    pub(crate) fn runs_files_as_applied(&self) -> bool {
        crate::spec::program_content(&self.spec) == self.program_content
    }

    /// The same files a new connection will run, verified against this slot.
    pub(crate) fn applied_program_fingerprint(&self) -> Option<String> {
        self.runs_files_as_applied()
            .then(|| format!("{}+{}", self.spec_hash, self.program_content))
    }

    pub(crate) fn spec(&self) -> &ServerSpec {
        &self.spec
    }

    /// The current revision in the store, independently of a kept connection.
    pub(crate) async fn credential_revision(&self) -> Option<String> {
        let manual = crate::upstream::current_credential_revision(
            &self.spec,
            Arc::clone(&self.shared.secrets),
        )
        .await;
        let generation = if self.spec.oauth {
            Some(
                lock(&self.oauth)
                    .as_ref()
                    .filter(|h| h.matches(&self.spec))?
                    .revision(),
            )
        } else {
            None
        };
        crate::upstream::oauth::revision(manual, generation)
    }

    pub(crate) fn scheduler(&self) -> &Arc<Scheduler> {
        &self.scheduler
    }

    /// The decision point before `tools/call`, if it is on.
    pub(crate) fn outbound(&self) -> Option<Arc<Outbound>> {
        self.shared.outbound.clone()
    }

    /// Logs a tool call the decision point stopped before it reached the server.
    pub(crate) fn record_stopped(&self, client: &ClientId, tool: &str, held: bool) {
        self.shared.calls.record(CallRecord {
            at: now_ms(),
            server: self.name().clone(),
            kind: CallKind::Tool,
            name: Some(tool.to_owned()),
            client: client.clone(),
            queue_ms: 0,
            duration_ms: 0,
            outcome: CallOutcome::Rejected,
            error: Some(
                if held {
                    "held for confirmation in the Outbox"
                } else {
                    "refused before it ran"
                }
                .to_owned(),
            ),
        });
    }

    pub(crate) fn catalog_accessible(&self) -> bool {
        !self.spec.oauth
            || lock(&self.oauth)
                .as_ref()
                .is_some_and(|grant| grant.matches(&self.spec))
    }

    /// The in-memory catalog, if there is one.
    pub(crate) fn cached_catalog(&self) -> Option<Arc<Catalog>> {
        if !self.catalog_accessible() {
            return None;
        }
        self.catalog
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Capture both pieces under the same lock order as replace_oauth. An older
    /// discovery future cannot supply the catalog for a freshly installed account.
    pub(crate) async fn pin_catalog(&self) -> Result<CatalogPin> {
        let catalog = self.catalog().await?;
        let account = if self.spec.oauth {
            let published = self.catalog.read().unwrap_or_else(PoisonError::into_inner);
            let oauth = lock(&self.oauth);
            let changed = || crate::upstream::oauth::unavailable(&self.spec);
            if !published
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &catalog))
            {
                return Err(changed());
            }
            Some(
                oauth
                    .as_ref()
                    .filter(|grant| grant.matches(&self.spec))
                    .ok_or_else(changed)?
                    .revision(),
            )
        } else {
            None
        };
        Ok(CatalogPin { catalog, account })
    }

    /// A new HTTP run can publish a different catalog even with the same grant.
    /// Keep its predecessor only for list-change notifications, never for dispatch.
    fn discard_oauth_catalog(&self) -> bool {
        if self.spec.oauth
            && let Some(previous) = self
                .catalog
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
        {
            self.set_baseline(Some(previous));
            return true;
        }
        false
    }

    /// Keep replacement of the catalog or account ordered with the actual enqueue poll.
    /// The lease carries its own generation from the specific HTTP transport it started.
    pub(crate) fn with_dispatch_catalog<T>(
        &self,
        pin: &CatalogPin,
        lease_account: Option<uuid::Uuid>,
        action: impl FnOnce(&Arc<Catalog>) -> T,
    ) -> Option<T> {
        let published = self.catalog.read().unwrap_or_else(PoisonError::into_inner);
        let current = published.as_ref()?;
        if self.spec.oauth {
            let installed = lock(&self.oauth);
            let grant = installed.as_ref()?;
            if !Arc::ptr_eq(&pin.catalog, current)
                || pin.account != Some(grant.revision())
                || lease_account != pin.account
                || !grant.matches(&self.spec)
            {
                return None;
            }
            // replace_oauth holds the catalog write lock before changing the account.
        }
        Some(action(current))
    }

    /// The catalog, reading it from the server (and starting the server for that) only if it
    /// is neither in memory nor on disk.
    ///
    /// Nothing is cached from a failed read, so the next contact asks again, whether the
    /// server is still running or not.
    pub(crate) async fn catalog(&self) -> Result<Arc<Catalog>> {
        if let Some(catalog) = self.cached_catalog() {
            return Ok(catalog);
        }
        let discovery = self.discovery.lock().await;
        if let Some(catalog) = self.cached_catalog() {
            return Ok(catalog);
        }
        if !self.spec.oauth
            && let Some(catalog) = self.shared.store.load(self.name(), &self.spec_hash).await
        {
            let catalog = Arc::new(catalog);
            *self.catalog.write().unwrap_or_else(PoisonError::into_inner) = Some(catalog.clone());
            return Ok(catalog);
        }
        let deadline = Instant::now() + Duration::from_secs(self.spec.start_timeout_seconds.max(1));
        // Reading the catalog is not a use: it must not keep the server from its idle stop.
        let lease = self
            .acquire_for(Some(deadline), &CancellationToken::new(), false)
            .await?;
        let discovered = self.discover(&lease.peer).await;
        match discovered {
            Ok(catalog) => self.set_catalog(catalog, lease.generation, discovery).await,
            Err(err) => {
                tracing::warn!(
                    server = %self.name(),
                    "could not read the catalog: {}",
                    self.shared.redact.redact(&err.to_string())
                );
                lock(&self.info).last_error = Some(err.to_string());
                Err(err)
            }
        }
    }

    /// Reads the whole catalog from the running server, bounded by the discovery timeout.
    async fn discover(&self, peer: &Peer<RoleClient>) -> Result<Catalog> {
        let timeout = self.shared.supervision.discovery_timeout;
        let mut catalog = tokio::time::timeout(
            timeout,
            Catalog::discover(self.name(), self.spec_hash.clone(), peer),
        )
        .await
        .map_err(|_| Error::Upstream {
            server: self.name().clone(),
            message: format!(
                "listing its tools, resources and prompts took longer than {}s",
                timeout.as_secs_f32()
            ),
        })??;
        // Before it is cached or listed to anyone.
        catalog.mask_known(&self.shared.redact);
        Ok(catalog)
    }

    /// Compares the first catalog of this slot with `catalog`, the one connected clients
    /// listed before a reload replaced the previous slot.
    pub(crate) fn set_baseline(&self, catalog: Option<Arc<Catalog>>) {
        *lock(&self.baseline) = catalog;
    }

    /// The single choke point of every request that needs the live server.
    ///
    /// Waits for its turn under the server's policy, takes a lease (starting the server if
    /// needed), forwards `request`, relays progress and cancellation, records the call and
    /// returns the server's answer.
    pub(crate) async fn forward(
        &self,
        client: &ClientId,
        call: CallInfo,
        request: ClientRequest,
        context: &RequestContext<RoleServer>,
        catalog: Option<&CatalogPin>,
    ) -> std::result::Result<ServerResult, Failure> {
        let grant = context
            .extensions
            .get::<http::request::Parts>()
            .and_then(|parts| match parts.extensions.get::<Caller>() {
                Some(Caller::Session(grant)) => Some(grant.as_ref()),
                _ => None,
            });
        let origin = Origin {
            ct: context.ct.clone(),
            meta: context.meta.clone(),
            peer: Some(context.peer.clone()),
            grant,
            scope: None,
            catalog,
        };
        self.forward_from(client, call, request, &origin, &mut Dispatch::default())
            .await
    }

    /// A `tools/call` the gateway makes itself (an approved call of the Outbox), on the same
    /// path as a client's: queue, lease, call log. Nobody hears progress or queue positions.
    /// `dispatch` tells afterwards whether the request was handed to the server.
    pub(crate) async fn call_tool_direct(
        &self,
        client: &str,
        request: rmcp::model::CallToolRequestParams,
        cancel: &CancellationToken,
        dispatch: &mut Dispatch,
        scope: Option<crate::approved::ApprovedScope<'_>>,
        catalog: Option<&CatalogPin>,
    ) -> std::result::Result<ServerResult, Failure> {
        let call = CallInfo {
            kind: CallKind::Tool,
            name: Some(request.name.to_string()),
        };
        let request = ClientRequest::CallToolRequest(rmcp::model::CallToolRequest::new(request));
        let origin = Origin {
            ct: cancel.clone(),
            meta: rmcp::model::RequestMetaObject::default(),
            peer: None,
            grant: None,
            scope,
            catalog,
        };
        self.forward_from(&Some(client.to_owned()), call, request, &origin, dispatch)
            .await
    }

    async fn forward_from(
        &self,
        client: &ClientId,
        call: CallInfo,
        request: ClientRequest,
        origin: &Origin<'_>,
        dispatch: &mut Dispatch,
    ) -> std::result::Result<ServerResult, Failure> {
        let at = now_ms();
        let arrived = Instant::now();
        let mut record = CallRecord {
            at,
            server: self.name().clone(),
            kind: call.kind,
            name: call.name,
            client: client.clone(),
            queue_ms: 0,
            duration_ms: 0,
            outcome: CallOutcome::Ok,
            error: None,
        };
        let mut served_by = None;
        let result = self
            .run_call(
                client,
                request,
                origin,
                arrived,
                &mut record,
                (&mut served_by, &mut dispatch.sent),
            )
            .await;
        record.duration_ms = millis(arrived.elapsed()).saturating_sub(record.queue_ms);
        match &result {
            Ok(ServerResult::CallToolResult(result)) if result.is_error == Some(true) => {
                record.outcome = CallOutcome::ToolError;
            }
            Ok(_) => {}
            Err(Failure::Gateway(message)) => {
                if record.error.is_none() {
                    record.error = Some(message.clone());
                }
            }
            Err(Failure::Protocol(err)) => {
                if record.outcome == CallOutcome::Ok {
                    record.outcome = CallOutcome::UpstreamFailure;
                }
                // The server's own text may quote the arguments; the log keeps only the code.
                record.error = Some(format!("the server answered with error {}", err.code.0));
            }
        }
        self.count_call(record.outcome, served_by);
        dispatch.outcome = Some(record.outcome);
        self.shared.calls.record(record);
        result
    }

    /// Adds one finished call to the counters of the current run. A call a
    /// run served (`served_by`, its generation) that ends after a restart
    /// belongs to that earlier run and is not counted; a call refused before
    /// any run served it counts for the current one.
    fn count_call(&self, outcome: CallOutcome, served_by: Option<u64>) {
        let mut info = lock(&self.info);
        if served_by.is_some_and(|generation| generation != info.generation) {
            return;
        }
        info.calls = info.calls.saturating_add(1);
        if is_failure(outcome) {
            info.errors = info.errors.saturating_add(1);
            info.last_error_at = Some(now_ms());
        }
    }

    async fn run_call(
        &self,
        client: &ClientId,
        request: ClientRequest,
        origin: &Origin<'_>,
        arrived: Instant,
        record: &mut CallRecord,
        (served_by, sent): (&mut Option<u64>, &mut bool),
    ) -> std::result::Result<ServerResult, Failure> {
        let queue_deadline = (self.spec.queue_timeout_seconds > 0)
            .then(|| arrived + Duration::from_secs(self.spec.queue_timeout_seconds));
        let grant = origin.grant;
        let context_ct = &origin.ct;
        let queue_cancel = grant.map_or(context_ct, |grant| &grant.revoked);
        let client_key = client.as_deref().unwrap_or(ANONYMOUS_CLIENT);
        let client_token = origin.meta.get_progress_token();
        let sink = client_token.clone().and_then(|token| {
            origin.peer.clone().map(|peer| PositionSink {
                peer,
                token,
                server: self.name().to_string(),
            })
        });

        let admission = tokio::select! {
            biased;
            () = context_ct.cancelled() => Err(Refusal::Cancelled),
            result = self.scheduler.admit(client_key, queue_deadline, queue_cancel, sink) => result,
        };
        let ticket = match admission {
            Ok(ticket) => ticket,
            Err(refusal) => {
                let (outcome, message) = self.describe_refusal(&refusal);
                record.outcome = outcome;
                record.queue_ms = millis(arrived.elapsed());
                return Err(Failure::Gateway(message));
            }
        };

        if queue_cancel.is_cancelled() {
            record.queue_ms = millis(arrived.elapsed());
            record.outcome = CallOutcome::Cancelled;
            return Err(Failure::Gateway("request cancelled".into()));
        }

        let ordered = self.spec.policy != Policy::Parallel;
        let dispatch = if ordered {
            Some(tokio::select! {
                biased;
                () = context_ct.cancelled() => {
                    record.outcome = CallOutcome::Cancelled;
                    record.queue_ms = millis(arrived.elapsed());
                    return Err(Failure::Gateway("request cancelled".into()));
                }
                guard = self.recovery.read() => guard,
            })
        } else {
            None
        };
        let lease = match self.acquire(queue_deadline, context_ct).await {
            Ok(lease) => {
                *served_by = Some(lease.generation);
                lease
            }
            Err(err) => {
                record.queue_ms = millis(arrived.elapsed());
                record.outcome = match err {
                    Error::Cancelled => CallOutcome::Cancelled,
                    Error::Backoff { .. } | Error::Reloading(_) | Error::Removed(_) => {
                        CallOutcome::Rejected
                    }
                    _ => CallOutcome::UpstreamFailure,
                };
                record.error = Some(log_text(&err));
                return Err(Failure::Gateway(err.to_string()));
            }
        };
        record.queue_ms = millis(arrived.elapsed());
        if self.cached_catalog().is_none() {
            // Started for a call before anyone read its catalog: read it on the side.
            self.spawn_catalog_refresh();
        }

        let mut options = PeerRequestOptions::default();
        let call_timeout = (self.spec.call_timeout_seconds > 0)
            .then(|| Duration::from_secs(self.spec.call_timeout_seconds));
        if !ordered {
            options.timeout = call_timeout;
        }
        // Client metadata travels on; rmcp replaces the progress token with its own.
        options.meta = Some(origin.meta.clone());
        // Progress for a request can arrive before `send` returns with its token; the relay
        // waits for pending routes instead of dropping such notifications.
        self.routes_pending.fetch_add(1, Ordering::SeqCst);
        // From here on the request may reach the server, whatever comes back: a failure to
        // send can still have written it whole.
        let send = lease.peer.send_cancellable_request(request, options);
        let mut account_changed = false;
        let dispatched = if let Some(scope) = origin.scope {
            scope.dispatch(self, &lease, send, sent).await
        } else {
            let mut send = std::pin::pin!(send);
            let guarded = std::future::poll_fn(|cx| {
                let mut poll = || {
                    *sent = true;
                    std::future::Future::poll(send.as_mut(), cx).map(Some)
                };
                if self.spec.oauth {
                    origin
                        .catalog
                        .and_then(|pin| {
                            self.with_dispatch_catalog(pin, lease.oauth_generation, |_| poll())
                        })
                        .unwrap_or_else(|| {
                            account_changed = true;
                            std::task::Poll::Ready(None)
                        })
                } else {
                    poll()
                }
            });
            match grant {
                Some(grant) => grant.dispatch(guarded).await.flatten(),
                None => guarded.await,
            }
        };
        let route = match (&dispatched, client_token, &origin.peer) {
            (Some(Ok(handle)), Some(token), Some(peer)) => Some(ProgressRoute::new(
                self,
                handle.progress_token.clone(),
                peer.clone(),
                token,
            )),
            _ => None,
        };
        self.routes_pending.fetch_sub(1, Ordering::SeqCst);
        self.routes_ready.notify_waiters();
        let Some(dispatched) = dispatched else {
            if account_changed {
                record.outcome = CallOutcome::Rejected;
                return Err(Failure::Gateway(
                    "the connector account or catalog changed".into(),
                ));
            }
            record.outcome = CallOutcome::Cancelled;
            return Err(Failure::Gateway("request cancelled".into()));
        };
        let handle = dispatched.map_err(|err| self.request_failed(&err, record))?;
        drop(dispatch);
        let result = if ordered {
            match self
                .wait_ordered_response(handle, call_timeout, context_ct, record)
                .await
            {
                Ordered::Done(result) => *result,
                Ordered::Abandoned { failure, pending } => {
                    // The caller gets its answer now; the server stays reserved in the
                    // background until it confirms or the grace runs out.
                    drop(route);
                    self.spawn_settle(lease, ticket, pending);
                    return Err(failure);
                }
            }
        } else {
            let request_id = handle.id.clone();
            tokio::select! {
                response = handle.await_response() => {
                    response.map_err(|err| self.request_failed(&err, record))
                }
                () = context_ct.cancelled() => {
                    let cancel = CancelledNotificationParam::new(
                        Some(request_id),
                        Some("cancelled by the client".into()),
                    );
                    let _ = lease.peer.notify_cancelled(cancel).await;
                    record.outcome = CallOutcome::Cancelled;
                    Err(Failure::Gateway("request cancelled".into()))
                }
            }
        };
        drop(route);
        drop(lease);
        drop(ticket);
        result
    }

    /// Waits for the answer to an ordered call. A cancel or timeout abandons the call, but
    /// keeps waiting for its answer: see [`Slot::settle`].
    async fn wait_ordered_response(
        &self,
        handle: RequestHandle<RoleClient>,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
        record: &mut CallRecord,
    ) -> Ordered {
        let id = handle.id.clone();
        let mut response: PendingResponse = Box::pin(handle.await_response());
        let deadline = async {
            match timeout {
                Some(timeout) => tokio::time::sleep(timeout).await,
                None => std::future::pending().await,
            }
        };
        let (failure, reason) = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                record.outcome = CallOutcome::Cancelled;
                (Failure::Gateway("request cancelled".into()), "cancelled by the client")
            }
            result = &mut response => {
                return Ordered::Done(Box::new(result.map_err(|err| self.request_failed(&err, record))));
            }
            () = deadline => {
                let timeout = timeout.unwrap_or_default();
                (self.request_failed(&rmcp::ServiceError::Timeout { timeout }, record), "request timed out")
            }
        };
        Ordered::Abandoned {
            failure,
            pending: Pending {
                id,
                reason,
                response,
            },
        }
    }

    /// Holds `lease` and `ticket` while an abandoned ordered call settles in the background.
    fn spawn_settle(&self, lease: Lease, ticket: Ticket, pending: Pending) {
        let Some(slot) = self.me.upgrade() else {
            return;
        };
        tokio::spawn(async move {
            slot.settle(lease, pending).await;
            // Only now may the next ordered request have the server.
            drop(ticket);
        });
    }

    /// Tells the server that an ordered call was abandoned and keeps new sends paused until
    /// the server answers that call or `cancel_grace` runs out. Without an answer the
    /// connection is replaced: a stdio server is restarted, an HTTP server gets a new
    /// connection (a new MCP session) on the next call.
    async fn settle(&self, lease: Lease, pending: Pending) {
        let deadline = tokio::time::Instant::now() + self.cancel_grace;
        let Pending {
            id,
            reason,
            mut response,
        } = pending;
        // rmcp forgets a request it cancels itself, and a late answer could then not confirm
        // that the server is done; the same notification sent as a custom one keeps it.
        // The pause is asked for first: the lock is fair, so from then on no new send of the
        // holder gets through, even while the notice is still on its way.
        let (pause, _) = tokio::join!(
            tokio::time::timeout_at(deadline, self.recovery.write()),
            tokio::time::timeout(
                CANCEL_SEND_BUDGET.max(self.cancel_grace),
                lease.peer.send_notification(cancel_notice(id, reason)),
            ),
        );
        let pause = pause.ok();
        let answered = matches!(
            tokio::time::timeout_at(deadline, &mut response).await,
            Ok(Ok(_) | Err(rmcp::ServiceError::McpError(_)))
        );
        if !answered {
            self.replace_generation(lease.generation).await;
        }
        drop(pause);
        drop(lease);
    }

    /// Drops the connection of `generation` after a call on it was never confirmed, unless
    /// other calls of the exclusive holder still run on it: those are not failed for another
    /// call's sake, and the connection is replaced once nothing is in flight.
    async fn replace_generation(&self, generation: u64) {
        let mut run = self.run.lock().await;
        if run.is_none() || lock(&self.info).generation != generation {
            return;
        }
        // One call is the abandoned one itself; catalog reads do not count.
        if self.spec.policy == Policy::Exclusive && self.calls_on(generation) > 1 {
            lock(&self.info).stale_generation = Some(generation);
            return;
        }
        tracing::info!(server = %self.name(), "an abandoned call was not confirmed; reconnecting");
        self.stop_locked(&mut run).await;
    }

    fn describe_refusal(&self, refusal: &Refusal) -> (CallOutcome, String) {
        let server = self.name();
        match refusal {
            Refusal::QueueFull { limit } => (
                CallOutcome::Rejected,
                format!(
                    "MCP server {server} is busy: its queue already holds {limit} waiting requests \
                     (the limit). Try again later."
                ),
            ),
            Refusal::Timeout { waited, position } => (
                CallOutcome::Timeout,
                format!(
                    "MCP server {server} is busy: this request waited {}s in its queue \
                     (still at position {position}) and was given up.",
                    waited.as_secs()
                ),
            ),
            Refusal::Cancelled => (CallOutcome::Cancelled, "request cancelled".into()),
        }
    }

    fn request_failed(&self, err: &rmcp::ServiceError, record: &mut CallRecord) -> Failure {
        match err {
            // A JSON-RPC error from the server itself is passed through unchanged.
            rmcp::ServiceError::McpError(err) => {
                record.outcome = CallOutcome::UpstreamFailure;
                Failure::Protocol(err.clone())
            }
            rmcp::ServiceError::Timeout { timeout } => {
                record.outcome = CallOutcome::Timeout;
                Failure::Gateway(format!(
                    "MCP server {} did not answer within {}s.",
                    self.name(),
                    timeout.as_secs()
                ))
            }
            other => {
                record.outcome = CallOutcome::UpstreamFailure;
                let message = if self.retired.is_cancelled() {
                    // Stopped under the call by a reload: say so, and that nothing repeats it.
                    format!(
                        "MCP server {} was {} while this call ran and was stopped before the call \
                         finished; the call was not repeated",
                        self.name(),
                        if self.removed.load(Ordering::SeqCst) {
                            "removed"
                        } else {
                            "changed"
                        }
                    )
                } else {
                    format!(
                        "MCP server {} failed: {}",
                        self.name(),
                        service_error_text(other)
                    )
                };
                record.error = Some(message.clone());
                lock(&self.info).last_error = Some(message.clone());
                Failure::Gateway(message)
            }
        }
    }

    /// Sends a progress notification of the server to the client that asked for it.
    pub(crate) async fn relay_progress(&self, mut params: ProgressNotificationParam) {
        let deadline = Instant::now() + ROUTE_WAIT;
        let route = loop {
            let ready = self.routes_ready.notified();
            if let Some(route) = lock(&self.progress).get(&params.progress_token).cloned() {
                break Some(route);
            }
            if self.routes_pending.load(Ordering::SeqCst) == 0 {
                break None;
            }
            if tokio::time::timeout_at(deadline.into(), ready)
                .await
                .is_err()
            {
                break None;
            }
        };
        if let Some((peer, client_token)) = route {
            params.progress_token = client_token;
            let _ = peer.notify_progress(params).await;
        }
    }

    /// Takes a lease on the running server, starting it first if needed.
    ///
    /// During backoff it waits for the next attempt if that comes before `deadline`.
    pub(crate) async fn acquire(
        &self,
        deadline: Option<Instant>,
        cancel: &CancellationToken,
    ) -> Result<Lease> {
        self.acquire_for(deadline, cancel, true).await
    }

    /// Calls still running on the connection of `generation`.
    fn calls_on(&self, generation: u64) -> u32 {
        lock(&self.calls).get(&generation).copied().unwrap_or(0)
    }

    /// [`Slot::acquire`] for a call (`call`) or for a catalog read, which is not a use of the
    /// server and does not keep a connection with an unconfirmed call alive.
    async fn acquire_for(
        &self,
        deadline: Option<Instant>,
        cancel: &CancellationToken,
        call: bool,
    ) -> Result<Lease> {
        let me = self.me.upgrade().ok_or(Error::ShuttingDown)?;
        loop {
            let mut run = self.run.lock().await;
            // A caller may have obtained the old slot while a reload was stopping it.
            self.ensure_serving()?;
            if let Some(upstream) = run.as_mut()
                && upstream.is_closed()
            {
                tracing::warn!(server = %self.name(), "the server went away");
                if let Some(dead) = run.take() {
                    dead.stop().await;
                }
                self.record_failure("the server exited unexpectedly".into(), false);
            }
            let stale = {
                let info = lock(&self.info);
                info.stale_generation
                    .filter(|stale| *stale == info.generation)
            };
            // Only calls on that connection keep it; a catalog read is simply repeated.
            if run.is_some() && stale.is_some_and(|stale| self.calls_on(stale) == 0) {
                tracing::info!(server = %self.name(), "replacing a connection with an unconfirmed call");
                self.stop_locked(&mut run).await;
            }
            if run.is_none() {
                let wait = {
                    let info = lock(&self.info);
                    match (info.state, info.next_attempt) {
                        (Some(ServerState::Backoff), Some(next)) => Some((
                            next.saturating_duration_since(Instant::now()),
                            info.last_error.clone(),
                        )),
                        _ => None,
                    }
                };
                if let Some((wait, last_error)) = wait
                    && !wait.is_zero()
                {
                    drop(run);
                    if deadline.is_some_and(|deadline| Instant::now() + wait > deadline) {
                        return Err(Error::Backoff {
                            server: self.name().clone(),
                            retry_in_seconds: wait.as_secs().max(1),
                            last_error: last_error.unwrap_or_default(),
                        });
                    }
                    #[cfg(test)]
                    self.hooks.backoff_sleeping.add_permits(1);
                    tokio::select! {
                        () = tokio::time::sleep(wait) => continue,
                        () = cancel.cancelled() => return Err(Error::Cancelled),
                        () = self.retired.cancelled() => return Err(self.retired_error()),
                        () = self.shared.closing.cancelled() => return Err(Error::ShuttingDown),
                    }
                }
                let upstream = self.start_locked(&me, false).await?;
                *run = Some(upstream);
            }
            let Some(upstream) = run.as_ref() else {
                continue;
            };
            self.in_flight.fetch_add(1, Ordering::SeqCst);
            let generation = lock(&self.info).generation;
            if call {
                *lock(&self.calls).entry(generation).or_default() += 1;
            }
            return Ok(Lease {
                slot: me,
                peer: upstream.peer(),
                credential_revision: upstream.credential_revision.clone(),
                oauth_generation: upstream.oauth_generation,
                generation,
                activity: call,
            });
        }
    }

    /// Fails when the slot no longer serves: the gateway is closing or a reload retired it.
    fn ensure_serving(&self) -> Result<()> {
        if self.shared.closing.is_cancelled() {
            return Err(Error::ShuttingDown);
        }
        if self.retired.is_cancelled() {
            return Err(self.retired_error());
        }
        Ok(())
    }

    /// Why a retired slot refuses: its server was removed, or a reload is replacing it.
    fn retired_error(&self) -> Error {
        if self.removed.load(Ordering::SeqCst) {
            Error::Removed(self.name().clone())
        } else {
            Error::Reloading(self.name().clone())
        }
    }

    /// Starts the server. The caller holds `run`.
    async fn start_locked(&self, me: &Arc<Slot>, in_background: bool) -> Result<Upstream> {
        self.set_state(ServerState::Starting, None);
        tracing::info!(server = %self.name(), "starting {}", describe(&self.spec.transport));
        let spec = self.spec.clone();
        let unchanged = tokio::task::spawn_blocking(move || crate::spec::program_content(&spec))
            .await
            .is_ok_and(|now| now == self.program_content);
        let connect = async {
            if !unchanged {
                // An edited script behind an approved command line would run with the
                // server's secrets: it waits for the owner's look at a reload.
                return Err(Error::ProgramChanged(self.name().clone()));
            }
            let oauth = lock(&self.oauth).clone();
            Upstream::start(
                &self.spec,
                self.shared.secrets.as_ref(),
                client_for(me),
                oauth,
            )
            .await
        };
        let result = tokio::select! {
            biased;
            () = self.shared.closing.cancelled() => {
                // Dropping a partial stdio start closes the job containing its process tree.
                self.set_state(ServerState::Stopped, None);
                return Err(Error::ShuttingDown);
            }
            () = self.retired.cancelled() => {
                // A reload waits for this slot to stop; it must not wait out the start timeout.
                self.set_state(ServerState::Stopped, None);
                return Err(self.retired_error());
            }
            result = connect => result,
        };
        let upstream = match result {
            Ok(upstream) => upstream,
            Err(err) => {
                tracing::warn!(
                    server = %self.name(),
                    "start failed: {}",
                    self.shared.redact.redact(&err.to_string())
                );
                if is_permanent(&err) {
                    let mut info = lock(&self.info);
                    info.last_error = Some(err.to_string());
                    info.next_attempt = None;
                    info.next_attempt_at = None;
                    drop(info);
                    self.set_state(ServerState::Failed, None);
                } else {
                    self.record_failure(err.to_string(), in_background);
                }
                return Err(err);
            }
        };
        let generation = {
            let mut info = lock(&self.info);
            info.starts += 1;
            info.generation += 1;
            // The counters describe the run that starts now.
            info.calls = 0;
            info.errors = 0;
            info.last_error_at = None;
            info.next_attempt = None;
            info.next_attempt_at = None;
            info.running_since = Some(Instant::now());
            info.generation
        };
        if !in_background {
            // Someone is waiting for this start; a restart after a crash is nobody's use.
            *lock(&self.last_activity) = Instant::now();
        }
        self.set_state(ServerState::Running, upstream.pid());

        // Without a catalog, whoever started the server reads it; a cached one may be stale
        // and is compared in the background.
        if self.discard_oauth_catalog() || self.cached_catalog().is_some() {
            self.spawn_catalog_refresh();
        }
        self.spawn_idle_timer(generation);
        self.spawn_probe(generation);
        Ok(upstream)
    }

    /// Counts a failed start or a crash and decides what comes next: a delayed retry
    /// ([`ServerState::Backoff`]) or giving up ([`ServerState::Failed`]).
    fn record_failure(&self, error: String, retry_in_background: bool) {
        let supervision = &self.shared.supervision;
        let delay = {
            let mut info = lock(&self.info);
            if info
                .running_since
                .is_some_and(|since| since.elapsed() >= supervision.healthy_after)
            {
                info.failures = 0;
            }
            info.running_since = None;
            info.failures += 1;
            info.last_error = Some(error);
            if info.failures > supervision.max_failures {
                info.next_attempt = None;
                info.next_attempt_at = None;
                None
            } else {
                let exponent = info.failures.saturating_sub(1).min(20);
                let delay = supervision
                    .backoff_base
                    .saturating_mul(1 << exponent)
                    .min(supervision.backoff_max);
                info.next_attempt = Some(Instant::now() + delay);
                info.next_attempt_at =
                    Some(now_ms() + i64::try_from(delay.as_millis()).unwrap_or(i64::MAX));
                Some(delay)
            }
        };
        match delay {
            None => {
                tracing::warn!(server = %self.name(), "giving up after repeated failures");
                self.set_state(ServerState::Failed, None);
            }
            Some(delay) => {
                tracing::info!(server = %self.name(), "next start attempt in {delay:?}");
                self.set_state(ServerState::Backoff, None);
                if retry_in_background {
                    self.spawn_restart(delay);
                }
            }
        }
    }

    /// Starts the server again after `delay`, unless something else changed its state.
    fn spawn_restart(&self, delay: Duration) {
        let me = self.me.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(slot) = me.upgrade() else { return };
            if slot.shared.closing.is_cancelled() || slot.retired.is_cancelled() {
                return;
            }
            let mut run = slot.run.lock().await;
            let backoff = lock(&slot.info).state == Some(ServerState::Backoff);
            if run.is_some() || !backoff {
                return;
            }
            if slot.idle_expired() {
                // It would only be stopped again for idleness; the next call starts it.
                tracing::info!(server = %slot.name(), "not restarting an idle server");
                {
                    let mut info = lock(&slot.info);
                    info.next_attempt = None;
                    info.next_attempt_at = None;
                }
                slot.set_state(ServerState::Stopped, None);
                return;
            }
            if let Ok(upstream) = slot.start_locked(&slot, true).await {
                *run = Some(upstream);
            }
        });
    }

    fn spawn_probe(&self, generation: u64) {
        let interval = self.shared.supervision.probe_interval;
        if interval.is_zero() {
            return;
        }
        let me = self.me.clone();
        tokio::spawn(async move {
            let mut misses = 0u32;
            loop {
                tokio::time::sleep(interval).await;
                let Some(slot) = me.upgrade() else { return };
                match slot.probe(generation, &mut misses).await {
                    Probe::Continue => {}
                    Probe::Done => return,
                }
            }
        });
    }

    async fn probe(&self, generation: u64, misses: &mut u32) -> Probe {
        let peer = {
            let mut run = self.run.lock().await;
            if lock(&self.info).generation != generation {
                return Probe::Done;
            }
            let Some(upstream) = run.as_mut() else {
                return Probe::Done;
            };
            if upstream.is_closed() {
                tracing::warn!(server = %self.name(), "the server process is gone");
                if let Some(dead) = run.take() {
                    dead.stop().await;
                }
                self.record_failure("the server exited unexpectedly".into(), true);
                return Probe::Done;
            }
            if self.in_flight.load(Ordering::SeqCst) > 0 {
                // A server busy with a request may not answer before it is done.
                return Probe::Continue;
            }
            upstream.peer()
        };
        let timeout = self.shared.supervision.probe_timeout;
        let healthy = match tokio::time::timeout(
            timeout,
            peer.send_request(ClientRequest::PingRequest(PingRequest::default())),
        )
        .await
        {
            Ok(Ok(_)) => true,
            Ok(Err(rmcp::ServiceError::McpError(err)))
                if err.code == ErrorCode::METHOD_NOT_FOUND =>
            {
                // Some servers do not implement ping; any real answer proves it is alive.
                matches!(
                    tokio::time::timeout(timeout, peer.list_tools(None)).await,
                    Ok(Ok(_))
                )
            }
            _ => false,
        };
        if healthy {
            *misses = 0;
            return Probe::Continue;
        }
        if self.in_flight.load(Ordering::SeqCst) > 0 {
            // A request arrived while the probe waited: the silence may be its doing.
            return Probe::Continue;
        }
        *misses += 1;
        tracing::warn!(server = %self.name(), misses = *misses, "health probe failed");
        if *misses < self.shared.supervision.probe_misses {
            return Probe::Continue;
        }
        let mut run = self.run.lock().await;
        if lock(&self.info).generation != generation {
            return Probe::Done;
        }
        if let Some(stuck) = run.take() {
            stuck.stop().await;
        }
        self.record_failure("the server stopped answering health probes".into(), true);
        Probe::Done
    }

    /// Re-reads the catalog from the running server without delaying anyone.
    pub(crate) fn spawn_catalog_refresh(&self) {
        let previous = self
            .refresh_state
            .fetch_or(REFRESH_RUNNING | REFRESH_REQUESTED, Ordering::SeqCst);
        if previous & REFRESH_RUNNING != 0 {
            return;
        }
        let me = self.me.clone();
        tokio::spawn(async move {
            let Some(slot) = me.upgrade() else { return };
            loop {
                // Notifications received during discovery share a single follow-up read.
                slot.refresh_state
                    .fetch_and(!REFRESH_REQUESTED, Ordering::SeqCst);
                slot.refresh_catalog().await;
                if slot
                    .refresh_state
                    .compare_exchange(REFRESH_RUNNING, 0, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    break;
                }
            }
        });
    }

    /// Reads the catalog again; a failed read keeps the catalog there is.
    async fn refresh_catalog(&self) {
        #[cfg(test)]
        self.hooks.refresh_waiting.add_permits(1);
        let discovery = self.discovery.lock().await;
        let (peer, generation) = {
            let run = self.run.lock().await;
            if self.retired.is_cancelled() || self.shared.closing.is_cancelled() {
                return;
            }
            let Some(upstream) = run.as_ref() else { return };
            (upstream.peer(), lock(&self.info).generation)
        };
        #[cfg(test)]
        self.hooks.refresh_listing.add_permits(1);
        match self.discover(&peer).await {
            Ok(catalog) => {
                let _ = self.set_catalog(catalog, generation, discovery).await;
            }
            Err(err) => {
                tracing::warn!(
                    server = %self.name(),
                    "catalog refresh failed, keeping the catalog there is: {}",
                    self.shared.redact.redact(&err.to_string())
                );
            }
        }
    }

    /// Caches `catalog` and tells connected clients which lists changed, compared with the
    /// catalog it replaces or, for the first catalog after a reload, the one they listed.
    /// Both readers hold `discovery` until the ordered publication and save are complete.
    async fn set_catalog(
        &self,
        catalog: Catalog,
        generation: u64,
        discovery: tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<Arc<Catalog>> {
        let run = self.run.lock().await;
        self.ensure_serving()?;
        if run
            .as_ref()
            .is_none_or(|upstream| upstream.peer().is_transport_closed())
            || lock(&self.info).generation != generation
        {
            return Err(Error::Upstream {
                server: self.name().clone(),
                message: "the connection changed during catalog discovery".into(),
            });
        }
        let (catalog, previous) = {
            let mut current = self.catalog.write().unwrap_or_else(PoisonError::into_inner);
            // A repeated identical listing on this connection leaves queued snapshots valid.
            let catalog = match current.as_ref() {
                Some(previous) if self.spec.oauth && **previous == catalog => Arc::clone(previous),
                _ => Arc::new(catalog),
            };
            let previous = current.replace(Arc::clone(&catalog));
            (catalog, previous)
        };
        drop(run);
        let baseline = lock(&self.baseline).take();
        let changes = previous
            .as_deref()
            .or(baseline.as_deref())
            .map_or(Changes::default(), |previous| {
                catalog.changes_since(previous)
            });
        if !self.spec.oauth
            && previous.as_deref() != Some(&*catalog)
            && let Err(err) = self.shared.store.save(self.name(), &catalog).await
        {
            tracing::warn!(server = %self.name(), "could not cache the catalog: {err}");
        }
        let _ = self.shared.events.send(GatewayEvent::CatalogUpdated {
            server: self.name().clone(),
            tool_count: count(catalog.tools.len()),
        });
        // Notifications only ask clients to re-read, and slow listeners must not delay reload.
        drop(discovery);
        if changes.any() {
            tracing::debug!(server = %self.name(), ?changes, "catalog changed");
            tokio::select! {
                biased;
                () = self.shared.closing.cancelled() => {}
                () = self.audience.notify(changes) => {}
            }
        }
        Ok(catalog)
    }

    fn spawn_idle_timer(&self, generation: u64) {
        if self.spec.idle_stop_seconds == 0 {
            return;
        }
        let idle = Duration::from_secs(self.spec.idle_stop_seconds);
        let me = self.me.clone();
        // A restart after a crash does not restart the idle clock: the first check comes when
        // the time since the last call is up.
        let quiet = lock(&self.last_activity).elapsed();
        tokio::spawn(async move {
            let mut wait = idle.saturating_sub(quiet);
            loop {
                tokio::time::sleep(wait).await;
                let Some(slot) = me.upgrade() else { return };
                match slot.idle_check(generation, idle).await {
                    Some(next) => wait = next,
                    None => return,
                }
            }
        });
    }

    /// Stops the server if it has been idle for `idle`. Returns how long to wait before the
    /// next check, or `None` when this timer is done.
    async fn idle_check(&self, generation: u64, idle: Duration) -> Option<Duration> {
        let mut run = self.run.lock().await;
        if run.is_none() || lock(&self.info).generation != generation {
            return None;
        }
        if self.in_flight.load(Ordering::SeqCst) > 0 {
            // A catalog read does not reset the clock, so look again soon after it.
            return Some(idle.min(BUSY_RECHECK));
        }
        let quiet = lock(&self.last_activity).elapsed();
        if quiet < idle {
            return Some(idle - quiet);
        }
        tracing::info!(server = %self.name(), "stopping after {}s idle", idle.as_secs());
        if let Some(upstream) = run.take() {
            upstream.stop().await;
        }
        lock(&self.info).running_since = None;
        self.set_state(ServerState::Stopped, None);
        None
    }

    /// Whether the time since the last call is past the idle stop time.
    fn idle_expired(&self) -> bool {
        self.spec.idle_stop_seconds > 0
            && lock(&self.last_activity).elapsed()
                >= Duration::from_secs(self.spec.idle_stop_seconds)
    }

    pub(crate) async fn replace_oauth(
        &self,
        next: Option<crate::upstream::oauth::OAuthHttp>,
    ) -> Result<()> {
        self.replace_oauth_if(next, |publish| publish()).await
    }

    pub(crate) async fn replace_oauth_if(
        &self,
        next: Option<crate::upstream::oauth::OAuthHttp>,
        publish: impl FnOnce(Box<dyn FnOnce() + '_>) + Send,
    ) -> Result<()> {
        if !self.spec.oauth {
            return Err(crate::upstream::oauth::unavailable(&self.spec));
        }
        // Catalog publication takes these locks in the same order. An old generation
        // cannot publish its catalog after an account has changed.
        let publication = self.discovery.lock().await;
        let mut run = self.run.lock().await;
        self.ensure_serving()?;
        let previous = {
            // Readers that observe the new grant cannot obtain the old account's catalog.
            let mut catalog = self.catalog.write().unwrap_or_else(PoisonError::into_inner);
            let mut oauth = lock(&self.oauth);
            let mut changed = None;
            publish(Box::new(|| {
                changed = Some((std::mem::replace(&mut *oauth, next), catalog.take()));
            }));
            let (old_grant, old_catalog) =
                changed.ok_or_else(|| crate::upstream::oauth::unavailable(&self.spec))?;
            if let Some(previous) = old_grant {
                previous.revoke();
            }
            old_catalog
        };
        lock(&self.baseline).take();
        self.stop_locked(&mut run).await;
        lock(&self.info).failures = 0;
        drop(run);
        drop(publication);
        self.audience
            .notify(Changes::all_of(previous.as_deref()))
            .await;
        Ok(())
    }

    /// Stops the server now. Requests in flight fail; the next request starts it again.
    pub(crate) async fn stop(&self) {
        let mut run = self.run.lock().await;
        self.stop_locked(&mut run).await;
    }

    async fn stop_locked(&self, run: &mut Option<Upstream>) {
        self.discard_oauth_catalog();
        if let Some(upstream) = run.take() {
            tracing::info!(server = %self.name(), "stopping");
            upstream.stop().await;
        }
        {
            let mut info = lock(&self.info);
            info.next_attempt = None;
            info.next_attempt_at = None;
            info.running_since = None;
            info.stale_generation = None;
        }
        self.set_state(ServerState::Stopped, None);
    }

    /// Stops the server for good: it was `removed` from the configuration, or a reload
    /// replaces it. New requests are refused at once; requests already running get up to
    /// [`Supervision::reload_drain`](crate::Supervision::reload_drain) to finish before the
    /// process is stopped under them.
    pub(crate) async fn retire(&self, removed: bool) {
        self.removed.store(removed, Ordering::SeqCst);
        self.retired.cancel();
        self.drain(self.shared.supervision.reload_drain).await;
        self.stop().await;
        // The replacement uses the same on-disk path, so wait out any final save.
        let _publication = self.discovery.lock().await;
    }

    /// Waits until no lease is out, or `bound` has passed.
    async fn drain(&self, bound: Duration) {
        let deadline = tokio::time::Instant::now() + bound;
        loop {
            let drained = self.drained.notified();
            tokio::pin!(drained);
            // Registered before the count is read, so a lease ending in between still wakes us.
            drained.as_mut().enable();
            let left = self.in_flight.load(Ordering::SeqCst);
            if left == 0 {
                return;
            }
            if tokio::time::timeout_at(deadline, drained).await.is_err() {
                tracing::info!(server = %self.name(), left, "stopping with requests still running");
                return;
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn hold_run_for_test(&self) -> impl Drop + '_ {
        self.run.lock().await
    }

    #[cfg(test)]
    pub(crate) async fn wait_until_retired_for_test(&self) {
        self.retired.cancelled().await;
    }

    /// Stops the server and starts it again, forgetting earlier failures.
    pub(crate) async fn restart(&self) -> Result<()> {
        self.stop().await;
        lock(&self.info).failures = 0;
        drop(self.acquire(None, &CancellationToken::new()).await?);
        Ok(())
    }

    fn set_state(&self, state: ServerState, pid: Option<u32>) {
        {
            let mut info = lock(&self.info);
            if info.state == Some(state) && info.pid == pid {
                return;
            }
            info.state = Some(state);
            info.pid = pid;
        }
        let _ = self.shared.events.send(GatewayEvent::StateChanged {
            server: self.name().clone(),
            state,
        });
    }

    pub(crate) fn status(&self) -> ServerStatus {
        let (lease_holder, queue) = self.scheduler.snapshot();
        let info = lock(&self.info);
        let catalog = self.cached_catalog();
        ServerStatus {
            name: self.name().clone(),
            state: info.state.unwrap_or(ServerState::Stopped),
            policy: self.spec.policy,
            pid: info.pid,
            tool_count: catalog.as_ref().map(|catalog| count(catalog.tools.len())),
            in_flight: self.in_flight.load(Ordering::SeqCst),
            queued: count(queue.len()),
            restarts: info.starts.saturating_sub(1),
            // Shown in the panel: masked like the call log.
            last_error: info
                .last_error
                .as_deref()
                .map(|text| self.shared.redact.redact(text).into_owned()),
            last_used_at: info.last_used_at,
            catalog_cached: catalog.is_some(),
            lease_holder,
            queue,
            next_attempt_at: info.next_attempt_at,
            calls: Some(info.calls),
            errors: Some(info.errors),
            last_error_at: info.last_error_at,
            // Filled by the engine, which reads the process list once for every server.
            memory: None,
        }
    }
}

enum Probe {
    Continue,
    Done,
}

/// The answer to an upstream request, still awaited.
type PendingResponse = std::pin::Pin<
    Box<dyn Future<Output = std::result::Result<ServerResult, rmcp::ServiceError>> + Send>,
>;

/// An ordered call the client no longer waits for.
struct Pending {
    id: RequestId,
    reason: &'static str,
    response: PendingResponse,
}

/// How an ordered call ended for its caller.
enum Ordered {
    Done(Box<std::result::Result<ServerResult, Failure>>),
    /// Cancelled or timed out: the caller gets `failure`, the server still owes an answer.
    Abandoned {
        failure: Failure,
        pending: Pending,
    },
}

/// `notifications/cancelled` for `id`, built as a custom notification so that rmcp keeps
/// waiting for the request's answer.
fn cancel_notice(id: RequestId, reason: &str) -> ClientNotification {
    let params = serde_json::to_value(CancelledNotificationParam::new(
        Some(id),
        Some(reason.to_owned()),
    ))
    .ok();
    ClientNotification::CustomNotification(CustomNotification::new(CANCELLED_METHOD, params))
}

/// Failures that waiting would not fix.
fn is_permanent(err: &Error) -> bool {
    match err {
        Error::MissingSecret { .. }
        | Error::Secret { .. }
        | Error::InvalidHeader(_)
        | Error::ProgramChanged(_)
        | Error::InvalidConfig(_) => true,
        Error::Spawn { source, .. } => source.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

/// What the call log keeps of a failed start: the gateway's own words, without the text a
/// server or a library put into the error.
fn log_text(err: &Error) -> String {
    match err {
        Error::Connect { server, .. } => format!("could not connect to MCP server {server}"),
        Error::Upstream { server, .. } => format!("request to MCP server {server} failed"),
        Error::Backoff {
            server,
            retry_in_seconds,
            ..
        } => format!("MCP server {server} is failing; next attempt in {retry_in_seconds}s"),
        other => other.to_string(),
    }
}

/// Routes the progress of one upstream request back to its client while it runs.
struct ProgressRoute {
    slot: Weak<Slot>,
    upstream_token: ProgressToken,
}

impl ProgressRoute {
    fn new(
        slot: &Slot,
        upstream_token: ProgressToken,
        client: Peer<RoleServer>,
        client_token: ProgressToken,
    ) -> Self {
        lock(&slot.progress).insert(upstream_token.clone(), (client, client_token));
        Self {
            slot: slot.me.clone(),
            upstream_token,
        }
    }
}

impl Drop for ProgressRoute {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.upgrade() {
            lock(&slot.progress).remove(&self.upstream_token);
        }
    }
}

/// Turns a gateway error into the JSON-RPC error the client sees.
pub(crate) fn to_mcp(err: &Error) -> McpError {
    McpError::internal_error(err.to_string(), None)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn count(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::mcp::Transport;
    use serde_json::{Value, json};
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    use tokio::io::{
        AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
    };

    struct TestUpstream {
        read: Lines<BufReader<ReadHalf<DuplexStream>>>,
        write: WriteHalf<DuplexStream>,
    }

    impl TestUpstream {
        fn new(io: DuplexStream) -> Self {
            let (read, write) = tokio::io::split(io);
            Self {
                read: BufReader::new(read).lines(),
                write,
            }
        }

        async fn receive(&mut self) -> Value {
            let line = tokio::time::timeout(Duration::from_secs(5), self.read.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_str(&line).unwrap()
        }

        async fn answer(&mut self, request: &Value, result: Value) {
            let message = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
            self.write
                .write_all(format!("{message}\n").as_bytes())
                .await
                .unwrap();
        }

        async fn list(&mut self, request: &Value, name: &str) {
            assert_eq!(request["method"], "tools/list");
            self.answer(
                request,
                json!({"tools": [{"name": name, "inputSchema": {"type": "object"}}]}),
            )
            .await;
        }
    }

    fn http_slot(dir: &std::path::Path, url: &str, policy: Policy) -> Arc<Slot> {
        http_slot_with_grace(dir, url, policy, 1)
    }

    fn http_slot_with_grace(
        dir: &std::path::Path,
        url: &str,
        policy: Policy,
        grace_seconds: u64,
    ) -> Arc<Slot> {
        let server = ServerName::new("listing").unwrap();
        let (events, _) = broadcast::channel(8);
        let shared = Arc::new(Shared {
            secrets: Arc::new(crate::secret::NoSecrets),
            store: CatalogStore::new(dir.to_path_buf()),
            events,
            closing: CancellationToken::new(),
            calls: CallLog::new(
                None,
                0,
                Arc::new(LogRedactor::new(navak_redact::SharedKnown::new())),
            ),
            redact: Arc::new(LogRedactor::new(navak_redact::SharedKnown::new())),
            supervision: Supervision::default(),
            outbound: None,
        });
        let mut spec = ServerSpec::new(
            server,
            Transport::Http {
                url: url.into(),
                headers: Default::default(),
                secret_headers: Vec::new(),
            },
        );
        spec.policy = policy;
        spec.cancel_grace_seconds = grace_seconds;
        Slot::new(spec, shared, Arc::new(Audience::default()), None)
    }

    /// A call served by the run before a restart ends after the new run
    /// started: it belongs to the old run, not to the fresh counters.
    #[test]
    fn a_call_of_the_previous_run_should_not_count_for_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let slot = http_slot(dir.path(), "http://127.0.0.1:1/mcp", Policy::Parallel);
        lock(&slot.info).generation = 1;
        // The restart: a new run with fresh counters.
        {
            let mut info = lock(&slot.info);
            info.generation = 2;
            info.calls = 0;
            info.errors = 0;
            info.last_error_at = None;
        }

        slot.count_call(CallOutcome::UpstreamFailure, Some(1));
        let status = slot.status();

        assert_eq!(
            (status.calls, status.errors, status.last_error_at),
            (Some(0), Some(0), None),
            "a late call of the previous run was counted for the new one"
        );
    }

    fn test_record(slot: &Slot) -> CallRecord {
        CallRecord {
            at: 0,
            server: slot.name().clone(),
            kind: CallKind::Tool,
            name: None,
            client: None,
            queue_ms: 0,
            duration_ms: 0,
            outcome: CallOutcome::Ok,
            error: None,
        }
    }

    async fn send_ping(lease: &Lease) -> RequestHandle<RoleClient> {
        lease
            .peer
            .send_cancellable_request(
                ClientRequest::PingRequest(PingRequest::default()),
                PeerRequestOptions::no_options(),
            )
            .await
            .unwrap()
    }

    /// An HTTP endpoint that accepts connections and never answers.
    async fn silent_endpoint() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        });
        url
    }

    async fn connected_slot(dir: &std::path::Path, policy: Policy) -> (Arc<Slot>, TestUpstream) {
        connected_slot_with_grace(dir, policy, 1).await
    }

    async fn connected_slot_with_grace(
        dir: &std::path::Path,
        policy: Policy,
        grace_seconds: u64,
    ) -> (Arc<Slot>, TestUpstream) {
        let slot = http_slot_with_grace(dir, "http://127.0.0.1:1/mcp", policy, grace_seconds);
        let (client, remote) = tokio::io::duplex(8192);
        let mut remote = TestUpstream::new(remote);
        let (upstream, ()) =
            tokio::join!(Upstream::from_test_io(client_for(&slot), client), async {
                let init = remote.receive().await;
                assert_eq!(init["method"], "initialize");
                remote
                    .answer(
                        &init,
                        json!({
                            "protocolVersion": "2025-11-25",
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "listing", "version": "1"}
                        }),
                    )
                    .await;
                assert_eq!(
                    remote.receive().await["method"],
                    "notifications/initialized"
                );
            });
        *slot.run.lock().await = Some(upstream.unwrap());
        slot.set_state(ServerState::Running, None);
        (slot, remote)
    }

    #[tokio::test]
    async fn catalog_refresh_cannot_overwrite_a_newer_listing_with_an_old_reply() {
        let dir = tempfile::tempdir().unwrap();
        let (slot, mut remote) = connected_slot(dir.path(), Policy::Parallel).await;

        let first = tokio::spawn({
            let slot = slot.clone();
            async move { slot.refresh_catalog().await }
        });
        let stale = remote.receive().await;
        let second = tokio::spawn({
            let slot = slot.clone();
            async move { slot.refresh_catalog().await }
        });
        // The second refresh either lists while the first reply is outstanding, or it waits
        // for the first; the hooks say which, so the server can answer in the worst order.
        tokio::select! {
            biased;
            both = slot.hooks.refresh_listing.acquire_many(2) => {
                both.unwrap().forget();
                let fresh = remote.receive().await;
                remote.list(&fresh, "fresh").await;
                second.await.unwrap();
                remote.list(&stale, "stale").await;
                first.await.unwrap();
            }
            both = slot.hooks.refresh_waiting.acquire_many(2) => {
                both.unwrap().forget();
                assert!(slot.discovery.try_lock().is_err());
                remote.list(&stale, "stale").await;
                first.await.unwrap();
                let fresh = remote.receive().await;
                remote.list(&fresh, "fresh").await;
                second.await.unwrap();
            }
        }
        let cached = slot.cached_catalog().unwrap();
        let on_disk = slot
            .shared
            .store
            .load(slot.name(), &slot.spec_hash)
            .await
            .unwrap();
        assert_eq!(
            cached.tools[0].name.as_ref(),
            "fresh",
            "the old response overwrote the newer catalog"
        );
        assert_eq!(*cached, on_disk);
    }

    /// Sends a ping on `lease`, cancels it and hands it to the background settle.
    async fn abandon_ping(
        slot: &Arc<Slot>,
        remote: &mut TestUpstream,
        lease: Lease,
        ticket: Ticket,
    ) -> Value {
        let handle = send_ping(&lease).await;
        let pending = remote.receive().await;
        let cancel = CancellationToken::new();
        cancel.cancel();
        let mut record = test_record(slot);
        let Ordered::Abandoned {
            failure,
            pending: owed,
        } = slot
            .wait_ordered_response(handle, None, &cancel, &mut record)
            .await
        else {
            panic!("the cancelled call was not abandoned");
        };
        assert!(matches!(failure, Failure::Gateway(error) if error == "request cancelled"));
        assert_eq!(record.outcome, CallOutcome::Cancelled);
        slot.spawn_settle(lease, ticket, owed);
        let notice = remote.receive().await;
        assert_eq!(notice["method"], "notifications/cancelled");
        assert_eq!(notice["params"]["requestId"], pending["id"]);
        pending
    }

    async fn admit(slot: &Slot, client: &str) -> Ticket {
        slot.scheduler()
            .admit(client, None, &CancellationToken::new(), None)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_cancelled_ordered_call_tells_the_server_and_keeps_it_when_it_answers() {
        let dir = tempfile::tempdir().unwrap();
        // The answer arrives at once; the long grace only keeps a slow machine from failing.
        let (slot, mut remote) = connected_slot_with_grace(dir.path(), Policy::Serial, 600).await;
        let ticket = admit(&slot, "a").await;
        let lease = slot.acquire(None, &CancellationToken::new()).await.unwrap();
        let generation = lease.generation;
        let pending = abandon_ping(&slot, &mut remote, lease, ticket).await;

        let never = CancellationToken::new();
        let mut next = std::pin::pin!(slot.scheduler().admit("b", None, &never, None));
        assert!(
            poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx)))
                .await
                .is_pending(),
            "the next ordered request got the server before the old call was confirmed"
        );
        // A server that still answers the cancelled request confirms it is done.
        remote.answer(&pending, json!({})).await;
        let _turn = tokio::time::timeout(Duration::from_secs(10), next)
            .await
            .unwrap()
            .unwrap();
        let reused = slot.acquire(None, &CancellationToken::new()).await;
        assert_eq!(
            reused.as_ref().ok().map(|next| next.generation),
            Some(generation),
            "the server was dropped although it answered the cancelled call"
        );
        assert_eq!(slot.status().state, ServerState::Running);
    }

    #[tokio::test]
    async fn an_http_server_that_never_confirms_a_cancel_gets_a_fresh_connection() {
        let dir = tempfile::tempdir().unwrap();
        let (slot, mut remote) = connected_slot(dir.path(), Policy::Serial).await;
        let ticket = admit(&slot, "a").await;
        let lease = slot.acquire(None, &CancellationToken::new()).await.unwrap();
        abandon_ping(&slot, &mut remote, lease, ticket).await;
        // No answer: the next request gets its turn when the grace runs out.
        let _turn = tokio::time::timeout(Duration::from_secs(10), admit(&slot, "b"))
            .await
            .unwrap();
        assert_ne!(
            slot.status().state,
            ServerState::Failed,
            "the HTTP server was left blocked until an operator steps in"
        );
        let deadline = Some(Instant::now() + Duration::from_secs(30));
        let next = slot.acquire(deadline, &CancellationToken::new()).await;
        assert!(
            matches!(next, Err(Error::Connect { .. } | Error::ConnectTimeout(_))),
            "the next call did not try a fresh connection"
        );
        slot.stop().await;
        let after_stop = slot.acquire(deadline, &CancellationToken::new()).await;
        assert!(matches!(
            after_stop,
            Err(Error::Connect { .. } | Error::ConnectTimeout(_))
        ));
    }

    #[tokio::test]
    async fn cancelling_one_exclusive_call_spares_the_holders_other_calls() {
        let dir = tempfile::tempdir().unwrap();
        let (slot, mut remote) = connected_slot(dir.path(), Policy::Exclusive).await;
        let first_turn = admit(&slot, "a").await;
        let second_turn = admit(&slot, "a").await;
        let first = slot.acquire(None, &CancellationToken::new()).await.unwrap();
        let second = slot.acquire(None, &CancellationToken::new()).await.unwrap();
        let running = send_ping(&second).await;
        let other = remote.receive().await;
        abandon_ping(&slot, &mut remote, first, first_turn).await;

        // The grace runs out without an answer while the other call is still running.
        tokio::time::timeout(Duration::from_secs(10), async {
            while slot.in_flight.load(Ordering::SeqCst) > 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(slot.status().state, ServerState::Running);
        remote.answer(&other, json!({})).await;
        assert!(
            running.await_response().await.is_ok(),
            "the holder's other call failed because one of its calls was cancelled"
        );
        drop((second, second_turn));
        // Nothing runs on the unconfirmed connection any more: it is not handed out again.
        let next = slot
            .acquire(
                Some(Instant::now() + Duration::from_secs(30)),
                &CancellationToken::new(),
            )
            .await;
        assert!(matches!(
            next,
            Err(Error::Connect { .. } | Error::ConnectTimeout(_))
        ));
    }

    #[tokio::test]
    async fn retiring_a_slot_aborts_a_start_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let slot = http_slot(dir.path(), &silent_endpoint().await, Policy::Serial);
        let mut events = slot.shared.events.subscribe();
        let call = tokio::spawn({
            let slot = slot.clone();
            async move {
                slot.acquire(None, &CancellationToken::new())
                    .await
                    .err()
                    .map(|err| err.to_string())
            }
        });
        while !matches!(
            events.recv().await,
            Ok(GatewayEvent::StateChanged {
                state: ServerState::Starting,
                ..
            })
        ) {}
        tokio::time::timeout(Duration::from_secs(10), slot.retire(false))
            .await
            .expect("retiring waited for the start to time out");
        let error = call.await.unwrap().unwrap_or_default();
        assert!(error.contains("reload"), "misleading error: {error}");
    }

    #[tokio::test]
    async fn a_holder_call_cannot_slip_in_while_the_cancel_notice_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let (slot, mut remote) = connected_slot(dir.path(), Policy::Exclusive).await;
        let lease = slot.acquire(None, &CancellationToken::new()).await.unwrap();
        let handle = send_ping(&lease).await;
        remote.receive().await;
        let cancel = CancellationToken::new();
        cancel.cancel();
        let mut record = test_record(&slot);
        let Ordered::Abandoned { pending, .. } = slot
            .wait_ordered_response(handle, None, &cancel, &mut record)
            .await
        else {
            panic!("the cancelled call was not abandoned");
        };
        let mut settling = std::pin::pin!(slot.settle(lease, pending));
        // The notice is still on its way after the first poll.
        assert!(
            poll_fn(|cx| Poll::Ready(settling.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        assert!(
            slot.recovery.try_read().is_err(),
            "a new call of the holder could be sent while the cancellation was still on its way"
        );
    }

    #[tokio::test]
    async fn a_stale_connection_is_not_handed_on_while_only_a_catalog_read_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (slot, _remote) = connected_slot(dir.path(), Policy::Exclusive).await;
        let reading = slot
            .acquire_for(None, &CancellationToken::new(), false)
            .await
            .unwrap();
        let generation = reading.generation;
        // A cancelled call of the previous holder was never confirmed on this connection.
        lock(&slot.info).stale_generation = Some(generation);
        let next = slot
            .acquire(
                Some(Instant::now() + Duration::from_secs(30)),
                &CancellationToken::new(),
            )
            .await;
        assert!(
            !matches!(&next, Ok(lease) if lease.generation == generation),
            "the next call got the connection whose cancelled call was never confirmed"
        );
        drop(reading);
    }

    #[tokio::test]
    async fn retiring_a_slot_wakes_a_call_waiting_out_a_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let slot = http_slot(dir.path(), "http://127.0.0.1:1/mcp", Policy::Serial);
        {
            let mut info = lock(&slot.info);
            info.next_attempt = Some(Instant::now() + Duration::from_secs(300));
        }
        slot.set_state(ServerState::Backoff, None);
        let call = tokio::spawn({
            let slot = slot.clone();
            async move {
                slot.acquire(None, &CancellationToken::new())
                    .await
                    .err()
                    .map(|err| err.to_string())
            }
        });
        // Retire only once the call sleeps in the backoff, not before it looked at the slot.
        slot.hooks
            .backoff_sleeping
            .acquire()
            .await
            .unwrap()
            .forget();
        slot.retire(false).await;
        let error = tokio::time::timeout(Duration::from_secs(10), call)
            .await
            .expect("the call slept through the reload")
            .unwrap()
            .unwrap_or_default();
        assert!(error.contains("reload"), "misleading error: {error}");
    }
}

//! Engine side: accept clients on the named pipe and dispatch their calls.
//!
//! Security: every instance is created with `PIPE_REJECT_REMOTE_CLIENTS`, owned by the user
//! the engine runs as. LocalSystem can open a client handle with explicit I/O rights.
//! Only the owner can create additional instances. Clients check the owner before sending anything.

use std::future::Future;
use std::io;
use std::os::windows::io::AsHandle;
use std::sync::Arc;
use std::time::Duration;

use navak_core::model::SessionId;
use navak_win::pipe_owner::{Sid, current_user, process_handle_user};
use navak_win::pipe_peer::PeerProcess;
use serde::Serialize;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader, ReadHalf};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::{Notify, Semaphore, mpsc, watch};
use tokio::task::JoinSet;

use crate::bus::{ConnectionId, EventBus, Line, LiveTail, ResumePlan};
use crate::framing::{
    DEFAULT_MAX_FRAME_BYTES, FrameError, decode_object, encode_frame, read_frame,
};
use crate::protocol::call::{Call, Hello};
use crate::protocol::error::{ErrorCode, RpcError};
use crate::protocol::feed::ResumeEvents;
use crate::protocol::reply::{Reply, Response, Welcome};
use crate::roles::{self, ClientRole, ResolvedPeer, RoleResolver};
use crate::version::PROTOCOL_VERSION;

// Windows error codes returned by `CreateNamedPipeW` when the name is taken.
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_PIPE_BUSY: i32 = 231;

/// Settings of the server. Start from [`ServerConfig::new`] and adjust fields.
#[derive(Clone)]
pub struct ServerConfig {
    /// Full pipe name, `\\.\pipe\…`. Defaults to [`crate::pipe_name`].
    pub pipe_name: String,
    /// Engine version reported in `welcome`.
    pub engine_version: String,
    /// Longest accepted request line; longer lines close the connection.
    pub max_frame_bytes: usize,
    /// Outgoing lines (responses and events) buffered per connection.
    /// When an event does not fit, the client is disconnected.
    pub queue_capacity: usize,
    /// Calls of one connection handled at the same time; further requests wait.
    pub max_in_flight: usize,
    /// Time a new client has to send `hello`.
    pub handshake_timeout: Duration,
    /// Time one line may take to write before the client is considered dead.
    pub write_timeout: Duration,
    /// Time connections get to finish after shutdown is requested.
    pub shutdown_grace: Duration,
    /// Places each client in a role once, when it connects; every call is checked against
    /// it ([`crate::roles`]). `None`: same-user clients are the owner, for stand-in engines
    /// and tests of the transport.
    pub roles: Option<Arc<dyn RoleResolver>>,
}

impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerConfig")
            .field("pipe_name", &self.pipe_name)
            .field("engine_version", &self.engine_version)
            .field("max_frame_bytes", &self.max_frame_bytes)
            .field("queue_capacity", &self.queue_capacity)
            .field("max_in_flight", &self.max_in_flight)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("write_timeout", &self.write_timeout)
            .field("shutdown_grace", &self.shutdown_grace)
            .field("roles", &self.roles.is_some())
            .finish()
    }
}

impl ServerConfig {
    /// Defaults with the per-user pipe name (or `NAVAK_PIPE`).
    pub fn new(engine_version: impl Into<String>) -> Self {
        Self {
            pipe_name: crate::pipe::pipe_name(),
            engine_version: engine_version.into(),
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            queue_capacity: 1024,
            max_in_flight: 32,
            handshake_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(10),
            shutdown_grace: Duration::from_secs(3),
            roles: None,
        }
    }
}

/// Why the server could not start or keep accepting clients.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// Another engine owns the pipe.
    #[error("a Navak engine is already running (pipe {pipe} is taken)")]
    AlreadyRunning {
        /// The pipe name.
        pipe: String,
    },
    /// The pipe could not be created for another reason.
    #[error("cannot create pipe {pipe}: {source}")]
    Create {
        /// The pipe name.
        pipe: String,
        /// The operating-system error.
        source: io::Error,
    },
}

/// What the engine implements to answer calls.
///
/// `hello`, `events.subscribe`, `events.unsubscribe`, `summaries.subscribe`,
/// `summaries.unsubscribe`, `engine.subscribe` and `engine.unsubscribe` are
/// answered by the server itself and never reach the handler.
pub trait Handler: Send + Sync + 'static {
    /// Handle one call from the client behind `ctx`.
    ///
    /// The returned [`Reply`] must have the type the protocol promises for the
    /// call (see [`Reply::fits`]); otherwise the client receives `internal`.
    fn handle(
        &self,
        call: Call,
        ctx: ConnectionContext,
    ) -> impl Future<Output = Result<Reply, RpcError>> + Send;
}

/// The connection a call came from. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ConnectionContext {
    id: ConnectionId,
    protocol_minor: u32,
    client_name: Arc<str>,
    client_version: Arc<str>,
    role: Arc<ClientRole>,
    session_peer: Option<Arc<navak_win::pipe_peer::PeerProcess>>,
    desktop_window: Option<Arc<navak_win::pipe_peer::PeerProcess>>,
    bus: EventBus,
    closed: watch::Receiver<()>,
    registration: crate::bus::RegistrationLease,
}

impl ConnectionContext {
    /// The protocol minor advertised by this client in its hello.
    pub fn protocol_minor(&self) -> u32 {
        self.protocol_minor
    }

    /// The authenticated process of a session-scoped connection is still alive.
    pub fn session_peer_live(&self) -> bool {
        self.role.own_session().is_some() && self.peer_live()
    }

    fn peer_live(&self) -> bool {
        !self.is_closed()
            && self
                .session_peer
                .as_ref()
                .is_some_and(|p| matches!(p.is_running(), Ok(true)))
    }

    /// Lifetime of a desktop-reader call from an installed CLI in a live session job.
    /// This is a status signal only. The policy handler checks the requested operation.
    pub fn desktop_reader_lifetime(&self) -> Option<watch::Receiver<()>> {
        if !self.session_peer_live() {
            return None;
        }
        let path = self.session_peer.as_ref()?.image_path().ok()?;
        navak_win::pipe_peer::InstallDirs::of_current_exe()
            .direct_program(&path, "navak.exe")
            .then(|| self.closed.clone())
    }

    /// Live native host with a verified installed image and job placement.
    pub fn is_native_stop_host(&self) -> bool {
        *self.role == ClientRole::BrowserHost && self.peer_live()
    }

    /// Complete a short native-browser handoff while its original registration is live.
    /// Obtain domain locks before entering. Only the local owner registration may be nested.
    pub fn if_registered_native_host<T>(&self, commit: impl FnOnce() -> T) -> Option<T> {
        self.registration
            .if_registered(|| self.is_native_stop_host().then(commit))
            .flatten()
    }

    /// A live owner CLI or desktop directly beside the engine.
    pub fn is_browser_stop_owner(&self) -> bool {
        if !self.role.is_owner() || !self.peer_live() {
            return false;
        }
        let install = navak_win::pipe_peer::InstallDirs::of_current_exe();
        self.session_peer
            .as_ref()
            .and_then(|p| p.image_path().ok())
            .is_some_and(|path| {
                install.direct_program(&path, "navak.exe")
                    || install.direct_program(&path, "navak-app.exe")
            })
    }

    /// Identifier of the connection.
    pub fn id(&self) -> ConnectionId {
        self.id
    }

    /// Every connection accepted by this named-pipe server is local.
    pub fn client_kind(&self) -> crate::ClientKind<'_> {
        crate::ClientKind::Local
    }

    /// Client name from `hello`.
    pub fn client_name(&self) -> &str {
        &self.client_name
    }

    /// Client version from `hello`.
    pub fn client_version(&self) -> &str {
        &self.client_version
    }

    /// What the client is: the owner, or a process acting for an agent. Every call that
    /// reaches the handler has passed [`roles::check_call`] for it.
    pub fn role(&self) -> &ClientRole {
        &self.role
    }

    /// Whether the peer was positively identified as the installed desktop
    /// window, outside agent jobs, before its handshake.
    pub fn is_desktop_window(&self) -> bool {
        self.desktop_pid().is_some()
    }

    /// PID of the live installed desktop peer. The connection holds its process
    /// handle so an embedded child window can be attached to this same process.
    pub fn desktop_pid(&self) -> Option<u32> {
        let process = self.desktop_window.as_ref()?;
        process.is_running().ok()?.then(|| process.pid())
    }

    /// Publish one prepared result while the authenticated local owner is still registered.
    /// Take this guard last. The callback must not wait or acquire other domain locks.
    pub fn if_registered_owner<T>(&self, publish: impl FnOnce() -> T) -> Option<T> {
        self.registration
            .if_registered(|| (self.role().is_owner() && self.peer_live()).then(publish))
            .flatten()
    }

    /// Execute a short final commit while the authenticated desktop peer is still registered.
    /// Take this guard last. The closure must not call IPC, acquire other domain locks,
    /// encode, or wait for another task. A prepared SQLite transaction may perform its
    /// final commit here after obtaining its writer lock. Every bus removal retires the entry.
    pub fn if_registered_desktop<T>(
        &self,
        expected_pid: u32,
        commit: impl FnOnce() -> T,
    ) -> Option<T> {
        self.registration
            .if_registered(|| {
                (self.role().is_owner() && self.desktop_pid() == Some(expected_pid)).then(commit)
            })
            .flatten()
    }

    /// Deliver events of `session` (or of every session when `None`) to this connection.
    pub fn subscribe(&self, session: Option<SessionId>) {
        self.bus.subscribe(self.id, session);
    }

    /// Stop delivering events of `session`, or of every session when
    /// `None`. Changes of the session list keep coming; see
    /// [`Self::subscribe_summaries`].
    pub fn unsubscribe(&self, session: Option<&SessionId>) {
        self.bus.unsubscribe(self.id, session);
    }

    /// Start (`true`) or stop delivering changes of the session list.
    pub fn subscribe_summaries(&self, on: bool) {
        self.bus.subscribe_summaries(self.id, on);
    }

    /// Start (`true`) or stop delivering the engine-wide events (protocol 1.28).
    pub fn subscribe_engine(&self, on: bool) {
        self.bus.subscribe_engine(self.id, on);
    }

    /// Start resuming one session; see [`EventBus::begin_resume`].
    pub fn begin_resume(&self, params: ResumeEvents) -> Option<ResumePlan> {
        self.bus
            .begin_resume(self.id, params.session_id, params.after.as_ref())
    }

    /// The answer to the resume is queued; see [`EventBus::finish_resume`].
    pub fn finish_resume(&self) -> bool {
        self.bus.finish_resume(self.id)
    }

    /// Send `event` to this connection alone; see [`EventBus::send_to`].
    pub fn send_event(&self, event: &crate::Event) -> bool {
        self.bus.send_to(self.id, event)
    }

    /// Offer `event` to this connection alone, if it keeps up; see
    /// [`EventBus::offer_to`].
    pub fn offer_event(&self, event: &crate::Event) -> crate::Offered {
        self.bus.offer_to(self.id, event)
    }

    /// Completes once the connection is gone (at once if it already is), so
    /// the engine can let go of what it holds for the connection.
    pub async fn closed(&self) {
        let mut closed = self.closed.clone();
        while closed.changed().await.is_ok() {}
    }

    /// Whether the server has already dropped this connection.
    pub fn is_closed(&self) -> bool {
        self.closed.has_changed().is_err()
    }

    /// What the bus still holds of `session`; see [`EventBus::live_tail`].
    pub fn live_tail(&self, session: &SessionId) -> LiveTail {
        self.bus.live_tail(session)
    }
}

/// A bound server: owns the first pipe instance, so no other engine can start.
#[derive(Debug)]
pub struct Server {
    config: Arc<ServerConfig>,
    bus: EventBus,
    listener: NamedPipeServer,
}

impl Server {
    /// Claim the pipe. Fails fast with [`ServeError::AlreadyRunning`] when another
    /// engine holds it.
    pub fn bind(config: ServerConfig, bus: EventBus) -> Result<Self, ServeError> {
        let listener = create_instance(&config.pipe_name, true)?;
        Ok(Self {
            config: Arc::new(config),
            bus,
            listener,
        })
    }

    /// The pipe this server listens on.
    pub fn pipe_name(&self) -> &str {
        &self.config.pipe_name
    }

    /// Accept clients until `shutdown` completes, then close every connection.
    ///
    /// On shutdown the server stops accepting, tells each connection to stop
    /// reading, lets queued responses drain for up to `shutdown_grace`, and
    /// drops whatever is left.
    pub async fn serve<H, S>(self, handler: Arc<H>, shutdown: S) -> Result<(), ServeError>
    where
        H: Handler,
        S: Future<Output = ()>,
    {
        self.serve_phase(handler, shutdown, None, drop).await
    }

    /// Serve a restricted startup handler, drain its connections and retain the pipe name.
    /// The returned listener can then serve the regular handler without losing exclusivity.
    pub async fn serve_startup<H: Handler>(
        mut self,
        handler: Arc<H>,
        ready_or_stopped: impl Future<Output = ()>,
    ) -> Result<Self, ServeError> {
        let bus = std::mem::take(&mut self.bus);
        // Each accepted shutdown holds a receiver until its handler has run, even if the
        // connection is dropped during the drain. A stuck writer cannot hold this barrier.
        let (shutdowns, lease) = watch::channel(());
        let result = self
            .serve_phase(
                handler,
                ready_or_stopped,
                Some(lease),
                std::convert::identity,
            )
            .await;
        shutdowns.closed().await;
        let mut next = result?;
        next.bus = bus;
        Ok(next)
    }

    async fn serve_phase<H: Handler, R>(
        self,
        handler: Arc<H>,
        shutdown: impl Future<Output = ()>,
        startup: Option<watch::Receiver<()>>,
        finish: impl FnOnce(Self) -> R,
    ) -> Result<R, ServeError> {
        let Self {
            config,
            bus,
            mut listener,
        } = self;
        let (stop_tx, stop_rx) = watch::channel(false);
        let mut connections = JoinSet::new();
        let mut shutdown = std::pin::pin!(shutdown);
        let result = loop {
            tokio::select! {
                biased;
                () = &mut shutdown => break Ok(()),
                connected = listener.connect() => {
                    // Taken before anything else: the client existed by now, so a process
                    // created later only reuses its id.
                    let connected_at = std::time::SystemTime::now();
                    // Always put a fresh instance in place before handing the old
                    // one off, so a client never finds the name missing.
                    let next = match create_instance(&config.pipe_name, false) {
                        Ok(next) => next,
                        Err(err) => break Err(err),
                    };
                    let accepted = std::mem::replace(&mut listener, next);
                    match connected {
                        Ok(()) => {
                            connections.spawn(run_connection(
                                accepted,
                                Arc::clone(&handler),
                                bus.clone(),
                                Arc::clone(&config),
                                stop_rx.clone(),
                                connected_at,
                                startup.clone(),
                            ));
                        }
                        // The client went away between connecting and being
                        // accepted; nothing to serve.
                        Err(err) => tracing::debug!(error = %err, "pipe connect failed"),
                    }
                }
                Some(joined) = connections.join_next(), if !connections.is_empty() => {
                    if let Err(err) = joined {
                        tracing::error!(error = %err, "connection task failed");
                    }
                }
            }
        };
        let grace = config.shutdown_grace;
        let after = finish(Self {
            listener,
            config,
            bus,
        });
        // Receivers may already be gone; that only means nothing is left to stop.
        let _ = stop_tx.send(true);
        let drained = tokio::time::timeout(grace, async {
            while connections.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() {
            tracing::warn!(
                remaining = connections.len(),
                "connections did not finish in time"
            );
            connections.shutdown().await;
        }
        result.map(|()| after)
    }
}

/// Bind the pipe and serve until `shutdown` completes. See [`Server::serve`].
pub async fn serve<H, S>(
    config: ServerConfig,
    bus: EventBus,
    handler: Arc<H>,
    shutdown: S,
) -> Result<(), ServeError>
where
    H: Handler,
    S: Future<Output = ()>,
{
    Server::bind(config, bus)?.serve(handler, shutdown).await
}

/// Creates an engine pipe for this user and LocalSystem. Only this user can create more
/// instances under the same name. The instance is owned by this user by name,
/// which is what [`crate::Client`] checks before it sends
/// anything; any process that serves the engine's protocol, a stand-in engine in a test
/// included, creates its instances here.
///
/// Must be called inside a Tokio runtime with I/O enabled.
///
/// # Errors
/// [`ServeError::AlreadyRunning`] when `first` is set and the name is taken;
/// [`ServeError::Create`] for any other failure.
pub fn create_instance(pipe: &str, first: bool) -> Result<NamedPipeServer, ServeError> {
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first)
        .reject_remote_clients(true);
    navak_win::pipe_owner::create_engine_pipe(&options, pipe)
        .map_err(|err| match err {
            // Only the creation itself can mean the name is taken.
            navak_win::Error::Os {
                api: "CreateNamedPipeW",
                source,
            } => source,
            other => io::Error::other(other),
        })
        .map_err(|source| match source.raw_os_error() {
            Some(ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY) if first => ServeError::AlreadyRunning {
                pipe: pipe.to_owned(),
            },
            _ => ServeError::Create {
                pipe: pipe.to_owned(),
                source,
            },
        })
}

/// Queue a response for writing. A failure means the connection is closing,
/// so the response has nobody to go to.
async fn send_response(tx: &mpsc::Sender<Line>, response: &Response, max_frame_bytes: usize) {
    let line = match encode_frame(response, max_frame_bytes) {
        Ok(line) => line,
        Err(err) => {
            tracing::warn!(id = response.id, error = %err, "response replaced by an error");
            let fallback = Response::error(
                response.id,
                RpcError::internal(format!("result cannot be sent: {err}")),
            );
            match encode_frame(&fallback, max_frame_bytes) {
                Ok(line) => line,
                Err(_) => return,
            }
        }
    };
    let _ = tx.send(line.into()).await;
}

async fn run_connection<H: Handler>(
    pipe: NamedPipeServer,
    handler: Arc<H>,
    bus: EventBus,
    config: Arc<ServerConfig>,
    stop: watch::Receiver<bool>,
    connected_at: std::time::SystemTime,
    startup: Option<watch::Receiver<()>>,
) {
    // Decided before a single line is read, once for the whole connection. A handful of
    // system calls: not worth a blocking task, and nothing may be read before it is known.
    let peer = resolve_peer(
        &pipe,
        connected_at,
        current_user().ok().as_ref(),
        config.roles.as_deref(),
    );
    let (read_half, write_half) = tokio::io::split(pipe);
    let (tx, rx) = mpsc::channel::<Line>(config.queue_capacity.max(1));
    let kill = Arc::new(Notify::new());
    // Reader and writer run in this one task, so aborting the task on shutdown
    // releases the pipe handle for sure.
    tokio::join!(
        write_loop(write_half, rx, config.write_timeout, Arc::clone(&kill)),
        read_loop(
            read_half, tx, handler, bus, config, stop, kill, peer, startup
        ),
    );
}

fn resolve_peer(
    pipe: &NamedPipeServer,
    connected_at: std::time::SystemTime,
    expected_user: Option<&Sid>,
    roles: Option<&dyn RoleResolver>,
) -> ResolvedPeer {
    let unchecked = || ResolvedPeer::from(ClientRole::unchecked());
    let Some(expected_user) = expected_user else {
        return unchecked();
    };
    // Keep the handle open while the resolver inspects this same PID. An installed image
    // alone cannot identify the owner's desktop once other accounts may open the pipe.
    let Ok(process) = PeerProcess::of_pipe_client(pipe) else {
        return unchecked();
    };
    if !process
        .created_at()
        .is_ok_and(|created| created <= connected_at)
        || !process_handle_user(process.as_handle()).is_ok_and(|user| &user == expected_user)
    {
        return unchecked();
    }
    let mut peer = roles.map_or_else(
        || ResolvedPeer::from(ClientRole::Owner),
        |resolver| resolver.resolve(pipe, connected_at),
    );
    if peer.role.own_session().is_some()
        || peer.role == ClientRole::BrowserHost
        || peer.role.is_owner()
    {
        peer.session_peer = Some(Arc::new(process));
    }
    peer
}

/// The only writer of the pipe: lines from responses and events never interleave.
async fn write_loop<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut rx: mpsc::Receiver<Line>,
    write_timeout: Duration,
    kill: Arc<Notify>,
) {
    while let Some(line) = rx.recv().await {
        match tokio::time::timeout(write_timeout, writer.write_all(&line)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "client write failed");
                break;
            }
            Err(_) => {
                tracing::warn!("client stopped reading: write timed out, disconnecting");
                break;
            }
        }
    }
    // Stop the reader too if it is still waiting for requests.
    kill.notify_one();
    let _ = tokio::time::timeout(write_timeout, writer.flush()).await;
}

/// What the first frame of a connection turned out to be.
enum Handshake {
    Ok(u64, Hello),
    Rejected(u64, RpcError),
    Gone,
}

async fn read_hello(
    reader: &mut BufReader<ReadHalf<NamedPipeServer>>,
    buf: &mut Vec<u8>,
    max_frame_bytes: usize,
    role: &ClientRole,
) -> Handshake {
    match read_frame(reader, buf, max_frame_bytes).await {
        Ok(true) => {}
        Ok(false) => return Handshake::Gone,
        Err(FrameError::TooLarge { limit }) => return Handshake::Rejected(0, too_large(limit)),
        Err(_) => return Handshake::Gone,
    }
    match parse_request(buf, max_frame_bytes, role) {
        Ok((id, Call::Hello(hello))) => Handshake::Ok(id, hello),
        Ok((id, other)) => Handshake::Rejected(
            id,
            RpcError::new(
                ErrorCode::HandshakeRequired,
                format!(
                    "the first request must be `hello`, got `{}`",
                    other.method()
                ),
            ),
        ),
        Err((id, err)) => Handshake::Rejected(id, err),
    }
}

fn too_large(limit: usize) -> RpcError {
    RpcError::new(
        ErrorCode::FrameTooLarge,
        format!("request line exceeds the limit of {limit} bytes; closing the connection"),
    )
}

/// Split a request line into its id and call, and check the call against the client's
/// role: by the method name before the parameters are read, then the parsed call. The id is
/// recovered even when the call is invalid or refused, so the error reaches the right caller.
fn parse_request(
    line: &[u8],
    max: usize,
    role: &ClientRole,
) -> Result<(u64, Call), (u64, RpcError)> {
    let mut object: serde_json::Map<String, serde_json::Value> =
        decode_object(line, max).map_err(|err| (0, RpcError::bad_request(err.to_string())))?;
    let id = object
        .get("id")
        .and_then(serde_json::Value::as_u64)
        .filter(|id| *id != 0)
        .ok_or_else(|| (0, RpcError::bad_request("`id` must be a positive integer")))?;
    let method = match object.remove("method") {
        Some(serde_json::Value::String(method)) => method,
        _ => return Err((id, RpcError::bad_request("`method` must be a string"))),
    };
    roles::check_method(role, &method).map_err(|err| (id, err))?;
    let call = Call::from_parts(&method, object.remove("params")).map_err(|err| (id, err))?;
    roles::check_call(role, &call).map_err(|err| (id, err))?;
    Ok((id, call))
}

#[expect(
    clippy::too_many_arguments,
    reason = "the parts of one connection, handed over once by `run_connection`"
)]
async fn read_loop<H: Handler>(
    read_half: ReadHalf<NamedPipeServer>,
    tx: mpsc::Sender<Line>,
    handler: Arc<H>,
    bus: EventBus,
    config: Arc<ServerConfig>,
    mut stop: watch::Receiver<bool>,
    kill: Arc<Notify>,
    peer: ResolvedPeer,
    startup: Option<watch::Receiver<()>>,
) {
    let ResolvedPeer {
        role,
        session_peer,
        desktop_window,
    } = peer;
    let mut reader = BufReader::new(read_half);
    let mut buf = Vec::new();
    let max = config.max_frame_bytes;

    let handshake = tokio::select! {
        _ = stop.wait_for(|stop| *stop) => return,
        () = kill.notified() => return,
        result = tokio::time::timeout(config.handshake_timeout, read_hello(&mut reader, &mut buf, max, &role)) => result,
    };
    let (hello_id, hello) = match handshake {
        Ok(Handshake::Ok(id, hello)) => (id, hello),
        Ok(Handshake::Rejected(id, err)) => {
            send_response(&tx, &Response::error(id, err), max).await;
            return;
        }
        Ok(Handshake::Gone) => return,
        Err(_) => {
            tracing::debug!("client did not send hello in time");
            return;
        }
    };
    let Some(protocol_version) = hello.accepted_protocol() else {
        let err = RpcError::new(
            ErrorCode::UnsupportedVersion,
            format!(
                "engine speaks protocol {PROTOCOL_VERSION}, client `{}` speaks {}; update the older one",
                hello.client_name, hello.protocol_version
            ),
        );
        send_response(&tx, &Response::error(hello_id, err), max).await;
        return;
    };
    let welcome = Reply::Welcome(Welcome {
        protocol_version,
        engine_version: config.engine_version.clone(),
        pid: std::process::id(),
    });
    match Response::ok(hello_id, &welcome) {
        Ok(response) => send_response(&tx, &response, max).await,
        Err(_) => return,
    }

    // An agent's connection is neither counted among the clients that could answer an
    // agent's request, nor sent anything beyond the events of its own session.
    let registration = bus.register_client(
        tx.clone(),
        Arc::clone(&kill),
        Some(hello.protocol_version),
        !role.is_owner(),
    );
    let ctx = ConnectionContext {
        id: registration.id(),
        protocol_minor: hello.protocol_version.minor,
        client_name: hello.client_name.into(),
        client_version: hello.client_version.into(),
        role: Arc::new(role),
        session_peer,
        desktop_window,
        bus,
        closed: registration.closed(),
        registration: registration.lease.clone(),
    };
    tracing::debug!(
        connection = %ctx.id,
        client = ctx.client_name(),
        owner = ctx.role.is_owner(),
        "client connected"
    );
    let in_flight = Arc::new(Semaphore::new(config.max_in_flight.max(1)));
    let mut calls = JoinSet::new();

    loop {
        // `read_frame` is not cancellation-safe, so only branches that end the
        // connection may race it.
        let frame = tokio::select! {
            _ = stop.wait_for(|stop| *stop) => break,
            () = kill.notified() => break,
            frame = read_frame(&mut reader, &mut buf, max) => frame,
        };
        match frame {
            Ok(true) => {}
            Ok(false) => break,
            Err(FrameError::TooLarge { limit }) => {
                send_response(&tx, &Response::error(0, too_large(limit)), max).await;
                break;
            }
            Err(err) => {
                tracing::debug!(connection = %ctx.id, error = %err, "client read failed");
                break;
            }
        }
        while calls.try_join_next().is_some() {}

        let (id, call) = match parse_request(&buf, max, &ctx.role) {
            Ok(parsed) => parsed,
            Err((id, err)) => {
                send_response(&tx, &Response::error(id, err), max).await;
                continue;
            }
        };
        if let Some(lease) = &startup {
            // Gate transport-owned methods here too, before a subscription can be installed.
            if !ctx.role().is_owner() {
                let error = roles::forbidden(call.method());
                send_response(&tx, &Response::error(id, error), max).await;
                continue;
            }
            match call {
                Call::EngineShutdown => {
                    let lease = lease.clone();
                    let handler = Arc::clone(&handler);
                    let ctx = ctx.clone();
                    let accepted = tokio::spawn(async move {
                        let line =
                            dispatch(handler.as_ref(), id, Call::EngineShutdown, ctx, max).await;
                        drop(lease);
                        line
                    });
                    let Ok(line) = accepted.await else { break };
                    if !line.is_empty() && tx.send(line.into()).await.is_err() {
                        break;
                    }
                    continue;
                }
                Call::EngineStatus => {}
                _ => {
                    let error =
                        RpcError::new(ErrorCode::Unavailable, "method unavailable during startup");
                    send_response(&tx, &Response::error(id, error), max).await;
                    continue;
                }
            }
        }
        match call {
            Call::DesktopRequestAccess(_) | Call::DesktopDecide(_) | Call::DesktopCardNext
                if ctx.protocol_minor() < crate::CARD_MINOR =>
            {
                send_response(
                    &tx,
                    &Response::error(
                        id,
                        RpcError::new(ErrorCode::UnsupportedVersion, "desktop cards need 1.70"),
                    ),
                    max,
                )
                .await;
            }
            Call::DesktopCheck(_)
            | Call::DesktopGrant(_)
            | Call::DesktopRevoke(_)
            | Call::DesktopReload
                if ctx.protocol_minor() < crate::protocol::desktop::SINCE_MINOR =>
            {
                let err = RpcError::new(
                    ErrorCode::UnsupportedVersion,
                    "desktop permissions need 1.67",
                );
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::DesktopRequestAccess(ref r)
                if ctx.role().own_session() != Some(&r.session_id) =>
            {
                send_response(
                    &tx,
                    &Response::error(id, roles::forbidden(call.method())),
                    max,
                )
                .await;
            }
            Call::DesktopCheck(ref request)
                if ctx.role().own_session() != Some(&request.session_id) =>
            {
                send_response(
                    &tx,
                    &Response::error(id, roles::forbidden("desktop.check")),
                    max,
                )
                .await;
            }
            Call::DesktopGrant(_)
            | Call::DesktopRevoke(_)
            | Call::DesktopReload
            | Call::DesktopCardNext
            | Call::DesktopDecide(_)
                if !ctx.is_desktop_window() =>
            {
                send_response(
                    &tx,
                    &Response::error(id, roles::forbidden(call.method())),
                    max,
                )
                .await;
            }
            Call::ConfigureSlack(_) if hello.protocol_version.minor < 68 => {
                let error = RpcError::new(
                    ErrorCode::UnsupportedVersion,
                    "Slack setup requires protocol 1.68",
                );
                send_response(&tx, &Response::error(id, error), max).await;
            }
            Call::ConfigureSlack(_) if !ctx.role().is_owner() || !ctx.is_desktop_window() => {
                send_response(
                    &tx,
                    &Response::error(id, crate::roles::forbidden("mcp.connector.slack.configure")),
                    max,
                )
                .await;
            }
            Call::Plugins(ref request) if hello.protocol_version.minor < request.since_minor() => {
                let err = RpcError::new(
                    ErrorCode::UnsupportedVersion,
                    format!("plugin action needs 1.{}", request.since_minor()),
                );
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::ThemePeer(ref req) if hello.protocol_version.minor < req.since_minor() => {
                send_response(
                    &tx,
                    &Response::error(
                        id,
                        RpcError::new(
                            ErrorCode::UnsupportedVersion,
                            format!("theme peer action needs 1.{}", req.since_minor()),
                        ),
                    ),
                    max,
                )
                .await;
            }
            Call::ThemePeer(_) if !ctx.role().is_owner() || !ctx.is_desktop_window() => {
                send_response(
                    &tx,
                    &Response::error(id, crate::roles::forbidden("sync.theme_peer")),
                    max,
                )
                .await;
            }
            Call::SyncTheme(_)
                if hello.protocol_version.minor < crate::protocol::appearance::SINCE_MINOR =>
            {
                let err = RpcError::new(ErrorCode::UnsupportedVersion, "theme exchange needs 1.63");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::SessionsSendPicked(_)
                if hello.protocol_version.minor
                    < crate::protocol::call::SEND_PICKED_SINCE_MINOR =>
            {
                let err = RpcError::new(
                    ErrorCode::UnsupportedVersion,
                    "sessions.send_picked needs 1.60",
                );
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::SessionsSendPicked(req)
                if hello.protocol_version.minor < crate::PICK_DETAILS_SINCE_MINOR
                    && req
                        .picks
                        .iter()
                        .any(crate::PreviewPickedElement::has_details) =>
            {
                let err =
                    RpcError::new(ErrorCode::UnsupportedVersion, "selected markup needs 1.79");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::SessionsSendPicked(_) if !ctx.role().is_owner() || !ctx.is_desktop_window() => {
                let err = crate::roles::forbidden(call.method());
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::PairingOffer(_)
            | Call::PairingList
            | Call::PairingConfirm(_)
            | Call::PairingRefuse(_)
                if hello.protocol_version.minor < crate::protocol::pairing::SINCE_MINOR =>
            {
                let err =
                    RpcError::new(ErrorCode::UnsupportedVersion, "desktop pairing needs 1.59");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::PairingOffer(_)
            | Call::PairingList
            | Call::PairingConfirm(_)
            | Call::PairingRefuse(_)
                if !ctx.role().is_owner() || !ctx.is_desktop_window() =>
            {
                let err = crate::roles::forbidden(call.method());
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::DevicesList(_) | Call::DevicesRevoke(_)
                if hello.protocol_version.minor < crate::protocol::devices::SINCE_MINOR =>
            {
                let err = RpcError::new(
                    ErrorCode::UnsupportedVersion,
                    "device management needs 1.57",
                );
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::PreviewNavigate(_)
                if hello.protocol_version.minor
                    < crate::protocol::preview::NAVIGATE_SINCE_MINOR =>
            {
                let err =
                    RpcError::new(ErrorCode::UnsupportedVersion, "preview.navigate needs 1.53");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::Dictate(_)
                if hello.protocol_version.minor < crate::protocol::dictation::SINCE_MINOR =>
            {
                let err = RpcError::new(ErrorCode::UnsupportedVersion, "voice.dictate needs 1.55");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::PreviewRecord(_)
                if hello.protocol_version.minor
                    < crate::protocol::preview::recording::SINCE_MINOR =>
            {
                let err = RpcError::new(ErrorCode::UnsupportedVersion, "preview.record needs 1.58");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::PreviewRecord(_) if !ctx.role().is_owner() || !ctx.is_desktop_window() => {
                send_response(
                    &tx,
                    &Response::error(id, crate::roles::forbidden("preview.record")),
                    max,
                )
                .await;
            }
            Call::PreviewPick(req)
                if hello.protocol_version.minor < crate::PICK_DETAILS_SINCE_MINOR
                    && req
                        .retained
                        .iter()
                        .flatten()
                        .any(crate::PreviewPickedElement::has_details) =>
            {
                let err =
                    RpcError::new(ErrorCode::UnsupportedVersion, "selected markup needs 1.79");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::PreviewPick(req)
                if req.retained.is_some()
                    && hello.protocol_version.minor
                        < crate::protocol::call::SEND_PICKED_SINCE_MINOR =>
            {
                let err = RpcError::new(ErrorCode::UnsupportedVersion, "preview draft needs 1.60");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::PreviewPick(_)
                if hello.protocol_version.minor < crate::protocol::preview::picker::SINCE_MINOR =>
            {
                let err = RpcError::new(ErrorCode::UnsupportedVersion, "preview.pick needs 1.56");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::PreviewTabs(_)
                if hello.protocol_version.minor < crate::protocol::preview::TABS_SINCE_MINOR =>
            {
                let err = RpcError::new(ErrorCode::UnsupportedVersion, "preview.tabs needs 1.54");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::Hello(_) => {
                let err = RpcError::bad_request("`hello` was already sent on this connection");
                send_response(&tx, &Response::error(id, err), max).await;
            }
            Call::EventsSubscribe(sub) => {
                ctx.subscribe(sub.session_id);
                send_done(&tx, id, max).await;
            }
            Call::EventsUnsubscribe(sub) => {
                ctx.unsubscribe(sub.session_id.as_ref());
                send_done(&tx, id, max).await;
            }
            // Answered here, not by the handler: the catch-up and the
            // subscription must happen under the bus lock, before any later
            // event can be queued for this connection.
            // The catch-up is written with flow control (it may be longer
            // than the queue), then the answer; live lines held back
            // meanwhile follow the answer.
            Call::EventsResume(params) => {
                let Some(plan) = ctx.begin_resume(params) else {
                    break;
                };
                let mut open = true;
                for line in plan.replay {
                    if tx.send(line).await.is_err() {
                        open = false;
                        break;
                    }
                }
                if !open {
                    break;
                }
                if let Ok(response) = Response::ok(id, &Reply::Resumed(plan.resumed)) {
                    send_response(&tx, &response, max).await;
                }
                if !ctx.finish_resume() {
                    break;
                }
            }
            Call::SummariesSubscribe | Call::SummariesUnsubscribe => {
                ctx.subscribe_summaries(matches!(call, Call::SummariesSubscribe));
                send_done(&tx, id, max).await;
            }
            Call::EngineSubscribe | Call::EngineUnsubscribe => {
                ctx.subscribe_engine(matches!(call, Call::EngineSubscribe));
                send_done(&tx, id, max).await;
            }
            call => {
                let permit = tokio::select! {
                    _ = stop.wait_for(|stop| *stop) => break,
                    permit = Arc::clone(&in_flight).acquire_owned() => match permit {
                        Ok(permit) => permit,
                        Err(_) => break,
                    },
                };
                let handler = Arc::clone(&handler);
                let ctx = ctx.clone();
                let tx = tx.clone();
                calls.spawn(async move {
                    let _permit = permit;
                    let line = dispatch(handler.as_ref(), id, call, ctx, max).await;
                    if !line.is_empty() {
                        let _ = tx.send(line.into()).await;
                    }
                });
            }
        }
    }

    // Calls already running are left to finish: aborting one half-way could
    // leave the engine's state inconsistent. Their responses go out if the
    // client is still there.
    calls.detach_all();
    drop(registration);
    tracing::debug!(connection = %ctx.id, "client disconnected");
}

async fn send_done(tx: &mpsc::Sender<Line>, id: u64, max: usize) {
    if let Ok(response) = Response::ok(id, &Reply::Done) {
        send_response(tx, &response, max).await;
    }
}

/// Runs one call and returns its response as a frame, ready to write.
async fn dispatch<H: Handler>(
    handler: &H,
    id: u64,
    call: Call,
    ctx: ConnectionContext,
    max_frame_bytes: usize,
) -> Vec<u8> {
    // Kept for the type check below; calls are small next to the I/O they cause.
    let expected = call.clone();
    let response = match handler.handle(call, ctx).await {
        Ok(reply) if reply.fits(&expected) => return encode_response(id, reply, max_frame_bytes),
        Ok(_) => {
            tracing::error!(
                method = expected.method(),
                "handler returned a result of the wrong type"
            );
            Response::error(
                id,
                RpcError::internal(format!(
                    "engine returned a result of the wrong type for `{}`",
                    expected.method()
                )),
            )
        }
        Err(err) => Response::error(id, err),
    };
    encode_error_frame(&response, max_frame_bytes)
}

/// The frame of a successful response carrying `reply`; a reply that cannot
/// be encoded or does not fit becomes an `internal` error frame.
///
/// The reply is written straight into a buffer of the frame's exact size,
/// measured by a first pass that only counts. Going through
/// [`Response::ok`] would hold the reply three times at once (the reply, a
/// `serde_json::Value` copy, and a vector doubling as it is written), and a
/// transcript page is megabytes.
pub fn encode_response(id: u64, reply: Reply, max_frame_bytes: usize) -> Vec<u8> {
    let frame = OkFrame { id, result: &reply };
    let mut counter = ByteCounter(0);
    let encoded = serde_json::to_writer(&mut counter, &frame).and_then(|()| {
        if counter.0 > max_frame_bytes {
            return Ok(None);
        }
        let mut line = Vec::with_capacity(counter.0 + 1);
        serde_json::to_writer(&mut line, &frame)?;
        line.push(b'\n');
        Ok(Some(line))
    });
    match encoded {
        Ok(Some(line)) => line,
        Ok(None) => {
            let err = FrameError::TooLarge {
                limit: max_frame_bytes,
            };
            tracing::warn!(id, error = %err, "response replaced by an error");
            encode_error_frame(
                &Response::error(
                    id,
                    RpcError::internal(format!("result cannot be sent: {err}")),
                ),
                max_frame_bytes,
            )
        }
        Err(err) => encode_error_frame(
            &Response::error(
                id,
                RpcError::internal(format!("cannot encode result: {err}")),
            ),
            max_frame_bytes,
        ),
    }
}

/// `{"id":…,"result":…}` as [`Response`] writes it, borrowing the reply.
#[derive(Serialize)]
struct OkFrame<'a> {
    id: u64,
    result: &'a Reply,
}

/// A writer that only counts what is written to it.
struct ByteCounter(usize);

impl io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The frame of `response`, or of an `internal` error when it does not fit;
/// empty when not even that can be encoded.
fn encode_error_frame(response: &Response, max_frame_bytes: usize) -> Vec<u8> {
    match encode_frame(response, max_frame_bytes) {
        Ok(line) => line,
        Err(err) => {
            tracing::warn!(id = response.id, error = %err, "response replaced by an error");
            let fallback = Response::error(
                response.id,
                RpcError::internal(format!("result cannot be sent: {err}")),
            );
            encode_frame(&fallback, max_frame_bytes).unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::feed::ToolOutput;

    #[test]
    fn a_retired_owner_cannot_publish_even_before_the_call_observes_disconnect() {
        let bus = EventBus::new();
        let (tx, _rx) = mpsc::channel(1);
        let registered =
            bus.register_client(tx, Arc::default(), Some(crate::PROTOCOL_VERSION), false);
        // Keep the shutdown signal open. The registration itself must fence publication.
        let (_connected, closed) = watch::channel(());
        let mut context = ConnectionContext {
            id: registered.id(),
            protocol_minor: crate::PROTOCOL_VERSION.minor,
            client_name: "owned fixture".into(),
            client_version: "0".into(),
            role: Arc::new(ClientRole::Owner),
            session_peer: Some(Arc::new(
                navak_win::pipe_peer::PeerProcess::open(std::process::id()).unwrap(),
            )),
            desktop_window: None,
            bus,
            closed,
            registration: registered.lease.clone(),
        };
        assert_eq!(context.if_registered_owner(|| true), Some(true));
        context.role = Arc::new(ClientRole::unchecked());
        assert!(
            context
                .if_registered_owner(|| panic!("unverified owner"))
                .is_none()
        );
        context.role = Arc::new(ClientRole::Owner);
        drop(registered);
        assert!(!context.is_closed());
        assert!(
            context
                .if_registered_owner(|| panic!("retired owner"))
                .is_none()
        );
    }

    fn startup_fixture(name: &str) -> (ServerConfig, crate::ClientConfig) {
        let mut server = ServerConfig::new("test");
        server.pipe_name = format!(r"\\.\pipe\navak-startup-{name}-{}", std::process::id());
        let mut client = crate::ClientConfig::new("fixture", "test");
        client.pipe_name.clone_from(&server.pipe_name);
        (server, client)
    }

    struct Status;
    impl Handler for Status {
        async fn handle(&self, call: Call, _: ConnectionContext) -> Result<Reply, RpcError> {
            assert!(matches!(call, Call::EngineStatus));
            Ok(Reply::EngineStatus(Default::default()))
        }
    }

    #[tokio::test]
    async fn startup_requires_the_owner_after_hello() {
        let (mut config, client_config) = startup_fixture("agent");
        config.roles = Some(Arc::new(crate::roles::JobRoles::new(
            navak_win::pipe_peer::InstallDirs::default(),
        )));
        let server = Server::bind(config, EventBus::new()).unwrap();
        let (ready, ready_rx) = tokio::sync::oneshot::channel();
        let task =
            tokio::spawn(server.serve_startup(Arc::new(Status), async { ready_rx.await.unwrap() }));
        let agent = crate::Client::connect_with(client_config).await.unwrap();
        for (method, result) in [
            ("engine.status", agent.status().await.map(|_| ())),
            ("engine.shutdown", agent.shutdown_engine().await),
        ] {
            assert!(
                matches!(result, Err(crate::ClientError::Rpc(error)) if error.code == roles::forbidden(method).code)
            );
        }
        ready.send(()).unwrap();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn subscriptions_require_a_new_connection_after_startup() {
        let (config, client_config) = startup_fixture("subscriptions");
        let server = Server::bind(config, EventBus::new()).unwrap();
        let (ready, ready_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(server.serve_startup(Arc::new(Status), async {
            ready_rx.await.unwrap();
        }));
        let restricted = crate::Client::connect_with(client_config.clone())
            .await
            .unwrap();
        restricted.status().await.unwrap();
        for result in [
            restricted.subscribe_engine().await,
            restricted.subscribe(None).await,
            restricted.subscribe_summaries().await,
            restricted
                .resume_events(SessionId("fixture".into()), None)
                .await
                .map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(crate::ClientError::Rpc(error)) if error.code == ErrorCode::Unavailable)
            );
        }
        ready.send(()).unwrap();
        let server = task.await.unwrap().unwrap();
        let (stop, stop_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(server.serve(Arc::new(Status), async { stop_rx.await.unwrap() }));
        assert!(restricted.subscribe_engine().await.is_err());
        let normal = crate::Client::connect_with(client_config).await.unwrap();
        normal.subscribe_engine().await.unwrap();
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn startup_waits_for_an_accepted_shutdown_after_client_disconnects() {
        #[derive(Default)]
        struct Shutdown {
            entered: Notify,
            finish: Notify,
        }
        impl Handler for Shutdown {
            async fn handle(&self, call: Call, _: ConnectionContext) -> Result<Reply, RpcError> {
                assert!(matches!(call, Call::EngineShutdown));
                self.entered.notify_one();
                self.finish.notified().await;
                Ok(Reply::Done)
            }
        }
        let (mut config, client_config) = startup_fixture("shutdown");
        config.shutdown_grace = Duration::ZERO;
        let server = Server::bind(config, EventBus::new()).unwrap();
        let handler = Arc::new(Shutdown::default());
        let (ready, ready_rx) = tokio::sync::oneshot::channel();
        let mut phase = tokio::spawn(
            server.serve_startup(Arc::clone(&handler), async { ready_rx.await.unwrap() }),
        );
        let client = crate::Client::connect_with(client_config).await.unwrap();
        let caller = tokio::spawn(async move { client.shutdown_engine().await });
        tokio::time::timeout(Duration::from_secs(5), handler.entered.notified())
            .await
            .unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        ready.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut phase)
                .await
                .is_err()
        );
        handler.finish.notify_one();
        tokio::time::timeout(Duration::from_secs(5), phase)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_window_name_in_hello_does_not_give_any_resolver_desktop_identity() {
        use crate::roles::JobRoles;
        use navak_win::pipe_peer::InstallDirs;
        struct RoleOnly;
        impl RoleResolver for RoleOnly {
            fn role(&self, _: &NamedPipeServer, _: std::time::SystemTime) -> ClientRole {
                ClientRole::Owner
            }
        }
        struct Inspect;
        impl Handler for Inspect {
            async fn handle(&self, _: Call, ctx: ConnectionContext) -> Result<Reply, RpcError> {
                assert_eq!(ctx.client_kind(), crate::ClientKind::Local);
                // Transport-only test: return the observations in a diagnostic.
                Err(RpcError::internal(format!(
                    "{} {} {}",
                    ctx.client_name(),
                    ctx.role().is_owner(),
                    ctx.is_desktop_window()
                )))
            }
        }
        let options: [(Option<Arc<dyn RoleResolver>>, bool); 4] = [
            (None, true),
            (Some(Arc::new(RoleOnly)), true),
            (
                Some(Arc::new(JobRoles::new(InstallDirs::of_current_exe()))),
                true,
            ),
            (Some(Arc::new(JobRoles::new(InstallDirs::default()))), false),
        ];
        for (n, (resolver, owner)) in options.into_iter().enumerate() {
            let mut config = ServerConfig::new("test");
            config.pipe_name = format!(r"\\.\pipe\navak-desktop-proof-{}-{n}", std::process::id());
            config.roles = resolver;
            let mut client_config = crate::ClientConfig::new("navak-app", "test");
            client_config.pipe_name.clone_from(&config.pipe_name);
            let server = Server::bind(config, EventBus::new()).unwrap();
            let stop = Arc::new(Notify::new());
            let signal = Arc::clone(&stop);
            let task = tokio::spawn(
                server.serve(Arc::new(Inspect), async move { signal.notified().await }),
            );
            let client = crate::Client::connect_with(client_config).await.unwrap();
            assert!(
                matches!(client.status().await,Err(crate::ClientError::Rpc(error)) if error.message==format!("navak-app {owner} false"))
            );
            drop(client);
            stop.notify_one();
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn the_engine_pipe_should_grant_only_the_owner_and_local_system_access() {
        let name = format!(r"\\.\pipe\navak-ipc-server-{}-acl", std::process::id());
        let first = create_instance(&name, true).unwrap();
        let next = create_instance(&name, false).unwrap();

        let me = navak_win::pipe_owner::current_user().unwrap();
        let system = Sid::from_bytes(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]).unwrap();
        for instance in [&first, &next] {
            assert_eq!(
                navak_win::pipe_owner::access_list(instance.as_handle()).unwrap(),
                navak_win::pipe_owner::AccessList {
                    protected: true,
                    allowed: vec![Some(me.clone()), Some(system.clone())]
                }
            );
            assert_eq!(
                navak_win::pipe_owner::object_owner(instance.as_handle()).unwrap(),
                me
            );
        }
    }

    #[tokio::test]
    async fn a_foreign_or_unverifiable_user_cannot_acquire_an_owner_or_desktop_role() {
        struct UnexpectedResolver;
        impl RoleResolver for UnexpectedResolver {
            fn role(&self, _: &NamedPipeServer, _: std::time::SystemTime) -> ClientRole {
                panic!("foreign clients must never reach the owner resolver")
            }
        }

        let name = format!(
            r"\\.\pipe\navak-ipc-server-{}-peer-user",
            std::process::id()
        );
        let server = create_instance(&name, true).unwrap();
        let _client = navak_win::pipe_owner::client_options().open(&name).unwrap();
        server.connect().await.unwrap();
        let system = Sid::from_bytes(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]).unwrap();
        let owner = current_user().unwrap();
        assert_ne!(owner, system);
        let connected_at = std::time::SystemTime::now();
        assert!(
            resolve_peer(&server, connected_at, Some(&owner), None)
                .role
                .is_owner()
        );
        for expected_user in [None, Some(&system)] {
            for resolver in [None, Some(&UnexpectedResolver as &dyn RoleResolver)] {
                let peer = resolve_peer(&server, connected_at, expected_user, resolver);
                assert_eq!(peer.role, ClientRole::unchecked());
                assert!(peer.desktop_window.is_none());
            }
        }
    }

    fn tool_output(content: &str) -> Reply {
        Reply::ToolOutput(ToolOutput {
            tool_use_id: "toolu_1".to_owned(),
            content: content.to_owned(),
            is_error: false,
            truncated: None,
        })
    }

    fn parsed(line: &[u8]) -> serde_json::Value {
        assert_eq!(line.last(), Some(&b'\n'));
        serde_json::from_slice(line).unwrap_or(serde_json::Value::Null)
    }

    #[test]
    fn a_response_written_directly_should_read_as_the_one_built_from_a_value() {
        let reply = tool_output("line one\nline \"two\" \u{e9}");
        let expected = Response::ok(7, &reply)
            .ok()
            .and_then(|r| serde_json::to_value(r).ok());

        let line = encode_response(7, reply, DEFAULT_MAX_FRAME_BYTES);

        assert_eq!(Some(parsed(&line)), expected);
    }

    #[test]
    fn a_response_over_the_frame_limit_should_become_an_internal_error() {
        let line = encode_response(7, tool_output(&"x".repeat(500)), 300);

        let value = parsed(&line);
        assert_eq!(value["id"], 7);
        assert_eq!(value["error"]["code"], "internal");
        assert!(line.len() <= 301);
    }
}

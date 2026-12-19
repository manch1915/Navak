//! The HTTP side clients connect to: one listener on loopback, one MCP endpoint per server at
//! `/<server>/mcp`, guarded by a bearer token (see [`crate::grant`]) and an `Origin` check.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode, header};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::artifacts::{ArtifactEndpoint, ArtifactSession};
use crate::grant::Grants;
use crate::grant::LocalService;
use crate::registry::Registry;

type Body = BoxBody<Bytes, Infallible>;

/// Routes and guards requests. Shared by every connection.
pub(crate) struct Front {
    pub(crate) artifacts: std::sync::OnceLock<ArtifactEndpoint>,
    pub(crate) browser: std::sync::OnceLock<ArtifactEndpoint>,
    grants: Arc<Grants>,
    registry: Arc<Registry>,
}

impl Front {
    pub(crate) fn local(&self, service: LocalService) -> Option<&ArtifactEndpoint> {
        match service {
            LocalService::Artifacts => self.artifacts.get(),
            LocalService::Browser => self.browser.get(),
        }
    }
    pub(crate) fn new(grants: Arc<Grants>, registry: Arc<Registry>) -> Self {
        Self {
            grants,
            registry,
            artifacts: std::sync::OnceLock::new(),
            browser: std::sync::OnceLock::new(),
        }
    }

    async fn handle(&self, mut request: Request<Incoming>, place: &Place) -> Response<Body> {
        // Authentication comes first, so an unauthenticated caller learns nothing, not even
        // which server names exist.
        let Some(caller) = bearer(&request).and_then(|token| self.grants.authenticate(token))
        else {
            return plain(StatusCode::UNAUTHORIZED, "missing or wrong bearer token");
        };
        if !place.promote() {
            return overloaded();
        }
        if !origin_is_local(&request) {
            return plain(StatusCode::FORBIDDEN, "origin not allowed");
        }
        if let Some(local) = LocalService::ALL
            .into_iter()
            .find(|s| request.uri().path() == s.path())
        {
            if self.registry.serves(local.name()) {
                return plain(StatusCode::NOT_FOUND, "no such MCP server");
            }
            let (Some(endpoint), Some(session)) = (
                self.local(local),
                ArtifactSession::from_caller(&caller, local),
            ) else {
                return plain(StatusCode::NOT_FOUND, "no such MCP server");
            };
            let Ok(_permit) = endpoint.admission.try_acquire() else {
                return overloaded();
            };
            request.extensions_mut().insert(session.clone());
            let request =
                request.map(|body| ArtifactBody::new(body, session, Duration::from_secs(10)));
            return endpoint.service.handle(request).await;
        }
        // A server outside the caller's profile answers like one that does not exist, unless
        // this session credential reached it before and lost it to an edit: then its own
        // endpoint answers with empty lists and refusals, so the client sees the server go.
        let Some(endpoint) = server_of(request.uri().path()).and_then(|name| {
            let reachable = caller.may_reach(name) && self.registry.serves(name);
            self.registry.endpoint(name, &caller, reachable)
        }) else {
            return plain(StatusCode::NOT_FOUND, "no such MCP server");
        };
        if let Some(id) = request.headers().get("mcp-session-id") {
            let Ok(id) = id.to_str() else {
                return plain(StatusCode::NOT_FOUND, "no such MCP session");
            };
            // In particular, rmcp's DELETE treats an unknown id as a successful close.
            if !endpoint.has_session(id).await {
                return plain(StatusCode::NOT_FOUND, "no such MCP session");
            }
        }
        // The proxy finds it among the request parts rmcp hands to every handler.
        request.extensions_mut().insert(caller);
        endpoint.service.handle(request).await
    }
}

/// The token of an `Authorization: Bearer` header.
fn bearer<B>(request: &Request<B>) -> Option<&str> {
    request
        .headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// The server name in `/<name>/mcp`, or `None` for any other path.
fn server_of(path: &str) -> Option<&str> {
    let rest = path.strip_prefix('/')?;
    let (name, tail) = rest.split_once('/')?;
    (tail == "mcp" && !name.is_empty()).then_some(name)
}

/// A browser page on another site must not reach the gateway: requests that carry an
/// `Origin` header are accepted only from loopback origins. Clients that are not browsers send
/// no `Origin` at all.
fn origin_is_local<B>(request: &Request<B>) -> bool {
    let Some(origin) = request.headers().get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let host = if let Some(bracketed) = rest.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        rest.split(':').next().unwrap_or_default()
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

// Wrap the original stream so rmcp enforces its existing byte budget directly on frames.
// Only collecting the request has a deadline; an admitted database operation may finish.
struct ArtifactBody<B> {
    body: B,
    expiry: Pin<Box<dyn std::future::Future<Output = io::ErrorKind> + Send>>,
    ended: bool,
}

impl<B> ArtifactBody<B> {
    fn new(body: B, session: ArtifactSession, limit: Duration) -> Self {
        let until = tokio::time::Instant::now() + limit;
        let expiry = Box::pin(async move {
            tokio::select! {
                biased;
                () = session.invalidated() => io::ErrorKind::PermissionDenied,
                () = tokio::time::sleep_until(until) => io::ErrorKind::TimedOut,
            }
        });
        Self {
            body,
            expiry,
            ended: false,
        }
    }
}

impl<B: hyper::body::Body + Unpin> hyper::body::Body for ArtifactBody<B> {
    type Data = B::Data;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<hyper::body::Frame<Self::Data>>>> {
        if self.ended {
            return Poll::Ready(None);
        }
        if let Poll::Ready(kind) = self.expiry.as_mut().poll(cx) {
            self.ended = true;
            return Poll::Ready(Some(Err(io::Error::from(kind))));
        }
        Pin::new(&mut self.body).poll_frame(cx).map(|frame| {
            frame.map(|r| r.map_err(|_| io::Error::other("could not read artifact request")))
        })
    }
}

/// A refusal. The connection is closed after it: a caller that got one has no request the
/// gateway would serve on it, and an open connection would only hold a place.
fn plain(status: StatusCode, text: &'static str) -> Response<Body> {
    let mut response = Response::new(Full::new(Bytes::from_static(text.as_bytes())).boxed());
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/plain"),
    );
    headers.insert(header::CONNECTION, http::HeaderValue::from_static("close"));
    response
}

/// The answer to an authenticated request that finds every place for authenticated
/// connections taken.
fn overloaded() -> Response<Body> {
    let mut response = plain(
        StatusCode::SERVICE_UNAVAILABLE,
        "too many connections to the MCP gateway",
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, http::HeaderValue::from_static("1"));
    response
}

/// Connections at once that have shown a valid token. A live CLI session holds one long event
/// stream per server of its profile plus one connection per call in flight, so 256 covers,
/// for example, 30 live sessions with 8 servers each; sleeping sessions hold none. The
/// per-session count is an estimate, not a measurement, so a request refused for want of a
/// place is answered 503 and logged as a warning rather than dropped quietly.
const MAX_CONNECTIONS: usize = 256;

/// Connections at once that have not shown a valid token yet. Kept apart from
/// [`MAX_CONNECTIONS`] and small: any local process can open sockets to the loopback port,
/// and must not be able to take the places of authenticated clients by holding sockets open.
/// A real client sends its first request right after connecting, so it needs such a place
/// only for a moment.
const MAX_UNVERIFIED_CONNECTIONS: usize = 32;

/// Bounds on the connections of the HTTP side. Any local process can open connections to
/// the loopback port, and a connection is authenticated only once its request headers are in,
/// so connections are counted in two groups: those that have not shown a valid token yet and
/// those that have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionLimits {
    /// Connections at once that have shown a valid token. A request with a valid token that
    /// would need one more is answered 503 and its connection closed.
    pub max_connections: usize,
    /// Connections at once that have not shown a valid token yet. When one more arrives, the
    /// oldest of them is closed, so a flood of silent connections cannot keep out a client
    /// that sends its request right away.
    pub max_unverified: usize,
    /// Time a connection has to send the headers of a request, counted from when the
    /// gateway starts waiting for them; also how long a kept-alive connection may sit
    /// between requests.
    pub header_read_timeout: Duration,
    /// A connection that neither sends nor receives a byte for this long is closed.
    /// Streams the gateway answers with send a keep-alive line every 15 s, so only a
    /// stalled connection reaches it.
    pub idle_timeout: Duration,
}

impl Default for ConnectionLimits {
    fn default() -> Self {
        Self {
            max_connections: MAX_CONNECTIONS,
            max_unverified: MAX_UNVERIFIED_CONNECTIONS,
            header_read_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(10 * 60),
        }
    }
}

/// When a connection last moved a byte either way.
struct Activity {
    start: tokio::time::Instant,
    /// Milliseconds after `start`.
    last: AtomicU64,
}

impl Activity {
    fn new() -> Self {
        Self {
            start: tokio::time::Instant::now(),
            last: AtomicU64::new(0),
        }
    }

    fn touch(&self) {
        let now = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last.store(now, Ordering::Relaxed);
    }

    /// Completes once no byte has moved for `limit`.
    async fn idle(&self, limit: Duration) {
        loop {
            let last = self.start + Duration::from_millis(self.last.load(Ordering::Relaxed));
            let deadline = last + limit;
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep_until(deadline).await;
        }
    }
}

/// A connection stream that records each byte moved in [`Activity`].
struct Watched<T> {
    inner: T,
    activity: Arc<Activity>,
}

impl<T> Watched<T> {
    fn new(inner: T, activity: Arc<Activity>) -> Self {
        Self { inner, activity }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Watched<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(polled, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            self.activity.touch();
        }
        polled
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Watched<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write(cx, buf);
        if matches!(polled, Poll::Ready(Ok(written)) if written > 0) {
            self.activity.touch();
        }
        polled
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        if matches!(polled, Poll::Ready(Ok(written)) if written > 0) {
            self.activity.touch();
        }
        polled
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Counts connections in the two groups of [`ConnectionLimits`]. Shared by every connection.
struct Gate {
    /// Places for connections that have shown a valid token.
    verified: Arc<Semaphore>,
    /// Connections that have not, oldest first, each with what closes it.
    unverified: Mutex<VecDeque<(u64, CancellationToken)>>,
    max_unverified: usize,
    next: AtomicU64,
    /// Unverified connections closed to make room.
    evictions: Warnings,
    /// Authenticated requests answered 503.
    overflows: Warnings,
}

impl Gate {
    fn new(limits: ConnectionLimits) -> Arc<Self> {
        Arc::new(Self {
            verified: Arc::new(Semaphore::new(
                limits.max_connections.min(Semaphore::MAX_PERMITS),
            )),
            unverified: Mutex::new(VecDeque::new()),
            max_unverified: limits.max_unverified.max(1),
            next: AtomicU64::new(0),
            evictions: Warnings::default(),
            overflows: Warnings::default(),
        })
    }

    /// Takes in a new connection as not yet verified, closing the oldest such connection when
    /// their places are all taken.
    fn admit(self: &Arc<Self>) -> Place {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let evicted = CancellationToken::new();
        let mut unverified = self.lock_unverified();
        let full = unverified.len() >= self.max_unverified;
        if full && let Some((_, oldest)) = unverified.pop_front() {
            oldest.cancel();
        }
        unverified.push_back((id, evicted.clone()));
        drop(unverified);
        if full {
            self.evictions
                .note("MCP gateway: too many connections without a valid token; closed the oldest");
        }
        Place {
            gate: self.clone(),
            id,
            evicted,
            verified: Mutex::new(None),
        }
    }

    /// Takes the connection `id` off the unverified ones; `false` if it is no longer there,
    /// having been closed to make room.
    fn leave_unverified(&self, id: u64) -> bool {
        let mut unverified = self.lock_unverified();
        let at = unverified.iter().position(|(held, _)| *held == id);
        at.and_then(|at| unverified.remove(at)).is_some()
    }

    fn lock_unverified(&self) -> MutexGuard<'_, VecDeque<(u64, CancellationToken)>> {
        self.unverified
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// The place one connection holds: first among the unverified, then, once a request shows a
/// valid token, among the verified. Given back when the connection ends.
struct Place {
    gate: Arc<Gate>,
    id: u64,
    /// Cancelled when the connection is closed to make room for a newer unverified one.
    evicted: CancellationToken,
    verified: Mutex<Option<OwnedSemaphorePermit>>,
}

impl Place {
    /// Moves the connection among the verified; `false` when no place is free there, after
    /// logging a warning.
    fn promote(&self) -> bool {
        let mut verified = self.verified.lock().unwrap_or_else(PoisonError::into_inner);
        if verified.is_some() {
            return true;
        }
        let Ok(permit) = self.gate.verified.clone().try_acquire_owned() else {
            self.gate.overflows.note(
                "MCP gateway: every place for authenticated connections is taken; answered 503",
            );
            return false;
        };
        // A connection already closed to make room stays closed.
        if !self.gate.leave_unverified(self.id) {
            return false;
        }
        *verified = Some(permit);
        true
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.gate.leave_unverified(self.id);
    }
}

/// How often at most a refusal is logged as a warning, so a flood of connections cannot
/// flood the log.
const WARN_EVERY: Duration = Duration::from_secs(10);

/// Refusals logged at most once per [`WARN_EVERY`], each warning with the number of refusals
/// since the previous one. Neither addresses nor request contents are logged.
#[derive(Default)]
struct Warnings {
    /// When the last warning went out, and refusals since.
    state: Mutex<(Option<std::time::Instant>, u64)>,
}

impl Warnings {
    fn note(&self, what: &'static str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.1 += 1;
        let now = std::time::Instant::now();
        if state
            .0
            .is_some_and(|last| now.duration_since(last) < WARN_EVERY)
        {
            return;
        }
        tracing::warn!(refused = state.1, "{what}");
        *state = (Some(now), 0);
    }
}

/// Accepts connections until `closing` is cancelled.
pub(crate) async fn serve(
    listener: TcpListener,
    front: Arc<Front>,
    closing: CancellationToken,
    limits: ConnectionLimits,
) {
    let gate = Gate::new(limits);
    loop {
        let stream = tokio::select! {
            () = closing.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(err) => {
                    tracing::warn!("accept failed: {err}");
                    // Typically out of handles; do not spin.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let place = Arc::new(gate.admit());
        let evicted = place.evicted.clone();
        let front = front.clone();
        let closing = closing.clone();
        tokio::spawn(async move {
            let activity = Arc::new(Activity::new());
            let io = TokioIo::new(Watched::new(stream, activity.clone()));
            // The place lives as long as the connection, which owns the service.
            let service = service_fn(move |request| {
                let front = front.clone();
                let place = place.clone();
                async move { Ok::<_, Infallible>(front.handle(request, &place).await) }
            });
            let connection = http1::Builder::new()
                .keep_alive(true)
                .timer(TokioTimer::new())
                .header_read_timeout(limits.header_read_timeout)
                .serve_connection(io, service);
            tokio::select! {
                result = connection => {
                    if let Err(err) = result {
                        tracing::debug!("connection ended: {err}");
                    }
                }
                () = activity.idle(limits.idle_timeout) => {
                    tracing::debug!("idle connection closed");
                }
                () = evicted.cancelled() => {
                    tracing::debug!("unauthenticated connection closed to make room");
                }
                () = closing.cancelled() => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_of_should_accept_only_name_slash_mcp() {
        assert_eq!(server_of("/fs/mcp"), Some("fs"));
        assert_eq!(server_of("/fs/mcp/"), None);
        assert_eq!(server_of("/fs"), None);
        assert_eq!(server_of("//mcp"), None);
        assert_eq!(server_of("/a/b/mcp"), None);
    }

    #[tokio::test]
    async fn pending_artifact_body_obeys_deadline_and_epoch_cancellation() {
        struct Waiting;
        impl hyper::body::Body for Waiting {
            type Data = Bytes;
            type Error = Infallible;
            fn poll_frame(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
            ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, Infallible>>> {
                Poll::Pending
            }
        }
        let grants = Grants::new("operator".into());
        let (token, id) = grants.issue_for(
            "session",
            Some("all".into()),
            Default::default(),
            crate::grant::IssuedServices {
                artifacts: true,
                browser: false,
            },
        );
        let session = ArtifactSession::from_caller(
            &grants.authenticate(&token).unwrap(),
            LocalService::Artifacts,
        )
        .unwrap();
        let mut body = ArtifactBody::new(Waiting, session.clone(), Duration::from_millis(1));
        assert_eq!(
            body.frame().await.unwrap().unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        let mut body = ArtifactBody::new(Waiting, session, Duration::from_secs(60));
        grants.revoke(id);
        assert_eq!(
            body.frame().await.unwrap().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    fn with_origin(origin: &str) -> Request<()> {
        Request::builder()
            .header(header::ORIGIN, origin)
            .body(())
            .unwrap()
    }

    #[test]
    fn origin_should_be_accepted_when_absent_or_loopback() {
        assert!(origin_is_local(&Request::new(())));
        assert!(origin_is_local(&with_origin("http://127.0.0.1:5173")));
        assert!(origin_is_local(&with_origin("http://localhost")));
        assert!(origin_is_local(&with_origin("https://[::1]:8443")));
    }

    #[test]
    fn origin_should_be_rejected_when_remote() {
        assert!(!origin_is_local(&with_origin("https://evil.example")));
        assert!(!origin_is_local(&with_origin(
            "http://127.0.0.1.evil.example"
        )));
        assert!(!origin_is_local(&with_origin("null")));
    }

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpStream;

    async fn front_with(limits: ConnectionLimits) -> (std::net::SocketAddr, CancellationToken) {
        let closing = CancellationToken::new();
        let registry = Registry::new(closing.clone(), Duration::from_secs(60));
        let grants = Arc::new(Grants::new("operator-credential-for-tests".to_owned()));
        let front = Arc::new(Front::new(grants, registry));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(listener, front, closing.clone(), limits));
        (addr, closing)
    }

    /// Reads until the gateway closes the connection; `None` if it is still open after `wait`.
    async fn closed_within(stream: &mut TcpStream, wait: Duration) -> Option<Vec<u8>> {
        let mut got = Vec::new();
        match tokio::time::timeout(wait, stream.read_to_end(&mut got)).await {
            Ok(_) => Some(got),
            Err(_) => None,
        }
    }

    const OPERATOR: &str = "operator-credential-for-tests";

    /// A request for `/fs/mcp`, with `token` as bearer if given, that leaves the connection
    /// open unless the gateway closes it.
    fn request(token: Option<&str>) -> Vec<u8> {
        let auth = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        format!("GET /fs/mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n").into_bytes()
    }

    /// Sends one request on a new connection and returns the whole answer once the gateway
    /// closes the connection; empty if it was refused or stayed open for 5 s.
    async fn answer(addr: std::net::SocketAddr, token: Option<&str>) -> String {
        let Ok(mut stream) = TcpStream::connect(addr).await else {
            return String::new();
        };
        if stream.write_all(&request(token)).await.is_err() {
            return String::new();
        }
        let got = closed_within(&mut stream, Duration::from_secs(5))
            .await
            .unwrap_or_default();
        String::from_utf8_lossy(&got).into_owned()
    }

    fn status_line(answer: &str) -> &str {
        answer.lines().next().unwrap_or_default()
    }

    #[tokio::test]
    async fn a_connection_that_never_finishes_its_headers_should_be_closed_in_time() {
        let (addr, _closing) = front_with(ConnectionLimits {
            header_read_timeout: Duration::from_millis(300),
            ..ConnectionLimits::default()
        })
        .await;
        let mut silent = TcpStream::connect(addr).await.unwrap();
        let mut partial = TcpStream::connect(addr).await.unwrap();
        partial
            .write_all(b"POST /fs/mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n")
            .await
            .unwrap();

        let silent_closed = closed_within(&mut silent, Duration::from_secs(3)).await;
        let partial_closed = closed_within(&mut partial, Duration::from_secs(3)).await;

        assert!(silent_closed.is_some(), "a silent connection is still open");
        assert!(
            partial_closed.is_some(),
            "a half-sent request is still open"
        );
    }

    #[tokio::test]
    async fn silent_connections_should_not_keep_out_a_request_with_a_valid_token() {
        let (addr, _closing) = front_with(ConnectionLimits {
            max_connections: 4,
            max_unverified: 4,
            header_read_timeout: Duration::from_secs(5),
            ..ConnectionLimits::default()
        })
        .await;
        // Five times the places of either group, none of them sending a byte.
        let mut silent = Vec::new();
        for _ in 0..20 {
            silent.push(TcpStream::connect(addr).await.unwrap());
        }
        // Accepted in order: all twenty are in before the request below.
        tokio::time::sleep(Duration::from_millis(200)).await;

        let served = answer(addr, Some(OPERATOR)).await;
        let oldest_closed = closed_within(&mut silent[0], Duration::from_secs(1)).await;

        // Past the token check: the operator reaches no server of this name.
        assert!(status_line(&served).contains(" 404 "), "{served:?}");
        assert!(
            oldest_closed.is_some(),
            "the oldest silent connection is still open"
        );
    }

    #[tokio::test]
    async fn a_refused_request_should_close_its_connection() {
        let (addr, _closing) = front_with(ConnectionLimits::default()).await;
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(&request(None)).await.unwrap();

        // Well within the 10 s an open kept-alive connection would wait for headers.
        let got = closed_within(&mut stream, Duration::from_secs(2)).await;

        let got = String::from_utf8_lossy(&got.unwrap_or_default()).into_owned();
        assert!(status_line(&got).contains(" 401 "), "{got:?}");
        assert!(
            got.to_ascii_lowercase().contains("connection: close"),
            "{got:?}"
        );
    }

    #[tokio::test]
    async fn a_valid_request_with_every_place_taken_should_get_503() {
        let (addr, _closing) = front_with(ConnectionLimits {
            max_connections: 0,
            ..ConnectionLimits::default()
        })
        .await;

        let refused = answer(addr, Some(OPERATOR)).await;
        let unauthenticated = answer(addr, None).await;

        assert!(status_line(&refused).contains(" 503 "), "{refused:?}");
        assert!(
            refused.to_ascii_lowercase().contains("retry-after: 1"),
            "{refused:?}"
        );
        // A caller without a token is not told the gateway is full.
        assert!(
            status_line(&unauthenticated).contains(" 401 "),
            "{unauthenticated:?}"
        );
    }

    #[test]
    fn a_place_should_move_to_the_verified_and_be_given_back() {
        let gate = Gate::new(ConnectionLimits {
            max_connections: 1,
            max_unverified: 2,
            ..ConnectionLimits::default()
        });
        let first = gate.admit();
        let second = gate.admit();

        assert!(first.promote());
        assert!(first.promote(), "a verified connection keeps its place");
        assert!(!second.promote(), "the only verified place is taken");
        drop(first);
        assert!(second.promote());

        // `second` left the unverified group, so two places are free there.
        let third = gate.admit();
        let fourth = gate.admit();
        let fifth = gate.admit();
        drop(second);

        assert!(third.evicted.is_cancelled(), "the oldest was not closed");
        assert!(!fourth.evicted.is_cancelled() && !fifth.evicted.is_cancelled());
        assert!(
            !third.promote(),
            "a connection closed to make room came back"
        );
        assert!(fourth.promote());
    }

    #[tokio::test]
    async fn the_idle_watch_should_fire_only_after_a_quiet_spell() {
        let (near, mut far) = tokio::io::duplex(64);
        let activity = Arc::new(Activity::new());
        let mut watched = Watched::new(near, activity.clone());
        let idle = activity.idle(Duration::from_millis(300));
        tokio::pin!(idle);

        // A byte every 100 ms for 600 ms keeps the watch quiet.
        for _ in 0..6 {
            far.write_all(b"x").await.unwrap();
            let mut byte = [0u8; 1];
            watched.read_exact(&mut byte).await.unwrap();
            tokio::select! {
                () = &mut idle => panic!("the watch fired while bytes were flowing"),
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
        let fired = tokio::time::timeout(Duration::from_secs(2), &mut idle).await;

        assert!(
            fired.is_ok(),
            "the watch never fired after the traffic stopped"
        );
    }
}

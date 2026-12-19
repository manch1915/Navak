//! The accept loop and the checks every request passes before anything is sent.

use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::HOST;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Body as _;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::forward;
use super::journal::{Failure, Journal};
use super::reply::{self, RelayBody};
use super::route::{Route, query_allowed};
use super::token;
use super::{LeaseEntry, Shared};

/// Time a client has to send a request's headers. Closes connections that open and stall.
const REQUEST_HEAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Most of a refused request's body read before answering.
const DRAIN_LIMIT: usize = 1024 * 1024;

/// Longest wait for the rest of a refused request's body.
const DRAIN_TIME: Duration = Duration::from_secs(2);

/// Pause after a failed `accept` (out of handles, say), so the loop does not spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Accepts connections until no lease has been held for the idle time. Dropping the
/// listener closes the port, and dropping the set of connections closes every connection
/// still open.
pub(crate) async fn accept_loop(
    shared: Arc<Shared>,
    listener: TcpListener,
    port: u16,
    generation: u64,
) {
    let mut connections = JoinSet::new();
    let mut idle_since: Option<Instant> = None;
    loop {
        let deadline = if shared.has_leases() {
            idle_since = None;
            None
        } else {
            Some(*idle_since.get_or_insert_with(Instant::now) + shared.idle_shutdown())
        };
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) if peer.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST) => {
                    // Events of a stream are small and must not wait for more to batch.
                    let _ = stream.set_nodelay(true);
                    connections.spawn(serve_connection(Arc::clone(&shared), stream, port));
                }
                // The listener is bound to 127.0.0.1 only; another peer address means some
                // other route to the socket, and such a connection is closed unanswered.
                Ok(_) => {}
                Err(_) => tokio::time::sleep(ACCEPT_BACKOFF).await,
            },
            () = shared.changed().notified() => {}
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                if shared.stop_if_idle(generation) {
                    break;
                }
            }
        }
    }
}

async fn serve_connection(shared: Arc<Shared>, stream: TcpStream, port: u16) {
    let service = service_fn(move |request| {
        let shared = Arc::clone(&shared);
        async move { Ok::<_, Infallible>(handle(&shared, port, request).await) }
    });
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(REQUEST_HEAD_TIMEOUT);
    // A failed connection only concerns its own client.
    let _ = builder
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

/// Runs the checks in order and answers. Nothing reaches the provider unless all pass.
async fn handle(shared: &Shared, port: u16, request: Request<Incoming>) -> Response<RelayBody> {
    let mut journal = Journal::start(
        request.method(),
        Route::of(request.method(), request.uri().path()),
    );
    let (route, entry) = match check(shared, port, &request) {
        Ok(found) => found,
        Err(refusal) => return refuse(journal, request, refusal).await,
    };
    journal.set_lease(&entry);
    let compat = Some(entry.endpoint.compat());
    if route == Route::Hello {
        return refuse(journal, request, reply::empty(StatusCode::OK)).await;
    }
    let config = shared.config();
    let declared = request
        .body()
        .size_hint()
        .exact()
        .unwrap_or_else(|| request.body().size_hint().lower());
    if declared > config.max_request_body {
        journal.fail(Failure::BodyLimit);
        let refusal = reply::error(compat, StatusCode::PAYLOAD_TOO_LARGE);
        return refuse(journal, request, refusal).await;
    }
    let Ok(permit) = Arc::clone(&entry.permits).try_acquire_owned() else {
        let refusal = reply::error(compat, StatusCode::TOO_MANY_REQUESTS);
        return refuse(journal, request, refusal).await;
    };
    forward::forward(
        shared.upstream(),
        config,
        &entry,
        route,
        request,
        permit,
        journal,
    )
    .await
}

/// Answers locally with `answer`, after reading off the request body.
async fn refuse(
    mut journal: Journal,
    request: Request<Incoming>,
    answer: Response<RelayBody>,
) -> Response<RelayBody> {
    drain(request.into_body()).await;
    journal.set_status(answer.status().as_u16());
    answer
}

/// Reads and drops what is left of a refused request's body, up to a limit. A socket closed
/// with unread data is reset on Windows, and the reset can make the client lose the answer
/// it has already been sent, so the CLI would see a broken connection instead of the
/// relay's error.
pub(crate) async fn drain(mut body: Incoming) {
    let mut left = DRAIN_LIMIT;
    let read = async {
        while let Some(Ok(frame)) = body.frame().await {
            let size = frame.data_ref().map_or(0, Bytes::len);
            left = left.saturating_sub(size);
            if left == 0 {
                break;
            }
        }
    };
    // A client that sends slowly or keeps sending only gets its answer later.
    let _ = tokio::time::timeout(DRAIN_TIME, read).await;
}

/// The route and lease of an acceptable request, or the refusal to send.
fn check(
    shared: &Shared,
    port: u16,
    request: &Request<Incoming>,
) -> Result<(Route, Arc<LeaseEntry>), Response<RelayBody>> {
    if !host_matches(request, port) {
        return Err(reply::error(None, StatusCode::MISDIRECTED_REQUEST));
    }
    let route = Route::of(request.method(), request.uri().path())
        .ok_or_else(|| reply::error(None, StatusCode::NOT_FOUND))?;
    if !query_allowed(request.uri().query()) {
        return Err(reply::error(None, StatusCode::BAD_REQUEST));
    }
    let entry = token::presented(request.headers())
        .and_then(|presented| shared.find(&token::hash(presented)))
        .ok_or_else(|| reply::error(None, StatusCode::UNAUTHORIZED))?;
    let compat = entry.endpoint.compat();
    if !route.serves(compat) {
        return Err(reply::error(Some(compat), StatusCode::NOT_FOUND));
    }
    Ok((route, entry))
}

/// Whether the request names this relay: exactly one `Host` header equal to
/// `127.0.0.1:<port>`, and the same authority when the request line has one. A page in a
/// browser that reaches 127.0.0.1 through a name of its own (DNS rebinding) sends its own
/// name and is refused here.
fn host_matches(request: &Request<Incoming>, port: u16) -> bool {
    let expected = format!("127.0.0.1:{port}");
    let mut hosts = request.headers().get_all(HOST).iter();
    let host_ok = hosts
        .next()
        .is_some_and(|host| host.as_bytes() == expected.as_bytes())
        && hosts.next().is_none();
    let uri = request.uri();
    let authority_ok = uri
        .authority()
        .is_none_or(|authority| authority.as_str() == expected);
    let scheme_ok = uri.scheme_str().is_none_or(|scheme| scheme == "http");
    host_ok && authority_ok && scheme_ok
}

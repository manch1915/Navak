//! Passing a checked request on to the provider and its answer back, both as streams.
//!
//! - The address is the provider's API address with the route's path appended, the same
//!   way the CLI would build it. The key goes on the request only when the request's origin
//!   is the one the key is bound to.
//! - Redirects are never followed; a `3xx` from the provider becomes a `502`, so neither the
//!   key nor the client is sent anywhere else.
//! - Bodies are not collected. The request body goes up as it arrives, counted against the
//!   size limit on the way, and the answer comes back frame by frame: hyper asks for the next
//!   frame of the provider's body only after the last one was written to the client, so a
//!   client that stops reading stops the provider's socket too, and server-sent events reach
//!   the CLI as soon as they arrive.
//! - A client that goes away drops the answer's body, which closes the connection to the
//!   provider and ends the generation there. Dropping the lease does the same to every
//!   request of the lease still in flight, at any stage.
//! - Error bodies of the provider pass unchanged: the CLI's retries read them.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::{Client, Url, redirect};
use tokio::sync::OwnedSemaphorePermit;

use super::headers;
use super::journal::{Failure, Journal};
use super::reply::{self, BoxError, RelayBody};
use super::route::Route;
use super::serve::drain;
use super::{LeaseEntry, RelayConfig, RelayError};
use crate::address::Origin;
use crate::net::{Clients, ensure_crypto_provider, key_header, tls_in_chain};

/// The HTTP clients towards providers. Proxies follow the rules of every provider request
/// (see [`crate::net`]): only from the environment, only for `https` to another computer.
pub(crate) struct Upstream {
    clients: Clients,
}

impl Upstream {
    /// No total time limit: a stream may run as long as the model writes. Only connecting
    /// and silences are bounded, and the wait for response headers is bounded per request.
    pub(crate) fn new(config: &RelayConfig) -> Result<Self, RelayError> {
        ensure_crypto_provider();
        let clients = Clients::build(|| {
            Client::builder()
                .redirect(redirect::Policy::none())
                .referer(false)
                .connect_timeout(config.connect_timeout)
                .read_timeout(config.stream_idle_timeout)
        })
        .map_err(|_| RelayError::Client)?;
        Ok(Self { clients })
    }
}

/// The key header for a request to `url`, or `None` when `url` is not on the origin the key
/// is bound to (or the key cannot be sent).
pub(crate) fn key_for(entry: &LeaseEntry, url: &Url) -> Option<(HeaderName, HeaderValue)> {
    if Origin::of(url).as_ref() != Some(entry.key.origin()) {
        return None;
    }
    key_header(entry.endpoint.auth(), entry.key.secret())
}

/// The provider's address for `route`, with the checked query.
fn upstream_url(entry: &LeaseEntry, route: Route, query: Option<&str>) -> Option<Url> {
    let mut url = entry
        .endpoint
        .base_url()
        .join(route.upstream_path()?)
        .ok()?;
    url.set_query(query);
    Some(url)
}

/// Sends `request` to the lease's provider and turns the answer into the client's answer.
/// `permit` is held until the answer has been sent, or dropped.
pub(crate) async fn forward(
    upstream: &Upstream,
    config: &RelayConfig,
    entry: &Arc<LeaseEntry>,
    route: Route,
    request: Request<Incoming>,
    permit: OwnedSemaphorePermit,
    mut journal: Journal,
) -> Response<RelayBody> {
    let compat = Some(entry.endpoint.compat());
    entry.counters.requests.fetch_add(1, Ordering::Relaxed);
    let (parts, incoming) = request.into_parts();
    let key = upstream_url(entry, route, parts.uri.query())
        .and_then(|url| key_for(entry, &url).map(|key| (url, key)));
    let Some((url, (key_name, key_value))) = key else {
        drain(incoming).await;
        journal.fail(Failure::Provider);
        return local(&mut journal, compat, StatusCode::BAD_GATEWAY);
    };
    let mut outgoing = headers::to_provider(&parts.headers);
    outgoing.insert(key_name, key_value);

    let slot = Arc::new(Mutex::new(Some(incoming)));
    let upload = Arc::new(Upload::default());
    let body = RequestBody {
        slot: Arc::clone(&slot),
        left: config.max_request_body,
        upload: Arc::clone(&upload),
        sent: journal.up_counter(),
    };
    let send = upstream
        .clients
        .for_url(entry.endpoint.base_url())
        .request(parts.method, url)
        .headers(outgoing)
        .body(reqwest::Body::wrap(body))
        .send();
    let mut revoked = entry.revoked.clone();
    let outcome = tokio::select! {
        sent = tokio::time::timeout(config.headers_timeout, send) => Some(sent),
        // `changed` only resolves when the sender, held by the lease, is dropped.
        _ = revoked.changed() => None,
    };
    let response = match outcome {
        None => {
            journal.fail(Failure::Revoked);
            return local(&mut journal, compat, StatusCode::UNAUTHORIZED);
        }
        Some(Err(_elapsed)) => {
            journal.fail(Failure::Timeout);
            return local(&mut journal, compat, StatusCode::GATEWAY_TIMEOUT);
        }
        Some(Ok(Err(error))) => {
            if upload.over.load(Ordering::Relaxed) {
                journal.fail(Failure::BodyLimit);
                // Read off the rest the client is still sending, or the answer may be lost
                // (see `drain`).
                let rest = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(rest) = rest {
                    drain(rest).await;
                }
                return local(&mut journal, compat, StatusCode::PAYLOAD_TOO_LARGE);
            }
            journal.fail(if upload.broke.load(Ordering::Relaxed) {
                Failure::ClientGone
            } else {
                classify(&error)
            });
            return local(&mut journal, compat, StatusCode::BAD_GATEWAY);
        }
        Some(Ok(Ok(response))) => response,
    };
    if response.status().is_redirection() {
        journal.fail(Failure::Redirect);
        let mut refusal = local(&mut journal, compat, StatusCode::BAD_GATEWAY);
        // A redirect is not a transient failure; retrying would only repeat it.
        refusal
            .headers_mut()
            .insert("x-should-retry", HeaderValue::from_static("false"));
        return refusal;
    }
    let status = response.status();
    journal.set_status(status.as_u16());
    let back = headers::to_client(response.headers());
    let inner = http::Response::<reqwest::Body>::from(response).into_body();
    let mut revoked = entry.revoked.clone();
    let body = ReplyBody {
        inner,
        revoked: Some(Box::pin(async move {
            let _ = revoked.changed().await;
        })),
        journal,
        complete: false,
        _permit: permit,
    };
    let mut answer = Response::new(body.boxed_unsync());
    *answer.status_mut() = status;
    *answer.headers_mut() = back;
    answer
}

/// The relay's own answer, noted in the journal.
fn local(
    journal: &mut Journal,
    compat: Option<crate::Compat>,
    status: StatusCode,
) -> Response<RelayBody> {
    journal.set_status(status.as_u16());
    reply::error(compat, status)
}

/// The kind of a failed request to the provider. Never its text, which can hold the URL.
fn classify(error: &reqwest::Error) -> Failure {
    if tls_in_chain(error) {
        Failure::Tls
    } else if error.is_timeout() {
        Failure::Timeout
    } else if error.is_connect() {
        Failure::Connect
    } else {
        Failure::Provider
    }
}

/// What happened to a request body on its way up.
#[derive(Default)]
struct Upload {
    /// The body went over the limit.
    over: AtomicBool,
    /// The client broke off the body.
    broke: AtomicBool,
}

/// The client's request body on its way to the provider: counted, and cut with an error at
/// the size limit, so an oversized body is never sent whole. The client's body sits in a
/// shared slot, so the relay can read off what is left of it after the cut.
struct RequestBody {
    slot: Arc<Mutex<Option<Incoming>>>,
    left: u64,
    upload: Arc<Upload>,
    sent: Arc<AtomicU64>,
}

impl Body for RequestBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        let mut slot = this.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(incoming) = slot.as_mut() else {
            return Poll::Ready(None);
        };
        match Pin::new(incoming).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                let size = frame
                    .data_ref()
                    .map_or(0, |data| u64::try_from(data.len()).unwrap_or(u64::MAX));
                if size > this.left {
                    this.upload.over.store(true, Ordering::Relaxed);
                    return Poll::Ready(Some(Err(Box::new(std::io::Error::other(
                        "the request body is over the limit",
                    )))));
                }
                this.left -= size;
                this.sent.fetch_add(size, Ordering::Relaxed);
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(_))) => {
                this.upload.broke.store(true, Ordering::Relaxed);
                Poll::Ready(Some(Err(Box::new(std::io::Error::other(
                    "the client broke off the request body",
                )))))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_none_or(Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or_else(|| SizeHint::with_exact(0), Body::size_hint)
    }
}

/// The provider's answer on its way to the client. Ends with an error, which makes hyper
/// close the client's connection, when the lease is dropped; writes the journal line when
/// it is dropped itself.
struct ReplyBody {
    inner: reqwest::Body,
    /// Resolves when the lease is dropped; `None` once it has.
    revoked: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    journal: Journal,
    complete: bool,
    _permit: OwnedSemaphorePermit,
}

impl Body for ReplyBody {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        if let Some(revoked) = this.revoked.as_mut()
            && revoked.as_mut().poll(cx).is_ready()
        {
            this.revoked = None;
            this.journal.fail(Failure::Revoked);
            return Poll::Ready(Some(Err(Box::new(std::io::Error::other(
                "the lease was revoked",
            )))));
        }
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.journal.add_down(data.len());
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                this.journal.fail(classify(&error));
                // Not the provider's error itself: its text can hold the provider's URL.
                Poll::Ready(Some(Err(Box::new(std::io::Error::other(
                    "the provider's answer broke off",
                )))))
            }
            Poll::Ready(None) => {
                this.complete = true;
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for ReplyBody {
    fn drop(&mut self) {
        if !self.complete && !self.inner.is_end_stream() && !self.journal.has_failed() {
            self.journal.fail(Failure::ClientGone);
        }
    }
}

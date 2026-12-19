//! Optional phone endpoint behind the owner's HTTPS reverse proxy.
//! Only a loopback listener is constructed here.
use crate::devices::reads::MAX_REQUEST_BYTES as MAX_BODY;
use crate::devices::{Devices, PairingListener, validate_pairing_origin};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE, HOST, ORIGIN, SET_COOKIE};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use navak_core::config::RemoteConfig;
use navak_ipc::framing::{FrameError, FrameTransport};
use navak_remote::{PairingError, PairingId};
use serde::Deserialize;
use serde_json::json;
use std::{convert::Infallible, net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinSet};
use tokio_util::sync::CancellationToken;

mod assets;
#[cfg(test)]
mod frame_bounds_tests;
#[cfg(test)]
mod tests;

mod list_events;
type Reply = Response<http_body_util::combinators::UnsyncBoxBody<Bytes, Infallible>>;
const MAX_CLIENTS: usize = 16;

/// Hyper owns the body boundary. Limit the collected bytes while chunks arrive,
/// so a request without Content-Length obeys the same cap as the named pipe.
struct HttpFrame(Incoming);

impl FrameTransport for HttpFrame {
    type Frame = Bytes;

    async fn receive(self, limit: usize) -> Result<Option<Bytes>, FrameError> {
        let body = Limited::new(self.0, limit)
            .collect()
            .await
            .map_err(|error| {
                if error.is::<http_body_util::LengthLimitError>() {
                    FrameError::TooLarge { limit }
                } else {
                    FrameError::Io(std::io::Error::other(error))
                }
            })?;
        Ok(Some(body.to_bytes()))
    }
}

pub(crate) struct Listener {
    stop: CancellationToken,
    pairing: Arc<PairingListener>,
    peer: Option<crate::theme_peers::Binding>,
    poll: Option<tokio::task::JoinHandle<()>>,
    push_worker: Option<tokio::task::JoinHandle<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Listener {
    pub(crate) async fn start(
        config: &RemoteConfig,
        devices: &Devices,
    ) -> Result<Option<Self>, &'static str> {
        if !config.enabled {
            return Ok(None);
        }
        validate_pairing_origin(&config.public_origin)
            .map_err(|_| "invalid public HTTPS origin")?;
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, config.port))
            .await
            .map_err(|_| "cannot bind loopback port")?;
        let pairing = devices
            .activate_pairing(&config.public_origin)
            .map_err(|_| "pairing unavailable")?;
        let stop = CancellationToken::new();
        let peer = devices
            .theme_peers
            .as_ref()
            .map(|s| s.bind(&config.public_origin, stop.clone()));
        let poll = peer.clone().map(|binding| tokio::spawn(binding.poll()));
        let mut local_devices = devices.clone();
        let push_worker = local_devices.bind_phone_push(&config.public_origin, &stop);
        let task = tokio::spawn(serve(
            socket,
            config.public_origin.clone(),
            local_devices,
            pairing.clone(),
            peer.clone(),
            stop.clone(),
        ));
        Ok(Some(Self {
            stop,
            pairing,
            peer,
            poll,
            push_worker,
            task,
        }))
    }

    pub(crate) async fn shutdown(mut self) {
        self.stop.cancel();
        self.pairing.deactivate();
        if let Some(peer) = &self.peer {
            peer.close();
        }
        if let Some(poll) = self.poll.take() {
            let _ = poll.await;
        }
        if let Some(worker) = self.push_worker.take() {
            let _ = worker.await;
        }
        let _ = (&mut self.task).await;
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.cancel();
        self.pairing.deactivate();
        if let Some(peer) = &self.peer {
            peer.close();
        }
        if let Some(poll) = &self.poll {
            poll.abort();
        }
        self.task.abort();
    }
}

pub(crate) async fn serve(
    socket: TcpListener,
    origin: String,
    devices: Devices,
    pairing: Arc<PairingListener>,
    bound_peer: Option<crate::theme_peers::Binding>,
    stop: CancellationToken,
) {
    let origin: Arc<str> = origin.into();
    let mut clients = JoinSet::new();
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CLIENTS));
    let streams = Arc::new(tokio::sync::Semaphore::new(3));
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            Some(_) = clients.join_next(), if !clients.is_empty() => {},
            accepted = socket.accept(), if clients.len() < MAX_CLIENTS => {
                let (stream, peer) = match accepted {
                    Ok(pair) => pair,
                    Err(_) => break,
                };
                if !peer.ip().is_loopback() { continue; }
                let origin = origin.clone();
                let bound_peer = bound_peer.clone();
                let pairing = pairing.clone();
                let devices = devices.clone();
                let slots = slots.clone();
                let streams = streams.clone();
                clients.spawn(async move {
                    let Ok(stream) = stream.into_std() else { return };
                    let Ok(duplicate) = stream.try_clone() else { return };
                    let Ok(stream) = tokio::net::TcpStream::from_std(stream) else { return };
                    let connection = Arc::new(crate::devices::reads::ReadConnection::new(duplicate));
                    let active = connection.clone();
                    let service = hyper::service::service_fn(move |req| {
                        let connection = active.clone();
                        let pairing = pairing.clone();
                        let bound_peer = bound_peer.clone();
                        let origin = origin.clone();
                        let devices = devices.clone();
                        let slot = slots.clone().try_acquire_owned();
                        let streams = streams.clone();
                        async move {
                            let result = match slot {
                                Ok(slot) if req.uri().path()=="/v1/peer/theme/read" => theme_read(req,&origin,bound_peer,slot).await,
                                Ok(slot) => handle(req, &origin, devices, pairing, slot, connection, streams).await,
                                Err(_) => error(StatusCode::SERVICE_UNAVAILABLE),
                            };
                            Ok::<_,Infallible>(result)
                        }
                    });
                    let mut http = hyper::server::conn::http1::Builder::new();
                    http.keep_alive(false).max_buf_size(16384).max_headers(40);
                    let _ = tokio::time::timeout(Duration::from_secs(15), http.serve_connection(TokioIo::new(stream), service)).await;
                    drop(connection);
                });
            }
        }
    }
    pairing.deactivate();
    stop.cancel();
    if let Some(peer) = bound_peer {
        peer.close();
    }
}

async fn theme_read(
    req: Request<Incoming>,
    origin: &str,
    binding: Option<crate::theme_peers::Binding>,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Reply {
    let h = req.headers();
    if req.method() != Method::POST
        || req.uri().authority().is_some()
        || req.uri().query().is_some()
        || header(h, HOST.as_str()) != origin.strip_prefix("https://")
        || [
            "origin",
            "cookie",
            "authorization",
            "x-navak-method",
            "x-navak-device-proof",
            "sec-fetch-site",
        ]
        .iter()
        .any(|name| h.contains_key(*name))
    {
        return error(StatusCode::FORBIDDEN);
    }
    if header(h, CONTENT_TYPE.as_str()) != Some("application/json") {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let Some(binding) = binding else {
        return error(StatusCode::NOT_FOUND);
    };
    let bytes = match HttpFrame(req.into_body())
        .receive(navak_remote::theme_peer::MAX_BYTES)
        .await
    {
        Ok(Some(bytes)) => bytes,
        Err(FrameError::TooLarge { .. }) => return error(StatusCode::PAYLOAD_TOO_LARGE),
        _ => return error(StatusCode::BAD_REQUEST),
    };
    let Ok(read) = serde_json::from_slice(&bytes) else {
        return error(StatusCode::BAD_REQUEST);
    };
    match tokio::task::spawn_blocking(move || {
        let _slot = slot;
        binding.publish(read)
    })
    .await
    {
        Ok(Ok(snapshot)) => json_reply(&snapshot),
        Ok(Err(code)) => error(code),
        Err(_) => error(StatusCode::SERVICE_UNAVAILABLE),
    }
}

fn header<'a>(headers: &'a hyper::HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

async fn handle(
    req: Request<Incoming>,
    origin: &str,
    devices: Devices,
    pairing: Arc<PairingListener>,
    slot: tokio::sync::OwnedSemaphorePermit,
    connection: Arc<crate::devices::reads::ReadConnection>,
    streams: Arc<tokio::sync::Semaphore>,
) -> Reply {
    let path = req.uri().path();
    let h = req.headers();
    if req.uri().authority().is_some()
        || header(h, HOST.as_str()) != origin.strip_prefix("https://")
    {
        return error(StatusCode::FORBIDDEN);
    }
    // Same-origin GET may omit Origin. Cross-site and ambiguous Origin headers
    // fail before body parsing, including on the public asset routes.
    let has_origin = h.contains_key(ORIGIN);
    let same_origin = header(h, ORIGIN.as_str()) == Some(origin);
    if has_origin && !same_origin {
        return error(StatusCode::FORBIDDEN);
    }
    if req.method() == Method::GET && !path.starts_with("/v1/") {
        return assets::get(path).unwrap_or_else(|| error(StatusCode::NOT_FOUND));
    }
    use navak_remote::PermissionStep;
    match (req.method(), path) {
        (
            &Method::POST,
            "/v1/send"
            | "/v1/reject"
            | "/v1/outbox/review"
            | "/v1/outbox/confirm"
            | "/v1/outbox/approve"
            | "/v1/permission/review"
            | "/v1/permission/confirm"
            | "/v1/permission/allow-once",
        ) => {
            let step = match path {
                "/v1/permission/review" => Some(PermissionStep::Review),
                "/v1/permission/confirm" => Some(PermissionStep::Confirm),
                "/v1/permission/allow-once" => Some(PermissionStep::Allow),
                _ => None,
            };
            let outgoing = match path {
                "/v1/outbox/review" => Some(PermissionStep::Review),
                "/v1/outbox/confirm" => Some(PermissionStep::Confirm),
                "/v1/outbox/approve" => Some(PermissionStep::Allow),
                _ => None,
            };
            let rejecting = path == "/v1/reject";
            if !same_origin || h.contains_key("x-navak-method") {
                return error(StatusCode::FORBIDDEN);
            }
            if req.uri().query().is_some()
                || header(h, CONTENT_TYPE.as_str()).and_then(|v| v.split(';').next())
                    != Some("application/json")
            {
                return error(StatusCode::BAD_REQUEST);
            }
            let Some(token) = device_credential(h) else {
                return error(StatusCode::UNAUTHORIZED);
            };
            let body = match HttpFrame(req.into_body()).receive(MAX_BODY).await {
                Ok(Some(body)) => body,
                Err(FrameError::TooLarge { .. }) => return error(StatusCode::PAYLOAD_TOO_LARGE),
                _ => return error(StatusCode::BAD_REQUEST),
            };
            if let Some(step) = outgoing {
                return match devices.outgoing_card(token, body, connection, step).await {
                    Ok(bytes) => response(StatusCode::OK, "application/json", bytes.into()),
                    Err(err) => read_error(err),
                };
            }
            if let Some(step) = step {
                return match devices.permission_card(token, body, connection, step).await {
                    Ok(bytes) => response(StatusCode::OK, "application/json", bytes.into()),
                    Err(err) => read_error(err),
                };
            }
            if rejecting {
                return match devices.reject_card(token, body, connection).await {
                    Ok(true) => json_reply(&json!({"rejected":true})),
                    Ok(false) => json_reply(&json!({"rejected":true,"delivery":"unconfirmed"})),
                    Err(err) => read_error(err),
                };
            }
            match devices.send_text(token, body, connection).await {
                Ok(id) => json_reply(&json!({"accepted":true, "client_message_id":id.to_string()})),
                Err(err) => read_error(err),
            }
        }
        (&Method::POST, "/v1/push") => {
            if !same_origin || h.contains_key("x-navak-method") {
                return error(StatusCode::FORBIDDEN);
            }
            if req.uri().query().is_some()
                || header(h, CONTENT_TYPE.as_str()).and_then(|v| v.split(';').next())
                    != Some("application/json")
            {
                return error(StatusCode::BAD_REQUEST);
            }
            let Some(token) = device_credential(h) else {
                return error(StatusCode::UNAUTHORIZED);
            };
            let Some(binding) = devices.bound_push.clone() else {
                return error(StatusCode::SERVICE_UNAVAILABLE);
            };
            let body = match HttpFrame(req.into_body())
                .receive(crate::devices::reads::MAX_REQUEST_BYTES)
                .await
            {
                Ok(Some(body)) => body,
                Err(FrameError::TooLarge { .. }) => return error(StatusCode::PAYLOAD_TOO_LARGE),
                _ => return error(StatusCode::BAD_REQUEST),
            };
            match tokio::task::spawn_blocking(move || {
                let _slot = slot;
                binding.control(&devices, &token, &body, &connection)
            })
            .await
            {
                Ok(Ok(status)) => json_reply(&status),
                Ok(Err(err)) => read_error(err),
                Err(_) => error(StatusCode::SERVICE_UNAVAILABLE),
            }
        }
        (&Method::POST, "/v1/read" | "/v1/list/events") => {
            use crate::devices::reads::Operation;
            if !same_origin {
                return error(StatusCode::FORBIDDEN);
            }
            if req.uri().query().is_some()
                || header(h, CONTENT_TYPE.as_str()).and_then(|v| v.split(';').next())
                    != Some("application/json")
            {
                return error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
            }
            let events = path == "/v1/list/events";
            let op = if events {
                Operation::List
            } else {
                let Some(op) = header(h, "x-navak-method").and_then(Operation::parse) else {
                    return error(StatusCode::FORBIDDEN);
                };
                op
            };
            let Some(token) = device_credential(h) else {
                return error(StatusCode::UNAUTHORIZED);
            };
            let Ok(Some(body)) = HttpFrame(req.into_body()).receive(MAX_BODY).await else {
                return error(StatusCode::PAYLOAD_TOO_LARGE);
            };
            if events {
                let Ok(permit) = streams.try_acquire_owned() else {
                    return retry_after(0);
                };
                return match tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    devices.list_changes(token, &body, &connection)
                })
                .await
                {
                    Ok(Ok(changes)) => list_events::response(changes, permit),
                    Ok(Err(err)) => read_error(err),
                    Err(_) => error(StatusCode::SERVICE_UNAVAILABLE),
                };
            }
            match tokio::task::spawn_blocking(move || {
                devices
                    .phone_read(op, &token, &body, &connection)
                    .map(|page| (page, slot))
            })
            .await
            {
                Ok(Ok((page, slot))) => match page.release(slot).await {
                    Ok(bytes) => response(StatusCode::OK, "application/json", bytes.into()),
                    Err(err) => read_error(err),
                },
                Ok(Err(err)) => read_error(err),
                Err(_) => error(StatusCode::SERVICE_UNAVAILABLE),
            }
        }
        (&Method::GET | &Method::POST, "/v1/device") if req.uri().query().is_none() => {
            let handshake = req.method() == Method::POST;
            if !same_origin && (handshake || header(h, "sec-fetch-site") != Some("same-origin")) {
                return error(StatusCode::FORBIDDEN);
            }
            let Some(token) = device_credential(h) else {
                return error(StatusCode::UNAUTHORIZED);
            };
            let frame = if handshake {
                if header(h, CONTENT_TYPE.as_str()).and_then(|v| v.split(';').next())
                    != Some("application/json")
                {
                    return error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
                }
                let Ok(Some(body)) = HttpFrame(req.into_body()).receive(MAX_BODY).await else {
                    return error(StatusCode::PAYLOAD_TOO_LARGE);
                };
                Some(body)
            } else {
                None
            };
            let found = tokio::task::spawn_blocking(move || {
                let _slot = slot;
                let caller = devices
                    .authenticate_device(&token)
                    .map_err(crate::devices::reads::ReadError::from)?;
                devices.register_response(&token, &caller, None, &connection)?;
                Ok::<_, crate::devices::reads::ReadError>(caller)
            })
            .await;
            match found {
                Ok(Ok(caller)) => {
                    let device = json!({"device_id":caller.device.as_str(),"name":caller.name,"scopes":caller.scopes});
                    match frame {
                        Some(bytes) => device_welcome(&bytes, device),
                        None => json_reply(&device),
                    }
                }
                Ok(Err(crate::devices::reads::ReadError::RateLimited(until))) => retry_after(until),
                Ok(Err(crate::devices::reads::ReadError::AtCapacity)) => retry_after(0),
                Ok(Err(crate::devices::reads::ReadError::Unavailable)) | Err(_) => {
                    error(StatusCode::SERVICE_UNAVAILABLE)
                }
                Ok(Err(_)) => error(StatusCode::UNAUTHORIZED),
            }
        }
        (&Method::GET, "/v1/pair/status") => {
            if !same_origin && header(h, "sec-fetch-site") != Some("same-origin") {
                return error(StatusCode::FORBIDDEN);
            }
            let id = req
                .uri()
                .query()
                .and_then(|query| query.strip_prefix("id="));
            let proof = header(h, "x-claim-secret");
            let (Some(id), Some(proof)) = (id.filter(|s| hex(s, 32)), proof.filter(|s| hex(s, 64)))
            else {
                return error(StatusCode::NOT_FOUND);
            };
            let id = PairingId::from_wire(id);
            let proof = proof.to_owned();
            match tokio::task::spawn_blocking(move || {
                let _slot = slot;
                pairing.status(&id, &proof)
            })
            .await
            {
                Ok(Some(state)) => json_reply(&state),
                _ => error(StatusCode::NOT_FOUND),
            }
        }
        (&Method::POST, "/v1/pair/claim" | "/v1/pair/finish" | "/v1/device/forget") => {
            if !same_origin {
                return error(StatusCode::FORBIDDEN);
            }
            if req.uri().query().is_some()
                || header(h, CONTENT_TYPE.as_str()).and_then(|v| v.split(';').next())
                    != Some("application/json")
            {
                return error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
            }
            let forget = path == "/v1/device/forget";
            let forget_token = if forget && h.contains_key("x-navak-device-proof") {
                let Some(token) = device_credential(h) else {
                    return error(StatusCode::UNAUTHORIZED);
                };
                Some(token)
            } else {
                None
            };
            let claim = path == "/v1/pair/claim";
            let Ok(Some(body)) = HttpFrame(req.into_body()).receive(MAX_BODY).await else {
                return error(StatusCode::PAYLOAD_TOO_LARGE);
            };
            if forget {
                let reply = forget_cookie(&body);
                if reply.status().is_success()
                    && let (Some(token), Some(binding)) = (forget_token, devices.bound_push.clone())
                {
                    // Release the cookie only when cleanup succeeded or the grant can
                    // no longer receive notices. A failed write leaves the proof usable.
                    match tokio::task::spawn_blocking(move || {
                        let _slot = slot;
                        binding.forget(&devices, &token)
                    })
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(err)) => return read_error(err),
                        Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE),
                    }
                }
                return reply;
            }
            // finish persists a grant. Keep SQLite waits off the async runtime.
            tokio::task::spawn_blocking(move || {
                let _slot = slot;
                pairing_post(&pairing, claim, &body)
            })
            .await
            .unwrap_or_else(|_| error(StatusCode::INTERNAL_SERVER_ERROR))
        }
        _ => error(StatusCode::NOT_FOUND),
    }
}

// An authenticated HTTP request is a single exchange. Restoring the device
// accepts only the pipe hello shape and never dispatches a desktop call.
#[derive(Deserialize)]
#[serde(tag = "method")]
enum DeviceHandshake {
    #[serde(rename = "hello")]
    Hello {
        id: std::num::NonZeroU64,
        params: navak_ipc::Hello,
    },
}

fn device_welcome(frame: &[u8], device: serde_json::Value) -> Reply {
    let Ok(DeviceHandshake::Hello { id, params }) =
        navak_ipc::framing::decode_object(frame, MAX_BODY)
    else {
        return error(StatusCode::BAD_REQUEST);
    };
    let Some(protocol) = params.accepted_protocol() else {
        return error(StatusCode::UNPROCESSABLE_ENTITY);
    };
    json_reply(&json!({"id":id,"result":{"protocol_version":protocol,"device":device}}))
}

// This phone may clear its own host-only cookie. Revocation of a durable
// grant and closure of its sockets are separate owner desktop operations.
fn forget_cookie(body: &[u8]) -> Reply {
    if !serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(body)
        .is_ok_and(|params| params.is_empty())
    {
        return error(StatusCode::BAD_REQUEST);
    }
    let mut reply = json_reply(&json!({}));
    reply.headers_mut().insert(
        SET_COOKIE,
        hyper::header::HeaderValue::from_static(
            "navak_device=; Max-Age=0; HttpOnly; Secure; SameSite=Strict; Path=/v1",
        ),
    );
    reply
}

fn device_cookie(cookie: &str) -> Option<&str> {
    let mut tokens = cookie
        .split(';')
        .map(str::trim)
        .filter_map(|pair| pair.strip_prefix("navak_device="));
    let token = tokens.next()?;
    (hex(token, 32) && tokens.next().is_none()).then_some(token)
}

/// Cookies are shared between HTTPS ports. The second random half stays at
/// the pairing origin. A service receiving either half alone cannot sign in.
fn device_credential(headers: &hyper::HeaderMap) -> Option<String> {
    let cookie = header(headers, "cookie").and_then(device_cookie)?;
    let proof = header(headers, "x-navak-device-proof").filter(|proof| hex(proof, 32))?;
    Some(format!("{cookie}{proof}"))
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    code: String,
    name: String,
    key_hex: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finish {
    pairing_id: String,
    claim_secret: String,
}

fn pairing_post(pairing: &PairingListener, claim: bool, body: &[u8]) -> Reply {
    if claim {
        let Ok(request) = serde_json::from_slice::<Claim>(body) else {
            return error(StatusCode::BAD_REQUEST);
        };
        return match pairing.claim(&request.code, &request.name, &request.key_hex) {
            Ok(offer) => json_reply(
                &json!({"pairing_id":offer.id.as_str(), "claim_secret":offer.claim_secret,
                "check_code":offer.check_code, "expires_at":offer.expires_at}),
            ),
            Err(reason) => rejected(reason),
        };
    }
    let Ok(request) = serde_json::from_slice::<Finish>(body) else {
        return error(StatusCode::BAD_REQUEST);
    };
    if !hex(&request.pairing_id, 32) || !hex(&request.claim_secret, 64) {
        return error(StatusCode::NOT_FOUND);
    }
    match pairing.finish(
        &PairingId::from_wire(&request.pairing_id),
        &request.claim_secret,
    ) {
        Ok((device, token)) => {
            let (cookie_half, origin_proof) = token.expose().split_at(32);
            let mut reply =
                json_reply(&json!({"device_id":device.id.as_str(), "origin_proof":origin_proof}));
            let cookie =
                format!("navak_device={cookie_half}; HttpOnly; Secure; SameSite=Strict; Path=/v1");
            let Ok(cookie) = cookie.parse() else {
                return error(StatusCode::INTERNAL_SERVER_ERROR);
            };
            reply.headers_mut().insert(SET_COOKIE, cookie);
            reply
        }
        Err(reason) => rejected(reason),
    }
}

fn rejected(reason: PairingError) -> Reply {
    if let PairingError::Locked { until } = reason {
        retry_after(until)
    } else {
        error(StatusCode::NOT_FOUND)
    }
}

fn retry_after(until: u64) -> Reply {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seconds = u128::from(until).saturating_sub(now).div_ceil(1000).max(1);
    let mut reply = error(StatusCode::TOO_MANY_REQUESTS);
    if let Ok(value) = seconds.to_string().parse() {
        reply.headers_mut().insert("retry-after", value);
    }
    reply
}

fn error(status: StatusCode) -> Reply {
    response(status, "application/json", Bytes::from_static(b"{}"))
}

fn read_error(err: crate::devices::reads::ReadError) -> Reply {
    use crate::devices::reads::ReadError;
    match err {
        ReadError::Unauthorized => error(StatusCode::UNAUTHORIZED),
        ReadError::Forbidden => error(StatusCode::FORBIDDEN),
        ReadError::RateLimited(at) => retry_after(at),
        ReadError::AtCapacity => retry_after(0),
        ReadError::Invalid => error(StatusCode::BAD_REQUEST),
        ReadError::Missing => error(StatusCode::NOT_FOUND),
        ReadError::ChatUnsupported | ReadError::DesktopReview => {
            error(StatusCode::UNPROCESSABLE_ENTITY)
        }
        ReadError::Stale => error(StatusCode::CONFLICT),
        ReadError::Unavailable => error(StatusCode::SERVICE_UNAVAILABLE),
    }
}

fn json_reply(value: &impl serde::Serialize) -> Reply {
    match serde_json::to_vec(value) {
        Ok(bytes) => response(StatusCode::OK, "application/json", bytes.into()),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn response(status: StatusCode, mime: &'static str, bytes: Bytes) -> Reply {
    use hyper::header::HeaderValue;
    let mut reply = Response::new(Full::new(bytes).boxed_unsync());
    *reply.status_mut() = status;
    let headers = reply.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("content-security-policy", HeaderValue::from_static("default-src 'none'; script-src 'self'; worker-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"));
    reply
}

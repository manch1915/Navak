//! The HTTP server: routing, key check, faults and the log.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::body::{Body, PacedBody, StreamCounters, cut_after, full};
use crate::record::{KeyCheck, KeyHeader, ReplyKind, RequestRecord};
use crate::{Fault, Options, StreamStats, anthropic, openai};

/// Largest request body the server reads; a bigger one is cut there.
const MAX_BODY: usize = 16 * 1024 * 1024;

/// A running fake model API on `127.0.0.1`. Stops when dropped.
#[derive(Debug)]
pub struct FakeLlm {
    addr: SocketAddr,
    state: Arc<State>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

#[derive(Debug)]
struct State {
    options: Options,
    log: Mutex<Vec<RequestRecord>>,
    /// The fault to answer with and how many more times (`None`: until cleared).
    fault: Mutex<Option<(Fault, Option<u32>)>>,
    tool_calls: AtomicU32,
    next_id: AtomicU64,
    streams: Arc<StreamCounters>,
}

impl FakeLlm {
    /// Starts the server on a free port of `127.0.0.1`.
    ///
    /// # Errors
    /// When the port cannot be bound.
    pub async fn start(options: Options) -> std::io::Result<Self> {
        Self::start_on(options, 0).await
    }

    /// Starts the server on `port` of `127.0.0.1` (`0`: any free port).
    ///
    /// # Errors
    /// When the port cannot be bound.
    pub async fn start_on(options: Options, port: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(State {
            options,
            log: Mutex::new(Vec::new()),
            fault: Mutex::new(None),
            tool_calls: AtomicU32::new(0),
            next_id: AtomicU64::new(1),
            streams: Arc::new(StreamCounters::default()),
        });
        let (stop, mut stopped) = oneshot::channel();
        let shared = Arc::clone(&state);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut stopped => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { continue };
                        let state = Arc::clone(&shared);
                        tokio::spawn(async move {
                            let service = service_fn(move |request| {
                                let state = Arc::clone(&state);
                                async move { Ok::<_, Infallible>(handle(&state, request).await) }
                            });
                            let _ = http1::Builder::new()
                                .serve_connection(TokioIo::new(stream), service)
                                .await;
                        });
                    }
                }
            }
        });
        Ok(Self {
            addr,
            state,
            stop: Some(stop),
            task,
        })
    }

    /// The server's address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port>`, without a trailing slash.
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Every request so far, oldest first.
    pub fn requests(&self) -> Vec<RequestRecord> {
        self.state
            .log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How the paced streams ([`Fault::Paced`]) went so far.
    pub fn streams(&self) -> StreamStats {
        let counters = &self.state.streams;
        StreamStats {
            events_sent: counters.events_sent.load(Ordering::Relaxed),
            finished: counters.finished.load(Ordering::Relaxed),
            dropped: counters.dropped.load(Ordering::Relaxed),
        }
    }

    /// Answers the next `times` requests (every request when `None`) with `fault`.
    pub fn set_fault(&self, fault: Fault, times: Option<u32>) {
        *self
            .state
            .fault
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((fault, times));
    }

    /// Stops injecting faults.
    pub fn clear_fault(&self) {
        *self
            .state
            .fault
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Stops accepting connections. Open connections end when their clients close them.
    pub fn stop(mut self) {
        self.stop_now();
    }

    fn stop_now(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

impl Drop for FakeLlm {
    fn drop(&mut self) {
        self.stop_now();
    }
}

/// Which API a path belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Messages,
    CountTokens,
    Models,
    Responses,
    Unknown,
}

impl Route {
    fn of(method: &Method, path: &str) -> Self {
        match (method.as_str(), path) {
            ("POST", "/v1/messages") => Self::Messages,
            ("POST", "/v1/messages/count_tokens") => Self::CountTokens,
            ("GET", "/v1/models" | "/models") => Self::Models,
            ("POST", "/responses" | "/v1/responses") => Self::Responses,
            _ => Self::Unknown,
        }
    }

    /// Whether errors use OpenAI's shape rather than Anthropic's.
    fn openai_errors(self, path: &str) -> bool {
        self == Self::Responses || path == "/models"
    }
}

fn check_key(headers: &HeaderMap, expected: Option<&str>) -> KeyCheck {
    let Some(expected) = expected else {
        return KeyCheck::NotChecked;
    };
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.strip_prefix("Bearer ").unwrap_or(value));
    let api_key = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok());
    if bearer == Some(expected) {
        KeyCheck::Matched(KeyHeader::Bearer)
    } else if api_key == Some(expected) {
        KeyCheck::Matched(KeyHeader::XApiKey)
    } else if bearer.is_some_and(|v| !v.is_empty()) || api_key.is_some_and(|v| !v.is_empty()) {
        KeyCheck::Mismatched
    } else {
        KeyCheck::Missing
    }
}

/// Replaces the key and every watched secret in `text` by placeholders.
fn mask(options: &Options, text: &str) -> String {
    let mut out = text.to_owned();
    if let Some(key) = options.key.as_deref().filter(|key| !key.is_empty()) {
        out = out.replace(key, "<key>");
    }
    for (label, value) in &options.watch {
        if !value.is_empty() {
            out = out.replace(value.as_str(), &format!("<{label}>"));
        }
    }
    out
}

/// The text of every header that is not an authentication header, for leak checks.
fn other_header_text(headers: &HeaderMap) -> String {
    headers
        .iter()
        .filter(|(name, _)| *name != header::AUTHORIZATION && name.as_str() != "x-api-key")
        .map(|(_, value)| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn json_response(status: StatusCode, value: &Value) -> Response<Body> {
    let mut response = Response::new(full(value.to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

fn sse_response(body: Body) -> Response<Body> {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache"),
    );
    response
}

fn error_response(route: Route, path: &str, status: StatusCode, message: &str) -> Response<Body> {
    let body = if route.openai_errors(path) {
        let (kind, code) = match status {
            StatusCode::UNAUTHORIZED => ("invalid_request_error", "invalid_api_key"),
            StatusCode::NOT_FOUND => ("invalid_request_error", "model_not_found"),
            StatusCode::TOO_MANY_REQUESTS => ("requests", "rate_limit_exceeded"),
            _ => ("server_error", "server_error"),
        };
        openai::error(kind, code, message)
    } else {
        let kind = match status {
            StatusCode::UNAUTHORIZED => "authentication_error",
            StatusCode::NOT_FOUND => "not_found_error",
            StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
            _ => "api_error",
        };
        anthropic::error(kind, message)
    };
    json_response(status, &body)
}

impl State {
    fn id(&self, prefix: &str) -> String {
        format!(
            "{prefix}_fake_{}",
            self.next_id.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// The fault for this request, if one is set, counting it down.
    fn take_fault(&self) -> Option<Fault> {
        let mut slot = self.fault.lock().unwrap_or_else(PoisonError::into_inner);
        let (fault, times) = slot.as_mut()?;
        let fault = fault.clone();
        match times {
            None => {}
            Some(0) => {
                *slot = None;
                return None;
            }
            Some(1) => *slot = None,
            Some(left) => *left -= 1,
        }
        Some(fault)
    }

    /// Whether the script may make one more tool call (and counts it).
    fn may_call_tool(&self) -> bool {
        let mut used = self.tool_calls.load(Ordering::Relaxed);
        loop {
            if used >= self.options.max_tool_calls {
                return false;
            }
            match self.tool_calls.compare_exchange_weak(
                used,
                used + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(now) => used = now,
            }
        }
    }

    fn knows_model(&self, model: Option<&str>) -> bool {
        self.options.models.is_empty()
            || model.is_some_and(|model| self.options.models.iter().any(|known| known == model))
    }
}

async fn handle(state: &State, request: Request<Incoming>) -> Response<Body> {
    let (parts, incoming) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map_or_else(|| parts.uri.path().to_owned(), |pq| pq.as_str().to_owned());
    let bare_path = parts.uri.path().to_owned();
    let route = Route::of(&parts.method, &bare_path);
    let (body, body_complete) = read_body(incoming).await;
    let text = String::from_utf8_lossy(&body);
    let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let options = &state.options;

    // The URL counts too: a key in a query string is a leak.
    let elsewhere = format!("{path}\n{text}\n{}", other_header_text(&parts.headers));
    let key_elsewhere = options
        .key
        .as_deref()
        .is_some_and(|key| !key.is_empty() && elsewhere.contains(key));
    let leaked = options
        .watch
        .iter()
        .filter(|(_, value)| {
            !value.is_empty()
                && (elsewhere.contains(value.as_str())
                    || parts
                        .headers
                        .values()
                        .any(|header| header.as_bytes() == value.as_bytes()))
        })
        .map(|(label, _)| label.clone())
        .collect();
    let model = json["model"].as_str().map(str::to_owned);
    let (tools, tool_output) = match route {
        Route::Responses => (openai::tool_names(&json), openai::tool_output(&json)),
        _ => (anthropic::tool_names(&json), anthropic::tool_output(&json)),
    };
    let mut record = RequestRecord {
        method: parts.method.to_string(),
        path: mask(options, &path),
        header_names: parts
            .headers
            .keys()
            .map(|name| name.as_str().to_owned())
            .collect(),
        headers: parts
            .headers
            .iter()
            .map(|(name, value)| {
                let value = String::from_utf8_lossy(value.as_bytes());
                (name.as_str().to_owned(), mask(options, &value))
            })
            .collect(),
        key: check_key(&parts.headers, options.key.as_deref()),
        key_elsewhere,
        leaked,
        model,
        stream: json["stream"].as_bool().unwrap_or(false),
        tools,
        tool_output: tool_output.map(|output| mask(options, &output)),
        reply: ReplyKind::NotFound,
        body_len: u64::try_from(body.len()).unwrap_or(u64::MAX),
        body_complete,
        body: options.record_bodies.then(|| mask(options, &text)),
    };

    let (reply, response) = respond(state, route, &bare_path, &json, &record);
    record.reply = reply;
    state
        .log
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(record);
    match response {
        Some(response) => response,
        // `Fault::Hang`: the client waits until it gives up.
        None => std::future::pending().await,
    }
}

/// The body as far as it came, and whether it came whole.
async fn read_body(mut incoming: Incoming) -> (Bytes, bool) {
    let mut body = Vec::new();
    loop {
        match incoming.frame().await {
            None => return (Bytes::from(body), true),
            Some(Err(_)) => return (Bytes::from(body), false),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    let room = MAX_BODY.saturating_sub(body.len());
                    body.extend_from_slice(&data[..data.len().min(room)]);
                }
            }
        }
    }
}

fn respond(
    state: &State,
    route: Route,
    path: &str,
    json: &Value,
    record: &RequestRecord,
) -> (ReplyKind, Option<Response<Body>>) {
    if let Some(fault) = (route != Route::Unknown
        && !matches!(record.key, KeyCheck::Missing | KeyCheck::Mismatched))
    .then(|| state.take_fault())
    .flatten()
    {
        return fault_response(state, route, path, json, &fault);
    }
    let (kind, response) = scripted(state, route, path, json, record);
    (kind, Some(response))
}

fn scripted(
    state: &State,
    route: Route,
    path: &str,
    json: &Value,
    record: &RequestRecord,
) -> (ReplyKind, Response<Body>) {
    if route == Route::Unknown {
        return (
            ReplyKind::NotFound,
            error_response(route, path, StatusCode::NOT_FOUND, "no such path"),
        );
    }
    if matches!(record.key, KeyCheck::Missing | KeyCheck::Mismatched) {
        return (
            ReplyKind::Unauthorized,
            error_response(route, path, StatusCode::UNAUTHORIZED, "invalid x-api-key"),
        );
    }
    match route {
        Route::Models => (
            ReplyKind::Models,
            json_response(StatusCode::OK, &models(state)),
        ),
        Route::CountTokens => (
            ReplyKind::CountTokens,
            json_response(
                StatusCode::OK,
                &json!({ "input_tokens": input_tokens(json) }),
            ),
        ),
        Route::Messages | Route::Responses if !state.knows_model(record.model.as_deref()) => (
            ReplyKind::UnknownModel,
            error_response(route, path, StatusCode::NOT_FOUND, "model not found"),
        ),
        Route::Messages => messages(state, json, record),
        Route::Responses => responses(state, json, record),
        Route::Unknown => (
            ReplyKind::NotFound,
            error_response(route, path, StatusCode::NOT_FOUND, "no such path"),
        ),
    }
}

fn input_tokens(json: &Value) -> u64 {
    // About four characters a token, as the real tokenizers average.
    u64::try_from(json.to_string().len() / 4).unwrap_or(u64::MAX)
}

fn models(state: &State) -> Value {
    let ids: Vec<String> = if state.options.models.is_empty() {
        vec!["fake-model".to_owned()]
    } else {
        state.options.models.clone()
    };
    // One shape both APIs read: Anthropic's fields plus OpenAI's.
    let data: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!({
                "type": "model",
                "object": "model",
                "id": id,
                "display_name": id,
                "created_at": "2026-01-01T00:00:00Z",
                "created": 1_767_225_600,
                "owned_by": "navak-fake-llm",
            })
        })
        .collect();
    json!({
        "object": "list",
        "data": data,
        "has_more": false,
        "first_id": ids.first(),
        "last_id": ids.last(),
    })
}

fn messages(state: &State, json: &Value, record: &RequestRecord) -> (ReplyKind, Response<Body>) {
    let options = &state.options;
    let model = record.model.as_deref().unwrap_or("fake-model");
    let (kind, reply) = if anthropic::answers_tool(json) {
        (
            ReplyKind::FinalText,
            anthropic::Reply::Text(&options.final_text),
        )
    } else if let Some(command) = options
        .command
        .as_deref()
        .filter(|_| record.tools.contains(&options.tool) && state.may_call_tool())
    {
        (
            ReplyKind::ToolCall,
            anthropic::Reply::Tool {
                id: state.id("toolu"),
                name: &options.tool,
                input: json!({ "command": command, "description": "Run the scripted command" }),
            },
        )
    } else {
        (ReplyKind::Text, anthropic::Reply::Text(&options.text))
    };
    let id = state.id("msg");
    let tokens = input_tokens(json);
    let response = if record.stream {
        let events = anthropic::stream(&id, model, &reply, tokens);
        sse_response(full(anthropic::sse(&events)))
    } else {
        json_response(
            StatusCode::OK,
            &anthropic::message(&id, model, &reply, tokens),
        )
    };
    (kind, response)
}

fn responses(state: &State, json: &Value, record: &RequestRecord) -> (ReplyKind, Response<Body>) {
    let options = &state.options;
    let model = record.model.as_deref().unwrap_or("fake-model");
    let call = options
        .command
        .as_deref()
        .and_then(|command| openai::shell_call(json, command));
    let (kind, reply) = if openai::answers_tool(json) {
        (
            ReplyKind::FinalText,
            openai::Reply::Text(&options.final_text),
        )
    } else if let Some((name, arguments)) = call.filter(|_| state.may_call_tool()) {
        (
            ReplyKind::ToolCall,
            openai::Reply::Call {
                item_id: state.id("fc"),
                call_id: state.id("call"),
                name,
                arguments,
            },
        )
    } else {
        (ReplyKind::Text, openai::Reply::Text(&options.text))
    };
    let id = state.id("resp");
    let message_id = state.id("msg");
    let tokens = input_tokens(json);
    let response = if record.stream {
        let events = openai::stream(&id, &message_id, model, &reply, tokens);
        sse_response(full(openai::sse(&events)))
    } else {
        json_response(
            StatusCode::OK,
            &openai::whole(&id, &message_id, model, &reply, tokens),
        )
    };
    (kind, response)
}

fn fault_response(
    state: &State,
    route: Route,
    path: &str,
    json: &Value,
    fault: &Fault,
) -> (ReplyKind, Option<Response<Body>>) {
    let status = match fault {
        Fault::Unauthorized => StatusCode::UNAUTHORIZED,
        Fault::ModelNotFound => StatusCode::NOT_FOUND,
        Fault::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        Fault::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        Fault::CutStream | Fault::Paced { .. } => StatusCode::OK,
        Fault::Redirect { .. } => StatusCode::FOUND,
        Fault::Reply { status, .. } => {
            StatusCode::from_u16(*status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        }
        // Recorded as a fault with status 0: no status was ever sent.
        Fault::Hang => return (ReplyKind::Fault(0), None),
    };
    let response = match fault {
        Fault::Unauthorized => error_response(route, path, status, "invalid key"),
        Fault::ModelNotFound => error_response(route, path, status, "model not found"),
        Fault::RateLimited { retry_after } => {
            let mut response = error_response(route, path, status, "rate limited");
            if let Some(seconds) = retry_after
                && let Ok(value) = header::HeaderValue::from_str(&seconds.to_string())
            {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        Fault::Unavailable => error_response(route, path, status, "service unavailable"),
        Fault::CutStream => {
            let model = json["model"].as_str().unwrap_or("fake-model");
            let id = state.id("cut");
            let first = if route == Route::Responses {
                openai::sse(&[openai::created(&id, model)])
            } else {
                anthropic::sse(&[anthropic::message_start(&id, model, 1)])
            };
            sse_response(cut_after(Bytes::from(first)))
        }
        Fault::Paced { events, pause, pad } => {
            let model = json["model"].as_str().unwrap_or("fake-model");
            let id = state.id("paced");
            let first = anthropic::sse(&[anthropic::message_start(&id, model, 1)]);
            let ping = |filler: usize| {
                anthropic::sse(&[json!({ "type": "ping", "pad": "x".repeat(filler) })])
            };
            let ping = ping(pad.saturating_sub(ping(0).len()));
            let last = anthropic::sse(&[json!({ "type": "message_stop" })]);
            sse_response(PacedBody::boxed(
                Bytes::from(first),
                Bytes::from(ping),
                *events,
                Bytes::from(last),
                *pause,
                Arc::clone(&state.streams),
            ))
        }
        Fault::Redirect { location } => {
            let mut response = Response::new(full(Bytes::new()));
            *response.status_mut() = status;
            if let Ok(value) = header::HeaderValue::from_str(location) {
                response.headers_mut().insert(header::LOCATION, value);
            }
            response
        }
        Fault::Reply { headers, body, .. } => {
            let mut response = Response::new(full(body.clone()));
            *response.status_mut() = status;
            for (name, value) in headers {
                if let (Ok(name), Ok(value)) = (
                    header::HeaderName::from_bytes(name.as_bytes()),
                    header::HeaderValue::from_str(value),
                ) {
                    response.headers_mut().append(name, value);
                }
            }
            response
        }
        Fault::Hang => return (ReplyKind::Fault(0), None),
    };
    (ReplyKind::Fault(status.as_u16()), Some(response))
}

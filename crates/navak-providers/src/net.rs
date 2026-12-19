//! Talking to a provider's API: a one-token connection check and the model list.
//!
//! Rules every request follows:
//!
//! - The key is a [`BoundKey`]; a request whose endpoint has another origin than the key is
//!   refused before anything is sent.
//! - Redirects are never followed, so a `3xx` cannot carry the key to another host.
//! - Every request has a total time limit, [`DEFAULT_TIMEOUT`] unless set otherwise, that
//!   covers connecting, the headers and the whole body.
//! - Response bodies are read only up to a limit and are never returned or put into an error;
//!   the result is a class ([`CheckOutcome`]) and the HTTP status code.
//! - Proxies: only the environment variables `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` (any
//!   case) are honored, and only for `https` to a host other than this computer. The proxy
//!   set in the Windows settings is not used. Plain `http` and loopback addresses always go
//!   direct, so the key never crosses a proxy in clear text.

mod review;
pub use review::{ResponsesReview, ReviewError};

mod transcription;
pub use transcription::TranscriptionError;

use std::collections::HashSet;
use std::fmt;
use std::time::{Duration, Instant};

use crate::Secret;
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderName, HeaderValue};
use reqwest::{Client, ClientBuilder, RequestBuilder, StatusCode, Url, redirect};
use serde::{Deserialize, Serialize};

use crate::address::{AddressError, ApiUrl, Origin};
use crate::key::{BoundKey, check_key};
use crate::{AuthHeader, Compat};
pub use navak_core::provider::{MAX_MODEL_ID, valid_model_id};

/// Total time limit of one request, from connecting to the end of the body.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Largest model list response accepted, in bytes.
pub const MAX_MODELS_BODY: usize = 1024 * 1024;

/// Most models kept from one model list; the rest is dropped and
/// [`RemoteModels::truncated`] is set.
pub const MAX_MODELS: usize = 2000;

/// Longest display name kept, in characters.
const MAX_DISPLAY_NAME: usize = 128;

/// How much of a response is read to classify it (error kind, or whether a `2xx` came from
/// the API at all).
const MAX_CLASSIFY_BODY: usize = 64 * 1024;

/// `anthropic-version` sent with Anthropic requests.
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// The smallest output the OpenAI Responses API accepts; it refuses fewer than 16 tokens.
const RESPONSES_MIN_OUTPUT_TOKENS: u32 = 16;

/// Result class of a connection check or of a failed request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    /// The API answered the request.
    Ok,
    /// No connection: refused, name not found, or no answer in time.
    Unreachable,
    /// The secure connection failed: certificate or handshake.
    Tls,
    /// The key was refused (`401` or `403`).
    BadKey,
    /// The account has no money left (`402`).
    InsufficientFunds,
    /// The API does not know the model.
    ModelNotFound,
    /// Too many requests (`429`).
    RateLimited,
    /// The API failed on its side (`5xx`).
    ServerError,
    /// Something answered `2xx`, but not with a response of the expected API: a web page,
    /// a captive portal, a wrong path.
    NotAnApi,
    /// Anything else, a redirect included.
    Other,
}

impl fmt::Display for CheckOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ok => "ok",
            Self::Unreachable => "unreachable",
            Self::Tls => "tls",
            Self::BadKey => "bad_key",
            Self::InsufficientFunds => "insufficient_funds",
            Self::ModelNotFound => "model_not_found",
            Self::RateLimited => "rate_limited",
            Self::ServerError => "server_error",
            Self::NotAnApi => "not_an_api",
            Self::Other => "other",
        })
    }
}

/// Result of [`NetClient::check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    /// What happened.
    pub outcome: CheckOutcome,
    /// HTTP status code, when the API answered at all.
    pub http_status: Option<u16>,
    /// The model the check asked for.
    pub model: String,
    /// Time from sending the request to the response headers, or to the failure.
    pub latency: Duration,
}

/// Why a check was not sent at all. Never carries the key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CheckError {
    /// The key belongs to another origin than the endpoint.
    #[error("the key belongs to another address")]
    KeyAddressMismatch,
    /// The model id is empty, too long or has characters outside `[A-Za-z0-9._:/@+-]`.
    #[error("invalid model id")]
    InvalidModel,
    /// The key cannot be sent in a header.
    #[error("the key cannot be sent")]
    KeyNotSendable,
    /// The request address could not be built.
    #[error("request address: {0}")]
    Address(#[from] AddressError),
}

/// One model from a provider's model list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteModel {
    /// Model id to send in requests; matches `[A-Za-z0-9._:/@+-]`, does not start with `-`.
    pub id: String,
    /// Human-readable name, when the API gives a clean one (Anthropic format).
    pub display_name: Option<String>,
}

/// A provider's model list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteModels {
    /// The models, in the API's order, without repeats and bad entries.
    pub models: Vec<RemoteModel>,
    /// The list had more than [`MAX_MODELS`] usable models; only the first are kept.
    pub truncated: bool,
}

/// The HTTP client could not be set up.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NetError {
    /// Building the client failed (TLS setup).
    #[error("could not set up the HTTP client")]
    Client,
}

/// Why the model list could not be read. Never carries the body, the URL or the key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ModelsError {
    /// The request failed or the API answered with an error status.
    #[error("the model list request failed: {outcome}")]
    Request {
        /// Class of the failure.
        outcome: CheckOutcome,
        /// HTTP status code, when the API answered.
        http_status: Option<u16>,
    },
    /// The response is larger than [`MAX_MODELS_BODY`].
    #[error("the model list is larger than {MAX_MODELS_BODY} bytes")]
    TooLarge,
    /// The response is not a model list in OpenAI or Anthropic format.
    #[error("the model list has an unknown format")]
    Malformed,
    /// The key belongs to another origin than the endpoint.
    #[error("the key belongs to another address")]
    KeyAddressMismatch,
    /// The key cannot be sent in a header.
    #[error("the key cannot be sent")]
    KeyNotSendable,
    /// The model list address could not be built.
    #[error("model list address: {0}")]
    Address(#[from] AddressError),
}

/// Where and how to reach a provider's API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    compat: Compat,
    base_url: ApiUrl,
    auth: AuthHeader,
    models_url: Option<ApiUrl>,
}

impl Endpoint {
    /// An endpoint with `Authorization: Bearer` and the default model list address.
    pub fn new(compat: Compat, base_url: ApiUrl) -> Self {
        Self {
            compat,
            base_url,
            auth: AuthHeader::Bearer,
            models_url: None,
        }
    }

    /// Sends the key in `auth`. OpenAI Responses always uses `Bearer`.
    #[must_use]
    pub fn with_auth(mut self, auth: AuthHeader) -> Self {
        self.auth = auth;
        self
    }

    /// Reads the model list from `url` instead of the default path.
    ///
    /// # Errors
    ///
    /// [`AddressError::OtherOrigin`] when `url` is not on the same origin as the API address:
    /// the key is sent there too.
    pub fn with_models_url(mut self, url: ApiUrl) -> Result<Self, AddressError> {
        if url.origin() != self.base_url.origin() {
            return Err(AddressError::OtherOrigin);
        }
        self.models_url = Some(url);
        Ok(self)
    }

    /// The wire API.
    pub fn compat(&self) -> Compat {
        self.compat
    }

    /// The API address.
    pub fn base_url(&self) -> &ApiUrl {
        &self.base_url
    }

    /// The origin the key must be bound to.
    pub fn origin(&self) -> &Origin {
        self.base_url.origin()
    }

    /// The header the key travels in.
    pub fn auth(&self) -> AuthHeader {
        match self.compat {
            Compat::Anthropic => self.auth,
            Compat::OpenAiResponses => AuthHeader::Bearer,
        }
    }

    fn check_url(&self) -> Result<Url, AddressError> {
        match self.compat {
            Compat::Anthropic => self.base_url.join("/v1/messages"),
            Compat::OpenAiResponses => self.base_url.join("/responses"),
        }
    }

    fn models_request_url(&self) -> Result<Url, AddressError> {
        match (&self.models_url, self.compat) {
            (Some(url), _) => url.url(),
            (None, Compat::Anthropic) => self.base_url.join("/v1/models"),
            (None, Compat::OpenAiResponses) => self.base_url.join("/models"),
        }
    }
}

/// HTTP client for provider APIs.
#[derive(Debug, Clone)]
pub struct NetClient {
    clients: Clients,
}

/// A pair of clients built alike, and the one rule for which of them a provider request
/// uses. Shared by [`NetClient`] and the relay, so both treat proxies the same way.
#[derive(Debug, Clone)]
pub(crate) struct Clients {
    /// No proxy: plain `http` and loopback addresses.
    direct: Client,
    /// Proxy from the environment allowed, `https` only.
    proxied: Client,
}

impl Clients {
    /// Both clients from `base`. The proxied one refuses anything but `https`, so the key
    /// never crosses a proxy in clear text even if a caller picked the wrong client.
    pub(crate) fn build(base: impl Fn() -> ClientBuilder) -> Result<Self, reqwest::Error> {
        Ok(Self {
            direct: base().no_proxy().build()?,
            proxied: base().https_only(true).build()?,
        })
    }

    /// The client for a request to `url`: through the environment's proxy only for `https`
    /// to a host other than this computer.
    pub(crate) fn for_url(&self, url: &ApiUrl) -> &Client {
        if url.is_https() && !url.is_loopback() {
            &self.proxied
        } else {
            &self.direct
        }
    }
}

impl NetClient {
    /// A client with [`DEFAULT_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// [`NetError::Client`] when the TLS setup fails.
    pub fn new() -> Result<Self, NetError> {
        Self::with_timeout(DEFAULT_TIMEOUT)
    }

    /// A client with another total time limit per request.
    ///
    /// # Errors
    ///
    /// [`NetError::Client`] when the TLS setup fails.
    pub fn with_timeout(timeout: Duration) -> Result<Self, NetError> {
        ensure_crypto_provider();
        let base = || {
            Client::builder()
                .redirect(redirect::Policy::none())
                .timeout(timeout)
                .connect_timeout(timeout)
                .referer(false)
                .user_agent(concat!("Navak/", env!("CARGO_PKG_VERSION")))
        };
        let clients = Clients::build(base).map_err(|_| NetError::Client)?;
        Ok(Self { clients })
    }

    fn client_for(&self, url: &ApiUrl) -> &Client {
        self.clients.for_url(url)
    }

    /// Sends one real request for the smallest possible answer (1 output token for
    /// Anthropic, the API's minimum of 16 for OpenAI Responses) and classifies the result.
    ///
    /// The response body is read only to classify it, and is then dropped.
    ///
    /// # Errors
    ///
    /// A [`CheckError`] when nothing was sent: the key belongs to another origin, the model
    /// id is not acceptable, or the key cannot be put in a header.
    pub async fn check(
        &self,
        endpoint: &Endpoint,
        key: &BoundKey,
        model: &str,
    ) -> Result<CheckReport, CheckError> {
        if key.origin() != endpoint.origin() {
            return Err(CheckError::KeyAddressMismatch);
        }
        if !valid_model_id(model) {
            return Err(CheckError::InvalidModel);
        }
        let url = endpoint.check_url()?;
        let body = match endpoint.compat() {
            Compat::Anthropic => serde_json::json!({
                "model": model,
                "max_tokens": 1,
                "messages": [{ "role": "user", "content": "Hi" }],
            }),
            Compat::OpenAiResponses => serde_json::json!({
                "model": model,
                "input": "Hi",
                "max_output_tokens": RESPONSES_MIN_OUTPUT_TOKENS,
                "store": false,
            }),
        };
        let body = serde_json::to_vec(&body).map_err(|_| CheckError::InvalidModel)?;
        let request = self
            .client_for(endpoint.base_url())
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        let request =
            authorize(request, endpoint, key.secret()).ok_or(CheckError::KeyNotSendable)?;

        let report = |outcome, http_status, latency| CheckReport {
            outcome,
            http_status,
            model: model.to_owned(),
            latency,
        };
        let started = Instant::now();
        let sent = request.send().await;
        let latency = started.elapsed();
        Ok(match sent {
            Err(error) => report(classify_error(&error), None, latency),
            Ok(response) => {
                let status = response.status();
                let body = read_truncated(response, MAX_CLASSIFY_BODY).await;
                let outcome = if status.is_success() {
                    if looks_like_api_answer(endpoint.compat(), &body) {
                        CheckOutcome::Ok
                    } else {
                        CheckOutcome::NotAnApi
                    }
                } else {
                    classify_status(status, &body)
                };
                report(outcome, Some(status.as_u16()), latency)
            }
        })
    }

    /// Reads the provider's model list, in OpenAI (`{"data":[{"id":…}]}`) or Anthropic
    /// (`{"data":[{"id":…,"display_name":…}]}`) format. Nothing is stored.
    ///
    /// Entries without a usable id are skipped, as are repeated ids; at most [`MAX_MODELS`]
    /// are kept. Only the first page is read.
    ///
    /// # Errors
    ///
    /// A [`ModelsError`] naming the class of the failure.
    pub async fn models(
        &self,
        endpoint: &Endpoint,
        key: &BoundKey,
    ) -> Result<RemoteModels, ModelsError> {
        if key.origin() != endpoint.origin() {
            return Err(ModelsError::KeyAddressMismatch);
        }
        let url = endpoint.models_request_url()?;
        let request = self.client_for(endpoint.base_url()).get(url);
        let request =
            authorize(request, endpoint, key.secret()).ok_or(ModelsError::KeyNotSendable)?;
        let mut response = request.send().await.map_err(|error| ModelsError::Request {
            outcome: classify_error(&error),
            http_status: None,
        })?;
        let status = response.status();
        if !status.is_success() {
            return Err(ModelsError::Request {
                outcome: classify_status(status, &[]),
                http_status: Some(status.as_u16()),
            });
        }
        let announced = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if announced.is_some_and(|len| len > MAX_MODELS_BODY as u64) {
            return Err(ModelsError::TooLarge);
        }
        let mut body = Vec::new();
        loop {
            let chunk = response
                .chunk()
                .await
                .map_err(|error| ModelsError::Request {
                    outcome: classify_error(&error),
                    http_status: Some(status.as_u16()),
                })?;
            let Some(chunk) = chunk else { break };
            if body.len().saturating_add(chunk.len()) > MAX_MODELS_BODY {
                return Err(ModelsError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        parse_models(&body)
    }
}

/// Adds the key header (and `anthropic-version`), or `None` when the key cannot be sent.
fn authorize(request: RequestBuilder, endpoint: &Endpoint, key: &Secret) -> Option<RequestBuilder> {
    let (name, value) = key_header(endpoint.auth(), key)?;
    let request = request.header(name, value);
    Some(match endpoint.compat() {
        Compat::Anthropic => request.header("anthropic-version", ANTHROPIC_VERSION),
        Compat::OpenAiResponses => request,
    })
}

/// The header that carries `key` the way `auth` says, marked sensitive, or `None` when the
/// key cannot be sent in a header. Shared by the requests here and by the relay, so both put
/// the key on the wire the same way.
pub(crate) fn key_header(auth: AuthHeader, key: &Secret) -> Option<(HeaderName, HeaderValue)> {
    let key = check_key(key).ok()?;
    let (name, prefix): (HeaderName, &str) = match auth {
        AuthHeader::Bearer => (AUTHORIZATION, "Bearer "),
        AuthHeader::XApiKey => (HeaderName::from_static("x-api-key"), ""),
    };
    // The text is assembled in a `Secret`, which wipes this buffer on drop. The copy that
    // `HeaderValue` makes (and any copies the HTTP stack makes while sending) is not wiped;
    // `set_sensitive` only keeps it out of `Debug` output and header compression.
    let mut bytes = Vec::with_capacity(prefix.len() + key.len());
    bytes.extend_from_slice(prefix.as_bytes());
    bytes.extend_from_slice(key.as_bytes());
    let text = Secret::new(bytes);
    let mut value = HeaderValue::from_bytes(text.expose()).ok()?;
    value.set_sensitive(true);
    Some((name, value))
}

/// Whether a `2xx` body is a response of the API the check called: an Anthropic message
/// (`"type":"message"` or a `content` array) or an OpenAI response (`"object":"response"`
/// or an `output` array).
fn looks_like_api_answer(compat: Compat, body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    match compat {
        Compat::Anthropic => {
            value.get("type").and_then(|v| v.as_str()) == Some("message")
                || value.get("content").is_some_and(|v| v.is_array())
        }
        Compat::OpenAiResponses => {
            value.get("object").and_then(|v| v.as_str()) == Some("response")
                || value.get("output").is_some_and(|v| v.is_array())
        }
    }
}

/// Class of a request that got no HTTP answer.
fn classify_error(error: &reqwest::Error) -> CheckOutcome {
    if tls_in_chain(error) {
        CheckOutcome::Tls
    } else if error.is_timeout() || error.is_connect() {
        CheckOutcome::Unreachable
    } else {
        CheckOutcome::Other
    }
}

pub(crate) fn tls_in_chain(error: &reqwest::Error) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = current {
        if is_tls(error) {
            return true;
        }
        current = error.source();
    }
    false
}

/// Whether `error` is a rustls error, directly or wrapped in (possibly nested) `io::Error`s.
/// `io::Error::source` skips the wrapped error itself, so the wrapping is walked by hand.
fn is_tls(mut error: &(dyn std::error::Error + 'static)) -> bool {
    loop {
        if error.downcast_ref::<rustls::Error>().is_some() {
            return true;
        }
        match error
            .downcast_ref::<std::io::Error>()
            .and_then(|io| io.get_ref())
        {
            Some(inner) => error = inner,
            None => return false,
        }
    }
}

/// Class of an HTTP answer. `body` is the start of an error body, used only to tell an
/// unknown model from other client errors.
fn classify_status(status: StatusCode, body: &[u8]) -> CheckOutcome {
    match status.as_u16() {
        200..=299 => CheckOutcome::Ok,
        401 | 403 => CheckOutcome::BadKey,
        402 => CheckOutcome::InsufficientFunds,
        429 => CheckOutcome::RateLimited,
        404 if error_mentions_model(body, false) => CheckOutcome::ModelNotFound,
        400 | 422 if error_mentions_model(body, true) => CheckOutcome::ModelNotFound,
        500..=599 => CheckOutcome::ServerError,
        _ => CheckOutcome::Other,
    }
}

/// Whether a JSON error body says the model is unknown. With `strict`, a message must also
/// say the model is missing or invalid, since a `400` can be about any field.
fn error_mentions_model(body: &[u8], strict: bool) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let error = value.get("error").unwrap_or(&value);
    let texts: Vec<String> = ["code", "type", "message", "detail"]
        .iter()
        .filter_map(|field| error.get(field).and_then(|v| v.as_str()))
        .chain(error.as_str())
        .chain(value.get("message").and_then(|v| v.as_str()))
        .map(str::to_ascii_lowercase)
        .collect();
    if texts.iter().any(|t| t == "model_not_found") {
        return true;
    }
    texts.iter().any(|text| {
        text.contains("model")
            && (!strict
                || [
                    "not",
                    "exist",
                    "invalid",
                    "unknown",
                    "unsupported",
                    "no such",
                ]
                .iter()
                .any(|word| text.contains(word)))
    })
}

/// Reads at most `limit` bytes of the body; a failure just ends the read.
async fn read_truncated(mut response: reqwest::Response, limit: usize) -> Vec<u8> {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let room = limit.saturating_sub(body.len());
        body.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
        if body.len() >= limit {
            break;
        }
    }
    body
}

/// The list's entries are read as loose JSON values, so one odd entry (no `id`, an `id`
/// that is not a string) is skipped instead of failing the whole list.
#[derive(Deserialize)]
struct ModelList {
    data: Vec<serde_json::Value>,
}

fn parse_models(body: &[u8]) -> Result<RemoteModels, ModelsError> {
    let list: ModelList = serde_json::from_slice(body).map_err(|_| ModelsError::Malformed)?;
    let mut seen: HashSet<&str> = HashSet::new();
    let mut models: Vec<RemoteModel> = Vec::new();
    let mut truncated = false;
    for entry in &list.data {
        let Some(id) = entry
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|id| valid_model_id(id))
        else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        if models.len() == MAX_MODELS {
            truncated = true;
            break;
        }
        let display_name = entry
            .get("display_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|name| valid_display_name(name))
            .map(str::to_owned);
        models.push(RemoteModel {
            id: id.to_owned(),
            display_name,
        });
    }
    Ok(RemoteModels { models, truncated })
}

/// A display name is shown as is: no control, bidi or invisible characters, at most
/// [`MAX_DISPLAY_NAME`] characters, not blank.
fn valid_display_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_DISPLAY_NAME
        && !name.chars().any(|c| c.is_control() || is_format_char(c))
}

/// Bidi controls, zero-width and other invisible formatting characters.
fn is_format_char(c: char) -> bool {
    matches!(
        u32::from(c),
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFFB
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

/// rustls needs a process-wide crypto provider; `ring` builds with the MSVC toolchain alone.
/// If something else already installed one, that one stays.
pub(crate) fn ensure_crypto_provider() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with the character `code` put where `%` stands. Hidden characters are built at
    /// run time so the source stays plain ASCII.
    fn with_char(text: &str, code: u32) -> String {
        text.replace('%', &char::from_u32(code).unwrap().to_string())
    }

    #[test]
    fn classify_status_should_map_codes_and_model_errors() {
        let model_404 =
            br#"{"type":"error","error":{"type":"not_found_error","message":"model: claude-x"}}"#;
        let openai_404 = br#"{"error":{"code":"model_not_found","message":"gone"}}"#;
        let deepseek_400 =
            br#"{"error":{"message":"Model Not Exist","type":"invalid_request_error"}}"#;
        let other_400 = br#"{"error":{"message":"max_tokens: too large"}}"#;
        let field_400 = br#"{"error":{"message":"model field is fine, temperature is wrong"}}"#;
        let rows: &[(u16, &[u8], CheckOutcome)] = &[
            (200, b"", CheckOutcome::Ok),
            (401, b"", CheckOutcome::BadKey),
            (402, b"", CheckOutcome::InsufficientFunds),
            (403, b"", CheckOutcome::BadKey),
            (429, b"", CheckOutcome::RateLimited),
            (404, model_404, CheckOutcome::ModelNotFound),
            (404, openai_404, CheckOutcome::ModelNotFound),
            (404, b"Not Found", CheckOutcome::Other),
            (
                404,
                br#"{"error":{"message":"Not Found"}}"#,
                CheckOutcome::Other,
            ),
            (400, deepseek_400, CheckOutcome::ModelNotFound),
            (400, openai_404, CheckOutcome::ModelNotFound),
            (400, other_400, CheckOutcome::Other),
            (400, field_400, CheckOutcome::Other),
            (422, deepseek_400, CheckOutcome::ModelNotFound),
            (500, b"", CheckOutcome::ServerError),
            (503, b"", CheckOutcome::ServerError),
            (529, b"", CheckOutcome::ServerError),
            (302, b"", CheckOutcome::Other),
            (418, b"", CheckOutcome::Other),
        ];
        for (code, body, expected) in rows {
            let status = StatusCode::from_u16(*code).unwrap();
            assert_eq!(classify_status(status, body), *expected, "{code}");
        }
    }

    #[test]
    fn looks_like_api_answer_should_accept_only_real_responses() {
        let anthropic = br#"{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"H"}]}"#;
        let responses = br#"{"id":"resp_1","object":"response","output":[]}"#;
        assert!(looks_like_api_answer(Compat::Anthropic, anthropic));
        assert!(looks_like_api_answer(Compat::OpenAiResponses, responses));
        assert!(!looks_like_api_answer(Compat::Anthropic, responses));
        assert!(!looks_like_api_answer(Compat::OpenAiResponses, anthropic));
        for bad in [&b"<html>Welcome</html>"[..], b"{}", b"[]", b"", b"ok"] {
            assert!(!looks_like_api_answer(Compat::Anthropic, bad));
            assert!(!looks_like_api_answer(Compat::OpenAiResponses, bad));
        }
    }

    fn ids(models: &RemoteModels) -> Vec<&str> {
        models.models.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn parse_models_should_read_both_formats_and_skip_bad_entries() {
        let openai = br#"{"object":"list","data":[
            {"id":"gpt-5","object":"model","created":1,"owned_by":"x"},
            {"id":"o4-mini","object":"model"},
            {"id":"gpt-5"},
            {"id":""},
            {"id":"bad\nid"},
            {"id":42},
            {"object":"model"},
            "not an object",
            {"id":"deepseek-ai/DeepSeek-V3.1:free"}
        ]}"#;
        let parsed = parse_models(openai).unwrap();
        assert_eq!(
            ids(&parsed),
            ["gpt-5", "o4-mini", "deepseek-ai/DeepSeek-V3.1:free"]
        );
        assert!(!parsed.truncated);

        let anthropic = br#"{"data":[
            {"type":"model","id":"claude-sonnet-4-5","display_name":"Claude Sonnet 4.5","created_at":"2025-09-29T00:00:00Z"},
            {"type":"model","id":"claude-haiku-4-5","display_name":null}
        ],"has_more":false,"first_id":"a","last_id":"b"}"#;
        assert_eq!(
            parse_models(anthropic).unwrap().models,
            [
                RemoteModel {
                    id: "claude-sonnet-4-5".into(),
                    display_name: Some("Claude Sonnet 4.5".into())
                },
                RemoteModel {
                    id: "claude-haiku-4-5".into(),
                    display_name: None
                },
            ]
        );
        for bad in [&b"[]"[..], b"{}", b"{\"data\":3}", b"not json", b""] {
            assert_eq!(parse_models(bad), Err(ModelsError::Malformed));
        }
    }

    #[test]
    fn parse_models_should_keep_good_entries_next_to_an_entry_without_id() {
        let parsed = parse_models(br#"{"data":[{"id":"gpt-5"},{"object":"model"}]}"#).unwrap();
        assert_eq!(ids(&parsed), ["gpt-5"]);
    }

    #[test]
    fn valid_model_id_should_allow_only_the_safe_alphabet() {
        for good in [
            "gpt-5",
            "claude-sonnet-4-5@20250929",
            "deepseek-ai/DeepSeek-V3.1:free",
            "qwen2.5+coder_x",
            &"m".repeat(MAX_MODEL_ID),
        ] {
            assert!(valid_model_id(good), "{good:?}");
        }
        let bad = [
            String::new(),
            "-rf".into(),
            "--model".into(),
            "gpt 5".into(),
            "gpt\"5".into(),
            "gpt'5".into(),
            with_char("gpt%5", 0x202E),
            with_char("gpt%5", 0x200B),
            with_char("gpt%5", 0x0430),
            "gpt;rm".into(),
            "gpt$(x)".into(),
            "m".repeat(MAX_MODEL_ID + 1),
        ];
        for id in &bad {
            assert!(!valid_model_id(id), "{id:?}");
        }
    }

    #[test]
    fn parse_models_should_drop_display_names_with_hidden_characters() {
        let names = [
            ("a", "Safe \"quoted\" name".to_owned()),
            ("b", with_char("evil%txt.exe", 0x202E)),
            ("c", with_char("zero%width", 0x200B)),
            ("d", with_char("bom%", 0xFEFF)),
            ("e", with_char("tag%", 0xE0041)),
            ("f", with_char("isolate%x", 0x2066)),
            ("g", "   ".to_owned()),
            ("h", "line\nbreak".to_owned()),
            ("i", with_char("Model % 1", 0x0436)),
        ];
        let data: Vec<serde_json::Value> = names
            .iter()
            .map(|(id, name)| serde_json::json!({ "id": id, "display_name": name }))
            .collect();
        let body = serde_json::to_vec(&serde_json::json!({ "data": data })).unwrap();

        let parsed = parse_models(&body).unwrap();
        let kept: Vec<Option<&str>> = parsed
            .models
            .iter()
            .map(|m| m.display_name.as_deref())
            .collect();

        let cyrillic = with_char("Model % 1", 0x0436);
        assert_eq!(
            kept,
            [
                Some("Safe \"quoted\" name"),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(cyrillic.as_str())
            ]
        );
    }

    #[test]
    fn parse_models_should_cap_a_huge_list_quickly() {
        // Three-letter ids keep 74 000 unique entries under the 1 MiB body limit.
        const LETTERS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let short_id = |i: usize| -> String {
            [i / 3844, (i / 62) % 62, i % 62]
                .iter()
                .map(|&d| char::from(LETTERS[d]))
                .collect()
        };
        let mut body = String::from(r#"{"data":["#);
        for i in 0..74_000 {
            body.push_str(&format!(r#"{{"id":"{}"}},"#, short_id(i)));
        }
        body.push_str(r#"{"id":"last"}]}"#);
        assert!(body.len() < MAX_MODELS_BODY, "{}", body.len());

        let started = Instant::now();
        let parsed = parse_models(body.as_bytes()).unwrap();
        let took = started.elapsed();

        assert_eq!(parsed.models.len(), MAX_MODELS);
        assert!(parsed.truncated);
        assert_eq!(parsed.models[0].id, "000");
        // Generous for a debug build; the quadratic version took several seconds.
        assert!(took < Duration::from_secs(2), "took {took:?}");

        // Many repeats of a few ids: still linear, nothing truncated.
        let mut repeats = String::from(r#"{"data":["#);
        for i in 0..75_000 {
            repeats.push_str(&format!(r#"{{"id":"m{}"}},"#, i % 10));
        }
        repeats.push_str(r#"{"id":"last"}]}"#);
        let started = Instant::now();
        let parsed = parse_models(repeats.as_bytes()).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(parsed.models.len(), 11);
        assert!(!parsed.truncated);
    }
}

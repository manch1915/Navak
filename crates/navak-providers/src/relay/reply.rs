//! Answers the relay gives itself, without asking the provider.
//!
//! Errors use the error shape of the lease's wire API (Anthropic's when the lease is not
//! known yet), so the CLI shows a readable message. They never name the lease, the session
//! or the provider, and no answer carries a CORS header.

use bytes::Bytes;
use http::header::{CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use http::{Response, StatusCode};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Empty, Full};

use crate::Compat;

/// Error type of every body the relay sends.
pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Every response body of the relay.
pub(crate) type RelayBody = UnsyncBoxBody<Bytes, BoxError>;

/// An empty answer.
pub(crate) fn empty(status: StatusCode) -> Response<RelayBody> {
    let mut response = Response::new(
        Empty::<Bytes>::new()
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = status;
    response
}

/// An error answer for `status`, in the error shape of `compat`.
pub(crate) fn error(compat: Option<Compat>, status: StatusCode) -> Response<RelayBody> {
    let (kind, message) = describe(status);
    let body = match compat {
        Some(Compat::OpenAiResponses) => serde_json::json!({
            "error": { "message": message, "type": kind, "param": null, "code": null }
        }),
        Some(Compat::Anthropic) | None => serde_json::json!({
            "type": "error",
            "error": { "type": kind, "message": message }
        }),
    };
    let mut response = Response::new(
        Full::new(Bytes::from(body.to_string()))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    match status {
        // The limit is per lease and frees up as soon as a request ends.
        StatusCode::TOO_MANY_REQUESTS => {
            headers.insert(RETRY_AFTER, HeaderValue::from_static("1"));
        }
        StatusCode::BAD_GATEWAY | StatusCode::GATEWAY_TIMEOUT => {
            headers.insert("x-should-retry", HeaderValue::from_static("true"));
        }
        _ => {}
    }
    response
}

/// Error type and message per status.
fn describe(status: StatusCode) -> (&'static str, &'static str) {
    match status {
        StatusCode::BAD_REQUEST => (
            "invalid_request_error",
            "the local relay accepts no query other than beta=true",
        ),
        StatusCode::UNAUTHORIZED => (
            "authentication_error",
            "the local relay did not accept the session token",
        ),
        StatusCode::NOT_FOUND => (
            "not_found_error",
            "the local relay does not serve this method and path",
        ),
        StatusCode::PAYLOAD_TOO_LARGE => (
            "request_too_large",
            "the request body is larger than the local relay accepts",
        ),
        StatusCode::MISDIRECTED_REQUEST => (
            "invalid_request_error",
            "the Host header does not name the local relay",
        ),
        StatusCode::TOO_MANY_REQUESTS => (
            "rate_limit_error",
            "too many requests at once for this session",
        ),
        StatusCode::BAD_GATEWAY => ("api_error", "the provider could not be reached"),
        StatusCode::GATEWAY_TIMEOUT => ("timeout_error", "the provider did not answer in time"),
        _ => ("api_error", "the local relay could not handle the request"),
    }
}

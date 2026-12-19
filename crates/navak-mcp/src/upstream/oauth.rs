//! An SDK HTTP client for one explicitly authorized resource. The SDK still owns
//! the JSON-RPC session, SSE parsing, reconnects and response limits.

use std::collections::HashMap;
use std::sync::Arc;

use http::header::{AUTHORIZATION, HeaderName, HeaderValue};
use navak_core::mcp::{ServerSpec, Transport};
use reqwest::{Client, Method, Request, Url};
use rmcp::RoleClient;
use rmcp::model::{ClientJsonRpcMessage, ServerJsonRpcMessage};
use rmcp::transport::common::client_side_sse::BoxedSseResponse;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse,
    StreamableHttpResponseLimits,
};
use rmcp::transport::{StreamableHttpClientTransport, Transport as SdkTransport};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::oauth::token::{AccessToken, RegisteredClient};
use crate::{Error, Result};

type Headers = HashMap<HeaderName, HeaderValue>;
type HttpResult<T> = std::result::Result<T, StreamableHttpError<reqwest::Error>>;

pub(crate) fn unavailable(spec: &ServerSpec) -> Error {
    Error::Connect {
        server: spec.name.clone(),
        message: "OAuth authorization is required for this connector".into(),
    }
}

pub(crate) fn revision(manual: Option<String>, grant: Option<Uuid>) -> Option<String> {
    let manual = manual?;
    Some(match grant {
        Some(id) => format!("{manual}/oauth:{id}"),
        None => manual,
    })
}

struct Grant {
    spec: ServerSpec,
    registered: RegisteredClient,
    access: AccessToken,
    revision: Uuid,
    revoked: CancellationToken,
    mask: navak_redact::ScopedKnown,
}

/// Clones are confined to this slot and share its revocation signal. No credentials
/// are stored in the SDK configuration, client default headers, URL or session ID.
#[derive(Clone)]
pub(crate) struct OAuthHttp {
    http: Client,
    grant: Arc<Grant>,
}

impl OAuthHttp {
    pub(crate) fn from_builder(
        spec: &ServerSpec,
        registered: RegisteredClient,
        access: AccessToken,
        builder: reqwest::ClientBuilder,
        redactor: &crate::redact::LogRedactor,
    ) -> Result<Self> {
        crate::tls::ensure_provider();
        if !spec.oauth {
            return Err(unavailable(spec));
        }
        let Transport::Http {
            url,
            headers,
            secret_headers,
        } = &spec.transport
        else {
            return Err(unavailable(spec));
        };
        if headers
            .keys()
            .chain(secret_headers)
            .any(|name| name.eq_ignore_ascii_case("authorization"))
        {
            return Err(unavailable(spec));
        }
        let url = Url::parse(url).map_err(|_| unavailable(spec))?;
        access
            .authorize(&registered, spec, Request::new(Method::GET, url))
            .map_err(|_| unavailable(spec))?;
        let http = builder
            .https_only(true)
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                attempt.error("OAuth connector redirect refused")
            }))
            .build()
            .map_err(|_| unavailable(spec))?;
        let mask = access.mask(redactor).ok_or_else(|| Error::Connect {
            server: spec.name.clone(),
            message: "the OAuth credential cannot be safely masked".into(),
        })?;
        Ok(Self {
            http,
            grant: Arc::new(Grant {
                spec: spec.clone(),
                registered,
                access,
                mask,
                revision: Uuid::new_v4(),
                revoked: CancellationToken::new(),
            }),
        })
    }

    pub(crate) fn revoke(&self) {
        self.grant.revoked.cancel();
    }

    pub(crate) fn matches(&self, spec: &ServerSpec) -> bool {
        self.grant.spec == *spec
            && !self.grant.revoked.is_cancelled()
            && self.grant.access.is_current()
    }

    pub(crate) fn transport(
        self,
        config: StreamableHttpClientTransportConfig,
    ) -> impl SdkTransport<RoleClient> {
        let grant = Arc::clone(&self.grant);
        CheckedReplies {
            inner: StreamableHttpClientTransport::with_client(self, config),
            grant,
        }
    }

    pub(crate) fn revision(&self) -> Uuid {
        self.grant.revision
    }

    /// Validate the actual method/URI and the headers supplied by rmcp on each attempt,
    /// including resumed SSE and session deletion. Forward the sensitive header to that
    /// same SDK request only. The underlying Client has no public handle or default bearer.
    fn headers(
        &self,
        method: Method,
        uri: &str,
        auth: Option<String>,
        mut headers: Headers,
    ) -> HttpResult<Headers> {
        let denied = || {
            StreamableHttpError::UnexpectedServerResponse("OAuth connector binding mismatch".into())
        };
        if auth.is_some() || self.grant.revoked.is_cancelled() {
            return Err(denied());
        }
        let url = Url::parse(uri).map_err(|_| denied())?;
        let mut request = Request::new(method, url);
        for (name, value) in &headers {
            request.headers_mut().insert(name, value.clone());
        }
        let mut request = self
            .grant
            .access
            .authorize(&self.grant.registered, &self.grant.spec, request)
            .map_err(|_| denied())?;
        headers.insert(
            AUTHORIZATION,
            request
                .headers_mut()
                .remove(AUTHORIZATION)
                .ok_or_else(denied)?,
        );
        Ok(headers)
    }
}

/// A reply may outlive its connector in a provider transcript, a catalog or an Outbox
/// result. Withhold an echo before rmcp delivers it. This covers notifications and
/// streamed replies as well as ordinary responses on this exact connection.
struct CheckedReplies<T> {
    inner: T,
    grant: Arc<Grant>,
}

impl<T: SdkTransport<RoleClient>> SdkTransport<RoleClient> for CheckedReplies<T> {
    type Error = T::Error;

    fn send(
        &mut self,
        item: ClientJsonRpcMessage,
    ) -> impl Future<Output = std::result::Result<(), Self::Error>> + Send + 'static {
        self.inner.send(item)
    }

    async fn receive(&mut self) -> Option<ServerJsonRpcMessage> {
        let message = self.inner.receive().await?;
        let encoded = crate::Secret::from(serde_json::to_string(&message).ok()?);
        if self.grant.mask.matches(encoded.expose_str()?) {
            return None;
        }
        Some(message)
    }

    fn close(&mut self) -> impl Future<Output = std::result::Result<(), Self::Error>> + Send {
        self.inner.close()
    }
}

impl StreamableHttpClient for OAuthHttp {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session: Option<Arc<str>>,
        auth: Option<String>,
        headers: Headers,
    ) -> HttpResult<StreamableHttpPostResponse> {
        self.post_message_with_response_limits(
            uri,
            message,
            session,
            auth,
            headers,
            StreamableHttpResponseLimits::default(),
        )
        .await
    }
    async fn post_message_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session: Option<Arc<str>>,
        auth: Option<String>,
        headers: Headers,
        max_sse_event_size: usize,
    ) -> HttpResult<StreamableHttpPostResponse> {
        let headers = self.headers(Method::POST, &uri, auth, headers)?;
        self.http
            .post_message_with_max_sse_event_size(
                uri,
                message,
                session,
                None,
                headers,
                max_sse_event_size,
            )
            .await
    }
    async fn post_message_with_response_limits(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session: Option<Arc<str>>,
        auth: Option<String>,
        headers: Headers,
        limits: StreamableHttpResponseLimits,
    ) -> HttpResult<StreamableHttpPostResponse> {
        let headers = self.headers(Method::POST, &uri, auth, headers)?;
        self.http
            .post_message_with_response_limits(uri, message, session, None, headers, limits)
            .await
    }
    async fn get_stream(
        &self,
        uri: Arc<str>,
        session: Option<Arc<str>>,
        event: Option<String>,
        auth: Option<String>,
        headers: Headers,
    ) -> HttpResult<BoxedSseResponse> {
        self.get_stream_with_max_sse_event_size(
            uri,
            session,
            event,
            auth,
            headers,
            StreamableHttpResponseLimits::default().max_sse_event_size,
        )
        .await
    }
    async fn get_stream_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        session: Option<Arc<str>>,
        event: Option<String>,
        auth: Option<String>,
        headers: Headers,
        limit: usize,
    ) -> HttpResult<BoxedSseResponse> {
        let headers = self.headers(Method::GET, &uri, auth, headers)?;
        self.http
            .get_stream_with_max_sse_event_size(uri, session, event, None, headers, limit)
            .await
    }
    async fn delete_session(
        &self,
        uri: Arc<str>,
        session: Arc<str>,
        auth: Option<String>,
        headers: Headers,
    ) -> HttpResult<()> {
        let headers = self.headers(Method::DELETE, &uri, auth, headers)?;
        self.http.delete_session(uri, session, None, headers).await
    }
}

#[cfg(test)]
mod tests;

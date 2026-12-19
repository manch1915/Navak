//! One in-memory authorization-code transaction for the owner's selected connector.

use std::net::{IpAddr, SocketAddr};
#[cfg(not(windows))]
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use http::{Method, Request, header::HOST};
use navak_core::mcp::{ServerName, ServerSpec};
use navak_win::Secret;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use url::{Url, form_urlencoded};

use super::{ConnectorMetadata, https_url, token::RegisteredClient};

const TTL: Duration = Duration::from_secs(600);
const MAX_QUERY: usize = 8192;

/// Errors have fixed messages; callback URLs, issuer-supplied errors and codes are private.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuthorizationError {
    /// The bound local listener is unsuitable for a native OAuth redirect.
    #[error("a bound loopback callback is required")]
    Listener,
    /// The authorization endpoint does not match the approved origin or conflicts with this request.
    #[error("invalid authorization endpoint")]
    Endpoint,
    /// No usable registered client identifier was supplied.
    #[error("invalid OAuth client identifier")]
    Client,
    /// The operating system could not provide secure randomness.
    #[error("secure randomness unavailable")]
    Entropy,
    /// The response did not arrive at the expected address or was malformed.
    #[error("invalid OAuth callback")]
    Callback,
    /// The response did not belong to this transaction.
    #[error("OAuth callback state mismatch")]
    State,
    /// The response identifies another authorization server.
    #[error("OAuth callback issuer mismatch")]
    Issuer,
    /// The authorization server declined this request.
    #[error("OAuth authorization declined")]
    Denied,
    /// This transaction expired, was cancelled or already completed.
    #[error("OAuth authorization is no longer pending")]
    Closed,
}

/// The target to which one registration and the resulting code are bound.
pub struct ExchangeTarget {
    /// Configured connector selected before the user authorized this transaction.
    pub(super) server: ServerName,
    pub(super) authorization_endpoint: Url,
    /// Exact protected resource identifier for the token request.
    pub resource: String,
    /// Exact authorization server identifier.
    pub issuer: String,
    /// Token endpoint from the same discovery result; its origin must be approved before exchange.
    pub token_endpoint: Url,
    /// Registered client identifier used in the authorization request.
    pub client_id: String,
    /// The identical redirect URI required in the token request.
    pub redirect_uri: Url,
}

/// A valid callback produces a single non-cloneable grant. No token request is made here.
pub struct CodeGrant {
    /// Authorization code from this callback.
    pub(super) code: Secret,
    /// Original PKCE verifier for this code.
    pub(super) verifier: Secret,
    /// Registration and endpoint binding from the authorization request.
    pub(super) target: ExchangeTarget,
}

struct Waiting {
    require_issuer: bool,
    state: Secret,
    verifier: Secret,
    target: ExchangeTarget,
}

/// A single attempt, held by its initiating owner session and dropped with that session.
pub struct PendingAuthorization {
    waiting: Option<Waiting>,
    deadline: Instant,
}

/// The initiating session holds this ephemeral loopback listener through the callback.
pub struct CallbackListener(TcpListener);

impl CallbackListener {
    /// Reserve an OS-assigned port before registration; use IPv6 if IPv4 is unavailable.
    pub async fn bind() -> Result<Self, AuthorizationError> {
        #[cfg(windows)]
        let listener = navak_win::socket::bind_exclusive_loopback();
        #[cfg(not(windows))]
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await {
            Ok(listener) => Ok(listener),
            Err(_) => TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await,
        };
        listener.map(Self).map_err(|_| AuthorizationError::Listener)
    }

    /// Bind the IPv4 loopback redirect for a registered Slack application.
    pub async fn bind_ipv4() -> Result<Self, AuthorizationError> {
        Self::bind_for(std::net::Ipv4Addr::LOCALHOST.into()).await
    }

    pub(super) async fn bind_for(ip: IpAddr) -> Result<Self, AuthorizationError> {
        #[cfg(windows)]
        let listener = navak_win::socket::bind_exclusive_loopback_for(ip);
        #[cfg(not(windows))]
        let listener = TcpListener::bind((ip, 0)).await;
        listener.map(Self).map_err(|_| AuthorizationError::Listener)
    }

    /// The listener on which the owner receives the callback.
    pub fn socket(&self) -> &TcpListener {
        &self.0
    }

    /// The redirect used at registration and authorization. Its path distinguishes
    /// authorization servers that omit the RFC 9207 response parameter.
    pub fn redirect_uri(&self, metadata: &ConnectorMetadata) -> Result<Url, AuthorizationError> {
        let address = self
            .0
            .local_addr()
            .map_err(|_| AuthorizationError::Listener)?;
        make_redirect(&metadata.issuer, address)
    }
}

pub(super) fn make_redirect(issuer: &str, address: SocketAddr) -> Result<Url, AuthorizationError> {
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(AuthorizationError::Listener);
    }
    let issuer_path = URL_SAFE_NO_PAD.encode(Sha256::digest(issuer.as_bytes()));
    Url::parse(&format!("http://{address}/oauth/callback/{issuer_path}"))
        .map_err(|_| AuthorizationError::Listener)
}

impl PendingAuthorization {
    /// Prepare the URL for the owner's external browser. Supply the independently trusted
    /// authorization origin for this connector, and the same bound listener used at registration.
    /// The returned URL contains state and deliberately has secret-redacted formatting.
    pub fn begin(
        metadata: &ConnectorMetadata,
        trusted_authorization_origin: &Url,
        selected: &ServerSpec,
        client: &RegisteredClient,
        listener: &CallbackListener,
    ) -> Result<(Secret, Self), AuthorizationError> {
        if !client.matches_selection(selected) {
            return Err(AuthorizationError::Client);
        }
        Self::prepare(
            metadata,
            trusted_authorization_origin,
            client,
            listener.redirect_uri(metadata)?,
            Instant::now(),
        )
    }

    fn prepare(
        metadata: &ConnectorMetadata,
        trusted_authorization_origin: &Url,
        client: &RegisteredClient,
        redirect_uri: Url,
        now: Instant,
    ) -> Result<(Secret, Self), AuthorizationError> {
        if !client.matches_metadata(metadata) || !client.accepts_redirect(&redirect_uri) {
            return Err(AuthorizationError::Client);
        }
        let mut endpoint = https_url(metadata.authorization_endpoint.as_str())
            .map_err(|_| AuthorizationError::Endpoint)?;
        if endpoint.origin() != trusted_authorization_origin.origin()
            || endpoint.query_pairs().any(|(name, _)| {
                matches!(
                    name.as_ref(),
                    "response_type"
                        | "response_mode"
                        | "client_id"
                        | "redirect_uri"
                        | "resource"
                        | "scope"
                        | "state"
                        | "code_challenge"
                        | "code_challenge_method"
                        | "request"
                        | "request_uri"
                )
            })
        {
            return Err(AuthorizationError::Endpoint);
        }
        let state = random_secret()?;
        let verifier = random_secret()?;
        endpoint
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client.client_id())
            .append_pair("resource", &metadata.resource)
            .append_pair("redirect_uri", redirect_uri.as_str())
            .append_pair(
                "state",
                state.expose_str().ok_or(AuthorizationError::Entropy)?,
            )
            .append_pair("code_challenge", &challenge(&verifier))
            .append_pair("code_challenge_method", "S256");
        if client.slack() {
            endpoint
                .query_pairs_mut()
                .append_pair("scope", super::slack::SCOPE);
        }
        let target = ExchangeTarget {
            resource: metadata.resource.clone(),
            issuer: metadata.issuer.clone(),
            token_endpoint: metadata.token_endpoint.clone(),
            client_id: client.client_id().to_owned(),
            server: client.server().clone(),
            authorization_endpoint: metadata.authorization_endpoint.clone(),
            redirect_uri,
        };
        Ok((
            Secret::from(String::from(endpoint)),
            Self {
                waiting: Some(Waiting {
                    require_issuer: metadata.authorization_response_iss_parameter_supported,
                    state,
                    verifier,
                    target,
                }),
                deadline: now + TTL,
            },
        ))
    }

    /// Deadline for the owner's task to close its listener and discard the transaction.
    pub fn expires_at(&self) -> Instant {
        self.deadline
    }

    /// Cancel this attempt immediately, wiping its verifier and state.
    pub fn cancel(&mut self) {
        self.waiting = None;
    }

    /// Validate the incoming HTTP request on the bound listener before releasing its code.
    pub fn callback<B>(&mut self, request: &Request<B>) -> Result<CodeGrant, AuthorizationError> {
        self.callback_at(request, Instant::now())
    }

    fn callback_at<B>(
        &mut self,
        request: &Request<B>,
        now: Instant,
    ) -> Result<CodeGrant, AuthorizationError> {
        if now >= self.deadline {
            self.cancel();
        }
        let waiting = self.waiting.as_ref().ok_or(AuthorizationError::Closed)?;
        let redirect = &waiting.target.redirect_uri;
        let mut hosts = request.headers().get_all(HOST).iter();
        let target = request.uri();
        if request.method() != Method::GET
            || target.scheme().is_some()
            || target.authority().is_some()
            || hosts.next().map(|host| host.as_bytes()) != Some(redirect.authority().as_bytes())
            || hosts.next().is_some()
            || target.path() != redirect.path()
        {
            return Err(AuthorizationError::Callback);
        }
        let query = target
            .query()
            .filter(|q| q.len() <= MAX_QUERY)
            .ok_or(AuthorizationError::Callback)?;
        let mut state = None;
        let mut code = None;
        let mut error = None;
        let mut issuer = None;
        for (key, value) in form_urlencoded::parse(query.as_bytes()) {
            let slot = match key.as_ref() {
                "state" => &mut state,
                "code" => &mut code,
                "error" => &mut error,
                "iss" => &mut issuer,
                _ => continue,
            };
            if value.is_empty() || slot.replace(value).is_some() {
                return Err(AuthorizationError::Callback);
            }
        }
        let state = state.ok_or(AuthorizationError::State)?;
        if !bool::from(waiting.state.expose().ct_eq(state.as_bytes())) {
            return Err(AuthorizationError::State);
        }
        if issuer.as_deref().map_or(waiting.require_issuer, |issuer| {
            issuer != waiting.target.issuer
        }) {
            self.cancel();
            return Err(AuthorizationError::Issuer);
        }
        match (code, error) {
            (Some(code), None) if code.bytes().all(|b| (0x20..=0x7e).contains(&b)) => {
                let waiting = self.waiting.take().ok_or(AuthorizationError::Closed)?;
                Ok(CodeGrant {
                    code: Secret::from(code.into_owned()),
                    verifier: waiting.verifier,
                    target: waiting.target,
                })
            }
            (None, Some(_)) => {
                self.cancel();
                Err(AuthorizationError::Denied)
            }
            _ => Err(AuthorizationError::Callback),
        }
    }
}

fn random_secret() -> Result<Secret, AuthorizationError> {
    let mut bytes = vec![0; 32];
    let result = getrandom::fill(&mut bytes);
    let bytes = Secret::from(bytes);
    result.map_err(|_| AuthorizationError::Entropy)?;
    Ok(Secret::from(URL_SAFE_NO_PAD.encode(bytes.expose())))
}

pub(super) fn valid_client_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 4096 && id.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

fn challenge(verifier: &Secret) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.expose()))
}

#[cfg(test)]
mod tests;

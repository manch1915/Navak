//! Native public-client registration, code exchange, and refresh for a selected connector.
//! The engine owns the vault. This module does not send MCP requests.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use http::header::{AUTHORIZATION, HOST, HeaderValue};
use navak_core::mcp::{ServerName, ServerSpec, Transport};
use navak_win::Secret;
use reqwest::{Client, Request, Response, Url};
use sha2::{Digest as _, Sha256};

use super::authorization::{CallbackListener, CodeGrant, valid_client_id};
use super::{ConnectorMetadata, https_url};

mod registration;
mod slack;
mod vault;
mod wire;

pub use registration::PendingRegistration;
pub use slack::{SlackApplication, SlackLogin};
use vault::{Key, Vault};

/// Errors omit HTTP bodies, URLs, codes and tokens.
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    /// The selected connector, grant or catalog endpoint does not match.
    #[error("OAuth connector or endpoint binding mismatch")]
    Binding,
    /// The public client was not registered with the requested metadata.
    #[error("invalid native OAuth client registration")]
    Registration,
    /// A public registration was issued and awaits local publication.
    #[error("OAuth registration awaits local storage")]
    RegistrationPending(Box<PendingRegistration>),
    /// The client could not establish a connection or build the request. Nothing was sent.
    #[error("OAuth POST was not sent")]
    NotSent,
    /// Transport or body read failed. A consumed code or claimed refresh is not retried.
    #[error("OAuth POST failed")]
    Transport,
    /// Unexpected status, including redirects.
    #[error("OAuth endpoint returned HTTP {0}")]
    Status(u16),
    /// Invalid content type, response size, or token fields.
    #[error("invalid OAuth response")]
    Response,
    /// An active refresh credential is unavailable.
    #[error("OAuth connection requires authorization")]
    Authorize,
    /// A local credential could not be read or claimed.
    #[error("OAuth credential store unavailable")]
    Storage,
    /// Another engine is updating OAuth credentials for this Windows user.
    #[error("OAuth credential store is busy")]
    Busy,
    /// Tokens were issued, but the local commit failed. Retry storage only with this handle.
    #[error("OAuth tokens await local storage")]
    SavePending(Box<PendingSave>),
    /// A proven-unsent refresh can be returned to the vault when local storage recovers.
    #[error("unsent OAuth refresh awaits local storage")]
    RestorePending(Box<PendingRestore>),
}

#[derive(Clone)]
struct Binding {
    transport: String,
    server: ServerName,
    audience: String,
    issuer: String,
    endpoint: Url,
    authorization: Url,
}

impl Binding {
    fn new(
        selected: &ServerSpec,
        metadata: &ConnectorMetadata,
        approved_token: &Url,
    ) -> Result<Self, TokenError> {
        let Transport::Http { url, .. } = &selected.transport else {
            return Err(TokenError::Binding);
        };
        if !selected.enabled || url != &metadata.resource {
            return Err(TokenError::Binding);
        }
        Ok(Self {
            transport: url.clone(),
            server: selected.name.clone(),
            audience: metadata.resource.clone(),
            issuer: metadata.issuer.clone(),
            authorization: metadata.authorization_endpoint.clone(),
            endpoint: approved_endpoint(&metadata.token_endpoint, approved_token)?,
        })
    }
}

fn fingerprint(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

fn approved_endpoint(advertised: &Url, approved: &Url) -> Result<Url, TokenError> {
    if advertised != approved
        || advertised.query_pairs().any(|(name, _)| {
            matches!(
                name.as_ref(),
                "client_id"
                    | "grant_type"
                    | "code"
                    | "code_verifier"
                    | "redirect_uri"
                    | "resource"
                    | "refresh_token"
                    | "grant_types"
                    | "response_types"
                    | "redirect_uris"
                    | "client_name"
                    | "application_type"
                    | "token_endpoint_auth_method"
            )
        })
    {
        return Err(TokenError::Binding);
    }
    https_url(advertised.as_str()).map_err(|_| TokenError::Binding)
}

/// Registration bound to a connector, issuer, resource and independently approved token endpoint.
#[derive(Clone)]
pub struct RegisteredClient {
    binding: Binding,
    id: String,
    loopback: Option<IpAddr>,
    registration_revision: Option<String>,
}

impl RegisteredClient {
    /// Use a client identifier previously provisioned for the selected native public client.
    pub fn provisioned(
        selected: &ServerSpec,
        metadata: &ConnectorMetadata,
        approved_token: &Url,
        id: &str,
    ) -> Result<Self, TokenError> {
        if !valid_client_id(id) {
            return Err(TokenError::Registration);
        }
        Ok(Self {
            binding: Binding::new(selected, metadata, approved_token)?,
            id: id.to_owned(),
            loopback: None,
            registration_revision: None,
        })
    }

    pub(super) fn server(&self) -> &ServerName {
        &self.binding.server
    }

    pub(super) fn matches_selection(&self, selected: &ServerSpec) -> bool {
        selected.enabled
            && selected.name == self.binding.server
            && matches!(&selected.transport, Transport::Http { url, .. } if url == &self.binding.transport)
    }

    pub(super) fn matches_metadata(&self, metadata: &ConnectorMetadata) -> bool {
        self.binding.issuer == metadata.issuer
            && self.binding.audience == metadata.resource
            && self.binding.endpoint == metadata.token_endpoint
            && self.binding.authorization == metadata.authorization_endpoint
    }

    pub(super) fn accepts_redirect(&self, redirect: &Url) -> bool {
        let ip = match redirect.host() {
            Some(url::Host::Ipv4(ip)) if ip == std::net::Ipv4Addr::LOCALHOST => IpAddr::V4(ip),
            Some(url::Host::Ipv6(ip)) if ip == std::net::Ipv6Addr::LOCALHOST => IpAddr::V6(ip),
            _ => return false,
        };
        let Some(port) = redirect.port_or_known_default() else {
            return false;
        };
        self.loopback.is_none_or(|registered| registered == ip)
            && super::authorization::make_redirect(&self.binding.issuer, SocketAddr::new(ip, port))
                .as_ref()
                .ok()
                == Some(redirect)
    }

    /// Public client identifier used with PendingAuthorization::begin.
    pub fn client_id(&self) -> &str {
        &self.id
    }
}

/// Durability of the refresh credential accompanying this access token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshStatus {
    /// A refresh credential is retained in the vault after a successful commit.
    Stored,
    /// The authorization server issued only an access token.
    Absent,
    /// The provider's refresh token exceeded the vault record limit. Reauthorize after expiry.
    TooLarge,
}

/// A short-lived bearer in engine memory, usable only with its matching connector.
pub struct AccessToken {
    key: Key,
    transport: String,
    token: Secret,
    expires_at: Option<Instant>,
    refresh_status: RefreshStatus,
}

impl AccessToken {
    pub(crate) fn is_current(&self) -> bool {
        self.expires_at.is_none_or(|end| Instant::now() < end)
    }

    pub(crate) fn mask(
        &self,
        redactor: &crate::redact::LogRedactor,
    ) -> Option<navak_redact::ScopedKnown> {
        redactor.scope(&self.token)
    }

    #[cfg(test)]
    pub(crate) fn upstream_fixture(
        client: &RegisteredClient,
        access: &str,
        expires_at: Option<Instant>,
    ) -> Self {
        Self {
            key: Key::new(client),
            transport: client.binding.transport.clone(),
            token: Secret::from(access.to_owned()),
            expires_at,
            refresh_status: RefreshStatus::Absent,
        }
    }

    /// Determine whether this session will require interactive authorization after expiry.
    pub fn refresh_status(&self) -> RefreshStatus {
        self.refresh_status
    }

    /// Add a sensitive header to a matching request. The transport must send the returned
    /// request unchanged, with redirects disabled. This method does not dispatch it.
    pub(crate) fn authorize(
        &self,
        client: &RegisteredClient,
        selected: &ServerSpec,
        mut request: Request,
    ) -> Result<Request, TokenError> {
        let mut hosts = request.headers().get_all(HOST).iter();
        let host_matches = hosts.next().is_none_or(|host| {
            host.as_bytes()
                .eq_ignore_ascii_case(request.url().authority().as_bytes())
        }) && hosts.next().is_none();
        if self.key != Key::new(client)
            || !host_matches
            || !selected.enabled
            || selected.name != self.key.server
            || !matches!(&selected.transport, Transport::Http {url, ..} if url == &self.transport)
            || https_url(&self.transport).as_ref().ok() != Some(request.url())
            || !self.is_current()
            || request.headers().contains_key(AUTHORIZATION)
        {
            return Err(TokenError::Binding);
        }
        let mut bytes = b"Bearer ".to_vec();
        bytes.extend_from_slice(self.token.expose());
        let value = Secret::from(bytes);
        let mut header =
            HeaderValue::from_bytes(value.expose()).map_err(|_| TokenError::Response)?;
        header.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, header);
        Ok(request)
    }
}

/// Retryable local write retained when Credential Manager is unavailable after a successful POST.
/// Retrying a superseded write cannot replace a newer credential.
/// The access token becomes available through [`TokenClient::retry_save`] after the commit.
///
/// ```compile_fail,E0599
/// use navak_mcp::oauth::token::PendingSave;
/// fn read_before_commit(pending: &PendingSave) {
///     let _ = pending.access_without_refresh();
/// }
/// ```
pub struct PendingSave {
    access: AccessToken,
    expected: Option<String>,
    record: Secret,
}

impl std::fmt::Debug for PendingSave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingSave([redacted])")
    }
}

/// Local recovery for the exact empty claim left behind by a proven-unsent refresh.
pub struct PendingRestore {
    key: Key,
    generation: String,
    refresh: Secret,
}

impl std::fmt::Debug for PendingRestore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingRestore([redacted])")
    }
}

/// The engine's native OAuth client, using a redirect- and retry-disabled HTTPS transport.
pub struct TokenClient {
    http: Client,
    vault: Vault,
    registrations: PathBuf,
}

impl TokenClient {
    /// Use the engine's Credential Manager namespace (including NAVAK_SECRET_PREFIX).
    pub fn new() -> Result<Self, TokenError> {
        crate::tls::ensure_provider();
        Ok(Self {
            http: Self::http_client(Client::builder())?,
            vault: Vault::windows()?,
            registrations: navak_core::paths::Paths::from_env()
                .map_err(|_| TokenError::Storage)?
                .data_dir()
                .join("mcp")
                .join("oauth-registrations"),
        })
    }

    fn http_client(builder: reqwest::ClientBuilder) -> Result<Client, TokenError> {
        builder
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| TokenError::Transport)
    }

    #[cfg(test)]
    pub(crate) fn for_fixture(
        builder: reqwest::ClientBuilder,
        registrations: PathBuf,
    ) -> Result<Self, TokenError> {
        Ok(Self {
            http: Self::http_client(builder)?,
            vault: Vault::memory(std::sync::Arc::new(crate::MemorySecrets::new())),
            registrations,
        })
    }

    async fn post(&self, request: Request) -> Result<Response, TokenError> {
        self.http.execute(request).await.map_err(|err| {
            if err.is_builder() || err.is_connect() {
                TokenError::NotSent
            } else {
                TokenError::Transport
            }
        })
    }

    /// Restore this profile's public registration or register once at the exact approved endpoint.
    /// A fresh OS-assigned loopback listener is retained by the owner for this attempt.
    pub async fn register_or_restore(
        &self,
        selected: &ServerSpec,
        metadata: &ConnectorMetadata,
        approved_token: &Url,
        approved_registration: &Url,
    ) -> Result<(RegisteredClient, CallbackListener), TokenError> {
        registration::resolve(
            self,
            selected,
            metadata,
            approved_token,
            approved_registration,
            None,
            |request| self.post(request),
        )
        .await
    }

    /// Register a replacement after the server explicitly invalidated this exact client ID.
    /// A stale caller receives a binding error before making a new registration request.
    pub async fn replace_invalid_registration(
        &self,
        selected: &ServerSpec,
        metadata: &ConnectorMetadata,
        approved_token: &Url,
        approved_registration: &Url,
        invalidated: &RegisteredClient,
    ) -> Result<(RegisteredClient, CallbackListener), TokenError> {
        registration::resolve(
            self,
            selected,
            metadata,
            approved_token,
            approved_registration,
            Some(invalidated),
            |request| self.post(request),
        )
        .await
    }

    /// Publish a received public registration locally while its previous record is current.
    pub async fn retry_registration(
        &self,
        pending: Box<PendingRegistration>,
    ) -> Result<(RegisteredClient, CallbackListener), TokenError> {
        pending.retry(self).await
    }

    /// Read the public registration for refreshing this connector without opening a listener.
    pub fn registered(
        &self,
        selected: &ServerSpec,
        metadata: &ConnectorMetadata,
        approved_token: &Url,
        approved_registration: &Url,
    ) -> Result<Option<RegisteredClient>, TokenError> {
        registration::load(
            &self.registrations,
            selected,
            metadata,
            approved_token,
            approved_registration,
        )
    }

    /// Whether the engine has a reusable credential for this exact registration.
    pub fn has_refresh(&self, client: &RegisteredClient) -> Result<bool, TokenError> {
        Ok(self
            .vault
            .read(&Key::new(client))?
            .is_some_and(|record| record.refresh.is_some()))
    }

    /// Redeem the code once and commit its refresh credential before yielding the access token.
    pub async fn exchange(
        &self,
        client: &RegisteredClient,
        grant: CodeGrant,
    ) -> Result<AccessToken, TokenError> {
        exchange_with(&self.vault, client, grant, |r| self.post(r)).await
    }

    /// Claim the current refresh token and rotate it. A transport interruption after the
    /// claim requires a new authorization; replay could revoke a token family.
    pub async fn refresh(&self, client: &RegisteredClient) -> Result<AccessToken, TokenError> {
        refresh_with(&self.vault, client, |r| self.post(r)).await
    }

    /// Restore a proven-unsent credential without a POST, while its original claim is current.
    pub async fn retry_restore(&self, pending: Box<PendingRestore>) -> Result<(), TokenError> {
        let Ok(_writer) = self.vault.writer().await else {
            return Err(TokenError::RestorePending(pending));
        };
        self.vault.restore_unsent(*pending)
    }

    /// Retry a local write after a successful exchange or refresh, without a network request.
    pub async fn retry_save(&self, pending: Box<PendingSave>) -> Result<AccessToken, TokenError> {
        let Ok(_writer) = self.vault.writer().await else {
            return Err(TokenError::SavePending(pending));
        };
        self.vault.retry(*pending)
    }
}

async fn register_with<Fut>(
    selected: &ServerSpec,
    metadata: &ConnectorMetadata,
    approved_token: &Url,
    approved_registration: &Url,
    listener: &CallbackListener,
    post: impl FnOnce(Request) -> Fut,
) -> Result<RegisteredClient, TokenError>
where
    Fut: Future<Output = Result<Response, TokenError>>,
{
    let binding = Binding::new(selected, metadata, approved_token)?;
    let endpoint = approved_endpoint(
        metadata
            .registration_endpoint
            .as_ref()
            .ok_or(TokenError::Binding)?,
        approved_registration,
    )?;
    let redirect = listener
        .redirect_uri(metadata)
        .map_err(|_| TokenError::Binding)?;
    let request = wire::registration_request(endpoint, &redirect)?;
    let ip = listener
        .socket()
        .local_addr()
        .map_err(|_| TokenError::Binding)?
        .ip();
    let id = wire::registration_result(post(request).await?, &redirect).await?;
    Ok(RegisteredClient {
        binding,
        id,
        loopback: Some(ip),
        registration_revision: None,
    })
}

async fn exchange_with<Fut>(
    vault: &Vault,
    client: &RegisteredClient,
    grant: CodeGrant,
    post: impl FnOnce(Request) -> Fut,
) -> Result<AccessToken, TokenError>
where
    Fut: Future<Output = Result<Response, TokenError>>,
{
    let binding = &client.binding;
    let target = &grant.target;
    if target.server != binding.server
        || target.authorization_endpoint != binding.authorization
        || target.issuer != binding.issuer
        || target.resource != binding.audience
        || target.client_id != client.id
        || target.token_endpoint != binding.endpoint
        || !client.accepts_redirect(&target.redirect_uri)
    {
        return Err(TokenError::Binding);
    }
    let _writer = vault.writer().await?;
    let request = client.authenticate(vault, wire::code_request(client, &grant)?)?;
    let key = Key::new(client);
    let expected = vault.read(&key)?.map(|r| r.generation);
    let issued = wire::issued_for(client, post(request).await?).await?;
    vault.save(key, expected, binding, issued, None)
}

async fn refresh_with<Fut>(
    vault: &Vault,
    client: &RegisteredClient,
    post: impl FnOnce(Request) -> Fut,
) -> Result<AccessToken, TokenError>
where
    Fut: Future<Output = Result<Response, TokenError>>,
{
    let _writer = vault.writer().await?;
    let key = Key::new(client);
    let old = vault
        .read(&key)?
        .and_then(|r| r.refresh)
        .ok_or(TokenError::Authorize)?;
    let request = client.authenticate(vault, wire::refresh_request(client, &old)?)?;
    // Make reuse impossible even if the engine exits after the POST and before saving.
    let claim = vault.claim(&key)?;
    let response = match post(request).await {
        Err(TokenError::NotSent) => {
            vault.restore_unsent(PendingRestore {
                key,
                generation: claim,
                refresh: old,
            })?;
            return Err(TokenError::NotSent);
        }
        result => result?,
    };
    let issued = wire::issued_for(client, response).await?;
    if client.slack()
        && issued
            .refresh
            .as_ref()
            .is_some_and(|next| next.expose() == old.expose())
    {
        return Err(TokenError::Response);
    }
    // A claimed Slack refresh token is single-use. An access-only response cannot
    // restore it. Public registrations retain their established refresh semantics.
    let fallback = (!client.slack()).then_some(old);
    vault.save(key, Some(claim), &client.binding, issued, fallback)
}

#[cfg(test)]
mod tests;

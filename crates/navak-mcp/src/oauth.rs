//! Metadata discovery for an explicitly selected HTTP connector.
//!
//! The caller supplies the issuer selected by the owner or the connector catalog. A
//! resource's metadata must advertise that issuer before discovery contacts it. This is
//! separate from the MCP handshake and never reads configured headers or secrets.

use std::time::Duration;

use navak_core::mcp::{ServerSpec, Transport};
use reqwest::{Client, Response, StatusCode, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;

pub mod authorization;
pub mod token;

/// Pinned identifiers for the reviewed Slack public-channel search connector.
pub mod slack {
    /// Destination of MCP requests.
    pub const TRANSPORT: &str = "https://mcp.slack.com/mcp";
    /// OAuth resource indicator and issuer.
    pub const AUDIENCE: &str = "https://mcp.slack.com";
    /// Owner's authorization page.
    pub const AUTHORIZE: &str = "https://slack.com/oauth/v2_user/authorize";
    /// Only destination for the registered app secret.
    pub const TOKEN: &str = "https://slack.com/api/oauth.v2.user.access";
    /// Protected-resource metadata document.
    pub const METADATA: &str = "https://mcp.slack.com/.well-known/oauth-protected-resource";
    /// Read public channels accessible to this account.
    pub const SCOPE: &str = "search:read.public";
}

const MAX_METADATA_BYTES: usize = 64 * 1024;
const RESOURCE_METADATA: &str = "/.well-known/oauth-protected-resource";
const OAUTH_METADATA: &str = "/.well-known/oauth-authorization-server";
const OPENID_METADATA: &str = "/.well-known/openid-configuration";

/// Discovery errors contain no URLs, response bodies or configured header values.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DiscoveryError {
    /// OAuth discovery requires an enabled HTTP connector.
    #[error("select an enabled HTTP connector")]
    Connector,
    /// A supplied URL is unsuitable for HTTPS metadata discovery.
    #[error("invalid HTTPS URL for OAuth discovery")]
    Url,
    /// The challenge names another origin and does not match this resource's trusted catalog entry.
    #[error("resource metadata URL is not trusted for the selected connector")]
    MetadataOrigin,
    /// The server could not be contacted or the response could not be read.
    #[error("OAuth metadata request failed")]
    Transport,
    /// A metadata endpoint returned an unexpected status; redirects are never followed.
    #[error("OAuth metadata returned HTTP {0}")]
    Status(u16),
    /// None of the metadata locations supplied the document.
    #[error("OAuth metadata was not found")]
    NotFound,
    /// The response was oversized, malformed or not a JSON document.
    #[error("invalid OAuth metadata document")]
    Document,
    /// Protected resource metadata did not name the exact selected resource.
    #[error("OAuth resource identifier mismatch")]
    Resource,
    /// The selected issuer was not advertised or its document named another issuer.
    #[error("OAuth issuer mismatch")]
    Issuer,
    /// The issuer did not explicitly advertise the required method.
    #[error("OAuth server must advertise PKCE S256")]
    Pkce,
}

/// Validated discovery information. Resource and issuer retain their exact identifier
/// strings for resource indicators and later issuer checks. No client has been registered.
pub struct ConnectorMetadata {
    /// Exact OAuth resource indicator (audience). The catalog can bind a distinct MCP transport URL.
    pub resource: String,
    /// The selected authorization server.
    pub issuer: String,
    /// Whether this issuer advertises RFC 9207 issuer identification in its responses.
    pub authorization_response_iss_parameter_supported: bool,
    /// Authorization endpoint advertised by that issuer.
    pub authorization_endpoint: Url,
    /// Token endpoint advertised by that issuer.
    pub token_endpoint: Url,
    /// Dynamic client registration endpoint, when advertised.
    pub registration_endpoint: Option<Url>,
}

/// One metadata location independently provisioned by the owner's selected connector catalog.
pub struct CatalogResourceMetadata<'a> {
    /// Exact protected resource identifier to which the catalog grants this exception.
    pub resource: &'a str,
    /// Exact HTTPS metadata URL permitted in that resource's challenge.
    pub metadata_url: &'a str,
}

#[derive(Deserialize)]
struct ResourceDocument {
    resource: String,
    authorization_servers: Vec<String>,
}

#[derive(Deserialize)]
struct IssuerDocument {
    issuer: String,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: serde_json::Value,
}

/// Fetch metadata for the selected connector and issuer. If a resource challenge is
/// available, pass its parsed `resource_metadata` URL. Otherwise use well-known locations.
/// This function is for a future owner-requested Connect operation.
pub async fn discover(
    selected: &ServerSpec,
    approved_issuer: &str,
    resource_metadata: Option<&str>,
) -> Result<ConnectorMetadata, DiscoveryError> {
    discover_with_catalog_metadata(selected, approved_issuer, resource_metadata, None).await
}

/// Like [`discover`], with an optional preconfigured metadata location. Only the selected
/// catalog supplies this binding. The challenge itself cannot expand the allowed origins.
pub async fn discover_with_catalog_metadata(
    selected: &ServerSpec,
    approved_issuer: &str,
    resource_metadata: Option<&str>,
    catalog: Option<&CatalogResourceMetadata<'_>>,
) -> Result<ConnectorMetadata, DiscoveryError> {
    crate::tls::ensure_provider();
    discover_http(
        Client::builder(),
        selected,
        approved_issuer,
        resource_metadata,
        catalog,
    )
    .await
}

pub(crate) async fn discover_http(
    builder: reqwest::ClientBuilder,
    selected: &ServerSpec,
    approved_issuer: &str,
    resource_metadata: Option<&str>,
    catalog: Option<&CatalogResourceMetadata<'_>>,
) -> Result<ConnectorMetadata, DiscoveryError> {
    let client = builder
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| DiscoveryError::Transport)?;
    discover_with(
        selected,
        approved_issuer,
        resource_metadata,
        catalog,
        async |url| {
            client
                .get(url)
                .header(http::header::ACCEPT, "application/json")
                .send()
                .await
                .map_err(|_| DiscoveryError::Transport)
        },
    )
    .await
}

async fn discover_with<Fut>(
    selected: &ServerSpec,
    approved_issuer: &str,
    resource_metadata: Option<&str>,
    catalog: Option<&CatalogResourceMetadata<'_>>,
    get: impl Fn(Url) -> Fut,
) -> Result<ConnectorMetadata, DiscoveryError>
where
    Fut: Future<Output = Result<Response, DiscoveryError>>,
{
    let Transport::Http { url: resource, .. } = &selected.transport else {
        return Err(DiscoveryError::Connector);
    };
    if !selected.enabled {
        return Err(DiscoveryError::Connector);
    }
    let base = https_url(resource)?;
    let issuer = https_url(approved_issuer)?;
    // Configured query strings can hold API keys. Never copy them into a metadata request.
    // RFC 8414 also prohibits query components on issuer identifiers.
    if base.query().is_some() || issuer.query().is_some() {
        return Err(DiscoveryError::Url);
    }
    let locations = if let Some(challenge) = resource_metadata {
        let metadata = https_url(challenge)?;
        let catalog_match = catalog
            .is_some_and(|entry| entry.resource == resource && entry.metadata_url == challenge);
        if metadata.origin() != base.origin() && !catalog_match {
            return Err(DiscoveryError::MetadataOrigin);
        }
        vec![metadata]
    } else {
        let path = if base.path() == "/" { "" } else { base.path() };
        let mut locations = vec![at_path(&base, &format!("{RESOURCE_METADATA}{path}"))];
        if !path.is_empty() {
            locations.push(at_path(&base, RESOURCE_METADATA));
        }
        locations
    };
    let document: ResourceDocument = read_metadata(&get, locations).await?;
    let slack = selected.name.as_str() == "slack"
        && resource == slack::TRANSPORT
        && approved_issuer == slack::AUDIENCE
        && resource_metadata == Some(slack::METADATA);
    let audience = if slack { slack::AUDIENCE } else { resource };
    if document.resource != audience {
        return Err(DiscoveryError::Resource);
    }
    if !document
        .authorization_servers
        .iter()
        .any(|s| s == approved_issuer)
    {
        return Err(DiscoveryError::Issuer);
    }

    let path = issuer.path().trim_end_matches('/');
    let mut locations = vec![
        at_path(&issuer, &format!("{OAUTH_METADATA}{path}")),
        at_path(&issuer, &format!("{OPENID_METADATA}{path}")),
    ];
    if !path.is_empty() {
        locations.push(at_path(&issuer, &format!("{path}{OPENID_METADATA}")));
    }
    let document: IssuerDocument = read_metadata(&get, locations).await?;
    if document.issuer != approved_issuer {
        return Err(DiscoveryError::Issuer);
    }
    if !document
        .code_challenge_methods_supported
        .iter()
        .any(|m| m == "S256")
    {
        return Err(DiscoveryError::Pkce);
    }
    if slack
        && !document
            .token_endpoint_auth_methods_supported
            .as_array()
            .is_some_and(|methods| {
                methods
                    .iter()
                    .any(|m| m.as_str() == Some("client_secret_post"))
            })
    {
        return Err(DiscoveryError::Document);
    }
    Ok(ConnectorMetadata {
        resource: audience.to_owned(),
        issuer: document.issuer,
        authorization_response_iss_parameter_supported: document
            .authorization_response_iss_parameter_supported,
        authorization_endpoint: https_url(&document.authorization_endpoint)?,
        token_endpoint: https_url(&document.token_endpoint)?,
        registration_endpoint: document
            .registration_endpoint
            .as_deref()
            .map(https_url)
            .transpose()?,
    })
}

fn https_url(raw: &str) -> Result<Url, DiscoveryError> {
    // Accept absolute URIs only. The browser URL parser also accepts backslashes,
    // embedded control characters and scheme-relative forms in certain inputs.
    let uri: http::Uri = raw.parse().map_err(|_| DiscoveryError::Url)?;
    let authority = uri.authority().ok_or(DiscoveryError::Url)?;
    if uri.scheme() != Some(&http::uri::Scheme::HTTPS)
        || authority.as_str().contains('@')
        || raw.contains(['\\', '#'])
        || raw.bytes().any(|b| b.is_ascii_control())
    {
        return Err(DiscoveryError::Url);
    }
    Url::parse(raw).map_err(|_| DiscoveryError::Url)
}

fn at_path(base: &Url, path: &str) -> Url {
    let mut url = base.clone();
    url.set_path(path);
    url
}

async fn read_metadata<T: DeserializeOwned, Fut>(
    get: &impl Fn(Url) -> Fut,
    locations: Vec<Url>,
) -> Result<T, DiscoveryError>
where
    Fut: Future<Output = Result<Response, DiscoveryError>>,
{
    for location in locations {
        let mut response = get(location).await?;
        match response.status() {
            StatusCode::NOT_FOUND | StatusCode::GONE => continue,
            StatusCode::OK => {}
            status => return Err(DiscoveryError::Status(status.as_u16())),
        }
        let content_type = response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next());
        if !content_type.is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
        {
            return Err(DiscoveryError::Document);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| DiscoveryError::Transport)?
        {
            if chunk.len() > MAX_METADATA_BYTES - bytes.len() {
                return Err(DiscoveryError::Document);
            }
            bytes.extend_from_slice(&chunk);
        }
        return serde_json::from_slice(&bytes).map_err(|_| DiscoveryError::Document);
    }
    Err(DiscoveryError::NotFound)
}

#[cfg(test)]
mod tests;

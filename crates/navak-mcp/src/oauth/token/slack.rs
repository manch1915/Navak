//! Provisioned application credentials live in a single record in the isolated OAuth vault.
use super::*;
use crate::oauth::slack;
use std::net::Ipv4Addr;

const ENTRY: &str = "slack-app-v1";

/// Validated app record, ready for one atomic Credential Manager write.
pub struct SlackApplication {
    server: ServerName,
    record: Secret,
}

impl SlackApplication {
    /// Prepare the credential before taking the desktop registration guard.
    pub fn new(id: &str, secret: &str) -> Result<Self, TokenError> {
        if !valid_client_id(id)
            || !valid_secret(secret)
            || id.len() + secret.len() + 1 > navak_win::credential::MAX_SECRET_LEN
        {
            return Err(TokenError::Registration);
        }
        Ok(Self {
            server: slack_name()?,
            record: Secret::from(format!("{id}\n{secret}")),
        })
    }
}

impl TokenClient {
    /// Prepare a fresh browser grant, or resume the exact app's saved refresh credential.
    /// The desktop keeps the listener and pending state until its owner callback completes.
    pub async fn prepare_slack(
        &self,
        selected: &ServerSpec,
        metadata: &ConnectorMetadata,
        resume: bool,
    ) -> Result<(RegisteredClient, Option<SlackLogin>), TokenError> {
        let client = self.slack_client(selected, metadata)?;
        if resume && self.has_refresh(&client)? {
            return Ok((client, None));
        }
        let listener = CallbackListener::bind_ipv4()
            .await
            .map_err(|_| TokenError::Registration)?;
        let (url, pending) = crate::oauth::authorization::PendingAuthorization::begin(
            metadata,
            &client.binding.authorization,
            selected,
            &client,
            &listener,
        )
        .map_err(|_| TokenError::Binding)?;
        Ok((
            client,
            Some(SlackLogin {
                url,
                pending,
                listener,
            }),
        ))
    }

    /// Load only the app secret for the engine's startup masking set.
    pub fn slack_mask() -> Result<Option<Secret>, TokenError> {
        stored_mask(&Vault::windows_store())
    }

    /// Save a registered application's credentials on an explicit owner request.
    pub fn configure_slack(&self, app: SlackApplication) -> Result<(), TokenError> {
        self.vault
            .store
            .put(&app.server, ENTRY, &app.record)
            .map_err(|_| TokenError::Storage)
    }

    /// Whether the owner has provisioned an application.
    pub fn slack_configured() -> Result<bool, TokenError> {
        use crate::SecretSource as _;
        Ok(Vault::windows_store()
            .get(&slack_name()?, ENTRY)
            .map_err(|_| TokenError::Storage)?
            .is_some())
    }

    /// Bind the stored application to the reviewed catalog identifiers.
    fn slack_client(
        &self,
        selected: &ServerSpec,
        metadata: &ConnectorMetadata,
    ) -> Result<RegisteredClient, TokenError> {
        if !selected.enabled
            || !selected.oauth
            || selected.name != slack_name()?
            || !matches!(&selected.transport, Transport::Http {url,..} if url == slack::TRANSPORT)
            || metadata.resource != slack::AUDIENCE
            || metadata.issuer != slack::AUDIENCE
            || metadata.token_endpoint.as_str() != slack::TOKEN
            || metadata.authorization_endpoint.as_str() != slack::AUTHORIZE
        {
            return Err(TokenError::Binding);
        }
        let record = self
            .vault
            .store
            .get(&selected.name, ENTRY)
            .map_err(|_| TokenError::Storage)?
            .ok_or(TokenError::Registration)?;
        let (id, _) = app_fields(&record)?;
        Ok(RegisteredClient {
            id: id.into(),
            loopback: Some(Ipv4Addr::LOCALHOST.into()),
            registration_revision: None,
            binding: Binding {
                server: selected.name.clone(),
                transport: slack::TRANSPORT.into(),
                audience: metadata.resource.clone(),
                issuer: metadata.issuer.clone(),
                endpoint: metadata.token_endpoint.clone(),
                authorization: metadata.authorization_endpoint.clone(),
            },
        })
    }
}

/// Interactive part of a registered application login, retained by the initiating desktop.
pub struct SlackLogin {
    /// Browser destination, carrying the single-use state.
    pub url: Secret,
    /// Callback verifier for this attempt.
    pub pending: crate::oauth::authorization::PendingAuthorization,
    /// Exclusive loopback listener matching the registered redirect.
    pub listener: CallbackListener,
}

fn slack_name() -> Result<ServerName, TokenError> {
    ServerName::new("slack").map_err(|_| TokenError::Binding)
}

fn stored_mask(store: &dyn crate::SecretSource) -> Result<Option<Secret>, TokenError> {
    store
        .get(&slack_name()?, ENTRY)
        .map_err(|_| TokenError::Storage)?
        .map(|raw| app_fields(&raw).map(|(_, secret)| Secret::from(secret.to_owned())))
        .transpose()
}

fn app_fields(record: &Secret) -> Result<(&str, &str), TokenError> {
    record
        .expose_str()
        .and_then(|s| s.split_once('\n'))
        .filter(|(id, secret)| valid_client_id(id) && valid_secret(secret))
        .ok_or(TokenError::Storage)
}

fn valid_secret(secret: &str) -> bool {
    // Every accepted value must be registrable in the engine's known-secret masks.
    secret.len() >= navak_redact::MIN_KNOWN_LEN && secret.bytes().all(|b| b.is_ascii_graphic())
}

impl RegisteredClient {
    pub(in crate::oauth) fn slack(&self) -> bool {
        self.binding.transport == slack::TRANSPORT && self.binding.audience == slack::AUDIENCE
    }

    pub(super) fn authenticate(
        &self,
        vault: &Vault,
        mut request: Request,
    ) -> Result<Request, TokenError> {
        if !self.slack() {
            return Ok(request);
        }
        if self.binding.server != slack_name()?
            || request.url().as_str() != slack::TOKEN
            || self.binding.issuer != slack::AUDIENCE
            || self.binding.authorization.as_str() != slack::AUTHORIZE
        {
            return Err(TokenError::Binding);
        }
        let record = vault
            .store
            .get(&self.binding.server, ENTRY)
            .map_err(|_| TokenError::Storage)?
            .ok_or(TokenError::Registration)?;
        let (id, secret) = app_fields(&record)?;
        if id != self.id {
            return Err(TokenError::Binding);
        }
        let mut body = request
            .body()
            .and_then(|body| body.as_bytes())
            .ok_or(TokenError::Binding)?
            .to_vec();
        body.push(b'&');
        body.extend(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("client_secret", secret)
                .finish()
                .bytes(),
        );
        *request.body_mut() = Some(body.into());
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restart_mask_reads_the_app_secret_from_the_atomic_record() {
        assert!(SlackApplication::new("fixture", "x").is_err());
        let dir = tempfile::tempdir().unwrap();
        crate::tls::ensure_provider();
        let tokens =
            TokenClient::for_fixture(Client::builder().no_proxy(), dir.path().into()).unwrap();
        assert!(stored_mask(tokens.vault.store.as_ref()).unwrap().is_none());
        let secret = uuid::Uuid::new_v4().to_string();
        tokens
            .configure_slack(SlackApplication::new("fixture", &secret).unwrap())
            .unwrap();
        let mask = stored_mask(tokens.vault.store.as_ref()).unwrap().unwrap();
        assert!(mask.expose_str() == Some(secret.as_str()));
        assert!(!format!("{mask:?}").contains(&secret));
    }
}

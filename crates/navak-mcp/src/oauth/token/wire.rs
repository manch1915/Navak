//! Only public-client registration JSON and authorization-server token POSTs go on this wire.

use std::time::{Duration, Instant};

use http::header::{ACCEPT, CONTENT_TYPE, HeaderValue};
use navak_win::Secret;
use reqwest::{Method, Request, Response, StatusCode, Url};
use serde::Deserialize;
use url::form_urlencoded::Serializer;

use super::{CodeGrant, RegisteredClient, TokenError, valid_client_id};

const MAX_BODY: usize = 64 * 1024;

fn post(endpoint: Url, content_type: &'static str, body: Vec<u8>) -> Request {
    let mut request = Request::new(Method::POST, endpoint);
    request
        .headers_mut()
        .insert(ACCEPT, HeaderValue::from_static("application/json"));
    request
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    *request.body_mut() = Some(body.into());
    request
}

pub(super) fn registration_request(endpoint: Url, redirect: &Url) -> Result<Request, TokenError> {
    let body = serde_json::json!({
        "client_name":"Navak", "application_type":"native", "redirect_uris":[redirect.as_str()], "token_endpoint_auth_method":"none",
        "response_types":["code"], "grant_types":["authorization_code","refresh_token"]
    });
    Ok(post(
        endpoint,
        "application/json",
        serde_json::to_vec(&body).map_err(|_| TokenError::Registration)?,
    ))
}

#[derive(Deserialize)]
struct Registration {
    client_id: String,
    application_type: Option<String>,
    redirect_uris: Vec<String>,
    token_endpoint_auth_method: String,
    client_secret: Option<serde::de::IgnoredAny>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
}

pub(super) async fn registration_result(
    response: Response,
    redirect: &Url,
) -> Result<String, TokenError> {
    let body = document(response, StatusCode::CREATED).await?;
    let r: Registration =
        serde_json::from_slice(body.expose()).map_err(|_| TokenError::Registration)?;
    if !valid_client_id(&r.client_id)
        || r.application_type
            .as_deref()
            .is_some_and(|kind| kind != "native")
        || r.token_endpoint_auth_method != "none"
        || r.client_secret.is_some()
        || r.redirect_uris != [redirect.as_str()]
        || r.grant_types
            .is_some_and(|v| !v.iter().any(|g| g == "authorization_code"))
        || r.response_types
            .is_some_and(|v| !v.iter().any(|t| t == "code"))
    {
        return Err(TokenError::Registration);
    }
    Ok(r.client_id)
}

pub(super) fn code_request(
    client: &RegisteredClient,
    grant: &CodeGrant,
) -> Result<Request, TokenError> {
    let form = Serializer::new(String::new())
        .append_pair("grant_type", "authorization_code")
        .append_pair("code", grant.code.expose_str().ok_or(TokenError::Binding)?)
        .append_pair(
            "code_verifier",
            grant.verifier.expose_str().ok_or(TokenError::Binding)?,
        )
        .append_pair("redirect_uri", grant.target.redirect_uri.as_str())
        .append_pair("client_id", &client.id)
        .append_pair("resource", &client.binding.audience)
        .finish();
    Ok(post(
        client.binding.endpoint.clone(),
        "application/x-www-form-urlencoded",
        form.into_bytes(),
    ))
}

pub(super) fn refresh_request(
    client: &RegisteredClient,
    refresh: &Secret,
) -> Result<Request, TokenError> {
    let form = Serializer::new(String::new())
        .append_pair("grant_type", "refresh_token")
        .append_pair(
            "refresh_token",
            refresh.expose_str().ok_or(TokenError::Storage)?,
        )
        .append_pair("client_id", &client.id)
        .append_pair("resource", &client.binding.audience)
        .finish();
    Ok(post(
        client.binding.endpoint.clone(),
        "application/x-www-form-urlencoded",
        form.into_bytes(),
    ))
}

async fn document(mut response: Response, wanted: StatusCode) -> Result<Secret, TokenError> {
    if response.status() != wanted {
        return Err(TokenError::Status(response.status().as_u16()));
    }
    let json = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
    if !json {
        return Err(TokenError::Response);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| TokenError::Transport)? {
        if chunk.len() > MAX_BODY - bytes.len() {
            return Err(TokenError::Response);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Secret::from(bytes))
}

#[derive(Deserialize)]
struct ResponseFields {
    token_type: String,
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

pub(super) struct Issued {
    pub(super) access: Secret,
    pub(super) refresh: Option<Secret>,
    pub(super) expires_at: Option<Instant>,
}

pub(super) async fn issued_for(
    client: &RegisteredClient,
    response: Response,
) -> Result<Issued, TokenError> {
    if !client.slack() {
        return tokens(response).await;
    }
    let body = document(response, StatusCode::OK).await?;
    slack_tokens(body.expose())
}

fn slack_tokens(body: &[u8]) -> Result<Issued, TokenError> {
    #[derive(Deserialize)]
    struct SlackFields {
        ok: bool,
        scope: String,
        #[serde(flatten)]
        token: ResponseFields,
    }
    let fields: SlackFields = serde_json::from_slice(body).map_err(|_| TokenError::Response)?;
    if !fields.ok || fields.scope != crate::oauth::slack::SCOPE {
        return Err(TokenError::Response);
    }
    validated(fields.token)
}

pub(super) async fn tokens(response: Response) -> Result<Issued, TokenError> {
    let body = document(response, StatusCode::OK).await?;
    let fields: ResponseFields =
        serde_json::from_slice(body.expose()).map_err(|_| TokenError::Response)?;
    validated(fields)
}

fn validated(fields: ResponseFields) -> Result<Issued, TokenError> {
    let access = Secret::from(fields.access_token);
    let refresh = fields.refresh_token.map(Secret::from);
    // RFC 6750 b64token. The token may be opaque, but must fit in a Bearer header.
    let bearer = access
        .expose_str()
        .ok_or(TokenError::Response)?
        .trim_end_matches('=');
    if !fields.token_type.eq_ignore_ascii_case("Bearer")
        || bearer.is_empty()
        || !bearer
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
        || refresh
            .as_ref()
            .is_some_and(|v| v.is_empty() || !v.expose().iter().all(|b| (0x20..=0x7e).contains(b)))
    {
        return Err(TokenError::Response);
    }
    let expires_at = fields
        .expires_in
        .map(|seconds| {
            Instant::now()
                .checked_add(Duration::from_secs(seconds))
                .ok_or(TokenError::Response)
        })
        .transpose()?;
    Ok(Issued {
        access,
        refresh,
        expires_at,
    })
}

#[cfg(test)]
mod slack_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_success_with_the_selected_user_scope_yields_a_bearer() {
        let base = json!({"ok":true, "token_type":"Bearer", "scope":crate::oauth::slack::SCOPE,
            "access_token":"fixture-access"});
        assert!(slack_tokens(base.to_string().as_bytes()).is_ok());
        for (name, value) in [
            ("ok", json!(false)),
            ("ok", json!(null)),
            ("scope", json!("")),
            ("scope", json!("chat:write,search:read.public")),
            ("scope", json!(null)),
            ("token_type", json!("bot")),
        ] {
            let mut invalid = base.clone();
            invalid[name] = value;
            assert!(matches!(
                slack_tokens(invalid.to_string().as_bytes()),
                Err(TokenError::Response)
            ));
        }
    }
}

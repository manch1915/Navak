//! An authorization server on loopback TLS exercises the same HTTP requests as the owner flow.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::Mutex;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use http::header::{AUTHORIZATION, LOCATION};
use reqwest::{Method, Request, Url};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::{Fixture, builder, spec};
use crate::oauth::authorization::{
    AuthorizationError, CallbackListener, CodeGrant, PendingAuthorization,
};
use crate::oauth::token::TokenClient;
use crate::oauth::{DiscoveryError, discover_http};

type Response = (&'static str, String, String);

mod slack;

fn json_response(status: &'static str, body: Value) -> Response {
    (
        status,
        "Content-Type: application/json\r\n".into(),
        body.to_string(),
    )
}

#[derive(Default)]
struct Issuer {
    advertise_pkce: bool,
    redirect: Option<Url>,
    challenge: Option<String>,
    refresh: Option<String>,
}

impl Issuer {
    fn respond(&mut self, origin: &str, method: &str, target: &str, body: &[u8]) -> Response {
        let url = Url::parse(origin).unwrap().join(target).unwrap();
        let resource = format!("{origin}/mcp");
        match (method, url.path()) {
            ("GET", "/.well-known/oauth-protected-resource/mcp") => json_response(
                "200 OK",
                json!({"resource":resource,"authorization_servers":[origin]}),
            ),
            ("GET", "/.well-known/oauth-authorization-server") => {
                let mut document = json!({"issuer":origin,"authorization_endpoint":format!("{origin}/authorize"),
                    "registration_endpoint":format!("{origin}/register"),"token_endpoint":format!("{origin}/token")});
                if self.advertise_pkce {
                    document["code_challenge_methods_supported"] = json!(["S256"]);
                }
                self.advertise_pkce = true;
                json_response("200 OK", document)
            }
            ("POST", "/register") => {
                let mut registration: Value = serde_json::from_slice(body).unwrap();
                assert_eq!(registration["token_endpoint_auth_method"], "none");
                self.redirect =
                    Some(Url::parse(registration["redirect_uris"][0].as_str().unwrap()).unwrap());
                registration["client_id"] = json!("fixture-native");
                json_response("201 Created", registration)
            }
            ("GET", "/authorize") => {
                let params: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
                let mut redirect = self.redirect.clone().unwrap();
                assert_eq!(params["redirect_uri"], redirect.as_str());
                assert_eq!(params["resource"], resource);
                assert_eq!(params["client_id"], "fixture-native");
                assert_eq!(params["code_challenge_method"], "S256");
                let state = if self.challenge.is_some() {
                    &params["state"]
                } else {
                    "incorrect-state"
                };
                self.challenge = Some(params["code_challenge"].clone());
                redirect
                    .query_pairs_mut()
                    .append_pair("state", state)
                    .append_pair("code", "fixture-code");
                (
                    "302 Found",
                    format!("Location: {redirect}\r\n"),
                    String::new(),
                )
            }
            ("POST", "/token") => {
                let params: BTreeMap<_, _> =
                    url::form_urlencoded::parse(body).into_owned().collect();
                assert_eq!(params["client_id"], "fixture-native");
                assert_eq!(params["resource"], resource);
                let (access, refresh) = match params["grant_type"].as_str() {
                    "authorization_code" => {
                        assert_eq!(params["code"], "fixture-code");
                        assert_eq!(
                            params["redirect_uri"],
                            self.redirect.as_ref().unwrap().as_str()
                        );
                        let actual = URL_SAFE_NO_PAD
                            .encode(Sha256::digest(params["code_verifier"].as_bytes()));
                        assert_eq!(self.challenge.take().unwrap(), actual);
                        ("fixture-access-initial", "fixture-refresh-initial")
                    }
                    "refresh_token" => {
                        let previous = self.refresh.take().unwrap();
                        assert_eq!(params["refresh_token"], previous);
                        if previous == "fixture-refresh-initial" {
                            ("fixture-access-rotated", "fixture-refresh-rotated")
                        } else {
                            ("fixture-access-final", "fixture-refresh-final")
                        }
                    }
                    other => panic!("unexpected grant {other}"),
                };
                self.refresh = Some(refresh.into());
                json_response(
                    "200 OK",
                    json!({"access_token":access,"refresh_token":refresh,"token_type":"Bearer"}),
                )
            }
            _ => panic!("unexpected {method} {}", url.path()),
        }
    }
}

async fn callback(
    listener: &CallbackListener,
    pending: &mut PendingAuthorization,
    browser: &reqwest::Client,
    destination: Url,
) -> Result<CodeGrant, AuthorizationError> {
    let result = Mutex::new((pending, None));
    let receive = async {
        let (stream, _) = listener.socket().accept().await.unwrap();
        let handler = hyper::service::service_fn(|request| {
            let mut slot = result.lock().unwrap();
            let grant = slot.0.callback(&request);
            let status = if grant.is_ok() { 200 } else { 400 };
            slot.1 = Some(grant);
            let reply = http::Response::builder()
                .status(status)
                .body(http_body_util::Empty::<bytes::Bytes>::new())
                .unwrap();
            async move { Ok::<_, Infallible>(reply) }
        });
        hyper::server::conn::http1::Builder::new()
            .keep_alive(false)
            .serve_connection(hyper_util::rt::TokioIo::new(stream), handler)
            .await
            .unwrap();
    };
    let (reply, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(browser.get(destination).send(), receive)
    })
    .await
    .unwrap();
    let grant = result.into_inner().unwrap().1.unwrap();
    assert_eq!(reply.unwrap().status().is_success(), grant.is_ok());
    grant
}

#[tokio::test]
async fn native_client_discovers_registers_exchanges_and_rotates_against_a_tls_issuer() {
    let mut issuer = Issuer::default();
    let fixture = Fixture::start_with(
        |_| {},
        move |origin, method, target, body| Some(issuer.respond(origin, method, target, body)),
    );
    let selected = spec("fixture", &fixture.resource);
    let resource = Url::parse(&fixture.resource).unwrap();
    let origin = resource.origin().ascii_serialization();
    let discover = || discover_http(builder(), &selected, &origin, None, None);
    assert_eq!(discover().await.err(), Some(DiscoveryError::Pkce));
    let metadata = discover().await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let transport = TokenClient::for_fixture(builder(), directory.path().to_owned()).unwrap();
    let (client, listener) = transport
        .register_or_restore(
            &selected,
            &metadata,
            &resource.join("/token").unwrap(),
            &resource.join("/register").unwrap(),
        )
        .await
        .unwrap();
    let (url, mut pending) = PendingAuthorization::begin(
        &metadata,
        &resource.join("/authorize").unwrap(),
        &selected,
        &client,
        &listener,
    )
    .unwrap();
    let browser = builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let visit = async || {
        let response = browser.get(url.expose_str().unwrap()).send().await.unwrap();
        assert_eq!(response.status(), 302);
        let destination = Url::parse(response.headers()[LOCATION].to_str().unwrap()).unwrap();
        let mut base = destination.clone();
        base.set_query(None);
        assert_eq!(base, listener.redirect_uri(&metadata).unwrap());
        destination
    };
    assert_eq!(
        callback(&listener, &mut pending, &browser, visit().await)
            .await
            .err(),
        Some(AuthorizationError::State)
    );
    let grant = callback(&listener, &mut pending, &browser, visit().await)
        .await
        .unwrap();
    transport.exchange(&client, grant).await.unwrap();
    transport.refresh(&client).await.unwrap();
    let access = transport.refresh(&client).await.unwrap();
    let request = access
        .authorize(&client, &selected, Request::new(Method::GET, resource))
        .unwrap();
    assert_eq!(
        request.headers()[AUTHORIZATION],
        "Bearer fixture-access-final"
    );
}

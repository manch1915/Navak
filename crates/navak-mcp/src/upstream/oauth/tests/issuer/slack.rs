//! A registered Slack app, including its provider-specific response and narrow scope.
use super::*;
use crate::oauth::{slack as contract, token::TokenError};

fn authorization_server(expected: String) -> Fixture {
    let mut challenge = String::new();
    let mut callback_uri = String::new();
    let mut refresh_count = 0;
    let forbidden_header = expected.clone();
    Fixture::start_with(
        move |line| assert!(!line.contains(&forbidden_header)),
        move |_, method, target, body| {
            let url = Url::parse(contract::AUTHORIZE)
                .unwrap()
                .join(target)
                .unwrap();
            assert!(!target.contains(&expected));
            if method == "GET" && url.path() == "/oauth/v2_user/authorize" {
                assert!(body.is_empty());
                let params: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
                assert_eq!(params["resource"], contract::AUDIENCE);
                assert_eq!(params["scope"], contract::SCOPE);
                assert_eq!(params["code_challenge_method"], "S256");
                challenge = params["code_challenge"].clone();
                callback_uri = params["redirect_uri"].clone();
                let mut redirect = Url::parse(&callback_uri).unwrap();
                assert_eq!(redirect.host_str(), Some("127.0.0.1"));
                redirect
                    .query_pairs_mut()
                    .append_pair("state", &params["state"])
                    .append_pair("code", "fixture-code")
                    .append_pair("iss", contract::AUDIENCE);
                return Some((
                    "302 Found",
                    format!("Location: {redirect}\r\n"),
                    String::new(),
                ));
            }
            assert_eq!((method, target), ("POST", "/api/oauth.v2.user.access"));
            let params: BTreeMap<_, _> = url::form_urlencoded::parse(body).into_owned().collect();
            assert!(params.get("client_secret") == Some(&expected));
            assert_eq!(params["resource"], contract::AUDIENCE);
            assert_eq!(params["client_id"], "fixture-app");
            let mut scope = contract::SCOPE;
            match params["grant_type"].as_str() {
                "authorization_code" => {
                    assert_eq!(params["redirect_uri"], callback_uri);
                    assert_eq!(
                        URL_SAFE_NO_PAD.encode(Sha256::digest(params["code_verifier"].as_bytes())),
                        challenge
                    );
                }
                "refresh_token" => {
                    refresh_count += 1;
                    if refresh_count == 1 {
                        assert_eq!(params["refresh_token"], "fixture-initial");
                    } else {
                        assert_eq!(params["refresh_token"], "fixture-rotated");
                    }
                    if refresh_count == 2 {
                        scope = "search:read.public,chat:write";
                    }
                }
                _ => panic!("unexpected grant type"),
            }
            Some(json_response(
                "200 OK",
                json!({"ok":true,"access_token":"fixture-bearer","token_type":"Bearer",
            "scope":scope,"expires_in":3600,"refresh_token": if refresh_count == 0 {"fixture-initial"} else {"fixture-rotated"}}),
            ))
        },
    )
}

fn resource_server(forbidden_body: String) -> Fixture {
    let mut advertise_secret_post = false;
    let forbidden_header = forbidden_body.clone();
    Fixture::start_with(
        move |line| assert!(!line.contains(&forbidden_header)),
        move |_, method, target, body| {
            assert!(!String::from_utf8_lossy(body).contains(&forbidden_body));
            match (method, target) {
                ("GET", "/.well-known/oauth-protected-resource") => Some(json_response(
                    "200 OK",
                    json!({"resource":contract::AUDIENCE,"authorization_servers":[contract::AUDIENCE]}),
                )),
                ("GET", "/.well-known/oauth-authorization-server") => {
                    let method = if advertise_secret_post {
                        "client_secret_post"
                    } else {
                        "none"
                    };
                    advertise_secret_post = true;
                    Some(json_response(
                        "200 OK",
                        json!({"issuer":contract::AUDIENCE,"authorization_endpoint":contract::AUTHORIZE,
                    "token_endpoint":contract::TOKEN,"authorization_response_iss_parameter_supported":true,
                    "token_endpoint_auth_methods_supported":[method], "code_challenge_methods_supported":["S256"]}),
                    ))
                }
                ("GET", "/mcp") => Some(json_response("200 OK", json!({}))),
                _ => panic!("unexpected resource request"),
            }
        },
    )
}

fn offline_builder(auth: &Fixture, resource: &Fixture) -> reqwest::ClientBuilder {
    // Both catalog hosts resolve exclusively to ephemeral IPv4 loopback sockets. Trust
    // only the fixture CA; its leaf is issued for the loopback IP, not the catalog names.
    let addr = |f: &Fixture| {
        Url::parse(&f.resource)
            .unwrap()
            .socket_addrs(|| None)
            .unwrap()[0]
    };
    struct Offline;
    impl reqwest::dns::Resolve for Offline {
        fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
            Box::pin(async { Err("host outside fixture".into()) })
        }
    }
    builder()
        .dns_resolver(std::sync::Arc::new(Offline))
        .tls_danger_accept_invalid_hostnames(true)
        .resolve("slack.com", addr(auth))
        .resolve("mcp.slack.com", addr(resource))
}

#[tokio::test]
async fn slack_app_posts_only_to_its_pinned_token_endpoint_and_uses_a_separate_mcp_address() {
    let app_secret = uuid::Uuid::new_v4().to_string();
    let auth = authorization_server(app_secret.clone());
    let resource = resource_server(app_secret.clone());
    let local = || offline_builder(&auth, &resource);
    let selected = spec("slack", contract::TRANSPORT);
    assert!(matches!(
        discover_http(
            local(),
            &selected,
            contract::AUDIENCE,
            Some(contract::METADATA),
            None
        )
        .await,
        Err(DiscoveryError::Document)
    ));
    let mut metadata = discover_http(
        local(),
        &selected,
        contract::AUDIENCE,
        Some(contract::METADATA),
        None,
    )
    .await
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let tokens = TokenClient::for_fixture(local(), directory.path().into()).unwrap();
    let app = crate::oauth::token::SlackApplication::new("fixture-app", &app_secret).unwrap();
    tokens.configure_slack(app).unwrap();
    let pinned = metadata.token_endpoint.clone();
    for other in [
        contract::TRANSPORT,
        "https://slack.com/api/oauth.v2.access",
        "https://slack.com/api/oauth.v2.user.access?extra=1",
    ] {
        metadata.token_endpoint = Url::parse(other).unwrap();
        assert!(matches!(
            tokens.prepare_slack(&selected, &metadata, false).await,
            Err(TokenError::Binding)
        ));
    }
    metadata.token_endpoint = pinned;
    let (client, login) = tokens
        .prepare_slack(&selected, &metadata, true)
        .await
        .unwrap();
    let crate::oauth::token::SlackLogin {
        url,
        mut pending,
        listener,
    } = login.unwrap();
    let url = Url::parse(url.expose_str().unwrap()).unwrap();
    let browser = local()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let response = browser.get(url).send().await.unwrap();
    let destination = Url::parse(response.headers()[LOCATION].to_str().unwrap()).unwrap();
    let grant = callback(&listener, &mut pending, &browser, destination)
        .await
        .unwrap();
    tokens.exchange(&client, grant).await.unwrap();
    let (client, login) = tokens
        .prepare_slack(&selected, &metadata, true)
        .await
        .unwrap();
    assert!(login.is_none());
    let access = tokens.refresh(&client).await.unwrap();
    for wrong in [
        contract::AUDIENCE,
        contract::TOKEN,
        "https://mcp.slack.com/other",
    ] {
        assert!(
            access
                .authorize(
                    &client,
                    &selected,
                    Request::new(Method::GET, Url::parse(wrong).unwrap())
                )
                .is_err()
        );
    }
    let get = access
        .authorize(
            &client,
            &selected,
            Request::new(Method::GET, Url::parse(contract::TRANSPORT).unwrap()),
        )
        .unwrap();
    browser.execute(get).await.unwrap();
    assert!(
        resource
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.path == "/mcp" && r.correct_bearer)
    );
    assert!(matches!(
        tokens.refresh(&client).await,
        Err(TokenError::Response)
    ));
    assert!(!tokens.has_refresh(&client).unwrap());
    assert!(directory.path().read_dir().unwrap().next().is_none());
}

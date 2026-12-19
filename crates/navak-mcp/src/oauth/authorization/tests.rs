use std::collections::HashMap;

use super::*;

const RESOURCE: &str = "https://resource.example.test:7443/team/mcp";
const ISSUER: &str = "https://issuer.example.test/tenant";
const ORIGIN: &str = "https://login.example.test/";

fn metadata() -> ConnectorMetadata {
    ConnectorMetadata {
        resource: RESOURCE.into(),
        issuer: ISSUER.into(),
        authorization_response_iss_parameter_supported: false,
        authorization_endpoint: Url::parse("https://login.example.test/auth?tenant=local").unwrap(),
        token_endpoint: Url::parse("https://issuer.example.test/token").unwrap(),
        registration_endpoint: None,
    }
}

fn redirect(port: u16, issuer: &str) -> Url {
    make_redirect(issuer, ([127, 0, 0, 1], port).into()).unwrap()
}

fn client(metadata: &ConnectorMetadata, id: &str) -> RegisteredClient {
    let selected = ServerSpec::new(
        ServerName::new("fixture").unwrap(),
        navak_core::mcp::Transport::Http {
            url: metadata.resource.clone(),
            headers: Default::default(),
            secret_headers: vec![],
        },
    );
    RegisteredClient::provisioned(&selected, metadata, &metadata.token_endpoint, id).unwrap()
}

fn start(metadata: &ConnectorMetadata, port: u16, now: Instant) -> (Secret, PendingAuthorization) {
    PendingAuthorization::prepare(
        metadata,
        &Url::parse(ORIGIN).unwrap(),
        &client(metadata, "client+one"),
        redirect(port, &metadata.issuer),
        now,
    )
    .unwrap()
}

fn params(url: &Secret) -> HashMap<String, String> {
    Url::parse(url.expose_str().unwrap())
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

fn callback(redirect: &Url, pairs: &[(&str, &str)]) -> Request<()> {
    let query = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter().copied())
        .finish();
    Request::get(format!("{}?{query}", redirect.path()))
        .header(HOST, redirect.authority())
        .body(())
        .unwrap()
}

#[test]
fn rfc7636_s256_vector_and_native_loopback_redirects() {
    let verifier = Secret::from("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned());
    assert_eq!(
        challenge(&verifier),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
    let v6 = make_redirect(ISSUER, "[::1]:60001".parse().unwrap()).unwrap();
    assert_eq!(v6.authority(), "[::1]:60001");
    assert_eq!(v6.path(), redirect(60001, ISSUER).path());
    assert_ne!(
        v6.path(),
        redirect(60001, "https://another.example.test").path()
    );
    for address in [
        "0.0.0.0:60001",
        "[::]:60001",
        "192.0.2.1:60001",
        "127.0.0.1:0",
    ] {
        assert_eq!(
            make_redirect(ISSUER, address.parse().unwrap()),
            Err(AuthorizationError::Listener)
        );
    }
}

#[test]
fn authorization_url_and_grant_keep_the_same_resource_client_and_redirect() {
    let (url, mut pending) = start(&metadata(), 60201, Instant::now());
    let fields = params(&url);
    assert_eq!(fields["tenant"], "local");
    assert_eq!(fields["client_id"], "client+one");
    assert_eq!(fields["resource"], RESOURCE);
    assert_eq!(fields["response_type"], "code");
    assert_eq!(fields["code_challenge_method"], "S256");
    assert!(!fields.contains_key("code_verifier"));
    assert_eq!(fields["state"].len(), 43);
    let redirect = redirect(60201, ISSUER);
    assert_eq!(fields["redirect_uri"], redirect.as_str());
    let request = callback(
        &redirect,
        &[
            ("state", &fields["state"]),
            ("code", "a+b/=c"),
            ("iss", ISSUER),
        ],
    );
    let grant = pending.callback(&request).unwrap();
    assert_eq!(grant.code.expose(), b"a+b/=c");
    assert_eq!(grant.verifier.len(), 43);
    assert_eq!(challenge(&grant.verifier), fields["code_challenge"]);
    assert_eq!(grant.target.resource, RESOURCE);
    assert_eq!(grant.target.issuer, ISSUER);
    assert_eq!(grant.target.client_id, "client+one");
    assert_eq!(grant.target.redirect_uri, redirect);
    assert_eq!(grant.target.token_endpoint, metadata().token_endpoint);
    assert_eq!(
        pending.callback(&request).err(),
        Some(AuthorizationError::Closed)
    );
    let redacted = format!("{:?}", Secret::from("redaction probe".to_owned()));
    assert_eq!(format!("{url:?}"), redacted);
    assert_eq!(format!("{:?}", grant.verifier), redacted);
    assert_eq!(format!("{:?}", grant.code), redacted);
}

#[test]
fn concurrent_attempts_have_distinct_state_and_verifier_and_cannot_consume_each_other() {
    let now = Instant::now();
    let (first_url, mut first) = start(&metadata(), 60301, now);
    let (second_url, mut second) = start(&metadata(), 60302, now);
    let first_fields = params(&first_url);
    let second_fields = params(&second_url);
    assert_ne!(first_fields["state"], second_fields["state"]);
    assert_ne!(
        first_fields["code_challenge"],
        second_fields["code_challenge"]
    );
    let second_redirect = redirect(60302, ISSUER);
    let second_request = callback(
        &second_redirect,
        &[("state", &second_fields["state"]), ("code", "second")],
    );
    assert_eq!(
        first.callback(&second_request).err(),
        Some(AuthorizationError::Callback)
    );
    let crossed = callback(
        &second_redirect,
        &[("state", &first_fields["state"]), ("code", "first")],
    );
    assert_eq!(
        second.callback(&crossed).err(),
        Some(AuthorizationError::State)
    );
    let first_request = callback(
        &redirect(60301, ISSUER),
        &[("state", &first_fields["state"]), ("code", "first")],
    );
    assert_eq!(
        first.callback(&first_request).unwrap().code.expose(),
        b"first"
    );
    assert_eq!(
        second.callback(&second_request).unwrap().code.expose(),
        b"second"
    );
}

#[test]
fn cancellation_timeout_and_authorization_denial_are_terminal() {
    let now = Instant::now();
    for reason in ["cancel", "timeout", "deny"] {
        let (url, mut pending) = start(&metadata(), 60401, now);
        let fields = params(&url);
        let redirect = redirect(60401, ISSUER);
        let request = callback(
            &redirect,
            &[("state", &fields["state"]), ("code", "fixture")],
        );
        match reason {
            "cancel" => pending.cancel(),
            "timeout" => assert_eq!(
                pending.callback_at(&request, now + TTL).err(),
                Some(AuthorizationError::Closed)
            ),
            _ => {
                let denial = callback(
                    &redirect,
                    &[("state", &fields["state"]), ("error", "access_denied")],
                );
                assert_eq!(
                    pending.callback(&denial).err(),
                    Some(AuthorizationError::Denied)
                );
            }
        }
        assert_eq!(
            pending.callback_at(&request, now).err(),
            Some(AuthorizationError::Closed)
        );
    }
}

#[test]
fn wrong_host_path_method_duplicates_and_issuer_cannot_release_a_code() {
    let mut metadata = metadata();
    metadata.authorization_response_iss_parameter_supported = true;
    let (url, mut pending) = start(&metadata, 60501, Instant::now());
    let fields = params(&url);
    let state = &fields["state"];
    let redirect = redirect(60501, ISSUER);
    let valid = || {
        callback(
            &redirect,
            &[("state", state), ("code", "fixture"), ("iss", ISSUER)],
        )
    };
    let mut wrong_host = valid();
    wrong_host
        .headers_mut()
        .insert(HOST, "localhost:60501".parse().unwrap());
    let mut two_hosts = valid();
    two_hosts
        .headers_mut()
        .append(HOST, "127.0.0.1:60501".parse().unwrap());
    let mut wrong_path = valid();
    *wrong_path.uri_mut() = format!("/other?{}", wrong_path.uri().query().unwrap())
        .parse()
        .unwrap();
    let mut wrong_method = valid();
    *wrong_method.method_mut() = Method::POST;
    let mut absolute = valid();
    *absolute.uri_mut() = format!("{redirect}?{}", absolute.uri().query().unwrap())
        .parse()
        .unwrap();
    let duplicates = callback(
        &redirect,
        &[
            ("state", state),
            ("code", "one"),
            ("code", "two"),
            ("iss", ISSUER),
        ],
    );
    let mixed = callback(
        &redirect,
        &[
            ("state", state),
            ("code", "one"),
            ("error", "denied"),
            ("iss", ISSUER),
        ],
    );
    for request in [
        wrong_host,
        two_hosts,
        wrong_path,
        wrong_method,
        absolute,
        duplicates,
        mixed,
    ] {
        assert_eq!(
            pending.callback(&request).err(),
            Some(AuthorizationError::Callback)
        );
    }
    assert!(pending.callback(&valid()).is_ok());
    for returned_issuer in [None, Some("https://other.example.test")] {
        let (url, mut pending) = start(&metadata, 60501, Instant::now());
        let fields = params(&url);
        let mut pairs = vec![("state", fields["state"].as_str()), ("code", "fixture")];
        if let Some(issuer) = returned_issuer {
            pairs.push(("iss", issuer));
        }
        let request = callback(&redirect, &pairs);
        assert_eq!(
            pending.callback(&request).err(),
            Some(AuthorizationError::Issuer)
        );
        assert_eq!(
            pending.callback(&request).err(),
            Some(AuthorizationError::Closed)
        );
    }
}

#[test]
fn authorization_only_uses_approved_origin_and_owns_its_security_parameters() {
    for endpoint in [
        "https://other.example.test/auth",
        "https://login.example.test:444/auth",
        "http://login.example.test/auth",
        "https://login.example.test/auth?state=preexisting",
        "https://login.example.test/auth?%72edirect_uri=other",
        "https://login.example.test/auth?request_uri=other",
    ] {
        let mut metadata = metadata();
        metadata.authorization_endpoint = Url::parse(endpoint).unwrap();
        let result = PendingAuthorization::prepare(
            &metadata,
            &Url::parse(ORIGIN).unwrap(),
            &client(&metadata, "client"),
            redirect(60501, ISSUER),
            Instant::now(),
        );
        assert_eq!(result.err(), Some(AuthorizationError::Endpoint));
    }
}

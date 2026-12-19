use std::cell::RefCell;
use std::collections::VecDeque;

use navak_core::mcp::ServerName;
use serde_json::{Value, json};

use super::*;

const RESOURCE: &str = "https://mcp.example.test:8443/tenant/mcp";
const ISSUER: &str = "https://id.example.test:9443/tenant/";

fn selected(resource: &str) -> ServerSpec {
    ServerSpec::new(
        ServerName::new("selected").unwrap(),
        Transport::Http {
            url: resource.into(),
            headers: [("x-connector-header".into(), "fixture".into())].into(),
            secret_headers: vec!["Authorization".into()],
        },
    )
}

fn resource_document() -> Value {
    json!({"resource": RESOURCE, "authorization_servers": [ISSUER]})
}

fn issuer_document() -> Value {
    json!({
        "issuer": ISSUER,
        "authorization_endpoint": "https://login.example.test/authorize",
        "token_endpoint": "https://id.example.test:9443/token",
        "registration_endpoint": "https://id.example.test:9443/register",
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"]
    })
}

fn response(status: u16, data: Value) -> Response {
    http::Response::builder()
        .status(status)
        .header(
            http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )
        .body(data.to_string())
        .unwrap()
        .into()
}

async fn simulate(
    selected: &ServerSpec,
    issuer: &str,
    challenge: Option<&str>,
    replies: Vec<Response>,
) -> (Result<ConnectorMetadata, DiscoveryError>, Vec<String>) {
    simulate_with_catalog(selected, issuer, challenge, None, replies).await
}

async fn simulate_with_catalog(
    selected: &ServerSpec,
    issuer: &str,
    challenge: Option<&str>,
    catalog: Option<&CatalogResourceMetadata<'_>>,
    replies: Vec<Response>,
) -> (Result<ConnectorMetadata, DiscoveryError>, Vec<String>) {
    let replies = RefCell::new(VecDeque::from(replies));
    let requests = RefCell::new(Vec::new());
    let result = discover_with(selected, issuer, challenge, catalog, async |url| {
        requests.borrow_mut().push(String::from(url));
        Ok(replies.borrow_mut().pop_front().unwrap())
    })
    .await;
    assert!(replies.into_inner().is_empty());
    (result, requests.into_inner())
}

#[tokio::test]
async fn only_the_exact_cross_origin_metadata_location_for_this_resource_can_be_read() {
    let catalog = CatalogResourceMetadata {
        resource: RESOURCE,
        metadata_url: "https://metadata.example.test:8443/docs/selected?version=1",
    };
    let (accepted, urls) = simulate_with_catalog(
        &selected(RESOURCE),
        ISSUER,
        Some(catalog.metadata_url),
        Some(&catalog),
        vec![
            response(200, resource_document()),
            response(200, issuer_document()),
        ],
    )
    .await;
    assert!(accepted.is_ok());
    assert_eq!(urls[0], catalog.metadata_url);

    for (resource, challenge) in [
        ("https://other.example.test/mcp", catalog.metadata_url),
        (
            RESOURCE,
            "https://metadata.example.test:8443/docs/other?version=1",
        ),
        (
            RESOURCE,
            "https://metadata.example.test:8443/docs/selected?version=2",
        ),
        (
            RESOURCE,
            "https://metadata.example.test/docs/selected?version=1",
        ),
        (
            RESOURCE,
            "https://METADATA.example.test:8443/docs/selected?version=1",
        ),
        (
            RESOURCE,
            "https://unknown.example.test:8443/docs/selected?version=1",
        ),
    ] {
        let (refused, urls) = simulate_with_catalog(
            &selected(resource),
            ISSUER,
            Some(challenge),
            Some(&catalog),
            vec![],
        )
        .await;
        assert_eq!(refused.err(), Some(DiscoveryError::MetadataOrigin));
        assert!(urls.is_empty());
    }
}

#[tokio::test]
async fn catalog_exception_still_checks_the_document_resource_and_issuer_and_refuses_redirects() {
    let catalog = CatalogResourceMetadata {
        resource: RESOURCE,
        metadata_url: "https://metadata.example.test/one",
    };
    let mut other_resource = resource_document();
    other_resource["resource"] = json!("https://other.example.test/mcp");
    let mut other_issuer = resource_document();
    other_issuer["authorization_servers"] = json!(["https://other.example.test"]);
    for (reply, error) in [
        (response(200, other_resource), DiscoveryError::Resource),
        (response(200, other_issuer), DiscoveryError::Issuer),
        (response(302, Value::Null), DiscoveryError::Status(302)),
    ] {
        let (refused, urls) = simulate_with_catalog(
            &selected(RESOURCE),
            ISSUER,
            Some(catalog.metadata_url),
            Some(&catalog),
            vec![reply],
        )
        .await;
        assert_eq!(refused.err(), Some(error));
        assert_eq!(urls, [catalog.metadata_url]);
    }
    let insecure = CatalogResourceMetadata {
        resource: RESOURCE,
        metadata_url: "http://metadata.example.test/one",
    };
    let (refused, urls) = simulate_with_catalog(
        &selected(RESOURCE),
        ISSUER,
        Some(insecure.metadata_url),
        Some(&insecure),
        vec![],
    )
    .await;
    assert_eq!(refused.err(), Some(DiscoveryError::Url));
    assert!(urls.is_empty());
}

#[tokio::test]
async fn discovery_uses_only_selected_resource_and_issuer_read_locations() {
    let (result, urls) = simulate(
        &selected(RESOURCE),
        ISSUER,
        None,
        vec![
            response(404, Value::Null),
            response(200, resource_document()),
            response(404, Value::Null),
            response(404, Value::Null),
            response(200, issuer_document()),
        ],
    )
    .await;
    let metadata = result.unwrap();
    assert_eq!(metadata.resource, RESOURCE);
    assert_eq!(metadata.issuer, ISSUER);
    assert_eq!(
        metadata.authorization_endpoint.host_str(),
        Some("login.example.test")
    );
    assert_eq!(metadata.token_endpoint.port(), Some(9443));
    assert_eq!(metadata.registration_endpoint.unwrap().path(), "/register");
    assert_eq!(
        urls,
        [
            "https://mcp.example.test:8443/.well-known/oauth-protected-resource/tenant/mcp",
            "https://mcp.example.test:8443/.well-known/oauth-protected-resource",
            "https://id.example.test:9443/.well-known/oauth-authorization-server/tenant",
            "https://id.example.test:9443/.well-known/openid-configuration/tenant",
            "https://id.example.test:9443/tenant/.well-known/openid-configuration",
        ]
    );
}

#[tokio::test]
async fn missing_plain_or_lowercase_pkce_stops_before_registration() {
    for methods in [
        None,
        Some(json!(["plain"])),
        Some(json!(["s256"])),
        Some(json!([])),
    ] {
        let mut document = issuer_document();
        if let Some(methods) = methods {
            document["code_challenge_methods_supported"] = methods;
        } else {
            document
                .as_object_mut()
                .unwrap()
                .remove("code_challenge_methods_supported");
        }
        let (result, urls) = simulate(
            &selected(RESOURCE),
            ISSUER,
            None,
            vec![response(200, resource_document()), response(200, document)],
        )
        .await;
        assert_eq!(result.err(), Some(DiscoveryError::Pkce));
        assert_eq!(urls.len(), 2);
    }
}

#[tokio::test]
async fn exact_identifiers_are_checked_before_trusting_any_endpoints() {
    let mut resource = resource_document();
    resource["resource"] = json!(format!("{RESOURCE}/"));
    let (result, _) = simulate(
        &selected(RESOURCE),
        ISSUER,
        None,
        vec![response(200, resource)],
    )
    .await;
    assert_eq!(result.err(), Some(DiscoveryError::Resource));

    let mut resource = resource_document();
    resource["authorization_servers"] = json!(["https://unexpected.example.test"]);
    let (result, _) = simulate(
        &selected(RESOURCE),
        ISSUER,
        None,
        vec![response(200, resource)],
    )
    .await;
    assert_eq!(result.err(), Some(DiscoveryError::Issuer));

    let mut issuer = issuer_document();
    issuer["issuer"] = json!(ISSUER.trim_end_matches('/'));
    let (result, _) = simulate(
        &selected(RESOURCE),
        ISSUER,
        None,
        vec![response(200, resource_document()), response(200, issuer)],
    )
    .await;
    assert_eq!(result.err(), Some(DiscoveryError::Issuer));
}

#[tokio::test]
async fn resource_challenge_uses_the_https_origin_and_effective_port() {
    let resource = "https://mcp.example.test/mcp";
    for challenge in [
        "https://mcp.example.test:8443/metadata",
        "https://mcp.example.test.evil.test/metadata",
    ] {
        let (result, _) = simulate(&selected(resource), ISSUER, Some(challenge), vec![]).await;
        assert_eq!(result.err(), Some(DiscoveryError::MetadataOrigin));
    }
    let challenge = "https://MCP.example.test:443/challenge-metadata";
    let mut document = resource_document();
    document["resource"] = json!(resource);
    let (result, urls) = simulate(
        &selected(resource),
        ISSUER,
        Some(challenge),
        vec![response(200, document), response(200, issuer_document())],
    )
    .await;
    assert!(result.is_ok());
    assert_eq!(urls[0], "https://mcp.example.test/challenge-metadata");
}

#[tokio::test]
async fn bad_urls_and_disabled_servers_make_no_requests() {
    for resource in [
        "http://mcp.example.test/mcp",
        "https://mcp.example.test/mcp?key=fixture",
        "https://name:secret@mcp.example.test/mcp",
        "https://mcp.example.test/mcp#fragment",
        "https:mcp.example.test",
    ] {
        let (result, _) = simulate(&selected(resource), ISSUER, None, vec![]).await;
        assert_eq!(result.err(), Some(DiscoveryError::Url));
    }
    let mut spec = selected(RESOURCE);
    spec.enabled = false;
    let (result, _) = simulate(&spec, ISSUER, None, vec![]).await;
    assert_eq!(result.err(), Some(DiscoveryError::Connector));
}

#[tokio::test]
async fn redirects_wrong_content_types_oversized_documents_and_unsafe_endpoints_fail_closed() {
    let redirect = http::Response::builder()
        .status(307)
        .header(http::header::LOCATION, "https://unselected.example.test")
        .body(String::new())
        .unwrap()
        .into();
    let (result, _) = simulate(&selected(RESOURCE), ISSUER, None, vec![redirect]).await;
    assert_eq!(result.err(), Some(DiscoveryError::Status(307)));
    let html = http::Response::builder()
        .status(200)
        .header(http::header::CONTENT_TYPE, "text/html")
        .body(resource_document().to_string())
        .unwrap()
        .into();
    let (result, _) = simulate(&selected(RESOURCE), ISSUER, None, vec![html]).await;
    assert_eq!(result.err(), Some(DiscoveryError::Document));
    let large = response(200, json!("x".repeat(MAX_METADATA_BYTES)));
    let (result, _) = simulate(&selected(RESOURCE), ISSUER, None, vec![large]).await;
    assert_eq!(result.err(), Some(DiscoveryError::Document));
    let mut issuer = issuer_document();
    issuer["token_endpoint"] = json!("http://id.example.test/token");
    let (result, _) = simulate(
        &selected(RESOURCE),
        ISSUER,
        None,
        vec![response(200, resource_document()), response(200, issuer)],
    )
    .await;
    assert_eq!(result.err(), Some(DiscoveryError::Url));
}

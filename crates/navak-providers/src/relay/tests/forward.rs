//! Forwarding to the provider and streaming its answers back.

use std::time::Duration;

use navak_fake_llm::{Fault, KeyCheck, KeyHeader};

use super::*;
use crate::relay::{RelayConfig, RelayError};

/// An HTTP client for the tests' own requests to the relay.
pub(super) fn client() -> reqwest::Client {
    crate::net::ensure_crypto_provider();
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// A streamed Messages request body.
pub(super) const STREAM_MESSAGE: &[u8] = br#"{"model":"fake-model","max_tokens":1,"stream":true,"messages":[{"role":"user","content":"Hi"}]}"#;

fn header<'a>(record: &'a navak_fake_llm::RequestRecord, name: &str) -> Vec<&'a str> {
    record
        .headers
        .iter()
        .filter(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
        .collect()
}

#[tokio::test]
async fn relay_should_send_the_real_key_as_bearer_and_never_the_token() {
    let fake = recording_provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let token = token(&grant);
    let auth = bearer(&token);
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages?beta=true",
        &[
            ("Authorization", &auth),
            ("x-api-key", &token),
            ("Content-Type", "application/json"),
            ("anthropic-version", "2023-06-01"),
            ("anthropic-beta", "a-1,b-2"),
            ("x-claude-code-session-id", "sess-1"),
            ("User-Agent", "claude-cli/test"),
            ("Cookie", "a=b"),
            ("X-Custom", "1"),
            ("Proxy-Authorization", "Basic eA=="),
        ],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.json()["type"], "message");

    let records = fake.requests();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.key, KeyCheck::Matched(KeyHeader::Bearer));
    assert!(!record.key_elsewhere);
    assert_eq!(record.path, "/v1/messages?beta=true");
    assert_eq!(header(record, "authorization"), ["Bearer <key>"]);
    assert_eq!(header(record, "host"), [fake.addr().to_string()]);
    assert_eq!(header(record, "anthropic-beta"), ["a-1,b-2"]);
    assert_eq!(header(record, "anthropic-version"), ["2023-06-01"]);
    assert_eq!(header(record, "x-claude-code-session-id"), ["sess-1"]);
    assert_eq!(header(record, "user-agent"), ["claude-cli/test"]);
    for gone in ["x-api-key", "cookie", "x-custom", "proxy-authorization"] {
        assert!(header(record, gone).is_empty(), "{gone}");
    }
    assert!(record.body_complete);
    assert_eq!(record.body_len, MESSAGE.len() as u64);
    assert_token_never_reached(&fake, &token);
}

#[tokio::test]
async fn relay_should_send_the_real_key_as_x_api_key_when_the_provider_wants_it() {
    let fake = recording_provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease(
        &relay,
        endpoint(Compat::Anthropic, &fake.base_url(), AuthHeader::XApiKey),
    );
    let token = token(&grant);
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token))],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
    let record = &fake.requests()[0];
    assert_eq!(record.key, KeyCheck::Matched(KeyHeader::XApiKey));
    assert!(header(record, "authorization").is_empty());
    assert_eq!(header(record, "x-api-key"), ["<key>"]);
    assert_token_never_reached(&fake, &token);
}

#[tokio::test]
async fn relay_should_deliver_the_first_event_before_the_provider_sent_the_last() {
    let fake = recording_provider().await;
    fake.set_fault(
        Fault::Paced {
            events: 4,
            pause: Duration::from_millis(300),
            pad: 0,
        },
        Some(1),
    );
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let mut response = client()
        .post(format!("{}/v1/messages?beta=true", grant.base_url))
        .bearer_auth(token(&grant))
        .header("content-type", "application/json")
        .body(STREAM_MESSAGE)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"].to_str().unwrap(),
        "text/event-stream"
    );
    let first = response.chunk().await.unwrap().unwrap();
    assert!(
        String::from_utf8_lossy(&first).contains("message_start"),
        "{first:?}"
    );
    // Six events in all; at 300 ms apart the last is more than a second away.
    let sent = fake.streams().events_sent;
    assert!(
        sent < 6,
        "the relay held the stream back until {sent} events"
    );

    let mut rest = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        rest.extend_from_slice(&chunk);
    }
    let rest = String::from_utf8_lossy(&rest);
    assert_eq!(rest.matches("event: ping").count(), 4);
    assert!(rest.contains("message_stop"));
    assert_eq!(fake.streams().finished, 1);
}

#[tokio::test]
async fn relay_should_pass_provider_errors_with_the_same_body() {
    let fake = recording_provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let auth = bearer(&token(&grant));
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"context_management: Extra inputs are not permitted"}}"#;
    fake.set_fault(
        Fault::Reply {
            status: 400,
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("request-id".into(), "req_42".into()),
                ("x-should-retry".into(), "false".into()),
                ("retry-after".into(), "7".into()),
                (
                    "anthropic-ratelimit-unified-status".into(),
                    "allowed".into(),
                ),
                ("set-cookie".into(), "tracking=1".into()),
                ("x-internal-host".into(), "node-7".into()),
            ],
            body: body.to_owned(),
        },
        Some(1),
    );
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 400);
    assert_eq!(answer.body, body.as_bytes());
    assert_eq!(answer.header("request-id"), Some("req_42"));
    assert_eq!(answer.header("x-should-retry"), Some("false"));
    assert_eq!(answer.header("retry-after"), Some("7"));
    assert_eq!(
        answer.header("anthropic-ratelimit-unified-status"),
        Some("allowed")
    );
    assert_eq!(answer.header("set-cookie"), None);
    assert_eq!(answer.header("x-internal-host"), None);

    fake.set_fault(Fault::Unauthorized, Some(1));
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 401);
    assert_eq!(
        answer.json(),
        serde_json::json!({
            "type": "error",
            "error": { "type": "authentication_error", "message": "invalid key" }
        })
    );
}

#[tokio::test]
async fn relay_should_turn_a_redirect_into_502_without_following_it() {
    let fake = recording_provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    // A redirect back to the provider itself would be followed by a client that follows
    // redirects at all; the relay must not.
    let location = format!("{}/v1/messages/count_tokens", fake.base_url());
    fake.set_fault(Fault::Redirect { location }, Some(1));
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token(&grant)))],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 502);
    assert_eq!(answer.header("location"), None);
    assert_eq!(answer.header("x-should-retry"), Some("false"));
    assert!(!String::from_utf8_lossy(&answer.body).contains("count_tokens"));
    assert_eq!(fake.requests().len(), 1);
}

#[tokio::test]
async fn relay_should_refuse_a_key_bound_to_another_origin() {
    let fake = recording_provider().await;
    let other = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let endpoint = endpoint(Compat::Anthropic, &fake.base_url(), AuthHeader::Bearer);
    let foreign = key_for(&super::endpoint(
        Compat::Anthropic,
        &other.base_url(),
        AuthHeader::Bearer,
    ));
    let error = relay
        .lease(LeaseRequest {
            session: "s".to_owned(),
            endpoint,
            key: foreign,
        })
        .unwrap_err();
    assert!(matches!(error, RelayError::KeyAddressMismatch));
    assert_eq!(relay.local_addr(), None);
    assert!(fake.requests().is_empty());
    assert!(other.requests().is_empty());
}

#[tokio::test]
async fn relay_key_for_should_refuse_a_url_on_another_origin() {
    let fake = provider().await;
    let endpoint = endpoint(Compat::Anthropic, &fake.base_url(), AuthHeader::Bearer);
    let key = key_for(&endpoint);
    let entry = crate::relay::LeaseEntry::for_tests(endpoint, key);
    let same = reqwest::Url::parse(&format!("{}/v1/messages", fake.base_url())).unwrap();
    assert!(crate::relay::forward::key_for(&entry, &same).is_some());
    let port = fake.addr().port();
    for other in [
        format!("http://127.0.0.1:{}/v1/messages", port.wrapping_add(1)),
        format!("https://127.0.0.1:{port}/v1/messages"),
        format!("http://localhost:{port}/v1/messages"),
        "https://api.example.invalid/v1/messages".to_owned(),
    ] {
        let url = reqwest::Url::parse(&other).unwrap();
        assert!(
            crate::relay::forward::key_for(&entry, &url).is_none(),
            "{other}"
        );
    }
}

#[tokio::test]
async fn relay_should_pass_count_tokens_and_the_beta_query() {
    let fake = recording_provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let auth = bearer(&token(&grant));
    for target in [
        "/v1/messages/count_tokens",
        "/v1/messages/count_tokens?beta=true",
        "/v1/messages?beta=true",
    ] {
        let answer = send(
            addr(&grant),
            "POST",
            target,
            &[("Authorization", &auth)],
            MESSAGE,
        )
        .await;
        assert_eq!(answer.status, 200, "{target}");
    }
    let paths: Vec<String> = fake.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            "/v1/messages/count_tokens",
            "/v1/messages/count_tokens?beta=true",
            "/v1/messages?beta=true",
        ]
    );
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages/count_tokens",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert!(answer.json()["input_tokens"].is_u64());
}

#[tokio::test]
async fn relay_should_map_openai_responses_paths_onto_the_provider_base() {
    let fake = recording_provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    // `XApiKey` is ignored for OpenAI Responses: the key always goes as `Bearer`.
    let grant = lease(
        &relay,
        endpoint(
            Compat::OpenAiResponses,
            &fake.base_url(),
            AuthHeader::XApiKey,
        ),
    );
    let auth = bearer(&token(&grant));
    let body = br#"{"model":"fake-model","input":"Hi"}"#;
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/responses",
        &[("Authorization", &auth)],
        body,
    )
    .await;
    assert_eq!(answer.status, 200);
    assert_eq!(answer.json()["object"], "response");
    let answer = send(
        addr(&grant),
        "GET",
        "/v1/models",
        &[("Authorization", &auth)],
        b"",
    )
    .await;
    assert_eq!(answer.status, 200);
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 404);
    assert_eq!(answer.json()["error"]["type"], "not_found_error");
    let records = fake.requests();
    let paths: Vec<&str> = records.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(paths, ["/responses", "/models"]);
    assert!(
        records
            .iter()
            .all(|r| r.key == KeyCheck::Matched(KeyHeader::Bearer))
    );
}

#[tokio::test]
async fn relay_should_stream_a_chunked_request_body_through() {
    let fake = recording_provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let mut chunked = Vec::new();
    for part in MESSAGE.chunks(10) {
        chunked.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
        chunked.extend_from_slice(part);
        chunked.extend_from_slice(b"\r\n");
    }
    chunked.extend_from_slice(b"0\r\n\r\n");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        addr(&grant),
        bearer(&token(&grant))
    );
    let raw = exchange(addr(&grant), head.as_bytes(), &chunked).await;
    assert!(
        raw.starts_with(b"HTTP/1.1 200"),
        "{:?}",
        String::from_utf8_lossy(&raw)
    );
    let record = &fake.requests()[0];
    assert!(record.body_complete);
    assert_eq!(record.body.as_deref(), std::str::from_utf8(MESSAGE).ok());
}

#[tokio::test]
async fn relay_should_answer_502_when_the_provider_is_unreachable() {
    // A port that was just free; nothing listens there now.
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        probe.local_addr().unwrap().port()
    };
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease(
        &relay,
        endpoint(
            Compat::Anthropic,
            &format!("http://127.0.0.1:{port}"),
            AuthHeader::Bearer,
        ),
    );
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token(&grant)))],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 502);
    assert_eq!(answer.header("x-should-retry"), Some("true"));
    assert_eq!(answer.json()["error"]["type"], "api_error");
}

//! The checks every request passes before anything is forwarded.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};

use super::*;
use crate::relay::{RelayConfig, RelayError};

#[tokio::test]
async fn relay_should_answer_an_allowed_request_with_a_valid_token() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let auth = bearer(&token(&grant));
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages?beta=true",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
    assert_eq!(grant.base_url, format!("http://{}", addr(&grant)));
    assert!(grant.base_url.starts_with("http://127.0.0.1:"));
}

#[tokio::test]
async fn relay_should_refuse_an_unknown_or_missing_token_with_401() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let other = Relay::new(RelayConfig::default()).unwrap();
    let foreign = lease_on(&other, &fake);
    let real = token(&grant);
    let mut wrong = real.clone();
    wrong.pop();
    wrong.push(if real.ends_with('0') { '1' } else { '0' });
    for headers in [
        vec![],
        vec![("Authorization", bearer(&wrong))],
        vec![("x-api-key", wrong.clone())],
        vec![("Authorization", bearer(&token(&foreign)))],
        vec![("Authorization", format!("Basic {real}"))],
        vec![("Authorization", real.clone())],
        vec![("Cookie", format!("token={real}"))],
    ] {
        let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
        let answer = send(addr(&grant), "POST", "/v1/messages", &headers, MESSAGE).await;
        assert_eq!(answer.status, 401, "{headers:?}");
        assert_eq!(answer.header("content-type"), Some("application/json"));
        let json = answer.json();
        assert_eq!(json["type"], "error");
        assert_eq!(json["error"]["type"], "authentication_error");
    }
    // A request in the query string is not a token either, and is refused before that.
    let answer = send(
        addr(&grant),
        "POST",
        &format!("/v1/messages?key={real}"),
        &[],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 400);
}

#[tokio::test]
async fn relay_should_refuse_a_foreign_host_with_421() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let port = addr(&grant).port();
    let auth = bearer(&token(&grant));
    let hosts = [
        "evil.example".to_owned(),
        format!("evil.example:{port}"),
        format!("localhost:{port}"),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        "127.0.0.1".to_owned(),
        format!("[::1]:{port}"),
        format!("127.0.0.2:{port}"),
        String::new(),
    ];
    for host in &hosts {
        let answer = send(
            addr(&grant),
            "POST",
            "/v1/messages",
            &[("Host", host), ("Authorization", &auth)],
            MESSAGE,
        )
        .await;
        assert_eq!(answer.status, 421, "{host}");
    }
    // A second Host header, even a right one, and an absolute request line naming another
    // authority.
    let good = format!("127.0.0.1:{port}");
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[
            ("Host", &good),
            ("Host", "evil.example"),
            ("Authorization", &auth),
        ],
        MESSAGE,
    )
    .await;
    assert!(
        answer.status == 421 || answer.status == 400,
        "{}",
        answer.status
    );
    let answer = send(
        addr(&grant),
        "POST",
        "http://evil.example/v1/messages",
        &[("Host", &good), ("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 421);
    // The right one passes.
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Host", &good), ("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn relay_should_answer_404_outside_the_path_list() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let auth = bearer(&token(&grant));
    for (method, path) in [
        ("GET", "/"),
        ("GET", "/v1/messages"),
        ("PUT", "/v1/messages"),
        ("DELETE", "/v1/messages"),
        ("POST", "/v1/messages/"),
        ("POST", "/v1/messages/batches"),
        ("POST", "/v1/complete"),
        ("POST", "/v1/%6Dessages"),
        ("POST", "/responses"),
        ("GET", "/api/hello"),
        // In the list, but only for OpenAI Responses leases; this lease is Anthropic.
        ("GET", "/v1/models"),
        ("POST", "/v1/responses"),
    ] {
        let answer = send(addr(&grant), method, path, &[("Authorization", &auth)], b"").await;
        assert_eq!(answer.status, 404, "{method} {path}");
        assert_eq!(answer.json()["error"]["type"], "not_found_error");
    }
}

#[tokio::test]
async fn relay_should_answer_options_without_cors_headers() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let auth = bearer(&token(&grant));
    for path in ["/v1/messages", "/", "*"] {
        let answer = send(
            addr(&grant),
            "OPTIONS",
            path,
            &[
                ("Origin", "http://evil.example"),
                ("Access-Control-Request-Method", "POST"),
                ("Access-Control-Request-Headers", "authorization, x-api-key"),
                ("Authorization", &auth),
            ],
            b"",
        )
        .await;
        assert_ne!(answer.status / 100, 2, "{path}");
        let cors: Vec<&(String, String)> = answer
            .headers
            .iter()
            .filter(|(n, _)| n.starts_with("access-control-") || n == "allow")
            .collect();
        assert!(cors.is_empty(), "{path}: {cors:?}");
    }
    // A plain request from a page carries an Origin and still gets no CORS header.
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Origin", "http://evil.example"), ("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert!(
        answer
            .headers
            .iter()
            .all(|(n, _)| !n.starts_with("access-control-"))
    );
}

#[tokio::test]
async fn relay_should_refuse_a_query_other_than_beta_true_with_400() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let auth = bearer(&token(&grant));
    for query in ["foo=1", "beta=true&foo=1", "beta=false", "", "beta=true&"] {
        let answer = send(
            addr(&grant),
            "POST",
            &format!("/v1/messages?{query}"),
            &[("Authorization", &auth)],
            MESSAGE,
        )
        .await;
        assert_eq!(answer.status, 400, "{query:?}");
        assert_eq!(answer.json()["error"]["type"], "invalid_request_error");
    }
    for target in ["/v1/messages", "/v1/messages?beta=true"] {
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
}

#[tokio::test]
async fn relay_should_refuse_a_token_after_its_lease_is_dropped() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let RelayGrant { token, lease, .. } = lease_on(&relay, &fake);
    let keep = lease_on(&relay, &fake);
    let auth = bearer(token.expose_str().unwrap());
    let relay_addr = lease.addr();
    let answer = send(
        relay_addr,
        "POST",
        "/v1/messages",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
    drop(lease);
    for headers in [
        [("Authorization", auth.as_str())],
        [("x-api-key", token.expose_str().unwrap())],
    ] {
        let answer = send(relay_addr, "POST", "/v1/messages", &headers, MESSAGE).await;
        assert_eq!(answer.status, 401);
    }
    assert_eq!(relay.lease_count(), 1);
    // The other lease is untouched.
    let other = bearer(&super::token(&keep));
    let answer = send(
        relay_addr,
        "POST",
        "/v1/messages",
        &[("Authorization", &other)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn relay_should_refuse_two_different_tokens_in_both_headers() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let first = lease_on(&relay, &fake);
    let second = lease_on(&relay, &fake);
    let (a, b) = (token(&first), token(&second));
    let auth_a = bearer(&a);
    let answer = send(
        addr(&first),
        "POST",
        "/v1/messages",
        &[("Authorization", &auth_a), ("x-api-key", &b)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 401);
    // Two of the same header, each valid, are just as ambiguous.
    let auth_b = bearer(&b);
    let answer = send(
        addr(&first),
        "POST",
        "/v1/messages",
        &[("Authorization", &auth_a), ("Authorization", &auth_b)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 401);
    // The same token in both is fine, and so is either header alone.
    for headers in [
        vec![
            ("Authorization", auth_a.as_str()),
            ("x-api-key", a.as_str()),
        ],
        vec![("x-api-key", a.as_str())],
        vec![("Authorization", auth_b.as_str())],
    ] {
        let answer = send(addr(&first), "POST", "/v1/messages", &headers, MESSAGE).await;
        assert_eq!(answer.status, 200, "{headers:?}");
    }
}

#[tokio::test]
async fn relay_should_answer_hello_locally_with_a_token() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let auth = bearer(&token(&grant));
    let answer = send(
        addr(&grant),
        "HEAD",
        "/api/hello",
        &[("Authorization", &auth)],
        b"",
    )
    .await;
    assert_eq!(answer.status, 200);
    let answer = send(addr(&grant), "HEAD", "/api/hello", &[], b"").await;
    assert_eq!(answer.status, 401);
}

#[tokio::test]
async fn relay_debug_output_should_not_show_the_token_or_the_key() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let token = token(&grant);
    let digits = &token[crate::relay::token::PREFIX.len()..];
    let outputs = [
        format!("{grant:?}"),
        format!("{grant:#?}"),
        format!("{:?}", grant.lease),
        format!("{relay:?}"),
    ];
    for text in &outputs {
        assert!(!text.contains(digits), "{text}");
        assert!(!text.contains(KEY), "{text}");
    }

    // A key bound to another origin: the lease is refused, and the error does not show the
    // key either.
    let endpoint = endpoint(
        Compat::Anthropic,
        "https://api.example.invalid",
        AuthHeader::Bearer,
    );
    let elsewhere = endpoint_key_elsewhere();
    let error = relay
        .lease(LeaseRequest {
            session: "s".to_owned(),
            endpoint,
            key: elsewhere,
        })
        .unwrap_err();
    assert!(matches!(error, RelayError::KeyAddressMismatch));
    for text in [format!("{error:?}"), error.to_string()] {
        assert!(!text.contains(KEY), "{text}");
    }
    let request = LeaseRequest {
        session: "s".to_owned(),
        endpoint: super::endpoint(
            Compat::Anthropic,
            "https://a.example.invalid",
            AuthHeader::Bearer,
        ),
        key: endpoint_key_elsewhere(),
    };
    assert!(!format!("{request:?}").contains(KEY));
}

fn endpoint_key_elsewhere() -> BoundKey {
    key_for(&endpoint(
        Compat::Anthropic,
        "https://other.example.invalid",
        AuthHeader::Bearer,
    ))
}

#[tokio::test]
async fn relay_should_close_its_port_after_the_idle_time_and_reopen_on_the_next_lease() {
    let fake = provider().await;
    let relay =
        Relay::new(RelayConfig::default().with_idle_shutdown(Duration::from_millis(200))).unwrap();
    assert_eq!(relay.local_addr(), None);
    let grant = lease_on(&relay, &fake);
    let first = addr(&grant);
    assert_eq!(relay.local_addr(), Some(first));
    // An open keep-alive connection must not keep the relay up either.
    let mut idle_client = TcpStream::connect(first).await.unwrap();
    drop(grant);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while relay.local_addr().is_some() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the relay kept its port"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let refused = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(first)).await;
    assert!(matches!(refused, Ok(Err(_))), "{refused:?}");
    let mut buf = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(5), idle_client.read(&mut buf)).await;
    assert!(matches!(read, Ok(Ok(0) | Err(_))), "{read:?}");

    let again = lease_on(&relay, &fake);
    let auth = bearer(&token(&again));
    let answer = send(
        addr(&again),
        "POST",
        "/v1/messages",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn relay_should_keep_its_port_while_a_lease_is_held() {
    let fake = provider().await;
    let relay =
        Relay::new(RelayConfig::default().with_idle_shutdown(Duration::from_millis(100))).unwrap();
    let first = lease_on(&relay, &fake);
    let second = lease_on(&relay, &fake);
    assert_eq!(addr(&first), addr(&second));
    drop(first);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(relay.local_addr(), Some(addr(&second)));
}

#[tokio::test]
async fn relay_should_close_a_connection_from_another_loopback_address_unanswered() {
    let fake = provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.2:0".parse().unwrap()).unwrap();
    let mut stream = socket.connect(addr(&grant)).await.unwrap();
    let head = format!(
        "HEAD /api/hello HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",
        addr(&grant),
        bearer(&token(&grant))
    );
    // The write may already fail when the relay has closed the socket.
    let _ = stream.write_all(head.as_bytes()).await;
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut raw)).await;
    assert!(raw.is_empty(), "{:?}", String::from_utf8_lossy(&raw));
}

#[test]
fn relay_lease_should_need_a_runtime() {
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let endpoint = endpoint(
        Compat::Anthropic,
        "https://api.example.invalid",
        AuthHeader::Bearer,
    );
    let key = key_for(&endpoint);
    let error = relay
        .lease(LeaseRequest {
            session: "s".to_owned(),
            endpoint,
            key,
        })
        .unwrap_err();
    assert!(matches!(error, RelayError::NoRuntime));
}

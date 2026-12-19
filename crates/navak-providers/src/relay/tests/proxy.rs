//! Proxies towards the provider. The proxy variables are read from the process environment
//! when the relay builds its clients, so the requests run in a child copy of the test
//! binary with its own environment.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use navak_fake_llm::{ProxyOptions, RecordingProxy};

use super::*;
use crate::relay::RelayConfig;

#[test]
fn relay_should_use_the_environment_proxy_only_for_https_to_another_computer() {
    // The proxy lives in the parent, so its log survives the child.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let proxy = runtime
        .block_on(RecordingProxy::start(ProxyOptions::default()))
        .unwrap();
    run_child(
        "relay::tests::proxy::child_relay_requests_through_proxy_settings",
        &[
            ("HTTPS_PROXY", proxy.url()),
            ("ALL_PROXY", proxy.url()),
            ("HTTP_PROXY", proxy.url()),
        ],
    );
    // Exactly one request reached the proxy: the `https` one to a name that is not this
    // computer, which shows the variables were read. The plain `http` and the loopback
    // requests went direct.
    let records = proxy.requests();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].method, "CONNECT");
    assert_eq!(records[0].target, "api.example.invalid:443");
    assert!(!records[0].allowed);
}

#[tokio::test]
async fn child_relay_requests_through_proxy_settings() {
    if !is_child() {
        return;
    }
    let relay = Relay::new(RelayConfig::default()).unwrap();

    // Plain http to loopback: answered by the provider itself.
    let fake = recording_provider().await;
    let grant = lease_on(&relay, &fake);
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token(&grant)))],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
    assert_eq!(fake.requests().len(), 1);

    // https to loopback: goes direct to a plain listener, and the handshake fails there.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&connections);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::Relaxed);
            drop(stream);
        }
    });
    let grant = lease(
        &relay,
        endpoint(
            Compat::Anthropic,
            &format!("https://127.0.0.1:{port}"),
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
    assert!(connections.load(Ordering::Relaxed) >= 1);

    // https to a name: sent to the proxy, which refuses the CONNECT.
    let grant = lease(
        &relay,
        endpoint(
            Compat::Anthropic,
            "https://api.example.invalid",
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
}

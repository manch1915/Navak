//! Limits, timeouts and cancellation.

use std::time::{Duration, Instant};

use navak_fake_llm::{FakeLlm, Fault};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::forward::{STREAM_MESSAGE, client};
use super::*;
use crate::relay::RelayConfig;

/// Waits up to five seconds for `done`.
async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn paced(fake: &FakeLlm, events: u64, pause: Duration, pad: usize, times: u32) {
    fake.set_fault(Fault::Paced { events, pause, pad }, Some(times));
}

/// Starts a streamed request and returns the answer once its headers are in.
async fn open_stream(grant: &RelayGrant) -> reqwest::Response {
    client()
        .post(format!("{}/v1/messages", grant.base_url))
        .bearer_auth(token(grant))
        .header("content-type", "application/json")
        .body(STREAM_MESSAGE)
        .send()
        .await
        .unwrap()
}

/// Reads the rest of a stream; `Err` when it broke off.
async fn read_rest(response: &mut reqwest::Response) -> Result<usize, reqwest::Error> {
    let mut total = 0;
    while let Some(chunk) = response.chunk().await? {
        total += chunk.len();
    }
    Ok(total)
}

fn small_body_config() -> RelayConfig {
    RelayConfig {
        max_request_body: 1024,
        ..RelayConfig::default()
    }
}

#[tokio::test]
async fn relay_should_refuse_a_declared_body_over_the_limit_without_asking_the_provider() {
    let fake = recording_provider().await;
    let relay = Relay::new(small_body_config()).unwrap();
    let grant = lease_on(&relay, &fake);
    let body = vec![b'x'; 4096];
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token(&grant)))],
        &body,
    )
    .await;
    assert_eq!(answer.status, 413);
    assert_eq!(answer.json()["error"]["type"], "request_too_large");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(fake.requests().is_empty(), "{:?}", fake.requests());
    // Up to the limit is fine.
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token(&grant)))],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn relay_should_cut_a_streamed_body_at_the_limit_so_the_provider_never_gets_it_whole() {
    let fake = recording_provider().await;
    let relay = Relay::new(small_body_config()).unwrap();
    let grant = lease_on(&relay, &fake);
    let mut chunked = Vec::new();
    for _ in 0..8 {
        chunked.extend_from_slice(b"200\r\n");
        chunked.extend_from_slice(&[b'x'; 0x200]);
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
        raw.starts_with(b"HTTP/1.1 413"),
        "{:?}",
        String::from_utf8_lossy(&raw)
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    for record in fake.requests() {
        assert!(!record.body_complete, "the provider got a whole body");
        assert!(record.body_len <= 1024, "{}", record.body_len);
    }
    assert_eq!(grant.lease.stats().client_errors, 1);
}

#[tokio::test]
async fn relay_should_refuse_the_33rd_request_in_flight_with_429() {
    let fake = recording_provider().await;
    paced(&fake, 10_000, Duration::from_millis(50), 0, 32);
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let mut open = Vec::new();
    for _ in 0..32 {
        let response = open_stream(&grant).await;
        assert_eq!(response.status(), 200);
        open.push(response);
    }
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token(&grant)))],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 429);
    assert_eq!(answer.header("retry-after"), Some("1"));
    assert_eq!(answer.json()["error"]["type"], "rate_limit_error");
    assert_eq!(fake.requests().len(), 32);
    assert_eq!(grant.lease.stats().in_flight, 32);

    // One stream ends, one place frees up.
    drop(open.pop());
    eventually("a free place", || grant.lease.stats().in_flight == 31).await;
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token(&grant)))],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
    // The limit is per lease: another lease on the same relay is not held up.
    let other = lease_on(&relay, &fake);
    let answer = send(
        addr(&other),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token(&other)))],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn relay_should_close_the_provider_stream_when_the_client_leaves() {
    let fake = recording_provider().await;
    paced(&fake, 10_000, Duration::from_millis(20), 0, 1);
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let mut response = open_stream(&grant).await;
    assert!(response.chunk().await.unwrap().is_some());
    assert_eq!(fake.streams().dropped, 0);
    drop(response);
    eventually("the provider side to close", || fake.streams().dropped == 1).await;
    assert_eq!(fake.streams().finished, 0);
    eventually("the place to free up", || {
        grant.lease.stats().in_flight == 0
    })
    .await;
}

#[tokio::test]
async fn relay_should_cut_a_stream_in_flight_when_the_lease_is_dropped() {
    let fake = recording_provider().await;
    paced(&fake, 10_000, Duration::from_millis(20), 0, 1);
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let RelayGrant {
        base_url,
        token,
        lease,
    } = lease_on(&relay, &fake);
    let mut response = client()
        .post(format!("{base_url}/v1/messages"))
        .bearer_auth(token.expose_str().unwrap())
        .body(STREAM_MESSAGE)
        .send()
        .await
        .unwrap();
    assert!(response.chunk().await.unwrap().is_some());
    drop(lease);
    let rest = tokio::time::timeout(Duration::from_secs(5), read_rest(&mut response))
        .await
        .expect("the stream went on after the lease was dropped");
    assert!(rest.is_err(), "the stream ended as if complete: {rest:?}");
    eventually("the provider side to close", || fake.streams().dropped == 1).await;
    assert_eq!(fake.streams().finished, 0);
}

#[tokio::test]
async fn relay_should_cut_a_request_waiting_for_headers_when_the_lease_is_dropped() {
    let fake = recording_provider().await;
    fake.set_fault(Fault::Hang, Some(1));
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let RelayGrant { token, lease, .. } = lease_on(&relay, &fake);
    let relay_addr = lease.addr();
    let auth = bearer(token.expose_str().unwrap());
    let waiting = tokio::spawn(async move {
        send(
            relay_addr,
            "POST",
            "/v1/messages",
            &[("Authorization", &auth)],
            MESSAGE,
        )
        .await
    });
    eventually("the request to reach the provider", || {
        !fake.requests().is_empty()
    })
    .await;
    drop(lease);
    let answer = tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .expect("the request kept waiting after the lease was dropped")
        .unwrap();
    assert_eq!(answer.status, 401);
}

#[tokio::test]
async fn relay_should_answer_504_when_the_provider_sends_no_headers_in_time() {
    let fake = recording_provider().await;
    fake.set_fault(Fault::Hang, Some(1));
    let config = RelayConfig {
        headers_timeout: Duration::from_millis(300),
        ..RelayConfig::default()
    };
    let relay = Relay::new(config).unwrap();
    let grant = lease_on(&relay, &fake);
    let started = Instant::now();
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&token(&grant)))],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 504);
    assert_eq!(answer.header("x-should-retry"), Some("true"));
    assert_eq!(answer.json()["error"]["type"], "timeout_error");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn relay_should_cut_a_stream_that_stays_silent_too_long() {
    let fake = recording_provider().await;
    paced(&fake, 3, Duration::from_secs(3), 0, 1);
    let config = RelayConfig {
        stream_idle_timeout: Duration::from_millis(300),
        ..RelayConfig::default()
    };
    let relay = Relay::new(config).unwrap();
    let grant = lease_on(&relay, &fake);
    let mut response = open_stream(&grant).await;
    assert!(response.chunk().await.unwrap().is_some());
    let started = Instant::now();
    let rest = read_rest(&mut response).await;
    assert!(rest.is_err(), "{rest:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn relay_should_not_read_ahead_of_a_client_that_stops_reading() {
    let fake = recording_provider().await;
    // 100 000 events of 64 KiB: far more than any buffer between the two sockets.
    paced(&fake, 100_000, Duration::ZERO, 64 * 1024, 1);
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let mut stream = TcpStream::connect(addr(&grant)).await.unwrap();
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nContent-Length: {}\r\n\r\n",
        addr(&grant),
        bearer(&token(&grant)),
        STREAM_MESSAGE.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(STREAM_MESSAGE).await.unwrap();
    let mut first = [0u8; 256];
    let _ = stream.read(&mut first).await.unwrap();
    // The client now stops reading. The provider's side fills the buffers on the way and
    // then must stall.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let early = fake.streams().events_sent;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let late = fake.streams().events_sent;
    println!("events sent while the client did not read: {early} then {late}");
    assert_eq!(early, late, "the relay kept reading from the provider");
    // 512 events are 32 MiB: socket and HTTP buffers on loopback stay well below that.
    assert!(late < 512, "{late} events of 64 KiB were read ahead");
    drop(stream);
    eventually("the provider side to close", || fake.streams().dropped == 1).await;
}

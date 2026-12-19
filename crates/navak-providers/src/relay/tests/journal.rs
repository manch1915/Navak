//! The log lines and the lease counters.

use std::fmt::{self, Write as _};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use navak_fake_llm::Fault;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

use super::forward::{STREAM_MESSAGE, client};
use super::*;
use crate::relay::RelayConfig;

/// Writes every event and span field, from any crate and at any level, into one text.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<String>>);

impl Capture {
    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }
}

struct Fields<'a>(&'a mut String);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let mut text = self.0.lock().unwrap();
        span.record(&mut Fields(&mut text));
        text.push('\n');
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, values: &Record<'_>) {
        let mut text = self.0.lock().unwrap();
        values.record(&mut Fields(&mut text));
        text.push('\n');
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut text = self.0.lock().unwrap();
        let _ = write!(text, "{} ", event.metadata().target());
        event.record(&mut Fields(&mut text));
        text.push('\n');
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

#[test]
fn relay_journal_should_hold_neither_the_key_nor_a_token() {
    run_child("relay::tests::journal::child_journal_without_secrets", &[]);
}

/// Runs requests of every kind with a capturing subscriber installed for the whole process,
/// so events from every thread and every crate are seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_journal_without_secrets() {
    if !is_child() {
        return;
    }
    let capture = Capture::default();
    tracing::subscriber::set_global_default(capture.clone()).unwrap();

    let fake = recording_provider().await;
    let config = RelayConfig {
        max_request_body: 1024,
        ..RelayConfig::default()
    };
    let relay = Relay::new(config).unwrap();
    let grant = lease_on(&relay, &fake);
    let token = token(&grant);
    let auth = bearer(&token);
    let mut wrong = token.clone();
    wrong.pop();
    wrong.push(if token.ends_with('a') { 'b' } else { 'a' });

    // Forwarded and answered.
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages?beta=true",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
    // A stream read to the end, and one the client leaves.
    fake.set_fault(
        Fault::Paced {
            events: 2,
            pause: Duration::from_millis(10),
            pad: 0,
        },
        Some(2),
    );
    let mut response = client()
        .post(format!("{}/v1/messages", grant.base_url))
        .bearer_auth(&token)
        .body(STREAM_MESSAGE)
        .send()
        .await
        .unwrap();
    while response.chunk().await.unwrap().is_some() {}
    let mut response = client()
        .post(format!("{}/v1/messages", grant.base_url))
        .bearer_auth(&token)
        .body(STREAM_MESSAGE)
        .send()
        .await
        .unwrap();
    let _ = response.chunk().await;
    drop(response);
    // The provider's own error.
    fake.set_fault(Fault::Unauthorized, Some(1));
    send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("x-api-key", &token)],
        MESSAGE,
    )
    .await;
    // Refusals: a wrong token, tokens where a client should not put them, a body too big.
    send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &bearer(&wrong))],
        MESSAGE,
    )
    .await;
    send(
        addr(&grant),
        "POST",
        &format!("/v1/messages?key={token}"),
        &[],
        MESSAGE,
    )
    .await;
    send(
        addr(&grant),
        "POST",
        &format!("/{token}"),
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    send(
        addr(&grant),
        "GET",
        "/v1/messages",
        &[("Host", &token)],
        b"",
    )
    .await;
    send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &auth)],
        &[b'x'; 4096],
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let text = capture.text();
    let digits = &token[crate::relay::token::PREFIX.len()..];
    assert!(!text.contains(KEY), "the key is in the log:\n{text}");
    assert!(!text.contains(digits), "the token is in the log:\n{text}");
    let wrong_digits = &wrong[crate::relay::token::PREFIX.len()..];
    assert!(
        !text.contains(wrong_digits),
        "a presented token is in the log:\n{text}"
    );
    // The HTTP client's own debug lines name the provider's host and port; the relay's
    // lines do not name the provider at all.
    let port = fake.addr().port().to_string();
    let relay_lines: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("navak_providers"))
        .collect();
    assert!(
        relay_lines.iter().all(|line| !line.contains(&port)),
        "the provider's address is in the relay's lines:\n{relay_lines:#?}"
    );
    // The capture did see the relay's lines.
    let id = grant.lease.id();
    assert!(text.contains(&format!("lease={id} ")), "{text}");
    assert!(text.contains("session=\"session-1\""), "{text}");
    assert!(text.contains("path=\"/v1/messages\" status=200"), "{text}");
    assert!(text.contains("status=401"), "{text}");
    assert!(text.contains("error=\"client_gone\""), "{text}");
    assert!(text.contains("error=\"body_limit\""), "{text}");
    assert!(text.contains("path=\"other\""), "{text}");
}

#[tokio::test]
async fn relay_lease_stats_should_count_requests_bytes_and_statuses() {
    let fake = recording_provider().await;
    let relay = Relay::new(RelayConfig::default()).unwrap();
    let grant = lease_on(&relay, &fake);
    let auth = bearer(&token(&grant));
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 200);
    fake.set_fault(Fault::Unavailable, Some(1));
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/messages",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 503);
    let answer = send(
        addr(&grant),
        "POST",
        "/v1/complete",
        &[("Authorization", &auth)],
        MESSAGE,
    )
    .await;
    assert_eq!(answer.status, 404);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let stats = grant.lease.stats();
    assert_eq!(stats.requests, 2);
    assert_eq!(stats.in_flight, 0);
    assert_eq!(stats.ok, 1);
    assert_eq!(stats.server_errors, 1);
    // The unknown path was refused before its token was looked at: no lease to count it on.
    assert_eq!(stats.client_errors, 0);
    assert_eq!(stats.bytes_up, 2 * MESSAGE.len() as u64);
    assert!(stats.bytes_down > 0);
}

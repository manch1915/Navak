//! Tests of the relay. They talk to it over loopback only; the provider side is a fake
//! server on loopback too.

#[cfg(target_os = "linux")]
#[path = "../../../tests/support/linux_command.rs"]
mod linux_command;
#[cfg(target_os = "linux")]
use linux_command::command;
#[cfg(windows)]
use navak_win::spawn::command;

mod checks;
mod forward;
mod journal;
mod limits;
mod proxy;

use std::net::SocketAddr;
use std::time::Duration;

use navak_fake_llm::{FakeLlm, Options};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::{LeaseRequest, Relay, RelayGrant};
use crate::address::{AddressPolicy, ApiUrl};
use crate::key::BoundKey;
use crate::net::Endpoint;
use crate::{AuthHeader, Compat, Secret};

/// The provider key the tests hand to the relay.
pub(super) const KEY: &str = "sk-relay-test-real-key-0123456789abcdef";

/// One answer as read off the socket.
#[derive(Debug)]
pub(super) struct Answer {
    pub(super) status: u16,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

impl Answer {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub(super) fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// Sends one request with `Connection: close` and reads the whole answer. A `Host` header
/// naming the relay is added unless `headers` has one; `Content-Length` is added for a body.
pub(super) async fn send(
    addr: SocketAddr,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Answer {
    let mut head = format!("{method} {target} HTTP/1.1\r\n");
    if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("host")) {
        head.push_str(&format!("Host: {addr}\r\n"));
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() || method == "POST" {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    let raw = exchange(addr, head.as_bytes(), body).await;
    parse(&raw).unwrap_or_else(|| panic!("no HTTP answer: {:?}", String::from_utf8_lossy(&raw)))
}

/// Writes `head` and `body` and reads until the server closes.
pub(super) async fn exchange(addr: SocketAddr, head: &[u8], body: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(head).await.unwrap();
    stream.write_all(body).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
        .await
        .expect("the relay did not close the connection")
        .ok();
    raw
}

fn parse(raw: &[u8]) -> Option<Answer> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..end]).ok()?;
    let mut lines = head.split("\r\n");
    let status = lines.next()?.split(' ').nth(1)?.parse().ok()?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let rest = &raw[end + 4..];
    let chunked = headers
        .iter()
        .any(|(n, v)| n == "transfer-encoding" && v.eq_ignore_ascii_case("chunked"));
    let body = if chunked {
        dechunk(rest)
    } else {
        rest.to_vec()
    };
    Some(Answer {
        status,
        headers,
        body,
    })
}

fn dechunk(mut rest: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    while let Some(line_end) = rest.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&rest[..line_end])
            .ok()
            .and_then(|s| usize::from_str_radix(s.trim(), 16).ok())
            .unwrap_or(0);
        rest = &rest[line_end + 2..];
        if size == 0 || rest.len() < size {
            break;
        }
        body.extend_from_slice(&rest[..size]);
        rest = rest.get(size + 2..).unwrap_or_default();
    }
    body
}

pub(super) fn api(url: &str) -> ApiUrl {
    ApiUrl::parse(url, AddressPolicy::default()).unwrap()
}

pub(super) fn endpoint(compat: Compat, url: &str, auth: AuthHeader) -> Endpoint {
    Endpoint::new(compat, api(url)).with_auth(auth)
}

pub(super) fn key_for(endpoint: &Endpoint) -> BoundKey {
    BoundKey::entered_for(endpoint, Secret::from(KEY.to_owned())).unwrap()
}

/// A lease for `endpoint` with the test key.
pub(super) fn lease(relay: &Relay, endpoint: Endpoint) -> RelayGrant {
    let key = key_for(&endpoint);
    relay
        .lease(LeaseRequest {
            session: "session-1".to_owned(),
            endpoint,
            key,
        })
        .unwrap()
}

/// A fake provider on loopback that expects [`KEY`].
pub(super) async fn provider() -> FakeLlm {
    FakeLlm::start(Options {
        key: Some(KEY.to_owned()),
        ..Options::default()
    })
    .await
    .unwrap()
}

/// A fake provider that expects [`KEY`] and keeps request bodies, so a test can search
/// everything it received.
pub(super) async fn recording_provider() -> FakeLlm {
    FakeLlm::start(Options {
        key: Some(KEY.to_owned()),
        record_bodies: true,
        ..Options::default()
    })
    .await
    .unwrap()
}

/// Fails when `token` shows up anywhere in what `fake` received: path, header values or
/// body. Only the key is masked in the fake's log, so a forwarded token would be there.
pub(super) fn assert_token_never_reached(fake: &FakeLlm, token: &str) {
    let seen = format!("{:?}", fake.requests());
    let digits = &token[crate::relay::token::PREFIX.len()..];
    assert!(
        !seen.contains(digits),
        "the token reached the provider: {seen}"
    );
}

pub(super) fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// A lease on `fake` as an Anthropic provider with the key in `Authorization: Bearer`.
pub(super) fn lease_on(relay: &Relay, fake: &FakeLlm) -> RelayGrant {
    lease(
        relay,
        endpoint(Compat::Anthropic, &fake.base_url(), AuthHeader::Bearer),
    )
}

/// The smallest Messages request body.
pub(super) const MESSAGE: &[u8] =
    br#"{"model":"fake-model","max_tokens":1,"messages":[{"role":"user","content":"Hi"}]}"#;

pub(super) fn token(grant: &RelayGrant) -> String {
    grant.token.expose_str().unwrap().to_owned()
}

pub(super) fn addr(grant: &RelayGrant) -> SocketAddr {
    grant.lease.addr()
}

/// Set in a child copy of the test binary; a child-only test runs only when it is present.
const CHILD: &str = "NAVAK_RELAY_TEST_CHILD";

/// Proxy variables, cleared in every child so the owner's environment plays no part.
const PROXY_VARS: [&str; 8] = [
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// Runs `test` (its full path) in a child copy of this test binary, with every proxy
/// variable cleared and then `env` set, and fails when the child fails. Process-wide state
/// (the global log subscriber, the environment) is set up only in the child.
pub(super) fn run_child(test: &str, env: &[(&str, String)]) {
    let mut command = command(std::env::current_exe().unwrap());
    command.args([test, "--exact", "--nocapture", "--test-threads=1"]);
    for name in PROXY_VARS {
        command.env_remove(name);
    }
    command.env(CHILD, "1");
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "child {test} failed:
{stdout}
{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // A filter that matched nothing would pass silently.
    assert!(
        stdout.contains("1 passed"),
        "child {test} did not run:
{stdout}"
    );
}

/// Whether this process is a child started by [`run_child`].
pub(super) fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

//! Proxy and secret-prefix variables are read from the process environment. Each check runs
//! in a child copy of this test binary with its own environment, so no test changes the
//! environment of a process other tests share.

#![allow(clippy::unwrap_used, reason = "test helpers")]

use crate::common;
#[cfg(target_os = "linux")]
#[path = "../support/linux_command.rs"]
mod linux_command;
#[cfg(target_os = "linux")]
use linux_command::command;
#[cfg(windows)]
use navak_win::spawn::command;

use std::time::Duration;

use common::{ANTHROPIC_OK, Fake, Mode, Reply};
use navak_providers::{
    AddressPolicy, ApiUrl, BoundKey, CheckOutcome, Compat, Endpoint, NetClient, ProviderKeys,
    SECRET_PREFIX_ENV, Secret,
};

/// Set in the child; the child half of a test runs only when it is present.
const CHILD: &str = "NAVAK_PROVIDERS_TEST_CHILD";
/// The proxy's port, passed to the child.
const PROXY_PORT: &str = "NAVAK_PROVIDERS_TEST_PROXY_PORT";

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

/// `test` as the harness names it: prefixed with this file's module in the merged test binary,
/// so `--exact` finds it.
fn harness_name(test: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{test}"),
        None => test.to_owned(),
    }
}

/// Runs `test` of this binary in a child process with `env` set and every proxy variable
/// cleared first, and fails when the child fails.
fn run_child(test: &str, env: &[(&str, String)]) {
    let mut command = command(std::env::current_exe().unwrap());
    command.args([
        &harness_name(test),
        "--exact",
        "--nocapture",
        "--test-threads=1",
    ]);
    for name in PROXY_VARS {
        command.env_remove(name);
    }
    command.env_remove(SECRET_PREFIX_ENV);
    command.env(CHILD, "1");
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "child {test} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // A filter that matched nothing would pass silently.
    assert!(
        stdout.contains("1 passed"),
        "child {test} did not run:\n{stdout}"
    );
}

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

fn api(url: &str) -> ApiUrl {
    ApiUrl::parse(url, AddressPolicy::default()).unwrap()
}

#[test]
fn plain_http_and_loopback_should_bypass_the_environment_proxy() {
    // The proxy is a listener that counts connections; it lives in the parent, so the count
    // survives the child.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let proxy = runtime.block_on(Fake::start(Mode::Answer(Reply::new(502, ""))));
    let proxy_url = format!("http://127.0.0.1:{}", proxy.port);
    run_child(
        "child_requests_through_proxy_settings",
        &[
            ("HTTPS_PROXY", proxy_url.clone()),
            ("ALL_PROXY", proxy_url.clone()),
            ("HTTP_PROXY", proxy_url),
            (PROXY_PORT, proxy.port.to_string()),
        ],
    );
    // Exactly one connection: the `https` request to a non-loopback host, which shows the
    // variables were read; none from the `http` and loopback requests.
    assert_eq!(proxy.connections(), 1);
}

#[tokio::test]
async fn child_requests_through_proxy_settings() {
    if !is_child() {
        return;
    }
    let client = NetClient::with_timeout(Duration::from_secs(5)).unwrap();

    // Plain http to loopback: answered directly by the target.
    let target = Fake::start(Mode::Answer(Reply::new(200, ANTHROPIC_OK))).await;
    let endpoint = Endpoint::new(Compat::Anthropic, api(&target.url("")));
    let key = BoundKey::entered_for(&endpoint, Secret::from("sk-proxy-test".to_owned())).unwrap();
    let report = client.check(&endpoint, &key, "m").await.unwrap();
    assert_eq!(report.outcome, CheckOutcome::Ok);
    assert_eq!(target.connections(), 1);

    // https to loopback: goes direct and fails the handshake against a plain server.
    let plain = Fake::start(Mode::Garbage).await;
    let endpoint = Endpoint::new(
        Compat::Anthropic,
        api(&format!("https://127.0.0.1:{}", plain.port)),
    );
    let key = BoundKey::entered_for(&endpoint, Secret::from("sk-proxy-test".to_owned())).unwrap();
    let report = client.check(&endpoint, &key, "m").await.unwrap();
    assert_eq!(report.outcome, CheckOutcome::Tls);
    assert_eq!(plain.connections(), 1);

    // https to a public name: sent to the proxy, which answers the CONNECT with 502.
    let endpoint = Endpoint::new(Compat::Anthropic, api("https://api.example.invalid"));
    let key = BoundKey::entered_for(&endpoint, Secret::from("sk-proxy-test".to_owned())).unwrap();
    let report = client.check(&endpoint, &key, "m").await.unwrap();
    assert_ne!(report.outcome, CheckOutcome::Ok);
    assert!(std::env::var(PROXY_PORT).is_ok());
}

#[test]
fn provider_keys_should_use_the_secret_prefix_variable() {
    run_child(
        "child_prefix_from_environment",
        &[(SECRET_PREFIX_ENV, "NavakTest/env-check/".to_owned())],
    );
    run_child("child_prefix_without_variable", &[]);
}

#[test]
fn child_prefix_from_environment() {
    if !is_child() {
        return;
    }
    let keys = ProviderKeys::new();
    assert_eq!(keys.prefix(), "NavakTest/env-check/provider/");
    assert_eq!(
        keys.target("p-x").unwrap(),
        "NavakTest/env-check/provider/p-x/key"
    );
}

#[test]
fn child_prefix_without_variable() {
    if !is_child() {
        return;
    }
    assert_eq!(ProviderKeys::new().prefix(), "Navak/provider/");
}

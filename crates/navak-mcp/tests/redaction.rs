//! Secrets in what the gateway keeps about calls: masked in the call log (memory and file),
//! the server status and the gateway's own log lines, while the agent still gets every
//! byte the server sent. Its own process, because it installs a global log subscriber.

// Helpers outside `#[test]` functions panic on purpose: any failure is a test failure.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Mutex;

use common::*;
use navak_mcp::CallFilter;

/// Collects everything the log subscriber writes.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    fn gateway_lines(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter(|line| line.contains("navak_mcp"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A token in the GitHub format, put together here so no file holds it whole.
fn made_up_token() -> String {
    ["ghp", "_", "Zq8wXv3Lm9Tr", "Kp2Yb7Nc4Hd6", "Fs1Jg5Ue0WaQx"].concat()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_are_masked_in_the_log_and_reach_the_agent_whole() {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish(),
    )
    .unwrap();
    tracing::callsite::rebuild_interest_cache();

    let token = made_up_token();
    let bearer = [
        "Authorization: Bearer ",
        "eyJhbGciOi",
        "JIUzI1NiJ9xQ",
        "7mKdP2vRtL9s",
    ]
    .concat();
    // Looks like nothing in particular: only knowing the value can catch it.
    let known = ["plain", " harbour ", "lantern 42"].concat();
    let stderr_key = ["sk-ant-api03-", "Rk4Tq9Vm2Lx7", "Pz5Wc8Nb3Hj6", "Ys1Df0Ga"].concat();

    let dir = tempfile::tempdir().unwrap();
    let log_dir = dir.path().join("calls");
    let mut spec = fake_spec(
        dir.path(),
        "keyed",
        &[("FAKE_MCP_STDERR", &format!("debug: using key {stderr_key}"))],
    );
    if let Transport::Stdio { secret_env, .. } = &mut spec.transport {
        secret_env.push("DB_PASS".into());
    }
    let secrets = Arc::new(MemorySecrets::new());
    secrets.insert(name("keyed"), "DB_PASS", known.clone());
    let mut options = test_options(dir.path());
    options.secrets = secrets;
    options.call_log_dir = Some(log_dir.clone());
    let gateway = start_gateway_options(vec![spec], options).await;
    let (client, _) = connect(&gateway, "keyed").await;

    // The proxied traffic is untouched: the agent gets what the server answered.
    assert_eq!(call(&client, "echo", json!({ "text": token })).await, token);
    assert_eq!(
        call(&client, "env", json!({ "name": "DB_PASS" })).await,
        known
    );
    assert_eq!(
        call(&client, "echo", json!({ "text": bearer, "header": bearer })).await,
        bearer
    );
    // Free text the agent chose that the log does keep: the tool name.
    for tool in [bearer.clone(), format!("lookup {known}")] {
        let _ = client
            .call_tool(CallToolRequestParams::new(tool))
            .await
            .err();
    }

    let file = log_dir.join("calls.ndjson");
    wait_for("the call log file", Duration::from_secs(10), || {
        std::fs::read_to_string(&file).is_ok_and(|text| text.lines().count() >= 5)
    })
    .await;
    let records = gateway.calls(&CallFilter::default(), 50);
    let ring = format!("{records:?}");
    let on_disk = std::fs::read_to_string(&file).unwrap();
    let last_error = status(&gateway, "keyed").last_error.unwrap_or_default();
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
    let lines = logs.gateway_lines();

    assert!(lines.contains("keyed"), "the subscriber captured nothing");
    assert!(ring.contains("‹secret: known-secret›"), "{ring}");
    assert!(on_disk.contains("‹secret: "), "{on_disk}");
    for (what, text) in [
        ("call log", ring.as_str()),
        ("call log file", on_disk.as_str()),
        ("status", last_error.as_str()),
        ("gateway log", lines.as_str()),
    ] {
        for (secret, kind) in [
            (token.as_str(), "token from a response"),
            (&bearer[22..], "bearer from an argument"),
            (known.as_str(), "known value"),
            (stderr_key.as_str(), "key from stderr"),
        ] {
            assert!(!text.contains(secret), "{kind} leaked into the {what}");
        }
    }
}

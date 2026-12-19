//! What the gateway keeps about a server and a call: no key from a URL, no argument echoed by
//! a server's error. Its own process, because it installs a global log subscriber.

// Helpers outside `#[test]` functions panic on purpose: any failure is a test failure.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Mutex;

use bytes::Bytes;
use common::*;
use http::{Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::{body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use navak_mcp::CallFilter;

/// Collects everything the log subscriber writes.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl LogBuffer {
    fn capture_gateway(&self) -> tracing::subscriber::DefaultGuard {
        let writer = self.clone();
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_writer(move || writer.clone())
                .finish(),
        )
    }

    fn gateway_contains(&self, marker: &str) -> bool {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .any(|line| line.contains("navak_mcp") && line.contains(marker))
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

const USER_SECRET: &str = "hunter2-pass";
const QUERY_SECRET: &str = "QUERY-KEY-9c1d";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn url_credentials_should_stay_out_of_logs_status_and_errors() {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    tracing::callsite::rebuild_interest_cache();

    // A port nobody listens on: the connection is refused at once.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let dir = tempfile::tempdir().unwrap();
    let spec = ServerSpec::new(
        name("keyed"),
        Transport::Http {
            url: format!(
                "http://user:{USER_SECRET}@127.0.0.1:{port}/mcp?key={QUERY_SECRET}&mode=x"
            ),
            headers: BTreeMap::new(),
            secret_headers: Vec::new(),
        },
    );
    let gateway = start_gateway(dir.path(), vec![spec]).await;

    let refused = try_connect(&gateway, "keyed").await.err().unwrap();
    let last_error = status(&gateway, "keyed").last_error.unwrap_or_default();
    let ours: Vec<String> = String::from_utf8_lossy(&logs.0.lock().unwrap())
        .lines()
        .filter(|line| line.contains("navak_mcp"))
        .map(str::to_owned)
        .collect();

    assert!(
        ours.iter().any(|line| line.contains("keyed")),
        "the subscriber captured nothing: {ours:#?}"
    );
    for (what, text) in [
        ("client error", refused.as_str()),
        ("status", last_error.as_str()),
        ("log", &ours.join("\n")),
    ] {
        assert!(
            !text.contains(USER_SECRET) && !text.contains(QUERY_SECRET),
            "a URL credential leaked into the {what}: {text}"
        );
    }
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_log_should_not_keep_the_error_text_of_a_server() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path(), vec![fake_spec(dir.path(), "careless", &[])]).await;
    let (client, _) = connect(&gateway, "careless").await;
    let Value::Object(args) = json!({"query": "ARG-MARKER-51"}) else {
        unreachable!()
    };

    let failed = client
        .call_tool(CallToolRequestParams::new("nosuch").with_arguments(args))
        .await
        .err()
        .map(|err| err.to_string())
        .unwrap_or_default();
    let records = gateway.calls(&CallFilter::default(), 10);

    // The client itself still sees the server's own words.
    assert!(failed.contains("ARG-MARKER-51"), "{failed}");
    let record = records
        .iter()
        .find(|record| record.name.as_deref() == Some("nosuch"))
        .unwrap();
    let kept = record.error.clone().unwrap_or_default();
    assert!(
        !kept.is_empty() && !kept.contains("ARG-MARKER-51"),
        "{record:?}"
    );
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

const RESPONSE_MARKER: &str = "upstream-http-body-marker";

async fn http_reply(
    request: Request<Incoming>,
    broken_method: &'static str,
) -> Response<Full<Bytes>> {
    let bytes = request.into_body().collect().await.unwrap().to_bytes();
    let message: Value = serde_json::from_slice(&bytes).unwrap();
    let method = message["method"].as_str().unwrap();
    if method == broken_method {
        return Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from_static(RESPONSE_MARKER.as_bytes())))
            .unwrap();
    }
    let result = match method {
        "initialize" => json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "test-upstream", "version": "1"}
        }),
        "tools/list" => json!({"tools": []}),
        "notifications/initialized" => {
            return Response::builder()
                .status(StatusCode::ACCEPTED)
                .body(Full::default())
                .unwrap();
        }
        _ => panic!("unexpected test request method"),
    };
    let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
    Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(reply.to_string())))
        .unwrap()
}

async fn malformed_http(broken_method: &'static str) -> (ServerSpec, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = http1::Builder::new()
                .keep_alive(false)
                .serve_connection(
                    TokioIo::new(stream),
                    service_fn(move |request| async move {
                        Ok::<_, std::convert::Infallible>(http_reply(request, broken_method).await)
                    }),
                )
                .await;
        }
    });
    let spec = ServerSpec::new(
        name("broken"),
        Transport::Http {
            url,
            headers: BTreeMap::new(),
            secret_headers: Vec::new(),
        },
    );
    (spec, task)
}

#[tokio::test]
async fn upstream_http_response_body_stays_out_of_gateway_errors() {
    let logs = LogBuffer::default();
    let _capture = logs.capture_gateway();
    let mut leaks = Vec::new();
    for method in ["initialize", "tools/call"] {
        let dir = tempfile::tempdir().unwrap();
        let (spec, task) = malformed_http(method).await;
        let gateway = start_gateway(dir.path(), vec![spec]).await;
        let client_error = if method == "initialize" {
            gateway
                .restart_server(&name("broken"))
                .await
                .unwrap_err()
                .to_string()
        } else {
            let (client, _) = connect(&gateway, "broken").await;
            let result = call_result(&client, "test", json!({})).await;
            assert_eq!(result["isError"], true);
            text_of(&result)
        };
        let last_error = status(&gateway, "broken").last_error.unwrap();
        gateway.shutdown(Duration::from_secs(5)).await;
        task.abort();
        if client_error.contains(RESPONSE_MARKER) || last_error.contains(RESPONSE_MARKER) {
            leaks.push(method);
        }
    }
    assert!(
        leaks.is_empty(),
        "upstream HTTP response body leaked after {leaks:?}"
    );
    assert!(
        !logs.gateway_contains(RESPONSE_MARKER),
        "upstream HTTP response body reached the log"
    );
}

#[tokio::test]
async fn discovery_error_keeps_upstream_message_out_of_status() {
    let logs = LogBuffer::default();
    let _capture = logs.capture_gateway();
    let dir = tempfile::tempdir().unwrap();
    let control = dir.path().join("list-control");
    std::fs::write(&control, "fail").unwrap();
    let spec = fake_spec(
        dir.path(),
        "broken-list",
        &[("FAKE_MCP_LIST_CONTROL", control.to_str().unwrap())],
    );
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let error = try_connect(&gateway, "broken-list").await.err().unwrap();
    let last_error = status(&gateway, "broken-list").last_error.unwrap();
    for text in [error, last_error] {
        assert!(
            !text.contains("listing is broken right now"),
            "upstream discovery error message escaped into gateway diagnostics"
        );
    }
    assert!(
        !logs.gateway_contains("listing is broken right now"),
        "upstream discovery error reached the log"
    );
}

/// A GitHub token in the shape the masking rules know.
const TOOL_TOKEN: &str = "ghp_TestOnly2TestOnly2TestOnly2TestOnly2";

#[tokio::test]
async fn a_tool_name_shaped_like_a_secret_should_reach_the_log_masked() {
    let logs = LogBuffer::default();
    let _capture = logs.capture_gateway();
    let dir = tempfile::tempdir().unwrap();
    let mut options = test_options(dir.path());
    options.outbound = navak_mcp::OutboundOptions {
        enabled: true,
        ..navak_mcp::OutboundOptions::default()
    };
    let gateway =
        start_gateway_options(vec![fake_spec(dir.path(), "careless", &[])], options).await;
    let (client, _) = connect(&gateway, "careless").await;

    // The tool's name is whatever the client asks for; the server does not list it.
    let _ = client
        .call_tool(CallToolRequestParams::new(TOOL_TOKEN))
        .await;
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;

    assert!(
        logs.gateway_contains("tool call classified"),
        "the call never reached the decision point"
    );
    assert!(
        !logs.gateway_contains(TOOL_TOKEN),
        "a tool name shaped like a token reached the log unmasked"
    );
}

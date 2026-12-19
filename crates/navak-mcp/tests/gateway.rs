//! End-to-end tests: a real MCP client talks to the gateway over HTTP, the gateway talks to
//! the `fake_mcp` example over stdio (or to another gateway over HTTP).

// Helpers outside `#[test]` functions panic on purpose: any failure is a test failure.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use std::sync::Mutex;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_should_list_and_call_through_gateway_when_server_is_new() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path(), vec![fake_spec(dir.path(), "fake", &[])]).await;
    assert_eq!(status(&gateway, "fake").state, ServerState::Stopped);

    let (client, _) = connect(&gateway, "fake").await;
    // No cached catalog: the first contact had to start the server.
    assert_eq!(starts(dir.path(), "fake"), 1);
    let info = client.peer_info().unwrap();
    assert_eq!(info.server_info.as_ref().unwrap().name, "fake-mcp");
    assert_eq!(
        info.instructions.as_deref(),
        Some("A fake server for tests.")
    );

    let tools = client.list_all_tools().await.unwrap();
    let mut names: Vec<_> = tools.iter().map(|tool| tool.name.to_string()).collect();
    names.sort();
    assert_eq!(names, ["args", "echo", "env", "pid", "sleep"]);
    assert_eq!(call(&client, "echo", json!({"text": "hi"})).await, "hi");

    let resources = client.list_all_resources().await.unwrap();
    assert_eq!(resources[0].uri, "fake://hello");
    let read = client
        .read_resource(ReadResourceRequestParams::new("fake://hello"))
        .await
        .unwrap();
    assert!(
        serde_json::to_string(&read)
            .unwrap()
            .contains("hello resource")
    );
    let prompts = client.list_all_prompts().await.unwrap();
    assert_eq!(prompts[0].name, "greet");
    let mut args = serde_json::Map::new();
    args.insert("name".into(), json!("Alex"));
    let prompt = client
        .get_prompt(GetPromptRequestParams::new("greet").with_arguments(args))
        .await
        .unwrap();
    assert!(
        serde_json::to_string(&prompt)
            .unwrap()
            .contains("hello Alex")
    );

    let status = status(&gateway, "fake");
    assert_eq!(status.state, ServerState::Running);
    assert!(status.catalog_cached);
    assert_eq!(status.tool_count, Some(5));
    assert!(
        dir.path()
            .join("catalogs")
            .join("server-fake.json")
            .is_file()
    );

    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_should_start_on_call_and_stop_when_idle_while_client_session_survives() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = fake_spec(dir.path(), "lazy", &[]);
    warm_catalog(dir.path(), spec.clone()).await;
    assert_eq!(starts(dir.path(), "lazy"), 1);

    spec.idle_stop_seconds = 1;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (client, _) = connect(&gateway, "lazy").await;
    let tools = client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 5);
    // Connect and list were answered from the cache: nothing was started.
    assert_eq!(starts(dir.path(), "lazy"), 1);
    let before = status(&gateway, "lazy");
    assert_eq!(before.state, ServerState::Stopped);
    assert_eq!(before.pid, None);
    assert!(before.catalog_cached);

    assert_eq!(call(&client, "echo", json!({"text": "one"})).await, "one");
    assert_eq!(starts(dir.path(), "lazy"), 2);
    let pid = status(&gateway, "lazy").pid.unwrap();
    assert!(alive(pid));

    wait_for("idle stop", Duration::from_secs(10), || {
        status(&gateway, "lazy").state == ServerState::Stopped
    })
    .await;
    wait_for("process exit", Duration::from_secs(5), || !alive(pid)).await;
    assert_eq!(status(&gateway, "lazy").pid, None);

    // Same client, same HTTP session: the next call just works.
    assert_eq!(call(&client, "echo", json!({"text": "two"})).await, "two");
    assert_eq!(starts(dir.path(), "lazy"), 3);
    assert_eq!(status(&gateway, "lazy").restarts, 1);

    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_calls_should_start_one_process() {
    let dir = tempfile::tempdir().unwrap();
    let spec = fake_spec(dir.path(), "once", &[]);
    warm_catalog(dir.path(), spec.clone()).await;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (first, _) = connect(&gateway, "once").await;
    let (second, _) = connect(&gateway, "once").await;
    let before = starts(dir.path(), "once");

    let (a, b) = tokio::join!(
        call(&first, "echo", json!({"text": "a"})),
        call(&second, "echo", json!({"text": "b"})),
    );
    assert_eq!((a.as_str(), b.as_str()), ("a", "b"));
    assert_eq!(starts(dir.path(), "once"), before + 1);

    first.cancel().await.unwrap();
    second.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_should_leave_no_process_when_server_has_grandchild() {
    let dir = tempfile::tempdir().unwrap();
    let spec = fake_spec(dir.path(), "tree", &[("FAKE_MCP_GRANDCHILD", "1")]);
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (client, _) = connect(&gateway, "tree").await;
    let pids: Value = serde_json::from_str(&call(&client, "pid", json!({})).await).unwrap();
    let pid = u32::try_from(pids["pid"].as_u64().unwrap()).unwrap();
    let grandchild = u32::try_from(pids["grandchild"].as_u64().unwrap()).unwrap();
    assert_eq!(status(&gateway, "tree").pid, Some(pid));
    assert!(alive(pid) && alive(grandchild));

    gateway.stop_server(&name("tree")).await.unwrap();
    wait_for("tree exit", Duration::from_secs(5), || {
        !alive(pid) && !alive(grandchild)
    })
    .await;
    assert_eq!(status(&gateway, "tree").state, ServerState::Stopped);

    // Restart works and the session is still valid.
    gateway.restart_server(&name("tree")).await.unwrap();
    assert_eq!(status(&gateway, "tree").state, ServerState::Running);
    assert_eq!(call(&client, "echo", json!({"text": "back"})).await, "back");

    client.cancel().await.unwrap();
    let restarted = status(&gateway, "tree").pid.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
    wait_for("shutdown exit", Duration::from_secs(5), || {
        !alive(restarted)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_should_be_rejected_when_token_origin_or_server_is_wrong() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path(), vec![fake_spec(dir.path(), "guarded", &[])]).await;
    let bearer = format!("Bearer {TOKEN}");

    assert_eq!(raw_status(&gateway, "/guarded/mcp", &[]).await, 401);
    assert_eq!(
        raw_status(
            &gateway,
            "/guarded/mcp",
            &[("Authorization", "Bearer wrong-token-0123456789")]
        )
        .await,
        401
    );
    // Unknown names are not revealed before authentication.
    assert_eq!(raw_status(&gateway, "/nope/mcp", &[]).await, 401);
    assert_eq!(
        raw_status(&gateway, "/nope/mcp", &[("Authorization", &bearer)]).await,
        404
    );
    assert_eq!(
        raw_status(&gateway, "/guarded/other", &[("Authorization", &bearer)]).await,
        404
    );
    assert_eq!(
        raw_status(
            &gateway,
            "/guarded/mcp",
            &[
                ("Authorization", &bearer),
                ("Origin", "https://evil.example")
            ]
        )
        .await,
        403
    );
    // None of this started the server.
    assert_eq!(starts(dir.path(), "guarded"), 0);
    gateway.shutdown(Duration::from_secs(5)).await;
}

/// Collects everything the log subscriber writes.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

const SECRET: &str = "s3cr3t-value-7f9a";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secret_env_should_reach_child_but_not_its_command_line_or_logs() {
    // Global, not scoped: a scoped subscriber misses callsites whose interest another test
    // thread cached first. Other tests logging into the same buffer only make the check
    // stricter, since none of them knows the secret.
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    tracing::callsite::rebuild_interest_cache();

    let dir = tempfile::tempdir().unwrap();
    let mut spec = fake_spec(dir.path(), "secret", &[]);
    if let Transport::Stdio { secret_env, .. } = &mut spec.transport {
        secret_env.push("FAKE_SECRET".into());
    }
    let secrets = Arc::new(MemorySecrets::new());
    secrets.insert(name("secret"), "FAKE_SECRET", SECRET);
    let gateway = start_gateway_with(dir.path(), vec![spec.clone()], secrets.clone()).await;
    let (client, _) = connect(&gateway, "secret").await;

    // Start-up (spawn with the secret in the environment) and a call happen first, and the
    // log is checked at that point.
    let argv = call(&client, "args", json!({})).await;
    assert!(argv.contains("--fake"), "{argv}");
    assert!(!argv.contains(SECRET), "{argv}");
    let debug = format!("{spec:?} {secrets:?} {gateway:?} {:?}", gateway.status());
    assert!(!debug.contains(SECRET), "{debug}");
    let snapshot = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(
        snapshot.contains("secret"),
        "the subscriber captured nothing"
    );
    let leaks: Vec<&str> = snapshot
        .lines()
        .filter(|line| line.contains(SECRET))
        .collect();
    assert!(leaks.is_empty(), "secret leaked into the log: {leaks:#?}");

    // Only now read the secret back through a tool. Its result is a message body, which rmcp
    // itself logs at DEBUG and TRACE: the engine must keep `rmcp` at INFO or above.
    assert_eq!(
        call(&client, "env", json!({"name": "FAKE_SECRET"})).await,
        SECRET
    );
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_should_proxy_http_upstream_with_secret_header() {
    let dir = tempfile::tempdir().unwrap();
    let inner = start_gateway(dir.path(), vec![fake_spec(dir.path(), "inner", &[])]).await;

    let outer_dir = dir.path().join("outer");
    let mut headers = BTreeMap::new();
    headers.insert("X-Navak-Session".to_owned(), "outer-gateway".to_owned());
    let remote = ServerSpec::new(
        name("remote"),
        Transport::Http {
            url: inner.url(&name("inner")),
            headers,
            secret_headers: vec!["Authorization".into()],
        },
    );
    let secrets = Arc::new(MemorySecrets::new());
    secrets.insert(name("remote"), "Authorization", format!("Bearer {TOKEN}"));
    let outer = start_gateway_with(&outer_dir, vec![remote], secrets).await;

    let (client, _) = connect(&outer, "remote").await;
    assert_eq!(client.list_all_tools().await.unwrap().len(), 5);
    assert_eq!(
        call(&client, "echo", json!({"text": "via http"})).await,
        "via http"
    );
    assert_eq!(status(&outer, "remote").state, ServerState::Running);
    assert_eq!(status(&outer, "remote").pid, None);

    client.cancel().await.unwrap();
    outer.shutdown(Duration::from_secs(5)).await;
    inner.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_upstream_should_fail_cleanly_when_secret_header_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let inner = start_gateway(dir.path(), vec![fake_spec(dir.path(), "inner", &[])]).await;
    let remote = ServerSpec::new(
        name("remote"),
        Transport::Http {
            url: inner.url(&name("inner")),
            headers: BTreeMap::new(),
            secret_headers: Vec::new(),
        },
    );
    let outer = start_gateway(&dir.path().join("outer"), vec![remote]).await;
    // The inner gateway answers 401 without the token: connecting must fail, not hang.
    install_tls_provider();
    let mut config = StreamableHttpClientTransportConfig::with_uri(outer.url(&name("remote")));
    config.auth_header = Some(TOKEN.into());
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        ().serve(StreamableHttpClientTransport::from_config(config)),
    )
    .await
    .unwrap();
    assert!(result.is_err());
    // A refused handshake may be temporary: the server goes to backoff, not to failed.
    assert_eq!(status(&outer, "remote").state, ServerState::Backoff);
    assert!(status(&outer, "remote").next_attempt_at.is_some());
    assert!(status(&outer, "remote").last_error.is_some());
    outer.shutdown(Duration::from_secs(5)).await;
    inner.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connected_client_should_hear_when_tool_list_changes_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let spec = fake_spec(dir.path(), "changing", &[("FAKE_MCP_CHANGE_TOOLS", "1")]);
    warm_catalog(dir.path(), spec.clone()).await;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (client, mut notes) = connect(&gateway, "changing").await;
    assert_eq!(client.list_all_tools().await.unwrap().len(), 5);

    // The second start offers `extra`; the gateway notices in the background.
    assert_eq!(call(&client, "echo", json!({"text": "x"})).await, "x");
    let note = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match notes.recv().await {
                Some(note) if note == "tools_changed" => return note,
                Some(_) => {}
                None => panic!("client closed"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(note, "tools_changed");
    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|tool| tool.name == "extra"));
    assert_eq!(call(&client, "extra", json!({})).await, "extra");

    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn progress_and_cancellation_should_reach_the_other_side() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("fake.log");
    let log_text = log.display().to_string();
    let spec = fake_spec(dir.path(), "slow", &[("FAKE_MCP_LOG", &log_text)]);
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (client, mut notes) = connect(&gateway, "slow").await;

    let mut args = serde_json::Map::new();
    args.insert("ms".into(), json!(20_000));
    let request = ClientRequest::CallToolRequest(CallToolRequest::new(
        CallToolRequestParams::new("sleep").with_arguments(args),
    ));
    let handle = client
        .send_cancellable_request(request, PeerRequestOptions::no_options())
        .await
        .unwrap();
    let progress = tokio::time::timeout(Duration::from_secs(10), notes.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(progress.starts_with("progress"), "{progress}");
    assert_eq!(status(&gateway, "slow").in_flight, 1);

    handle.cancel(Some("test".into())).await.unwrap();
    wait_for("upstream cancellation", Duration::from_secs(10), || {
        std::fs::read_to_string(&log).is_ok_and(|text| text.contains("cancelled"))
    })
    .await;
    wait_for("lease release", Duration::from_secs(5), || {
        status(&gateway, "slow").in_flight == 0
    })
    .await;

    // The session is still usable after a cancelled call.
    let response = client
        .send_request(ClientRequest::CallToolRequest(CallToolRequest::new(
            CallToolRequestParams::new("echo")
                .with_arguments(json!({"text": "after"}).as_object().cloned().unwrap()),
        )))
        .await
        .unwrap();
    let ServerResult::CallToolResult(result) = response else {
        panic!("unexpected {response:?}")
    };
    assert_eq!(text_of(&serde_json::to_value(&result).unwrap()), "after");

    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn servers_and_clients_on_other_protocol_versions_should_connect() {
    let dir = tempfile::tempdir().unwrap();
    let versions = ["2024-11-05", "2025-03-26", "2025-11-25", "2026-01-15"];
    let specs = versions
        .iter()
        .enumerate()
        .map(|(i, version)| {
            fake_spec(
                dir.path(),
                &format!("v{i}"),
                &[("FAKE_MCP_PROTOCOL", version)],
            )
        })
        .collect();
    let gateway = start_gateway(dir.path(), specs).await;
    for i in 0..versions.len() {
        let server = format!("v{i}");
        let (client, _) = connect(&gateway, &server).await;
        assert_eq!(
            call(&client, "echo", json!({"text": server.clone()})).await,
            server
        );
        client.cancel().await.unwrap();
    }
    let catalog: Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("catalogs").join("server-v0.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(catalog["protocol_version"], "2024-11-05");

    // Older clients get their own version back.
    for version in [ProtocolVersion::V_2024_11_05, ProtocolVersion::V_2025_06_18] {
        let (client, _) = connect_as(&gateway, "v2", version.clone()).await;
        assert_eq!(client.peer_info().unwrap().protocol_version, version);
        assert_eq!(call(&client, "echo", json!({"text": "old"})).await, "old");
        client.cancel().await.unwrap();
    }
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test]
async fn start_should_reject_short_token_and_non_loopback_address() {
    let dir = tempfile::tempdir().unwrap();
    let short = Gateway::start(
        McpConfig::default(),
        GatewayOptions::new("short", dir.path()),
    )
    .await;
    assert!(matches!(short, Err(navak_mcp::Error::InvalidConfig(_))));

    let mut options = GatewayOptions::new(TOKEN, dir.path());
    options.bind = "0.0.0.0:0".parse().unwrap();
    let open = Gateway::start(McpConfig::default(), options).await;
    assert!(matches!(open, Err(navak_mcp::Error::InvalidConfig(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn next_call_should_start_server_again_when_it_died() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path(), vec![fake_spec(dir.path(), "crashy", &[])]).await;
    let (client, _) = connect(&gateway, "crashy").await;
    let pid = status(&gateway, "crashy").pid.unwrap();
    let killed = navak_win::spawn::command("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output()
        .unwrap();
    assert!(killed.status.success(), "{killed:?}");
    wait_for("process exit", Duration::from_secs(5), || !alive(pid)).await;

    assert_eq!(
        call(&client, "echo", json!({"text": "again"})).await,
        "again"
    );
    assert_eq!(starts(dir.path(), "crashy"), 2);
    assert_ne!(status(&gateway, "crashy").pid, Some(pid));

    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

/// Claude Code 2.1 speaks protocol 2026-07-28: its first request is a stateless
/// `server/discover`, not `initialize`, and it lists tools only if the discovered
/// capabilities have them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discover_should_announce_the_tools_of_a_server_never_started_before() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway(dir.path(), vec![fake_spec(dir.path(), "fs", &[])]).await;
    let body = r#"{"jsonrpc":"2.0","id":"probe-1","method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"probe","version":"1"},"io.modelcontextprotocol/clientCapabilities":{}}}}"#;

    let mut stream = tokio::net::TcpStream::connect(gateway.addr())
        .await
        .unwrap();
    let request = format!(
        "POST /fs/mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {TOKEN}\r\n\
         Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: server/discover\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        gateway.addr(),
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let text = String::from_utf8_lossy(&response).into_owned();

    assert!(text.contains(r#""tools":{"#), "{text}");
    gateway.shutdown(Duration::from_secs(5)).await;
}

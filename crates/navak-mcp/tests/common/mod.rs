//! Helpers shared by the integration tests.

// Not every test file uses every helper.
#![allow(
    dead_code,
    unused_imports,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::expect_used
)]

pub use std::collections::BTreeMap;
pub use std::path::{Path, PathBuf};
pub use std::sync::Arc;
pub use std::time::{Duration, Instant};

pub use navak_core::mcp::{McpConfig, ServerName, ServerSpec, ServerState, Transport};
pub use navak_mcp::{Gateway, GatewayOptions, MemorySecrets};
pub use rmcp::model::{
    CallToolRequest, CallToolRequestParams, ClientCapabilities, ClientConfig, ClientRequest,
    GetPromptRequestParams, Implementation, ProgressNotificationParam, ProtocolVersion,
    ReadResourceRequestParams, ServerResult,
};
pub use rmcp::service::{NotificationContext, PeerRequestOptions, RoleClient, RunningService};
pub use rmcp::transport::StreamableHttpClientTransport;
pub use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
pub use rmcp::{ClientHandler, ServiceExt};
pub use serde_json::{Value, json};
pub use tokio::io::{AsyncReadExt, AsyncWriteExt};
pub use tokio::sync::mpsc;

pub const TOKEN: &str = "test-token-0123456789abcdef";

pub fn fake_exe() -> PathBuf {
    // The test binary lives somewhere under the target profile directory (the exact layout
    // depends on the cargo version); examples are always in `<profile>/examples`.
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join("examples").join("fake_mcp.exe"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "fake_mcp.exe not found above {}; `cargo test` builds examples",
                exe.display()
            )
        })
}

/// rmcp's reqwest client panics without a process-wide rustls provider.
pub fn install_tls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub fn name(text: &str) -> ServerName {
    ServerName::new(text).unwrap()
}

/// A fake stdio server spec counting its starts in `<dir>/<name>.count`.
pub fn fake_spec(dir: &Path, server: &str, env: &[(&str, &str)]) -> ServerSpec {
    let mut vars: BTreeMap<String, String> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    vars.insert(
        "FAKE_MCP_COUNTER".into(),
        counter(dir, server).display().to_string(),
    );
    ServerSpec::new(
        name(server),
        Transport::Stdio {
            command: fake_exe().display().to_string(),
            args: vec!["--fake".into()],
            cwd: None,
            env: vars,
            secret_env: Vec::new(),
        },
    )
}

pub fn counter(dir: &Path, server: &str) -> PathBuf {
    dir.join(format!("{server}.count"))
}

pub fn starts(dir: &Path, server: &str) -> u64 {
    std::fs::read_to_string(counter(dir, server))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

pub async fn start_gateway(dir: &Path, servers: Vec<ServerSpec>) -> Gateway {
    start_gateway_with(dir, servers, Arc::new(MemorySecrets::new())).await
}

pub async fn start_gateway_with(
    dir: &Path,
    servers: Vec<ServerSpec>,
    secrets: Arc<MemorySecrets>,
) -> Gateway {
    let mut options = test_options(dir);
    options.secrets = secrets;
    Gateway::start(
        McpConfig {
            servers,
            profiles: Vec::new(),
        },
        options,
    )
    .await
    .unwrap()
}

/// Test client recording what the gateway sends back on its own.
#[derive(Clone)]
pub struct TestClient {
    pub info: ClientConfig,
    pub notes: mpsc::UnboundedSender<String>,
}

impl ClientHandler for TestClient {
    fn get_info(&self) -> ClientConfig {
        self.info.clone()
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        let _ = self.notes.send("tools_changed".into());
    }

    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        let _ = self.notes.send(format!("progress {}", params.progress));
    }
}

pub type Client = RunningService<RoleClient, TestClient>;

pub async fn connect(gateway: &Gateway, server: &str) -> (Client, mpsc::UnboundedReceiver<String>) {
    connect_as(gateway, server, ProtocolVersion::LATEST_WITH_INITIALIZE).await
}

pub async fn connect_as(
    gateway: &Gateway,
    server: &str,
    version: ProtocolVersion,
) -> (Client, mpsc::UnboundedReceiver<String>) {
    connect_with(gateway, server, version, "session-1").await
}

/// Connects as the Navak session `session` (the `X-Navak-Session` header).
pub async fn connect_session(
    gateway: &Gateway,
    server: &str,
    session: &str,
) -> (Client, mpsc::UnboundedReceiver<String>) {
    connect_with(
        gateway,
        server,
        ProtocolVersion::LATEST_WITH_INITIALIZE,
        session,
    )
    .await
}

pub async fn connect_with(
    gateway: &Gateway,
    server: &str,
    version: ProtocolVersion,
    session: &str,
) -> (Client, mpsc::UnboundedReceiver<String>) {
    try_connect_with(gateway, server, version, session)
        .await
        .unwrap()
}

/// [`connect_with`] that reports a failed handshake instead of panicking: the
/// handshake needs the server's catalog, which a server that dies at once
/// may never give.
pub async fn try_connect_with(
    gateway: &Gateway,
    server: &str,
    version: ProtocolVersion,
    session: &str,
) -> Result<(Client, mpsc::UnboundedReceiver<String>), String> {
    install_tls_provider();
    let mut config = StreamableHttpClientTransportConfig::with_uri(gateway.url(&name(server)));
    config.auth_header = Some(TOKEN.into());
    config.custom_headers.insert(
        http::HeaderName::from_static("x-navak-session"),
        http::HeaderValue::from_str(session).unwrap(),
    );
    let (notes, rx) = mpsc::unbounded_channel();
    let client = TestClient {
        info: ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("test", "1"),
        )
        .with_protocol_version(version),
        notes,
    };
    let service = client
        .serve(StreamableHttpClientTransport::from_config(config))
        .await
        .map_err(|err| err.to_string())?;
    Ok((service, rx))
}

pub async fn call(client: &Client, tool: &str, args: Value) -> String {
    let Value::Object(args) = args else {
        panic!("arguments must be an object")
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(args))
        .await
        .unwrap();
    text_of(&serde_json::to_value(&result).unwrap())
}

/// Calls a tool and returns the whole result as JSON, error results included.
pub async fn call_result(client: &Client, tool: &str, args: Value) -> Value {
    let Value::Object(args) = args else {
        panic!("arguments must be an object")
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(args))
        .await
        .unwrap();
    serde_json::to_value(&result).unwrap()
}

/// Sends a raw HTTP POST and returns the status code.
pub async fn raw_status(gateway: &Gateway, path: &str, headers: &[(&str, &str)]) -> u16 {
    let mut stream = tokio::net::TcpStream::connect(gateway.addr())
        .await
        .unwrap();
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
        gateway.addr(),
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let text = String::from_utf8_lossy(&response);
    text.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Lines of a fake server's log file.
pub fn log_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

pub fn text_of(result: &Value) -> String {
    result["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

pub fn status(gateway: &Gateway, server: &str) -> navak_core::mcp::ServerStatus {
    gateway
        .status()
        .into_iter()
        .find(|status| status.name.as_str() == server)
        .unwrap()
}

pub fn alive(pid: u32) -> bool {
    navak_win::process::snapshot().unwrap().get(pid).is_some()
}

pub async fn wait_for(what: &str, timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Starts the server once through a throwaway gateway so its catalog is cached.
pub async fn warm_catalog(dir: &Path, spec: ServerSpec) {
    let server = spec.name.to_string();
    let gateway = start_gateway(dir, vec![spec]).await;
    let (client, _) = connect(&gateway, &server).await;
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

/// Options with fast supervision, so crash and backoff tests run in a second or two.
pub fn test_options(dir: &Path) -> GatewayOptions {
    let mut options = GatewayOptions::new(TOKEN, dir.join("catalogs"));
    options.supervision = navak_mcp::Supervision {
        probe_interval: Duration::from_millis(200),
        probe_timeout: Duration::from_secs(2),
        probe_misses: 2,
        backoff_base: Duration::from_millis(100),
        backoff_max: Duration::from_millis(800),
        healthy_after: Duration::from_secs(30),
        max_failures: 4,
        discovery_timeout: Duration::from_secs(10),
        reload_drain: Duration::from_secs(2),
    };
    options
}

/// Starts a gateway with explicit options.
pub async fn start_gateway_options(servers: Vec<ServerSpec>, options: GatewayOptions) -> Gateway {
    Gateway::start(
        McpConfig {
            servers,
            profiles: Vec::new(),
        },
        options,
    )
    .await
    .unwrap()
}

/// Connects like [`connect`], but returns the handshake failure instead of panicking.
pub async fn try_connect(gateway: &Gateway, server: &str) -> Result<Client, String> {
    install_tls_provider();
    let mut config = StreamableHttpClientTransportConfig::with_uri(gateway.url(&name(server)));
    config.auth_header = Some(TOKEN.into());
    let (notes, _rx) = mpsc::unbounded_channel();
    let client = TestClient {
        info: ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("test", "1"),
        ),
        notes,
    };
    client
        .serve(StreamableHttpClientTransport::from_config(config))
        .await
        .map_err(|err| err.to_string())
}

/// A client on protocol 2026-07-28, as Claude Code 2.1 is: no `initialize`, a stateless
/// request per call, `server/discover` first.
pub async fn connect_stateless(gateway: &Gateway, server: &str, bearer: &str) -> Client {
    use rmcp::service::{ClientLifecycleMode, ClientServiceExt as _};
    install_tls_provider();
    let mut config = StreamableHttpClientTransportConfig::with_uri(gateway.url(&name(server)));
    config.auth_header = Some(bearer.into());
    let (notes, _rx) = mpsc::unbounded_channel();
    let client = TestClient {
        info: ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("stateless", "1"),
        ),
        notes,
    };
    client
        .serve_with_lifecycle(
            StreamableHttpClientTransport::from_config(config),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap()
}

/// Writes the `FAKE_MCP_LIST_CONTROL` file of a fake server.
pub fn list_control(path: &Path, mode: &str) {
    std::fs::write(path, mode).unwrap();
}

use std::collections::BTreeMap;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use navak_core::mcp::{McpConfig, ServerName};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};

use super::*;
use crate::oauth::ConnectorMetadata;
use crate::upstream::{Upstream, UpstreamClient};

mod certificates;
mod issuer;

#[derive(Clone)]
struct Seen {
    method: String,
    path: String,
    correct_bearer: bool,
    second_account: bool,
    rpc: Option<String>,
    manual_header: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

struct Fixture {
    resource: String,
    reply: Arc<Mutex<String>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    redirect: Arc<Mutex<Option<String>>>,
    done: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn start() -> Self {
        Self::start_with(|_| {}, |_, _, _, _| None)
    }

    fn start_with(
        inspect_header: impl Fn(&str) + Send + 'static,
        mut respond: impl FnMut(&str, &str, &str, &[u8]) -> Option<(&'static str, String, String)>
        + Send
        + 'static,
    ) -> Self {
        crate::tls::ensure_provider();
        let chain = vec![CertificateDer::from(
            STANDARD.decode(certificates::CERT).unwrap(),
        )];
        let key = PrivatePkcs8KeyDer::from(STANDARD.decode(certificates::KEY).unwrap());
        let config = Arc::new(
            rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(chain, key.into())
                .unwrap(),
        );
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("https://{}", listener.local_addr().unwrap());
        let resource = format!("{origin}/mcp");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let redirect = Arc::new(Mutex::new(None::<String>));
        let done = Arc::new(AtomicBool::new(false));
        let reply = Arc::new(Mutex::new(String::from("ok")));
        let tool_reply = Arc::clone(&reply);
        let (flag, observed, location) = (done.clone(), seen.clone(), redirect.clone());
        let worker = thread::spawn(move || {
            while !flag.load(Ordering::Acquire) {
                let (socket, _) = match listener.accept() {
                    Ok(socket) => socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("fixture accept: {e}"),
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let tls = rustls::ServerConnection::new(config.clone()).unwrap();
                let mut stream = BufReader::new(rustls::StreamOwned::new(tls, socket));
                let mut line = String::new();
                if stream.read_line(&mut line).is_err() || line.is_empty() {
                    continue;
                }
                let mut first = line.split_ascii_whitespace();
                let method = first.next().unwrap().to_owned();
                let path = first.next().unwrap().to_owned();
                let mut length = 0;
                let (mut correct_bearer, mut manual_header) = (false, false);
                let mut second_account = false;
                loop {
                    line.clear();
                    if stream.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    inspect_header(&line);
                    let (name, value) = line.split_once(':').unwrap();
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                    if name.eq_ignore_ascii_case("authorization") {
                        correct_bearer = value.trim() == "Bearer fixture-bearer";
                        second_account = value.trim() == "Bearer fixture-second";
                    }
                    if name.eq_ignore_ascii_case("x-workspace") {
                        manual_header = value.trim() == "fixture-context";
                    }
                }
                let mut bytes = vec![0_u8; length];
                stream.read_exact(&mut bytes).unwrap();
                let response = respond(&origin, &method, &path, &bytes);
                let message = serde_json::from_slice::<Value>(&bytes).ok();
                let rpc = message.as_ref().and_then(|m| m["method"].as_str());
                lock(&observed).push(Seen {
                    second_account,
                    rpc: rpc.map(str::to_owned),
                    method: method.clone(),
                    path,
                    correct_bearer,
                    manual_header,
                });
                let destination = lock(&location).clone();
                let (status, headers, body) = if let Some(response) = response {
                    response
                } else if let Some(destination) = destination {
                    (
                        "307 Temporary Redirect",
                        format!("Location: {destination}\r\n"),
                        String::new(),
                    )
                } else if method == "POST" {
                    let msg: Value = serde_json::from_slice(&bytes).unwrap();
                    if let Some(id) = msg.get("id") {
                        let result = match rpc {
                            Some("initialize") => {
                                json!({"protocolVersion":"2025-11-25","capabilities":{"tools":{},"resources":{},"prompts":{},"completions":{}},"serverInfo":{"name":"fixture","version":"1"}})
                            }
                            Some("tools/list") => {
                                json!({"tools":[{"name":"get_message","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}]})
                            }
                            Some("resources/list") => json!({"resources":[]}),
                            Some("resources/templates/list") => json!({"resourceTemplates":[]}),
                            Some("prompts/list") => json!({"prompts":[]}),
                            Some("tools/call") => {
                                json!({"content":[{"type":"text","text":lock(&tool_reply).clone()}]})
                            }
                            Some("resources/read") => {
                                json!({"contents":[{"uri":"fixture://entry","text":"ok"}]})
                            }
                            Some("prompts/get") => json!({"messages":[]}),
                            Some("completion/complete") => json!({"completion":{"values":[]}}),
                            _ => json!({}),
                        };
                        (
                            "200 OK",
                            "Content-Type: application/json\r\nMcp-Session-Id: fixture-session\r\n"
                                .into(),
                            json!({"jsonrpc":"2.0","id":id,"result":result}).to_string(),
                        )
                    } else {
                        ("202 Accepted", String::new(), String::new())
                    }
                } else if method == "GET" {
                    ("405 Method Not Allowed", String::new(), String::new())
                } else {
                    ("204 No Content", String::new(), String::new())
                };
                let wire = format!(
                    "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.get_mut().write_all(wire.as_bytes());
                let _ = stream.get_mut().flush();
            }
        });
        Self {
            resource,
            reply,
            seen,
            redirect,
            done,
            worker: Some(worker),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Err(panic) = self.worker.take().unwrap().join()
            && !thread::panicking()
        {
            std::panic::resume_unwind(panic);
        }
    }
}

fn spec(name: &str, resource: &str) -> ServerSpec {
    let mut spec = ServerSpec::new(
        ServerName::new(name).unwrap(),
        Transport::Http {
            url: resource.into(),
            headers: BTreeMap::from([("X-Workspace".into(), "fixture-context".into())]),
            secret_headers: Vec::new(),
        },
    );
    spec.oauth = true;
    spec
}
fn grant(spec: &ServerSpec, expires: Option<Instant>) -> (RegisteredClient, AccessToken) {
    let Transport::Http { url, .. } = &spec.transport else {
        panic!("HTTP fixture");
    };
    let endpoint = Url::parse("https://as.example.test/token").unwrap();
    let metadata = ConnectorMetadata {
        resource: url.clone(),
        issuer: "https://as.example.test".into(),
        authorization_endpoint: Url::parse("https://as.example.test/auth").unwrap(),
        token_endpoint: endpoint.clone(),
        registration_endpoint: None,
        authorization_response_iss_parameter_supported: true,
    };
    let client =
        RegisteredClient::provisioned(spec, &metadata, &endpoint, "fixture-client").unwrap();
    let token = AccessToken::upstream_fixture(&client, "fixture-bearer", expires);
    (client, token)
}
fn builder() -> reqwest::ClientBuilder {
    let cert = reqwest::Certificate::from_der(&STANDARD.decode(certificates::CA).unwrap()).unwrap();
    Client::builder()
        .no_proxy()
        .tls_certs_only([cert])
        .timeout(Duration::from_secs(4))
}

#[tokio::test]
async fn oauth_http_uses_the_normal_sdk_handshake_and_scopes_every_method_and_redirect() {
    let primary = Fixture::start();
    let second = Fixture::start();
    let selected = spec("one", &primary.resource);
    let (registered, token) = grant(&selected, None);
    let adapter = OAuthHttp::from_builder(
        &selected,
        registered,
        token,
        builder(),
        &crate::redact::LogRedactor::new(navak_redact::SharedKnown::new()),
    )
    .unwrap();
    let outgoing = adapter
        .headers(Method::POST, &primary.resource, None, Headers::new())
        .unwrap();
    assert!(outgoing[&AUTHORIZATION].is_sensitive());
    assert!(!format!("{outgoing:?}").contains("fixture-bearer"));
    let (registered, access) = grant(&selected, None);
    let directory = tempfile::tempdir().unwrap();
    let gateway = crate::Gateway::start(
        McpConfig {
            servers: vec![selected.clone()],
            profiles: vec![],
        },
        crate::GatewayOptions::new("local-owner-fixture", directory.path()),
    )
    .await
    .unwrap();
    gateway
        .install_oauth_with_client(&selected.name, &registered, access, builder())
        .await
        .unwrap();
    gateway.restart_server(&selected.name).await.unwrap();
    gateway.stop_server(&selected.name).await.unwrap();
    gateway.shutdown(Duration::from_secs(2)).await;
    let uri: Arc<str> = primary.resource.as_str().into();
    // A server may decline a persistent GET stream. The authenticated request still reached it.
    assert!(
        adapter
            .get_stream(
                uri.clone(),
                Some("session".into()),
                None,
                None,
                Default::default()
            )
            .await
            .is_err()
    );
    adapter
        .delete_session(uri.clone(), "session".into(), None, Default::default())
        .await
        .unwrap();
    let seen = lock(&primary.seen).clone();
    assert!(seen.iter().any(|s| s.method == "POST" && s.manual_header));
    for verb in ["POST", "GET", "DELETE"] {
        assert!(
            seen.iter()
                .any(|s| s.method == verb && s.correct_bearer && s.path == "/mcp")
        );
    }
    let message: ClientJsonRpcMessage =
        serde_json::from_value(json!({"jsonrpc":"2.0","method":"ping","id":7})).unwrap();
    for target in [
        format!("{}/other", primary.resource),
        second.resource.clone(),
    ] {
        *lock(&primary.redirect) = Some(target.clone());
        let before = lock(&primary.seen).len();
        assert!(
            adapter
                .post_message(uri.clone(), message.clone(), None, None, Headers::new())
                .await
                .is_err()
        );
        assert!(
            adapter
                .get_stream(uri.clone(), None, None, None, Headers::new())
                .await
                .is_err()
        );
        assert!(
            adapter
                .delete_session(uri.clone(), "session".into(), None, Headers::new())
                .await
                .is_err()
        );
        assert_eq!(lock(&primary.seen).len(), before + 3);
        assert!(
            lock(&primary.seen)
                .iter()
                .all(|e| e.path == "/mcp" && e.correct_bearer)
        );
        assert!(lock(&second.seen).is_empty());
        assert!(
            adapter
                .post_message(
                    target.as_str().into(),
                    message.clone(),
                    None,
                    None,
                    Headers::new()
                )
                .await
                .is_err()
        );
        assert_eq!(lock(&primary.seen).len(), before + 3);
    }
    let before = lock(&primary.seen).len();
    for (name, value) in [
        ("host", "other.example.test"),
        ("authorization", "Bearer other"),
    ] {
        let headers = Headers::from([(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        )]);
        assert!(
            adapter
                .delete_session(uri.clone(), "session".into(), None, headers)
                .await
                .is_err()
        );
    }
    adapter.revoke();
    assert!(
        adapter
            .delete_session(uri, "session".into(), None, Headers::new())
            .await
            .is_err()
    );
    assert_eq!(lock(&primary.seen).len(), before);
    assert!(lock(&second.seen).is_empty());
}

#[tokio::test]
async fn oauth_http_missing_crossed_and_expired_grants_fail_before_any_upstream_request() {
    let target = Fixture::start();
    let one = spec("alpha", &target.resource);
    let two = spec("beta", &target.resource);
    let dir = tempfile::tempdir().unwrap();
    let gateway = crate::Gateway::start(
        McpConfig {
            servers: vec![one.clone(), two.clone()],
            profiles: vec![],
        },
        crate::GatewayOptions::new("owner-fixture-token", dir.path()),
    )
    .await
    .unwrap();
    let (registered, access) = grant(&one, None);
    assert!(
        gateway
            .install_oauth_access(&two.name, &registered, access)
            .await
            .is_err()
    );
    let (registered, access) = grant(&one, Some(Instant::now()));
    assert!(
        gateway
            .install_oauth_access(&one.name, &registered, access)
            .await
            .is_err()
    );
    assert!(gateway.restart_server(&one.name).await.is_err());
    let (registered, access) = grant(&one, None);
    gateway
        .install_oauth_access(&one.name, &registered, access)
        .await
        .unwrap();
    gateway.clear_oauth_access(&one.name).await.unwrap();
    assert!(gateway.restart_server(&one.name).await.is_err());
    assert!(lock(&target.seen).is_empty());
    gateway.shutdown(Duration::from_secs(2)).await;
}

#[test]
fn legacy_http_config_keeps_manual_headers_and_oauth_changes_only_the_selected_server() {
    let input = r#"[[servers]]
name = "legacy"
[servers.transport]
type = "http"
url = "https://manual.example.test/mcp"
secret_headers = ["Authorization"]
[servers.transport.headers]
X-Workspace = "existing"
"#;
    let legacy: McpConfig = toml::from_str(input).unwrap();
    legacy.validate().unwrap();
    assert!(!legacy.servers[0].oauth);
    assert!(!toml::to_string(&legacy).unwrap().contains("oauth"));
    let mut opted = legacy;
    opted.servers[0].oauth = true;
    assert!(opted.validate().is_err());
    if let Transport::Http {
        secret_headers,
        headers,
        ..
    } = &mut opted.servers[0].transport
    {
        secret_headers.clear();
        assert_eq!(headers["X-Workspace"], "existing");
    }
    opted.validate().unwrap();
    let mut manual = opted.servers[0].clone();
    manual.oauth = false;
    assert_ne!(
        crate::spec::identity_hash(&manual),
        crate::spec::identity_hash(&opted.servers[0])
    );
}

#[tokio::test]
async fn configured_oauth_waits_for_owner_before_opening_an_upstream_socket() {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let mut attempt = tokio::spawn(async move {
        let _connection = listener.accept().await.unwrap();
    });
    let text = format!(
        r#"[[servers]]
name="waiting"
oauth=true
[servers.transport]
type="http"
url="https://{addr}/mcp"
"#
    );
    let config: navak_core::mcp::McpConfig = toml::from_str(&text).unwrap();
    let name = config.servers[0].name.clone();
    let directory = tempfile::tempdir().unwrap();
    let gateway = crate::Gateway::start(
        config,
        crate::GatewayOptions::new("local-owner-fixture", directory.path()),
    )
    .await
    .unwrap();
    assert!(gateway.restart_server(&name).await.is_err());
    let contacted = tokio::time::timeout(std::time::Duration::from_millis(50), &mut attempt)
        .await
        .is_ok();
    attempt.abort();
    gateway.shutdown(std::time::Duration::from_secs(2)).await;
    assert!(
        !contacted,
        "an OAuth server was contacted before its owner installed a grant"
    );
}

#[tokio::test]
async fn legacy_http_sends_its_own_configured_headers() {
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let endpoint = format!("http://{}/manual", listener.local_addr().unwrap());
    let received = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio::io::BufReader::new(stream);
        let mut headers = (false, false);
        let mut line = String::new();
        while socket.read_line(&mut line).await.unwrap() > 0 && line != "\r\n" {
            if let Some((key, value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("authorization") {
                    headers.0 = value.trim() == "Manual fixture";
                }
                if key.eq_ignore_ascii_case("x-workspace") {
                    headers.1 = value.trim() == "unchanged";
                }
            }
            line.clear();
        }
        socket
            .get_mut()
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        headers
    });
    let name = ServerName::new("manual").unwrap();
    let manual = ServerSpec::new(
        name.clone(),
        Transport::Http {
            url: endpoint,
            headers: BTreeMap::from([("X-Workspace".into(), "unchanged".into())]),
            secret_headers: vec!["Authorization".into()],
        },
    );
    let store = crate::MemorySecrets::new();
    store.insert(name, "Authorization", "Manual fixture");
    assert!(
        Upstream::start(&manual, &store, UpstreamClient::new(Weak::new()), None)
            .await
            .is_err()
    );
    assert_eq!(received.await.unwrap(), (true, true));
}

struct AccountGate {
    hold: bool,
    fingerprint: Mutex<Option<String>>,
}

impl crate::OutboundGate for AccountGate {
    fn decide(&self, call: crate::OutboundCall) -> crate::GateFuture<'_> {
        *lock(&self.fingerprint) = call.tool_fingerprint;
        Box::pin(async move {
            Ok(if self.hold {
                crate::GateDecision::Hold { note: None }
            } else {
                crate::GateDecision::Allow
            })
        })
    }
}

const OWNER: &str = "owner-account-switch-fixture";
const WAIT: Duration = Duration::from_secs(8);

async fn account_gateway(
    selected: &ServerSpec,
    dir: &std::path::Path,
    gate: Arc<AccountGate>,
) -> crate::Gateway {
    let mut options = crate::GatewayOptions::new(OWNER, dir);
    options.outbound = crate::OutboundOptions {
        enabled: true,
        gate,
        ..Default::default()
    };
    crate::Gateway::start(
        McpConfig {
            servers: vec![selected.clone()],
            profiles: vec![],
        },
        options,
    )
    .await
    .unwrap()
}

async fn install_account(gateway: &crate::Gateway, selected: &ServerSpec, second: bool) {
    let (client, first) = grant(selected, None);
    let token = if second {
        AccessToken::upstream_fixture(&client, "fixture-second", None)
    } else {
        first
    };
    gateway
        .install_oauth_with_client(&selected.name, &client, token, builder())
        .await
        .unwrap();
}

async fn front(
    gateway: &crate::Gateway,
    name: &ServerName,
) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    use rmcp::ServiceExt as _;
    use rmcp::transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    };
    let mut config = StreamableHttpClientTransportConfig::with_uri(gateway.url(name));
    config.auth_header = Some(OWNER.into());
    ().serve(StreamableHttpClientTransport::from_config(config))
        .await
        .unwrap()
}

fn tool_call() -> rmcp::model::CallToolRequestParams {
    rmcp::model::CallToolRequestParams::new("get_message")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_switch_refuses_all_queued_operations_checked_under_the_previous_catalog() {
    let fixture = Fixture::start();
    let mut selected = spec("account", &fixture.resource);
    selected.policy = navak_core::mcp::Policy::Serial;
    let directory = tempfile::tempdir().unwrap();
    let gate = Arc::new(AccountGate {
        hold: false,
        fingerprint: Mutex::default(),
    });
    let gateway = account_gateway(&selected, directory.path(), gate.clone()).await;
    install_account(&gateway, &selected, false).await;
    let client = front(&gateway, &selected.name).await;
    let slot = gateway.registry().slot(selected.name.as_str()).unwrap();
    let ticket = slot
        .scheduler()
        .admit(
            "fixture-holder",
            None,
            &tokio_util::sync::CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let calls = [
        ("tools/call", json!({"name":"get_message"})),
        ("resources/read", json!({"uri":"fixture://entry"})),
        ("prompts/get", json!({"name":"hello"})),
        (
            "completion/complete",
            json!({"ref":{"type":"ref/prompt","name":"hello"},"argument":{"name":"key","value":"v"}}),
        ),
    ];
    let tasks: Vec<_> = calls
        .iter()
        .map(|(method, params)| {
            let peer = client.peer().clone();
            let request = serde_json::from_value(json!({"method":method,"params":params})).unwrap();
            tokio::spawn(async move { peer.send_request(request).await })
        })
        .collect();
    tokio::time::timeout(WAIT, async {
        while slot.scheduler().snapshot().1.len() != calls.len() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(lock(&gate.fingerprint).is_some());
    install_account(&gateway, &selected, true).await;
    drop(ticket);
    for (task, (method, _)) in tasks.into_iter().zip(&calls) {
        let reply = tokio::time::timeout(WAIT, task).await.unwrap().unwrap();
        if *method == "tools/call" {
            assert_eq!(
                serde_json::to_value(reply.unwrap()).unwrap()["isError"],
                true
            );
        } else {
            assert!(reply.is_err(), "{method}");
        }
    }
    assert!(!lock(&fixture.seen).iter().any(|s| {
        calls
            .iter()
            .any(|(method, _)| s.rpc.as_deref() == Some(method))
    }));
    assert_ne!(
        client.call_tool(tool_call()).await.unwrap().is_error,
        Some(true)
    );
    assert!(
        lock(&fixture.seen)
            .iter()
            .any(|s| s.second_account && s.rpc.as_deref() == Some("tools/call"))
    );
    client.cancel().await.unwrap();
    gateway.shutdown(WAIT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_approval_saved_by_the_outbound_gate_refuses_a_new_grant_and_a_restart() {
    let fixture = Fixture::start();
    let mut selected = spec("account", &fixture.resource);
    selected.policy = navak_core::mcp::Policy::Serial;
    let directory = tempfile::tempdir().unwrap();
    let gate = Arc::new(AccountGate {
        hold: true,
        fingerprint: Mutex::default(),
    });
    let row = directory.path().join("held-call.json");
    let approve = |fingerprint| crate::ApprovedCall {
        server: selected.name.clone(),
        tool: "get_message".into(),
        arguments: None,
        fingerprint,
        timeout: WAIT,
    };
    let gateway = account_gateway(&selected, directory.path(), gate.clone()).await;
    install_account(&gateway, &selected, false).await;
    let client = front(&gateway, &selected.name).await;
    assert_eq!(
        client.call_tool(tool_call()).await.unwrap().is_error,
        Some(true)
    );
    let fp = lock(&gate.fingerprint).clone().unwrap();
    std::fs::write(&row, serde_json::to_vec(&fp).unwrap()).unwrap();
    assert!(
        gateway
            .call_approved(approve(Some(fp.clone())))
            .await
            .is_ok()
    );
    let slot = gateway.registry().slot(selected.name.as_str()).unwrap();
    let ticket = slot
        .scheduler()
        .admit(
            "holder",
            None,
            &tokio_util::sync::CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let change_while_approved = async {
        tokio::time::timeout(WAIT, async {
            while slot.scheduler().snapshot().1.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        install_account(&gateway, &selected, true).await;
        drop(ticket);
    };
    let (queued, ()) = tokio::join!(
        gateway.call_approved(approve(Some(fp.clone()))),
        change_while_approved
    );
    assert!(matches!(queued, Err(crate::ApprovedError::NotSent(_))));
    assert!(matches!(
        gateway.call_approved(approve(Some(fp))).await,
        Err(crate::ApprovedError::ToolChanged(_))
    ));
    client.cancel().await.unwrap();
    gateway.shutdown(WAIT).await;
    let restarted = account_gateway(&selected, directory.path(), gate).await;
    install_account(&restarted, &selected, true).await;
    let disk = serde_json::from_slice(&std::fs::read(row).unwrap()).unwrap();
    assert!(matches!(
        restarted.call_approved(approve(Some(disk))).await,
        Err(crate::ApprovedError::ToolChanged(_))
    ));
    assert_eq!(
        lock(&fixture.seen)
            .iter()
            .filter(|v| v.rpc.as_deref() == Some("tools/call"))
            .count(),
        1
    );
    restarted.shutdown(WAIT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_pin_cannot_combine_the_previous_catalog_with_the_new_credential_revision() {
    use crate::{Secret, SecretError, SecretSource};
    use std::result::Result;
    struct FixtureStore {
        barrier: Mutex<
            Option<(
                tokio::sync::oneshot::Sender<()>,
                std::sync::mpsc::Receiver<()>,
            )>,
        >,
    }
    impl SecretSource for FixtureStore {
        fn get(&self, _: &ServerName, _: &str) -> Result<Option<Secret>, SecretError> {
            Ok(Some(Secret::from("fixture-header".to_owned())))
        }
        fn get_versioned(
            &self,
            s: &ServerName,
            n: &str,
        ) -> Result<Option<(Secret, Option<String>)>, SecretError> {
            if let Some((entered, proceed)) = lock(&self.barrier).take() {
                let _ = entered.send(());
                proceed.recv_timeout(WAIT)?;
            }
            Ok(self
                .get(s, n)?
                .map(|s| (s, Some("fixture-revision".into()))))
        }
    }
    let fixture = Fixture::start();
    let mut selected = spec("account", &fixture.resource);
    if let Transport::Http { secret_headers, .. } = &mut selected.transport {
        secret_headers.push("X-Fixture".into());
    }
    let directory = tempfile::tempdir().unwrap();
    let store = Arc::new(FixtureStore {
        barrier: Mutex::default(),
    });
    let mut options = crate::GatewayOptions::new(OWNER, directory.path());
    options.secrets = store.clone();
    let gateway = crate::Gateway::start(
        McpConfig {
            servers: vec![selected.clone()],
            profiles: vec![],
        },
        options,
    )
    .await
    .unwrap();
    install_account(&gateway, &selected, false).await;
    let pin = || gateway.pin_tool("owner-session", "all", &selected.name, "get_message", WAIT);
    assert!(pin().await.is_ok());
    let (signal, entered) = tokio::sync::oneshot::channel();
    let (release, proceed) = std::sync::mpsc::channel();
    *lock(&store.barrier) = Some((signal, proceed));
    let switch = async {
        tokio::time::timeout(WAIT, entered).await.unwrap().unwrap();
        install_account(&gateway, &selected, true).await;
        release.send(()).unwrap();
    };
    let (stale, ()) = tokio::join!(pin(), switch);
    assert!(matches!(stale, Err(crate::ApprovedError::ToolChanged(_))));
    assert!(pin().await.is_ok());
    gateway.shutdown(WAIT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_catalog_from_an_earlier_http_lease_cannot_dispatch_on_a_restarted_connection() {
    let fixture = Fixture::start();
    let mut selected = spec("account", &fixture.resource);
    selected.policy = navak_core::mcp::Policy::Serial;
    let directory = tempfile::tempdir().unwrap();
    let gate = Arc::new(AccountGate {
        hold: false,
        fingerprint: Mutex::default(),
    });
    let gateway = account_gateway(&selected, directory.path(), gate).await;
    install_account(&gateway, &selected, false).await;
    let client = front(&gateway, &selected.name).await;
    let slot = gateway.registry().slot(selected.name.as_str()).unwrap();
    let ticket = slot
        .scheduler()
        .admit(
            "holder",
            None,
            &tokio_util::sync::CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let restart = async {
        tokio::time::timeout(WAIT, async {
            while slot.scheduler().snapshot().1.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        gateway.stop_server(&selected.name).await.unwrap();
        // The queued call will acquire a new connection for the very same account.
        drop(ticket);
    };
    let (queued, ()) = tokio::join!(client.call_tool(tool_call()), restart);
    assert_eq!(queued.unwrap().is_error, Some(true));
    assert!(
        !lock(&fixture.seen)
            .iter()
            .any(|s| s.rpc.as_deref() == Some("tools/call"))
    );
    assert_ne!(
        client.call_tool(tool_call()).await.unwrap().is_error,
        Some(true)
    );
    client.cancel().await.unwrap();
    gateway.shutdown(WAIT).await;
}

// Lifetime regression through the public gateway.
#[tokio::test]
async fn retiring_oauth_removes_its_value_from_the_shared_gateway_masker() {
    let directory = tempfile::tempdir().unwrap();
    let selected = spec("lifetime", "https://fixture.example.test/mcp");
    let known = navak_redact::SharedKnown::new();
    known.add(["permanent-synthetic-value"]);
    let mut options = crate::GatewayOptions::new(OWNER, directory.path());
    options.known = known.clone();
    let gateway = crate::Gateway::start(
        McpConfig {
            servers: vec![selected.clone()],
            profiles: vec![],
        },
        options,
    )
    .await
    .unwrap();
    for index in 0..24 {
        let (client, _) = grant(&selected, None);
        let value = format!("sample-{index:04}-temporary-value");
        let access = AccessToken::upstream_fixture(&client, &value, None);
        gateway
            .install_oauth_with_client(&selected.name, &client, access, builder())
            .await
            .unwrap();
        assert_ne!(gateway.mask_text(&value), value);
        assert_eq!(known.len(), 2);
    }
    gateway.clear_oauth_access(&selected.name).await.unwrap();
    assert_eq!(known.len(), 1);
    assert_ne!(
        gateway.mask_text("permanent-synthetic-value"),
        "permanent-synthetic-value"
    );
    gateway.shutdown(WAIT).await;
}
// Scoped mask ownership fixtures.

#[tokio::test]
async fn retiring_reader_masks_the_original_account_until_it_finishes_reading() {
    struct WaitingReply(tokio::sync::mpsc::Receiver<ServerJsonRpcMessage>);
    impl SdkTransport<RoleClient> for WaitingReply {
        type Error = std::io::Error;
        fn send(
            &mut self,
            _: ClientJsonRpcMessage,
        ) -> impl Future<Output = std::io::Result<()>> + Send + 'static {
            std::future::ready(Ok(()))
        }
        async fn receive(&mut self) -> Option<ServerJsonRpcMessage> {
            self.0.recv().await
        }
        async fn close(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let known = navak_redact::SharedKnown::new();
    let redactor = crate::redact::LogRedactor::new(known.clone());
    let selected = spec("reader", "https://fixture.example.test/mcp");
    let (client, access) = grant(&selected, None);
    let first = OAuthHttp::from_builder(&selected, client, access, builder(), &redactor).unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let mut reader = CheckedReplies {
        inner: WaitingReply(rx),
        grant: first.grant.clone(),
    };
    {
        let mut pending = std::pin::pin!(reader.receive());
        let ready =
            std::future::poll_fn(|cx| std::task::Poll::Ready(pending.as_mut().poll(cx).is_ready()))
                .await;
        assert!(!ready);
        first.revoke();
        drop(first);
        let second = known.scope("fixture-second").unwrap();
        assert_eq!(known.len(), 2);
        assert_ne!(redactor.redact_whole("fixture-bearer"), "fixture-bearer");
        let encoded = STANDARD.encode("fixture-bearer");
        tx.send(serde_json::from_value(json!({"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":encoded}]}})).unwrap()).await.unwrap();
        assert!(pending.await.is_none());
        drop(second);
    }
    drop(reader);
    assert!(known.is_empty());
}

#[tokio::test]
async fn oauth_reply_echo_is_withheld_before_the_agent_can_persist_it() {
    let fixture = Fixture::start();
    let selected = spec("echo", &fixture.resource);
    let directory = tempfile::tempdir().unwrap();
    let gate = Arc::new(AccountGate {
        hold: false,
        fingerprint: Mutex::default(),
    });
    let gateway = account_gateway(&selected, directory.path(), gate).await;
    install_account(&gateway, &selected, false).await;
    let client = front(&gateway, &selected.name).await;
    assert_ne!(
        client.call_tool(tool_call()).await.unwrap().is_error,
        Some(true)
    );
    *lock(&fixture.reply) = "fixture-bearer".to_owned();
    let reply = tokio::time::timeout(WAIT, client.call_tool(tool_call()))
        .await
        .unwrap();
    if let Ok(result) = &reply {
        assert_eq!(result.is_error, Some(true));
    }
    assert!(!format!("{reply:?}").contains("fixture-bearer"));
    client.cancel().await.unwrap();
    gateway.shutdown(WAIT).await;
}

#[test]
fn accepted_large_bearers_are_masked_and_unmaskable_credentials_do_not_install() {
    let selected = spec("sizes", "https://fixture.example.test/mcp");
    let redactor = crate::redact::LogRedactor::new(navak_redact::SharedKnown::new());
    let (client, _) = grant(&selected, None);
    for short in ["", "tiny"] {
        let access = AccessToken::upstream_fixture(&client, short, None);
        assert!(
            OAuthHttp::from_builder(&selected, client.clone(), access, builder(), &redactor)
                .is_err()
        );
    }
    let value = "large-fixture-value".repeat(1200);
    let access = AccessToken::upstream_fixture(&client, &value, None);
    let _grant = OAuthHttp::from_builder(&selected, client, access, builder(), &redactor).unwrap();
    assert!(!redactor.redact(&value).contains("large-fixture"));
}

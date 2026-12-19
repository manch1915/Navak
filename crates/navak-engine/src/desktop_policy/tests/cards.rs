use super::*;
use navak_core::desktop::permissions::AccessLevel;
use navak_ipc::{
    Client, ClientConfig, DesktopAccessRequest, DesktopCard, DesktopDecision, EventBus, Handler,
    Server, ServerConfig, roles::RoleResolver,
};
use std::process::Stdio;
use std::time::Duration;
use tracing::instrument::WithSubscriber as _;

struct Endpoint(
    DesktopPolicy,
    SessionManager,
    tracing::Dispatch,
    Arc<navak_redact::LiveRedactor>,
    Arc<Mutex<Vec<String>>>,
    Arc<navak_mcp::DesktopSlot>,
);

impl Handler for Endpoint {
    async fn handle(&self, call: Call, ctx: ConnectionContext) -> Result<Reply, RpcError> {
        async {
            match call {
                Call::DesktopRequestAccess(request) => {
                    let result = self.0.request(&self.1, ctx, request).await;
                    if let Ok(Reply::DesktopAccess(Some(access))) = &result {
                        self.4.lock().unwrap().push(access.target.clone());
                    }
                    result
                }
                Call::DesktopCardNext | Call::DesktopDecide(_) => self.0.card(ctx, call).await,
                Call::DesktopCheck(check) => self.0.check(&self.1, ctx, check).await,
                Call::DesktopSnapshot(request) => {
                    let masking = Arc::clone(&self.3);
                    self.0
                        .snapshot(&self.1, ctx, request, Some(masking), &self.5)
                        .await
                }
                Call::DesktopRevoke(_) => self.0.owner(ctx, call).await,
                _ => Err(roles::forbidden(call.method())),
            }
        }
        .with_subscriber(self.2.clone())
        .await
    }
}

async fn serve(
    handler: Arc<Endpoint>,
    roles: Arc<dyn RoleResolver>,
) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let pipe = format!(r"\\.\pipe\navak-card-{}", uuid::Uuid::new_v4());
    let mut config = ServerConfig::new("fixture");
    config.pipe_name.clone_from(&pipe);
    config.roles = Some(roles);
    let server = Server::bind(config, EventBus::new()).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        server
            .serve(handler, async {
                let _ = stopped.await;
            })
            .await
            .map_err(std::io::Error::other)
    });
    (pipe, stop, task)
}

async fn client(pipe: String) -> Client {
    let mut config = ClientConfig::new("fixture", "0");
    config.pipe_name = pipe;
    Client::connect_with(config).await.unwrap()
}

#[test]
#[ignore = "child process serving only as a held application identity"]
fn synthetic_target() {
    use std::io::Read as _;
    std::io::stdin().read_exact(&mut [0]).ok();
}

async fn next_card(owner: &Client) -> DesktopCard {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(card) = owner.desktop_card().await.unwrap() {
                break card;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "run as a synthetic installed owner process"]
async fn synthetic_owner() {
    let pipe = std::env::var("NAVAK_CARD_OWNER_PIPE").unwrap();
    let owner = client(pipe.clone()).await;
    let card = next_card(&owner).await;
    assert_eq!(
        card.process_id.to_string(),
        std::env::var("NAVAK_CARD_PID").unwrap()
    );
    assert!(card.path.ends_with("card-target.exe"));
    let decide = |revision| {
        Call::DesktopDecide(DesktopDecision {
            id: card.id.clone(),
            revision,
            session_id: card.session_id.clone(),
            level: Some(AccessLevel::View),
        })
    };
    assert!(owner.call::<()>(decide(card.revision + 1)).await.is_err());
    assert!(
        client(pipe)
            .await
            .call::<()>(decide(card.revision))
            .await
            .is_err()
    );
    owner.call::<()>(decide(card.revision)).await.unwrap();
    assert!(owner.call::<()>(decide(card.revision)).await.is_err());
    owner
        .call::<()>(Call::DesktopRevoke(navak_ipc::DesktopRevoke {
            session_id: card.session_id,
            target: "private-synthetic-absent-target".into(),
        }))
        .await
        .unwrap();
    let next = next_card(&owner).await;
    owner
        .call::<()>(Call::DesktopDecide(DesktopDecision {
            id: next.id,
            revision: next.revision,
            session_id: next.session_id,
            level: None,
        }))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a built synthetic fake_codex executable"]
async fn a_registered_owner_opens_and_lowers_a_real_local_process_request() {
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("navak-app.exe");
    let target_exe = dir.path().join("card-target.exe");
    let fake = dir.path().join("codex-fake.exe");
    std::fs::copy(std::env::var_os("NAVAK_CARD_FAKE_CODEX").unwrap(), &fake).unwrap();
    let window = std::env::var_os("NAVAK_CARD_WINDOW_FIXTURE");
    let engine_fixture = std::env::current_exe().unwrap();
    std::fs::copy(
        window.as_ref().map(Path::new).unwrap_or(&engine_fixture),
        &app,
    )
    .unwrap();
    let snapshot_fixture = std::env::var_os("NAVAK_SNAPSHOT_APP_FIXTURE");
    std::fs::copy(
        snapshot_fixture
            .as_deref()
            .map(Path::new)
            .unwrap_or(&engine_fixture),
        &target_exe,
    )
    .unwrap();
    let mut command = navak_win::spawn::command(target_exe);
    command.stdin(Stdio::piped());
    if snapshot_fixture.is_some() {
        command.arg("--snapshot-fixture").stdout(Stdio::piped());
    } else {
        command.args([
            "--ignored",
            "--exact",
            "desktop_policy::tests::cards::synthetic_target",
        ]);
    }
    let mut target = command.spawn().unwrap();
    if snapshot_fixture.is_some() {
        use std::io::BufRead as _;
        let mut line = String::new();
        std::io::BufReader::new(target.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "SNAPSHOT_READY");
    }
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let spawner =
        navak_sessions::CodexSpawner::new(&fake, navak_sessions::CodexDefaults::default());
    let manager =
        SessionManager::with_spawner(store, ManagerConfig::new("unused.exe"), Arc::new(spawner))
            .await
            .unwrap();
    let row = manager
        .create(NewSession {
            cwd: dir.path().display().to_string(),
            agent: AgentKind::Codex,
            class: SessionClass::Interactive,
            provider: None,
            title: None,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        })
        .await
        .unwrap();
    manager.send(&row.id, "hello", false).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while manager.runtime(&row.id).pid.is_none()
            || !manager.session(&row.id).await.unwrap().state.has_process()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let file = dir.path().join("config.toml");
    Config::default().save(&file).unwrap();
    let logs = dir.path().join("audit-log");
    let (subscriber, guard) =
        navak_core::logging::file_subscriber(&logs, "engine", "info").unwrap();
    let granted_refs = Arc::new(Mutex::new(Vec::new()));
    let gateway = navak_mcp::Gateway::start(
        navak_core::mcp::McpConfig::default(),
        navak_mcp::GatewayOptions::new("local-desktop-fixture", dir.path().join("catalog")),
    )
    .await
    .unwrap();
    let handler = Arc::new(Endpoint(
        DesktopPolicy::new(file),
        manager.clone(),
        tracing::Dispatch::new(subscriber),
        Arc::new(navak_redact::LiveRedactor::new(
            navak_redact::Rules::builtin().unwrap(),
            navak_redact::SharedKnown::from_known(navak_redact::KnownSecrets::from_values([
                "m9-private-known-window",
            ])),
            navak_redact::Lang::En,
        )),
        Arc::clone(&granted_refs),
        gateway.install_desktop().unwrap(),
    ));
    let (owner_pipe, stop_owner, owner_task) = serve(
        handler,
        Arc::new(roles::JobRoles::new(
            navak_win::pipe_peer::InstallDirs::new([dir.path().to_owned()]),
        )),
    )
    .await;
    use std::io::Write as _;
    let pid = target.id();
    let job = navak_win::pipe_peer::new_agent_job(Some(row.id.as_str())).unwrap();
    let mut service = navak_win::spawn::command(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "desktop_policy::tests::cards::synthetic_service",
        ])
        .env("NAVAK_CARD_OWNER_PIPE", &owner_pipe)
        .env("NAVAK_CARD_ROOT", dir.path())
        .env("NAVAK_CARD_SESSION", row.id.as_str())
        .env("NAVAK_CARD_PID", pid.to_string())
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    job.assign(&service).unwrap();
    let mut gate = service.stdin.take().unwrap();
    gate.write_all(&[1]).unwrap();
    wait_marker(&mut service, &dir.path().join("requested")).await;
    let output = tokio::task::spawn_blocking(move || {
        navak_win::spawn::command(app)
            .args(if window.is_some() {
                vec![
                    "--exact",
                    "window::desktop_card::tests::registered_card_window_fixture",
                ]
            } else {
                vec![
                    "--ignored",
                    "--exact",
                    "desktop_policy::tests::cards::synthetic_owner",
                ]
            })
            .env("NAVAK_CARD_OWNER_PIPE", owner_pipe)
            .env("NAVAK_CARD_PID", pid.to_string())
            .output()
    })
    .await
    .unwrap()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    gate.write_all(&[2]).unwrap();
    wait_marker(&mut service, &dir.path().join("checked")).await;
    drop(target.stdin.take());
    target.wait().unwrap();
    gate.write_all(&[3]).unwrap();
    assert!(service.wait().unwrap().success());
    manager.sleep(&row.id).await.unwrap();
    stop_owner.send(()).unwrap();
    owner_task.await.unwrap().unwrap();
    gateway.shutdown(Duration::from_secs(1)).await;
    // The worker guard drains every queued event after both clients have exited.
    drop(guard);
    let log = std::fs::read_dir(&logs)
        .unwrap()
        .map(|p| std::fs::read_to_string(p.unwrap().path()).unwrap())
        .collect::<String>();
    let events: Vec<_> = log
        .lines()
        .filter(|line| line.contains("navak_engine::desktop_policy::audit"))
        .collect();
    assert_eq!(
        events
            .iter()
            .filter(|line| line.contains("action=decide.view outcome=granted"))
            .count(),
        1
    );
    assert!(
        events
            .iter()
            .any(|line| line.contains("action=check.snapshot outcome=allowed"))
    );
    assert!(
        events
            .iter()
            .any(|line| line.contains("action=check.invoke outcome=denied"))
    );
    assert!(
        events
            .iter()
            .any(|line| line.contains("action=check.snapshot outcome=denied"))
    );
    if std::env::var_os("NAVAK_CARD_WINDOW_FIXTURE").is_none() {
        for expected in [
            "action=request.view outcome=denied",
            "action=decide.deny outcome=declined",
        ] {
            assert_eq!(
                events.iter().filter(|line| line.contains(expected)).count(),
                1
            );
        }
        assert_eq!(
            events
                .iter()
                .filter(|line| line.contains("action=revoke outcome=absent"))
                .count(),
            1
        );
    }
    for private in [
        row.id.as_str(),
        "card-target.exe",
        "private-synthetic-target-reference",
        "private-synthetic-absent-target",
        dir.path().to_str().unwrap(),
    ] {
        assert!(
            !log.contains(private),
            "private fixture data appeared in the log"
        );
    }
    for line in &events {
        let fields = line
            .split_once("desktop policy ")
            .unwrap()
            .1
            .split_whitespace()
            .collect::<Vec<_>>();
        assert!(matches!(fields.len(), 3 | 5));
        let tag = fields[0].strip_prefix("session_tag=").unwrap();
        assert!(tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit()));
        if fields.len() == 5 {
            for (field, prefix) in [(fields[1], "app_tag="), (fields[2], "ref_tag=")] {
                let value = field.strip_prefix(prefix).unwrap();
                assert!(value.len() == 16 && value.bytes().all(|c| c.is_ascii_hexdigit()));
            }
        }
        assert!(
            fields[fields.len() - 2].starts_with("action=")
                && fields[fields.len() - 1].starts_with("outcome=")
        );
    }
    fn tags(line: &str) -> Vec<&str> {
        line.split_whitespace()
            .filter(|f| f.starts_with("app_tag=") || f.starts_with("ref_tag="))
            .collect()
    }
    let granted = events
        .iter()
        .find(|l| l.contains("action=decide.view outcome=granted"))
        .unwrap();
    let expected = tags(granted);
    assert_eq!(expected.len(), 2);
    for label in [
        "action=request.full outcome=allowed",
        "action=check.snapshot outcome=allowed",
        "action=check.invoke outcome=denied",
    ] {
        assert_eq!(
            tags(events.iter().find(|l| l.contains(label)).unwrap()),
            expected
        );
    }
    let refs = granted_refs.lock().unwrap();
    assert!(!refs.is_empty());
    assert!(refs.iter().all(|value| !log.contains(value)));
    if snapshot_fixture.is_some() {
        let returned = events
            .iter()
            .filter(|l| l.contains("action=snapshot outcome=returned"))
            .collect::<Vec<_>>();
        assert_eq!(returned.len(), 1);
        assert_eq!(tags(returned[0]), expected);
        assert!(
            !log.contains("Snapshot fixture public")
                && !log.contains("m9-private-known-window")
                && !log.contains("unpublished-password-value")
        );
        if let Some(path) = std::env::var_os("NAVAK_SNAPSHOT_AUDIT_RECEIPT") {
            let file = std::fs::File::create_new(path).unwrap();
            let tagged = events.iter().filter(|e| tags(e).len() == 2).count();
            serde_json::to_writer(file,&serde_json::json!({
                "rows":events.len(),"tagged":tagged,"unresolved":events.len()-tagged,
                "returned":returned.len(),"grantAndReadTagsMatch":true,"privateValuesPresent":false,
                "writerFlushed":true,"boundFields":["session_tag","app_tag","ref_tag","action","outcome"]
            })).unwrap();
        }
    }
    assert_eq!(
        events
            .iter()
            .filter(|line| line.contains("action=request.full outcome=allowed"))
            .count(),
        1
    );
    let count = |label: &str| events.iter().filter(|l| l.ends_with(label)).count();
    println!(
        "NAVAK_DESKTOP_AUDIT rows={} granted={} allowed={} denied={} absent={} base_fields=3 flushed=true tagged_fields=5",
        events.len(),
        count("outcome=granted"),
        count("outcome=allowed"),
        count("outcome=denied"),
        count("outcome=absent")
    );
}

async fn wait_marker(child: &mut std::process::Child, path: &Path) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !path.is_file() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "fixture exited before {}",
                path.display()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "runs inside the fixture's registered session job"]
async fn synthetic_service() {
    use std::io::Read as _;
    let phase = |expected| {
        let mut b = [0];
        std::io::stdin().read_exact(&mut b).unwrap();
        assert_eq!(b, [expected]);
    };
    phase(1);
    let agent = client(std::env::var("NAVAK_CARD_OWNER_PIPE").unwrap()).await;
    let root = PathBuf::from(std::env::var_os("NAVAK_CARD_ROOT").unwrap());
    let id = SessionId(std::env::var("NAVAK_CARD_SESSION").unwrap());
    assert!(agent.desktop_card().await.is_err());
    assert!(
        agent
            .desktop_check(request(
                &id,
                "private-synthetic-target-reference",
                DesktopAction::Snapshot
            ))
            .await
            .is_err()
    );
    std::fs::write(root.join("requested"), []).unwrap();
    let access = if let Some(cli) = std::env::var_os("NAVAK_CARD_MCP_CLI") {
        let id = id.clone();
        tokio::task::spawn_blocking(move || mcp_grant(Path::new(&cli), &id))
            .await
            .unwrap()
    } else {
        agent
            .desktop_request_access(DesktopAccessRequest {
                session_id: id.clone(),
                process_id: std::env::var("NAVAK_CARD_PID").unwrap().parse().unwrap(),
                level: AccessLevel::Full,
            })
            .await
            .unwrap()
            .expect("owner granted the request")
    };
    assert_eq!(access.level, AccessLevel::View);
    if std::env::var_os("NAVAK_CARD_WINDOW_FIXTURE").is_none() {
        let decision = agent
            .desktop_request_access(DesktopAccessRequest {
                session_id: id.clone(),
                process_id: std::env::var("NAVAK_CARD_PID").unwrap().parse().unwrap(),
                level: AccessLevel::View,
            })
            .await
            .unwrap();
        assert!(decision.is_none());
    }
    let check = |action| request(&id, &access.target, action);
    phase(2);
    if std::env::var_os("NAVAK_SNAPSHOT_APP_FIXTURE").is_some() {
        let cli = std::env::var_os("NAVAK_CARD_MCP_CLI").unwrap();
        let response = mcp_snapshot(Path::new(&cli), &id, &access.target);
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.starts_with(navak_desktop::tools::UNTRUSTED_HEADER)
                && text.ends_with("[end of application content]")
        );
        assert!(
            text.contains("Snapshot fixture public"),
            "expected content of the held window"
        );
        assert!(
            !text.contains("m9-private-known-window")
                && !text.contains("unpublished-password-value")
        );
        let bad = mcp_snapshot(Path::new(&cli), &id, "unknown-target");
        assert_eq!(bad["result"]["isError"], true);
        assert!(
            agent
                .desktop_snapshot(navak_ipc::DesktopSnapshotRequest {
                    session_id: SessionId("another-fixture".into()),
                    target: access.target.clone()
                })
                .await
                .is_err()
        );
    }
    agent
        .desktop_check(check(DesktopAction::Snapshot))
        .await
        .unwrap();
    assert!(
        agent
            .desktop_check(check(DesktopAction::Invoke))
            .await
            .is_err()
    );
    std::fs::write(root.join("checked"), []).unwrap();
    phase(3);
    if std::env::var_os("NAVAK_SNAPSHOT_APP_FIXTURE").is_some() {
        let cli = std::env::var_os("NAVAK_CARD_MCP_CLI").unwrap();
        assert_eq!(
            mcp_snapshot(Path::new(&cli), &id, &access.target)["result"]["isError"],
            true
        );
    }
    assert!(
        agent
            .desktop_check(check(DesktopAction::Snapshot))
            .await
            .is_err()
    );
}

fn mcp_grant(cli: &Path, id: &SessionId) -> navak_ipc::DesktopAccess {
    use std::io::Write as _;
    let mut mcp = navak_win::spawn::command(cli)
        .args(["desktop-mcp", "--session", id.as_str()])
        .env(
            "NAVAK_PIPE",
            std::env::var("NAVAK_CARD_OWNER_PIPE").unwrap(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut writer = mcp.stdin.take().unwrap();
    let pid: u32 = std::env::var("NAVAK_CARD_PID").unwrap().parse().unwrap();
    for msg in [
        serde_json::json!({"jsonrpc":"2.0","method":"initialize","id":1,"params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}),
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        serde_json::json!({"jsonrpc":"2.0","method":"tools/list","id":2}),
        serde_json::json!({"jsonrpc":"2.0","method":"tools/call","id":3,"params":{"name":"desktop_request_access","arguments":{"process_id":pid,"level":"full"}}}),
    ] {
        writeln!(writer, "{msg}").unwrap();
    }
    drop(writer);
    let output = mcp.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let replies: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 3);
    assert_eq!(
        replies[1]["result"]["tools"][0]["name"],
        "desktop_request_access"
    );
    let text = replies[2]["result"]["content"][0]["text"].as_str().unwrap();
    let reference = text
        .strip_prefix("Granted view · target ")
        .expect("MCP returned the owner's lower level");
    navak_ipc::DesktopAccess {
        target: reference.into(),
        level: AccessLevel::View,
    }
}

fn mcp_snapshot(cli: &Path, id: &SessionId, target: &str) -> serde_json::Value {
    use std::io::Write as _;
    let mut mcp = navak_win::spawn::command(cli)
        .args(["desktop-mcp", "--session", id.as_str()])
        .env(
            "NAVAK_PIPE",
            std::env::var("NAVAK_CARD_OWNER_PIPE").unwrap(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let msg = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"desktop_snapshot","arguments":{"target":target}}});
    let mut input = mcp.stdin.take().unwrap();
    writeln!(input, "{msg}").unwrap();
    drop(input);
    let output = mcp.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stdout.len() <= 65536 && output.stdout.ends_with(b"\n"));
    serde_json::from_slice(&output.stdout).unwrap()
}

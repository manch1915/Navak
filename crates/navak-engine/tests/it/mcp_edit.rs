//! Changing MCP servers and profiles over the pipe while sessions run: a real engine, the
//! fake agents and `navak-mcp`'s fake MCP server. The test acts as the agent's MCP client
//! with the configuration the fake agent was started with.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::collections::BTreeMap;
use std::path::Path;

use common::{TestEnv, eventually, stderr, stdout, wait_item, wait_state};
use navak_core::mcp::{McpConfig, Profile, ServerName, ServerSpec, Transport};
use navak_core::model::{AgentKind, QueueStatus, SessionState};
use navak_ipc::{Client, ClientError, ErrorCode, McpApply, McpServerRemove, McpServerSave};
use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};

fn name(text: &str) -> ServerName {
    ServerName::new(text).unwrap()
}

fn fake_spec(server: &str, exe: &Path, extra_args: &[&str]) -> ServerSpec {
    let mut env = BTreeMap::new();
    env.insert("FAKE_MCP_LABEL".to_owned(), server.to_owned());
    let mut args = vec!["--fake".to_owned()];
    args.extend(extra_args.iter().map(|a| (*a).to_owned()));
    ServerSpec::new(
        name(server),
        Transport::Stdio {
            command: exe.display().to_string(),
            args,
            cwd: None,
            env,
            secret_env: Vec::new(),
        },
    )
}

fn save(spec: ServerSpec) -> McpServerSave {
    McpServerSave {
        spec,
        secrets: Vec::new(),
        base: None,
        keep_rules: false,
        keep_secrets: false,
    }
}

/// The `--mcp-config` objects the fake agents were started with, in order.
fn client_configs(env: &TestEnv) -> Vec<Value> {
    env.fake_log()
        .iter()
        .filter_map(|line| line.strip_prefix("mcp-config "))
        .map(|text| serde_json::from_str(text).unwrap())
        .collect()
}

async fn connect(entry: &Value) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let bearer = entry["headers"]["Authorization"].as_str().unwrap();
    let mut config = StreamableHttpClientTransportConfig::with_uri(entry["url"].as_str().unwrap());
    config.auth_header = Some(bearer.trim_start_matches("Bearer ").to_owned());
    ().serve(StreamableHttpClientTransport::from_config(config))
        .await
        .unwrap()
}

async fn call_text(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    args: Value,
) -> String {
    let Value::Object(args) = args else {
        panic!("arguments must be an object")
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(args))
        .await
        .unwrap();
    serde_json::to_value(&result).unwrap()["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

async fn pid_of(client: &Client, server: &str) -> Option<u32> {
    client
        .mcp_status()
        .await
        .unwrap()
        .servers
        .into_iter()
        .find(|s| s.name.as_str() == server)
        .and_then(|s| s.pid)
}

fn code<T: std::fmt::Debug>(result: &Result<T, ClientError>) -> Option<ErrorCode> {
    match result {
        Err(ClientError::Rpc(err)) => Some(err.code.clone()),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_session_should_follow_added_changed_and_removed_servers() {
    let mut env = TestEnv::new("mcp-edit-live");
    let fake = env.install_fake_mcp("edit-live");
    navak_mcp::save_config(
        &env.mcp_toml_path(),
        &McpConfig {
            servers: vec![fake_spec("echo1", &fake, &[])],
            profiles: Vec::new(),
        },
    )
    .unwrap();
    env.allow_fake_mcp_tools();
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let sent = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let first = client_configs(&env).remove(0);
    let echo1 = connect(&first["mcpServers"]["echo1"]).await;
    assert_eq!(call_text(&echo1, "echo", json!({"text": "a"})).await, "a");
    let old_pid = pid_of(&client, "echo1").await.unwrap();

    // Changed: the same connection reaches the new program; the old one is gone.
    let changed = client
        .mcp_server_update(save(fake_spec("echo1", &fake, &["--v2"])))
        .await
        .unwrap();
    let argv = call_text(&echo1, "args", json!({})).await;
    assert_eq!(changed.reload.changed, [name("echo1")]);
    assert_eq!(changed.sessions.len(), 1);
    assert_eq!(changed.sessions[0].apply, McpApply::Live);
    assert!(argv.contains("--v2"), "{argv}");
    assert!(
        !env.pids_of_exe(&fake).contains(&old_pid),
        "the old program still runs"
    );

    // Added: the running agent was never told its address, so its process is replaced
    // before the next turn, and the new one has it.
    let added = client
        .mcp_server_add(save(fake_spec("echo2", &fake, &[])))
        .await
        .unwrap();
    let pending = client.mcp_sessions().await.unwrap();
    assert_eq!(added.sessions[0].added, [name("echo2")]);
    assert_eq!(added.sessions[0].apply, McpApply::NextTurn);
    assert!(pending[0].restart_pending, "{pending:?}");
    let again = client
        .send(session.id.clone(), "again", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, again.id, QueueStatus::Done).await;
    let configs = client_configs(&env);
    assert_eq!(configs.len(), 2, "the process was not replaced");
    let echo2 = connect(&configs[1]["mcpServers"]["echo2"]).await;
    assert_eq!(call_text(&echo2, "echo", json!({"text": "b"})).await, "b");
    let settled = eventually("the replacement to be announced", || async {
        let views = client.mcp_sessions().await.unwrap();
        views
            .iter()
            .any(|view| {
                !view.restart_pending
                    && view.servers
                        == [
                            name("artifacts"),
                            name("browser"),
                            name("echo1"),
                            name("echo2"),
                        ]
            })
            .then_some(views)
    })
    .await;
    assert_eq!(settled.len(), 1);

    // Removed: its tools are gone for the running session, calls are refused, the process
    // ends.
    let echo2_pid = pid_of(&client, "echo2").await.unwrap();
    let removed = client
        .mcp_server_remove(McpServerRemove {
            server: name("echo2"),
            base: None,
        })
        .await
        .unwrap();
    let tools = echo2.list_all_tools().await.unwrap();
    let refused = call_text(&echo2, "echo", json!({"text": "c"})).await;
    assert_eq!(removed.sessions[0].removed, [name("echo2")]);
    assert_eq!(removed.sessions[0].apply, McpApply::Live);
    assert!(tools.is_empty(), "{tools:?}");
    assert!(refused.contains("was removed"), "{refused}");
    eventually("the removed server's process to end", || async {
        (!env.pids_of_exe(&fake).contains(&echo2_pid)).then_some(())
    })
    .await;

    // The console mirrors the methods.
    let console = env.navak(&[
        "mcp",
        "server",
        "add",
        "echo3",
        "--command",
        &fake.display().to_string(),
        "--arg",
        "--fake",
    ]);
    let config = client.mcp_config().await.unwrap();
    assert!(
        console.status.success() && stdout(&console).contains("echo3"),
        "{} {}",
        stdout(&console),
        stderr(&console)
    );
    assert!(
        config
            .servers
            .iter()
            .any(|spec| spec.name.as_str() == "echo3")
    );
    let profile = env.navak(&["mcp", "profile", "set", "small", "echo1"]);
    let moved = env.navak(&["mcp", "session-profile", session.id.as_str(), "small"]);
    assert!(profile.status.success(), "{}", stderr(&profile));
    assert!(
        moved.status.success() && stdout(&moved).contains("small"),
        "{} {}",
        stdout(&moved),
        stderr(&moved)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn profile_edits_should_reach_running_sessions_and_hand_edits_and_rules_should_stop_a_change()
{
    let mut env = TestEnv::new("mcp-edit-profiles");
    let fake = env.install_fake_mcp("edit-profiles");
    navak_mcp::save_config(
        &env.mcp_toml_path(),
        &McpConfig {
            servers: vec![
                fake_spec("echo1", &fake, &[]),
                fake_spec("echo2", &fake, &[]),
            ],
            profiles: vec![Profile {
                name: "both".into(),
                servers: vec![name("echo1"), name("echo2")],
            }],
        },
    )
    .unwrap();
    // The fake tools are allowed for every server, and echo1 by name too.
    let rules = env.home().join("config").join("tool-rules.toml");
    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    std::fs::write(
        &rules,
        "version = 1\n[[rule]]\nid = 'fake-mcp-tools'\naction = 'allow'\nmcp = '*/*'\n\
         [[rule]]\nid = 'echo1-by-name'\naction = 'allow'\nmcp = 'echo1/*'\n",
    )
    .unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.mcp_profile = Some("both".into());
    let session = client.create_session(new).await.unwrap();
    let sent = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let entry = client_configs(&env).remove(0);
    for builtin in ["artifacts", "browser"] {
        assert!(entry["mcpServers"].get(builtin).is_none());
    }
    let echo2 = connect(&entry["mcpServers"]["echo2"]).await;
    assert_eq!(call_text(&echo2, "echo", json!({"text": "x"})).await, "x");

    // The profile loses echo2: live for the running session, its calls refused.
    let narrowed = client
        .mcp_profile_set(navak_ipc::McpProfileSet {
            profile: Profile {
                name: "both".into(),
                servers: vec![name("echo1")],
            },
            base: None,
        })
        .await
        .unwrap();
    let refused = call_text(&echo2, "echo", json!({"text": "y"})).await;
    assert_eq!(narrowed.sessions[0].removed, [name("echo2")]);
    assert_eq!(narrowed.sessions[0].apply, McpApply::Live);
    assert!(
        refused.contains("no longer in this session's MCP profile"),
        "{refused}"
    );

    // The running process already knows echo2. It learns both built-in endpoints on its next turn.
    let switched = client
        .mcp_session_profile(session.id.clone(), "all")
        .await
        .unwrap();
    assert_eq!(
        (switched.added.clone(), switched.apply),
        (
            vec![name("artifacts"), name("browser"), name("echo2")],
            McpApply::NextTurn
        )
    );
    assert_eq!(call_text(&echo2, "echo", json!({"text": "z"})).await, "z");
    let sent = client
        .send(session.id.clone(), "profile changed", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let configs = client_configs(&env);
    let servers = &configs.last().unwrap()["mcpServers"];
    for builtin in ["artifacts", "browser"] {
        assert!(servers.get(builtin).is_some());
    }
    let stored = client.session(session.id.clone()).await.unwrap();
    assert_eq!(stored.mcp_profile.as_deref(), Some("all"));

    // A profile in use, or the default one, is not removed.
    let in_use = client
        .mcp_profile_set(navak_ipc::McpProfileSet {
            profile: Profile {
                name: "spare".into(),
                servers: vec![name("echo1")],
            },
            base: None,
        })
        .await;
    assert!(in_use.is_ok());
    let default = client
        .mcp_profile_remove(navak_ipc::McpProfileRemove {
            name: "all".into(),
            base: None,
        })
        .await;
    assert!(code(&default).is_some(), "{default:?}");
    client
        .mcp_profile_remove(navak_ipc::McpProfileRemove {
            name: "spare".into(),
            base: None,
        })
        .await
        .unwrap();

    // A rule allowing echo1 by name does not silently cover another program.
    let other_program = client
        .mcp_server_update(save(fake_spec("echo1", &fake, &["--v2"])))
        .await;
    assert_eq!(code(&other_program), Some(ErrorCode::ConfirmationRequired));
    let mut confirmed = save(fake_spec("echo1", &fake, &["--v2"]));
    confirmed.keep_rules = true;
    client.mcp_server_update(confirmed).await.unwrap();

    // A hand edit made while the engine runs is neither lost nor overwritten.
    let path = env.mcp_toml_path();
    let hand = std::fs::read_to_string(&path).unwrap() + "\n# edited by hand\n";
    std::fs::write(&path, &hand).unwrap();
    let blocked = client
        .mcp_server_add(save(fake_spec("echo3", &fake, &[])))
        .await;
    assert_eq!(code(&blocked), Some(ErrorCode::Changed));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), hand);
    client.mcp_reload().await.unwrap();
    client
        .mcp_server_add(save(fake_spec("echo3", &fake, &[])))
        .await
        .unwrap();
    assert!(
        path.with_file_name("mcp.toml.bak").is_file(),
        "no backup of the previous file"
    );
    // A stale fingerprint is refused too.
    let mut stale = save(fake_spec("echo4", &fake, &[]));
    stale.base = Some("0".repeat(64));
    assert_eq!(
        code(&client.mcp_server_add(stale).await),
        Some(ErrorCode::Changed)
    );
    client.sleep(session.id.clone()).await.unwrap();
    wait_state(&client, &session.id, SessionState::Asleep).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_codex_session_should_get_a_new_process_for_any_change_of_its_servers() {
    let mut env = TestEnv::new("mcp-edit-codex");
    let fake = env.install_fake_mcp("edit-codex");
    let built = common::engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_codex.exe");
    let codex = env.home().join("codex-fake.exe");
    std::fs::copy(&built, &codex).unwrap();
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        codex.display().to_string(),
    ));
    navak_mcp::save_config(
        &env.mcp_toml_path(),
        &McpConfig {
            servers: vec![fake_spec("echo1", &fake, &[])],
            profiles: Vec::new(),
        },
    )
    .unwrap();
    env.allow_fake_mcp_tools();
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    let session = client.create_session(new).await.unwrap();
    let sent = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;

    let changed = client
        .mcp_server_update(save(fake_spec("echo1", &fake, &["--v2"])))
        .await
        .unwrap();

    assert_eq!(changed.sessions.len(), 1);
    assert_eq!(changed.sessions[0].apply, McpApply::NextTurn);
    let again = client
        .send(session.id.clone(), "again", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, again.id, QueueStatus::Done).await;
}

fn keyed_spec(server: &str, exe: &Path, extra_args: &[&str]) -> ServerSpec {
    let mut spec = fake_spec(server, exe, extra_args);
    if let Transport::Stdio { secret_env, .. } = &mut spec.transport {
        secret_env.push("ECHO_KEY".to_owned());
    }
    spec
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_and_rules_should_not_follow_a_name_to_another_program() {
    let mut env = TestEnv::new("mcp-edit-names");
    let fake = env.install_fake_mcp("edit-names");
    navak_mcp::save_config(
        &env.mcp_toml_path(),
        &McpConfig {
            servers: vec![keyed_spec("echo1", &fake, &[])],
            profiles: Vec::new(),
        },
    )
    .unwrap();
    let rules = env.home().join("config").join("tool-rules.toml");
    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    std::fs::write(
        &rules,
        "version = 1\n[[rule]]\nid = 'fake-mcp-tools'\naction = 'allow'\nmcp = '*/*'\n\
         [[rule]]\nid = 'echo9-by-name'\naction = 'allow'\nmcp = 'echo9/*'\n",
    )
    .unwrap();
    env.start_engine().await;
    let client = env.client().await;
    client
        .mcp_secret_set_confirmed(
            name("echo1"),
            "ECHO_KEY",
            navak_ipc::SecretValue::new("value-one"),
        )
        .await
        .unwrap();
    let secrets_of = |server: &'static str| {
        let client = &client;
        async move {
            client
                .mcp_secret_list(Some(name(server)))
                .await
                .unwrap()
                .len()
        }
    };

    // Another program under the name: the stored secret does not follow it silently.
    let silent = client
        .mcp_server_update(save(keyed_spec("echo1", &fake, &["--v2"])))
        .await;
    assert_eq!(code(&silent), Some(ErrorCode::ConfirmationRequired));
    let mut kept = save(keyed_spec("echo1", &fake, &["--v2"]));
    kept.keep_secrets = true;
    client.mcp_server_update(kept).await.unwrap();
    let mut replaced = save(keyed_spec("echo1", &fake, &["--v3"]));
    replaced.secrets = vec![navak_ipc::McpSecretInput {
        name: "ECHO_KEY".into(),
        value: navak_ipc::SecretValue::new("value-two"),
    }];
    client.mcp_server_update(replaced).await.unwrap();

    // Removed: its secrets go; added again under the name: nothing inherited.
    client
        .mcp_server_remove(McpServerRemove {
            server: name("echo1"),
            base: None,
        })
        .await
        .unwrap();
    assert_eq!(secrets_of("echo1").await, 0);
    client
        .mcp_server_add(save(keyed_spec("echo1", &fake, &[])))
        .await
        .unwrap();
    assert_eq!(secrets_of("echo1").await, 0);

    // A rule allowing a name: every new program under it asks, removed and added again too.
    let first = client
        .mcp_server_add(save(fake_spec("echo9", &fake, &[])))
        .await;
    assert_eq!(code(&first), Some(ErrorCode::ConfirmationRequired));
    let mut confirmed = save(fake_spec("echo9", &fake, &[]));
    confirmed.keep_rules = true;
    client.mcp_server_add(confirmed.clone()).await.unwrap();
    client
        .mcp_server_remove(McpServerRemove {
            server: name("echo9"),
            base: None,
        })
        .await
        .unwrap();
    let again = client
        .mcp_server_add(save(fake_spec("echo9", &fake, &[])))
        .await;
    assert_eq!(code(&again), Some(ErrorCode::ConfirmationRequired));
    client.mcp_server_add(confirmed).await.unwrap();

    // A profile only an archived session uses is not removed.
    client
        .mcp_profile_set(navak_ipc::McpProfileSet {
            profile: Profile {
                name: "spare".into(),
                servers: vec![name("echo1")],
            },
            base: None,
        })
        .await
        .unwrap();
    let mut new = env.new_session();
    new.mcp_profile = Some("spare".into());
    let archived = client.create_session(new).await.unwrap();
    client
        .archive_session(archived.id.clone(), true)
        .await
        .unwrap();
    let removal = client
        .mcp_profile_remove(navak_ipc::McpProfileRemove {
            name: "spare".into(),
            base: None,
        })
        .await;
    assert_eq!(code(&removal), Some(ErrorCode::Conflict));

    // A hand edit that gives echo9 another program is held by a reload until confirmed.
    let path = env.mcp_toml_path();
    let mut on_disk = navak_mcp::load_config(&path).unwrap();
    for spec in &mut on_disk.servers {
        if spec.name.as_str() == "echo9"
            && let Transport::Stdio { args, .. } = &mut spec.transport
        {
            args.push("--by-hand".into());
        }
    }
    navak_mcp::save_config(&path, &on_disk).unwrap();
    let held = client.mcp_reload().await.unwrap();
    let served = client.mcp_config().await.unwrap();
    let blocked = client
        .mcp_server_add(save(fake_spec("echo5", &fake, &[])))
        .await;
    assert_eq!(held.held.len(), 1, "{held:?}");
    assert_eq!(
        (held.held[0].server.as_str(), held.held[0].rules.clone()),
        ("echo9", vec!["echo9-by-name".to_owned()])
    );
    let echo9 = served
        .servers
        .iter()
        .find(|spec| spec.name.as_str() == "echo9")
        .unwrap();
    assert!(
        matches!(&echo9.transport, Transport::Stdio { args, .. } if !args.iter().any(|a| a == "--by-hand")),
        "the held program is served: {echo9:?}"
    );
    assert_eq!(code(&blocked), Some(ErrorCode::Changed));
    let confirmed = client
        .mcp_reload_confirmed(held.fingerprint.clone().unwrap())
        .await
        .unwrap();
    assert!(confirmed.held.is_empty() && confirmed.changed == [name("echo9")]);
    client
        .mcp_server_add(save(fake_spec("echo5", &fake, &[])))
        .await
        .unwrap();
}

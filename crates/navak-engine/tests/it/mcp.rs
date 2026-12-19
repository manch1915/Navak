//! End-to-end tests of the shared MCP gateway inside the engine: a real
//! engine process, the fake agent, and `navak-mcp`'s fake MCP server
//! (`examples/fake_mcp.rs`). Each test has its own home, pipe, copies of the
//! fakes and credential namespace.

// Helpers outside `#[test]` functions fail the test by panicking.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use common::{TestEnv, eventually, stderr, stdout, wait_item, wait_state};
use navak_core::mcp::{
    CallOutcome, McpConfig, Profile, ServerName, ServerSpec, ServerState, Transport,
};
use navak_core::model::{QueueStatus, SessionState};
use navak_ipc::{Client, ErrorCode, McpCalls};
use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};

fn name(text: &str) -> ServerName {
    ServerName::new(text).unwrap()
}

/// A stdio spec running the fake server `exe`, with extra environment.
fn fake_spec(server: &str, exe: &Path, secret_env: &[&str]) -> ServerSpec {
    let mut env = BTreeMap::new();
    env.insert("FAKE_MCP_LABEL".to_owned(), server.to_owned());
    ServerSpec::new(
        name(server),
        Transport::Stdio {
            command: exe.display().to_string(),
            args: vec!["--fake".to_owned()],
            cwd: None,
            env,
            secret_env: secret_env.iter().map(|s| (*s).to_owned()).collect(),
        },
    )
}

fn write_config(env: &TestEnv, servers: Vec<ServerSpec>, profiles: Vec<Profile>) {
    navak_mcp::save_config(&env.mcp_toml_path(), &McpConfig { servers, profiles }).unwrap();
    env.allow_fake_mcp_tools();
}

/// The `--mcp-config` files the fake agents of this test were given, parsed.
fn client_configs(env: &TestEnv) -> Vec<Value> {
    env.fake_log()
        .iter()
        .filter_map(|line| line.strip_prefix("mcp-config "))
        .map(|text| serde_json::from_str(text).unwrap())
        .collect()
}

/// The arguments of every start of the fake agent.
fn start_args(env: &TestEnv) -> Vec<Vec<String>> {
    env.fake_log()
        .iter()
        .filter_map(|line| line.strip_prefix("start "))
        .map(|text| serde_json::from_str(text).unwrap())
        .collect()
}

/// An MCP client connected the way the session's configuration says.
async fn connect(entry: &Value) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let bearer = entry["headers"]["Authorization"].as_str().unwrap();
    try_connect(entry["url"].as_str().unwrap(), bearer, None)
        .await
        .unwrap()
}

/// An MCP client at `url` with this `Authorization` value, optionally claiming to be the Navak
/// session `claimed` through `X-Navak-Session`.
async fn try_connect(
    url: &str,
    bearer: &str,
    claimed: Option<&str>,
) -> Result<rmcp::service::RunningService<rmcp::RoleClient, ()>, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut config = StreamableHttpClientTransportConfig::with_uri(url.to_owned());
    config.auth_header = Some(bearer.trim_start_matches("Bearer ").to_owned());
    if let Some(claimed) = claimed {
        config.custom_headers.insert(
            http::HeaderName::from_static("x-navak-session"),
            http::HeaderValue::from_str(claimed).unwrap(),
        );
    }
    ().serve(StreamableHttpClientTransport::from_config(config))
        .await
        .map_err(|err| err.to_string())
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

async fn server_state(client: &Client, server: &str) -> navak_core::mcp::ServerStatus {
    client
        .mcp_status()
        .await
        .unwrap()
        .servers
        .into_iter()
        .find(|s| s.name.as_str() == server)
        .unwrap()
}

async fn wait_server_state(client: &Client, server: &str, state: ServerState) {
    eventually(&format!("{server} to be {state:?}"), || async {
        (server_state(client, server).await.state == state).then_some(())
    })
    .await;
}

fn client_files(env: &TestEnv) -> Vec<PathBuf> {
    env.runtime_files()
        .into_iter()
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("mcp-"))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_should_reach_only_its_profile_through_the_gateway() {
    let mut env = TestEnv::new("mcp-e2e");
    let fake = env.install_fake_mcp("e2e");
    write_config(
        &env,
        vec![
            fake_spec("echo1", &fake, &[]),
            fake_spec("echo2", &fake, &[]),
        ],
        vec![Profile {
            name: "one".to_owned(),
            servers: vec![name("echo1")],
        }],
    );
    let engine = env.start_engine().await;
    let client = env.client().await;

    // Configured, listed, and nothing running.
    let status = client.mcp_status().await.unwrap();
    let listed: Vec<(String, ServerState, Option<u32>)> = status
        .servers
        .iter()
        .map(|s| (s.name.to_string(), s.state, s.pid))
        .collect();
    assert_eq!(
        (listed, env.pids_of_exe(&fake).len()),
        (
            vec![
                ("echo1".to_owned(), ServerState::Stopped, None),
                ("echo2".to_owned(), ServerState::Stopped, None)
            ],
            0
        )
    );

    // A session of profile "one" gets a file with only echo1, under its own id.
    let mut new = env.new_session();
    new.mcp_profile = Some("one".to_owned());
    let session = client.create_session(new).await.unwrap();
    let sent = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let args = start_args(&env).remove(0);
    let configs = client_configs(&env);
    let entry = configs[0]["mcpServers"]["echo1"].clone();
    let address = status.address.clone().unwrap();
    assert!(
        args.iter().any(|a| a == "--strict-mcp-config")
            && !args.iter().any(|a| a.contains("Bearer")),
        "{args:?}"
    );
    assert_eq!(
        (
            configs.len(),
            configs[0]["mcpServers"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            entry["url"].as_str().unwrap().to_owned(),
            client_files(&env).len(),
        ),
        (
            1,
            vec!["echo1".to_owned()],
            format!("{address}/echo1/mcp"),
            1
        )
    );

    // The session's credential opens its profile only, and carries its identity: a server
    // outside the profile refuses it, and a forged `X-Navak-Session` changes nothing.
    let bearer = entry["headers"]["Authorization"]
        .as_str()
        .unwrap()
        .to_owned();
    let outside = try_connect(&format!("{address}/echo2/mcp"), &bearer, None).await;
    assert!(
        outside.is_err(),
        "echo2 is outside the session's profile but accepted its credential"
    );
    let forged = try_connect(
        entry["url"].as_str().unwrap(),
        &bearer,
        Some("someone-else"),
    )
    .await
    .unwrap();
    let _ = call_text(&forged, "echo", json!({"text": "forged"})).await;
    let forged_calls = client
        .mcp_calls(McpCalls {
            server: Some(name("echo1")),
            ..McpCalls::default()
        })
        .await
        .unwrap();
    assert!(
        forged_calls
            .iter()
            .all(|c| c.client.as_deref() == Some(session.id.as_str())),
        "{forged_calls:?}"
    );
    drop(forged);

    // A call through that configuration starts the server, and is logged.
    let mcp = connect(&entry).await;
    let tools: Vec<String> = mcp
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    let echoed = call_text(&mcp, "echo", json!({"text": "ping"})).await;
    assert!(tools.iter().any(|t| t == "echo"), "{tools:?}");
    let running = server_state(&client, "echo1").await;
    let calls = client
        .mcp_calls(McpCalls {
            server: Some(name("echo1")),
            ..McpCalls::default()
        })
        .await
        .unwrap();
    assert!(echoed.contains("ping"), "{echoed}");
    assert!(
        running.state == ServerState::Running && running.pid.is_some(),
        "{running:?}"
    );
    assert!(
        calls.iter().any(|c| c.name.as_deref() == Some("echo")
            && c.client.as_deref() == Some(session.id.as_str())
            && c.outcome == CallOutcome::Ok),
        "{calls:?}"
    );

    // Restart and stop over the pipe.
    client.mcp_restart(name("echo1")).await.unwrap();
    let restarted = server_state(&client, "echo1").await;
    client.mcp_stop(name("echo1")).await.unwrap();
    wait_server_state(&client, "echo1", ServerState::Stopped).await;
    let left_after_stop = env.pids_of_exe(&fake);
    assert!(
        restarted.restarts >= 1 && restarted.pid != running.pid,
        "{restarted:?}"
    );
    assert_eq!(left_after_stop, Vec::<u32>::new());

    // The console shows the same.
    let console = env.navak(&["mcp", "status"]);
    let logs = env.navak(&["mcp", "logs", "--server", "echo1", "-n", "5"]);
    assert!(
        console.status.success() && stdout(&console).contains("echo1"),
        "{} {}",
        stdout(&console),
        stderr(&console)
    );
    assert!(
        logs.status.success() && stdout(&logs).contains("echo"),
        "{} {}",
        stdout(&logs),
        stderr(&logs)
    );

    // Reload picks up an edited mcp.toml without a restart.
    write_config(
        &env,
        vec![
            fake_spec("echo1", &fake, &[]),
            fake_spec("echo2", &fake, &[]),
            fake_spec("echo3", &fake, &[]),
        ],
        vec![Profile {
            name: "one".to_owned(),
            servers: vec![name("echo1")],
        }],
    );
    let reload = client.mcp_reload().await.unwrap();
    assert_eq!(
        (reload.added, reload.unchanged.len()),
        (vec![name("echo3")], 2)
    );

    // A server left running for the kill below.
    let _ = call_text(&mcp, "echo", json!({"text": "again"})).await;
    let before_kill = env.pids_of_exe(&fake);

    // Sleep deletes the client file and revokes its credential; the address stays the same
    // for the next wake.
    client.sleep(session.id.clone()).await.unwrap();
    wait_state(&client, &session.id, SessionState::Asleep).await;
    assert_eq!(client_files(&env), Vec::<PathBuf>::new());
    let revoked = try_connect(entry["url"].as_str().unwrap(), &bearer, None).await;
    assert!(revoked.is_err(), "the credential outlived its process");

    // The token reaches the session through the file only, never the log.
    let token = entry["headers"]["Authorization"]
        .as_str()
        .unwrap()
        .trim_start_matches("Bearer ")
        .to_owned();
    let log = std::fs::read_dir(env.home().join("data").join("logs"))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap_or_default())
        .collect::<String>();
    assert!(token.len() >= 32 && !log.contains(&token));

    // A running server dies with a killed engine.
    drop(mcp);
    drop(client);
    env.kill_engine(engine);
    let left = eventually("the MCP server to die with the engine", || async {
        let left = env.pids_of_exe(&fake);
        left.is_empty().then_some(left)
    })
    .await;
    assert!(!before_kill.is_empty());
    assert_eq!(left, Vec::<u32>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_should_get_the_default_profile_and_an_unknown_one_should_be_refused() {
    let mut env = TestEnv::new("mcp-profiles");
    let fake = env.install_fake_mcp("profiles");
    write_config(&env, vec![fake_spec("echo1", &fake, &[])], Vec::new());
    env.start_engine().await;
    let client = env.client().await;

    let plain = client.create_session(env.new_session()).await.unwrap();
    let mut ghost = env.new_session();
    ghost.mcp_profile = Some("ghost".to_owned());
    let refused = client.create_session(ghost).await;
    let profiles = client.mcp_profiles().await.unwrap();

    assert_eq!(plain.mcp_profile.as_deref(), Some("all"));
    assert!(
        matches!(&refused, Err(navak_ipc::ClientError::Rpc(err)) if err.code == ErrorCode::BadRequest),
        "{refused:?}"
    );
    assert_eq!(
        (
            profiles.default_profile.as_str(),
            profiles.profiles[0].servers.clone()
        ),
        ("all", vec![name("echo1")])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_set_from_the_console_should_reach_the_server_and_never_be_printed() {
    let mut env = TestEnv::new("mcp-secret");
    let fake = env.install_fake_mcp("secret");
    write_config(
        &env,
        vec![fake_spec("vault", &fake, &["FAKE_TOKEN"])],
        Vec::new(),
    );
    env.start_engine().await;
    let client = env.client().await;
    let value = "s3cret-value-for-test";

    // The server comes from a hand-written file, so the engine approved its program on its own:
    // the first secret for it has to be confirmed.
    let set = env.navak_with_stdin(
        &["mcp", "secret", "set", "vault", "FAKE_TOKEN", "--confirm"],
        value,
    );
    let listed = env.navak(&["mcp", "secret", "ls"]);
    let session = client.create_session(env.new_session()).await.unwrap();
    let sent = client.send(session.id.clone(), "hi", false).await.unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let entry = client_configs(&env)[0]["mcpServers"]["vault"].clone();
    let mcp = connect(&entry).await;
    let seen = call_text(&mcp, "env", json!({"name": "FAKE_TOKEN"})).await;
    let removed = env.navak(&["mcp", "secret", "rm", "vault", "FAKE_TOKEN"]);
    let after = env.navak(&["mcp", "secret", "ls", "--json"]);

    assert!(set.status.success(), "{}", stderr(&set));
    assert!(
        stdout(&listed).contains("FAKE_TOKEN") && !stdout(&listed).contains(value),
        "{}",
        stdout(&listed)
    );
    assert!(seen.contains(value), "{seen}");
    assert!(removed.status.success(), "{}", stderr(&removed));
    assert_eq!(stdout(&after).trim(), "[]");
    let log = std::fs::read_dir(env.home().join("data").join("logs"))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap_or_default())
        .collect::<String>();
    assert!(!log.contains(value), "the engine log holds the secret");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_dry_run_should_print_names_and_write_nothing() {
    let mut env = TestEnv::new("mcp-import");
    let claude_json = env.home().join("claude.json");
    // Every value is fake.
    std::fs::write(
        &claude_json,
        r#"{"mcpServers":{
            "docs":{"type":"http","url":"https://docs.example.test/mcp","headers":{"X-Api-Key":"fake-key-value"}},
            "fs":{"command":"fs-mcp","env":{"FS_TOKEN":"fake-fs-value"}}
        }}"#,
    )
    .unwrap();
    env.start_engine().await;

    let output = env.navak(&[
        "mcp",
        "import",
        "--dry-run",
        "--claude-json",
        &claude_json.display().to_string(),
    ]);
    let text = stdout(&output);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        text.contains("found 2 servers: docs, fs")
            && text.contains("docs/X-Api-Key")
            && text.contains("fs/FS_TOKEN")
            && text.contains("dry run"),
        "{text}"
    );
    assert!(
        !text.contains("fake-key-value") && !text.contains("fake-fs-value"),
        "{text}"
    );
    assert!(!env.mcp_toml_path().exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sleep_should_release_the_exclusive_lease_of_the_session() {
    let mut env = TestEnv::new("mcp-lease");
    let fake = env.install_fake_mcp("lease");
    let mut spec = fake_spec("excl", &fake, &[]);
    spec.policy = navak_core::mcp::Policy::Exclusive;
    write_config(&env, vec![spec], Vec::new());
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let sent = client.send(session.id.clone(), "hi", false).await.unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let entry = client_configs(&env)[0]["mcpServers"]["excl"].clone();
    let mcp = connect(&entry).await;
    let _ = call_text(&mcp, "echo", json!({"text": "mine"})).await;
    let held = server_state(&client, "excl").await.lease_holder;

    client.sleep(session.id.clone()).await.unwrap();
    wait_state(&client, &session.id, SessionState::Asleep).await;
    let after = server_state(&client, "excl").await.lease_holder;

    assert_eq!((held.as_deref(), after), (Some(session.id.as_str()), None));
}

/// What the resource and MCP panels read: per-server counters and memory,
/// one snapshot that adds up, and a kill that takes the session's tree away.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_and_snapshot_should_count_the_servers_and_kill_should_end_the_session_tree() {
    let mut env = TestEnv::new("mcp-panels");
    let fake = env.install_fake_mcp("panels");
    write_config(&env, vec![fake_spec("echo1", &fake, &[])], Vec::new());
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let sent = client.send(session.id.clone(), "hi", false).await.unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let entry = client_configs(&env)[0]["mcpServers"]["echo1"].clone();
    let mcp = connect(&entry).await;
    let _ = call_text(&mcp, "echo", json!({"text": "one"})).await;
    let _ = call_text(&mcp, "echo", json!({"text": "two"})).await;
    // An unknown tool is refused by the server: a failed call.
    let refused = mcp
        .call_tool(CallToolRequestParams::new("no-such-tool".to_owned()))
        .await;
    assert!(refused.is_err(), "{refused:?}");

    let server = server_state(&client, "echo1").await;
    let snapshot = client.resources().await.unwrap();
    let server_pid = server.pid.unwrap();
    let in_snapshot = snapshot
        .mcp
        .iter()
        .find(|tree| tree.server.as_str() == "echo1")
        .unwrap();
    let counted = 1
        + snapshot
            .sessions
            .iter()
            .map(|s| s.processes.len())
            .sum::<usize>()
        + snapshot
            .mcp
            .iter()
            .map(|m| m.processes.len())
            .sum::<usize>();
    let total = snapshot.total.unwrap();
    let session_pids: Vec<u32> = snapshot
        .sessions
        .iter()
        .flat_map(|s| s.processes.iter().map(|p| p.pid))
        .collect();

    assert_eq!(
        (
            server.calls,
            server.errors,
            server.last_error_at.is_some(),
            server
                .memory
                .map(|m| m.processes >= 1 && m.working_set_bytes > 0),
        ),
        (Some(3), Some(1), true, Some(true)),
        "{server:?}"
    );
    assert_eq!(
        (
            in_snapshot.processes[0].pid,
            usize::try_from(total.processes).unwrap(),
            snapshot.taken_at.is_some(),
            snapshot.took_us.is_some(),
            usize::try_from(snapshot.system_processes.unwrap()).unwrap() >= counted,
            snapshot.engine.cpu_time_ms.is_some(),
            snapshot.engine.private_working_set_bytes.is_some(),
            session_pids.is_empty(),
        ),
        (server_pid, counted, true, true, true, true, true, false)
    );

    let killed = client.kill(session.id.clone()).await.unwrap();
    let again = client.kill(session.id.clone()).await.unwrap();
    wait_state(&client, &session.id, SessionState::Asleep).await;
    let after = client.resources().await.unwrap();
    let stored = client.session(session.id.clone()).await.unwrap();
    eventually("the session's processes to be gone", || async {
        env.fake_pids()
            .iter()
            .all(|pid| !session_pids.contains(pid))
            .then_some(())
    })
    .await;

    assert_eq!(
        (
            killed,
            again,
            after.sessions.len(),
            stored.last_error.is_some(),
            after.mcp.len(),
        ),
        (
            navak_core::model::KillOutcome::Killed,
            navak_core::model::KillOutcome::NotRunning,
            0,
            true,
            1
        )
    );
}

/// Not a check but a measurement, run by hand with `--ignored --nocapture`
/// (`NAVAK_MEASURE_ENGINE` may name a release build): what one resource
/// snapshot costs with live session and server trees, and with about 600
/// processes on the machine, and the engine's memory and processor time at
/// rest after 1000 calls through the gateway.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement, run by hand"]
async fn measure_snapshot_cost_and_engine_rest_after_1000_calls() {
    use std::os::windows::process::CommandExt as _;
    use std::time::{Duration, Instant};

    let mut env = TestEnv::new("measure");
    let fake = env.install_fake_mcp("measure");
    write_config(
        &env,
        vec![
            fake_spec("echo1", &fake, &[]),
            fake_spec("echo2", &fake, &[]),
        ],
        Vec::new(),
    );
    env.start_engine().await;
    let client = env.client().await;
    let mut sessions = Vec::new();
    for _ in 0..3 {
        let session = client.create_session(env.new_session()).await.unwrap();
        let sent = client.send(session.id.clone(), "hi", false).await.unwrap();
        wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
        sessions.push(session);
    }
    let configs = client_configs(&env);
    let one = connect(&configs[0]["mcpServers"]["echo1"]).await;
    let two = connect(&configs[0]["mcpServers"]["echo2"]).await;

    let started = Instant::now();
    for n in 0..1000 {
        let server = if n % 2 == 0 { &one } else { &two };
        let _ = call_text(server, "echo", json!({"text": "x"})).await;
    }
    let calls_took = started.elapsed();

    async fn costs(client: &Client, rounds: usize) -> (Vec<u64>, u32, Vec<u128>) {
        let mut took = Vec::new();
        let mut wall = Vec::new();
        let mut listed = 0;
        for _ in 0..rounds {
            let at = Instant::now();
            let snapshot = client.resources().await.unwrap();
            wall.push(at.elapsed().as_micros());
            took.push(snapshot.took_us.unwrap());
            listed = snapshot.system_processes.unwrap();
        }
        took.sort_unstable();
        wall.sort_unstable();
        (took, listed, wall)
    }
    let (live, listed, live_wall) = costs(&client, 50).await;
    let first = client.resources().await.unwrap();
    let trees: Vec<usize> = first
        .sessions
        .iter()
        .map(|s| s.processes.len())
        .chain(first.mcp.iter().map(|m| m.processes.len()))
        .collect();
    let status_at = Instant::now();
    let status = client.mcp_status().await.unwrap();
    let status_us = status_at.elapsed().as_micros();

    // Rest: nothing asked for 20 s, then the engine's processor time over the next 30 s.
    tokio::time::sleep(Duration::from_secs(20)).await;
    let rest_start = client.resources().await.unwrap().engine;
    tokio::time::sleep(Duration::from_secs(30)).await;
    let rest_end = client.resources().await.unwrap().engine;

    // About 600 processes: idle `ping`s without a console, killed afterwards.
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let extra = 600_u32.saturating_sub(listed);
    let mut pings = Vec::new();
    for _ in 0..extra {
        pings.push(
            navak_win::spawn::command("ping")
                .args(["-n", "300", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(navak_win::spawn::no_window_flags(DETACHED_PROCESS))
                .spawn()
                .unwrap(),
        );
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (many, many_listed, many_wall) = costs(&client, 30).await;
    for ping in &mut pings {
        let _ = ping.kill();
        let _ = ping.wait();
    }

    let pick = |v: &[u64], q: usize| v[(v.len() - 1) * q / 100];
    let pickw = |v: &[u128], q: usize| v[(v.len() - 1) * q / 100];
    println!("calls: 1000 in {calls_took:?}");
    println!(
        "servers: {:?}",
        status
            .servers
            .iter()
            .map(|s| (
                s.name.to_string(),
                s.calls,
                s.errors,
                s.memory.map(|m| m.working_set_bytes)
            ))
            .collect::<Vec<_>>()
    );
    println!("mcp.status round trip: {status_us} us");
    println!(
        "snapshot, {listed} processes, trees {trees:?}: took_us median {} p95 {} max {}; round trip median {} us",
        pick(&live, 50),
        pick(&live, 95),
        pick(&live, 100),
        pickw(&live_wall, 50)
    );
    println!(
        "snapshot, {many_listed} processes: took_us median {} p95 {} max {}; round trip median {} us",
        pick(&many, 50),
        pick(&many, 95),
        pick(&many, 100),
        pickw(&many_wall, 50)
    );
    println!(
        "engine at rest: working set {} KiB, private working set {:?} KiB, private {} KiB; cpu {:?} -> {:?} ms over 30 s",
        rest_end.working_set_bytes / 1024,
        rest_end.private_working_set_bytes.map(|b| b / 1024),
        rest_end.private_bytes / 1024,
        rest_start.cpu_time_ms,
        rest_end.cpu_time_ms,
    );
    drop(sessions);
}

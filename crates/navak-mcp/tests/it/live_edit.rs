//! Edits applied while agent sessions are connected: their server sets follow their profile,
//! they hear about it, and calls in flight on an edited server neither hang nor run twice.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use common::*;
use navak_core::mcp::{ALL_PROFILE, Profile};

fn profile(name: &str, servers: &[&str]) -> Profile {
    Profile {
        name: name.into(),
        servers: servers.iter().map(|s| common::name(s)).collect(),
    }
}

/// A client using a session credential, as an agent started with that configuration does.
async fn connect_bearer(
    gateway: &Gateway,
    server: &str,
    bearer: &str,
) -> (Client, mpsc::UnboundedReceiver<String>) {
    install_tls_provider();
    let mut config = StreamableHttpClientTransportConfig::with_uri(gateway.url(&name(server)));
    config.auth_header = Some(bearer.to_owned());
    let (notes, rx) = mpsc::unbounded_channel();
    let client = TestClient {
        info: ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("test", "1"),
        ),
        notes,
    };
    let service = client
        .serve(StreamableHttpClientTransport::from_config(config))
        .await
        .unwrap();
    (service, rx)
}

async fn tool_names(client: &Client) -> Vec<String> {
    client
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect()
}

async fn next_note(rx: &mut mpsc::UnboundedReceiver<String>) -> String {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("no notification within 10 s")
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_session_should_follow_edits_of_its_profile_and_a_profile_switch() {
    let dir = tempfile::tempdir().unwrap();
    let a = fake_spec(dir.path(), "a", &[]);
    let b = fake_spec(dir.path(), "b", &[]);
    let mut config = McpConfig {
        servers: vec![a.clone(), b.clone()],
        profiles: vec![profile("p", &["a", "b"]), profile("only-a", &["a"])],
    };
    let gateway = Gateway::start(config.clone(), test_options(dir.path()))
        .await
        .unwrap();
    let issued = gateway.client_config("p", "s1").unwrap();
    let token = issued.expose_token().to_owned();
    let (to_b, mut b_notes) = connect_bearer(&gateway, "b", &token).await;
    assert_eq!(
        call(&to_b, "echo", json!({"text": "before"})).await,
        "before"
    );

    // The profile loses b: the session hears it, lists nothing there and is refused.
    config.profiles[0] = profile("p", &["a"]);
    let report = gateway.reload(config.clone()).await.unwrap();
    let note = next_note(&mut b_notes).await;
    let listed = tool_names(&to_b).await;
    let refused = call_result(&to_b, "echo", json!({"text": "after"})).await;
    let starts_after_refusal = starts(dir.path(), "b");

    assert_eq!(note, "tools_changed");
    assert_eq!(listed, Vec::<String>::new());
    assert_eq!(refused["isError"], true, "{refused}");
    assert!(
        text_of(&refused).contains("no longer in this session's MCP profile"),
        "{refused}"
    );
    assert_eq!(
        starts_after_refusal, 1,
        "the refused call reached the server"
    );
    assert_eq!(report.clients.len(), 1);
    assert_eq!(
        (
            report.clients[0].client.as_str(),
            report.clients[0].removed.clone(),
            report.clients[0].needs_restart.clone()
        ),
        ("s1", vec![name("b")], Vec::new())
    );

    // Switched to `all`: b comes back for the same connection.
    let switched = gateway.set_client_profile("s1", ALL_PROFILE).await.unwrap();
    let back = next_note(&mut b_notes).await;
    let relisted = tool_names(&to_b).await;
    assert_eq!(back, "tools_changed");
    assert!(relisted.iter().any(|tool| tool == "echo"), "{relisted:?}");
    assert_eq!(call(&to_b, "echo", json!({"text": "again"})).await, "again");
    assert_eq!(
        (switched[0].added.clone(), switched[0].profile.as_str()),
        (vec![name("b")], ALL_PROFILE)
    );

    // A server the process was never told about is open to it, and needs a new start.
    config.servers.push(fake_spec(dir.path(), "c", &[]));
    let added = gateway.reload(config.clone()).await.unwrap();
    assert_eq!(added.added, [name("c")]);
    assert_eq!(
        (
            added.clients[0].added.clone(),
            added.clients[0].needs_restart.clone()
        ),
        (vec![name("c")], vec![name("c")])
    );
    // An unknown profile changes nothing.
    assert!(gateway.set_client_profile("s1", "nope").await.is_err());
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_a_server_should_tell_its_sessions_end_its_process_and_refuse_calls() {
    let dir = tempfile::tempdir().unwrap();
    let gone = fake_spec(dir.path(), "gone", &[]);
    let keep = fake_spec(dir.path(), "keep", &[]);
    let gateway = Gateway::start(
        McpConfig {
            servers: vec![gone, keep.clone()],
            profiles: Vec::new(),
        },
        test_options(dir.path()),
    )
    .await
    .unwrap();
    let issued = gateway.client_config(ALL_PROFILE, "s1").unwrap();
    let (client, mut notes) = connect_bearer(&gateway, "gone", issued.expose_token()).await;
    assert_eq!(call(&client, "echo", json!({"text": "x"})).await, "x");
    let pid = status(&gateway, "gone").pid.unwrap();

    let report = gateway
        .reload(McpConfig {
            servers: vec![keep],
            profiles: Vec::new(),
        })
        .await
        .unwrap();
    let note = next_note(&mut notes).await;
    let listed = tool_names(&client).await;
    let refused = call_result(&client, "echo", json!({"text": "y"})).await;

    assert_eq!(report.removed, [name("gone")]);
    assert_eq!(report.clients[0].removed, [name("gone")]);
    assert_eq!(note, "tools_changed");
    assert_eq!(listed, Vec::<String>::new());
    assert!(text_of(&refused).contains("was removed"), "{refused}");
    wait_for(
        "the removed server's process to end",
        Duration::from_secs(5),
        || !alive(pid),
    )
    .await;
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edited_server_should_finish_a_running_call_once_and_answer_with_its_new_program() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let log_text = log.display().to_string();
    let spec = fake_spec(dir.path(), "edit", &[("FAKE_MCP_LOG", &log_text)]);
    let gateway = Arc::new(
        Gateway::start(
            McpConfig {
                servers: vec![spec.clone()],
                profiles: Vec::new(),
            },
            test_options(dir.path()),
        )
        .await
        .unwrap(),
    );
    let (client, _) = connect(&gateway, "edit").await;
    let old_pid = status(&gateway, "edit").pid;
    let client = Arc::new(client);
    let running = {
        let client = client.clone();
        tokio::spawn(async move { call(&client, "sleep", json!({"ms": 700, "tag": "one"})).await })
    };
    wait_for("the call to run", Duration::from_secs(5), || {
        log_lines(&log).iter().any(|line| line == "start one")
    })
    .await;

    let mut edited = spec.clone();
    if let Transport::Stdio { args, .. } = &mut edited.transport {
        args.push("--v2".into());
    }
    let report = gateway
        .reload(McpConfig {
            servers: vec![edited],
            profiles: Vec::new(),
        })
        .await
        .unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .expect("the running call hung")
        .unwrap();
    let argv = call(&client, "args", json!({})).await;

    assert_eq!(report.changed, [name("edit")]);
    assert!(answer.contains("700"), "{answer}");
    assert_eq!(
        log_lines(&log),
        ["start one", "end one"],
        "the call ran other than once"
    );
    assert!(argv.contains("--v2"), "{argv}");
    assert!(
        !alive(old_pid.unwrap()),
        "the old process outlived the edit"
    );
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_longer_than_the_drain_should_fail_clearly_and_not_be_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let log_text = log.display().to_string();
    let spec = fake_spec(dir.path(), "slow", &[("FAKE_MCP_LOG", &log_text)]);
    let mut options = test_options(dir.path());
    options.supervision.reload_drain = Duration::from_millis(300);
    let gateway = Gateway::start(
        McpConfig {
            servers: vec![spec.clone()],
            profiles: Vec::new(),
        },
        options,
    )
    .await
    .unwrap();
    let (client, _) = connect(&gateway, "slow").await;
    let client = Arc::new(client);
    let running = {
        let client = client.clone();
        tokio::spawn(async move {
            call_result(&client, "sleep", json!({"ms": 30_000, "tag": "long"})).await
        })
    };
    wait_for("the call to run", Duration::from_secs(5), || {
        log_lines(&log).iter().any(|line| line == "start long")
    })
    .await;
    let mut edited = spec.clone();
    if let Transport::Stdio { args, .. } = &mut edited.transport {
        args.push("--v2".into());
    }

    let reload = tokio::time::timeout(
        Duration::from_secs(10),
        gateway.reload(McpConfig {
            servers: vec![edited],
            profiles: Vec::new(),
        }),
    )
    .await
    .expect("the reload hung on a running call");
    let failed = tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .expect("the running call hung")
        .unwrap();

    reload.unwrap();
    assert_eq!(failed["isError"], true, "{failed}");
    assert!(
        text_of(&failed).contains("was changed while this call ran")
            && text_of(&failed).contains("not repeated"),
        "{failed}"
    );
    assert_eq!(log_lines(&log), ["start long"], "the call ran again");
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_a_profile_loses_should_be_refused_while_a_changed_server_still_drains() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("busy.log");
    let log_text = log.display().to_string();
    let dropped = fake_spec(dir.path(), "dropped", &[]);
    let busy = fake_spec(dir.path(), "busy", &[("FAKE_MCP_LOG", &log_text)]);
    let config = McpConfig {
        servers: vec![dropped.clone(), busy.clone()],
        profiles: vec![profile("p", &["dropped", "busy"])],
    };
    let mut options = test_options(dir.path());
    options.supervision.reload_drain = Duration::from_secs(10);
    let gateway = Arc::new(Gateway::start(config, options).await.unwrap());
    let token = gateway
        .client_config("p", "s1")
        .unwrap()
        .expose_token()
        .to_owned();
    let (to_dropped, _) = connect_bearer(&gateway, "dropped", &token).await;
    let (to_busy, _) = connect_bearer(&gateway, "busy", &token).await;
    assert_eq!(call(&to_dropped, "echo", json!({"text": "a"})).await, "a");
    let to_busy = Arc::new(to_busy);
    let running = {
        let to_busy = to_busy.clone();
        tokio::spawn(
            async move { call(&to_busy, "sleep", json!({"ms": 1500, "tag": "busy"})).await },
        )
    };
    wait_for("the busy call to run", Duration::from_secs(5), || {
        log_lines(&log).iter().any(|line| line == "start busy")
    })
    .await;

    let mut changed = busy.clone();
    if let Transport::Stdio { args, .. } = &mut changed.transport {
        args.push("--v2".into());
    }
    let reload = {
        let gateway = gateway.clone();
        tokio::spawn(async move {
            gateway
                .reload(McpConfig {
                    servers: vec![dropped, changed],
                    profiles: vec![profile("p", &["busy"])],
                })
                .await
        })
    };
    // Called while the busy server drains: refused before the reload is over.
    let mut refused_during_drain = false;
    for _ in 0..100 {
        let answer = call_result(&to_dropped, "echo", json!({"text": "b"})).await;
        if answer["isError"] == true {
            refused_during_drain = !reload.is_finished();
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    reload.await.unwrap().unwrap();
    running.await.unwrap();

    assert!(
        refused_during_drain,
        "the dropped server stayed callable while the changed one drained"
    );
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_credential_issued_after_a_switch_should_follow_the_switch_not_the_stale_profile() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::start(
        McpConfig {
            servers: vec![
                fake_spec(dir.path(), "a", &[]),
                fake_spec(dir.path(), "b", &[]),
            ],
            profiles: vec![profile("small", &["a"])],
        },
        test_options(dir.path()),
    )
    .await
    .unwrap();

    // The switch runs before the spawn that read the session's old profile asks.
    gateway.set_client_profile("s1", "small").await.unwrap();
    let late = gateway.client_config(ALL_PROFILE, "s1").unwrap();
    let other = gateway.client_config(ALL_PROFILE, "s2").unwrap();
    gateway.forget_client("s1");
    let forgotten = gateway.client_config(ALL_PROFILE, "s1").unwrap();

    assert_eq!(late.server_names(), ["a"]);
    assert_eq!(other.server_names(), ["a", "b"]);
    assert_eq!(forgotten.server_names(), ["a", "b"]);
    gateway.shutdown(Duration::from_secs(5)).await;
}

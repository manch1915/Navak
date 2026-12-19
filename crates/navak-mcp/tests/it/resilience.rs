//! How the gateway copes with servers that misbehave: failing or slow listings, busy and hung
//! servers, servers that keep exiting, changed specs, and clients on the stateless protocol.

// Helpers outside `#[test]` functions panic on purpose: any failure is a test failure.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use common::*;
use rmcp::model::{ServerNotification, SubscriptionFilter};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_whose_script_changed_since_it_was_applied_should_not_start_again() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("server.js");
    std::fs::write(&script, "what the owner approved").unwrap();
    let mut spec = fake_spec(dir.path(), "scripted", &[]);
    if let Transport::Stdio { args, .. } = &mut spec.transport {
        args.push(script.display().to_string());
    }
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let server = name("scripted");
    gateway.restart_server(&server).await.unwrap();
    let first = starts(dir.path(), "scripted");

    std::fs::write(&script, "what the agent wrote").unwrap();
    let again = gateway.restart_server(&server).await;

    assert!(
        matches!(again, Err(navak_mcp::Error::ProgramChanged(_))),
        "{again:?}"
    );
    assert_eq!(
        starts(dir.path(), "scripted"),
        first,
        "the edited script ran"
    );
    // A reload (after the owner looked) takes the files as they are now.
    gateway.reload(gateway.config()).await.unwrap();
    gateway.restart_server(&server).await.unwrap();
    assert_eq!(starts(dir.path(), "scripted"), first + 1);
    gateway.shutdown(Duration::from_secs(5)).await;
}

/// A fake server whose `tools/list` is steered by the file it returns.
fn controlled_spec(dir: &Path, server: &str, env: &[(&str, &str)]) -> (ServerSpec, PathBuf) {
    let control = dir.join(format!("{server}.control"));
    list_control(&control, "ok");
    let control_text = control.display().to_string();
    let mut env = env.to_vec();
    env.push(("FAKE_MCP_LIST_CONTROL", &control_text));
    (fake_spec(dir, server, &env), control)
}

async fn next_tools_changed(notes: &mut mpsc::UnboundedReceiver<String>) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match notes.recv().await {
                Some(note) if note == "tools_changed" => return,
                Some(_) => {}
                None => panic!("client closed"),
            }
        }
    })
    .await
    .expect("no tools/list_changed reached the client");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_first_listing_should_cache_nothing_and_the_next_contact_should_retry() {
    let dir = tempfile::tempdir().unwrap();
    let (spec, control) = controlled_spec(dir.path(), "flaky", &[]);
    list_control(&control, "fail");
    let gateway = start_gateway(dir.path(), vec![spec]).await;

    let first = try_connect(&gateway, "flaky").await.err();
    let after_failure = status(&gateway, "flaky");
    list_control(&control, "ok");
    let (client, _) = connect(&gateway, "flaky").await;
    let tools = client.list_all_tools().await.unwrap();

    assert!(first.is_some(), "a failed listing must fail the handshake");
    assert!(
        !after_failure.catalog_cached,
        "a failed listing was cached: {after_failure:?}"
    );
    assert_eq!(tools.len(), 5);
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_refresh_should_keep_the_previous_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let (spec, control) = controlled_spec(dir.path(), "refresh", &[]);
    warm_catalog(dir.path(), spec.clone()).await;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (client, _) = connect(&gateway, "refresh").await;
    list_control(&control, "fail");

    // The start compares the cached catalog with the server in the background.
    assert_eq!(call(&client, "echo", json!({"text": "x"})).await, "x");
    tokio::time::sleep(Duration::from_millis(1500)).await;

    assert_eq!(status(&gateway, "refresh").tool_count, Some(5));
    assert_eq!(client.list_all_tools().await.unwrap().len(), 5);
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_should_be_retried_on_a_running_server_and_failures_should_not_keep_it_alive() {
    let dir = tempfile::tempdir().unwrap();
    let (mut spec, control) = controlled_spec(dir.path(), "slowlist", &[]);
    spec.idle_stop_seconds = 2;
    list_control(&control, "slow");
    let mut options = test_options(dir.path());
    options.supervision.discovery_timeout = Duration::from_millis(500);
    let gateway = start_gateway_options(vec![spec], options).await;

    let mut failed = 0;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            assert!(try_connect(&gateway, "slowlist").await.is_err());
            failed += 1;
            if failed >= 3 && starts(dir.path(), "slowlist") >= 2 {
                break;
            }
            // Leave room for a busy idle check to retry, within the two-second idle time.
            tokio::time::sleep(Duration::from_millis(1100)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "expected an idle stop and restart during failed discovery: {failed} failure(s), {} start(s)",
            starts(dir.path(), "slowlist")
        )
    });
    list_control(&control, "ok");
    let retried = try_connect(&gateway, "slowlist").await;

    let client = retried.expect("a running server without a catalog must be asked again");
    assert_eq!(client.list_all_tools().await.unwrap().len(), 5);
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

fn quick_probes(dir: &Path) -> GatewayOptions {
    let mut options = test_options(dir);
    options.supervision.probe_interval = Duration::from_millis(100);
    options.supervision.probe_timeout = Duration::from_millis(300);
    options.supervision.probe_misses = 2;
    options
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_probe_should_not_kill_a_server_busy_with_a_long_call() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway_options(
        vec![fake_spec(dir.path(), "single", &[])],
        quick_probes(dir.path()),
    )
    .await;
    let (client, _) = connect(&gateway, "single").await;

    // The server cannot answer anything, pings included, until the call is done.
    let answer = call(&client, "sleep", json!({"ms": 2000, "blocking": true})).await;

    assert_eq!(answer, "slept 2000");
    assert_eq!(starts(dir.path(), "single"), 1);
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hung_server_should_be_restarted_by_the_probes() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = start_gateway_options(
        vec![fake_spec(dir.path(), "hung", &[])],
        quick_probes(dir.path()),
    )
    .await;
    let (client, _) = connect(&gateway, "hung").await;
    assert_eq!(
        call(&client, "sleep", json!({"ms": 30_000, "freeze": true})).await,
        "frozen"
    );
    let frozen = status(&gateway, "hung").pid.unwrap();

    wait_for(
        "the hung server to be replaced",
        Duration::from_secs(10),
        || {
            let now = status(&gateway, "hung");
            now.state == ServerState::Running && now.pid.is_some_and(|pid| pid != frozen)
        },
    )
    .await;

    assert!(!alive(frozen), "the hung process must be gone");
    assert_eq!(call(&client, "echo", json!({"text": "back"})).await, "back");
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_keeps_exiting_should_still_stop_when_idle() {
    let dir = tempfile::tempdir().unwrap();
    let exit_gate = dir.path().join("enable-exits");
    let mut spec = fake_spec(
        dir.path(),
        "exits",
        &[
            ("FAKE_MCP_EXIT_AFTER_MS", "400"),
            ("FAKE_MCP_EXIT_GATE", exit_gate.to_str().unwrap()),
        ],
    );
    // Allow the supervisor to complete a restart before testing the idle deadline.
    let restart_budget = Duration::from_secs(4);
    spec.idle_stop_seconds = restart_budget.as_secs() + 2;
    let mut options = test_options(dir.path());
    // Every run counts as healthy, so the failure count never reaches the limit.
    options.supervision.healthy_after = Duration::from_millis(200);
    let gateway = start_gateway_options(vec![spec], options).await;
    let (client, _) = connect(&gateway, "exits").await;
    assert_eq!(call(&client, "echo", json!({"text": "once"})).await, "once");

    // Let the first handshake and call finish, then keep the exit timer active across restarts.
    let first_pid = status(&gateway, "exits").pid.unwrap();
    std::fs::write(&exit_gate, b"").unwrap();
    wait_for("a successful supervised restart", restart_budget, || {
        status(&gateway, "exits").restarts >= 1
    })
    .await;
    wait_for("the idle stop", Duration::from_secs(10), || {
        status(&gateway, "exits").state == ServerState::Stopped
    })
    .await;
    let stopped_after = starts(dir.path(), "exits");
    assert!(stopped_after >= 2, "the idle stop must follow a restart");
    tokio::time::sleep(Duration::from_millis(1500)).await;

    assert!(!alive(first_pid), "the initial process must be gone");
    assert_eq!(starts(dir.path(), "exits"), stopped_after);
    assert_eq!(status(&gateway, "exits").pid, None);
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_with_a_changed_spec_should_tell_connected_clients_when_the_tools_differ() {
    let dir = tempfile::tempdir().unwrap();
    let spec = fake_spec(dir.path(), "morph", &[("FAKE_MCP_CHANGE_TOOLS", "1")]);
    warm_catalog(dir.path(), spec.clone()).await;
    let gateway = start_gateway(dir.path(), vec![spec.clone()]).await;
    let (client, mut notes) = connect(&gateway, "morph").await;
    assert_eq!(client.list_all_tools().await.unwrap().len(), 5);

    let mut changed = spec;
    if let Transport::Stdio { args, .. } = &mut changed.transport {
        args.push("--v2".into());
    }
    gateway
        .reload(McpConfig {
            servers: vec![changed],
            profiles: Vec::new(),
        })
        .await
        .unwrap();
    // The new spec starts on this call and offers `extra`.
    assert_eq!(call(&client, "echo", json!({"text": "x"})).await, "x");

    next_tools_changed(&mut notes).await;
    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|tool| tool.name == "extra"));
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stateless_client_should_hear_list_changes_through_its_subscription() {
    let dir = tempfile::tempdir().unwrap();
    let spec = fake_spec(dir.path(), "morph", &[("FAKE_MCP_CHANGE_TOOLS", "1")]);
    warm_catalog(dir.path(), spec.clone()).await;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let client = connect_stateless(&gateway, "morph", TOKEN).await;
    assert_eq!(client.list_all_tools().await.unwrap().len(), 5);

    let mut subscription = client
        .peer()
        .listen(SubscriptionFilter::builder().tools_list_changed().build())
        .await
        .expect("subscriptions/listen must be served");
    assert_eq!(call(&client, "echo", json!({"text": "x"})).await, "x");
    let heard = tokio::time::timeout(Duration::from_secs(10), subscription.next())
        .await
        .expect("no notification on the subscription")
        .unwrap();

    assert!(
        matches!(
            heard,
            Some(ServerNotification::ToolListChangedNotification(_))
        ),
        "{heard:?}"
    );
    let tools = client.list_all_tools().await.unwrap();
    assert!(tools.iter().any(|tool| tool.name == "extra"));
    let _ = subscription.cancel().await;
    client.cancel().await.unwrap();
    gateway.shutdown(Duration::from_secs(5)).await;
}

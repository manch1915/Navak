//! Scheduling policies, supervision, the call log, reloads and client configs, end to end.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use common::*;
use navak_core::mcp::{ALL_PROFILE, CallOutcome, ConfigError, Policy, Profile, ServerStatus};
use navak_mcp::{CallFilter, GatewayEvent};

fn spec_with(dir: &Path, server: &str, policy: Policy, env: &[(&str, &str)]) -> ServerSpec {
    let mut spec = fake_spec(dir, server, env);
    spec.policy = policy;
    spec
}

fn sleep_args(ms: u64, tag: &str) -> Value {
    json!({"ms": ms, "tag": tag})
}

async fn wait_status(
    gateway: &Gateway,
    server: &str,
    what: &str,
    mut condition: impl FnMut(&ServerStatus) -> bool,
) {
    wait_for(what, Duration::from_secs(10), || {
        condition(&status(gateway, server))
    })
    .await;
}

fn queue_clients(gateway: &Gateway, server: &str) -> Vec<String> {
    status(gateway, server)
        .queue
        .into_iter()
        .map(|call| call.client)
        .collect()
}

fn is_error(result: &Value) -> bool {
    result["isError"].as_bool() == Some(true)
}

#[tokio::test]
async fn local_desktop_queue_releases_on_owner_command_and_last_process_detach() {
    use navak_core::model::SessionId;
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::start(McpConfig::default(), test_options(dir.path()))
        .await
        .unwrap();
    let desktop = gateway.install_desktop().unwrap();
    let a = SessionId("desktop-a".into());
    let b = SessionId("desktop-b".into());
    let first = gateway.client_config(ALL_PROFILE, a.as_str()).unwrap();
    let second = gateway.client_config(ALL_PROFILE, a.as_str()).unwrap();
    let a_read = desktop.admit(&a).await.unwrap();
    assert!(a_read.retain());
    drop(a_read);
    let repeated = desktop.admit(&a).await.unwrap();
    let start_waiter = || {
        let slot = desktop.clone();
        let session = b.clone();
        tokio::spawn(async move { slot.admit(&session).await })
    };
    let disconnected = start_waiter();
    wait_status(&gateway, "desktop", "queued desktop reader", |s| {
        s.queued == 1
    })
    .await;
    disconnected.abort();
    assert!(disconnected.await.is_err());
    wait_status(&gateway, "desktop", "disconnected reader removed", |s| {
        s.queued == 0
    })
    .await;
    let waiting = start_waiter();
    wait_status(&gateway, "desktop", "replacement reader queued", |s| {
        s.queued == 1
    })
    .await;
    assert_eq!(queue_clients(&gateway, "desktop"), [b.as_str()]);
    assert_eq!(
        status(&gateway, "desktop").lease_holder.as_deref(),
        Some(a.as_str())
    );
    assert!(gateway.release(&name("desktop"), a.as_str()).unwrap());
    assert!(
        !repeated.retain(),
        "released read may not publish a late result"
    );
    drop(repeated);
    let b_read = waiting.await.unwrap().unwrap();
    assert!(b_read.retain());
    drop(b_read);
    assert!(gateway.release(&name("desktop"), b.as_str()).unwrap());
    let a_read = desktop.admit(&a).await.unwrap();
    assert!(a_read.retain());
    drop(a_read);
    let waiting = start_waiter();
    wait_status(
        &gateway,
        "desktop",
        "reader waiting for process stop",
        |s| s.queued == 1,
    )
    .await;
    assert!(gateway.detach(first.grant()).is_empty());
    assert_eq!(
        status(&gateway, "desktop").lease_holder.as_deref(),
        Some(a.as_str())
    );
    assert_eq!(gateway.detach(second.grant()), [name("desktop")]);
    drop(waiting.await.unwrap().unwrap());
    assert!(gateway.status().is_empty(), "unpublished read left a lease");
    gateway.shutdown(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn configured_servers_keep_their_names_and_policy_when_the_local_reader_is_registered() {
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::start(McpConfig::default(), test_options(dir.path()))
        .await
        .unwrap();
    let local = gateway.install_desktop().unwrap();
    let session = navak_core::model::SessionId("desktop-holder".into());
    assert!(local.admit(&session).await.unwrap().retain());
    let external = spec_with(dir.path(), "desktop", Policy::Parallel, &[]);
    let mut disabled = spec_with(dir.path(), "navak-desktop", Policy::Serial, &[]);
    disabled.enabled = false;
    gateway
        .reload(McpConfig {
            servers: vec![external, disabled],
            profiles: vec![],
        })
        .await
        .unwrap();
    assert_eq!(gateway.desktop_name(), Some(name("navak-desktop-2")));
    assert_eq!(status(&gateway, "desktop").policy, Policy::Parallel);
    assert!(!gateway.release(&name("desktop"), session.as_str()).unwrap());
    assert_eq!(
        status(&gateway, "navak-desktop-2").lease_holder.as_deref(),
        Some(session.as_str())
    );
    gateway.reload(McpConfig::default()).await.unwrap();
    assert_eq!(gateway.desktop_name(), Some(name("desktop")));
    assert!(gateway.release(&name("desktop"), session.as_str()).unwrap());
    assert!(gateway.status().is_empty());
    gateway.shutdown(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn a_desktop_reader_that_times_out_cannot_take_ownership_after_release() {
    use navak_core::model::SessionId;
    let dir = tempfile::tempdir().unwrap();
    let gateway = Gateway::start(McpConfig::default(), test_options(dir.path()))
        .await
        .unwrap();
    let desktop = gateway.install_desktop().unwrap();
    let a = SessionId("desktop-owner".into());
    let b = SessionId("desktop-timeout".into());
    assert!(desktop.admit(&a).await.unwrap().retain());
    assert!(desktop.admit(&b).await.is_none());
    assert!(queue_clients(&gateway, "desktop").is_empty());
    assert!(gateway.release(&name("desktop"), a.as_str()).unwrap());
    assert!(gateway.status().is_empty());
    gateway.shutdown(Duration::from_secs(1)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serial_should_run_one_request_at_a_time_in_arrival_order() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("serial.log");
    let log_text = log.display().to_string();
    let spec = spec_with(
        dir.path(),
        "serial",
        Policy::Serial,
        &[("FAKE_MCP_LOG", &log_text)],
    );
    let gateway = Arc::new(start_gateway(dir.path(), vec![spec]).await);
    let (a, _) = connect_session(&gateway, "serial", "a").await;
    let (b, _) = connect_session(&gateway, "serial", "b").await;
    let (a, b) = (Arc::new(a), Arc::new(b));

    let first = {
        let a = a.clone();
        tokio::spawn(async move { call(&a, "sleep", sleep_args(400, "a1")).await })
    };
    wait_for("a1 to start", Duration::from_secs(10), || {
        log_lines(&log).contains(&"start a1".to_owned())
    })
    .await;
    let second = {
        let b = b.clone();
        tokio::spawn(async move { call(&b, "sleep", sleep_args(50, "b1")).await })
    };
    wait_status(&gateway, "serial", "b1 queued", |s| s.queue.len() == 1).await;
    let third = {
        let a = a.clone();
        tokio::spawn(async move { call(&a, "sleep", sleep_args(50, "a2")).await })
    };
    wait_status(&gateway, "serial", "a2 queued", |s| s.queue.len() == 2).await;
    assert_eq!(queue_clients(&gateway, "serial"), ["b", "a"]);

    for task in [first, second, third] {
        assert!(task.await.unwrap().starts_with("slept"));
    }
    assert_eq!(
        log_lines(&log),
        [
            "start a1", "end a1", "start b1", "end b1", "start a2", "end a2"
        ]
    );
    assert!(status(&gateway, "serial").queue.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exclusive_should_block_other_clients_until_release_or_session_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = spec_with(dir.path(), "excl", Policy::Exclusive, &[]);
    spec.lease_idle_seconds = 0;
    let gateway = Arc::new(start_gateway(dir.path(), vec![spec]).await);
    let (a, _) = connect_session(&gateway, "excl", "a").await;
    let (b, _) = connect_session(&gateway, "excl", "b").await;
    let b = Arc::new(b);

    assert_eq!(call(&a, "echo", json!({"text": "mine"})).await, "mine");
    assert_eq!(status(&gateway, "excl").lease_holder.as_deref(), Some("a"));
    // The holder keeps going without waiting.
    assert_eq!(call(&a, "echo", json!({"text": "again"})).await, "again");

    // 1. Explicit release.
    let waiting = {
        let b = b.clone();
        tokio::spawn(async move { call(&b, "echo", json!({"text": "b"})).await })
    };
    wait_status(&gateway, "excl", "b queued", |s| s.queue.len() == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !waiting.is_finished(),
        "b must wait while a holds the server"
    );
    assert!(gateway.release(&name("excl"), "a").unwrap());
    assert_eq!(waiting.await.unwrap(), "b");
    assert_eq!(status(&gateway, "excl").lease_holder.as_deref(), Some("b"));

    // 2. The holder's session ends.
    let (c, _) = connect_session(&gateway, "excl", "c").await;
    let c = Arc::new(c);
    let waiting = {
        let c = c.clone();
        tokio::spawn(async move { call(&c, "echo", json!({"text": "c"})).await })
    };
    wait_status(&gateway, "excl", "c queued", |s| s.queue.len() == 1).await;
    Arc::try_unwrap(b).ok().unwrap().cancel().await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), waiting)
            .await
            .expect("c must get the server once b's session is closed")
            .unwrap(),
        "c"
    );
    a.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exclusive_lease_should_expire_when_holder_stays_idle() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = spec_with(dir.path(), "lease", Policy::Exclusive, &[]);
    spec.lease_idle_seconds = 1;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (a, _) = connect_session(&gateway, "lease", "a").await;
    let (b, _) = connect_session(&gateway, "lease", "b").await;
    assert_eq!(call(&a, "echo", json!({"text": "a"})).await, "a");
    let started = Instant::now();
    assert_eq!(call(&b, "echo", json!({"text": "b"})).await, "b");
    assert!(
        started.elapsed() >= Duration::from_millis(800),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(status(&gateway, "lease").lease_holder.as_deref(), Some("b"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_queue_and_timeouts_should_give_readable_tool_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = spec_with(dir.path(), "busy", Policy::Serial, &[]);
    spec.queue_limit = 1;
    spec.queue_timeout_seconds = 1;
    spec.call_timeout_seconds = 2;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (a, _) = connect_session(&gateway, "busy", "a").await;
    let (b, _) = connect_session(&gateway, "busy", "b").await;
    let (c, _) = connect_session(&gateway, "busy", "c").await;
    // Start the server first so the timings below are not eaten by the start.
    assert_eq!(call(&a, "echo", json!({"text": "warm"})).await, "warm");

    let long = call_result(&a, "sleep", sleep_args(5_000, "long"));
    let queued = async {
        wait_status(&gateway, "busy", "server busy", |s| s.in_flight == 1).await;
        call_result(&b, "echo", json!({"text": "b"})).await
    };
    let refused = async {
        wait_status(&gateway, "busy", "b queued", |s| s.queue.len() == 1).await;
        call_result(&c, "echo", json!({"text": "c"})).await
    };
    let (long, queued, refused) = tokio::join!(long, queued, refused);

    assert!(is_error(&refused), "{refused}");
    let text = text_of(&refused);
    assert!(
        text.contains("busy") && text.contains("queue") && text.contains("1"),
        "{text}"
    );
    assert!(is_error(&queued), "{queued}");
    assert!(text_of(&queued).contains("waited"), "{queued}");
    assert!(is_error(&long), "{long}");
    assert!(
        text_of(&long).contains("did not answer within 2s"),
        "{long}"
    );

    let outcomes: Vec<CallOutcome> = gateway
        .calls(&CallFilter::default(), 10)
        .iter()
        .map(|record| record.outcome)
        .collect();
    for expected in [CallOutcome::Rejected, CallOutcome::Timeout, CallOutcome::Ok] {
        assert!(outcomes.contains(&expected), "{outcomes:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_should_count_the_calls_and_failures_of_the_current_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = fake_spec(dir.path(), "counted", &[]);
    spec.call_timeout_seconds = 1;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (client, _) = connect_session(&gateway, "counted", "s").await;
    let fresh = status(&gateway, "counted");
    let before = navak_now_ms();

    assert_eq!(call(&client, "echo", json!({"text": "a"})).await, "a");
    let after_success = status(&gateway, "counted");
    assert!(
        client
            .call_tool(CallToolRequestParams::new("no-such-tool"))
            .await
            .is_err()
    );
    let timed_out = call_result(&client, "sleep", sleep_args(3_000, "slow")).await;
    assert!(is_error(&timed_out), "{timed_out}");
    let after_failures = status(&gateway, "counted");
    gateway.restart_server(&name("counted")).await.unwrap();
    let after_restart = status(&gateway, "counted");

    let counters = |s: &ServerStatus| (s.calls, s.errors, s.last_error_at.is_some());
    assert_eq!(counters(&fresh), (Some(0), Some(0), false));
    assert_eq!(counters(&after_success), (Some(1), Some(0), false));
    assert_eq!(counters(&after_failures), (Some(3), Some(2), true));
    assert!(after_failures.last_error_at.unwrap() >= before);
    assert_eq!(counters(&after_restart), (Some(0), Some(0), false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_waiter_should_leave_the_queue_and_waiting_client_hears_its_position() {
    let dir = tempfile::tempdir().unwrap();
    let spec = spec_with(dir.path(), "cq", Policy::Serial, &[]);
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (a, _) = connect_session(&gateway, "cq", "a").await;
    let (b, mut notes) = connect_session(&gateway, "cq", "b").await;
    assert_eq!(call(&a, "echo", json!({"text": "warm"})).await, "warm");

    let long = call(&a, "sleep", sleep_args(3_000, "long"));
    let waiter = async {
        wait_status(&gateway, "cq", "a running", |s| s.in_flight == 1).await;
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(
            CallToolRequestParams::new("echo")
                .with_arguments(json!({"text": "b"}).as_object().cloned().unwrap()),
        ));
        let handle = b
            .send_cancellable_request(request, PeerRequestOptions::no_options())
            .await
            .unwrap();
        wait_status(&gateway, "cq", "b queued", |s| s.queue.len() == 1).await;
        // rmcp gives every request a progress token, so the waiting client hears its place.
        let note = tokio::time::timeout(Duration::from_secs(5), notes.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(note.starts_with("progress"), "{note}");
        handle.cancel(Some("changed my mind".into())).await.unwrap();
        wait_status(&gateway, "cq", "queue empty", |s| s.queue.is_empty()).await;
    };
    let (long, ()) = tokio::join!(long, waiter);
    assert!(long.starts_with("slept"));
    let filter = CallFilter {
        client: Some("b".into()),
        ..CallFilter::default()
    };
    wait_for("cancel record", Duration::from_secs(5), || {
        gateway
            .calls(&filter, 10)
            .iter()
            .any(|record| record.outcome == CallOutcome::Cancelled)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn killed_server_should_come_back_on_its_own_for_the_same_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = fake_spec(dir.path(), "phoenix", &[]);
    spec.idle_stop_seconds = 0;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (client, _) = connect(&gateway, "phoenix").await;
    let pid = status(&gateway, "phoenix").pid.unwrap();
    let killed = navak_win::spawn::command("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output()
        .unwrap();
    assert!(killed.status.success());

    // No call needed: the probe notices and the supervisor restarts it after the backoff.
    wait_status(&gateway, "phoenix", "restart", |s| {
        s.state == ServerState::Running && s.pid.is_some_and(|new| new != pid)
    })
    .await;
    let after = status(&gateway, "phoenix");
    assert_eq!(after.restarts, 1);
    assert!(after.last_error.unwrap().contains("exited"));
    assert_eq!(call(&client, "echo", json!({"text": "back"})).await, "back");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn always_dying_server_should_back_off_with_growing_delays_then_fail() {
    let dir = tempfile::tempdir().unwrap();
    let exit_gate = dir.path().join("enable-exits");
    let mut spec = fake_spec(
        dir.path(),
        "dying",
        &[
            ("FAKE_MCP_EXIT_AFTER_MS", "150"),
            ("FAKE_MCP_EXIT_GATE", exit_gate.to_str().unwrap()),
        ],
    );
    spec.idle_stop_seconds = 0;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let mut events = gateway.subscribe();
    // Observe crashes of an established server even when its first handshake is slow.
    let (client, _) = connect(&gateway, "dying").await;
    std::fs::write(&exit_gate, b"").unwrap();

    let mut delays = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let event = tokio::time::timeout_at(deadline.into(), events.recv())
            .await
            .expect("the server should end up failed")
            .unwrap();
        let GatewayEvent::StateChanged { state, .. } = event else {
            continue;
        };
        match state {
            ServerState::Backoff => {
                let next = status(&gateway, "dying").next_attempt_at.unwrap();
                delays.push(next - navak_now_ms());
            }
            ServerState::Failed => break,
            _ => {}
        }
    }
    // backoff_base 100 ms doubling, capped at 800 ms, four attempts: ~100, 200, 400, 800.
    assert_eq!(delays.len(), 4, "{delays:?}");
    for pair in delays.windows(2) {
        assert!(pair[1] > pair[0] + 50, "delays must grow: {delays:?}");
    }
    assert!(delays[3] <= 800, "{delays:?}");

    // Establish the manually restarted server before starting its exit timer again.
    std::fs::remove_file(&exit_gate).unwrap();
    gateway.restart_server(&name("dying")).await.unwrap();
    std::fs::write(&exit_gate, b"").unwrap();
    let delay = loop {
        if let GatewayEvent::StateChanged {
            state: ServerState::Backoff,
            ..
        } = events.recv().await.unwrap()
        {
            break status(&gateway, "dying").next_attempt_at.unwrap() - navak_now_ms();
        }
    };
    assert!(delay <= 100, "{delay}");
    drop(client);
}

fn navak_now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_log_should_record_calls_without_arguments_or_results() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = test_options(dir.path());
    options.call_log_dir = Some(dir.path().join("logs"));
    let gateway = Gateway::start(
        McpConfig {
            servers: vec![fake_spec(dir.path(), "logged", &[])],
            profiles: Vec::new(),
        },
        options,
    )
    .await
    .unwrap();
    let (client, _) = connect_session(&gateway, "logged", "writer").await;
    const PRIVATE: &str = "private-argument-4711";
    assert_eq!(
        call(&client, "echo", json!({"text": PRIVATE})).await,
        PRIVATE
    );
    assert!(
        client
            .call_tool(CallToolRequestParams::new("no-such-tool"))
            .await
            .is_err()
    );

    let records = gateway.calls(&CallFilter::default(), 10);
    assert_eq!(records.len(), 2, "{records:?}");
    let ok = &records[1];
    assert_eq!(ok.name.as_deref(), Some("echo"));
    assert_eq!(ok.client.as_deref(), Some("writer"));
    assert_eq!(ok.outcome, CallOutcome::Ok);
    assert_eq!(records[0].outcome, CallOutcome::UpstreamFailure);
    assert!(records[0].error.is_some());
    let failures = gateway.calls(
        &CallFilter {
            failures_only: true,
            ..CallFilter::default()
        },
        10,
    );
    assert_eq!(failures.len(), 1);

    let file = dir.path().join("logs").join("calls.ndjson");
    wait_for("log file", Duration::from_secs(5), || {
        std::fs::read_to_string(&file).is_ok_and(|text| text.lines().count() == 2)
    })
    .await;
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains(PRIVATE), "{text}");
    assert!(text.contains("\"name\":\"echo\""), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_should_keep_unchanged_stop_removed_and_restart_changed_servers() {
    let dir = tempfile::tempdir().unwrap();
    let keep = fake_spec(dir.path(), "keep", &[]);
    let change = fake_spec(dir.path(), "change", &[]);
    let gone = fake_spec(dir.path(), "gone", &[]);
    let gateway = start_gateway(dir.path(), vec![keep.clone(), change.clone(), gone]).await;
    let addr = gateway.addr();
    let (kept, _) = connect(&gateway, "keep").await;
    let (changing, _) = connect(&gateway, "change").await;
    let (_gone_client, _) = connect(&gateway, "gone").await;
    let keep_pid = status(&gateway, "keep").pid.unwrap();
    let change_pid = status(&gateway, "change").pid.unwrap();
    let gone_pid = status(&gateway, "gone").pid.unwrap();

    let mut changed = change.clone();
    if let Transport::Stdio { args, .. } = &mut changed.transport {
        args.push("--v2".into());
    }
    let added = fake_spec(dir.path(), "added", &[]);
    let report = gateway
        .reload(McpConfig {
            servers: vec![keep, changed, added],
            profiles: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(report.unchanged, [name("keep")]);
    assert_eq!(report.changed, [name("change")]);
    assert_eq!(report.removed, [name("gone")]);
    assert_eq!(report.added, [name("added")]);
    assert_eq!(gateway.addr(), addr);

    assert_eq!(status(&gateway, "keep").pid, Some(keep_pid));
    wait_for("old processes gone", Duration::from_secs(5), || {
        !alive(change_pid) && !alive(gone_pid)
    })
    .await;
    // The changed server starts lazily, with the new spec, on the same client session.
    assert_eq!(status(&gateway, "change").state, ServerState::Stopped);
    let argv = call(&changing, "args", json!({})).await;
    assert!(argv.contains("--v2"), "{argv}");
    assert_eq!(call(&kept, "echo", json!({"text": "k"})).await, "k");
    let bearer = format!("Bearer {TOKEN}");
    assert_eq!(
        raw_status(&gateway, "/gone/mcp", &[("Authorization", &bearer)]).await,
        404
    );
    let (fresh, _) = connect(&gateway, "added").await;
    assert_eq!(call(&fresh, "echo", json!({"text": "new"})).await, "new");

    let broken = McpConfig {
        servers: Vec::new(),
        profiles: vec![Profile {
            name: "p".into(),
            servers: vec![name("ghost")],
        }],
    };
    assert!(matches!(
        gateway.reload(broken).await,
        Err(navak_mcp::Error::Config(ConfigError::UnknownServers { .. }))
    ));
    assert_eq!(gateway.status().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_config_should_list_profile_servers_and_work_with_a_client() {
    let dir = tempfile::tempdir().unwrap();
    let mut off = fake_spec(dir.path(), "off", &[]);
    off.enabled = false;
    let config = McpConfig {
        servers: vec![
            fake_spec(dir.path(), "one", &[]),
            fake_spec(dir.path(), "two", &[]),
            off,
        ],
        profiles: vec![Profile {
            name: "small".into(),
            servers: vec![name("two"), name("off")],
        }],
    };
    let mut options = test_options(dir.path());
    options.secrets = Arc::new(MemorySecrets::new());
    let gateway = Gateway::start(config, options).await.unwrap();

    let all = gateway.client_config(ALL_PROFILE, "sess-1").unwrap();
    assert_eq!(all.server_names(), ["one", "two"]);
    let small = gateway.client_config("small", "sess-9").unwrap();
    assert_eq!(small.server_names(), ["two"]);
    assert!(!format!("{small:?}").contains(TOKEN));
    assert!(gateway.client_config("nope", "x").is_err());

    // Use the produced entry exactly as an agent would.
    let entry = &small.expose_json()["mcpServers"]["two"];
    assert_eq!(entry["type"], "http");
    install_tls_provider();
    let mut transport =
        StreamableHttpClientTransportConfig::with_uri(entry["url"].as_str().unwrap());
    for (key, value) in entry["headers"].as_object().unwrap() {
        transport.custom_headers.insert(
            http::HeaderName::from_bytes(key.as_bytes()).unwrap(),
            http::HeaderValue::from_str(value.as_str().unwrap()).unwrap(),
        );
    }
    let client = ().serve(StreamableHttpClientTransport::from_config(transport)).await.unwrap();
    let result = client
        .call_tool(
            CallToolRequestParams::new("echo")
                .with_arguments(json!({"text": "cfg"}).as_object().cloned().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(text_of(&serde_json::to_value(&result).unwrap()), "cfg");
    let records = gateway.calls(&CallFilter::default(), 1);
    assert_eq!(records[0].client.as_deref(), Some("sess-9"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_client_session_should_be_recovered_by_the_client() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = test_options(dir.path());
    options.session_keep_alive = Duration::from_secs(1);
    let gateway = Gateway::start(
        McpConfig {
            servers: vec![fake_spec(dir.path(), "short", &[])],
            profiles: Vec::new(),
        },
        options,
    )
    .await
    .unwrap();
    let (client, _) = connect(&gateway, "short").await;
    assert_eq!(call(&client, "echo", json!({"text": "1"})).await, "1");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    // The gateway forgot the session; rmcp's client sees 404 and initializes a new one.
    let again = client
        .call_tool(
            CallToolRequestParams::new("echo")
                .with_arguments(json!({"text": "2"}).as_object().cloned().unwrap()),
        )
        .await;
    match again {
        Ok(result) => assert_eq!(text_of(&serde_json::to_value(&result).unwrap()), "2"),
        Err(err) => panic!("the client did not recover from an expired session: {err}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_credential_should_open_its_profile_only_and_end_its_leases_on_detach() {
    let dir = tempfile::tempdir().unwrap();
    let config = McpConfig {
        servers: vec![
            spec_with(dir.path(), "excl", Policy::Exclusive, &[]),
            fake_spec(dir.path(), "other", &[]),
        ],
        profiles: vec![Profile {
            name: "p".into(),
            servers: vec![name("excl")],
        }],
    };
    let gateway = Gateway::start(config, test_options(dir.path()))
        .await
        .unwrap();
    let issued = gateway.client_config("p", "s1").unwrap();
    let bearer = issued.expose_json()["mcpServers"]["excl"]["headers"]["Authorization"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = bearer.trim_start_matches("Bearer ").to_owned();

    // A client on 2026-07-28 has no session: only the credential says who it is.
    let client = connect_stateless(&gateway, "excl", &token).await;
    assert_eq!(call(&client, "echo", json!({"text": "mine"})).await, "mine");
    let holder = status(&gateway, "excl").lease_holder;
    let outside = raw_status(&gateway, "/other/mcp", &[("Authorization", &bearer)]).await;
    let released = gateway.detach(issued.grant());
    let after = status(&gateway, "excl").lease_holder;
    let revoked = raw_status(&gateway, "/excl/mcp", &[("Authorization", &bearer)]).await;

    assert_eq!(holder.as_deref(), Some("s1"));
    assert_eq!(outside, 404);
    assert_eq!((released, after), (vec![name("excl")], None));
    assert_eq!(revoked, 401);
    gateway.shutdown(Duration::from_secs(5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn detach_refuses_a_call_already_waiting_for_an_exclusive_server() {
    let dir = tempfile::tempdir().unwrap();
    let mut spec = spec_with(dir.path(), "excl", Policy::Exclusive, &[]);
    spec.lease_idle_seconds = 0;
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let (holder, _) = connect_session(&gateway, "excl", "holder").await;
    call(&holder, "echo", json!({"text": "warm"})).await;

    let issued = gateway
        .client_config(ALL_PROFILE, "waiting-client")
        .unwrap();
    let config = issued.expose_json();
    let bearer = config["mcpServers"]["excl"]["headers"]["Authorization"]
        .as_str()
        .unwrap();
    let waiting =
        connect_stateless(&gateway, "excl", bearer.strip_prefix("Bearer ").unwrap()).await;
    let mut events = gateway.subscribe();
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            call_result(&waiting, "echo", json!({"text": "queued"})),
            async {
                loop {
                    if let GatewayEvent::QueueChanged { queue, .. } = events.recv().await.unwrap()
                        && queue.iter().any(|call| call.client == "waiting-client")
                    {
                        break;
                    }
                }
                gateway.detach(issued.grant());
                assert!(gateway.release(&name("excl"), "holder").unwrap());
            }
        )
    })
    .await
    .unwrap();
    assert!(
        is_error(&result),
        "a queued call succeeded after its grant was revoked"
    );
    assert!(text_of(&result).contains("cancelled"));
    assert!(status(&gateway, "excl").lease_holder.is_none());
}

async fn legacy_request(
    gateway: &Gateway,
    bearer: &str,
    method: &str,
    session: Option<&str>,
    body: &str,
) -> (u16, Option<String>) {
    use tokio::io::{AsyncBufReadExt, BufReader};

    tokio::time::timeout(Duration::from_secs(10), async {
        let mut socket = tokio::net::TcpStream::connect(gateway.addr())
            .await
            .unwrap();
        let mut request = format!(
            "{method} /legacy/mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: {bearer}\r\n\
             Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\n\
             MCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\nConnection: close\r\n",
            gateway.addr(),
            body.len(),
        );
        if let Some(session) = session {
            request.push_str(&format!("Mcp-Session-Id: {session}\r\n"));
        }
        request.push_str("\r\n");
        request.push_str(body);
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut lines = BufReader::new(socket).lines();
        let status = lines.next_line().await.unwrap().unwrap();
        let status = status.split_whitespace().nth(1).unwrap().parse().unwrap();
        let mut session = None;
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("mcp-session-id")
            {
                session = Some(value.trim().to_owned());
            }
        }
        (status, session)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn legacy_session_is_accessible_only_to_the_grant_that_initialized_it() {
    const INITIALIZE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;
    const INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    const PING: &str = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
    let dir = tempfile::tempdir().unwrap();
    let spec = spec_with(dir.path(), "legacy", Policy::Exclusive, &[]);
    let gateway = start_gateway(dir.path(), vec![spec]).await;
    let bearer = || {
        gateway
            .client_config(ALL_PROFILE, "same-client")
            .unwrap()
            .expose_json()["mcpServers"]["legacy"]["headers"]["Authorization"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (owner, other) = (bearer(), bearer());
    let (status, session) = legacy_request(&gateway, &owner, "POST", None, INITIALIZE).await;
    assert_eq!(status, 200);
    let session = session.unwrap();
    let (status, other_session) = legacy_request(&gateway, &other, "POST", None, INITIALIZE).await;
    assert_eq!(status, 200);
    assert!(other_session.is_some());
    assert_eq!(
        legacy_request(&gateway, &owner, "POST", Some(&session), INITIALIZED)
            .await
            .0,
        202
    );

    let (status, _) = legacy_request(&gateway, &other, "DELETE", Some(&session), "").await;
    assert_eq!(
        status, 404,
        "another grant was allowed to close the session"
    );
    for (method, body) in [("GET", ""), ("POST", PING)] {
        assert_eq!(
            legacy_request(&gateway, &other, method, Some(&session), body)
                .await
                .0,
            404
        );
    }
    assert_eq!(
        legacy_request(&gateway, &owner, "POST", Some(&session), PING)
            .await
            .0,
        200
    );
    assert_eq!(
        legacy_request(&gateway, &owner, "DELETE", Some(&session), "")
            .await
            .0,
        202
    );
}

#[tokio::test]
async fn next_ordered_call_uses_a_new_process_when_the_previous_call_never_answers() {
    let mut reused = Vec::new();
    for (policy, cancel_explicitly) in [(Policy::Serial, true), (Policy::Exclusive, false)] {
        let dir = tempfile::tempdir().unwrap();
        let barrier = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = barrier.local_addr().unwrap().to_string();
        let mut spec = spec_with(
            dir.path(),
            "ordered",
            policy,
            &[("FAKE_MCP_BARRIER_ADDR", &address)],
        );
        spec.call_timeout_seconds = if cancel_explicitly { 0 } else { 1 };
        // `hold` ignores the cancellation and never answers, so the grace always runs out.
        spec.cancel_grace_seconds = 1;
        let gateway = start_gateway(dir.path(), vec![spec]).await;
        let (client, _) = connect_session(&gateway, "ordered", "holder").await;
        let old = status(&gateway, "ordered").pid.unwrap();
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(
            CallToolRequestParams::new("hold"),
        ));
        let first = client
            .send_cancellable_request(request, PeerRequestOptions::no_options())
            .await
            .unwrap();
        let (_held_open, _) = tokio::time::timeout(Duration::from_secs(5), barrier.accept())
            .await
            .unwrap()
            .unwrap();
        if cancel_explicitly {
            first.cancel(None).await.unwrap();
        } else {
            let ServerResult::CallToolResult(result) =
                tokio::time::timeout(Duration::from_secs(10), first.await_response())
                    .await
                    .unwrap()
                    .unwrap()
            else {
                panic!("expected the timed-out tool result");
            };
            assert_eq!(result.is_error, Some(true));
        }
        let reply = tokio::time::timeout(Duration::from_secs(10), call(&client, "pid", json!({})))
            .await
            .unwrap();
        let pids: Value = serde_json::from_str(&reply).unwrap();
        if pids["pid"].as_u64() == Some(u64::from(old)) || alive(old) {
            reused.push(policy);
        }
        gateway.shutdown(Duration::from_secs(5)).await;
    }
    assert!(
        reused.is_empty(),
        "the next call ran while the previous process was still alive: {reused:?}"
    );
}

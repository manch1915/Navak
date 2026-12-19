//! End-to-end tests: a real engine process, the real `navak` CLI or the IPC
//! client, and the fake agent from `examples/fake_agent.rs` instead of
//! `claude`. Each test has its own home, pipe and copy of the fake agent.

use crate::common;

use std::time::Duration;

use common::{
    Settings, TestEnv, eventually, item, next_event, stderr, stdout, wait_item, wait_state,
};
use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::model::{QueueStatus, SessionState};
use navak_ipc::{ErrorCode, Event, ResourceSnapshot};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_engine_should_exit_with_already_running_and_leave_the_database_alone() {
    let mut env = TestEnv::new("single");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let slow = client
        .send(session.id.clone(), "sleep:20 slow", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, slow.id, QueueStatus::Sending).await;

    let second = env.spawn_engine();
    let status = env.wait_engine_exit(second).await;

    // Crash recovery in the second engine would have marked the message interrupted.
    let still = item(&client, &session.id, slow.id).await.status;
    assert_eq!(
        (status.code(), still),
        (Some(3), QueueStatus::Sending),
        "stderr: {}",
        env.engine_stderr(second)
    );
    assert!(
        env.engine_stderr(second).contains("already running"),
        "stderr: {}",
        env.engine_stderr(second)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn engine_start_twice_should_succeed_and_stop_should_end_it() {
    let mut env = TestEnv::new("start-twice");

    let first = env.navak(&["engine", "start"]);
    let pid = env.client().await.welcome().pid;
    env.remember_detached(pid);
    let second = env.navak(&["engine", "start"]);
    let stop = env.navak(&["engine", "stop"]);
    let after = env.navak(&["engine", "status"]);

    assert!(first.status.success(), "{}", stderr(&first));
    assert!(
        second.status.success() && stdout(&second).contains("already running"),
        "{} {}",
        stdout(&second),
        stderr(&second)
    );
    assert!(stop.status.success(), "{}", stderr(&stop));
    assert_eq!(after.status.code(), Some(3), "{}", stdout(&after));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn create_send_follow_should_stream_in_order_and_end_idle() {
    let mut env = TestEnv::new("follow");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();

    let sent = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    let mut seen = Vec::new();
    let summary = next_event(&mut events, &mut seen, |event| match event {
        Event::SessionEvent {
            event: AgentEvent::TurnCompleted(summary),
            ..
        } => Some(summary.clone()),
        _ => None,
    })
    .await;
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let stored = wait_state(&client, &session.id, SessionState::Idle).await;

    let kinds: Vec<&str> = seen
        .iter()
        .filter_map(|event| match event {
            Event::SessionState { state, .. } => Some(match state {
                SessionState::Waking => "waking",
                SessionState::Active => "active",
                _ => "other-state",
            }),
            Event::SessionEvent { event, .. } => Some(match event {
                AgentEvent::SessionStarted(_) => "started",
                AgentEvent::UserMessage { .. } => "user",
                AgentEvent::TextDelta { .. } => "text",
                AgentEvent::AssistantMessage { .. } => "message",
                AgentEvent::TurnCompleted(_) => "completed",
                _ => "other",
            }),
            _ => None,
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "waking",
            "active",
            "started",
            "user",
            "text",
            "message",
            "completed"
        ]
    );
    assert_eq!(
        (
            summary.outcome,
            summary.result.as_deref(),
            stored.state,
            stored.title.as_str()
        ),
        (
            TurnOutcome::Completed,
            Some("echo: hello"),
            SessionState::Idle,
            "hello"
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_new_with_follow_should_print_the_answer() {
    let mut env = TestEnv::new("cli-new");
    env.start_engine().await;

    let output = env.navak(&["new", "--follow", "--title", "Greeting", "hi", "there"]);

    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("created ")
            && text.contains("echo: hi there")
            && text.contains("-- completed"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn messages_queued_during_a_slow_turn_should_be_delivered_in_order() {
    let mut env = TestEnv::new("order");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();

    let first = client
        .send(session.id.clone(), "sleep:2 first", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Sending).await;
    let mut rest = Vec::new();
    for text in ["second", "third", "fourth"] {
        rest.push(client.send(session.id.clone(), text, false).await.unwrap());
    }
    for queued in &rest {
        wait_item(&client, &session.id, queued.id, QueueStatus::Done).await;
    }

    assert_eq!(
        env.delivered(),
        ["sleep:2 first", "second", "third", "fourth"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_timeout_should_sleep_the_session_and_the_next_send_should_resume_it() {
    let mut env = TestEnv::with(
        "idle",
        Settings {
            idle_sleep_seconds: 2,
            ..Settings::default()
        },
    );
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let first = client.send(session.id.clone(), "one", false).await.unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Done).await;
    let agent_id = wait_state(&client, &session.id, SessionState::Idle)
        .await
        .agent_session_id
        .unwrap();

    wait_state(&client, &session.id, SessionState::Asleep).await;
    let ps = env.navak(&["ps", "--json"]);
    let snapshot: ResourceSnapshot = serde_json::from_slice(&ps.stdout).unwrap();
    let left = env.wait_no_fake(Duration::from_secs(5)).await;
    let second = client.send(session.id.clone(), "two", false).await.unwrap();
    wait_item(&client, &session.id, second.id, QueueStatus::Done).await;

    let starts: Vec<String> = env
        .fake_log()
        .into_iter()
        .filter(|line| line.starts_with("start "))
        .collect();
    assert_eq!(
        (snapshot.sessions.len(), left, starts.len()),
        (0, Vec::<u32>::new(), 2)
    );
    assert!(
        starts[1].contains(&format!("\"--resume\",\"{agent_id}\"")),
        "{starts:?}"
    );
}

/// The stage's key check: the engine is killed while a turn runs and two more
/// messages wait. Nothing it started may survive, and the queue must come
/// back intact and paused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hard_kill_mid_queue_should_leave_no_process_and_keep_the_queue() {
    let mut env = TestEnv::new("hard-kill");
    let engine = env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let first = client
        .send(session.id.clone(), "sleep:60 spawn-child first", false)
        .await
        .unwrap();
    let second = client
        .send(session.id.clone(), "second", false)
        .await
        .unwrap();
    let third = client
        .send(session.id.clone(), "third", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Sending).await;
    eventually("the fake agent to start its child", || async {
        (env.fake_pids().len() >= 2).then_some(())
    })
    .await;
    drop(client);

    env.kill_engine(engine);
    let survivors = env.wait_no_fake(Duration::from_secs(10)).await;
    assert_eq!(
        survivors,
        Vec::<u32>::new(),
        "agent processes survived the engine"
    );

    env.start_engine().await;
    let client = env.client().await;
    let after_restart = client.session(session.id.clone()).await.unwrap();
    let statuses = |items: &[navak_core::model::QueueItem]| {
        items.iter().map(|i| (i.id, i.status)).collect::<Vec<_>>()
    };
    let queue = client.queue(session.id.clone()).await.unwrap();
    // Nothing is sent on its own after a restart.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let later = client.queue(session.id.clone()).await.unwrap();
    let processes_while_paused = env.fake_pids();
    assert_eq!(
        (
            after_restart.state,
            statuses(&queue),
            statuses(&later),
            processes_while_paused
        ),
        (
            SessionState::Asleep,
            vec![
                (first.id, QueueStatus::Interrupted),
                (second.id, QueueStatus::Queued),
                (third.id, QueueStatus::Queued)
            ],
            vec![
                (first.id, QueueStatus::Interrupted),
                (second.id, QueueStatus::Queued),
                (third.id, QueueStatus::Queued)
            ],
            Vec::<u32>::new()
        )
    );

    let short = &session.id.as_str()[..8];
    let send = env.navak(&["send", short, "fourth"]);
    assert!(send.status.success(), "{}", stderr(&send));
    for queued in [&second, &third] {
        wait_item(&client, &session.id, queued.id, QueueStatus::Done).await;
    }
    eventually("the new message to be answered", || async {
        let queue = client.queue(session.id.clone()).await.unwrap();
        queue
            .iter()
            .all(|i| matches!(i.status, QueueStatus::Done | QueueStatus::Interrupted))
            .then_some(())
    })
    .await;
    assert_eq!(
        env.delivered(),
        ["sleep:60 spawn-child first", "second", "third", "fourth"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graceful_stop_should_leave_no_processes_and_a_consistent_database() {
    let mut env = TestEnv::new("graceful");
    let engine = env.start_engine().await;
    let client = env.client().await;
    let idle = client.create_session(env.new_session()).await.unwrap();
    let busy = client.create_session(env.new_session()).await.unwrap();
    let done = client
        .send(idle.id.clone(), "spawn-child one", false)
        .await
        .unwrap();
    wait_item(&client, &idle.id, done.id, QueueStatus::Done).await;
    let running = client
        .send(busy.id.clone(), "sleep:60 long", false)
        .await
        .unwrap();
    wait_item(&client, &busy.id, running.id, QueueStatus::Sending).await;
    drop(client);

    let stop = env.navak(&["engine", "stop"]);
    let exit = env.wait_engine_exit(engine).await;
    let left = env.wait_no_fake(Duration::from_secs(5)).await;

    assert!(stop.status.success(), "{}", stderr(&stop));
    assert_eq!((exit.code(), left), (Some(0), Vec::<u32>::new()));
    let db = navak_store::Db::open(env.db_path()).unwrap();
    let sessions = db.sessions(&navak_store::SessionFilter::default()).unwrap();
    let live: Vec<_> = sessions
        .iter()
        .filter(|s| s.state.has_process())
        .map(|s| s.id.clone())
        .collect();
    let sending: Vec<_> = sessions
        .iter()
        .flat_map(|s| db.queue(&s.id).unwrap())
        .filter(|i| i.status == QueueStatus::Sending)
        .collect();
    let cut_short = db.queue_item(running.id).unwrap().status;
    assert_eq!(
        (live, sending, cut_short),
        (Vec::new(), Vec::new(), QueueStatus::Interrupted)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_disconnecting_mid_turn_should_not_affect_the_turn() {
    let mut env = TestEnv::new("disconnect");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let sent = client
        .send(session.id.clone(), "sleep:2 keep going", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Sending).await;

    drop(client);
    let other = env.client().await;
    wait_item(&other, &session.id, sent.id, QueueStatus::Done).await;
    let stored = wait_state(&other, &session.id, SessionState::Idle).await;

    assert_eq!(
        (stored.state, stored.last_error, env.delivered()),
        (
            SessionState::Idle,
            None,
            vec!["sleep:2 keep going".to_owned()]
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ambiguous_prefix_should_be_refused_with_a_clear_error() {
    let mut env = TestEnv::new("prefix");
    env.start_engine().await;
    let client = env.client().await;
    // Seventeen ids over sixteen hex digits: two must share the first one.
    let mut ids = Vec::new();
    for _ in 0..17 {
        ids.push(client.create_session(env.new_session()).await.unwrap().id);
    }
    let shared = ids
        .iter()
        .map(|id| &id.as_str()[..1])
        .find(|first| {
            ids.iter()
                .filter(|id| id.as_str().starts_with(*first))
                .count()
                > 1
        })
        .unwrap()
        .to_owned();

    let page = client
        .list_sessions(navak_ipc::ListSessions {
            limit: 5,
            ..navak_ipc::ListSessions::default()
        })
        .await
        .unwrap();
    assert_eq!((page.sessions.len(), page.total), (5, 17));

    let ambiguous = env.navak(&["queue", &shared]);
    let exact = env.navak(&["queue", &ids[0].as_str()[..8]]);
    let unknown = env.navak(&["queue", "zz"]);

    assert_eq!(ambiguous.status.code(), Some(1));
    assert!(
        stderr(&ambiguous).contains("is ambiguous") && stderr(&ambiguous).lines().count() == 1,
        "{}",
        stderr(&ambiguous)
    );
    assert!(exact.status.success(), "{}", stderr(&exact));
    assert!(
        stderr(&unknown).contains("no session id starts with"),
        "{}",
        stderr(&unknown)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sleep_mid_turn_should_be_a_conflict_and_unknown_sessions_not_found() {
    let mut env = TestEnv::new("codes");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let sent = client
        .send(session.id.clone(), "sleep:5 busy", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Sending).await;

    let sleep = client.sleep(session.id.clone()).await.unwrap_err();
    let unknown = client
        .session(navak_core::model::SessionId("nope".to_owned()))
        .await
        .unwrap_err();
    let edit_sent = client.cancel_queued(sent.id).await.unwrap_err();

    let code = |err: navak_ipc::ClientError| match err {
        navak_ipc::ClientError::Rpc(rpc) => rpc.code,
        other => panic!("not an engine error: {other}"),
    };
    assert_eq!(
        (code(sleep), code(unknown), code(edit_sent)),
        (
            ErrorCode::Conflict,
            ErrorCode::NotFound,
            ErrorCode::Conflict
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_commands_should_edit_move_and_cancel_waiting_messages() {
    let mut env = TestEnv::new("queue-cli");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let first = client
        .send(session.id.clone(), "sleep:3 first", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Sending).await;
    let a = client.send(session.id.clone(), "a", false).await.unwrap();
    let b = client.send(session.id.clone(), "b", false).await.unwrap();
    let c = client.send(session.id.clone(), "c", false).await.unwrap();

    let edit = env.navak(&["queue", "edit", &a.id.0.to_string(), "a", "edited"]);
    let mv = env.navak(&["queue", "move", &c.id.0.to_string(), "0"]);
    let cancel = env.navak(&["queue", "cancel", &b.id.0.to_string()]);
    let list = env.navak(&["queue", &session.id.as_str()[..8]]);
    for done in [&a, &c] {
        wait_item(&client, &session.id, done.id, QueueStatus::Done).await;
    }

    for output in [&edit, &mv, &cancel, &list] {
        assert!(output.status.success(), "{}", stderr(output));
    }
    assert!(stdout(&list).contains("cancelled"), "{}", stdout(&list));
    assert_eq!(env.delivered(), ["sleep:3 first", "c", "a edited"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_queue_should_be_visible_and_resumable_from_the_console() {
    let mut env = TestEnv::new("queue-paused");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let first = client
        .send(session.id.clone(), "sleep:30 first", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Sending).await;
    let second = client
        .send(session.id.clone(), "second", false)
        .await
        .unwrap();
    client.interrupt(session.id.clone()).await.unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Done).await;
    let short = &session.id.as_str()[..8];

    let runtime = client.session_runtime(session.id.clone()).await.unwrap();
    let sessions = env.navak(&["sessions"]);
    let queue = env.navak(&["queue", short]);
    let resume = env.navak(&["queue", short, "resume"]);
    wait_item(&client, &session.id, second.id, QueueStatus::Done).await;
    let after = client.session_runtime(session.id.clone()).await.unwrap();

    assert!(
        runtime.queue_paused && !after.queue_paused,
        "{runtime:?} {after:?}"
    );
    for output in [&sessions, &queue, &resume] {
        assert!(output.status.success(), "{}", stderr(output));
    }
    assert!(
        stdout(&sessions).contains("(paused)"),
        "{}",
        stdout(&sessions)
    );
    assert!(
        stdout(&queue).contains("the queue is paused"),
        "{}",
        stdout(&queue)
    );
    assert_eq!(env.delivered(), ["sleep:30 first", "second"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn autostart_should_turn_on_report_and_turn_off_under_the_test_value_name() {
    let env = TestEnv::new("autostart");
    let value = format!("NavakTest-{}", std::process::id());
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = navak_win::autostart::disable(&self.0);
        }
    }
    let _cleanup = Cleanup(value.clone());

    let before = env.navak_with_value(&["engine", "autostart", "status"], &value);
    let on = env.navak_with_value(&["engine", "autostart", "on"], &value);
    let registered = navak_win::autostart::is_enabled(&value).unwrap();
    let status = env.navak_with_value(&["engine", "autostart", "status"], &value);
    let off = env.navak_with_value(&["engine", "autostart", "off"], &value);
    let removed = navak_win::autostart::is_enabled(&value).unwrap();

    assert_eq!(stdout(&before).trim(), "autostart off");
    assert!(on.status.success(), "{}", stderr(&on));
    assert!(
        registered
            .as_deref()
            .is_some_and(|line| line.contains("navak-engine") && line.ends_with("--detach")),
        "{registered:?}"
    );
    assert!(
        stdout(&status).starts_with("autostart on: "),
        "{}",
        stdout(&status)
    );
    assert_eq!((off.status.success(), removed), (true, None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_engine_should_upgrade_a_v2_configuration_and_start() {
    let mut env = TestEnv::new("config-v2");
    let fake = env.fake.display().to_string();
    std::fs::write(
        env.config_path(),
        format!(
            "schema_version = 2\n[claude]\npath = '{fake}'\n[sessions]\nmax_live = 2\n\
             [search]\nenabled = false\n"
        ),
    )
    .unwrap();

    env.start_engine().await;
    let status = env.client().await.status().await.unwrap();
    let rewritten = std::fs::read_to_string(env.config_path()).unwrap();

    assert_eq!(
        (status.max_interactive, status.max_background),
        (Some(2), Some(2))
    );
    assert!(
        rewritten.contains(&format!(
            "schema_version = {}",
            navak_core::config::CURRENT_SCHEMA
        )),
        "{rewritten}"
    );
    assert!(
        env.config_path()
            .with_file_name("config.toml.bak-v2")
            .is_file()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_agent_cli_should_not_stop_the_engine_and_sessions_should_fail_clearly() {
    let mut env = TestEnv::new("no-cli");
    let missing = env.home().join("missing-claude.exe");
    std::fs::write(
        env.config_path(),
        format!(
            "schema_version = 4\n[claude]\npath = '{}'\n[history]\nrescan_minutes = 0\nprojects_dir = '{}'\n[search]\nenabled = false\n[notifications]\nenabled = false\n",
            missing.display(),
            env.home().display()
        ),
    )
    .unwrap();

    env.start_engine().await;
    let client = env.client().await;
    let status = client.status().await.unwrap();
    let session = client.create_session(env.new_session()).await.unwrap();
    client.send(session.id.clone(), "hi", false).await.unwrap();
    let failed = wait_state(&client, &session.id, SessionState::Failed).await;

    let problem = status
        .agent_cli
        .and_then(|cli| cli.problem)
        .unwrap_or_default();
    assert!(problem.contains("missing-claude.exe"), "{problem}");
    assert!(
        failed
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("missing-claude.exe")),
        "{:?}",
        failed.last_error
    );
}

/// The library runs in-process too, which is how a future window or a test
/// can host the engine without a second process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_in_process_engine_should_serve_and_stop_on_request() {
    let env = TestEnv::new("in-process");
    let config = navak_core::config::Config::load(&env.config_path()).unwrap();
    let engine = navak_engine::Engine::bind(navak_engine::EngineOptions {
        paths: navak_core::paths::Paths::under(env.home()),
        config,
        pipe_name: env.pipe.clone(),
    })
    .await
    .unwrap();
    let stop = engine.shutdown_handle();
    let running = tokio::spawn(engine.run(std::future::pending()));

    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let sent = client
        .send(session.id.clone(), "in process", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    stop.shutdown();
    let result = tokio::time::timeout(Duration::from_secs(30), running)
        .await
        .unwrap()
        .unwrap();

    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        env.wait_no_fake(Duration::from_secs(5)).await,
        Vec::<u32>::new()
    );
}

/// A send repeated under the same client message id after the answer was
/// lost and the client reconnected queues the message once; the same id
/// with another text is a conflict, and an id of the wrong form is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_send_should_reach_the_agent_once_across_a_reconnect() {
    use navak_core::model::DeliveryMode::AfterTurn;
    let mut env = TestEnv::new("send-once");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let id = "6a1f0c2e-3b4d-4e5f-8a9b-0c1d2e3f4a5b";

    let first = client
        .send_once(session.id.clone(), "hello", AfterTurn, Vec::new(), id)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.item.id, QueueStatus::Done).await;
    drop(client);
    let client = env.client().await;
    let again = client
        .send_once(session.id.clone(), "hello", AfterTurn, Vec::new(), id)
        .await
        .unwrap();
    let other = client
        .send_once(session.id.clone(), "changed", AfterTurn, Vec::new(), id)
        .await;
    let bad = client
        .send_once(
            session.id.clone(),
            "hello",
            AfterTurn,
            Vec::new(),
            "no spaces",
        )
        .await;
    let queue = client.queue(session.id.clone()).await.unwrap();

    let code = |result: Result<navak_ipc::SentItem, navak_ipc::ClientError>| match result {
        Err(navak_ipc::ClientError::Rpc(rpc)) => Some(rpc.code),
        _ => None,
    };
    assert_eq!(
        (
            first.already_accepted,
            again.already_accepted,
            again.item.id,
            again.item.status,
            code(other),
            code(bad),
            queue.len(),
            env.delivered()
                .iter()
                .filter(|text| text.contains("hello"))
                .count(),
        ),
        (
            false,
            true,
            first.item.id,
            QueueStatus::Done,
            Some(ErrorCode::Conflict),
            Some(ErrorCode::BadRequest),
            1,
            1
        )
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn navak_send_with_an_id_should_say_when_the_message_was_already_accepted() {
    let mut env = TestEnv::new("cli-send-once");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let args = ["send", session.id.as_str(), "--id", "cli-1", "hello"];

    let first = env.navak(&args);
    let again = env.navak(&args);

    assert!(first.status.success(), "{}", stderr(&first));
    assert!(
        !stdout(&first).contains("already accepted") && stdout(&again).contains("already accepted"),
        "{} / {}",
        stdout(&first),
        stdout(&again)
    );
}

/// Protocol 1.14: `engine.prepare_update` lets the running turn finish,
/// starts nothing new, saves the queue and exits; a new engine finds the
/// sessions and the queue as they were and sends nothing on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepare_update_should_keep_the_queue_for_the_next_engine_and_send_nothing_twice() {
    let mut env = TestEnv::new("prepare-update");
    let engine = env.start_engine().await;
    let client = env.client().await;
    let other = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let first = client
        .send(session.id.clone(), "sleep:2 first", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Sending).await;
    let second = client
        .send(session.id.clone(), "second", false)
        .await
        .unwrap();
    let third = client
        .send(session.id.clone(), "third", false)
        .await
        .unwrap();

    let asked = client.prepare_update(Some(Duration::from_secs(20)));
    // A second call while the first one waits for the turn.
    let again = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let refused = other.send(session.id.clone(), "late", false).await;
        (other.prepare_update(None).await, refused)
    };
    let (ready, (ready_again, refused)) = tokio::join!(asked, again);
    drop((client, other));
    let exit = env.wait_engine_exit(engine).await;
    let left = env.wait_no_fake(Duration::from_secs(5)).await;
    let log = std::fs::read_dir(env.home().join("data").join("logs"))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap_or_default())
        .collect::<String>();

    let ready = ready.unwrap();
    assert_eq!(ready, navak_ipc::UpdateReady::default());
    assert_eq!(ready_again.unwrap(), ready);
    assert!(
        matches!(&refused, Err(navak_ipc::ClientError::Rpc(err)) if err.code == ErrorCode::Unavailable),
        "{refused:?}"
    );
    assert_eq!((exit.code(), left), (Some(0), Vec::<u32>::new()));
    assert!(log.contains("reason=\"update\""), "no reason in the log");

    env.start_engine().await;
    let client = env.client().await;
    let after = client.session(session.id.clone()).await.unwrap();
    let statuses = |items: &[navak_core::model::QueueItem]| {
        items.iter().map(|i| (i.id, i.status)).collect::<Vec<_>>()
    };
    let queue = client.queue(session.id.clone()).await.unwrap();
    // Nothing goes out on its own after the restart.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let later = client.queue(session.id.clone()).await.unwrap();
    let expected = vec![
        (first.id, QueueStatus::Done),
        (second.id, QueueStatus::Queued),
        (third.id, QueueStatus::Queued),
    ];
    assert_eq!(
        (after.state, statuses(&queue), statuses(&later)),
        (SessionState::Asleep, expected.clone(), expected)
    );
    assert_eq!(env.delivered(), ["sleep:2 first"]);

    // The next message sends the rest in order, each once.
    client
        .send(session.id.clone(), "fourth", false)
        .await
        .unwrap();
    for queued in [&second, &third] {
        wait_item(&client, &session.id, queued.id, QueueStatus::Done).await;
    }
    eventually("the new message to be answered", || async {
        let queue = client.queue(session.id.clone()).await.unwrap();
        queue
            .iter()
            .all(|i| i.status == QueueStatus::Done)
            .then_some(())
    })
    .await;
    assert_eq!(
        env.delivered(),
        ["sleep:2 first", "second", "third", "fourth"]
    );
}

/// A turn that outlasts the wait is stopped and named in the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepare_update_should_stop_a_turn_that_outlasts_the_wait_and_name_it() {
    let mut env = TestEnv::new("prepare-update-cut");
    let engine = env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let long = client
        .send(session.id.clone(), "sleep:60 long", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, long.id, QueueStatus::Sending).await;

    let ready = client
        .prepare_update(Some(Duration::from_millis(300)))
        .await
        .unwrap();
    drop(client);
    let exit = env.wait_engine_exit(engine).await;

    assert_eq!(ready.interrupted, std::slice::from_ref(&session.id));
    assert!(ready.not_asleep.is_empty(), "{ready:?}");
    assert_eq!(exit.code(), Some(0));
    let db = navak_store::Db::open(env.db_path()).unwrap();
    assert_eq!(
        db.queue_item(long.id).unwrap().status,
        QueueStatus::Interrupted
    );
}

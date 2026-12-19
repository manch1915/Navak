//! The queue and the switches of the message composer, end to end with the
//! fake agent: steering a waiting message, stopping a turn with the queue
//! going on, changing settings of a live and of a sleeping session, and the
//! model list.

use crate::common;

use common::{TestEnv, item, next_event, wait_item, wait_state};
use navak_core::model::{
    AgentKind, DeliveryMode, InterruptState, QueueStatus, SessionSettings, SessionState,
    SettingApplied,
};
use navak_ipc::{Event, ModelsSource};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steered_message_should_go_into_the_running_turn_ahead_of_the_queue() {
    let mut env = TestEnv::new("switches-steer");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();

    let first = client
        .send(session.id.clone(), "sleep:2 first", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Sending).await;
    let later = client
        .send(session.id.clone(), "later", false)
        .await
        .unwrap();
    let urgent = client
        .send(session.id.clone(), "urgent", false)
        .await
        .unwrap();
    let steered = client.steer_queued(urgent.id).await.unwrap();
    let again = client.steer_queued(urgent.id).await;
    wait_item(&client, &session.id, later.id, QueueStatus::Done).await;
    let urgent_done = item(&client, &session.id, urgent.id).await;

    assert_eq!(
        (steered.status, steered.delivery),
        (QueueStatus::Sending, DeliveryMode::Steer)
    );
    assert!(
        matches!(&again, Err(navak_ipc::ClientError::Rpc(err)) if err.code == navak_ipc::ErrorCode::Conflict),
        "{again:?}"
    );
    assert!(urgent_done.delivered_at.is_some() && urgent_done.taken_at.is_some());
    assert_eq!(env.delivered(), ["sleep:2 first", "urgent", "later"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_that_keeps_the_queue_going_should_be_confirmed_and_send_the_next_message() {
    let mut env = TestEnv::new("switches-stop");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();

    let long = client
        .send(session.id.clone(), "sleep:30 long", false)
        .await
        .unwrap();
    let next = client
        .send(session.id.clone(), "next", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, long.id, QueueStatus::Sending).await;
    client
        .interrupt_with(session.id.clone(), true)
        .await
        .unwrap();
    let mut seen = Vec::new();
    let mut states = Vec::new();
    while states.len() < 2 {
        states.push(
            next_event(&mut events, &mut seen, |event| match event {
                Event::SessionInterrupt { state, .. } => Some(*state),
                _ => None,
            })
            .await,
        );
    }
    wait_item(&client, &session.id, next.id, QueueStatus::Done).await;
    let runtime = client.session_runtime(session.id.clone()).await.unwrap();

    assert_eq!(
        states,
        [InterruptState::Requested, InterruptState::Confirmed]
    );
    assert!(!runtime.queue_paused);
    assert_eq!(env.delivered(), ["sleep:30 long", "next"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_should_reach_a_live_agent_now_and_a_sleeping_one_at_its_next_start() {
    let mut env = TestEnv::new("switches-configure");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let first = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Done).await;
    wait_state(&client, &session.id, SessionState::Idle).await;

    let live = client
        .configure(
            session.id.clone(),
            SessionSettings {
                model: Some("fake-small".to_owned()),
                effort: Some("high".to_owned()),
                permission_mode: Some("plan".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    client.sleep(session.id.clone()).await.unwrap();
    let asleep = client
        .configure(
            session.id.clone(),
            SessionSettings {
                model: Some("fake-old".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    let second = client
        .send(session.id.clone(), "again", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, second.id, QueueStatus::Done).await;
    let refused = client
        .configure(
            session.id.clone(),
            SessionSettings {
                effort: Some("extreme".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await;

    assert_eq!(
        (
            live.applied.model,
            live.applied.effort,
            live.applied.permission_mode
        ),
        (
            Some(SettingApplied::Now),
            Some(SettingApplied::Now),
            Some(SettingApplied::Now)
        )
    );
    assert_eq!(
        (
            live.session.model.as_deref(),
            live.session.permission_mode.as_deref()
        ),
        (Some("fake-small"), Some("plan"))
    );
    assert_eq!(asleep.applied.model, Some(SettingApplied::NextStart));
    let log = env.fake_log();
    // Asked for together, so in no particular order.
    let mut controls: Vec<_> = log.iter().filter(|l| l.starts_with("control ")).collect();
    controls.sort();
    assert_eq!(
        controls,
        [
            r#"control apply_flag_settings {"effortLevel":"high"}"#,
            r#"control set_model "fake-small""#,
            r#"control set_permission_mode "plan""#,
        ]
    );
    let second_start = log
        .iter()
        .filter(|l| l.starts_with("start "))
        .nth(1)
        .unwrap();
    assert!(
        second_start.contains(r#""--model","fake-old""#)
            && second_start.contains(r#""--effort","high""#)
            && second_start.contains(r#""--permission-mode","plan""#),
        "{second_start}"
    );
    assert!(
        matches!(&refused, Err(navak_ipc::ClientError::Rpc(err)) if err.code == navak_ipc::ErrorCode::BadRequest),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_model_list_should_come_from_the_cli_once() {
    let mut env = TestEnv::new("switches-models");
    env.start_engine().await;
    let client = env.client().await;

    let first = client.models(AgentKind::Claude).await.unwrap();
    let second = client.models(AgentKind::Claude).await.unwrap();
    let codex = client.models(AgentKind::Codex).await.unwrap();

    let values: Vec<_> = first
        .models
        .iter()
        .map(|m| (m.value.as_str(), m.effort_levels.len()))
        .collect();
    assert_eq!(first.source, ModelsSource::Cli);
    assert_eq!(values, [("fake-small", 2), ("fake-old", 0)]);
    assert_eq!(second, first);
    assert!(codex.models.is_empty());
    let asked = env
        .fake_log()
        .iter()
        .filter(|l| l.starts_with("control initialize"))
        .count();
    assert_eq!(asked, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_console_client_should_list_models_and_change_settings() {
    let mut env = TestEnv::new("switches-cli");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();

    let models = env.navak(&["models"]);
    let configured = env.navak(&[
        "configure",
        &session.id.0,
        "--model",
        "fake-small",
        "--mode",
        "plan",
    ]);
    let nothing = env.navak(&["configure", &session.id.0]);

    assert!(
        common::stdout(&models).contains("fake-small  Fake Small  effort: low, high"),
        "{}",
        common::stdout(&models)
    );
    assert_eq!(
        common::stdout(&configured),
        "model: from the next start of the session\nmode: from the next start of the session\n"
    );
    assert!(!nothing.status.success());
    let stored = client.session(session.id.clone()).await.unwrap();
    assert_eq!(
        (stored.model.as_deref(), stored.permission_mode.as_deref()),
        (Some("fake-small"), Some("plan"))
    );
}

/// Changes how the fake agent of `env` answers control requests.
fn fake_mode(env: &TestEnv, mode: &str, text: &str) -> std::io::Result<()> {
    std::fs::write(format!("{}.{mode}", env.fake.display()), text)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_that_never_answers_should_still_give_the_built_in_list_inside_a_client_call() {
    let mut env = TestEnv::new("switches-models-mute");
    fake_mode(&env, "mute", "").unwrap();
    env.start_engine().await;
    let client = env.client().await;

    let started = std::time::Instant::now();
    let first = client.models(AgentKind::Claude).await;
    let waited = started.elapsed();
    let second = client.models(AgentKind::Claude).await;
    let left = env.wait_no_fake(std::time::Duration::from_secs(10)).await;

    let first = first.unwrap();
    assert_eq!(first.source, ModelsSource::BuiltIn);
    assert!(
        waited < std::time::Duration::from_secs(20),
        "took {waited:?}"
    );
    assert_eq!(second.unwrap(), first);
    let asked = env
        .fake_log()
        .iter()
        .filter(|l| l.starts_with("control initialize"))
        .count();
    assert_eq!(asked, 1, "a failed attempt was repeated at once");
    assert!(
        left.is_empty(),
        "the asking process is still running: {left:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_model_list_should_be_asked_without_settings_files_or_mcp_servers() {
    let mut env = TestEnv::new("switches-models-bare");
    env.start_engine().await;
    let client = env.client().await;

    client.models(AgentKind::Claude).await.unwrap();

    let log = env.fake_log();
    let start = log.iter().find(|l| l.starts_with("start ")).unwrap();
    assert!(
        start.contains(r#""--setting-sources","""#) && start.contains(r#""--strict-mcp-config""#),
        "{start}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_setting_should_leave_the_agents_words_out_of_the_log() {
    let mut env = TestEnv::new("switches-refused");
    fake_mode(
        &env,
        "refuse",
        r"cannot switch while C:\Users\private-person\notes.txt is open",
    )
    .unwrap();
    let engine = env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let first = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Done).await;
    wait_state(&client, &session.id, SessionState::Idle).await;

    let changed = client
        .configure(
            session.id.clone(),
            SessionSettings {
                model: Some("fake-small".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(changed.applied.model, Some(SettingApplied::NextStart));
    // File logging is asynchronous. A clean engine shutdown flushes the writer.
    client.shutdown_engine().await.unwrap();
    assert!(env.wait_engine_exit(engine).await.success());
    let log = std::fs::read_dir(env.home().join("data").join("logs"))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect::<String>();
    assert!(
        log.contains("a live setting change did not take"),
        "the refusal was not logged at all"
    );
    assert!(
        !log.contains("private-person"),
        "the agent's words reached the log"
    );
}

#[test]
fn a_console_client_older_than_its_source_should_not_be_tested() {
    let dir = tempfile::tempdir().unwrap();
    let cli = dir.path().join("navak.exe");
    std::fs::write(&cli, b"built earlier").unwrap();
    let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&cli)
        .unwrap()
        .set_modified(hour_ago)
        .unwrap();
    let source = dir.path().join("src");
    std::fs::create_dir_all(source.join("nested")).unwrap();
    std::fs::write(source.join("nested").join("main.rs"), "fn main() {}").unwrap();

    let checked = common::checked_cli(&cli, &[source]);

    assert!(
        checked
            .as_ref()
            .is_err_and(|problem| problem.contains("cargo build")),
        "{checked:?}"
    );
}

/// Protocol 1.14: what the live process runs with is readable beside the
/// stored settings, in the answer of `sessions.get` and in `session.updated`,
/// and the two agree again once the process restarts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mode_the_live_process_refused_should_be_shown_beside_the_stored_one() {
    let mut env = TestEnv::new("switches-live");
    fake_mode(&env, "refuse", "not now").unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let first = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, first.id, QueueStatus::Done).await;
    wait_state(&client, &session.id, SessionState::Idle).await;

    let changed = client
        .configure(
            session.id.clone(),
            SessionSettings {
                permission_mode: Some("plan".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    let mut seen = Vec::new();
    let announced = next_event(&mut events, &mut seen, |event| match event {
        Event::SessionUpdated {
            session: row,
            live_settings,
        } if row.permission_mode.as_deref() == Some("plan") => Some(live_settings.clone()),
        _ => None,
    })
    .await;
    let read = client.session_view(session.id.clone()).await.unwrap();
    let shown = env.navak(&["settings", &session.id.as_str()[..8]]);

    client.sleep(session.id.clone()).await.unwrap();
    let asleep = client.session_view(session.id.clone()).await.unwrap();
    let second = client
        .send(session.id.clone(), "again", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, second.id, QueueStatus::Done).await;
    let woken = client.session_view(session.id.clone()).await.unwrap();

    assert_eq!(
        changed.applied.permission_mode,
        Some(SettingApplied::NextStart)
    );
    // Stored `plan`, while the process still runs under its default mode.
    let live = read
        .live_settings
        .expect("a live process reports its settings");
    assert_eq!(
        (
            read.session.permission_mode.as_deref(),
            live.settings.permission_mode.as_deref()
        ),
        (Some("plan"), None)
    );
    assert_eq!(announced, Some(live));
    let text = String::from_utf8_lossy(&shown.stdout);
    assert!(
        text.contains("mode         plan                 (default)"),
        "{text}"
    );
    assert_eq!(asleep.live_settings, None);
    let woken_live = woken
        .live_settings
        .expect("the new process reports its settings");
    assert_eq!(woken_live.settings.permission_mode.as_deref(), Some("plan"));
    assert!(woken_live.unconfirmed.is_empty());
}

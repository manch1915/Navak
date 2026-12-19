//! Subscription limits through a real engine and `fake_codex`: what a turn reports is
//! shown by `limits.get` and `navak limits`, and is still known after a restart.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::path::PathBuf;
use std::time::Duration;

use common::{TestEnv, engine_exe, eventually, next_event, stderr, stdout, wait_item};
use navak_core::limits::{LimitState, LimitWindow};
use navak_core::model::{AgentKind, QueueStatus};
use navak_store::Db;

/// `fake_codex.exe`, copied into the test's home so its log is its own.
fn fake_codex(env: &TestEnv) -> PathBuf {
    let built = engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_codex.exe");
    assert!(
        built.is_file(),
        "{} is missing; `cargo build -p navak-sessions --examples` builds it",
        built.display()
    );
    let copy = env.home().join("codex-fake.exe");
    std::fs::copy(&built, &copy).unwrap();
    copy
}

fn five_hour(view: &navak_ipc::LimitsView) -> Option<(AgentKind, Option<f64>, LimitState, bool)> {
    let account = view.accounts.iter().find(|a| a.agent == AgentKind::Codex)?;
    let window = account
        .windows
        .iter()
        .find(|w| w.window == LimitWindow::FiveHour)?;
    Some((
        account.agent,
        window.used,
        account.state,
        account.queue_held,
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limits_a_turn_reports_should_be_shown_and_survive_a_restart() {
    let mut env = TestEnv::new("limits");
    let fake = fake_codex(&env);
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        fake.display().to_string(),
    ));
    let engine = env.start_engine().await;
    let client = env.client().await;
    let before = client.limits_get().await.unwrap();

    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    let session = client.create_session(new).await.unwrap();
    let sent = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    let shown = eventually("the limits to be known", || async {
        five_hour(&client.limits_get().await.unwrap())
    })
    .await;
    let runtime = client.session_runtime(session.id.clone()).await.unwrap();
    let printed = env.navak(&["limits"]);
    let db = env.db_path();
    eventually("the limits to be stored", || async {
        let db = Db::open(&db).unwrap();
        (!db.limits().unwrap().is_empty()).then_some(())
    })
    .await;
    drop(client);
    env.kill_engine(engine);
    let _ = env.wait_no_fake(Duration::from_secs(10)).await;
    env.start_engine().await;
    let client = env.client().await;
    let after_restart = five_hour(&client.limits_get().await.unwrap());

    assert_eq!(
        (
            before.accounts.len(),
            before.warn_percent,
            before.pause_percent
        ),
        (0, 80, 95)
    );
    assert_eq!(
        shown,
        (AgentKind::Codex, Some(0.25), LimitState::Normal, false)
    );
    assert!(!runtime.limit_paused);
    assert!(printed.status.success(), "{}", stderr(&printed));
    assert!(
        stdout(&printed).contains("codex: normal") && stdout(&printed).contains("25%"),
        "{}",
        stdout(&printed)
    );
    assert_eq!(after_restart, Some(shown));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limit_hold_should_reach_a_watched_session_with_nothing_going_on() {
    let mut env = TestEnv::new("limits-idle");
    let fake = fake_codex(&env);
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        fake.display().to_string(),
    ));
    // The fake reports a five-hour window at 25%: past these thresholds it holds the queue.
    let config = env.config_path();
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("[limits]\nwarn_percent = 10\npause_percent = 20\n");
    std::fs::write(&config, text).unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let watcher = env.client().await;
    let mut codex = env.new_session();
    codex.agent = AgentKind::Codex;
    let busy = client.create_session(codex.clone()).await.unwrap();
    let idle = client.create_session(codex).await.unwrap();
    let other = client.create_session(env.new_session()).await.unwrap();
    let mut events = watcher.events();
    watcher.subscribe(Some(idle.id.clone())).await.unwrap();
    watcher.subscribe(Some(other.id.clone())).await.unwrap();

    let sent = client.send(busy.id.clone(), "hello", false).await.unwrap();
    wait_item(&client, &busy.id, sent.id, QueueStatus::Done).await;
    let mut seen = Vec::new();
    let announced = next_event(&mut events, &mut seen, |event| match event {
        navak_ipc::Event::SessionRuntime {
            session_id,
            limit_paused: true,
            limit_hold,
            ..
        } if *session_id == idle.id => Some(*limit_hold),
        _ => None,
    })
    .await;
    let read = client.session_runtime(idle.id.clone()).await.unwrap();

    let expected = Some(navak_ipc::LimitHold {
        agent: AgentKind::Codex,
        // The reset the fake reports, plus the margin after it.
        resume_at: Some(1_900_000_000_000 + 60_000),
    });
    assert_eq!(announced, expected);
    assert_eq!((read.limit_paused, read.limit_hold), (true, expected));
    assert!(
        !seen.iter().any(|event| matches!(
            event,
            navak_ipc::Event::SessionRuntime { session_id, .. } if *session_id == other.id
        )),
        "a session of another agent heard of the hold: {seen:?}"
    );
}

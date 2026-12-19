//! Codex sessions through a real engine, against `fake_codex` (an example
//! of `navak-sessions` that speaks the recorded `codex app-server`
//! protocol), named to the engine with `NAVAK_CODEX`.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::path::PathBuf;

use common::{TestEnv, engine_exe, wait_item, wait_state};
use navak_core::event::AgentEvent;
use navak_core::model::{AgentKind, QueueStatus, SessionState};
use navak_ipc::ModelsSource;

/// `fake_codex.exe`, copied into the test's home so its log is its own.
fn fake_codex(env: &TestEnv) -> PathBuf {
    let built = engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_codex.exe");
    assert!(
        built.is_file(),
        "{} is missing; `cargo test --workspace` builds it (or `cargo build -p navak-sessions --examples`)",
        built.display()
    );
    let copy = env.home().join("codex-fake.exe");
    std::fs::copy(&built, &copy).unwrap();
    copy
}

fn texts(page: &navak_ipc::TranscriptPage) -> Vec<String> {
    page.items
        .iter()
        .filter_map(|item| match &item.event {
            AgentEvent::UserMessage { text, .. } => Some(format!("user: {text}")),
            AgentEvent::AssistantMessage { blocks, .. } => Some(format!("agent: {blocks:?}")),
            _ => None,
        })
        .collect()
}

/// What `agents.list` says about Codex's CLI.
async fn codex_cli(client: &navak_ipc::Client) -> (Option<bool>, Option<navak_ipc::CliProblem>) {
    let agents = client.agents().await.unwrap();
    let codex = agents
        .into_iter()
        .find(|info| info.agent == AgentKind::Codex)
        .unwrap();
    (codex.cli_found, codex.cli_problem)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_list_should_say_whether_codex_is_there_and_modes_list_its_presets() {
    let mut env = TestEnv::new("codex-agents");
    env.start_engine().await;
    let client = env.client().await;

    // The test environment names a `codex.exe` that does not exist.
    let missing = codex_cli(&client).await;
    let fake = fake_codex(&env);
    std::fs::copy(&fake, env.home().join("no-codex.exe")).unwrap();
    let installed = codex_cli(&client).await;
    let modes = client.modes(AgentKind::Codex).await.unwrap();
    let claude_modes = client.modes(AgentKind::Claude).await.unwrap();

    assert_eq!(
        (missing, installed),
        (
            (
                Some(false),
                Some(navak_ipc::CliProblem::ConfiguredPathMissing)
            ),
            (Some(true), None)
        )
    );
    assert_eq!(
        modes
            .modes
            .iter()
            .map(|m| (m.name.as_str(), m.danger, m.default))
            .collect::<Vec<_>>(),
        [
            ("read-only", navak_core::model::ModeDanger::Safe, false),
            ("auto", navak_core::model::ModeDanger::Elevated, true),
            (
                "full-access",
                navak_core::model::ModeDanger::Dangerous,
                false
            ),
        ]
    );
    assert_eq!(
        claude_modes
            .modes
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>(),
        [
            "plan",
            "default",
            "acceptEdits",
            "auto",
            "bypassPermissions"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_session_should_run_and_show_its_feed_awake_and_asleep() {
    let mut env = TestEnv::new("codex-feed");
    let fake = fake_codex(&env);
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        fake.display().to_string(),
    ));
    env.start_engine().await;
    let client = env.client().await;

    let models = client.models(AgentKind::Codex).await.unwrap();
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    let session = client.create_session(new).await.unwrap();
    let sent = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    wait_state(&client, &session.id, SessionState::Idle).await;
    let awake = client
        .transcript(session.id.clone(), None, 50)
        .await
        .unwrap();
    client.sleep(session.id.clone()).await.unwrap();
    wait_state(&client, &session.id, SessionState::Asleep).await;
    let asleep = client
        .transcript(session.id.clone(), None, 50)
        .await
        .unwrap();
    let older = client
        .transcript(session.id.clone(), None, 1)
        .await
        .unwrap();
    let start = client
        .transcript(session.id.clone(), older.next_cursor.clone(), 1)
        .await
        .unwrap();
    let bad = client
        .transcript(session.id.clone(), Some("b12-00".to_owned()), 1)
        .await;

    assert_eq!(models.source, ModelsSource::Cli);
    let values: Vec<_> = models.models.iter().map(|m| m.value.as_str()).collect();
    assert_eq!(values, ["fake-model"]);
    assert_eq!(texts(&awake), texts(&asleep));
    assert_eq!(texts(&asleep).len(), 2, "{asleep:?}");
    assert!(texts(&asleep)[0].starts_with("user: hello"));
    assert!(
        older
            .next_cursor
            .as_deref()
            .is_some_and(|c| c.starts_with('c')),
        "{older:?}"
    );
    assert_eq!(texts(&start), [texts(&asleep)[0].clone()]);
    assert_eq!(start.next_cursor, None);
    assert!(bad.is_err(), "{bad:?}");
}

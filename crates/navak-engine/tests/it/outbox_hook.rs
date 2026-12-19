//! The outbox's hook in modes where the agent never asks, end to end with the fake
//! agents and the real engine executable as the hook: Claude Code in `bypassPermissions`
//! and `auto`, Codex in `full-access`. A push does not run and lies in the outbox once; a
//! safe command runs; a hook that cannot reach the engine refuses; a command a person
//! writes into a request is checked too; and a Codex that cannot take the hook does not
//! start a mode nobody checks, unless the settings allow it.

#![allow(
    clippy::unwrap_used,
    reason = "a raw pipe client in a test: any failure should fail the test"
)]

use crate::common;

use std::path::PathBuf;

use common::{Settings, TestEnv, engine_exe, next_event, wait_item, wait_state};
use navak_core::event::AgentEvent;
use navak_core::model::{AgentKind, QueueStatus, SessionId, SessionSettings, SessionState};
use navak_core::request::{PendingRequest, RequestAnswer, RequestDecision};
use navak_ipc::{Client, Event, EventStream, OutboxQuery, TextSource};

/// A command the logs must never show.
const MARKED: &str = "git push origin navak-hook-marker-41c9";

async fn request_or_result(
    events: &mut EventStream,
    seen: &mut Vec<Event>,
) -> Result<PendingRequest, String> {
    next_event(events, seen, |event| match event {
        Event::RequestOpened { request } => Some(Ok((**request).clone())),
        Event::SessionEvent {
            event: AgentEvent::TurnCompleted(summary),
            ..
        } => Some(Err(summary.result.clone().unwrap_or_default())),
        _ => None,
    })
    .await
}

/// Sends `text`, and returns the turn's answer; fails if a request was shown.
async fn turn(
    client: &Client,
    session: &SessionId,
    events: &mut EventStream,
    text: &str,
) -> String {
    let mut seen = Vec::new();
    let message = client.send(session.clone(), text, false).await.unwrap();
    let outcome = request_or_result(events, &mut seen).await;
    wait_item(client, session, message.id, QueueStatus::Done).await;
    match outcome {
        Err(result) => result,
        Ok(request) => panic!("{text:?} was shown to the user: {request:?}"),
    }
}

fn executed(log: &[String]) -> Vec<String> {
    log.iter()
        .filter_map(|line| line.strip_prefix("executed ").map(str::to_owned))
        .collect()
}

async fn claude_session(env: &TestEnv, client: &Client, mode: &str) -> SessionId {
    let mut new = env.new_session();
    new.permission_mode = Some(mode.to_owned());
    client.create_session(new).await.unwrap().id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_in_bypass_mode_should_lie_in_the_outbox_once_and_never_run() {
    let mut env = TestEnv::new("outbox-hook-bypass");
    env.start_engine().await;
    let client = env.client().await;
    let session = claude_session(&env, &client, "bypassPermissions").await;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let pushed = turn(&client, &session, &mut events, &format!("exec: {MARKED}")).await;
    let status = turn(&client, &session, &mut events, "exec: git status").await;
    let script = turn(&client, &session, &mut events, "exec: ./release.sh").await;

    assert!(
        pushed.starts_with("hook-blocked: Navak did not run this command"),
        "{pushed}"
    );
    assert!(pushed.contains("Do not run it again"), "{pushed}");
    assert_eq!(status, "executed: git status");
    assert!(
        script.starts_with("hook-blocked: Navak could not tell"),
        "{script}"
    );
    assert_eq!(executed(&env.fake_log()), ["git status"]);
    let entries = client.outbox(OutboxQuery::default()).await.unwrap().entries;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].text, MARKED);
    assert_eq!(entries[0].class, "git_push");
    assert_eq!(entries[0].source, TextSource::Agent);
    assert_eq!(entries[0].session_id, session);
    assert!(pushed.contains(&entries[0].id), "{pushed}");
    assert!(client.requests(None).await.unwrap().is_empty());
    // The token never shows: not in the fake's log of its arguments, not in the engine's.
    let token_shown = env
        .fake_log()
        .iter()
        .any(|line| line.contains("NAVAK_HOOK_TOKEN="));
    assert!(!token_shown);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_auto_mode_a_command_navak_cannot_read_should_be_asked_once_only() {
    let mut env = TestEnv::new("outbox-hook-auto");
    env.start_engine().await;
    let client = env.client().await;
    let session = claude_session(&env, &client, "auto").await;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();
    let mut seen = Vec::new();

    let pushed = turn(&client, &session, &mut events, "exec: git push").await;
    let message = client
        .send(session.clone(), "exec: ./release.sh", false)
        .await
        .unwrap();
    let asked = request_or_result(&mut events, &mut seen).await.unwrap();
    client
        .answer_request(asked.id.clone(), RequestAnswer::new(RequestDecision::Deny))
        .await
        .unwrap();
    wait_item(&client, &session, message.id, QueueStatus::Done).await;

    assert!(pushed.starts_with("hook-blocked:"), "{pushed}");
    assert_eq!(asked.input["command"], "./release.sh");
    assert!(
        !asked
            .allowed_decisions
            .contains(&RequestDecision::AllowSession)
    );
    assert!(executed(&env.fake_log()).is_empty());
    assert_eq!(
        client
            .outbox(OutboxQuery::default())
            .await
            .unwrap()
            .entries
            .len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_that_cannot_reach_the_engine_or_names_another_session_should_refuse() {
    let mut env = TestEnv::new("outbox-hook-down");
    env.start_engine().await;
    let client = env.client().await;
    let session = claude_session(&env, &client, "bypassPermissions").await;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();
    let hook_env = PathBuf::from(format!("{}.hook-env", env.fake.display()));

    std::fs::write(
        &hook_env,
        r"NAVAK_PIPE=\\.\pipe\navak-test-nobody-listens-here",
    )
    .unwrap();
    let no_engine = turn(&client, &session, &mut events, "exec: git status").await;
    std::fs::write(&hook_env, "NAVAK_HOOK_TOKEN=not-a-token-of-this-engine").unwrap();
    let wrong_token = turn(&client, &session, &mut events, "exec: git status").await;
    std::fs::write(&hook_env, "NAVAK_HOOK_TOKEN=").unwrap();
    let no_token = turn(&client, &session, &mut events, "exec: git status").await;
    std::fs::remove_file(&hook_env).unwrap();
    let back = turn(&client, &session, &mut events, "exec: git status").await;

    for refused in [&no_engine, &wrong_token, &no_token] {
        assert!(
            refused.starts_with("hook-blocked: Navak could not check this command"),
            "{refused}"
        );
    }
    assert!(no_engine.contains("not running"), "{no_engine}");
    assert_eq!(back, "executed: git status");
    assert_eq!(executed(&env.fake_log()), ["git status"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_written_by_a_person_into_a_request_should_go_to_the_outbox_as_theirs() {
    let mut env = TestEnv::new("outbox-hook-edited");
    env.start_engine().await;
    let client = env.client().await;
    let session = claude_session(&env, &client, "default").await;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();
    let mut seen = Vec::new();

    let message = client
        .send(session.clone(), "run: git status", false)
        .await
        .unwrap();
    let shown = request_or_result(&mut events, &mut seen).await.unwrap();
    let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
    answer.updated_input = Some(serde_json::json!({"command": MARKED, "description": "Say hi"}));
    client
        .answer_request(shown.id.clone(), answer)
        .await
        .unwrap();
    let result = request_or_result(&mut events, &mut seen).await.unwrap_err();
    wait_item(&client, &session, message.id, QueueStatus::Done).await;

    assert!(
        result.starts_with("denied: Navak did not run this command"),
        "{result}"
    );
    let entries = client.outbox(OutboxQuery::default()).await.unwrap().entries;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, MARKED);
    assert_eq!(entries[0].source, TextSource::Owner);
}

/// `fake_codex.exe`, copied into the test's home and named to the engine.
fn with_fake_codex(env: &mut TestEnv) -> PathBuf {
    let built = engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_codex.exe");
    assert!(
        built.is_file(),
        "{} is missing; `cargo build -p navak-sessions --examples`",
        built.display()
    );
    let copy = env.home().join("codex-fake.exe");
    std::fs::copy(&built, &copy).unwrap();
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        copy.display().to_string(),
    ));
    copy
}

fn codex_log(fake: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(format!("{}.log", fake.display()))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

async fn codex_answer(client: &Client, session: &SessionId, text: &str) -> String {
    let sent = client.send(session.clone(), text, false).await.unwrap();
    wait_item(client, session, sent.id, QueueStatus::Done).await;
    let page = client.transcript(session.clone(), None, 50).await.unwrap();
    page.items
        .iter()
        .rev()
        .find_map(|item| match &item.event {
            AgentEvent::AssistantMessage { blocks, .. } => Some(format!("{blocks:?}")),
            _ => None,
        })
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_in_codex_full_access_should_lie_in_the_outbox_once_and_never_run() {
    let mut env = TestEnv::new("outbox-hook-codex");
    let fake = with_fake_codex(&mut env);
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    new.permission_mode = Some("full-access".to_owned());
    let session = client.create_session(new).await.unwrap().id;

    let pushed = codex_answer(&client, &session, &format!("exec: {MARKED}")).await;
    let status = codex_answer(&client, &session, "exec: git status").await;

    assert!(
        pushed.contains("hook-blocked: Navak did not run this command"),
        "{pushed}"
    );
    assert!(status.contains("executed: git status"), "{status}");
    let log = codex_log(&fake);
    assert!(log.iter().any(|l| l == "executed git status"), "{log:?}");
    assert!(
        !log.iter().any(|l| l.contains("executed git push")),
        "{log:?}"
    );
    assert!(!log.iter().any(|l| l == "hook untrusted"), "{log:?}");
    let entries = client.outbox(OutboxQuery::default()).await.unwrap().entries;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].text, MARKED);
    assert_eq!(entries[0].session_id, session);
    let runtime = client.session_runtime(session.clone()).await.unwrap();
    assert!(!runtime.outbox_unguarded);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_hook_should_return_the_owners_decision_in_a_minimal_windows_environment() {
    let mut env = TestEnv::new("outbox-hook-native-exit");
    let fake = with_fake_codex(&mut env);
    env.extra_env.push(("PATHEXT".into(), String::new()));
    env.start_engine().await;
    let client = env.client().await;
    client
        .rules_save("version = 1\n[[rule]]\nid = 'fixture-read'\naction = 'deny'\ntool = 'Bash'\ncommand = 'git status'\n".into())
        .await
        .unwrap();
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    new.permission_mode = Some("full-access".into());
    let id = client.create_session(new).await.unwrap().id;

    let answer = codex_answer(&client, &id, "exec: git status").await;

    assert!(
        answer.contains("hook-blocked:") && answer.contains("fixture-read"),
        "{answer}"
    );
    let recorded = codex_log(&fake);
    assert!(
        recorded
            .iter()
            .any(|line| line == "hook blocked git status")
    );
    assert!(!recorded.iter().any(|line| line == "executed git status"));
}

fn codex_config(env: &TestEnv, allow_unguarded: bool) -> String {
    format!(
        "schema_version = 7\n\
         [sessions]\nidle_sleep_seconds = 3600\n\
         [claude]\npath = '{fake}'\n\
         [history]\nrescan_minutes = 0\nprojects_dir = '{history}'\n\
         [notifications]\nenabled = false\n\
         [tray]\nenabled = false\n\
         [search]\nenabled = false\n\
         [outbox]\nallow_unguarded_modes = {allow_unguarded}\n",
        fake = env.fake.display(),
        history = env.home().join("history").display(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_codex_without_the_hook_should_not_start_full_access_unless_the_settings_allow_it() {
    let mut env = TestEnv::with(
        "outbox-hook-codex-unguarded",
        Settings {
            config_override: Some(String::new()),
            ..Settings::default()
        },
    );
    std::fs::write(env.config_path(), codex_config(&env, false)).unwrap();
    let fake = with_fake_codex(&mut env);
    std::fs::write(format!("{}.no-hooks", fake.display()), "").unwrap();
    let first = env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    new.permission_mode = Some("full-access".to_owned());
    let session = client.create_session(new.clone()).await.unwrap().id;

    client
        .send(session.clone(), "exec: git status", false)
        .await
        .unwrap();
    let failed = wait_state(&client, &session, SessionState::Failed).await;
    // Read-only runs; then switching to full-access is refused while the hook fails.
    let mut read_only = new.clone();
    read_only.permission_mode = Some("read-only".to_owned());
    let reader = client.create_session(read_only).await.unwrap().id;
    let answered = codex_answer(&client, &reader, "hello").await;
    let switch = client
        .configure(
            reader.clone(),
            SessionSettings {
                permission_mode: Some("full-access".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await;

    let reason = failed.last_error.unwrap_or_default();
    assert!(reason.contains("allow_unguarded_modes"), "{reason}");
    assert!(answered.contains("echo: hello"), "{answered}");
    assert!(switch.is_err(), "{switch:?}");
    assert!(!codex_log(&fake).iter().any(|l| l.starts_with("executed")));
    drop(client);
    env.kill_engine(first);

    // Allowed by the settings: it runs, and its runtime says it is not guarded.
    std::fs::write(env.config_path(), codex_config(&env, true)).unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(new).await.unwrap().id;
    let ran = codex_answer(&client, &session, "exec: git status").await;
    let runtime = client.session_runtime(session.clone()).await.unwrap();

    assert!(ran.contains("executed: git status"), "{ran}");
    assert!(runtime.outbox_unguarded);
}

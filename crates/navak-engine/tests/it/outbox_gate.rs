//! Outward commands an agent asks to run go to the outbox instead of being shown, end
//! to end with the fake agent: the request offers "allow for the session", yet nothing
//! a client can answer lets the push through; written another way (`git -C . push`,
//! `bash -c "git push"`) it is held too; `git status` is shown as before; a command
//! Navak cannot read can only be allowed once; and with the outbox off in the settings,
//! requests are shown as they come.

#![allow(
    clippy::unwrap_used,
    reason = "a raw pipe client in a test: any failure should fail the test"
)]

use crate::common;

use common::{Settings, TestEnv, next_event, wait_item};
use navak_core::event::AgentEvent;
use navak_core::model::{QueueStatus, SessionId};
use navak_core::request::{PendingRequest, RequestAnswer, RequestDecision};
use navak_ipc::{Client, Event, EventStream, OutboxQuery, OutboxState, TextSource};

/// A command the logs must never show.
const MARKED: &str = "git push origin navak-marker-7f3a";

/// The next request opened, or the turn's result when the turn ended without one.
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

async fn result(events: &mut EventStream, seen: &mut Vec<Event>) -> String {
    next_event(events, seen, |event| match event {
        Event::SessionEvent {
            event: AgentEvent::TurnCompleted(summary),
            ..
        } => Some(summary.result.clone().unwrap_or_default()),
        _ => None,
    })
    .await
}

/// Sends `text` and waits for the turn to end without a request; its result.
async fn refused_turn(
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

fn log_text(env: &TestEnv) -> String {
    let mut text = String::new();
    let mut dirs = vec![env.home().join("data")];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "log")
                || path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().contains("log"))
            {
                text.push_str(&String::from_utf8_lossy(&std::fs::read(&path).unwrap()));
            }
        }
    }
    text
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_outward_command_should_go_to_the_outbox_and_never_reach_the_user_or_run() {
    let mut env = TestEnv::new("outbox-gate");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();

    let mut results = Vec::new();
    for command in [MARKED, "git -C . push", r#"bash -c "git push origin fix""#] {
        results.push(
            refused_turn(
                &client,
                &session.id,
                &mut events,
                &format!("run: {command}"),
            )
            .await,
        );
    }

    for result in &results {
        assert!(
            result.starts_with("denied: Navak did not run this command"),
            "{result}"
        );
        assert!(!result.contains("allowed"), "{result}");
    }
    // A plain push is held; one written with more around it is refused, never held, and
    // the agent is told how to write it.
    assert!(results[0].contains("Do not run it again"), "{}", results[0]);
    for result in &results[1..] {
        assert!(result.contains("Run anything else"), "{result}");
    }
    assert!(client.requests(None).await.unwrap().is_empty());
    let entries = client.outbox(OutboxQuery::default()).await.unwrap().entries;
    let mut texts: Vec<&str> = entries.iter().map(|e| e.text.as_str()).collect();
    texts.reverse();
    assert_eq!(texts, [MARKED]);
    let work = env.work.display().to_string();
    for entry in &entries {
        assert_eq!(entry.state, OutboxState::Pending);
        assert_eq!(entry.class, "git_push");
        assert_eq!(entry.source, TextSource::Agent);
        assert_eq!(entry.cwd.as_deref(), Some(work.as_str()));
        assert_eq!(entry.session_id, session.id);
    }
    // The agent's answers name the entries; the command itself stays out of the logs.
    assert!(results[0].contains(&entries[0].id), "{}", results[0]);
    let logs = log_text(&env);
    assert!(!logs.is_empty(), "the engine wrote no log");
    assert!(
        !logs.contains("navak-marker-7f3a"),
        "the command reached the log"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_safe_command_should_be_shown_and_one_navak_cannot_read_should_be_allowed_once_only() {
    let mut env = TestEnv::new("outbox-gate-shown");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let mut seen = Vec::new();

    let status = client
        .send(session.id.clone(), "run: git status", false)
        .await
        .unwrap();
    let shown = request_or_result(&mut events, &mut seen).await.unwrap();
    client
        .answer_request(
            shown.id.clone(),
            RequestAnswer::new(RequestDecision::AllowSession),
        )
        .await
        .unwrap();
    let allowed = result(&mut events, &mut seen).await;
    wait_item(&client, &session.id, status.id, QueueStatus::Done).await;

    let script = client
        .send(session.id.clone(), "run: ./release.sh", false)
        .await
        .unwrap();
    let unknown = request_or_result(&mut events, &mut seen).await.unwrap();
    let session_wide = client
        .answer_request(
            unknown.id.clone(),
            RequestAnswer::new(RequestDecision::AllowSession),
        )
        .await;
    client
        .answer_request(
            unknown.id.clone(),
            RequestAnswer::new(RequestDecision::AllowOnce),
        )
        .await
        .unwrap();
    let once = result(&mut events, &mut seen).await;
    wait_item(&client, &session.id, script.id, QueueStatus::Done).await;

    assert_eq!(shown.input["command"], "git status");
    assert!(
        shown
            .allowed_decisions
            .contains(&RequestDecision::AllowSession)
    );
    assert_eq!(shown.suggestions.len(), 1);
    assert_eq!(
        allowed,
        r#"allowed: {"command":"git status","description":"Say hi"}"#
    );
    assert_eq!(
        unknown.allowed_decisions,
        [
            RequestDecision::AllowOnce,
            RequestDecision::Deny,
            RequestDecision::Cancel
        ]
    );
    assert!(unknown.suggestions.is_empty());
    assert!(session_wide.is_err(), "{session_wide:?}");
    assert!(once.starts_with("allowed:"), "{once}");
    assert!(
        client
            .outbox(OutboxQuery::default())
            .await
            .unwrap()
            .entries
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_the_outbox_off_an_outward_command_should_be_shown_as_it_comes() {
    let mut env = TestEnv::with(
        "outbox-gate-off",
        Settings {
            config_override: Some(String::new()),
            ..Settings::default()
        },
    );
    // A test's usual settings, with the outbox off.
    let config = format!(
        "schema_version = 7\n\
         [sessions]\nidle_sleep_seconds = 3600\n\
         [claude]\npath = '{fake}'\n\
         [history]\nrescan_minutes = 0\nprojects_dir = '{history}'\n\
         [notifications]\nenabled = false\n\
         [tray]\nenabled = false\n\
         [search]\nenabled = false\n\
         [outbox]\nenabled = false\n",
        fake = env.fake.display(),
        history = env.home().join("history").display(),
    );
    std::fs::write(env.config_path(), config).unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let mut seen = Vec::new();

    client
        .send(session.id.clone(), "run: git push", false)
        .await
        .unwrap();
    let shown = request_or_result(&mut events, &mut seen).await.unwrap();
    client
        .answer_request(shown.id.clone(), RequestAnswer::new(RequestDecision::Deny))
        .await
        .unwrap();
    result(&mut events, &mut seen).await;

    assert_eq!(shown.input["command"], "git push");
    assert!(
        client
            .outbox(OutboxQuery::default())
            .await
            .unwrap()
            .entries
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_subscriber_without_a_feed_should_hear_of_an_outward_command() {
    let mut env = TestEnv::new("outbox-gate-engine-sub");
    env.start_engine().await;
    let client = env.client().await;
    let watcher = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let mut watched = watcher.events();
    watcher.subscribe_engine().await.unwrap();

    refused_turn(
        &client,
        &session.id,
        &mut events,
        "run: git push origin main",
    )
    .await;
    let mut seen = Vec::new();
    let added = next_event(&mut watched, &mut seen, |event| match event {
        Event::OutboxAdded { entry } => Some((**entry).clone()),
        _ => None,
    })
    .await;

    assert_eq!(
        (added.session_id, added.state, added.text.as_str()),
        (session.id, OutboxState::Pending, "git push origin main")
    );
    // Only engine-wide events and engine state (the fingerprints, protocol 1.36) reach it:
    // nothing of the session's own stream.
    assert!(
        seen.iter()
            .all(|event| event.is_engine_wide() || event.is_engine_state()),
        "a session event reached the engine subscriber: {seen:?}"
    );
}

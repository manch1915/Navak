//! A third agent through a real engine: `fake_acp` (an example of
//! `navak-agents` that speaks ACP v1 as OpenCode does) is checked and added
//! by its command, then runs a session under its own id. No Claude Code or
//! Codex process is involved. The commands it asks to run go through the
//! same request gate as the built-in agents' do.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::path::PathBuf;

use common::{TestEnv, engine_exe, next_event, wait_item, wait_state};
use navak_core::event::AgentEvent;
use navak_core::model::{AgentKind, QueueStatus, SessionId, SessionState};
use navak_core::request::{PendingRequest, RequestAnswer, RequestDecision};
use navak_ipc::{Client, Event, EventStream, OutboxQuery};

/// `fake_acp.exe`, copied into the test's home.
fn fake_acp(env: &TestEnv) -> PathBuf {
    let built = engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_acp.exe");
    assert!(
        built.is_file(),
        "{} is missing; `cargo build -p navak-agents --examples` builds it",
        built.display()
    );
    let copy = env.home().join("acp-fake.exe");
    std::fs::copy(&built, &copy).unwrap();
    copy
}

fn command_of(fake: &std::path::Path) -> String {
    format!("\"{}\" acp", fake.display())
}

/// An engine with the fake added (the owner's word given) and a session of it.
async fn session_of_fake(name: &str) -> (TestEnv, Client, SessionId) {
    let mut env = TestEnv::new(name);
    let fake = fake_acp(&env);
    env.start_engine().await;
    let client = env.client().await;
    let added = client
        .agents_acp_add(command_of(&fake), None, true)
        .await
        .unwrap();
    let mut new = env.new_session();
    new.agent = added.agent;
    new.permission_mode = None;
    new.effort = None;
    new.model = None;
    let session = client.create_session(new).await.unwrap();
    (env, client, session.id)
}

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

/// Sends `text`; the turn's result, which must end without a request shown.
async fn unshown_turn(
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_acp_agent_should_be_added_by_its_command_and_run_a_session_under_its_own_id() {
    let mut env = TestEnv::new("acp-agent");
    let fake = fake_acp(&env);
    env.start_engine().await;
    let client = env.client().await;
    let command = command_of(&fake);

    let checked = client.agents_acp_check(command.clone()).await.unwrap();
    let refused = client.agents_acp_add(command.clone(), None, false).await;
    let listed_before = client.agents().await.unwrap();
    let added = client.agents_acp_add(command, None, true).await.unwrap();
    let listed = client.agents().await.unwrap();
    let mut new = env.new_session();
    new.agent = added.agent;
    new.permission_mode = None;
    new.effort = None;
    new.model = None;
    let session = client.create_session(new).await.unwrap();
    let sent = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, sent.id, QueueStatus::Done).await;
    wait_state(&client, &session.id, SessionState::Idle).await;
    let stored = client.session(session.id.clone()).await.unwrap();

    let fake_id = AgentKind::parse("fake").unwrap();
    assert_eq!(
        (
            checked.id,
            checked.name.as_deref(),
            checked.images,
            checked.resume,
            checked.runs_unasked
        ),
        (fake_id, Some("fake"), true, true, true)
    );
    // An agent the outbox cannot fully guard is refused without the owner's word.
    let refused = format!("{:?}", refused.unwrap_err());
    assert!(refused.contains("without asking"), "{refused}");
    assert!(!listed_before.iter().any(|info| info.agent == fake_id));
    assert_eq!((added.agent, added.cli_found), (fake_id, Some(true)));
    assert!(listed.iter().any(|info| info.agent == fake_id));
    assert_eq!(stored.agent, fake_id);
    assert_eq!(stored.agent_session_id.as_deref(), Some("ses_fake"));
    assert_eq!(stored.last_error, None);
    // The id is what the wire carries: no `claude` or `codex` anywhere.
    assert_eq!(serde_json::to_value(stored.agent).unwrap(), "fake");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_an_acp_agent_asks_to_run_should_be_held_in_the_outbox_and_refused_to_it() {
    let (_env, client, session) = session_of_fake("acp-push").await;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let pushed = unshown_turn(&client, &session, &mut events, "ask:git push origin main").await;

    assert_eq!(pushed, "outcome: reject");
    assert!(client.requests(None).await.unwrap().is_empty());
    let entries = client.outbox(OutboxQuery::default()).await.unwrap().entries;
    assert_eq!(
        entries
            .iter()
            .map(|e| (e.text.as_str(), e.class.as_str()))
            .collect::<Vec<_>>(),
        [("git push origin main", "git_push")]
    );
    assert_eq!(entries[0].session_id, session);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_deny_rule_should_refuse_an_acp_command_and_a_safe_one_should_be_asked() {
    let (_env, client, session) = session_of_fake("acp-rules").await;
    client
        .rules_save(
            "version = 1\n[[rule]]\nid = 'no-rm-rf'\naction = 'deny'\ntool = 'Bash'\ncommand = 'rm -rf'\n"
                .to_owned(),
        )
        .await
        .unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let removed = unshown_turn(&client, &session, &mut events, "ask:rm -rf target").await;
    let mut seen = Vec::new();
    let status = client
        .send(session.clone(), "ask:git status", false)
        .await
        .unwrap();
    let shown = request_or_result(&mut events, &mut seen).await.unwrap();
    client
        .answer_request(
            shown.id.clone(),
            RequestAnswer::new(RequestDecision::AllowOnce),
        )
        .await
        .unwrap();
    let allowed = result(&mut events, &mut seen).await;
    wait_item(&client, &session, status.id, QueueStatus::Done).await;

    assert_eq!(removed, "outcome: reject");
    assert!(
        client
            .outbox(OutboxQuery::default())
            .await
            .unwrap()
            .entries
            .is_empty()
    );
    // A safe command is shown to the owner as a built-in agent's would be.
    assert_eq!(shown.tool_name, "execute");
    assert_eq!(allowed, "outcome: once");
}

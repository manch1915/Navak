//! Tool rules end to end with the fake agents: rules saved over the pipe act on the next
//! request and survive a restart; "remember" on a card keeps a narrow rule that answers
//! the next call like it without showing it; a rule that denies holds in a mode where the
//! agent never asks (through the hook); and the denials reach Claude Code's settings and
//! Codex's command line at start.

#![allow(
    clippy::unwrap_used,
    reason = "a raw pipe client in a test: any failure should fail the test"
)]

use crate::common;

use std::path::PathBuf;

use common::{TestEnv, engine_exe, next_event, wait_item};
use navak_core::event::AgentEvent;
use navak_core::model::{AgentKind, QueueStatus, SessionId};
use navak_core::request::{PendingRequest, RequestAnswer, RequestDecision};
use navak_ipc::{
    Client, Event, EventStream, OutboxQuery, RememberScope, RuleOrigin, RuleOutcome, TestRule,
};

const RULES: &str = "version = 1\n\
    [[rule]]\nid = 'no-rm-rf'\naction = 'deny'\ntool = 'Bash'\ncommand = 'rm -rf'\n\
    match = ['rm -fr x']\nnot_match = ['rm x']\n\
    [[rule]]\nid = 'build'\naction = 'allow'\ntool = 'Bash'\ncommand = 'cargo build'\n\
    [[rule]]\nid = 'push'\naction = 'allow'\ntool = 'Bash'\ncommand = 'git push'\n\
    [[rule]]\nid = 'no-fetch'\naction = 'deny'\ntool = 'WebFetch'\n\
    [[rule]]\nid = 'no-search'\naction = 'deny'\ntool = 'WebSearch'\nscope = { agent = 'codex' }\n";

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

/// Sends `text`; the turn's answer, or the request it opened.
async fn send(
    client: &Client,
    session: &SessionId,
    events: &mut EventStream,
    text: &str,
) -> Result<PendingRequest, String> {
    let mut seen = Vec::new();
    let message = client.send(session.clone(), text, false).await.unwrap();
    let outcome = request_or_result(events, &mut seen).await;
    if outcome.is_err() {
        wait_item(client, session, message.id, QueueStatus::Done).await;
    }
    outcome
}

async fn rules_changed(events: &mut EventStream) -> Vec<String> {
    let mut seen = Vec::new();
    next_event(events, &mut seen, |event| match event {
        Event::RulesChanged { ids } => Some(ids.clone()),
        _ => None,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saved_rules_should_act_on_requests_and_survive_a_restart() {
    let mut env = TestEnv::new("rules-saved");
    let first = env.start_engine().await;
    let client = env.client().await;
    let mut events = client.events();
    let session = client.create_session(env.new_session()).await.unwrap().id;
    client.subscribe(Some(session.clone())).await.unwrap();

    let saved = client.rules_save(RULES.to_owned()).await.unwrap();
    let announced = rules_changed(&mut events).await;
    let built = send(&client, &session, &mut events, "run: cargo build --release").await;
    let removed = send(&client, &session, &mut events, "run: rm -rf target").await;
    let pushed = send(&client, &session, &mut events, "run: git push origin main").await;
    let broken = client
        .rules_save("version = 1\n[[rule]]\nid = 'odd'\naction = 'allow'\ntool = 'Bash'\ncommand = 'git status'\nmatch = ['git log']\n".to_owned())
        .await;

    assert_eq!(
        saved.ids,
        ["no-rm-rf", "build", "push", "no-fetch", "no-search"]
    );
    assert_eq!(announced, saved.ids);
    let built = built.unwrap_err();
    assert!(built.starts_with("allowed:"), "{built}");
    assert!(built.contains("cargo build --release"), "{built}");
    let removed = removed.unwrap_err();
    assert!(
        removed.starts_with("denied: Navak refused this call"),
        "{removed}"
    );
    assert!(removed.contains("no-rm-rf"), "{removed}");
    let pushed = pushed.unwrap_err();
    assert!(
        pushed.contains("outbox"),
        "an allow never lets a push out: {pushed}"
    );
    assert_eq!(
        client
            .outbox(OutboxQuery::default())
            .await
            .unwrap()
            .entries
            .len(),
        1
    );
    assert!(broken.is_err(), "a rule whose example fails is not saved");
    drop(client);
    env.kill_engine(first);

    env.start_engine().await;
    let client = env.client().await;
    let list = client.rules_list().await.unwrap();
    let test = client
        .rules_test(TestRule {
            agent: AgentKind::Codex,
            tool: "commandExecution".to_owned(),
            input: serde_json::json!({"command": "rm -r -f build"}),
            session_id: Some(session.clone()),
            project: None,
            lang: Some("ru".to_owned()),
        })
        .await
        .unwrap();
    client.rules_delete("no-rm-rf".to_owned()).await.unwrap();
    let after = client
        .rules_test(TestRule {
            agent: AgentKind::Claude,
            tool: "Bash".to_owned(),
            input: serde_json::json!({"command": "rm -rf build"}),
            session_id: None,
            project: Some(env.work.display().to_string()),
            lang: None,
        })
        .await
        .unwrap();

    let owners: Vec<_> = list
        .rules
        .iter()
        .filter(|r| r.origin == RuleOrigin::Owner)
        .filter_map(|r| r.id.clone())
        .collect();
    assert_eq!(
        owners,
        ["no-rm-rf", "build", "push", "no-fetch", "no-search"]
    );
    assert!(list.rules.iter().any(|r| r.origin == RuleOrigin::Builtin));
    assert_eq!(test.outcome, RuleOutcome::Deny);
    assert_eq!(test.rule_id.as_deref(), Some("no-rm-rf"));
    assert!(
        test.explanation.starts_with("Запрещено"),
        "{}",
        test.explanation
    );
    assert_eq!(
        after.outcome,
        RuleOutcome::Ask,
        "rm is not a command Navak can read"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remember_on_a_card_should_keep_a_narrow_rule_that_answers_the_next_call() {
    let mut env = TestEnv::new("rules-remember");
    env.start_engine().await;
    let client = env.client().await;
    let mut events = client.events();
    let session = client.create_session(env.new_session()).await.unwrap().id;
    client.subscribe(Some(session.clone())).await.unwrap();

    let first = send(&client, &session, &mut events, "run: cargo build --release")
        .await
        .unwrap();
    client
        .answer_request_remembering(
            first.id.clone(),
            RequestAnswer::new(RequestDecision::AllowOnce),
            RememberScope::Session,
        )
        .await
        .unwrap();
    let mut seen = Vec::new();
    let answered = request_or_result(&mut events, &mut seen).await.unwrap_err();
    let already = seen.iter().find_map(|event| match event {
        Event::RulesChanged { ids } => Some(ids.clone()),
        _ => None,
    });
    let ids = match already {
        Some(ids) => ids,
        None => rules_changed(&mut events).await,
    };
    let next = send(&client, &session, &mut events, "run: cargo build -p x").await;
    let other = send(&client, &session, &mut events, "run: cargo test").await;
    let other = other.unwrap();
    let project = client
        .answer_request_remembering(
            other.id.clone(),
            RequestAnswer::new(RequestDecision::AllowOnce),
            RememberScope::Project,
        )
        .await;
    let _ = request_or_result(&mut events, &mut seen).await;
    let script = send(&client, &session, &mut events, "run: ./release.sh")
        .await
        .unwrap();
    let unknown = client
        .answer_request_remembering(
            script.id.clone(),
            RequestAnswer::new(RequestDecision::AllowOnce),
            RememberScope::Session,
        )
        .await;

    assert!(answered.starts_with("allowed:"), "{answered}");
    assert_eq!(ids.len(), 1);
    assert!(ids[0].starts_with("remember-"), "{ids:?}");
    let next = next.unwrap_err();
    assert!(
        next.starts_with("allowed:"),
        "the remembered rule answers: {next}"
    );
    assert_eq!(other.tool_name, "Bash");
    assert!(
        project.is_ok(),
        "cargo test is safe and narrow: {project:?}"
    );
    assert!(
        unknown.is_err(),
        "a command Navak cannot read is not remembered"
    );
    assert_eq!(
        client.requests(None).await.unwrap().len(),
        1,
        "it stays open"
    );
    let list = client.rules_list().await.unwrap();
    let remembered: Vec<_> = list
        .rules
        .iter()
        .filter(|r| r.origin == RuleOrigin::Remembered)
        .map(|r| r.scope.clone().unwrap_or_default())
        .collect();
    assert_eq!(remembered.len(), 2, "{remembered:?}");
    assert!(
        remembered.contains(&format!("session:{}", session.0)),
        "{remembered:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_denial_should_hold_where_the_agent_never_asks_and_reach_claudes_settings() {
    let mut env = TestEnv::new("rules-hook");
    env.start_engine().await;
    let client = env.client().await;
    client.rules_save(RULES.to_owned()).await.unwrap();
    let mut new = env.new_session();
    new.permission_mode = Some("bypassPermissions".to_owned());
    let session = client.create_session(new).await.unwrap().id;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let removed = send(&client, &session, &mut events, "exec: rm -rf target").await;
    let built = send(&client, &session, &mut events, "exec: cargo build").await;

    let removed = removed.unwrap_err();
    assert!(
        removed.starts_with("hook-blocked: Navak refused this call"),
        "{removed}"
    );
    assert!(removed.contains("no-rm-rf"), "{removed}");
    assert_eq!(built.unwrap_err(), "executed: cargo build");
    let log = env.fake_log();
    assert!(!log.iter().any(|l| l.starts_with("executed rm")), "{log:?}");
    let settings = settings_of(&log);
    let read: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    let deny: Vec<&str> = read["permissions"]["deny"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    // `rm -rf` names options, which Claude Code's prefix rules cannot place: the hook
    // holds it alone.
    assert_eq!(deny, ["WebFetch"]);
    assert_eq!(
        read["hooks"]["PreToolUse"][0]["hooks"][0]["onFailure"],
        "block"
    );
}

/// The `--settings` file of the fake agent's first start.
fn settings_of(log: &[String]) -> PathBuf {
    let start = log.iter().find_map(|l| l.strip_prefix("start ")).unwrap();
    let args: Vec<String> = serde_json::from_str(start).unwrap();
    let at = args.iter().position(|a| a == "--settings").unwrap();
    PathBuf::from(&args[at + 1])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_should_start_with_the_denials_it_can_enforce() {
    let mut env = TestEnv::new("rules-codex");
    let built = engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_codex.exe");
    assert!(
        built.is_file(),
        "`cargo build -p navak-sessions --examples`"
    );
    let fake = env.home().join("codex-fake.exe");
    std::fs::copy(&built, &fake).unwrap();
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        fake.display().to_string(),
    ));
    env.start_engine().await;
    let client = env.client().await;
    client.rules_save(RULES.to_owned()).await.unwrap();
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    new.permission_mode = Some("full-access".to_owned());
    let session = client.create_session(new).await.unwrap().id;

    let sent = client
        .send(session.clone(), "exec: rm -rf target", false)
        .await
        .unwrap();
    wait_item(&client, &session, sent.id, QueueStatus::Done).await;

    let log: Vec<String> = std::fs::read_to_string(format!("{}.log", fake.display()))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    // The first start is the probe of the hook's trust; the session's comes after.
    let session_start = log
        .iter()
        .filter(|l| l.starts_with("start "))
        .find(|l| l.contains("features.hooks=true"))
        .unwrap();
    assert!(
        session_start.contains("web_search=\"disabled\""),
        "{session_start}"
    );
    assert!(
        log.iter().any(|l| l == "hook blocked rm -rf target"),
        "{log:?}"
    );
    assert!(!log.iter().any(|l| l.starts_with("executed")), "{log:?}");
}

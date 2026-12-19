//! Model providers end to end with the real engine and the fake agent: `providers.*`,
//! sessions on a custom provider (the key only in the agent's environment, the outbox's
//! hook reaching the engine through its ticket), the refusals that keep a session from
//! starting on anything but its provider, and an engine without Codex that stays quiet
//! about it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test: any failure should fail it"
)]

use crate::common;

mod responses;
mod reviews;

use std::path::PathBuf;

use common::{TestEnv, eventually, files_holding, files_under, next_event, wait_item, wait_state};
use navak_core::event::AgentEvent;
use navak_core::limits::LimitState;
use navak_core::model::{
    AgentKind, FailureCode, QueueStatus, SessionId, SessionSettings, SessionState,
};
use navak_core::provider::{CheckOutcome, Compat, ProviderId, ProviderProblem, ProviderStatus};
use navak_fake_llm::{FakeLlm, Fault, Options};
use navak_ipc::{
    Client, Event, EventStream, OutboxQuery, ProviderTarget, SaveProvider, SecretValue,
    SetSessionProvider,
};

/// FNV-1a, as the fake agent hashes a variable's value.
fn fnv(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// A key nobody else uses, so finding it anywhere is a leak of this test's key.
fn random_key() -> String {
    format!(
        "sk-test-{:016x}{:016x}",
        std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 1),
        std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 2)
    )
}

/// An engine whose agents read Claude Code's user settings from an empty folder of the
/// test, never the owner's.
///
/// The tests of this file run one at a time: Windows' credential store loses updates
/// when several processes write to it at once (a key just stored is gone, a deleted one
/// comes back), and every engine here stores keys. The guard is the first binding of
/// each test, so it is released after the test's folder and keys are cleaned up.
async fn engine(name: &str) -> (tokio::sync::MutexGuard<'static, ()>, TestEnv, Client) {
    let serial = common::credential_test_lock().await;
    let mut env = TestEnv::new(name);
    let config = env.home().join("claude-config");
    std::fs::create_dir_all(&config).unwrap();
    env.extra_env
        .push(("CLAUDE_CONFIG_DIR".to_owned(), config.display().to_string()));
    env.start_engine().await;
    let client = env.client().await;
    (serial, env, client)
}

fn draft(name: &str, url: &str, key: Option<&str>) -> SaveProvider {
    let mut value = serde_json::json!({
        "name": name, "compat": "anthropic", "base_url": url, "main_model": "fake-main",
        "models": [{"id": "fake-main"}, {"id": "fake-other"}],
    });
    if let Some(key) = key {
        value["key"] = serde_json::json!(key);
    }
    serde_json::from_value(value).unwrap()
}

async fn add(client: &Client, name: &str, url: &str, key: &str) -> ProviderId {
    client
        .providers_save(draft(name, url, Some(key)))
        .await
        .unwrap()
        .provider
        .id
}

async fn session_on(env: &TestEnv, client: &Client, provider: &ProviderId) -> SessionId {
    let mut new = env.new_session();
    new.provider = Some(provider.clone());
    client.create_session(new).await.unwrap().id
}

/// Sends `text` and waits for whichever comes first: the end of the turn (its answer) or
/// the failure of the session (its `last_error`). Either way the test then checks the
/// outcome with an assertion of its own, never by running out of time.
async fn try_turn(
    client: &Client,
    session: &SessionId,
    events: &mut EventStream,
    text: &str,
) -> Result<String, Option<String>> {
    let mut seen = Vec::new();
    let message = client.send(session.clone(), text, false).await.unwrap();
    let result = next_event(events, &mut seen, |event| match event {
        Event::SessionEvent {
            session_id,
            event: AgentEvent::TurnCompleted(summary),
            ..
        } if session_id == session => Some(Ok(summary.result.clone().unwrap_or_default())),
        Event::SessionState {
            session_id,
            state: SessionState::Failed,
            last_error,
            ..
        } if session_id == session => Some(Err(last_error.clone())),
        _ => None,
    })
    .await;
    if result.is_ok() {
        wait_item(client, session, message.id, QueueStatus::Done).await;
    }
    result
}

/// Sends `text` and returns the turn's answer; the session must not fail.
async fn turn(
    client: &Client,
    session: &SessionId,
    events: &mut EventStream,
    text: &str,
) -> String {
    try_turn(client, session, events, text)
        .await
        .unwrap_or_else(|error| panic!("the session failed: {error:?}"))
}

/// The failure code of a turn's outcome; `None` for a turn that ran.
fn code_of(outcome: &Result<String, Option<String>>) -> Option<FailureCode> {
    match outcome {
        Ok(_) => None,
        Err(error) => FailureCode::of_last_error(error.as_deref()),
    }
}

fn failure(session: &navak_core::model::Session) -> Option<FailureCode> {
    FailureCode::of_last_error(session.last_error.as_deref())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_should_be_kept_without_its_key_ever_leaving_the_engine() {
    let (_serial, env, client) = engine("providers-crud").await;
    let key = random_key();
    let mut events = client.events();
    client.subscribe(None).await.unwrap();

    let before = client.providers_list().await.unwrap();
    let saved = client
        .providers_save(draft(
            "Deep Seek",
            "https://api.deepseek.test/anthropic",
            Some(&key),
        ))
        .await
        .unwrap();
    let id = saved.provider.id.clone();
    let moved_without_key = client
        .providers_save(SaveProvider {
            id: Some(id.clone()),
            expected_revision: Some(saved.provider.revision),
            ..draft("Deep Seek", "https://evil.test/anthropic", None)
        })
        .await
        .unwrap_err()
        .to_string();
    let same_origin = client
        .providers_save(SaveProvider {
            id: Some(id.clone()),
            expected_revision: Some(saved.provider.revision),
            ..draft("Deep Seek 2", "https://api.deepseek.test/v2", None)
        })
        .await
        .unwrap();
    client
        .providers_set_key(id.clone(), SecretValue::new(key.clone()))
        .await
        .unwrap();
    let listed = client.providers_list().await.unwrap();
    let counted = client.providers_delete(id.clone(), false).await.unwrap();
    let deleted = client.providers_delete(id.clone(), true).await.unwrap();
    let key_left =
        navak_win::credential::list(&format!("{}provider/{}/", env.secret_prefix, id)).unwrap();
    let again = add(&client, "Deep Seek", "https://api.deepseek.test", &key).await;
    let mut seen = Vec::new();
    let removed = next_event(&mut events, &mut seen, |event| match event {
        Event::ProvidersRemoved { id } => Some(id.clone()),
        _ => None,
    })
    .await;

    let ids: Vec<&str> = before.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["claude", "codex"]);
    assert_eq!(before.default.as_str(), "claude");
    // No Codex on this machine: not connected, which is no error.
    assert_eq!(
        before.providers[1].state.status,
        ProviderStatus::NotInstalled
    );
    assert_eq!(id.as_str(), "p-deep-seek");
    assert!(saved.provider.has_key, "{:?}", saved.provider);
    assert_eq!(saved.provider.compat, Some(Compat::Anthropic));
    assert!(
        moved_without_key.contains("enter the key again"),
        "{moved_without_key}"
    );
    assert_eq!(same_origin.provider.revision, 2);
    let custom = listed.providers.iter().find(|p| p.id == id).unwrap();
    assert_eq!(custom.state.status, ProviderStatus::Connected);
    assert!(
        custom
            .key_target
            .as_deref()
            .unwrap()
            .ends_with("provider/p-deep-seek/key")
    );
    assert_eq!((counted.deleted, deleted.deleted), (false, true));
    assert_eq!(removed, id);
    // The key went with the provider.
    assert_eq!(key_left, Vec::<String>::new());
    // A deleted id is never given out again.
    assert_eq!(again.as_str(), "p-deep-seek-2");
    // Not in any reply, event or file of the engine.
    let wire = serde_json::to_string(&(&listed, &saved, &seen.len())).unwrap();
    assert!(!wire.contains(&key));
    assert!(
        seen.iter()
            .all(|event| !serde_json::to_string(event).unwrap().contains(&key))
    );
    assert_eq!(files_holding(env.home(), &key), Vec::<PathBuf>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_on_a_custom_provider_should_get_the_key_only_in_its_environment() {
    let (_serial, env, client) = engine("providers-session").await;
    let key = random_key();
    let provider = add(&client, "Fake", "http://127.0.0.1:9/anthropic", &key).await;
    let session = session_on(&env, &client, &provider).await;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let token = turn(&client, &session, &mut events, "env:ANTHROPIC_AUTH_TOKEN").await;
    let api_key = turn(&client, &session, &mut events, "env:ANTHROPIC_API_KEY").await;
    let hook = turn(&client, &session, &mut events, "env:NAVAK_HOOK_TOKEN").await;
    let base = turn(&client, &session, &mut events, "env:ANTHROPIC_BASE_URL").await;
    let stored = client.session(session.clone()).await.unwrap();
    let models = client
        .provider_models_list(navak_core::model::AgentKind::Claude, provider.clone())
        .await
        .unwrap();

    assert_eq!(
        token,
        format!("env ANTHROPIC_AUTH_TOKEN=set fnv={:016x}", fnv(&key))
    );
    assert_eq!(
        api_key,
        format!("env ANTHROPIC_API_KEY=set fnv={:016x}", fnv(""))
    );
    // The hook's token never sits in the process of a session on a custom provider.
    assert_eq!(hook, "env NAVAK_HOOK_TOKEN=unset");
    assert!(base.starts_with("env ANTHROPIC_BASE_URL=set"), "{base}");
    assert_eq!(stored.provider.as_ref(), Some(&provider));
    assert_eq!(stored.model.as_deref(), Some("fake-main"));
    let start = env
        .fake_log()
        .into_iter()
        .find(|line| line.starts_with("start "))
        .unwrap();
    assert!(start.contains(r#""--model","fake-main""#), "{start}");
    assert!(
        start.contains(r#""--permission-mode","default""#),
        "{start}"
    );
    assert!(
        start.contains("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB"),
        "{start}"
    );
    let ids: Vec<&str> = models.models.iter().map(|m| m.value.as_str()).collect();
    assert_eq!(ids, ["fake-main", "fake-other"]);
    assert_eq!(models.provider.as_ref(), Some(&provider));
    client.sleep(session.clone()).await.unwrap();
    wait_state(&client, &session, SessionState::Asleep).await;
    // Neither the database, the journals, the runtime files nor the agent's own log
    // (its arguments, the inline settings included) hold the key.
    assert_eq!(files_holding(env.home(), &key), Vec::<PathBuf>::new());
    // The ticket went with the process.
    let tickets: Vec<PathBuf> = env
        .runtime_files()
        .into_iter()
        .filter(|path| path.to_string_lossy().contains("hook-ticket-"))
        .collect();
    assert_eq!(tickets, Vec::<PathBuf>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_push_of_a_session_on_a_custom_provider_should_reach_the_outbox_through_the_ticket() {
    let (_serial, env, client) = engine("providers-hook").await;
    let provider = add(&client, "Fake", "http://127.0.0.1:9", &random_key()).await;
    let session = session_on(&env, &client, &provider).await;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let pushed = turn(
        &client,
        &session,
        &mut events,
        "exec: git push origin provider-marker",
    )
    .await;

    assert!(
        pushed.starts_with("hook-blocked: Navak did not run this command"),
        "{pushed}"
    );
    let entries = client.outbox(OutboxQuery::default()).await.unwrap().entries;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].session_id, session);
    assert_eq!(entries[0].class, "git_push");
    assert!(
        !env.fake_log()
            .iter()
            .any(|line| line.starts_with("executed")),
        "{:?}",
        env.fake_log()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_whose_provider_cannot_serve_it_should_fail_with_its_code_and_never_start() {
    let (_serial, env, client) = engine("providers-refused").await;
    let key = random_key();
    let missing_key = add(&client, "No Key", "http://127.0.0.1:9/a", &key).await;
    let moved = add(&client, "Moved", "http://127.0.0.1:9/b", &key).await;
    let removed = add(&client, "Removed", "http://127.0.0.1:9/c", &key).await;
    let sessions = [
        session_on(&env, &client, &missing_key).await,
        session_on(&env, &client, &moved).await,
        session_on(&env, &client, &removed).await,
    ];
    client
        .providers_clear_key(missing_key.clone())
        .await
        .unwrap();
    client
        .providers_delete(removed.clone(), true)
        .await
        .unwrap();
    // Changed behind the engine's back, as an agent writing to the database could.
    {
        let mut db = navak_store::Db::open(env.db_path()).unwrap();
        let mut spec = db.provider(&moved).unwrap().unwrap();
        let revision = spec.revision;
        spec.base_url = "http://localhost:9/b".to_owned();
        db.save_provider(&spec, Some(revision), 1).unwrap();
    }

    let mut events = client.events();
    client.subscribe(None).await.unwrap();
    let mut outcomes = Vec::new();
    for session in &sessions {
        // A session that starts after all ends its turn: the assertion below says so.
        outcomes.push(try_turn(&client, session, &mut events, "hello").await);
    }

    assert_eq!(
        outcomes.iter().map(code_of).collect::<Vec<_>>(),
        [
            Some(FailureCode::ProviderKeyMissing),
            Some(FailureCode::ProviderAddressChanged),
            Some(FailureCode::ProviderRemoved),
        ],
        "{outcomes:?}"
    );
    // Nothing started on the user's own sign-in instead.
    assert!(
        !env.fake_log().iter().any(|line| line.starts_with("start ")),
        "{:?}",
        env.fake_log()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_claude_code_should_fail_the_session_with_its_code() {
    let (_serial, env, client) = engine("providers-old-cli").await;
    std::fs::write(
        format!("{}.version", env.fake.display()),
        "2.1.250 (Claude Code)",
    )
    .unwrap();
    let provider = add(&client, "Fake", "http://127.0.0.1:9", &random_key()).await;
    let session = session_on(&env, &client, &provider).await;

    client.send(session.clone(), "hello", false).await.unwrap();
    let failed = wait_state(&client, &session, SessionState::Failed).await;

    assert_eq!(failure(&failed), Some(FailureCode::ProviderCliTooOld));
    assert!(
        failed.last_error.as_deref().unwrap().contains("2.1.251"),
        "{:?}",
        failed.last_error
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_on_a_custom_provider_should_take_only_the_default_permission_mode() {
    let (_serial, env, client) = engine("providers-mode").await;
    let provider = add(&client, "Fake", "http://127.0.0.1:9", &random_key()).await;
    let mut new = env.new_session();
    new.provider = Some(provider.clone());
    new.permission_mode = Some("bypassPermissions".to_owned());
    let created = client.create_session(new).await.unwrap_err().to_string();
    let session = session_on(&env, &client, &provider).await;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();
    turn(&client, &session, &mut events, "hello").await;

    let changed = client
        .configure(
            session.clone(),
            SessionSettings {
                permission_mode: Some("acceptEdits".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap_err()
        .to_string();
    let model = client
        .configure(
            session.clone(),
            SessionSettings {
                model: Some("fake-other".to_owned()),
                ..SessionSettings::default()
            },
        )
        .await
        .unwrap();
    turn(&client, &session, &mut events, "again").await;

    assert!(created.contains("default permission mode"), "{created}");
    assert!(changed.contains("default permission mode"), "{changed}");
    assert_eq!(
        model.applied.model,
        Some(navak_core::model::SettingApplied::NextStart)
    );
    let log = env.fake_log();
    // No live change was sent: the process was replaced and started on the new model.
    assert!(
        !log.iter().any(|line| line.starts_with("control set_")),
        "{log:?}"
    );
    let starts: Vec<&String> = log
        .iter()
        .filter(|line| line.starts_with("start "))
        .collect();
    assert_eq!(starts.len(), 2, "{log:?}");
    assert!(
        starts[1].contains(r#""--model","fake-other""#),
        "{}",
        starts[1]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn moving_a_session_should_need_confirmation_and_a_provider_of_its_agent() {
    let (_serial, env, client) = engine("providers-move").await;
    let provider = add(&client, "Fake", "http://127.0.0.1:9", &random_key()).await;
    let session = client.create_session(env.new_session()).await.unwrap().id;
    let move_to = |confirm| SetSessionProvider {
        id: session.clone(),
        provider: provider.clone(),
        model: None,
        confirm,
    };

    let unconfirmed = client
        .set_session_provider(move_to(false))
        .await
        .unwrap_err()
        .to_string();
    let codex = client
        .set_session_provider(SetSessionProvider {
            provider: ProviderId::parse("codex").unwrap(),
            ..move_to(true)
        })
        .await
        .unwrap_err()
        .to_string();
    let moved = client.set_session_provider(move_to(true)).await.unwrap();
    let back = client
        .set_session_provider(SetSessionProvider {
            provider: ProviderId::parse("claude").unwrap(),
            ..move_to(true)
        })
        .await
        .unwrap();

    assert!(unconfirmed.contains("confirm"), "{unconfirmed}");
    assert!(codex.contains("does not run"), "{codex}");
    assert_eq!(
        (moved.provider.as_ref(), moved.model.as_deref()),
        (Some(&provider), Some("fake-main"))
    );
    assert_eq!((back.provider, back.model), (None, None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_should_send_one_request_with_the_key_and_report_the_class() {
    let (_serial, _env, client) = engine("providers-check").await;
    let key = random_key();
    let fake = FakeLlm::start(Options {
        key: Some(key.clone()),
        ..Options::default()
    })
    .await
    .unwrap();
    let provider = add(&client, "Fake", &fake.base_url(), &key).await;
    let target = || ProviderTarget {
        id: Some(provider.clone()),
        draft: None,
    };

    let ok = client.providers_test(target()).await.unwrap();
    fake.set_fault(Fault::Unauthorized, None);
    let refused = client.providers_test(target()).await.unwrap();
    let state = client
        .providers_list()
        .await
        .unwrap()
        .providers
        .into_iter()
        .find(|p| p.id == provider)
        .unwrap()
        .state;
    fake.clear_fault();
    let models = client.providers_models(target()).await;

    assert_eq!(ok.outcome, CheckOutcome::Ok);
    assert_eq!(
        (refused.outcome, refused.http_status),
        (CheckOutcome::BadKey, Some(401))
    );
    assert_eq!(
        (state.status, state.problem),
        (ProviderStatus::Unavailable, Some(ProviderProblem::BadKey))
    );
    assert!(models.is_ok(), "{models:?}");
    assert_eq!(fake.requests().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_without_codex_should_not_warn_about_it() {
    let (_serial, env, client) = engine("providers-no-codex").await;
    let session = client.create_session(env.new_session()).await.unwrap().id;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    turn(&client, &session, &mut events, "hello").await;
    client.providers_list().await.unwrap();
    client
        .models(navak_core::model::AgentKind::Codex)
        .await
        .unwrap();

    let journal = eventually("the journal", || async {
        let text: String = files_under(&env.home().join("data").join("logs"))
            .iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect();
        (!text.is_empty()).then_some(text)
    })
    .await;
    let loud: Vec<&str> = journal
        .lines()
        .filter(|line| line.contains("WARN") || line.contains("ERROR"))
        .filter(|line| line.to_ascii_lowercase().contains("codex"))
        .collect();
    assert_eq!(loud, Vec::<&str>::new());
}

/// Claude's subscription account in `limits.get`: its state and whether its queue waits.
async fn claude_limits(client: &Client) -> Option<(LimitState, bool)> {
    let view = client.limits_get().await.unwrap();
    view.accounts
        .iter()
        .find(|a| a.agent == navak_core::model::AgentKind::Claude && a.provider.is_none())
        .map(|a| (a.state, a.queue_held))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_used_up_limit_of_a_custom_provider_should_not_hold_the_subscription() {
    let (_serial, env, client) = engine("providers-limits").await;
    let provider = add(&client, "Fake", "http://127.0.0.1:9", &random_key()).await;
    let on_provider = session_on(&env, &client, &provider).await;
    let mut events = client.events();
    client.subscribe(None).await.unwrap();

    // The session hands its limits over before the end of its turn is reported, so once
    // the turn has ended they were taken in (or left out).
    turn(&client, &on_provider, &mut events, "limit-rejected").await;
    let after_provider = claude_limits(&client).await;

    assert!(
        after_provider.is_none_or(|(state, held)| state == LimitState::Normal && !held),
        "a custom provider's limit held the subscription: {after_provider:?}"
    );
    // The same report from a session on the subscription does hold it: the fake's
    // report reaches the limits at all.
    let on_subscription = client.create_session(env.new_session()).await.unwrap().id;
    turn(&client, &on_subscription, &mut events, "limit-rejected").await;
    assert_eq!(
        claude_limits(&client).await.map(|(state, _)| state),
        Some(LimitState::Paused)
    );
    let builtin = client.session_runtime(on_subscription).await.unwrap();
    assert!(builtin.limit_paused && builtin.limit_hold.is_some());
    let custom = client.session_runtime(on_provider.clone()).await.unwrap();
    assert!(!custom.limit_paused && custom.limit_hold.is_none());
    let page = client
        .list_sessions(navak_ipc::ListSessions::default())
        .await
        .unwrap();
    assert!(page.sessions.iter().any(|s| s.id == on_provider));
    assert!(
        !page
            .runtime
            .iter()
            .any(|r| r.session_id == on_provider && r.limit_paused)
    );
}

/// Makes the fake's `--version` wait (see the fake agent): the marker it writes once a
/// start asked for the version, and the file that lets it answer.
fn hold_version_probe(env: &TestEnv) -> (PathBuf, PathBuf) {
    let fake = env.fake.display().to_string();
    std::fs::write(format!("{fake}.version-gate"), "").unwrap();
    (
        PathBuf::from(format!("{fake}.probing")),
        PathBuf::from(format!("{fake}.go")),
    )
}

/// Whichever comes first for `session`: the end of a turn or its failure.
async fn settle(events: &mut EventStream, session: &SessionId) -> Result<String, Option<String>> {
    let mut seen = Vec::new();
    next_event(events, &mut seen, |event| match event {
        Event::SessionEvent {
            session_id,
            event: AgentEvent::TurnCompleted(summary),
            ..
        } if session_id == session => Some(Ok(summary.result.clone().unwrap_or_default())),
        Event::SessionState {
            session_id,
            state: SessionState::Failed,
            last_error,
            ..
        } if session_id == session => Some(Err(last_error.clone())),
        _ => None,
    })
    .await
}

/// A session prepares its start (its plan is read, the CLI is being asked for its
/// version) while the provider is changed: the start is refused with the change's code.
async fn change_during_a_start(
    name: &str,
    change: &str,
) -> (
    tokio::sync::MutexGuard<'static, ()>,
    Result<String, Option<String>>,
    TestEnv,
) {
    let (serial, env, client) = engine(name).await;
    let provider = add(&client, "Fake", "http://127.0.0.1:9", &random_key()).await;
    let session = session_on(&env, &client, &provider).await;
    let mut events = client.events();
    client.subscribe(None).await.unwrap();
    let (probing, go) = hold_version_probe(&env);

    client.send(session.clone(), "hello", false).await.unwrap();
    eventually("the start to ask the CLI for its version", || async {
        probing.exists().then_some(())
    })
    .await;
    match change {
        "delete" => {
            let deleted = client
                .providers_delete(provider.clone(), true)
                .await
                .unwrap();
            assert!(deleted.deleted, "nothing was live yet");
        }
        _ => client.providers_clear_key(provider.clone()).await.unwrap(),
    }
    std::fs::write(&go, "").unwrap();
    let outcome = settle(&mut events, &session).await;
    drop(client);
    (serial, outcome, env)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_deleted_while_a_session_prepares_its_start_should_fail_that_start() {
    let (_serial, outcome, env) = change_during_a_start("providers-race-delete", "delete").await;

    assert_eq!(
        code_of(&outcome),
        Some(FailureCode::ProviderRemoved),
        "{outcome:?}"
    );
    assert!(
        !env.fake_log().iter().any(|line| line.starts_with("start ")),
        "{:?}",
        env.fake_log()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_cleared_while_a_session_prepares_its_start_should_fail_that_start() {
    let (_serial, outcome, env) = change_during_a_start("providers-race-key", "clear_key").await;

    assert_eq!(
        code_of(&outcome),
        Some(FailureCode::ProviderKeyMissing),
        "{outcome:?}"
    );
    assert!(
        !env.fake_log().iter().any(|line| line.starts_with("start ")),
        "{:?}",
        env.fake_log()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claude_changed_behind_the_same_file_should_be_checked_again_at_the_next_start() {
    let (_serial, env, client) = engine("providers-cli-again").await;
    let provider = add(&client, "Fake", "http://127.0.0.1:9", &random_key()).await;
    let session = session_on(&env, &client, &provider).await;
    let mut events = client.events();
    client.subscribe(None).await.unwrap();

    let first = try_turn(&client, &session, &mut events, "hello").await;
    client.sleep(session.clone()).await.unwrap();
    wait_state(&client, &session, SessionState::Asleep).await;
    // The same executable now answers with an old version, as a `claude.cmd` does when
    // the package behind it was downgraded.
    std::fs::write(
        format!("{}.version", env.fake.display()),
        "2.1.250 (Claude Code)",
    )
    .unwrap();
    let second = try_turn(&client, &session, &mut events, "again").await;

    assert!(first.is_ok(), "{first:?}");
    assert_eq!(
        code_of(&second),
        Some(FailureCode::ProviderCliTooOld),
        "{second:?}"
    );
}

/// `sessions.handoff` in mode `create`, with `to_provider` as given.
fn handoff(
    id: &SessionId,
    to_agent: AgentKind,
    to_provider: Option<ProviderId>,
    operation: &str,
) -> navak_ipc::Call {
    navak_ipc::Call::SessionsHandoff(navak_ipc::HandoffSession {
        id: id.clone(),
        to_agent,
        mode: Some(navak_ipc::HandoffMode::Create),
        text: Some("go on with the task".to_owned()),
        operation_id: Some(operation.to_owned()),
        to_provider,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_should_keep_the_custom_provider_or_refuse_and_never_fall_back() {
    let (_serial, env, client) = engine("providers-handoff").await;
    std::fs::write(env.home().join("claude-config/signed-in.fake"), "").unwrap();
    let key = random_key();
    let kept_on = add(&client, "Kept", "http://127.0.0.1:9/a", &key).await;
    let gone = add(&client, "Gone", "http://127.0.0.1:9/b", &key).await;
    let from = session_on(&env, &client, &kept_on).await;
    let from_gone = session_on(&env, &client, &gone).await;

    let preview = client
        .handoff_preview(from.clone(), AgentKind::Claude)
        .await
        .unwrap();
    let to_codex = client
        .handoff_preview(from.clone(), AgentKind::Codex)
        .await
        .unwrap_err();
    let to_codex_created = client
        .call::<navak_ipc::HandoffDone>(handoff(&from, AgentKind::Codex, None, "h-codex"))
        .await
        .unwrap_err();
    let missing_codex = client
        .call::<navak_ipc::HandoffDone>(handoff(
            &from,
            AgentKind::Codex,
            Some(ProviderId::builtin(AgentKind::Codex)),
            "h-unavailable",
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(missing_codex, navak_ipc::ClientError::Rpc(refused) if refused.code == navak_ipc::ErrorCode::Unavailable)
    );
    let left = client
        .call::<navak_ipc::HandoffDone>(handoff(
            &from,
            AgentKind::Claude,
            Some(ProviderId::builtin(AgentKind::Claude)),
            "h-left",
        ))
        .await
        .unwrap();
    client.providers_delete(gone.clone(), true).await.unwrap();
    let from_removed = client
        .call::<navak_ipc::HandoffDone>(handoff(&from_gone, AgentKind::Claude, None, "h-gone"))
        .await
        .unwrap_err();
    let kept = client
        .call::<navak_ipc::HandoffDone>(handoff(&from, AgentKind::Claude, None, "h-kept"))
        .await
        .unwrap();

    assert_eq!(preview.provider.as_ref(), Some(&kept_on));
    for refused in [&to_codex, &to_codex_created] {
        assert!(
            format!("{refused:?}").contains(navak_core::model::PROVIDER_OTHER_AGENT_WORDS),
            "{refused:?}"
        );
    }
    assert!(
        format!("{from_removed:?}").contains(navak_core::model::PROVIDER_REMOVED_WORDS),
        "{from_removed:?}"
    );
    // Leaving the provider is a choice the client names.
    assert_eq!(left.session.provider, None);
    assert_eq!(left.session.agent, AgentKind::Claude);
    // Kept: on the same provider, its main model, the default mode.
    assert_eq!(kept.session.provider.as_ref(), Some(&kept_on));
    assert_eq!(kept.session.model.as_deref(), Some("fake-main"));
    assert!(
        kept.session
            .permission_mode
            .as_deref()
            .is_none_or(|mode| mode == "default"),
        "{:?}",
        kept.session.permission_mode
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_moved_to_a_custom_provider_should_start_in_the_default_mode() {
    let (_serial, env, client) = engine("providers-moved-mode").await;
    let provider = add(&client, "Fake", "http://127.0.0.1:9", &random_key()).await;
    let mut new = env.new_session();
    new.permission_mode = Some("bypassPermissions".to_owned());
    let session = client.create_session(new).await.unwrap().id;
    let mut events = client.events();
    client.subscribe(None).await.unwrap();

    client
        .set_session_provider(SetSessionProvider {
            id: session.clone(),
            provider: provider.clone(),
            model: None,
            confirm: true,
        })
        .await
        .unwrap();
    turn(&client, &session, &mut events, "hello").await;

    let start = env
        .fake_log()
        .into_iter()
        .find(|line| line.starts_with("start "))
        .unwrap();
    assert!(
        start.contains(r#""--permission-mode","default""#),
        "{start}"
    );
    assert!(!start.contains("bypassPermissions"), "{start}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scheduled_task_on_a_custom_provider_should_take_only_the_default_mode() {
    let (_serial, env, client) = engine("providers-task-mode").await;
    let provider = add(&client, "Fake", "http://127.0.0.1:9", &random_key()).await;
    let draft = |mode: &str| navak_ipc::TaskDraft {
        provider: Some(provider.clone()),
        id: None,
        name: "nightly notes".to_owned(),
        description: None,
        prompt: "say hello".to_owned(),
        cron: Some("0 3 * * *".to_owned()),
        time_zone: "Asia/Yerevan".to_owned(),
        cwd: Some(env.work.display().to_string()),
        agent: AgentKind::Claude,
        model: None,
        permission_mode: Some(mode.to_owned()),
        enabled: false,
        max_run_secs: Some(600),
        max_turns: None,
        catch_up_days: None,
    };

    let refused = client.schedule_save(draft("bypassPermissions")).await;
    let accepted = client.schedule_save(draft("default")).await;

    let refused = refused.unwrap_err();
    assert!(
        format!("{refused:?}").contains("only in the default permission mode"),
        "{refused:?}"
    );
    assert!(accepted.is_ok(), "{accepted:?}");
}

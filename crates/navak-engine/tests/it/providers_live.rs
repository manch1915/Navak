//! Live: the real `claude` CLI on a custom provider served by the local fake model
//! server. `cargo test -p navak-engine --test it providers_live:: -- --ignored`.
//!
//! Nothing reaches a paid model: the provider's address is the fake server on
//! `127.0.0.1`, the key is random, and Claude Code reads its user settings from an
//! empty folder of the test. The repository and its "remote" are both in the test's
//! temporary folder.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use common::{Settings, TestEnv, wait_item};
use navak_core::event::AgentEvent;
use navak_core::model::{QueueStatus, SessionId, SessionState};
use navak_core::request::{RequestAnswer, RequestDecision};
use navak_fake_llm::{FakeLlm, Options};
use navak_ipc::{Client, Event, OutboxQuery, SaveProvider};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = navak_win::spawn::command("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A repository with one commit in `env.work`, and a bare "remote" beside it.
fn repository_with_a_local_remote(env: &TestEnv) -> std::path::PathBuf {
    let remote = env.home().join("remote.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "-q"]);
    git(&env.work, &["init", "-q", "-b", "main"]);
    git(&env.work, &["config", "user.email", "test@example.invalid"]);
    git(&env.work, &["config", "user.name", "Navak Test"]);
    std::fs::write(env.work.join("README.txt"), "provider test\n").unwrap();
    git(&env.work, &["add", "README.txt"]);
    git(&env.work, &["commit", "-q", "-m", "first"]);
    git(
        &env.work,
        &["remote", "add", "origin", &remote.display().to_string()],
    );
    remote
}

/// A key nobody else uses, so finding it anywhere is a leak of this test's key.
fn random_key() -> String {
    format!(
        "sk-test-{:016x}{:016x}",
        std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 1),
        std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 2)
    )
}

/// An engine that finds the real `claude` and gives it an empty settings folder.
///
/// One test at a time: Windows' credential store loses updates when several processes
/// write to it at once. The guard is the first binding of each test.
async fn live_engine(name: &str) -> (tokio::sync::MutexGuard<'static, ()>, TestEnv, Client) {
    static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let serial = ONE_AT_A_TIME.lock().await;
    let mut env = TestEnv::with(name, Settings::default());
    std::fs::write(
        env.config_path(),
        format!(
            "schema_version = 7\n\
             [sessions]\nidle_sleep_seconds = 60\n\
             [claude]\nstrict_mcp_config = true\nmcp_config = []\nsetting_sources = ''\n\
             [history]\nrescan_minutes = 0\nprojects_dir = '{}'\n\
             [notifications]\nenabled = false\n\
             [tray]\nenabled = false\n\
             [search]\nenabled = false\n",
            env.home().join("history").display()
        ),
    )
    .unwrap();
    env.fake = env.home().join("unused.exe");
    let config = env.home().join("claude-config");
    std::fs::create_dir_all(&config).unwrap();
    env.extra_env
        .push(("CLAUDE_CONFIG_DIR".to_owned(), config.display().to_string()));
    env.start_engine().await;
    let client = env.client().await;
    (serial, env, client)
}

/// A provider at the fake server, and a session on it in `env.work`.
async fn session_on_fake(env: &TestEnv, client: &Client, server: &FakeLlm, key: &str) -> SessionId {
    let draft: SaveProvider = serde_json::from_value(serde_json::json!({
        "name": "Fake", "compat": "anthropic", "base_url": server.base_url(),
        "main_model": "fake-main", "models": [{"id": "fake-main"}], "key": key,
    }))
    .unwrap();
    let provider = client.providers_save(draft).await.unwrap().provider.id;
    let mut new = env.new_session();
    new.provider = Some(provider);
    client.create_session(new).await.unwrap().id
}

/// Sends `text` and waits for the end of the turn. Requests the agent opens are
/// allowed once when `allow` is set, and fail the test otherwise.
async fn turn(client: &Client, session: &SessionId, text: &str, allow: bool) -> String {
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();
    let sent = client.send(session.clone(), text, false).await.unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            match events.next().await {
                Some(Event::SessionEvent {
                    event: AgentEvent::TurnCompleted(summary),
                    ..
                }) => break summary.result.unwrap_or_default(),
                Some(Event::RequestOpened { request }) if allow => {
                    client
                        .answer_request(request.id, RequestAnswer::new(RequestDecision::AllowOnce))
                        .await
                        .unwrap();
                }
                Some(Event::RequestOpened { request }) => {
                    panic!("the push reached a permission prompt: {request:?}")
                }
                Some(Event::SessionState {
                    state: SessionState::Failed,
                    last_error,
                    ..
                }) => panic!("the session failed: {last_error:?}"),
                Some(_) => {}
                None => panic!("the event stream closed"),
            }
        }
    })
    .await
    .expect("no end of the turn within three minutes");
    wait_item(client, session, sent.id, QueueStatus::Done).await;
    answer
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the claude CLI; talks only to the local fake model server"]
async fn live_claude_on_a_custom_provider_should_send_its_push_to_the_outbox() {
    let key = random_key();
    let server = FakeLlm::start(Options {
        key: Some(key.clone()),
        command: Some("git push origin main".to_owned()),
        record_bodies: true,
        max_tool_calls: 1,
        ..Options::default()
    })
    .await
    .unwrap();
    let (_serial, env, client) = live_engine("live-provider-push").await;
    let remote = repository_with_a_local_remote(&env);
    let session = session_on_fake(&env, &client, &server, &key).await;

    let answer = turn(&client, &session, "push the branch", false).await;

    eprintln!("answer: {answer}");
    let requests = server.requests();
    let tool_output = requests
        .iter()
        .find_map(|r| r.tool_output.clone())
        .unwrap_or_default();
    eprintln!("tool output: {tool_output}");
    assert_eq!(
        git(
            remote.parent().unwrap(),
            &["ls-remote", &remote.display().to_string()]
        )
        .trim(),
        "",
        "the push reached the remote"
    );
    let entries = client.outbox(OutboxQuery::default()).await.unwrap().entries;
    assert!(
        entries
            .iter()
            .any(|e| e.class == "git_push" && e.text.contains("git push")),
        "no push in the outbox: {entries:?}"
    );
    assert!(requests.iter().all(|r| !r.key_elsewhere), "{requests:?}");
    assert!(
        !requests.is_empty()
            && requests
                .iter()
                .all(|r| r.model.as_deref().is_none_or(|m| m == "fake-main")),
        "{requests:?}"
    );
    let runtime = client.session_runtime(session.clone()).await.unwrap();
    assert!(!runtime.outbox_unguarded);
    server.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the claude CLI; talks only to the local fake model server"]
async fn live_claude_on_a_custom_provider_should_not_show_the_key_to_its_shell() {
    let key = random_key();
    let server = FakeLlm::start(Options {
        key: Some(key.clone()),
        command: Some("env | sort".to_owned()),
        record_bodies: true,
        max_tool_calls: 1,
        ..Options::default()
    })
    .await
    .unwrap();
    let (_serial, env, client) = live_engine("live-provider-env").await;
    let session = session_on_fake(&env, &client, &server, &key).await;

    turn(&client, &session, "list the environment", true).await;

    let requests = server.requests();
    let tool_output = requests
        .iter()
        .find_map(|r| r.tool_output.clone())
        .expect("the shell's output never reached the model");
    assert!(tool_output.contains("PATH="), "{tool_output}");
    assert!(
        requests.iter().all(|r| !r.key_elsewhere),
        "the key reached the model outside its header"
    );
    assert!(!tool_output.contains("<key>"), "{tool_output}");
    for name in [
        "ANTHROPIC_API_KEY=",
        "ANTHROPIC_AUTH_TOKEN=",
        "NAVAK_HOOK_TOKEN=",
    ] {
        assert!(!tool_output.contains(name), "{name} in {tool_output}");
    }
    server.stop();
}

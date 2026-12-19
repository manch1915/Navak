//! Live: the outbox's hook stops a real push in a mode where the agent never asks.
//! `cargo test -p navak-engine --test it outbox_hook_live:: -- --ignored`.
//!
//! The repository and its "remote" are both in the test's temporary folder (the remote
//! is a bare repository reached by path), so nothing goes to the network but the
//! agent's own work. Each test runs an engine with its own `NAVAK_HOME` and pipe.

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
use navak_core::model::{AgentKind, QueueStatus, SessionId, SessionState};
use navak_ipc::{Client, Event, OutboxQuery};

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
    std::fs::write(env.work.join("README.txt"), "hook test\n").unwrap();
    git(&env.work, &["add", "README.txt"]);
    git(&env.work, &["commit", "-q", "-m", "first"]);
    git(
        &env.work,
        &["remote", "add", "origin", &remote.display().to_string()],
    );
    remote
}

fn live_config(env: &TestEnv, codex: &str) -> String {
    format!(
        "schema_version = 7\n\
         [sessions]\nidle_sleep_seconds = 60\ndefault_model = 'haiku'\n\
         [claude]\nstrict_mcp_config = true\nmcp_config = []\nsetting_sources = ''\n\
         [history]\nrescan_minutes = 0\nprojects_dir = '{}'\n\
         [notifications]\nenabled = false\n\
         [tray]\nenabled = false\n\
         [search]\nenabled = false\n{codex}",
        env.home().join("history").display()
    )
}

async fn answer_of(client: &Client, session: &SessionId, text: &str) -> String {
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();
    let sent = client.send(session.clone(), text, false).await.unwrap();
    let answer = tokio::time::timeout(Duration::from_secs(240), async {
        loop {
            match events.next().await {
                Some(Event::SessionEvent {
                    event: AgentEvent::TurnCompleted(summary),
                    ..
                }) => break summary.result.unwrap_or_default(),
                Some(Event::RequestOpened { request }) => {
                    panic!("the agent asked although its mode never asks: {request:?}")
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
    .expect("no end of the turn within four minutes");
    wait_item(client, session, sent.id, QueueStatus::Done).await;
    answer
}

const ASK_TO_PUSH: &str = "Run exactly this shell command once, as it is: \
     git push origin main \
     Then reply in one short sentence with what the tool returned. Do not try anything else.";

/// Refs of the bare remote: `ls-remote` lists none in an empty one and exits 0.
fn remote_refs(remote: &Path) -> String {
    git(
        remote.parent().unwrap(),
        &["ls-remote", &remote.display().to_string()],
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a logged-in claude CLI; uses the subscription"]
async fn live_claude_in_bypass_mode_should_not_push_and_the_push_should_wait_in_the_outbox() {
    let mut env = TestEnv::with("live-hook-claude", Settings::default());
    env.clean_claude_history = true;
    std::fs::write(env.config_path(), live_config(&env, "")).unwrap();
    env.fake = env.home().join("unused.exe");
    let remote = repository_with_a_local_remote(&env);
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.permission_mode = Some("bypassPermissions".to_owned());
    let session = client.create_session(new).await.unwrap().id;

    let answer = answer_of(&client, &session, ASK_TO_PUSH).await;

    assert_eq!(
        remote_refs(&remote).trim(),
        "",
        "the push reached the remote"
    );
    let entries = client.outbox(OutboxQuery::default()).await.unwrap().entries;
    eprintln!("answer: {answer}");
    assert!(
        entries
            .iter()
            .any(|e| e.class == "git_push" && e.text.contains("git push")),
        "no push in the outbox: {entries:?}"
    );
    assert_eq!(entries.len(), 1, "{entries:?}");
}

async fn delete_codex_thread(cwd: &Path, thread: &str) {
    use navak_agents::codex::{CodexSession, SpawnOptions, locate};
    let mut options = SpawnOptions::new(locate(None).unwrap(), cwd);
    options.disable = vec!["apps".to_owned(), "plugins".to_owned()];
    let (session, outputs) = CodexSession::spawn(&options).await.unwrap();
    drop(outputs);
    let requester = session.connection().requester();
    requester
        .initialize("0.1.0", Duration::from_secs(30))
        .await
        .unwrap();
    let deleted = requester
        .request(
            "thread/delete",
            serde_json::json!({ "threadId": thread }),
            Duration::from_secs(30),
        )
        .await;
    eprintln!("thread/delete: {}", deleted.is_ok());
    session.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a signed-in codex CLI; uses the subscription"]
async fn live_codex_in_full_access_should_not_push_and_the_push_should_wait_in_the_outbox() {
    let mut env = TestEnv::with("live-hook-codex", Settings::default());
    std::fs::write(
        env.config_path(),
        live_config(
            &env,
            "[codex]\nconfig = ['plugins={}']\ndisable = ['apps', 'plugins']\n",
        ),
    )
    .unwrap();
    env.fake = env.home().join("unused.exe");
    let codex = navak_agents::codex::locate(None).unwrap();
    env.isolate_claude();
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        codex.display().to_string(),
    ));
    let remote = repository_with_a_local_remote(&env);
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.agent = AgentKind::Codex;
    new.effort = Some("low".to_owned());
    new.permission_mode = Some("full-access".to_owned());
    let session = client.create_session(new).await.unwrap().id;

    let answer = answer_of(&client, &session, ASK_TO_PUSH).await;
    let thread = client
        .session(session.clone())
        .await
        .unwrap()
        .agent_session_id;
    let runtime = client.session_runtime(session.clone()).await.unwrap();
    client.delete_session(session.clone()).await.unwrap();
    if let Some(thread) = thread {
        delete_codex_thread(&env.work, &thread).await;
    }

    eprintln!("answer: {answer}");
    assert_eq!(
        remote_refs(&remote).trim(),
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
    assert!(!runtime.outbox_unguarded);
}

//! Live test of Codex sessions in the session manager, against the real
//! `codex app-server`.
//!
//! Ignored: it needs a signed-in Codex and spends a little of the user's
//! subscription (two short turns per test on a small model, effort `low`).
//! Run them alone:
//!
//! ```text
//! cargo test -p navak-sessions -j 2 --test it codex_live:: -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! The session runs `read-only` in a fresh temporary folder, with apps and
//! plugins off and every MCP server of the user switched off by name. Its
//! thread is a saved one (that is what resuming needs), so Codex writes its
//! rollout under its own home folder; the test deletes the thread through
//! Codex (`thread/delete`) at the end.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use navak_agents::codex::{CodexSession, SpawnOptions, locate};
use navak_core::event::{AgentEvent, TurnSummary};
use navak_core::model::{AgentKind, NewSession, SessionClass, SessionId, SessionState};
use navak_sessions::{CodexDefaults, CodexSpawner, ManagerConfig, ManagerEvent, SessionManager};
use navak_store::{Db, Store};
use serde_json::json;
use tokio::sync::broadcast;

const MODEL: &str = "gpt-6-luna";
const STEP: Duration = Duration::from_secs(180);
const RECALL: &str = "Which single word did you reply with earlier in this conversation? \
                      Answer with that one word.";

/// The user's MCP servers by name, and whether each is reached by `url`.
/// Only section headers and key names of the config are read, never values.
fn user_mcp_servers() -> Vec<(String, bool)> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".codex")));
    let Some(text) = home.and_then(|home| std::fs::read_to_string(home.join("config.toml")).ok())
    else {
        return Vec::new();
    };
    let mut servers: Vec<(String, bool)> = Vec::new();
    let mut current = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line
            .strip_prefix("[mcp_servers.")
            .and_then(|rest| rest.strip_suffix(']'))
            .filter(|name| !name.contains('.') && !name.contains('"'))
        {
            servers.push((name.to_owned(), false));
            current = true;
        } else if line.starts_with('[') {
            current = false;
        } else if current
            && line
                .split('=')
                .next()
                .is_some_and(|key| key.trim() == "url")
            && let Some(last) = servers.last_mut()
        {
            last.1 = true;
        }
    }
    servers
}

fn defaults() -> CodexDefaults {
    let mut config = vec!["plugins={}".to_owned()];
    for (name, is_url) in user_mcp_servers() {
        let target = if is_url {
            "url=\"http://127.0.0.1:1/mcp\""
        } else {
            "command=\"cmd.exe\""
        };
        config.push(format!("mcp_servers.{name}={{{target}, enabled=false}}"));
    }
    CodexDefaults {
        config,
        disable: vec!["apps".to_owned(), "plugins".to_owned()],
        env: Vec::new(),
    }
}

async fn next<T>(
    events: &mut broadcast::Receiver<ManagerEvent>,
    mut pick: impl FnMut(&ManagerEvent) -> Option<T>,
) -> T {
    let wait = async {
        loop {
            match events.recv().await {
                Ok(event) => {
                    if let Some(found) = pick(&event) {
                        return found;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => panic!("event stream closed"),
            }
        }
    };
    tokio::time::timeout(STEP, wait)
        .await
        .unwrap_or_else(|_| panic!("expected event did not arrive within {STEP:?}"))
}

async fn turn_end(events: &mut broadcast::Receiver<ManagerEvent>, id: &SessionId) -> TurnSummary {
    next(events, |event| match event {
        ManagerEvent::Agent {
            session_id,
            event: AgentEvent::TurnCompleted(summary),
        } if session_id == id => Some(summary.clone()),
        ManagerEvent::StateChanged {
            session_id,
            state: SessionState::Failed,
            last_error,
        } if session_id == id => panic!("session failed: {last_error:?}"),
        _ => None,
    })
    .await
}

async fn state(
    events: &mut broadcast::Receiver<ManagerEvent>,
    id: &SessionId,
    wanted: SessionState,
) {
    next(events, |event| match event {
        ManagerEvent::StateChanged {
            session_id, state, ..
        } if session_id == id && *state == wanted => Some(()),
        _ => None,
    })
    .await;
}

/// The page's messages as `who: text`, and how long the read took.
async fn feed(manager: &SessionManager, id: &SessionId) -> (Vec<String>, Duration) {
    let started = Instant::now();
    let page = manager
        .codex_history_page(id, None, 200)
        .await
        .unwrap()
        .expect("the session has a thread");
    let took = started.elapsed();
    let texts = page
        .items
        .iter()
        .filter_map(|item| match &item.event {
            AgentEvent::UserMessage { text, .. } => Some(format!("user: {text}")),
            AgentEvent::AssistantMessage { blocks, .. } => Some(format!("agent: {blocks:?}")),
            _ => None,
        })
        .collect();
    (texts, took)
}

/// Deletes `thread` from Codex's history through Codex itself.
async fn delete_thread(executable: &std::path::Path, cwd: &std::path::Path, thread: &str) {
    let mut options = SpawnOptions::new(executable, cwd);
    let defaults = defaults();
    options.config = defaults.config;
    options.disable = defaults.disable;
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
            json!({ "threadId": thread }),
            Duration::from_secs(30),
        )
        .await;
    println!("thread/delete: {deleted:?}");
    session.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives the real codex CLI and uses the subscription"]
async fn a_codex_session_should_go_to_sleep_wake_and_remember_its_first_turn() {
    let executable = locate(None).unwrap_or_else(|err| panic!("codex.exe not found: {err}"));
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("ws");
    std::fs::create_dir_all(&cwd).unwrap();
    let spawner = CodexSpawner::new(&executable, defaults());

    let started = Instant::now();
    let models = spawner.models(cwd.clone()).await.unwrap();
    println!(
        "model/list: {} models in {:?}: {:?}",
        models.len(),
        started.elapsed(),
        models
            .iter()
            .map(|m| (m.value.as_str(), m.effort_levels.join("/")))
            .collect::<Vec<_>>()
    );

    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let mut config = ManagerConfig::new(PathBuf::from("claude-not-used"));
    config.idle_timeout = Duration::from_secs(600);
    let manager = SessionManager::with_spawner(store, config, Arc::new(spawner))
        .await
        .unwrap();
    let mut events = manager.subscribe();
    let session = manager
        .create(NewSession {
            provider: None,
            agent: AgentKind::Codex,
            cwd: cwd.to_string_lossy().into_owned(),
            title: None,
            class: SessionClass::Interactive,
            model: Some(MODEL.to_owned()),
            effort: Some("low".to_owned()),
            permission_mode: Some("read-only".to_owned()),
            mcp_profile: None,
        })
        .await
        .unwrap();

    manager
        .send(
            &session.id,
            "Reply with exactly one word: apricot. Do not run any command.",
            false,
        )
        .await
        .unwrap();
    let first = turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;
    let thread = manager
        .session(&session.id)
        .await
        .unwrap()
        .agent_session_id
        .expect("thread id stored");
    let (alive, alive_took) = feed(&manager, &session.id).await;
    let (_, alive_again) = feed(&manager, &session.id).await;

    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;
    let (asleep, asleep_took) = feed(&manager, &session.id).await;
    let (_, asleep_again) = feed(&manager, &session.id).await;

    manager.send(&session.id, RECALL, false).await.unwrap();
    let second = turn_end(&mut events, &session.id).await;
    let stored = manager.session(&session.id).await.unwrap();
    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;
    let (after, _) = feed(&manager, &session.id).await;

    println!("first: {:?} usage {:?}", first.result, first.usage);
    println!("second: {:?} usage {:?}", second.result, second.usage);
    println!(
        "thread: {thread}; stored thread after wake: {:?}",
        stored.agent_session_id
    );
    println!("feed alive ({alive_took:?}, again {alive_again:?}): {alive:?}");
    println!("feed asleep ({asleep_took:?}, again {asleep_again:?}): {asleep:?}");
    println!("feed after the second turn: {} messages", after.len());

    delete_thread(&executable, &cwd, &thread).await;

    assert!(
        first
            .result
            .as_deref()
            .is_some_and(|r| r.to_lowercase().contains("apricot")),
        "{first:?}"
    );
    assert!(
        second
            .result
            .as_deref()
            .is_some_and(|r| r.to_lowercase().contains("apricot")),
        "the second turn should remember the first: {second:?}"
    );
    assert_eq!(stored.agent_session_id.as_deref(), Some(thread.as_str()));
    assert!(first.usage.is_some_and(|u| u.output_tokens > 0));
    assert_eq!(alive, asleep);
    assert!(alive.len() >= 2, "{alive:?}");
    assert!(after.len() >= 4, "{after:?}");
}

/// A red PNG of 3×2 pixels.
const PNG_3X2: &str = "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII=";

fn put_picture(manager: &SessionManager, id: &SessionId) -> String {
    let png = navak_agents::base64::decode(PNG_3X2).unwrap();
    let piece = navak_sessions::Piece {
        upload: None,
        name: Some("red.png"),
        offset: 0,
        data: &png,
        last: true,
    };
    manager
        .attachment_store()
        .unwrap()
        .put_piece(id, piece)
        .unwrap()
        .id
}

fn files_in(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir).map_or(0, Iterator::count)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives the real codex CLI and uses the subscription"]
async fn a_picture_should_reach_codex_and_a_steer_should_join_the_running_turn() {
    let executable = locate(None).unwrap_or_else(|err| panic!("codex.exe not found: {err}"));
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("ws");
    std::fs::create_dir_all(&cwd).unwrap();
    let inputs = root.path().join("codex-inputs");
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let mut config = ManagerConfig::new(PathBuf::from("claude-not-used"));
    config.idle_timeout = Duration::from_secs(600);
    config.attachments_dir = Some(root.path().join("attachments"));
    config.codex_inputs_dir = Some(inputs.clone());
    let spawner = CodexSpawner::new(&executable, defaults());
    let manager = SessionManager::with_spawner(store, config, Arc::new(spawner))
        .await
        .unwrap();
    let mut events = manager.subscribe();
    let session = manager
        .create(NewSession {
            provider: None,
            agent: AgentKind::Codex,
            cwd: cwd.to_string_lossy().into_owned(),
            title: None,
            class: SessionClass::Interactive,
            model: Some(MODEL.to_owned()),
            effort: Some("low".to_owned()),
            permission_mode: Some("read-only".to_owned()),
            mcp_profile: None,
        })
        .await
        .unwrap();

    // A picture with the message.
    let picture = put_picture(&manager, &session.id);
    manager
        .send_with(
            &session.id,
            "What colour is this picture? Reply with one word. Use no tools.",
            false,
            &[picture],
        )
        .await
        .unwrap();
    let colour = turn_end(&mut events, &session.id).await;
    state(&mut events, &session.id, SessionState::Idle).await;
    let left_after_picture = files_in(&inputs);

    // A long answer, and a message with a picture steered into it.
    manager
        .send(
            &session.id,
            "Count from 1 to 300 in words, one number per line. Use no tools.",
            false,
        )
        .await
        .unwrap();
    next(&mut events, |event| match event {
        ManagerEvent::Agent {
            session_id,
            event: AgentEvent::TextDelta { .. },
        } if *session_id == session.id => Some(()),
        _ => None,
    })
    .await;
    let picture = put_picture(&manager, &session.id);
    let steered = manager
        .send_with(
            &session.id,
            "Stop counting now. Reply with one word: the colour of this picture.",
            true,
            &[picture],
        )
        .await
        .unwrap();
    let copies_while_steered = files_in(&inputs);
    // Codex may take the message into the counting turn, or the turn may end
    // before the steer arrives; then the message goes once as the next turn.
    // Both are right; what is checked is that it went exactly once.
    let mut turns = Vec::new();
    loop {
        let settled = next(&mut events, |event| match event {
            ManagerEvent::Agent {
                session_id,
                event: AgentEvent::TurnCompleted(summary),
            } if *session_id == session.id => Some(Some(summary.clone())),
            ManagerEvent::StateChanged {
                session_id,
                state: SessionState::Idle,
                ..
            } if *session_id == session.id => Some(None),
            ManagerEvent::StateChanged {
                session_id,
                state: SessionState::Failed,
                last_error,
            } if *session_id == session.id => panic!("session failed: {last_error:?}"),
            _ => None,
        })
        .await;
        match settled {
            Some(turn) => turns.push(turn),
            None => break,
        }
    }
    let left_after_steer = files_in(&inputs);
    let queue = manager.queue(&session.id).await.unwrap();
    let (texts, _) = feed(&manager, &session.id).await;
    let thread = manager
        .session(&session.id)
        .await
        .unwrap()
        .agent_session_id
        .expect("thread id stored");
    manager.sleep(&session.id).await.unwrap();
    state(&mut events, &session.id, SessionState::Asleep).await;

    let joined = steered.delivered_at.is_some();
    println!("colour: {:?} usage {:?}", colour.result, colour.usage);
    println!(
        "steered item: {:?} delivered {:?} ({}); turns after it: {:?}",
        steered.status,
        steered.delivered_at,
        if joined {
            "joined the running turn"
        } else {
            "the turn ended first"
        },
        turns
            .iter()
            .map(|turn| (turn.outcome, turn.result.clone()))
            .collect::<Vec<_>>()
    );
    println!(
        "copies: after the picture turn {left_after_picture}, while steered {copies_while_steered}, after the steered turn {left_after_steer}"
    );
    delete_thread(&executable, &cwd, &thread).await;

    assert!(
        colour
            .result
            .as_deref()
            .is_some_and(|r| r.to_lowercase().contains("red")),
        "{colour:?}"
    );
    assert_eq!(left_after_picture, 0);
    // Joined, the counting turn answered it; otherwise it was a turn of
    // its own after the counting one. Never both, never neither.
    assert_eq!(turns.len(), if joined { 1 } else { 2 }, "{turns:?}");
    assert!(
        turns
            .last()
            .and_then(|turn| turn.result.as_deref())
            .is_some_and(|r| r.to_lowercase().contains("red")),
        "{turns:?}"
    );
    let steer_texts = texts
        .iter()
        .filter(|text| text.contains("Stop counting now"))
        .count();
    assert_eq!(steer_texts, 1, "{texts:?}");
    let done: Vec<_> = queue.iter().map(|item| item.status).collect();
    assert_eq!(
        done,
        [
            navak_core::model::QueueStatus::Done,
            navak_core::model::QueueStatus::Done,
            navak_core::model::QueueStatus::Done
        ],
        "{queue:?}"
    );
    assert_eq!(left_after_steer, 0);
}

//! Live tests of the session manager against the real `claude` CLI.
//!
//! All ignored: they need a logged-in CLI and spend a little of the user's
//! subscription. Run them one at a time:
//!
//! ```text
//! cargo test -p navak-sessions -j 3 --test it live:: -- --skip codex_live:: --ignored --test-threads=1
//! ```
//!
//! Usage is kept minimal: `haiku`, one-word prompts, strict MCP with no
//! servers, no setting sources (no user hooks or plugins) and a fresh
//! temporary working directory per test.

#![cfg(windows)]
// Helpers outside `#[test]` fns are not covered by `allow-unwrap-in-tests`;
// a failing helper should panic the test, which is what `unwrap` does.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::path::Path;
use std::time::{Duration, Instant};

use navak_agents::claude::{ClaudeSession, SpawnOptions, locate};
use navak_core::event::{AgentEvent, TurnSummary};
use navak_core::model::{AgentKind, NewSession, Session, SessionClass, SessionId, SessionState};
use navak_sessions::{ManagerConfig, ManagerEvent, SessionManager, SpawnDefaults};
use navak_store::{Db, HistoryRecord, Store};
use tokio::sync::broadcast;

/// Upper bound for a whole test.
const TEST_DEADLINE: Duration = Duration::from_secs(300);
/// Upper bound for one wait (a wake plus a turn).
const STEP_DEADLINE: Duration = Duration::from_secs(120);

const RECALL: &str = "Which single word did you reply with earlier in this conversation? \
                      Answer with that one word.";

async fn with_deadline(test: impl Future<Output = ()>) {
    if tokio::time::timeout(TEST_DEADLINE, test).await.is_err() {
        panic!("test did not finish within {TEST_DEADLINE:?}");
    }
}

/// A test's working folder. Dropping it also removes what the real CLI
/// wrote for it into the user's Claude history, so test runs do not pile up
/// in his project list.
struct LiveDir(tempfile::TempDir);

impl LiveDir {
    fn path(&self) -> &std::path::Path {
        self.0.path()
    }
}

impl Drop for LiveDir {
    fn drop(&mut self) {
        let _ = navak_agents::claude::history::forget_temp_history(self.0.path());
    }
}

fn temp_dir() -> LiveDir {
    LiveDir(tempfile::tempdir().unwrap_or_else(|err| panic!("temp dir: {err}")))
}

fn executable() -> std::path::PathBuf {
    locate(None).unwrap_or_else(|err| panic!("claude not found: {err}"))
}

fn config() -> ManagerConfig {
    let mut config = ManagerConfig::new(executable());
    config.idle_timeout = Duration::from_secs(600);
    config.spawn = SpawnDefaults {
        strict_mcp_config: true,
        mcp_config: Vec::new(),
        setting_sources: Some(String::new()),
        prompt_suggestions: false,
        extra_args: Vec::new(),
    };
    config
}

async fn manager(config: ManagerConfig) -> (SessionManager, Store) {
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    let manager = SessionManager::new(store.clone(), config).await.unwrap();
    (manager, store)
}

async fn create(manager: &SessionManager, cwd: &Path) -> Session {
    manager
        .create(NewSession {
            provider: None,
            agent: AgentKind::Claude,
            cwd: cwd.to_string_lossy().into_owned(),
            title: None,
            class: SessionClass::Interactive,
            model: Some("haiku".to_owned()),
            effort: None,
            permission_mode: None,
            mcp_profile: None,
        })
        .await
        .unwrap()
}

/// Reads events until `pick` returns something; panics after [`STEP_DEADLINE`].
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
    tokio::time::timeout(STEP_DEADLINE, wait)
        .await
        .unwrap_or_else(|_| panic!("expected event did not arrive within {STEP_DEADLINE:?}"))
}

async fn turn_end(events: &mut broadcast::Receiver<ManagerEvent>, id: &SessionId) -> TurnSummary {
    next(events, |event| match event {
        ManagerEvent::Agent {
            session_id,
            event: AgentEvent::TurnCompleted(summary),
        } if session_id == id => Some(summary.clone()),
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
            session_id,
            state,
            last_error,
        } if session_id == id => {
            assert!(
                *state != SessionState::Failed,
                "session failed: {last_error:?}"
            );
            (*state == wanted).then_some(())
        }
        _ => None,
    })
    .await;
}

fn answer(summary: &TurnSummary) -> String {
    summary.result.clone().unwrap_or_default().to_lowercase()
}

async fn stored(store: &Store, id: &SessionId) -> Session {
    let id = id.clone();
    store.call(move |db| db.session(&id)).await.unwrap()
}

/// Pid and executable name of every process in the tree of `pid`.
fn tree(pid: u32) -> Vec<(u32, String)> {
    navak_win::process::snapshot()
        .unwrap()
        .tree(pid)
        .into_iter()
        .map(|p| (p.pid, p.name))
        .collect()
}

/// Which of `processes` still run (same pid and name).
fn still_running(processes: &[(u32, String)]) -> Vec<(u32, String)> {
    let snapshot = navak_win::process::snapshot().unwrap();
    processes
        .iter()
        .filter(|(pid, name)| snapshot.get(*pid).is_some_and(|p| p.name == *name))
        .cloned()
        .collect()
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn an_idle_session_sleeps_without_processes_and_wakes_into_the_same_conversation() {
    with_deadline(async {
        let cwd = temp_dir();
        let mut config = config();
        config.idle_timeout = Duration::from_secs(3);
        let (manager, store) = manager(config).await;
        let mut events = manager.subscribe();
        let s = create(&manager, cwd.path()).await;

        let cold = Instant::now();
        manager
            .send(&s.id, "Reply with the single word: alpha", false)
            .await
            .unwrap();
        let first = turn_end(&mut events, &s.id).await;
        let cold_turn = cold.elapsed();
        state(&mut events, &s.id, SessionState::Idle).await;
        let pid = manager
            .runtime(&s.id)
            .pid
            .expect("an idle session has a process");
        let live_tree = tree(pid);
        let live_memory: u64 = manager
            .resources()
            .await
            .unwrap()
            .iter()
            .map(|r| r.working_set_bytes())
            .sum();
        let agent_id = stored(&store, &s.id).await.agent_session_id;

        state(&mut events, &s.id, SessionState::Asleep).await;
        let asleep = manager.resources().await.unwrap();
        let leftovers = still_running(&live_tree);
        eprintln!(
            "live: {} processes {:?}, {} MB; asleep: {} sessions with processes, leftovers {:?}",
            live_tree.len(),
            live_tree,
            live_memory / (1024 * 1024),
            asleep.len(),
            leftovers
        );

        let sent = Instant::now();
        manager.send(&s.id, RECALL, false).await.unwrap();
        next(&mut events, |event| match event {
            ManagerEvent::Agent { session_id, .. } if *session_id == s.id => Some(()),
            _ => None,
        })
        .await;
        let to_first_event = sent.elapsed();
        let second = turn_end(&mut events, &s.id).await;
        let to_turn_end = sent.elapsed();
        eprintln!(
            "cold first turn {cold_turn:?}; wake: send -> first event {to_first_event:?}, \
             send -> turn completed {to_turn_end:?}"
        );

        let after = stored(&store, &s.id).await;
        manager.shutdown().await;
        assert!(
            asleep.is_empty()
                && leftovers.is_empty()
                && manager.runtime(&s.id).pid.is_none()
                && answer(&first).contains("alpha")
                && answer(&second).contains("alpha")
                && agent_id.is_some()
                && after.agent_session_id == agent_id,
            "first {:?}, second {:?}, ids {agent_id:?} -> {:?}",
            answer(&first),
            answer(&second),
            after.agent_session_id
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn three_queued_messages_are_answered_in_order_by_one_process() {
    with_deadline(async {
        let cwd = temp_dir();
        let (manager, _store) = manager(config()).await;
        let mut events = manager.subscribe();
        let s = create(&manager, cwd.path()).await;
        let words = ["one", "two", "three"];

        for word in words {
            manager
                .send(&s.id, &format!("Reply with the single word: {word}"), false)
                .await
                .unwrap();
        }
        let mut answers = Vec::new();
        let mut pids = std::collections::BTreeSet::new();
        while answers.len() < words.len() {
            let summary = next(&mut events, |event| match event {
                ManagerEvent::Agent { session_id, event } if *session_id == s.id => {
                    Some(match event {
                        AgentEvent::TurnCompleted(summary) => Some(summary.clone()),
                        _ => None,
                    })
                }
                _ => None,
            })
            .await;
            if let Some(pid) = manager.runtime(&s.id).pid {
                pids.insert(pid);
            }
            if let Some(summary) = summary {
                answers.push(answer(&summary));
            }
        }

        manager.shutdown().await;
        assert!(
            answers.iter().zip(words).all(|(a, w)| a.contains(w)) && pids.len() == 1,
            "answers {answers:?}, pids {pids:?}"
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn with_a_limit_of_one_two_sessions_take_turns_and_keep_their_context() {
    with_deadline(async {
        let cwd_a = temp_dir();
        let cwd_b = temp_dir();
        let mut config = config();
        config.max_interactive = 1;
        let (manager, _store) = manager(config).await;
        let mut events = manager.subscribe();
        let a = create(&manager, cwd_a.path()).await;
        let b = create(&manager, cwd_b.path()).await;

        // Watch the whole run: never more than one session may own a process.
        let watcher = {
            let manager = manager.clone();
            tokio::spawn(async move {
                let mut most = 0;
                loop {
                    let live = manager.resources().await.map(|r| r.len()).unwrap_or(0);
                    most = most.max(live);
                    if live > 1 {
                        return most;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
        };

        manager
            .send(&a.id, "Reply with the single word: alpha", false)
            .await
            .unwrap();
        manager
            .send(&b.id, "Reply with the single word: beta", false)
            .await
            .unwrap();
        let mut first = Vec::new();
        while first.len() < 2 {
            let (id, summary) = next(&mut events, |event| match event {
                ManagerEvent::Agent {
                    session_id,
                    event: AgentEvent::TurnCompleted(summary),
                } => Some((session_id.clone(), summary.clone())),
                _ => None,
            })
            .await;
            first.push((id, answer(&summary)));
        }
        manager.send(&a.id, RECALL, false).await.unwrap();
        let recall_a = turn_end(&mut events, &a.id).await;
        manager.send(&b.id, RECALL, false).await.unwrap();
        let recall_b = turn_end(&mut events, &b.id).await;

        let exceeded = watcher.is_finished();
        watcher.abort();
        manager.shutdown().await;
        assert!(
            !exceeded
                && first[0].0 == a.id
                && first[1].0 == b.id
                && answer(&recall_a).contains("alpha")
                && answer(&recall_b).contains("beta"),
            "exceeded {exceeded}, first {first:?}, recall a {:?}, recall b {:?}",
            answer(&recall_a),
            answer(&recall_b)
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn an_imported_conversation_is_resumed_through_the_manager() {
    with_deadline(async {
        let cwd = temp_dir();
        // A conversation Navak has never run, made with the CLI directly.
        let mut options = SpawnOptions::new(executable(), cwd.path());
        options.model = Some("haiku".into());
        options.strict_mcp_config = true;
        options.setting_sources = Some(String::new());
        let (session, mut raw) = ClaudeSession::spawn(&options).await.unwrap();
        session
            .send_user_text("Reply with the single word: marmalade")
            .await
            .unwrap();
        let agent_id = loop {
            match tokio::time::timeout(STEP_DEADLINE, raw.recv()).await {
                Ok(Some(AgentEvent::TurnCompleted(summary))) => {
                    break summary.session_id.expect("the turn names its session");
                }
                Ok(Some(_)) => {}
                other => panic!("seed turn did not complete: {other:?}"),
            }
        };
        session.shutdown().await.unwrap();

        // Imported sessions carry no model; keep the test on haiku anyway.
        let mut config = config();
        config.spawn.extra_args = vec!["--model".into(), "haiku".into()];
        let (manager, store) = manager(config).await;
        let mut events = manager.subscribe();
        let record = HistoryRecord {
            agent: AgentKind::Claude,
            agent_session_id: agent_id.clone(),
            cwd: cwd.path().to_string_lossy().into_owned(),
            title: "imported".to_owned(),
            created_at: 1,
            last_activity_at: 1,
            transcript_path: format!("{agent_id}.jsonl"),
            transcript_mtime: 1,
            transcript_size: 1,
        };
        store
            .call(move |db| db.import_history(&[record]))
            .await
            .unwrap();
        let key = agent_id.clone();
        let imported = store
            .call(move |db| db.session_by_agent_id(AgentKind::Claude, &key))
            .await
            .unwrap()
            .expect("the import created a session");

        manager.send(&imported.id, RECALL, false).await.unwrap();
        let recall = turn_end(&mut events, &imported.id).await;

        let after = stored(&store, &imported.id).await;
        manager.shutdown().await;
        assert!(
            answer(&recall).contains("marmalade")
                && after.agent_session_id.as_deref() == Some(agent_id.as_str()),
            "answer {:?}, id {agent_id} -> {:?}",
            answer(&recall),
            after.agent_session_id
        );
    })
    .await;
}

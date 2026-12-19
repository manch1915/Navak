//! Live tests of [`ClaudeSession`] against the real `claude` CLI.
//!
//! All ignored: they need a logged-in CLI and spend a little of the user's
//! subscription. Run them one at a time:
//!
//! ```text
//! cargo test -p navak-agents -j 3 --test it claude_live:: -- --ignored --test-threads=1
//! ```
//!
//! Usage is kept minimal: `haiku`, one-word prompts, no MCP servers and no
//! setting sources (so user hooks and plugins never fire), and a fresh
//! temporary working directory per test. Every test has an overall deadline
//! so a stuck CLI fails the test instead of hanging the run.

#![cfg(windows)]

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::Path;
use std::time::{Duration, Instant};

use navak_agents::claude::{ClaudeSession, PermissionMode, ShutdownOutcome, SpawnOptions, locate};
use navak_core::event::{AgentEvent, SessionInfo, TurnOutcome, TurnSummary};
use tokio::sync::mpsc::Receiver;

/// Upper bound for a whole test.
const TEST_DEADLINE: Duration = Duration::from_secs(240);
/// Upper bound for one turn.
const TURN_DEADLINE: Duration = Duration::from_secs(120);
/// How long a killed process may take to disappear.
const EXIT_DEADLINE: Duration = Duration::from_secs(10);

async fn with_deadline(test: impl Future<Output = ()>) {
    if tokio::time::timeout(TEST_DEADLINE, test).await.is_err() {
        panic!("test did not finish within {TEST_DEADLINE:?}");
    }
}

fn options(cwd: &Path, mode: PermissionMode) -> SpawnOptions {
    let executable = locate(None).unwrap_or_else(|err| panic!("claude not found: {err}"));
    let mut options = SpawnOptions::new(executable, cwd);
    options.model = Some("haiku".into());
    options.permission_mode = mode;
    options.strict_mcp_config = true;
    options.setting_sources = Some(String::new());
    options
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

async fn spawn(options: &SpawnOptions) -> (ClaudeSession, Receiver<AgentEvent>) {
    ClaudeSession::spawn(options)
        .await
        .unwrap_or_else(|err| panic!("spawn failed: {err}"))
}

/// Reads events until the current turn ends; panics on timeout or a closed stream.
async fn until_turn_end(events: &mut Receiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + TURN_DEADLINE;
    loop {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(event)) => {
                let done = matches!(event, AgentEvent::TurnCompleted(_));
                seen.push(event);
                if done {
                    return seen;
                }
            }
            Ok(None) => panic!("event stream closed mid-turn; got {seen:?}"),
            Err(_) => panic!("turn did not end within {TURN_DEADLINE:?}; got {seen:?}"),
        }
    }
}

/// Sends `text` and returns every event of the turn it starts.
async fn turn(
    session: &ClaudeSession,
    events: &mut Receiver<AgentEvent>,
    text: &str,
) -> Vec<AgentEvent> {
    session
        .send_user_text(text)
        .await
        .unwrap_or_else(|err| panic!("send failed: {err}"));
    until_turn_end(events).await
}

fn summary(events: &[AgentEvent]) -> &TurnSummary {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            AgentEvent::TurnCompleted(summary) => Some(summary),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no TurnCompleted in {events:?}"))
}

fn session_info(events: &[AgentEvent]) -> &SessionInfo {
    events
        .iter()
        .find_map(|event| match event {
            AgentEvent::SessionStarted(info) => Some(info.as_ref()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no SessionStarted in {events:?}"))
}

/// The final answer of a turn, lower-cased for loose comparison.
fn answer(events: &[AgentEvent]) -> String {
    summary(events)
        .result
        .clone()
        .unwrap_or_default()
        .to_lowercase()
}

/// Starts a conversation that has one distinctive word in its context and
/// shuts it down. Returns the session id.
async fn seed_session(cwd: &Path) -> String {
    let (session, mut events) = spawn(&options(cwd, PermissionMode::Default)).await;
    let first = turn(
        &session,
        &mut events,
        "Reply with the single word: marmalade",
    )
    .await;
    assert_eq!(summary(&first).outcome, TurnOutcome::Completed);
    let id = session_info(&first).session_id.clone();
    session
        .shutdown()
        .await
        .unwrap_or_else(|err| panic!("shutdown failed: {err}"));
    id
}

const RECALL: &str = "Which single word did you reply with earlier in this conversation? \
                      Answer with that one word.";

/// A process identity that survives PID reuse: the PID plus its creation
/// time in .NET ticks. A recycled PID has a later creation time, so it never
/// counts as the process that was captured.
type ProcessKey = (u32, u64);

/// Every process as `pid -> (parent pid, creation ticks)`.
async fn process_table() -> HashMap<u32, (u32, u64)> {
    let output = tokio::process::Command::from(navak_win::spawn::command("powershell"))
        .args([
            "-NoProfile",
            "-Command",
            "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId) $($_.CreationDate.Ticks)\" }",
        ])
        .output()
        .await
        .unwrap_or_else(|err| panic!("powershell failed to start: {err}"));
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let parent = parts.next()?.parse().ok()?;
            let created = parts.next()?.parse().ok()?;
            Some((pid, (parent, created)))
        })
        .collect()
}

/// `pid` and every process below it. A child counts only if it was created
/// after its parent, so an old process whose parent PID was later reused by
/// our process is not mistaken for a descendant.
async fn process_tree(pid: u32) -> BTreeSet<ProcessKey> {
    let table = process_table().await;
    let Some(&(_, root_created)) = table.get(&pid) else {
        panic!("process {pid} is not running");
    };
    let mut tree = BTreeSet::from([(pid, root_created)]);
    let mut stack = vec![(pid, root_created)];
    while let Some((parent, parent_created)) = stack.pop() {
        for (&child, &(child_parent, created)) in &table {
            if child_parent == parent && created >= parent_created && tree.insert((child, created))
            {
                stack.push((child, created));
            }
        }
    }
    tree
}

/// Polls until no process of `tree` is running, or panics after [`EXIT_DEADLINE`].
async fn assert_all_gone(tree: &BTreeSet<ProcessKey>) {
    let start = Instant::now();
    loop {
        let table = process_table().await;
        let alive: Vec<_> = tree
            .iter()
            .filter(|(pid, created)| table.get(pid).is_some_and(|&(_, now)| now == *created))
            .collect();
        if alive.is_empty() {
            return;
        }
        assert!(
            start.elapsed() < EXIT_DEADLINE,
            "still running after {EXIT_DEADLINE:?}: {alive:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Reads events until a shell tool call starts; returns the events seen.
async fn until_shell_call(events: &mut Receiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + TURN_DEADLINE;
    loop {
        match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Some(event)) => {
                let shell = matches!(
                    &event,
                    AgentEvent::ToolCallStarted { name, .. } if name == "Bash" || name == "PowerShell"
                );
                let ended = matches!(event, AgentEvent::TurnCompleted(_));
                seen.push(event);
                if shell {
                    return seen;
                }
                assert!(!ended, "turn ended without a shell call: {seen:?}");
            }
            Ok(None) => panic!("event stream closed; got {seen:?}"),
            Err(_) => panic!("no shell call within {TURN_DEADLINE:?}; got {seen:?}"),
        }
    }
}

const LONG_PING: &str = "Use the Bash tool to run exactly: ping -n 40 127.0.0.1  \
                         Do not do anything else first.";

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn second_turn_sees_the_first_turn() {
    with_deadline(async {
        let cwd = temp_dir();
        let (session, mut events) = spawn(&options(cwd.path(), PermissionMode::Default)).await;

        let first = turn(
            &session,
            &mut events,
            "Reply with the single word: marmalade",
        )
        .await;
        let second = turn(&session, &mut events, RECALL).await;

        assert!(
            answer(&second).contains("marmalade"),
            "first: {:?}, second: {:?}",
            answer(&first),
            answer(&second)
        );
        session.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn bash_tool_call_reports_start_and_result() {
    with_deadline(async {
        let cwd = temp_dir();
        let (session, mut events) =
            spawn(&options(cwd.path(), PermissionMode::BypassPermissions)).await;

        let seen = turn(
            &session,
            &mut events,
            "Use the Bash tool to run exactly: echo navak-live-123  Then tell me what it printed.",
        )
        .await;

        let bash_id = seen
            .iter()
            .find_map(|event| match event {
                AgentEvent::ToolCallStarted { id, name, .. } if name == "Bash" => Some(id.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no Bash call in {seen:?}"));
        let echoed = seen.iter().any(|event| {
            matches!(event, AgentEvent::ToolResult { tool_use_id, content, .. }
                if *tool_use_id == bash_id && content.contains("navak-live-123"))
        });
        assert!(echoed, "no matching ToolResult in {seen:?}");
        session.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn interrupt_stops_a_running_tool_and_the_session_continues() {
    with_deadline(async {
        let cwd = temp_dir();
        let (session, mut events) =
            spawn(&options(cwd.path(), PermissionMode::BypassPermissions)).await;

        session.send_user_text(LONG_PING).await.unwrap();
        until_shell_call(&mut events).await;
        // Let the arguments finish streaming so the command is really running.
        tokio::time::sleep(Duration::from_secs(3)).await;
        let asked = Instant::now();
        session.interrupt().await.unwrap();
        let rest = tokio::time::timeout(Duration::from_secs(15), until_turn_end(&mut events))
            .await
            .unwrap_or_else(|_| panic!("no turn end within 15 s of the interrupt"));
        let took = asked.elapsed();
        assert_eq!(
            summary(&rest).outcome,
            TurnOutcome::Interrupted,
            "after {took:?}: {rest:?}"
        );
        eprintln!(
            "interrupt -> turn end: {took:?}, reason {:?}",
            summary(&rest).terminal_reason
        );

        let next = turn(&session, &mut events, "Reply with the single word: beta").await;
        assert!(
            summary(&next).outcome == TurnOutcome::Completed && answer(&next).contains("beta"),
            "{next:?}"
        );
        session.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn plan_mode_and_model_are_reported_by_the_cli() {
    with_deadline(async {
        let cwd = temp_dir();
        let (session, mut events) = spawn(&options(cwd.path(), PermissionMode::Plan)).await;

        let seen = turn(&session, &mut events, "Reply with the single word: alpha").await;
        let info = session_info(&seen);

        assert!(
            info.permission_mode == "plan" && info.model.contains("haiku"),
            "mode {:?}, model {:?}",
            info.permission_mode,
            info.model
        );
        session.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn resume_continues_the_same_session() {
    with_deadline(async {
        let cwd = temp_dir();
        let original = seed_session(cwd.path()).await;

        let mut opts = options(cwd.path(), PermissionMode::Default);
        opts.resume = Some(original.clone());
        let (session, mut events) = spawn(&opts).await;
        let seen = turn(&session, &mut events, RECALL).await;

        assert!(
            session_info(&seen).session_id == original
                && session.session_id().as_deref() == Some(original.as_str())
                && answer(&seen).contains("marmalade"),
            "id {:?} vs {original}, answer {:?}",
            session_info(&seen).session_id,
            answer(&seen)
        );
        session.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn fork_gets_a_new_id_but_keeps_the_context() {
    with_deadline(async {
        let cwd = temp_dir();
        let original = seed_session(cwd.path()).await;

        let mut opts = options(cwd.path(), PermissionMode::Default);
        opts.resume = Some(original.clone());
        opts.fork = true;
        let (session, mut events) = spawn(&opts).await;
        let seen = turn(&session, &mut events, RECALL).await;

        let forked = session_info(&seen).session_id.clone();
        assert!(
            forked != original
                && session.session_id().as_deref() == Some(forked.as_str())
                && answer(&seen).contains("marmalade"),
            "id {forked} vs {original}, answer {:?}",
            answer(&seen)
        );
        session.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn shutdown_kills_the_tree_when_the_grace_period_runs_out() {
    with_deadline(async {
        let cwd = temp_dir();
        let (session, mut events) =
            spawn(&options(cwd.path(), PermissionMode::BypassPermissions)).await;
        session.send_user_text(LONG_PING).await.unwrap();
        until_shell_call(&mut events).await;
        // Give the shell time to start ping, so the tree has grandchildren.
        tokio::time::sleep(Duration::from_secs(4)).await;
        let tree = process_tree(session.pid()).await;
        eprintln!("tree before shutdown: {tree:?}");
        assert!(tree.len() > 1, "expected descendants, got {tree:?}");
        drop(events);

        // Far too short for the CLI to finish a turn with a running tool, so
        // the job has to kill the tree.
        let outcome = session
            .shutdown_with_grace(Duration::from_millis(100))
            .await
            .unwrap();

        assert_eq!(outcome, ShutdownOutcome::Killed);
        assert_all_gone(&tree).await;
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI (no model request is made)"]
async fn unknown_resume_id_closes_the_stream_and_explains_on_stderr() {
    with_deadline(async {
        let cwd = temp_dir();
        let mut opts = options(cwd.path(), PermissionMode::Default);
        opts.resume = Some("00000000-0000-0000-0000-000000000000".into());
        let (session, mut events) = spawn(&opts).await;

        let mut seen = Vec::new();
        loop {
            match tokio::time::timeout(TURN_DEADLINE, events.recv()).await {
                Ok(Some(event)) => seen.push(event),
                Ok(None) => break,
                Err(_) => panic!("stream did not close; got {seen:?}"),
            }
        }
        let tail = session.stderr_tail();
        let outcome = session.shutdown().await.unwrap();
        let stderr = tail.lines().join("\n");
        eprintln!("events: {seen:?}\noutcome: {outcome:?}\nstderr: {stderr}");

        assert!(
            matches!(outcome, ShutdownOutcome::Exited(status) if !status.success()),
            "{outcome:?}"
        );
        assert!(
            stderr.contains("00000000-0000-0000-0000-000000000000"),
            "stderr tail: {stderr:?}"
        );
    })
    .await;
}

#[tokio::test]
#[ignore = "drives the real claude CLI and uses the subscription"]
async fn dropping_a_busy_session_kills_the_whole_tree() {
    with_deadline(async {
        let cwd = temp_dir();
        let (session, mut events) =
            spawn(&options(cwd.path(), PermissionMode::BypassPermissions)).await;
        session.send_user_text(LONG_PING).await.unwrap();
        until_shell_call(&mut events).await;
        // Give the shell time to start ping, so the tree has grandchildren.
        tokio::time::sleep(Duration::from_secs(4)).await;
        let tree = process_tree(session.pid()).await;
        eprintln!("tree before drop: {tree:?}");

        drop(session);

        assert!(tree.len() > 1, "expected descendants, got {tree:?}");
        assert_all_gone(&tree).await;
    })
    .await;
}

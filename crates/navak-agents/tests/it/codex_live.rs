//! Live tests of the Codex adapter against the real `codex app-server`.
//!
//! All ignored: they need a signed-in Codex and spend a little of the
//! user's subscription (one short turn each). Run them one at a time:
//!
//! ```text
//! cargo test -p navak-agents -j 2 --test it codex_live:: -- --ignored --test-threads=1
//! ```
//!
//! Each test works in a fresh temporary folder, on an ephemeral thread (no
//! rollout file), with Codex's SQLite state in the temporary folder, apps
//! and plugins off and every MCP server of the user switched off by name,
//! so no MCP server starts. The thread runs `read-only` with `on-request`
//! approvals, so writing a file needs the user's approval.

#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use navak_agents::claude::ShutdownOutcome;
use navak_agents::codex::{
    ApprovalKind, ApprovalRequest, CodexSession, Output, SpawnOptions, locate,
};
use navak_core::event::{AgentEvent, TurnOutcome, TurnSummary};
use navak_core::request::{RequestAnswer, RequestDecision};
use serde_json::json;
use tokio::sync::mpsc::Receiver;

const TEST_DEADLINE: Duration = Duration::from_secs(300);
const CALL: Duration = Duration::from_secs(60);
const MODEL: &str = "gpt-6-luna";

// The command sits in backticks: written bare before a full stop, the model
// once copied the stop into the command.
const WRITE_PROMPT: &str = "Run this exact PowerShell command with your shell tool: \
    `Set-Content -Path probe.txt -Value navak-probe` (nothing else). The sandbox is read-only, \
    so ask for escalated permissions for this command on the first try. Then reply with one \
    word: done";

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

fn options(cwd: &Path, state: &Path) -> SpawnOptions {
    let executable = locate(None).unwrap_or_else(|err| panic!("codex.exe not found: {err}"));
    let mut options = SpawnOptions::new(executable, cwd);
    options.config.push("plugins={}".into());
    for (name, is_url) in user_mcp_servers() {
        let target = if is_url {
            "url=\"http://127.0.0.1:1/mcp\""
        } else {
            "command=\"cmd.exe\""
        };
        options
            .config
            .push(format!("mcp_servers.{name}={{{target}, enabled=false}}"));
    }
    options.disable = vec!["apps".into(), "plugins".into()];
    options.env.push(("CODEX_SQLITE_HOME".into(), state.into()));
    options
}

struct Run {
    request: ApprovalRequest,
    tool_failed: Option<bool>,
    end: TurnSummary,
    exit: ShutdownOutcome,
    file: Option<String>,
}

/// One turn that asks to write a file; every approval request is answered
/// with `decision`.
async fn run(decision: RequestDecision) -> Run {
    let root = tempfile::tempdir().unwrap_or_else(|err| panic!("temp dir: {err}"));
    let cwd = root.path().join("ws");
    let state = root.path().join("state");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let (session, mut outputs) = CodexSession::spawn(&options(&cwd, &state))
        .await
        .unwrap_or_else(|err| panic!("spawn failed: {err}"));
    let connection = session.connection();
    connection.initialize("0.1.0", CALL).await.unwrap();
    connection
        .start_thread(
            json!({
                "cwd": cwd, "model": MODEL, "sandbox": "read-only",
                "approvalPolicy": "on-request", "approvalsReviewer": "user", "ephemeral": true,
            }),
            CALL,
        )
        .await
        .unwrap();
    connection
        .send_text(WRITE_PROMPT, json!({"effort": "low"}), CALL)
        .await
        .unwrap();
    let (request, tool_failed, end) = answer_until_turn_end(&session, &mut outputs, decision).await;
    let exit = session.shutdown().await.unwrap();
    let file = std::fs::read_to_string(cwd.join("probe.txt")).ok();
    Run {
        request,
        tool_failed,
        end,
        exit,
        file,
    }
}

async fn answer_until_turn_end(
    session: &CodexSession,
    outputs: &mut Receiver<Output>,
    decision: RequestDecision,
) -> (ApprovalRequest, Option<bool>, TurnSummary) {
    let mut first = None;
    let mut tool_failed = None;
    loop {
        let output = outputs
            .recv()
            .await
            .expect("outputs closed before the turn ended");
        match output {
            Output::Request(request) => {
                println!(
                    "request {} kind={:?} decisions={}",
                    request.id,
                    request.kind,
                    serde_json::to_string(&request.available).unwrap_or_default()
                );
                let deadline = tokio::time::Instant::now() + CALL;
                session
                    .connection()
                    .answer(&request.key(), &RequestAnswer::new(decision), deadline)
                    .await
                    .unwrap_or_else(|err| panic!("answer failed: {err}"));
                first.get_or_insert(*request);
            }
            Output::Event(AgentEvent::ToolResult {
                is_error, content, ..
            }) => {
                println!("tool result is_error={is_error} content={content:?}");
                tool_failed.get_or_insert(is_error);
            }
            Output::Event(AgentEvent::TurnCompleted(end)) => {
                println!(
                    "turn {:?} reason={:?} result={:?}",
                    end.outcome, end.terminal_reason, end.result
                );
                return (
                    first.expect("no approval request in the turn"),
                    tool_failed,
                    end,
                );
            }
            Output::RequestRefused { method, .. } => println!("refused {method}"),
            _ => {}
        }
    }
}

async fn with_deadline<T>(test: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(TEST_DEADLINE, test)
        .await
        .unwrap_or_else(|_| panic!("test did not finish within {TEST_DEADLINE:?}"))
}

#[tokio::test]
#[ignore = "needs a signed-in codex; spends subscription"]
async fn allow_once_should_run_the_command() {
    let run = with_deadline(run(RequestDecision::AllowOnce)).await;
    assert_eq!(run.request.kind, ApprovalKind::Command);
    assert_eq!(run.tool_failed, Some(false));
    assert_eq!(run.end.outcome, TurnOutcome::Completed);
    assert_eq!(run.file.as_deref().map(str::trim), Some("navak-probe"));
    assert!(matches!(run.exit, ShutdownOutcome::Exited(status) if status.success()));
}

#[tokio::test]
#[ignore = "needs a signed-in codex; spends subscription"]
async fn deny_should_leave_the_file_alone_and_let_the_agent_answer() {
    let run = with_deadline(run(RequestDecision::Deny)).await;
    assert_eq!(run.request.kind, ApprovalKind::Command);
    assert_eq!(run.tool_failed, Some(true));
    assert_eq!(run.end.outcome, TurnOutcome::Completed);
    assert!(
        run.end
            .result
            .as_deref()
            .is_some_and(|text| !text.is_empty())
    );
    assert_eq!(run.file, None);
}

#[tokio::test]
#[ignore = "needs a signed-in codex; spends subscription"]
async fn cancel_should_stop_the_turn() {
    let run = with_deadline(run(RequestDecision::Cancel)).await;
    assert_eq!(run.end.outcome, TurnOutcome::Interrupted);
    assert_eq!(run.file, None);
}

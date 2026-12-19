//! The ACP client against the real `opencode acp`. Ignored by default: it
//! needs OpenCode installed and the network, and takes a few minutes.
//!
//! ```text
//! cargo test -p navak-agents --test it acp_live:: -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! OpenCode runs isolated from the user's own setup: its configuration,
//! data, cache and state, the home folder and the temporary folder all
//! point into a fresh temporary folder (`XDG_*_HOME`, `USERPROFILE`,
//! `APPDATA`, `LOCALAPPDATA`, `TEMP`, `OPENCODE_CONFIG`,
//! `OPENCODE_TEST_MANAGED_CONFIG_DIR`); the environment is otherwise only
//! the system variables, so no key of the user's reaches it. The model is
//! OpenCode's free `opencode/deepseek-v4.1-flash-free`: the run costs
//! nothing. `NAVAK_OPENCODE` overrides the path of `opencode.exe`.
//!
//! What is covered: the handshake and the capabilities the agent reports,
//! a plain turn, a permission request allowed and one denied, a turn
//! cancelled while it streams and one cancelled while a permission request
//! waits, a session resumed and loaded by a new process, the memory of the
//! process tree before, during and after a turn, and that nothing outlives
//! the session.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use navak_agents::acp::RpcId;
use navak_agents::acp::{AcpSession, Output, PermissionRequest, SpawnOptions, StopReason};
use navak_core::event::{AgentEvent, ToolKind, TurnOutcome};
use navak_core::request::{RequestAnswer, RequestClosed, RequestDecision};
use tokio::sync::mpsc::Receiver;

const FREE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";
const STEP: Duration = Duration::from_secs(120);
const TURN: Duration = Duration::from_secs(300);

fn opencode() -> PathBuf {
    std::env::var_os("NAVAK_OPENCODE").map_or_else(
        || {
            PathBuf::from(std::env::var_os("ProgramFiles").expect("ProgramFiles"))
                .join("nodejs/node_modules/opencode-ai/bin/opencode.exe")
        },
        PathBuf::from,
    )
}

/// Options that keep OpenCode inside `root`.
fn isolated(root: &Path, cwd: &Path) -> SpawnOptions {
    let mut options = SpawnOptions::new(opencode(), ["acp"], cwd);
    let dirs: [(&str, PathBuf); 11] = [
        ("USERPROFILE", root.join("home")),
        ("HOME", root.join("home")),
        ("APPDATA", root.join("home/AppData/Roaming")),
        ("LOCALAPPDATA", root.join("home/AppData/Local")),
        ("TEMP", root.join("tmp")),
        ("TMP", root.join("tmp")),
        ("XDG_CONFIG_HOME", root.join("xdg/config")),
        ("XDG_DATA_HOME", root.join("xdg/data")),
        ("XDG_CACHE_HOME", root.join("xdg/cache")),
        ("XDG_STATE_HOME", root.join("xdg/state")),
        ("OPENCODE_TEST_MANAGED_CONFIG_DIR", root.join("managed")),
    ];
    for (name, dir) in dirs {
        std::fs::create_dir_all(&dir).unwrap();
        options.env.push((name.into(), dir.into()));
    }
    let config = root.join("opencode.json");
    std::fs::write(
        &config,
        r#"{"autoupdate":false,"share":"disabled","permission":{"bash":"ask","edit":"ask"}}"#,
    )
    .unwrap();
    options.env.push(("OPENCODE_CONFIG".into(), config.into()));
    for flag in [
        "OPENCODE_DISABLE_AUTOUPDATE",
        "OPENCODE_DISABLE_CLAUDE_CODE",
        "OPENCODE_DISABLE_EXTERNAL_SKILLS",
        "OPENCODE_DISABLE_DEFAULT_PLUGINS",
        "OPENCODE_DISABLE_LSP_DOWNLOAD",
    ] {
        options
            .env
            .push((OsString::from(flag), OsString::from("1")));
    }
    options
}

/// A temporary root with an empty working folder in it.
fn workspace() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("ws");
    std::fs::create_dir_all(&cwd).unwrap();
    (root, cwd)
}

/// Starts OpenCode in `root`, shakes hands and opens a session (a new one,
/// or `resume`d) on the free model.
async fn start(root: &Path, cwd: &Path, resume: Option<&str>) -> (AcpSession, Receiver<Output>) {
    let (session, outputs) = AcpSession::spawn(&isolated(root, cwd)).await.unwrap();
    let connection = session.connection();
    connection.initialize("navak", "0.1.0", STEP).await.unwrap();
    match resume {
        Some(id) => {
            connection.resume_session(id, cwd, &[], STEP).await.unwrap();
        }
        None => {
            connection.new_session(cwd, &[], STEP).await.unwrap();
        }
    }
    let config = connection.set_model(FREE_MODEL, STEP).await.unwrap();
    assert_eq!(
        config.model().and_then(|model| model.current()),
        Some(FREE_MODEL)
    );
    (session, outputs)
}

/// What one turn produced.
#[derive(Debug, Default)]
struct Turn {
    text: String,
    events: Vec<AgentEvent>,
    asked: Vec<RpcId>,
    closed: Vec<(RpcId, RequestClosed)>,
    cost_usd: f64,
}

impl Turn {
    fn outcome(&self) -> Option<TurnOutcome> {
        self.events.iter().rev().find_map(|event| match event {
            AgentEvent::TurnCompleted(summary) => Some(summary.outcome),
            _ => None,
        })
    }

    fn shell_results(&self) -> Vec<(bool, &str)> {
        self.events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ToolResult {
                    tool_kind: Some(ToolKind::Shell),
                    is_error,
                    content,
                    ..
                } => Some((*is_error, content.as_str())),
                _ => None,
            })
            .collect()
    }
}

/// What to do when the agent asks for permission.
#[derive(Clone, Copy)]
enum OnAsk {
    Answer(RequestDecision),
    /// Stop the turn with `session/cancel` while the request waits.
    CancelTurn,
}

/// Reads outputs until the turn ends. `cancel_on_delta` stops the turn at
/// the first piece of text or thought it streams.
async fn run_turn(
    outputs: &mut Receiver<Output>,
    session: &AcpSession,
    on_ask: OnAsk,
    cancel_on_delta: bool,
) -> Turn {
    let mut turn = Turn::default();
    let mut cancelled = false;
    loop {
        let output = tokio::time::timeout(TURN, outputs.recv())
            .await
            .expect("the turn did not end in time")
            .expect("outputs closed");
        match output {
            Output::Permission(request) => {
                let request: Box<PermissionRequest> = request;
                println!(
                    "permission asked: {:?} {:?}",
                    request.title, request.options
                );
                turn.asked.push(request.id.clone());
                match on_ask {
                    OnAsk::Answer(decision) => session
                        .connection()
                        .answer(&request.id, &RequestAnswer::new(decision))
                        .await
                        .unwrap(),
                    OnAsk::CancelTurn => session.connection().cancel().await.unwrap(),
                }
            }
            Output::RequestClosed { id, reason } => turn.closed.push((id, reason)),
            Output::Usage(usage) => {
                if let Some(cost) = usage.cost_usd() {
                    turn.cost_usd = cost;
                }
            }
            Output::Event(event) => {
                let delta = match &event {
                    AgentEvent::TextDelta { text, .. } => {
                        turn.text.push_str(text);
                        true
                    }
                    AgentEvent::ThinkingDelta { .. } => true,
                    _ => false,
                };
                if delta && cancel_on_delta && !cancelled {
                    cancelled = true;
                    println!("cancelling the turn at its first delta");
                    session.connection().cancel().await.unwrap();
                }
                let end = matches!(event, AgentEvent::TurnCompleted(_));
                if let AgentEvent::TurnCompleted(summary) = &event {
                    println!(
                        "turn: {:?} {:?} usage {:?} cost {:?}",
                        summary.outcome,
                        summary.terminal_reason,
                        summary.usage,
                        summary.total_cost_usd
                    );
                }
                turn.events.push(event);
                if end {
                    return turn;
                }
            }
            _ => {}
        }
    }
}

/// Sends `text` and reads the turn to its end.
async fn turn(
    outputs: &mut Receiver<Output>,
    session: &AcpSession,
    text: &str,
    on_ask: OnAsk,
    cancel_on_delta: bool,
) -> (StopReason, Turn) {
    let requester = session.connection().requester();
    let text = text.to_owned();
    let sent = tokio::spawn(async move { requester.send_text(&text, Some(TURN)).await });
    let log = run_turn(outputs, session, on_ask, cancel_on_delta).await;
    let stop = sent.await.unwrap().unwrap();
    println!("answer ({stop:?}): {:?}", log.text);
    (stop, log)
}

/// Working set and private bytes of a process tree, summed.
#[derive(Debug, Clone, Copy, Default)]
struct TreeMemory {
    processes: usize,
    working_set: u64,
    private: u64,
}

fn tree_memory(pid: u32) -> TreeMemory {
    tree_memory_named(pid).0
}

/// [`tree_memory`] and the names of the processes in the tree.
fn tree_memory_named(pid: u32) -> (TreeMemory, Vec<String>) {
    let tree = navak_win::process::snapshot().unwrap().tree(pid);
    let names = tree.iter().map(|process| process.name.clone()).collect();
    let memory = TreeMemory {
        processes: tree.len(),
        working_set: tree.iter().map(|process| process.working_set_bytes).sum(),
        private: tree.iter().map(|process| process.private_bytes).sum(),
    };
    (memory, names)
}

/// Samples the tree every 100 ms until stopped; keeps the peak.
struct Sampler {
    stop: Arc<AtomicBool>,
    peak_working_set: Arc<AtomicU64>,
    peak_private: Arc<AtomicU64>,
    peak_processes: Arc<AtomicU64>,
    task: tokio::task::JoinHandle<()>,
}

impl Sampler {
    fn start(pid: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let peak_working_set = Arc::new(AtomicU64::new(0));
        let peak_private = Arc::new(AtomicU64::new(0));
        let peak_processes = Arc::new(AtomicU64::new(0));
        let task = tokio::spawn({
            let (stop, ws, private, processes) = (
                stop.clone(),
                peak_working_set.clone(),
                peak_private.clone(),
                peak_processes.clone(),
            );
            async move {
                while !stop.load(Ordering::Relaxed) {
                    let now = tree_memory(pid);
                    ws.fetch_max(now.working_set, Ordering::Relaxed);
                    private.fetch_max(now.private, Ordering::Relaxed);
                    processes.fetch_max(now.processes as u64, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        });
        Self {
            stop,
            peak_working_set,
            peak_private,
            peak_processes,
            task,
        }
    }

    async fn finish(self) -> TreeMemory {
        self.stop.store(true, Ordering::Relaxed);
        self.task.await.unwrap();
        TreeMemory {
            processes: usize::try_from(self.peak_processes.load(Ordering::Relaxed)).unwrap(),
            working_set: self.peak_working_set.load(Ordering::Relaxed),
            private: self.peak_private.load(Ordering::Relaxed),
        }
    }
}

fn print_memory(label: &str, memory: TreeMemory) {
    const MB: f64 = 1024.0 * 1024.0;
    #[allow(clippy::cast_precision_loss)]
    let (ws, private) = (memory.working_set as f64 / MB, memory.private as f64 / MB);
    println!(
        "memory | {label} | processes {} | working set {ws:.1} MB | private {private:.1} MB",
        memory.processes
    );
}

async fn wait_gone(pid: u32) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while navak_win::process::snapshot().unwrap().get(pid).is_some() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "opencode {pid} outlived its session"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    println!("opencode {pid} is gone");
}

#[tokio::test]
#[ignore = "runs the real opencode acp; needs the network"]
async fn opencode_should_answer_ask_before_a_command_take_allow_and_deny_and_die_with_the_session()
{
    let (root, cwd) = workspace();
    let (session, mut outputs) = AcpSession::spawn(&isolated(root.path(), &cwd))
        .await
        .unwrap();
    let pid = session.pid();
    let connection = session.connection();
    print_memory("started", tree_memory(pid));

    let caps = connection.initialize("navak", "0.1.0", STEP).await.unwrap();
    println!("agent: {caps:?}");
    assert_eq!(caps.name.as_deref(), Some("OpenCode"));
    assert!(caps.load_session && caps.resume_session && caps.list_sessions);
    assert!(caps.image && caps.embedded_context && !caps.audio);
    assert!(caps.mcp_http);
    let opened = connection.new_session(&cwd, &[], STEP).await.unwrap();
    println!("session {}", opened.session_id);
    assert!(opened.config.model().is_some());
    connection.set_model(FREE_MODEL, STEP).await.unwrap();

    // Settle a moment so the idle figure is not the start-up peak.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (idle, names) = tree_memory_named(pid);
    print_memory("idle, session open", idle);
    println!("tree: {names:?}");

    let sampler = Sampler::start(pid);
    let (stop, plain) = turn(
        &mut outputs,
        &session,
        "Reply with exactly the words: live ok",
        OnAsk::Answer(RequestDecision::AllowOnce),
        false,
    )
    .await;
    print_memory("peak during a plain turn", sampler.finish().await);
    assert_eq!(stop, StopReason::EndTurn);
    assert_eq!(plain.outcome(), Some(TurnOutcome::Completed));
    assert!(plain.text.to_lowercase().contains("live ok"), "{plain:?}");
    let (after, names) = tree_memory_named(pid);
    print_memory("after a plain turn", after);
    println!("tree: {names:?}");

    let sampler = Sampler::start(pid);
    let (stop, allowed) = turn(
        &mut outputs,
        &session,
        "Run the shell command `echo navak-live` exactly once with your shell tool, \
         then reply with its output and nothing else.",
        OnAsk::Answer(RequestDecision::AllowOnce),
        false,
    )
    .await;
    print_memory("peak during a turn with a command", sampler.finish().await);
    assert_eq!(stop, StopReason::EndTurn);
    assert!(!allowed.asked.is_empty(), "no permission was asked");
    assert!(
        allowed
            .shell_results()
            .iter()
            .any(|(error, content)| !error && content.contains("navak-live")),
        "{:?}",
        allowed.shell_results()
    );
    assert_eq!(allowed.outcome(), Some(TurnOutcome::Completed));
    assert_eq!(connection.open_requests(), 0);
    print_memory("after a turn with a command", tree_memory(pid));

    let (stop, denied) = turn(
        &mut outputs,
        &session,
        "Run the shell command `echo navak-denied` exactly once with your shell tool. \
         If it is not allowed, do not try again: reply with the single word refused.",
        OnAsk::Answer(RequestDecision::Deny),
        false,
    )
    .await;
    assert_eq!(stop, StopReason::EndTurn);
    assert!(!denied.asked.is_empty(), "no permission was asked");
    let results = denied.shell_results();
    assert!(!results.is_empty() && results.iter().all(|(error, _)| *error));
    assert!(
        results
            .iter()
            .all(|(_, content)| !content.contains("navak-denied\n")),
        "{results:?}"
    );
    assert_eq!(denied.outcome(), Some(TurnOutcome::Completed));
    assert_eq!(connection.open_requests(), 0);
    println!(
        "cost reported by the agent: {} USD",
        plain.cost_usd + allowed.cost_usd + denied.cost_usd
    );

    drop(session);
    wait_gone(pid).await;
}

#[tokio::test]
#[ignore = "runs the real opencode acp; needs the network"]
async fn opencode_should_stop_a_streaming_turn_and_one_waiting_for_permission_and_go_on() {
    let (root, cwd) = workspace();
    let (session, mut outputs) = start(root.path(), &cwd, None).await;
    let pid = session.pid();

    let (stop, streaming) = turn(
        &mut outputs,
        &session,
        "Write the numbers from 1 to 400 as English words, one per line, nothing else.",
        OnAsk::Answer(RequestDecision::Deny),
        true,
    )
    .await;
    assert_eq!(stop, StopReason::Cancelled);
    assert_eq!(streaming.outcome(), Some(TurnOutcome::Interrupted));
    assert!(
        !streaming.text.contains("four hundred"),
        "the turn ran to its end: {:?}",
        streaming.text
    );

    let (stop, waiting) = turn(
        &mut outputs,
        &session,
        "Run the shell command `echo navak-cancel` exactly once with your shell tool.",
        OnAsk::CancelTurn,
        false,
    )
    .await;
    assert_eq!(stop, StopReason::Cancelled);
    assert_eq!(waiting.outcome(), Some(TurnOutcome::Interrupted));
    assert_eq!(waiting.asked.len(), 1, "{:?}", waiting.asked);
    assert_eq!(
        waiting.closed,
        [(waiting.asked[0].clone(), RequestClosed::TurnStopped)]
    );
    assert!(
        waiting
            .shell_results()
            .iter()
            .all(|(_, content)| !content.contains("navak-cancel\n")),
        "the command ran: {:?}",
        waiting.shell_results()
    );
    assert_eq!(session.connection().open_requests(), 0);

    let (stop, after) = turn(
        &mut outputs,
        &session,
        "Reply with exactly the words: after cancel",
        OnAsk::Answer(RequestDecision::Deny),
        false,
    )
    .await;
    assert_eq!(stop, StopReason::EndTurn);
    assert!(
        after.text.to_lowercase().contains("after cancel"),
        "{:?}",
        after.text
    );

    drop(session);
    wait_gone(pid).await;
}

#[tokio::test]
#[ignore = "runs the real opencode acp; needs the network"]
async fn opencode_should_resume_and_load_a_session_in_a_new_process() {
    let (root, cwd) = workspace();

    let (first, mut outputs) = start(root.path(), &cwd, None).await;
    let id = first.connection().session_id().unwrap();
    let (stop, _) = turn(
        &mut outputs,
        &first,
        "Remember the word kiwi. Reply with the single word: noted",
        OnAsk::Answer(RequestDecision::Deny),
        false,
    )
    .await;
    assert_eq!(stop, StopReason::EndTurn);
    let pid = first.pid();
    first.shutdown().await.unwrap();
    wait_gone(pid).await;

    let (second, mut outputs) = start(root.path(), &cwd, Some(&id)).await;
    assert_eq!(
        second.connection().session_id().as_deref(),
        Some(id.as_str())
    );
    let (stop, resumed) = turn(
        &mut outputs,
        &second,
        "Which word did I ask you to remember? Reply with that word only.",
        OnAsk::Answer(RequestDecision::Deny),
        false,
    )
    .await;
    assert_eq!(stop, StopReason::EndTurn);
    assert!(
        resumed.text.to_lowercase().contains("kiwi"),
        "{:?}",
        resumed.text
    );
    let pid = second.pid();
    second.shutdown().await.unwrap();
    wait_gone(pid).await;

    let (third, mut outputs) = AcpSession::spawn(&isolated(root.path(), &cwd))
        .await
        .unwrap();
    let connection = third.connection();
    connection.initialize("navak", "0.1.0", STEP).await.unwrap();
    connection.load_session(&id, &cwd, &[], STEP).await.unwrap();
    let mut history = Vec::new();
    while let Ok(output) = outputs.try_recv() {
        if let Output::Event(event) = output {
            history.push(event);
        }
    }
    let users: Vec<&str> = history
        .iter()
        .filter_map(|event| match event {
            AgentEvent::UserMessage { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    println!("history: {} events, user messages {users:?}", history.len());
    assert_eq!(users.len(), 2, "{users:?}");
    assert!(users[0].contains("kiwi"));
    assert!(
        history
            .iter()
            .any(|event| matches!(event, AgentEvent::SessionStarted(_)))
    );
    let pid = third.pid();
    third.shutdown().await.unwrap();
    wait_gone(pid).await;
}

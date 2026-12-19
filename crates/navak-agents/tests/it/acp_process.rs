//! An ACP session on a real process: `examples/fake_acp.rs`, built by
//! `cargo test -p navak-agents`. Offline: no real agent runs. The process
//! and everything it starts must end with the session.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;
use std::time::Duration;

use navak_agents::acp::{AcpSession, Output, SpawnOptions, StopReason};
use navak_core::event::{AgentEvent, TurnOutcome};
use tokio::sync::mpsc::Receiver;

const WAIT: Duration = Duration::from_secs(10);
/// How long a killed process may take to disappear.
const GONE: Duration = Duration::from_secs(5);

fn fake_acp() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join("examples").join("fake_acp.exe"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "fake_acp.exe not found above {}; `cargo test -p navak-agents` builds it",
                exe.display()
            )
        })
}

async fn start() -> (AcpSession, Receiver<Output>) {
    let cwd = std::env::temp_dir();
    let options = SpawnOptions::new(fake_acp(), Vec::<String>::new(), &cwd);
    let (session, outputs) = AcpSession::spawn(&options).await.unwrap();
    let connection = session.connection();
    let caps = connection.initialize("navak", "0.1.0", WAIT).await.unwrap();
    assert_eq!(caps.name.as_deref(), Some("fake"));
    connection.new_session(&cwd, &[], WAIT).await.unwrap();
    (session, outputs)
}

fn alive(pid: u32) -> bool {
    navak_win::process::snapshot()
        .map(|snapshot| snapshot.get(pid).is_some())
        .unwrap_or(true)
}

async fn gone(pid: u32) -> bool {
    let deadline = tokio::time::Instant::now() + GONE;
    while tokio::time::Instant::now() < deadline {
        if !alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn text_of_turn(outputs: &mut Receiver<Output>) -> String {
    let mut text = String::new();
    loop {
        let output = tokio::time::timeout(WAIT, outputs.recv())
            .await
            .expect("no output in time")
            .expect("outputs closed");
        match output {
            Output::Event(AgentEvent::TextDelta { text: piece, .. }) => text.push_str(&piece),
            Output::Event(AgentEvent::TurnCompleted(_)) => return text,
            _ => {}
        }
    }
}

#[tokio::test]
async fn the_agent_and_what_it_started_should_die_with_the_session() {
    let (session, mut outputs) = start().await;
    let pid = session.pid();
    let stop = session
        .connection()
        .send_text("spawn", Some(WAIT))
        .await
        .unwrap();
    assert_eq!(stop, StopReason::EndTurn);
    let text = text_of_turn(&mut outputs).await;
    let child: u32 = text
        .strip_prefix("child: ")
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("no child pid in {text:?}"));
    assert_ne!(child, 0, "the fake could not start its child");
    assert!(alive(pid) && alive(child));

    // Dropped without a shutdown: the job takes the whole tree.
    drop(session);
    assert!(gone(pid).await, "the agent outlived its session");
    assert!(gone(child).await, "the agent's child outlived the session");
}

#[tokio::test]
async fn a_shutdown_should_leave_nothing_running() {
    let (session, mut outputs) = start().await;
    let pid = session.pid();
    session
        .connection()
        .send_text("spawn", Some(WAIT))
        .await
        .unwrap();
    let text = text_of_turn(&mut outputs).await;
    let child: u32 = text
        .strip_prefix("child: ")
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("the fake should report its child's pid, got {text:?}"));
    assert_ne!(child, 0, "the fake could not start its child");
    assert!(alive(child), "the child should run until the shutdown");
    // The fake exits as soon as stdin closes; its sleeping child would not.
    session.shutdown().await.unwrap();
    assert!(gone(pid).await);
    assert!(gone(child).await, "the agent's child outlived the shutdown");
}

#[tokio::test]
async fn a_killed_agent_should_end_its_turn_as_failed() {
    let (session, mut outputs) = start().await;
    let requester = session.connection().requester();
    let turn = tokio::spawn(async move { requester.send_text("hang", None).await });
    // The turn is running once the prompt is out; give it a moment to arrive.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(session.terminator().terminate());
    let summary = loop {
        let output = tokio::time::timeout(WAIT, outputs.recv())
            .await
            .expect("no output in time")
            .expect("outputs closed");
        if let Output::Event(AgentEvent::TurnCompleted(summary)) = output {
            break summary;
        }
    };
    assert_eq!(summary.outcome, TurnOutcome::Failed);
    assert_eq!(summary.terminal_reason.as_deref(), Some("process_exited"));
    assert!(
        tokio::time::timeout(WAIT, turn)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(gone(session.pid()).await);
}

#[tokio::test]
async fn a_cancelled_turn_should_end_interrupted() {
    let (session, mut outputs) = start().await;
    let requester = session.connection().requester();
    let turn = tokio::spawn(async move { requester.send_text("hang", Some(WAIT)).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    session.connection().cancel().await.unwrap();
    assert_eq!(
        tokio::time::timeout(WAIT, turn)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        StopReason::Cancelled
    );
    let summary = loop {
        let output = tokio::time::timeout(WAIT, outputs.recv())
            .await
            .unwrap()
            .unwrap();
        if let Output::Event(AgentEvent::TurnCompleted(summary)) = output {
            break summary;
        }
    };
    assert_eq!(summary.outcome, TurnOutcome::Interrupted);
    assert_eq!(summary.total_cost_usd, Some(0.25));
    session.shutdown().await.unwrap();
}

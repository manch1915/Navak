//! The Codex connection at its edges: turns whose end is lost, answers
//! that could not be written, a listener that leaves, shutdown with a
//! stalled consumer, and many callers at once.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use navak_agents::codex::{ApprovalKey, Connection, Output};
use navak_core::event::{AgentEvent, TurnOutcome, TurnSummary};
use navak_core::request::{RequestAnswer, RequestDecision};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream, ReadBuf,
};
use tokio::sync::mpsc::Receiver;

const WAIT: Duration = Duration::from_secs(5);

struct Server {
    out: Option<DuplexStream>,
    input: BufReader<DuplexStream>,
}

impl Server {
    async fn send(&mut self, message: Value) {
        self.send_raw(&format!("{message}\n")).await;
    }

    async fn send_raw(&mut self, text: &str) {
        let out = self.out.as_mut().expect("still open");
        out.write_all(text.as_bytes()).await.unwrap();
        out.flush().await.unwrap();
    }

    async fn recv(&mut self) -> Value {
        let mut line = String::new();
        tokio::time::timeout(WAIT, self.input.read_line(&mut line))
            .await
            .expect("the client wrote nothing")
            .unwrap();
        serde_json::from_str(&line).unwrap_or_else(|err| panic!("{err}: {line:?}"))
    }

    fn die(&mut self) {
        self.out = None;
    }
}

fn pipes(stdin_bytes: usize) -> (DuplexStream, DuplexStream, Server) {
    let (client_in, server_in) = tokio::io::duplex(stdin_bytes);
    let (server_out, client_out) = tokio::io::duplex(1 << 16);
    let server = Server {
        out: Some(server_out),
        input: BufReader::new(server_in),
    };
    (client_in, client_out, server)
}

fn connect(max_line_bytes: usize) -> (Connection, Receiver<Output>, Server) {
    let (client_in, client_out, server) = pipes(1 << 16);
    let (connection, outputs) = Connection::start(client_in, client_out, max_line_bytes);
    (connection, outputs, server)
}

async fn next(outputs: &mut Receiver<Output>) -> Output {
    tokio::time::timeout(WAIT, outputs.recv())
        .await
        .expect("no output in time")
        .expect("outputs closed")
}

async fn until<T>(outputs: &mut Receiver<Output>, mut pick: impl FnMut(Output) -> Option<T>) -> T {
    loop {
        if let Some(found) = pick(next(outputs).await) {
            return found;
        }
    }
}

async fn drain(outputs: &mut Receiver<Output>) -> Vec<Output> {
    let mut all = Vec::new();
    while let Some(output) = tokio::time::timeout(WAIT, outputs.recv())
        .await
        .expect("outputs never closed")
    {
        all.push(output);
    }
    all
}

fn turn_ends(outputs: &[Output]) -> Vec<&TurnSummary> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Event(AgentEvent::TurnCompleted(summary)) => Some(summary),
            _ => None,
        })
        .collect()
}

fn thread_started() -> Value {
    json!({"method": "thread/started", "params": {"thread": {"id": "t1", "model": "m"}}})
}

fn turn_started(turn: &str) -> Value {
    json!({"method": "turn/started", "params": {"threadId": "t1", "turn": {"id": turn, "status": "inProgress"}}})
}

fn approval(id: i64, turn: &str) -> Value {
    json!({"method": "item/commandExecution/requestApproval", "id": id, "params": {
        "kind": "command", "threadId": "t1", "turnId": turn, "itemId": format!("exec-{id}"),
        "command": "touch x", "cwd": "C:\\w",
        "availableDecisions": ["accept", "cancel"]
    }})
}

async fn with_thread(server: &mut Server, outputs: &mut Receiver<Output>) {
    server.send(thread_started()).await;
    until(outputs, |output| {
        matches!(output, Output::Event(AgentEvent::SessionStarted(_))).then_some(())
    })
    .await;
}

async fn open_turn_with_request(
    server: &mut Server,
    outputs: &mut Receiver<Output>,
) -> ApprovalKey {
    server.send(thread_started()).await;
    server.send(turn_started("u1")).await;
    server.send(approval(0, "u1")).await;
    until(outputs, |output| match output {
        Output::Request(request) => Some(request.key()),
        _ => None,
    })
    .await
}

#[tokio::test]
async fn a_started_turn_should_end_even_when_the_process_dies_before_saying_so() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    with_thread(&mut server, &mut outputs).await;
    let start = connection.send_text("hi", json!({}), WAIT);
    let serve = async {
        let asked = server.recv().await;
        server
            .send(json!({"id": asked["id"], "result": {"turn": {"id": "u1", "status": "inProgress"}}}))
            .await;
        server.die();
    };
    let (started, ()) = tokio::join!(start, serve);
    let all = drain(&mut outputs).await;
    if started.is_ok() {
        let ends = turn_ends(&all);
        assert_eq!(ends.len(), 1, "a started turn without an end: {all:?}");
        assert_eq!(ends[0].outcome, TurnOutcome::Failed);
    }
    assert_eq!(connection.turn_id(), None);
}

#[tokio::test]
async fn a_turn_that_ended_before_its_start_was_answered_should_not_stay_current() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    with_thread(&mut server, &mut outputs).await;
    let start = connection.send_text("hi", json!({}), WAIT);
    let serve = async {
        let asked = server.recv().await;
        // Answer, start and end in one write, before the caller runs again.
        let lines = format!(
            "{}\n{}\n{}\n",
            json!({"id": asked["id"], "result": {"turn": {"id": "u1", "status": "inProgress"}}}),
            turn_started("u1"),
            json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "u1", "status": "completed"}}})
        );
        server.send_raw(&lines).await;
        until(&mut outputs, |output| {
            matches!(output, Output::Event(AgentEvent::TurnCompleted(_))).then_some(())
        })
        .await;
    };
    let (started, ()) = tokio::join!(start, serve);
    assert_eq!(started.unwrap(), "u1");
    assert_eq!(
        connection.turn_id(),
        None,
        "an ended turn became current again"
    );
}

#[tokio::test]
async fn an_unreadable_turn_end_should_still_end_the_turn_and_close_its_requests() {
    for unreadable in ["too long", "malformed"] {
        let limit = 4 * 1024;
        let (connection, mut outputs, mut server) = connect(limit);
        open_turn_with_request(&mut server, &mut outputs).await;
        let end = if unreadable == "too long" {
            json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "u1",
                "status": "completed", "items": [{"type": "agentMessage", "id": "m", "text": "x".repeat(limit * 2)}]}}})
            .to_string()
        } else {
            r#"{"method":"turn/completed","params":{"threadId":"t1","turn":{"id":7}}}"#.to_owned()
        };
        server.send_raw(&format!("{end}\n")).await;
        let closed = tokio::time::timeout(
            Duration::from_secs(2),
            until(&mut outputs, |output| match output {
                Output::RequestClosed { .. } => Some(true),
                Output::Event(AgentEvent::TurnCompleted(_)) => Some(false),
                _ => None,
            }),
        )
        .await
        .unwrap_or_else(|_| panic!("{unreadable}: the turn never ended"));
        assert!(closed, "{unreadable}: the turn ended with its request open");
        let summary = until(&mut outputs, |output| match output {
            Output::Event(AgentEvent::TurnCompleted(summary)) => Some(summary),
            _ => None,
        })
        .await;
        assert_eq!(summary.outcome, TurnOutcome::Failed, "{unreadable}");
        assert_eq!(connection.open_requests(), 0);
        assert_eq!(connection.turn_id(), None);
    }
}

#[tokio::test]
async fn an_answer_that_was_never_written_should_leave_the_request_open() {
    // A stdin pipe of 64 bytes the server does not read: one long line blocks the writer.
    let (client_in, client_out, mut server) = pipes(64);
    let (connection, mut outputs) = Connection::start(client_in, client_out, 1 << 20);
    let key = open_turn_with_request(&mut server, &mut outputs).await;
    let blocker = connection.request("model/list", json!({"pad": "p".repeat(4096)}), WAIT);
    tokio::pin!(blocker);
    let _ = tokio::time::timeout(Duration::from_millis(100), &mut blocker).await;
    let allow = RequestAnswer::new(RequestDecision::AllowOnce);
    let late = connection
        .answer(
            &key,
            &allow,
            tokio::time::Instant::now() + Duration::from_millis(100),
        )
        .await;
    assert!(late.is_err(), "the answer cannot have been written");
    assert_eq!(
        connection.open_requests(),
        1,
        "the request is gone though never answered"
    );
}

#[tokio::test]
async fn a_resolution_from_another_thread_should_not_close_a_request() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    open_turn_with_request(&mut server, &mut outputs).await;
    server
        .send(json!({"method": "serverRequest/resolved", "params": {"threadId": "t2", "requestId": 0}}))
        .await;
    server
        .send(json!({"method": "thread/compacted", "params": {"threadId": "t1"}}))
        .await;
    until(&mut outputs, |output| {
        matches!(output, Output::Event(AgentEvent::ContextCompacted)).then_some(())
    })
    .await;
    assert_eq!(connection.open_requests(), 1);
}

#[tokio::test]
async fn an_approval_arriving_just_after_the_listener_left_should_be_declined() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    server.send(thread_started()).await;
    server.send(turn_started("u1")).await;
    until(&mut outputs, |output| {
        matches!(output, Output::TurnStarted { .. }).then_some(())
    })
    .await;
    drop(outputs);
    server.send(approval(0, "u1")).await;
    assert_eq!(
        server.recv().await,
        json!({"id": 0, "result": {"decision": "decline"}})
    );
    assert_eq!(connection.open_requests(), 0);
}

struct Probe<T> {
    inner: T,
    dropped: Arc<AtomicBool>,
}

impl<T> Drop for Probe<T> {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Probe<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Probe<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn shutdown_should_not_leave_the_tasks_holding_the_pipes() {
    let (client_in, server_in) = tokio::io::duplex(1 << 16);
    let (server_out, client_out) = tokio::io::duplex(1 << 20);
    let read_dropped = Arc::new(AtomicBool::new(false));
    let write_dropped = Arc::new(AtomicBool::new(false));
    let (connection, outputs) = Connection::start(
        Probe {
            inner: client_in,
            dropped: Arc::clone(&write_dropped),
        },
        Probe {
            inner: client_out,
            dropped: Arc::clone(&read_dropped),
        },
        1 << 20,
    );
    let mut server = Server {
        out: Some(server_out),
        input: BufReader::new(server_in),
    };
    // More than the output queue holds; the receiver stays alive but idle.
    for _ in 0..400 {
        server
            .send(json!({"method": "thread/compacted", "params": {}}))
            .await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    connection.shutdown(Duration::from_millis(200)).await;
    tokio::task::yield_now().await;
    assert!(
        read_dropped.load(Ordering::SeqCst),
        "the reader still holds stdout"
    );
    assert!(
        write_dropped.load(Ordering::SeqCst),
        "the writer still holds stdin"
    );
    drop(outputs);
}

#[tokio::test]
async fn requests_in_flight_should_be_bounded() {
    let (connection, _outputs, _server) = connect(1 << 20);
    let connection = Arc::new(connection);
    let mut calls = Vec::new();
    for _ in 0..300 {
        let connection = Arc::clone(&connection);
        calls.push(tokio::spawn(async move {
            let _ = connection
                .request(
                    "model/list",
                    json!({"pad": "q".repeat(1024)}),
                    Duration::from_secs(30),
                )
                .await;
        }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let pending = connection.pending_requests();
    assert!(pending <= 64, "{pending} requests wait at once");
    for call in calls {
        call.abort();
    }
}

/// Reads what the client wrote until it is quiet for a moment.
async fn written_until_quiet(server: &mut Server) -> Vec<Value> {
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        match tokio::time::timeout(
            Duration::from_millis(300),
            server.input.read_line(&mut line),
        )
        .await
        {
            Ok(Ok(n)) if n > 0 => lines.push(serde_json::from_str(&line).unwrap()),
            _ => return lines,
        }
    }
}

#[tokio::test]
async fn a_queued_answer_should_not_reach_a_request_that_replaced_its_own() {
    // A stdin pipe of 64 bytes the server does not read yet: the answer waits behind a long line.
    let (client_in, client_out, mut server) = pipes(64);
    let (connection, mut outputs) = Connection::start(client_in, client_out, 1 << 20);
    let key = open_turn_with_request(&mut server, &mut outputs).await;
    let requester = connection.requester();
    let blocker = tokio::spawn(async move {
        let _ = requester
            .request("model/list", json!({"pad": "p".repeat(4096)}), WAIT)
            .await;
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let answering = connection.requester();
    let answer = tokio::spawn(async move {
        answering
            .answer(
                &key,
                &RequestAnswer::new(RequestDecision::AllowOnce),
                tokio::time::Instant::now() + WAIT,
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Codex withdraws the request and asks again under the same id.
    server
        .send(json!({"method": "serverRequest/resolved", "params": {"threadId": "t1", "requestId": 0}}))
        .await;
    let mut again = approval(0, "u1");
    again["params"]["command"] = json!("del everything");
    server.send(again).await;
    until(&mut outputs, |output| match output {
        Output::Request(request) => Some(request.key()),
        _ => None,
    })
    .await;

    let written = written_until_quiet(&mut server).await;
    let answered = answer.await.unwrap();
    blocker.abort();

    let replies: Vec<_> = written
        .iter()
        .filter(|line| line.get("method").is_none())
        .collect();
    assert!(
        replies.is_empty(),
        "an answer given for the withdrawn request went out: {replies:?}"
    );
    assert!(answered.is_err(), "{answered:?}");
    assert_eq!(connection.open_requests(), 1);
}

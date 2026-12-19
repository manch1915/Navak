//! The Codex connection against a scripted server on in-memory pipes:
//! routing by id, approvals, refusals, and what happens when the process
//! dies or writes something it should not.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use navak_agents::Error;
use navak_agents::codex::{AnswerRefused, ApprovalKey, Connection, Output, RpcId};
use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::request::{
    MAX_OPEN_REQUESTS_PER_SESSION, RequestAnswer, RequestClosed, RequestDecision,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::mpsc::Receiver;

const WAIT: Duration = Duration::from_secs(5);

/// The process side of the pipes.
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

    /// Nothing more was written by the client within a short while.
    async fn assert_silent(&mut self) {
        let mut line = String::new();
        let read =
            tokio::time::timeout(Duration::from_millis(200), self.input.read_line(&mut line)).await;
        assert!(read.is_err(), "unexpected line {line:?}");
    }

    /// The process dies: stdout closes.
    fn die(&mut self) {
        self.out = None;
    }
}

fn connect(max_line_bytes: usize) -> (Connection, Receiver<Output>, Server) {
    let (client_in, server_in) = tokio::io::duplex(1 << 16);
    let (server_out, client_out) = tokio::io::duplex(1 << 16);
    let (connection, outputs) = Connection::start(client_in, client_out, max_line_bytes);
    let server = Server {
        out: Some(server_out),
        input: BufReader::new(server_in),
    };
    (connection, outputs, server)
}

async fn next(outputs: &mut Receiver<Output>) -> Output {
    tokio::time::timeout(WAIT, outputs.recv())
        .await
        .expect("no output in time")
        .expect("outputs closed")
}

/// Reads outputs until `pick` takes one.
async fn until<T>(outputs: &mut Receiver<Output>, mut pick: impl FnMut(Output) -> Option<T>) -> T {
    loop {
        if let Some(found) = pick(next(outputs).await) {
            return found;
        }
    }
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
async fn answers_should_reach_their_own_request_whatever_the_order() {
    let (connection, _outputs, mut server) = connect(1 << 20);
    let first = connection.request("model/list", json!({}), WAIT);
    let second = connection.request("account/read", json!({}), WAIT);
    let serve = async {
        let a = server.recv().await;
        let b = server.recv().await;
        server
            .send(json!({"method": "warning", "params": {"message": "x"}}))
            .await;
        server
            .send(json!({"id": b["id"], "result": {"which": b["method"]}}))
            .await;
        server
            .send(json!({"id": a["id"], "result": {"which": a["method"]}}))
            .await;
    };
    let (first, second, ()) = tokio::join!(first, second, serve);
    assert_eq!(first.unwrap(), json!({"which": "model/list"}));
    assert_eq!(second.unwrap(), json!({"which": "account/read"}));
}

#[tokio::test]
async fn an_error_answer_should_fail_the_request_with_the_servers_words() {
    let (connection, _outputs, mut server) = connect(1 << 20);
    let resume = connection.resume_thread("nope", json!({}), WAIT);
    let serve = async {
        let asked = server.recv().await;
        assert_eq!(asked["params"]["threadId"], "nope");
        server
            .send(json!({"error": {"code": -32600, "message": "no rollout found for thread id nope"}, "id": asked["id"]}))
            .await;
    };
    let (result, ()) = tokio::join!(resume, serve);
    assert!(matches!(
        result,
        Err(Error::Rpc { code: -32600, message }) if message.starts_with("no rollout found")
    ));
}

#[tokio::test]
async fn a_process_that_dies_mid_turn_should_close_its_request_end_the_turn_and_fail_waiting_calls()
{
    let (connection, mut outputs, mut server) = connect(1 << 20);
    let key = open_turn_with_request(&mut server, &mut outputs).await;
    assert_eq!(connection.turn_id().as_deref(), Some("u1"));
    let interrupt = connection.interrupt(WAIT);
    let die = async {
        let asked = server.recv().await;
        assert_eq!(asked["method"], "turn/interrupt");
        assert_eq!(asked["params"], json!({"threadId": "t1", "turnId": "u1"}));
        // Mid-line, then gone.
        server.send_raw("{\"method\":\"item/agentMessage/del").await;
        server.die();
    };
    let (interrupted, ()) = tokio::join!(interrupt, die);
    assert!(
        matches!(interrupted, Err(Error::SessionClosed)),
        "{interrupted:?}"
    );
    let mut rest = Vec::new();
    while let Some(output) = tokio::time::timeout(WAIT, outputs.recv())
        .await
        .expect("outputs never closed")
    {
        rest.push(output);
    }
    assert!(matches!(
        &rest[0],
        Output::RequestClosed { id, reason: RequestClosed::ProcessEnded, .. } if *id == key.id
    ));
    assert!(matches!(
        rest.last(),
        Some(Output::Event(AgentEvent::TurnCompleted(summary)))
            if summary.outcome == TurnOutcome::Failed && summary.terminal_reason.as_deref() == Some("process_exited")
    ));
    assert_eq!(connection.open_requests(), 0);
    assert_eq!(connection.turn_id(), None);
    let after = connection.request("model/list", json!({}), WAIT).await;
    assert!(
        matches!(after, Err(Error::SessionClosed | Error::Stdin(_))),
        "{after:?}"
    );
}

#[tokio::test]
async fn an_answer_should_go_out_once_and_only_for_the_open_request_of_its_turn() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    let key = open_turn_with_request(&mut server, &mut outputs).await;
    let deadline = tokio::time::Instant::now() + WAIT;
    let allow = RequestAnswer::new(RequestDecision::AllowOnce);

    let wrong_turn = ApprovalKey {
        turn_id: "u0".into(),
        ..key.clone()
    };
    let wrong_serial = ApprovalKey {
        serial: key.serial + 1,
        ..key.clone()
    };
    assert!(matches!(
        connection.answer(&wrong_serial, &allow, deadline).await,
        Err(Error::CodexAnswer(AnswerRefused::NotOpen(_)))
    ));
    assert!(matches!(
        connection.answer(&wrong_turn, &allow, deadline).await,
        Err(Error::CodexAnswer(AnswerRefused::NotOpen(_)))
    ));
    let not_offered = RequestAnswer::new(RequestDecision::AllowSession);
    assert!(matches!(
        connection.answer(&key, &not_offered, deadline).await,
        Err(Error::CodexAnswer(AnswerRefused::Decision(_)))
    ));
    server.assert_silent().await;

    connection.answer(&key, &allow, deadline).await.unwrap();
    assert_eq!(
        server.recv().await,
        json!({"id": 0, "result": {"decision": "accept"}})
    );
    assert!(matches!(
        connection.answer(&key, &allow, deadline).await,
        Err(Error::CodexAnswer(AnswerRefused::NotOpen(_)))
    ));
    server.assert_silent().await;
}

#[tokio::test]
async fn the_end_of_a_turn_should_close_its_unanswered_requests_before_the_turn_ends() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    let key = open_turn_with_request(&mut server, &mut outputs).await;
    server
        .send(json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "u1", "status": "interrupted"}}}))
        .await;
    assert!(matches!(
        next(&mut outputs).await,
        Output::RequestClosed {
            reason: RequestClosed::TurnStopped,
            ..
        }
    ));
    assert!(matches!(
        next(&mut outputs).await,
        Output::Event(AgentEvent::TurnCompleted(_))
    ));
    let late = connection
        .answer(
            &key,
            &RequestAnswer::new(RequestDecision::AllowOnce),
            tokio::time::Instant::now() + WAIT,
        )
        .await;
    assert!(matches!(
        late,
        Err(Error::CodexAnswer(AnswerRefused::NotOpen(_)))
    ));
    server.assert_silent().await;
}

#[tokio::test]
async fn a_request_the_agent_withdraws_should_close_as_cancelled_by_the_agent() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    let key = open_turn_with_request(&mut server, &mut outputs).await;
    server
        .send(json!({"method": "serverRequest/resolved", "params": {"threadId": "t1", "requestId": 0}}))
        .await;
    assert_eq!(
        next(&mut outputs).await,
        Output::RequestClosed {
            id: key.id,
            turn_id: "u1".into(),
            reason: RequestClosed::CancelledByAgent
        }
    );
    assert_eq!(connection.open_requests(), 0);
}

#[tokio::test]
async fn an_unknown_server_request_should_be_refused_at_once() {
    let (_connection, mut outputs, mut server) = connect(1 << 20);
    server.send(thread_started()).await;
    server
        .send(
            json!({"method": "item/tool/requestUserInput", "id": 5, "params": {"threadId": "t1"}}),
        )
        .await;
    let reply = server.recv().await;
    assert_eq!(reply["id"], 5);
    assert_eq!(reply["error"]["code"], -32601);
    assert!(reply.get("result").is_none());
    until(&mut outputs, |output| match output {
        Output::RequestRefused { id, method } => {
            assert_eq!(
                (id, method.as_str()),
                (RpcId::Number(5), "item/tool/requestUserInput")
            );
            Some(())
        }
        _ => None,
    })
    .await;
}

#[tokio::test]
async fn an_unknown_method_should_arrive_as_unknown_and_reading_should_go_on() {
    let (_connection, mut outputs, mut server) = connect(1 << 20);
    server.send(thread_started()).await;
    server.send_raw("not json at all\n").await;
    server
        .send(json!({"method": "brand/new/thing", "params": {"threadId": "t1"}}))
        .await;
    server
        .send(json!({"method": "thread/compacted", "params": {"threadId": "t1"}}))
        .await;
    assert!(matches!(
        next(&mut outputs).await,
        Output::Event(AgentEvent::SessionStarted(_))
    ));
    assert_eq!(
        next(&mut outputs).await,
        Output::Event(AgentEvent::Unknown {
            wire_type: "brand/new/thing".into()
        })
    );
    assert_eq!(
        next(&mut outputs).await,
        Output::Event(AgentEvent::ContextCompacted)
    );
}

#[tokio::test]
async fn an_over_long_line_should_fail_its_request_or_be_declined_and_reading_should_go_on() {
    let limit = 4 * 1024;
    let (connection, mut outputs, mut server) = connect(limit);
    let list = connection.request("model/list", json!({}), WAIT);
    let serve = async {
        let asked = server.recv().await;
        let huge = "x".repeat(limit * 10);
        server
            .send(json!({"id": asked["id"], "result": {"data": huge}}))
            .await;
    };
    let (list, ()) = tokio::join!(list, serve);
    assert!(
        matches!(list, Err(Error::LineTooLong(bytes)) if bytes > limit),
        "{list:?}"
    );

    server.send(thread_started()).await;
    server.send(turn_started("u1")).await;
    let mut request = approval(3, "u1");
    request["params"]["command"] = json!("y".repeat(limit * 10));
    server.send(request).await;
    // An approval nobody can be shown is refused, never allowed.
    assert_eq!(
        server.recv().await,
        json!({"id": 3, "result": {"decision": "decline"}})
    );
    until(&mut outputs, |output| {
        matches!(output, Output::RequestRefused { .. }).then_some(())
    })
    .await;
    assert_eq!(connection.open_requests(), 0);
    server
        .send(json!({"method": "thread/compacted", "params": {"threadId": "t1"}}))
        .await;
    until(&mut outputs, |output| {
        matches!(output, Output::Event(AgentEvent::ContextCompacted)).then_some(())
    })
    .await;
}

#[tokio::test]
async fn requests_beyond_the_open_limit_should_be_declined() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    server.send(thread_started()).await;
    server.send(turn_started("u1")).await;
    let limit = i64::try_from(MAX_OPEN_REQUESTS_PER_SESSION).unwrap();
    for id in 0..=limit {
        server.send(approval(id, "u1")).await;
    }
    assert_eq!(
        server.recv().await,
        json!({"id": limit, "result": {"decision": "decline"}})
    );
    until(&mut outputs, |output| {
        matches!(output, Output::RequestRefused { .. }).then_some(())
    })
    .await;
    assert_eq!(connection.open_requests(), MAX_OPEN_REQUESTS_PER_SESSION);
}

#[tokio::test]
async fn with_nobody_listening_an_approval_should_be_declined() {
    let (_connection, outputs, mut server) = connect(1 << 20);
    drop(outputs);
    server.send(thread_started()).await;
    server.send(turn_started("u1")).await;
    server.send(approval(0, "u1")).await;
    assert_eq!(
        server.recv().await,
        json!({"id": 0, "result": {"decision": "decline"}})
    );
}

#[tokio::test]
async fn a_turn_needs_a_thread_and_names_it() {
    let (connection, _outputs, mut server) = connect(1 << 20);
    assert!(matches!(
        connection.send_text("hi", json!({}), WAIT).await,
        Err(Error::InvalidOptions(_))
    ));
    let start = connection.start_thread(json!({"cwd": "C:\\w", "ephemeral": true}), WAIT);
    let serve = async {
        let asked = server.recv().await;
        assert_eq!(asked["method"], "thread/start");
        server
            .send(json!({"id": asked["id"], "result": {"thread": {"id": "t9"}}}))
            .await;
    };
    let (thread, ()) = tokio::join!(start, serve);
    assert_eq!(thread.unwrap(), "t9");
    let turn = connection.send_text("hi", json!({"effort": "low"}), WAIT);
    let serve = async {
        let asked = server.recv().await;
        assert_eq!(asked["method"], "turn/start");
        assert_eq!(
            asked["params"],
            json!({"threadId": "t9", "effort": "low", "input": [{"type": "text", "text": "hi", "text_elements": []}]})
        );
        server
            .send(json!({"id": asked["id"], "result": {"turn": {"id": "u7"}}}))
            .await;
    };
    let (turn, ()) = tokio::join!(turn, serve);
    assert_eq!(turn.unwrap(), "u7");
    assert_eq!(connection.turn_id().as_deref(), Some("u7"));
}

#[tokio::test]
async fn shutting_down_should_close_the_input_of_the_process() {
    let (connection, _outputs, mut server) = connect(1 << 20);
    let close = async {
        let mut line = String::new();
        let read = tokio::time::timeout(WAIT, server.input.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(read, 0, "end of input");
        server.die();
    };
    tokio::join!(connection.shutdown(WAIT), close);
}

/// Starts thread `t1` and turn `u1` as Codex would announce them.
async fn running_turn(server: &mut Server, outputs: &mut Receiver<Output>) {
    server.send(thread_started()).await;
    server.send(turn_started("u1")).await;
    until(outputs, |output| {
        matches!(output, Output::TurnStarted { .. }).then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_steer_codex_takes_should_be_reported_before_its_turn_ends() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    running_turn(&mut server, &mut outputs).await;
    let requester = connection.requester();

    let steer = tokio::spawn(async move {
        requester
            .steer_turn(
                "u1",
                vec![json!({"type": "text", "text": "more"})],
                "m-1",
                WAIT,
            )
            .await
    });
    let sent = server.recv().await;
    // The answer and the turn's end in one write: the order must hold.
    server
        .send_raw(&format!(
            "{}\n{}\n",
            json!({"id": sent["id"], "result": {"turnId": "u1"}}),
            json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "u1", "status": "completed"}}})
        ))
        .await;
    let turn = steer.await.unwrap().unwrap();
    let mut seen = Vec::new();
    while seen.len() < 2 {
        match next(&mut outputs).await {
            Output::Steered { turn_id, tag } => seen.push(format!("steered {turn_id} {tag}")),
            Output::Event(AgentEvent::TurnCompleted(_)) => seen.push("end".to_owned()),
            _ => {}
        }
    }

    assert_eq!(sent["method"], "turn/steer");
    assert_eq!(
        (
            &sent["params"]["threadId"],
            &sent["params"]["expectedTurnId"]
        ),
        (&json!("t1"), &json!("u1"))
    );
    assert_eq!(turn, "u1");
    assert_eq!(seen, ["steered u1 m-1", "end"]);
}

#[tokio::test]
async fn a_steer_taken_by_a_turn_that_ended_before_the_answer_should_count_once() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    running_turn(&mut server, &mut outputs).await;
    let requester = connection.requester();

    let steer = {
        let requester = requester.clone();
        tokio::spawn(async move {
            requester
                .steer_turn(
                    "u1",
                    vec![json!({"type": "text", "text": "more"})],
                    "m-1",
                    WAIT,
                )
                .await
        })
    };
    let sent = server.recv().await;
    // Codex took the message, but the turn's end is read before the answer.
    server
        .send_raw(&format!(
            "{}\n{}\n",
            json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "u1", "status": "completed"}}}),
            json!({"id": sent["id"], "result": {"turnId": "u1"}})
        ))
        .await;
    let turn = steer.await.unwrap();
    let mut seen = Vec::new();
    while seen.len() < 2 {
        match next(&mut outputs).await {
            Output::Steered { turn_id, tag } => seen.push(format!("steered {turn_id} {tag}")),
            Output::Event(AgentEvent::TurnCompleted(_)) => seen.push("end".to_owned()),
            _ => {}
        }
    }

    assert_eq!(turn.unwrap(), "u1");
    assert_eq!(seen, ["end", "steered u1 m-1"]);
    // The connection goes on: the next turn starts.
    let start = tokio::spawn(async move {
        requester
            .start_turn(
                vec![json!({"type": "text", "text": "next"})],
                json!({}),
                WAIT,
            )
            .await
    });
    let sent = server.recv().await;
    server
        .send(json!({"id": sent["id"], "result": {"turn": {"id": "u2", "status": "inProgress", "items": []}}}))
        .await;
    assert_eq!(sent["method"], "turn/start");
    assert!(start.await.unwrap().is_ok());
}

#[tokio::test]
async fn a_steer_codex_refuses_or_puts_elsewhere_should_report_no_steer() {
    let (connection, mut outputs, mut server) = connect(1 << 20);
    running_turn(&mut server, &mut outputs).await;
    let requester = connection.requester();

    let refused = {
        let requester = requester.clone();
        let steer = tokio::spawn(async move {
            requester
                .steer_turn(
                    "u1",
                    vec![json!({"type": "text", "text": "a"})],
                    "m-1",
                    WAIT,
                )
                .await
        });
        let sent = server.recv().await;
        server
            .send(json!({"error": {"code": -32600, "message": "no active turn to steer"}, "id": sent["id"]}))
            .await;
        steer.await.unwrap()
    };
    let elsewhere = {
        let steer = tokio::spawn(async move {
            requester
                .steer_turn(
                    "u1",
                    vec![json!({"type": "text", "text": "b"})],
                    "m-2",
                    WAIT,
                )
                .await
        });
        let sent = server.recv().await;
        server
            .send(json!({"id": sent["id"], "result": {"turnId": "u-other"}}))
            .await;
        steer.await.unwrap()
    };
    server
        .send(json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": {"id": "u1", "status": "completed"}}}))
        .await;
    let mut steered = 0;
    loop {
        match next(&mut outputs).await {
            Output::Steered { .. } => steered += 1,
            Output::Event(AgentEvent::TurnCompleted(_)) => break,
            _ => {}
        }
    }

    assert!(
        matches!(refused, Err(Error::Rpc { code: -32600, .. })),
        "{refused:?}"
    );
    assert!(
        matches!(elsewhere, Err(Error::Unsupported(_))),
        "{elsewhere:?}"
    );
    assert_eq!(steered, 0);
}

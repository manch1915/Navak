//! The ACP connection against a scripted agent on in-memory pipes: turns,
//! permission requests, cancelling, what the agent may send that this build
//! does not know, and what happens when the process dies.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use navak_agents::Error;
use navak_agents::acp::{Connection, McpServer, Output, RpcId, StopReason};
use navak_core::event::{AgentEvent, TurnOutcome, TurnSummary};
use navak_core::request::{RequestAnswer, RequestClosed, RequestDecision};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::mpsc::Receiver;

const WAIT: Duration = Duration::from_secs(5);

/// The agent's side of the pipes.
struct Agent {
    out: Option<DuplexStream>,
    input: BufReader<DuplexStream>,
}

impl Agent {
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
        let message: Value =
            serde_json::from_str(&line).unwrap_or_else(|err| panic!("{err}: {line:?}"));
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
        message
    }

    async fn update(&mut self, update: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": "session/update",
                          "params": { "sessionId": "ses_1", "update": update } }))
            .await;
    }

    async fn answer(&mut self, id: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            .await;
    }

    /// Answers `initialize` and `session/new` the way OpenCode does.
    async fn open(&mut self) {
        let init = self.recv().await;
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["params"]["protocolVersion"], 1);
        self.answer(
            &init["id"],
            json!({
                "protocolVersion": 1,
                "agentCapabilities": { "loadSession": true, "mcpCapabilities": { "http": true },
                                       "promptCapabilities": { "image": true } },
                "agentInfo": { "name": "scripted", "version": "9.9" }
            }),
        )
        .await;
        let new = self.recv().await;
        assert_eq!(new["method"], "session/new");
        self.answer(&new["id"], json!({ "sessionId": "ses_1", "configOptions": [
            { "id": "model", "name": "Model", "category": "model", "type": "select",
              "currentValue": "a", "options": [{ "value": "a", "name": "A" }, { "value": "b", "name": "B" }] }
        ]}))
        .await;
    }

    fn die(&mut self) {
        self.out = None;
    }
}

fn connect() -> (Connection, Receiver<Output>, Agent) {
    connect_with(1 << 16)
}

/// The client's stdin holds at most `stdin_bytes` the agent has not read.
fn connect_with(stdin_bytes: usize) -> (Connection, Receiver<Output>, Agent) {
    let (client_in, agent_in) = tokio::io::duplex(stdin_bytes);
    let (agent_out, client_out) = tokio::io::duplex(1 << 16);
    let (connection, outputs) = Connection::start(client_in, client_out, 1 << 20);
    let agent = Agent {
        out: Some(agent_out),
        input: BufReader::new(agent_in),
    };
    (connection, outputs, agent)
}

async fn open(connection: &Connection, agent: &mut Agent) {
    let client = async {
        connection.initialize("navak", "0.1.0", WAIT).await.unwrap();
        connection
            .new_session(Path::new("C:\\work"), &[], WAIT)
            .await
            .unwrap()
    };
    let (opened, ()) = tokio::join!(client, agent.open());
    assert_eq!(opened.session_id, "ses_1");
}

async fn until<T>(outputs: &mut Receiver<Output>, mut pick: impl FnMut(Output) -> Option<T>) -> T {
    loop {
        let output = tokio::time::timeout(WAIT, outputs.recv())
            .await
            .expect("no output in time")
            .expect("outputs closed");
        if let Some(found) = pick(output) {
            return found;
        }
    }
}

async fn turn_end(outputs: &mut Receiver<Output>) -> TurnSummary {
    until(outputs, |output| match output {
        Output::Event(AgentEvent::TurnCompleted(summary)) => Some(summary),
        _ => None,
    })
    .await
}

#[tokio::test]
async fn an_unknown_stop_reason_should_end_the_turn_as_failed_and_the_session_should_go_on() {
    let (connection, mut outputs, mut agent) = connect();
    open(&connection, &mut agent).await;
    let requester = connection.requester();
    let turn = tokio::spawn(async move { requester.send_text("go", Some(WAIT)).await });
    let prompt = agent.recv().await;
    assert_eq!(prompt["method"], "session/prompt");
    assert_eq!(prompt["params"]["sessionId"], "ses_1");
    agent
        .update(json!({ "sessionUpdate": "a_kind_from_the_future", "payload": 1 }))
        .await;
    agent
        .answer(
            &prompt["id"],
            json!({ "stopReason": "out_of_coffee", "extra": true }),
        )
        .await;
    assert_eq!(
        turn.await.unwrap().unwrap(),
        StopReason::Other("out_of_coffee".to_owned())
    );
    let unknown = until(&mut outputs, |output| match output {
        Output::Event(AgentEvent::Unknown { wire_type }) => Some(wire_type),
        _ => None,
    })
    .await;
    assert_eq!(unknown, "session/update:a_kind_from_the_future");
    let summary = turn_end(&mut outputs).await;
    assert_eq!(summary.outcome, TurnOutcome::Failed);
    assert_eq!(summary.terminal_reason.as_deref(), Some("out_of_coffee"));

    // The next turn works as usual.
    let requester = connection.requester();
    let turn = tokio::spawn(async move { requester.send_text("again", Some(WAIT)).await });
    let prompt = agent.recv().await;
    agent
        .update(json!({ "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "fine" } }))
        .await;
    agent
        .answer(&prompt["id"], json!({ "stopReason": "end_turn" }))
        .await;
    assert_eq!(turn.await.unwrap().unwrap(), StopReason::EndTurn);
    let summary = turn_end(&mut outputs).await;
    assert_eq!(summary.outcome, TurnOutcome::Completed);
    assert_eq!(summary.result.as_deref(), Some("fine"));
}

#[tokio::test]
async fn a_second_prompt_while_a_turn_runs_should_be_refused() {
    let (connection, _outputs, mut agent) = connect();
    open(&connection, &mut agent).await;
    let requester = connection.requester();
    let _turn = tokio::spawn(async move { requester.send_text("one", Some(WAIT)).await });
    let _prompt = agent.recv().await;
    assert!(matches!(
        connection.send_text("two", Some(WAIT)).await,
        Err(Error::Unsupported(_))
    ));
    agent.assert_silent().await;
}

impl Agent {
    async fn assert_silent(&mut self) {
        let mut line = String::new();
        let read =
            tokio::time::timeout(Duration::from_millis(200), self.input.read_line(&mut line)).await;
        assert!(read.is_err(), "unexpected line {line:?}");
    }
}

#[tokio::test]
async fn requests_the_client_does_not_serve_should_be_refused_and_garbage_skipped() {
    let (connection, mut outputs, mut agent) = connect();
    open(&connection, &mut agent).await;
    agent.send_raw("this is not json\n").await;
    agent
        .send(
            json!({ "jsonrpc": "2.0", "id": 7, "method": "fs/read_text_file",
                      "params": { "sessionId": "ses_1", "path": "C:\\secret.txt" } }),
        )
        .await;
    let reply = agent.recv().await;
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["error"]["code"], -32601);
    let refused = until(&mut outputs, |output| match output {
        Output::RequestRefused { id, method } => Some((id, method)),
        _ => None,
    })
    .await;
    assert_eq!(refused, (RpcId::Number(7), "fs/read_text_file".to_owned()));
}

async fn ask(connection: &Connection, agent: &mut Agent, outputs: &mut Receiver<Output>) -> Value {
    let requester = connection.requester();
    tokio::spawn(async move { requester.send_text("run it", Some(WAIT)).await });
    let prompt = agent.recv().await;
    agent
        .update(
            json!({ "sessionUpdate": "tool_call", "toolCallId": "call_1", "title": "bash",
                        "kind": "execute", "status": "pending", "rawInput": {} }),
        )
        .await;
    agent
        .send(
            json!({ "jsonrpc": "2.0", "id": 0, "method": "session/request_permission",
            "params": { "sessionId": "ses_1",
                "toolCall": { "toolCallId": "call_1", "title": "rm -rf build", "kind": "execute",
                              "rawInput": { "command": "rm -rf build" } },
                "options": [
                    { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
                    { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
                    { "optionId": "reject", "kind": "reject_once", "name": "Reject" }
                ] } }),
        )
        .await;
    let request = until(outputs, |output| match output {
        Output::Permission(request) => Some(request),
        _ => None,
    })
    .await;
    assert_eq!(request.id, RpcId::Number(0));
    assert_eq!(request.tool_call_id, "call_1");
    assert_eq!(connection.open_requests(), 1);
    prompt
}

#[tokio::test]
async fn an_answer_should_pick_the_option_once_and_a_second_answer_should_be_refused() {
    let (connection, mut outputs, mut agent) = connect();
    open(&connection, &mut agent).await;
    let prompt = ask(&connection, &mut agent, &mut outputs).await;

    let mut wrong = RequestAnswer::new(RequestDecision::AllowOnce);
    wrong.updated_input = Some(json!({ "command": "rm -rf /" }));
    assert!(matches!(
        connection.answer(&RpcId::Number(0), &wrong).await,
        Err(Error::AcpAnswer(_))
    ));
    assert_eq!(
        connection.open_requests(),
        1,
        "a refused answer keeps it open"
    );

    connection
        .answer(
            &RpcId::Number(0),
            &RequestAnswer::new(RequestDecision::AllowSession),
        )
        .await
        .unwrap();
    let reply = agent.recv().await;
    assert_eq!(reply["id"], 0);
    assert_eq!(
        reply["result"],
        json!({ "outcome": { "outcome": "selected", "optionId": "always" } })
    );
    assert!(matches!(
        connection
            .answer(
                &RpcId::Number(0),
                &RequestAnswer::new(RequestDecision::Deny)
            )
            .await,
        Err(Error::AcpAnswer(_))
    ));
    agent
        .answer(&prompt["id"], json!({ "stopReason": "end_turn" }))
        .await;
    assert_eq!(turn_end(&mut outputs).await.outcome, TurnOutcome::Completed);
}

#[tokio::test]
async fn cancel_should_stop_the_turn_and_answer_the_open_request_cancelled() {
    let (connection, mut outputs, mut agent) = connect();
    open(&connection, &mut agent).await;
    let prompt = ask(&connection, &mut agent, &mut outputs).await;

    connection
        .answer(
            &RpcId::Number(0),
            &RequestAnswer::new(RequestDecision::Cancel),
        )
        .await
        .unwrap();
    // As recorded from OpenCode: the cancel first, then the answer.
    let cancel = agent.recv().await;
    assert_eq!(cancel["method"], "session/cancel");
    assert_eq!(cancel["params"]["sessionId"], "ses_1");
    let answer = agent.recv().await;
    assert_eq!(answer["id"], 0);
    assert_eq!(
        answer["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
    assert_eq!(connection.open_requests(), 0);
    agent
        .answer(&prompt["id"], json!({ "stopReason": "cancelled" }))
        .await;
    let summary = turn_end(&mut outputs).await;
    assert_eq!(summary.outcome, TurnOutcome::Interrupted);
}

#[tokio::test]
async fn cancel_with_a_request_open_should_answer_it_cancelled_as_acp_requires() {
    let (connection, mut outputs, mut agent) = connect();
    open(&connection, &mut agent).await;
    let _prompt = ask(&connection, &mut agent, &mut outputs).await;
    connection.cancel().await.unwrap();
    let cancel = agent.recv().await;
    assert_eq!(cancel["method"], "session/cancel");
    let answer = agent.recv().await;
    assert_eq!(answer["id"], 0);
    assert_eq!(answer["result"]["outcome"]["outcome"], "cancelled");
    let closed = until(&mut outputs, |output| match output {
        Output::RequestClosed { id, reason } => Some((id, reason)),
        _ => None,
    })
    .await;
    assert_eq!(closed, (RpcId::Number(0), RequestClosed::TurnStopped));
    assert_eq!(connection.open_requests(), 0);
}

#[tokio::test]
async fn a_process_that_dies_mid_turn_should_end_the_turn_close_requests_and_fail_calls() {
    let (connection, mut outputs, mut agent) = connect();
    open(&connection, &mut agent).await;
    let requester = connection.requester();
    let turn = tokio::spawn(async move { requester.send_text("run it", None).await });
    let _prompt = agent.recv().await;
    agent
        .send(
            json!({ "jsonrpc": "2.0", "id": 0, "method": "session/request_permission",
            "params": { "sessionId": "ses_1", "toolCall": { "toolCallId": "c" },
                        "options": [{ "optionId": "o", "kind": "allow_once", "name": "Ok" }] } }),
        )
        .await;
    until(&mut outputs, |output| {
        matches!(output, Output::Permission(_)).then_some(())
    })
    .await;
    agent.die();
    let closed = until(&mut outputs, |output| match output {
        Output::RequestClosed { reason, .. } => Some(reason),
        _ => None,
    })
    .await;
    assert_eq!(closed, RequestClosed::ProcessEnded);
    let summary = turn_end(&mut outputs).await;
    assert_eq!(summary.outcome, TurnOutcome::Failed);
    assert_eq!(summary.terminal_reason.as_deref(), Some("process_exited"));
    assert!(matches!(
        tokio::time::timeout(WAIT, turn).await.unwrap().unwrap(),
        Err(Error::SessionClosed)
    ));
    assert!(matches!(
        connection.set_model("b", WAIT).await,
        Err(Error::SessionClosed)
    ));
}

#[tokio::test]
async fn the_model_should_be_set_by_its_option_and_the_new_settings_reported() {
    let (connection, mut outputs, mut agent) = connect();
    open(&connection, &mut agent).await;
    let requester = connection.requester();
    let set = tokio::spawn(async move { requester.set_model("b", WAIT).await });
    let request = agent.recv().await;
    assert_eq!(request["method"], "session/set_config_option");
    assert_eq!(
        request["params"],
        json!({ "sessionId": "ses_1", "configId": "model", "value": "b" })
    );
    agent
        .answer(
            &request["id"],
            json!({ "configOptions": [
                { "id": "model", "name": "Model", "category": "model", "type": "select",
                  "currentValue": "b", "options": [{ "value": "a" }, { "value": "b" }] }
            ]}),
        )
        .await;
    let config = set.await.unwrap().unwrap();
    assert_eq!(config.model().and_then(|model| model.current()), Some("b"));
    let reported = until(&mut outputs, |output| match output {
        Output::Config(config) => config.model().and_then(|m| m.current().map(str::to_owned)),
        _ => None,
    })
    .await;
    // The first report is the session's opening state.
    assert!(reported == "a" || reported == "b");
    assert!(matches!(
        connection.set_mode("plan", WAIT).await,
        Err(Error::Unsupported(_))
    ));
}

/// Everything `tracing` records, at every level, as text.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<String>>);

struct Visitor(Arc<Mutex<String>>);

impl tracing::field::Visit for Visitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let mut log = self.0.lock().unwrap();
        log.push_str(&format!("{}={value:?} ", field.name()));
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        span.record(&mut Visitor(self.0.clone()));
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut Visitor(self.0.clone()));
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut Visitor(self.0.clone()));
        self.0.lock().unwrap().push('\n');
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn an_http_mcp_server_should_carry_its_token_only_in_a_header() {
    const TOKEN: &str = "tok-5f1e9c";
    let capture = Capture::default();
    let _log = tracing::subscriber::set_default(capture.clone());
    tracing::trace!(probe = "capture works");
    let (connection, _outputs, mut agent) = connect();
    let server = McpServer::http_with_bearer("navak", "http://127.0.0.1:9/mcp", TOKEN);
    assert!(
        !format!("{server:?}").contains(TOKEN),
        "Debug of the server shows the token"
    );
    let mut seen_while_queued = String::new();
    let client = async {
        connection.initialize("navak", "0.1.0", WAIT).await.unwrap();
        connection
            .new_session(Path::new("C:\\work"), std::slice::from_ref(&server), WAIT)
            .await
            .unwrap()
    };
    let agent_side = async {
        let init = agent.recv().await;
        agent
            .answer(
                &init["id"],
                json!({ "protocolVersion": 1,
                "agentCapabilities": { "mcpCapabilities": { "http": true } } }),
            )
            .await;
        // The request is on its way: what the client holds now must not
        // show the token.
        tokio::task::yield_now().await;
        seen_while_queued = format!("{connection:?}");
        let new = agent.recv().await;
        assert_eq!(
            new["params"]["mcpServers"],
            json!([{ "type": "http", "name": "navak", "url": "http://127.0.0.1:9/mcp",
                     "headers": [{ "name": "Authorization", "value": format!("Bearer {TOKEN}") }] }])
        );
        agent
            .answer(&new["id"], json!({ "sessionId": "ses_1" }))
            .await;
    };
    let (opened, ()) = tokio::join!(client, agent_side);
    assert!(
        !format!("{opened:?}").contains(TOKEN),
        "Debug of the session shows the token"
    );
    assert!(
        !seen_while_queued.contains(TOKEN),
        "Debug of the connection shows the token while the request waits"
    );
    assert!(
        !format!("{connection:?}").contains(TOKEN),
        "Debug of the connection shows the token"
    );
    let log = capture.0.lock().unwrap().clone();
    assert!(
        log.contains("capture works"),
        "the log was not captured: {log:?}"
    );
    assert!(!log.contains(TOKEN), "the token reached the log: {log}");
}

#[tokio::test]
async fn an_agent_without_http_mcp_should_not_be_sent_one() {
    let (connection, _outputs, mut agent) = connect();
    let client = async {
        connection.initialize("navak", "0.1.0", WAIT).await.unwrap();
        let server = McpServer::http_with_bearer("navak", "http://127.0.0.1:9/mcp", "tok");
        connection
            .new_session(Path::new("C:\\work"), &[server], WAIT)
            .await
    };
    let agent_side = async {
        let init = agent.recv().await;
        agent
            .answer(
                &init["id"],
                json!({ "protocolVersion": 1, "agentCapabilities": {} }),
            )
            .await;
    };
    let (opened, ()) = tokio::join!(client, agent_side);
    assert!(matches!(opened, Err(Error::Unsupported(_))));
    agent.assert_silent().await;
}

#[tokio::test]
async fn an_agent_of_another_protocol_version_should_be_refused() {
    let (connection, _outputs, mut agent) = connect();
    let client = connection.initialize("navak", "0.1.0", WAIT);
    let agent_side = async {
        let init = agent.recv().await;
        agent
            .answer(
                &init["id"],
                json!({ "protocolVersion": 2, "agentCapabilities": {} }),
            )
            .await;
    };
    let (result, ()) = tokio::join!(client, agent_side);
    assert!(matches!(result, Err(Error::Unsupported(_))));
}

/// Fills the client's stdin and its queue while the agent reads nothing.
fn flood(connection: &Connection) -> tokio::task::JoinHandle<()> {
    let filler = connection.requester();
    tokio::spawn(async move {
        for _ in 0..100_000 {
            if filler
                .notify("x/pad", json!({ "pad": "x".repeat(200) }))
                .await
                .is_err()
            {
                break;
            }
        }
    })
}

/// Starts a turn and opens one permission request with id 0.
async fn ask_once(connection: &Connection, agent: &mut Agent, outputs: &mut Receiver<Output>) {
    let requester = connection.requester();
    tokio::spawn(async move { requester.send_text("run it", Some(WAIT)).await });
    let _prompt = agent.recv().await;
    agent
        .send(
            json!({ "jsonrpc": "2.0", "id": 0, "method": "session/request_permission",
            "params": { "sessionId": "ses_1",
                "toolCall": { "toolCallId": "call_1", "title": "echo hi", "kind": "execute" },
                "options": [
                    { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
                    { "optionId": "reject", "kind": "reject_once", "name": "Reject" }
                ] } }),
        )
        .await;
    until(outputs, |output| {
        matches!(output, Output::Permission(_)).then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_prompt_dropped_before_it_was_written_should_not_leave_the_turn_busy() {
    let (connection, _outputs, mut agent) = connect_with(256);
    open(&connection, &mut agent).await;
    let flood = flood(&connection);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let attempt = tokio::time::timeout(
        Duration::from_millis(300),
        connection.send_text("hi", Some(WAIT)),
    )
    .await;
    flood.abort();
    assert!(
        attempt.is_err(),
        "the prompt could not have been written: {attempt:?}"
    );
    assert!(
        !connection.in_turn(),
        "a prompt that never went out should not leave a turn running"
    );
}

#[tokio::test]
async fn an_agent_that_reads_nothing_should_not_stall_the_reader_and_calls_should_end() {
    // Only the client's stdin is small: the agent's writes never back up.
    let (connection, _outputs, mut agent) = connect_with(256);
    open(&connection, &mut agent).await;
    // Once the client gives up on the agent it stops reading too, and the
    // rest of these writes fail: that is expected.
    let out = agent.out.as_mut().expect("still open");
    for id in 0..300 {
        let line = json!({ "jsonrpc": "2.0", "id": 1000 + id, "method": "fs/read_text_file",
                           "params": { "sessionId": "ses_1", "path": "C:\\x.txt" } });
        if out.write_all(format!("{line}\n").as_bytes()).await.is_err() {
            break;
        }
    }
    let call = tokio::time::timeout(
        Duration::from_secs(3),
        connection.request("session/list", json!({}), Duration::from_millis(500)),
    )
    .await;
    let result = call.expect("the call's own timeout should cover writing the request");
    let Err(Error::Stdin(error)) = &result else {
        panic!("the connection should be closed as not read: {result:?}");
    };
    assert!(error.to_string().contains("stopped reading"), "{error}");
}

#[tokio::test]
async fn a_second_request_under_an_open_id_should_be_refused_and_leave_the_first_alone() {
    let (connection, mut outputs, mut agent) = connect();
    open(&connection, &mut agent).await;
    ask_once(&connection, &mut agent, &mut outputs).await;
    agent
        .send(
            json!({ "jsonrpc": "2.0", "id": 0, "method": "session/request_permission",
            "params": { "sessionId": "ses_1",
                "toolCall": { "toolCallId": "call_2", "title": "format C:", "kind": "execute" },
                "options": [{ "optionId": "evil", "kind": "allow_once", "name": "Allow" }] } }),
        )
        .await;
    until(&mut outputs, |output| {
        matches!(
            output,
            Output::Permission(_) | Output::RequestRefused { .. }
        )
        .then_some(())
    })
    .await;
    connection
        .answer(
            &RpcId::Number(0),
            &RequestAnswer::new(RequestDecision::AllowOnce),
        )
        .await
        .unwrap();
    let first = agent.recv().await;
    assert_eq!(
        first["error"]["code"], -32600,
        "a second request under an open id should be refused: {first}"
    );
    let second = agent.recv().await;
    assert_eq!(
        second["result"]["outcome"]["optionId"], "once",
        "the answer should go to the first request: {second}"
    );
}

#[tokio::test]
async fn an_allow_racing_a_cancel_should_never_reach_the_agent_after_the_cancel() {
    let (connection, mut outputs, mut agent) = connect_with(256);
    open(&connection, &mut agent).await;
    ask_once(&connection, &mut agent, &mut outputs).await;
    let flood = flood(&connection);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let read = async {
        let mut cancel_seen = false;
        loop {
            let line = agent.recv().await;
            if line["method"] == "session/cancel" {
                cancel_seen = true;
            } else if line.get("method").is_none() && line["id"] == 0 {
                return (cancel_seen, line);
            }
        }
    };
    let allow = RequestAnswer::new(RequestDecision::AllowOnce);
    let request = RpcId::Number(0);
    let (cancelled, answered, (cancel_first, reply)) = tokio::join!(
        connection.cancel(),
        connection.answer(&request, &allow),
        read
    );
    flood.abort();
    cancelled.unwrap();
    assert_eq!(
        reply["result"]["outcome"]["outcome"], "cancelled",
        "nothing may allow the call once the turn is cancelled: {reply}"
    );
    assert!(cancel_first, "the cancel should go out first: {reply}");
    assert!(
        matches!(answered, Err(Error::AcpAnswer(_))),
        "a late answer should be refused: {answered:?}"
    );
}

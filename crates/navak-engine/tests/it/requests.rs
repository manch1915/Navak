//! Requests of the agent for the user, end to end with the fake agent:
//! announced, listed, answered once, withdrawn by a stop, and answered from
//! a client that connected later or from the console.

#![allow(
    clippy::unwrap_used,
    reason = "a raw pipe client in a test: any failure should fail the test"
)]

use crate::common;

use common::{TestEnv, next_event, stdout, wait_item};
use navak_core::event::AgentEvent;
use navak_core::model::QueueStatus;
use navak_core::request::{
    PendingRequest, RequestAnswer, RequestClosed, RequestDecision, RequestKind,
};
use navak_ipc::{ClientError, ErrorCode, Event, EventStream};

async fn opened(events: &mut EventStream, seen: &mut Vec<Event>) -> PendingRequest {
    next_event(events, seen, |event| match event {
        Event::RequestOpened { request } => Some((**request).clone()),
        _ => None,
    })
    .await
}

async fn closed(events: &mut EventStream, seen: &mut Vec<Event>) -> RequestClosed {
    next_event(events, seen, |event| match event {
        Event::RequestClosed { reason, .. } => Some(*reason),
        _ => None,
    })
    .await
}

async fn result(events: &mut EventStream, seen: &mut Vec<Event>) -> String {
    next_event(events, seen, |event| match event {
        Event::SessionEvent {
            event: AgentEvent::TurnCompleted(summary),
            ..
        } => Some(summary.result.clone().unwrap_or_default()),
        _ => None,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_permission_request_should_be_answered_once_and_reach_the_agent() {
    let mut env = TestEnv::new("requests-allow");
    env.start_engine().await;
    let client = env.client().await;
    let other = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let mut seen = Vec::new();

    let message = client
        .send(session.id.clone(), "ask:Bash", false)
        .await
        .unwrap();
    let request = opened(&mut events, &mut seen).await;
    let listed = other.requests(Some(session.id.clone())).await.unwrap();
    let mut edited = RequestAnswer::new(RequestDecision::AllowOnce);
    edited.updated_input = Some(serde_json::json!({"command": "echo edited"}));
    client
        .answer_request(request.id.clone(), edited)
        .await
        .unwrap();
    let late = other
        .answer_request(
            request.id.clone(),
            RequestAnswer::new(RequestDecision::Deny),
        )
        .await;
    let reason = closed(&mut events, &mut seen).await;
    let answer = result(&mut events, &mut seen).await;
    wait_item(&client, &session.id, message.id, QueueStatus::Done).await;

    assert_eq!(request.kind, RequestKind::Permission);
    assert_eq!(request.tool_name, "Bash");
    assert_eq!(request.input["command"], "echo hi");
    assert_eq!(listed, [request]);
    assert!(
        matches!(&late, Err(ClientError::Rpc(err)) if err.code == ErrorCode::Conflict),
        "{late:?}"
    );
    assert_eq!(reason, RequestClosed::Answered);
    assert_eq!(answer, r#"allowed: {"command":"echo edited"}"#);
    assert!(client.requests(None).await.unwrap().is_empty());
}

/// The input of the fake agent's `ask:Write`, built the same way.
fn big_write() -> serde_json::Value {
    let content: String = (0..8 * 1024)
        .map(|n| format!("line {n:05} \"quoted\"\t\n"))
        .collect();
    serde_json::json!({"file_path": "big.txt", "content": content})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_input_should_be_left_out_of_events_and_sent_whole_on_asking() {
    let mut env = TestEnv::new("requests-input");
    env.start_engine().await;
    let client = env.client().await;
    let other = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let mut seen = Vec::new();
    let expected = big_write();
    let expected_bytes = serde_json::to_vec(&expected).unwrap();

    let message = client
        .send(session.id.clone(), "ask:Write", false)
        .await
        .unwrap();
    let request = opened(&mut events, &mut seen).await;
    let listed = other.requests(Some(session.id.clone())).await.unwrap();
    let full = other.request_input(request.id.clone()).await.unwrap();
    client
        .answer_request(
            request.id.clone(),
            RequestAnswer::new(RequestDecision::Deny),
        )
        .await
        .unwrap();
    let reason = closed(&mut events, &mut seen).await;
    wait_item(&client, &session.id, message.id, QueueStatus::Done).await;
    let gone = client.request_input(request.id.clone()).await;
    let unknown = client
        .request_input(navak_core::request::RequestId("nope".to_owned()))
        .await;

    assert!(expected_bytes.len() > 200 * 1024);
    assert_eq!(request.input, serde_json::Value::Null);
    assert_eq!(request.input_bytes, expected_bytes.len() as u64);
    assert_eq!(listed[0].input, serde_json::Value::Null);
    assert_eq!(full.request_id, request.id);
    assert_eq!(full.input_bytes, request.input_bytes);
    // Compared as values: with `serde_json/preserve_order` (switched on by `navak-skills`)
    // keys keep the agent's order, so the bytes of the test's own `json!` may differ.
    assert_eq!(full.input, expected);
    assert_eq!(
        serde_json::to_vec(&full.input).unwrap().len(),
        expected_bytes.len()
    );
    assert_eq!(reason, RequestClosed::Answered);
    for refused in [&gone, &unknown] {
        assert!(
            matches!(refused, Err(ClientError::Rpc(err)) if err.code == ErrorCode::NotFound),
            "{refused:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_queue_should_list_open_items_alone_or_with_recent_history() {
    let mut env = TestEnv::new("queue-open");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let mut seen = Vec::new();

    let done = client
        .send(session.id.clone(), "hello", false)
        .await
        .unwrap();
    wait_item(&client, &session.id, done.id, QueueStatus::Done).await;
    // The turn waits on the request, so its message stays `sending` and the
    // next one waits.
    let asking = client
        .send(session.id.clone(), "ask:Bash", false)
        .await
        .unwrap();
    opened(&mut events, &mut seen).await;
    let waiting = client
        .send(session.id.clone(), "later", false)
        .await
        .unwrap();
    let open = client.queue_open(session.id.clone()).await.unwrap();
    let recent = client.queue_recent(session.id.clone()).await.unwrap();
    let bare = client.queue(session.id.clone()).await.unwrap();

    let ids =
        |items: &[navak_core::model::QueueItem]| items.iter().map(|i| i.id).collect::<Vec<_>>();
    assert_eq!(ids(&open), [asking.id, waiting.id]);
    assert_eq!(open[0].status, QueueStatus::Sending);
    assert_eq!(ids(&recent.items), [done.id, asking.id, waiting.id]);
    assert!(!recent.truncated);
    assert_eq!(bare, recent.items);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_should_withdraw_the_request_and_a_late_answer_should_be_refused() {
    let mut env = TestEnv::new("requests-stop");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let mut seen = Vec::new();

    let message = client
        .send(session.id.clone(), "ask:Bash", false)
        .await
        .unwrap();
    let request = opened(&mut events, &mut seen).await;
    client.interrupt(session.id.clone()).await.unwrap();
    let reason = closed(&mut events, &mut seen).await;
    wait_item(&client, &session.id, message.id, QueueStatus::Done).await;
    let late = client
        .answer_request(request.id, RequestAnswer::new(RequestDecision::AllowOnce))
        .await;

    assert_eq!(reason, RequestClosed::TurnStopped);
    assert!(
        matches!(&late, Err(ClientError::Rpc(err)) if err.code == ErrorCode::Conflict),
        "{late:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_connects_later_should_find_and_answer_the_question() {
    let mut env = TestEnv::new("requests-later");
    env.start_engine().await;
    let session = {
        let first = env.client().await;
        let session = first.create_session(env.new_session()).await.unwrap();
        first
            .send(session.id.clone(), "ask:AskUserQuestion", false)
            .await
            .unwrap();
        session
        // The first client goes away here.
    };
    let client = env.client().await;
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let mut seen = Vec::new();
    let waiting = common::eventually("the question is asked", || async {
        let list = client.requests(Some(session.id.clone())).await.unwrap();
        (!list.is_empty()).then_some(list)
    })
    .await;
    // The request list and the summary are written one after the other, so
    // the mark on the session can trail the request by a moment.
    let summary = common::eventually("the session is marked", || async {
        let query: navak_ipc::ListSummaries =
            serde_json::from_value(serde_json::json!({})).unwrap();
        client
            .session_summaries(query)
            .await
            .unwrap()
            .summaries
            .into_iter()
            .find(|s| s.id == session.id && s.attention.is_some())
    })
    .await;

    let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
    answer.answers = Some(
        [(
            "Which colour?".to_owned(),
            navak_core::request::QuestionAnswer::One("Blue".to_owned()),
        )]
        .into_iter()
        .collect(),
    );
    client
        .answer_request(waiting[0].id.clone(), answer)
        .await
        .unwrap();
    let reply = result(&mut events, &mut seen).await;

    assert_eq!(waiting[0].kind, RequestKind::Question);
    assert_eq!(
        summary.attention.map(|a| a.reason),
        Some(navak_core::model::AttentionReason::Question)
    );
    assert!(
        reply.contains(r#""answers":{"Which colour?":"Blue"}"#),
        "{reply}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_console_client_should_list_and_answer_requests() {
    let mut env = TestEnv::new("requests-cli");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await.unwrap();
    let mut seen = Vec::new();

    client
        .send(session.id.clone(), "ask:Bash", false)
        .await
        .unwrap();
    let request = opened(&mut events, &mut seen).await;
    let listed = env.navak(&["requests", &session.id.0]);
    let answered = env.navak(&[
        "answer",
        &request.id.0,
        "--deny",
        "--message",
        "not on this machine",
    ]);
    let reply = result(&mut events, &mut seen).await;

    assert!(
        stdout(&listed).contains(&format!("{}  ", request.id))
            && stdout(&listed).contains("echo hi"),
        "{}",
        stdout(&listed)
    );
    assert!(answered.status.success(), "{}", common::stderr(&answered));
    assert_eq!(reply, "denied: not on this machine");
}

/// A client that speaks protocol 1.7, line by line.
struct OldClient {
    reader:
        tokio::io::BufReader<tokio::io::ReadHalf<tokio::net::windows::named_pipe::NamedPipeClient>>,
    writer: tokio::io::WriteHalf<tokio::net::windows::named_pipe::NamedPipeClient>,
}

impl OldClient {
    async fn connect(env: &TestEnv) -> Self {
        let pipe = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&env.pipe)
            .unwrap();
        let (read, write) = tokio::io::split(pipe);
        let mut client = Self {
            reader: tokio::io::BufReader::new(read),
            writer: write,
        };
        client
            .call(
                1,
                serde_json::json!({"method": "hello", "params": {"protocol_version":
                    {"major": 1, "minor": 7}, "client_name": "old", "client_version": "0"}}),
            )
            .await;
        client
    }

    /// Sends a request and returns its result, skipping events.
    async fn call(&mut self, id: u64, mut request: serde_json::Value) -> serde_json::Value {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        request["id"] = id.into();
        let mut line = request.to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        loop {
            let mut text = String::new();
            self.reader.read_line(&mut text).await.unwrap();
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            if value["id"] == id {
                return value;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_started_by_an_older_client_should_not_wait_for_an_answer_it_cannot_give() {
    let mut env = TestEnv::new("requests-old");
    env.start_engine().await;
    let mut old = OldClient::connect(&env).await;
    let new = env.new_session();
    let created = old
        .call(
            2,
            serde_json::json!({"method": "sessions.create", "params": new}),
        )
        .await;
    let session = created["result"]["id"].as_str().unwrap().to_owned();

    old.call(
        3,
        serde_json::json!({"method": "sessions.send",
            "params": {"id": session, "text": "ask:Bash"}}),
    )
    .await;
    let refused = common::eventually("the request is answered", || {
        let log = env.fake_log();
        async move { log.iter().any(|l| l.starts_with("answer ")).then_some(log) }
    })
    .await;

    assert!(refused.iter().any(|l| l == "answer deny"), "{refused:?}");
}

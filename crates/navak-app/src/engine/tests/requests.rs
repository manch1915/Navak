//! Requests of agents through the bridge, against a fake engine that keeps
//! two open requests: the list comes on connecting and on demand, an answer
//! goes out once by `requests.answer` and closes its request, and a second
//! answer to it comes back as `conflict`, which the window's model reads as
//! "closed before the answer".

use std::sync::{Arc, Mutex};

use navak_core::model::SessionId;
use navak_core::request::{
    PendingRequest, RequestAnswer, RequestDecision, RequestId as AgentRequestId, RequestKind,
};
use navak_ipc::{Call, ConnectionContext, ErrorCode, EventBus, Handler, Reply, RpcError};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::{FakeServer, WAIT, options, stop_in_time, unique_pipe, wait_until};
use crate::engine::{
    ANSWER_REQUESTS, ActionError, ActionRequest, Answer, Bridge, Command, RequestId, SessionAction,
    Update,
};
use crate::requests::{Notice, Requests};

fn request(id: &str) -> PendingRequest {
    PendingRequest {
        id: AgentRequestId(id.to_owned()),
        session_id: SessionId("s".to_owned()),
        kind: RequestKind::Permission,
        tool_name: "Bash".to_owned(),
        display_name: None,
        description: None,
        tool_use_id: None,
        input: json!({"command": "ls"}),
        input_bytes: 16,
        suggestions: Vec::new(),
        allowed_decisions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        opened_at: 1,
    }
}

struct RequestEngine {
    open: Mutex<Vec<PendingRequest>>,
    calls: Mutex<Vec<String>>,
    /// How long `requests.list` takes.
    list_pause: std::time::Duration,
}

impl Handler for RequestEngine {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::RequestsList(_) => {
                self.calls.lock().unwrap().push("requests.list".to_owned());
                tokio::time::sleep(self.list_pause).await;
                Ok(Reply::Requests(self.open.lock().unwrap().clone()))
            }
            Call::RequestsInput(query) => {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("requests.input {}", query.request_id.0));
                match query.request_id.0.as_str() {
                    "big" => Ok(Reply::RequestInput(navak_ipc::RequestInput {
                        request_id: query.request_id,
                        input: json!({"file_path": "big.txt", "content": "x".repeat(100_000)}),
                        input_bytes: 100_040,
                    })),
                    "huge" => Err(RpcError::new(ErrorCode::TooLarge, "can only be refused")),
                    _ => Err(RpcError::new(ErrorCode::NotFound, "not waiting")),
                }
            }
            Call::RequestsAnswer(answer) => {
                self.calls.lock().unwrap().push(format!(
                    "requests.answer {} {:?}",
                    answer.request_id.0, answer.answer.decision
                ));
                let mut open = self.open.lock().unwrap();
                let Some(index) = open.iter().position(|r| r.id == answer.request_id) else {
                    return Err(RpcError::new(ErrorCode::Conflict, "closed"));
                };
                open.remove(index);
                Ok(Reply::Done)
            }
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

fn answer(n: u64, id: &str) -> Command {
    Command::Act(ActionRequest {
        request: RequestId(ANSWER_REQUESTS + n),
        session: SessionId("s".to_owned()),
        action: SessionAction::Answer(Box::new(Answer {
            request: AgentRequestId(id.to_owned()),
            answer: RequestAnswer::new(RequestDecision::AllowOnce),
            remember: None,
        })),
    })
}

async fn next_relevant(updates: &mut mpsc::Receiver<Update>) -> Update {
    timeout(WAIT, async {
        loop {
            let update = updates.recv().await.expect("the bridge closed its updates");
            if matches!(update, Update::Requests(_) | Update::ActionDone { .. }) {
                return update;
            }
        }
    })
    .await
    .expect("nothing about requests came")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_comes_on_connecting_and_an_answer_closes_its_request_once() {
    let pipe = unique_pipe("requests-answer");
    let engine = Arc::new(RequestEngine {
        open: Mutex::new(vec![request("r1"), request("r2")]),
        calls: Mutex::new(Vec::new()),
        list_pause: std::time::Duration::ZERO,
    });
    let server = FakeServer::start_with(&pipe, EventBus::new(), Arc::clone(&engine));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::FollowRequests).unwrap();

    let mut model = Requests::new();
    let Update::Requests(list) = next_relevant(&mut updates).await else {
        panic!("the list first");
    };
    model.replace(list);
    let session = SessionId("s".to_owned());
    assert_eq!(model.count(&session), 2);

    // The user answers r1; the same press arrives twice.
    let ticket = model
        .begin(&session, &AgentRequestId("r1".to_owned()))
        .expect("r1 is shown");
    bridge.send(answer(1, "r1")).unwrap();
    bridge.send(answer(2, "r1")).unwrap();
    let Update::ActionDone { request, outcome } = next_relevant(&mut updates).await else {
        panic!("the answer's outcome");
    };
    assert_eq!((request, outcome), (RequestId(ANSWER_REQUESTS + 1), Ok(())));
    model.finish(ticket, outcome);
    let Update::ActionDone { request, outcome } = next_relevant(&mut updates).await else {
        panic!("the repeat's outcome");
    };
    assert_eq!(
        (request, outcome),
        (RequestId(ANSWER_REQUESTS + 2), Err(ActionError::Busy)),
        "a second answer to a closed request is refused, not applied elsewhere"
    );

    bridge.send(Command::ReadRequests).unwrap();
    let Update::Requests(list) = next_relevant(&mut updates).await else {
        panic!("the list again");
    };
    model.replace(list);
    assert_eq!(
        model
            .current(&session)
            .map(|entry| entry.request.id.0.as_str()),
        Some("r2")
    );
    assert_eq!(model.notice(&session), None::<Notice>);
    assert_eq!(
        *engine.calls.lock().unwrap(),
        [
            "requests.list",
            "requests.answer r1 AllowOnce",
            "requests.answer r1 AllowOnce",
            "requests.list",
        ]
    );
    stop_in_time(bridge).await;
    server.stop().await;
}

/// An answer the window gave while there was no connection was meant for a
/// card the engine has not confirmed since: it never goes out on the next
/// connection, which the window first checks with a fresh list.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_from_before_a_connection_never_goes_out_on_it() {
    let pipe = unique_pipe("requests-replay");
    let mut options = options(&pipe);
    // A long, fixed pause after the failed attempt: the answer arrives in it.
    options.backoff_base = std::time::Duration::from_millis(1500);
    options.backoff_cap = std::time::Duration::from_millis(1500);
    let (bridge, mut updates) = Bridge::spawn(options).unwrap();
    bridge.send(Command::FollowRequests).unwrap();
    timeout(WAIT, async {
        loop {
            match updates.recv().await {
                Some(Update::State(crate::engine::LinkState::Unavailable(_))) => break,
                Some(_) => {}
                None => panic!("the bridge closed its updates"),
            }
        }
    })
    .await
    .expect("the first attempt fails: nobody listens yet");

    bridge.send(answer(1, "r1")).unwrap();
    let engine = Arc::new(RequestEngine {
        open: Mutex::new(vec![request("r1")]),
        calls: Mutex::new(Vec::new()),
        list_pause: std::time::Duration::ZERO,
    });
    let server = FakeServer::start_with(&pipe, EventBus::new(), Arc::clone(&engine));

    let mut outcome = None;
    let mut listed = false;
    timeout(WAIT, async {
        while outcome.is_none() || !listed {
            match next_relevant(&mut updates).await {
                Update::ActionDone {
                    request,
                    outcome: done,
                } => {
                    assert_eq!(request, RequestId(ANSWER_REQUESTS + 1));
                    outcome = Some(done);
                }
                Update::Requests(_) => listed = true,
                _ => {}
            }
        }
    })
    .await
    .expect("the answer's outcome and the list");
    assert_eq!(outcome, Some(Err(ActionError::Unavailable)));
    assert!(
        !engine
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| call.starts_with("requests.answer")),
        "an answer from before the connection reached the engine: {:?}",
        engine.calls.lock().unwrap()
    );
    stop_in_time(bridge).await;
    server.stop().await;
}

fn read_input(n: u64, id: &str) -> Command {
    Command::Act(ActionRequest {
        request: RequestId(ANSWER_REQUESTS + n),
        session: SessionId("s".to_owned()),
        action: SessionAction::RequestInput(AgentRequestId(id.to_owned())),
    })
}

/// A left-out input is read by `requests.input`: it comes back whole for
/// the request asked, a refusal comes back as the action's outcome, and
/// the connection stays up through both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_left_out_input_is_read_whole_and_a_refusal_keeps_the_link() {
    let pipe = unique_pipe("requests-input");
    let engine = Arc::new(RequestEngine {
        open: Mutex::new(vec![request("big")]),
        calls: Mutex::new(Vec::new()),
        list_pause: std::time::Duration::ZERO,
    });
    let server = FakeServer::start_with(&pipe, EventBus::new(), Arc::clone(&engine));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::FollowRequests).unwrap();
    let Update::Requests(_) = next_relevant(&mut updates).await else {
        panic!("the list first");
    };

    bridge.send(read_input(1, "big")).unwrap();
    bridge.send(read_input(2, "huge")).unwrap();
    bridge.send(read_input(3, "gone")).unwrap();
    let mut seen = Vec::new();
    timeout(WAIT, async {
        while seen.len() < 3 {
            match updates.recv().await.expect("the bridge closed its updates") {
                Update::RequestInput {
                    request,
                    session,
                    input,
                } => {
                    assert_eq!(session, SessionId("s".to_owned()));
                    assert_eq!(input.request_id, AgentRequestId("big".to_owned()));
                    let content = input.input["content"].as_str().map_or(0, str::len);
                    seen.push((request, Ok(content)));
                }
                Update::ActionDone { request, outcome } => {
                    seen.push((request, outcome.map(|()| 0)));
                }
                Update::State(state) => {
                    assert!(
                        matches!(state, crate::engine::LinkState::Connected { .. }),
                        "a refused read must not break the link: {state:?}"
                    );
                }
                _ => {}
            }
        }
    })
    .await
    .expect("every read answered");
    assert_eq!(
        seen,
        [
            (RequestId(ANSWER_REQUESTS + 1), Ok(100_000)),
            (RequestId(ANSWER_REQUESTS + 2), Err(ActionError::TooLarge)),
            (RequestId(ANSWER_REQUESTS + 3), Err(ActionError::NotFound)),
        ]
    );
    assert_eq!(
        engine.calls.lock().unwrap()[1..],
        [
            "requests.input big",
            "requests.input huge",
            "requests.input gone"
        ]
    );
    stop_in_time(bridge).await;
    server.stop().await;
}

/// A read asked for while the bridge reads the list waits for nothing
/// else: no later command or event has to wake the bridge for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_asked_for_during_the_list_read_runs_right_after_it() {
    let pipe = unique_pipe("requests-input-during-list");
    let engine = Arc::new(RequestEngine {
        open: Mutex::new(vec![request("big")]),
        calls: Mutex::new(Vec::new()),
        list_pause: std::time::Duration::from_millis(400),
    });
    let server = FakeServer::start_with(&pipe, EventBus::new(), Arc::clone(&engine));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::FollowRequests).unwrap();
    let Update::Requests(_) = next_relevant(&mut updates).await else {
        panic!("the list first");
    };
    bridge.send(Command::ReadRequests).unwrap();
    // The second list read is under way when the read is asked for.
    wait_until("the second list read", || {
        engine.calls.lock().unwrap().len() == 2
    })
    .await;
    bridge.send(read_input(1, "big")).unwrap();
    let came = timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Update::RequestInput { request, .. } =
                updates.recv().await.expect("the bridge closed its updates")
            {
                return request;
            }
        }
    })
    .await
    .expect("the read ran without waiting for another command or event");
    assert_eq!(came, RequestId(ANSWER_REQUESTS + 1));
    stop_in_time(bridge).await;
    server.stop().await;
}

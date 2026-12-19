//! Reading the queue panel's items: only the open ones from an engine 1.13
//! on (`queue.list` with `open_only`), the whole list filtered on this side
//! from an older one; and an older engine is never asked for a request's
//! whole input.

use std::sync::{Arc, Mutex};

use navak_core::model::{DeliveryMode, QueueItem, QueueItemId, QueueStatus, SessionId};
use navak_ipc::{
    Call, Client, ClientConfig, ClientError, ConnectionContext, EventBus, Handler, QueueList,
    Reply, RpcError, SessionRuntime,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

use super::{FakeServer, WAIT, unique_pipe};
use crate::engine::actions::{self, ActionError, ActionRequest, SessionAction};
use crate::engine::queue::{QueueOp, QueueReply, QueueRequest, perform};

fn item(id: i64, status: QueueStatus) -> QueueItem {
    QueueItem {
        id: QueueItemId(id),
        session_id: SessionId("s".to_owned()),
        position: id,
        text: format!("m{id}"),
        status,
        created_at: id,
        attachments: Vec::new(),
        delivery: DeliveryMode::AfterTurn,
        delivered_at: None,
        taken_at: None,
    }
}

async fn client(pipe: &str) -> Client {
    let mut config = ClientConfig::new("navak-app-test", "0.0.1");
    config.pipe_name = pipe.to_owned();
    timeout(WAIT, Client::connect_with(config))
        .await
        .expect("connected in time")
        .expect("connected")
}

fn read() -> QueueRequest {
    QueueRequest {
        request: crate::engine::RequestId(1),
        session: SessionId("s".to_owned()),
        op: QueueOp::Read,
    }
}

/// A 1.13 engine: answers `queue.list` with `open_only` with the open items
/// only, and records whether each read asked so.
struct OpenOnly {
    asked: Mutex<Vec<Option<bool>>>,
}

impl Handler for OpenOnly {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::QueueList(query) => {
                self.asked
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(query.open_only);
                match query.open_only {
                    Some(true) => Ok(Reply::QueueList(QueueList {
                        items: vec![item(2, QueueStatus::Queued)],
                        truncated: false,
                    })),
                    _ => Ok(Reply::QueueItems(vec![
                        item(1, QueueStatus::Done),
                        item(2, QueueStatus::Queued),
                    ])),
                }
            }
            Call::SessionsRuntime(query) => Ok(Reply::SessionRuntime(SessionRuntime {
                session_id: query.id,
                queue_paused: true,
                waiting_for_slot: false,
                outbox_unguarded: false,
                limit_paused: false,
                limit_hold: None,
            })),
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

#[tokio::test]
async fn the_panel_reads_only_open_items_from_a_1_13_engine() {
    let pipe = unique_pipe("queue-open");
    let handler = Arc::new(OpenOnly {
        asked: Mutex::new(Vec::new()),
    });
    let server = FakeServer::start_with(&pipe, EventBus::new(), Arc::clone(&handler));
    let client = client(&pipe).await;
    let reply = timeout(WAIT, perform(&client, &read()))
        .await
        .expect("answered in time")
        .expect("read");
    drop(client);
    server.stop().await;
    let QueueReply::Snapshot(snapshot) = reply else {
        panic!("a read brings a snapshot");
    };
    assert_eq!(
        snapshot.items.iter().map(|i| i.id).collect::<Vec<_>>(),
        [QueueItemId(2)]
    );
    assert!(snapshot.paused);
    assert_eq!(
        *handler
            .asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        [Some(true)],
        "one read, open items only"
    );
}

/// An engine of protocol 1.12 on `pipe`: answers the handshake, the whole
/// queue (history included) and the runtime; records every request.
async fn engine_1_12(pipe: &str, requests: Arc<Mutex<Vec<Value>>>) -> tokio::task::JoinHandle<()> {
    let server = navak_ipc::server::create_instance(pipe, true).expect("pipe created");
    tokio::spawn(async move {
        if server.connect().await.is_err() {
            return;
        }
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap_or_default();
            requests
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(request.clone());
            let result = match request["method"].as_str().unwrap_or_default() {
                "hello" => json!({
                    "protocol_version": {"major": 1, "minor": 12},
                    "engine_version": "0.1.0",
                    "pid": 1
                }),
                "queue.list" => json!([
                    item(1, QueueStatus::Done),
                    item(2, QueueStatus::Cancelled),
                    item(3, QueueStatus::Queued),
                ]),
                "sessions.runtime" => json!({
                    "session_id": "s",
                    "queue_paused": false,
                    "waiting_for_slot": false
                }),
                _ => Value::Null,
            };
            let mut out = serde_json::to_vec(&json!({"id": request["id"], "result": result}))
                .unwrap_or_default();
            out.push(b'\n');
            if write.write_all(&out).await.is_err() {
                return;
            }
        }
    })
}

fn methods(requests: &Mutex<Vec<Value>>) -> Vec<(String, Value)> {
    requests
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|r| {
            (
                r["method"].as_str().unwrap_or_default().to_owned(),
                r["params"].clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_1_12_engine_is_read_whole_and_never_asked_for_open_items_or_an_input() {
    let pipe = unique_pipe("queue-1-12");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let engine = engine_1_12(&pipe, Arc::clone(&requests)).await;
    let client = client(&pipe).await;

    let reply = timeout(WAIT, perform(&client, &read()))
        .await
        .expect("answered in time")
        .expect("the old way works");
    let QueueReply::Snapshot(snapshot) = reply else {
        panic!("a read brings a snapshot");
    };
    assert_eq!(
        snapshot.items.iter().map(|i| i.id).collect::<Vec<_>>(),
        [QueueItemId(3)],
        "the history is left out on this side"
    );

    let input = ActionRequest {
        request: crate::engine::RequestId(2),
        session: SessionId("s".to_owned()),
        action: SessionAction::RequestInput(navak_core::request::RequestId("r".to_owned())),
    };
    let performed = timeout(WAIT, actions::perform(&client, &input))
        .await
        .expect("answered in time");
    let error = performed
        .result
        .expect_err("an old engine has no requests.input");
    assert!(
        matches!(error, ClientError::UnsupportedVersion { .. }),
        "{error}"
    );
    assert_eq!(
        ActionError::of_performed(&input.action, &error, false),
        ActionError::Rejected
    );
    assert!(ActionError::keeps_link(&input.action, &error));

    drop(client);
    let _ = timeout(WAIT, engine).await;
    let sent = methods(&requests);
    let lists: Vec<&Value> = sent
        .iter()
        .filter(|(method, _)| method == "queue.list")
        .map(|(_, params)| params)
        .collect();
    assert_eq!(lists.len(), 1, "{sent:?}");
    assert!(
        lists[0].get("open_only").is_none_or(Value::is_null),
        "{sent:?}"
    );
    assert!(
        !sent.iter().any(|(method, _)| method == "requests.input"),
        "{sent:?}"
    );
}

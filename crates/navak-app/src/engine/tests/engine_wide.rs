//! The engine-wide events and the lookups of protocol 1.28 through the
//! bridge: a 1.28 engine is asked for its events before the connection shows
//! and they come without any session followed; a 1.27 engine is asked for
//! neither the events nor the session filter, and the window hears so.

use std::sync::{Arc, Mutex, PoisonError};

use navak_core::model::{
    AgentKind, ProjectId, Session, SessionClass, SessionId, SessionOrigin, SessionState,
};
use navak_ipc::{Call, ConnectionContext, Event, EventBus, Handler, Reply, RpcError, SessionPage};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

use super::{FakeServer, WAIT, connected, next_update, options, stop_in_time, unique_pipe};
use crate::engine::{
    Bridge, Command, LinkState, PanelOp, PanelReply, PanelRequest, RequestId, Update,
};

fn session(id: &str, agent: AgentKind, conversation: &str) -> Session {
    Session {
        provider: None,
        failure: None,
        id: SessionId(id.to_owned()),
        agent,
        agent_session_id: Some(conversation.to_owned()),
        project_id: ProjectId(1),
        cwd: r"C:\p".to_owned(),
        title: id.to_owned(),
        state: SessionState::Asleep,
        class: SessionClass::Interactive,
        origin: SessionOrigin::Navak,
        model: None,
        effort: None,
        permission_mode: None,
        transcript_path: None,
        last_error: None,
        created_at: 1,
        last_activity_at: 1,
        queued: 0,
        mcp_profile: None,
        custom_title: None,
        pinned: false,
        archived: false,
        unread_since: None,
        worktree: None,
        handoff_from: None,
    }
}

/// A 1.28 engine whose `sessions.list` honours `agent_session_id`, with a
/// Codex session of the same conversation id first; records each filter.
struct Filtering {
    filters: Mutex<Vec<Option<String>>>,
}

impl Handler for Filtering {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::SessionsList(filter) => {
                self.filters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(filter.agent_session_id.clone());
                let sessions = match filter.agent_session_id.as_deref() {
                    Some("conv-7") => vec![
                        session("codex-one", AgentKind::Codex, "conv-7"),
                        session("claude-one", AgentKind::Claude, "conv-7"),
                    ],
                    Some(_) => Vec::new(),
                    None => (0..100)
                        .map(|n| session(&format!("s{n}"), AgentKind::Claude, "other"))
                        .collect(),
                };
                let total = sessions.len() as u64;
                Ok(Reply::SessionPage(SessionPage {
                    sessions,
                    total,
                    runtime: Vec::new(),
                }))
            }
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

fn find(request: u64, conversation: &str) -> Command {
    Command::Panel(PanelRequest {
        request: RequestId(request),
        op: PanelOp::SearchFindSession {
            agent: AgentKind::Claude,
            agent_session_id: conversation.to_owned(),
        },
    })
}

async fn panel_answer(
    updates: &mut tokio::sync::mpsc::Receiver<Update>,
) -> (RequestId, Result<PanelReply, crate::engine::ActionError>) {
    timeout(WAIT, async {
        loop {
            if let Update::Panel { request, outcome } = next_update(updates).await {
                return (request, outcome);
            }
        }
    })
    .await
    .expect("a panel answer within the limit")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_1_28_engine_sends_its_events_without_a_followed_session() {
    let pipe = unique_pipe("engine-wide");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let server = legacy_engine(&pipe, 28, Arc::clone(&requests)).await;
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    // Neither every session nor any feed: only the engine-wide events.
    bridge.send(Command::FollowEngine).unwrap();

    let mut before_connected = Vec::new();
    timeout(WAIT, async {
        loop {
            match next_update(&mut updates).await {
                Update::State(state) if state == connected() => return,
                Update::State(LinkState::Connecting) => {}
                other => before_connected.push(other),
            }
        }
    })
    .await
    .expect("connected in time");
    assert!(
        matches!(before_connected.as_slice(), [Update::EngineEvents(true)]),
        "the panels hear of the events before they read: {before_connected:?}"
    );

    let changed = Event::RulesChanged {
        ids: vec!["mine".to_owned()],
    };
    assert!(matches!(next_update(&mut updates).await, Update::Event(event) if event == changed));
    let methods: Vec<_> = requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|frame| frame["method"].clone())
        .collect();
    assert_eq!(methods, [json!("hello"), json!("engine.subscribe")]);

    stop_in_time(bridge).await;
    timeout(WAIT, server).await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hit_finds_its_session_by_one_filtered_list_read() {
    let pipe = unique_pipe("find-filter");
    let handler = Arc::new(Filtering {
        filters: Mutex::new(Vec::new()),
    });
    let server = FakeServer::start_with(&pipe, EventBus::new(), Arc::clone(&handler));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();

    bridge.send(find(1, "conv-7")).unwrap();
    let (request, outcome) = panel_answer(&mut updates).await;
    assert_eq!(request, RequestId(1));
    // The Codex session of the same id is not the Claude conversation.
    assert_eq!(
        outcome,
        Ok(PanelReply::SearchSession(Some(SessionId(
            "claude-one".to_owned()
        ))))
    );
    bridge.send(find(2, "conv-unknown")).unwrap();
    assert_eq!(
        panel_answer(&mut updates).await,
        (RequestId(2), Ok(PanelReply::SearchSession(None)))
    );
    assert_eq!(
        *handler
            .filters
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
        [Some("conv-7".to_owned()), Some("conv-unknown".to_owned())],
        "one filtered read per lookup, never a walk through every session"
    );

    stop_in_time(bridge).await;
    server.stop().await;
}

/// A wire peer for the 1.28 engine subscription and the 1.27 fallback.
async fn legacy_engine(
    pipe: &str,
    minor: u32,
    requests: Arc<Mutex<Vec<Value>>>,
) -> tokio::task::JoinHandle<()> {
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
                .unwrap_or_else(PoisonError::into_inner)
                .push(request.clone());
            let result = match request["method"].as_str().unwrap_or_default() {
                "hello" => json!({
                    "protocol_version": {"major": 1, "minor": minor},
                    "engine_version": "7.7.7",
                    "pid": 1
                }),
                "sessions.list" => json!({
                    "sessions": [session("any", AgentKind::Claude, "conv-7")],
                    "total": 1
                }),
                _ => Value::Null,
            };
            let mut out = serde_json::to_vec(&json!({"id": request["id"], "result": result}))
                .unwrap_or_default();
            out.push(b'\n');
            if minor == 28 && request["method"] == "engine.subscribe" {
                let event = Event::RulesChanged {
                    ids: vec!["mine".to_owned()],
                };
                out.extend(serde_json::to_vec(&event).unwrap());
                out.push(b'\n');
            }
            if write.write_all(&out).await.is_err() {
                return;
            }
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_1_27_engine_is_asked_for_neither_its_events_nor_the_session_filter() {
    let pipe = unique_pipe("engine-1-27");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let engine = legacy_engine(&pipe, 27, Arc::clone(&requests)).await;
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::FollowEngine).unwrap();

    let told = timeout(WAIT, async {
        loop {
            if let Update::EngineEvents(on) = next_update(&mut updates).await {
                return on;
            }
        }
    })
    .await
    .expect("the window hears whether the events come");
    assert!(!told, "an older engine sends its events only with a feed");

    // The lookup answers "none" without a read: the old engine would
    // ignore the filter and list every session.
    bridge.send(find(3, "conv-7")).unwrap();
    assert_eq!(
        panel_answer(&mut updates).await,
        (RequestId(3), Ok(PanelReply::SearchSession(None)))
    );
    let methods: Vec<String> = requests
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|r| r["method"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(methods, ["hello"], "{methods:?}");

    stop_in_time(bridge).await;
    engine.abort();
}

//! The switches' operations through the bridge: one that comes while a
//! later step of the connection loop is calling the engine still runs at
//! once, without waiting for some other command or event to wake the loop.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use navak_core::model::{
    AgentKind, ProjectId, Session, SessionClass, SessionId, SessionOrigin, SessionSettings,
    SessionState, SettingApplied, SettingsApplied,
};
use navak_ipc::{
    Call, Configured, ConnectionContext, Event, EventBus, Handler, Reply, RpcError, SummaryPage,
};
use tokio::sync::Notify;
use tokio::time::timeout;

use super::{FakeServer, WAIT, options, stop_in_time, unique_pipe};
use crate::engine::{Bridge, Command, RequestId, SwitchOp, SwitchReply, SwitchRequest, Update};
use crate::switches::Switches;

fn session(id: &SessionId) -> Session {
    Session {
        provider: None,
        failure: None,
        id: id.clone(),
        agent: AgentKind::Claude,
        agent_session_id: None,
        project_id: ProjectId(1),
        cwd: String::new(),
        title: "t".to_owned(),
        state: SessionState::Idle,
        class: SessionClass::Interactive,
        origin: SessionOrigin::Navak,
        model: Some("sonnet".to_owned()),
        effort: None,
        permission_mode: None,
        transcript_path: None,
        last_error: None,
        created_at: 0,
        last_activity_at: 0,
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

/// Captures exactly what the window sends to a 1.32 or 1.33 peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_queries_and_confirmed_moves_should_follow_the_negotiated_provider_protocol() {
    use crate::engine::switches::perform;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

    for minor in [32, 33] {
        let pipe = unique_pipe("provider-switch-wire");
        let listener = navak_ipc::server::create_instance(&pipe, true).unwrap();
        let account = navak_core::provider::ProviderId::parse("p-team").unwrap();
        let id = SessionId("switch-session".to_owned());
        let mut row = session(&id);
        if minor == 33 {
            row.provider = Some(account.clone());
        }
        let peer = tokio::spawn(async move {
            listener.connect().await.unwrap();
            let (read, mut write) = tokio::io::split(listener);
            let mut lines = BufReader::new(read).lines();
            let mut seen = Vec::new();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = match request["method"].as_str().unwrap() {
                    "hello" => {
                        json!({"protocol_version":{"major":1,"minor":minor},"engine_version":"test","pid":1})
                    }
                    "models.list" => {
                        json!({"agent":"claude","source":"cli","models":[],"provider":request["params"]["provider"]})
                    }
                    "providers.list" => json!({"providers":[],"default":"claude"}),
                    "sessions.get" | "sessions.set_provider" => json!(row),
                    _ => Value::Null,
                };
                let mut reply =
                    serde_json::to_vec(&json!({"id":request["id"],"result":result})).unwrap();
                reply.push(b'\n');
                write.write_all(&reply).await.unwrap();
                let done = request["method"]
                    == if minor == 33 {
                        "sessions.set_provider"
                    } else {
                        "models.list"
                    };
                seen.push(request);
                if done {
                    break;
                }
            }
            seen
        });
        let client = navak_ipc::Client::connect_with(options(&pipe).client)
            .await
            .unwrap();
        let mut switches = Switches::new();
        let read = switches
            .set_session(Some(id.clone()), Some(AgentKind::Claude))
            .unwrap();
        let snapshot = perform(&client, &read).await.unwrap();
        switches.on_answer(read.request, Ok(snapshot));
        let ask = switches.open(crate::switches::Switch::Model).unwrap();
        assert!(matches!(
            perform(&client, &ask).await.unwrap(),
            SwitchReply::Models(_)
        ));
        if minor == 33 {
            let change = SwitchRequest {
                request: RequestId(10),
                session: id.clone(),
                op: SwitchOp::Move {
                    provider: account.clone(),
                    model: "chosen".to_owned(),
                },
            };
            assert!(matches!(
                perform(&client, &change).await.unwrap(),
                SwitchReply::Moved(_)
            ));
        }
        let calls = timeout(WAIT, peer).await.unwrap().unwrap();
        let query = calls.iter().find(|r| r["method"] == "models.list").unwrap();
        assert_eq!(
            calls.iter().any(|r| r["method"] == "providers.list"),
            minor == 33
        );
        if minor == 33 {
            assert_eq!(query["params"]["provider"], "p-team");
            assert_eq!(
                calls.last().unwrap()["params"],
                json!({
                    "id":id, "provider":account, "model":"chosen", "confirm":true
                })
            );
        } else {
            assert!(query["params"].get("provider").is_none());
        }
    }
}

/// Lists requests slowly; knows sessions; nothing else.
struct SlowEngine;

impl Handler for SlowEngine {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::RequestsList(_) => {
                tokio::time::sleep(Duration::from_millis(400)).await;
                Ok(Reply::Requests(Vec::new()))
            }
            Call::SessionsGet(reference) => Ok(Reply::Session(Box::new(session(&reference.id)))),
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_that_comes_during_a_later_call_is_answered_without_another_wake() {
    let pipe = unique_pipe("switches-wake");
    let server = FakeServer::start_with(&pipe, EventBus::new(), Arc::new(SlowEngine));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    // The list read is the loop's last step; it is under way when the
    // switches ask.
    bridge.send(Command::FollowRequests).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let id = SessionId("s".to_owned());
    bridge
        .send(Command::Switches(SwitchRequest {
            request: RequestId(1),
            session: id.clone(),
            op: SwitchOp::Read,
        }))
        .unwrap();
    let answer = timeout(WAIT, async {
        loop {
            match updates.recv().await.expect("the bridge closed its updates") {
                Update::Switches { request, outcome } => return (request, outcome),
                _ => continue,
            }
        }
    })
    .await
    .expect("the read was answered");
    assert_eq!(answer.0, RequestId(1));
    let Ok(SwitchReply::Read(snapshot)) = answer.1 else {
        panic!("a snapshot, got {:?}", answer.1);
    };
    assert_eq!(snapshot.session.id, id);
    // Optional parts an engine refuses are left empty.
    assert!(snapshot.agents.is_empty());
    assert_eq!(snapshot.profiles, None);
    stop_in_time(bridge).await;
    server.stop().await;
}

/// Another client moves the session to `bypassPermissions` while the
/// switches' read is between its calls: the engine changes the row and
/// announces it.
struct ModeMovesDuringRead {
    bus: EventBus,
    mode: Mutex<String>,
}

impl ModeMovesDuringRead {
    fn row(&self) -> Session {
        let mut row = session(&SessionId("s".to_owned()));
        row.permission_mode = Some(
            self.mode
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        );
        row
    }

    fn move_mode(&self) {
        *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = "bypassPermissions".to_owned();
        self.bus.publish(&Event::SessionUpdated {
            session: Box::new(self.row()),
            live_settings: None,
        });
    }
}

impl Handler for ModeMovesDuringRead {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::SessionsGet(_) => Ok(Reply::Session(Box::new(self.row()))),
            Call::AgentsList | Call::McpProfiles => {
                let first = self
                    .mode
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_str()
                    == "plan";
                if first {
                    self.move_mode();
                    // Lets the update reach the wire before the answer does.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(RpcError::bad_request(call.method().to_owned()))
            }
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mode_change_during_a_read_is_not_rolled_back_by_the_read() {
    let pipe = unique_pipe("switch-read-newer");
    let bus = EventBus::new();
    let handler = Arc::new(ModeMovesDuringRead {
        bus: bus.clone(),
        mode: Mutex::new("plan".to_owned()),
    });
    let server = FakeServer::start_with(&pipe, bus, handler);
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::SubscribeAll).unwrap();
    server
        .publish_until_received(&super::notice("subscribed"), &mut updates)
        .await;
    // The window side: the switches model of the session.
    let mut switches = Switches::new();
    let read = switches
        .set_session(Some(SessionId("s".to_owned())), Some(AgentKind::Claude))
        .expect("a read");
    bridge.send(Command::Switches(read)).unwrap();
    timeout(WAIT, async {
        loop {
            match updates.recv().await.expect("the bridge closed its updates") {
                Update::Event(Event::SessionUpdated {
                    session,
                    live_settings,
                }) => switches.on_session_updated(&session, live_settings.as_ref()),
                Update::Switches { request, outcome } => {
                    switches.on_answer(request, outcome);
                    return;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the read was answered");
    assert_eq!(
        switches.mode(),
        "bypassPermissions",
        "the read rolled back a newer mode change to the stricter mode"
    );
    stop_in_time(bridge).await;
    server.stop().await;
}

/// Accepts a settings change while announcing a list reset; the list read
/// that follows never answers, and the test then takes the engine away.
struct ResetDuringChange {
    bus: EventBus,
    asked: Arc<Notify>,
    changed: AtomicBool,
}

impl Handler for ResetDuringChange {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::SessionsConfigure(change) => {
                self.changed.store(true, Ordering::SeqCst);
                self.bus.publish(&Event::SummaryReset { revision: 99 });
                // Lets the reset reach the wire before the answer does.
                tokio::time::sleep(Duration::from_millis(100)).await;
                let mut row = session(&change.id);
                row.permission_mode = Some("plan".to_owned());
                Ok(Reply::Configured(Configured {
                    session: Box::new(row),
                    applied: SettingsApplied {
                        permission_mode: Some(SettingApplied::Now),
                        ..SettingsApplied::default()
                    },
                }))
            }
            // The first read, when the list is followed, is answered.
            Call::SessionsSummaries(_) if !self.changed.load(Ordering::SeqCst) => {
                Ok(Reply::SummaryPage(SummaryPage {
                    summaries: Vec::new(),
                    next_cursor: None,
                    total: 0,
                    revision: 1,
                }))
            }
            Call::SessionsSummaries(_) => {
                self.asked.notify_one();
                tokio::time::sleep(Duration::from_secs(60)).await;
                Err(RpcError::bad_request("late".to_owned()))
            }
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accepted_change_is_reported_even_when_the_list_read_after_it_fails() {
    let pipe = unique_pipe("switch-change-reset");
    let bus = EventBus::new();
    let asked = Arc::new(Notify::new());
    let handler = Arc::new(ResetDuringChange {
        bus: bus.clone(),
        asked: Arc::clone(&asked),
        changed: AtomicBool::new(false),
    });
    let server = FakeServer::start_with(&pipe, bus, handler);
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::SubscribeAll).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    server
        .publish_until_received(&super::notice("subscribed"), &mut updates)
        .await;
    bridge
        .send(Command::Switches(SwitchRequest {
            request: RequestId(5),
            session: SessionId("s".to_owned()),
            op: SwitchOp::Configure(SessionSettings {
                permission_mode: Some("plan".to_owned()),
                ..SessionSettings::default()
            }),
        }))
        .unwrap();
    timeout(WAIT, asked.notified())
        .await
        .expect("the list was read after the reset");
    // The connection breaks while the list is read.
    server.stop().await;
    let answer = timeout(WAIT, async {
        loop {
            match updates.recv().await.expect("the bridge closed its updates") {
                Update::Switches { request, outcome } => return (request, outcome),
                _ => continue,
            }
        }
    })
    .await
    .expect("the accepted change was never reported: the window keeps it pending");
    assert_eq!(answer.0, RequestId(5));
    assert!(
        matches!(answer.1, Ok(SwitchReply::Configured(_))),
        "{:?}",
        answer.1
    );
    stop_in_time(bridge).await;
}

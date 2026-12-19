//! A settings change and a message for one session that wait together go
//! out in the order the window asked for them: a stricter permission mode
//! chosen before a message must reach the engine before that message.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use navak_core::model::{DeliveryMode, SessionId, SessionSettings};
use navak_ipc::{Call, ConnectionContext, EventBus, Handler, Reply, RpcError};
use tokio::time::timeout;

use super::{FakeServer, WAIT, options, stop_in_time, unique_pipe};
use crate::engine::{
    ActionRequest, Bridge, Command, Message, RequestId, SessionAction, SwitchOp, SwitchRequest,
    Update,
};

/// Holds the request list long enough for commands to pile up behind it,
/// and records the methods of everything else in the order they arrive.
struct Recording {
    calls: Arc<Mutex<Vec<&'static str>>>,
}

impl Handler for Recording {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        if let Call::RequestsList(_) = call {
            tokio::time::sleep(Duration::from_millis(400)).await;
            return Ok(Reply::Requests(Vec::new()));
        }
        let method = call.method();
        self.calls.lock().unwrap().push(method);
        Err(RpcError::bad_request(method.to_owned()))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settings_change_asked_for_before_a_message_reaches_the_engine_first() {
    let pipe = unique_pipe("switch-send-order");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let handler = Recording {
        calls: Arc::clone(&calls),
    };
    let server = FakeServer::start_with(&pipe, EventBus::new(), Arc::new(handler));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    // The bridge is busy with the request list while both commands arrive.
    bridge.send(Command::FollowRequests).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let id = SessionId("s".to_owned());
    let settings = SessionSettings {
        permission_mode: Some("default".to_owned()),
        ..SessionSettings::default()
    };
    bridge
        .send(Command::Switches(SwitchRequest {
            request: RequestId(1),
            session: id.clone(),
            op: SwitchOp::Configure(settings),
        }))
        .unwrap();
    bridge
        .send(Command::Act(ActionRequest {
            request: RequestId(2),
            session: id,
            action: SessionAction::Send(Message {
                text: "x".to_owned(),
                delivery: DeliveryMode::AfterTurn,
                attachments: Vec::new(),
                picks: Vec::new(),
                client_id: None,
                repeat: false,
            }),
        }))
        .unwrap();
    let mut answered = 0;
    timeout(WAIT, async {
        while answered < 2 {
            match updates.recv().await.expect("the bridge closed its updates") {
                Update::Switches { .. } | Update::ActionDone { .. } => answered += 1,
                _ => {}
            }
        }
    })
    .await
    .expect("both were answered");
    assert_eq!(
        *calls.lock().unwrap(),
        ["sessions.configure", "sessions.send"],
        "the message overtook the settings change asked for before it"
    );
    stop_in_time(bridge).await;
    server.stop().await;
}

/// Answers a read of the session with a newer row than an update it
/// published just before: on the wire the update comes first.
struct UpdateThenRow {
    bus: EventBus,
}

fn row(mode: &str) -> navak_core::model::Session {
    use navak_core::model::{
        AgentKind, ProjectId, Session, SessionClass, SessionOrigin, SessionState,
    };
    Session {
        provider: None,
        failure: None,
        id: SessionId("s".to_owned()),
        agent: AgentKind::Claude,
        agent_session_id: None,
        project_id: ProjectId(1),
        cwd: String::new(),
        title: "t".to_owned(),
        state: SessionState::Idle,
        class: SessionClass::Interactive,
        origin: SessionOrigin::Navak,
        model: None,
        effort: None,
        permission_mode: Some(mode.to_owned()),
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

impl Handler for UpdateThenRow {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::SessionsGet(_) => {
                self.bus.publish(&navak_ipc::Event::SessionUpdated {
                    session: Box::new(row("auto")),
                    live_settings: None,
                });
                // Lets the update reach the wire before the answer does.
                tokio::time::sleep(Duration::from_millis(100)).await;
                Ok(Reply::Session(Box::new(row("plan"))))
            }
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_older_than_a_read_reaches_the_window_before_the_read() {
    let pipe = unique_pipe("switch-read-order");
    let bus = EventBus::new();
    let handler = UpdateThenRow { bus: bus.clone() };
    let server = FakeServer::start_with(&pipe, bus, Arc::new(handler));
    let (bridge, mut updates) = Bridge::spawn(options(&pipe)).unwrap();
    bridge.send(Command::SubscribeAll).unwrap();
    server
        .publish_until_received(&super::notice("subscribed"), &mut updates)
        .await;
    bridge
        .send(Command::Switches(SwitchRequest {
            request: RequestId(7),
            session: SessionId("s".to_owned()),
            op: SwitchOp::Read,
        }))
        .unwrap();
    let mut seen = Vec::new();
    timeout(WAIT, async {
        loop {
            match updates.recv().await.expect("the bridge closed its updates") {
                Update::Event(navak_ipc::Event::SessionUpdated { .. }) => seen.push("update"),
                Update::Switches { .. } => seen.push("read"),
                _ => {}
            }
            if seen.len() == 2 {
                return;
            }
        }
    })
    .await
    .expect("both the update and the read arrived");
    assert_eq!(
        seen,
        ["update", "read"],
        "an older update came after the newer row and can roll it back"
    );
    stop_in_time(bridge).await;
    server.stop().await;
}

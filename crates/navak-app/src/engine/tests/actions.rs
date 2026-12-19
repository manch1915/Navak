//! Actions on sessions through the bridge, against a fake engine that keeps
//! a small list: each action goes out by its own method and is answered
//! once; a refusal comes back classified and leaves the list as it was; an
//! action with no engine to take it is refused at once.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use navak_core::model::{
    AgentKind, Project, ProjectId, Session, SessionClass, SessionId, SessionOrigin, SessionState,
    SessionSummary,
};
use navak_ipc::{
    Call, ConnectionContext, ErrorCode, Event, EventBus, Handler, Reply, RpcError, SummaryPage,
    SummaryView,
};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::{FakeServer, WAIT, options, stop_in_time, unique_pipe};
use crate::engine::{
    ActionError, ActionRequest, Bridge, Command, RequestId, SessionAction, Update,
};
use crate::sessions::{SessionList, View};

/// The session the fake engine refuses to archive: it "runs a turn".
const BUSY: &str = "busy";

/// The session whose messages the fake engine takes only without an id,
/// as an engine before protocol 1.12.
const OLD: &str = "old";

fn summary(id: &str) -> SessionSummary {
    SessionSummary {
        provider: None,
        id: SessionId(id.to_owned()),
        agent: AgentKind::Claude,
        project_id: ProjectId(1),
        title: format!("title {id}"),
        state: SessionState::Asleep,
        attention: None,
        pinned: false,
        archived: false,
        created_at: 1,
        last_activity_at: 1,
        preview: None,
    }
}

fn session_of(summary: &SessionSummary) -> Session {
    Session {
        provider: None,
        failure: None,
        id: summary.id.clone(),
        agent: summary.agent,
        agent_session_id: None,
        project_id: summary.project_id,
        cwd: r"C:\p".to_owned(),
        title: summary.title.clone(),
        state: summary.state,
        class: SessionClass::Interactive,
        origin: SessionOrigin::Navak,
        model: None,
        effort: None,
        permission_mode: None,
        transcript_path: None,
        last_error: None,
        created_at: summary.created_at,
        last_activity_at: summary.last_activity_at,
        queued: 0,
        mcp_profile: None,
        custom_title: None,
        pinned: summary.pinned,
        archived: summary.archived,
        unread_since: None,
        worktree: None,
        handoff_from: None,
    }
}

struct Data {
    summaries: Vec<SessionSummary>,
    revision: u64,
}

/// Keeps two sessions, answers the list and the four actions, and records
/// every action call as `method id value`.
struct ActionEngine {
    data: Mutex<Data>,
    bus: EventBus,
    calls: Mutex<Vec<String>>,
}

impl ActionEngine {
    fn change(
        &self,
        id: &SessionId,
        call: String,
        edit: impl FnOnce(&mut SessionSummary),
    ) -> Result<Reply, RpcError> {
        self.calls.lock().unwrap().push(call);
        let mut data = self.data.lock().unwrap();
        data.revision += 1;
        let revision = data.revision;
        let summary = data
            .summaries
            .iter_mut()
            .find(|summary| &summary.id == id)
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, "no such session"))?;
        edit(summary);
        let session = session_of(summary);
        self.bus.publish(&Event::SummaryChanged {
            revision,
            summary: Box::new(summary.clone()),
        });
        Ok(Reply::Session(Box::new(session)))
    }
}

impl Handler for ActionEngine {
    async fn handle(&self, call: Call, _ctx: ConnectionContext) -> Result<Reply, RpcError> {
        match call {
            Call::ProjectsList => Ok(Reply::Projects(vec![Project {
                id: ProjectId(1),
                path: r"C:\p".to_owned(),
                name: "p".to_owned(),
                hidden: None,
            }])),
            Call::SessionsSummaries(query) => {
                let data = self.data.lock().unwrap();
                let summaries: Vec<SessionSummary> = data
                    .summaries
                    .iter()
                    .filter(|s| match query.view {
                        SummaryView::Active => !s.archived,
                        SummaryView::Archived => s.archived,
                        SummaryView::All => true,
                    })
                    .take(query.limit as usize)
                    .cloned()
                    .collect();
                Ok(Reply::SummaryPage(SummaryPage {
                    total: summaries.len() as u64,
                    summaries,
                    next_cursor: None,
                    revision: data.revision,
                }))
            }
            Call::SessionsPin(pin) => self.change(
                &pin.id,
                format!("sessions.pin {} {}", pin.id.0, pin.pinned),
                |s| s.pinned = pin.pinned,
            ),
            Call::SessionsArchive(archive) if archive.id.0 == BUSY => {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("sessions.archive {} {}", BUSY, archive.archived));
                Err(RpcError::new(
                    ErrorCode::Conflict,
                    "session busy is running a turn",
                ))
            }
            Call::SessionsArchive(archive) => self.change(
                &archive.id,
                format!("sessions.archive {} {}", archive.id.0, archive.archived),
                |s| s.archived = archive.archived,
            ),
            Call::SessionsRename(rename) => {
                let title = rename.title.clone();
                self.change(
                    &rename.id,
                    format!("sessions.rename {} {:?}", rename.id.0, rename.title),
                    move |s| s.title = title.unwrap_or_else(|| "automatic".to_owned()),
                )
            }
            Call::SessionsMarkRead(read) => {
                self.change(&read.id, format!("sessions.mark_read {}", read.id.0), |s| {
                    s.attention = None
                })
            }
            Call::AttachmentsPut(put) => {
                self.calls.lock().unwrap().push(format!(
                    "attachments.put offset={} last={} upload={:?} name={:?} piece={}",
                    put.offset,
                    put.last,
                    put.upload,
                    put.name,
                    put.data.as_ref().map_or(0, String::len),
                ));
                Ok(Reply::Attachment(navak_core::model::Attachment {
                    id: "up-1".to_owned(),
                    name: "x".to_owned(),
                    kind: navak_core::model::AttachmentKind::File,
                    media_type: "text/plain".to_owned(),
                    bytes: 0,
                    width: None,
                    height: None,
                    pending: !put.last,
                }))
            }
            Call::CommandsList(query) => {
                self.calls.lock().unwrap().push(format!(
                    "commands.list {:?}",
                    query.session_id.map(|id| id.0)
                ));
                Ok(Reply::Commands(navak_ipc::CommandList {
                    origin: navak_core::model::CommandsOrigin::Scanned,
                    commands: vec![navak_core::model::CommandEntry {
                        name: "deep-research".to_owned(),
                        kind: navak_core::model::CommandKind::Skill,
                        description: Some("Research".to_owned()),
                        argument_hint: None,
                        source: navak_core::model::CommandSource::User,
                        terminal_only: false,
                    }],
                    capabilities: navak_core::model::AgentCapabilities::default(),
                }))
            }
            Call::SessionsSend(send) => {
                let repeat = send.client_message_id.as_ref().is_some_and(|id| {
                    self.calls
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|call| call.ends_with(&format!(" id={id}")))
                });
                self.calls.lock().unwrap().push(format!(
                    "sessions.send {} {:?} steer={} delivery={:?}{}",
                    send.id.0,
                    send.text,
                    send.steer,
                    send.delivery,
                    send.client_message_id
                        .as_ref()
                        .map(|id| format!(" id={id}"))
                        .unwrap_or_default()
                ));
                if send.id.0 == BUSY {
                    return Err(RpcError::new(ErrorCode::Conflict, "attachment not ready"));
                }
                if send.id.0 == OLD && send.client_message_id.is_some() {
                    return Err(RpcError::new(
                        ErrorCode::UnsupportedVersion,
                        "no client_message_id before protocol 1.12",
                    ));
                }
                let item = navak_core::model::QueueItem {
                    id: navak_core::model::QueueItemId(1),
                    session_id: send.id,
                    position: 0,
                    text: send.text,
                    status: navak_core::model::QueueStatus::Queued,
                    created_at: 1,
                    attachments: Vec::new(),
                    delivery: send.delivery.unwrap_or_default(),
                    delivered_at: None,
                    taken_at: None,
                };
                if send.client_message_id.is_some() {
                    return Ok(Reply::Sent(navak_ipc::SentItem {
                        item,
                        already_accepted: repeat,
                    }));
                }
                Ok(Reply::QueueItem(item))
            }
            other => Err(RpcError::bad_request(other.method().to_owned())),
        }
    }
}

/// The window side: the list model and the answers.
struct Window {
    list: SessionList,
    answers: Vec<(RequestId, Result<(), ActionError>)>,
    reloads: usize,
    /// Entries of each command list that came.
    commands: Vec<usize>,
}

impl Window {
    fn apply(&mut self, update: Update) {
        match update {
            Update::SummariesReload => {
                self.reloads += 1;
                self.list.begin_reload();
            }
            Update::SummaryPage(page) => {
                if self.list.apply_page(page) {
                    self.list.update();
                }
            }
            Update::Event(event) => {
                self.list.apply_event(event);
                self.list.update();
            }
            Update::ActionDone { request, outcome } => self.answers.push((request, outcome)),
            Update::Attachment { request, .. } => self.answers.push((request, Ok(()))),
            Update::Commands { request, list, .. } => {
                self.answers.push((request, Ok(())));
                self.commands.push(list.commands.len());
            }
            Update::BrowserStatus(_)
            | Update::Feed { .. }
            | Update::EngineEvents(_)
            | Update::Queue { .. }
            | Update::Requests(_)
            | Update::RequestInput { .. }
            | Update::Switches { .. }
            | Update::Panel { .. } => {}
            Update::DictationReady(_) | Update::State(_) | Update::Gap | Update::Projects(_) => {}
        }
    }

    async fn until(
        &mut self,
        updates: &mut mpsc::Receiver<Update>,
        what: &str,
        mut done: impl FnMut(&Self) -> bool,
    ) {
        timeout(WAIT, async {
            while !done(self) {
                let update = updates.recv().await.expect("the bridge closed its updates");
                self.apply(update);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    fn row(&self, id: &str) -> &SessionSummary {
        self.list
            .summary_by_id(&SessionId(id.to_owned()))
            .expect("a session of the list")
    }
}

fn act(request: u64, id: &str, action: SessionAction) -> Command {
    Command::Act(ActionRequest {
        request: RequestId(request),
        session: SessionId(id.to_owned()),
        action,
    })
}

async fn engine_with_list(test: &str) -> (FakeServer, std::sync::Arc<ActionEngine>) {
    let pipe = unique_pipe(test);
    let bus = EventBus::new();
    let engine = std::sync::Arc::new(ActionEngine {
        data: Mutex::new(Data {
            summaries: vec![summary("calm"), summary(BUSY)],
            revision: 10,
        }),
        bus: bus.clone(),
        calls: Mutex::new(Vec::new()),
    });
    let server = FakeServer::start_with(&pipe, bus, std::sync::Arc::clone(&engine));
    (server, engine)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_action_goes_out_by_its_method_and_the_row_follows_by_event() {
    let (server, engine) = engine_with_list("actions-methods").await;
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    let mut window = Window {
        list: SessionList::default(),
        answers: Vec::new(),
        reloads: 0,
        commands: Vec::new(),
    };
    window
        .until(&mut updates, "the list", |w| !w.list.is_loading())
        .await;

    bridge
        .send(act(1, "calm", SessionAction::Pin(true)))
        .unwrap();
    bridge
        .send(act(
            2,
            "calm",
            SessionAction::Rename(Some("Новое имя".to_owned())),
        ))
        .unwrap();
    bridge
        .send(act(3, "calm", SessionAction::MarkRead))
        .unwrap();
    bridge
        .send(act(4, "calm", SessionAction::Archive(true)))
        .unwrap();
    window
        .until(&mut updates, "four answers and the archived row", |w| {
            w.answers.len() == 4 && w.row("calm").archived
        })
        .await;

    assert_eq!(
        window.answers,
        (1..=4).map(|n| (RequestId(n), Ok(()))).collect::<Vec<_>>(),
        "each action is answered once, in order"
    );
    assert_eq!(
        *engine.calls.lock().unwrap(),
        [
            "sessions.pin calm true",
            "sessions.rename calm Some(\"Новое имя\")",
            "sessions.mark_read calm",
            "sessions.archive calm true",
        ]
    );
    let calm = window.row("calm");
    assert!(calm.pinned);
    assert_eq!(calm.title, "Новое имя");
    // The read covered the archive too: the row is in the archive view.
    window.list.set_view(View::Archived);
    window.list.update();
    assert_eq!(window.list.len(), 1);
    assert_eq!(window.reloads, 1, "no read beyond the first");

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflict_comes_back_as_busy_and_changes_nothing() {
    let (server, engine) = engine_with_list("actions-conflict").await;
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    let mut window = Window {
        list: SessionList::default(),
        answers: Vec::new(),
        reloads: 0,
        commands: Vec::new(),
    };
    window
        .until(&mut updates, "the list", |w| !w.list.is_loading())
        .await;
    let before: Vec<SessionSummary> = window.list.summaries().map(|(_, s)| s.clone()).collect();

    bridge
        .send(act(7, BUSY, SessionAction::Archive(true)))
        .unwrap();
    // A later action on the same connection still goes through: a refusal
    // does not cost the connection.
    bridge
        .send(act(8, "calm", SessionAction::Pin(true)))
        .unwrap();
    window
        .until(&mut updates, "both answers", |w| {
            w.answers.len() == 2 && w.row("calm").pinned
        })
        .await;

    assert_eq!(
        window.answers,
        [
            (RequestId(7), Err(ActionError::Busy)),
            (RequestId(8), Ok(()))
        ]
    );
    assert_eq!(
        window.row(BUSY),
        before.iter().find(|s| s.id.0 == BUSY).unwrap(),
        "the refused row is unchanged"
    );
    assert!(window.list.is_shown(&SessionId(BUSY.to_owned())));
    assert_eq!(engine.calls.lock().unwrap().len(), 2);
    assert_eq!(
        window.reloads, 1,
        "a refusal does not make the list read again"
    );

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_action_with_no_engine_is_refused_at_once() {
    let pipe = unique_pipe("actions-missing");
    let mut options = options(&pipe);
    // A long pause: the refusal must not wait for it.
    options.backoff_base = Duration::from_secs(30);
    options.backoff_cap = Duration::from_secs(30);
    let (bridge, mut updates) = Bridge::spawn(options).unwrap();
    // Let the first attempt fail, so the bridge sits in its pause.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let asked = Instant::now();
    bridge
        .send(act(1, "calm", SessionAction::Pin(true)))
        .unwrap();
    let answer = timeout(WAIT, async {
        loop {
            if let Some(Update::ActionDone { request, outcome }) = updates.recv().await {
                return (request, outcome);
            }
        }
    })
    .await
    .expect("no answer");
    assert_eq!(answer, (RequestId(1), Err(ActionError::Unavailable)));
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "refused after {:?}",
        asked.elapsed()
    );

    stop_in_time(bridge).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_goes_out_by_sessions_send_with_its_delivery() {
    use crate::engine::{MESSAGE_REQUESTS, Message};
    use navak_core::model::DeliveryMode;

    let (server, engine) = engine_with_list("actions-send").await;
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    let mut window = Window {
        list: SessionList::default(),
        answers: Vec::new(),
        reloads: 0,
        commands: Vec::new(),
    };
    window
        .until(&mut updates, "the list", |w| !w.list.is_loading())
        .await;
    let message = |text: &str, delivery| {
        SessionAction::Send(Message {
            text: text.to_owned(),
            delivery,
            attachments: Vec::new(),
            picks: Vec::new(),
            client_id: None,
            repeat: false,
        })
    };
    bridge
        .send(act(
            MESSAGE_REQUESTS + 1,
            "calm",
            message("Проверь тесты 👋", DeliveryMode::Steer),
        ))
        .unwrap();
    bridge
        .send(act(
            MESSAGE_REQUESTS + 2,
            BUSY,
            message("потом", DeliveryMode::AfterTurn),
        ))
        .unwrap();
    window
        .until(&mut updates, "two answers", |w| w.answers.len() == 2)
        .await;
    assert_eq!(
        window.answers,
        [
            (RequestId(MESSAGE_REQUESTS + 1), Ok(())),
            (RequestId(MESSAGE_REQUESTS + 2), Err(ActionError::Busy)),
        ]
    );
    assert_eq!(
        *engine.calls.lock().unwrap(),
        [
            "sessions.send calm \"Проверь тесты 👋\" steer=true delivery=Some(Steer)",
            "sessions.send busy \"потом\" steer=false delivery=Some(AfterTurn)",
        ]
    );

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_too_large_for_a_frame_keeps_the_connection() {
    use crate::engine::{MESSAGE_REQUESTS, Message};
    use navak_core::model::DeliveryMode;

    let (server, engine) = engine_with_list("actions-oversize").await;
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    let mut window = Window {
        list: SessionList::default(),
        answers: Vec::new(),
        reloads: 0,
        commands: Vec::new(),
    };
    window
        .until(&mut updates, "the list", |w| !w.list.is_loading())
        .await;
    // Quotes double in JSON: under the frame as text, over it encoded.
    let text = "\"".repeat(5 * 1024 * 1024);
    bridge
        .send(act(
            MESSAGE_REQUESTS + 1,
            "calm",
            SessionAction::Send(Message {
                text,
                delivery: DeliveryMode::AfterTurn,
                attachments: Vec::new(),
                picks: Vec::new(),
                client_id: None,
                repeat: false,
            }),
        ))
        .unwrap();
    bridge
        .send(act(2, "calm", SessionAction::Pin(true)))
        .unwrap();
    window
        .until(&mut updates, "both answers", |w| w.answers.len() == 2)
        .await;
    assert!(
        window.answers[0].1.is_err(),
        "the oversized message did not go"
    );
    assert_eq!(
        window.answers[1],
        (RequestId(2), Ok(())),
        "the action after an oversized message failed: the connection was dropped"
    );
    assert_eq!(
        window.reloads, 1,
        "a message too large to encode dropped a healthy connection"
    );
    assert!(
        engine
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| !call.starts_with("sessions.send")),
        "nothing oversized reached the engine"
    );

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_with_its_id_goes_once_and_its_repeat_counts_as_taken() {
    use crate::engine::{MESSAGE_REQUESTS, Message};
    use navak_core::model::DeliveryMode;

    let (server, engine) = engine_with_list("actions-send-once").await;
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    let mut window = Window {
        list: SessionList::default(),
        answers: Vec::new(),
        reloads: 0,
        commands: Vec::new(),
    };
    window
        .until(&mut updates, "the list", |w| !w.list.is_loading())
        .await;
    let message = SessionAction::Send(Message {
        text: "один раз".to_owned(),
        delivery: DeliveryMode::AfterTurn,
        attachments: Vec::new(),
        picks: Vec::new(),
        client_id: Some("4f6a0c1e-0000-4000-8000-000000000001".to_owned()),
        repeat: false,
    });
    for n in 1..=2 {
        bridge
            .send(act(MESSAGE_REQUESTS + n, "calm", message.clone()))
            .unwrap();
    }
    bridge
        .send(act(
            MESSAGE_REQUESTS + 3,
            "calm",
            SessionAction::ListCommands,
        ))
        .unwrap();
    window
        .until(&mut updates, "three answers", |w| w.answers.len() == 3)
        .await;
    assert_eq!(
        window.answers,
        [
            (RequestId(MESSAGE_REQUESTS + 1), Ok(())),
            (RequestId(MESSAGE_REQUESTS + 2), Ok(())),
            (RequestId(MESSAGE_REQUESTS + 3), Ok(())),
        ],
        "a repeat the engine recognised is a success, not a refusal"
    );
    assert_eq!(window.commands, [1], "the list came as its own update");
    let calls = engine.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        [
            "sessions.send calm \"один раз\" steer=false delivery=Some(AfterTurn) id=4f6a0c1e-0000-4000-8000-000000000001",
            "sessions.send calm \"один раз\" steer=false delivery=Some(AfterTurn) id=4f6a0c1e-0000-4000-8000-000000000001",
            "commands.list Some(\"calm\")",
        ]
    );

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_never_goes_without_its_id_to_an_engine_that_cannot_recognise_it() {
    use crate::engine::{MESSAGE_REQUESTS, Message};
    use navak_core::model::DeliveryMode;

    let (server, engine) = engine_with_list("actions-send-old").await;
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    let mut window = Window {
        list: SessionList::default(),
        answers: Vec::new(),
        reloads: 0,
        commands: Vec::new(),
    };
    window
        .until(&mut updates, "the list", |w| !w.list.is_loading())
        .await;
    let message = |repeat| {
        SessionAction::Send(Message {
            text: "может, уже в очереди".to_owned(),
            delivery: DeliveryMode::AfterTurn,
            attachments: Vec::new(),
            picks: Vec::new(),
            client_id: Some("4f6a0c1e-0000-4000-8000-000000000002".to_owned()),
            repeat,
        })
    };
    bridge
        .send(act(MESSAGE_REQUESTS + 1, OLD, message(false)))
        .unwrap();
    bridge
        .send(act(MESSAGE_REQUESTS + 2, OLD, message(true)))
        .unwrap();
    window
        .until(&mut updates, "two answers", |w| w.answers.len() == 2)
        .await;
    assert_eq!(
        window.answers,
        [
            (RequestId(MESSAGE_REQUESTS + 1), Ok(())),
            (RequestId(MESSAGE_REQUESTS + 2), Err(ActionError::Unknown)),
        ],
        "a fresh message falls back; a repeat stays an unknown outcome"
    );
    let legacy = engine
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| call.starts_with("sessions.send old") && !call.contains(" id="))
        .count();
    assert_eq!(
        legacy, 1,
        "a repeat went without its id: the engine may queue the message twice"
    );

    stop_in_time(bridge).await;
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bytes_go_up_in_pieces_and_the_stored_attachment_comes_back() {
    use crate::engine::{MESSAGE_REQUESTS, Upload, UploadSource};

    let (server, engine) = engine_with_list("actions-upload").await;
    let (bridge, mut updates) = Bridge::spawn(options(&server.pipe)).unwrap();
    bridge.send(Command::FollowSummaries).unwrap();
    let mut window = Window {
        list: SessionList::default(),
        answers: Vec::new(),
        reloads: 0,
        commands: Vec::new(),
    };
    window
        .until(&mut updates, "the list", |w| !w.list.is_loading())
        .await;
    let piece = navak_ipc::MAX_ATTACHMENT_PIECE_BYTES;
    let bytes: std::sync::Arc<[u8]> = vec![7u8; piece * 2 + 10].into();
    bridge
        .send(act(
            MESSAGE_REQUESTS + 1,
            "calm",
            SessionAction::Upload(Upload {
                name: "pasted-1.txt".to_owned(),
                source: UploadSource::Bytes(bytes),
            }),
        ))
        .unwrap();
    window
        .until(&mut updates, "the upload", |w| w.answers.len() == 1)
        .await;
    assert_eq!(window.answers, [(RequestId(MESSAGE_REQUESTS + 1), Ok(()))]);
    let calls = engine.calls.lock().unwrap().clone();
    let encoded = |n: usize| n.div_ceil(3) * 4;
    assert_eq!(
        calls,
        [
            format!(
                "attachments.put offset=0 last=false upload=None name=Some(\"pasted-1.txt\") piece={}",
                encoded(piece)
            ),
            format!(
                "attachments.put offset={piece} last=false upload=Some(\"up-1\") name=None piece={}",
                encoded(piece)
            ),
            format!(
                "attachments.put offset={} last=true upload=Some(\"up-1\") name=None piece={}",
                piece * 2,
                encoded(10)
            ),
        ]
    );

    stop_in_time(bridge).await;
    server.stop().await;
}

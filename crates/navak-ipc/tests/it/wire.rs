//! The wire format is a contract between separately updated programs.
//! These golden tests fail when a field or method is renamed.

// Shared helpers live outside `#[test]` functions, where clippy's test exemption does not
// reach; panicking there is still the right way to fail a test.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use navak_core::event::AgentEvent;
use navak_core::mcp::{
    CallKind, CallOutcome, CallRecord, Policy, QueuedCall, ServerName, ServerState, ServerStatus,
};
use navak_core::model::{
    AgentKind, Attention, AttentionReason, ProjectId, SessionId, SessionState, SessionSummary,
    SummaryOrder,
};
use navak_core::request::{
    PendingRequest, QuestionAnswer, RequestAnswer, RequestClosed, RequestDecision, RequestId,
    RequestKind,
};
use navak_ipc::{
    AgentCliStatus, Call, EngineStatus, ErrorCode, Event, Hello, ListSessions, McpCalls, McpImport,
    McpImportSummary, McpRelease, McpSecretList, McpSecretName, McpSecretSet, McpServerRef,
    McpStatus, NoticeLevel, Outcome, PROTOCOL_VERSION, Reply, Request, Response, RpcError,
    SecretValue, SendMessage, ServerMessage, SessionCounts, SessionPage, SessionRef,
    SessionRuntime, Subscription, Welcome,
};
use navak_ipc::{
    ArchiveSession, DEFAULT_SUMMARY_LIMIT, ListSummaries, PinSession, RenameSession, SummaryPage,
    SummaryView,
};
use serde_json::{Value, json};

fn to_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

fn sid(id: &str) -> SessionId {
    SessionId(id.to_owned())
}

fn name(text: &str) -> ServerName {
    ServerName::new(text).unwrap()
}

#[test]
fn a_document_preview_carries_an_immutable_version_and_a_page_number() {
    use navak_ipc::{ArtifactLibraryRequest, ArtifactPageTheme};
    let page = json!({"action":"render_page","id":"note","version":3,"index":1});
    for (theme, name) in [
        (None, None),
        (Some(ArtifactPageTheme::Light), Some("light")),
        (Some(ArtifactPageTheme::Dark), Some("dark")),
    ] {
        let request = ArtifactLibraryRequest::RenderPage {
            id: "note".into(),
            version: 3,
            index: 1,
            theme,
        };
        let mut expected = page.clone();
        if let Some(name) = name {
            expected["theme"] = json!(name);
        }
        assert_eq!(to_value(&request), expected);
        assert_eq!(
            serde_json::from_value::<ArtifactLibraryRequest>(expected).unwrap(),
            request
        );
    }
    let mut invalid = page;
    invalid["theme"] = json!("Dark");
    assert!(serde_json::from_value::<ArtifactLibraryRequest>(invalid).is_err());
    let reply = navak_ipc::ArtifactLibraryReply::RenderedPage {
        id: "note".into(),
        version: 3,
        index: 1,
        more: false,
        base64: "AQ==".into(),
    };
    assert_eq!(
        to_value(&reply),
        json!({"view":"rendered_page","id":"note","version":3,"index":1,"more":false,"base64":"AQ=="})
    );
}

#[test]
fn navigation_has_a_separate_result_and_keeps_addresses_out_of_diagnostics() {
    use navak_ipc::{PreviewNavigateAction as Action, PreviewNavigateRequest, PreviewNavigation};
    let address = "/fixture?q=private-fixture#anchor";
    for (action, wire) in [
        (Action::Read, json!("read")),
        (Action::Back, json!("back")),
        (Action::Forward, json!("forward")),
        (
            Action::Visit {
                address: address.into(),
            },
            json!({"visit":{"address":address}}),
        ),
    ] {
        let call = Call::PreviewNavigate(PreviewNavigateRequest { view_id: 7, action });
        let params = json!({"view_id":7,"action":wire});
        assert_eq!(
            Call::from_parts("preview.navigate", Some(params.clone())).unwrap(),
            call
        );
        assert_eq!(
            to_value(&call),
            json!({"method":"preview.navigate","params":params})
        );
        assert!(!format!("{call:?}").contains("private-fixture"));
        assert!(!Reply::Done.fits(&call));
    }
    let reply = Reply::PreviewNavigation(PreviewNavigation {
        address: Some(address.into()),
        can_back: true,
        can_forward: false,
        rejected: false,
    });
    let response = Response::ok(3, &reply).unwrap();
    assert_eq!(
        to_value(&response),
        json!({"id":3,"result":{"address":address,"can_back":true,"can_forward":false,"rejected":false}})
    );
    assert!(!format!("{reply:?} {response:?}").contains("private-fixture"));
    let bad = json!({"action":{"private-fixture":{}},"view_id":7});
    let error = Call::from_parts("preview.navigate", Some(bad)).unwrap_err();
    assert!(!format!("{error:?} {error}").contains("private-fixture"));
}

#[test]
fn preview_tabs_have_view_scoped_actions_and_a_bounded_ordered_reply() {
    use navak_ipc::{PreviewTabAction as Action, PreviewTabs, PreviewTabsRequest};
    let state = PreviewTabs {
        active: 4,
        items: vec![9, 4],
        rejected: false,
    };
    let reply = Reply::PreviewTabs(state.clone());
    let wire_state = json!({"active":4,"items":[9,4],"rejected":false});
    assert_eq!(
        to_value(&Response::ok(3, &reply).unwrap()),
        json!({"id":3,"result":wire_state})
    );
    assert_eq!(
        serde_json::from_value::<PreviewTabs>(wire_state).unwrap(),
        state
    );
    for (action, wire) in [
        (Action::Read, json!("read")),
        (Action::New, json!("new")),
        (Action::Select { tab: 9 }, json!({"select":{"tab":9}})),
        (Action::Close { tab: 4 }, json!({"close":{"tab":4}})),
    ] {
        let call = Call::PreviewTabs(PreviewTabsRequest { view_id: 7, action });
        let params = json!({"view_id":7,"action":wire});
        assert_eq!(
            Call::from_parts("preview.tabs", Some(params.clone())).unwrap(),
            call
        );
        assert_eq!(
            to_value(&call),
            json!({"method":"preview.tabs","params":params})
        );
        assert!(reply.fits(&call));
        assert!(!Reply::Done.fits(&call));
    }
    for params in [
        json!({"view_id":7,"action":{"select":{"tab":0}}}),
        json!({"view_id":7,"action":{"close":{"tab":-1}}}),
        json!({"view_id":7,"action":{"new":{"address":"private-fixture"}}}),
        json!({"view_id":7,"action":"read","session_id":"private-fixture"}),
    ] {
        let error = Call::from_parts("preview.tabs", Some(params)).unwrap_err();
        assert_eq!(error.code, navak_ipc::ErrorCode::BadRequest);
        assert!(!format!("{error:?}").contains("private-fixture"));
    }
}

#[test]
fn dictation_control_accepts_only_catalog_models_and_hides_transcripts_in_debug() {
    use navak_ipc::{DictationModel, DictationReply, DictationRequest};
    let take = 9.try_into().unwrap();
    let start = Call::Dictate(DictationRequest::Start {
        take,
        model: DictationModel::Base,
    });
    let params = json!({"action":"start","model":"base-q5_1","take":9});
    assert_eq!(
        Call::from_parts("voice.dictate", Some(params)).unwrap(),
        start
    );
    for params in [
        json!({"action":"start","model":"private-fixture","take":9}),
        json!({"action":"start","model":"base-q5_1","take":0}),
        json!({"action":"cancel","take":9,"text":"private-fixture"}),
    ] {
        let error = Call::from_parts("voice.dictate", Some(params)).unwrap_err();
        assert!(!error.to_string().contains("private-fixture"));
    }
    let result = Reply::Dictation(DictationReply::Finished {
        text: "private-fixture".into(),
    });
    assert!(result.fits(&Call::Dictate(DictationRequest::Finish { take })));
    assert!(!format!("{result:?}").contains("private-fixture"));
}

#[test]
fn picked_send_requires_a_repeatable_message_and_one_to_eight_structural_elements() {
    let pick = json!({"tag":"button","selector":":root > :nth-child(2)"});
    let parse = |op: Value, picks: Vec<Value>| {
        Call::from_parts(
            "sessions.send_picked",
            Some(json!({
                "message":{"id":"s","text":"t","client_message_id":op}, "picks":picks
            })),
        )
    };
    for count in [1, 8] {
        assert!(parse(json!("a_B-7"), vec![pick.clone(); count]).is_ok());
    }
    for count in [0, 9] {
        assert_eq!(
            parse(json!("id"), vec![pick.clone(); count])
                .unwrap_err()
                .code,
            ErrorCode::BadRequest
        );
    }
    for id in [
        Value::Null,
        json!(""),
        json!("space here"),
        json!("x".repeat(65)),
    ] {
        assert_eq!(
            parse(id, vec![pick.clone()]).unwrap_err().code,
            ErrorCode::BadRequest
        );
    }
    let error = parse(
        json!("id"),
        vec![json!({"tag":"button","selector":"private-fixture"})],
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::BadRequest);
    assert!(!error.to_string().contains("private-fixture"));
}

#[test]
fn hello_request_should_match_the_golden_json() {
    let request = Request {
        id: 1,
        call: Call::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "navak-cli".to_owned(),
            client_version: "0.1.0".to_owned(),
        }),
    };

    assert_eq!(
        to_value(&request),
        json!({"id":1,"method":"hello","params":{
            "protocol_version":{"major":1,"minor":PROTOCOL_VERSION.minor},
            "client_name":"navak-cli","client_version":"0.1.0"}})
    );
}

#[test]
fn request_without_params_should_have_no_params_key() {
    let request = Request {
        id: 2,
        call: Call::EngineStatus,
    };

    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        serde_json::json!({"id": 2, "method": "engine.status"})
    );
}

#[test]
fn sessions_list_should_send_only_set_filters() {
    let request = Request {
        id: 3,
        call: Call::SessionsList(ListSessions {
            state: Some(SessionState::Idle),
            ..ListSessions::default()
        }),
    };

    assert_eq!(
        to_value(&request),
        json!({"id":3,"method":"sessions.list","params":{"state":"idle","limit":100,"offset":0}})
    );
}

#[test]
fn sessions_send_should_match_the_golden_json() {
    let request = Request {
        id: 4,
        call: Call::SessionsSend(SendMessage {
            id: sid("s1"),
            text: "hi".to_owned(),
            steer: true,
            delivery: None,
            attachments: Vec::new(),
            client_message_id: None,
            comments: Vec::new(),
        }),
    };

    assert_eq!(
        to_value(&request),
        json!({"id":4,"method":"sessions.send","params":{"id":"s1","text":"hi","steer":true}})
    );
}

#[test]
fn welcome_response_should_match_the_golden_json() {
    let reply = Reply::Welcome(Welcome {
        protocol_version: PROTOCOL_VERSION,
        engine_version: "0.1.0".to_owned(),
        pid: 42,
    });

    assert_eq!(
        to_value(&Response::ok(1, &reply).unwrap()),
        json!({"id":1,"result":{"protocol_version":{"major":1,"minor":PROTOCOL_VERSION.minor},"engine_version":"0.1.0","pid":42}})
    );
}

#[test]
fn handshake_frames_from_version_1_64_still_decode() {
    let request: Request = serde_json::from_value(json!({"id":1,"method":"hello","params":{
        "protocol_version":{"major":1,"minor":64},"client_name":"navak-cli","client_version":"0.1.0"
    }}))
    .unwrap();
    let Call::Hello(hello) = request.call else {
        panic!("expected hello");
    };
    let response: Response = serde_json::from_value(json!({"id":1,"result":{
        "protocol_version":{"major":1,"minor":64},"engine_version":"0.1.0","pid":42
    }}))
    .unwrap();
    let Outcome::Result(result) = response.outcome else {
        panic!("expected welcome");
    };
    let welcome: Welcome = serde_json::from_value(result).unwrap();
    let legacy = navak_ipc::ProtocolVersion {
        major: 1,
        minor: 64,
    };
    assert_eq!(hello.protocol_version, legacy);
    assert_eq!(welcome.protocol_version, legacy);
}

#[test]
fn done_reply_should_be_null() {
    assert_eq!(
        to_value(&Response::ok(9, &Reply::Done).unwrap()),
        json!({"id":9,"result":null})
    );
}

#[test]
fn error_response_should_match_the_golden_json() {
    let response = Response::error(5, RpcError::not_found("no session s9"));

    assert_eq!(
        to_value(&response),
        json!({"id":5,"error":{"code":"not_found","message":"no session s9"}})
    );
}

#[test]
fn session_state_event_should_match_the_golden_json() {
    let event = Event::SessionState {
        session_id: sid("s1"),
        state: SessionState::Failed,
        last_error: Some("spawn failed".to_owned()),
        failure: None,
    };

    assert_eq!(
        to_value(&event),
        json!({"event":"session.state","data":{"session_id":"s1","state":"failed","last_error":"spawn failed"}})
    );
}

#[test]
fn session_event_should_nest_the_agent_event() {
    let event = Event::SessionEvent {
        session_id: sid("s1"),
        event: AgentEvent::Status {
            status: "requesting".to_owned(),
        },
        seq: None,
        at: None,
    };

    assert_eq!(
        to_value(&event),
        json!({"event":"session.event","data":{"session_id":"s1","event":{"kind":"status","status":"requesting"}}})
    );
}

#[test]
fn numbered_session_event_should_match_the_golden_json() {
    let event = Event::SessionEvent {
        session_id: sid("s1"),
        event: AgentEvent::UserMessage {
            id: Some("u1".to_owned()),
            text: "hi".to_owned(),
            truncated: None,
            images: vec![navak_core::event::ImageRef {
                id: "u:u1:0".to_owned(),
                media_type: "image/png".to_owned(),
                bytes: 70,
                width: Some(3),
                height: Some(2),
            }],
        },
        seq: Some(7),
        at: Some(1_700_000_000_000),
    };

    assert_eq!(
        to_value(&event),
        json!({"event":"session.event","data":{"session_id":"s1","event":{"kind":"user_message","id":"u1","text":"hi","images":[{"id":"u:u1:0","media_type":"image/png","bytes":70,"width":3,"height":2}]},"seq":7,"at":1_700_000_000_000_i64}})
    );
}

#[test]
fn cut_tool_result_should_match_the_golden_json() {
    let event = AgentEvent::ToolResult {
        tool_use_id: "t1".to_owned(),
        content: "ab".to_owned(),
        is_error: false,
        parent_tool_use_id: None,
        id: Some("r1".to_owned()),
        truncated: Some(navak_core::event::Truncation {
            total_bytes: 10,
            head_bytes: 1,
        }),
        images: Vec::new(),
        tasks: None,
        tool_kind: None,
    };

    assert_eq!(
        to_value(&event),
        json!({"kind":"tool_result","tool_use_id":"t1","content":"ab","is_error":false,"parent_tool_use_id":null,"id":"r1","truncated":{"total_bytes":10,"head_bytes":1}})
    );
}

#[test]
fn task_reports_should_match_the_golden_json() {
    use navak_core::event::{TaskEntry, TaskOp, TaskReport, TaskStatus};
    let created = AgentEvent::ToolResult {
        tool_use_id: "t1".to_owned(),
        content: "Task #1 created successfully: Шаг".to_owned(),
        is_error: false,
        parent_tool_use_id: None,
        id: Some("r1".to_owned()),
        truncated: None,
        images: Vec::new(),
        tasks: Some(Box::new(TaskReport {
            op: TaskOp::Created,
            tasks: vec![TaskEntry {
                id: Some("1".to_owned()),
                subject: Some("Шаг".to_owned()),
                status: Some(TaskStatus::Pending),
                active_form: None,
            }],
            omitted: 0,
        })),
        tool_kind: None,
    };
    let replaced = TaskReport {
        op: TaskOp::Replaced,
        tasks: vec![TaskEntry {
            subject: Some("a".to_owned()),
            status: Some(TaskStatus::InProgress),
            active_form: Some("A-ing".to_owned()),
            ..TaskEntry::default()
        }],
        omitted: 3,
    };

    assert_eq!(
        to_value(&created),
        json!({"kind":"tool_result","tool_use_id":"t1","content":"Task #1 created successfully: Шаг","is_error":false,"parent_tool_use_id":null,"id":"r1","tasks":{"op":"created","tasks":[{"id":"1","subject":"Шаг","status":"pending"}]}})
    );
    assert_eq!(
        to_value(&replaced),
        json!({"op":"replaced","tasks":[{"subject":"a","status":"in_progress","active_form":"A-ing"}],"omitted":3})
    );
}

#[test]
fn unknown_task_words_from_a_newer_engine_should_still_read() {
    use navak_core::event::{TaskOp, TaskReport, TaskStatus};
    let report: TaskReport = serde_json::from_value(
        json!({"op":"moved","tasks":[{"id":"1","status":"blocked","owner":"x"}],"extra":true}),
    )
    .unwrap();

    assert_eq!(report.op, TaskOp::Other("moved".to_owned()));
    assert_eq!(
        report.tasks[0].status,
        Some(TaskStatus::Other("blocked".to_owned()))
    );
}

#[test]
fn prompt_suggestion_event_should_match_the_golden_json() {
    let event = Event::SessionPromptSuggestion {
        session_id: sid("s1"),
        text: "Run the tests".to_owned(),
        turn_id: None,
    };
    let tagged = Event::SessionPromptSuggestion {
        session_id: sid("s1"),
        text: "Run the tests".to_owned(),
        turn_id: Some("r1".to_owned()),
    };
    let from_1_10: Event = serde_json::from_value(
        json!({"event":"session.prompt_suggestion","data":{"session_id":"s1","text":"Run the tests"}}),
    )
    .unwrap();

    assert_eq!(
        to_value(&event),
        json!({"event":"session.prompt_suggestion","data":{"session_id":"s1","text":"Run the tests"}})
    );
    assert_eq!(
        to_value(&tagged),
        json!({"event":"session.prompt_suggestion","data":{"session_id":"s1","text":"Run the tests","turn_id":"r1"}})
    );
    assert_eq!(from_1_10, event);
    assert_eq!(event.session_id(), Some(&sid("s1")));
}

#[test]
fn feed_requests_should_match_the_golden_json() {
    let resume = Request {
        id: 3,
        call: Call::EventsResume(navak_ipc::ResumeEvents {
            session_id: sid("s1"),
            after: Some(navak_ipc::StreamPosition {
                epoch: "e1".to_owned(),
                seq: 41,
            }),
        }),
    };
    let page = Call::from_parts("sessions.transcript", Some(json!({"id":"s1"}))).unwrap();

    assert_eq!(
        to_value(&resume),
        json!({"id":3,"method":"events.resume","params":{"session_id":"s1","after":{"epoch":"e1","seq":41}}})
    );
    assert_eq!(
        page,
        Call::SessionsTranscript(navak_ipc::TranscriptQuery {
            id: sid("s1"),
            before: None,
            limit: navak_ipc::DEFAULT_TRANSCRIPT_LIMIT,
        })
    );
}

#[test]
fn image_as_a_file_should_match_the_golden_json() {
    let ask = |as_file| {
        Call::SessionsImage(navak_ipc::ImageQuery {
            id: sid("s1"),
            image_id: "u:m1:0".to_owned(),
            as_file,
        })
    };
    let file = Reply::ImageFile(navak_ipc::ImageFile {
        image_id: "u:m1:0".to_owned(),
        media_type: "image/png".to_owned(),
        path: r"C:\Users\u\AppData\Local\Navak\feed-images\s1\0a.png".to_owned(),
        bytes: 70,
    });

    assert_eq!(
        to_value(&Request {
            id: 4,
            call: ask(true)
        }),
        json!({"id":4,"method":"sessions.image","params":{"id":"s1","image_id":"u:m1:0","as_file":true}})
    );
    // Without the flag the request is the 1.9 one, byte for byte.
    assert_eq!(
        to_value(&Request {
            id: 4,
            call: ask(false)
        }),
        json!({"id":4,"method":"sessions.image","params":{"id":"s1","image_id":"u:m1:0"}})
    );
    assert_eq!(
        Call::from_parts(
            "sessions.image",
            Some(json!({"id":"s1","image_id":"u:m1:0"}))
        )
        .unwrap(),
        ask(false)
    );
    assert_eq!(
        to_value(&file),
        json!({"image_id":"u:m1:0","media_type":"image/png","path":r"C:\Users\u\AppData\Local\Navak\feed-images\s1\0a.png","bytes":70})
    );
    // Each form of the question has its own form of the answer.
    let data = Reply::Image(navak_ipc::ImageData {
        image_id: "u:m1:0".to_owned(),
        media_type: "image/png".to_owned(),
        data: "aGk=".to_owned(),
    });
    assert!(file.fits(&ask(true)) && !file.fits(&ask(false)));
    assert!(data.fits(&ask(false)) && !data.fits(&ask(true)));
    let read: navak_ipc::ImageFile = serde_json::from_value(to_value(&file)).unwrap();
    assert_eq!(read.bytes, 70);
}

#[test]
fn engine_status_should_match_the_golden_json() {
    let status = EngineStatus {
        engine_version: "0.1.0".to_owned(),
        pid: 42,
        uptime_ms: 1000,
        sessions: SessionCounts {
            asleep: 3,
            idle: 1,
            ..SessionCounts::default()
        },
        live_process_limit: 5,
        max_interactive: Some(3),
        max_background: Some(2),
        idle_sleep_secs: Some(600),
        agent_cli: Some(AgentCliStatus {
            path: None,
            problem: Some("claude executable not found".to_owned()),
        }),
        ..EngineStatus::default()
    };

    assert_eq!(
        to_value(&Reply::EngineStatus(status)),
        json!({"engine_version":"0.1.0","pid":42,"uptime_ms":1000,
            "sessions":{"asleep":3,"waking":0,"active":0,"idle":1,"failed":0},
            "live_process_limit":5,"max_interactive":3,"max_background":2,
            "idle_sleep_secs":600,"agent_cli":{"problem":"claude executable not found"}})
    );
}

#[test]
fn engine_status_of_a_1_0_engine_should_parse_without_the_new_fields() {
    let line = json!({"engine_version":"0.1.0","pid":42,"uptime_ms":1,
        "sessions":{"asleep":0,"waking":0,"active":0,"idle":0,"failed":0},
        "live_process_limit":4});

    let status: EngineStatus = serde_json::from_value(line).unwrap();

    assert_eq!((status.max_interactive, status.agent_cli), (None, None));
}

#[test]
fn session_updated_event_should_match_the_golden_json() {
    use navak_core::model::{AgentKind, ProjectId, Session, SessionClass, SessionOrigin};
    let event = Event::SessionUpdated {
        session: Box::new(Session {
            provider: None,
            id: sid("s1"),
            agent: AgentKind::Claude,
            agent_session_id: Some("a1".to_owned()),
            project_id: ProjectId(1),
            cwd: r"C:\p".to_owned(),
            title: "Fix it".to_owned(),
            state: SessionState::Idle,
            class: SessionClass::Interactive,
            origin: SessionOrigin::Navak,
            model: None,
            effort: None,
            permission_mode: None,
            transcript_path: None,
            last_error: None,
            failure: None,
            created_at: 1,
            last_activity_at: 2,
            queued: 0,
            mcp_profile: None,
            custom_title: None,
            pinned: false,
            archived: false,
            unread_since: None,
            worktree: None,
            handoff_from: None,
        }),
        live_settings: None,
    };

    let value = to_value(&event);

    assert_eq!(
        (
            &value["event"],
            &value["data"]["session"]["id"],
            &value["data"]["session"]["title"]
        ),
        (&json!("session.updated"), &json!("s1"), &json!("Fix it"))
    );
}

#[test]
fn queue_change_keeps_the_session_notification_across_versions() {
    let old = br#"{"event":"queue.changed","data":{"session_id":"s1"}}"#;
    assert!(matches!(
        ServerMessage::from_json(old).unwrap(),
        ServerMessage::Event(Event::QueueChanged {
            transition: None,
            ..
        })
    ));
    #[derive(serde::Deserialize)]
    struct LegacyChange {
        session_id: String,
    }
    let current = json!({"event":"queue.changed","data":{"session_id":"s1",
        "transition":{"id":42,"status":"sending","answer_starts":true}}});
    let old_view: LegacyChange = serde_json::from_value(current["data"].clone()).unwrap();
    assert_eq!(old_view.session_id, "s1");
}

#[test]
fn engine_notice_should_match_the_golden_json() {
    let event = Event::EngineNotice {
        missed_session_events: false,
        level: NoticeLevel::Warning,
        message: "low memory".to_owned(),
    };

    assert_eq!(
        to_value(&event),
        json!({"event":"engine.notice","data":{"level":"warning","message":"low memory"}})
    );
}

#[test]
fn unknown_event_should_parse_into_a_skippable_value() {
    let line = br#"{"event":"browser.opened","data":{"tab":3}}"#;

    let parsed = ServerMessage::from_json(line).unwrap();

    let ServerMessage::Event(Event::Unknown(raw)) = parsed else {
        panic!("expected an unknown event, got {parsed:?}");
    };
    assert_eq!(
        (raw.event.as_str(), raw.data),
        ("browser.opened", json!({"tab":3}))
    );
}

#[test]
fn known_event_with_changed_data_should_parse_as_unknown() {
    let line = br#"{"event":"queue.changed","data":{"queue":"renamed"}}"#;

    let parsed = ServerMessage::from_json(line).unwrap();

    assert!(matches!(parsed, ServerMessage::Event(Event::Unknown(_))));
}

#[test]
fn unknown_event_should_serialize_back_unchanged() {
    let line = json!({"event":"x.y","data":[1,2]});
    let event: Event = serde_json::from_value(line.clone()).unwrap();

    assert_eq!(to_value(&event), line);
}

#[test]
fn preview_startup_reasons_round_trip_as_plain_error_codes() {
    use navak_ipc::PreviewBlock;
    for (wire, reason) in [
        ("preview_policy", PreviewBlock::Policy),
        ("preview_debug_port", PreviewBlock::DebugPort),
        ("preview_profile", PreviewBlock::Profile),
    ] {
        let code = ErrorCode::PreviewBlocked(reason);
        assert_eq!(serde_json::to_value(&code).unwrap(), json!(wire));
        assert_eq!(
            serde_json::from_value::<ErrorCode>(json!(wire)).unwrap(),
            code
        );
    }
}

#[test]
fn unknown_error_code_should_be_kept_verbatim() {
    let line = br#"{"id":3,"error":{"code":"rate_limited","message":"slow down"}}"#;

    let parsed = ServerMessage::from_json(line).unwrap();

    let ServerMessage::Response(Response {
        outcome: Outcome::Error(err),
        ..
    }) = parsed
    else {
        panic!("expected an error response, got {parsed:?}");
    };
    assert_eq!(err.code, ErrorCode::Other("rate_limited".to_owned()));
}

#[test]
fn from_parts_should_report_an_unknown_method() {
    let err = Call::from_parts("future.thing", None).unwrap_err();

    assert_eq!(err.code, ErrorCode::UnknownMethod);
}

#[test]
fn from_parts_should_report_bad_params_of_a_known_method() {
    let err = Call::from_parts("sessions.get", Some(json!({"wrong": 1}))).unwrap_err();

    assert_eq!(err.code, ErrorCode::BadRequest);
}

#[test]
fn bad_params_should_name_the_problem_without_repeating_the_values_sent() {
    let marker = "TYPED-SECRET \"quoted\" \\ end";
    let cases = [
        json!({"id": "t-1", "data": 7, "extra": marker}),
        json!({"id": marker, "data": {"text": marker}}),
        json!({"id": {"x": marker}, "data": marker}),
        json!(marker),
    ];

    for params in cases {
        let err = Call::from_parts("terminals.input", Some(params.clone())).unwrap_err();

        assert_eq!(err.code, ErrorCode::BadRequest);
        assert!(
            !err.message.contains("TYPED-SECRET") && !err.message.contains("quoted"),
            "{params} -> {}",
            err.message
        );
        assert!(err.message.contains("terminals.input"), "{}", err.message);
    }
}

#[test]
fn from_parts_should_accept_null_params_for_a_method_without_params() {
    let call = Call::from_parts("engine.status", Some(Value::Null)).unwrap();

    assert_eq!(call, Call::EngineStatus);
}

#[test]
fn absent_params_should_mean_defaults_when_every_param_is_optional() {
    let call = Call::from_parts("events.subscribe", None).unwrap();

    assert_eq!(call, Call::EventsSubscribe(Subscription::default()));
}

#[test]
fn absent_params_should_be_rejected_when_a_param_is_required() {
    let err = Call::from_parts("sessions.get", None).unwrap_err();

    assert_eq!(err.code, ErrorCode::BadRequest);
}

#[test]
fn sessions_list_should_fill_defaults_for_missing_fields() {
    let call = Call::from_parts("sessions.list", Some(json!({}))).unwrap();

    assert_eq!(call, Call::SessionsList(ListSessions::default()));
}

fn every_call() -> Vec<Call> {
    use navak_core::model::{AgentKind, NewSession, QueueItemId, SessionClass};
    use navak_ipc::{
        Connector, ConnectorCancel, ConnectorRef, EditQueueItem, MoveQueueItem, QueueItemRef,
        QueueRef,
    };
    let item = QueueItemId(7);
    vec![
        Call::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "c".to_owned(),
            client_version: "1".to_owned(),
        }),
        Call::EngineStatus,
        Call::EngineShutdown,
        Call::BrowserStop,
        Call::BrowserStatus,
        Call::BrowserHostState(navak_ipc::HostStopState {
            family: None,
            stopped: true,
            receipt: None,
        }),
        Call::BrowserHostSync(navak_ipc::BrowserHostSync {
            stop: navak_ipc::HostStopState {
                family: Some(navak_ipc::NativeBrowserFamily::Chromium),
                stopped: false,
                receipt: None,
            },
            confirm: None,
            tabs_capable: false,
            recovery: None,
            tab_event: None,
        }),
        Call::BrowserPair(navak_ipc::BrowserPairRequest::List),
        Call::ProjectsList,
        #[cfg(target_os = "linux")]
        Call::ProjectsPage(navak_ipc::ProjectPageRequest {
            limit: 1,
            cursor: None,
        }),
        Call::SessionsList(ListSessions::default()),
        Call::SessionsGet(SessionRef { id: sid("s") }),
        Call::SessionsCreate(navak_ipc::CreateSession {
            session: NewSession {
                provider: None,
                agent: AgentKind::Claude,
                cwd: "C:\\work".to_owned(),
                title: None,
                class: SessionClass::Interactive,
                model: Some("opus".to_owned()),
                effort: None,
                permission_mode: None,
                mcp_profile: Some("web".to_owned()),
            },
            worktree: Some(navak_ipc::NewWorktree {
                slug: Some("fix".to_owned()),
                ..Default::default()
            }),
        }),
        Call::SessionsSend(SendMessage {
            id: sid("s"),
            text: "t".to_owned(),
            steer: false,
            delivery: Some(navak_core::model::DeliveryMode::Steer),
            attachments: vec!["a".repeat(32)],
            client_message_id: None,
            comments: Vec::new(),
        }),
        Call::SessionsSendPicked(
            serde_json::from_value(json!({
                "message": {"id":"s","text":"t","client_message_id":"draft-1"},
                "picks":[{"tag":"main","selector":":root"}]
            }))
            .unwrap(),
        ),
        Call::SessionsInterrupt(navak_ipc::InterruptSession {
            id: sid("s"),
            resume_queue: true,
        }),
        Call::SessionsSleep(SessionRef { id: sid("s") }),
        Call::SessionsDelete(SessionRef { id: sid("s") }),
        Call::SessionsRuntime(SessionRef { id: sid("s") }),
        Call::SessionsSummaries(ListSummaries {
            view: SummaryView::All,
            order: SummaryOrder::Created,
            project_id: Some(navak_core::model::ProjectId(2)),
            query: Some("q".to_owned()),
            cursor: Some("c.1.s".to_owned()),
            limit: 0,
        }),
        Call::SessionsPin(PinSession {
            id: sid("s"),
            pinned: true,
        }),
        Call::SessionsArchive(ArchiveSession {
            id: sid("s"),
            archived: false,
        }),
        Call::SessionsRename(RenameSession {
            id: sid("s"),
            title: Some("t".to_owned()),
        }),
        Call::SessionsMarkRead(SessionRef { id: sid("s") }),
        Call::SummariesSubscribe,
        Call::SummariesUnsubscribe,
        Call::QueueList(QueueRef {
            session_id: sid("s"),
            open_only: None,
        }),
        Call::QueueEdit(EditQueueItem {
            item_id: item,
            text: "t".to_owned(),
        }),
        Call::QueueMove(MoveQueueItem {
            item_id: item,
            position: 0,
        }),
        Call::QueueCancel(QueueItemRef { item_id: item }),
        Call::QueueResume(SessionRef { id: sid("s") }),
        Call::EventsSubscribe(Subscription { session_id: None }),
        Call::EventsUnsubscribe(Subscription {
            session_id: Some(sid("s")),
        }),
        Call::HistoryRescan,
        Call::ResourcesSnapshot,
        Call::McpStatus,
        Call::ConfigureSlack(navak_ipc::SlackApplication {
            client_id: SecretValue::new("app-id"),
            client_secret: SecretValue::new("fixture"),
        }),
        Call::ConnectorStart(ConnectorRef {
            connector: Connector::Linear,
        }),
        Call::ConnectorStatus(ConnectorRef {
            connector: Connector::Slack,
        }),
        Call::ConnectorCancel(ConnectorCancel {
            connector: Connector::Linear,
            attempt: "attempt-1".to_owned(),
        }),
        Call::McpRestart(McpServerRef { server: name("gh") }),
        Call::McpStop(McpServerRef { server: name("gh") }),
        Call::McpRelease(McpRelease {
            server: name("browser"),
            client: "s1".to_owned(),
        }),
        Call::McpCalls(McpCalls {
            server: Some(name("gh")),
            client: None,
            failures_only: true,
            limit: 5,
        }),
        Call::McpReload(Some(navak_ipc::McpReloadParams {
            confirm: true,
            base: Some("f1".into()),
        })),
        Call::McpProfiles,
        Call::McpImport(McpImport {
            dry_run: true,
            ..McpImport::default()
        }),
        Call::McpSecretSet(McpSecretSet {
            server: name("gh"),
            name: "TOKEN".to_owned(),
            value: SecretValue::new("v"),
            confirm: false,
        }),
        Call::McpSecretRemove(McpSecretName {
            server: name("gh"),
            name: "TOKEN".to_owned(),
        }),
        Call::McpSecretList(McpSecretList { server: None }),
        Call::McpConfig,
        Call::McpServerAdd(navak_ipc::McpServerSave {
            spec: stdio_spec("docs"),
            secrets: Vec::new(),
            base: None,
            keep_rules: false,
            keep_secrets: false,
        }),
        Call::McpServerUpdate(navak_ipc::McpServerSave {
            spec: stdio_spec("docs"),
            secrets: Vec::new(),
            base: Some("f".into()),
            keep_rules: true,
            keep_secrets: true,
        }),
        Call::McpServerRemove(navak_ipc::McpServerRemove {
            server: ServerName::new("docs").unwrap(),
            base: None,
        }),
        Call::McpProfileSet(navak_ipc::McpProfileSet {
            profile: navak_core::mcp::Profile {
                name: "web".into(),
                servers: vec![ServerName::new("docs").unwrap()],
            },
            base: None,
        }),
        Call::McpProfileRemove(navak_ipc::McpProfileRemove {
            name: "web".into(),
            base: None,
        }),
        Call::McpSessionProfile(navak_ipc::McpSessionProfile {
            session_id: sid("s1"),
            profile: "web".into(),
        }),
        Call::McpSessions,
        Call::EventsResume(navak_ipc::ResumeEvents {
            session_id: sid("s1"),
            after: None,
        }),
        Call::SessionsTranscript(navak_ipc::TranscriptQuery {
            id: sid("s1"),
            before: Some("c".to_owned()),
            limit: 10,
        }),
        Call::SessionsToolOutput(navak_ipc::ToolOutputQuery {
            id: sid("s1"),
            tool_use_id: "t".to_owned(),
        }),
        Call::SessionsImage(navak_ipc::ImageQuery {
            id: sid("s1"),
            image_id: "t:t:0".to_owned(),
            as_file: false,
        }),
        Call::CommandsList(navak_ipc::CommandsQuery {
            session_id: Some(sid("s1")),
            cwd: None,
        }),
        Call::AttachmentsPut(navak_ipc::PutAttachment {
            session_id: sid("s1"),
            path: None,
            name: Some("a.png".to_owned()),
            data: Some("aGk=".to_owned()),
            upload: None,
            offset: 0,
            last: false,
        }),
        Call::AttachmentsDelete(navak_ipc::AttachmentRef {
            session_id: sid("s1"),
            id: "a".repeat(32),
        }),
        Call::AgentsList,
        Call::QueueSteer(QueueItemRef {
            item_id: QueueItemId(3),
        }),
        Call::SessionsConfigure(navak_ipc::ConfigureSession {
            id: sid("s"),
            settings: navak_core::model::SessionSettings {
                model: Some("sonnet".to_owned()),
                ..Default::default()
            },
        }),
        Call::ModelsList(navak_ipc::ModelsQuery {
            provider: None,
            agent: AgentKind::Claude,
        }),
        Call::RequestsList(navak_ipc::RequestsQuery {
            session_id: Some(sid("s")),
        }),
        Call::RequestsAnswer(navak_ipc::AnswerRequest {
            request_id: RequestId("r".to_owned()),
            answer: RequestAnswer::new(RequestDecision::Deny),
            remember: None,
        }),
        Call::SessionsKill(SessionRef { id: sid("s") }),
        Call::RequestsInput(navak_ipc::RequestInputQuery {
            request_id: RequestId("r".to_owned()),
        }),
        Call::EnginePrepareUpdate(navak_ipc::PrepareUpdate {
            turn_wait_ms: Some(5_000),
        }),
        Call::ModesList(navak_ipc::ModesQuery {
            agent: AgentKind::Codex,
        }),
        Call::WorktreesCreate(navak_ipc::CreateWorktree {
            repo: r"C:\src\repo".to_owned(),
            options: navak_ipc::NewWorktree {
                slug: None,
                base: Some("main".to_owned()),
                copy_files: vec![".env".to_owned()],
                link_dirs: vec!["node_modules".to_owned()],
            },
        }),
        Call::WorktreesList,
        Call::WorktreesRemove(navak_ipc::RemoveWorktree {
            path: r"C:\wt\ab12\repo".to_owned(),
            force: false,
            dry_run: true,
        }),
        Call::GitStatus(navak_ipc::GitSessionRef {
            session_id: sid("s"),
        }),
        Call::GitDiff(navak_ipc::GitDiffQuery {
            session_id: sid("s"),
            target: navak_ipc::DiffTarget::Base,
            base: None,
            untracked: Some(false),
        }),
        Call::GitApply(navak_ipc::GitApply {
            session_id: sid("s"),
            target: navak_ipc::DiffTarget::Unstaged,
            path: "a.rs".to_owned(),
            hunk: Some(1),
            revision: "r".to_owned(),
            action: navak_ipc::ApplyAction::Discard,
            confirmed: true,
        }),
        Call::GitCommit(navak_ipc::GitCommit {
            session_id: sid("s"),
            message: "m".to_owned(),
        }),
        Call::GitBranches(navak_ipc::GitSessionRef {
            session_id: sid("s"),
        }),
        Call::GitSwitch(navak_ipc::GitSwitch {
            session_id: sid("s"),
            branch: "main".to_owned(),
        }),
        Call::GitBranchCreate(navak_ipc::GitBranchCreate {
            session_id: sid("s"),
            name: "b".to_owned(),
            start: None,
        }),
        Call::FilesList(navak_ipc::FilesList {
            session_id: sid("s"),
            path: "src".to_owned(),
            cursor: Some("c".to_owned()),
            limit: Some(50),
        }),
        Call::FilesRead(navak_ipc::FilesRead {
            session_id: sid("s"),
            path: "src/main.rs".to_owned(),
            offset: Some(10),
            page_bytes: None,
        }),
        Call::FilesWatch(navak_ipc::FilesWatch {
            session_id: sid("s"),
            path: String::new(),
        }),
        Call::FilesUnwatch(navak_ipc::FilesWatch {
            session_id: sid("s"),
            path: "src".to_owned(),
        }),
        Call::SessionsHandoff(navak_ipc::HandoffSession {
            to_provider: None,
            id: sid("s"),
            to_agent: AgentKind::Codex,
            mode: Some(navak_ipc::HandoffMode::Create),
            text: Some("summary".to_owned()),
            operation_id: Some("op-1".to_owned()),
        }),
        Call::TerminalsOpen(navak_ipc::OpenTerminal {
            session_id: sid("s"),
            cols: 80,
            rows: 24,
            shell: Some(navak_ipc::TerminalShell::Cmd),
        }),
        Call::TerminalsInput(navak_ipc::TerminalInput {
            id: navak_ipc::TerminalId("t".to_owned()),
            data: "dir\r".to_owned(),
        }),
        Call::TerminalsResize(navak_ipc::ResizeTerminal {
            id: navak_ipc::TerminalId("t".to_owned()),
            cols: 100,
            rows: 30,
        }),
        Call::TerminalsClose(navak_ipc::TerminalRef {
            id: navak_ipc::TerminalId("t".to_owned()),
        }),
        Call::TerminalsList(navak_ipc::TerminalsQuery { session_id: None }),
        Call::TerminalsSnapshot(navak_ipc::TerminalSnapshotQuery {
            id: navak_ipc::TerminalId("t".to_owned()),
            history_start: Some(5),
            history_count: Some(10),
            lines_start: None,
        }),
        Call::TerminalsSubscribe(navak_ipc::TerminalRef {
            id: navak_ipc::TerminalId("t".to_owned()),
        }),
        Call::TerminalsUnsubscribe(navak_ipc::TerminalRef {
            id: navak_ipc::TerminalId("t".to_owned()),
        }),
        Call::ReviewsEstimate(navak_ipc::ReviewEstimateQuery {
            provider: None,
            session_id: sid("s"),
            target: Some(navak_ipc::ReviewDiff::Base),
            base: Some("abc".to_owned()),
            agent_a: Some(AgentKind::Claude),
            agent_b: Some(AgentKind::Codex),
            timeout_seconds: Some(60),
        }),
        Call::ReviewsStart(navak_ipc::StartReview {
            estimate_id: "e".to_owned(),
        }),
        Call::ReviewsGet(navak_ipc::ReviewRef { id: "r".to_owned() }),
        Call::ReviewsList(navak_ipc::ReviewsQuery {
            session_id: None,
            limit: Some(3),
        }),
        Call::ReviewsCancel(navak_ipc::ReviewRef { id: "r".to_owned() }),
        Call::OutboxList(navak_ipc::OutboxQuery {
            state: Some(navak_ipc::OutboxState::Pending),
            session_id: None,
            before: None,
            limit: Some(5),
        }),
        Call::OutboxGet(navak_ipc::OutboxRef { id: "o".to_owned() }),
        Call::OutboxDecide(navak_ipc::DecideOutbox {
            id: "o".to_owned(),
            decision: navak_ipc::OutboxDecision::Reject,
            operation_id: "op".to_owned(),
            expected_revision: None,
        }),
        Call::OutboxEdit(navak_ipc::EditOutbox {
            id: "o".to_owned(),
            text: "t".to_owned(),
            translation: Some("п".to_owned()),
        }),
        Call::HookCheck(navak_ipc::HookCheck {
            token: "t".to_owned(),
            tool_name: "Bash".to_owned(),
            tool_input: json!({"command": "git status"}),
            tool_use_id: Some("toolu_1".to_owned()),
            permission_mode: None,
            session_id: None,
        }),
        Call::ScheduleList,
        Call::ScheduleGet(navak_ipc::ScheduleTaskRef { id: 3 }),
        Call::ScheduleSave(navak_ipc::SaveScheduleTask {
            task: navak_ipc::TaskDraft {
                provider: None,
                id: Some(3),
                name: "n".to_owned(),
                description: Some("d".to_owned()),
                prompt: "p".to_owned(),
                cron: Some("*/15 * * * *".to_owned()),
                time_zone: "Europe/London".to_owned(),
                cwd: Some(r"C:\p".to_owned()),
                agent: AgentKind::Codex,
                model: Some("m".to_owned()),
                permission_mode: Some("plan".to_owned()),
                enabled: false,
                max_run_secs: Some(60),
                max_turns: Some(3),
                catch_up_days: Some(0),
            },
        }),
        Call::ScheduleDelete(navak_ipc::ScheduleTaskRef { id: 3 }),
        Call::ScheduleSetEnabled(navak_ipc::SetScheduleEnabled {
            id: 3,
            enabled: true,
        }),
        Call::ScheduleRunNow(navak_ipc::ScheduleTaskRef { id: 3 }),
        Call::ScheduleRuns(navak_ipc::ScheduleRunsQuery {
            task_id: Some(3),
            before: Some(10),
            limit: Some(5),
        }),
        Call::ScheduleImportPreview,
        Call::ScheduleImportPreviewSelected(navak_ipc::ImportSchedule {
            folders: vec!["daily".to_owned()],
        }),
        Call::ScheduleImport(navak_ipc::ImportSchedule {
            folders: vec!["daily".to_owned()],
        }),
        Call::SearchQuery(navak_ipc::SearchQuery {
            text: "ошибка".to_owned(),
            project: Some("C:/p".to_owned()),
            tool: Some("Bash".to_owned()),
            to: Some(1),
            offset: Some(20),
            ..navak_ipc::SearchQuery::default()
        }),
        Call::SearchStatus,
        Call::SearchRebuild,
        Call::LimitsGet,
        Call::RulesList,
        Call::RulesSave(navak_ipc::SaveRules {
            text: "version = 1
"
            .to_owned(),
        }),
        Call::RulesDelete(navak_ipc::DeleteRule { id: "r".to_owned() }),
        Call::RulesTest(Box::new(navak_ipc::TestRule {
            agent: AgentKind::Claude,
            tool: "Bash".to_owned(),
            input: json!({"command": "git status"}),
            session_id: None,
            project: None,
            lang: None,
        })),
        Call::EngineSubscribe,
        Call::EngineUnsubscribe,
        Call::OutboxRetry(navak_ipc::RetryOutbox {
            id: "o1".to_owned(),
            operation_id: "op".to_owned(),
            may_have_left_ok: true,
            expected_revision: None,
        }),
        Call::ProvidersList,
        Call::ArtifactLibrary(navak_ipc::ArtifactLibraryRequest::List {
            session_id: None,
            trash: false,
            offset: 0,
        }),
        Call::PreviewConfig(navak_ipc::PreviewConfigRequest {
            session_id: sid("s1"),
        }),
        Call::PreviewReview(navak_ipc::PreviewReviewRequest {
            session_id: sid("s1"),
            selection: "opaque".into(),
            operation_id: "attempt".into(),
        }),
        Call::PreviewServer(navak_ipc::PreviewServerRequest::Status {
            session_id: sid("s1"),
        }),
        Call::PreviewView(navak_ipc::PreviewViewRequest::Close { view_id: 1 }),
        Call::PreviewNavigate(navak_ipc::PreviewNavigateRequest {
            view_id: 1,
            action: navak_ipc::PreviewNavigateAction::Read,
        }),
        Call::PreviewTabs(navak_ipc::PreviewTabsRequest {
            view_id: 1,
            action: navak_ipc::PreviewTabAction::Read,
        }),
        Call::PreviewPick(navak_ipc::PreviewPickRequest {
            view_id: 1u64.try_into().unwrap(),
            tab: 1u32.try_into().unwrap(),
            ticket: 1u64.try_into().unwrap(),
            action: navak_ipc::PreviewPickAction::Read,
            retained: None,
        }),
        Call::PreviewRecord(navak_ipc::PreviewRecordRequest {
            view_id: 1u64.try_into().unwrap(),
            tab: 1u32.try_into().unwrap(),
            ticket: 1u64.try_into().unwrap(),
            action: navak_ipc::PreviewRecordAction::Start,
            frames: 0,
        }),
        Call::Dictate(navak_ipc::DictationRequest::Cancel {
            take: 1.try_into().unwrap(),
        }),
        Call::ArtifactPublication(navak_ipc::PublicationRequest::Status),
        Call::TelegramSettings(navak_ipc::TelegramSettings::Status),
        Call::SyncTheme(navak_ipc::ThemeExchange::default()),
        Call::ThemePeer(navak_ipc::ThemePeerRequest::Status),
        Call::DesktopRequestAccess(navak_ipc::DesktopAccessRequest {
            session_id: sid("s"),
            process_id: 101,
            level: navak_core::desktop::permissions::AccessLevel::View,
        }),
        Call::DesktopCardNext,
        Call::DesktopDecide(navak_ipc::DesktopDecision {
            id: "card".into(),
            revision: 2,
            session_id: sid("s"),
            level: None,
        }),
        Call::DesktopCheck(navak_ipc::DesktopCheck {
            session_id: sid("s"),
            target: "fixture".into(),
            action: navak_core::desktop::DesktopAction::Invoke,
        }),
        Call::DesktopSnapshot(navak_ipc::DesktopSnapshotRequest {
            session_id: sid("s"),
            target: "fixture".into(),
        }),
        Call::DesktopApps(navak_ipc::DesktopAppsRequest {
            session_id: sid("s"),
            after_pid: 7,
            include_titles: false,
        }),
        Call::DesktopGrant(navak_ipc::DesktopGrant {
            session_id: sid("s"),
            pending: "card".into(),
        }),
        Call::DesktopRevoke(navak_ipc::DesktopRevoke {
            session_id: sid("s"),
            target: "fixture".into(),
        }),
        Call::DesktopReload,
        Call::Plugins(navak_ipc::PluginRequest::List { after: None }),
        Call::DevicesList(navak_ipc::DeviceList::default()),
        Call::DevicesRevoke(navak_ipc::DeviceRef {
            id: "device".into(),
        }),
        Call::PairingOffer(navak_ipc::PairingOfferRequest {
            origin: "https://box.test".into(),
        }),
        Call::PairingList,
        Call::PairingConfirm(navak_ipc::PairingConfirm {
            id: "pair".into(),
            key_fingerprint: "printed".into(),
            check_code: "09".into(),
            scopes: vec![navak_ipc::PairingScope::Read],
        }),
        Call::PairingRefuse(navak_ipc::PairingRef { id: "pair".into() }),
        Call::ProvidersRefresh(navak_ipc::RefreshProviders::default()),
        Call::ProvidersSave(Box::new(save_draft())),
        Call::ProvidersSetKey(navak_ipc::SetProviderKey {
            id: pid("p-deepseek"),
            key: SecretValue::new("k"),
        }),
        Call::ProvidersClearKey(navak_ipc::ProviderRef {
            id: pid("p-deepseek"),
        }),
        Call::ProvidersDelete(navak_ipc::DeleteProvider {
            id: pid("p-deepseek"),
            confirm: true,
        }),
        Call::ProvidersTest(navak_ipc::ProviderTarget {
            id: None,
            draft: Some(Box::new(save_draft())),
        }),
        Call::ProvidersModels(navak_ipc::ProviderTarget {
            id: Some(pid("p-deepseek")),
            draft: None,
        }),
        Call::ProvidersSetDefault(navak_ipc::ProviderRef { id: pid("claude") }),
        Call::SessionsSetProvider(navak_ipc::SetSessionProvider {
            id: sid("s1"),
            provider: pid("p-deepseek"),
            model: None,
            confirm: true,
        }),
        Call::SkillsList(navak_ipc::ListSkills {
            cwd: Some(r"C:\w".to_owned()),
        }),
        Call::SkillsSetState(set_skill_state()),
        Call::SkillsSearch(navak_ipc::SearchSkills {
            query: "pdf".to_owned(),
        }),
        Call::SkillsPreview(preview_skill()),
        Call::SkillsInstall(install_skill()),
        Call::NotesList(navak_ipc::ListNotes {
            folder: Some("projects".to_owned()),
            offset: Some(10),
            limit: Some(5),
        }),
        Call::NotesSearch(navak_ipc::SearchNotes {
            query: "bread".to_owned(),
            limit: None,
        }),
        Call::NotesRead(navak_ipc::ReadNote {
            path: "a/B.md".to_owned(),
        }),
        Call::NotesCapture(capture_note()),
        Call::ResourcesKill(kill_process()),
        Call::RepliesStart(start_reply()),
        Call::RepliesAdvance(navak_ipc::AdvanceReply {
            reply_id: "r1".to_owned(),
            action: navak_ipc::ReplyAction::Approve {
                digest: "ab".to_owned(),
            },
        }),
        Call::RepliesGet(navak_ipc::ReplyRef {
            reply_id: "r1".to_owned(),
        }),
        Call::RepliesList(navak_ipc::ListReplies {
            session_id: Some(sid("s1")),
        }),
        Call::ResourcesSubscribe(navak_ipc::ResourcesSubscribe {
            interval_ms: Some(1000),
        }),
        Call::ResourcesUnsubscribe,
        Call::CompatStatus,
        Call::CompatCheck,
        Call::GhPrView(navak_ipc::GhPrView {
            session_id: sid("s1"),
            number: None,
        }),
        Call::GhPrCreate(navak_ipc::GhPrCreate {
            session_id: sid("s1"),
            title: "t".to_owned(),
            body: String::new(),
            base: Some("main".to_owned()),
            draft: false,
            title_from_commit: true,
        }),
        Call::GhPush(navak_ipc::GhPush {
            session_id: sid("s1"),
            remote: Some("origin".to_owned()),
            branch: None,
        }),
        Call::CodexConfigWrite(navak_ipc::CodexConfigWrite {
            edits: vec![navak_ipc::CodexConfigEdit {
                key_path: "mcp_servers.docs".to_owned(),
                value: json!({"url": "http://127.0.0.1:1/mcp"}),
                merge: navak_ipc::CodexMerge::Upsert,
            }],
        }),
        Call::InstructionsRead(navak_ipc::ReadInstructions {
            file: navak_ipc::InstructionsFile::ClaudeMd,
            place: navak_ipc::InstructionsPlace::Global,
        }),
        Call::InstructionsWrite(navak_ipc::WriteInstructions {
            file: navak_ipc::InstructionsFile::AgentsMd,
            place: navak_ipc::InstructionsPlace::Project {
                session_id: sid("s1"),
            },
            text: "# A\n".to_owned(),
            base: String::new(),
        }),
        Call::AgentsAcpCheck(navak_ipc::AcpAgentCheck {
            command: "opencode acp".to_owned(),
        }),
        Call::AgentsAcpAdd(navak_ipc::AcpAgentAdd {
            command: "opencode acp".to_owned(),
            name: None,
            allow_unguarded: true,
        }),
        Call::AgentsAcpRemove(navak_ipc::AcpAgentRemove {
            agent: AgentKind::parse("opencode").unwrap(),
        }),
    ]
}

// ----- added in protocol 1.41 -----

#[test]
fn an_acp_agent_should_travel_under_its_own_id_and_old_agent_lines_stay_the_same() {
    let opencode = AgentKind::parse("opencode").unwrap();
    let checked = navak_ipc::AcpChecked {
        name: Some("OpenCode".to_owned()),
        version: Some("1.19.6".to_owned()),
        images: true,
        resume: true,
        id: opencode,
        runs_unasked: true,
    };
    let info = navak_ipc::AgentInfo {
        agent: opencode,
        capabilities: AgentKind::Codex.capabilities(),
        cli_found: Some(true),
        cli_problem: None,
        name: Some("OpenCode".to_owned()),
        command: Some("opencode acp".to_owned()),
        unguarded: Some(true),
    };

    assert_eq!(
        to_value(&checked),
        json!({"name":"OpenCode","version":"1.19.6","images":true,"resume":true,"id":"opencode","runs_unasked":true})
    );
    // An engine that did not say is taken as one whose agent may run unasked.
    let silent: navak_ipc::AcpChecked = serde_json::from_value(json!({"id":"opencode"})).unwrap();
    assert!(silent.runs_unasked);
    assert_eq!(
        to_value(&info)["agent"],
        json!("opencode"),
        "the agent is its id as text"
    );
    let back: navak_ipc::AgentInfo = serde_json::from_value(to_value(&info)).unwrap();
    assert_eq!(back, info);
}

// ----- added in protocol 1.42 -----

#[test]
fn removing_an_acp_agent_and_its_unguarded_mark_should_match_the_golden_json() {
    let remove = Request {
        id: 7,
        call: Call::AgentsAcpRemove(navak_ipc::AcpAgentRemove {
            agent: AgentKind::parse("opencode").unwrap(),
        }),
    };
    assert_eq!(
        to_value(&remove),
        json!({"id":7,"method":"agents.acp_remove","params":{"agent":"opencode"}})
    );
    assert!(Reply::Flag(true).fits(&remove.call));
    // A 1.41 engine's line has no mark: unknown, never taken as allowed.
    let old: navak_ipc::AgentInfo = serde_json::from_value(json!({
        "agent":"opencode","capabilities":{},"name":"OpenCode"
    }))
    .unwrap();
    assert_eq!(old.unguarded, None);
    assert_eq!(
        navak_ipc::roles::access("agents.acp_remove"),
        navak_ipc::roles::Access::Owner
    );
}

// ----- added in protocol 1.43 -----

#[test]
fn importing_claude_codes_servers_should_match_the_golden_json() {
    let import = Request {
        id: 8,
        call: Call::McpImport(navak_ipc::McpImport {
            dry_run: true,
            claude_code: true,
            ..navak_ipc::McpImport::default()
        }),
    };
    assert_eq!(
        to_value(&import),
        json!({"id":8,"method":"mcp.import","params":{"dry_run":true,"claude_code":true}})
    );
    // The plain import's line is unchanged.
    let plain = Call::McpImport(navak_ipc::McpImport {
        dry_run: true,
        ..navak_ipc::McpImport::default()
    });
    assert_eq!(
        serde_json::to_value(&plain).unwrap()["params"],
        json!({"dry_run":true})
    );
    let summary = navak_ipc::McpImportSummary {
        dry_run: true,
        preview_token: Some("opaque-preview".into()),
        servers: vec![navak_ipc::McpImportedServer {
            name: name("fs-claude"),
            source_name: "fs".into(),
            origin: "~/.claude.json".into(),
            transport: "stdio".into(),
            profiles: vec!["all".into()],
            action: navak_ipc::McpImportAction::Renamed,
            secrets: vec!["FS_TOKEN".into()],
        }],
        not_imported: vec![navak_ipc::McpNotImported {
            name: "remote".into(),
            origin: "~/.claude.json".into(),
            reason: "OAuth".into(),
        }],
        profiles: vec!["claude-shop".into()],
        ..navak_ipc::McpImportSummary::default()
    };
    assert_eq!(
        to_value(&summary),
        json!({"dry_run":true,"preview_token":"opaque-preview","found":[],"added":[],"skipped":[],"secrets":[],"warnings":[],
               "servers":[{"name":"fs-claude","source_name":"fs","origin":"~/.claude.json",
                           "transport":"stdio","profiles":["all"],"action":"renamed",
                           "secrets":["FS_TOKEN"]}],
               "not_imported":[{"name":"remote","origin":"~/.claude.json","reason":"OAuth"}],
               "profiles":["claude-shop"]})
    );
    assert!(Reply::McpImport(summary).fits(&import.call));
    let apply = Call::McpImport(navak_ipc::McpImport {
        dry_run: false,
        claude_code: true,
        preview_token: Some("opaque-preview".into()),
        ..Default::default()
    });
    assert_eq!(
        to_value(&apply)["params"],
        json!({
            "dry_run": false, "claude_code": true, "preview_token": "opaque-preview"
        })
    );
    assert_eq!(
        navak_ipc::roles::access("mcp.import"),
        navak_ipc::roles::Access::Owner
    );
}

#[test]
fn every_call_should_round_trip_through_the_engine_parser() {
    for call in every_call() {
        let mut object = to_value(&Request {
            id: 1,
            call: call.clone(),
        });
        let params = object.as_object_mut().unwrap().remove("params");
        let method = object["method"].as_str().unwrap().to_owned();

        assert_eq!(Call::from_parts(&method, params).unwrap(), call, "{method}");
    }
}

#[test]
fn every_call_should_be_listed_in_methods() {
    let names: Vec<&str> = every_call().iter().map(Call::method).collect();

    assert_eq!(names, Call::METHODS);
}

#[test]
fn the_project_page_wire_is_only_available_on_linux() {
    assert_eq!(
        Call::METHODS.contains(&"projects.page"),
        cfg!(target_os = "linux")
    );
    #[cfg(not(target_os = "linux"))]
    assert_eq!(
        Call::from_parts("projects.page", Some(serde_json::json!({"limit":1})))
            .unwrap_err()
            .code,
        navak_ipc::ErrorCode::UnknownMethod
    );
    #[cfg(target_os = "linux")]
    {
        use navak_core::model::ProjectId;
        use navak_ipc::{ProjectPage, ProjectPageCursor, ProjectPageRequest};
        let cursor = ProjectPageCursor {
            after: ProjectId(7),
            through: ProjectId(99),
        };
        let call = Call::ProjectsPage(ProjectPageRequest {
            cursor: Some(cursor),
            limit: 8,
        });
        assert_eq!(
            serde_json::to_value(&call).unwrap(),
            serde_json::json!({"method":"projects.page","params":{"limit":8,"cursor":{"after":7,"through":99}}})
        );
        assert!(
            Reply::ProjectPage(ProjectPage {
                projects: vec![],
                next: None
            })
            .fits(&call)
        );
        assert!(!Reply::Projects(vec![]).fits(&call));
        assert!(
            navak_ipc::roles::check_method(
                &navak_ipc::roles::ClientRole::unchecked(),
                "projects.page"
            )
            .is_err()
        );
    }
}

#[test]
fn request_should_deserialize_from_its_json() {
    let request: Request =
        serde_json::from_str(r#"{"id":8,"method":"sessions.get","params":{"id":"s"}}"#).unwrap();

    assert_eq!(
        request,
        Request {
            id: 8,
            call: Call::SessionsGet(SessionRef { id: sid("s") })
        }
    );
}

#[test]
fn reply_fits_should_reject_a_result_of_another_method() {
    assert!(!Reply::Done.fits(&Call::EngineStatus));
}

// ----- added in protocol 1.2 -----

#[test]
fn queue_resume_request_should_match_the_golden_json() {
    let request = Request {
        id: 11,
        call: Call::QueueResume(SessionRef { id: sid("s1") }),
    };

    assert_eq!(
        to_value(&request),
        json!({"id":11,"method":"queue.resume","params":{"id":"s1"}})
    );
}

#[test]
fn sessions_runtime_should_match_the_golden_json() {
    let request = Request {
        id: 12,
        call: Call::SessionsRuntime(SessionRef { id: sid("s1") }),
    };
    let reply = Reply::SessionRuntime(SessionRuntime {
        session_id: sid("s1"),
        queue_paused: true,
        waiting_for_slot: false,
        outbox_unguarded: false,
        limit_paused: false,
        limit_hold: None,
    });

    assert_eq!(
        (
            to_value(&request),
            to_value(&Response::ok(12, &reply).unwrap())
        ),
        (
            json!({"id":12,"method":"sessions.runtime","params":{"id":"s1"}}),
            json!({"id":12,"result":{"session_id":"s1","queue_paused":true,"waiting_for_slot":false}})
        )
    );
}

#[test]
fn sessions_list_should_send_an_id_prefix_only_when_set() {
    let request = Request {
        id: 13,
        call: Call::SessionsList(ListSessions {
            id_prefix: Some("3fa8".to_owned()),
            limit: 10,
            ..ListSessions::default()
        }),
    };

    assert_eq!(
        to_value(&request),
        json!({"id":13,"method":"sessions.list","params":{"id_prefix":"3fa8","limit":10,"offset":0}})
    );
}

#[test]
fn session_page_should_omit_an_empty_runtime_and_list_a_set_one() {
    let empty = SessionPage {
        sessions: Vec::new(),
        total: 0,
        runtime: Vec::new(),
    };
    let set = SessionPage {
        runtime: vec![SessionRuntime {
            session_id: sid("s1"),
            queue_paused: false,
            waiting_for_slot: true,
            outbox_unguarded: false,
            limit_paused: false,
            limit_hold: None,
        }],
        ..empty.clone()
    };

    assert_eq!(
        (to_value(&empty), to_value(&set)),
        (
            json!({"sessions":[],"total":0}),
            json!({"sessions":[],"total":0,"runtime":[
                {"session_id":"s1","queue_paused":false,"waiting_for_slot":true}]})
        )
    );
}

#[test]
fn a_page_from_an_older_engine_should_read_with_no_runtime() {
    let page: SessionPage = serde_json::from_value(json!({"sessions":[],"total":3})).unwrap();

    assert!(page.runtime.is_empty());
}

#[test]
fn session_runtime_event_should_match_the_golden_json() {
    let event = Event::SessionRuntime {
        session_id: sid("s1"),
        queue_paused: true,
        waiting_for_slot: false,
        limit_paused: false,
        outbox_unguarded: false,
        limit_hold: None,
    };

    assert_eq!(
        to_value(&event),
        json!({"event":"session.runtime","data":{"session_id":"s1","queue_paused":true,"waiting_for_slot":false}})
    );
}

// ----- added in protocol 1.3 -----

#[test]
fn mcp_restart_request_should_match_the_golden_json() {
    let request = Request {
        id: 21,
        call: Call::McpRestart(McpServerRef { server: name("gh") }),
    };

    assert_eq!(
        to_value(&request),
        json!({"id":21,"method":"mcp.restart","params":{"server":"gh"}})
    );
}

#[test]
fn mcp_calls_should_fill_defaults_when_params_are_absent() {
    let call = Call::from_parts("mcp.calls", None).unwrap();

    assert_eq!(call, Call::McpCalls(McpCalls::default()));
}

#[test]
fn mcp_import_without_dry_run_should_be_rejected() {
    let err = Call::from_parts("mcp.import", Some(json!({}))).unwrap_err();

    assert_eq!(err.code, ErrorCode::BadRequest);
}

#[test]
fn mcp_secret_set_should_carry_the_value_as_a_plain_string() {
    let request = Request {
        id: 22,
        call: Call::McpSecretSet(McpSecretSet {
            server: name("gh"),
            name: "TOKEN".to_owned(),
            value: SecretValue::new("v1"),
            confirm: false,
        }),
    };

    assert_eq!(
        to_value(&request),
        json!({"id":22,"method":"mcp.secret.set","params":{"server":"gh","name":"TOKEN","value":"v1"}})
    );
}

#[test]
fn mcp_status_should_match_the_golden_json() {
    let reply = Reply::McpStatus(McpStatus {
        address: Some("http://127.0.0.1:5000".to_owned()),
        servers: vec![ServerStatus {
            name: name("gh"),
            state: ServerState::Stopped,
            policy: Policy::Exclusive,
            pid: None,
            tool_count: Some(3),
            in_flight: 0,
            queued: 1,
            restarts: 0,
            last_error: None,
            last_used_at: None,
            catalog_cached: true,
            lease_holder: Some("s1".to_owned()),
            queue: vec![QueuedCall {
                client: "s2".to_owned(),
                since: 7,
            }],
            next_attempt_at: None,
            calls: None,
            errors: None,
            last_error_at: None,
            memory: None,
        }],
        config_error: None,
        codex_unmanaged: Vec::new(),
    });

    assert_eq!(
        to_value(&Response::ok(23, &reply).unwrap()),
        json!({"id":23,"result":{"address":"http://127.0.0.1:5000","servers":[{
            "name":"gh","state":"stopped","policy":"exclusive","tool_count":3,
            "in_flight":0,"queued":1,"restarts":0,"catalog_cached":true,
            "lease_holder":"s1","queue":[{"client":"s2","since":7}]}]}})
    );
}

#[test]
fn codex_servers_outside_navak_should_be_a_count_per_session_in_mcp_status() {
    let reply = Reply::McpStatus(McpStatus {
        codex_unmanaged: vec![navak_ipc::CodexUnmanagedServers {
            session_id: navak_core::model::SessionId("s9".to_owned()),
            servers: 4,
        }],
        ..McpStatus::default()
    });

    let wire = to_value(&Response::ok(24, &reply).unwrap());
    // An engine without the field: an older reply still reads.
    let older: McpStatus = serde_json::from_value(json!({"servers": []})).unwrap();

    assert_eq!(
        wire,
        json!({"id":24,"result":{"servers":[],"codex_unmanaged":[{"session_id":"s9","servers":4}]}})
    );
    assert!(older.codex_unmanaged.is_empty());
}

#[test]
fn mcp_calls_reply_should_match_the_golden_json() {
    let reply = Reply::McpCalls(vec![CallRecord {
        at: 1,
        server: name("gh"),
        kind: CallKind::Tool,
        name: Some("echo".to_owned()),
        client: Some("s1".to_owned()),
        queue_ms: 2,
        duration_ms: 3,
        outcome: CallOutcome::Ok,
        error: None,
    }]);

    assert_eq!(
        to_value(&reply),
        json!([{"at":1,"server":"gh","kind":"tool","name":"echo","client":"s1",
                "queue_ms":2,"duration_ms":3,"outcome":"ok"}])
    );
}

#[test]
fn mcp_import_summary_should_hold_names_only() {
    let summary = McpImportSummary {
        dry_run: true,
        found: vec![name("gh")],
        added: vec![name("gh")],
        skipped: Vec::new(),
        secrets: vec![McpSecretName {
            server: name("gh"),
            name: "TOKEN".to_owned(),
        }],
        warnings: vec!["w".to_owned()],
        ..McpImportSummary::default()
    };

    assert_eq!(
        to_value(&summary),
        json!({"dry_run":true,"found":["gh"],"added":["gh"],"skipped":[],
               "secrets":[{"server":"gh","name":"TOKEN"}],"warnings":["w"]})
    );
}

#[test]
fn mcp_server_events_should_match_the_golden_json() {
    let state = Event::McpServerState {
        server: name("gh"),
        state: ServerState::Running,
    };
    let queue = Event::McpServerQueue {
        server: name("browser"),
        holder: Some("s1".to_owned()),
        queue: Vec::new(),
    };
    let catalog = Event::McpServerCatalog {
        server: name("gh"),
        tool_count: 4,
    };

    assert_eq!(
        (to_value(&state), to_value(&queue), to_value(&catalog)),
        (
            json!({"event":"mcp.server.state","data":{"server":"gh","state":"running"}}),
            json!({"event":"mcp.server.queue","data":{"server":"browser","holder":"s1","queue":[]}}),
            json!({"event":"mcp.server.catalog","data":{"server":"gh","tool_count":4}})
        )
    );
}

#[test]
fn an_mcp_event_should_reach_an_older_client_as_unknown() {
    let line = br#"{"event":"mcp.server.state","data":{"server":"gh","state":"some_new_state"}}"#;

    let parsed = ServerMessage::from_json(line).unwrap();

    assert!(matches!(parsed, ServerMessage::Event(Event::Unknown(_))));
}

#[test]
fn a_session_without_list_marks_should_serialize_as_in_1_3() {
    let event = Event::SessionUpdated {
        session: Box::new(navak_core::model::Session {
            provider: None,
            id: sid("s1"),
            agent: AgentKind::Claude,
            agent_session_id: None,
            project_id: ProjectId(1),
            cwd: r"C:\p".to_owned(),
            title: "t".to_owned(),
            state: SessionState::Asleep,
            class: navak_core::model::SessionClass::Interactive,
            origin: navak_core::model::SessionOrigin::Navak,
            model: None,
            effort: None,
            permission_mode: None,
            transcript_path: None,
            last_error: None,
            failure: None,
            created_at: 1,
            last_activity_at: 2,
            queued: 0,
            mcp_profile: None,
            custom_title: None,
            pinned: false,
            archived: false,
            unread_since: None,
            worktree: None,
            handoff_from: None,
        }),
        live_settings: None,
    };

    let value = to_value(&event);
    let session = value["data"]["session"].as_object().unwrap();

    assert_eq!(
        ["custom_title", "pinned", "archived", "unread_since"]
            .iter()
            .filter(|key| session.contains_key(**key))
            .count(),
        0
    );
}

#[test]
fn summary_changed_event_should_match_the_golden_json() {
    let event = Event::SummaryChanged {
        revision: 12,
        summary: Box::new(SessionSummary {
            provider: None,
            id: sid("s1"),
            agent: AgentKind::Claude,
            project_id: ProjectId(3),
            title: "Fix it".to_owned(),
            state: SessionState::Idle,
            attention: Some(Attention {
                reason: AttentionReason::TurnFinished,
                since: 40,
            }),
            pinned: true,
            archived: false,
            created_at: 1,
            last_activity_at: 40,
            preview: Some("Done".to_owned()),
        }),
    };

    assert_eq!(
        to_value(&event),
        json!({"event":"summary.changed","data":{"revision":12,"summary":{
            "id":"s1","agent":"claude","project_id":3,"title":"Fix it","state":"idle",
            "attention":{"reason":"turn_finished","since":40},"pinned":true,
            "created_at":1,"last_activity_at":40,"preview":"Done"}}})
    );
}

#[test]
fn summary_removed_and_reset_should_match_the_golden_json() {
    let removed = Event::SummaryRemoved {
        revision: 3,
        session_id: sid("s1"),
    };
    let reset = Event::SummaryReset { revision: 4 };

    assert_eq!(
        (to_value(&removed), to_value(&reset)),
        (
            json!({"event":"summary.removed","data":{"revision":3,"session_id":"s1"}}),
            json!({"event":"summary.reset","data":{"revision":4}})
        )
    );
}

#[test]
fn sessions_summaries_without_params_should_mean_the_active_view_by_activity() {
    let call = Call::from_parts("sessions.summaries", None).unwrap();

    assert_eq!(
        call,
        Call::SessionsSummaries(ListSummaries {
            view: SummaryView::Active,
            order: SummaryOrder::Activity,
            project_id: None,
            query: None,
            cursor: None,
            limit: DEFAULT_SUMMARY_LIMIT,
        })
    );
}

#[test]
fn summary_page_should_parse_from_its_json() {
    let line = json!({"summaries":[{"id":"s1","agent":"claude","project_id":1,"title":"t",
        "state":"asleep","attention":{"reason":"agent_question","since":5},
        "created_at":1,"last_activity_at":2}],"next_cursor":"a.2.s1","total":10,"revision":7});

    let page: SummaryPage = serde_json::from_value(line).unwrap();

    assert_eq!(
        (
            page.summaries[0]
                .attention
                .as_ref()
                .map(|a| a.reason.clone()),
            page.summaries[0].pinned,
            page.next_cursor.as_deref(),
            page.revision
        ),
        (
            Some(AttentionReason::Other("agent_question".to_owned())),
            false,
            Some("a.2.s1"),
            7
        )
    );
}

#[test]
fn sessions_list_should_send_the_archive_filter_only_when_set() {
    let without = to_value(&Call::SessionsList(ListSessions::default()));
    let with = to_value(&Call::SessionsList(ListSessions {
        archived: Some(false),
        ..ListSessions::default()
    }));

    assert_eq!(
        (
            without["params"].get("archived").is_none(),
            &with["params"]["archived"]
        ),
        (true, &json!(false))
    );
}

#[test]
fn composer_requests_should_match_the_golden_json() {
    let put = Request {
        id: 20,
        call: Call::AttachmentsPut(navak_ipc::PutAttachment {
            session_id: sid("s1"),
            path: Some(r"C:\shots\a.png".to_owned()),
            name: None,
            data: None,
            upload: None,
            offset: 0,
            last: true,
        }),
    };
    let send = Request {
        id: 21,
        call: Call::SessionsSend(SendMessage {
            id: sid("s1"),
            text: String::new(),
            steer: false,
            delivery: None,
            attachments: vec!["0f".repeat(16)],
            client_message_id: None,
            comments: Vec::new(),
        }),
    };

    assert_eq!(
        to_value(&put),
        json!({"id":20,"method":"attachments.put","params":{"session_id":"s1","path":"C:\\shots\\a.png","offset":0,"last":true}})
    );
    assert_eq!(
        to_value(&send),
        json!({"id":21,"method":"sessions.send","params":{"id":"s1","text":"","steer":false,"attachments":["0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f"]}})
    );
    assert_eq!(
        Call::from_parts("commands.list", Some(json!({"session_id":"s1"}))).unwrap(),
        Call::CommandsList(navak_ipc::CommandsQuery {
            session_id: Some(sid("s1")),
            cwd: None
        })
    );
    // A piece without `last` completes the file, like a one-piece upload.
    let Call::AttachmentsPut(piece) = Call::from_parts(
        "attachments.put",
        Some(json!({"session_id":"s1","name":"a.txt","data":"aGk="})),
    )
    .unwrap() else {
        panic!("not a put");
    };
    assert!(piece.last);
}

#[test]
fn composer_replies_and_event_should_match_the_golden_json() {
    use navak_core::model::{
        Attachment, AttachmentKind, CommandEntry, CommandKind, CommandSource, CommandsOrigin,
    };
    let list = Reply::Commands(navak_ipc::CommandList {
        origin: CommandsOrigin::Live,
        commands: vec![
            CommandEntry {
                name: "deploy".to_owned(),
                kind: CommandKind::Skill,
                description: Some("Ship it".to_owned()),
                argument_hint: Some("[env]".to_owned()),
                source: CommandSource::Project,
                terminal_only: false,
            },
            CommandEntry {
                name: "doctor".to_owned(),
                kind: CommandKind::Command,
                description: None,
                argument_hint: None,
                source: CommandSource::Agent,
                terminal_only: true,
            },
        ],
        capabilities: AgentKind::Claude.capabilities(),
    });
    let attachment = Reply::Attachment(Attachment {
        id: "0f".repeat(16),
        name: "a.png".to_owned(),
        kind: AttachmentKind::Image,
        media_type: "image/png".to_owned(),
        bytes: 70,
        width: Some(3),
        height: Some(2),
        pending: false,
    });
    let event = Event::SessionCommands {
        session_id: sid("s1"),
    };

    assert_eq!(
        to_value(&list),
        json!({"origin":"live","commands":[
            {"name":"deploy","kind":"skill","description":"Ship it","argument_hint":"[env]","source":"project"},
            {"name":"doctor","kind":"command","source":"agent","terminal_only":true}
        ],"capabilities":{"steer":true,"images":true,"files":true,"live_model_switch":true,"commands":true}})
    );
    assert_eq!(
        to_value(&attachment),
        json!({"id":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f","name":"a.png","kind":"image","media_type":"image/png","bytes":70,"width":3,"height":2})
    );
    assert_eq!(
        to_value(&event),
        json!({"event":"session.commands","data":{"session_id":"s1"}})
    );
    // What was checked live with Codex 0.173.0, and nothing more.
    assert_eq!(
        to_value(&AgentKind::Codex.capabilities()),
        json!({"steer":true,"images":true,"files":false,"live_model_switch":false,"commands":false})
    );
}

#[test]
fn rows_of_a_1_5_engine_should_read_with_empty_new_fields() {
    let item: navak_core::model::QueueItem = serde_json::from_value(json!({
        "id": 1, "session_id": "s", "position": 0, "text": "t", "status": "queued", "created_at": 1
    }))
    .unwrap();
    let info: navak_core::event::SessionInfo = serde_json::from_value(json!({
        "session_id": "s", "model": "m", "permission_mode": "default", "cwd": "c",
        "cli_version": "v", "tools": [], "mcp_servers": []
    }))
    .unwrap();
    let send = Call::from_parts("sessions.send", Some(json!({"id":"s","text":"t"}))).unwrap();

    assert!(item.attachments.is_empty());
    assert!(info.slash_commands.is_none() && info.skills.is_none());
    assert!(matches!(send, Call::SessionsSend(m) if m.attachments.is_empty()));
}

#[test]
fn a_1_5_client_should_read_new_rows_and_skip_the_new_event() {
    // The 1.5 shapes, copied: what an older client decodes into.
    #[derive(serde::Deserialize)]
    struct QueueItemV15 {
        text: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(tag = "event", content = "data")]
    enum EventV15 {
        #[serde(rename = "queue.changed")]
        QueueChanged {},
        #[serde(untagged)]
        Unknown(#[expect(dead_code, reason = "only the variant is checked")] Value),
    }
    let item = json!({
        "id": 1, "session_id": "s", "position": 0, "text": "t", "status": "queued",
        "created_at": 1, "attachments": [{"id": "a", "name": "n", "kind": "file",
        "media_type": "text/plain", "bytes": 1}]
    });

    let read: QueueItemV15 = serde_json::from_value(item).unwrap();
    let event: EventV15 = serde_json::from_value(to_value(&Event::SessionCommands {
        session_id: sid("s"),
    }))
    .unwrap();

    assert_eq!(read.text, "t");
    assert!(matches!(event, EventV15::Unknown(_)));
}

#[test]
fn queue_and_settings_shapes_should_match_the_golden_json() {
    let item: navak_core::model::QueueItem = serde_json::from_value(json!({
        "id": 1, "session_id": "s", "position": 0, "text": "t", "status": "sending",
        "created_at": 1, "delivery": "steer", "delivered_at": 2, "taken_at": 3
    }))
    .unwrap();
    let steer = Call::from_parts("queue.steer", Some(json!({"item_id": 1}))).unwrap();
    let configure = Call::from_parts(
        "sessions.configure",
        Some(json!({"id": "s", "model": "sonnet", "permission_mode": "plan"})),
    )
    .unwrap();
    let interrupt = Call::from_parts(
        "sessions.interrupt",
        Some(json!({"id": "s", "resume_queue": true})),
    )
    .unwrap();
    let send = Call::from_parts(
        "sessions.send",
        Some(json!({"id": "s", "text": "t", "delivery": "steer"})),
    )
    .unwrap();
    let applied = navak_core::model::SettingsApplied {
        model: Some(navak_core::model::SettingApplied::Now),
        mcp_profile: Some(navak_core::model::SettingApplied::NextStart),
        ..Default::default()
    };
    let event = Event::SessionInterrupt {
        session_id: sid("s"),
        state: navak_core::model::InterruptState::TimedOut,
    };
    let models = navak_ipc::ModelList {
        provider: None,
        agent: AgentKind::Claude,
        source: navak_ipc::ModelsSource::Cli,
        fetched_at: Some(5),
        note: None,
        models: vec![navak_core::model::ModelInfo {
            value: "haiku".to_owned(),
            display_name: Some("Haiku 5.5".to_owned()),
            resolved_model: Some("claude-haiku-5-5".to_owned()),
            description: None,
            effort_levels: vec!["low".to_owned(), "max".to_owned()],
        }],
    };

    assert_eq!(
        (
            item.delivery,
            item.delivered_at,
            item.taken_at,
            to_value(&item)["delivery"].clone()
        ),
        (
            navak_core::model::DeliveryMode::Steer,
            Some(2),
            Some(3),
            json!("steer")
        )
    );
    assert!(
        matches!(steer, Call::QueueSteer(navak_ipc::QueueItemRef { item_id }) if item_id == navak_core::model::QueueItemId(1))
    );
    assert!(matches!(configure, Call::SessionsConfigure(c)
        if c.settings.model.as_deref() == Some("sonnet")
            && c.settings.permission_mode.as_deref() == Some("plan")
            && c.settings.effort.is_none()));
    assert!(matches!(interrupt, Call::SessionsInterrupt(i) if i.resume_queue));
    assert!(matches!(send, Call::SessionsSend(m)
        if m.delivery == Some(navak_core::model::DeliveryMode::Steer) && !m.steer));
    assert_eq!(
        to_value(&applied),
        json!({"model":"now","mcp_profile":"next_start"})
    );
    assert_eq!(
        to_value(&event),
        json!({"event":"session.interrupt","data":{"session_id":"s","state":"timed_out"}})
    );
    assert_eq!(
        to_value(&models),
        json!({"agent":"claude","source":"cli","fetched_at":5,"models":[
            {"value":"haiku","display_name":"Haiku 5.5","resolved_model":"claude-haiku-5-5",
             "effort_levels":["low","max"]}
        ]})
    );
}

#[test]
fn rows_of_a_1_6_engine_should_read_as_waiting_for_the_turn() {
    let item: navak_core::model::QueueItem = serde_json::from_value(json!({
        "id": 1, "session_id": "s", "position": 0, "text": "t", "status": "queued", "created_at": 1
    }))
    .unwrap();
    let interrupt = Call::from_parts("sessions.interrupt", Some(json!({"id": "s"}))).unwrap();

    assert_eq!(
        (item.delivery, item.delivered_at, item.taken_at),
        (navak_core::model::DeliveryMode::AfterTurn, None, None)
    );
    assert!(matches!(interrupt, Call::SessionsInterrupt(i) if !i.resume_queue));
}

#[test]
fn a_1_6_client_should_read_new_rows_and_skip_the_new_event() {
    #[derive(serde::Deserialize)]
    struct QueueItemV16 {
        text: String,
        status: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(tag = "event", content = "data")]
    enum EventV16 {
        #[serde(rename = "queue.changed")]
        QueueChanged {},
        #[serde(untagged)]
        Unknown(#[expect(dead_code, reason = "only the variant is checked")] Value),
    }
    let item = json!({
        "id": 1, "session_id": "s", "position": 0, "text": "t", "status": "sending",
        "created_at": 1, "delivery": "steer", "delivered_at": 2, "taken_at": 3
    });

    let read: QueueItemV16 = serde_json::from_value(item).unwrap();
    let event: EventV16 = serde_json::from_value(to_value(&Event::SessionInterrupt {
        session_id: sid("s"),
        state: navak_core::model::InterruptState::Requested,
    }))
    .unwrap();

    assert_eq!((read.text.as_str(), read.status.as_str()), ("t", "sending"));
    assert!(matches!(event, EventV16::Unknown(_)));
}

// ----- protocol 1.8: requests of agents for the user -----

fn bash_request() -> PendingRequest {
    PendingRequest {
        id: RequestId("df3fee89".to_owned()),
        session_id: sid("s"),
        kind: RequestKind::Permission,
        tool_name: "Bash".to_owned(),
        display_name: Some("Bash".to_owned()),
        description: Some("Create probe file".to_owned()),
        tool_use_id: Some("toolu_01".to_owned()),
        input: json!({"command": "touch probe-file.txt"}),
        input_bytes: 35,
        suggestions: vec![navak_core::request::Suggestion::raw(
            json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"}),
        )],
        allowed_decisions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        opened_at: 1_700,
    }
}

#[test]
fn request_methods_should_match_the_golden_json() {
    let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
    answer.answers = Some(
        [
            ("Colour?".to_owned(), QuestionAnswer::One("Blue".to_owned())),
            (
                "Fruits?".to_owned(),
                QuestionAnswer::Many(vec!["Apple".to_owned(), "Pear".to_owned()]),
            ),
        ]
        .into_iter()
        .collect(),
    );
    let mut deny = RequestAnswer::new(RequestDecision::Deny);
    deny.message = Some("Not here.".to_owned());
    deny.suggestion = Some(0);

    let list = to_value(&Request {
        id: 30,
        call: Call::RequestsList(navak_ipc::RequestsQuery { session_id: None }),
    });
    let answered = to_value(&Request {
        id: 31,
        call: Call::RequestsAnswer(navak_ipc::AnswerRequest {
            request_id: RequestId("q1".to_owned()),
            answer,
            remember: None,
        }),
    });
    let denied = to_value(&Request {
        id: 32,
        call: Call::RequestsAnswer(navak_ipc::AnswerRequest {
            request_id: RequestId("r1".to_owned()),
            answer: deny,
            remember: None,
        }),
    });

    assert_eq!(
        list,
        json!({"id": 30, "method": "requests.list", "params": {}})
    );
    assert_eq!(
        answered,
        json!({"id": 31, "method": "requests.answer", "params": {"request_id": "q1",
            "decision": "allow_once", "answers": {"Colour?": "Blue", "Fruits?": ["Apple", "Pear"]}}})
    );
    assert_eq!(
        denied,
        json!({"id": 32, "method": "requests.answer", "params": {"request_id": "r1",
            "decision": "deny", "suggestion": 0, "message": "Not here."}})
    );
    for decision in ["allow_once", "allow_session", "deny", "cancel"] {
        let call = Call::from_parts(
            "requests.answer",
            Some(json!({"request_id": "r", "decision": decision})),
        );
        assert!(call.is_ok(), "{decision}");
    }
}

#[test]
fn request_events_and_list_should_match_the_golden_json() {
    let opened = to_value(&Event::RequestOpened {
        request: Box::new(bash_request()),
    });
    let closed = to_value(&Event::RequestClosed {
        session_id: sid("s"),
        request_id: RequestId("df3fee89".to_owned()),
        reason: RequestClosed::CancelledByAgent,
    });
    let list = to_value(&Reply::Requests(vec![bash_request()]));

    let request = json!({"id": "df3fee89", "session_id": "s", "kind": "permission",
        "tool_name": "Bash", "display_name": "Bash", "description": "Create probe file",
        "tool_use_id": "toolu_01", "input": {"command": "touch probe-file.txt"}, "input_bytes": 35,
        "suggestions": [{"type": "setMode", "mode": "acceptEdits", "destination": "session"}],
        "opened_at": 1700});
    assert_eq!(
        opened,
        json!({"event": "request.opened", "data": {"request": request}})
    );
    assert_eq!(
        closed,
        json!({"event": "request.closed", "data": {"session_id": "s",
            "request_id": "df3fee89", "reason": "cancelled_by_agent"}})
    );
    assert_eq!(list, json!([request]));
    let reasons: Vec<Value> = [
        RequestClosed::Answered,
        RequestClosed::TurnStopped,
        RequestClosed::ProcessEnded,
        RequestClosed::SessionDeleted,
    ]
    .iter()
    .map(to_value)
    .collect();
    assert_eq!(
        reasons,
        [
            json!("answered"),
            json!("turn_stopped"),
            json!("process_ended"),
            json!("session_deleted")
        ]
    );
    let later: RequestClosed = serde_json::from_value(json!("expired")).unwrap();
    assert_eq!(later, RequestClosed::Other);
}

#[test]
fn a_1_7_client_should_skip_request_events_and_see_the_session_wanting_attention() {
    // The shapes a 1.7 client reads: its event enum and attention reasons.
    #[derive(serde::Deserialize)]
    #[serde(tag = "event", content = "data")]
    enum EventV17 {
        #[serde(rename = "session.interrupt")]
        SessionInterrupt {},
        #[serde(untagged)]
        Unknown(#[expect(dead_code, reason = "only the variant is checked")] Value),
    }
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum ReasonV17 {
        TurnFinished,
        Failed,
        #[serde(untagged)]
        Other(String),
    }
    #[derive(serde::Deserialize)]
    struct AttentionV17 {
        reason: ReasonV17,
    }

    let opened: EventV17 = serde_json::from_value(to_value(&Event::RequestOpened {
        request: Box::new(bash_request()),
    }))
    .unwrap();
    let closed: EventV17 = serde_json::from_value(to_value(&Event::RequestClosed {
        session_id: sid("s"),
        request_id: RequestId("r".to_owned()),
        reason: RequestClosed::Answered,
    }))
    .unwrap();
    let attention: AttentionV17 = serde_json::from_value(to_value(&Attention {
        reason: AttentionReason::Permission,
        since: 5,
    }))
    .unwrap();

    assert!(matches!(opened, EventV17::Unknown(_)));
    assert!(matches!(closed, EventV17::Unknown(_)));
    assert_eq!(attention.reason, ReasonV17::Other("permission".to_owned()));
    assert_eq!(to_value(&AttentionReason::Question), json!("question"));
}

#[test]
fn a_1_8_client_should_read_task_results_and_skip_the_suggestion() {
    // The shapes a 1.8 client reads: its tool result without `tasks`, and
    // its event enum without `session.prompt_suggestion`.
    #[derive(Debug, serde::Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum AgentEventV18 {
        ToolResult {
            tool_use_id: String,
            content: String,
        },
    }
    #[derive(serde::Deserialize)]
    #[serde(tag = "event", content = "data")]
    enum EventV18 {
        #[serde(rename = "session.event")]
        SessionEvent { event: AgentEventV18, seq: u64 },
        #[serde(untagged)]
        Unknown(#[expect(dead_code, reason = "only the variant is checked")] Value),
    }
    let result = AgentEvent::ToolResult {
        tool_use_id: "t1".to_owned(),
        content: "Task #1 created successfully: Шаг".to_owned(),
        is_error: false,
        parent_tool_use_id: None,
        id: None,
        truncated: None,
        images: Vec::new(),
        tasks: Some(Box::new(navak_core::event::TaskReport {
            op: navak_core::event::TaskOp::Created,
            tasks: Vec::new(),
            omitted: 0,
        })),
        tool_kind: None,
    };

    let feed: EventV18 = serde_json::from_value(to_value(&Event::SessionEvent {
        session_id: sid("s"),
        event: result,
        seq: Some(4),
        at: None,
    }))
    .unwrap();
    let suggestion: EventV18 = serde_json::from_value(to_value(&Event::SessionPromptSuggestion {
        session_id: sid("s"),
        text: "next".to_owned(),
        turn_id: Some("r1".to_owned()),
    }))
    .unwrap();

    let EventV18::SessionEvent {
        event: AgentEventV18::ToolResult {
            tool_use_id,
            content,
        },
        seq,
    } = feed
    else {
        panic!("a 1.8 client lost the tool result");
    };
    assert_eq!(
        (tool_use_id.as_str(), content.as_str(), seq),
        ("t1", "Task #1 created successfully: Шаг", 4)
    );
    assert!(matches!(suggestion, EventV18::Unknown(_)));
}

#[test]
fn mcp_status_counters_and_memory_should_match_the_golden_json() {
    let server = json!({
        "name":"gh","state":"running","policy":"parallel","pid":42,
        "in_flight":0,"queued":0,"restarts":0,"catalog_cached":true,
        "calls":1000,"errors":3,"last_error_at":1_764_700_000_000_i64,
        "memory":{"processes":2,"working_set_bytes":30,"private_working_set_bytes":10,
                  "private_bytes":20,"cpu_time_ms":5}
    });

    let status: ServerStatus = serde_json::from_value(server.clone()).unwrap();

    assert_eq!(
        (status.calls, status.errors, status.last_error_at),
        (Some(1000), Some(3), Some(1_764_700_000_000))
    );
    assert_eq!(
        status.memory,
        Some(navak_core::model::ResourceTotals {
            processes: 2,
            working_set_bytes: 30,
            private_working_set_bytes: 10,
            private_bytes: 20,
            cpu_time_ms: 5,
        })
    );
    assert_eq!(to_value(&status), server);
}

#[test]
fn queue_list_should_keep_the_old_form_and_take_the_filter_from_1_13() {
    use navak_ipc::QueueRef;
    let old = Request {
        id: 42,
        call: Call::QueueList(QueueRef {
            session_id: sid("s1"),
            open_only: None,
        }),
    };
    let open = Request {
        id: 43,
        call: Call::QueueList(QueueRef {
            session_id: sid("s1"),
            open_only: Some(true),
        }),
    };
    let reply = Reply::QueueList(navak_ipc::QueueList {
        items: Vec::new(),
        truncated: true,
    });

    // A 1.12 client's request reads as before, and asks for the bare list.
    assert_eq!(
        to_value(&old),
        json!({"id":42,"method":"queue.list","params":{"session_id":"s1"}})
    );
    assert_eq!(
        to_value(&open),
        json!({"id":43,"method":"queue.list","params":{"session_id":"s1","open_only":true}})
    );
    assert_eq!(
        to_value(&Response::ok(43, &reply).unwrap()),
        json!({"id":43,"result":{"items":[],"truncated":true}})
    );
    assert!(Reply::QueueItems(Vec::new()).fits(&old.call));
    assert!(!reply.fits(&old.call));
    assert!(reply.fits(&open.call));
    assert!(!Reply::QueueItems(Vec::new()).fits(&open.call));
    assert_eq!(
        Call::from_parts(
            "queue.list",
            Some(json!({"session_id":"s1","open_only":true}))
        )
        .unwrap(),
        open.call
    );
    let read: navak_ipc::QueueList = serde_json::from_value(json!({"items":[]})).unwrap();
    assert!(!read.truncated);
}

#[test]
fn requests_input_should_match_the_golden_json() {
    let request = Request {
        id: 41,
        call: Call::RequestsInput(navak_ipc::RequestInputQuery {
            request_id: RequestId("df3f".to_owned()),
        }),
    };
    let reply = Reply::RequestInput(navak_ipc::RequestInput {
        request_id: RequestId("df3f".to_owned()),
        input: json!({"file_path": "big.txt", "content": "x"}),
        input_bytes: 40,
    });

    assert_eq!(
        to_value(&request),
        json!({"id":41,"method":"requests.input","params":{"request_id":"df3f"}})
    );
    assert_eq!(
        to_value(&Response::ok(41, &reply).unwrap()),
        json!({"id":41,"result":{"request_id":"df3f",
            "input":{"file_path":"big.txt","content":"x"},"input_bytes":40}})
    );
    assert!(reply.fits(&request.call));
    assert!(!Reply::Requests(Vec::new()).fits(&request.call));
    let read: navak_ipc::RequestInput = serde_json::from_value(json!({"request_id":"df3f",
        "input":{"file_path":"big.txt","content":"x"},"input_bytes":40}))
    .unwrap();
    assert_eq!(Reply::RequestInput(read), reply);
}

#[test]
fn sessions_kill_should_match_the_golden_json() {
    let request = Request {
        id: 40,
        call: Call::SessionsKill(SessionRef { id: sid("s1") }),
    };
    let reply = Reply::Killed(navak_core::model::KillOutcome::StartCancelled);

    assert_eq!(
        to_value(&request),
        json!({"id":40,"method":"sessions.kill","params":{"id":"s1"}})
    );
    assert_eq!(
        to_value(&Response::ok(40, &reply).unwrap()),
        json!({"id":40,"result":"start_cancelled"})
    );
    assert!(reply.fits(&request.call));
    assert!(!Reply::Done.fits(&request.call));
    for (outcome, word) in [
        (navak_core::model::KillOutcome::Killed, "killed"),
        (navak_core::model::KillOutcome::NotRunning, "not_running"),
    ] {
        assert_eq!(to_value(&outcome), json!(word));
    }
}

#[test]
fn resource_snapshot_1_11_should_match_the_golden_json() {
    use navak_core::model::{JobAccounting, ProcessInfo, ResourceTotals, SessionResources};
    let process = |pid, name: &str| ProcessInfo {
        pid,
        parent_pid: 1,
        name: name.to_owned(),
        working_set_bytes: 100,
        private_bytes: 200,
        private_working_set_bytes: Some(50),
        cpu_time_ms: Some(7),
        created_at: None,
    };
    let snapshot = navak_ipc::ResourceSnapshot {
        engine: process(10, "navak-engine.exe"),
        sessions: vec![SessionResources {
            session_id: sid("s1"),
            processes: vec![process(20, "claude.exe")],
            job: Some(JobAccounting {
                cpu_time_ms: 9,
                active_processes: 1,
                total_processes: 3,
            }),
        }],
        mcp: vec![navak_ipc::McpServerResources {
            server: name("gh"),
            processes: vec![process(30, "node.exe")],
        }],
        total: Some(ResourceTotals {
            processes: 3,
            working_set_bytes: 300,
            private_working_set_bytes: 150,
            private_bytes: 600,
            cpu_time_ms: 21,
        }),
        taken_at: Some(1_764_700_000_000),
        took_us: Some(14_000),
        system_processes: Some(600),
    };
    let proc_json = |pid, name: &str| {
        json!({
            "pid":pid,"parent_pid":1,"name":name,"working_set_bytes":100,"private_bytes":200,
            "private_working_set_bytes":50,"cpu_time_ms":7
        })
    };

    assert_eq!(
        to_value(&Reply::Resources(snapshot)),
        json!({
            "engine": proc_json(10, "navak-engine.exe"),
            "sessions":[{"session_id":"s1","processes":[proc_json(20, "claude.exe")],
                         "job":{"cpu_time_ms":9,"active_processes":1,"total_processes":3}}],
            "mcp":[{"server":"gh","processes":[proc_json(30, "node.exe")]}],
            "total":{"processes":3,"working_set_bytes":300,"private_working_set_bytes":150,
                     "private_bytes":600,"cpu_time_ms":21},
            "taken_at":1_764_700_000_000_i64,"took_us":14000,"system_processes":600
        })
    );
}

/// What a 1.10 client knows of the snapshot: the fields it had, which it must still find,
/// with everything new skipped.
#[derive(Debug, serde::Deserialize)]
struct SnapshotOf1_10 {
    engine: ProcessOf1_10,
    sessions: Vec<SessionOf1_10>,
}

#[derive(Debug, serde::Deserialize)]
struct ProcessOf1_10 {
    pid: u32,
    working_set_bytes: u64,
}

#[derive(Debug, serde::Deserialize)]
struct SessionOf1_10 {
    session_id: SessionId,
    processes: Vec<ProcessOf1_10>,
}

#[test]
fn a_1_10_client_should_read_the_1_11_snapshot_and_status() {
    let line = json!({
        "engine":{"pid":10,"parent_pid":1,"name":"navak-engine.exe","working_set_bytes":100,
                  "private_bytes":200,"private_working_set_bytes":50,"cpu_time_ms":7},
        "sessions":[{"session_id":"s1","job":{"cpu_time_ms":9,"active_processes":1,"total_processes":3},
                     "processes":[{"pid":20,"parent_pid":10,"name":"claude.exe","working_set_bytes":5,
                                   "private_bytes":6,"cpu_time_ms":1}]}],
        "mcp":[{"server":"gh","processes":[]}],
        "total":{"processes":2},"taken_at":1,"took_us":2,"system_processes":3
    });
    let status = json!({
        "name":"gh","state":"running","policy":"parallel","in_flight":0,"queued":0,
        "restarts":0,"catalog_cached":false,"calls":4,"errors":1,"last_error_at":9,
        "memory":{"processes":1,"working_set_bytes":5}
    });

    let old: SnapshotOf1_10 = serde_json::from_value(line).unwrap();
    // The 1.10 build of `ServerStatus` is this one without the new fields; unknown keys
    // were never refused, so the same type stands in for it.
    let server: ServerStatus = serde_json::from_value(status).unwrap();

    assert_eq!(
        (
            old.engine.pid,
            old.engine.working_set_bytes,
            old.sessions[0].session_id.as_str(),
            old.sessions[0].processes[0].pid,
            old.sessions[0].processes[0].working_set_bytes,
        ),
        (10, 100, "s1", 20, 5)
    );
    assert_eq!(server.state, ServerState::Running);
}

#[test]
fn a_repeatable_send_should_match_the_golden_json() {
    let request = Request {
        id: 41,
        call: Call::SessionsSend(SendMessage {
            id: sid("s1"),
            text: "hi".to_owned(),
            steer: false,
            delivery: Some(navak_core::model::DeliveryMode::AfterTurn),
            attachments: Vec::new(),
            client_message_id: Some("6a1f0c2e-3b4d".to_owned()),
            comments: Vec::new(),
        }),
    };
    let item = navak_core::model::QueueItem {
        id: navak_core::model::QueueItemId(7),
        session_id: sid("s1"),
        position: 0,
        text: "hi".to_owned(),
        status: navak_core::model::QueueStatus::Queued,
        created_at: 5,
        attachments: Vec::new(),
        delivery: navak_core::model::DeliveryMode::AfterTurn,
        delivered_at: None,
        taken_at: None,
    };
    let first = Reply::Sent(navak_ipc::SentItem {
        item: item.clone(),
        already_accepted: false,
    });
    let repeat = Reply::Sent(navak_ipc::SentItem {
        item: item.clone(),
        already_accepted: true,
    });

    assert_eq!(
        to_value(&request),
        json!({"id":41,"method":"sessions.send","params":{"id":"s1","text":"hi","steer":false,
               "delivery":"after_turn","client_message_id":"6a1f0c2e-3b4d"}})
    );
    // A first send answers exactly as before 1.12: the queue item alone.
    assert_eq!(to_value(&first), to_value(&Reply::QueueItem(item.clone())));
    let mut with_flag = to_value(&Reply::QueueItem(item.clone()));
    with_flag["already_accepted"] = json!(true);
    assert_eq!(to_value(&repeat), with_flag);
    // A 1.11 client reads the repeat's answer as the queue item it expects.
    let read: navak_core::model::QueueItem = serde_json::from_value(to_value(&repeat)).unwrap();
    assert_eq!(read, item);
    assert!(first.fits(&request.call) && Reply::QueueItem(item).fits(&request.call));
}

/// A session row for the 1.14 tests: stored under `plan`.
fn stored_session() -> navak_core::model::Session {
    navak_core::model::Session {
        provider: None,
        id: sid("s1"),
        agent: AgentKind::Claude,
        agent_session_id: None,
        project_id: ProjectId(1),
        cwd: r"C:\p".to_owned(),
        title: "t".to_owned(),
        state: SessionState::Idle,
        class: navak_core::model::SessionClass::Interactive,
        origin: navak_core::model::SessionOrigin::Navak,
        model: Some("opus".to_owned()),
        effort: None,
        permission_mode: Some("plan".to_owned()),
        transcript_path: None,
        last_error: None,
        failure: None,
        created_at: 1,
        last_activity_at: 2,
        queued: 0,
        mcp_profile: Some("work".to_owned()),
        custom_title: None,
        pinned: false,
        archived: false,
        unread_since: None,
        worktree: None,
        handoff_from: None,
    }
}

/// The live process still runs under `acceptEdits` and did not confirm it.
fn live_accept_edits() -> navak_ipc::LiveSettings {
    navak_ipc::LiveSettings {
        settings: navak_core::model::SessionSettings {
            model: Some("opus".to_owned()),
            effort: None,
            permission_mode: Some("acceptEdits".to_owned()),
            mcp_profile: Some("work".to_owned()),
        },
        unconfirmed: vec![navak_ipc::SettingName::PermissionMode],
    }
}

#[test]
fn session_view_should_be_the_session_with_live_settings_beside_it() {
    let reply = Reply::SessionView(Box::new(navak_ipc::SessionView {
        session: stored_session(),
        live_settings: Some(live_accept_edits()),
    }));

    let value = to_value(&Response::ok(1, &reply).unwrap());

    assert_eq!(
        (
            &value["result"]["permission_mode"],
            &value["result"]["live_settings"]
        ),
        (
            &json!("plan"),
            &json!({"model":"opus","permission_mode":"acceptEdits","mcp_profile":"work",
                "unconfirmed":["permission_mode"]})
        )
    );
}

#[test]
fn a_session_view_without_a_process_should_have_no_live_settings_key() {
    let reply = Reply::SessionView(Box::new(navak_ipc::SessionView {
        session: stored_session(),
        live_settings: None,
    }));

    let value = to_value(&reply);

    assert!(value.get("live_settings").is_none(), "{value}");
}

#[test]
fn an_older_client_should_read_a_session_view_as_a_session() {
    let value = to_value(&Reply::SessionView(Box::new(navak_ipc::SessionView {
        session: stored_session(),
        live_settings: Some(live_accept_edits()),
    })));

    let read: navak_core::model::Session = serde_json::from_value(value).unwrap();

    assert_eq!(read, stored_session());
}

#[test]
fn a_1_13_session_should_read_as_a_view_without_live_settings() {
    let value = to_value(&stored_session());

    let view: navak_ipc::SessionView = serde_json::from_value(value).unwrap();

    assert_eq!((view.session, view.live_settings), (stored_session(), None));
}

#[test]
fn session_updated_should_carry_live_settings_beside_the_session() {
    let event = Event::SessionUpdated {
        session: Box::new(stored_session()),
        live_settings: Some(live_accept_edits()),
    };

    let value = to_value(&event);
    let back: Event = serde_json::from_value(value.clone()).unwrap();

    assert_eq!(
        (&value["data"]["live_settings"]["permission_mode"], back),
        (&json!("acceptEdits"), event)
    );
}

#[test]
fn a_1_13_session_updated_should_read_without_live_settings() {
    let line = json!({"event":"session.updated","data":{"session":to_value(&stored_session())}});

    let event: Event = serde_json::from_value(line).unwrap();

    assert!(matches!(
        event,
        Event::SessionUpdated {
            live_settings: None,
            ..
        }
    ));
}

#[test]
fn an_unknown_setting_name_should_read_as_other() {
    let live: navak_ipc::LiveSettings =
        serde_json::from_value(json!({"unconfirmed":["sandbox"]})).unwrap();

    assert_eq!(live.unconfirmed, vec![navak_ipc::SettingName::Other]);
}

#[test]
fn prepare_update_should_match_the_golden_json() {
    let with_wait = Request {
        id: 7,
        call: Call::EnginePrepareUpdate(navak_ipc::PrepareUpdate {
            turn_wait_ms: Some(30_000),
        }),
    };
    let bare = Call::from_parts("engine.prepare_update", None).unwrap();

    assert_eq!(
        (to_value(&with_wait), bare),
        (
            json!({"id":7,"method":"engine.prepare_update","params":{"turn_wait_ms":30000}}),
            Call::EnginePrepareUpdate(navak_ipc::PrepareUpdate::default())
        )
    );
}

#[test]
fn update_ready_should_match_the_golden_json() {
    let ready = Reply::UpdateReady(navak_ipc::UpdateReady {
        interrupted: vec![sid("s1")],
        not_asleep: vec![sid("s2")],
    });
    let clean = Reply::UpdateReady(navak_ipc::UpdateReady::default());

    assert_eq!(
        (to_value(&ready), to_value(&clean)),
        (json!({"interrupted":["s1"],"not_asleep":["s2"]}), json!({}))
    );
}

#[test]
fn sessions_get_should_accept_both_the_bare_and_the_viewed_session() {
    let call = Call::SessionsGet(SessionRef { id: sid("s1") });
    let bare = Reply::Session(Box::new(stored_session()));
    let viewed = Reply::SessionView(Box::new(navak_ipc::SessionView {
        session: stored_session(),
        live_settings: None,
    }));

    assert!(bare.fits(&call) && viewed.fits(&call));
}

/// A Codex command call as the 1.15 engine sends it.
fn shell_call_started() -> AgentEvent {
    AgentEvent::ToolCallStarted {
        id: "c1".to_owned(),
        name: "commandExecution".to_owned(),
        parent_tool_use_id: None,
        tool_kind: Some(navak_core::event::ToolKind::Shell),
        canonical: Some(Box::new(navak_core::event::ToolInput {
            command: Some("cargo test".to_owned()),
            ..Default::default()
        })),
    }
}

#[test]
fn tool_kinds_and_shared_input_should_match_the_golden_json() {
    let edit = AgentEvent::AssistantMessage {
        blocks: vec![navak_core::event::ContentBlock::ToolUse {
            id: "f1".to_owned(),
            name: "fileChange".to_owned(),
            input: json!({"changes": []}),
            tool_kind: Some(navak_core::event::ToolKind::Edit),
            canonical: Some(Box::new(navak_core::event::ToolInput {
                file_path: Some(r"C:\w\a.rs".to_owned()),
                files: Some(2),
                ..Default::default()
            })),
        }],
        parent_tool_use_id: None,
        id: Some("f1".to_owned()),
        usage: None,
    };
    let result = AgentEvent::ToolResult {
        tool_use_id: "m1".to_owned(),
        content: "found".to_owned(),
        is_error: false,
        parent_tool_use_id: None,
        id: None,
        truncated: None,
        images: Vec::new(),
        tasks: None,
        tool_kind: Some(navak_core::event::ToolKind::Mcp),
    };

    assert_eq!(
        to_value(&shell_call_started()),
        json!({"kind":"tool_call_started","id":"c1","name":"commandExecution",
               "parent_tool_use_id":null,"tool_kind":"shell",
               "canonical":{"command":"cargo test"}})
    );
    assert_eq!(
        to_value(&edit),
        json!({"kind":"assistant_message","blocks":[{"type":"tool_use","id":"f1",
               "name":"fileChange","input":{"changes":[]},"tool_kind":"edit",
               "canonical":{"file_path":"C:\\w\\a.rs","files":2}}],
               "parent_tool_use_id":null,"id":"f1"})
    );
    assert_eq!(
        to_value(&result),
        json!({"kind":"tool_result","tool_use_id":"m1","content":"found","is_error":false,
               "parent_tool_use_id":null,"tool_kind":"mcp"})
    );
}

#[test]
fn every_tool_kind_should_have_its_wire_name() {
    use navak_core::event::ToolKind;
    let kinds = [
        ToolKind::Shell,
        ToolKind::Edit,
        ToolKind::Read,
        ToolKind::Search,
        ToolKind::Mcp,
        ToolKind::Web,
        ToolKind::Plan,
        ToolKind::Other,
    ];

    assert_eq!(
        to_value(&kinds),
        json!([
            "shell", "edit", "read", "search", "mcp", "web", "plan", "other"
        ])
    );
}

#[test]
fn a_1_14_client_should_read_a_tool_call_with_a_kind() {
    // The 1.14 shape, copied: what an older client decodes into.
    #[derive(Debug, serde::Deserialize, PartialEq)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum AgentEventV114 {
        ToolCallStarted {
            id: String,
            name: String,
            parent_tool_use_id: Option<String>,
        },
    }

    let read: AgentEventV114 = serde_json::from_value(to_value(&shell_call_started())).unwrap();

    assert_eq!(
        read,
        AgentEventV114::ToolCallStarted {
            id: "c1".to_owned(),
            name: "commandExecution".to_owned(),
            parent_tool_use_id: None
        }
    );
}

#[test]
fn a_tool_call_from_a_1_14_engine_should_read_without_a_kind() {
    let call: AgentEvent = serde_json::from_value(json!({
        "kind":"tool_call_started","id":"t1","name":"Bash","parent_tool_use_id":null
    }))
    .unwrap();
    let block: navak_core::event::ContentBlock = serde_json::from_value(json!({
        "type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}
    }))
    .unwrap();
    let result: AgentEvent = serde_json::from_value(json!({
        "kind":"tool_result","tool_use_id":"t1","content":"","is_error":false,
        "parent_tool_use_id":null
    }))
    .unwrap();

    assert!(matches!(
        call,
        AgentEvent::ToolCallStarted {
            tool_kind: None,
            canonical: None,
            ..
        }
    ));
    assert!(matches!(
        block,
        navak_core::event::ContentBlock::ToolUse {
            tool_kind: None,
            canonical: None,
            ..
        }
    ));
    assert!(matches!(
        result,
        AgentEvent::ToolResult {
            tool_kind: None,
            ..
        }
    ));
}

#[test]
fn a_kind_from_a_newer_engine_should_read_as_other() {
    let call: AgentEvent = serde_json::from_value(json!({
        "kind":"tool_call_started","id":"t1","name":"x","parent_tool_use_id":null,
        "tool_kind":"teleport"
    }))
    .unwrap();

    assert!(matches!(
        call,
        AgentEvent::ToolCallStarted {
            tool_kind: Some(navak_core::event::ToolKind::Other),
            ..
        }
    ));
}

#[test]
fn modes_list_should_match_the_golden_json() {
    use navak_core::model::{ModeDanger, ModeInfo};
    let request = Request {
        id: 30,
        call: Call::ModesList(navak_ipc::ModesQuery {
            agent: AgentKind::Codex,
        }),
    };
    let reply = Reply::Modes(navak_ipc::ModeList {
        agent: AgentKind::Codex,
        modes: vec![
            ModeInfo {
                name: "auto".to_owned(),
                description: "Writes inside the working folder".to_owned(),
                danger: ModeDanger::Elevated,
                default: true,
            },
            ModeInfo {
                name: "full-access".to_owned(),
                description: "No sandbox".to_owned(),
                danger: ModeDanger::Dangerous,
                default: false,
            },
        ],
    });

    assert_eq!(
        to_value(&request),
        json!({"id":30,"method":"modes.list","params":{"agent":"codex"}})
    );
    assert_eq!(
        to_value(&reply),
        json!({"agent":"codex","modes":[
            {"name":"auto","description":"Writes inside the working folder","danger":"elevated",
             "default":true},
            {"name":"full-access","description":"No sandbox","danger":"dangerous"}
        ]})
    );
    assert!(reply.fits(&request.call));
    // A level a newer engine names reads as unknown, which a client shows
    // like the most dangerous one.
    assert_eq!(
        serde_json::from_value::<ModeDanger>(json!("apocalyptic")).unwrap(),
        ModeDanger::Unknown
    );
}

#[test]
fn agent_availability_should_match_the_golden_json_and_read_from_a_1_14_engine() {
    let missing = navak_ipc::AgentInfo {
        agent: AgentKind::Codex,
        capabilities: AgentKind::Codex.capabilities(),
        cli_found: Some(false),
        cli_problem: Some(navak_ipc::CliProblem::NotFound),
        name: None,
        command: None,
        unguarded: None,
    };
    let found = navak_ipc::AgentInfo {
        agent: AgentKind::Claude,
        capabilities: AgentKind::Claude.capabilities(),
        cli_found: Some(true),
        cli_problem: None,
        name: None,
        command: None,
        unguarded: None,
    };

    let old: navak_ipc::AgentInfo = serde_json::from_value(json!({
        "agent":"claude","capabilities":{"steer":true}
    }))
    .unwrap();
    let newer: navak_ipc::AgentInfo = serde_json::from_value(json!({
        "agent":"codex","capabilities":{},"cli_found":false,"cli_problem":"too_old"
    }))
    .unwrap();

    assert_eq!(
        to_value(&missing),
        json!({"agent":"codex","capabilities":{"steer":true,"images":true,"files":false,
               "live_model_switch":false,"commands":false},
               "cli_found":false,"cli_problem":"not_found"})
    );
    assert_eq!(to_value(&found)["cli_found"], json!(true));
    assert!(to_value(&found).get("cli_problem").is_none());
    assert_eq!((old.cli_found, old.cli_problem), (None, None));
    assert_eq!(newer.cli_problem, Some(navak_ipc::CliProblem::Other));
}

#[test]
fn a_failure_code_should_match_the_golden_json_and_an_old_state_event_read_without_it() {
    use navak_core::model::FailureCode;
    let event = Event::SessionState {
        session_id: sid("s1"),
        state: SessionState::Failed,
        last_error: Some("Codex's Windows sandbox is not set up (status notConfigured)".to_owned()),
        failure: Some(FailureCode::CodexSandboxNotReady),
    };
    let mut session = stored_session();
    session.state = SessionState::Failed;
    session.last_error = Some("codex executable not found; looked in 3 places".to_owned());
    session.failure = Some(FailureCode::AgentNotFound);

    let old: Event = serde_json::from_value(json!({
        "event":"session.state","data":{"session_id":"s1","state":"failed","last_error":"boom"}
    }))
    .unwrap();
    let newer: FailureCode = serde_json::from_value(json!("disk_full")).unwrap();

    assert_eq!(
        to_value(&event),
        json!({"event":"session.state","data":{"session_id":"s1","state":"failed",
               "last_error":"Codex's Windows sandbox is not set up (status notConfigured)",
               "failure":"codex_sandbox_not_ready"}})
    );
    assert_eq!(to_value(&session)["failure"], json!("agent_not_found"));
    assert!(to_value(&stored_session()).get("failure").is_none());
    assert!(matches!(old, Event::SessionState { failure: None, .. }));
    assert_eq!(newer, FailureCode::Other);
}

// ----- added in protocol 1.17 -----

#[test]
fn worktree_requests_should_match_the_golden_json() {
    let create = Request {
        id: 40,
        call: Call::SessionsCreate(navak_ipc::CreateSession {
            session: navak_core::model::NewSession {
                provider: None,
                agent: AgentKind::Claude,
                cwd: r"C:\src\repo".to_owned(),
                title: None,
                class: navak_core::model::SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            },
            worktree: Some(navak_ipc::NewWorktree {
                slug: Some("fix-login".to_owned()),
                link_dirs: vec!["node_modules".to_owned()],
                ..Default::default()
            }),
        }),
    };
    let remove = Request {
        id: 41,
        call: Call::WorktreesRemove(navak_ipc::RemoveWorktree {
            path: r"C:\wt\ab12\repo".to_owned(),
            force: true,
            dry_run: false,
        }),
    };
    // A 1.16 client's parameters: no worktree.
    let old = Call::from_parts(
        "sessions.create",
        Some(
            json!({"agent":"claude","cwd":"C:\\p","title":null,"class":"interactive",
                    "model":null,"effort":null,"permission_mode":null}),
        ),
    )
    .unwrap();

    assert_eq!(
        to_value(&create),
        json!({"id":40,"method":"sessions.create","params":{
            "agent":"claude","cwd":"C:\\src\\repo","title":null,"class":"interactive",
            "model":null,"effort":null,"permission_mode":null,
            "worktree":{"slug":"fix-login","link_dirs":["node_modules"]}}})
    );
    assert_eq!(
        to_value(&remove),
        json!({"id":41,"method":"worktrees.remove","params":{
            "path":"C:\\wt\\ab12\\repo","force":true,"dry_run":false}})
    );
    assert!(matches!(
        old,
        Call::SessionsCreate(navak_ipc::CreateSession { worktree: None, .. })
    ));
}

#[test]
fn a_session_in_a_worktree_should_carry_it_and_an_old_one_should_not() {
    let mut session = stored_session();
    session.worktree = Some(navak_core::model::SessionWorktree {
        path: r"C:\wt\ab12\repo".to_owned(),
        repo: r"C:\src\repo".to_owned(),
        branch: "navak/ab12cd34-fix".to_owned(),
        base: "a".repeat(40),
    });
    let old = to_value(&stored_session());

    assert_eq!(
        to_value(&session)["worktree"],
        json!({"path":"C:\\wt\\ab12\\repo","repo":"C:\\src\\repo",
               "branch":"navak/ab12cd34-fix","base":"a".repeat(40)})
    );
    assert!(old.get("worktree").is_none());
    let read: navak_core::model::Session = serde_json::from_value(old).unwrap();
    assert_eq!(read.worktree, None);
}

#[test]
fn git_requests_should_match_the_golden_json() {
    let apply = Request {
        id: 42,
        call: Call::GitApply(navak_ipc::GitApply {
            session_id: sid("s1"),
            target: navak_ipc::DiffTarget::Unstaged,
            path: "src/a.rs".to_owned(),
            hunk: Some(0),
            revision: "00ff".to_owned(),
            action: navak_ipc::ApplyAction::Discard,
            confirmed: true,
        }),
    };
    let diff = Request {
        id: 43,
        call: Call::GitDiff(navak_ipc::GitDiffQuery {
            session_id: sid("s1"),
            target: navak_ipc::DiffTarget::Staged,
            base: None,
            untracked: None,
        }),
    };
    let send = Request {
        id: 44,
        call: Call::SessionsSend(SendMessage {
            id: sid("s1"),
            text: String::new(),
            steer: false,
            delivery: None,
            attachments: Vec::new(),
            client_message_id: None,
            comments: vec![navak_core::review::LineComment {
                path: "src/a.rs".to_owned(),
                line: 12,
                side: navak_core::review::LineSide::Old,
                quote: "let x = 1;".to_owned(),
                text: "why?".to_owned(),
            }],
        }),
    };

    assert_eq!(
        to_value(&apply),
        json!({"id":42,"method":"git.apply","params":{"session_id":"s1","path":"src/a.rs",
               "hunk":0,"revision":"00ff","action":"discard","confirmed":true}})
    );
    assert_eq!(
        to_value(&diff),
        json!({"id":43,"method":"git.diff","params":{"session_id":"s1","target":"staged"}})
    );
    assert_eq!(
        to_value(&send),
        json!({"id":44,"method":"sessions.send","params":{"id":"s1","text":"","steer":false,
               "comments":[{"path":"src/a.rs","line":12,"side":"old","quote":"let x = 1;",
                            "text":"why?"}]}})
    );
}

#[test]
fn git_replies_should_match_the_golden_json() {
    let diff = Reply::GitDiff(navak_ipc::GitDiff {
        target: navak_ipc::DiffTarget::Unstaged,
        base: None,
        files: vec![navak_ipc::GitFileDiff {
            path: "a.txt".to_owned(),
            old_path: None,
            status: navak_ipc::GitFileStatus::Modified,
            similarity: None,
            content: navak_ipc::GitContent::Text,
            hunks: vec![navak_ipc::GitHunk {
                id: "0123456789abcdef".to_owned(),
                old_start: 1,
                old_lines: 2,
                new_start: 1,
                new_lines: 2,
                section: String::new(),
                lines: vec![" a".to_owned(), "-b".to_owned(), "+B".to_owned()],
                crlf: false,
                no_newline: vec![2],
                mark: Some(navak_core::model::HunkMark::Accepted),
            }],
            truncated: false,
            revision: "r1".to_owned(),
        }],
        truncated: false,
    });
    let removal = Reply::WorktreeRemoval(Box::new(navak_ipc::WorktreeRemoval {
        outcome: navak_ipc::RemovalOutcome::NotClean,
        pending: Some(navak_ipc::PendingWork {
            changed: vec!["a.txt".to_owned()],
            changed_total: 1,
            ..Default::default()
        }),
        branch_kept: false,
        reason: None,
        stopped_sessions: Vec::new(),
    }));
    let changed = Response::error(
        3,
        RpcError::new(
            ErrorCode::Changed,
            "a.txt has changed since the diff was taken",
        ),
    );

    assert_eq!(
        to_value(&Response::ok(1, &diff).unwrap()),
        json!({"id":1,"result":{"target":"unstaged","truncated":false,"files":[{
            "path":"a.txt","status":"modified","content":"text","truncated":false,
            "revision":"r1","hunks":[{"id":"0123456789abcdef","old_start":1,"old_lines":2,
            "new_start":1,"new_lines":2,"lines":[" a","-b","+B"],"no_newline":[2],
            "mark":"accepted"}]}]}})
    );
    assert_eq!(
        to_value(&Response::ok(2, &removal).unwrap()),
        json!({"id":2,"result":{"outcome":"not_clean","branch_kept":false,"pending":{
            "changed":["a.txt"],"changed_total":1,"untracked":[],"untracked_total":0,
            "unpushed":[],"has_unique_commits":false}}})
    );
    assert_eq!(
        to_value(&changed),
        json!({"id":3,"error":{"code":"changed",
               "message":"a.txt has changed since the diff was taken"}})
    );
    for (code, text) in [
        (ErrorCode::ConfirmationRequired, "confirmation_required"),
        (ErrorCode::NotARepository, "not_a_repository"),
        (ErrorCode::GitFailed, "git_failed"),
    ] {
        assert_eq!(to_value(&code), json!(text));
    }
    assert!(diff.fits(&Call::GitDiff(navak_ipc::GitDiffQuery {
        session_id: sid("s1"),
        target: navak_ipc::DiffTarget::Unstaged,
        base: None,
        untracked: None,
    })));
    assert!(!removal.fits(&Call::WorktreesList));
}

#[test]
fn words_of_a_newer_engine_should_read_as_other() {
    let status: navak_ipc::GitFileStatus = serde_json::from_value(json!("exploded")).unwrap();
    let change: navak_ipc::GitChange = serde_json::from_value(json!("teleported")).unwrap();
    let outcome: navak_ipc::RemovalOutcome = serde_json::from_value(json!("archived")).unwrap();
    let skipped: navak_ipc::SkipReason = serde_json::from_value(json!("cursed")).unwrap();

    assert_eq!(
        (status, change, outcome, skipped),
        (
            navak_ipc::GitFileStatus::Other,
            navak_ipc::GitChange::Other,
            navak_ipc::RemovalOutcome::Other,
            navak_ipc::SkipReason::Other
        )
    );
}

// ----- added in protocol 1.18 -----

#[test]
fn files_requests_should_match_the_golden_json() {
    let list = Request {
        id: 50,
        call: Call::FilesList(navak_ipc::FilesList {
            session_id: sid("s1"),
            path: "src".to_owned(),
            cursor: None,
            limit: Some(100),
        }),
    };
    let read = Request {
        id: 51,
        call: Call::FilesRead(navak_ipc::FilesRead {
            session_id: sid("s1"),
            path: "src/main.rs".to_owned(),
            offset: Some(262_144),
            page_bytes: None,
        }),
    };
    let watch = Request {
        id: 52,
        call: Call::FilesWatch(navak_ipc::FilesWatch {
            session_id: sid("s1"),
            path: String::new(),
        }),
    };
    // A short hand-written request: the root, the first page.
    let short = Call::from_parts("files.list", Some(json!({"session_id":"s1"}))).unwrap();

    assert_eq!(
        to_value(&list),
        json!({"id":50,"method":"files.list","params":{"session_id":"s1","path":"src","limit":100}})
    );
    assert_eq!(
        to_value(&read),
        json!({"id":51,"method":"files.read","params":{
            "session_id":"s1","path":"src/main.rs","offset":262_144}})
    );
    assert_eq!(
        to_value(&watch),
        json!({"id":52,"method":"files.watch","params":{"session_id":"s1","path":""}})
    );
    assert_eq!(
        short,
        Call::FilesList(navak_ipc::FilesList {
            session_id: sid("s1"),
            path: String::new(),
            cursor: None,
            limit: None,
        })
    );
}

#[test]
fn files_replies_should_match_the_golden_json() {
    let listing = Reply::FileListing(navak_ipc::FileListing {
        root: r"C:\src\репо".to_owned(),
        path: String::new(),
        nodes: vec![
            navak_ipc::FileNode {
                name: "src".to_owned(),
                path: "src".to_owned(),
                kind: navak_ipc::FileKind::Dir,
                size: None,
                ignored: false,
                git: None,
                marks_inside: true,
            },
            navak_ipc::FileNode {
                name: "a.rs".to_owned(),
                path: "a.rs".to_owned(),
                kind: navak_ipc::FileKind::File,
                size: Some(7),
                ignored: false,
                git: Some(navak_ipc::FileMark::Untracked),
                marks_inside: false,
            },
            navak_ipc::FileNode {
                name: "node_modules".to_owned(),
                path: "node_modules".to_owned(),
                kind: navak_ipc::FileKind::DirLink,
                size: None,
                ignored: true,
                git: None,
                marks_inside: false,
            },
        ],
        next_cursor: Some("1:a.rs".to_owned()),
        total: 3,
        truncated: false,
        skipped: 0,
        git: true,
    });
    let text = Reply::FilePage(navak_ipc::FilePage {
        path: "a.rs".to_owned(),
        offset: 3,
        next_offset: None,
        len: 10,
        content: navak_ipc::FileContent::Text {
            encoding: navak_ipc::FileEncoding::Utf8Bom,
            text: "fn main".to_owned(),
            lossy: false,
        },
    });
    let binary = Reply::FilePage(navak_ipc::FilePage {
        path: "b.bin".to_owned(),
        offset: 0,
        next_offset: Some(3),
        len: 6,
        content: navak_ipc::FileContent::Binary {
            data: "AAEC".to_owned(),
        },
    });

    assert_eq!(
        to_value(&listing),
        json!({"root":"C:\\src\\репо","path":"","nodes":[
            {"name":"src","path":"src","kind":"dir","marks_inside":true},
            {"name":"a.rs","path":"a.rs","kind":"file","size":7,"git":"untracked"},
            {"name":"node_modules","path":"node_modules","kind":"dir_link","ignored":true}],
            "next_cursor":"1:a.rs","total":3,"truncated":false,"skipped":0,"git":true})
    );
    assert_eq!(
        to_value(&text),
        json!({"path":"a.rs","offset":3,"len":10,
               "content":{"kind":"text","encoding":"utf8_bom","text":"fn main"}})
    );
    assert_eq!(
        to_value(&binary),
        json!({"path":"b.bin","offset":0,"next_offset":3,"len":6,
               "content":{"kind":"binary","data":"AAEC"}})
    );
    // Words of a later version read as `other`.
    let later: navak_ipc::FileNode =
        serde_json::from_value(json!({"name":"x","path":"x","kind":"socket","git":"stashed"}))
            .unwrap();
    assert_eq!(
        (later.kind, later.git),
        (navak_ipc::FileKind::Other, Some(navak_ipc::FileMark::Other))
    );
}

#[test]
fn files_changed_should_match_the_golden_json_and_an_older_client_should_skip_it() {
    let names = Event::FilesChanged {
        session_id: sid("s1"),
        path: "src".to_owned(),
        names: vec!["a.rs".to_owned(), "b.rs".to_owned()],
        rescan: false,
    };
    let rescan = Event::FilesChanged {
        session_id: sid("s1"),
        path: String::new(),
        names: Vec::new(),
        rescan: true,
    };

    assert_eq!(
        to_value(&names),
        json!({"event":"files.changed","data":{"session_id":"s1","path":"src",
               "names":["a.rs","b.rs"],"rescan":false}})
    );
    assert_eq!(
        to_value(&rescan),
        json!({"event":"files.changed","data":{"session_id":"s1","path":"","rescan":true}})
    );
    assert_eq!(
        names.session_id(),
        None,
        "never sent through session subscriptions"
    );
    // What a 1.17 client sees: an event it does not know, kept as unknown.
    let unknown: Event =
        serde_json::from_value(json!({"event":"files.changed2","data":{}})).unwrap();
    assert!(matches!(unknown, Event::Unknown(_)));
}

#[test]
fn handoff_should_match_the_golden_json() {
    let preview = Request {
        id: 60,
        call: Call::SessionsHandoff(navak_ipc::HandoffSession {
            to_provider: None,
            id: sid("s1"),
            to_agent: AgentKind::Codex,
            mode: None,
            text: None,
            operation_id: None,
        }),
    };
    let create = Request {
        id: 61,
        call: Call::SessionsHandoff(navak_ipc::HandoffSession {
            to_provider: None,
            id: sid("s1"),
            to_agent: AgentKind::Codex,
            mode: Some(navak_ipc::HandoffMode::Create),
            text: Some("# Handoff".to_owned()),
            operation_id: Some("op-1".to_owned()),
        }),
    };
    let summary = Reply::HandoffPreview(navak_ipc::HandoffPreview {
        provider: None,
        from: sid("s1"),
        to_agent: AgentKind::Codex,
        text: "# Handoff".to_owned(),
        truncated: false,
        redacted: 2,
        history_path: Some(r"C:\h\a.jsonl".to_owned()),
        secret_like: false,
    });
    let mut session = stored_session();
    session.id = sid("s2");
    session.agent = AgentKind::Codex;
    session.handoff_from = Some(sid("s1"));

    assert_eq!(
        to_value(&preview),
        json!({"id":60,"method":"sessions.handoff","params":{"id":"s1","to_agent":"codex"}})
    );
    assert_eq!(
        to_value(&create),
        json!({"id":61,"method":"sessions.handoff","params":{"id":"s1","to_agent":"codex",
               "mode":"create","text":"# Handoff","operation_id":"op-1"}})
    );
    assert_eq!(
        to_value(&summary),
        json!({"from":"s1","to_agent":"codex","text":"# Handoff","truncated":false,
               "redacted":2,"history_path":"C:\\h\\a.jsonl"})
    );
    assert_eq!(to_value(&session)["handoff_from"], json!("s1"));
    // A session of 1.17 has no such field and reads without one.
    let old = to_value(&stored_session());
    assert!(old.get("handoff_from").is_none());
    let read: navak_core::model::Session = serde_json::from_value(old).unwrap();
    assert_eq!(read.handoff_from, None);
    // The reply's type follows the step.
    assert!(summary.fits(&preview.call));
    assert!(!summary.fits(&create.call));
}

#[test]
fn the_secret_warning_of_a_handoff_should_be_sent_only_when_set() {
    let mut preview: navak_ipc::HandoffPreview = serde_json::from_value(json!({
        "from":"s1","to_agent":"codex","text":"# Handoff"
    }))
    .unwrap();
    assert!(!preview.secret_like, "an older engine sends no warning");
    preview.secret_like = true;
    assert_eq!(to_value(&preview)["secret_like"], json!(true));
    preview.secret_like = false;
    assert!(to_value(&preview).get("secret_like").is_none());
}

// ----- added in protocol 1.19 -----

fn tid(id: &str) -> navak_ipc::TerminalId {
    navak_ipc::TerminalId(id.to_owned())
}

#[test]
fn terminal_requests_should_match_the_golden_json() {
    use navak_ipc::{
        OpenTerminal, ResizeTerminal, TerminalInput, TerminalRef, TerminalShell,
        TerminalSnapshotQuery, TerminalsQuery,
    };
    let calls = [
        Call::TerminalsOpen(OpenTerminal {
            session_id: sid("s1"),
            cols: 120,
            rows: 30,
            shell: Some(TerminalShell::Pwsh),
        }),
        Call::TerminalsInput(TerminalInput {
            id: tid("t1"),
            data: "dir\r\u{3}\u{1b}[A".to_owned(),
        }),
        Call::TerminalsResize(ResizeTerminal {
            id: tid("t1"),
            cols: 80,
            rows: 24,
        }),
        Call::TerminalsClose(TerminalRef { id: tid("t1") }),
        Call::TerminalsList(TerminalsQuery {
            session_id: Some(sid("s1")),
        }),
        Call::TerminalsSnapshot(TerminalSnapshotQuery {
            id: tid("t1"),
            history_start: None,
            history_count: Some(100),
            lines_start: None,
        }),
        Call::TerminalsSubscribe(TerminalRef { id: tid("t1") }),
        Call::TerminalsUnsubscribe(TerminalRef { id: tid("t1") }),
    ];
    let expected = [
        json!({"id":1,"method":"terminals.open","params":{"session_id":"s1","cols":120,"rows":30,"shell":"pwsh"}}),
        json!({"id":2,"method":"terminals.input","params":{"id":"t1","data":"dir\r\u{3}\u{1b}[A"}}),
        json!({"id":3,"method":"terminals.resize","params":{"id":"t1","cols":80,"rows":24}}),
        json!({"id":4,"method":"terminals.close","params":{"id":"t1"}}),
        json!({"id":5,"method":"terminals.list","params":{"session_id":"s1"}}),
        json!({"id":6,"method":"terminals.snapshot","params":{"id":"t1","history_count":100}}),
        json!({"id":7,"method":"terminals.subscribe","params":{"id":"t1"}}),
        json!({"id":8,"method":"terminals.unsubscribe","params":{"id":"t1"}}),
    ];

    for ((call, expected), id) in calls.iter().zip(&expected).zip(1..) {
        let request = Request {
            id,
            call: call.clone(),
        };
        assert_eq!(&to_value(&request), expected);
        assert!(Call::METHODS.contains(&call.method()));
    }
    // Short hand-written forms: every terminal, the default shell.
    assert_eq!(
        Call::from_parts("terminals.list", None).unwrap(),
        Call::TerminalsList(TerminalsQuery::default())
    );
    assert_eq!(
        Call::from_parts(
            "terminals.open",
            Some(json!({"session_id":"s1","cols":80,"rows":24}))
        )
        .unwrap(),
        Call::TerminalsOpen(OpenTerminal {
            session_id: sid("s1"),
            cols: 80,
            rows: 24,
            shell: None,
        })
    );
    // A shell of a later version reads as `other`, which the engine refuses.
    let later: OpenTerminal =
        serde_json::from_value(json!({"session_id":"s1","cols":80,"rows":24,"shell":"nushell"}))
            .unwrap();
    assert_eq!(later.shell, Some(TerminalShell::Other));
}

fn plain_line(text: &str, cols: u16) -> navak_ipc::TermLine {
    navak_ipc::TermLine {
        runs: vec![navak_ipc::TermRun {
            col: 0,
            width: cols,
            text: text.to_owned(),
            ..navak_ipc::TermRun::default()
        }],
        wrapped: false,
    }
}

#[test]
fn terminal_replies_should_match_the_golden_json() {
    use navak_ipc::{
        TermColor, TermCursor, TermLine, TermModes, TermRun, TerminalInfo, TerminalList,
        TerminalShell, TerminalSnapshot,
    };
    let info = TerminalInfo {
        id: tid("t1"),
        session_id: sid("s1"),
        shell: TerminalShell::Cmd,
        cols: 80,
        rows: 2,
        exit_code: None,
    };
    let list = Reply::Terminals(TerminalList {
        terminals: vec![TerminalInfo {
            exit_code: Some(0),
            ..info.clone()
        }],
        shells: vec![TerminalShell::Cmd, TerminalShell::Powershell],
    });
    let snapshot = Reply::TerminalSnapshot(Box::new(TerminalSnapshot {
        id: tid("t1"),
        seq: 7,
        cols: 4,
        rows: 2,
        lines: vec![
            TermLine {
                runs: vec![
                    TermRun {
                        col: 0,
                        width: 2,
                        text: "ok".to_owned(),
                        fg: Some(TermColor::Indexed(2)),
                        bold: true,
                        ..TermRun::default()
                    },
                    TermRun {
                        col: 2,
                        width: 2,
                        text: "中".to_owned(),
                        bg: Some(TermColor::Rgb([16, 32, 48])),
                        inverse: true,
                        ..TermRun::default()
                    },
                ],
                wrapped: true,
            },
            plain_line("    ", 4),
        ],
        lines_start: 0,
        lines_next: None,
        cursor: TermCursor {
            row: 1,
            col: 0,
            visible: true,
        },
        modes: TermModes {
            bracketed_paste: true,
            ..TermModes::default()
        },
        history_len: 1,
        history_start: 0,
        history: vec![plain_line("old ", 4)],
        exit_code: None,
    }));

    assert_eq!(
        to_value(&Reply::Terminal(info.clone())),
        json!({"id":"t1","session_id":"s1","shell":"cmd","cols":80,"rows":2})
    );
    assert_eq!(
        to_value(&list),
        json!({"terminals":[{"id":"t1","session_id":"s1","shell":"cmd","cols":80,"rows":2,"exit_code":0}],
               "shells":["cmd","powershell"]})
    );
    assert_eq!(
        to_value(&snapshot),
        json!({"id":"t1","seq":7,"cols":4,"rows":2,"lines":[
                {"runs":[{"col":0,"width":2,"text":"ok","fg":2,"bold":true},
                         {"col":2,"width":2,"text":"中","bg":[16,32,48],"inverse":true}],
                 "wrapped":true},
                {"runs":[{"col":0,"width":4,"text":"    "}]}],
               "cursor":{"row":1,"col":0,"visible":true},
               "modes":{"bracketed_paste":true},
               "history_len":1,"history_start":0,
               "history":[{"runs":[{"col":0,"width":4,"text":"old "}]}]})
    );
    // Both color forms read back.
    let back: TermRun =
        serde_json::from_value(json!({"col":0,"width":1,"text":"x","fg":[1,2,3],"bg":7})).unwrap();
    assert_eq!(
        (back.fg, back.bg),
        (Some(TermColor::Rgb([1, 2, 3])), Some(TermColor::Indexed(7)))
    );
    let open = Call::TerminalsOpen(navak_ipc::OpenTerminal {
        session_id: sid("s1"),
        cols: 80,
        rows: 24,
        shell: None,
    });
    assert!(Reply::Terminal(info).fits(&open));
    assert!(!list.fits(&open));
    assert!(
        Reply::Done.fits(&Call::TerminalsClose(navak_ipc::TerminalRef {
            id: tid("t1")
        }))
    );
    assert_eq!(to_value(&ErrorCode::LimitReached), json!("limit_reached"));
}

#[test]
fn terminal_events_should_match_the_golden_json_and_an_older_client_should_skip_them() {
    use navak_ipc::{TermCursor, TermModes, TermRow, TerminalOutput};
    let output = Event::TerminalOutput(Box::new(TerminalOutput {
        id: tid("t1"),
        session_id: sid("s1"),
        seq: 8,
        cols: 4,
        rows: 2,
        lines: vec![TermRow {
            row: 1,
            line: plain_line("C:\\>", 4),
        }],
        cursor: TermCursor {
            row: 1,
            col: 3,
            visible: true,
        },
        modes: TermModes::default(),
        history_len: 0,
        resync: false,
    }));
    let resync = Event::TerminalOutput(Box::new(TerminalOutput {
        id: tid("t1"),
        session_id: sid("s1"),
        seq: 9,
        cols: 4,
        rows: 2,
        lines: Vec::new(),
        cursor: TermCursor::default(),
        modes: TermModes::default(),
        history_len: 0,
        resync: true,
    }));
    let exited = Event::TerminalExited {
        id: tid("t1"),
        session_id: sid("s1"),
        code: 3,
    };

    assert_eq!(
        to_value(&output),
        json!({"event":"terminal.output","data":{"id":"t1","session_id":"s1","seq":8,"cols":4,"rows":2,
               "lines":[{"row":1,"line":{"runs":[{"col":0,"width":4,"text":"C:\\>"}]}}],
               "cursor":{"row":1,"col":3,"visible":true},"modes":{},"history_len":0}})
    );
    assert_eq!(
        to_value(&resync),
        json!({"event":"terminal.output","data":{"id":"t1","session_id":"s1","seq":9,"cols":4,"rows":2,
               "cursor":{"row":0,"col":0,"visible":false},"modes":{},"history_len":0,"resync":true}})
    );
    assert_eq!(
        to_value(&exited),
        json!({"event":"terminal.exited","data":{"id":"t1","session_id":"s1","code":3}})
    );
    for event in [&output, &exited] {
        assert_eq!(
            event.session_id(),
            None,
            "never sent through session subscriptions"
        );
        let line = serde_json::to_vec(event).unwrap();
        assert_eq!(
            navak_ipc::ServerMessage::from_json(&line).unwrap(),
            navak_ipc::ServerMessage::Event(event.clone())
        );
    }
    // What a 1.18 client sees: an event it does not know, kept as unknown.
    let unknown: Event =
        serde_json::from_value(json!({"event":"terminal.bell","data":{"id":"t1"}})).unwrap();
    assert!(matches!(unknown, Event::Unknown(_)));
}

// ----- added in protocol 1.20 -----

fn review_run() -> navak_ipc::ReviewRun {
    navak_ipc::ReviewRun {
        provider: None,
        id: "r1".to_owned(),
        session_id: sid("s1"),
        target: navak_ipc::ReviewDiff::Base,
        base: Some("abc123".to_owned()),
        agent_a: AgentKind::Claude,
        agent_b: AgentKind::Codex,
        state: navak_ipc::ReviewState::Partial,
        stage: navak_ipc::ReviewStage::Done,
        files: 2,
        diff_chars: 900,
        findings: 2,
        confirmed: 1,
        needs_check: 1,
        notes: vec![navak_ipc::ReviewNote {
            side: navak_ipc::ReviewSide::B,
            stage: navak_ipc::ReviewStage::Verify,
            kind: navak_ipc::NoteKind::TimedOut,
            count: 1,
        }],
        created_at: 10,
        finished_at: Some(20),
    }
}

#[test]
fn review_requests_should_match_the_golden_json() {
    use navak_ipc::{ReviewEstimateQuery, ReviewRef, ReviewsQuery, StartReview};
    let calls = [
        Call::ReviewsEstimate(ReviewEstimateQuery {
            provider: None,
            session_id: sid("s1"),
            target: Some(navak_ipc::ReviewDiff::Staged),
            base: None,
            agent_a: Some(AgentKind::Codex),
            agent_b: None,
            timeout_seconds: Some(300),
        }),
        Call::ReviewsStart(StartReview {
            estimate_id: "e1".to_owned(),
        }),
        Call::ReviewsGet(ReviewRef {
            id: "r1".to_owned(),
        }),
        Call::ReviewsList(ReviewsQuery {
            session_id: Some(sid("s1")),
            limit: Some(5),
        }),
        Call::ReviewsCancel(ReviewRef {
            id: "r1".to_owned(),
        }),
    ];
    let expected = [
        json!({"id":1,"method":"reviews.estimate","params":{"session_id":"s1","target":"staged",
               "agent_a":"codex","timeout_seconds":300}}),
        json!({"id":2,"method":"reviews.start","params":{"estimate_id":"e1"}}),
        json!({"id":3,"method":"reviews.get","params":{"id":"r1"}}),
        json!({"id":4,"method":"reviews.list","params":{"session_id":"s1","limit":5}}),
        json!({"id":5,"method":"reviews.cancel","params":{"id":"r1"}}),
    ];

    for ((call, expected), id) in calls.iter().zip(&expected).zip(1..) {
        let request = Request {
            id,
            call: call.clone(),
        };
        assert_eq!(&to_value(&request), expected);
        assert!(Call::METHODS.contains(&call.method()));
    }
    // Every parameter but the session is optional, and the list takes none.
    assert_eq!(
        Call::from_parts("reviews.list", None).unwrap(),
        Call::ReviewsList(ReviewsQuery::default())
    );
    assert_eq!(
        Call::from_parts("reviews.estimate", Some(json!({"session_id":"s1"}))).unwrap(),
        Call::ReviewsEstimate(ReviewEstimateQuery {
            provider: None,
            session_id: sid("s1"),
            target: None,
            base: None,
            agent_a: None,
            agent_b: None,
            timeout_seconds: None,
        })
    );
}

#[test]
fn review_replies_should_match_the_golden_json() {
    use navak_ipc::{
        FindingStatus, ReviewEstimate, ReviewFinding, ReviewList, ReviewReport, ReviewSide,
        ReviewStarted, Severity, Verdict,
    };
    let estimate = Reply::ReviewEstimate(ReviewEstimate {
        provider: None,
        estimate_id: "e1".to_owned(),
        session_id: sid("s1"),
        target: navak_ipc::ReviewDiff::Unstaged,
        base: None,
        agent_a: AgentKind::Claude,
        agent_b: AgentKind::Codex,
        files: 2,
        diff_chars: 900,
        turns: 3,
        approx_tokens: 7400,
        timeout_seconds: 900,
        redacted: 0,
        expires_at: 600_010,
    });
    let started = Reply::ReviewStarted(Box::new(ReviewStarted {
        run: review_run(),
        already_started: false,
    }));
    let report = Reply::ReviewReport(Box::new(ReviewReport {
        run: review_run(),
        findings: vec![
            ReviewFinding {
                id: "A1".to_owned(),
                side: ReviewSide::A,
                file: "src/lib.rs".to_owned(),
                line: 2,
                severity: Severity::High,
                scenario: "divides by zero".to_owned(),
                reproduce: "mean(&[])".to_owned(),
                verdict: Some(Verdict::Valid),
                evidence: Some("src/lib.rs:2".to_owned()),
                status: FindingStatus::Confirmed,
                needs_check: false,
            },
            ReviewFinding {
                id: "B1".to_owned(),
                side: ReviewSide::B,
                file: "src/lib.rs".to_owned(),
                line: 4,
                severity: Severity::Low,
                scenario: "s".to_owned(),
                reproduce: "r".to_owned(),
                verdict: None,
                evidence: None,
                status: FindingStatus::Unchecked,
                needs_check: true,
            },
        ],
    }));
    let run_json = json!({"id":"r1","session_id":"s1","target":"base","base":"abc123",
        "agent_a":"claude","agent_b":"codex","state":"partial","stage":"done","files":2,
        "diff_chars":900,"findings":2,"confirmed":1,"needs_check":1,
        "notes":[{"side":"b","stage":"verify","kind":"timed_out","count":1}],
        "created_at":10,"finished_at":20});

    assert_eq!(
        to_value(&estimate),
        json!({"estimate_id":"e1","session_id":"s1","target":"unstaged","agent_a":"claude",
               "agent_b":"codex","files":2,"diff_chars":900,"turns":3,"approx_tokens":7400,
               "timeout_seconds":900,"redacted":0,"expires_at":600_010})
    );
    assert_eq!(
        to_value(&started),
        json!({"run": run_json, "already_started": false})
    );
    assert_eq!(
        to_value(&report),
        json!({"run": run_json, "findings": [
            {"id":"A1","side":"a","file":"src/lib.rs","line":2,"severity":"high",
             "scenario":"divides by zero","reproduce":"mean(&[])","verdict":"VALID",
             "evidence":"src/lib.rs:2","status":"confirmed","needs_check":false},
            {"id":"B1","side":"b","file":"src/lib.rs","line":4,"severity":"low",
             "scenario":"s","reproduce":"r","status":"unchecked","needs_check":true}
        ]})
    );
    assert_eq!(
        to_value(&Reply::ReviewList(ReviewList {
            runs: vec![review_run()]
        })),
        json!({"runs": [run_json]})
    );
    assert_eq!(
        to_value(&Reply::ReviewRun(Box::new(review_run()))),
        run_json
    );
    // A later engine's words read as `other`, not as an error.
    let later: navak_ipc::ReviewRun = serde_json::from_value(json!({"id":"r1","session_id":"s1",
        "target":"unstaged","agent_a":"claude","agent_b":"codex","state":"queued",
        "stage":"rerun","files":1,"diff_chars":1,"created_at":1,
        "notes":[{"side":"a","stage":"find","kind":"rate_limited","count":1}]}))
    .unwrap();
    assert_eq!(
        (
            later.state,
            later.stage,
            later.notes[0].kind,
            later.findings
        ),
        (
            navak_ipc::ReviewState::Other,
            navak_ipc::ReviewStage::Other,
            navak_ipc::NoteKind::Other,
            0
        )
    );
    let get = Call::ReviewsGet(navak_ipc::ReviewRef {
        id: "r1".to_owned(),
    });
    assert!(report.fits(&get));
    assert!(!started.fits(&get));
}

#[test]
fn review_events_should_match_the_golden_json_and_an_older_client_should_skip_them() {
    let progress = Event::ReviewProgress(navak_ipc::ReviewProgress {
        run_id: "r1".to_owned(),
        session_id: sid("s1"),
        stage: navak_ipc::ReviewStage::VerifyAdded,
        findings: 3,
    });
    let done = Event::ReviewDone {
        run: Box::new(review_run()),
    };

    assert_eq!(
        to_value(&progress),
        json!({"event":"review.progress","data":{"run_id":"r1","session_id":"s1",
               "stage":"verify_added","findings":3}})
    );
    assert_eq!(to_value(&done)["event"], json!("review.done"));
    assert_eq!(to_value(&done)["data"]["run"]["id"], json!("r1"));
    assert_eq!(progress.session_id(), Some(&sid("s1")));
    assert_eq!(done.session_id(), Some(&sid("s1")));
    assert_eq!(
        (progress.name(), done.name()),
        ("review.progress", "review.done")
    );
    let back: Event = serde_json::from_value(to_value(&done)).unwrap();
    assert_eq!(back, done);
    // What a 1.19 client sees: an event it does not know, kept as unknown.
    let unknown: Event =
        serde_json::from_value(json!({"event":"review.paused","data":{"run_id":"r1"}})).unwrap();
    assert!(matches!(unknown, Event::Unknown(_)));
}

fn outbox_entry() -> navak_ipc::OutboxEntry {
    navak_ipc::OutboxEntry {
        id: "o1".to_owned(),
        session_id: sid("s1"),
        class: "git_push".to_owned(),
        recipient: "origin".to_owned(),
        text: "git push origin main".to_owned(),
        source: navak_ipc::TextSource::AgentFile,
        translation: Some("отправить main".to_owned()),
        idempotency_key: "req:7".to_owned(),
        cwd: Some(r"C:\p".to_owned()),
        state: navak_ipc::OutboxState::Failed,
        edited: true,
        revision: 2,
        failure: Some(navak_ipc::OutboxFailure::Interrupted),
        created_at: 10,
        decided_at: Some(20),
        finished_at: Some(30),
        result: Some(navak_ipc::OutboxResult {
            revision: 2,
            started_at: 25,
            duration_ms: 5,
            exit_code: Some(1),
            output_tail: "rejected".to_owned(),
            output_cut: false,
            check: navak_ipc::OutboxCheck::ExitCode,
            sent_id: None,
        }),
        mcp: None,
    }
}

fn outbox_entry_json() -> Value {
    json!({"id":"o1","session_id":"s1","class":"git_push","recipient":"origin",
           "text":"git push origin main","source":"agent_file","translation":"отправить main",
           "idempotency_key":"req:7","cwd":"C:\\p","state":"failed","edited":true,"revision":2,
           "failure":"interrupted",
           "created_at":10,"decided_at":20,"finished_at":30,
           "result":{"revision":2,"started_at":25,"duration_ms":5,"exit_code":1,
                     "output_tail":"rejected","output_cut":false,"check":"exit_code"}})
}

#[test]
fn outbox_requests_should_match_the_golden_json() {
    use navak_ipc::{DecideOutbox, EditOutbox, OutboxDecision, OutboxQuery, OutboxRef};
    let calls = [
        Call::OutboxList(OutboxQuery {
            state: Some(navak_ipc::OutboxState::Pending),
            session_id: Some(sid("s1")),
            before: Some(42),
            limit: Some(10),
        }),
        Call::OutboxGet(OutboxRef {
            id: "o1".to_owned(),
        }),
        Call::OutboxDecide(DecideOutbox {
            id: "o1".to_owned(),
            decision: OutboxDecision::Approve,
            operation_id: "op-1".to_owned(),
            expected_revision: Some(3),
        }),
        Call::OutboxDecide(DecideOutbox {
            id: "o1".to_owned(),
            decision: OutboxDecision::Reject,
            operation_id: "op-2".to_owned(),
            expected_revision: None,
        }),
        Call::OutboxEdit(EditOutbox {
            id: "o1".to_owned(),
            text: "новый текст".to_owned(),
            translation: None,
        }),
    ];
    let expected = [
        json!({"id":1,"method":"outbox.list","params":{"state":"pending","session_id":"s1",
               "before":42,"limit":10}}),
        json!({"id":2,"method":"outbox.get","params":{"id":"o1"}}),
        json!({"id":3,"method":"outbox.decide","params":{"id":"o1","decision":"approve",
               "operation_id":"op-1","expected_revision":3}}),
        json!({"id":4,"method":"outbox.decide","params":{"id":"o1","decision":"reject",
               "operation_id":"op-2"}}),
        json!({"id":5,"method":"outbox.edit","params":{"id":"o1","text":"новый текст"}}),
    ];

    for ((call, expected), id) in calls.iter().zip(&expected).zip(1..) {
        let request = Request {
            id,
            call: call.clone(),
        };
        assert_eq!(&to_value(&request), expected);
        assert!(Call::METHODS.contains(&call.method()));
        let back: Request = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(&back.call, call);
    }
    assert_eq!(
        Call::from_parts("outbox.list", None).unwrap(),
        Call::OutboxList(OutboxQuery::default())
    );
    // A decision without its operation id is refused: a repeated press must be
    // recognizable.
    assert!(
        Call::from_parts(
            "outbox.decide",
            Some(json!({"id":"o1","decision":"approve"}))
        )
        .is_err()
    );
    // Nothing outside the engine can create an entry.
    let outbox: Vec<_> = Call::METHODS
        .iter()
        .filter(|m| m.starts_with("outbox."))
        .collect();
    assert_eq!(
        outbox,
        [
            &"outbox.list",
            &"outbox.get",
            &"outbox.decide",
            &"outbox.edit",
            // A retry only carries out an entry the engine made and a person approved.
            &"outbox.retry"
        ]
    );
}

#[test]
fn outbox_replies_should_match_the_golden_json() {
    use navak_ipc::{
        OutboxActor, OutboxDecided, OutboxDetail, OutboxLogRecord, OutboxPage, OutboxState,
        OutboxStep,
    };
    let page = Reply::OutboxPage(OutboxPage {
        entries: vec![outbox_entry()],
        next_before: Some(7),
    });
    let detail = Reply::OutboxDetail(Box::new(OutboxDetail {
        entry: outbox_entry(),
        log: vec![
            OutboxLogRecord {
                at: 10,
                actor: OutboxActor::Engine,
                telegram_user_id: None,
                step: OutboxStep::Create,
                from: None,
                to: OutboxState::Pending,
            },
            OutboxLogRecord {
                at: 15,
                actor: OutboxActor::Telegram,
                telegram_user_id: Some(10001),
                step: OutboxStep::Postpone,
                from: Some(OutboxState::Pending),
                to: OutboxState::Pending,
            },
            OutboxLogRecord {
                at: 20,
                actor: OutboxActor::Owner,
                telegram_user_id: None,
                step: OutboxStep::Approve,
                from: Some(OutboxState::Pending),
                to: OutboxState::Approved,
            },
        ],
    }));
    let decided = Reply::OutboxDecided(Box::new(OutboxDecided {
        entry: outbox_entry(),
        already_done: true,
    }));
    let edited = Reply::OutboxEntry(Box::new(outbox_entry()));

    assert_eq!(
        to_value(&page),
        json!({"entries":[outbox_entry_json()],"next_before":7})
    );
    assert_eq!(
        to_value(&detail),
        json!({"entry": outbox_entry_json(), "log": [
            {"at":10,"actor":"engine","step":"create","to":"pending"},
            {"at":15,"actor":"telegram","telegram_user_id":10001,"step":"postpone","from":"pending","to":"pending"},
            {"at":20,"actor":"owner","step":"approve","from":"pending","to":"approved"}
        ]})
    );
    assert_eq!(
        to_value(&decided),
        json!({"entry": outbox_entry_json(), "already_done": true})
    );
    assert_eq!(to_value(&edited), outbox_entry_json());
    // The last page says nothing about a next one.
    assert_eq!(
        to_value(&Reply::OutboxPage(OutboxPage::default())),
        json!({"entries":[]})
    );
    // A waiting entry has no times or failure yet.
    let waiting: navak_ipc::OutboxEntry = serde_json::from_value(json!({"id":"o2",
        "session_id":"s1","class":"message","recipient":"a@example.invalid","text":"hi",
        "source":"owner","idempotency_key":"k","state":"pending","created_at":1}))
    .unwrap();
    assert_eq!(
        (
            waiting.edited,
            waiting.failure,
            waiting.translation,
            waiting.decided_at
        ),
        (false, None, None, None)
    );
    // A later engine's words read as `other`, not as an error.
    let later: navak_ipc::OutboxEntry = serde_json::from_value(json!({"id":"o3",
        "session_id":"s1","class":"message","recipient":"r","text":"t","source":"agent_chat",
        "idempotency_key":"k","state":"verifying","failure":"bounced","created_at":1}))
    .unwrap();
    assert_eq!(
        (later.state, later.source, later.failure),
        (
            OutboxState::Other,
            navak_ipc::TextSource::Other,
            Some(navak_ipc::OutboxFailure::Other)
        )
    );
    let get = Call::OutboxGet(navak_ipc::OutboxRef {
        id: "o1".to_owned(),
    });
    assert!(detail.fits(&get));
    assert!(!edited.fits(&get));
    assert!(page.fits(&Call::OutboxList(navak_ipc::OutboxQuery::default())));
}

#[test]
fn outbox_events_should_match_the_golden_json_and_an_older_client_should_skip_them() {
    let added = Event::OutboxAdded {
        entry: Box::new(outbox_entry()),
    };
    let changed = Event::OutboxChanged {
        entry: Box::new(outbox_entry()),
    };

    assert_eq!(
        to_value(&added),
        json!({"event":"outbox.added","data":{"entry": outbox_entry_json()}})
    );
    assert_eq!(
        to_value(&changed),
        json!({"event":"outbox.changed","data":{"entry": outbox_entry_json()}})
    );
    assert_eq!(
        (added.name(), changed.name()),
        ("outbox.added", "outbox.changed")
    );
    assert_eq!(added.session_id(), Some(&sid("s1")));
    assert_eq!(changed.session_id(), Some(&sid("s1")));
    let back: Event = serde_json::from_value(to_value(&changed)).unwrap();
    assert_eq!(back, changed);
    // What a 1.20 client sees: an event it does not know, kept as unknown.
    let unknown: Event =
        serde_json::from_value(json!({"event":"outbox.verified","data":{"id":"o1"}})).unwrap();
    assert!(matches!(unknown, Event::Unknown(_)));
}

#[test]
fn an_outbox_entry_of_a_1_21_engine_should_read_as_revision_0_without_a_folder() {
    let mut old = outbox_entry_json();
    let fields = old.as_object_mut().unwrap();
    fields.remove("revision");
    fields.remove("cwd");

    let read: navak_ipc::OutboxEntry = serde_json::from_value(old).unwrap();

    assert_eq!((read.revision, read.cwd), (0, None));
}

// ----- added in protocol 1.23 -----

#[test]
fn hook_check_should_match_the_golden_json() {
    let request = Request {
        id: 7,
        call: Call::HookCheck(navak_ipc::HookCheck {
            token: "tok".to_owned(),
            tool_name: "Bash".to_owned(),
            tool_input: json!({"command": "git push"}),
            tool_use_id: Some("toolu_1".to_owned()),
            permission_mode: Some("bypassPermissions".to_owned()),
            session_id: None,
        }),
    };
    let denied = Reply::HookVerdict(navak_ipc::HookVerdict::deny("held"));
    let passed = Reply::HookVerdict(navak_ipc::HookVerdict::pass());

    assert_eq!(
        to_value(&request),
        json!({"id":7,"method":"hook.check","params":{"token":"tok","tool_name":"Bash",
            "tool_input":{"command":"git push"},"tool_use_id":"toolu_1",
            "permission_mode":"bypassPermissions"}})
    );
    assert_eq!(
        to_value(&Response::ok(7, &denied).unwrap()),
        json!({"id":7,"result":{"decision":"deny","reason":"held"}})
    );
    assert_eq!(
        to_value(&Response::ok(7, &passed).unwrap()),
        json!({"id":7,"result":{"decision":"pass"}})
    );
    assert!(Call::METHODS.contains(&"hook.check"));
    let back = Call::from_parts(
        "hook.check",
        Some(json!({"token":"t","tool_name":"PowerShell"})),
    )
    .unwrap();
    assert!(
        matches!(back, Call::HookCheck(check) if check.tool_input.is_null() && check.session_id.is_none())
    );
    // Added in 1.33: the session the engine named for the process.
    let bound = Request {
        id: 8,
        call: Call::HookCheck(navak_ipc::HookCheck {
            token: "tok".to_owned(),
            tool_name: "Bash".to_owned(),
            tool_input: json!({"command": "ls"}),
            tool_use_id: None,
            permission_mode: None,
            session_id: Some(navak_core::model::SessionId("s-1".to_owned())),
        }),
    };
    assert_eq!(
        to_value(&bound),
        json!({"id":8,"method":"hook.check","params":{"token":"tok","tool_name":"Bash",
            "tool_input":{"command":"ls"},"session_id":"s-1"}})
    );
    // A decision of a newer engine is read, and a hook refuses it.
    let newer: navak_ipc::HookVerdict =
        serde_json::from_value(json!({"decision":"defer"})).unwrap();
    assert_eq!(newer.decision, navak_ipc::HookDecision::Other);
}

#[test]
fn an_unguarded_session_should_say_so_in_its_runtime_and_others_should_not() {
    let unguarded = SessionRuntime {
        session_id: sid("s1"),
        queue_paused: false,
        waiting_for_slot: false,
        outbox_unguarded: true,
        limit_paused: false,
        limit_hold: None,
    };

    assert_eq!(
        to_value(&unguarded),
        json!({"session_id":"s1","queue_paused":false,"waiting_for_slot":false,
               "outbox_unguarded":true})
    );
    // What a 1.22 engine sends reads as guarded.
    let old: SessionRuntime = serde_json::from_value(
        json!({"session_id":"s1","queue_paused":false,"waiting_for_slot":false}),
    )
    .unwrap();
    assert!(!old.outbox_unguarded);
}

#[test]
fn an_outbox_entry_without_a_result_should_read_and_a_later_check_should_read_as_other() {
    let mut old = outbox_entry_json();
    old.as_object_mut().unwrap().remove("result");
    let mut later = outbox_entry_json();
    later["result"]["check"] = json!("signed_receipt");
    later["failure"] = json!("timed_out");

    let read: navak_ipc::OutboxEntry = serde_json::from_value(old).unwrap();
    let later: navak_ipc::OutboxEntry = serde_json::from_value(later).unwrap();

    assert_eq!(read.result, None);
    assert_eq!(
        later.result.map(|r| r.check),
        Some(navak_ipc::OutboxCheck::Other)
    );
    assert_eq!(later.failure, Some(navak_ipc::OutboxFailure::TimedOut));
    // An entry without a result writes no `result` field, as a 1.22 engine before the
    // sender did.
    let mut none = outbox_entry();
    none.result = None;
    assert!(to_value(&none).get("result").is_none());
}

// ----- added in protocol 1.24 -----

fn scheduled_task() -> navak_ipc::ScheduledTask {
    navak_ipc::ScheduledTask {
        provider: None,
        id: 3,
        name: "report".to_owned(),
        description: None,
        prompt: "write it".to_owned(),
        cron: Some("0 9 * * 1-5".to_owned()),
        time_zone: "Asia/Yerevan".to_owned(),
        cwd: Some(r"C:\p".to_owned()),
        agent: AgentKind::Claude,
        model: None,
        permission_mode: None,
        enabled: true,
        max_run_secs: Some(600),
        max_turns: None,
        catch_up_days: 7,
        import_key: None,
        created_at: 1,
        updated_at: 2,
    }
}

#[test]
fn schedule_methods_should_match_the_golden_json() {
    let save = Request {
        id: 4,
        call: Call::ScheduleSave(navak_ipc::SaveScheduleTask {
            task: navak_ipc::TaskDraft {
                provider: None,
                id: None,
                name: "report".to_owned(),
                description: None,
                prompt: "write it".to_owned(),
                cron: Some("0 9 * * 1-5".to_owned()),
                time_zone: "Asia/Yerevan".to_owned(),
                cwd: Some(r"C:\p".to_owned()),
                agent: AgentKind::Claude,
                model: None,
                permission_mode: None,
                enabled: true,
                max_run_secs: Some(600),
                max_turns: None,
                catch_up_days: None,
            },
        }),
    };
    let view = Reply::ScheduleTask(Box::new(navak_ipc::ScheduleTaskView {
        task: scheduled_task(),
        when: Some(navak_ipc::ScheduleWhen {
            ru: "каждый будний день в 09:00".to_owned(),
            en: "every weekday at 09:00".to_owned(),
        }),
        next_run_at: Some(1_765_083_600_000),
        running: false,
        problem: None,
        last_run: None,
    }));

    assert_eq!(
        to_value(&save),
        json!({"id":4,"method":"schedule.save","params":{"task":{"name":"report",
            "prompt":"write it","cron":"0 9 * * 1-5","time_zone":"Asia/Yerevan","cwd":"C:\\p",
            "agent":"claude","enabled":true,"max_run_secs":600}}})
    );
    assert_eq!(
        to_value(&Response::ok(4, &view).unwrap()),
        json!({"id":4,"result":{"task":{"id":3,"name":"report","prompt":"write it",
            "cron":"0 9 * * 1-5","time_zone":"Asia/Yerevan","cwd":"C:\\p","agent":"claude",
            "enabled":true,"max_run_secs":600,"catch_up_days":7,"created_at":1,"updated_at":2},
            "when":{"ru":"каждый будний день в 09:00","en":"every weekday at 09:00"},
            "next_run_at":1_765_083_600_000_i64,"running":false}})
    );
    for (method, params) in [
        ("schedule.list", None),
        ("schedule.get", Some(json!({"id":3}))),
        ("schedule.delete", Some(json!({"id":3}))),
        (
            "schedule.set_enabled",
            Some(json!({"id":3,"enabled":false})),
        ),
        ("schedule.run_now", Some(json!({"id":3}))),
        ("schedule.runs", None),
        ("schedule.import_preview", None),
        (
            "schedule.import_preview_selected",
            Some(json!({"folders":["daily"]})),
        ),
        ("schedule.import", None),
    ] {
        assert!(Call::METHODS.contains(&method), "{method}");
        let call = Call::from_parts(method, params).unwrap();
        assert_eq!(call.method(), method);
    }
}

#[test]
fn schedule_events_should_match_the_golden_json_and_reach_every_listener() {
    let run = navak_ipc::ScheduleRun {
        id: 9,
        task_id: 3,
        slot: 1000,
        last_slot: Some(5000),
        slot_count: 5,
        status: navak_ipc::RunStatus::Skipped,
        reason: navak_ipc::RunReason::Missed,
        started_at: None,
        finished_at: Some(6000),
        session_id: None,
    };
    let event = Event::ScheduleRun {
        run: Box::new(run),
        next_run_at: None,
    };
    let deleted = Event::ScheduleChanged {
        task_id: 3,
        task: None,
    };

    assert_eq!(
        to_value(&event),
        json!({"event":"schedule.run","data":{"run":{"id":9,"task_id":3,"slot":1000,
            "last_slot":5000,"slot_count":5,"status":"skipped","reason":"missed",
            "finished_at":6000}}})
    );
    assert_eq!(
        to_value(&deleted),
        json!({"event":"schedule.changed","data":{"task_id":3}})
    );
    assert_eq!(
        (event.session_id(), deleted.name()),
        (None, "schedule.changed")
    );
    // A status and a reason of a later engine still read.
    let later: navak_ipc::ScheduleRun = serde_json::from_value(json!({"id":1,"task_id":1,
        "slot":1,"slot_count":1,"status":"paused","reason":"quota"}))
    .unwrap();
    assert_eq!(
        (later.status, later.reason),
        (navak_ipc::RunStatus::Other, navak_ipc::RunReason::Other)
    );
}

// ----- added in protocol 1.25 -----

#[test]
fn a_search_query_should_carry_only_the_filters_it_sets() {
    let call = Call::SearchQuery(navak_ipc::SearchQuery {
        text: "ошибка сборки".to_owned(),
        agent: Some(navak_core::model::AgentKind::Codex),
        from: Some(1_700_000_000_000),
        limit: Some(5),
        ..navak_ipc::SearchQuery::default()
    });

    assert_eq!(
        to_value(&call),
        json!({"method":"search.query","params":{"text":"ошибка сборки","agent":"codex",
               "from":1_700_000_000_000_i64,"limit":5}})
    );
    let back = Call::from_parts("search.query", Some(json!({"text":"x"}))).unwrap();
    assert_eq!(
        back,
        Call::SearchQuery(navak_ipc::SearchQuery {
            text: "x".to_owned(),
            ..navak_ipc::SearchQuery::default()
        })
    );
    for method in ["search.status", "search.rebuild"] {
        assert!(Call::METHODS.contains(&method));
        let call = Call::from_parts(method, None).unwrap();
        assert_eq!(call.method(), method);
        assert!(Reply::SearchStatus(navak_ipc::SearchStatus::default()).fits(&call));
    }
}

#[test]
fn search_results_should_round_trip_and_an_unknown_role_should_read_as_other() {
    let results = navak_ipc::SearchResults {
        total: 7,
        hits: vec![navak_ipc::SearchHit {
            agent: navak_core::model::AgentKind::Claude,
            agent_session_id: "abc".to_owned(),
            project: "C:/p".to_owned(),
            time: 1_700_000_000_000,
            role: navak_ipc::SearchRole::ToolOutput,
            tool: Some("Bash".to_owned()),
            position: 120,
            excerpt: "build failed".to_owned(),
            highlights: vec![navak_ipc::SearchHighlight { start: 6, end: 12 }],
            session_id: None,
        }],
        indexing: true,
    };

    let value = to_value(&Reply::SearchResults(results.clone()));
    assert_eq!(
        value,
        json!({"total":7,"indexing":true,"hits":[{"agent":"claude","agent_session_id":"abc",
               "project":"C:/p","time":1_700_000_000_000_i64,"role":"tool_output","tool":"Bash",
               "position":120,"excerpt":"build failed","highlights":[{"start":6,"end":12}]}]})
    );
    let back: navak_ipc::SearchResults = serde_json::from_value(value).unwrap();
    assert_eq!(back, results);
    let later: navak_ipc::SearchRole = serde_json::from_value(json!("reasoning")).unwrap();
    assert_eq!(later, navak_ipc::SearchRole::Other);
    let status: navak_ipc::SearchStatus = serde_json::from_value(json!({"enabled":false})).unwrap();
    assert_eq!(status, navak_ipc::SearchStatus::default());
}

// ----- added in protocol 1.26 -----

fn agent_limits() -> navak_ipc::AgentLimits {
    use navak_core::limits::{LimitSource, LimitState, LimitWindow};
    navak_ipc::AgentLimits {
        provider: None,
        agent: navak_core::model::AgentKind::Claude,
        profile: "default".to_owned(),
        state: LimitState::Paused,
        queue_held: true,
        resume_at: Some(1_700_000_060_000),
        windows: vec![navak_ipc::LimitWindowView {
            window: LimitWindow::FiveHour,
            used: Some(0.96),
            resets_at: Some(1_700_000_000),
            source: LimitSource::StreamEvent,
            received_at: 1_699_999_000_000,
            age_ms: 5_000,
            current: true,
            state: LimitState::Paused,
        }],
        rejection: None,
    }
}

#[test]
fn limits_get_should_match_the_golden_json() {
    let request = Request {
        id: 40,
        call: Call::LimitsGet,
    };
    let reply = Reply::Limits(Box::new(navak_ipc::LimitsView {
        now: 1_699_999_005_000,
        warn_percent: 80,
        pause_percent: 95,
        pause_queue: true,
        accounts: vec![agent_limits()],
    }));

    assert_eq!(
        (
            to_value(&request),
            to_value(&Response::ok(40, &reply).unwrap())
        ),
        (
            json!({"id":40,"method":"limits.get"}),
            json!({"id":40,"result":{"now":1_699_999_005_000_i64,"warn_percent":80,
                "pause_percent":95,"pause_queue":true,"accounts":[{"agent":"claude",
                "profile":"default","state":"paused","queue_held":true,
                "resume_at":1_700_000_060_000_i64,"windows":[{"window":"five_hour","used":0.96,
                "resets_at":1_700_000_000,"source":"stream_event",
                "received_at":1_699_999_000_000_i64,"age_ms":5000,"current":true,
                "state":"paused"}]}]}})
        )
    );
}

#[test]
fn limits_changed_should_match_the_golden_json_and_be_engine_wide() {
    let event = Event::LimitsChanged {
        limits: Box::new(navak_ipc::AgentLimits {
            windows: Vec::new(),
            resume_at: None,
            queue_held: false,
            state: navak_core::limits::LimitState::Warning,
            ..agent_limits()
        }),
    };

    assert_eq!(
        (to_value(&event), event.session_id()),
        (
            json!({"event":"limits.changed","data":{"limits":{"agent":"claude",
                "profile":"default","state":"warning","queue_held":false,"windows":[]}}}),
            None
        )
    );
}

#[test]
fn a_limit_pause_should_show_in_the_runtime_and_read_as_absent_from_older_engines() {
    let held = SessionRuntime {
        session_id: sid("s1"),
        queue_paused: false,
        waiting_for_slot: false,
        outbox_unguarded: false,
        limit_paused: true,
        limit_hold: None,
    };
    let event = Event::SessionRuntime {
        session_id: sid("s1"),
        queue_paused: true,
        waiting_for_slot: false,
        limit_paused: true,
        outbox_unguarded: false,
        limit_hold: None,
    };
    let old: SessionRuntime = serde_json::from_value(
        json!({"session_id":"s1","queue_paused":false,"waiting_for_slot":false}),
    )
    .unwrap();

    assert_eq!(
        (to_value(&held), to_value(&event), old.limit_paused),
        (
            json!({"session_id":"s1","queue_paused":false,"waiting_for_slot":false,
                   "limit_paused":true}),
            json!({"event":"session.runtime","data":{"session_id":"s1","queue_paused":true,
                   "waiting_for_slot":false,"limit_paused":true}}),
            false
        )
    );
}

// ----- added in protocol 1.27 -----

#[test]
fn rules_methods_should_match_the_golden_json() {
    let list = Reply::Rules(navak_ipc::RuleList {
        rules: vec![
            navak_ipc::RuleInfo {
                id: Some("outward-ask".to_owned()),
                action: Some("ask".to_owned()),
                origin: navak_ipc::RuleOrigin::Builtin,
                scope: Some("all".to_owned()),
                text: String::new(),
                problem: None,
            },
            navak_ipc::RuleInfo {
                id: Some("x".to_owned()),
                action: None,
                origin: navak_ipc::RuleOrigin::Owner,
                scope: None,
                text: "t".to_owned(),
                problem: Some("rule `x`: example 0 in `match` gives the wrong result".to_owned()),
            },
        ],
        file_problem: None,
    });
    let test = Request {
        id: 41,
        call: Call::RulesTest(Box::new(navak_ipc::TestRule {
            agent: AgentKind::Codex,
            tool: "commandExecution".to_owned(),
            input: json!({"command": "git push"}),
            session_id: Some(sid("s1")),
            project: None,
            lang: Some("ru".to_owned()),
        })),
    };
    let tested = Reply::RuleTest(navak_ipc::RuleTestResult {
        outcome: navak_ipc::RuleOutcome::Deny,
        rule_id: Some("no-push".to_owned()),
        class: Some("git_push".to_owned()),
        explanation: "e".to_owned(),
    });

    assert_eq!(
        (
            to_value(&Response::ok(40, &list).unwrap()),
            to_value(&test),
            to_value(&Response::ok(41, &tested).unwrap()),
        ),
        (
            json!({"id":40,"result":{"rules":[
                {"id":"outward-ask","action":"ask","origin":"builtin","scope":"all","text":""},
                {"id":"x","origin":"owner","text":"t",
                 "problem":"rule `x`: example 0 in `match` gives the wrong result"}]}}),
            json!({"id":41,"method":"rules.test","params":{"agent":"codex",
                "tool":"commandExecution","input":{"command":"git push"},"session_id":"s1",
                "lang":"ru"}}),
            json!({"id":41,"result":{"outcome":"deny","rule_id":"no-push","class":"git_push",
                "explanation":"e"}}),
        )
    );
}

#[test]
fn rules_changed_should_be_engine_wide_and_an_answer_may_remember() {
    let event = Event::RulesChanged {
        ids: vec!["a".to_owned()],
    };
    let answer = Request {
        id: 42,
        call: Call::RequestsAnswer(navak_ipc::AnswerRequest {
            request_id: RequestId("r1".to_owned()),
            answer: RequestAnswer::new(RequestDecision::AllowOnce),
            remember: Some(navak_ipc::RememberScope::Project),
        }),
    };
    let old: navak_ipc::AnswerRequest =
        serde_json::from_value(json!({"request_id":"r1","decision":"deny"})).unwrap();

    assert_eq!(
        (
            to_value(&event),
            event.session_id(),
            to_value(&answer),
            old.remember
        ),
        (
            json!({"event":"rules.changed","data":{"ids":["a"]}}),
            None,
            json!({"id":42,"method":"requests.answer","params":{"request_id":"r1",
                "decision":"allow_once","remember":"project"}}),
            None
        )
    );
}

// ----- added in protocol 1.28 -----

#[test]
fn engine_subscription_retry_and_conversation_filter_should_match_the_golden_json() {
    let requests = [
        Request {
            id: 50,
            call: Call::EngineSubscribe,
        },
        Request {
            id: 51,
            call: Call::EngineUnsubscribe,
        },
        Request {
            id: 52,
            call: Call::OutboxRetry(navak_ipc::RetryOutbox {
                id: "o1".to_owned(),
                operation_id: "press-1".to_owned(),
                may_have_left_ok: true,
                expected_revision: None,
            }),
        },
        Request {
            id: 53,
            call: Call::OutboxRetry(navak_ipc::RetryOutbox {
                id: "o1".to_owned(),
                operation_id: "press-2".to_owned(),
                may_have_left_ok: false,
                expected_revision: None,
            }),
        },
        Request {
            id: 54,
            call: Call::SessionsList(ListSessions {
                agent_session_id: Some("conv-1".to_owned()),
                ..ListSessions::default()
            }),
        },
    ];
    let golden = [
        json!({"id":50,"method":"engine.subscribe"}),
        json!({"id":51,"method":"engine.unsubscribe"}),
        json!({"id":52,"method":"outbox.retry","params":{"id":"o1","operation_id":"press-1",
            "may_have_left_ok":true}}),
        json!({"id":53,"method":"outbox.retry","params":{"id":"o1","operation_id":"press-2"}}),
        json!({"id":54,"method":"sessions.list","params":{"agent_session_id":"conv-1",
            "limit":100,"offset":0}}),
    ];
    for (request, golden) in requests.iter().zip(golden) {
        assert_eq!(to_value(request), golden);
        assert_eq!(&serde_json::from_value::<Request>(golden).unwrap(), request);
    }
    for method in ["engine.subscribe", "engine.unsubscribe", "outbox.retry"] {
        assert!(Call::METHODS.contains(&method), "{method}");
    }
    let retried = Reply::OutboxDecided(Box::new(navak_ipc::OutboxDecided {
        entry: outbox_entry(),
        already_done: false,
    }));
    assert!(retried.fits(&requests[2].call));
    assert!(Reply::Done.fits(&Call::EngineSubscribe));
    let step: navak_ipc::OutboxStep = serde_json::from_value(json!("retry")).unwrap();
    assert_eq!(step, navak_ipc::OutboxStep::Retry);
}

#[test]
fn session_runtime_should_carry_the_guard_and_the_limit_hold_and_read_without_them() {
    let hold = navak_ipc::LimitHold {
        agent: AgentKind::Codex,
        resume_at: Some(1_765_000_000_000),
    };
    let reply = SessionRuntime {
        session_id: sid("s1"),
        queue_paused: false,
        waiting_for_slot: false,
        outbox_unguarded: false,
        limit_paused: true,
        limit_hold: Some(hold),
    };
    let event = Event::SessionRuntime {
        session_id: sid("s1"),
        queue_paused: false,
        waiting_for_slot: false,
        limit_paused: true,
        outbox_unguarded: true,
        limit_hold: Some(navak_ipc::LimitHold {
            agent: AgentKind::Claude,
            resume_at: None,
        }),
    };
    let old = json!({"event":"session.runtime","data":{"session_id":"s1","queue_paused":true,
        "waiting_for_slot":false}});

    assert_eq!(
        to_value(&reply),
        json!({"session_id":"s1","queue_paused":false,"waiting_for_slot":false,
            "limit_paused":true,"limit_hold":{"agent":"codex","resume_at":1_765_000_000_000_i64}})
    );
    assert_eq!(
        to_value(&event),
        json!({"event":"session.runtime","data":{"session_id":"s1","queue_paused":false,
            "waiting_for_slot":false,"limit_paused":true,"outbox_unguarded":true,
            "limit_hold":{"agent":"claude"}}})
    );
    match serde_json::from_value::<Event>(old).unwrap() {
        Event::SessionRuntime {
            outbox_unguarded,
            limit_hold,
            ..
        } => assert_eq!((outbox_unguarded, limit_hold), (false, None)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_task_view_should_carry_its_last_run_and_a_run_event_the_next_start() {
    let run = navak_ipc::ScheduleRun {
        id: 9,
        task_id: 3,
        slot: 1000,
        last_slot: None,
        slot_count: 1,
        status: navak_ipc::RunStatus::Done,
        reason: navak_ipc::RunReason::OnTime,
        started_at: Some(1000),
        finished_at: Some(2000),
        session_id: Some(sid("s1")),
    };
    let view = navak_ipc::ScheduleTaskView {
        task: scheduled_task(),
        when: None,
        next_run_at: None,
        running: false,
        problem: None,
        last_run: Some(run.clone()),
    };
    let event = Event::ScheduleRun {
        run: Box::new(run),
        next_run_at: Some(86_401_000),
    };
    let old_view = {
        let mut value = to_value(&view);
        value.as_object_mut().unwrap().remove("last_run");
        value
    };
    let old_event = json!({"event":"schedule.run","data":{"run":to_value(&view.last_run)}});

    assert_eq!(
        to_value(&view)["last_run"],
        json!({"id":9,"task_id":3,"slot":1000,"slot_count":1,"status":"done","reason":"on_time",
            "started_at":1000,"finished_at":2000,"session_id":"s1"})
    );
    assert_eq!(to_value(&event)["data"]["next_run_at"], json!(86_401_000));
    assert_eq!(
        serde_json::from_value::<navak_ipc::ScheduleTaskView>(old_view)
            .unwrap()
            .last_run,
        None
    );
    match serde_json::from_value::<Event>(old_event).unwrap() {
        Event::ScheduleRun { next_run_at, .. } => assert_eq!(next_run_at, None),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_search_hit_should_name_its_navak_session_when_known() {
    let hit = json!({"agent":"claude","agent_session_id":"abc","project":"C:/p",
        "time":1,"role":"user","position":0,"excerpt":"x","highlights":[]});
    let mut with = hit.clone();
    with["session_id"] = json!("s1");

    let old: navak_ipc::SearchHit = serde_json::from_value(hit.clone()).unwrap();
    let new: navak_ipc::SearchHit = serde_json::from_value(with.clone()).unwrap();

    assert_eq!(old.session_id, None);
    assert_eq!(new.session_id, Some(sid("s1")));
    assert_eq!(to_value(&new), with);
    assert_eq!(to_value(&old), hit);
}

#[test]
fn the_engine_wide_events_should_be_the_outbox_limits_schedule_rules_notices_and_mcp() {
    let wide = Event::OutboxChanged {
        entry: Box::new(outbox_entry()),
    };
    let session = Event::QueueChanged {
        transition: None,
        session_id: sid("s1"),
    };
    let list = Event::SummaryReset { revision: 1 };
    let rules = Event::RulesChanged { ids: Vec::new() };

    assert!(wide.is_engine_wide() && rules.is_engine_wide());
    assert!(!session.is_engine_wide() && !list.is_engine_wide());
}

// ----- added in protocol 1.29 -----

#[test]
fn an_mcp_outbox_entry_should_match_the_golden_json_and_read_from_an_older_engine() {
    let mut entry = outbox_entry();
    entry.class = "message".to_owned();
    entry.cwd = None;
    entry.text = "{\n  \"to\": \"a@b.c\"\n}".to_owned();
    entry.failure = Some(navak_ipc::OutboxFailure::OutcomeUnknown);
    entry.mcp = Some(navak_ipc::OutboxMcp {
        server: "mail".to_owned(),
        tool: "send_email".to_owned(),
    });
    if let Some(result) = entry.result.as_mut() {
        result.exit_code = None;
        result.check = navak_ipc::OutboxCheck::ServerId;
        result.sent_id = Some("<m1@x>".to_owned());
    }

    let value = to_value(&entry);

    assert_eq!(value["mcp"], json!({"server":"mail","tool":"send_email"}));
    assert_eq!(value["failure"], json!("outcome_unknown"));
    assert_eq!(value["result"]["check"], json!("server_id"));
    assert_eq!(value["result"]["sent_id"], json!("<m1@x>"));
    assert_eq!(
        serde_json::from_value::<navak_ipc::OutboxEntry>(value).unwrap(),
        entry
    );
    // A 1.28 engine sends neither `mcp` nor `sent_id`, and an entry without them says so.
    let old: navak_ipc::OutboxEntry = serde_json::from_value(outbox_entry_json()).unwrap();
    assert_eq!(to_value(&old), outbox_entry_json());
    assert_eq!((old.mcp, old.result.unwrap().sent_id), (None, None));
    for (word, failure) in [
        ("tool_changed", navak_ipc::OutboxFailure::ToolChanged),
        (
            "server_unavailable",
            navak_ipc::OutboxFailure::ServerUnavailable,
        ),
        ("outcome_unknown", navak_ipc::OutboxFailure::OutcomeUnknown),
    ] {
        assert_eq!(to_value(&failure), json!(word));
    }
    assert_eq!(
        to_value(&navak_ipc::OutboxCheck::ToolResult),
        json!("tool_result")
    );
}

// ----- changed in protocol 1.32 -----

#[test]
fn account_profiles_should_be_gone_and_their_fields_ignored() {
    for method in [
        "accounts.list",
        "accounts.save",
        "accounts.delete",
        "accounts.status",
        "accounts.assign",
    ] {
        assert!(!Call::METHODS.contains(&method), "{method}");
        let err = Call::from_parts(method, Some(json!({"name":"work"}))).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnknownMethod, "{method}");
    }

    // A client of 1.30 or 1.31 may still name a profile: the field is ignored.
    let create: Request = serde_json::from_value(json!({"id":70,"method":"sessions.create",
        "params":{"agent":"claude","cwd":"C:\\w","class":"interactive","account":"work"}}))
    .unwrap();
    let Call::SessionsCreate(create) = create.call else {
        panic!("not a create");
    };
    assert_eq!(create.session.cwd, "C:\\w");
    let query: navak_ipc::SearchQuery =
        serde_json::from_value(json!({"text":"x","account":"work"})).unwrap();
    assert_eq!(to_value(&query), json!({"text":"x"}));
    let draft: navak_ipc::TaskDraft = serde_json::from_value(json!({"name":"n","prompt":"p",
        "time_zone":"UTC","agent":"codex","account":"work"}))
    .unwrap();
    assert!(to_value(&draft).get("account").is_none());

    // Limits are keyed by the agent; `profile` stays for older clients.
    assert_eq!(
        to_value(&agent_limits())["profile"],
        json!(navak_ipc::LIMITS_PROFILE)
    );
}

// ----- added in protocol 1.31 -----

#[test]
fn the_failures_of_a_changed_target_and_a_denying_rule_should_match_the_golden_json() {
    for (failure, name) in [
        (navak_ipc::OutboxFailure::TargetChanged, "target_changed"),
        (navak_ipc::OutboxFailure::DeniedByRule, "denied_by_rule"),
    ] {
        assert_eq!(to_value(&failure), json!(name));
        assert_eq!(
            serde_json::from_value::<navak_ipc::OutboxFailure>(json!(name)).unwrap(),
            failure
        );
        assert!(failure.nothing_ran() && !failure.may_have_left(), "{name}");
    }
}

#[test]
fn a_retry_should_carry_the_revision_it_was_made_on_only_when_named() {
    let named = navak_ipc::RetryOutbox {
        id: "e1".to_owned(),
        operation_id: "op-1".to_owned(),
        may_have_left_ok: false,
        expected_revision: Some(2),
    };
    let golden = json!({"id": "e1", "operation_id": "op-1", "expected_revision": 2});
    assert_eq!(to_value(&named), golden);
    assert_eq!(
        serde_json::from_value::<navak_ipc::RetryOutbox>(golden).unwrap(),
        named
    );
    let older = serde_json::from_value::<navak_ipc::RetryOutbox>(
        json!({"id": "e1", "operation_id": "op-1"}),
    )
    .unwrap();
    assert_eq!(older.expected_revision, None);
}

// ----- added in protocol 1.33 -----

fn pid(text: &str) -> navak_core::provider::ProviderId {
    navak_core::provider::ProviderId::parse(text).unwrap()
}

fn deepseek_info() -> navak_ipc::ProviderInfo {
    use navak_core::provider::{
        Compat, LimitsData, ProviderKind, ProviderProblem, ProviderState, ProviderStatus,
    };
    navak_ipc::ProviderInfo {
        id: pid("p-deepseek"),
        name: "DeepSeek".to_owned(),
        kind: ProviderKind::Custom,
        runtime: AgentKind::Claude,
        compat: Some(Compat::Anthropic),
        base_url: Some("https://api.deepseek.test/anthropic".to_owned()),
        has_key: true,
        key_version: None,
        key_target: Some("Navak/provider/p-deepseek/key".to_owned()),
        models: vec![navak_core::model::ModelInfo {
            value: "deepseek-flash".to_owned(),
            ..navak_core::model::ModelInfo::default()
        }],
        default_model: Some("deepseek-flash".to_owned()),
        state: ProviderState {
            status: ProviderStatus::LimitReached,
            problem: Some(ProviderProblem::InsufficientFunds),
            checked_at: Some(5),
            resume_at: None,
        },
        capabilities: navak_core::model::AgentCapabilities {
            steer: true,
            ..navak_core::model::AgentCapabilities::default()
        },
        limits: LimitsData::None,
        reviewer: false,
        revision: 3,
        spec: None,
    }
}

fn deepseek_info_json() -> Value {
    json!({"id":"p-deepseek","name":"DeepSeek","kind":"custom","runtime":"claude",
        "compat":"anthropic","base_url":"https://api.deepseek.test/anthropic","has_key":true,
        "key_target":"Navak/provider/p-deepseek/key","models":[{"value":"deepseek-flash"}],
        "default_model":"deepseek-flash","state":{"status":"limit_reached",
        "problem":"insufficient_funds","checked_at":5},"capabilities":{"steer":true,
        "images":false,"files":false,"live_model_switch":false,"commands":false},
        "limits":"none","reviewer":false,"revision":3})
}

fn save_draft() -> navak_ipc::SaveProvider {
    navak_ipc::SaveProvider {
        id: None,
        expected_revision: None,
        name: "DeepSeek".to_owned(),
        compat: navak_core::provider::Compat::Anthropic,
        base_url: "https://api.deepseek.test/anthropic".to_owned(),
        auth: navak_core::provider::AuthHeader::Bearer,
        models: Vec::new(),
        main_model: "deepseek-flash".to_owned(),
        fast_model: None,
        subagent_model: None,
        models_url: None,
        options: navak_core::provider::ProviderOptions::default(),
        reviewer: false,
        key: Some(SecretValue::new("sk-live-provider-123")),
    }
}

#[test]
fn provider_methods_should_match_the_golden_json() {
    let requests = [
        Request {
            id: 80,
            call: Call::ProvidersList,
        },
        Request {
            id: 81,
            call: Call::ProvidersRefresh(navak_ipc::RefreshProviders {
                id: Some(pid("claude")),
            }),
        },
        Request {
            id: 82,
            call: Call::ProvidersSave(Box::new(save_draft())),
        },
        Request {
            id: 83,
            call: Call::ProvidersSetKey(navak_ipc::SetProviderKey {
                id: pid("p-deepseek"),
                key: SecretValue::new("sk-live-provider-123"),
            }),
        },
        Request {
            id: 84,
            call: Call::ProvidersClearKey(navak_ipc::ProviderRef {
                id: pid("p-deepseek"),
            }),
        },
        Request {
            id: 85,
            call: Call::ProvidersDelete(navak_ipc::DeleteProvider {
                id: pid("p-deepseek"),
                confirm: false,
            }),
        },
        Request {
            id: 86,
            call: Call::ProvidersTest(navak_ipc::ProviderTarget {
                id: Some(pid("p-deepseek")),
                draft: None,
            }),
        },
        Request {
            id: 87,
            call: Call::ProvidersModels(navak_ipc::ProviderTarget {
                id: None,
                draft: Some(Box::new(save_draft())),
            }),
        },
        Request {
            id: 88,
            call: Call::ProvidersSetDefault(navak_ipc::ProviderRef { id: pid("codex") }),
        },
        Request {
            id: 89,
            call: Call::SessionsSetProvider(navak_ipc::SetSessionProvider {
                id: sid("s1"),
                provider: pid("p-deepseek"),
                model: Some("deepseek-flash".to_owned()),
                confirm: true,
            }),
        },
    ];
    let draft = json!({"name":"DeepSeek","compat":"anthropic",
        "base_url":"https://api.deepseek.test/anthropic","main_model":"deepseek-flash",
        "key":"sk-live-provider-123"});
    let golden = [
        json!({"id":80,"method":"providers.list"}),
        json!({"id":81,"method":"providers.refresh","params":{"id":"claude"}}),
        json!({"id":82,"method":"providers.save","params":draft}),
        json!({"id":83,"method":"providers.set_key","params":{"id":"p-deepseek",
            "key":"sk-live-provider-123"}}),
        json!({"id":84,"method":"providers.clear_key","params":{"id":"p-deepseek"}}),
        json!({"id":85,"method":"providers.delete","params":{"id":"p-deepseek",
            "confirm":false}}),
        json!({"id":86,"method":"providers.test","params":{"id":"p-deepseek"}}),
        json!({"id":87,"method":"providers.models","params":{"draft":draft}}),
        json!({"id":88,"method":"providers.set_default","params":{"id":"codex"}}),
        json!({"id":89,"method":"sessions.set_provider","params":{"id":"s1",
            "provider":"p-deepseek","model":"deepseek-flash","confirm":true}}),
    ];

    for (request, golden) in requests.iter().zip(golden) {
        assert_eq!(to_value(request), golden);
        assert_eq!(&serde_json::from_value::<Request>(golden).unwrap(), request);
        assert!(Call::METHODS.contains(&request.call.method()));
    }
    // A refresh of every provider may leave its parameters out.
    assert_eq!(
        Call::from_parts("providers.refresh", None).unwrap(),
        Call::ProvidersRefresh(navak_ipc::RefreshProviders::default())
    );
}

#[test]
fn provider_replies_should_match_the_golden_json_and_fit_their_methods() {
    let list = Reply::Providers(navak_ipc::ProviderList {
        providers: vec![deepseek_info()],
        default: pid("claude"),
    });
    let saved = Reply::ProviderSaved(Box::new(navak_ipc::ProviderSaved {
        provider: deepseek_info(),
        live_sessions: 2,
    }));
    let deletion = Reply::ProviderDeletion(navak_ipc::ProviderDeletion {
        sessions: 4,
        tasks: 1,
        deleted: false,
    });
    let check = Reply::ProviderCheck(navak_ipc::ProviderCheck {
        outcome: navak_core::provider::CheckOutcome::NotAnApi,
        http_status: Some(200),
        model: Some("deepseek-flash".to_owned()),
        latency_ms: Some(140),
    });
    let models = Reply::ProviderModels(navak_ipc::ProviderModels {
        models: vec![navak_core::provider::ProviderModel {
            id: "deepseek-flash".to_owned(),
            display_name: None,
            context_window: Some(128_000),
            effort_levels: Vec::new(),
            images: None,
            source: navak_core::provider::ModelSource::Api,
        }],
        fetched_at: 7,
    });

    assert_eq!(
        to_value(&list),
        json!({"providers":[deepseek_info_json()],"default":"claude"})
    );
    assert_eq!(
        to_value(&saved),
        json!({"provider":deepseek_info_json(),"live_sessions":2})
    );
    assert_eq!(
        to_value(&deletion),
        json!({"sessions":4,"tasks":1,"deleted":false})
    );
    assert_eq!(
        to_value(&check),
        json!({"outcome":"not_an_api","http_status":200,"model":"deepseek-flash",
            "latency_ms":140})
    );
    assert_eq!(
        to_value(&models),
        json!({"models":[{"id":"deepseek-flash","context_window":128_000,"source":"api"}],
            "fetched_at":7})
    );
    let back: navak_ipc::ProviderList = serde_json::from_value(to_value(&list)).unwrap();
    assert_eq!(back.providers, vec![deepseek_info()]);
    assert!(list.fits(&Call::ProvidersList));
    assert!(list.fits(&Call::ProvidersRefresh(
        navak_ipc::RefreshProviders::default()
    )));
    assert!(saved.fits(&Call::ProvidersSave(Box::new(save_draft()))));
    assert!(
        Reply::Done.fits(&Call::ProvidersSetDefault(navak_ipc::ProviderRef {
            id: pid("codex")
        }))
    );
    assert!(
        Reply::Session(Box::new(stored_session())).fits(&Call::SessionsSetProvider(
            navak_ipc::SetSessionProvider {
                id: sid("s1"),
                provider: pid("p-x"),
                model: None,
                confirm: true,
            }
        ))
    );
    for (word, outcome) in [
        (
            "insufficient_funds",
            navak_core::provider::CheckOutcome::InsufficientFunds,
        ),
        ("not_an_api", navak_core::provider::CheckOutcome::NotAnApi),
        ("bad_key", navak_core::provider::CheckOutcome::BadKey),
    ] {
        assert_eq!(to_value(&outcome), json!(word));
    }
}

#[test]
fn provider_events_should_match_the_golden_json_and_be_engine_wide() {
    let changed = Event::ProvidersChanged {
        provider: Box::new(deepseek_info()),
    };
    let removed = Event::ProvidersRemoved {
        id: pid("p-deepseek"),
    };

    assert_eq!(
        to_value(&changed),
        json!({"event":"providers.changed","data":{"provider":deepseek_info_json()}})
    );
    assert_eq!(
        to_value(&removed),
        json!({"event":"providers.removed","data":{"id":"p-deepseek"}})
    );
    assert!(changed.is_engine_wide() && removed.is_engine_wide());
    assert_eq!((changed.session_id(), removed.session_id()), (None, None));
    assert_eq!(
        serde_json::from_value::<Event>(to_value(&removed)).unwrap(),
        removed
    );
}

#[test]
fn no_reply_or_event_should_carry_a_stored_key() {
    let mut info = deepseek_info();
    info.spec = Some(Box::new(navak_core::provider::ProviderSpec {
        id: pid("p-deepseek"),
        name: "DeepSeek".to_owned(),
        compat: navak_core::provider::Compat::Anthropic,
        base_url: "https://api.deepseek.test/anthropic".to_owned(),
        auth: navak_core::provider::AuthHeader::XApiKey,
        models: Vec::new(),
        main_model: "deepseek-flash".to_owned(),
        fast_model: None,
        subagent_model: None,
        models_url: None,
        options: navak_core::provider::ProviderOptions::default(),
        reviewer: true,
        revision: 3,
        created_at: 1,
        updated_at: 2,
    }));
    let lines = [
        to_value(&Reply::Providers(navak_ipc::ProviderList {
            providers: vec![info.clone()],
            default: pid("p-deepseek"),
        })),
        to_value(&Event::ProvidersChanged {
            provider: Box::new(info.clone()),
        }),
    ];

    fn keys(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, inner) in map {
                    out.push(key.clone());
                    keys(inner, out);
                }
            }
            Value::Array(items) => items.iter().for_each(|item| keys(item, out)),
            _ => {}
        }
    }
    for line in lines {
        let mut names = Vec::new();
        keys(&line, &mut names);
        assert!(
            names
                .iter()
                .all(|name| name != "key" && !name.contains("secret") && name != "token"),
            "{names:?}"
        );
    }
    // A provider info read from a line with a key in it drops the key.
    let mut with_key = deepseek_info_json();
    with_key["key"] = json!("sk-live-provider-123");
    let read: navak_ipc::ProviderInfo = serde_json::from_value(with_key).unwrap();
    assert!(!to_value(&read).to_string().contains("sk-live-provider-123"));
    assert!(!format!("{info:?}").contains("api.deepseek.test/anthropic"));
}

#[test]
fn a_key_in_an_address_should_be_refused_without_echoing_it() {
    let cases = [
        json!({"name":"x","compat":"anthropic","main_model":"m",
            "base_url":"https://sk-live-provider-123@api.x.test"}),
        json!({"name":"x","compat":"anthropic","main_model":"m",
            "base_url":"https://api.x.test/v1?api_key=sk-live-provider-123"}),
        json!({"name":"x","compat":"openai_responses","main_model":"m",
            "base_url":"https://api.x.test/v1",
            "models_url":"https://api.x.test/models#sk-live-provider-123"}),
    ];

    for params in cases {
        let err = Call::from_parts("providers.save", Some(params.clone())).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadRequest, "{params}");
        assert!(
            !err.message.contains("sk-live-provider-123"),
            "{}",
            err.message
        );
        let draft = Call::from_parts("providers.test", Some(json!({"draft": params}))).unwrap_err();
        assert!(
            !draft.message.contains("sk-live-provider-123"),
            "{}",
            draft.message
        );
    }
    // A key of the wrong shape is refused without its value either.
    let wrong = Call::from_parts(
        "providers.set_key",
        Some(json!({"id":"Not An Id","key":"sk-live-provider-123"})),
    )
    .unwrap_err();
    assert_eq!(wrong.code, ErrorCode::BadRequest);
    assert!(
        !wrong.message.contains("sk-live-provider-123"),
        "{}",
        wrong.message
    );
    // `Debug` of a request never shows the key.
    let request = format!("{:?}", Call::ProvidersSave(Box::new(save_draft())));
    assert!(!request.contains("sk-live-provider-123"), "{request}");
}

#[test]
fn a_session_on_a_provider_should_carry_it_and_read_in_an_older_client() {
    let mut session = stored_session();
    session.provider = Some(pid("p-deepseek"));
    session.last_error = Some(format!(
        "cannot start: {}",
        navak_core::model::PROVIDER_REMOVED_WORDS
    ));
    session.failure = Some(navak_core::model::FailureCode::ProviderRemoved);
    let summary = SessionSummary {
        provider: Some(pid("p-deepseek")),
        id: sid("s1"),
        agent: AgentKind::Claude,
        project_id: ProjectId(1),
        title: "t".to_owned(),
        state: SessionState::Failed,
        attention: None,
        pinned: false,
        archived: false,
        created_at: 1,
        last_activity_at: 2,
        preview: None,
    };

    let session_line = to_value(&session);
    let summary_line = to_value(&summary);

    assert_eq!(session_line["provider"], json!("p-deepseek"));
    assert_eq!(session_line["failure"], json!("provider_removed"));
    assert_eq!(summary_line["provider"], json!("p-deepseek"));
    assert!(to_value(&stored_session()).get("provider").is_none());

    /// What a client of 1.26 to 1.32 decodes a session into: every field it knew,
    /// with its own failure codes, which end in a catch-all.
    #[derive(serde::Deserialize)]
    #[expect(dead_code, reason = "decoded only to prove the line reads")]
    struct SessionV132 {
        id: String,
        agent: AgentKind,
        project_id: i64,
        cwd: String,
        title: String,
        state: SessionState,
        created_at: i64,
        last_activity_at: i64,
        queued: u32,
        #[serde(default)]
        failure: Option<FailureV132>,
    }
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum FailureV132 {
        CodexSandboxNotReady,
        AgentNotFound,
        #[serde(other)]
        Other,
    }
    #[derive(serde::Deserialize)]
    #[expect(dead_code, reason = "decoded only to prove the line reads")]
    struct SummaryV132 {
        id: String,
        agent: AgentKind,
        title: String,
        state: SessionState,
    }
    let old: SessionV132 = serde_json::from_value(session_line).unwrap();
    assert_eq!(old.failure, Some(FailureV132::Other));
    serde_json::from_value::<SummaryV132>(summary_line).unwrap();
}

#[test]
fn additive_provider_fields_should_match_the_golden_json_and_read_without_them() {
    // `sessions.create` on a provider.
    let mut new = navak_core::model::NewSession {
        provider: Some(pid("p-deepseek")),
        agent: AgentKind::Claude,
        cwd: r"C:\w".to_owned(),
        title: None,
        class: navak_core::model::SessionClass::Interactive,
        model: None,
        effort: None,
        permission_mode: None,
        mcp_profile: None,
    };
    let create = to_value(&Call::SessionsCreate(new.clone().into()));
    assert_eq!(create["params"]["provider"], json!("p-deepseek"));
    new.provider = None;
    assert!(
        to_value(&Call::SessionsCreate(new.into()))["params"]
            .get("provider")
            .is_none()
    );

    // `models.list` of a provider, and its answer.
    let query = Call::ModelsList(navak_ipc::ModelsQuery {
        agent: AgentKind::Codex,
        provider: Some(pid("p-openai")),
    });
    assert_eq!(
        to_value(&query),
        json!({"method":"models.list","params":{"agent":"codex","provider":"p-openai"}})
    );
    let list = navak_ipc::ModelList {
        agent: AgentKind::Codex,
        source: navak_ipc::ModelsSource::Manual,
        fetched_at: None,
        note: None,
        models: Vec::new(),
        provider: Some(pid("p-openai")),
    };
    assert_eq!(
        to_value(&list),
        json!({"agent":"codex","source":"manual","models":[],"provider":"p-openai"})
    );
    assert_eq!(
        to_value(&navak_ipc::ModelsSource::Provider),
        json!("provider")
    );

    // `sessions.handoff` to a provider, and its preview.
    let handoff = to_value(&Call::SessionsHandoff(navak_ipc::HandoffSession {
        id: sid("s1"),
        to_agent: AgentKind::Claude,
        mode: None,
        text: None,
        operation_id: None,
        to_provider: Some(pid("p-deepseek")),
    }));
    assert_eq!(
        handoff,
        json!({"method":"sessions.handoff","params":{"id":"s1","to_agent":"claude",
            "to_provider":"p-deepseek"}})
    );
    let preview: navak_ipc::HandoffPreview = serde_json::from_value(json!({"from":"s1",
        "to_agent":"claude","text":"t","to_provider":"p-deepseek"}))
    .unwrap();
    assert_eq!(preview.provider, Some(pid("p-deepseek")));
    let old_preview: navak_ipc::HandoffPreview =
        serde_json::from_value(json!({"from":"s1","to_agent":"claude","text":"t"})).unwrap();
    assert_eq!(old_preview.provider, None);

    // A scheduled task on a provider, and a run skipped for it.
    let mut task = scheduled_task();
    task.provider = Some(pid("p-deepseek"));
    assert_eq!(to_value(&task)["provider"], json!("p-deepseek"));
    assert!(to_value(&scheduled_task()).get("provider").is_none());
    assert_eq!(
        to_value(&navak_ipc::RunReason::ProviderUnavailable),
        json!("provider_unavailable")
    );
    assert_eq!(
        navak_ipc::RunReason::parse("provider_unavailable"),
        navak_ipc::RunReason::ProviderUnavailable
    );

    // Limits of a custom provider: one more row, with `provider` and `data`.
    let row = navak_ipc::AgentLimits {
        windows: Vec::new(),
        resume_at: None,
        queue_held: false,
        state: navak_core::limits::LimitState::Normal,
        provider: Some(navak_ipc::LimitsProvider {
            provider: pid("p-deepseek"),
            data: navak_core::provider::LimitsData::None,
        }),
        ..agent_limits()
    };
    let value = to_value(&row);
    assert_eq!(
        value,
        json!({"agent":"claude","profile":"default","state":"normal","queue_held":false,
            "windows":[],"provider":"p-deepseek","data":"none"})
    );
    assert_eq!(
        serde_json::from_value::<navak_ipc::AgentLimits>(value).unwrap(),
        row
    );
    let builtin = to_value(&agent_limits());
    assert!(builtin.get("provider").is_none() && builtin.get("data").is_none());
    assert_eq!(
        serde_json::from_value::<navak_ipc::AgentLimits>(builtin)
            .unwrap()
            .provider,
        None
    );
}

#[test]
fn a_review_on_chosen_providers_should_match_the_golden_json() {
    let pick = |provider: &str, model: Option<&str>| navak_ipc::ReviewerPick {
        provider: pid(provider),
        model: model.map(str::to_owned),
    };
    let query: navak_ipc::ReviewEstimateQuery = serde_json::from_value(json!({
        "session_id":"s1","providers":{"a":{"provider":"claude"},
        "b":{"provider":"p-deepseek","model":"deepseek-flash"}}}))
    .unwrap();
    let sides = navak_ipc::ReviewProviders {
        a: pick("p-deepseek", Some("deepseek-pro")),
        b: pick("p-deepseek", Some("deepseek-flash")),
        single_provider: true,
    };

    assert_eq!(
        query.provider,
        Some(navak_ipc::ReviewPicks {
            a: Some(pick("claude", None)),
            b: Some(pick("p-deepseek", Some("deepseek-flash"))),
        })
    );
    assert_eq!(
        to_value(&sides),
        json!({"a":{"provider":"p-deepseek","model":"deepseek-pro"},
            "b":{"provider":"p-deepseek","model":"deepseek-flash"},"single_provider":true})
    );
    let old: navak_ipc::ReviewEstimateQuery =
        serde_json::from_value(json!({"session_id":"s1"})).unwrap();
    assert_eq!(old.provider, None);
    assert!(to_value(&old).get("providers").is_none());
}

#[test]
fn the_new_failure_codes_should_read_in_this_build_and_older_ones() {
    for (word, code) in [
        (
            "provider_removed",
            navak_core::model::FailureCode::ProviderRemoved,
        ),
        (
            "provider_key_missing",
            navak_core::model::FailureCode::ProviderKeyMissing,
        ),
        (
            "provider_address_changed",
            navak_core::model::FailureCode::ProviderAddressChanged,
        ),
        (
            "provider_cli_too_old",
            navak_core::model::FailureCode::ProviderCliTooOld,
        ),
    ] {
        assert_eq!(to_value(&code), json!(word));
        assert_eq!(
            serde_json::from_value::<navak_core::model::FailureCode>(json!(word)).unwrap(),
            code
        );
    }
}

// ----- added in protocol 1.34 -----

fn set_skill_state() -> navak_ipc::SetSkillState {
    navak_ipc::SetSkillState {
        agent: AgentKind::Codex,
        name: "pdf".to_owned(),
        state: "off".to_owned(),
        scope: Some(navak_ipc::SkillScope::Project),
        cwd: Some(r"C:\w".to_owned()),
        skill_md: Some(r"C:\w\.agents\skills\pdf\SKILL.md".to_owned()),
    }
}

fn preview_skill() -> navak_ipc::PreviewSkill {
    navak_ipc::PreviewSkill {
        repo: "anthropics/skills".to_owned(),
        skill: Some("pdf".to_owned()),
        path: None,
        commit: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
        cwd: None,
    }
}

fn install_skill() -> navak_ipc::InstallSkill {
    navak_ipc::InstallSkill {
        preview_id: "p1".to_owned(),
        hash: "abc".to_owned(),
        agent: AgentKind::Claude,
        scope: navak_ipc::SkillScope::User,
        cwd: None,
        overwrite: false,
        accept_risks: true,
    }
}

#[test]
fn skills_calls_should_match_the_golden_json() {
    let requests = [
        Request {
            id: 90,
            call: Call::SkillsList(navak_ipc::ListSkills::default()),
        },
        Request {
            id: 91,
            call: Call::SkillsSetState(set_skill_state()),
        },
        Request {
            id: 92,
            call: Call::SkillsSearch(navak_ipc::SearchSkills {
                query: "pdf".to_owned(),
            }),
        },
        Request {
            id: 93,
            call: Call::SkillsPreview(preview_skill()),
        },
        Request {
            id: 94,
            call: Call::SkillsInstall(install_skill()),
        },
    ];
    let golden = [
        json!({"id":90,"method":"skills.list","params":{}}),
        json!({"id":91,"method":"skills.set_state","params":{"agent":"codex","name":"pdf",
            "state":"off","scope":"project","cwd":"C:\\w",
            "skill_md":"C:\\w\\.agents\\skills\\pdf\\SKILL.md"}}),
        json!({"id":92,"method":"skills.search","params":{"query":"pdf"}}),
        json!({"id":93,"method":"skills.preview","params":{"repo":"anthropics/skills",
            "skill":"pdf","commit":"0123456789abcdef0123456789abcdef01234567"}}),
        json!({"id":94,"method":"skills.install","params":{"preview_id":"p1","hash":"abc",
            "agent":"claude","scope":"user","overwrite":false,"accept_risks":true}}),
    ];

    for (request, golden) in requests.iter().zip(golden) {
        assert_eq!(to_value(request), golden);
        assert_eq!(&serde_json::from_value::<Request>(golden).unwrap(), request);
        assert!(Call::METHODS.contains(&request.call.method()));
    }
    // A listing of the global skills only may leave its parameters out.
    assert_eq!(
        Call::from_parts("skills.list", None).unwrap(),
        Call::SkillsList(navak_ipc::ListSkills::default())
    );
}

#[test]
fn skills_replies_should_match_the_golden_json() {
    let list = navak_ipc::SkillList {
        skills: vec![navak_ipc::SkillInfo {
            agent: AgentKind::Claude,
            source: navak_ipc::SkillSource::User,
            project_dir: None,
            plugin: None,
            dir: r"C:\h\.claude\skills\pdf".to_owned(),
            skill_md: r"C:\h\.claude\skills\pdf\SKILL.md".to_owned(),
            name: "pdf".to_owned(),
            description: "PDF files".to_owned(),
            state: "name-only".to_owned(),
            toggleable: true,
            is_link: false,
            shadowed_by: None,
            listing_chars: 9,
            body_chars: 120,
            notes: vec!["name_missing".to_owned()],
        }],
        problems: Vec::new(),
    };
    let preview = navak_ipc::SkillPreview {
        preview_id: "p1".to_owned(),
        repo: "anthropics/skills".to_owned(),
        path: "skills/pdf".to_owned(),
        commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        name: "pdf".to_owned(),
        description: "PDF files".to_owned(),
        hash: "abc".to_owned(),
        files: vec![navak_ipc::SkillPreviewFile {
            path: "SKILL.md".to_owned(),
            size: 10,
            text: Some("---\nname: pdf".to_owned()),
            binary: false,
            text_omitted: false,
            sha256: None,
        }],
        findings: vec![navak_ipc::SkillFinding {
            category: "network".to_owned(),
            severity: navak_ipc::SkillRisk::Medium,
            rule: "net-url".to_owned(),
            message: "address".to_owned(),
            file: "SKILL.md".to_owned(),
            line: Some(3),
            excerpt: None,
        }],
        findings_suppressed: 0,
        max_risk: Some(navak_ipc::SkillRisk::Medium),
        notes: Vec::new(),
        needs_risk_consent: false,
        replaces: Vec::new(),
        expires_in_secs: 1800,
    };

    assert_eq!(
        to_value(&Reply::Skills(list.clone())),
        json!({"skills":[{"agent":"claude","source":"user","dir":"C:\\h\\.claude\\skills\\pdf",
            "skill_md":"C:\\h\\.claude\\skills\\pdf\\SKILL.md","name":"pdf",
            "description":"PDF files","state":"name-only","toggleable":true,"is_link":false,
            "listing_chars":9,"body_chars":120,"notes":["name_missing"]}]})
    );
    assert_eq!(
        to_value(&Reply::SkillPreview(Box::new(preview.clone()))),
        json!({"preview_id":"p1","repo":"anthropics/skills","path":"skills/pdf",
            "commit":"0123456789abcdef0123456789abcdef01234567","name":"pdf",
            "description":"PDF files","hash":"abc",
            "files":[{"path":"SKILL.md","size":10,"text":"---\nname: pdf","binary":false,
                "text_omitted":false}],
            "findings":[{"category":"network","severity":"medium","rule":"net-url",
                "message":"address","file":"SKILL.md","line":3}],
            "findings_suppressed":0,"max_risk":"medium","needs_risk_consent":false,
            "expires_in_secs":1800})
    );
    let back: navak_ipc::SkillPreview = serde_json::from_value(to_value(&preview)).unwrap();
    assert_eq!(back, preview);
    // A severity a later build adds reads as `other`, not as an error.
    let risk: navak_ipc::SkillRisk = serde_json::from_value(json!("critical")).unwrap();
    assert_eq!(risk, navak_ipc::SkillRisk::Other);
    assert!(Reply::Done.fits(&Call::SkillsSetState(set_skill_state())));
    assert!(Reply::Skills(list).fits(&Call::SkillsList(navak_ipc::ListSkills::default())));
}

// ----- added in protocol 1.35 -----

fn capture_note() -> navak_ipc::CaptureNote {
    navak_ipc::CaptureNote {
        text: "Milk".to_owned(),
        title: Some("Groceries".to_owned()),
        folder: Some("home".to_owned()),
        tags: vec!["list".to_owned()],
        session_id: Some(sid("s1")),
        preview: true,
    }
}

#[test]
fn notes_calls_should_match_the_golden_json() {
    let requests = [
        Request {
            id: 95,
            call: Call::NotesList(navak_ipc::ListNotes::default()),
        },
        Request {
            id: 96,
            call: Call::NotesSearch(navak_ipc::SearchNotes {
                query: "bread".to_owned(),
                limit: Some(5),
            }),
        },
        Request {
            id: 97,
            call: Call::NotesRead(navak_ipc::ReadNote {
                path: "a/B.md".to_owned(),
            }),
        },
        Request {
            id: 98,
            call: Call::NotesCapture(capture_note()),
        },
    ];
    let golden = [
        json!({"id":95,"method":"notes.list","params":{}}),
        json!({"id":96,"method":"notes.search","params":{"query":"bread","limit":5}}),
        json!({"id":97,"method":"notes.read","params":{"path":"a/B.md"}}),
        json!({"id":98,"method":"notes.capture","params":{"text":"Milk","title":"Groceries",
            "folder":"home","tags":["list"],"session_id":"s1","preview":true}}),
    ];

    for (request, golden) in requests.iter().zip(golden) {
        assert_eq!(to_value(request), golden);
        assert_eq!(&serde_json::from_value::<Request>(golden).unwrap(), request);
        assert!(Call::METHODS.contains(&request.call.method()));
    }
    assert_eq!(
        Call::from_parts("notes.list", None).unwrap(),
        Call::NotesList(navak_ipc::ListNotes::default())
    );
    // A capture without `preview` writes.
    let bare = Call::from_parts("notes.capture", Some(json!({"text":"x"}))).unwrap();
    assert_eq!(
        bare,
        Call::NotesCapture(navak_ipc::CaptureNote {
            text: "x".to_owned(),
            ..navak_ipc::CaptureNote::default()
        })
    );
}

#[test]
fn notes_replies_should_match_the_golden_json() {
    let list = navak_ipc::NoteList {
        root: r"C:\notes".to_owned(),
        notes: vec![navak_ipc::NoteSummary {
            path: "a/B.md".to_owned(),
            title: "B".to_owned(),
            note_type: Some("note".to_owned()),
            tags: vec!["x".to_owned()],
            modified: Some(1_700_000_000_000),
        }],
        total: 1,
        skipped: 0,
        limited: false,
    };
    let view = navak_ipc::NoteView {
        path: "a/B.md".to_owned(),
        title: "B".to_owned(),
        note_type: None,
        tags: Vec::new(),
        text: "# B\n- [idea] y\n".to_owned(),
        fingerprint: "ab".repeat(32),
        observations: vec![navak_ipc::NoteObservation {
            category: "idea".to_owned(),
            content: "y".to_owned(),
            tags: Vec::new(),
        }],
        relations: vec![navak_ipc::NoteRelation {
            kind: "links_to".to_owned(),
            target: "C".to_owned(),
        }],
        modified: None,
    };
    let captured = navak_ipc::NoteCaptured {
        path: "Groceries 2.md".to_owned(),
        title: "Groceries".to_owned(),
        text: "---".to_owned(),
        written: true,
    };

    assert_eq!(
        to_value(&Reply::Notes(list.clone())),
        json!({"root":"C:\\notes","notes":[{"path":"a/B.md","title":"B","note_type":"note",
            "tags":["x"],"modified":1_700_000_000_000_i64}],"total":1,"skipped":0,"limited":false})
    );
    assert_eq!(
        to_value(&Reply::Note(Box::new(view.clone()))),
        json!({"path":"a/B.md","title":"B","text":"# B\n- [idea] y\n","fingerprint":"ab".repeat(32),
            "observations":[{"category":"idea","content":"y"}],
            "relations":[{"kind":"links_to","target":"C"}]})
    );
    assert_eq!(
        to_value(&Reply::NoteCaptured(captured.clone())),
        json!({"path":"Groceries 2.md","title":"Groceries","text":"---","written":true})
    );
    assert_eq!(
        serde_json::from_value::<navak_ipc::NoteView>(to_value(&view)).unwrap(),
        view
    );
    assert!(Reply::Notes(list).fits(&Call::NotesList(navak_ipc::ListNotes::default())));
    assert!(Reply::NoteCaptured(captured).fits(&Call::NotesCapture(capture_note())));
}

// ----- added in protocol 1.36 -----

#[test]
fn the_fingerprints_event_should_match_the_golden_json_and_stay_engine_state() {
    let data = json!({"salt": vec![7u8; 32], "anchor": 16,
        "entries": [{"probe": 513, "len": 40, "tag": vec![9u8; 16], "kind": 0}]});
    let event = Event::SecretsFingerprints(Box::new(navak_ipc::KnownFingerprints {
        feed_rules: false,
        fingerprints: navak_ipc::FingerprintData(data.clone()),
    }));

    assert_eq!(
        to_value(&event),
        json!({"event":"secrets.fingerprints","data":{"feed_rules":false,"fingerprints":data}})
    );
    assert_eq!(
        serde_json::from_value::<Event>(to_value(&event)).unwrap(),
        event
    );
    assert_eq!(event.name(), "secrets.fingerprints");
    assert!(event.is_engine_state());
    // Not engine-wide: a subscription to sessions or to every session does not bring it.
    assert!(!event.is_engine_wide());
    assert_eq!(event.session_id(), None);
    // The salt and tags never show in a log line.
    let debug = format!("{event:?}");
    assert!(!debug.contains("513") && !debug.contains("salt"), "{debug}");
}

// ----- added in protocol 1.37 -----

fn stdio_spec(name: &str) -> navak_core::mcp::ServerSpec {
    navak_core::mcp::ServerSpec::new(
        ServerName::new(name).unwrap(),
        navak_core::mcp::Transport::Stdio {
            command: "npx".into(),
            args: vec!["-y".into(), "docs-mcp".into()],
            cwd: None,
            env: std::collections::BTreeMap::new(),
            secret_env: vec!["DOCS_KEY".into()],
        },
    )
}

#[test]
fn mcp_write_methods_should_match_the_golden_json() {
    let save = navak_ipc::McpServerSave {
        spec: stdio_spec("docs"),
        secrets: vec![navak_ipc::McpSecretInput {
            name: "DOCS_KEY".into(),
            value: SecretValue::new("value-for-the-test"),
        }],
        base: Some("abc".into()),
        keep_rules: false,
        keep_secrets: false,
    };
    let add = Request {
        id: 3,
        call: Call::McpServerAdd(save.clone()),
    };
    let profile = Request {
        id: 4,
        call: Call::McpProfileSet(navak_ipc::McpProfileSet {
            profile: navak_core::mcp::Profile {
                name: "web".into(),
                servers: vec![ServerName::new("docs").unwrap()],
            },
            base: None,
        }),
    };
    let switch = Request {
        id: 5,
        call: Call::McpSessionProfile(navak_ipc::McpSessionProfile {
            session_id: SessionId("s1".into()),
            profile: "web".into(),
        }),
    };

    let add_json = to_value(&add);
    assert_eq!(add_json["method"], "mcp.server.add");
    assert_eq!(add_json["params"]["spec"]["name"], "docs");
    assert_eq!(
        add_json["params"]["spec"]["transport"],
        json!({"type":"stdio","command":"npx","args":["-y","docs-mcp"],"secret_env":["DOCS_KEY"]})
    );
    assert_eq!(
        add_json["params"]["secrets"],
        json!([{"name":"DOCS_KEY","value":"value-for-the-test"}])
    );
    assert_eq!(add_json["params"]["base"], "abc");
    assert!(add_json["params"].get("keep_rules").is_none());
    assert_eq!(
        to_value(&profile),
        json!({"id":4,"method":"mcp.profile.set","params":{"profile":{"name":"web","servers":["docs"]}}})
    );
    assert_eq!(
        to_value(&switch),
        json!({"id":5,"method":"mcp.session.profile","params":{"session_id":"s1","profile":"web"}})
    );
    assert_eq!(
        to_value(&Request {
            id: 6,
            call: Call::McpServerRemove(navak_ipc::McpServerRemove {
                server: ServerName::new("docs").unwrap(),
                base: None,
            }),
        }),
        json!({"id":6,"method":"mcp.server.remove","params":{"server":"docs"}})
    );
    assert_eq!(
        to_value(&Request {
            id: 7,
            call: Call::McpConfig
        }),
        json!({"id":7,"method":"mcp.config"})
    );
    for request in [add, profile, switch] {
        let back: Request = serde_json::from_value(to_value(&request)).unwrap();
        assert_eq!(back, request);
    }
    // The secret value never shows in a log line.
    assert!(!format!("{save:?}").contains("value-for-the-test"));
}

#[test]
fn mcp_write_results_and_events_should_match_the_golden_json() {
    let applied = navak_ipc::McpConfigApplied {
        fingerprint: "f1".into(),
        reload: navak_ipc::McpReloadSummary {
            added: vec![ServerName::new("docs").unwrap()],
            ..navak_ipc::McpReloadSummary::default()
        },
        sessions: vec![navak_ipc::McpSessionApplied {
            session_id: SessionId("s1".into()),
            profile: "all".into(),
            added: vec![ServerName::new("docs").unwrap()],
            removed: Vec::new(),
            changed: Vec::new(),
            apply: navak_ipc::McpApply::NextTurn,
        }],
    };
    let view = navak_ipc::McpSessionView {
        session_id: SessionId("s1".into()),
        profile: "all".into(),
        servers: vec![ServerName::new("docs").unwrap()],
        restart_pending: true,
    };
    let changed = Event::McpConfigChanged(Box::new(applied.clone()));
    let viewed = Event::McpSessionView(view.clone());

    assert_eq!(
        to_value(&Reply::McpApplied(applied.clone())),
        json!({"fingerprint":"f1",
            "reload":{"added":["docs"],"removed":[],"changed":[],"unchanged":[]},
            "sessions":[{"session_id":"s1","profile":"all","added":["docs"],"apply":"next_turn"}]})
    );
    assert_eq!(
        to_value(&viewed),
        json!({"event":"mcp.session.view","data":{"session_id":"s1","profile":"all",
            "servers":["docs"],"restart_pending":true}})
    );
    assert_eq!(to_value(&changed)["event"], "mcp.config.changed");
    for event in [&changed, &viewed] {
        assert_eq!(
            serde_json::from_value::<Event>(to_value(event)).unwrap(),
            *event
        );
        // Engine-wide: an agent's connection, which gets only its own session's events,
        // never gets it.
        assert!(event.is_engine_wide() && event.session_id().is_none());
    }
    assert_eq!(
        serde_json::from_value::<navak_ipc::McpConfigApplied>(to_value(&applied)).unwrap(),
        applied
    );
    let save = navak_ipc::McpServerSave {
        spec: stdio_spec("docs"),
        secrets: Vec::new(),
        base: None,
        keep_rules: true,
        keep_secrets: false,
    };
    assert!(Reply::McpApplied(applied.clone()).fits(&Call::McpServerAdd(save.clone())));
    assert!(Reply::McpApplied(applied).fits(&Call::McpServerUpdate(save)));
    assert!(Reply::McpSessions(vec![view]).fits(&Call::McpSessions));
    assert!(Reply::McpConfig(navak_ipc::McpConfigView::default()).fits(&Call::McpConfig));
}

#[test]
fn more_mcp_methods_of_1_37_should_match_the_golden_json() {
    let update = Request {
        id: 8,
        call: Call::McpServerUpdate(navak_ipc::McpServerSave {
            spec: stdio_spec("docs"),
            secrets: Vec::new(),
            base: None,
            keep_rules: true,
            keep_secrets: true,
        }),
    };
    let remove_profile = Request {
        id: 9,
        call: Call::McpProfileRemove(navak_ipc::McpProfileRemove {
            name: "web".into(),
            base: Some("f1".into()),
        }),
    };
    let sessions = Request {
        id: 10,
        call: Call::McpSessions,
    };
    let reload = Request {
        id: 11,
        call: Call::McpReload(Some(navak_ipc::McpReloadParams {
            confirm: true,
            base: Some("f1".into()),
        })),
    };
    let update_json = to_value(&update);

    assert_eq!(update_json["method"], "mcp.server.update");
    assert_eq!(
        (
            &update_json["params"]["keep_rules"],
            &update_json["params"]["keep_secrets"]
        ),
        (&json!(true), &json!(true))
    );
    assert_eq!(
        to_value(&remove_profile),
        json!({"id":9,"method":"mcp.profile.remove","params":{"name":"web","base":"f1"}})
    );
    assert_eq!(
        to_value(&sessions),
        json!({"id":10,"method":"mcp.sessions"})
    );
    assert_eq!(
        to_value(&reload),
        json!({"id":11,"method":"mcp.reload","params":{"confirm":true,"base":"f1"}})
    );
    // An older client's `mcp.reload` has no parameters; it still parses.
    assert_eq!(
        Call::from_parts("mcp.reload", None).unwrap().method(),
        "mcp.reload"
    );
    assert_eq!(
        to_value(&Reply::McpSessions(vec![navak_ipc::McpSessionView {
            session_id: SessionId("s1".into()),
            profile: "web".into(),
            servers: vec![ServerName::new("docs").unwrap()],
            restart_pending: false,
        }])),
        json!([{"session_id":"s1","profile":"web","servers":["docs"]}])
    );
    assert_eq!(
        to_value(&Reply::McpReload(navak_ipc::McpReloadSummary {
            held: vec![navak_ipc::McpHeldServer {
                server: ServerName::new("docs").unwrap(),
                rules: vec!["docs-by-name".into()],
                secrets: vec!["DOCS_KEY".into()],
                old_program: Some("npx docs-server".into()),
                new_program: Some("npx other-server".into()),
            }],
            fingerprint: Some("f2".into()),
            ..navak_ipc::McpReloadSummary::default()
        })),
        json!({"added":[],"removed":[],"changed":[],"unchanged":[],
            "held":[{"server":"docs","rules":["docs-by-name"],"secrets":["DOCS_KEY"],
                "old_program":"npx docs-server","new_program":"npx other-server"}],
            "fingerprint":"f2"})
    );
    // `confirm` without `base` still parses; the engine refuses it.
    assert_eq!(
        serde_json::from_value::<navak_ipc::McpReloadParams>(json!({"confirm":true})).unwrap(),
        navak_ipc::McpReloadParams {
            confirm: true,
            base: None,
        }
    );
    for request in [update, remove_profile, sessions, reload] {
        let back: Request = serde_json::from_value(to_value(&request)).unwrap();
        assert_eq!(back, request);
    }
}

// ----- added in protocol 1.38 -----

fn kill_process() -> navak_ipc::KillProcess {
    navak_ipc::KillProcess {
        session_id: sid("s1"),
        pid: 4242,
        created_at: Some(134_000_000_000_000_000),
    }
}

fn reply_draft() -> navak_ipc::ReplyDraft {
    navak_ipc::ReplyDraft {
        channel: "gmail".to_owned(),
        recipient: "anna@example.com".to_owned(),
        thread: Some("t1".to_owned()),
        language: "en".to_owned(),
        text: "Hello Anna".to_owned(),
        translation_ru: Some("Здравствуйте, Анна".to_owned()),
        facts: vec![navak_ipc::ReplyFact {
            claim: "price 900".to_owned(),
            source: "notes/rates.md".to_owned(),
        }],
        proofread_notes: Some("ok".to_owned()),
    }
}

fn start_reply() -> navak_ipc::StartReply {
    navak_ipc::StartReply {
        session_id: sid("s1"),
        draft: reply_draft(),
    }
}

#[test]
fn resources_kill_should_match_the_golden_json() {
    let request = Request {
        id: 7,
        call: Call::ResourcesKill(kill_process()),
    };
    assert_eq!(
        to_value(&request),
        json!({"id":7,"method":"resources.kill",
            "params":{"session_id":"s1","pid":4242,"created_at":134_000_000_000_000_000_u64}})
    );
    // Without a creation time the engine uses its last snapshot.
    let bare: Request = serde_json::from_value(
        json!({"id":8,"method":"resources.kill","params":{"session_id":"s1","pid":1}}),
    )
    .unwrap();
    assert_eq!(
        bare.call,
        Call::ResourcesKill(navak_ipc::KillProcess {
            session_id: sid("s1"),
            pid: 1,
            created_at: None,
        })
    );
}

#[test]
fn replies_methods_and_event_should_match_the_golden_json() {
    let start = Request {
        id: 1,
        call: Call::RepliesStart(start_reply()),
    };
    assert_eq!(
        to_value(&start),
        json!({"id":1,"method":"replies.start","params":{"session_id":"s1","draft":{
            "channel":"gmail","recipient":"anna@example.com","thread":"t1","language":"en",
            "text":"Hello Anna","translation_ru":"Здравствуйте, Анна",
            "facts":[{"claim":"price 900","source":"notes/rates.md"}],"proofread_notes":"ok"}}})
    );
    let advance = Request {
        id: 2,
        call: Call::RepliesAdvance(navak_ipc::AdvanceReply {
            reply_id: "r1".to_owned(),
            action: navak_ipc::ReplyAction::Approve {
                digest: "ab".to_owned(),
            },
        }),
    };
    assert_eq!(
        to_value(&advance),
        json!({"id":2,"method":"replies.advance","params":{"reply_id":"r1","action":"approve","digest":"ab"}})
    );
    let check: Request = serde_json::from_value(
        json!({"id":3,"method":"replies.advance","params":{"reply_id":"r1","action":"check_facts"}}),
    )
    .unwrap();
    assert_eq!(
        check.call,
        Call::RepliesAdvance(navak_ipc::AdvanceReply {
            reply_id: "r1".to_owned(),
            action: navak_ipc::ReplyAction::CheckFacts,
        })
    );
    let view = navak_ipc::ReplyView {
        id: "r1".to_owned(),
        session_id: sid("s1"),
        stage: "approved".to_owned(),
        problem: None,
        revision: 1,
        digest: "ab".to_owned(),
        channel: "gmail".to_owned(),
        recipient: "anna@example.com".to_owned(),
        thread: None,
        language: "ru".to_owned(),
        text: "Привет".to_owned(),
        translation_ru: None,
        facts: vec![],
        proofread_notes: None,
        steps: vec![navak_ipc::ReplyStep {
            id: "approved".to_owned(),
            required: true,
            done: true,
        }],
        outbox_id: Some("o1".to_owned()),
        sent_id: None,
        created_at: 1,
        updated_at: 2,
    };
    let event = Event::ReplyChanged(Box::new(view.clone()));
    assert_eq!(
        to_value(&event),
        json!({"event":"reply.changed","data":{"id":"r1","session_id":"s1","stage":"approved",
            "revision":1,"digest":"ab","channel":"gmail","recipient":"anna@example.com",
            "language":"ru","text":"Привет","facts":[],
            "steps":[{"id":"approved","required":true,"done":true}],
            "outbox_id":"o1","created_at":1,"updated_at":2}})
    );
    assert_eq!(
        serde_json::from_value::<Event>(to_value(&event)).unwrap(),
        event
    );
    assert!(event.is_engine_wide());
    assert_eq!(event.session_id(), None);
    // The text and the recipient never show in a log line.
    let debug = format!("{event:?} {:?}", start.call);
    assert!(
        !debug.contains("Привет") && !debug.contains("anna@"),
        "{debug}"
    );
    assert_eq!(
        serde_json::to_value(Reply::ReplyView(Box::new(view))).unwrap()["stage"],
        "approved"
    );
}

// ----- added in protocol 1.40 -----

#[test]
fn tails_methods_should_match_the_golden_json() {
    let subscribe = Request {
        id: 1,
        call: Call::ResourcesSubscribe(navak_ipc::ResourcesSubscribe {
            interval_ms: Some(1000),
        }),
    };
    assert_eq!(
        to_value(&subscribe),
        json!({"id":1,"method":"resources.subscribe","params":{"interval_ms":1000}})
    );
    let bare: Request =
        serde_json::from_value(json!({"id":2,"method":"resources.subscribe","params":{}})).unwrap();
    assert_eq!(
        bare.call,
        Call::ResourcesSubscribe(navak_ipc::ResourcesSubscribe::default())
    );
    assert_eq!(
        to_value(&Request {
            id: 3,
            call: Call::ResourcesUnsubscribe
        }),
        json!({"id":3,"method":"resources.unsubscribe"})
    );
    assert_eq!(
        to_value(&Request {
            id: 4,
            call: Call::CompatCheck
        }),
        json!({"id":4,"method":"compat.check"})
    );
    assert_eq!(
        to_value(&Request {
            id: 5,
            call: Call::GhPrView(navak_ipc::GhPrView {
                session_id: sid("s1"),
                number: Some(12),
            }),
        }),
        json!({"id":5,"method":"gh.pr_view","params":{"session_id":"s1","number":12}})
    );
    assert_eq!(
        to_value(&Request {
            id: 6,
            call: Call::GhPrCreate(navak_ipc::GhPrCreate {
                session_id: sid("s1"),
                title: "Fix".to_owned(),
                body: "Why".to_owned(),
                base: None,
                draft: true,
                title_from_commit: false,
            }),
        }),
        json!({"id":6,"method":"gh.pr_create",
            "params":{"session_id":"s1","title":"Fix","body":"Why","draft":true}})
    );
    assert_eq!(
        to_value(&Request {
            id: 7,
            call: Call::GhPush(navak_ipc::GhPush {
                session_id: sid("s1"),
                remote: None,
                branch: Some("feat/x".to_owned()),
            }),
        }),
        json!({"id":7,"method":"gh.push","params":{"session_id":"s1","branch":"feat/x"}})
    );
    assert_eq!(
        to_value(&Request {
            id: 8,
            call: Call::CodexConfigWrite(navak_ipc::CodexConfigWrite {
                edits: vec![navak_ipc::CodexConfigEdit {
                    key_path: "model".to_owned(),
                    value: json!("gpt-5"),
                    merge: navak_ipc::CodexMerge::Replace,
                }],
            }),
        }),
        json!({"id":8,"method":"codex.config.write",
            "params":{"edits":[{"key_path":"model","value":"gpt-5","merge":"replace"}]}})
    );
}

#[test]
fn tails_results_and_events_should_match_the_golden_json() {
    let status = navak_ipc::CompatStatus {
        configured: true,
        cli_version: Some("2.1.400".to_owned()),
        last: Some(navak_ipc::CompatRun {
            cli_version: "2.1.400".to_owned(),
            passed: false,
            exit_code: Some(1),
            started_at: 10,
            took_ms: 5,
            output_tail: "failed".to_owned(),
        }),
        running: false,
    };
    let event = navak_ipc::Event::CompatChecked(Box::new(status));
    assert_eq!(
        to_value(&event),
        json!({"event":"compat.checked","data":{"configured":true,"cli_version":"2.1.400",
            "last":{"cli_version":"2.1.400","passed":false,"exit_code":1,"started_at":10,
                "took_ms":5,"output_tail":"failed"},"running":false}})
    );
    assert!(event.is_engine_wide());
    let pr = navak_ipc::GhPr {
        number: 3,
        title: "Fix".to_owned(),
        state: "OPEN".to_owned(),
        url: "https://example.com/pr/3".to_owned(),
        head: "feat/x".to_owned(),
        base: "main".to_owned(),
        draft: false,
    };
    assert_eq!(
        to_value(&pr),
        json!({"number":3,"title":"Fix","state":"OPEN","url":"https://example.com/pr/3",
            "head":"feat/x","base":"main","draft":false})
    );
    let written = navak_ipc::CodexConfigWritten {
        file: "C:/h/config.toml".to_owned(),
        version: "v2".to_owned(),
        backup: Some("C:/h/config.toml.navak-1.bak".to_owned()),
        overridden: false,
    };
    assert_eq!(
        to_value(&written),
        json!({"file":"C:/h/config.toml","version":"v2",
            "backup":"C:/h/config.toml.navak-1.bak","overridden":false})
    );
}

// ----- added in protocol 1.39 -----

#[test]
fn instructions_methods_should_match_the_golden_json() {
    let read = Request {
        id: 120,
        call: Call::InstructionsRead(navak_ipc::ReadInstructions {
            file: navak_ipc::InstructionsFile::ClaudeMd,
            place: navak_ipc::InstructionsPlace::Project {
                session_id: sid("s1"),
            },
        }),
    };
    let write = Request {
        id: 121,
        call: Call::InstructionsWrite(navak_ipc::WriteInstructions {
            file: navak_ipc::InstructionsFile::AgentsMd,
            place: navak_ipc::InstructionsPlace::Global,
            text: "# Rules\n".to_owned(),
            base: String::new(),
        }),
    };
    let golden = [
        json!({"id":120,"method":"instructions.read",
            "params":{"file":"CLAUDE.md","scope":"project","session_id":"s1"}}),
        json!({"id":121,"method":"instructions.write",
            "params":{"file":"AGENTS.md","scope":"global","text":"# Rules\n","base":""}}),
    ];
    for (request, golden) in [read, write].iter().zip(golden) {
        assert_eq!(to_value(request), golden);
        assert_eq!(&serde_json::from_value::<Request>(golden).unwrap(), request);
        assert!(Call::METHODS.contains(&request.call.method()));
    }

    let view = navak_ipc::InstructionsView {
        path: r"C:\work\CLAUDE.md".to_owned(),
        exists: true,
        text: "# A\n".to_owned(),
        fingerprint: "ab".repeat(32),
    };
    let written = navak_ipc::InstructionsWritten {
        path: r"C:\work\CLAUDE.md".to_owned(),
        fingerprint: "cd".repeat(32),
        backup: Some(r"C:\work\CLAUDE.md.bak".to_owned()),
    };
    assert_eq!(
        to_value(&Reply::Instructions(Box::new(view.clone()))),
        json!({"path":"C:\\work\\CLAUDE.md","exists":true,"text":"# A\n",
            "fingerprint":"ab".repeat(32)})
    );
    assert_eq!(
        to_value(&Reply::InstructionsWritten(written)),
        json!({"path":"C:\\work\\CLAUDE.md","fingerprint":"cd".repeat(32),
            "backup":"C:\\work\\CLAUDE.md.bak"})
    );
    let global = navak_ipc::ReadInstructions {
        file: navak_ipc::InstructionsFile::AgentsMd,
        place: navak_ipc::InstructionsPlace::Global,
    };
    assert!(Reply::Instructions(Box::new(view)).fits(&Call::InstructionsRead(global)));
    // Any other name is not a file the engine knows.
    assert!(
        Call::from_parts(
            "instructions.read",
            Some(json!({"file":"secrets.txt","scope":"global"}))
        )
        .is_err()
    );
}

// ----- added in protocol 1.44 -----

#[test]
fn a_hidden_project_should_match_the_golden_json_and_an_old_line_should_read_as_shown() {
    let project = navak_core::model::Project {
        id: navak_core::model::ProjectId(3),
        path: r"C:\Temp\.tmpNargmr".into(),
        name: ".tmpNargmr".into(),
        hidden: Some(navak_core::model::HiddenReason::Temporary),
    };
    assert_eq!(
        to_value(&project),
        json!({"id":3,"path":"C:\\Temp\\.tmpNargmr","name":".tmpNargmr","hidden":"temporary"})
    );
    // A 1.42 engine's line has no mark: a real project.
    let old: navak_core::model::Project =
        serde_json::from_value(json!({"id":1,"path":"C:\\p","name":"p"})).unwrap();
    assert_eq!(old.hidden, None);
    assert!(Reply::Projects(vec![project]).fits(&Call::ProjectsList));
}

#[test]
fn preview_config_accepts_only_session_identity() {
    let call = Call::PreviewConfig(navak_ipc::PreviewConfigRequest {
        session_id: sid("s1"),
    });
    assert_eq!(
        to_value(&call),
        serde_json::json!({"method":"preview.config","params":{"session_id":"s1"}})
    );
    for extra in ["cwd", "path", "command", "env"] {
        let mut params = serde_json::json!({"session_id":"s1"});
        params[extra] = "do-not-read".into();
        assert!(Call::from_parts("preview.config", Some(params)).is_err());
    }
    assert!(Call::from_parts("preview.config", None).is_err());
}

#[test]
fn a_legacy_preview_server_has_no_selection_and_review_accepts_no_command() {
    let entry = serde_json::from_value::<navak_ipc::PreviewEntry>(serde_json::json!({
        "kind":"server","name":"web","port":3000
    }))
    .unwrap();
    assert!(matches!(
        entry,
        navak_ipc::PreviewEntry::Server {
            selection: None,
            ..
        }
    ));
    assert!(
        Call::from_parts(
            "preview.review",
            Some(serde_json::json!({
                "session_id":"s","selection":"opaque","operation_id":"op","command":"ignored"
            }))
        )
        .is_err()
    );
}

#[test]
fn theme_exchange_accepts_only_the_saved_theme_and_its_clock() {
    let stamp = json!({"wall":22,"counter":5,"machine":"6badc0de-e5ca-4e00-8000-123456789abc"});
    let incoming = json!({"theme":"system", "stamp":stamp});
    let call = Call::from_parts("sync.theme", Some(json!({"incoming":incoming}))).unwrap();
    assert_eq!(
        to_value(&call),
        json!({"method":"sync.theme","params":{"incoming":incoming}})
    );
    assert!(matches!(
        Call::from_parts("sync.theme", None),
        Ok(Call::SyncTheme(_))
    ));
    for invalid in [
        json!({"accent":"test-only-sensitive-value"}),
        json!({"incoming":{"theme":"test-only-sensitive-value","stamp":stamp}}),
        json!({"incoming":{"theme":"dark","stamp":stamp,"private":"test-only-sensitive-value"}}),
        json!({"incoming":{"theme":"light","stamp":{"machine":"test-only-sensitive-value","wall":2,"counter":0}}}),
        json!({"incoming":{"theme":"dark","stamp":{"machine":stamp["machine"],"wall":2,"counter":0,"extra":"test-only-sensitive-value"}}}),
    ] {
        let error = Call::from_parts("sync.theme", Some(invalid)).unwrap_err();
        assert_eq!(error.code, ErrorCode::BadRequest);
        assert!(!error.message.contains("test-only-sensitive-value"));
    }
}
#[test]
fn desktop_cards_refuse_identity_claims_from_the_caller() {
    let params = serde_json::json!({"session_id":"fixture","process_id":12,"level":"click"});
    assert!(Call::from_parts("desktop.request_access", Some(params.clone())).is_ok());
    for field in ["path", "publisher", "category", "approved", "revision"] {
        let mut forged = params.clone();
        forged[field] = "fixture".into();
        assert!(Call::from_parts("desktop.request_access", Some(forged)).is_err());
    }
}

#[test]
fn browser_recovery_does_not_change_old_wire_shapes_or_expose_new_offers() {
    use navak_ipc::{
        BrowserHostRecovery, BrowserHostSync, BrowserPairPort, BrowserPairPorts, BrowserPairState,
        BrowserPairTicket, BrowserResumePhase, HostStopState, NativeBrowserFamily,
    };
    let mut poll = BrowserHostSync {
        stop: HostStopState {
            family: None,
            stopped: true,
            receipt: None,
        },
        confirm: None,
        tabs_capable: false,
        recovery: None,
        tab_event: None,
    };
    let legacy = serde_json::to_value(&poll).unwrap();
    assert!(legacy.get("recovery").is_none());
    assert_eq!(
        serde_json::from_value::<BrowserHostSync>(legacy).unwrap(),
        poll
    );
    poll.recovery = Some(BrowserHostRecovery {
        stop_sequence: 2,
        decision: None,
    });
    assert_eq!(
        serde_json::to_value(&poll).unwrap()["recovery"]["stop_sequence"],
        2
    );
    let view = BrowserPairPorts {
        stopped: true,
        browser_ports: vec![BrowserPairPort {
            port: "fixture".into(),
            family: NativeBrowserFamily::Chromium,
            pairing: BrowserPairState::Recovering {
                ticket: BrowserPairTicket {
                    id: "fresh".into(),
                    code: "01345678".into(),
                },
                phase: BrowserResumePhase::PopupConfirmed,
            },
        }],
    };
    assert_eq!(view.clone().for_minor(83), view);
    for minor in [81, 82] {
        let old = view.clone().for_minor(minor);
        assert_eq!(old.browser_ports[0].pairing, BrowserPairState::Available);
        let mut partial = view.clone();
        partial.stopped = false;
        assert!(partial.for_minor(minor).browser_ports.is_empty());
    }
}

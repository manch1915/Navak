use super::*;

#[path = "../../../navak-telegram/tests/common/mod.rs"]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod fixture;
mod owner_branch;
mod owner_reply;
mod restart;

use std::sync::atomic::{AtomicUsize, Ordering};

use navak_telegram::{ApiConfig, Owner, StatePort, WallClock};
use serde_json::json;

struct TestCredential(String);

impl Drop for TestCredential {
    fn drop(&mut self) {
        let _ = navak_win::credential::delete(&self.0);
    }
}

struct CountLists(Arc<AtomicUsize>);

#[tokio::test]
async fn request_buttons_authorize_one_visible_choice_for_the_linked_account() {
    use navak_core::request::{
        PendingRequest, QuestionAnswer, RequestAnswer, RequestDecision, RequestId,
    };
    use navak_telegram::PermissionChoice;
    use std::collections::HashMap;
    use std::sync::Mutex;
    #[derive(Default)]
    struct Open {
        waiting: Mutex<HashMap<RequestId, PendingRequest>>,
        answered: Mutex<Vec<RequestAnswer>>,
    }
    impl requests::Requests for Open {
        fn open(&self, id: &RequestId) -> Option<(PendingRequest, Arc<serde_json::Value>)> {
            self.waiting.lock().unwrap().get(id).cloned().map(|p| {
                let input = Arc::new(p.input.clone());
                (p, input)
            })
        }
        async fn answer(
            &self,
            id: &RequestId,
            answer: RequestAnswer,
        ) -> navak_sessions::Result<()> {
            self.waiting
                .lock()
                .unwrap()
                .remove(id)
                .ok_or_else(|| navak_sessions::Error::RequestNotOpen(id.clone()))?;
            self.answered.lock().unwrap().push(answer);
            Ok(())
        }
    }
    let requests = Open::default();
    let filter = Filter(Masking::detached());
    let state = BotStore {
        db: Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap(),
        bot: 7,
    };
    state
        .save_owner(Owner {
            user_id: 11,
            chat_id: 11,
        })
        .unwrap();
    let button = Decision::Permission {
        request_id: "p".into(),
        choice: PermissionChoice::AllowOnce,
    };
    let via = |user| Via {
        telegram_user_id: user,
        update_id: 1,
    };
    let input = json!({"file_path":"README.md"});
    let mut permission: PendingRequest = serde_json::from_value(
        json!({"id":"p","session_id":"s","kind":"permission","tool_name":"Read","opened_at":1,
        "input": input, "allowed_decisions":["allow_once","deny","allow_session"]}),
    )
    .unwrap();
    requests
        .waiting
        .lock()
        .unwrap()
        .insert(permission.id.clone(), permission.clone());
    let context = (&requests, &state, &filter);
    let click = |d: &Decision, user| {
        let decision = d.clone();
        async move { requests::decide(context.0, context.1, context.2, &decision, via(user)).await }
    };
    assert_eq!(click(&button, 12).await.unwrap(), Decided::Refused);
    assert_eq!(
        click(
            &Decision::Answer {
                request_id: "p".into(),
                option: 0
            },
            11
        )
        .await
        .unwrap(),
        Decided::Refused
    );
    assert!(requests.answered.lock().unwrap().is_empty());
    assert_eq!(click(&button, 11).await.unwrap(), Decided::Applied);
    assert_eq!(click(&button, 11).await.unwrap(), Decided::Closed);
    assert_eq!(
        requests.answered.lock().unwrap().as_slice(),
        &[RequestAnswer::new(RequestDecision::AllowOnce)]
    );
    permission.allowed_decisions = vec![RequestDecision::AllowSession, RequestDecision::Deny];
    requests
        .waiting
        .lock()
        .unwrap()
        .insert(permission.id.clone(), permission.clone());
    assert_eq!(click(&button, 11).await.unwrap(), Decided::Refused);
    permission
        .allowed_decisions
        .push(RequestDecision::AllowOnce);
    for shell in [
        navak_sessions::ACP_EXECUTE_TOOL,
        navak_sessions::ACP_UNCLEAR_TOOL,
        navak_sessions::ACP_UNREADABLE_TOOL,
    ] {
        let mut opaque = permission.clone();
        opaque.tool_name = shell.into();
        opaque.input = json!({});
        requests
            .waiting
            .lock()
            .unwrap()
            .insert(opaque.id.clone(), opaque.clone());
        let Some(navak_telegram::Notification::PermissionRequest { choices, .. }) =
            requests::notice(opaque, &filter)
        else {
            panic!("expected permission notice")
        };
        assert_eq!(choices, [PermissionChoice::Deny]);
        assert_eq!(click(&button, 11).await.unwrap(), Decided::Refused);
    }
    permission.input = json!({"command":"synthetic hidden argument"});
    requests
        .waiting
        .lock()
        .unwrap()
        .insert(permission.id.clone(), permission.clone());
    assert_eq!(click(&button, 11).await.unwrap(), Decided::Refused);
    assert_eq!(
        click(
            &Decision::Permission {
                request_id: "p".into(),
                choice: PermissionChoice::Deny
            },
            11
        )
        .await
        .unwrap(),
        Decided::Applied
    );
    assert_eq!(
        requests.answered.lock().unwrap()[1],
        RequestAnswer::new(RequestDecision::Deny)
    );

    let mut question:PendingRequest=serde_json::from_value(json!({"id":"q","session_id":"s","kind":"question","tool_name":"AskUserQuestion","opened_at":1,
        "input":{"questions":[{"question":"Which colour?","header":"Colour","multiSelect":false,
             "options":[{"label":"Red","description":"Choose red."},{"label":"Blue","description":"Choose blue."}]}]},"allowed_decisions":["allow_once","deny"]})).unwrap();
    let choice = Decision::Answer {
        request_id: "q".into(),
        option: 1,
    };
    requests
        .waiting
        .lock()
        .unwrap()
        .insert(question.id.clone(), question.clone());
    assert_eq!(
        click(
            &Decision::Permission {
                request_id: "q".into(),
                choice: PermissionChoice::AllowOnce
            },
            11
        )
        .await
        .unwrap(),
        Decided::Refused
    );
    assert_eq!(
        click(
            &Decision::Answer {
                request_id: "q".into(),
                option: 5
            },
            11
        )
        .await
        .unwrap(),
        Decided::Refused
    );
    assert_eq!(click(&choice, 11).await.unwrap(), Decided::Applied);
    let mut expected = RequestAnswer::new(RequestDecision::AllowOnce);
    expected.answers = Some([("Which colour?".into(), QuestionAnswer::One("Blue".into()))].into());
    assert_eq!(requests.answered.lock().unwrap()[2], expected);
    assert_eq!(click(&choice, 11).await.unwrap(), Decided::Closed);
    let base = question.input.clone();
    filter.0.learn("hidden-answer-value");
    for (path, value) in [
        ("/questions/0/options/1/label", json!("hidden-answer-value")),
        (
            "/questions/0/options/1/label",
            json!("a label longer than the visible Telegram button"),
        ),
        ("/questions/0/options/1/label", json!("red")),
        ("/questions/0/multiSelect", json!(true)),
        (
            "/questions/0/options/1",
            json!({"label":"Blue","value":"different"}),
        ),
    ] {
        question.input = base.clone();
        *question.input.pointer_mut(path).unwrap() = value;
        requests
            .waiting
            .lock()
            .unwrap()
            .insert(question.id.clone(), question.clone());
        assert!(
            matches!(requests::notice(question.clone(),&filter), Some(navak_telegram::Notification::AgentQuestion{options,..}) if options.is_empty())
        );
        assert_eq!(click(&choice, 11).await.unwrap(), Decided::Refused);
    }
    question.input = base;
    requests
        .waiting
        .lock()
        .unwrap()
        .insert(question.id.clone(), question.clone());
    state.clear_owner().unwrap();
    assert_eq!(click(&choice, 11).await.unwrap(), Decided::Refused);
    state
        .save_owner(Owner {
            user_id: 12,
            chat_id: 12,
        })
        .unwrap();
    assert_eq!(click(&choice, 11).await.unwrap(), Decided::Refused);
    requests.waiting.lock().unwrap().remove(&question.id);
    assert_eq!(click(&choice, 12).await.unwrap(), Decided::Closed);
    assert_eq!(requests.answered.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn live_notices_mask_events_and_start_a_new_subscription_per_owner() {
    use navak_core::event::{AgentEvent, ToolKind};
    use navak_core::model::{AgentKind, NewSession, SessionClass};
    use navak_core::outbox::{NewOutboxEntry, OutboxState, OutboxStep, TextSource};
    use navak_sessions::ManagerEvent;
    use tokio::sync::broadcast;
    const BOT: i64 = 312;
    const HIDDEN: &str = "synthetic/private-credential-value";
    struct Buttons(BotStore, crate::outbox::Outbox);
    impl EnginePort for Buttons {
        async fn sessions(&self) -> Result<Vec<SessionInfo>, EngineError> {
            unreachable!()
        }
        async fn send_to_session(
            &self,
            _: &str,
            _: &str,
            _: Via,
        ) -> Result<Delivered, EngineError> {
            unreachable!()
        }
        async fn decide(&self, decision: &Decision, via: Via) -> Result<Decided, EngineError> {
            let Decision::Outbox {
                outbox_id,
                revision,
                choice,
            } = decision
            else {
                unreachable!()
            };
            decide_outbox(
                &self.0,
                Some(&self.1),
                &Branches::default(),
                outbox_id.clone(),
                *revision,
                *choice,
                via,
            )
            .await
        }
    }
    let updates = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let queue = updates.clone();
    let server = fixture::Server::start(move |i, seen| match seen.method.as_str() {
        "getMe" => fixture::Reply::ok(json!({"id":BOT,"is_bot":true,"first_name":"Fixture"})),
        "getUpdates" => fixture::Reply::ok(json!(std::mem::take(&mut *queue.lock().unwrap()))).delayed(Duration::from_millis(20)),
        "sendMessage" => {
            let text = seen.body["text"].as_str().unwrap();
            let id = if text.contains("live-target") {201} else if text.contains("Reply preview") {202} else if text.contains("Revised preview") {203} else { i+1000 };
            fixture::Reply::ok(json!({"message_id":id,"chat":{"id":seen.body["chat_id"],"type":"private"},"date":1}))
        }
        _ => fixture::Reply::ok(json!(true)),
    })
    .await;
    let store = Store::spawn(navak_store::Db::open_in_memory().unwrap()).unwrap();
    let id = store
        .call(|db| {
            db.create_session(&NewSession {
                provider: None,
                agent: AgentKind::Claude,
                cwd: r"C:\synthetic".into(),
                title: Some("Notice session".into()),
                class: SessionClass::Interactive,
                model: None,
                effort: None,
                permission_mode: None,
                mcp_profile: None,
            })
            .map(|s| s.id)
        })
        .await
        .unwrap();
    let masking = Masking::detached();
    masking.learn(HIDDEN);
    let notices = Notices::default();
    let sink = notices.clone();
    let outbox =
        crate::outbox::Outbox::with_publish(store.clone(), Arc::new(move |e| sink.outbox_event(e)));
    let entry = |key: &str, target: &str| NewOutboxEntry {
        session_id: id.clone(),
        class: "publish".into(),
        recipient: target.into(),
        text: "whole command must stay local".into(),
        idempotency_key: key.into(),
        source: TextSource::Agent,
        cwd: None,
        translation: None,
        created_at: WallClock::system().now() * 1000,
    };
    let sends = || {
        server
            .seen()
            .into_iter()
            .filter(|r| r.method == "sendMessage")
            .collect::<Vec<_>>()
    };
    let (session_events, _) = broadcast::channel(2);
    let failed = |body: &str| ManagerEvent::StateChanged {
        session_id: id.clone(),
        state: SessionState::Failed,
        last_error: Some(body.into()),
    };
    let config = ServiceConfig {
        api: ApiConfig {
            base_url: server.base.clone(),
            require_https: false,
            ..Default::default()
        },
        send_interval: Duration::from_millis(1),
        ..Default::default()
    };
    let token = Token(Some(fixture::token()));
    for user in [fixture::OWNER, fixture::STRANGER] {
        let owner = Owner {
            user_id: user,
            chat_id: user,
        };
        let state = BotStore {
            bot: BOT,
            db: store.clone(),
        };
        state.save_owner(owner).unwrap();
        let (before, _) = outbox
            .enqueue(entry(&format!("before-{user}"), "offline-target"))
            .await
            .unwrap();
        let _ = session_events.send(failed("before link"));
        let cancel = CancellationToken::new();
        let (connected, ready) = tokio::sync::oneshot::channel();
        let run = run(
            &token,
            store.clone(),
            |_| Buttons(state.clone(), outbox.clone()),
            (masking.clone(), None),
            |handle| {
                // Fill a tiny local event buffer before polling to exercise Lagged deterministically.
                notices.attach(
                    &handle,
                    || {
                        let rx = session_events.subscribe();
                        for _ in 0..3 {
                            let _ = session_events.send(ManagerEvent::SessionDeleted(id.clone()));
                        }
                        rx
                    },
                    &store,
                    &masking,
                );
                let _ = connected.send(());
            },
            config.clone(),
            cancel.clone(),
        );
        let drive = async {
            ready.await.unwrap();
            let wait_text = |needle: &'static str| {
                let get = &sends;
                async move {
                    tokio::time::timeout(Duration::from_secs(5), async {
                        while !get().iter().any(|s| {
                            s.body["chat_id"] == user
                                && s.body["text"].as_str().unwrap_or("").contains(needle)
                        }) {
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                    .await
                    .unwrap();
                }
            };
            // On this single-thread executor the subscriber cannot run between these
            // 96 synchronous sends into the 64-slot channel.
            if user == fixture::OWNER {
                let inputs: Vec<_> = (0..96)
                    .map(|n| {
                        let mut draft = entry(
                            &format!("reply:burst:{n}"),
                            &format!("burst-recipient-{n:03}"),
                        );
                        draft.class = crate::replies::REPLY_CLASS.into();
                        draft.text = if n == 1 { "superseded-draft" } else { "burst" }.into();
                        draft
                    })
                    .collect();
                let mut local_preview = entry("preview:local", "fixture-local-preview");
                local_preview.class = navak_store::PREVIEW_LAUNCH_CLASS.into();
                let signals = store
                    .call(move |db| {
                        db.edit_outbox(&before.id, "edited after link", None, 100)?;
                        let (preview, _) = db.enqueue_outbox(&local_preview)?;
                        let mut signals = vec![navak_ipc::Event::OutboxAdded {
                            entry: Box::new(preview),
                        }];
                        for input in &inputs {
                            let (created, _) = db.enqueue_outbox(input)?;
                            signals.push(navak_ipc::Event::OutboxAdded {
                                entry: Box::new(created.clone()),
                            });
                            if input.recipient.ends_with("000") {
                                db.outbox_step(&navak_store::OutboxChange {
                                    id: created.id,
                                    step: OutboxStep::Reject,
                                    actor: navak_core::outbox::OutboxActor::Owner,
                                    at: 101,
                                    operation_id: None,
                                    failure: None,
                                    expected_revision: None,
                                    result: None,
                                })?;
                            } else if input.recipient.ends_with("001") {
                                db.edit_outbox(&created.id, "revised", None, 102)?;
                            }
                        }
                        Ok(signals)
                    })
                    .await
                    .unwrap();
                for event in &signals {
                    notices.outbox_event(event);
                }
                wait_text("burst-recipient-095").await;
                assert!(!sends().iter().any(|r| {
                    r.body["text"]
                        .as_str()
                        .unwrap_or("")
                        .contains("fixture-local-preview")
                }));
                let burst: Vec<_> = sends()
                    .into_iter()
                    .filter(|r| {
                        r.body["text"]
                            .as_str()
                            .unwrap()
                            .contains("burst-recipient-")
                    })
                    .collect();
                assert_eq!(burst.len(), 95);
                for (n, card) in (1..96).zip(burst) {
                    assert!(
                        card.body["text"]
                            .as_str()
                            .unwrap()
                            .contains(&format!("burst-recipient-{n:03}"))
                    );
                }
            }
            session_events
                .send(ManagerEvent::Agent {
                    session_id: id.clone(),
                    event: AgentEvent::ToolCallStarted {
                        id: "tool".into(),
                        name: "tool".into(),
                        parent_tool_use_id: None,
                        tool_kind: Some(ToolKind::Shell),
                        canonical: None,
                    },
                })
                .unwrap();
            wait_text("Shell").await;
            session_events
                .send(ManagerEvent::Agent {
                    session_id: id.clone(),
                    event: AgentEvent::Status {
                        status: "requesting".into(),
                    },
                })
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !server.seen().iter().any(|r| {
                    r.method == "editMessageText"
                        && r.body["chat_id"] == user
                        && r.body["text"].as_str().unwrap_or("").contains("requesting")
                }) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let finish=serde_json::from_value(json!({"outcome":"completed","duration_ms":1,
                "result":format!("finished {HIDDEN} C:\\synthetic\\secret one two three four five six seven eight nine ten forbidden-tail")})).unwrap();
            session_events
                .send(ManagerEvent::Agent {
                    session_id: id.clone(),
                    event: AgentEvent::TurnCompleted(finish),
                })
                .unwrap();
            wait_text("finished").await;
            let question=serde_json::from_value(json!({"id":"ask","session_id":id,"kind":"question","tool_name":"AskUserQuestion","opened_at":1,
                "input":{"questions":[{"question":format!("Which option {HIDDEN}?"),"options":[{"label":"never-send-this"}]}]}})).unwrap();
            session_events
                .send(ManagerEvent::RequestOpened(Box::new(question)))
                .unwrap();
            wait_text("Which option").await;
            session_events
                .send(failed(&format!("Failure for {user} {HIDDEN}")))
                .unwrap();
            wait_text("Failure for").await;
            let (draft, _) = outbox
                .enqueue(entry(&format!("live-{user}"), "live-target"))
                .await
                .unwrap();
            wait_text("live-target").await;
            let mut reply = entry(&format!("reply:fixture:{user}"), "owner target");
            reply.class = crate::replies::REPLY_CLASS.into();
            reply.text = format!(
                "Reply preview {HIDDEN} one two three four five six seven eight nine ten forbidden-tail"
            );
            let (reply_entry, inserted) = outbox.enqueue(reply.clone()).await.unwrap();
            assert!(inserted);
            assert!(!outbox.enqueue(reply).await.unwrap().1);
            wait_text("Reply preview").await;
            let revised = outbox
                .edit(navak_ipc::EditOutbox {
                    id: reply_entry.id.clone(),
                    text: format!("Revised preview {HIDDEN}"),
                    translation: None,
                })
                .await
                .unwrap();
            assert_eq!(revised.revision, reply_entry.revision + 1);
            wait_text("Revised preview").await;
            for (entry, target, message_id, index, step, expected) in [
                (
                    draft,
                    "live-target",
                    201,
                    0,
                    OutboxStep::Reject,
                    OutboxState::Rejected,
                ),
                (
                    revised,
                    "Revised preview",
                    203,
                    1,
                    OutboxStep::Postpone,
                    OutboxState::Pending,
                ),
            ] {
                let message = sends()
                    .into_iter()
                    .find(|s| {
                        s.body["chat_id"] == user
                            && s.body["text"].as_str().unwrap().contains(target)
                    })
                    .unwrap();
                let key =
                    message.body["reply_markup"]["inline_keyboard"][0][index]["callback_data"]
                        .as_str()
                        .unwrap();
                let mut press = fixture::press(user * 10 + message_id, user, user, key);
                press["callback_query"]["message"]["message_id"] = json!(message_id);
                updates.lock().unwrap().push(press);
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let id = entry.id.clone();
                        let (log, state) = store
                            .call(move |db| Ok((db.outbox_log(&id)?, db.outbox_entry(&id)?.state)))
                            .await
                            .unwrap();
                        if log
                            .iter()
                            .any(|r| r.step == step && r.telegram_user_id == Some(user))
                        {
                            assert_eq!(state, expected);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap();
            }
            // A later event on the same channel witnesses any extra card caused by Postpone.
            outbox
                .enqueue(entry(&format!("after-postpone-{user}"), "after-postpone"))
                .await
                .unwrap();
            wait_text("after-postpone").await;
            assert_eq!(
                sends()
                    .iter()
                    .filter(|s| s.body["chat_id"] == user
                        && s.body["text"].as_str().unwrap().contains("Revised preview"))
                    .count(),
                1
            );
            assert!(server.seen().iter().any(|s| matches!(
                s.method.as_str(),
                "editMessageText" | "editMessageReplyMarkup"
            ) && s.body["chat_id"] == user
                && s.body["message_id"] == 202));
            notices.detach();
            state.clear_owner().unwrap();
            cancel.cancel();
        };
        let (ended, ()) = tokio::join!(run, drive);
        assert_eq!(ended.unwrap(), StopReason::Cancelled);
    }
    let messages = sends();
    assert_eq!(messages.len(), 16 + 95);
    for msg in messages {
        let body = &msg.body;
        let text = body["text"].as_str().unwrap();
        assert!(text.contains("Notice session"));
        assert_eq!(body["protect_content"], true);
        if [
            "live-target",
            "Reply preview",
            "Revised preview",
            "after-postpone",
            "burst-recipient-",
        ]
        .iter()
        .any(|&part| text.contains(part))
        {
            let labels: Vec<_> = body["reply_markup"]["inline_keyboard"][0]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["text"].as_str().unwrap())
                .collect();
            assert_eq!(labels, ["Отклонить", "Отложить"]);
        } else {
            assert!(body["reply_markup"].is_null());
        }
        for forbidden in [
            HIDDEN,
            "private-credential",
            "C:\\synthetic",
            "forbidden-tail",
            "never-send-this",
            "whole command",
            "before link",
            "offline-target",
            "superseded-draft",
        ] {
            assert!(!text.contains(forbidden), "{text}");
        }
        if text.contains("Failure for") {
            assert!(text.contains(&body["chat_id"].to_string()));
        }
    }
}

struct RetryInput {
    attempts: Arc<AtomicUsize>,
    stop: CancellationToken,
}

impl EnginePort for RetryInput {
    async fn sessions(&self) -> Result<Vec<SessionInfo>, EngineError> {
        Ok(vec![SessionInfo {
            id: "picked".into(),
            name: "Picked".into(),
            busy: false,
        }])
    }
    async fn decide(&self, _: &Decision, _: Via) -> Result<Decided, EngineError> {
        panic!("unexpected decision")
    }
    async fn send_to_session(
        &self,
        session: &str,
        text: &str,
        via: Via,
    ) -> Result<Delivered, EngineError> {
        assert_eq!(
            (session, text, via.telegram_user_id, via.update_id),
            ("picked", "message", fixture::OWNER, 2)
        );
        match self.attempts.fetch_add(1, Ordering::SeqCst) {
            0 => {
                self.stop.cancel();
                Err(EngineError::new("shutdown before acceptance"))
            }
            1 => Err(EngineError::new("temporarily unavailable")),
            2 => Ok(Delivered::Accepted),
            _ => panic!("duplicate delivery"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selection_and_text_in_one_batch_retry_the_same_target_after_restart() {
    use navak_telegram::UpdateStore;
    const BOT: i64 = 97;
    let owner = Owner {
        user_id: fixture::OWNER,
        chat_id: fixture::OWNER,
    };
    let key = std::sync::Mutex::new(None::<String>);
    let server = fixture::Server::start(move |_, seen| match seen.method.as_str() {
        "getMe" => fixture::Reply::ok(json!({"id":BOT,"is_bot":true,"first_name":"test"})),
        "getUpdates" if seen.body["offset"].is_null() => {
            fixture::Reply::ok(json!([fixture::private_text(
                0,
                owner.user_id,
                "/sessions"
            )]))
        }
        "getUpdates" if seen.body["offset"] == 1 => {
            if let Some(key) = key.lock().unwrap().as_ref() {
                let mut press = fixture::press(1, owner.user_id, owner.chat_id, key);
                press["callback_query"]["message"]["message_id"] = json!(90);
                fixture::Reply::ok(json!([
                    press,
                    fixture::private_text(2, owner.user_id, "message")
                ]))
            } else {
                fixture::Reply::ok(json!([])).delayed(Duration::from_millis(10))
            }
        }
        "getUpdates" if seen.body["offset"] == 3 => {
            let mut unknown = fixture::private_text(3, owner.user_id, "reply");
            unknown["message"]["reply_to_message"] = json!({"message_id":999});
            let mut foreign = fixture::private_text(4, owner.user_id, "foreign");
            foreign["message"]["external_reply"] = json!({"chat":{"id":42}});
            fixture::Reply::ok(json!([unknown, foreign]))
        }
        "getUpdates" => fixture::Reply::error(409, "fixture done", None),
        "sendMessage" => {
            if let Some(data) = seen
                .body
                .pointer("/reply_markup/inline_keyboard/0/0/callback_data")
                .and_then(|v| v.as_str())
            {
                *key.lock().unwrap() = Some(data.into());
            }
            fixture::Reply::ok(
                json!({"message_id":90,"chat":{"id":owner.chat_id,"type":"private"},"date":1}),
            )
        }
        _ => fixture::Reply::ok(json!(true)),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let attempts = Arc::new(AtomicUsize::new(0));
    for generation in 1..=2 {
        let mut state = BotStore {
            db: Store::open(&path).unwrap(),
            bot: BOT,
        };
        if generation == 1 {
            state.save_owner(owner).unwrap();
            state.select_session(owner, Some("previous")).unwrap();
        } else {
            assert_eq!(
                state.selected_session(owner).unwrap().as_deref(),
                Some("picked")
            );
            assert_eq!(state.next_pending().unwrap().unwrap().0, 2);
            state.select_session(owner, Some("different")).unwrap();
        }
        let cancel = CancellationToken::new();
        let port = RetryInput {
            attempts: attempts.clone(),
            stop: cancel.clone(),
        };
        let (handle, _) = watch::channel(None);
        let config = ServiceConfig {
            api: ApiConfig {
                base_url: server.base.clone(),
                require_https: false,
                ..Default::default()
            },
            poll: navak_telegram::PollConfig {
                clock: WallClock::fixed(1_796_000_000),
                backoff_first: Duration::from_millis(5),
                ..Default::default()
            },
            generation,
            ..Default::default()
        };
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            run(
                &Token(Some(fixture::token())),
                state.db,
                |id| {
                    assert_eq!(id, BOT);
                    port
                },
                (Masking::detached(), None),
                |running| {
                    handle.send_replace(Some(running));
                },
                config,
                cancel,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            result,
            if generation == 1 {
                StopReason::Cancelled
            } else {
                StopReason::Conflict
            }
        );
    }
    let mut state = BotStore {
        db: Store::open(&path).unwrap(),
        bot: BOT,
    };
    assert!(state.next_pending().unwrap().is_none());
    assert_eq!(state.resume_offset().unwrap(), Some(5));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

impl EnginePort for CountLists {
    async fn sessions(&self) -> Result<Vec<SessionInfo>, EngineError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
    async fn decide(&self, _: &Decision, _: Via) -> Result<Decided, EngineError> {
        panic!("unexpected decision")
    }
    async fn send_to_session(&self, _: &str, _: &str, _: Via) -> Result<Delivered, EngineError> {
        panic!("unexpected session input")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_settings_pair_only_after_confirmation_and_disable_revokes_the_link() {
    use navak_ipc::{SecretValue, TelegramPairing, TelegramSettings as Action};
    const BOT: i64 = 9988;
    let updates = Arc::new(std::sync::Mutex::new(Vec::new()));
    let queue = updates.clone();
    let server = fixture::Server::start(move |_, seen| match seen.method.as_str() {
        "getMe" => fixture::Reply::ok(
            json!({"id":BOT,"is_bot":true,"first_name":"Test","username":"fixture_bot"}),
        ),
        "getUpdates" => fixture::Reply::ok(serde_json::Value::Array(std::mem::take(
            &mut *queue.lock().unwrap(),
        )))
        .delayed(Duration::from_millis(5)),
        "sendMessage" => fixture::Reply::ok(
            json!({"message_id":12,"date":1,"chat":{"id":fixture::OWNER,"type":"private"}}),
        ),
        _ => fixture::Reply::ok(json!(true)),
    })
    .await;
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path().join("navak.db")).unwrap();
    let manager = SessionManager::new(
        store.clone(),
        navak_sessions::ManagerConfig::new(r"C:\nonexistent\fixture.exe"),
    )
    .await
    .unwrap();
    let masking = Masking::detached();
    let prefix = format!("NavakTest/telegram-{}/", uuid::Uuid::new_v4());
    let credential = TestCredential(credential_target(Some(&prefix)));
    let mut settings = Settings::new(
        store.clone(),
        manager,
        masking.clone(),
        Some(&prefix),
        false,
        (false, None),
    );
    settings.use_fixture(ServiceConfig {
        api: ApiConfig {
            base_url: server.base.clone(),
            require_https: false,
            ..Default::default()
        },
        ..Default::default()
    });

    settings
        .apply(Action::SetToken {
            token: SecretValue::new(fixture::TOKEN),
        })
        .await
        .unwrap();
    assert!(Token::load(Some(&prefix), &masking).unwrap().present());
    assert!(!masking.mask(fixture::TOKEN).contains(fixture::SECRET));
    let mut handle = settings.handle();
    tokio::time::timeout(Duration::from_secs(10), handle.wait_for(Option::is_some))
        .await
        .unwrap()
        .unwrap();
    let code = settings
        .apply(Action::IssueCode)
        .await
        .unwrap()
        .code
        .unwrap();
    updates.lock().unwrap().push(fixture::private_text(
        22,
        fixture::OWNER,
        &format!("/start {}", code.expose()),
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        while !matches!(
            settings.apply(Action::Status).await.unwrap().pairing,
            TelegramPairing::Candidate { .. }
        ) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        settings
            .apply(Action::Confirm {
                user_id: fixture::STRANGER
            })
            .await
            .is_err()
    );
    assert_eq!(store.call(|db| db.telegram_owner(BOT)).await.unwrap(), None);
    assert_eq!(
        settings
            .apply(Action::Confirm {
                user_id: fixture::OWNER
            })
            .await
            .unwrap()
            .pairing,
        TelegramPairing::Linked {
            user_id: fixture::OWNER
        }
    );
    let stopped = settings
        .apply(Action::SetEnabled { enabled: false })
        .await
        .unwrap();
    assert!(!stopped.enabled && !stopped.running && stopped.has_token);
    assert_eq!(store.call(|db| db.telegram_owner(BOT)).await.unwrap(), None);
    assert!(!startup_enabled(&store, true).await.unwrap());
    assert!(
        navak_win::credential::read(&credential.0)
            .unwrap()
            .is_some()
    );
    settings.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_verified_bot_resumes_its_stored_owner_and_offset_on_restart() {
    const BOT: i64 = 9191; // Authenticated getMe id; differs from the fake token's prefix.
    let starts = AtomicUsize::new(0);
    let answers = AtomicUsize::new(0);
    let server = fixture::Server::start(move |_, seen| {
        let started = starts.load(Ordering::SeqCst);
        let id = 7 + started as i64;
        match seen.method.as_str() {
            "getMe" => {
                starts.fetch_add(1, Ordering::SeqCst);
                fixture::Reply::ok(json!({"id": BOT, "is_bot": true, "first_name": "Navak"}))
            }
            "getUpdates" if seen.body["offset"].as_i64().unwrap_or(0) <= id =>
                fixture::Reply::ok(json!([fixture::private_text(id, fixture::OWNER, "/sessions")])),
            "getUpdates" if answers.load(Ordering::SeqCst) == started => fixture::Reply::error(409, "conflict", None),
            "getUpdates" => fixture::Reply::ok(json!([])).delayed(Duration::from_millis(5)),
            "sendMessage" => {
                answers.fetch_add(1, Ordering::SeqCst);
                fixture::Reply::ok(json!({"message_id": 10, "chat":{"id":fixture::OWNER, "type":"private"}, "date":1796000000}))
            }
            _ => fixture::Reply::ok(json!(true)),
        }
    }).await;
    let config = ServiceConfig {
        api: ApiConfig {
            base_url: server.base.clone(),
            require_https: false,
            ..Default::default()
        },
        poll: navak_telegram::PollConfig {
            clock: WallClock::fixed(1_796_000_001),
            ..Default::default()
        },
        ..Default::default()
    };
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("navak.db");
    let calls = Arc::new(AtomicUsize::new(0));
    let (handle, _) = watch::channel(None);
    let make_port = |id| {
        assert_eq!(id, BOT);
        CountLists(calls.clone())
    };
    let store = Store::open(&path).unwrap();
    assert!(matches!(
        run(
            &Token(None),
            store.clone(),
            make_port,
            (Masking::detached(), None),
            |running| {
                handle.send_replace(Some(running));
            },
            config.clone(),
            CancellationToken::new()
        )
        .await,
        Err(StartError::NoToken)
    ));
    assert!(server.methods().is_empty());
    BotStore {
        db: store,
        bot: BOT,
    }
    .save_owner(Owner {
        user_id: fixture::OWNER,
        chat_id: fixture::OWNER,
    })
    .unwrap();
    for generation in 1..=2 {
        let store = Store::open(&path).unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            run(
                &Token(Some(fixture::token())),
                store.clone(),
                make_port,
                (Masking::detached(), None),
                |running| {
                    handle.send_replace(Some(running));
                },
                ServiceConfig {
                    generation,
                    ..config.clone()
                },
                CancellationToken::new(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap(), StopReason::Conflict);
        assert_eq!(calls.load(Ordering::SeqCst), generation as usize);
        handle.send_replace(None);
        // Keep this generation's connection open while inspecting its database and WAL.
        // Closing the last connection can remove the sidecars between enumeration and read.
        for entry in std::fs::read_dir(temp.path()).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            assert!(
                !bytes
                    .windows(fixture::SECRET.len())
                    .any(|s| s == fixture::SECRET.as_bytes())
            );
        }
        drop(store);
    }
    let seen = server.seen();
    let runs: Vec<_> = seen
        .split(|s| s.method == "getMe")
        .skip(1)
        .map(|requests| {
            requests
                .iter()
                .find(|s| s.method == "getUpdates")
                .unwrap()
                .body["offset"]
                .as_i64()
        })
        .collect();
    assert_eq!(runs, [None, Some(9)]);
}

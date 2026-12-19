use super::*;
use crate::outbox::Outbox;
use crate::outbox_exec::{SendSettings, Sender};
use crate::replies::Replies;
use navak_core::model::{AgentKind, NewSession, SessionClass};
use navak_core::outbox::{OutboxActor, OutboxState, OutboxStep};
use navak_ipc::{ReplyAction, ReplyDraft, ReplyFact};
use std::sync::Mutex;

const BODY: &str = "Готово к пятнице.";
const BOT: i64 = 2352;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_paired_chat_can_accept_a_reply_and_two_presses_send_once() {
    check_reply(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_positive_receipt_survives_deleting_the_session_during_delivery() {
    check_reply(true).await;
}

async fn check_reply(delete_in_flight: bool) {
    let updates = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let queue = updates.clone();
    let (deleted, wait_delete) = std::sync::mpsc::sync_channel(1);
    let wait_delete = Mutex::new(wait_delete);
    let server = fixture::Server::start(move |_, seen| match seen.method.as_str() {
        "getMe" => fixture::Reply::ok(json!({"id":BOT,"is_bot":true,"first_name":"Fixture"})),
        "getUpdates" => fixture::Reply::ok(json!(std::mem::take(&mut *queue.lock().unwrap())))
            .delayed(Duration::from_millis(5)),
        "sendMessage" => {
            if delete_in_flight && seen.body["text"] == BODY {
                wait_delete.lock().unwrap().recv_timeout(Duration::from_secs(8)).unwrap();
            }
            fixture::Reply::ok(json!({
            "message_id": if seen.body["text"] == BODY { 72 } else if seen.body["reply_markup"]["inline_keyboard"][0][0]["text"] == "Отправить" { 71 } else { 70 },
            "chat": {"id":seen.body["chat_id"], "type":"private"}, "date":1,
            "from":{"id":BOT,"is_bot":true,"first_name":"Fixture"}, "text":seen.body["text"],
            }))
        }
        _ => fixture::Reply::ok(json!(true)),
    }).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("telegram.db")).unwrap();
    let session = store
        .call(|db| {
            db.verify_telegram_bot(BOT)?;
            db.set_telegram_owner(BOT, fixture::OWNER, fixture::OWNER)?;
            db.create_session(&NewSession {
                agent: AgentKind::Codex,
                provider: None,
                cwd: r"C:\fixture".into(),
                title: Some("Owner chat".into()),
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
    let manager = SessionManager::new(
        store.clone(),
        navak_sessions::ManagerConfig::new(dir.path().join("unused.exe")),
    )
    .await
    .unwrap();
    let notices = Notices::default();
    let publish = notices.clone();
    let outbox = Outbox::with_publish(
        store.clone(),
        Arc::new(move |event| publish.outbox_event(event)),
    );
    let mut settings = Settings::new(
        store.clone(),
        manager,
        Masking::detached(),
        None,
        false,
        (true, Some(Token(Some(fixture::token())))),
    )
    .with_notices(notices.with_outbox(outbox.clone()));
    settings.use_fixture(ServiceConfig {
        api: ApiConfig {
            base_url: server.base.clone(),
            require_https: false,
            ..Default::default()
        },
        send_interval: Duration::from_millis(1),
        ..Default::default()
    });
    settings.launch().await;
    let mut handle = settings.handle();
    tokio::time::timeout(Duration::from_secs(5), handle.wait_for(Option::is_some))
        .await
        .unwrap()
        .unwrap();
    let replies = Replies::new(store.clone(), outbox.clone(), Arc::new(|_| {}))
        .unwrap()
        .with_telegram(handle, crate::tool_rules::ToolRules::in_memory());
    Sender::new(
        outbox,
        SendSettings {
            timeout: Duration::from_secs(5),
            env: Vec::new(),
            work_dir: dir.path().join("push"),
        },
    )
    .with_replies(Some(replies.clone()))
    .start()
    .await;
    let draft = |user: i64| ReplyDraft {
        channel: "telegram".into(),
        recipient: user.to_string(),
        thread: None,
        language: "ru".into(),
        text: BODY.into(),
        translation_ru: None,
        proofread_notes: Some("Проверено".into()),
        facts: vec![ReplyFact {
            claim: "К пятнице".into(),
            source: "notes.md".into(),
        }],
    };
    for user in [fixture::STRANGER, fixture::OWNER] {
        let view = replies.start(session.clone(), draft(user)).await.unwrap();
        replies
            .advance(view.id.clone(), ReplyAction::CheckFacts)
            .await
            .unwrap();
        let held = replies
            .advance(
                view.id,
                ReplyAction::Approve {
                    digest: view.digest,
                },
            )
            .await;
        let entry = held.unwrap().outbox_id.unwrap();
        let buttons = tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                for call in server
                    .seen()
                    .into_iter()
                    .filter(|r| r.method == "sendMessage")
                {
                    assert_ne!(call.body["text"], BODY);
                    if call.body["text"]
                        .as_str()
                        .is_some_and(|summary| summary.contains(&user.to_string()))
                        && let Some(row) =
                            call.body["reply_markup"]["inline_keyboard"][0].as_array()
                    {
                        return row.clone();
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        if user == fixture::STRANGER {
            assert!(buttons.iter().all(|button| button["text"] != "Отправить"));
            continue;
        }
        assert_eq!(buttons[0]["text"], "Отправить");
        let key = buttons[0]["callback_data"].as_str().unwrap().to_owned();
        let press = |seq, user| {
            let mut press = fixture::press(seq, user, fixture::OWNER, &key);
            press["callback_query"]["message"]["message_id"] = json!(71);
            press
        };
        updates.lock().unwrap().extend([
            press(1, fixture::STRANGER),
            press(2, user),
            press(3, user),
        ]);
        if delete_in_flight {
            tokio::time::timeout(Duration::from_secs(8), async {
                while !server
                    .seen()
                    .iter()
                    .any(|call| call.method == "sendMessage" && call.body["text"] == BODY)
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let id = session.clone();
            assert!(store.call(move |db| db.delete_session(&id)).await.unwrap());
            deleted.send(()).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let id = entry.clone();
                if store
                    .call(move |db| Ok(db.outbox_entry(&id)?.state))
                    .await
                    .unwrap()
                    == OutboxState::Sent
                    && server
                        .seen()
                        .iter()
                        .filter(|r| r.method == "answerCallbackQuery")
                        .count()
                        >= 2
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let entry_for_read = entry.clone();
        let (log, delivery) = store
            .call(move |db| {
                Ok((
                    db.outbox_log(&entry_for_read)?,
                    db.outbox_entry(&entry_for_read)?.result,
                ))
            })
            .await
            .unwrap();
        assert_eq!(delivery.unwrap().sent_id.as_deref(), Some("72"));
        assert_eq!(
            log.iter()
                .filter(|row| row.step == OutboxStep::Approve)
                .map(|row| (row.actor, row.telegram_user_id))
                .collect::<Vec<_>>(),
            [(OutboxActor::Telegram, Some(user))]
        );
        assert_eq!(
            log.iter()
                .filter(|row| row.step == OutboxStep::Send)
                .count(),
            1
        );
        let sent: Vec<_> = server
            .seen()
            .into_iter()
            .filter(|call| call.method == "sendMessage" && call.body["text"] == BODY)
            .collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].body["chat_id"], user);
        if delete_in_flight {
            let db = navak_store::Db::open(dir.path().join("telegram.db")).unwrap();
            assert_eq!(
                db.outbox_entry(&entry)
                    .unwrap()
                    .result
                    .unwrap()
                    .sent_id
                    .as_deref(),
                Some("72")
            );
        } else {
            let route = store
                .call(move |db| {
                    let now = WallClock::system().now();
                    db.record_telegram_text(BOT, 9, (now, now), "{}", (user, user), Some(72))?;
                    db.telegram_text_target(BOT, 9, user, user)
                })
                .await
                .unwrap();
            assert_eq!(route.as_deref(), Some(session.as_str()));
        }
    }
    settings.stop().await;
}

use super::*;
use navak_telegram::{MAX_DOWNLOAD_BYTES, VoiceRecognizer};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize};

struct Recognizer {
    available: AtomicBool,
    consent_at: AtomicI64,
    checks: AtomicUsize,
    calls: AtomicUsize,
}

impl VoiceRecognizer for Recognizer {
    fn available(&self, message_date: i64) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            self.available.load(Ordering::SeqCst)
                && message_date > self.consent_at.load(Ordering::SeqCst)
        })
    }
    fn transcribe(
        &self,
        audio: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Result<String, EngineError>> + Send + '_>> {
        Box::pin(async move {
            assert_eq!(audio, b"OggS-fixture");
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok("initial fixture-private-value".into())
        })
    }
}
struct Mask;
impl TextFilter for Mask {
    fn filter(&self, text: &str) -> String {
        text.replace("fixture-private-value", "[hidden]")
    }
}
fn recognizer() -> Arc<Recognizer> {
    Arc::new(Recognizer {
        available: AtomicBool::new(true),
        consent_at: AtomicI64::new(0),
        checks: AtomicUsize::new(0),
        calls: AtomicUsize::new(0),
    })
}

fn note(update: i64, size: u64) -> Value {
    json!({"update_id":update,"message":{"message_id":update,"date":SENT_AT,
        "chat":{"id":OWNER,"type":"private"},"from":{"id":OWNER,"is_bot":false,"first_name":"Fixture"},
        "voice":{"duration":1,"file_id":"clip","file_unique_id":"unique","file_size":size,"mime_type":"audio/ogg"}}})
}
async fn server(delay: Duration) -> Fake {
    Fake::start_with(move |request| match request.method.as_str() {
        "getFile" => Some(Reply::ok(
            json!({"file_id":"clip","file_path":"voice/clip.oga","file_size":12}),
        )),
        "clip.oga" => Some(Reply {
            status: 200,
            body: b"OggS-fixture".to_vec(),
            delay,
            length: true,
        }),
        _ => None,
    })
    .await
}
async fn run(
    fake: &Fake,
    state: Arc<State>,
    engine: Engine,
    recognition: Option<Arc<Recognizer>>,
    updates: MemoryUpdateStore,
    config: ServiceConfig,
) -> Running {
    let bot = Bot::connect(
        &Tokens(Some(TOKEN)),
        &config,
        navak_telegram::BotApi::client_builder().no_proxy(),
    )
    .await
    .unwrap();
    let (tx, events) = mpsc::channel(128);
    let (service, handle) = Service::new(
        bot,
        engine,
        SharedButtons::default(),
        state,
        Arc::new(Mask),
        tx,
        config,
    )
    .unwrap();
    let service = match recognition {
        Some(port) => service.with_voice_recognizer(port),
        None => service,
    };
    let cancel = CancellationToken::new();
    let task = tokio::spawn(service.run(updates, cancel.clone()));
    wait_for("polling", || !fake.seen("getUpdates").is_empty()).await;
    Running {
        handle,
        events,
        cancel,
        task,
    }
}
fn selected() -> Arc<State> {
    let state = linked_state();
    state
        .select_session(state.load_owner().unwrap().unwrap(), Some("s1"))
        .unwrap();
    state
}
fn previews(fake: &Fake) -> Vec<Seen> {
    fake.seen("sendMessage")
        .into_iter()
        .filter(|s| !buttons_of(s).is_empty())
        .collect()
}

#[tokio::test]
async fn voice_consent_uses_only_the_linked_private_send_receipt() {
    let count = AtomicUsize::new(0);
    let fake = Fake::start_with(move |seen| {
        if seen.method != "sendMessage" {
            return None;
        }
        let mut msg = json!({"message_id":11,"date":47,"chat":{"id":OWNER,"type":"private"}});
        match count.fetch_add(1, Ordering::SeqCst) {
            0 => {}
            1 => msg["date"] = json!(0),
            2 => msg["chat"]["id"] = json!(STRANGER),
            3 => msg["chat"]["type"] = json!("supergroup"),
            4 => msg["message_id"] = json!(0),
            5 => return Some(Reply::json(502, json!({"ok":true,"result":msg}))),
            _ => return Some(Reply::error(502, "fixture", None)),
        }
        Some(Reply::ok(msg))
    })
    .await;
    let live = run(
        &fake,
        selected(),
        Engine::default(),
        None,
        MemoryUpdateStore::default(),
        fake.config(1),
    )
    .await;
    assert!(live.handle.voice_consent_date(STRANGER).await.is_err());
    assert!(fake.seen("sendMessage").is_empty());
    assert_eq!(live.handle.voice_consent_date(OWNER).await.unwrap(), 47);
    for _ in 0..6 {
        assert!(live.handle.voice_consent_date(OWNER).await.is_err());
    }
    let sent = fake.seen("sendMessage");
    assert_eq!(sent.len(), 7);
    for msg in sent {
        assert_eq!(
            msg.body["text"],
            "To transcribe a voice note, send a new one after this message"
        );
        assert_eq!(msg.body["chat_id"], OWNER);
        assert_eq!(msg.body["disable_notification"], true);
        assert_eq!(msg.body["protect_content"], true);
        assert!(msg.body["reply_markup"].is_null());
    }
    assert!(fake.seen("getFile").is_empty());
    live.stop().await;
}

#[tokio::test]
async fn voice_consent_discards_an_unlinked_or_timed_out_receipt_without_retry() {
    for unlink in [true, false] {
        let fake = Fake::start_with(|seen| {
            (seen.method == "sendMessage").then(|| {
                Reply::ok(json!({
                    "message_id":22,"date":130,"chat":{"id":OWNER,"type":"private"}
                }))
                .delayed(Duration::from_secs(60))
            })
        })
        .await;
        let config = ServiceConfig {
            lang: BotLang::Ru,
            ..fake.config(1)
        };
        let live = run(
            &fake,
            selected(),
            Engine::default(),
            None,
            MemoryUpdateStore::default(),
            config,
        )
        .await;
        let handle = live.handle.clone();
        let result = tokio::spawn(async move { handle.voice_consent_date(OWNER).await });
        wait_for("consent marker", || !fake.seen("sendMessage").is_empty()).await;
        if unlink {
            live.handle.unlink().unwrap();
        } else {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(6)).await;
            tokio::time::resume();
        }
        assert!(result.await.unwrap().is_err());
        let sent = fake.seen("sendMessage");
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0].body["text"],
            "Для расшифровки отправьте новое голосовое после этого сообщения"
        );
        live.stop().await;
    }
}

#[tokio::test]
async fn voice_sent_before_or_during_new_route_consent_never_reaches_get_file() {
    let fake = server(Duration::ZERO).await;
    let port = recognizer();
    // Route B has just been approved while Telegram still holds a voice sent under A.
    port.consent_at.store(SENT_AT + 1, Ordering::SeqCst);
    let live = run(
        &fake,
        selected(),
        Engine::default(),
        Some(port.clone()),
        MemoryUpdateStore::default(),
        fake.config(2),
    )
    .await;
    for (update, date) in [(1, SENT_AT), (2, SENT_AT + 1)] {
        let mut voice = note(update, 12);
        voice["message"]["date"] = json!(date);
        fake.push(vec![voice]);
        wait_for("old voice checked", || {
            fake.seen("sendMessage").len() == update as usize
        })
        .await;
        assert!(fake.seen("getFile").is_empty());
    }
    let mut current = note(3, 12);
    current["message"]["date"] = json!(SENT_AT + 2);
    fake.push(vec![current]);
    wait_for("voice recorded after consent", || {
        previews(&fake).len() == 1
    })
    .await;
    assert_eq!(fake.seen("getFile").len(), 1);
    assert_eq!(port.calls.load(Ordering::SeqCst), 1);
    live.stop().await;
}

#[tokio::test]
async fn voice_off_stale_and_oversize_notes_never_fetch_audio() {
    let fake = server(Duration::ZERO).await;
    let engine = Engine::default();
    let state = selected();
    let mut disabled_updates = MemoryUpdateStore::default();
    let first = run(
        &fake,
        state.clone(),
        engine.clone(),
        None,
        disabled_updates.clone(),
        fake.config(1),
    )
    .await;
    fake.push(vec![note(1, 12)]);
    wait_for("disabled voice discarded", || {
        disabled_updates.committed_count() == 1
            && disabled_updates.next_pending().unwrap().is_none()
    })
    .await;
    first.stop().await;
    assert!(fake.seen("getFile").is_empty());
    assert!(fake.seen("sendMessage").is_empty());
    let port = recognizer();
    port.available.store(false, Ordering::SeqCst);
    let mut updates = MemoryUpdateStore::default();
    updates
        .commit(
            1,
            Some(&navak_telegram::PendingAction::Owner {
                owner: state.load_owner().unwrap().unwrap(),
                inbound: navak_telegram::Inbound::Voice {
                    message_id: 1,
                    date: SENT_AT,
                    voice: navak_telegram::VoiceMeta {
                        file_id: "clip".into(),
                        duration: 1,
                        mime_type: None,
                        file_size: Some(12),
                    },
                },
            }),
        )
        .unwrap();
    let next = run(
        &fake,
        state,
        engine.clone(),
        Some(port.clone()),
        updates.clone(),
        fake.config(2),
    )
    .await;
    wait_for("old audio discarded", || {
        updates.next_pending().unwrap().is_none()
    })
    .await;
    assert_eq!(port.checks.load(Ordering::SeqCst), 0);
    fake.push(vec![note(2, 12)]);
    wait_for("provider withdrawn", || fake.seen("sendMessage").len() == 1).await;
    port.available.store(true, Ordering::SeqCst);
    let mut stale = note(3, 12);
    stale["message"]["date"] = json!(1);
    fake.push(vec![stale, note(4, MAX_DOWNLOAD_BYTES + 1)]);
    wait_for("size check", || fake.seen("sendMessage").len() == 2).await;
    assert!(fake.seen("getFile").is_empty());
    assert_eq!(port.calls.load(Ordering::SeqCst), 0);
    assert!(engine.calls().is_empty());
    next.stop().await;
}

#[tokio::test]
async fn voice_edit_and_cancel_never_send_until_the_displayed_text_is_confirmed() {
    let fake = server(Duration::ZERO).await;
    let engine = Engine::default();
    let port = recognizer();
    let state = selected();
    let live = run(
        &fake,
        state.clone(),
        engine.clone(),
        Some(port.clone()),
        MemoryUpdateStore::default(),
        fake.config(1),
    )
    .await;
    fake.push(vec![note(1, 12)]);
    wait_for("first preview", || previews(&fake).len() == 1).await;
    let first = buttons_of(&previews(&fake)[0]);
    assert_eq!(
        first.iter().map(|b| b.0.as_str()).collect::<Vec<_>>(),
        ["Send", "Edit", "Cancel"]
    );
    assert!(
        previews(&fake)[0].body["text"]
            .as_str()
            .unwrap()
            .ends_with("initial [hidden]")
    );
    assert!(engine.calls().is_empty());
    fake.push(vec![fake.request_press(2, &first[1].1)]);
    wait_for("edit instruction", || {
        !fake.seen("editMessageText").is_empty()
    })
    .await;
    let mut edit = private_text(3, OWNER, "corrected fixture-private-value");
    assert_eq!(*state.voice_edit.lock().unwrap(), Some(500));
    edit["message"]["reply_to_message"] = json!({"message_id":500});
    fake.push(vec![edit]);
    wait_for("corrected preview", || previews(&fake).len() == 2).await;
    let second = buttons_of(&previews(&fake)[1]);
    assert_eq!(*state.voice_edit.lock().unwrap(), None);
    assert!(
        previews(&fake)[1].body["text"]
            .as_str()
            .unwrap()
            .ends_with("corrected [hidden]")
    );
    assert!(engine.calls().is_empty());
    fake.push(vec![
        fake.request_press(4, &first[0].1),
        fake.request_press(5, &second[0].1),
        fake.request_press(6, &second[0].1),
        note(7, 12),
    ]);
    wait_for("third preview", || previews(&fake).len() == 3).await;
    let third = buttons_of(&previews(&fake)[2]);
    fake.push(vec![
        fake.request_press(8, &third[2].1),
        fake.request_press(9, &third[0].1),
    ]);
    wait_for("all callbacks", || {
        fake.seen("answerCallbackQuery").len() == 6
    })
    .await;
    assert_eq!(
        engine.calls(),
        [format!("send s1 corrected [hidden] by {OWNER}")]
    );
    assert_eq!(*engine.sent_updates.lock().unwrap(), [5]);
    assert_eq!(port.calls.load(Ordering::SeqCst), 2);
    for message in fake.acting() {
        assert!(!message.body.to_string().contains("fixture-private-value"));
    }
    live.stop().await;
}

#[tokio::test]
async fn voice_route_change_and_unlink_during_download_cancel_recognition() {
    let fake = server(Duration::from_secs(2)).await;
    let engine = Engine::default();
    let port = recognizer();
    let live = run(
        &fake,
        selected(),
        engine.clone(),
        Some(port.clone()),
        MemoryUpdateStore::default(),
        fake.config(1),
    )
    .await;
    fake.push(vec![private_text(1, OWNER, "/sessions")]);
    wait_for("session list", || previews(&fake).len() == 1).await;
    let pick = buttons_of(&previews(&fake)[0])[1].1.clone();
    fake.push(vec![note(2, 12)]);
    wait_for("downloading", || fake.seen("clip.oga").len() == 1).await;
    fake.push(vec![fake.request_press(3, &pick), note(4, 12)]);
    wait_for("second download", || fake.seen("clip.oga").len() == 2).await;
    live.handle.unlink().unwrap();
    live.stop().await;
    assert_eq!(port.calls.load(Ordering::SeqCst), 0);
    assert_eq!(previews(&fake).len(), 1);
    assert_eq!(engine.calls(), ["sessions"]);
}

#[tokio::test]
async fn decision_timeout_reports_unknown_outcome_and_does_not_retry() {
    let fake = Fake::start().await;
    let engine = Engine {
        decision_delay: Some(Duration::from_secs(3)),
        ..Default::default()
    };
    let config = ServiceConfig {
        engine_timeout: Duration::from_millis(30),
        ..fake.config(1)
    };
    let live = run(
        &fake,
        selected(),
        engine.clone(),
        None,
        MemoryUpdateStore::default(),
        config,
    )
    .await;
    let keys = prompt_buttons(&fake, &live, permission("timeout")).await;
    fake.push(vec![
        fake.request_press(1, &keys[0].1),
        fake.request_press(2, &keys[0].1),
    ]);
    wait_for("result and repeat", || {
        fake.seen("answerCallbackQuery").len() == 2
    })
    .await;
    assert_eq!(
        fake.seen("answerCallbackQuery")[0].body["text"],
        "Check the result in the Navak window"
    );
    assert_eq!(engine.calls().len(), 1);
    live.stop().await;
}

#[tokio::test]
async fn voice_preview_expires_and_never_follows_a_changed_session() {
    let fake = server(Duration::ZERO).await;
    let state = selected();
    let engine = Engine::default();
    let config = ServiceConfig {
        button_ttl: Duration::from_millis(350),
        ..fake.config(1)
    };
    let live = run(
        &fake,
        state.clone(),
        engine.clone(),
        Some(recognizer()),
        MemoryUpdateStore::default(),
        config,
    )
    .await;
    fake.push(vec![note(1, 12)]);
    wait_for("first preview", || previews(&fake).len() == 1).await;
    let first = buttons_of(&previews(&fake)[0]);
    state
        .select_session(state.load_owner().unwrap().unwrap(), Some("s2"))
        .unwrap();
    fake.push(vec![fake.request_press(2, &first[0].1), note(3, 12)]);
    wait_for("new destination preview", || previews(&fake).len() == 2).await;
    let second = buttons_of(&previews(&fake)[1]);
    wait_for("both previews retired", || {
        fake.seen("editMessageText").len() == 2
    })
    .await;
    fake.push(vec![fake.request_press(4, &second[0].1)]);
    wait_for("expired callback", || {
        fake.seen("answerCallbackQuery").len() == 2
    })
    .await;
    assert!(engine.calls().is_empty());
    live.stop().await;
}

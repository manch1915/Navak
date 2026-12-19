use super::*;
use navak_telegram::{OwnerSendError, OwnerSendPermit};

const BOT: i64 = 424242;
const LINK: &str = "0";

fn allow() -> OwnerSendPermit {
    Arc::new(|dispatch| dispatch())
}

fn message(seen: &Seen) -> Value {
    json!({
        "message_id": 73, "chat": {"id": OWNER, "type": "private"},
        "text": seen.body["text"], "date": SENT_AT
    })
}

async fn start(fake: &Fake, state: Arc<State>) -> Running {
    launch(
        fake,
        Engine::default(),
        SharedButtons::default(),
        state,
        plain_filter(),
        1,
    )
    .await
}

#[tokio::test]
async fn one_approved_text_requires_the_authenticated_bot_private_owner_body_and_policy() {
    let fake =
        Fake::start_with(|s| (s.method == "sendMessage").then(|| Reply::ok(message(s)))).await;
    let running = start(&fake, linked_state()).await;
    let handle = &running.handle;
    let short = "approved text";
    let too_long = "😀".repeat(2049);
    for (bot, user, link, body) in [
        (BOT + 1, OWNER, LINK, short),
        (BOT, STRANGER, LINK, short),
        (BOT, OWNER, "expired", short),
        (BOT, OWNER, LINK, r"C:\private\data"),
        (BOT, OWNER, LINK, too_long.as_str()),
    ] {
        assert_eq!(
            handle
                .send_approved_owner_text(bot, user, link, body, allow())
                .await,
            Err(OwnerSendError::NotSent)
        );
    }
    assert_eq!(
        handle
            .send_approved_owner_text(BOT, OWNER, LINK, short, Arc::new(|_| {}))
            .await,
        Err(OwnerSendError::NotSent)
    );
    assert_eq!(
        handle
            .send_approved_owner_text(BOT, OWNER, LINK, short, allow())
            .await,
        Ok(73)
    );
    let seen = fake.seen("sendMessage");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].body["chat_id"], OWNER);
    assert_eq!(seen[0].body["text"], short);
    assert_eq!(seen[0].body["protect_content"], true);
    assert!(seen[0].body.get("reply_markup").is_none());
    assert_eq!(running.stop().await.0, StopReason::Cancelled);
}

#[tokio::test]
async fn same_owner_relink_while_waiting_uses_the_durable_generation_at_dispatch() {
    let fake = Fake::start_with(|s| {
        (s.method == "sendMessage")
            .then(|| Reply::ok(message(s)).delayed(Duration::from_millis(150)))
    })
    .await;
    let state = linked_state();
    let running = start(&fake, state.clone()).await;
    let first = tokio::spawn({
        let handle = running.handle.clone();
        async move {
            handle
                .send_approved_owner_text(BOT, OWNER, LINK, "first", allow())
                .await
        }
    });
    wait_for("first request in flight", || {
        fake.seen("sendMessage").len() == 1
    })
    .await;
    let handle = running.handle.clone();
    let second = handle.send_approved_owner_text(BOT, OWNER, LINK, "stale", allow());
    tokio::pin!(second);
    tokio::select! {
        biased;
        result = &mut second => panic!("request should be waiting: {result:?}"),
        () = std::future::ready(()) => {}
    }
    // The owner and service epoch stay identical, only the stored pairing is replaced.
    state.pairing.store(1, Ordering::SeqCst);
    assert_eq!(first.await.unwrap(), Ok(73));
    assert_eq!(second.await, Err(OwnerSendError::NotSent));
    assert_eq!(fake.seen("sendMessage").len(), 1);
    running.stop().await;
}

#[tokio::test]
async fn mismatched_receipts_and_uncertain_server_errors_are_never_retried() {
    let fake = Fake::start_with(|s| {
        if s.method != "sendMessage" {
            return None;
        }
        let mut msg = message(s);
        match s.body["text"].as_str()? {
            "wrong chat" => msg["chat"]["id"] = json!(STRANGER),
            "wrong kind" => msg["chat"]["type"] = json!("group"),
            "channel dm" => msg["chat"]["is_direct_messages"] = json!(true),
            "bad id" => msg["message_id"] = json!(0),
            "wrong body" => msg["text"] = json!("other"),
            "server error" => return Some(Reply::error(502, "Bad gateway", None)),
            "proxy refusal" => {
                let mut reply = Reply::ok(json!(true));
                reply.status = 403;
                reply.body = b"proxy response".to_vec();
                return Some(reply);
            }
            "success with failing status" => {
                let mut reply = Reply::ok(msg);
                reply.status = 429;
                return Some(reply);
            }
            "conflicting error code" => {
                let mut reply = Reply::error(403, "Forbidden", None);
                reply.status = 502;
                return Some(reply);
            }
            "forbidden" => return Some(Reply::error(403, "Forbidden", None)),
            _ => return None,
        }
        Some(Reply::ok(msg))
    })
    .await;
    let running = start(&fake, linked_state()).await;
    for text in [
        "wrong chat",
        "wrong kind",
        "channel dm",
        "bad id",
        "wrong body",
        "server error",
        "proxy refusal",
        "success with failing status",
        "conflicting error code",
    ] {
        assert_eq!(
            running
                .handle
                .send_approved_owner_text(BOT, OWNER, LINK, text, allow())
                .await,
            Err(OwnerSendError::Unknown)
        );
    }
    assert_eq!(
        running
            .handle
            .send_approved_owner_text(BOT, OWNER, LINK, "forbidden", allow())
            .await,
        Err(OwnerSendError::NotSent)
    );
    assert_eq!(fake.seen("sendMessage").len(), 10);
    running.stop().await;
}

#[tokio::test]
async fn approved_sends_honor_flood_control_and_never_retry_their_own_request() {
    let fake = Fake::start_with(|s| {
        (s.method == "sendMessage").then(|| Reply::error(429, "Too Many Requests", Some(30)))
    })
    .await;
    let running = start(&fake, linked_state()).await;
    for text in ["first", "second"] {
        assert_eq!(
            running
                .handle
                .send_approved_owner_text(BOT, OWNER, LINK, text, allow())
                .await,
            Err(OwnerSendError::NotSent)
        );
    }
    assert_eq!(fake.seen("sendMessage").len(), 1);
    running.stop().await;
}

#[tokio::test]
async fn shutdown_reports_an_in_flight_attempt_as_unknown_and_queued_work_as_unsent() {
    let fake = Fake::start_with(|s| {
        (s.method == "sendMessage").then(|| Reply::ok(message(s)).delayed(Duration::from_secs(60)))
    })
    .await;
    let running = start(&fake, linked_state()).await;
    let old_handle = running.handle.clone();
    let first = tokio::spawn({
        let handle = old_handle.clone();
        async move {
            handle
                .send_approved_owner_text(BOT, OWNER, LINK, "in flight", allow())
                .await
        }
    });
    wait_for("first request in flight", || {
        fake.seen("sendMessage").len() == 1
    })
    .await;
    let queued = old_handle.send_approved_owner_text(BOT, OWNER, LINK, "queued", allow());
    tokio::pin!(queued);
    tokio::select! {
        biased;
        result = &mut queued => panic!("request should be waiting: {result:?}"),
        () = std::future::ready(()) => {}
    }
    running.stop().await;
    assert_eq!(queued.await, Err(OwnerSendError::NotSent));
    assert_eq!(first.await.unwrap(), Err(OwnerSendError::Unknown));
    assert_eq!(
        old_handle
            .send_approved_owner_text(BOT, OWNER, LINK, "closed", allow())
            .await,
        Err(OwnerSendError::NotSent)
    );
    assert_eq!(fake.seen("sendMessage").len(), 1);
}

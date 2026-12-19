use super::*;
use navak_core::outbox::{NewOutboxEntry, TextSource};
use navak_remote::TokenHash;

fn hold_cards(db: &mut Db, cwd: String) -> navak_store::Result<navak_core::outbox::OutboxEntry> {
    let session = db
        .create_session(&NewSession {
            agent: AgentKind::Codex,
            cwd,
            title: None,
            class: SessionClass::Interactive,
            model: None,
            effort: None,
            permission_mode: None,
            mcp_profile: None,
            provider: None,
        })?
        .id;
    db.set_custom_title(&session, Some("Fixture"))?;
    db.verify_telegram_bot(42)?;
    db.set_telegram_owner(42, 7, 7)?;
    let route = db.telegram_owner_link(7)?.unwrap();
    let now = jiff::Timestamp::now().as_millisecond();
    let mut entry = NewOutboxEntry {
        session_id: session.clone(),
        class: "message".into(),
        recipient: route.recipient_card(),
        text: "fixture text".into(),
        source: TextSource::Owner,
        translation: None,
        idempotency_key: "unverified".into(),
        cwd: None,
        created_at: now - 1,
    };
    db.enqueue_outbox(&entry)?;
    entry.created_at = now;
    entry.idempotency_key = "reply:fixture:2".into();
    let mut run = navak_store::StoredReply {
        id: "fixture".into(),
        session_id: session,
        outbox_id: None,
        created_at: now,
        updated_at: now,
        data: "{}".into(),
    };
    db.save_reply(&run)?;
    run.data = json!({
        "revision": 2, "approved_revision": 2, "stage": "approved",
        "channel": "telegram", "recipient": "7", "text": entry.text
    })
    .to_string();
    Ok(db
        .hold_reply(&entry, &run, "{}", Some((2, &route.reply_pin())))?
        .unwrap()
        .0)
}

#[tokio::test]
async fn phone_outgoing_requires_fresh_owner_route_and_two_device_bound_receipts() {
    let (devices, store, credentials) = paired_phones();
    for (cookie, proof) in &credentials {
        let token = format!("{}{proof}", cookie.strip_prefix("navak_device=").unwrap());
        let mut device = store.by_token_hash(TokenHash::of(&token)).unwrap().unwrap();
        store.delete(&device.id).unwrap();
        device.scopes = [Scope::Approve].into_iter().collect();
        store.insert(device).unwrap();
    }
    let project = visible_project();
    let cwd = project.path().display().to_string();
    let held = store.call(move |db| hold_cards(db, cwd)).await.unwrap();
    let mask = Masking::detached();
    let queue = crate::outbox::Outbox::new(store.clone(), Arc::new(|_| {}), mask.clone());
    let (intercept, mut deliveries) = tokio::sync::mpsc::unbounded_channel();
    queue.on_approved(intercept);
    let manager = navak_sessions::SessionManager::new(
        store.clone(),
        navak_sessions::ManagerConfig::new(r"C:/nonexistent/fixture.exe"),
    )
    .await
    .unwrap();
    let phone = Phone::start(
        devices
            .with_phone_sender(manager)
            .with_phone_reads(Source::new(mask.clone(), None, None))
            .with_phone_outbox(queue),
    )
    .await;
    let list = |n: usize| {
        phone
            .read("phone.pending", &credentials[n], &json!({}))
            .send()
    };
    let press = |n: usize, path: &str, ticket: &Value| {
        phone
            .request(Method::POST, path)
            .header("origin", ORIGIN_URL)
            .header("cookie", &credentials[n].0)
            .header("x-navak-device-proof", &credentials[n].1)
            .header("content-type", "application/json")
            .body(json!({"ticket":ticket}).to_string())
            .send()
    };
    let review = "/v1/outbox/review";
    let confirm = "/v1/outbox/confirm";
    let approve = "/v1/outbox/approve";
    let cards = body(list(0).await.unwrap()).await;
    let high = &cards["items"][1]["action"]["ticket"];
    assert_eq!(
        press(0, review, high).await.unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        press(0, "/v1/reject", high).await.unwrap().status(),
        StatusCode::OK
    );
    let low = &cards["items"][0]["action"]["ticket"];
    let initial = body(press(0, review, low).await.unwrap()).await;
    assert_eq!(initial["recipient"], held.recipient);
    assert_eq!(initial["body"], held.text);
    assert_eq!(initial["revision"], held.revision);
    assert_eq!(
        press(0, approve, &initial["ticket"])
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let armed = body(press(0, confirm, &initial["ticket"]).await.unwrap()).await;
    assert_eq!(
        press(1, approve, &armed["ticket"]).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    mask.learn("unrelated-mask-update");
    assert_eq!(
        press(0, confirm, &initial["ticket"])
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        press(0, approve, &armed["ticket"]).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert!(deliveries.try_recv().is_err());

    let mut tickets = vec![];
    for n in 0..2 {
        let cards = body(list(n).await.unwrap()).await;
        let row = body(
            press(n, review, &cards["items"][0]["action"]["ticket"])
                .await
                .unwrap(),
        )
        .await;
        let armed = body(press(n, confirm, &row["ticket"]).await.unwrap()).await;
        tickets.push(armed["ticket"].clone());
    }
    let (a, b) = tokio::join!(
        press(0, approve, &tickets[0]),
        press(1, approve, &tickets[1])
    );
    let mut codes = [a.unwrap().status().as_u16(), b.unwrap().status().as_u16()];
    codes.sort();
    assert_eq!(codes, [200, 409]);
    assert_eq!(deliveries.try_recv().unwrap(), held.id);
    assert!(deliveries.try_recv().is_err());
    phone.close().await;
}

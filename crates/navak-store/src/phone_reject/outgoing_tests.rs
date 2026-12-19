use super::*;
use navak_core::outbox::{NewOutboxEntry, OutboxState, TextSource};

#[test]
fn phone_outgoing_rechecks_target_expiry_mask_and_attributes_the_only_winner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    let mut db = Db::open(&path).unwrap();
    let session = db
        .create_session(&crate::sessions::tests::new_session(r"C:/fixture"))
        .unwrap()
        .id;
    db.verify_telegram_bot(42).unwrap();
    db.set_telegram_owner(42, 7, 7).unwrap();
    let link = db.telegram_owner_link(7).unwrap().unwrap();
    let now = now_ms();
    let mut run = crate::StoredReply {
        id: "fixture".into(),
        session_id: session.clone(),
        outbox_id: None,
        created_at: now,
        updated_at: now,
        data: "{}".into(),
    };
    db.save_reply(&run).unwrap();
    run.data = serde_json::json!({"revision":2,"approved_revision":2,"stage":"approved",
        "channel":"telegram","recipient":"7","text":"ready"})
    .to_string();
    let draft = NewOutboxEntry {
        session_id: session,
        class: "message".into(),
        recipient: link.recipient_card(),
        text: "ready".into(),
        source: TextSource::Owner,
        translation: None,
        idempotency_key: "reply:fixture:2".into(),
        cwd: None,
        created_at: now,
    };
    let entry = db
        .hold_reply(&draft, &run, "{}", Some((2, &link.reply_pin())))
        .unwrap()
        .unwrap()
        .0;
    let seq = db
        .conn
        .query_row("SELECT seq FROM outbox WHERE id=?", [&entry.id], |r| {
            r.get::<_, u64>(0)
        })
        .unwrap();
    let devices = ["1", "2"].map(|n| DeviceId::parse(&n.repeat(32)).unwrap());
    for device in &devices {
        db.conn.execute("INSERT INTO remote_devices(id,name,public_key,token_sha256,scopes,created_at,last_seen_at)
            VALUES(?1,'Fixture',?2,?3,4,0,?4)",params![device.as_str(), &[2u8;32][..],
            TokenHash::of(device.as_str()).as_bytes().as_slice(),SystemClock.now()]).unwrap();
    }
    let proof = move |device: DeviceId| PhoneReject {
        credential: TokenHash::of(device.as_str()),
        device,
        scopes: [Scope::Approve].into_iter().collect(),
        idle_limit: navak_remote::GateConfig::default().idle_limit,
        card: PhoneCard::Outbox(seq),
        check: Box::new(|row| {
            if row.revision != 0 {
                return Err(Error::PhoneTargetChanged);
            }
            Ok((Box::new(()), "reference".into()))
        }),
    };
    let masks = navak_redact::SharedKnown::new();
    let stale = masks.generation();
    masks.add(["fixture-mask"]);
    let decision = |generation, expires| PhoneDecision::ApproveOutgoing {
        masks: masks.clone(),
        generation,
        expires,
    };
    let permission = PhoneDecision::AllowOnce {
        masks: masks.clone(),
        generation: masks.generation(),
        expires: i64::MAX,
        while_permitted: Box::new(|_| panic!("wrong card reached permission policy")),
    };
    assert!(matches!(
        db.decide_phone_outbox(proof(devices[0].clone()), permission),
        Err(Error::PhoneTargetChanged)
    ));
    let mut other = proof(devices[0].clone());
    other.card = PhoneCard::Permission(
        run.session_id.clone(),
        uuid::Uuid::new_v4().to_string(),
        "Read".into(),
    );
    assert!(matches!(
        db.decide_phone_permission(other, decision(masks.generation(), i64::MAX)),
        Err(Error::PhoneTargetChanged)
    ));
    for (generation, expires) in [(stale, i64::MAX), (masks.generation(), now)] {
        assert!(matches!(
            db.decide_phone_outbox(proof(devices[0].clone()), decision(generation, expires)),
            Err(Error::PhoneTargetChanged)
        ));
    }
    for (sql, restore) in [
        (
            "UPDATE reply_route_pins SET pin='different'",
            "UPDATE reply_route_pins SET pin=?",
        ),
        (
            "UPDATE outbox SET recipient='other'",
            "UPDATE outbox SET recipient=?",
        ),
        (
            "UPDATE outbox SET revision=1",
            "UPDATE outbox SET revision=0",
        ),
        (
            "UPDATE outbox SET body='changed'",
            "UPDATE outbox SET body='ready'",
        ),
    ] {
        db.conn.execute(sql, []).unwrap();
        assert!(matches!(
            db.decide_phone_outbox(
                proof(devices[0].clone()),
                decision(masks.generation(), i64::MAX)
            ),
            Err(Error::PhoneTargetChanged)
        ));
        if sql.contains("pins") {
            db.conn.execute(restore, [link.reply_pin()]).unwrap();
        } else if sql.contains("recipient") {
            db.conn.execute(restore, [link.recipient_card()]).unwrap();
        } else {
            db.conn.execute(restore, []).unwrap();
        }
    }
    assert_eq!(
        db.outbox_entry(&entry.id).unwrap().state,
        OutboxState::Pending
    );
    let attempts = devices.map(|device| (device, Db::open(&path).unwrap()));
    let barrier = std::sync::Barrier::new(2);
    let winner = std::thread::scope(|scope| {
        let attempts = attempts.map(|(device, mut db)| {
            let barrier = &barrier;
            let decision = decision(masks.generation(), i64::MAX);
            scope.spawn(move || {
                barrier.wait();
                let result = db.decide_phone_outbox(proof(device.clone()), decision);
                match result {
                    Ok(entry) => {
                        assert_eq!(entry.state, OutboxState::Approved);
                        Some(device)
                    }
                    Err(Error::PhoneTargetChanged) => None,
                    Err(error) => panic!("{error}"),
                }
            })
        });
        let wins: Vec<_> = attempts
            .into_iter()
            .filter_map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(wins.len(), 1);
        wins.into_iter().next().unwrap()
    });
    let (count, id): (i64, String) = db
        .conn
        .query_row(
            "SELECT count(*),device_id FROM phone_rejections
        WHERE kind='outbox' AND decision='approve' AND locator=? AND card_ref='reference'",
            [seq.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(id, winner.as_str());
}

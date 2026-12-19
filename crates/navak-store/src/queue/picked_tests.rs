use super::*;
use crate::sessions::tests::new_session;
use serde_json::json;

fn element(tag: &str, index: u8) -> PreviewPickedElement {
    serde_json::from_value(json!({"tag": tag, "selector": format!(":root > :nth-child({index})")}))
        .unwrap()
}

fn session(db: &mut Db) -> SessionId {
    db.create_session(&new_session("/tmp/p")).unwrap().id
}

fn push(
    db: &mut Db,
    session: &SessionId,
    operation: &str,
    picks: &[PreviewPickedElement],
) -> Result<Pushed> {
    db.push_queue_item_once_with_picks(
        session,
        "pick",
        &[],
        picks,
        DeliveryMode::AfterTurn,
        Some((operation, RepeatWindow::default())),
    )
}

fn deliver(db: &mut Db, item: QueueItemId, time: Timestamp) {
    db.claim_queue_item(item).unwrap().unwrap();
    db.mark_queue_item_delivered(item, time).unwrap();
    db.set_queue_status(item, QueueStatus::Done).unwrap();
}

#[test]
fn the_last_pick_follows_actual_delivery_time_in_its_own_session() {
    let mut db = Db::open_in_memory().unwrap();
    let a = session(&mut db);
    let b = session(&mut db);
    let first = [element("button", 1), element("section", 2)];
    let second = [element("div", 3)];
    let older_id = push(&mut db, &a, "one", &first).unwrap().item.id;
    let newer_id = push(&mut db, &a, "two", &second).unwrap().item.id;
    let other = push(&mut db, &b, "one", &second).unwrap().item.id;
    deliver(&mut db, other, 90);
    assert_eq!(db.latest_delivered_pick(&a).unwrap(), None);
    deliver(&mut db, newer_id, 10);
    db.claim_queue_item(older_id).unwrap().unwrap();
    assert_eq!(
        db.latest_delivered_pick(&a).unwrap().as_ref(),
        second.last()
    );

    db.mark_queue_item_delivered(older_id, 20).unwrap();
    db.recover_after_crash().unwrap();
    let text = db
        .push_queue_item(&a, "[<div> :root > :nth-child(3)]")
        .unwrap();
    deliver(&mut db, text.id, 30);
    let unsent = push(&mut db, &a, "unwritten", &second).unwrap().item.id;
    db.set_queue_status(unsent, QueueStatus::Done).unwrap();
    assert_eq!(db.latest_delivered_pick(&a).unwrap().as_ref(), first.last());
    assert!(db.delete_session(&a).unwrap());
    assert_eq!(db.latest_delivered_pick(&a).unwrap(), None);
    assert!(matches!(
        db.queue_item(older_id),
        Err(Error::QueueItemNotFound(_))
    ));
    assert_eq!(
        db.latest_delivered_pick(&b).unwrap().as_ref(),
        second.last()
    );
}

#[test]
fn preflight_and_enqueue_compare_the_original_ordered_selection() {
    let mut db = Db::open_in_memory().unwrap();
    let session = session(&mut db);
    let picks = [element("button", 1), element("button", 2)];
    let id = push(&mut db, &session, "op", &picks).unwrap().item.id;
    let window = RepeatWindow::default();
    db.cancel_queue_item(id).unwrap();

    let same = push(&mut db, &session, "op", &picks).unwrap();
    assert!(same.already_accepted);
    assert_eq!(
        (same.item.id, same.item.status),
        (id, QueueStatus::Cancelled)
    );
    let found = db
        .repeated_queue_item_with_picks(&session, "op", "pick", &[], &picks, window)
        .unwrap();
    assert_eq!(found, Some(same.item));
    let mut reversed = picks.clone();
    reversed.reverse();
    for other in [&reversed[..], &picks[..1], &[]] {
        assert!(matches!(
            push(&mut db, &session, "op", other),
            Err(Error::ClientMessageIdReused(_))
        ));
        assert!(matches!(
            db.repeated_queue_item_with_picks(&session, "op", "pick", &[], other, window),
            Err(Error::ClientMessageIdReused(_))
        ));
    }
    assert!(matches!(
        db.repeated_queue_item(&session, "op", "pick", &[], window),
        Err(Error::ClientMessageIdReused(_))
    ));
    assert_eq!(db.queue(&session).unwrap().len(), 1);
}

#[test]
fn a_picked_receipt_survives_an_edit_and_both_ordinary_retry_limits() {
    let mut db = Db::open_in_memory().unwrap();
    let session = session(&mut db);
    let picks = [element("button", 2)];
    let window = RepeatWindow::default();
    let original = push(&mut db, &session, "saved", &picks).unwrap().item.id;
    db.edit_queue_item(original, "replacement").unwrap();
    db.conn
        .execute(
            "UPDATE queue_items SET created_at = 0 WHERE id = ?1",
            [original.0],
        )
        .unwrap();
    for _ in 0..window.items {
        db.push_queue_item(&session, "plain").unwrap();
    }
    let repeat = push(&mut db, &session, "saved", &picks).unwrap();
    assert!(repeat.already_accepted);
    assert_eq!(
        (repeat.item.id, repeat.item.text.as_str()),
        (original, "replacement")
    );
    assert_eq!(
        db.repeated_queue_item_with_picks(&session, "saved", "pick", &[], &picks, window)
            .unwrap(),
        Some(repeat.item),
    );
    assert!(matches!(
        db.repeated_queue_item_with_picks(&session, "saved", "replacement", &[], &picks, window),
        Err(Error::ClientMessageIdReused(_)),
    ));
    assert!(matches!(
        db.repeated_queue_item(&session, "saved", "pick", &[], window),
        Err(Error::ClientMessageIdReused(_)),
    ));
    assert_eq!(db.queue(&session).unwrap().len(), window.items as usize + 1);
    deliver(&mut db, original, 10);
    assert!(db.latest_delivered_pick(&session).unwrap().is_none());
}

#[test]
fn denial_at_commit_removes_the_staged_row_and_keeps_the_operation_retryable() {
    let mut db = Db::open_in_memory().unwrap();
    let session = session(&mut db);
    let picks = [element("button", 1)];
    let operation = Some(("op", RepeatWindow::default()));
    let result = db.push_queue_item_once_with_picks_guarded(
        &session,
        "pick",
        &[],
        &picks,
        DeliveryMode::AfterTurn,
        operation,
        |_| Err(Error::PickedSendExpired),
    );
    assert!(matches!(result, Err(Error::PickedSendExpired)));
    assert!(db.queue(&session).unwrap().is_empty());
    let accepted = push(&mut db, &session, "op", &picks).unwrap();
    let repeat = db
        .push_queue_item_once_with_picks_guarded(
            &session,
            "pick",
            &[],
            &picks,
            DeliveryMode::AfterTurn,
            operation,
            |_| panic!("an existing receipt must not reserve another gesture"),
        )
        .unwrap();
    assert!(repeat.already_accepted);
    assert_eq!(repeat.item.id, accepted.item.id);
}

#[test]
fn editing_or_cancelling_before_delivery_permanently_invalidates_a_pick() {
    let mut db = Db::open_in_memory().unwrap();
    let s = session(&mut db);
    let picks = [
        serde_json::from_value(json!({"tag":"main","selector":":root","inner":"<p>…"})).unwrap(),
    ];
    let edited = push(&mut db, &s, "edit", &picks).unwrap().item.id;
    db.edit_queue_item(edited, "pick").unwrap();
    deliver(&mut db, edited, 10);
    let cancelled = push(&mut db, &s, "cancel", &picks).unwrap().item.id;
    db.cancel_queue_item(cancelled).unwrap();
    let repeat = push(&mut db, &s, "cancel", &picks).unwrap();
    assert!(repeat.already_accepted);
    assert_eq!(repeat.item.id, cancelled);
    db.set_queue_status(cancelled, QueueStatus::Queued).unwrap();
    deliver(&mut db, cancelled, 20);
    assert_eq!(db.latest_delivered_pick(&s).unwrap(), None);
}

#[test]
fn an_oversized_or_failed_selection_rolls_back_the_whole_message() {
    let mut db = Db::open_in_memory().unwrap();
    let s = session(&mut db);
    let picks = vec![element("main", 1); MAX_PICKED_ELEMENTS + 1];
    assert!(matches!(
        push(&mut db, &s, "op", &picks),
        Err(Error::TooManyPickedElements)
    ));
    db.conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_pick BEFORE UPDATE OF picked_elements
        ON queue_items BEGIN SELECT RAISE(ABORT, 'failed selection'); END;",
        )
        .unwrap();
    assert!(matches!(
        push(&mut db, &s, "op", &picks[..MAX_PICKED_ELEMENTS]),
        Err(Error::Sqlite(_))
    ));
    assert!(db.queue(&s).unwrap().is_empty());
    db.conn.execute_batch("DROP TRIGGER fail_pick").unwrap();
    assert!(
        !push(&mut db, &s, "op", &picks[..MAX_PICKED_ELEMENTS])
            .unwrap()
            .already_accepted
    );
}

#[test]
fn rich_picks_over_the_legacy_size_survive_delivery_and_retry() {
    let mut db = Db::open_in_memory().unwrap();
    let session = session(&mut db);
    let html = format!("<main>{}</main>", "<span>…</span>".repeat(220));
    let rich:PreviewPickedElement = serde_json::from_value(json!({"tag":"main","selector":":root","details":{"selector":"#fixture","html":html,"html_truncated":false,"computed":null}})).unwrap();
    let picks = vec![rich.clone(); MAX_PICKED_ELEMENTS];
    assert!(serde_json::to_vec(&picks).unwrap().len() > 4608);
    let pushed = push(&mut db, &session, "rich", &picks).unwrap();
    deliver(&mut db, pushed.item.id, 42);
    assert_eq!(
        db.latest_delivered_pick_with_revision(&session).unwrap(),
        Some((rich.clone(), None))
    );
    let mut structural = rich;
    structural.mask_selector(|_| false);
    assert_eq!(
        db.latest_delivered_pick(&session).unwrap(),
        Some(structural)
    );
    assert!(
        push(&mut db, &session, "rich", &picks)
            .unwrap()
            .already_accepted
    );
    let mut legacy = picks;
    for pick in &mut legacy {
        pick.omit_details();
    }
    assert!(matches!(
        push(&mut db, &session, "rich", &legacy),
        Err(Error::ClientMessageIdReused(_))
    ));
}

#[test]
fn selector_revision_survives_reopen_and_an_exact_repeat_keeps_the_first_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue.db");
    let mut db = Db::open(&path).unwrap();
    let session = session(&mut db);
    let pick: PreviewPickedElement = serde_json::from_value(json!({"tag":"main","selector":":root","details":{
        "selector":r"[data-testid=fixture\3a label]","html":"<main></main>","html_truncated":false,"computed":null
    }})).unwrap();
    let picks = [pick.clone()];
    let receipt = db
        .push_queue_item_once_with_picks_guarded(
            &session,
            "pick",
            &[],
            &picks,
            DeliveryMode::AfterTurn,
            Some(("operation", RepeatWindow::default())),
            |write| write.with_pick_revision("fixture-revision")?.commit(),
        )
        .unwrap();
    deliver(&mut db, receipt.item.id, 42);
    drop(db);
    let mut db = Db::open(&path).unwrap();
    assert_eq!(
        db.latest_delivered_pick_with_revision(&session).unwrap(),
        Some((pick.clone(), Some("fixture-revision".into())))
    );
    let repeated = push(&mut db, &session, "operation", &picks).unwrap();
    assert!(repeated.already_accepted);
    assert_eq!(repeated.item.id, receipt.item.id);
    let mut reduced = pick;
    reduced.mask_selector(|_| false);
    assert!(matches!(
        push(&mut db, &session, "operation", &[reduced]),
        Err(Error::ClientMessageIdReused(_))
    ));
}

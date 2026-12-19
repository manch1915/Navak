use super::*;
use crate::OutboxChange;
use crate::sessions::tests::new_session;
use navak_core::outbox::{OutboxActor, OutboxStep};

const ROOT: &str = r"C:\fixture\desk";

fn desktop_press(
    db: &mut Db,
    session: &SessionId,
    card: (&str, u32),
    target: &PreviewTarget,
    operation: &str,
) -> Result<Option<crate::Stepped>> {
    db.approve_preview_card_from_desktop(
        session,
        card,
        target,
        "Review masked launch",
        operation,
        101,
    )
}

fn card(session: &SessionId, key: &str) -> NewOutboxEntry {
    NewOutboxEntry {
        session_id: session.clone(),
        class: PREVIEW_LAUNCH_CLASS.into(),
        recipient: "localhost".into(),
        text: "Review masked launch".into(),
        source: TextSource::AgentFile,
        translation: None,
        idempotency_key: key.into(),
        cwd: None,
        created_at: 100,
    }
}

// Build an audit row written by an older engine, before preview cards had their own decision path.
fn legacy_approve(db: &mut Db, id: &str, revision: u32) {
    db.conn
        .execute("UPDATE outbox SET class='legacy' WHERE id=?1", [id])
        .unwrap();
    db.outbox_step(&OutboxChange {
        id: id.into(),
        step: OutboxStep::Approve,
        actor: OutboxActor::Owner,
        at: 101,
        operation_id: Some("approve".into()),
        expected_revision: Some(revision),
        failure: None,
        result: None,
    })
    .unwrap();
    db.conn
        .execute(
            "UPDATE outbox SET class=?2 WHERE id=?1",
            params![id, PREVIEW_LAUNCH_CLASS],
        )
        .unwrap();
}

#[test]
fn a_preview_result_is_ordered_with_the_exact_cards_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preview-publication.sqlite");
    let mut db = Db::open(&path).unwrap();
    let mut other = Db::open(&path).unwrap();
    other.conn.busy_timeout(std::time::Duration::ZERO).unwrap();
    let owner = db.create_session(&new_session(ROOT)).unwrap().id;
    let target = PreviewTarget::new(ROOT, "fixture", [3; 32]);
    let (entry, _) = db
        .enqueue_preview_card(&card(&owner, "once"), &target)
        .unwrap();
    desktop_press(&mut db, &owner, (&entry.id, 0), &target, "desktop")
        .unwrap()
        .unwrap();
    db.set_session_state(&owner, navak_core::model::SessionState::Active, None)
        .unwrap();
    let targets = std::slice::from_ref(&target);
    let sent = db.with_preview_permissions(&owner, targets, || {
        let error = other.revoke_preview_card(&owner, &entry.id).unwrap_err();
        assert!(matches!(error, Error::Sqlite(ref e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)));
        true
    }).unwrap();
    assert_eq!(sent, Some(true));
    assert!(other.revoke_preview_card(&owner, &entry.id).unwrap());
    assert!(
        db.with_preview_permissions(&owner, targets, || panic!("revoked result delivered"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn only_the_pinned_desktop_review_grants_its_target_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review.sqlite");
    let mut db = Db::open(&path).unwrap();
    let selected = db.create_session(&new_session(ROOT)).unwrap().id;
    let same = db.create_session(&new_session(ROOT)).unwrap().id;
    let outside = db.create_session(&new_session(r"C:\other")).unwrap().id;
    let target = PreviewTarget::new(ROOT, "real-server-name", [7; 32]);
    let new = card(&selected, "review");
    let (first, created) = db.enqueue_preview_card(&new, &target).unwrap();
    assert!(created);
    let mut second = Db::open(&path).unwrap();
    let (repeated, created) = second.enqueue_preview_card(&new, &target).unwrap();
    assert!(!created);
    assert_eq!(repeated.id, first.id);
    let changed = PreviewTarget::new(ROOT, "real-server-name", [8; 32]);
    let renamed = PreviewTarget::new(ROOT, "different-server", [7; 32]);
    assert!(matches!(
        second.enqueue_preview_card(&new, &renamed),
        Err(Error::OutboxKeyReused)
    ));
    assert!(!db.preview_approved(&selected, &target).unwrap());
    assert!(
        desktop_press(&mut db, &same, (&first.id, 0), &target, "desktop")
            .unwrap()
            .is_none()
    );
    assert!(
        desktop_press(&mut db, &selected, (&first.id, 1), &target, "desktop")
            .unwrap()
            .is_none()
    );
    assert!(
        desktop_press(&mut db, &selected, (&first.id, 0), &changed, "desktop")
            .unwrap()
            .is_none()
    );
    assert!(
        desktop_press(&mut db, &selected, (&first.id, 0), &target, "desktop")
            .unwrap()
            .is_some()
    );
    assert!(
        desktop_press(&mut second, &selected, (&first.id, 0), &target, "desktop")
            .unwrap()
            .is_some()
    );
    assert!(db.outbox_ids_to_send().unwrap().is_empty());
    let replay = desktop_press(&mut db, &selected, (&first.id, 0), &target, "desktop")
        .unwrap()
        .unwrap();
    assert!(replay.already_done);
    for (step, actor) in [
        (OutboxStep::Approve, OutboxActor::Owner),
        (OutboxStep::Retry, OutboxActor::Owner),
        (OutboxStep::Send, OutboxActor::Engine),
        (OutboxStep::Sent, OutboxActor::Engine),
    ] {
        let change = OutboxChange {
            id: first.id.clone(),
            step,
            actor,
            at: 102,
            operation_id: Some("desktop".into()),
            expected_revision: Some(0),
            failure: None,
            result: None,
        };
        let attempt = if step == OutboxStep::Retry {
            db.retry_outbox(&change, true)
        } else {
            db.outbox_step(&change)
        };
        assert!(matches!(attempt, Err(Error::OutboxTransition { .. })));
    }
    assert_eq!(db.outbox_log(&first.id).unwrap().len(), 2);
    drop((db, second));

    let mut db = Db::open(&path).unwrap();
    assert!(db.outbox_ids_to_send().unwrap().is_empty());
    assert!(db.preview_approved(&same, &target).unwrap());
    for other in [
        changed,
        renamed,
        PreviewTarget::new(r"C:\other", "real-server-name", [7; 32]),
    ] {
        assert!(!db.preview_approved(&selected, &other).unwrap());
    }
    assert!(!db.preview_approved(&outside, &target).unwrap());
    assert!(!db.revoke_preview_card(&same, &first.id).unwrap());
    assert!(db.preview_approved(&selected, &target).unwrap());
    assert!(db.revoke_preview_card(&selected, &first.id).unwrap());
    drop(db);
    let mut db = Db::open(&path).unwrap();
    assert!(
        desktop_press(&mut db, &selected, (&first.id, 0), &target, "desktop")
            .unwrap()
            .is_none()
    );
    assert!(!db.preview_approved(&same, &target).unwrap());
    assert!(db.enqueue_preview_card(&new, &target).is_err());
}

#[test]
fn edited_generic_expired_and_non_desktop_cards_never_grant() {
    let mut db = Db::open_in_memory().unwrap();
    let session = db.create_session(&new_session(ROOT)).unwrap().id;
    let target = PreviewTarget::new(ROOT, "web", [3; 32]);
    let generic = card(&session, "generic");
    let (foreign, _) = db.enqueue_outbox(&generic).unwrap();
    assert!(db.enqueue_preview_card(&generic, &target).is_err());
    legacy_approve(&mut db, &foreign.id, 0);
    assert!(
        desktop_press(&mut db, &session, (&foreign.id, 0), &target, "desktop")
            .unwrap()
            .is_none()
    );

    let (edited, _) = db
        .enqueue_preview_card(&card(&session, "edited"), &target)
        .unwrap();
    db.edit_outbox(&edited.id, "replacement", None, 100)
        .unwrap();
    assert!(
        desktop_press(&mut db, &session, (&edited.id, 1), &target, "desktop")
            .unwrap()
            .is_none()
    );
    let (expired, _) = db
        .enqueue_preview_card(&card(&session, "expired"), &target)
        .unwrap();
    db.expire_outbox(101, 102).unwrap();
    assert!(
        desktop_press(&mut db, &session, (&expired.id, 0), &target, "desktop")
            .unwrap()
            .is_none()
    );

    let (other, _) = db
        .enqueue_preview_card(&card(&session, "other"), &target)
        .unwrap();
    legacy_approve(&mut db, &other.id, 0);
    assert!(db.outbox_ids_to_send().unwrap().is_empty());
    // A local console decision is an Owner audit entry too. It has no desktop seal.
    assert!(
        desktop_press(&mut db, &session, (&other.id, 0), &target, "approve")
            .unwrap()
            .is_none()
    );
    // Historical audit fixtures: today's Telegram decision API independently
    // rejects this class. Its audited or malformed legacy rows must also fail here.
    for (actor, user) in [
        ("telegram", Some(7_i64)),
        ("engine", None),
        ("owner", Some(7_i64)),
    ] {
        db.conn
            .execute(
                "UPDATE outbox_log SET actor=?2,telegram_user_id=?3 WHERE step='approve'
            AND entry_seq=(SELECT seq FROM outbox WHERE id=?1)",
                params![other.id, actor, user],
            )
            .unwrap();
        assert!(
            desktop_press(&mut db, &session, (&other.id, 0), &target, "desktop")
                .unwrap()
                .is_none()
        );
    }
    assert!(!db.preview_approved(&session, &target).unwrap());
    db.conn
        .execute("UPDATE outbox SET state='failed' WHERE id=?1", [&other.id])
        .unwrap();
    let retry = OutboxChange {
        id: other.id.clone(),
        step: OutboxStep::Retry,
        actor: OutboxActor::Owner,
        at: 102,
        operation_id: Some("historical-retry".into()),
        expected_revision: Some(0),
        failure: None,
        result: None,
    };
    assert!(matches!(
        db.retry_outbox(&retry, true),
        Err(Error::OutboxTransition { .. })
    ));
}

#[test]
fn a_stale_root_and_a_failed_pin_insert_leave_no_orphan_card() {
    let mut db = Db::open_in_memory().unwrap();
    let session = db.create_session(&new_session(ROOT)).unwrap().id;
    let valid = PreviewTarget::new(ROOT, "web", [1; 32]);
    let other = PreviewTarget::new(r"C:\other", "web", [1; 32]);
    let new = card(&session, "root");
    assert!(matches!(
        db.enqueue_preview_card(&new, &other),
        Err(Error::PreviewCardMismatch)
    ));
    db.conn
        .execute_batch(
            "CREATE TEMP TRIGGER fixture_write_error BEFORE INSERT ON preview_launch_cards
        BEGIN SELECT RAISE(ABORT,'fixture'); END;",
        )
        .unwrap();
    assert!(db.enqueue_preview_card(&new, &valid).is_err());
    let count: i64 = db
        .conn
        .query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    db.conn
        .execute_batch("DROP TRIGGER fixture_write_error")
        .unwrap();
    let (entry, _) = db.enqueue_preview_card(&new, &valid).unwrap();
    db.conn
        .execute_batch(
            "CREATE TEMP TRIGGER fixture_seal_error BEFORE UPDATE OF approval_log_id
        ON preview_launch_cards BEGIN SELECT RAISE(ABORT,'fixture'); END;",
        )
        .unwrap();
    assert!(desktop_press(&mut db, &session, (&entry.id, 0), &valid, "press").is_err());
    assert_eq!(
        db.outbox_entry(&entry.id).unwrap().state,
        navak_core::outbox::OutboxState::Pending
    );
    assert_eq!(db.outbox_log(&entry.id).unwrap().len(), 1);
    db.conn
        .execute_batch("DROP TRIGGER fixture_seal_error")
        .unwrap();
    db.conn
        .execute(
            "UPDATE sessions SET cwd=?2 WHERE id=?1",
            params![session.as_str(), r"C:\changed"],
        )
        .unwrap();
    assert!(
        desktop_press(&mut db, &session, (&entry.id, 0), &valid, "desktop")
            .unwrap()
            .is_none()
    );
}

#[test]
fn schema_16_migrates_without_granting_historical_approvals() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v16.sqlite");
    let mut old = Connection::open(&path).unwrap();
    crate::migrate::migrate(&mut old, &crate::migrate::MIGRATIONS[..16]).unwrap();
    super::super::ensure_tables(&old).unwrap();
    let mut old = Db {
        peer_writer: None,
        conn: old,
        machine: crate::installation::fresh(),
    };
    let session = old.create_session(&new_session(ROOT)).unwrap().id;
    let legacy = card(&session, "legacy");
    let (entry, _) = old.enqueue_outbox(&legacy).unwrap();
    legacy_approve(&mut old, &entry.id, 0);
    drop(old);

    let mut migrated = Db::open(path).unwrap();
    let target = PreviewTarget::new(ROOT, "web", [1; 32]);
    assert!(migrated.schema_version().unwrap() >= 17);
    assert!(migrated.enqueue_preview_card(&legacy, &target).is_err());
    assert!(
        desktop_press(&mut migrated, &session, (&entry.id, 0), &target, "desktop")
            .unwrap()
            .is_none()
    );
    assert!(!migrated.preview_approved(&session, &target).unwrap());
}

#[test]
fn devserver_log_card_never_grants_launch_another_session_run_or_filter() {
    let mut db = Db::open_in_memory().unwrap();
    let one = db.create_session(&new_session(ROOT)).unwrap().id;
    let two = db.create_session(&new_session(ROOT)).unwrap().id;
    let launch = PreviewTarget::new(ROOT, "dev", [3; 32]);
    let run = uuid::Uuid::new_v4();
    let errors = launch.for_agent_logs(run, true);
    let mut draft = card(&one, "logs-only");
    draft.class = PREVIEW_LOG_CLASS.into();
    draft.recipient = errors.recipient();
    draft.text = "Grant this session the masked error tail of this run".into();
    let (saved, _) = db.enqueue_preview_card(&draft, &errors).unwrap();
    let (id, _, restored) = db.preview_review_target(&saved.id).unwrap().unwrap();
    assert_eq!(id, one);
    assert_eq!(restored, errors);
    assert!(!db.preview_approved(&one, &errors).unwrap());
    assert!(
        db.approve_preview_card_from_desktop(
            &one,
            (&saved.id, saved.revision),
            &errors,
            &draft.text,
            "accept-logs",
            101
        )
        .unwrap()
        .is_some()
    );
    db.set_session_state(&one, navak_core::model::SessionState::Active, None)
        .unwrap();
    assert_eq!(
        db.with_preview_permissions(&one, &[errors], || 7).unwrap(),
        Some(7)
    );
    assert_eq!(
        db.with_preview_permissions(&one, &[errors, launch], || panic!("unexpected dispatch"))
            .unwrap(),
        None::<()>
    );
    assert_eq!(
        db.with_preview_permissions(&two, &[errors], || panic!("foreign dispatch"))
            .unwrap(),
        None::<()>
    );
    assert!(db.preview_approved(&one, &errors).unwrap());
    assert!(!db.preview_approved(&two, &errors).unwrap());
    for other in [
        launch,
        launch.for_agent_logs(run, false),
        launch.for_agent_logs(uuid::Uuid::new_v4(), true),
    ] {
        assert!(!db.preview_approved(&one, &other).unwrap());
    }
    assert!(!db.outbox_ids_to_send().unwrap().contains(&saved.id));
    assert_eq!(db.preview_log_request_index(&one, &errors).unwrap(), 0);
    assert_eq!(
        db.release_preview_logs(&one, launch, errors, || Some("private tail"))
            .unwrap(),
        None
    );
    let launch_card = card(&one, "launch-after-log-request");
    let (launched, _) = db.enqueue_preview_card(&launch_card, &launch).unwrap();
    desktop_press(
        &mut db,
        &one,
        (&launched.id, launched.revision),
        &launch,
        "approve-launch",
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        db.release_preview_logs(&one, launch, errors, || None::<&str>)
            .unwrap(),
        None
    );
    assert!(db.preview_approved(&one, &errors).unwrap());
    assert_eq!(
        db.release_preview_logs(&one, launch, errors, || Some("private tail"))
            .unwrap(),
        Some("private tail")
    );
    assert_eq!(
        db.release_preview_logs(&one, launch, errors, || panic!("duplicate read"))
            .unwrap(),
        None::<()>
    );
    assert_eq!(db.preview_log_request_index(&one, &errors).unwrap(), 1);
    assert!(db.outbox_entry(&saved.id).unwrap().result.is_none());
    assert!(db.revoke_preview_card(&one, &saved.id).unwrap());
    assert!(!db.preview_approved(&one, &errors).unwrap());
}

use super::*;
use crate::OutboxChange;
use crate::sessions::tests::new_session;
use navak_core::model::SessionId;
use navak_core::outbox::{OutboxActor, OutboxState, OutboxStep, TextSource};

mod import_merge;
mod plugin;

fn publication() -> ArtifactPublication {
    ArtifactPublication {
        artifact_id: "art-0123456789abcdef".into(),
        version: 2,
        size: 6,
        sha256: [7; 32],
        url: "https://owner.test/dav/report.md".into(),
        public_url: "https://owner.test/report".into(),
        credential_version: u64::MAX,
    }
}

fn card(session: &SessionId) -> NewOutboxEntry {
    NewOutboxEntry {
        session_id: session.clone(),
        class: ARTIFACT_PUBLISH_CLASS.into(),
        recipient: publication().url,
        text: "Publish the reviewed six-byte version".into(),
        source: TextSource::Owner,
        translation: None,
        idempotency_key: "manual-1".into(),
        cwd: None,
        created_at: 100,
    }
}

fn change(id: &str, actor: OutboxActor, step: OutboxStep, op: Option<&str>) -> OutboxChange {
    OutboxChange {
        id: id.into(),
        step,
        actor,
        at: 101,
        operation_id: op.map(str::to_owned),
        failure: None,
        expected_revision: None,
        result: None,
    }
}

fn approval(id: &str) -> OutboxChange {
    let mut approve = change(id, OutboxActor::Owner, OutboxStep::Approve, Some("press"));
    approve.expected_revision = Some(0);
    approve
}

#[test]
fn immutable_publication_survives_restart_and_needs_a_claimed_owner_decision() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.sqlite");
    let mut db = Db::open(&path).unwrap();
    let session = db.create_session(&new_session(r"C:\fixture")).unwrap().id;
    let new = card(&session);
    let target = publication();
    let (card, created) = db.enqueue_artifact_publication(&new, &target).unwrap();
    assert!(created);
    assert_eq!(card.state, OutboxState::Pending);
    assert!(db.artifact_publication(&card.id).unwrap().is_none());
    assert!(matches!(
        db.edit_outbox(&card.id, "change", None, 101),
        Err(Error::ArtifactPublicationMismatch)
    ));
    assert_eq!(db.outbox_log(&card.id).unwrap().len(), 1);
    let a = approval(&card.id);
    db.outbox_step(&a).unwrap();
    assert!(db.outbox_step(&a).unwrap().already_done);
    assert!(db.artifact_publication(&card.id).unwrap().is_none());
    drop(db);
    let mut db = Db::open(&path).unwrap();
    assert!(!db.enqueue_artifact_publication(&new, &target).unwrap().1);
    let send = change(&card.id, OutboxActor::Engine, OutboxStep::Send, None);
    db.outbox_step(&send).unwrap();
    assert!(db.outbox_step(&send).is_err());
    assert_eq!(
        db.artifact_publication(&card.id).unwrap(),
        Some(target.clone())
    );
    db.recover_outbox(110).unwrap();
    assert!(db.artifact_publication(&card.id).unwrap().is_none());
    let mut retry = change(
        &card.id,
        OutboxActor::Owner,
        OutboxStep::Retry,
        Some("retry"),
    );
    retry.expected_revision = Some(0);
    assert!(db.retry_outbox(&retry, false).is_err());
    db.retry_outbox(&retry, true).unwrap();
    db.outbox_step(&send).unwrap();
    assert_eq!(db.artifact_publication(&card.id).unwrap(), Some(target));
    db.outbox_step(&change(
        &card.id,
        OutboxActor::Engine,
        OutboxStep::Sent,
        None,
    ))
    .unwrap();
    assert!(db.artifact_publication(&card.id).unwrap().is_none());
}

#[test]
fn publication_key_names_exactly_one_card_and_target() {
    let mut db = Db::open_in_memory().unwrap();
    let session = db.create_session(&new_session(r"C:\fixture")).unwrap().id;
    let new = card(&session);
    let target = publication();
    let (entry, _) = db.enqueue_artifact_publication(&new, &target).unwrap();
    assert!(
        db.conn
            .execute(
                "UPDATE outbox_artifact_publications SET credential_version=zeroblob(8)",
                []
            )
            .is_err()
    );
    assert!(matches!(
        db.pin_outbox_push(&entry.id, "unrelated", "different"),
        Err(Error::ArtifactPublicationMismatch)
    ));
    let mut changed = target.clone();
    changed.credential_version -= 1;
    assert!(matches!(
        db.enqueue_artifact_publication(&new, &changed),
        Err(Error::OutboxKeyReused)
    ));
    changed = target.clone();
    changed.public_url.push_str("/elsewhere");
    assert!(matches!(
        db.enqueue_artifact_publication(&new, &changed),
        Err(Error::OutboxKeyReused)
    ));
    changed = target.clone();
    changed.version += 1;
    assert!(matches!(
        db.enqueue_artifact_publication(&new, &changed),
        Err(Error::OutboxKeyReused)
    ));
    changed = target.clone();
    changed.sha256[0] ^= 1;
    assert!(matches!(
        db.enqueue_artifact_publication(&new, &changed),
        Err(Error::OutboxKeyReused)
    ));
    let mut other = card(&session);
    other.text.push('!');
    assert!(matches!(
        db.enqueue_artifact_publication(&other, &target),
        Err(Error::OutboxKeyReused)
    ));
    other = card(&session);
    other.recipient.push_str("/other");
    changed = target.clone();
    changed.url = other.recipient.clone();
    assert!(matches!(
        db.enqueue_artifact_publication(&other, &changed),
        Err(Error::OutboxKeyReused)
    ));
    assert!(matches!(
        db.enqueue_outbox(&new),
        Err(Error::OutboxKeyReused)
    ));
    let reject = change(
        &entry.id,
        OutboxActor::Owner,
        OutboxStep::Reject,
        Some("reject"),
    );
    db.outbox_step(&reject).unwrap();
    assert!(db.outbox_step(&approval(&entry.id)).is_err());
    assert!(db.artifact_publication(&entry.id).unwrap().is_none());
}

#[test]
fn migration_never_upgrades_a_text_card_into_a_publication() {
    use crate::migrate::{MIGRATIONS, migrate};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("older.sqlite");
    let mut old = Connection::open(&path).unwrap();
    migrate(&mut old, &MIGRATIONS[..17]).unwrap();
    super::super::ensure_tables(&old).unwrap();
    old.execute_batch("INSERT INTO projects(id,path,name) VALUES(1,'fixture','fixture');
        INSERT INTO sessions(id,agent,project_id,cwd,title,state,class,origin,created_at,last_activity_at)
        VALUES('origin','codex',1,'fixture','Receipt','asleep','interactive','navak',100,100);")
        .unwrap();
    old.execute("INSERT INTO outbox(id,session_id,class,recipient,body,source,idempotency_key,state,created_at)
        VALUES('old','origin',?1,?2,'Publish the reviewed six-byte version','owner','manual-1','pending',100)",
        params![ARTIFACT_PUBLISH_CLASS, publication().url]).unwrap();
    drop(old);
    let mut db = Db::open(&path).unwrap();
    let new = card(&SessionId("origin".into()));
    assert!(matches!(
        db.enqueue_artifact_publication(&new, &publication()),
        Err(Error::OutboxKeyReused)
    ));
    db.outbox_step(&approval("old")).unwrap();
    db.outbox_step(&change("old", OutboxActor::Engine, OutboxStep::Send, None))
        .unwrap();
    assert!(db.artifact_publication("old").unwrap().is_none());
}

#[test]
fn invalid_publication_or_failed_target_insert_leaves_no_card() {
    let mut db = Db::open_in_memory().unwrap();
    let session = db.create_session(&new_session(r"C:\fixture")).unwrap().id;
    let new = card(&session);
    for bad in [
        "https://name:password@fixture.test/file",
        "https://fixture.test/file?key=value",
        "https://fixture.test/#fragment",
    ] {
        let mut target = publication();
        target.public_url = bad.into();
        assert!(matches!(
            db.enqueue_artifact_publication(&new, &target),
            Err(Error::ArtifactPublicationMismatch)
        ));
    }
    db.conn
        .execute_batch(
            "CREATE TRIGGER fixture_abort BEFORE INSERT ON outbox_artifact_publications
        BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
        )
        .unwrap();
    assert!(
        db.enqueue_artifact_publication(&new, &publication())
            .is_err()
    );
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM outbox", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM outbox_log", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn engine_approval_alone_does_not_release_a_publication() {
    let mut db = Db::open_in_memory().unwrap();
    let session = db.create_session(&new_session(r"C:\fixture")).unwrap().id;
    let (entry, _) = db
        .enqueue_artifact_publication(&card(&session), &publication())
        .unwrap();
    let automated = change(&entry.id, OutboxActor::Engine, OutboxStep::Approve, None);
    // The generic state machine permits engine-originated transitions. A publication needs
    // evidence of the person's decision on this immutable card before the target is returned.
    db.outbox_step(&automated).unwrap();
    db.outbox_step(&change(
        &entry.id,
        OutboxActor::Engine,
        OutboxStep::Send,
        None,
    ))
    .unwrap();
    assert!(db.artifact_publication(&entry.id).unwrap().is_none());
}

#[test]
fn telegram_decision_does_not_release_a_claimed_publication() {
    let mut db = Db::open_in_memory().unwrap();
    let session = db.create_session(&new_session(r"C:\fixture")).unwrap().id;
    let (entry, _) = db
        .enqueue_artifact_publication(&card(&session), &publication())
        .unwrap();
    db.outbox_step(&approval(&entry.id)).unwrap();
    db.outbox_step(&change(
        &entry.id,
        OutboxActor::Engine,
        OutboxStep::Send,
        None,
    ))
    .unwrap();
    assert!(db.artifact_publication(&entry.id).unwrap().is_some());

    // Alter the fixture's single decision record; the sender has already claimed this card.
    for (actor, telegram_user, step, from) in [
        ("telegram", Some(7_i64), "approve", "pending"),
        ("owner", Some(7), "approve", "pending"),
        ("telegram", None, "approve", "pending"),
        ("owner", None, "retry", "pending"),
        ("owner", None, "approve", "failed"),
    ] {
        let changed = db
            .conn
            .execute(
                "UPDATE outbox_log SET actor=?1,telegram_user_id=?2,step=?3,from_state=?4
             WHERE entry_seq=(SELECT seq FROM outbox WHERE id=?5) AND operation_id='press'",
                params![actor, telegram_user, step, from, entry.id],
            )
            .unwrap();
        assert_eq!(changed, 1);
        assert!(
            db.artifact_publication(&entry.id).unwrap().is_none(),
            "{actor} {step} from {from}"
        );
    }
}

use super::*;
use crate::{PhoneHistorySource, plugins::StoredPlugin};

fn registered(db: &mut Db) -> (PhoneHistorySource, StoredPlugin, NewOutboxEntry) {
    let session = db.create_session(&new_session(r"C:\synthetic")).unwrap().id;
    db.install_plugin(
        "proposer",
        None,
        &"a".repeat(64),
        "reviewed",
        b"synthetic archive",
    )
    .unwrap();
    let record = db.plugin_record("proposer").unwrap().unwrap();
    let source = db.phone_history_source(&session).unwrap();
    let mut new = card(&session);
    new.idempotency_key = uuid::Uuid::new_v4().to_string();
    new.source = TextSource::AgentFile;
    new.created_at = crate::db::now_ms();
    (source, record, new)
}

fn count(db: &Db) -> i64 {
    db.conn
        .query_row("SELECT count(*) FROM outbox", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_plugin_holds_one_pending_card_and_never_reissues_a_spent_operation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("proposal.sqlite");
    let mut db = Db::open(&file).unwrap();
    let (source, grant, new) = registered(&mut db);
    let target = publication();
    // A disappearing publisher, client, process, directory or mask drops this exact write.
    drop(
        db.prepare_plugin_artifact_publication(&new, &target, "proposer", &grant, &source)
            .unwrap(),
    );
    assert_eq!(count(&db), 0);
    let (one, created) = db
        .prepare_plugin_artifact_publication(&new, &target, "proposer", &grant, &source)
        .unwrap()()
    .unwrap();
    assert!(created && one.state == OutboxState::Pending);
    assert_eq!(one.recipient, target.url);
    assert!(db.artifact_publication(&one.id).unwrap().is_none());
    assert_eq!(db.outbox_log(&one.id).unwrap().len(), 1);
    drop(db);
    let mut db = Db::open(&file).unwrap();
    let (same, created) = db
        .prepare_plugin_artifact_publication(&new, &target, "proposer", &grant, &source)
        .unwrap()()
    .unwrap();
    assert!(!created && same.id == one.id);
    let mut switched = target.clone();
    switched.version += 1;
    assert!(matches!(
        db.prepare_plugin_artifact_publication(&new, &switched, "proposer", &grant, &source),
        Err(Error::OutboxKeyReused)
    ));
    let mut approve = approval(&one.id);
    approve.at = new.created_at + 1;
    db.outbox_step(&approve).unwrap();
    assert!(matches!(
        db.prepare_plugin_artifact_publication(&new, &target, "proposer", &grant, &source),
        Err(Error::OutboxKeyReused)
    ));
    assert_eq!(count(&db), 1);

    let mut later = new.clone();
    later.idempotency_key = uuid::Uuid::new_v4().to_string();
    let (two, _) = db
        .prepare_plugin_artifact_publication(&later, &target, "proposer", &grant, &source)
        .unwrap()()
    .unwrap();
    let mut reject = change(
        &two.id,
        OutboxActor::Owner,
        OutboxStep::Reject,
        Some("owner-reject"),
    );
    reject.expected_revision = Some(0);
    reject.at = later.created_at + 1;
    db.outbox_step(&reject).unwrap();
    assert!(matches!(
        db.prepare_plugin_artifact_publication(&later, &target, "proposer", &grant, &source),
        Err(Error::OutboxKeyReused)
    ));
    assert_eq!(count(&db), 2);
}

#[test]
fn a_replay_samples_the_clock_at_commit_and_keeps_the_exact_ttl_boundary() {
    use navak_core::outbox::OUTBOX_PENDING_TTL_MS;
    use std::cell::Cell;
    let dir = tempfile::tempdir().unwrap();
    let mut db = Db::open(dir.path().join("clock.sqlite")).unwrap();
    let (session, grant, mut new) = registered(&mut db);
    new.created_at = 10_000;
    let boundary = new.created_at + OUTBOX_PENDING_TTL_MS;
    let clock = Cell::new(new.created_at);
    let target = publication();
    let (held, _) = db
        .prepare_plugin_publication_with_clock(&new, &target, "proposer", &grant, &session, || {
            clock.get()
        })
        .unwrap()()
    .unwrap();
    new.created_at = boundary - 1;
    for (when, expired) in [(boundary, false), (boundary + 1, true)] {
        clock.set(boundary - 1);
        let commit = db
            .prepare_plugin_publication_with_clock(
                &new,
                &target,
                "proposer",
                &grant,
                &session,
                || clock.get(),
            )
            .unwrap();
        clock.set(when);
        let answer = commit();
        if expired {
            assert!(matches!(answer, Err(Error::OutboxKeyReused)));
        } else {
            let (same, created) = answer.unwrap();
            assert!(!created && same.id == held.id);
        }
    }
    assert_eq!(count(&db), 1);
    assert_eq!(db.outbox_log(&held.id).unwrap().len(), 1);
    assert!(
        db.expire_outbox(boundary - OUTBOX_PENDING_TTL_MS, boundary)
            .unwrap()
            .is_empty()
    );
    let expired = db
        .expire_outbox(boundary + 1 - OUTBOX_PENDING_TTL_MS, boundary + 1)
        .unwrap();
    assert!(
        matches!(expired.as_slice(),[entry] if entry.id==held.id && entry.state==OutboxState::Expired)
    );
}

#[test]
fn an_installation_or_session_change_cannot_reuse_or_create_a_card() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Db::open(dir.path().join("proposal.sqlite")).unwrap();
    let (source, grant, new) = registered(&mut db);
    let target = publication();
    let (_, created) = db
        .prepare_plugin_artifact_publication(&new, &target, "proposer", &grant, &source)
        .unwrap()()
    .unwrap();
    assert!(created);
    db.set_plugin_record("proposer", &grant.revision, "reviewed again")
        .unwrap();
    let fresh = db.plugin_record("proposer").unwrap().unwrap();
    assert!(matches!(
        db.prepare_plugin_artifact_publication(&new, &target, "proposer", &grant, &source),
        Err(Error::PluginSendDenied)
    ));
    assert!(matches!(
        db.prepare_plugin_artifact_publication(&new, &target, "proposer", &fresh, &source),
        Err(Error::OutboxKeyReused)
    ));
    let other = db.create_session(&new_session(r"C:\other")).unwrap().id;
    let foreign = db.phone_history_source(&other).unwrap();
    assert!(matches!(
        db.prepare_plugin_artifact_publication(&new, &target, "proposer", &fresh, &foreign),
        Err(Error::PluginSendDenied)
    ));
    let mut changed = new;
    changed.idempotency_key = uuid::Uuid::new_v4().to_string();
    db.conn
        .execute(
            "UPDATE sessions SET archived=1 WHERE id=?1",
            [source.id.as_str()],
        )
        .unwrap();
    assert!(
        db.prepare_plugin_artifact_publication(&changed, &target, "proposer", &fresh, &source)
            .is_err()
    );
    assert_eq!(count(&db), 1);
}

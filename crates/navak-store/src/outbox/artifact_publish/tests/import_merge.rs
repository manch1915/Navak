use super::*;
use crate::{HistoryRecord, SessionFilter};
use navak_core::model::AgentKind;
use navak_core::outbox::{OutboxCheck, OutboxFailure, OutboxResult};

const AGENT_ID: &str = "same-conversation";

fn sessions(db: &mut Db) -> (SessionId, SessionId) {
    let created = db.create_session(&new_session(r"C:\fixture")).unwrap().id;
    db.import_history(&[HistoryRecord {
        agent: AgentKind::Claude,
        agent_session_id: AGENT_ID.into(),
        cwd: r"C:\fixture".into(),
        title: "From the history scanner".into(),
        created_at: 1,
        last_activity_at: 2,
        transcript_path: r"C:\history\same-conversation.jsonl".into(),
        transcript_mtime: 2,
        transcript_size: 100,
    }])
    .unwrap();
    let imported = db
        .session_by_agent_id(AgentKind::Claude, AGENT_ID)
        .unwrap()
        .unwrap()
        .id;
    (created, imported)
}

fn claimed_card(db: &mut Db, session: &SessionId, key: &str) -> String {
    let mut new = card(session);
    new.idempotency_key = key.into();
    let (entry, _) = db
        .enqueue_artifact_publication(&new, &publication())
        .unwrap();
    db.outbox_step(&approval(&entry.id)).unwrap();
    db.outbox_step(&change(
        &entry.id,
        OutboxActor::Engine,
        OutboxStep::Send,
        None,
    ))
    .unwrap();
    entry.id
}

#[test]
fn imported_session_survives_until_its_last_publication_receipt() {
    let mut db = Db::open_in_memory().unwrap();
    let (created, imported) = sessions(&mut db);
    let first = claimed_card(&mut db, &imported, "one");
    let last = claimed_card(&mut db, &imported, "two");

    assert_eq!(db.set_agent_session_id(&created, AGENT_ID).unwrap(), None);
    assert_eq!(db.set_agent_session_id(&created, AGENT_ID).unwrap(), None);
    assert_eq!(db.count_sessions(&SessionFilter::default()).unwrap(), 2);
    for id in [&created, &imported] {
        let session = db.session(id).unwrap();
        assert_eq!(session.agent_session_id.as_deref(), Some(AGENT_ID));
        assert!(!session.archived);
    }
    assert_eq!(
        db.session_by_agent_id(AgentKind::Claude, AGENT_ID)
            .unwrap()
            .unwrap()
            .id,
        created
    );
    assert_eq!(db.artifact_publication(&last).unwrap(), Some(publication()));

    db.outbox_step(&change(&first, OutboxActor::Engine, OutboxStep::Fail, None))
        .unwrap();
    assert!(db.session(&imported).is_ok());
    let mut finish = change(&last, OutboxActor::Engine, OutboxStep::Sent, None);
    finish.result = Some(OutboxResult {
        revision: 0,
        started_at: 102,
        duration_ms: 5,
        exit_code: None,
        check: OutboxCheck::UploadAccepted,
        output_tail: publication().public_url,
        output_cut: false,
        sent_id: None,
    });
    db.outbox_step(&finish).unwrap();

    let receipt = db.outbox_entry(&last).unwrap();
    assert_eq!(receipt.state, OutboxState::Sent);
    assert_eq!(receipt.result, finish.result);
    assert!(matches!(
        db.session(&imported),
        Err(Error::SessionNotFound(_))
    ));
    assert_eq!(db.set_agent_session_id(&created, AGENT_ID).unwrap(), None);
    assert_eq!(
        db.session(&created).unwrap().agent_session_id.as_deref(),
        Some(AGENT_ID)
    );
}

#[test]
fn restart_interrupts_the_publication_and_completes_the_import_merge() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.sqlite");
    let mut db = Db::open(&path).unwrap();
    let (created, imported) = sessions(&mut db);
    let card = claimed_card(&mut db, &imported, "one");
    db.set_agent_session_id(&created, AGENT_ID).unwrap();
    drop(db);

    let mut db = Db::open(&path).unwrap();
    assert!(db.session(&imported).is_ok());
    assert_eq!(
        db.session(&created).unwrap().agent_session_id.as_deref(),
        Some(AGENT_ID)
    );
    let recovered = db.recover_outbox(110).unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].id, card);
    assert_eq!(recovered[0].failure, Some(OutboxFailure::Interrupted));
    assert!(db.recover_outbox(120).unwrap().is_empty());
    assert!(matches!(
        db.session(&imported),
        Err(Error::SessionNotFound(_))
    ));
    assert_eq!(db.set_agent_session_id(&created, AGENT_ID).unwrap(), None);
}

#[test]
fn import_regains_its_agent_id_if_the_owner_disappears_before_the_receipt() {
    let mut db = Db::open_in_memory().unwrap();
    let (created, imported) = sessions(&mut db);
    let card = claimed_card(&mut db, &imported, "one");
    db.set_agent_session_id(&created, AGENT_ID).unwrap();
    db.delete_session(&created).unwrap();
    db.outbox_step(&change(&card, OutboxActor::Engine, OutboxStep::Fail, None))
        .unwrap();
    assert_eq!(
        db.session_by_agent_id(AgentKind::Claude, AGENT_ID)
            .unwrap()
            .unwrap()
            .id,
        imported
    );
}

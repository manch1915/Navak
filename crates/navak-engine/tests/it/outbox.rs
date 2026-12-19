//! The outbox through a real engine and the `navak` console: an entry the previous
//! engine left being sent is failed at start and never sent again, and a waiting entry
//! is shown whole and approved once.
//!
//! Entries are put in the database before the engine starts: the protocol has no way to
//! create one, by design.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use common::{TestEnv, next_event, stderr, stdout};
use navak_core::outbox::NewOutboxEntry;
use navak_ipc::{ErrorCode, Event, OutboxActor, OutboxFailure, OutboxQuery, OutboxState};
use navak_store::{Db, OutboxChange};

fn new_entry(session: &navak_core::model::SessionId, key: &str, text: &str) -> NewOutboxEntry {
    NewOutboxEntry {
        session_id: session.clone(),
        class: "git_push".to_owned(),
        recipient: "origin".to_owned(),
        text: text.to_owned(),
        source: navak_ipc::TextSource::Agent,
        translation: None,
        idempotency_key: key.to_owned(),
        cwd: Some(r"C:\p".to_owned()),
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
            .try_into()
            .unwrap(),
    }
}

fn step(id: &str, step: navak_ipc::OutboxStep) -> OutboxChange {
    OutboxChange {
        id: id.to_owned(),
        step,
        actor: OutboxActor::Owner,
        at: 1,
        operation_id: None,
        failure: None,
        // An owner's approval names the revision it was made on.
        expected_revision: (step == navak_ipc::OutboxStep::Approve).then_some(0),
        result: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn outbox_should_fail_an_interrupted_send_at_start_and_approve_a_waiting_entry_once() {
    let mut env = TestEnv::new("outbox");
    std::fs::create_dir_all(env.db_path().parent().unwrap()).unwrap();
    let (session, interrupted, waiting) = {
        let mut db = Db::open(env.db_path()).unwrap();
        let session = db.create_session(&env.new_session()).unwrap().id;
        let sent = db
            .enqueue_outbox(&new_entry(&session, "k1", "git push origin main"))
            .unwrap()
            .0
            .id;
        db.outbox_step(&step(&sent, navak_ipc::OutboxStep::Approve))
            .unwrap();
        db.outbox_step(&step(&sent, navak_ipc::OutboxStep::Send))
            .unwrap();
        // The previous engine died here, between the mark and the send.
        let waiting = db
            .enqueue_outbox(&new_entry(&session, "k2", "git push origin fix\u{202E}"))
            .unwrap()
            .0
            .id;
        (session, sent, waiting)
    };

    env.start_engine().await;
    let client = env.client().await;
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let detail = client.outbox_entry(interrupted.clone()).await.unwrap();
    assert_eq!(
        (detail.entry.state, detail.entry.failure),
        (OutboxState::Failed, Some(OutboxFailure::Interrupted))
    );
    let pending = client
        .outbox(OutboxQuery {
            state: Some(OutboxState::Pending),
            ..OutboxQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(
        pending.entries.iter().map(|e| &e.id).collect::<Vec<_>>(),
        [&waiting]
    );

    let listed = env.navak(&["outbox", "list"]);
    let shown = env.navak(&["outbox", "approve", &waiting]);
    let still = client
        .outbox_entry(waiting.clone())
        .await
        .unwrap()
        .entry
        .state;
    let unshown = env.navak(&["outbox", "approve", &waiting, "--yes"]);
    let approved = env.navak(&["outbox", "approve", &waiting, "--yes", "--revision", "0"]);
    let changed = next_event(&mut events, &mut Vec::new(), |e| match e {
        Event::OutboxChanged { entry } if entry.id == waiting => Some(entry.state),
        _ => None,
    })
    .await;
    // The engine carries the approved entry out at once; this one was put in without
    // the shell its command was written for, so it fails without running.
    let carried_out = next_event(&mut events, &mut Vec::new(), |e| match e {
        Event::OutboxChanged { entry }
            if entry.id == waiting && entry.state == OutboxState::Failed =>
        {
            Some((entry.failure, entry.result.as_ref().map(|r| r.exit_code)))
        }
        _ => None,
    })
    .await;
    let again = env.navak(&["outbox", "approve", &waiting, "--yes", "--revision", "0"]);

    assert!(listed.status.success(), "{}", stderr(&listed));
    assert!(
        stdout(&listed).contains(&interrupted),
        "{}",
        stdout(&listed)
    );
    assert!(shown.status.success(), "{}", stderr(&shown));
    assert!(
        stdout(&shown).contains("git push origin fix<U+202E>"),
        "{}",
        stdout(&shown)
    );
    assert!(
        stdout(&shown).contains("--yes --revision 0"),
        "{}",
        stdout(&shown)
    );
    assert_eq!(
        still,
        OutboxState::Pending,
        "approve without --yes only shows"
    );
    assert!(
        !unshown.status.success(),
        "--yes without the shown revision must be refused"
    );
    assert!(approved.status.success(), "{}", stderr(&approved));
    assert!(
        stdout(&approved).contains("is approved"),
        "{}",
        stdout(&approved)
    );
    assert_eq!(changed, OutboxState::Approved);
    assert_eq!(
        carried_out,
        (Some(OutboxFailure::ShellUnknown), Some(None)),
        "nothing ran"
    );
    assert!(!again.status.success(), "a second approval must be refused");
    let log = client.outbox_entry(waiting.clone()).await.unwrap().log;
    assert_eq!(
        log.iter()
            .filter(|r| r.step == navak_ipc::OutboxStep::Approve)
            .count(),
        1
    );
    let missing = client.outbox_entry("nope").await.unwrap_err();
    assert!(
        matches!(&missing, navak_ipc::ClientError::Rpc(err) if err.code == ErrorCode::NotFound),
        "{missing:?}"
    );
}

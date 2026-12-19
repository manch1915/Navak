use navak_core::outbox::{
    NewOutboxEntry, OutboxActor, OutboxEntry, OutboxShell, OutboxState, OutboxStep, TextSource,
};
use serde_json::json;

use super::*;
use crate::{OutboxChange, TelegramButton};

fn pair(db: &mut Db) {
    db.verify_telegram_bot(1).unwrap();
    db.set_telegram_owner(1, 7, 7).unwrap();
}

fn push(db: &mut Db, key: &str) -> TelegramBranchGrant {
    let session = db
        .create_session(&crate::sessions::tests::new_session(r"C:\fixture"))
        .unwrap();
    let (entry, _) = db
        .enqueue_outbox_with_shell(
            &NewOutboxEntry {
                session_id: session.id,
                class: "git_push".into(),
                recipient: "branch".into(),
                text: "git push origin feature".into(),
                source: TextSource::Agent,
                translation: None,
                idempotency_key: key.into(),
                cwd: Some(r"C:\fixture".into()),
                created_at: 100,
            },
            Some(OutboxShell::Posix),
        )
        .unwrap();
    db.pin_outbox_push(&entry.id, "fixture-pin", "branch")
        .unwrap();
    TelegramBranchGrant {
        link: db.telegram_owner_link(7).unwrap().unwrap(),
        entry_id: entry.id,
        revision: 0,
        push_pin: "fixture-pin".into(),
        github_user_id: 23,
        github_repository_id: 51,
    }
}

fn button(db: &mut Db, grant: &TelegramBranchGrant, update: u8) {
    let key = format!("{update:02x}").repeat(16);
    let bytes = [update; 16];
    db.insert_telegram_button(
        1,
        &key,
        &TelegramButton {
            action_json: json!({"Decide":{"decision":{"Outbox":{"outbox_id":grant.entry_id,
            "revision":grant.revision,"choice":"Send"}},"risk":"Low"}})
            .to_string(),
            chat_id: 7,
            generation: 1,
            expires_at_ms: 1000,
        },
    )
    .unwrap();
    db.claim_telegram_button(1, &key).unwrap();
    let update_body = json!({"Owner":{"owner":{"user_id":7,"chat_id":7},"inbound":{
        "Button":{"key":bytes, "message_id":123, "query_id":"fixture"}}}})
    .to_string();
    db.record_telegram_update(1, i64::from(update), 1, Some(&update_body))
        .unwrap();
}

fn approve(db: &mut Db, g: &TelegramBranchGrant, update: i64) -> Option<OutboxEntry> {
    db.telegram_branch_decision(1, (7, update), &g.entry_id, g.revision, g, 200)
        .unwrap()
}

fn dispatch(db: &Db, g: &TelegramBranchGrant) -> TelegramPushDispatch {
    db.telegram_push_dispatch(&g.entry_id, g.revision).unwrap()
}

fn change(g: &TelegramBranchGrant, actor: OutboxActor, step: OutboxStep) -> OutboxChange {
    OutboxChange {
        id: g.entry_id.clone(),
        step,
        actor,
        at: 200,
        operation_id: Some(step.as_str().into()),
        failure: None,
        expected_revision: Some(g.revision),
        result: None,
    }
}

#[test]
fn saved_proof_and_pressed_key_both_belong_to_the_displayed_entry() {
    let mut db = Db::open_in_memory().unwrap();
    pair(&mut db);
    let a = push(&mut db, "test:a");
    let b = push(&mut db, "test:b");
    for g in [&a, &b] {
        assert!(db.record_telegram_branch_card(g, 200).unwrap());
        assert!(db.record_telegram_branch_card(g, 200).unwrap());
    }
    button(&mut db, &a, 1);
    assert!(
        db.telegram_branch_card(8, &a.entry_id, 0)
            .unwrap()
            .is_none()
    );
    assert!(
        db.telegram_branch_decision(1, (7, 1), &a.entry_id, 0, &b, 200)
            .unwrap()
            .is_none()
    );
    assert!(approve(&mut db, &b, 1).is_none());
    let transferred = TelegramBranchGrant {
        github_repository_id: 52,
        ..a.clone()
    };
    assert!(!db.record_telegram_branch_card(&transferred, 200).unwrap());
    assert!(approve(&mut db, &transferred, 1).is_none());
    assert!(
        db.telegram_outbox_decision(1, (7, 1), &a.entry_id, 0, OutboxStep::Approve, 200)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        approve(&mut db, &a, 1).unwrap().state,
        OutboxState::Approved
    );
    assert!(approve(&mut db, &a, 1).is_none());
    assert_eq!(dispatch(&db, &a), TelegramPushDispatch::Granted(a.clone()));
    assert_eq!(dispatch(&db, &b), TelegramPushDispatch::Denied);
    assert_eq!(
        db.outbox_log(&a.entry_id)
            .unwrap()
            .iter()
            .filter_map(|r| r.telegram_user_id)
            .collect::<Vec<_>>(),
        [7]
    );
}

#[test]
fn cards_require_the_authoritative_target_and_deadline_at_issue_and_press() {
    let mut db = Db::open_in_memory().unwrap();
    pair(&mut db);
    let g = push(&mut db, "test:target");
    let expired = 101 + OUTBOX_PENDING_TTL_MS;
    assert!(!db.record_telegram_branch_card(&g, expired).unwrap());
    for changed in [
        TelegramBranchGrant {
            revision: 1,
            ..g.clone()
        },
        TelegramBranchGrant {
            push_pin: "other".into(),
            ..g.clone()
        },
        TelegramBranchGrant {
            github_user_id: 0,
            ..g.clone()
        },
    ] {
        assert!(!db.record_telegram_branch_card(&changed, 200).unwrap());
    }
    db.conn
        .execute("UPDATE outbox SET class='other'", [])
        .unwrap();
    assert!(!db.record_telegram_branch_card(&g, 200).unwrap());
    db.conn
        .execute("UPDATE outbox SET class='git_push', shell=NULL", [])
        .unwrap();
    assert!(!db.record_telegram_branch_card(&g, 200).unwrap());
    db.conn
        .execute("UPDATE outbox SET shell='posix', mcp_tool='push'", [])
        .unwrap();
    assert!(!db.record_telegram_branch_card(&g, 200).unwrap());
    db.conn
        .execute("UPDATE outbox SET mcp_tool=NULL", [])
        .unwrap();
    assert!(db.record_telegram_branch_card(&g, 200).unwrap());
    button(&mut db, &g, 1);
    assert!(
        db.telegram_branch_decision(1, (7, 1), &g.entry_id, 0, &g, expired)
            .unwrap()
            .is_none()
    );
    db.repin_outbox_push(&g.entry_id, "second", "next branch")
        .unwrap();
    assert!(approve(&mut db, &g, 1).is_none());
    let next = TelegramBranchGrant {
        revision: 1,
        push_pin: "second".into(),
        ..g.clone()
    };
    assert!(db.record_telegram_branch_card(&next, 200).unwrap());
    db.edit_outbox(&g.entry_id, "changed", None, 201).unwrap();
    assert!(
        db.telegram_branch_card(7, &g.entry_id, 1)
            .unwrap()
            .is_none()
    );
    assert!(!db.record_telegram_branch_card(&next, 201).unwrap());
    let edited = TelegramBranchGrant {
        revision: 2,
        ..next
    };
    assert!(!db.record_telegram_branch_card(&edited, 201).unwrap());
    assert!(matches!(
        db.pin_outbox_push_revision(&edited.entry_id, 1, "old", "old branch"),
        Err(crate::Error::OutboxRevision {
            expected: 1,
            found: 2,
            ..
        })
    ));
    db.pin_outbox_push_revision(&edited.entry_id, 2, &edited.push_pin, "next branch")
        .unwrap();
    assert!(db.record_telegram_branch_card(&edited, 201).unwrap());
}

#[test]
fn relinking_revokes_a_committed_telegram_approval_and_desktop_retry_has_its_own_authority() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("grants.db");
    let mut db = Db::open(&path).unwrap();
    pair(&mut db);
    let g = push(&mut db, "test:relink");
    assert!(db.record_telegram_branch_card(&g, 200).unwrap());
    button(&mut db, &g, 1);
    drop(db);
    let mut db = Db::open(&path).unwrap();
    assert_eq!(
        db.telegram_branch_card(7, &g.entry_id, 0).unwrap(),
        Some(g.clone())
    );
    assert!(approve(&mut db, &g, 1).is_some());
    drop(db);
    let mut db = Db::open(&path).unwrap();
    db.outbox_step(&change(&g, OutboxActor::Engine, OutboxStep::Send))
        .unwrap();
    assert_eq!(dispatch(&db, &g), TelegramPushDispatch::Granted(g.clone()));
    let mut other = Db::open(&path).unwrap();
    other.clear_telegram_owner(1).unwrap();
    pair(&mut other);
    assert_eq!(dispatch(&db, &g), TelegramPushDispatch::Denied);
    db.outbox_step(&change(&g, OutboxActor::Engine, OutboxStep::Fail))
        .unwrap();
    db.retry_outbox(&change(&g, OutboxActor::Owner, OutboxStep::Retry), true)
        .unwrap();
    assert_eq!(dispatch(&other, &g), TelegramPushDispatch::Desktop);
}

#[test]
fn desktop_approval_and_a_telegram_approval_with_missing_proof_are_distinct() {
    let mut db = Db::open_in_memory().unwrap();
    pair(&mut db);
    let desktop = push(&mut db, "test:desktop");
    let mobile = push(&mut db, "test:mobile");
    db.outbox_step(&change(&desktop, OutboxActor::Owner, OutboxStep::Approve))
        .unwrap();
    assert_eq!(dispatch(&db, &desktop), TelegramPushDispatch::Desktop);
    assert!(db.record_telegram_branch_card(&mobile, 200).unwrap());
    button(&mut db, &mobile, 1);
    assert!(approve(&mut db, &mobile, 1).is_some());
    db.pin_outbox_push(&mobile.entry_id, "substitute", "other")
        .unwrap();
    assert_eq!(dispatch(&db, &mobile), TelegramPushDispatch::Denied);
    db.conn
        .execute("DELETE FROM telegram_branch_grants", [])
        .unwrap();
    assert_eq!(dispatch(&db, &mobile), TelegramPushDispatch::Denied);
}

#[test]
fn failure_linking_the_decision_rolls_back_the_state_log_and_update_together() {
    let mut db = Db::open_in_memory().unwrap();
    pair(&mut db);
    let g = push(&mut db, "test:atomic");
    assert!(db.record_telegram_branch_card(&g, 200).unwrap());
    button(&mut db, &g, 1);
    db.conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_grant BEFORE UPDATE OF approval_log_id
          ON telegram_branch_grants BEGIN SELECT RAISE(ABORT,'fixture'); END",
        )
        .unwrap();
    assert!(
        db.telegram_branch_decision(1, (7, 1), &g.entry_id, 0, &g, 200)
            .is_err()
    );
    assert_eq!(
        db.outbox_entry(&g.entry_id).unwrap().state,
        OutboxState::Pending
    );
    assert!(
        db.outbox_log(&g.entry_id)
            .unwrap()
            .iter()
            .all(|r| r.actor != OutboxActor::Telegram)
    );
    db.conn.execute_batch("DROP TRIGGER fail_grant").unwrap();
    assert!(approve(&mut db, &g, 1).is_some());
}

#[test]
fn concurrent_presses_authorize_one_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let mut db = Db::open(&path).unwrap();
    let mut other = Db::open(&path).unwrap();
    pair(&mut db);
    let g = push(&mut db, "test:race");
    assert!(db.record_telegram_branch_card(&g, 200).unwrap());
    button(&mut db, &g, 1);
    button(&mut db, &g, 2);
    let ready = std::sync::Barrier::new(2);
    let winners = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            ready.wait();
            approve(&mut db, &g, 1).is_some()
        });
        ready.wait();
        let second = approve(&mut other, &g, 2).is_some();
        u8::from(first.join().unwrap()) + u8::from(second)
    });
    assert_eq!(winners, 1);
    assert_eq!(
        db.outbox_log(&g.entry_id)
            .unwrap()
            .iter()
            .filter(|row| row.actor == OutboxActor::Telegram)
            .count(),
        1
    );
    assert_eq!(dispatch(&db, &g), TelegramPushDispatch::Granted(g));
}

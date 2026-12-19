use std::sync::{Arc, Barrier};

use navak_remote::clock::DAY;
use navak_remote::{
    AuthError, GateConfig, ManualClock, MemoryAuditLog, NoConnections, RemoteGate,
    UnknownOutboxRisks,
};

use super::*;

fn fake_device(n: usize) -> Device {
    Device {
        id: DeviceId::parse(&format!("{n:032x}")).unwrap(),
        name: format!("Fixture {n}"),
        token_hash: TokenHash::of(&format!("{n:064x}")),
        key: DeviceKey::from_bytes(&[3; 32]).unwrap(),
        scopes: [Scope::Read, Scope::Send].into_iter().collect(),
        created_at: 100,
        last_seen_at: 100,
        revoked_at: None,
    }
}

#[test]
fn migration_should_keep_rows_and_only_save_a_digest_for_authentication() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("device-migration.db");
    {
        let mut conn = rusqlite::Connection::open(&path).unwrap();
        crate::migrate::migrate(&mut conn, &crate::migrate::MIGRATIONS[..18]).unwrap();
        conn.execute(
            "INSERT INTO settings(key,value) VALUES ('before_devices','kept')",
            [],
        )
        .unwrap();
    }
    let device = fake_device(7);
    let store = Store::open(&path).unwrap();
    store.insert(device.clone()).unwrap();
    assert_eq!(store.list().unwrap(), std::slice::from_ref(&device));
    assert!(store.revoke(&device.id, 300).unwrap());
    drop(store);

    let db = Db::open(&path).unwrap();
    assert_eq!(
        db.setting("before_devices").unwrap().as_deref(),
        Some("kept")
    );
    let (digest, revoked): (Vec<u8>, u64) = db
        .conn
        .query_row(
            "SELECT token_sha256,revoked_at FROM remote_devices",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(digest.as_slice(), device.token_hash.as_bytes());
    assert_eq!(revoked, 300);
    let marker = format!("{:064x}", 7usize);
    for file in std::fs::read_dir(dir.path()).unwrap() {
        let bytes = std::fs::read(file.unwrap().path()).unwrap();
        assert!(!bytes.windows(marker.len()).any(|s| s == marker.as_bytes()));
    }
    let reopened = Store::spawn(db).unwrap();
    assert_eq!(
        reopened.get(&device.id).unwrap().unwrap().revoked_at,
        Some(300)
    );
    assert!(!reopened.revoke(&device.id, 500).unwrap());
}

#[test]
fn authentication_looks_up_one_device_through_its_digest_index() {
    let db = Db::open_in_memory().unwrap();
    let sql = format!(
        "EXPLAIN QUERY PLAN SELECT {DEVICE_FIELDS} FROM remote_devices WHERE token_sha256=?1"
    );
    let detail: String = db
        .conn
        .query_row(&sql, [[0u8; 32].as_slice()], |row| row.get(3))
        .unwrap();
    assert!(
        detail.contains("SEARCH remote_devices") && detail.contains("token_sha256=?"),
        "{detail}"
    );
    let store = Store::spawn(db).unwrap();
    let a = fake_device(1);
    let b = fake_device(2);
    store.insert(a.clone()).unwrap();
    store.insert(b.clone()).unwrap();
    assert!(store.by_token_hash(a.token_hash).unwrap().as_ref() == Some(&a));
    assert!(store.by_token_hash(b.token_hash).unwrap().as_ref() == Some(&b));
    assert!(
        store
            .by_token_hash(TokenHash::of("absent"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_stale_activity_write_cannot_undo_another_connections_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("device-race.db");
    let auth = Store::open(&path).unwrap();
    let owner = Store::open(&path).unwrap();
    let device = fake_device(1);
    auth.insert(device.clone()).unwrap();
    let ready = Barrier::new(2);
    let committed = Barrier::new(2);
    std::thread::scope(|s| {
        let reader = s.spawn(|| {
            let snapshot = auth.get(&device.id).unwrap().unwrap();
            ready.wait();
            committed.wait();
            auth.touch(&snapshot.id, snapshot.token_hash, 600).unwrap()
        });
        ready.wait();
        let revoked = owner.revoke(&device.id, 500);
        committed.wait();
        assert!(revoked.unwrap());
        assert!(!reader.join().unwrap());
    });
    assert_eq!(auth.get(&device.id).unwrap().unwrap().last_seen_at, 100);
    let mut same_id = device.clone();
    same_id.token_hash = TokenHash::of("different fixture");
    assert!(auth.insert(same_id).is_err());
    let mut same_hash = fake_device(2);
    same_hash.token_hash = device.token_hash;
    assert!(auth.insert(same_hash).is_err());
    assert_eq!(auth.get(&device.id).unwrap().unwrap().revoked_at, Some(500));
}

#[test]
fn a_durable_gate_refuses_a_device_beyond_thirty_days_idle() {
    let store = Arc::new(Store::spawn(Db::open_in_memory().unwrap()).unwrap());
    let device = fake_device(3);
    store.insert(device.clone()).unwrap();
    let now = ManualClock::new(100 + 30 * DAY + 1);
    let gate = RemoteGate::new(
        GateConfig::default(),
        store.clone(),
        Arc::new(MemoryAuditLog::default()),
        Arc::new(now),
        Arc::new(NoConnections),
        Arc::new(UnknownOutboxRisks),
    );
    let fixture = format!("{:064x}", 3usize);
    assert_eq!(gate.authenticate("fixture", &fixture), Err(AuthError::Idle));
    assert_eq!(store.get(&device.id).unwrap().unwrap().last_seen_at, 100);
}

#[test]
fn device_pages_can_reach_the_final_row_after_activity_and_revocations() {
    let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
    for n in (1..=PAGE_SIZE + 1).rev() {
        store.insert(fake_device(n)).unwrap();
    }
    let first = store.call_blocking(|db| db.device_page(None)).unwrap();
    assert_eq!(first.devices.len(), PAGE_SIZE);
    let cursor = DeviceId::parse(&first.next_cursor.unwrap()).unwrap();
    assert!(store.revoke(&cursor, 200).unwrap());
    let last_device = fake_device(PAGE_SIZE + 1);
    assert!(
        store
            .touch(&last_device.id, last_device.token_hash, 300)
            .unwrap()
    );
    let last = store
        .call_blocking(move |db| db.device_page(Some(&cursor)))
        .unwrap();
    assert_eq!(last.devices.len(), 1);
    assert_eq!(last.devices[0].id, last_device.id.as_str());
    assert_eq!(last.devices[0].scopes, ["read", "send"]);
    assert!(last.next_cursor.is_none());
    let revoked = store.revoke_all(400).unwrap();
    assert_eq!(revoked.len(), PAGE_SIZE);
    assert!(store.revoke_all(401).unwrap().is_empty());
}

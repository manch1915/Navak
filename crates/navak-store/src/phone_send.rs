//! Admit a phone message and remember the exact operation in the same SQLite transaction.

use navak_core::model::{DeliveryMode, QueueItemId};
use navak_remote::{Clock, DeviceId, Millis, Scope, SystemClock, TokenHash};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{Db, Error, PhoneHistorySource, Pushed, Result, devices, queue};

/// Identity and scope of one send prepared by the authenticated phone listener.
pub struct PhoneSend {
    /// Server-assigned device identity and the credential presented on this connection.
    pub device: DeviceId,
    /// Digest of that credential, never stored with a message.
    pub token_hash: TokenHash,
    /// Maximum idle time configured on the device's remote gate.
    pub idle_limit: Millis,
    /// Stable, client-assigned id for this submission.
    pub operation: Uuid,
    /// The visible session selected by its public Navak id.
    pub session: PhoneHistorySource,
    /// Pin the visible project through commit. The listener supplies the filesystem policy.
    pub hold_project: fn(&str) -> Option<Box<dyn Send>>,
}

impl Db {
    /// Commit a plain after-turn message or return the previously committed receipt.
    ///
    /// # Errors
    /// Refuses an inactive grant, a hidden session or different contents under the same operation.
    pub fn push_phone_text(&mut self, send: &PhoneSend, text: &str) -> Result<Pushed> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let device = devices::current_device(&tx, &send.device)?.ok_or(Error::PhoneUnauthorized)?;
        if device.token_hash != send.token_hash || device.is_revoked() {
            return Err(Error::PhoneUnauthorized);
        }
        if !device.scopes.contains(Scope::Read) || !device.scopes.contains(Scope::Send) {
            return Err(Error::PhoneForbidden);
        }
        let id = &send.session.id;
        let current = Self::read_phone_history_source(&tx, id)?;
        // The first successful start may assign a previously absent thread. A known
        // thread must still be the one selected when this new submission was admitted.
        let changed_target = current.created_at != send.session.created_at
            || current.project != send.session.project
            || current.cwd != send.session.cwd
            || current.agent != send.session.agent
            || current.provider != send.session.provider
            || (send.session.agent_session_id.is_some()
                && current.agent_session_id != send.session.agent_session_id);
        let hash: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        let operation = send.operation.as_bytes().as_slice();
        let old = tx
            .query_row(
                "SELECT session_id=?3 AND text_hash=?4,queue_id FROM phone_send_receipts
             WHERE device_id=?1 AND operation=?2",
                params![
                    send.device.as_str(),
                    operation,
                    id.as_str(),
                    hash.as_slice()
                ],
                |r| Ok((r.get::<_, bool>(0)?, QueueItemId(r.get(1)?))),
            )
            .optional()?;
        let pushed = match old {
            Some((false, _)) => Err(Error::ClientMessageIdReused(send.operation.to_string())),
            Some((true, key)) => Ok(Pushed {
                item: queue::item(&tx, key)?,
                already_accepted: true,
            }),
            None if changed_target => Err(Error::PhoneTargetChanged),
            None if !current.supports_phone_chat() => Err(Error::PhoneChatUnsupported),
            None => {
                let item = queue::insert_queued(
                    &tx,
                    id.as_str(),
                    text,
                    None,
                    DeliveryMode::AfterTurn,
                    None,
                )?;
                tx.execute(
                    "INSERT INTO phone_send_receipts(device_id,operation,session_id,text_hash,queue_id)
                     VALUES(?1,?2,?3,?4,?5)",
                    params![send.device.as_str(), operation, id.as_str(), hash.as_slice(),item.id.0],
                )?;
                Ok(Pushed {
                    item,
                    already_accepted: false,
                })
            }
        };
        // The writer blocks concurrent changes to the grant and session, but time advances.
        let held_project = (send.hold_project)(&current.project)
            .ok_or_else(|| Error::SessionNotFound(id.clone()))?;
        if device.is_idle(SystemClock.now(), send.idle_limit) {
            return Err(Error::PhoneUnauthorized);
        }
        let pushed = pushed?;
        tx.commit()?;
        drop(held_project);
        Ok(pushed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::tests::new_session;

    fn prepare(db: &mut Db) -> PhoneSend {
        let session = db.create_session(&new_session("C:/fixture")).unwrap();
        let device = DeviceId::parse(&"1".repeat(32)).unwrap();
        let public_key = navak_remote::DeviceKey::from_bytes(&[3; 32]).unwrap();
        let token_hash = TokenHash::of("fixture");
        db.conn.execute(
            "INSERT INTO remote_devices(id,name,public_key,token_sha256,scopes,created_at,last_seen_at)
             VALUES(?1,'Phone',?2,?3,3,0,?4)",
            params![device.as_str(),public_key.as_bytes(),token_hash.as_bytes().as_slice(),SystemClock.now()],
        ).unwrap();
        PhoneSend {
            device,
            token_hash,
            operation: Uuid::new_v4(),
            idle_limit: navak_remote::GateConfig::default().idle_limit,
            session: db.phone_history_source(&session.id).unwrap(),
            hold_project: |_| Some(Box::new(())),
        }
    }

    #[test]
    fn phone_receipt_survives_restart_edits_and_the_desktop_retry_window() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("queue.db");
        let mut db = Db::open(&path).unwrap();
        let mut send = prepare(&mut db);
        let first = db.push_phone_text(&send, "original").unwrap();
        assert!(!first.already_accepted);
        db.edit_queue_item(first.item.id, "edited").unwrap();
        for _ in 0..257 {
            db.push_queue_item(&send.session.id, "other").unwrap();
        }
        drop(db);
        let mut db = Db::open(&path).unwrap();
        let repeat = db.push_phone_text(&send, "original").unwrap();
        assert!(repeat.already_accepted);
        assert_eq!(repeat.item.id, first.item.id);
        assert!(matches!(
            db.push_phone_text(&send, "edited"),
            Err(Error::ClientMessageIdReused(_))
        ));
        let other = db.create_session(&new_session("C:/other")).unwrap();
        let original = send.session.id.clone();
        send.session = db.phone_history_source(&other.id).unwrap();
        assert!(matches!(
            db.push_phone_text(&send, "original"),
            Err(Error::ClientMessageIdReused(_))
        ));
        assert!(db.open_queue(&other.id).unwrap().is_empty());
        db.delete_session(&original).unwrap();
        assert_eq!(
            db.conn
                .query_row("SELECT count(*) FROM phone_send_receipts", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn phone_new_sends_bind_the_provider_agent_and_known_thread_but_repeats_do_not_redispatch() {
        let mut db = Db::open_in_memory().unwrap();
        let mut send = prepare(&mut db);
        let id = send.session.id.clone();
        db.set_agent_session_id(&id, "first").unwrap();
        let first = db.push_phone_text(&send, "initial").unwrap();
        assert!(!first.already_accepted);
        let original = send.operation;
        send.operation = Uuid::new_v4();
        send.session = db.phone_history_source(&id).unwrap();
        db.set_agent_session_id(&id, "second").unwrap();
        assert!(matches!(
            db.push_phone_text(&send, "other"),
            Err(Error::PhoneTargetChanged)
        ));
        send.session = db.phone_history_source(&id).unwrap();
        db.conn
            .execute(
                "UPDATE sessions SET agent='codex' WHERE id=?1",
                [id.as_str()],
            )
            .unwrap();
        assert!(matches!(
            db.push_phone_text(&send, "other"),
            Err(Error::PhoneTargetChanged)
        ));
        db.conn
            .execute(
                "UPDATE sessions SET provider='p-first' WHERE id=?1",
                [id.as_str()],
            )
            .unwrap();
        send.session = db.phone_history_source(&id).unwrap();
        db.conn
            .execute(
                "UPDATE sessions SET provider='p-second' WHERE id=?1",
                [id.as_str()],
            )
            .unwrap();
        assert!(matches!(
            db.push_phone_text(&send, "other"),
            Err(Error::PhoneTargetChanged)
        ));
        send.operation = original;
        let repeat = db.push_phone_text(&send, "initial").unwrap();
        assert!(repeat.already_accepted);
        assert_eq!(repeat.item.id, first.item.id);
        assert_eq!(db.open_queue(&id).unwrap().len(), 1);
    }

    #[test]
    fn a_desktop_only_profile_preserves_old_phone_receipts_and_refuses_new_messages() {
        let mut db = Db::open_in_memory().unwrap();
        let mut send = prepare(&mut db);
        let first = db.push_phone_text(&send, "old message").unwrap();
        let id = send.session.id.clone();
        db.conn
            .execute(
                "UPDATE sessions SET provider='p-claude' WHERE id=?1",
                [id.as_str()],
            )
            .unwrap();
        send.session = db.phone_history_source(&id).unwrap();
        assert!(!send.session.supports_phone_chat());
        let repeat = db.push_phone_text(&send, "old message").unwrap();
        assert!(repeat.already_accepted);
        assert_eq!(repeat.item.id, first.item.id);
        send.operation = Uuid::new_v4();
        assert!(matches!(
            db.push_phone_text(&send, "new message"),
            Err(Error::PhoneChatUnsupported)
        ));
        assert_eq!(db.open_queue(&id).unwrap().len(), 1);
    }

    #[test]
    fn the_project_guard_lives_until_the_receipt_is_committed() {
        struct Guard(rusqlite::Connection);
        impl Drop for Guard {
            fn drop(&mut self) {
                let committed: i64 = self
                    .0
                    .query_row("SELECT count(*) FROM phone_send_receipts", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(committed, 1);
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let mut db = Db::open(temp.path().join("queue.db")).unwrap();
        let mut send = prepare(&mut db);
        let session = db
            .create_session(&new_session(temp.path().to_str().unwrap()))
            .unwrap();
        send.session = db.phone_history_source(&session.id).unwrap();
        send.hold_project = |path| {
            let observer =
                rusqlite::Connection::open(std::path::Path::new(path).join("queue.db")).unwrap();
            Some(Box::new(Guard(observer)))
        };
        assert!(
            !db.push_phone_text(&send, "visible")
                .unwrap()
                .already_accepted
        );
    }

    #[test]
    fn phone_commit_rechecks_visibility_and_device_even_for_repeats() {
        let mut db = Db::open_in_memory().unwrap();
        let mut send = prepare(&mut db);
        let accepted = send.operation;
        db.push_phone_text(&send, "original").unwrap();
        send.operation = Uuid::new_v4();
        send.hold_project = |_| None;
        assert!(matches!(
            db.push_phone_text(&send, "hidden"),
            Err(Error::SessionNotFound(_))
        ));
        send.hold_project = |_| Some(Box::new(()));
        db.conn
            .execute("UPDATE remote_devices SET scopes=1", [])
            .unwrap();
        for operation in [send.operation, accepted] {
            send.operation = operation;
            assert!(matches!(
                db.push_phone_text(&send, "original"),
                Err(Error::PhoneForbidden)
            ));
        }
        db.conn
            .execute("UPDATE remote_devices SET scopes=3, revoked_at=1", [])
            .unwrap();
        assert!(matches!(
            db.push_phone_text(&send, "original"),
            Err(Error::PhoneUnauthorized)
        ));
        assert_eq!(db.open_queue(&send.session.id).unwrap().len(), 1);
        assert_eq!(
            db.conn
                .query_row("SELECT count(*) FROM phone_send_receipts", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

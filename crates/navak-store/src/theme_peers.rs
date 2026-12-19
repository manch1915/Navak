//! Public peer metadata and sequence numbers. Private signing keys belong in Credential Manager.

use crate::{Db, Error, Result};
use navak_remote::theme_peer::{COLORS_VERSION, Card, link_id};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension as _, Row, Transaction, TransactionBehavior, params,
};
use std::borrow::Cow;

/// Public parts of one live grant.
#[derive(Clone, Debug)]
pub struct Link {
    /// Comparison fingerprint.
    pub id: String,
    /// The local card that was approved.
    pub local: Card,
    /// The pinned remote card.
    pub peer: Card,
}

// Old engines select only the plain installation UUID and cannot decode v2 cards.
// Keep newly approved colour links in a distinct owner namespace in the same table.
// The private key and cleanup journal retain the real installation identity.
fn owner_key(card: &Card) -> Cow<'_, str> {
    if card.v == COLORS_VERSION {
        format!("colors-v2/{}", card.installation).into()
    } else {
        Cow::Borrowed(&card.installation)
    }
}

fn invalid() -> rusqlite::Error {
    rusqlite::Error::InvalidQuery
}
fn row(row: &Row<'_>) -> rusqlite::Result<Link> {
    let id: String = row.get(0)?;
    let local: Card = serde_json::from_str(&row.get::<_, String>(1)?).map_err(|_| invalid())?;
    let peer: Card = serde_json::from_str(&row.get::<_, String>(2)?).map_err(|_| invalid())?;
    if link_id(&local, &peer).as_deref() != Some(&id)
        || row.get::<_, String>(3)? != owner_key(&local)
        || row.get::<_, String>(4)? != peer.installation
    {
        return Err(invalid());
    }
    Ok(Link { id, local, peer })
}
impl Db {
    /// All durable grant decisions and counters use this connection. A result is returned
    /// only after the transaction's explicit commit, including for UPDATE ... RETURNING.
    fn peer_transaction(&mut self) -> Result<Transaction<'_>> {
        if self.peer_writer.is_none() {
            let path = self
                .conn
                .path()
                .filter(|name| !name.is_empty())
                .ok_or(Error::ThemePeerDurability)?;
            let writer = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            writer.busy_timeout(crate::db::BUSY_TIMEOUT)?;
            writer.pragma_update(None, "foreign_keys", true)?;
            writer.pragma_update(None, "synchronous", "FULL")?;
            self.peer_writer = Some(writer);
        }
        let writer = self
            .peer_writer
            .as_mut()
            .ok_or(Error::ThemePeerDurability)?;
        let tx = writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let journal: String = tx.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        let sync: i64 = tx.pragma_query_value(None, "synchronous", |r| r.get(0))?;
        if !journal.eq_ignore_ascii_case("wal") || !(2..=3).contains(&sync) {
            return Err(Error::ThemePeerDurability);
        }
        Ok(tx)
    }

    /// Reserve the exact private credential name durably before any secret is written.
    pub fn prepare_theme_key(&mut self, id: &str) -> Result<bool> {
        let local = self.installation_id().0.clone();
        let tx = self.peer_transaction()?;
        let prepared = tx.execute(
            "INSERT INTO theme_peer_key_cleanup(local_id,link)
            SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM theme_peers WHERE link=?2)
            ON CONFLICT DO NOTHING",
            params![local, id],
        )?;
        tx.commit()?;
        Ok(prepared == 1)
    }
    /// Interrupted preparations and revocations belonging to this installation.
    pub fn pending_theme_keys(&self) -> Result<Vec<String>> {
        let mut query = self
            .conn
            .prepare("SELECT link FROM theme_peer_key_cleanup WHERE local_id=?1")?;
        Ok(query
            .query_map([&self.installation_id().0], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Remove one recorded orphan. Holding the writer transaction prevents a competing
    /// activation from starting between the final check and credential deletion.
    pub fn clean_theme_key(
        &mut self,
        id: &str,
        erase: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        if id.len() != 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return Ok(false);
        }
        let local = self.installation_id().0.clone();
        let tx = self.peer_transaction()?;
        let claimed = tx.execute(
            "DELETE FROM theme_peer_key_cleanup WHERE local_id=?1 AND link=?2
            AND NOT EXISTS(SELECT 1 FROM theme_peers WHERE link=?2 AND revoked=0)",
            params![local, id],
        )?;
        if claimed == 0 {
            return Ok(false);
        }
        erase()?;
        tx.commit()?;
        Ok(true)
    }
    /// Active links belonging to this installation, ordered by peer identity.
    pub fn theme_peers(&self) -> Result<Vec<Link>> {
        let mut query = self.conn.prepare(
            "SELECT link,local_card,peer_card,local_id,peer_id FROM theme_peers
             WHERE local_id IN (?1,'colors-v2/' || ?1) AND revoked=0 ORDER BY peer_id, link",
        )?;
        Ok(query
            .query_map([&self.installation_id().0], row)?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Resolve only an active grant for the local installation.
    pub fn theme_peer(&self, id: &str) -> Result<Option<Link>> {
        let result = self
            .conn
            .query_row(
                "SELECT link,local_card,peer_card,local_id,peer_id FROM theme_peers
             WHERE link=?1 AND local_id IN (?2,'colors-v2/' || ?2) AND revoked=0",
                params![id, self.installation_id().0],
                row,
            )
            .optional()?;
        Ok(result)
    }
    /// Prepare a fresh link; the registered desktop authorizes the final commit.
    pub fn approve_theme_peer(
        &mut self,
        link: &Link,
        commit: impl FnOnce(Transaction<'_>) -> Result<bool>,
    ) -> Result<bool> {
        if self.installation_id().0 != link.local.installation
            || link_id(&link.local, &link.peer).as_deref() != Some(&link.id)
        {
            return Ok(false);
        }
        let local = serde_json::to_string(&link.local).map_err(|_| invalid())?;
        let remote = serde_json::to_string(&link.peer).map_err(|_| invalid())?;
        let tx = self.peer_transaction()?;
        if tx.execute(
            "DELETE FROM theme_peer_key_cleanup WHERE local_id=?1 AND link=?2",
            params![link.local.installation, link.id],
        )? != 1
        {
            return Ok(false);
        }
        if link.local.v == COLORS_VERSION {
            // An older writer only knows the plain UUID. Its ON CONFLICT clause still
            // enforces this index, including after a downgrade or restart. Create it
            // before committing the first wider grant, under the same writer lock.
            tx.execute_batch(
                "CREATE UNIQUE INDEX IF NOT EXISTS active_theme_peer_physical_owner
                 ON theme_peers(
                   CASE WHEN substr(local_id,1,10)='colors-v2/'
                        THEN substr(local_id,11) ELSE local_id END,
                   peer_id
                 ) WHERE revoked=0",
            )?;
        }
        let inserted = tx.execute(
            "INSERT INTO theme_peers(link,local_id,peer_id,local_card,peer_card)
             SELECT ?1,?2,?3,?4,?5 WHERE NOT EXISTS(
                SELECT 1 FROM theme_peers WHERE local_id IN (?6,'colors-v2/' || ?6)
                 AND peer_id=?3 AND revoked=0
             ) ON CONFLICT DO NOTHING",
            params![
                link.id,
                owner_key(&link.local).as_ref(),
                link.peer.installation,
                local,
                remote,
                link.local.installation
            ],
        )?;
        if inserted != 1 {
            return Ok(false);
        }
        commit(tx)
    }
    /// Tombstone a link on explicit local approval.
    pub fn revoke_theme_peer(
        &mut self,
        id: &str,
        commit: impl FnOnce(Transaction<'_>) -> Result<bool>,
    ) -> Result<bool> {
        let local = self.installation_id().0.clone();
        let tx = self.peer_transaction()?;
        if tx.execute(
            "UPDATE theme_peers SET revoked=1 WHERE link=?1 AND local_id IN (?2,'colors-v2/' || ?2) AND revoked=0",
            params![id, local],
        )? != 1
        {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO theme_peer_key_cleanup(local_id,link) VALUES(?1,?2)",
            params![local, id],
        )?;
        commit(tx)
    }
    /// Reserve a positive outbound sequence before starting a request. Exhausted grants must be replaced.
    pub fn issue_theme_read(&mut self, id: &str) -> Result<Option<i64>> {
        let local = self.installation_id().0.clone();
        let tx = self.peer_transaction()?;
        let sequence = tx
            .query_row(
                "UPDATE theme_peers SET issued=issued+1
             WHERE link=?1 AND local_id IN (?2,'colors-v2/' || ?2) AND revoked=0 AND issued<?3 RETURNING issued",
                params![id, local, i64::MAX],
                |row| row.get(0),
            )
            .optional()?;
        tx.commit()?;
        Ok(sequence)
    }
    /// Resolve the live link only for the latest issued request in this direction.
    pub fn theme_reply_link(&self, id: &str, sequence: i64) -> Result<Option<Link>> {
        let result = self
            .conn
            .query_row(
                "SELECT link,local_card,peer_card,local_id,peer_id FROM theme_peers
             WHERE link=?1 AND local_id IN (?2,'colors-v2/' || ?2) AND revoked=0 AND issued=?3",
                params![id, self.installation_id().0, sequence],
                row,
            )
            .optional()?;
        Ok(result)
    }
    /// Consume an authenticated inbound sequence exactly once.
    pub fn accept_theme_read(&mut self, id: &str, seq: i64) -> Result<bool> {
        let local = self.installation_id().0.clone();
        let tx = self.peer_transaction()?;
        let accepted = tx.execute(
            "UPDATE theme_peers SET seen=?3
             WHERE link=?1 AND local_id IN (?2,'colors-v2/' || ?2) AND revoked=0 AND seen<?3",
            params![id, local, seq],
        )?;
        tx.commit()?;
        Ok(accepted == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counter_exhaustion_stays_exhausted_and_unapproved_transactions_leave_no_link() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Db::open(dir.path().join("navak.db")).unwrap();
        let local = Card {
            v: 1,
            origin: "https://a.test".into(),
            installation: db.installation_id().0.clone(),
            key: "01".repeat(32),
            expires_at: 5,
        };
        let peer = Card {
            origin: "https://b.test".into(),
            installation: "11223344-5566-4788-99aa-bbccddeeff00".into(),
            key: "02".repeat(32),
            ..local
        };
        let id = link_id(&local, &peer).unwrap();
        let link = Link {
            id: id.clone(),
            local,
            peer,
        };
        assert!(db.prepare_theme_key(&id).unwrap());
        assert!(!db.approve_theme_peer(&link, |_| Ok(false)).unwrap());
        assert!(db.theme_peers().unwrap().is_empty());
        assert!(
            db.approve_theme_peer(&link, |tx| {
                tx.commit()?;
                Ok(true)
            })
            .unwrap()
        );
        db.conn
            .execute("UPDATE theme_peers SET issued=?1", [i64::MAX - 1])
            .unwrap();
        assert_eq!(db.issue_theme_read(&id).unwrap(), Some(i64::MAX));
        assert_eq!(db.issue_theme_read(&id).unwrap(), None);
        assert!(
            db.revoke_theme_peer(&id, |tx| {
                tx.commit()?;
                Ok(true)
            })
            .unwrap()
        );
        assert!(
            !db.approve_theme_peer(&link, |tx| {
                tx.commit()?;
                Ok(true)
            })
            .unwrap()
        );
        assert!(!db.accept_theme_read(&id, 42).unwrap());
        assert!(db.theme_peers().unwrap().is_empty());
    }

    #[test]
    fn colour_grants_survive_reopen_and_remain_outside_the_legacy_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("navak.db");
        let mut db = Db::open(&file).unwrap();
        let machine = db.installation_id().0.clone();
        let card = |v, who: &str, origin: &str, key: &str| Card {
            v,
            installation: who.into(),
            origin: origin.into(),
            key: key.repeat(32),
            expires_at: 400,
        };
        let link = |v, remote_id: &str, origin: &str| {
            let local = card(v, &machine, "https://local.test", "01");
            let peer = card(v, remote_id, origin, "02");
            Link {
                id: link_id(&local, &peer).unwrap(),
                local,
                peer,
            }
        };
        let old = link(
            1,
            "11223344-5566-4788-99aa-bbccddeeff00",
            "https://one.test",
        );
        let new = link(
            COLORS_VERSION,
            "ff223344-5566-4788-99aa-bbccddeeff00",
            "https://two.test",
        );
        let commit = |tx: Transaction<'_>| {
            tx.commit()?;
            Ok(true)
        };
        for grant in [&old, &new] {
            assert!(db.prepare_theme_key(&grant.id).unwrap());
            assert!(db.approve_theme_peer(grant, commit).unwrap());
        }
        let duplicate = link(1, &new.peer.installation, &new.peer.origin);
        assert!(db.prepare_theme_key(&duplicate.id).unwrap());
        assert!(!db.approve_theme_peer(&duplicate, commit).unwrap());
        drop(db);
        let mut db = Db::open(&file).unwrap();
        assert_eq!(db.theme_peers().unwrap().len(), 2);
        let exposed: Vec<String> = db
            .conn
            .prepare("SELECT link FROM theme_peers WHERE local_id=?1 AND revoked=0")
            .unwrap()
            .query_map([&machine], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(exposed.as_slice(), std::slice::from_ref(&old.id));
        // The previous executable has neither the new WHERE guard nor knowledge of v2.
        // Its real INSERT must hit the unique constraint even after reopening this DB.
        let legacy_insert = "INSERT INTO theme_peers(link,local_id,peer_id,local_card,peer_card)
               VALUES(?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING";
        let legacy_write = |db: &Db| {
            db.conn
                .execute(
                    legacy_insert,
                    params![
                        duplicate.id,
                        machine,
                        duplicate.peer.installation,
                        serde_json::to_string(&duplicate.local).unwrap(),
                        serde_json::to_string(&duplicate.peer).unwrap()
                    ],
                )
                .unwrap()
        };
        assert_eq!(legacy_write(&db), 0);
        assert_eq!(
            db.conn
                .execute(
                    "UPDATE theme_peers SET revoked=1 WHERE link=?1 AND local_id=?2 AND revoked=0",
                    params![duplicate.id, machine]
                )
                .unwrap(),
            0
        );
        let id = &new.id;
        assert_eq!(db.issue_theme_read(id).unwrap(), Some(1));
        assert!(db.accept_theme_read(id, 1).unwrap());
        assert!(db.theme_reply_link(id, 1).unwrap().is_some());
        assert!(db.revoke_theme_peer(id, commit).unwrap());
        assert!(db.theme_reply_link(id, 1).unwrap().is_none());
        assert!(db.theme_peer(&old.id).unwrap().is_some());
        assert!(db.pending_theme_keys().unwrap().contains(id));
        assert_eq!(legacy_write(&db), 1);
        assert!(db.theme_peer(&duplicate.id).unwrap().is_some());
    }

    #[test]
    fn durable_writes_preserve_the_ordinary_mode_and_fail_closed_on_bad_storage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        // Open an existing database; the regular writer keeps the ordinary NORMAL policy.
        drop(Db::open(&path).unwrap());
        let mut db = Db::open(&path).unwrap();
        let id = "ab".repeat(32);
        assert!(db.prepare_theme_key(&id).unwrap());
        let ordinary: i64 = db
            .conn
            .pragma_query_value(None, "synchronous", |r| r.get(0))
            .unwrap();
        assert_eq!(ordinary, 1);
        let writer = db.peer_writer.as_ref().unwrap();
        assert_eq!(
            writer
                .pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        assert_eq!(
            writer
                .pragma_query_value(None, "synchronous", |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        writer.pragma_update(None, "synchronous", "NORMAL").unwrap();
        assert!(matches!(
            db.issue_theme_read(&id),
            Err(Error::ThemePeerDurability)
        ));
        let writer = db.peer_writer.as_ref().unwrap();
        writer.pragma_update(None, "synchronous", "FULL").unwrap();
        writer.pragma_update(None, "query_only", true).unwrap();
        assert!(db.accept_theme_read(&id, 5).is_err());
        assert!(
            db.clean_theme_key(&id, || panic!("an unavailable bank must not erase a key"))
                .is_err()
        );
        assert_eq!(
            db.pending_theme_keys().unwrap().as_slice(),
            std::slice::from_ref(&id)
        );
        db.peer_writer
            .as_ref()
            .unwrap()
            .pragma_update(None, "query_only", false)
            .unwrap();
        assert!(
            db.clean_theme_key(&id, || Err(Error::ThemePeerCredential))
                .is_err()
        );
        assert_eq!(
            db.pending_theme_keys().unwrap().as_slice(),
            std::slice::from_ref(&id)
        );
        assert!(db.clean_theme_key(&id, || Ok(())).unwrap());
        drop(db);
        assert!(
            Db::open(&path)
                .unwrap()
                .pending_theme_keys()
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            Db::open_in_memory().unwrap().prepare_theme_key(&id),
            Err(Error::ThemePeerDurability)
        ));
    }
}

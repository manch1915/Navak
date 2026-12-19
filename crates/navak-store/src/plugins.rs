//! Metadata reads never select module bytes. Each installation or permission change
//! commits only if the record still matches the revision the caller examined.
use crate::{Db, Result};
use rusqlite::{OptionalExtension as _, Row, params};

/// Persistent metadata for the engine's plugin registry.
pub struct StoredPlugin {
    /// Fresh token for conditional writes, including permission-only changes.
    pub revision: String,
    /// SHA-256 of the signed archive.
    pub digest: String,
    /// Serialized plugin record, including its granted permissions.
    pub record: String,
}

fn row(r: &Row<'_>) -> rusqlite::Result<StoredPlugin> {
    Ok(StoredPlugin {
        revision: r.get(0)?,
        digest: r.get(1)?,
        record: r.get(2)?,
    })
}

pub(crate) fn is_current(
    conn: &rusqlite::Connection,
    id: &str,
    expected: &StoredPlugin,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM installed_plugins
         WHERE id=?1 AND revision=?2 AND digest=?3 AND record=?4)",
        params![id, expected.revision, expected.digest, expected.record],
        |r| r.get(0),
    )
}

impl Db {
    /// Hold the reviewed installation and conversation against concurrent SQLite changes
    /// while publishing one already prepared permission. The callback must stay bounded.
    pub fn publish_plugin_feed<T>(
        &mut self,
        id: &str,
        expected: &StoredPlugin,
        source: &crate::PhoneHistorySource,
        publish: impl FnOnce() -> T,
    ) -> Result<Option<T>> {
        self.publish_plugin_output(id, expected, Some(source), publish)
    }

    /// Release a prepared output only while the reviewed installation and any selected
    /// conversation are current. The callback must not perform a network request.
    pub fn publish_plugin_output<T>(
        &mut self,
        id: &str,
        expected: &StoredPlugin,
        source: Option<&crate::PhoneHistorySource>,
        publish: impl FnOnce() -> T,
    ) -> Result<Option<T>> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !is_current(&tx, id, expected)? {
            return Ok(None);
        }
        if let Some(source) = source {
            match Self::read_phone_history_source(&tx, &source.id) {
                Ok(current) if current == *source => {}
                Ok(_) | Err(crate::Error::SessionNotFound(_)) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        let result = publish();
        // This transaction only reserves the writer; there are no data changes to commit.
        drop(tx);
        Ok(Some(result))
    }

    /// Read one installed package's metadata.
    pub fn plugin_record(&self, id: &str) -> Result<Option<StoredPlugin>> {
        Ok(self
            .conn
            .query_row(
                "SELECT revision,digest,record FROM installed_plugins WHERE id=?",
                [id],
                row,
            )
            .optional()?)
    }

    /// Read at most 33 metadata records after an id, in primary-key order. The
    /// extra record tells a 32-item client page whether another page exists.
    pub fn plugin_page(&self, after: &str) -> Result<Vec<StoredPlugin>> {
        let mut stmt = self.conn.prepare(
            "SELECT revision,digest,record FROM installed_plugins
            WHERE id>? ORDER BY id LIMIT 33",
        )?;
        Ok(stmt
            .query_map([after], row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Read one archive only while its revision still matches its metadata.
    pub fn plugin_archive(&self, id: &str, revision: &str) -> Result<Option<Vec<u8>>> {
        self.plugin_archive_bounded(id, revision, i64::MAX as u64)
    }

    /// Refuse an oversized stored archive before loading the BLOB into memory.
    pub fn plugin_archive_bounded(
        &self,
        id: &str,
        revision: &str,
        max_bytes: u64,
    ) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row(
                "SELECT archive FROM installed_plugins WHERE id=? AND revision=? AND length(archive) <= ?",
                params![id, revision, i64::try_from(max_bytes).unwrap_or(i64::MAX)],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Compare the selected local file with the stored bytes without copying the BLOB
    /// back out of SQLite. A changed revision never matches.
    pub fn plugin_matches(&self, id: &str, revision: &str, archive: &[u8]) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM installed_plugins
            WHERE id=?1 AND revision=?2 AND archive=?3)",
            params![id, revision, archive],
            |r| r.get(0),
        )?)
    }

    /// Publish the archive and metadata together. Returns the new revision, or None if the selected
    /// version changed before this write.
    pub fn install_plugin(
        &mut self,
        id: &str,
        previous: Option<&str>,
        digest: &str,
        record: &str,
        archive: &[u8],
    ) -> Result<Option<String>> {
        let result = if let Some(revision) = previous {
            self.conn.query_row(
                "UPDATE installed_plugins
                SET revision=lower(hex(randomblob(16))), digest=?1,record=?2,archive=?3,guest_failures=0
                WHERE id=?4 AND revision=?5 RETURNING revision",
                params![digest, record, archive, id, revision],
                |row| row.get(0),
            )
        } else {
            self.conn.query_row(
                "INSERT INTO installed_plugins(id,revision,digest,record,archive)
                VALUES (?1,lower(hex(randomblob(16))),?2,?3,?4) ON CONFLICT(id) DO NOTHING RETURNING revision",
                params![id, digest, record, archive], |row| row.get(0),
            )
        };
        Ok(result.optional()?)
    }

    /// Charge an execution failure to the exact enabled revision that ran. On the
    /// third failure, invalidate outstanding reviews and turn off the installation
    /// while preserving its signed archive and the owner's grant.
    pub fn record_plugin_failure(&mut self, id: &str, revision: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE installed_plugins SET
                guest_failures=guest_failures+1,
                record=CASE WHEN guest_failures=2 THEN json_set(record,'$.enabled',json('false')) ELSE record END,
                revision=CASE WHEN guest_failures=2 THEN lower(hex(randomblob(16))) ELSE revision END
             WHERE id=? AND revision=? AND json_extract(record,'$.enabled')=1",
            [id, revision],
        )? == 1)
    }

    /// Update the permission state without copying or overwriting the archive.
    pub fn set_plugin_record(
        &mut self,
        id: &str,
        revision: &str,
        record: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "UPDATE installed_plugins SET record=?1,guest_failures=0,revision=lower(hex(randomblob(16)))
            WHERE id=?2 AND revision=?3 RETURNING revision",
                params![record, id, revision],
                |row| row.get(0),
            )
            .optional()?)
    }
}

/// Host-selected scope of one installed revision.
#[derive(Clone)]
pub struct PluginStorageScope {
    /// Installed plugin id.
    pub id: String,
    /// Revision at which the grant was checked.
    pub revision: String,
    /// Verified publisher id.
    pub publisher: String,
    /// Normalized signing public key.
    pub signing_key: String,
}

impl PluginStorageScope {
    fn check(
        &self,
        tx: &rusqlite::Transaction<'_>,
        key: &str,
        expected: Option<&StoredPlugin>,
        trusted: bool,
    ) -> Result<()> {
        if !trusted
            || expected.is_some_and(|row| row.revision != self.revision)
            || !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM installed_plugins WHERE id=?1 AND revision=?2 AND (?3 IS NULL OR (digest=?3 AND record=?4)))",
                params![self.id, self.revision, expected.map(|r| r.digest.as_str()), expected.map(|r| r.record.as_str())],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(crate::Error::PluginStorageDenied);
        }
        if key.is_empty() || key.len() > 256 {
            return Err(crate::Error::PluginStorageLimit);
        }
        Ok(())
    }
}

impl Db {
    /// Read within the same snapshot as the revision check.
    pub fn plugin_storage_get(
        &mut self,
        scope: &PluginStorageScope,
        key: &str,
        still_trusted: impl Fn() -> bool,
    ) -> Result<Option<String>> {
        self.plugin_storage_get_bound(scope, key, None, still_trusted)
    }

    /// Reads one value, additionally matching the exact installation metadata when supplied.
    pub fn plugin_storage_get_bound(
        &mut self,
        scope: &PluginStorageScope,
        key: &str,
        expected: Option<&StoredPlugin>,
        still_trusted: impl Fn() -> bool,
    ) -> Result<Option<String>> {
        // Keep other connections from changing the revision between reading the
        // value and checking the live publisher key at the handoff boundary.
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        scope.check(&tx, key, expected, still_trusted())?;
        let value = tx.query_row(
            "SELECT CASE WHEN length(CAST(value AS BLOB)) <= 65536 THEN value END FROM plugin_kv WHERE id=? AND publisher=? AND signing_key=? AND key=?",
            params![scope.id, scope.publisher, scope.signing_key, key], |row| row.get::<_, Option<String>>(0)
        ).optional()?;
        let value = value
            .map(|entry| entry.ok_or(crate::Error::PluginStorageLimit))
            .transpose()?;
        if !still_trusted() {
            return Err(crate::Error::PluginStorageDenied);
        }
        tx.commit()?;
        Ok(value)
    }

    /// Serialize the revision check, remaining quota and upsert against other writers.
    pub fn plugin_storage_set(
        &mut self,
        scope: &PluginStorageScope,
        key: &str,
        value: &str,
        still_trusted: impl Fn() -> bool,
    ) -> Result<()> {
        self.plugin_storage_set_bound(scope, key, value, None, still_trusted)
    }

    /// Writes one value, additionally matching the exact installation metadata when supplied.
    pub fn plugin_storage_set_bound(
        &mut self,
        scope: &PluginStorageScope,
        key: &str,
        value: &str,
        expected: Option<&StoredPlugin>,
        still_trusted: impl Fn() -> bool,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        scope.check(&tx, key, expected, still_trusted())?;
        if value.len() > 64 * 1024 {
            return Err(crate::Error::PluginStorageLimit);
        }
        let (entries, bytes): (usize, usize) = tx.query_row(
            "SELECT count(*), coalesce(sum(length(CAST(key AS BLOB))+length(CAST(value AS BLOB))),0)
             FROM plugin_kv WHERE id=? AND publisher=? AND signing_key=? AND key<>?",
            params![scope.id, scope.publisher, scope.signing_key, key], |r| Ok((r.get(0)?,r.get(1)?))
        )?;
        if entries >= 1024 || bytes + key.len() + value.len() > 1024 * 1024 {
            return Err(crate::Error::PluginStorageLimit);
        }
        tx.execute(
            "INSERT INTO plugin_kv(id,publisher,signing_key,key,value) VALUES(?,?,?,?,?)
                    ON CONFLICT(id,publisher,signing_key,key) DO UPDATE SET value=excluded.value",
            params![scope.id, scope.publisher, scope.signing_key, key, value],
        )?;
        if !still_trusted() {
            return Err(crate::Error::PluginStorageDenied);
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_message_requires_the_same_installation_session_and_commit() {
        use crate::sessions::tests::new_session;
        use crate::{Error, PickedQueueWrite};
        use navak_core::model::DeliveryMode;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("send.db");
        let mut db = Db::open(&path).unwrap();
        let revoker = Db::open(&path).unwrap();
        revoker
            .conn
            .busy_timeout(std::time::Duration::ZERO)
            .unwrap();
        let revoke = || {
            revoker.conn.execute(
                "UPDATE installed_plugins SET record='revoked' WHERE id='writer'",
                [],
            )
        };
        let first = db.create_session(&new_session("C:/writer")).unwrap().id;
        let other = db.create_session(&new_session("C:/elsewhere")).unwrap().id;
        let selected = db.phone_history_source(&first).unwrap();
        db.install_plugin("writer", None, &"a".repeat(64), "approved", b"fixture")
            .unwrap();
        let grant = db.plugin_record("writer").unwrap().unwrap();
        let enqueue = |db: &mut Db,
                       id: &navak_core::model::SessionId,
                       selected: &crate::PhoneHistorySource,
                       accept: bool| {
            db.push_queue_item_once_with_picks_guarded(
                id,
                "message",
                &[],
                &[],
                DeliveryMode::AfterTurn,
                None,
                |write: PickedQueueWrite<'_>| {
                    let write = write.for_plugin("writer", &grant, selected)?;
                    if !accept {
                        return Err(Error::PluginSendDenied);
                    }
                    assert!(matches!(revoke(), Err(rusqlite::Error::SqliteFailure(ref error, _)) if error.code == rusqlite::ErrorCode::DatabaseBusy));
                    write.commit()
                },
            )
        };
        assert!(matches!(
            enqueue(&mut db, &other, &selected, true),
            Err(Error::PluginSendDenied)
        ));
        assert!(matches!(
            enqueue(&mut db, &first, &selected, false),
            Err(Error::PluginSendDenied)
        ));
        let item = enqueue(&mut db, &first, &selected, true).unwrap().item;
        assert_eq!(item.session_id, first);
        assert_eq!(item.position, 0);
        db.set_agent_session_id(&first, "another-thread").unwrap();
        assert!(matches!(
            enqueue(&mut db, &first, &selected, true),
            Err(Error::PluginSendDenied)
        ));
        let selected = db.phone_history_source(&first).unwrap();
        assert_eq!(revoke().unwrap(), 1);
        assert!(matches!(
            enqueue(&mut db, &first, &selected, true),
            Err(Error::PluginSendDenied)
        ));
        let all: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM queue_items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(all, 1);
    }

    #[test]
    fn feed_publication_holds_the_reviewed_session_and_installation_until_release() {
        use crate::sessions::tests::new_session;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feed.db");
        let mut db = Db::open(&path).unwrap();
        let row = db.create_session(&new_session("C:/feed")).unwrap();
        let source = db.phone_history_source(&row.id).unwrap();
        assert!(
            db.install_plugin("reader", None, &"a".repeat(64), "reviewed", b"fixture")
                .unwrap()
                .is_some()
        );
        let grant = db.plugin_record("reader").unwrap().unwrap();
        let other = Db::open(&path).unwrap();
        other.conn.busy_timeout(std::time::Duration::ZERO).unwrap();
        let delivered = db.publish_plugin_feed("reader",&grant,&source,|| {
            // A second real connection cannot withdraw the grant between selection and release.
            let result = other.conn.execute("UPDATE installed_plugins SET record='changed' WHERE id='reader'",[]);
            assert!(matches!(result,Err(rusqlite::Error::SqliteFailure(ref error,_)) if error.code==rusqlite::ErrorCode::DatabaseBusy));
            1
        }).unwrap();
        assert_eq!(delivered, Some(1));
        assert_eq!(
            db.publish_plugin_output("reader", &grant, None, || 2)
                .unwrap(),
            Some(2)
        );
        db.set_agent_session_id(&row.id, "22222222-2222-4222-8222-222222222222")
            .unwrap();
        assert_eq!(
            db.publish_plugin_feed("reader", &grant, &source, || panic!("old session released"))
                .unwrap(),
            None::<()>
        );
        let current = db.phone_history_source(&row.id).unwrap();
        other
            .conn
            .execute(
                "UPDATE installed_plugins SET record='changed' WHERE id='reader'",
                [],
            )
            .unwrap();
        assert_eq!(
            db.publish_plugin_feed("reader", &grant, &current, || panic!("old grant released"))
                .unwrap(),
            None::<()>
        );
        assert_eq!(
            db.publish_plugin_output("reader", &grant, None, || panic!(
                "replaced installation released output"
            ))
            .unwrap(),
            None::<()>
        );
    }

    #[test]
    fn installed_storage_checks_the_reviewed_metadata_and_value_size() {
        let mut db = Db::open_in_memory().unwrap();
        let digest = "a".repeat(64);
        let revision = db
            .install_plugin("demo", None, &digest, "{}", b"fixture")
            .unwrap()
            .unwrap();
        let record = db.plugin_record("demo").unwrap().unwrap();
        let scope = PluginStorageScope {
            id: "demo".into(),
            revision,
            publisher: "fixture".into(),
            signing_key: "fixture".into(),
        };
        let valid = || true;
        db.plugin_storage_set_bound(&scope, "key", "original", Some(&record), valid)
            .unwrap();
        db.conn
            .execute(
                "UPDATE installed_plugins SET record='changed' WHERE id='demo'",
                [],
            )
            .unwrap();
        assert!(matches!(
            db.plugin_storage_get_bound(&scope, "key", Some(&record), valid),
            Err(crate::Error::PluginStorageDenied)
        ));
        assert!(matches!(
            db.plugin_storage_set_bound(&scope, "key", "other", Some(&record), valid),
            Err(crate::Error::PluginStorageDenied)
        ));
        db.conn
            .execute(
                "UPDATE installed_plugins SET record='{}' WHERE id='demo'",
                [],
            )
            .unwrap();
        assert_eq!(
            db.plugin_storage_get_bound(&scope, "key", Some(&record), valid)
                .unwrap()
                .as_deref(),
            Some("original")
        );
        db.conn
            .execute(
                "UPDATE plugin_kv SET value=?1 WHERE id='demo'",
                ["x".repeat(65537)],
            )
            .unwrap();
        assert!(matches!(
            db.plugin_storage_get_bound(&scope, "key", Some(&record), valid),
            Err(crate::Error::PluginStorageLimit)
        ));
    }

    #[test]
    fn a_delayed_failure_cannot_charge_a_replacement_or_its_owner_grant() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engine.db");
        let mut db = Db::open(&path).unwrap();
        let grant = r#"{"enabled":true,"granted":{"storage":true}}"#;
        let digest = "a".repeat(64);
        let first = db
            .install_plugin("hello", None, &digest, grant, b"first")
            .unwrap()
            .unwrap();
        for _ in 0..2 {
            assert!(db.record_plugin_failure("hello", &first).unwrap());
        }
        let (release, waiting) = std::sync::mpsc::channel();
        let (started, confirmed) = std::sync::mpsc::channel();
        let old = first.clone();
        let pending = std::thread::spawn(move || {
            let mut db = Db::open(path).unwrap();
            started.send(()).unwrap();
            waiting.recv().unwrap();
            db.record_plugin_failure("hello", &old).unwrap()
        });
        confirmed.recv().unwrap();
        let second = db
            .install_plugin("hello", Some(&first), &"b".repeat(64), grant, b"second")
            .unwrap()
            .unwrap();
        release.send(()).unwrap();
        assert!(!pending.join().unwrap());
        for _ in 0..2 {
            assert!(db.record_plugin_failure("hello", &second).unwrap());
            assert_eq!(db.plugin_record("hello").unwrap().unwrap().record, grant);
        }
        assert!(db.record_plugin_failure("hello", &second).unwrap());
        let off = db.plugin_record("hello").unwrap().unwrap();
        assert_ne!(off.revision, second);
        assert_eq!(
            off.record,
            r#"{"enabled":false,"granted":{"storage":true}}"#
        );
        assert_eq!(
            db.plugin_archive("hello", &off.revision).unwrap().unwrap(),
            b"second"
        );
        assert!(!db.record_plugin_failure("hello", &second).unwrap());
        assert!(!db.record_plugin_failure("hello", &off.revision).unwrap());
        let resumed = db
            .set_plugin_record("hello", &off.revision, grant)
            .unwrap()
            .unwrap();
        assert!(db.record_plugin_failure("hello", &resumed).unwrap());
        assert_eq!(db.plugin_record("hello").unwrap().unwrap().record, grant);
    }

    #[test]
    fn stale_approval_and_failed_updates_keep_the_committed_archive() {
        let mut db = Db::open_in_memory().unwrap();
        let first = "a".repeat(64);
        let second = "b".repeat(64);
        assert!(
            db.install_plugin("hello", None, &first, "off", b"first")
                .unwrap()
                .is_some()
        );
        let old = db.plugin_record("hello").unwrap().unwrap();
        assert!(
            db.install_plugin("hello", None, &second, "off", b"second")
                .unwrap()
                .is_none()
        );
        assert!(
            db.install_plugin("hello", Some(&old.revision), &second, "off", b"second")
                .unwrap()
                .is_some()
        );
        assert!(
            db.set_plugin_record("hello", &old.revision, "on")
                .unwrap()
                .is_none()
        );
        assert!(db.plugin_archive("hello", &old.revision).unwrap().is_none());
        let current = db.plugin_record("hello").unwrap().unwrap();
        assert!(
            db.install_plugin(
                "hello",
                Some(&current.revision),
                "bad digest",
                "on",
                b"third"
            )
            .is_err()
        );
        assert_eq!(db.plugin_page("").unwrap().len(), 1);
        assert_eq!(current.digest, second);
        assert_eq!(current.record, "off");
        assert_eq!(
            db.plugin_archive("hello", &current.revision)
                .unwrap()
                .as_deref(),
            Some(b"second".as_slice())
        );
    }
}

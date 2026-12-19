//! Replies to clients (`reply_runs`) and the keys of replies already sent
//! (`reply_sent_keys`).
//!
//! Created when the database opens (`CREATE TABLE IF NOT EXISTS`), outside the numbered
//! schema steps, like the outbox: an older engine simply never reads them. A run is kept as
//! the JSON the engine gives (`navak_pipeline::SavedRun`); this crate does not read it.

use navak_core::model::{SessionId, Timestamp};
use navak_core::outbox::OutboxResult;
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::db::Db;
use crate::error::{Error, Result};

/// Most replies one listing returns.
pub const MAX_REPLIES_LISTED: usize = 200;

const TABLES: &str = r"
CREATE TABLE IF NOT EXISTS reply_runs (
    id         TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    outbox_id  TEXT,
    data       TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS reply_runs_session ON reply_runs(session_id, created_at DESC);
CREATE INDEX IF NOT EXISTS reply_runs_outbox ON reply_runs(outbox_id) WHERE outbox_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS reply_route_pins (
    reply_id TEXT NOT NULL REFERENCES reply_runs(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    pin TEXT NOT NULL,
    PRIMARY KEY (reply_id, revision)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS reply_sent_keys (
    key      TEXT PRIMARY KEY,
    first_at INTEGER NOT NULL
) WITHOUT ROWID;
";

/// Creates the tables when they are missing; see the module's documentation.
pub(crate) fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(TABLES)?;
    Ok(())
}

/// One stored reply.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredReply {
    /// Its id.
    pub id: String,
    /// The session it belongs to.
    pub session_id: SessionId,
    /// The outbox entry its approved text waits in.
    pub outbox_id: Option<String>,
    /// The run as the engine saved it (JSON).
    pub data: String,
    /// When it was started (Unix ms).
    pub created_at: Timestamp,
    /// When it last changed (Unix ms).
    pub updated_at: Timestamp,
}

// The data holds the text of the reply: `Debug` shows its size only.
impl std::fmt::Debug for StoredReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredReply")
            .field("id", &self.id)
            .field("session_id", &self.session_id)
            .field("outbox_id", &self.outbox_id)
            .field("data_bytes", &self.data.len())
            .finish_non_exhaustive()
    }
}

fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredReply> {
    Ok(StoredReply {
        id: row.get(0)?,
        session_id: SessionId(row.get(1)?),
        outbox_id: row.get(2)?,
        data: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

const COLUMNS: &str = "id, session_id, outbox_id, data, created_at, updated_at";

impl Db {
    /// Persists the receipt (or its verification) with the corresponding outbox result.
    /// Both remain available if the process stops before the sender finishes the entry.
    ///
    /// # Errors
    /// SQLite or encoding errors.
    pub fn record_reply_delivery(
        &mut self,
        row: &StoredReply,
        previous: &str,
        result: &OutboxResult,
        owner_route: Option<&crate::TelegramOwnerLink>,
    ) -> Result<bool> {
        let (Some(entry), Some(sent_id)) = (&row.outbox_id, &result.sent_id) else {
            return Ok(false);
        };
        let value = serde_json::to_string(result).map_err(|err| Error::Encode(err.to_string()))?;
        let tx = self.conn.transaction()?;
        let current = tx.execute(
            "UPDATE reply_runs SET data = ?1, updated_at = ?2
             WHERE id = ?3 AND data = ?4 AND outbox_id = ?5",
            params![row.data, row.updated_at, row.id, previous, entry],
        )? == 1;
        // The outbox survives session deletion. Preserve a positive server receipt even
        // when deletion removed its reply while the HTTP request was in flight.
        if !current
            && (result.check != navak_core::outbox::OutboxCheck::ServerId
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM reply_runs WHERE id=?1)",
                    [&row.id],
                    |r| r.get::<_, bool>(0),
                )?)
        {
            return Ok(false);
        }
        if tx.execute("UPDATE outbox SET result = ?1 WHERE id = ?2 AND revision = ?3
             AND state IN ('sending', 'sent') AND (result IS NULL OR json_extract(result, '$.sent_id') = ?4)",
             params![value, entry, result.revision, sent_id])? != 1 {
            return Ok(false);
        }
        if current
            && let Some(route) = owner_route
            && let Ok(message) = sent_id.parse::<i64>()
            && message > 0
        {
            Self::remember_owner_receipt(&tx, route, message, row.session_id.as_str())?;
        }
        tx.commit()?;
        Ok(current)
    }

    /// Interrupted read-backs of acknowledged replies. Only a matching, durable receipt qualifies.
    ///
    /// # Errors
    /// SQLite errors.
    pub fn pending_reply_checks(&self) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT r.id FROM reply_runs r JOIN outbox o ON o.id = r.outbox_id
             WHERE o.state = 'sent' AND json_valid(r.data) AND json_valid(o.result)
             AND json_extract(r.data, '$.stage') = 'sent'
             AND json_extract(r.data, '$.sent_id') = json_extract(o.result, '$.sent_id')",
        )?;
        Ok(statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    /// Whether this exact route was recorded for the revision before the outbox decision.
    ///
    /// # Errors
    /// SQLite errors.
    pub fn reply_route_matches(&self, id: &str, revision: u32, pin: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM reply_route_pins
             WHERE reply_id = ?1 AND revision = ?2 AND pin = ?3)",
            params![id, revision, pin],
            |row| row.get(0),
        )?)
    }

    /// Writes a reply, new or changed.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] for an unknown session; SQLite errors.
    pub fn save_reply(&mut self, reply: &StoredReply) -> Result<()> {
        let known: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?1)",
            [&reply.session_id.0],
            |r| r.get(0),
        )?;
        if !known {
            return Err(Error::SessionNotFound(reply.session_id.clone()));
        }
        self.conn.execute(
            "INSERT INTO reply_runs (id, session_id, outbox_id, data, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET outbox_id = excluded.outbox_id,
                 data = excluded.data, updated_at = excluded.updated_at",
            params![
                reply.id,
                reply.session_id.0,
                reply.outbox_id,
                reply.data,
                reply.created_at,
                reply.updated_at
            ],
        )?;
        Ok(())
    }

    /// Applies an owner step while the run still has the state the owner advanced.
    ///
    /// # Errors
    /// SQLite errors.
    pub fn advance_reply(&mut self, reply: &StoredReply, previous: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE reply_runs SET outbox_id = ?1, data = ?2, updated_at = ?3
             WHERE id = ?4 AND data = ?5",
            params![
                reply.outbox_id,
                reply.data,
                reply.updated_at,
                reply.id,
                previous
            ],
        )? == 1)
    }

    /// One reply.
    ///
    /// # Errors
    /// SQLite errors.
    pub fn reply(&self, id: &str) -> Result<Option<StoredReply>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM reply_runs WHERE id = ?1"),
                [id],
                row,
            )
            .optional()?)
    }

    /// The reply whose approved text waits in the outbox entry `outbox_id`.
    ///
    /// # Errors
    /// SQLite errors.
    pub fn reply_of_outbox(&self, outbox_id: &str) -> Result<Option<StoredReply>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM reply_runs WHERE outbox_id = ?1"),
                [outbox_id],
                row,
            )
            .optional()?)
    }

    /// Replies, newest first, at most [`MAX_REPLIES_LISTED`]; of one session or of all.
    ///
    /// # Errors
    /// SQLite errors.
    pub fn replies(&self, session: Option<&SessionId>) -> Result<Vec<StoredReply>> {
        let limit = i64::try_from(MAX_REPLIES_LISTED).unwrap_or(i64::MAX);
        let rows = match session {
            Some(session) => {
                let mut statement = self.conn.prepare(&format!(
                    "SELECT {COLUMNS} FROM reply_runs WHERE session_id = ?1
                     ORDER BY created_at DESC, id DESC LIMIT ?2"
                ))?;
                statement
                    .query_map(params![session.0, limit], row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
            None => {
                let mut statement = self.conn.prepare(&format!(
                    "SELECT {COLUMNS} FROM reply_runs ORDER BY created_at DESC, id DESC LIMIT ?1"
                ))?;
                statement
                    .query_map([limit], row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
        };
        Ok(rows)
    }

    /// Records `key` as sent at `now` (Unix seconds), or returns when it was first sent if
    /// that is less than `window` seconds ago. One statement, so of two callers only one
    /// gets the key.
    ///
    /// # Errors
    /// SQLite errors.
    pub fn reserve_reply_key(&mut self, key: &str, now: u64, window: u64) -> Result<Option<u64>> {
        let now = i64::try_from(now).unwrap_or(i64::MAX);
        let window = i64::try_from(window).unwrap_or(i64::MAX);
        let changed = self.conn.execute(
            "INSERT INTO reply_sent_keys (key, first_at) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET first_at = excluded.first_at
             WHERE excluded.first_at - first_at >= ?3",
            params![key, now, window],
        )?;
        if changed == 1 {
            return Ok(None);
        }
        let first: i64 = self.conn.query_row(
            "SELECT first_at FROM reply_sent_keys WHERE key = ?1",
            [key],
            |r| r.get(0),
        )?;
        Ok(Some(u64::try_from(first).unwrap_or(0)))
    }

    /// Forgets a key whose send surely did not leave.
    ///
    /// # Errors
    /// SQLite errors.
    pub fn release_reply_key(&mut self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM reply_sent_keys WHERE key = ?1", [key])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_should_be_reserved_once_within_the_window_and_again_after_a_release() {
        let mut db = Db::open_in_memory().unwrap();
        assert_eq!(db.reserve_reply_key("k", 100, 86_400).unwrap(), None);
        assert_eq!(db.reserve_reply_key("k", 200, 86_400).unwrap(), Some(100));
        db.release_reply_key("k").unwrap();
        assert_eq!(db.reserve_reply_key("k", 300, 86_400).unwrap(), None);
        assert_eq!(
            db.reserve_reply_key("k", 300 + 86_400, 86_400).unwrap(),
            None
        );
    }
}

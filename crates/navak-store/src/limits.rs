//! The last known subscription limits of every agent, kept across restarts.
//!
//! One row per agent holds the whole [`LimitsSnapshot`] as JSON: the engine reads them
//! all once at start and replaces a row whenever an update arrives, so nothing ever
//! queries inside a snapshot. The table is created on open, like the outbox's.

use navak_core::limits::LimitsSnapshot;
use rusqlite::params;

use crate::codec::Stored;
use crate::db::Db;
use crate::error::{Error, Result};

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS limits (
    agent      TEXT PRIMARY KEY,
    snapshot   TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// Engines of protocols 1.26 to 1.31 keyed the table by agent and account profile.
/// Only the user's own sign-in (`default`) is kept: the limits of another account say
/// nothing about it, and the next turn reports fresh ones anyway. Older engines never
/// see the result: schema step 9 already made them refuse the database.
const BY_AGENT: &str = "
BEGIN;
CREATE TABLE limits_by_agent (
    agent      TEXT PRIMARY KEY,
    snapshot   TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT OR IGNORE INTO limits_by_agent (agent, snapshot, updated_at)
    SELECT agent, snapshot, updated_at FROM limits WHERE profile = 'default';
DROP TABLE limits;
ALTER TABLE limits_by_agent RENAME TO limits;
COMMIT;
";

pub(crate) fn ensure_tables(conn: &rusqlite::Connection) -> Result<()> {
    let by_profile: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('limits') WHERE name = 'profile')",
        [],
        |row| row.get(0),
    )?;
    if by_profile {
        conn.execute_batch(BY_AGENT)?;
    }
    conn.execute_batch(TABLES)?;
    Ok(())
}

impl Db {
    /// Stores `snapshot` in place of the one of the same agent.
    ///
    /// # Errors
    /// Fails on a database error or when the snapshot cannot be encoded.
    pub fn save_limits(&mut self, snapshot: &LimitsSnapshot, updated_at: i64) -> Result<()> {
        let text = serde_json::to_string(snapshot).map_err(|err| Error::Encode(err.to_string()))?;
        self.conn
            .prepare_cached(
                "INSERT INTO limits (agent, snapshot, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(agent) DO UPDATE
                 SET snapshot = excluded.snapshot, updated_at = excluded.updated_at",
            )?
            .execute(params![snapshot.agent.as_db(), text, updated_at])?;
        Ok(())
    }

    /// Every stored snapshot, by agent. A row that no longer reads (written by another
    /// build) is skipped: the next update of that agent replaces it.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn limits(&self) -> Result<Vec<LimitsSnapshot>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT snapshot FROM limits ORDER BY agent")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut snapshots = Vec::new();
        for text in rows {
            match serde_json::from_str::<LimitsSnapshot>(&text?) {
                Ok(snapshot) => snapshots.push(snapshot),
                Err(_) => continue,
            }
        }
        Ok(snapshots)
    }
}

#[cfg(test)]
mod tests {
    use navak_core::limits::{LimitSource, LimitWindow, LimitsUpdate, RateLimit};
    use navak_core::model::AgentKind;

    use super::*;

    fn snapshot(agent: AgentKind, used: f64) -> LimitsSnapshot {
        let mut snapshot = LimitsSnapshot::new(agent);
        snapshot.merge(&LimitsUpdate {
            windows: vec![RateLimit {
                agent,
                window: LimitWindow::FiveHour,
                used: Some(used),
                resets_at: Some(2_000_000_000),
                source: LimitSource::StreamEvent,
                received_at: 1_000,
            }],
            ..LimitsUpdate::new(agent)
        });
        snapshot
    }

    #[test]
    fn a_saved_snapshot_should_read_back_whole_and_replace_the_previous_one() {
        let mut db = Db::open_in_memory().unwrap();
        db.save_limits(&snapshot(AgentKind::Claude, 0.5), 1)
            .unwrap();
        db.save_limits(&snapshot(AgentKind::Codex, 0.1), 1).unwrap();

        db.save_limits(&snapshot(AgentKind::Claude, 0.97), 2)
            .unwrap();

        assert_eq!(
            db.limits().unwrap(),
            vec![
                snapshot(AgentKind::Claude, 0.97),
                snapshot(AgentKind::Codex, 0.1)
            ]
        );
    }

    #[test]
    fn snapshots_should_survive_reopening_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        {
            let mut db = Db::open(&path).unwrap();
            db.save_limits(&snapshot(AgentKind::Codex, 0.96), 1)
                .unwrap();
        }

        let db = Db::open(&path).unwrap();

        assert_eq!(db.limits().unwrap(), vec![snapshot(AgentKind::Codex, 0.96)]);
    }

    #[test]
    fn a_table_by_profile_should_keep_the_users_own_limits_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let own = serde_json::to_string(&snapshot(AgentKind::Claude, 0.4)).unwrap();
        // An engine of protocol 1.31 wrote the profile into the row and the snapshot.
        let own = own.replacen('{', r#"{"profile":"default","#, 1);
        let other = serde_json::to_string(&snapshot(AgentKind::Claude, 0.99)).unwrap();
        {
            let db = Db::open(&path).unwrap();
            db.conn
                .execute_batch(
                    "DROP TABLE limits;
                     CREATE TABLE limits (
                         agent TEXT NOT NULL, profile TEXT NOT NULL, snapshot TEXT NOT NULL,
                         updated_at INTEGER NOT NULL, PRIMARY KEY (agent, profile));",
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO limits VALUES ('claude', 'default', ?1, 1), ('claude', 'work', ?2, 2)",
                    [&own, &other],
                )
                .unwrap();
        }

        let mut db = Db::open(&path).unwrap();
        let kept = db.limits().unwrap();
        db.save_limits(&snapshot(AgentKind::Claude, 0.5), 3)
            .unwrap();

        assert_eq!(kept, vec![snapshot(AgentKind::Claude, 0.4)]);
        assert_eq!(db.limits().unwrap(), vec![snapshot(AgentKind::Claude, 0.5)]);
    }

    #[test]
    fn an_unreadable_row_should_be_skipped() {
        let mut db = Db::open_in_memory().unwrap();
        db.save_limits(&snapshot(AgentKind::Claude, 0.5), 1)
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO limits (agent, snapshot, updated_at) VALUES ('codex', 'not json', 1)",
                [],
            )
            .unwrap();

        assert_eq!(db.limits().unwrap(), vec![snapshot(AgentKind::Claude, 0.5)]);
    }
}

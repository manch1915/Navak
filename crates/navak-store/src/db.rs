//! The synchronous core: one SQLite connection and every query on it.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use navak_core::model::Timestamp;
use rusqlite::Connection;
use rusqlite::functions::FunctionFlags;

use crate::error::Result;
use crate::migrate;

/// How long a statement waits for a lock held by another connection (another
/// Navak process, or a backup tool) before failing with `SQLITE_BUSY`.
pub(super) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// A migrated SQLite connection with Navak's schema.
///
/// All methods are blocking. Async code uses it through [`crate::Store`].
#[derive(Debug)]
pub struct Db {
    pub(crate) conn: Connection,
    // A separate connection keeps FULL commits local to theme peer credentials and sequences.
    pub(crate) peer_writer: Option<Connection>,
    pub(crate) machine: navak_remote::MachineId,
}

impl Db {
    /// Opens (or creates) the database at `path` and its local installation marker
    /// in the same directory. A restored database retains its schedules' original owners.
    ///
    /// # Errors
    /// Fails when the file cannot be opened, when the database was written by a
    /// newer build ([`crate::Error::SchemaTooNew`]) or when a migration fails.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // WAL lets readers proceed while a write is in progress and makes commits
        // cheaper; NORMAL is durable across application crashes in WAL mode and
        // only risks the last commits on power loss, which is fine for this data.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::configure(conn, crate::installation::read(path)?)
    }

    /// Opens a private in-memory database, for tests.
    ///
    /// # Errors
    /// Fails only if SQLite itself cannot allocate the database.
    pub fn open_in_memory() -> Result<Self> {
        Self::configure(Connection::open_in_memory()?, crate::installation::fresh())
    }

    fn configure(mut conn: Connection, machine: navak_remote::MachineId) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        register_fold(&conn)?;
        migrate::migrate_on(&mut conn, migrate::MIGRATIONS, &machine)?;
        crate::review_runs::ensure_tables(&conn)?;
        crate::outbox::ensure_tables(&conn)?;
        crate::schedule::ensure_tables(&conn)?;
        crate::limits::ensure_tables(&conn)?;
        crate::providers::ensure_tables(&conn)?;
        crate::replies::ensure_tables(&conn)?;
        Ok(Self {
            conn,
            machine,
            peer_writer: None,
        })
    }

    /// This installation's identity, shared by databases in the same local data directory.
    pub fn installation_id(&self) -> &navak_remote::MachineId {
        &self.machine
    }

    /// Schema version of the open database.
    ///
    /// # Errors
    /// Fails if the pragma cannot be read.
    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }
}

/// Name of the SQL function that folds letter case for search.
pub(crate) const FOLD: &str = "navak_fold";

/// Registers [`FOLD`]: Unicode lower case. SQLite's own `lower()` and `LIKE`
/// fold ASCII only, so `Сборка` would never match `сборка`. A function on the
/// connection keeps the schema free of a second, folded copy of every title
/// that each writer would have to keep in step. It is used in queries only,
/// never in the schema, so other tools can still open the database.
pub(crate) fn register_fold(conn: &Connection) -> Result<()> {
    conn.create_scalar_function(
        FOLD,
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let text: Option<String> = ctx.get(0)?;
            Ok(text.map(|t| fold(&t)))
        },
    )?;
    Ok(())
}

/// Text as search compares it: Unicode lower case, `ё` as `е`, and the
/// decomposed Cyrillic `й`, `ё` and `ї` (a letter plus a combining mark, as
/// some macOS and web sources write them) as their composed letters. Full
/// Unicode normalization would need a new dependency; other decomposed
/// letters (Latin accents) are compared as written.
pub(crate) fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        let composed = match (out.chars().last(), c) {
            (Some('и'), '\u{306}') => Some('й'),
            (Some('е'), '\u{308}') => Some('е'),
            (Some('і'), '\u{308}') => Some('ї'),
            _ => None,
        };
        match composed {
            Some(letter) => {
                out.pop();
                out.push(letter);
            }
            None => out.push(if c == 'ё' { 'е' } else { c }),
        }
    }
    out
}

/// The current time in Unix milliseconds.
pub(crate) fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_should_use_wal_and_reach_the_current_schema() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("navak.db")).unwrap();

        let mode: String = db
            .conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(
            (mode.as_str(), db.schema_version().unwrap()),
            ("wal", migrate::current_version())
        );
    }

    #[test]
    fn open_should_reject_a_database_from_a_newer_build() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", 999).unwrap();
        }

        let result = Db::open(&path);

        assert!(matches!(
            result,
            Err(crate::Error::SchemaTooNew { found: 999, .. })
        ));
    }

    #[test]
    fn fold_should_match_yo_and_decomposed_cyrillic() {
        assert_eq!(
            (
                fold("ЁЛКА"),
                fold("Й\u{306}"),
                fold("и\u{306}од"),
                fold("е\u{308}ж")
            ),
            (
                "елка".to_owned(),
                "й\u{306}".to_owned(),
                "йод".to_owned(),
                "еж".to_owned()
            )
        );
    }

    #[test]
    fn reopening_should_keep_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        Db::open(&path)
            .unwrap()
            .set_setting("theme", "dark")
            .unwrap();

        let db = Db::open(&path).unwrap();

        assert_eq!(db.setting("theme").unwrap().as_deref(), Some("dark"));
    }
}

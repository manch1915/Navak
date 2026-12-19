//! The index of the agents' own history: sessions found on disk.
//!
//! A scanner (for Claude Code, `navak_agents::claude::history`) reports
//! transcripts that are new or changed; [`Db::import_history`] folds them into
//! the sessions table in one transaction. [`Db::transcript_stamps`] gives the
//! scanner what it needs to skip unchanged files without opening them.

use std::collections::HashMap;
use std::path::PathBuf;

use navak_core::model::{AgentKind, SessionClass, SessionOrigin, SessionState, Timestamp};
use rusqlite::{OptionalExtension, params};

use crate::codec::Stored;
use crate::db::Db;
use crate::error::Result;
use crate::projects;

/// One conversation found in an agent's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRecord {
    /// Agent that wrote the transcript.
    pub agent: AgentKind,
    /// The agent's own id of the conversation.
    pub agent_session_id: String,
    /// Working directory the conversation ran in.
    pub cwd: String,
    /// Display title.
    pub title: String,
    /// When the conversation started.
    pub created_at: Timestamp,
    /// When the conversation was last active.
    pub last_activity_at: Timestamp,
    /// Path of the transcript file.
    pub transcript_path: String,
    /// Modification time of the transcript when it was read.
    pub transcript_mtime: Timestamp,
    /// Size of the transcript in bytes when it was read.
    pub transcript_size: u64,
}

/// What [`Db::import_history`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportStats {
    /// New imported sessions.
    pub inserted: usize,
    /// Existing sessions whose row changed.
    pub updated: usize,
    /// Records that matched their row exactly.
    pub unchanged: usize,
}

impl Db {
    /// Path, modification time and size of every indexed transcript of `agent`,
    /// as last recorded by [`Db::import_history`].
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn transcript_stamps(
        &self,
        agent: AgentKind,
    ) -> Result<HashMap<PathBuf, (Timestamp, u64)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT transcript_path, transcript_mtime, transcript_size FROM sessions
             WHERE agent = ?1 AND transcript_path IS NOT NULL AND transcript_mtime IS NOT NULL",
        )?;
        let rows = stmt.query_map([agent.as_db()], |r| {
            let path: String = r.get(0)?;
            let size: i64 = r.get(2)?;
            Ok((
                PathBuf::from(path),
                (r.get(1)?, u64::try_from(size).unwrap_or(0)),
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Folds scanned history into the sessions table, in one transaction.
    ///
    /// - A conversation Navak has not seen becomes a session of origin
    ///   [`SessionOrigin::Imported`], state [`SessionState::Asleep`].
    /// - An imported session gets the new title, timestamps and transcript path,
    ///   unless the record comes from an older copy of the transcript stored
    ///   under another path.
    /// - A session created through Navak keeps everything the user or the engine
    ///   set; only a missing transcript path is filled in. Its file stamp is
    ///   recorded either way, so the next scan can skip the file.
    ///
    /// # Errors
    /// Fails on a database error; nothing is written then.
    pub fn import_history(&mut self, records: &[HistoryRecord]) -> Result<ImportStats> {
        let mut stats = ImportStats::default();
        let tx = self.conn.transaction()?;
        {
            let mut projects_by_path: HashMap<String, i64> = HashMap::new();
            let mut find = tx.prepare_cached(
                "SELECT id, origin FROM sessions WHERE agent = ?1 AND agent_session_id = ?2",
            )?;
            let mut insert = tx.prepare_cached(
                "INSERT INTO sessions (id, agent, agent_session_id, project_id, cwd, title, state,
                                       class, origin, transcript_path, created_at,
                                       last_activity_at, transcript_mtime, transcript_size)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            // The last condition skips rows that already match, so an unchanged
            // record costs a read and no write.
            //
            // Claude Code sometimes leaves a copy of a transcript under a second
            // project folder (same session id, different path). The row follows
            // the most recently modified copy; an older copy never overwrites it,
            // otherwise every scan would flip the row between the two files.
            let mut update_imported = tx.prepare_cached(
                "UPDATE sessions SET title = ?2, created_at = ?3, last_activity_at = ?4,
                        transcript_path = ?5, transcript_mtime = ?6, transcript_size = ?7
                 WHERE id = ?1
                   AND (transcript_path IS ?5 OR transcript_mtime IS NULL
                        OR transcript_mtime < ?6)
                   AND (title IS NOT ?2 OR created_at IS NOT ?3
                        OR last_activity_at IS NOT ?4 OR transcript_path IS NOT ?5
                        OR transcript_mtime IS NOT ?6 OR transcript_size IS NOT ?7)",
            )?;
            // A Navak session only ever adopts the file it is told about first.
            let mut update_navak = tx.prepare_cached(
                "UPDATE sessions SET transcript_path = ?2, transcript_mtime = ?3,
                        transcript_size = ?4
                 WHERE id = ?1 AND (transcript_path IS NULL OR transcript_path = ?2)
                   AND (transcript_path IS NULL
                        OR transcript_mtime IS NOT ?3 OR transcript_size IS NOT ?4)",
            )?;

            for r in records {
                let size = i64::try_from(r.transcript_size).unwrap_or(i64::MAX);
                let existing: Option<(String, String)> = find
                    .query_row(params![r.agent.as_db(), r.agent_session_id], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .optional()?;
                let changed = match existing {
                    None => {
                        let project_id = match projects_by_path.get(&r.cwd) {
                            Some(&id) => id,
                            None => {
                                let id = projects::find_or_create(&tx, &r.cwd)?.id.0;
                                projects_by_path.insert(r.cwd.clone(), id);
                                id
                            }
                        };
                        insert.execute(params![
                            uuid::Uuid::new_v4().to_string(),
                            r.agent.as_db(),
                            r.agent_session_id,
                            project_id,
                            r.cwd,
                            r.title,
                            SessionState::Asleep.as_db(),
                            SessionClass::Interactive.as_db(),
                            SessionOrigin::Imported.as_db(),
                            r.transcript_path,
                            r.created_at,
                            r.last_activity_at,
                            r.transcript_mtime,
                            size,
                        ])?;
                        stats.inserted += 1;
                        continue;
                    }
                    Some((id, origin)) if origin == SessionOrigin::Imported.as_db() => {
                        update_imported.execute(params![
                            id,
                            r.title,
                            r.created_at,
                            r.last_activity_at,
                            r.transcript_path,
                            r.transcript_mtime,
                            size,
                        ])?
                    }
                    Some((id, _)) => update_navak.execute(params![
                        id,
                        r.transcript_path,
                        r.transcript_mtime,
                        size
                    ])?,
                };
                if changed > 0 {
                    stats.updated += 1;
                } else {
                    stats.unchanged += 1;
                }
            }
        }
        tx.commit()?;
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::SessionFilter;
    use crate::sessions::tests::new_session;

    fn record(id: &str, title: &str, mtime: Timestamp) -> HistoryRecord {
        HistoryRecord {
            agent: AgentKind::Claude,
            agent_session_id: id.to_owned(),
            cwd: r"C:\Projects\x".to_owned(),
            title: title.to_owned(),
            created_at: 10,
            last_activity_at: mtime,
            transcript_path: format!(r"C:\h\{id}.jsonl"),
            transcript_mtime: mtime,
            transcript_size: 100,
        }
    }

    #[test]
    fn import_should_insert_new_sessions_as_imported_and_asleep() {
        let mut db = Db::open_in_memory().unwrap();

        let stats = db.import_history(&[record("a", "A", 20)]).unwrap();

        let s = db
            .session_by_agent_id(AgentKind::Claude, "a")
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                stats.inserted,
                s.origin,
                s.state,
                s.title.as_str(),
                s.last_activity_at
            ),
            (1, SessionOrigin::Imported, SessionState::Asleep, "A", 20)
        );
    }

    #[test]
    fn import_should_be_idempotent() {
        let mut db = Db::open_in_memory().unwrap();
        db.import_history(&[record("a", "A", 20), record("b", "B", 30)])
            .unwrap();

        let stats = db
            .import_history(&[record("a", "A", 20), record("b", "B", 30)])
            .unwrap();

        assert_eq!(
            stats,
            ImportStats {
                inserted: 0,
                updated: 0,
                unchanged: 2
            }
        );
    }

    #[test]
    fn import_should_update_an_imported_session() {
        let mut db = Db::open_in_memory().unwrap();
        db.import_history(&[record("a", "A", 20)]).unwrap();

        let stats = db.import_history(&[record("a", "A2", 40)]).unwrap();

        let s = db
            .session_by_agent_id(AgentKind::Claude, "a")
            .unwrap()
            .unwrap();
        assert_eq!(
            (stats.updated, s.title.as_str(), s.last_activity_at),
            (1, "A2", 40)
        );
    }

    #[test]
    fn import_should_only_fill_the_transcript_path_of_a_navak_session() {
        let mut db = Db::open_in_memory().unwrap();
        let created = db.create_session(&new_session(r"C:\mine")).unwrap();
        db.set_agent_session_id(&created.id, "a").unwrap();

        db.import_history(&[record("a", "imported title", 99)])
            .unwrap();

        let s = db.session(&created.id).unwrap();
        assert_eq!(
            (
                s.origin,
                s.title.as_str(),
                s.cwd.as_str(),
                s.transcript_path.as_deref()
            ),
            (
                SessionOrigin::Navak,
                "first",
                r"C:\mine",
                Some(r"C:\h\a.jsonl")
            )
        );
    }

    #[test]
    fn import_should_follow_the_newest_copy_of_a_duplicated_transcript() {
        let mut db = Db::open_in_memory().unwrap();
        let newer = record("a", "new", 50);
        let mut older = record("a", "old", 20);
        older.transcript_path = r"C:\other\a.jsonl".to_owned();
        db.import_history(&[newer.clone(), older.clone()]).unwrap();

        let again = db.import_history(&[older, newer]).unwrap();

        let s = db
            .session_by_agent_id(AgentKind::Claude, "a")
            .unwrap()
            .unwrap();
        assert_eq!((again.updated, s.title.as_str()), (0, "new"));
    }

    #[test]
    fn import_should_create_one_project_per_cwd() {
        let mut db = Db::open_in_memory().unwrap();

        db.import_history(&[record("a", "A", 20), record("b", "B", 30)])
            .unwrap();

        assert_eq!(db.projects().unwrap().len(), 1);
    }

    #[test]
    fn transcript_stamps_should_return_what_was_imported() {
        let mut db = Db::open_in_memory().unwrap();
        db.import_history(&[record("a", "A", 20)]).unwrap();

        let stamps = db.transcript_stamps(AgentKind::Claude).unwrap();

        assert_eq!(
            stamps.get(&PathBuf::from(r"C:\h\a.jsonl")),
            Some(&(20, 100))
        );
    }

    #[test]
    fn set_agent_session_id_should_absorb_an_imported_duplicate() {
        let mut db = Db::open_in_memory().unwrap();
        db.import_history(&[record("a", "A", 20)]).unwrap();
        let imported = db.sessions(&SessionFilter::default()).unwrap()[0]
            .id
            .clone();
        let created = db.create_session(&new_session(r"C:\mine")).unwrap();

        let removed = db.set_agent_session_id(&created.id, "a").unwrap();

        let all = db.sessions(&SessionFilter::default()).unwrap();
        assert_eq!(
            (
                all.iter().map(|s| s.id.clone()).collect::<Vec<_>>(),
                removed
            ),
            (vec![created.id], Some(imported))
        );
    }
}

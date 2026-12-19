//! What the user decided about hunks of a session's diff: accepted or rejected.
//!
//! One JSON value per session in the `settings` table, under `review:<session id>`, rather
//! than a table of its own: a new table is a schema step, and an engine older than that
//! step refuses the whole database (`SchemaTooNew`). The value is small and bounded
//! ([`MAX_REVIEW_MARKS`]); it goes with the session when the session is deleted.

use navak_core::model::{HunkMark, SessionId, Timestamp};
use rusqlite::{OptionalExtension as _, params};
use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::error::{Error, Result};

/// Most marks kept per session; the oldest go first.
pub const MAX_REVIEW_MARKS: usize = 1000;

/// Format of the stored value.
const VERSION: u32 = 1;

/// The key of a session's marks in the `settings` table.
pub(crate) fn review_key(id: &SessionId) -> String {
    format!("review:{}", id.as_str())
}

/// The decision about one hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMark {
    /// Path of the file from the top of the working tree, `/`-separated.
    pub path: String,
    /// The hunk's id: what it changes, not where (the engine's hunk id).
    pub hunk: String,
    /// Accepted or rejected.
    pub mark: HunkMark,
    /// When it was decided (Unix ms).
    pub at: Timestamp,
}

/// A change to the marks of one hunk: set (`Some`) or clear (`None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkUpdate {
    /// Path of the file.
    pub path: String,
    /// The hunk's id.
    pub hunk: String,
    /// The new decision, or none.
    pub mark: Option<HunkMark>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    v: u32,
    marks: Vec<ReviewMark>,
}

impl Db {
    /// The marks of a session's hunks, oldest first. A value this build cannot read
    /// counts as none.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn review_marks(&self, session: &SessionId) -> Result<Vec<ReviewMark>> {
        let value: Option<String> = self
            .conn
            .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
            .query_row([review_key(session)], |row| row.get(0))
            .optional()?;
        Ok(value
            .and_then(|json| serde_json::from_str::<Stored>(&json).ok())
            .filter(|stored| stored.v == VERSION)
            .map(|stored| stored.marks)
            .unwrap_or_default())
    }

    /// Applies `updates` in order at time `at` and keeps the newest
    /// [`MAX_REVIEW_MARKS`]. A hunk has at most one mark; setting one replaces the old.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] for an unknown session, or a database error.
    pub fn update_review_marks(
        &mut self,
        session: &SessionId,
        updates: &[MarkUpdate],
        at: Timestamp,
    ) -> Result<Vec<ReviewMark>> {
        self.session(session)?;
        let mut marks = self.review_marks(session)?;
        for update in updates {
            marks.retain(|m| !(m.path == update.path && m.hunk == update.hunk));
            if let Some(mark) = update.mark {
                marks.push(ReviewMark {
                    path: update.path.clone(),
                    hunk: update.hunk.clone(),
                    mark,
                    at,
                });
            }
        }
        let over = marks.len().saturating_sub(MAX_REVIEW_MARKS);
        marks.drain(..over);
        let key = review_key(session);
        if marks.is_empty() {
            self.conn
                .prepare_cached("DELETE FROM settings WHERE key = ?1")?
                .execute([key])?;
            return Ok(marks);
        }
        let stored = Stored { v: VERSION, marks };
        let value = serde_json::to_string(&stored).map_err(|err| Error::Encode(err.to_string()))?;
        self.conn
            .prepare_cached(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?
            .execute(params![key, value])?;
        Ok(stored.marks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::tests::new_session;

    fn update(path: &str, hunk: &str, mark: Option<HunkMark>) -> MarkUpdate {
        MarkUpdate {
            path: path.to_owned(),
            hunk: hunk.to_owned(),
            mark,
        }
    }

    #[test]
    fn marks_should_replace_clear_and_survive_reopening_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let id = {
            let mut db = Db::open(&path).unwrap();
            let id = db.create_session(&new_session(r"C:\p")).unwrap().id;
            db.update_review_marks(
                &id,
                &[
                    update("a.rs", "h1", Some(HunkMark::Accepted)),
                    update("a.rs", "h2", Some(HunkMark::Rejected)),
                    update("b.rs", "h1", Some(HunkMark::Accepted)),
                ],
                5,
            )
            .unwrap();
            db.update_review_marks(
                &id,
                &[
                    update("a.rs", "h1", Some(HunkMark::Rejected)),
                    update("b.rs", "h1", None),
                ],
                6,
            )
            .unwrap();
            id
        };

        let db = Db::open(&path).unwrap();
        let marks: Vec<_> = db
            .review_marks(&id)
            .unwrap()
            .into_iter()
            .map(|m| (m.path, m.hunk, m.mark, m.at))
            .collect();

        assert_eq!(
            marks,
            [
                ("a.rs".to_owned(), "h2".to_owned(), HunkMark::Rejected, 5),
                ("a.rs".to_owned(), "h1".to_owned(), HunkMark::Rejected, 6),
            ]
        );
    }

    #[test]
    fn marks_should_be_bounded_and_go_with_the_session() {
        let mut db = Db::open_in_memory().unwrap();
        let id = db.create_session(&new_session(r"C:\p")).unwrap().id;
        let many: Vec<_> = (0..MAX_REVIEW_MARKS + 5)
            .map(|n| update("a.rs", &n.to_string(), Some(HunkMark::Accepted)))
            .collect();
        let kept = db.update_review_marks(&id, &many, 1).unwrap();

        assert_eq!(kept.len(), MAX_REVIEW_MARKS);
        assert_eq!(kept[0].hunk, "5");
        db.delete_session(&id).unwrap();
        assert_eq!(db.setting(&review_key(&id)).unwrap(), None);
    }

    #[test]
    fn marks_of_an_unknown_session_should_be_refused() {
        let mut db = Db::open_in_memory().unwrap();
        let id = SessionId("nope".to_owned());

        let result = db.update_review_marks(&id, &[update("a", "b", None)], 1);

        assert!(matches!(result, Err(Error::SessionNotFound(_))));
    }
}

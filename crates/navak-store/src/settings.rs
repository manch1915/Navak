//! Key-value settings that belong to the engine's state rather than to the
//! user-edited config file (for example the last seen version of a CLI).

use rusqlite::{OptionalExtension, params};

use crate::db::Db;
use crate::error::Result;

impl Db {
    /// The value stored under `key`, if any.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
            .query_row([key], |row| row.get(0))
            .optional()?)
    }

    /// Stores `value` under `key`, replacing any previous value.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?
            .execute(params![key, value])?;
        Ok(())
    }

    /// Removes `key`. Returns whether it existed.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn remove_setting(&mut self, key: &str) -> Result<bool> {
        let n = self
            .conn
            .prepare_cached("DELETE FROM settings WHERE key = ?1")?
            .execute([key])?;
        Ok(n > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_should_be_none_when_never_set() {
        let db = Db::open_in_memory().unwrap();

        assert_eq!(db.setting("missing").unwrap(), None);
    }

    #[test]
    fn set_setting_should_replace_the_previous_value() {
        let mut db = Db::open_in_memory().unwrap();
        db.set_setting("k", "1").unwrap();

        db.set_setting("k", "2").unwrap();

        assert_eq!(db.setting("k").unwrap().as_deref(), Some("2"));
    }

    #[test]
    fn remove_setting_should_delete_the_value() {
        let mut db = Db::open_in_memory().unwrap();
        db.set_setting("k", "1").unwrap();

        let existed = db.remove_setting("k").unwrap();

        assert_eq!((existed, db.setting("k").unwrap()), (true, None));
    }
}

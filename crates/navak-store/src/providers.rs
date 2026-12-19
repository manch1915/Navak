//! Custom model providers: their descriptions, the default provider and the one allowed
//! to review.
//!
//! The table is created when the database opens (`CREATE TABLE IF NOT EXISTS`), like the
//! outbox's, so it takes no schema number. The built-in providers (`claude`, `codex`) are
//! not stored: the engine knows them from the agents' CLIs. No key is ever stored here;
//! a provider's key lives only in the Windows credential store.

use navak_core::model::Timestamp;
use navak_core::provider::{
    AuthHeader, Compat, ProviderId, ProviderModel, ProviderOptions, ProviderSpec,
};
use rusqlite::{OptionalExtension as _, Row, params};

use crate::db::Db;
use crate::error::{Error, Result};

/// The `settings` key of the provider new sessions get.
pub const DEFAULT_PROVIDER_KEY: &str = "providers.default";

/// The `settings` key of the provider allowed as the second reviewer without asking.
pub const REVIEWER_PROVIDER_KEY: &str = "providers.reviewer";

/// Most custom providers kept.
pub const MAX_PROVIDERS: usize = 64;

const TABLES: &str = r"
CREATE TABLE IF NOT EXISTS providers (
    id             TEXT PRIMARY KEY,
    name           TEXT NOT NULL,
    compat         TEXT NOT NULL,
    base_url       TEXT NOT NULL,
    auth           TEXT NOT NULL,
    models_json    TEXT NOT NULL DEFAULT '[]',
    main_model     TEXT NOT NULL,
    fast_model     TEXT,
    subagent_model TEXT,
    models_url     TEXT,
    options_json   TEXT NOT NULL DEFAULT '{}',
    reviewer       INTEGER NOT NULL DEFAULT 0,
    revision       INTEGER NOT NULL,
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS providers_retired (
    id             TEXT PRIMARY KEY
) WITHOUT ROWID;
";

/// Creates the table when it is missing; see the module's documentation.
pub(crate) fn ensure_tables(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute_batch(TABLES)?;
    Ok(())
}

const COLUMNS: &str = "id, name, compat, base_url, auth, models_json, main_model, fast_model,
    subagent_model, models_url, options_json, reviewer, revision, created_at, updated_at";

/// The stored word of a serde enum.
fn word<T: serde::Serialize>(value: &T) -> Result<String> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => Ok(text),
        Ok(other) => Err(Error::Encode(format!("not a word: {other}"))),
        Err(err) => Err(Error::Encode(err.to_string())),
    }
}

fn conversion(idx: usize, what: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        idx,
        rusqlite::types::Type::Text,
        format!("unreadable {what}").into(),
    )
}

fn read_word<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    idx: usize,
    what: &str,
) -> rusqlite::Result<T> {
    let text: String = row.get(idx)?;
    serde_json::from_value(serde_json::Value::String(text)).map_err(|_| conversion(idx, what))
}

fn read_json<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    idx: usize,
    what: &str,
) -> rusqlite::Result<T> {
    let text: String = row.get(idx)?;
    serde_json::from_str(&text).map_err(|_| conversion(idx, what))
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<ProviderSpec> {
    let id: String = row.get(0)?;
    let revision: i64 = row.get(12)?;
    Ok(ProviderSpec {
        id: ProviderId::parse(&id).map_err(|_| conversion(0, "provider id"))?,
        name: row.get(1)?,
        compat: read_word::<Compat>(row, 2, "compat")?,
        base_url: row.get(3)?,
        auth: read_word::<AuthHeader>(row, 4, "auth")?,
        models: read_json::<Vec<ProviderModel>>(row, 5, "models")?,
        main_model: row.get(6)?,
        fast_model: row.get(7)?,
        subagent_model: row.get(8)?,
        models_url: row.get(9)?,
        options: read_json::<ProviderOptions>(row, 10, "options")?,
        reviewer: row.get(11)?,
        revision: u64::try_from(revision).unwrap_or(0),
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

/// What `Db::save_provider` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderWrite {
    /// The provider was added.
    Created,
    /// The provider was changed.
    Updated,
}

impl Db {
    /// Every custom provider, by id. A row that no longer reads (written by another
    /// build or changed by hand) is left out; [`Db::provider`] reports it as an error.
    ///
    /// # Errors
    /// A database error.
    pub fn providers(&self) -> Result<Vec<ProviderSpec>> {
        let mut statement = self
            .conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM providers ORDER BY id"))?;
        let rows = statement.query_map([], from_row)?;
        let mut providers = Vec::new();
        for row in rows {
            match row {
                Ok(spec) => providers.push(spec),
                Err(rusqlite::Error::FromSqlConversionFailure(..)) => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Ok(providers)
    }

    /// One custom provider; `None` when there is no such row.
    ///
    /// # Errors
    /// A database error, also when the row does not read.
    pub fn provider(&self, id: &ProviderId) -> Result<Option<ProviderSpec>> {
        Ok(self
            .conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM providers WHERE id = ?1"))?
            .query_row([id.as_str()], from_row)
            .optional()?)
    }

    /// Adds `spec` or changes the provider of its id; `spec.revision`, `created_at` and
    /// `updated_at` are ignored and set here. A new provider gets revision 1, each change
    /// one more.
    ///
    /// `expected_revision` guards a change made on a stale copy: when given, the stored
    /// revision must equal it. A new provider expects none (or `0`).
    ///
    /// # Errors
    /// [`Error::ProviderRevision`] when the stored revision differs (or the provider
    /// exists while a new one was expected); [`Error::ProviderNotFound`] when a change
    /// names a revision of a provider that is gone; [`Error::ProvidersFull`] past
    /// [`MAX_PROVIDERS`]; a database or encoding error.
    pub fn save_provider(
        &mut self,
        spec: &ProviderSpec,
        expected_revision: Option<u64>,
        now: Timestamp,
    ) -> Result<(ProviderSpec, ProviderWrite)> {
        let models =
            serde_json::to_string(&spec.models).map_err(|err| Error::Encode(err.to_string()))?;
        let options =
            serde_json::to_string(&spec.options).map_err(|err| Error::Encode(err.to_string()))?;
        let compat = word(&spec.compat)?;
        let auth = word(&spec.auth)?;
        let tx = self.conn.transaction()?;
        let stored: Option<i64> = tx
            .prepare_cached("SELECT revision FROM providers WHERE id = ?1")?
            .query_row([spec.id.as_str()], |row| row.get(0))
            .optional()?;
        let write = match (stored, expected_revision) {
            (None, None | Some(0)) => {
                let retired: Option<String> = tx
                    .prepare_cached("SELECT id FROM providers_retired WHERE id = ?1")?
                    .query_row([spec.id.as_str()], |row| row.get(0))
                    .optional()?;
                if retired.is_some() {
                    return Err(Error::ProviderIdRetired(spec.id.clone()));
                }
                let count: i64 =
                    tx.query_row("SELECT COUNT(*) FROM providers", [], |row| row.get(0))?;
                if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_PROVIDERS {
                    return Err(Error::ProvidersFull);
                }
                tx.prepare_cached(
                    "INSERT INTO providers (id, name, compat, base_url, auth, models_json,
                         main_model, fast_model, subagent_model, models_url, options_json,
                         reviewer, revision, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, ?13)",
                )?
                .execute(params![
                    spec.id.as_str(),
                    spec.name,
                    compat,
                    spec.base_url,
                    auth,
                    models,
                    spec.main_model,
                    spec.fast_model,
                    spec.subagent_model,
                    spec.models_url,
                    options,
                    spec.reviewer,
                    now,
                ])?;
                ProviderWrite::Created
            }
            (None, Some(_)) => return Err(Error::ProviderNotFound(spec.id.clone())),
            (Some(found), expected) => {
                let found = u64::try_from(found).unwrap_or(0);
                if expected != Some(found) {
                    return Err(Error::ProviderRevision {
                        id: spec.id.clone(),
                        expected: expected.unwrap_or(0),
                        found,
                    });
                }
                tx.prepare_cached(
                    "UPDATE providers SET name = ?2, compat = ?3, base_url = ?4, auth = ?5,
                         models_json = ?6, main_model = ?7, fast_model = ?8,
                         subagent_model = ?9, models_url = ?10, options_json = ?11,
                         reviewer = ?12, revision = revision + 1, updated_at = ?13
                     WHERE id = ?1",
                )?
                .execute(params![
                    spec.id.as_str(),
                    spec.name,
                    compat,
                    spec.base_url,
                    auth,
                    models,
                    spec.main_model,
                    spec.fast_model,
                    spec.subagent_model,
                    spec.models_url,
                    options,
                    spec.reviewer,
                    now,
                ])?;
                ProviderWrite::Updated
            }
        };
        let saved = tx
            .prepare_cached(&format!("SELECT {COLUMNS} FROM providers WHERE id = ?1"))?
            .query_row([spec.id.as_str()], from_row)?;
        tx.commit()?;
        Ok((saved, write))
    }

    /// Whether `id` names a custom provider now or named one that was deleted: a new
    /// provider never gets such an id.
    ///
    /// # Errors
    /// A database error.
    pub fn provider_id_used(&self, id: &ProviderId) -> Result<bool> {
        let used: i64 = self
            .conn
            .prepare_cached(
                "SELECT (SELECT COUNT(*) FROM providers WHERE id = ?1)
                      + (SELECT COUNT(*) FROM providers_retired WHERE id = ?1)",
            )?
            .query_row([id.as_str()], |row| row.get(0))?;
        Ok(used > 0)
    }

    /// Deletes a custom provider, and the default and reviewer settings that name it.
    /// Sessions and tasks that name it keep the name: they do not start until moved to
    /// another provider. The id is retired: no later provider gets it
    /// ([`Error::ProviderIdRetired`]). Returns whether it existed.
    ///
    /// # Errors
    /// A database error.
    pub fn delete_provider(&mut self, id: &ProviderId) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let n = tx
            .prepare_cached("DELETE FROM providers WHERE id = ?1")?
            .execute([id.as_str()])?;
        if n > 0 {
            tx.prepare_cached("INSERT OR IGNORE INTO providers_retired (id) VALUES (?1)")?
                .execute([id.as_str()])?;
        }
        tx.prepare_cached("DELETE FROM settings WHERE key IN (?1, ?2) AND value = ?3")?
            .execute(params![
                DEFAULT_PROVIDER_KEY,
                REVIEWER_PROVIDER_KEY,
                id.as_str()
            ])?;
        tx.commit()?;
        Ok(n > 0)
    }

    /// How many sessions and scheduled tasks name provider `id`.
    ///
    /// # Errors
    /// A database error.
    pub fn provider_usage(&self, id: &ProviderId) -> Result<(u32, u32)> {
        let sessions: i64 = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM sessions WHERE provider = ?1")?
            .query_row([id.as_str()], |row| row.get(0))?;
        let tasks: i64 = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM schedule_tasks WHERE provider = ?1")?
            .query_row([id.as_str()], |row| row.get(0))?;
        Ok((
            u32::try_from(sessions).unwrap_or(u32::MAX),
            u32::try_from(tasks).unwrap_or(u32::MAX),
        ))
    }

    /// The provider new sessions get, when one was chosen; a stored value that is not a
    /// provider id reads as none.
    ///
    /// # Errors
    /// A database error.
    pub fn default_provider(&self) -> Result<Option<ProviderId>> {
        self.provider_setting(DEFAULT_PROVIDER_KEY)
    }

    /// Chooses the provider new sessions get; `None` goes back to the engine's own choice.
    ///
    /// # Errors
    /// A database error.
    pub fn set_default_provider(&mut self, id: Option<&ProviderId>) -> Result<()> {
        self.set_provider_setting(DEFAULT_PROVIDER_KEY, id)
    }

    /// The provider allowed as the second reviewer without asking, when one was chosen.
    ///
    /// # Errors
    /// A database error.
    pub fn reviewer_provider(&self) -> Result<Option<ProviderId>> {
        self.provider_setting(REVIEWER_PROVIDER_KEY)
    }

    /// Chooses the provider allowed as the second reviewer; `None` allows none.
    ///
    /// # Errors
    /// A database error.
    pub fn set_reviewer_provider(&mut self, id: Option<&ProviderId>) -> Result<()> {
        self.set_provider_setting(REVIEWER_PROVIDER_KEY, id)
    }

    fn provider_setting(&self, key: &str) -> Result<Option<ProviderId>> {
        Ok(self
            .setting(key)?
            .and_then(|text| ProviderId::parse(&text).ok()))
    }

    fn set_provider_setting(&mut self, key: &str, id: Option<&ProviderId>) -> Result<()> {
        match id {
            Some(id) => self.set_setting(key, id.as_str()),
            None => self.remove_setting(key).map(|_| ()),
        }
    }
}

#[cfg(test)]
mod tests {
    use navak_core::model::NewSession;
    use navak_core::provider::ModelSource;

    use super::*;
    use crate::sessions::tests::new_session;

    fn id(text: &str) -> ProviderId {
        ProviderId::parse(text).unwrap()
    }

    fn spec(name: &str) -> ProviderSpec {
        ProviderSpec {
            id: id(name),
            name: "DeepSeek".to_owned(),
            compat: Compat::Anthropic,
            base_url: "https://api.deepseek.test/anthropic".to_owned(),
            auth: AuthHeader::XApiKey,
            models: vec![ProviderModel {
                id: "deepseek-flash".to_owned(),
                display_name: Some("Flash".to_owned()),
                context_window: Some(128_000),
                effort_levels: vec!["high".to_owned()],
                images: Some(false),
                source: ModelSource::Api,
            }],
            main_model: "deepseek-flash".to_owned(),
            fast_model: Some("deepseek-flash".to_owned()),
            subagent_model: None,
            models_url: Some("https://api.deepseek.test/models".to_owned()),
            options: ProviderOptions {
                simple_system_prompt: true,
                ..ProviderOptions::default()
            },
            reviewer: true,
            revision: 99,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn a_provider_should_be_added_read_back_and_changed_with_its_revision() {
        let mut db = Db::open_in_memory().unwrap();

        let (added, first) = db.save_provider(&spec("p-deepseek"), None, 10).unwrap();
        let mut change = added.clone();
        change.name = "DeepSeek API".to_owned();
        change.compat = Compat::OpenAiResponses;
        let (changed, second) = db.save_provider(&change, Some(1), 20).unwrap();

        assert_eq!(
            (first, added.revision, added.created_at, added.updated_at),
            (ProviderWrite::Created, 1, 10, 10)
        );
        assert_eq!(
            ProviderSpec {
                revision: 1,
                created_at: 10,
                updated_at: 10,
                ..spec("p-deepseek")
            },
            added
        );
        assert_eq!(
            (
                second,
                changed.revision,
                changed.created_at,
                changed.updated_at
            ),
            (ProviderWrite::Updated, 2, 10, 20)
        );
        assert_eq!(
            (changed.name.as_str(), changed.compat),
            ("DeepSeek API", Compat::OpenAiResponses)
        );
        assert_eq!(db.providers().unwrap(), vec![changed.clone()]);
        assert_eq!(db.provider(&changed.id).unwrap(), Some(changed));
    }

    #[test]
    fn a_change_on_a_stale_copy_or_a_second_add_should_be_refused() {
        let mut db = Db::open_in_memory().unwrap();
        db.save_provider(&spec("p-deepseek"), None, 10).unwrap();
        db.save_provider(&spec("p-deepseek"), Some(1), 11).unwrap();

        let stale = db.save_provider(&spec("p-deepseek"), Some(1), 12);
        let again = db.save_provider(&spec("p-deepseek"), None, 13);
        let gone = db.save_provider(&spec("p-other"), Some(3), 14);

        assert!(
            matches!(
                stale,
                Err(Error::ProviderRevision {
                    expected: 1,
                    found: 2,
                    ..
                })
            ),
            "{stale:?}"
        );
        assert!(
            matches!(again, Err(Error::ProviderRevision { expected: 0, .. })),
            "{again:?}"
        );
        assert!(matches!(gone, Err(Error::ProviderNotFound(_))), "{gone:?}");
        assert_eq!(db.provider(&id("p-deepseek")).unwrap().unwrap().revision, 2);
    }

    #[test]
    fn deleting_should_drop_the_settings_that_name_it_and_keep_its_sessions() {
        let mut db = Db::open_in_memory().unwrap();
        db.save_provider(&spec("p-deepseek"), None, 10).unwrap();
        db.save_provider(&spec("p-other"), None, 10).unwrap();
        db.set_default_provider(Some(&id("p-deepseek"))).unwrap();
        db.set_reviewer_provider(Some(&id("p-other"))).unwrap();
        let session = db
            .create_session(&NewSession {
                provider: Some(id("p-deepseek")),
                ..new_session(r"C:\p")
            })
            .unwrap();
        db.create_session(&new_session(r"C:\p")).unwrap();

        let usage = db.provider_usage(&id("p-deepseek")).unwrap();
        let deleted = db.delete_provider(&id("p-deepseek")).unwrap();
        let again = db.delete_provider(&id("p-deepseek")).unwrap();

        assert_eq!((usage, deleted, again), ((1, 0), true, false));
        assert_eq!(db.default_provider().unwrap(), None);
        assert_eq!(db.reviewer_provider().unwrap(), Some(id("p-other")));
        assert_eq!(
            db.session(&session.id).unwrap().provider,
            Some(id("p-deepseek"))
        );
        assert_eq!(db.provider(&id("p-deepseek")).unwrap(), None);
    }

    #[test]
    fn a_deleted_id_should_never_be_given_out_again() {
        let mut db = Db::open_in_memory().unwrap();
        db.save_provider(&spec("p-deepseek"), None, 10).unwrap();
        let before = db.provider_id_used(&id("p-deepseek")).unwrap();

        db.delete_provider(&id("p-deepseek")).unwrap();
        let after = db.provider_id_used(&id("p-deepseek")).unwrap();
        let again = db.save_provider(&spec("p-deepseek"), None, 20);

        assert!(before && after);
        assert!(!db.provider_id_used(&id("p-other")).unwrap());
        assert!(
            matches!(again, Err(Error::ProviderIdRetired(_))),
            "{again:?}"
        );
        assert_eq!(db.provider(&id("p-deepseek")).unwrap(), None);
    }

    #[test]
    fn a_row_that_does_not_read_should_be_left_out_of_the_list() {
        let mut db = Db::open_in_memory().unwrap();
        db.save_provider(&spec("p-deepseek"), None, 10).unwrap();
        db.save_provider(&spec("p-broken"), None, 10).unwrap();
        db.conn
            .execute(
                "UPDATE providers SET compat = 'chat' WHERE id = 'p-broken'",
                [],
            )
            .unwrap();

        let listed: Vec<String> = db
            .providers()
            .unwrap()
            .into_iter()
            .map(|p| p.id.to_string())
            .collect();

        assert_eq!(listed, ["p-deepseek"]);
        assert!(db.provider(&id("p-broken")).is_err());
    }

    #[test]
    fn the_default_provider_should_be_kept_and_cleared() {
        let mut db = Db::open_in_memory().unwrap();

        db.set_default_provider(Some(&ProviderId::builtin(
            navak_core::model::AgentKind::Codex,
        )))
        .unwrap();
        let chosen = db.default_provider().unwrap();
        db.set_default_provider(None).unwrap();

        assert_eq!(chosen.map(|p| p.to_string()).as_deref(), Some("codex"));
        assert_eq!(db.default_provider().unwrap(), None);
    }

    #[test]
    fn no_column_should_be_able_to_hold_a_key() {
        let db = Db::open_in_memory().unwrap();

        let columns: Vec<String> = db
            .conn
            .prepare("SELECT name FROM pragma_table_info('providers')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(|name| name.unwrap())
            .collect();

        assert!(
            columns
                .iter()
                .all(|c| !c.contains("key") && !c.contains("secret") && !c.contains("token")),
            "{columns:?}"
        );
    }
}

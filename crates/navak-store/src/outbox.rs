//! The outbox: `outbox` (one row per action waiting for, or past, a decision) and
//! `outbox_log` (every step of every entry: who, when, from which state to which).
//!
//! Like the review tables, both are created when the database opens
//! (`CREATE TABLE IF NOT EXISTS`) instead of in a numbered schema step, so an engine
//! older than them still opens the database (it never reads tables it does not know).
//!
//! Every change of state is one `IMMEDIATE` transaction that reads the state, asks
//! [`navak_core::outbox::next_state`] whether the step is allowed, and writes the new
//! state only `WHERE state = <the state read>`: two connections approving or starting to
//! send the same entry at once give exactly one winner, and the loser gets
//! [`Error::OutboxTransition`]. Entries have no foreign key to their session: the log of
//! what was sent outlives the session that asked for it.
//!
//! No error of this module carries the text, the recipient or the translation.

mod artifact_publish;
pub use artifact_publish::{ARTIFACT_PUBLISH_CLASS, ArtifactPublication};
mod preview;
pub use preview::{
    PREVIEW_LAUNCH_CLASS, PREVIEW_LOG_BYTES, PREVIEW_LOG_CLASS, PREVIEW_LOG_LINES, PreviewTarget,
    is_preview_permission,
};

use navak_core::model::{SessionId, Timestamp};
use navak_core::outbox::{
    MAX_OUTBOX_TEXT_BYTES, NewOutboxEntry, OutboxActor, OutboxEntry, OutboxFailure, OutboxLimit,
    OutboxLogRecord, OutboxMcp, OutboxMcpCall, OutboxResult, OutboxShell, OutboxState, OutboxStep,
    TextSource, check_text, is_outbox_key, next_state,
};
use rusqlite::{OptionalExtension as _, Row, TransactionBehavior, params};

use crate::db::Db;
use crate::error::{Error, Result};

/// Most entries one listing returns.
pub const MAX_OUTBOX_LISTED: usize = 200;

/// Most bytes of text, recipient and translation one listing returns; past it the page
/// ends early and says where to go on.
pub const MAX_OUTBOX_PAGE_BYTES: usize = 4 * 1024 * 1024;

const TABLES: &str = r"
CREATE TABLE IF NOT EXISTS outbox (
    -- Insertion order: pages go newest first by it.
    seq             INTEGER PRIMARY KEY,
    id              TEXT NOT NULL UNIQUE,
    session_id      TEXT NOT NULL,
    class           TEXT NOT NULL,
    recipient       TEXT NOT NULL,
    body            TEXT NOT NULL,
    source          TEXT NOT NULL,
    translation     TEXT,
    -- The same action put in again finds the first entry.
    idempotency_key TEXT NOT NULL UNIQUE,
    state           TEXT NOT NULL,
    edited          INTEGER NOT NULL DEFAULT 0,
    failure         TEXT,
    created_at      INTEGER NOT NULL,
    decided_at      INTEGER,
    finished_at     INTEGER
);
CREATE INDEX IF NOT EXISTS outbox_state ON outbox(state, seq);
CREATE INDEX IF NOT EXISTS outbox_pending_time ON outbox(created_at, seq) WHERE state='pending';
CREATE INDEX IF NOT EXISTS outbox_session ON outbox(session_id, seq);
CREATE TABLE IF NOT EXISTS outbox_log (
    id           INTEGER PRIMARY KEY,
    entry_seq    INTEGER NOT NULL REFERENCES outbox(seq) ON DELETE CASCADE,
    at           INTEGER NOT NULL,
    actor        TEXT NOT NULL,
    step         TEXT NOT NULL,
    from_state   TEXT,
    to_state     TEXT NOT NULL,
    -- The client's id of the decision: the same decision sent again is found here.
    operation_id TEXT,
    telegram_user_id INTEGER
);
CREATE INDEX IF NOT EXISTS outbox_log_entry ON outbox_log(entry_seq, id);
-- Where a held push goes, as the engine read it when the push was held (or last shown):
-- the engine sends it only while the repository still says the same. Opaque to the store.
CREATE TABLE IF NOT EXISTS outbox_push_pin (
    entry_seq INTEGER PRIMARY KEY REFERENCES outbox(seq) ON DELETE CASCADE,
    pin       TEXT NOT NULL
);
-- The files a held command sends, as the engine read them when it was held: the engine runs
-- it only while they are the same. Opaque to the store.
CREATE TABLE IF NOT EXISTS outbox_payload_pin (
    entry_seq INTEGER PRIMARY KEY REFERENCES outbox(seq) ON DELETE CASCADE,
    pin       TEXT NOT NULL
);
";

/// Columns added after the tables first shipped (protocol 1.22): added to an older
/// table when missing. An older engine ignores them: it names its columns.
///
/// `shell` is the shell a command was written for (`OutboxShell`), `result` what came of
/// carrying the entry out (`OutboxResult` as JSON). The `mcp_*` columns (protocol 1.29) hold
/// a call of an MCP tool: server, tool, the arguments as they are sent (unmasked; never on
/// the wire) and the fingerprint of the tool when the call was held.
const ADDED_COLUMNS: [(&str, &str); 8] = [
    ("cwd", "ALTER TABLE outbox ADD COLUMN cwd TEXT"),
    (
        "revision",
        "ALTER TABLE outbox ADD COLUMN revision INTEGER NOT NULL DEFAULT 0",
    ),
    ("shell", "ALTER TABLE outbox ADD COLUMN shell TEXT"),
    ("result", "ALTER TABLE outbox ADD COLUMN result TEXT"),
    (
        "mcp_server",
        "ALTER TABLE outbox ADD COLUMN mcp_server TEXT",
    ),
    ("mcp_tool", "ALTER TABLE outbox ADD COLUMN mcp_tool TEXT"),
    (
        "mcp_arguments",
        "ALTER TABLE outbox ADD COLUMN mcp_arguments TEXT",
    ),
    (
        "mcp_fingerprint",
        "ALTER TABLE outbox ADD COLUMN mcp_fingerprint TEXT",
    ),
];

/// How a held call of an MCP tool finds an earlier entry of the same call.
///
/// Every key of such a call starts with `prefix` (the session and a digest of the server,
/// the tool and the arguments, see [`mcp_call_digest`]) followed by `:` and the time it was
/// held. An earlier entry with the prefix is the same call when it is still open (waiting,
/// approved, being sent), or when it was held at `since` or later, whatever became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpDedupe {
    /// The key up to the time.
    pub prefix: String,
    /// The start of the window in which a finished entry still counts (Unix ms).
    pub since: Timestamp,
}

/// A digest of one call of an MCP tool: the server, the tool and the arguments in
/// canonical form ([`navak_core::outbox::canonical_json`]). 32 hex characters.
pub fn mcp_call_digest(server: &str, tool: &str, canonical_arguments: &str) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    // Lengths first, so no two different triples run together into one text.
    for part in [server, tool, canonical_arguments] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Creates the tables when they are missing; see the module's documentation.
pub(crate) fn ensure_tables(conn: &rusqlite::Connection) -> Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    tx.execute_batch(TABLES)?;
    let present: Vec<String> = {
        let mut statement = tx.prepare("SELECT name FROM pragma_table_info('outbox')")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (column, add) in ADDED_COLUMNS {
        if !present.iter().any(|name| name == column) {
            tx.execute_batch(add)?;
        }
    }
    let has_sender: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('outbox_log') WHERE name='telegram_user_id')",
        [],
        |row| row.get(0),
    )?;
    if !has_sender {
        tx.execute_batch("ALTER TABLE outbox_log ADD COLUMN telegram_user_id INTEGER")?;
    }
    tx.commit()?;
    Ok(())
}

/// Which entries a listing returns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutboxFilter {
    /// Only entries in this state.
    pub state: Option<OutboxState>,
    /// Only entries of this session.
    pub session_id: Option<SessionId>,
    /// Only entries older than this cursor ([`OutboxRows::next_before`]).
    pub before: Option<i64>,
    /// Most entries; at most [`MAX_OUTBOX_LISTED`].
    pub limit: usize,
}

/// A page of entries, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutboxRows {
    /// The entries.
    pub entries: Vec<OutboxEntry>,
    /// The cursor of the next page; none when this page is the last.
    pub next_before: Option<i64>,
}

/// A step asked of one entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxChange {
    /// The entry.
    pub id: String,
    /// The step.
    pub step: OutboxStep,
    /// Who takes it.
    pub actor: OutboxActor,
    /// When (Unix ms).
    pub at: Timestamp,
    /// The client's id of this decision; the same id again returns the entry as it is
    /// instead of failing.
    pub operation_id: Option<String>,
    /// Why, for [`OutboxStep::Fail`].
    pub failure: Option<OutboxFailure>,
    /// The revision the decision was made on ([`OutboxEntry::revision`]); an entry
    /// edited since is refused with [`Error::OutboxRevision`]. A person's approval without
    /// it is refused with [`Error::OutboxRevisionRequired`]; for other steps `None` checks
    /// nothing.
    pub expected_revision: Option<u32>,
    /// What came of carrying the entry out, written with [`OutboxStep::Sent`] or
    /// [`OutboxStep::Fail`] in the same transaction as the new state.
    pub result: Option<OutboxResult>,
}

/// What a step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stepped {
    /// The entry after the step.
    pub entry: OutboxEntry,
    /// The step had been taken before under the same operation id; nothing changed now.
    pub already_done: bool,
}

const COLUMNS: &str = "seq, id, session_id, class, recipient, body, source, translation,
    idempotency_key, state, edited, failure, created_at, decided_at, finished_at, cwd, revision,
    result, mcp_server, mcp_tool";
/// Index of the first column after [`COLUMNS`].
const AFTER_COLUMNS: usize = 20;

fn entry_from_row(row: &Row<'_>) -> rusqlite::Result<(i64, OutboxEntry)> {
    let source: String = row.get(6)?;
    let state: String = row.get(9)?;
    let failure: Option<String> = row.get(11)?;
    let result: Option<String> = row.get(17)?;
    let mcp_server: Option<String> = row.get(18)?;
    let mcp_tool: Option<String> = row.get(19)?;
    let mcp = match (mcp_server, mcp_tool) {
        (Some(server), Some(tool)) => Some(OutboxMcp { server, tool }),
        _ => None,
    };
    // A result this build cannot read (a later engine's shape) is left out rather than
    // making the whole entry unreadable.
    let result = result.and_then(|text| serde_json::from_str::<OutboxResult>(&text).ok());
    Ok((
        row.get(0)?,
        OutboxEntry {
            id: row.get(1)?,
            session_id: SessionId(row.get(2)?),
            class: row.get(3)?,
            recipient: row.get(4)?,
            text: row.get(5)?,
            source: TextSource::parse(&source),
            translation: row.get(7)?,
            idempotency_key: row.get(8)?,
            state: OutboxState::parse(&state),
            edited: row.get(10)?,
            failure: failure.as_deref().map(OutboxFailure::parse),
            created_at: row.get(12)?,
            decided_at: row.get(13)?,
            finished_at: row.get(14)?,
            cwd: row.get(15)?,
            revision: row.get(16)?,
            result,
            mcp,
        },
    ))
}

pub(crate) fn read_entry(conn: &rusqlite::Connection, id: &str) -> Result<(i64, OutboxEntry)> {
    conn.prepare_cached(&format!("SELECT {COLUMNS} FROM outbox WHERE id = ?1"))?
        .query_row([id], entry_from_row)
        .optional()?
        .ok_or_else(|| Error::OutboxNotFound(id.to_owned()))
}

fn log_step(
    conn: &rusqlite::Connection,
    seq: i64,
    change: (&OutboxChange, Option<OutboxState>, OutboxState),
) -> Result<()> {
    let (change, from, to) = change;
    conn.prepare_cached(
        "INSERT INTO outbox_log (entry_seq, at, actor, step, from_state, to_state, operation_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        seq,
        change.at,
        change.actor.as_str(),
        change.step.as_str(),
        from.map(OutboxState::as_str),
        to.as_str(),
        change.operation_id,
    ])?;
    Ok(())
}

/// The arguments of an MCP call: a JSON object, at most the text limit.
fn check_arguments(arguments: &str) -> Result<()> {
    if arguments.len() > MAX_OUTBOX_TEXT_BYTES {
        return Err(Error::OutboxInvalid(OutboxLimit::TextTooLarge));
    }
    match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(serde_json::Value::Object(_)) => Ok(()),
        _ => Err(Error::OutboxInvalid(OutboxLimit::BadArguments)),
    }
}

/// Whether an existing entry is the same action as `new`. The recipient is left out: it is
/// read from the text and the folder, and the engine may read it anew (a push's target is
/// read again on every hold), so the same request asked again still finds its entry.
fn same_action(found: &OutboxEntry, new: &NewOutboxEntry) -> bool {
    found.session_id == new.session_id
        && found.class == new.class
        && found.source == new.source
        && found.cwd == new.cwd
        // An entry the owner edited no longer has the agent's text; the key still
        // names it.
        && (found.edited || (found.text == new.text && found.translation == new.translation))
}

impl Db {
    /// Puts an action in the outbox, waiting for a decision. The same idempotency key
    /// again returns the first entry and `false`; nothing new is created.
    ///
    /// # Errors
    /// [`Error::OutboxInvalid`] for an entry over a limit, [`Error::SessionNotFound`],
    /// [`Error::OutboxKeyReused`] when the key already names a different action, or a
    /// database error.
    pub fn enqueue_outbox(&mut self, new: &NewOutboxEntry) -> Result<(OutboxEntry, bool)> {
        self.enqueue_outbox_with_shell(new, None)
    }

    /// As [`Db::enqueue_outbox`], for a command line written for `shell`: the entry
    /// keeps the shell, and the same key with another shell names a different action.
    ///
    /// # Errors
    /// As [`Db::enqueue_outbox`].
    pub fn enqueue_outbox_with_shell(
        &mut self,
        new: &NewOutboxEntry,
        shell: Option<OutboxShell>,
    ) -> Result<(OutboxEntry, bool)> {
        new.check().map_err(Error::OutboxInvalid)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let held = Self::enqueue_in(&tx, new, shell)?;
        if !held.1
            && held.0.class == ARTIFACT_PUBLISH_CLASS
            && artifact_publish::has_target(&tx, &held.0.id)?
        {
            return Err(Error::OutboxKeyReused);
        }
        tx.commit()?;
        Ok(held)
    }

    fn enqueue_in(
        tx: &rusqlite::Transaction<'_>,
        new: &NewOutboxEntry,
        shell: Option<OutboxShell>,
    ) -> Result<(OutboxEntry, bool)> {
        let found = tx
            .prepare_cached(&format!(
                "SELECT {COLUMNS}, shell FROM outbox WHERE idempotency_key = ?1"
            ))?
            .query_row([&new.idempotency_key], |row| {
                let shell: Option<String> = row.get(AFTER_COLUMNS)?;
                Ok((entry_from_row(row)?, shell))
            })
            .optional()?;
        if let Some(((_, found), found_shell)) = found {
            let same_shell = found_shell.as_deref() == shell.map(OutboxShell::as_str);
            return if same_shell && same_action(&found, new) {
                Ok((found, false))
            } else {
                Err(Error::OutboxKeyReused)
            };
        }
        let exists: bool = tx
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?1)")?
            .query_row([new.session_id.as_str()], |row| row.get(0))?;
        if !exists {
            return Err(Error::SessionNotFound(new.session_id.clone()));
        }
        let id = uuid::Uuid::new_v4().to_string();
        tx.prepare_cached(
            "INSERT INTO outbox (id, session_id, class, recipient, body, source, translation,
                 idempotency_key, state, created_at, cwd, shell)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9, ?10, ?11)",
        )?
        .execute(params![
            id,
            new.session_id.as_str(),
            new.class,
            new.recipient,
            new.text,
            new.source.as_str(),
            new.translation,
            new.idempotency_key,
            new.created_at,
            new.cwd,
            shell.map(OutboxShell::as_str),
        ])?;
        let seq = tx.last_insert_rowid();
        let change = OutboxChange {
            id: id.clone(),
            step: OutboxStep::Create,
            actor: OutboxActor::Engine,
            at: new.created_at,
            operation_id: None,
            failure: None,
            expected_revision: None,
            result: None,
        };
        log_step(tx, seq, (&change, None, OutboxState::Pending))?;
        let (_, entry) = read_entry(tx, &id)?;
        Ok((entry, true))
    }

    /// Enqueues a reply, pins its route and links the approved revision before publishing its card.
    /// A concurrently changed reply returns none and rolls the entire hold back.
    ///
    /// # Errors
    /// As [`Db::enqueue_outbox`].
    pub fn hold_reply(
        &mut self,
        new: &NewOutboxEntry,
        reply: &crate::StoredReply,
        previous: &str,
        pin: Option<(u32, &str)>,
    ) -> Result<Option<(OutboxEntry, bool)>> {
        new.check().map_err(Error::OutboxInvalid)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let held = Self::enqueue_in(&tx, new, None)?;
        if held.0.recipient != new.recipient
            || tx.execute(
                "UPDATE reply_runs SET outbox_id = ?1, data = ?2, updated_at = ?3
             WHERE id = ?4 AND data = ?5 AND session_id = ?6",
                params![
                    held.0.id,
                    reply.data,
                    reply.updated_at,
                    reply.id,
                    previous,
                    new.session_id.as_str()
                ],
            )? != 1
        {
            return Ok(None);
        }
        if let Some((revision, pin)) = pin {
            tx.execute(
                "INSERT INTO reply_route_pins (reply_id, revision, pin) VALUES (?1, ?2, ?3)
                 ON CONFLICT(reply_id, revision) DO NOTHING",
                params![reply.id, revision, pin],
            )?;
            let matches: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM reply_route_pins WHERE reply_id = ?1 AND revision = ?2 AND pin = ?3)",
                params![reply.id, revision, pin], |row| row.get(0),
            )?;
            if !matches {
                return Ok(None);
            }
        }
        tx.commit()?;
        Ok(Some(held))
    }

    /// One entry.
    ///
    /// # Errors
    /// [`Error::OutboxNotFound`] or a database error.
    pub fn outbox_entry(&self, id: &str) -> Result<OutboxEntry> {
        Ok(read_entry(&self.conn, id)?.1)
    }

    /// Committed high-water mark of the outbox journal; zero for a new database.
    ///
    /// # Errors
    /// A database error.
    pub fn outbox_log_cursor(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(id), 0) FROM outbox_log", [], |r| {
                r.get(0)
            })?)
    }

    /// Pending phone metadata, without recipient, command, arguments or idempotency key.
    pub fn phone_pending_outbox(
        &self,
        since: i64,
        before: (i64, i64),
        limit: u32,
    ) -> Result<Vec<(u64, SessionId, i64)>> {
        // Separate ranges let SQLite seek by seq even inside a large timestamp tie.
        let mut stmt = self.conn.prepare_cached(
            "SELECT seq, session_id, created_at FROM outbox INDEXED BY outbox_pending_time
             WHERE state='pending' AND created_at=?2 AND created_at>=?1 AND seq<?3
             UNION ALL
             SELECT seq, session_id, created_at FROM outbox INDEXED BY outbox_pending_time
             WHERE state='pending' AND created_at>=?1 AND created_at<?2
             ORDER BY created_at DESC,seq DESC LIMIT ?4",
        )?;
        Ok(stmt
            .query_map(params![since, before.0, before.1, limit.min(64)], |r| {
                Ok((r.get(0)?, SessionId(r.get(1)?), r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Up to 32 current steps in journal order for entries created after this subscription began.
    /// Earlier revisions of an entry and changes to pre-existing entries never appear.
    ///
    /// # Errors
    /// A database error.
    pub fn outbox_notice_steps(
        &self,
        linked_after: i64,
        after: i64,
        through: i64,
    ) -> Result<Vec<(i64, String, OutboxStep)>> {
        let mut rows = self.conn.prepare_cached(
            "SELECT l.id, e.id, l.step FROM outbox_log l JOIN outbox e ON e.seq=l.entry_seq
             WHERE l.id>?2 AND l.id<=?3
               AND NOT EXISTS (SELECT 1 FROM outbox_log old WHERE old.entry_seq=l.entry_seq AND old.id<=?1)
               AND NOT EXISTS (SELECT 1 FROM outbox_log newer WHERE newer.entry_seq=l.entry_seq AND newer.id>l.id)
             ORDER BY l.id LIMIT 32",
        )?;
        Ok(rows
            .query_map(params![linked_after, after, through], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    OutboxStep::parse(&r.get::<_, String>(2)?),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Latest journal sequence and revision of a still-pending entry. Repinning an
    /// entry can advance its revision without a corresponding journal step.
    ///
    /// # Errors
    /// A database error.
    pub fn pending_outbox_notice_version(&self, id: &str) -> Result<Option<(i64, u32)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT l.id, e.revision FROM outbox e JOIN outbox_log l ON l.entry_seq=e.seq
             WHERE e.id=?1 AND e.state='pending' ORDER BY l.id DESC LIMIT 1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// The shell a command entry was written for; none when the entry did not say.
    ///
    /// # Errors
    /// [`Error::OutboxNotFound`] or a database error.
    pub fn outbox_shell(&self, id: &str) -> Result<Option<OutboxShell>> {
        let shell: Option<Option<String>> = self
            .conn
            .prepare_cached("SELECT shell FROM outbox WHERE id = ?1")?
            .query_row([id], |row| row.get(0))
            .optional()?;
        match shell {
            Some(shell) => Ok(shell.as_deref().map(OutboxShell::parse)),
            None => Err(Error::OutboxNotFound(id.to_owned())),
        }
    }

    /// Puts a held call of an MCP tool in the outbox, unless the same call is there already
    /// ([`McpDedupe`]): then that entry comes back with `false`, whatever state it is in,
    /// and nothing new is created. The lookup and the insert are one transaction.
    ///
    /// `new.idempotency_key` must start with `dedupe.prefix` and `:`.
    ///
    /// # Errors
    /// As [`Db::enqueue_outbox`]; [`Error::OutboxInvalid`] also for arguments that are not
    /// a JSON object or are longer than the text limit, or a key outside the prefix.
    pub fn enqueue_mcp_outbox(
        &mut self,
        new: &NewOutboxEntry,
        call: &OutboxMcpCall,
        dedupe: &McpDedupe,
    ) -> Result<(OutboxEntry, bool)> {
        new.check().map_err(Error::OutboxInvalid)?;
        check_arguments(&call.arguments)?;
        let low = format!("{}:", dedupe.prefix);
        let high = format!("{};", dedupe.prefix);
        if !new.idempotency_key.starts_with(&low) || !is_outbox_key(&dedupe.prefix) {
            return Err(Error::OutboxInvalid(OutboxLimit::BadKey));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // `:` sorts right before `;`: the range is every key that starts with the prefix
        // and `:`, read through the key's own index.
        let found = tx
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM outbox
                  WHERE idempotency_key > ?1 AND idempotency_key < ?2
                    AND (state IN ('pending', 'approved', 'sending') OR created_at >= ?3)
                  ORDER BY seq DESC LIMIT 1"
            ))?
            .query_row(params![low, high, dedupe.since], entry_from_row)
            .optional()?;
        if let Some((_, found)) = found {
            return Ok((found, false));
        }
        let exists: bool = tx
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?1)")?
            .query_row([new.session_id.as_str()], |row| row.get(0))?;
        if !exists {
            return Err(Error::SessionNotFound(new.session_id.clone()));
        }
        let taken: bool = tx
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM outbox WHERE idempotency_key = ?1)")?
            .query_row([&new.idempotency_key], |row| row.get(0))?;
        if taken {
            // Only an entry outside the window can hold this very key: another call.
            return Err(Error::OutboxKeyReused);
        }
        let id = uuid::Uuid::new_v4().to_string();
        tx.prepare_cached(
            "INSERT INTO outbox (id, session_id, class, recipient, body, source, translation,
                 idempotency_key, state, created_at, cwd, mcp_server, mcp_tool, mcp_arguments,
                 mcp_fingerprint)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'pending', ?9, ?10, ?11, ?12, ?13, ?14)",
        )?
        .execute(params![
            id,
            new.session_id.as_str(),
            new.class,
            new.recipient,
            new.text,
            new.source.as_str(),
            new.translation,
            new.idempotency_key,
            new.created_at,
            new.cwd,
            call.server,
            call.tool,
            call.arguments,
            call.fingerprint,
        ])?;
        let seq = tx.last_insert_rowid();
        let change = OutboxChange {
            id: id.clone(),
            step: OutboxStep::Create,
            actor: OutboxActor::Engine,
            at: new.created_at,
            operation_id: None,
            failure: None,
            expected_revision: None,
            result: None,
        };
        log_step(&tx, seq, (&change, None, OutboxState::Pending))?;
        let (_, entry) = read_entry(&tx, &id)?;
        tx.commit()?;
        Ok((entry, true))
    }

    /// The MCP call an entry holds, as it is sent; none for an entry that is not one.
    ///
    /// # Errors
    /// [`Error::OutboxNotFound`] or a database error.
    pub fn outbox_mcp_call(&self, id: &str) -> Result<Option<OutboxMcpCall>> {
        type Row = (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let row: Option<Row> = self
            .conn
            .prepare_cached(
                "SELECT mcp_server, mcp_tool, mcp_arguments, mcp_fingerprint
                   FROM outbox WHERE id = ?1",
            )?
            .query_row([id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?;
        match row {
            None => Err(Error::OutboxNotFound(id.to_owned())),
            Some((Some(server), Some(tool), Some(arguments), fingerprint)) => {
                Ok(Some(OutboxMcpCall {
                    server,
                    tool,
                    arguments,
                    fingerprint,
                }))
            }
            Some(_) => Ok(None),
        }
    }

    /// The ids of every entry in `state`, oldest first.
    ///
    /// # Errors
    /// A database error.
    pub fn outbox_ids_in(&self, state: OutboxState) -> Result<Vec<String>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT id FROM outbox WHERE state = ?1 ORDER BY seq")?;
        let rows = statement.query_map([state.as_str()], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Approved actions consumed by the sender at startup. A local preview stays approved
    /// until the owner separately chooses to start it.
    ///
    /// # Errors
    /// A database error.
    pub fn outbox_ids_to_send(&self) -> Result<Vec<String>> {
        let mut query = self.conn.prepare_cached(
            "SELECT id FROM outbox WHERE state='approved' AND class NOT IN (?1,?2) ORDER BY seq",
        )?;
        let rows = query.query_map([PREVIEW_LAUNCH_CLASS, PREVIEW_LOG_CLASS], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The log of one entry, oldest step first.
    ///
    /// # Errors
    /// [`Error::OutboxNotFound`] or a database error.
    pub fn outbox_log(&self, id: &str) -> Result<Vec<OutboxLogRecord>> {
        let (seq, _) = read_entry(&self.conn, id)?;
        let mut statement = self.conn.prepare_cached(
            "SELECT at, actor, step, from_state, to_state, telegram_user_id FROM outbox_log
              WHERE entry_seq = ?1 ORDER BY id",
        )?;
        let rows = statement.query_map([seq], |row| {
            let actor: String = row.get(1)?;
            let step: String = row.get(2)?;
            let from: Option<String> = row.get(3)?;
            let to: String = row.get(4)?;
            Ok(OutboxLogRecord {
                at: row.get(0)?,
                actor: OutboxActor::parse(&actor),
                telegram_user_id: row.get(5)?,
                step: OutboxStep::parse(&step),
                from: from.as_deref().map(OutboxState::parse),
                to: OutboxState::parse(&to),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// A page of entries, newest first. The page also ends early once it holds
    /// [`MAX_OUTBOX_PAGE_BYTES`] of text; [`OutboxRows::next_before`] goes on from there.
    ///
    /// # Errors
    /// A database error.
    pub fn outbox_entries(&self, filter: &OutboxFilter) -> Result<OutboxRows> {
        let limit = filter.limit.clamp(1, MAX_OUTBOX_LISTED);
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM outbox
              WHERE (?1 IS NULL OR state = ?1)
                AND (?2 IS NULL OR session_id = ?2)
                AND (?3 IS NULL OR seq < ?3)
              ORDER BY seq DESC
              LIMIT ?4"
        ))?;
        let mut rows = statement.query(params![
            filter.state.map(OutboxState::as_str),
            filter.session_id.as_ref().map(SessionId::as_str),
            filter.before,
            // One more than the page, to know whether another page follows.
            i64::try_from(limit + 1).unwrap_or(i64::MAX),
        ])?;
        let mut page = OutboxRows::default();
        let mut bytes = 0usize;
        let mut last_seq = None;
        while let Some(row) = rows.next()? {
            let (seq, entry) = entry_from_row(row)?;
            let size = entry.text.len()
                + entry.recipient.len()
                + entry.translation.as_ref().map_or(0, String::len)
                + 256;
            let full = page.entries.len() >= limit
                || (!page.entries.is_empty() && bytes + size > MAX_OUTBOX_PAGE_BYTES);
            if full {
                page.next_before = last_seq;
                break;
            }
            bytes += size;
            last_seq = Some(seq);
            page.entries.push(entry);
        }
        Ok(page)
    }

    /// Takes one step of one entry, if its state allows it; see the module's
    /// documentation for why two callers at once give one winner.
    ///
    /// # Errors
    /// [`Error::OutboxNotFound`]; [`Error::OutboxTransition`] when the state does not
    /// allow the step (approving twice, approving a rejected entry, sending twice);
    /// [`Error::OutboxOperationReused`] when the operation id already names another
    /// step of the entry; [`Error::OutboxInvalid`] for a malformed operation id; or a
    /// database error.
    pub fn outbox_step(&mut self, change: &OutboxChange) -> Result<Stepped> {
        if change.step == OutboxStep::Retry {
            // A retry has its own entry point: it needs the person's word on what may
            // have left already.
            return Err(Error::OutboxTransition {
                id: change.id.clone(),
                from: OutboxState::Other,
                step: change.step,
            });
        }
        self.step_checked(change, |_| Ok(()))
    }

    /// A person's retry of a failed entry: `failed → approved`, logged as `retry` with the
    /// operation id. The failure, the result and the end time of the failed attempt are
    /// cleared, so the entry reads like a fresh approval; the log keeps that it failed.
    ///
    /// An entry whose failure says the action may have left already
    /// ([`OutboxFailure::may_have_left`]) is retried only with `may_have_left_ok`: the
    /// person said they know it may have gone. Checked in the same transaction as the
    /// state, so the failure read is the one retried.
    ///
    /// # Errors
    /// As [`Self::outbox_step`]; [`Error::OutboxRetryUnconfirmed`] without the person's
    /// word where it is needed (nothing changes, nothing is logged).
    pub fn retry_outbox(
        &mut self,
        change: &OutboxChange,
        may_have_left_ok: bool,
    ) -> Result<Stepped> {
        if change.step != OutboxStep::Retry || change.operation_id.is_none() {
            // Only a person retries, and a person's press always carries an operation id:
            // without one a repeated press could carry the entry out twice.
            return Err(Error::OutboxTransition {
                id: change.id.clone(),
                from: OutboxState::Other,
                step: change.step,
            });
        }
        self.step_checked(change, |entry| {
            // An entry without a recorded failure is not known to be harmless: in doubt,
            // it counts as possibly gone.
            let may_have_left = entry.failure.is_none_or(OutboxFailure::may_have_left);
            if entry.state == OutboxState::Failed && may_have_left && !may_have_left_ok {
                return Err(Error::OutboxRetryUnconfirmed {
                    id: entry.id.clone(),
                    failure: entry.failure.unwrap_or(OutboxFailure::Other),
                });
            }
            Ok(())
        })
    }

    fn step_checked(
        &mut self,
        change: &OutboxChange,
        check: impl FnOnce(&OutboxEntry) -> Result<()>,
    ) -> Result<Stepped> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stepped = Self::step_in(&tx, change, false, check)?;
        tx.commit()?;
        Ok(stepped)
    }

    pub(crate) fn step_in(
        tx: &rusqlite::Transaction<'_>,
        change: &OutboxChange,
        desktop_preview: bool,
        check: impl FnOnce(&OutboxEntry) -> Result<()>,
    ) -> Result<Stepped> {
        if change.actor == OutboxActor::Telegram
            || matches!(
                change.step,
                OutboxStep::Edit | OutboxStep::Create | OutboxStep::Postpone
            )
        {
            // Telegram decisions verify the linked account and write its id in their
            // own transaction. Edits and creation also have dedicated entry points.
            return Err(Error::OutboxTransition {
                id: change.id.clone(),
                from: OutboxState::Other,
                step: change.step,
            });
        }
        let (seq, entry) = read_entry(tx, &change.id)?;
        // Check before deduplication: a replay of a desktop operation is still a
        // desktop-only operation. Preview grants are never sends or generic retries.
        if is_preview_permission(&entry.class)
            && !matches!(change.step, OutboxStep::Reject | OutboxStep::Expire)
            && !(desktop_preview && change.step == OutboxStep::Approve)
        {
            return Err(Error::OutboxTransition {
                id: entry.id,
                from: entry.state,
                step: change.step,
            });
        }
        if let Some(done) = earlier_operation(tx, seq, change)? {
            return if done == change.step {
                Ok(Stepped {
                    entry,
                    already_done: true,
                })
            } else {
                Err(Error::OutboxOperationReused)
            };
        }
        check(&entry)?;
        // A person's approval without the revision it was made on could approve a text
        // edited after the person saw it.
        // A retry of a push whose target changed sends it to the new target: it is an
        // approval of that target, and names the revision it was made on as one.
        let approves = change.step == OutboxStep::Approve
            || (change.step == OutboxStep::Retry
                && entry.failure == Some(OutboxFailure::TargetChanged));
        if approves && change.actor == OutboxActor::Owner && change.expected_revision.is_none() {
            return Err(Error::OutboxRevisionRequired(change.id.clone()));
        }
        if let Some(expected) = change.expected_revision
            && expected != entry.revision
        {
            return Err(Error::OutboxRevision {
                id: change.id.clone(),
                expected,
                found: entry.revision,
            });
        }
        let from = entry.state;
        let to = next_state(from, change.step).map_err(|e| Error::OutboxTransition {
            id: change.id.clone(),
            from: e.from,
            step: e.step,
        })?;
        let decided = matches!(
            change.step,
            OutboxStep::Approve | OutboxStep::Reject | OutboxStep::Expire | OutboxStep::Retry
        );
        // A retry starts a new attempt: what the failed one left is in the log, not here.
        let fresh_attempt = change.step == OutboxStep::Retry;
        let finished = matches!(
            to,
            OutboxState::Sent | OutboxState::Failed | OutboxState::Rejected | OutboxState::Expired
        );
        let failure = (change.step == OutboxStep::Fail)
            .then(|| change.failure.unwrap_or(OutboxFailure::SendFailed));
        // Only the end of a send carries a result.
        let result = match (&change.result, change.step) {
            (Some(result), OutboxStep::Sent | OutboxStep::Fail) => {
                Some(serde_json::to_string(result).map_err(|e| Error::Encode(e.to_string()))?)
            }
            _ => None,
        };
        let changed = tx
            .prepare_cached(
                "UPDATE outbox
                    SET state = ?1,
                        decided_at = CASE WHEN ?2 THEN ?3 ELSE decided_at END,
                        finished_at = CASE WHEN ?9 THEN NULL
                                           WHEN ?4 THEN ?3 ELSE finished_at END,
                        failure = CASE WHEN ?9 THEN NULL ELSE COALESCE(?5, failure) END,
                        result = CASE WHEN ?9 THEN NULL ELSE COALESCE(?8, result) END
                  WHERE seq = ?6 AND state = ?7",
            )?
            .execute(params![
                to.as_str(),
                decided,
                change.at,
                finished,
                failure.map(OutboxFailure::as_str),
                seq,
                from.as_str(),
                result,
                fresh_attempt,
            ])?;
        if changed != 1 {
            return Err(Error::OutboxTransition {
                id: change.id.clone(),
                from,
                step: change.step,
            });
        }
        log_step(tx, seq, (change, Some(from), to))?;
        if from == OutboxState::Sending && entry.class == ARTIFACT_PUBLISH_CLASS {
            crate::sessions::finish_import_merge(tx, &entry.session_id)?;
        }
        let (_, entry) = read_entry(tx, &change.id)?;
        Ok(Stepped {
            entry,
            already_done: false,
        })
    }

    /// Replaces the text (and the translation, which belonged to the old text) of an
    /// entry that still waits, marks it edited and counts one more revision.
    ///
    /// # Errors
    /// [`Error::OutboxNotFound`]; [`Error::OutboxTransition`] when the entry no longer
    /// waits; [`Error::OutboxInvalid`] for an empty or too long text; or a database
    /// error.
    pub fn edit_outbox(
        &mut self,
        id: &str,
        text: &str,
        translation: Option<&str>,
        at: Timestamp,
    ) -> Result<OutboxEntry> {
        self.edit_entry(id, text, translation, None, at)
    }

    /// As [`Db::edit_outbox`] for an entry that is a call of an MCP tool: `text` is what is
    /// shown (the arguments with secrets masked), `arguments` what is sent, and
    /// `recipient` the masked addressee shown for these arguments. All three change together.
    ///
    /// # Errors
    /// As [`Db::edit_outbox`]; [`Error::OutboxInvalid`] when the entry is not such a call,
    /// or for arguments that are not a JSON object or are too long.
    pub fn edit_mcp_outbox(
        &mut self,
        id: &str,
        text: &str,
        arguments: &str,
        recipient: &str,
        at: Timestamp,
    ) -> Result<OutboxEntry> {
        check_arguments(arguments)?;
        if recipient.len() > navak_core::outbox::MAX_OUTBOX_RECIPIENT_BYTES {
            return Err(Error::OutboxInvalid(OutboxLimit::RecipientTooLarge));
        }
        self.edit_entry(id, text, None, Some((arguments, recipient)), at)
    }

    fn edit_entry(
        &mut self,
        id: &str,
        text: &str,
        translation: Option<&str>,
        mcp: Option<(&str, &str)>,
        at: Timestamp,
    ) -> Result<OutboxEntry> {
        check_text(text, translation).map_err(Error::OutboxInvalid)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (seq, entry) = read_entry(&tx, id)?;
        if entry.class == ARTIFACT_PUBLISH_CLASS && artifact_publish::has_target(&tx, id)? {
            return Err(Error::ArtifactPublicationMismatch);
        }
        // The text of an MCP call is only its view: a change of it alone would show one
        // thing and send another.
        if entry.mcp.is_some() != mcp.is_some() {
            return Err(Error::OutboxInvalid(OutboxLimit::BadArguments));
        }
        let to =
            next_state(entry.state, OutboxStep::Edit).map_err(|e| Error::OutboxTransition {
                id: id.to_owned(),
                from: e.from,
                step: e.step,
            })?;
        let changed = tx
            .prepare_cached(
                "UPDATE outbox SET body = ?1, translation = ?2, edited = 1, state = ?3,
                        revision = revision + 1,
                        mcp_arguments = COALESCE(?6, mcp_arguments), recipient = COALESCE(?7, recipient)
                  WHERE seq = ?4 AND state = ?5",
            )?
            .execute(params![
                text,
                translation,
                to.as_str(),
                seq,
                entry.state.as_str(),
                mcp.map(|(arguments, _)| arguments),
                mcp.map(|(_, recipient)| recipient),
            ])?;
        if changed != 1 {
            return Err(Error::OutboxTransition {
                id: id.to_owned(),
                from: entry.state,
                step: OutboxStep::Edit,
            });
        }
        let change = OutboxChange {
            id: id.to_owned(),
            step: OutboxStep::Edit,
            actor: OutboxActor::Owner,
            at,
            operation_id: None,
            failure: None,
            expected_revision: None,
            result: None,
        };
        // A crash before the engine installs the newly resolved pin must leave this
        // revision without a destination, not with the previous command's destination.
        if entry.class == "git_push" {
            tx.execute("DELETE FROM outbox_push_pin WHERE entry_seq=?1", [seq])?;
        }
        log_step(&tx, seq, (&change, Some(entry.state), to))?;
        let (_, entry) = read_entry(&tx, id)?;
        tx.commit()?;
        Ok(entry)
    }

    /// Where a held push goes, as the engine recorded it ([`Db::pin_outbox_push`]); none
    /// when nothing was recorded.
    ///
    /// # Errors
    /// [`Error::OutboxNotFound`] or a database error.
    pub fn outbox_push_pin(&self, id: &str) -> Result<Option<String>> {
        let (seq, _) = read_entry(&self.conn, id)?;
        Ok(self
            .conn
            .prepare_cached("SELECT pin FROM outbox_push_pin WHERE entry_seq = ?1")?
            .query_row([seq], |row| row.get(0))
            .optional()?)
    }

    /// Records where a held push goes (`pin`, the engine's own text) and, with it in the same
    /// transaction, what the entry shows as its recipient, so the card never shows one target
    /// while the engine checks against another. A pin recorded before is replaced. For a
    /// pin read anew by the engine, see [`Db::repin_outbox_push`].
    ///
    /// # Errors
    /// [`Error::OutboxNotFound`]; [`Error::OutboxInvalid`] for a recipient over the limit; or
    /// a database error.
    pub fn pin_outbox_push(&mut self, id: &str, pin: &str, recipient: &str) -> Result<OutboxEntry> {
        self.record_pin(PinTable::Push, id, pin, recipient, false, None)
    }

    /// Installs the pin resolved for this exact command revision. Another connection
    /// may have edited the command after it was enqueued or edited by this caller.
    pub fn pin_outbox_push_revision(
        &mut self,
        id: &str,
        revision: u32,
        pin: &str,
        recipient: &str,
    ) -> Result<OutboxEntry> {
        self.record_pin(PinTable::Push, id, pin, recipient, false, Some(revision))
    }

    /// The files a held command sends, as the engine recorded them
    /// ([`Db::pin_outbox_payload`]); none when nothing was recorded.
    ///
    /// # Errors
    /// [`Error::OutboxNotFound`] or a database error.
    pub fn outbox_payload_pin(&self, id: &str) -> Result<Option<String>> {
        let (seq, _) = read_entry(&self.conn, id)?;
        Ok(self
            .conn
            .prepare_cached("SELECT pin FROM outbox_payload_pin WHERE entry_seq = ?1")?
            .query_row([seq], |row| row.get(0))
            .optional()?)
    }

    /// Records the files a held command sends (`pin`, the engine's own text) with what the
    /// entry shows as its recipient, in one transaction, as [`Db::pin_outbox_push`] does;
    /// with `new_revision` the entry's revision goes up, as for a push read anew.
    ///
    /// # Errors
    /// As [`Db::pin_outbox_push`].
    pub fn pin_outbox_payload(
        &mut self,
        id: &str,
        pin: &str,
        recipient: &str,
        new_revision: bool,
    ) -> Result<OutboxEntry> {
        self.record_pin(PinTable::Payload, id, pin, recipient, new_revision, None)
    }

    /// As [`Db::pin_outbox_push`] for a target the engine read anew (the repository changed
    /// since the card was shown): the entry's revision goes up as well, so a decision made on
    /// the card as it was shown before does not apply to the new target.
    ///
    /// # Errors
    /// As [`Db::pin_outbox_push`].
    pub fn repin_outbox_push(
        &mut self,
        id: &str,
        pin: &str,
        recipient: &str,
    ) -> Result<OutboxEntry> {
        self.record_pin(PinTable::Push, id, pin, recipient, true, None)
    }

    fn record_pin(
        &mut self,
        table: PinTable,
        id: &str,
        pin: &str,
        recipient: &str,
        new_revision: bool,
        expected_revision: Option<u32>,
    ) -> Result<OutboxEntry> {
        if recipient.len() > navak_core::outbox::MAX_OUTBOX_RECIPIENT_BYTES {
            return Err(Error::OutboxInvalid(OutboxLimit::RecipientTooLarge));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (seq, entry) = read_entry(&tx, id)?;
        if entry.class == ARTIFACT_PUBLISH_CLASS && artifact_publish::has_target(&tx, id)? {
            return Err(Error::ArtifactPublicationMismatch);
        }
        if let Some(expected) = expected_revision
            && expected != entry.revision
        {
            return Err(Error::OutboxRevision {
                id: id.to_owned(),
                expected,
                found: entry.revision,
            });
        }
        // Replacing an already displayed target invalidates its buttons even when
        // a second initial writer supplied the replacement.
        let new_revision = new_revision
            || (matches!(table, PinTable::Push)
                && tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM outbox_push_pin WHERE entry_seq=?1 AND pin<>?2)",
                    params![seq, pin],
                    |r| r.get::<_, bool>(0),
                )?);
        let insert = match table {
            PinTable::Push => {
                "INSERT INTO outbox_push_pin (entry_seq, pin) VALUES (?1, ?2)
                 ON CONFLICT(entry_seq) DO UPDATE SET pin = excluded.pin"
            }
            PinTable::Payload => {
                "INSERT INTO outbox_payload_pin (entry_seq, pin) VALUES (?1, ?2)
                 ON CONFLICT(entry_seq) DO UPDATE SET pin = excluded.pin"
            }
        };
        tx.prepare_cached(insert)?.execute(params![seq, pin])?;
        tx.prepare_cached(
            "UPDATE outbox SET recipient = ?1, revision = revision + ?3 WHERE seq = ?2",
        )?
        .execute(params![recipient, seq, i64::from(new_revision)])?;
        let (_, entry) = read_entry(&tx, id)?;
        tx.commit()?;
        Ok(entry)
    }

    /// At engine start, finishes acknowledged reply sends and fails other in-flight entries
    /// as interrupted. Returns the interrupted entries.
    ///
    /// # Errors
    /// A database error.
    pub fn recover_outbox(&mut self, at: Timestamp) -> Result<Vec<OutboxEntry>> {
        // Reply delivery persists the acknowledged message id before reading its thread.
        // A stop during that read leaves a known send, never an interrupted write to retry.
        let acknowledged = {
            let mut statement = self.conn.prepare(
                "SELECT o.id FROM outbox o JOIN reply_runs r ON r.outbox_id = o.id
                 WHERE o.state = 'sending' AND o.class NOT IN (?1,?2) AND json_valid(r.data) AND json_valid(o.result)
                 AND json_extract(r.data, '$.sent_id') = json_extract(o.result, '$.sent_id')",
            )?;
            statement
                .query_map([PREVIEW_LAUNCH_CLASS, PREVIEW_LOG_CLASS], |row| {
                    row.get::<_, String>(0)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for id in acknowledged {
            self.outbox_step(&OutboxChange {
                id,
                step: OutboxStep::Sent,
                actor: OutboxActor::Engine,
                at,
                operation_id: None,
                failure: None,
                expected_revision: None,
                result: None,
            })?;
        }
        self.step_all(OutboxState::Sending, None, OutboxStep::Fail, at)
    }

    /// Every entry that waits since before `before` expires.
    ///
    /// # Errors
    /// A database error.
    pub fn expire_outbox(&mut self, before: Timestamp, at: Timestamp) -> Result<Vec<OutboxEntry>> {
        self.step_all(OutboxState::Pending, Some(before), OutboxStep::Expire, at)
    }

    fn step_all(
        &mut self,
        state: OutboxState,
        created_before: Option<Timestamp>,
        step: OutboxStep,
        at: Timestamp,
    ) -> Result<Vec<OutboxEntry>> {
        let ids: Vec<String> = {
            let mut statement = self.conn.prepare_cached(
                "SELECT id FROM outbox WHERE state = ?1 AND (?2 IS NULL OR created_at < ?2)
                  ORDER BY seq",
            )?;
            let rows =
                statement.query_map(params![state.as_str(), created_before], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut changed = Vec::with_capacity(ids.len());
        for id in ids {
            let change = OutboxChange {
                id,
                step,
                actor: OutboxActor::Engine,
                at,
                operation_id: None,
                failure: (step == OutboxStep::Fail).then_some(OutboxFailure::Interrupted),
                expected_revision: None,
                result: None,
            };
            match self.outbox_step(&change) {
                Ok(stepped) => changed.push(stepped.entry),
                // Moved on between the read and the step: nothing to do for it.
                Err(Error::OutboxTransition { .. } | Error::OutboxNotFound(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(changed)
    }
}

/// The step an operation id was already used for on this entry, if any.
fn earlier_operation(
    conn: &rusqlite::Connection,
    seq: i64,
    change: &OutboxChange,
) -> Result<Option<OutboxStep>> {
    let Some(operation) = &change.operation_id else {
        return Ok(None);
    };
    if !is_outbox_key(operation) {
        return Err(Error::OutboxInvalid(
            navak_core::outbox::OutboxLimit::BadKey,
        ));
    }
    let step: Option<String> = conn
        .prepare_cached(
            "SELECT step FROM outbox_log WHERE entry_seq = ?1 AND operation_id = ?2 LIMIT 1",
        )?
        .query_row(params![seq, operation], |row| row.get(0))
        .optional()?;
    Ok(step.as_deref().map(OutboxStep::parse))
}

/// Which pin a record goes to.
#[derive(Debug, Clone, Copy)]
enum PinTable {
    /// Where a held push goes.
    Push,
    /// The files a held command sends.
    Payload,
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use navak_core::outbox::OutboxLimit;

    use super::*;
    use crate::sessions::tests::new_session;

    fn db_with_session() -> (Db, SessionId) {
        let mut db = Db::open_in_memory().unwrap();
        let session = db.create_session(&new_session(r"C:\p")).unwrap();
        (db, session.id)
    }

    #[test]
    fn adding_telegram_audit_preserves_existing_outbox_history() {
        let (mut db, session) = db_with_session();
        let (entry, _) = db.enqueue_outbox(&new_entry(&session, "legacy")).unwrap();
        db.conn
            .execute_batch("ALTER TABLE outbox_log DROP COLUMN telegram_user_id")
            .unwrap();
        ensure_tables(&db.conn).unwrap();
        ensure_tables(&db.conn).unwrap();
        let log = db.outbox_log(&entry.id).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].actor, OutboxActor::Engine);
        assert_eq!(log[0].telegram_user_id, None);
    }

    fn new_entry(session: &SessionId, key: &str) -> NewOutboxEntry {
        NewOutboxEntry {
            session_id: session.clone(),
            class: "git_push".to_owned(),
            recipient: "origin".to_owned(),
            text: "git push origin main".to_owned(),
            source: TextSource::Agent,
            translation: None,
            idempotency_key: key.to_owned(),
            cwd: Some(r"C:\p".to_owned()),
            created_at: 100,
        }
    }

    fn change(id: &str, step: OutboxStep, operation: Option<&str>) -> OutboxChange {
        OutboxChange {
            id: id.to_owned(),
            step,
            actor: OutboxActor::Owner,
            at: 200,
            operation_id: operation.map(str::to_owned),
            failure: None,
            // An owner's approval always names the revision it was made on.
            expected_revision: (step == OutboxStep::Approve).then_some(0),
            result: None,
        }
    }

    #[test]
    fn an_entry_should_go_from_pending_to_sent_with_every_step_logged() {
        let (mut db, session) = db_with_session();
        let (entry, created) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        assert!(created);
        assert_eq!(entry.state, OutboxState::Pending);

        let approved = db
            .outbox_step(&change(&entry.id, OutboxStep::Approve, Some("op1")))
            .unwrap();
        let mut send = change(&entry.id, OutboxStep::Send, None);
        send.actor = OutboxActor::Engine;
        db.outbox_step(&send).unwrap();
        let mut sent = change(&entry.id, OutboxStep::Sent, None);
        sent.actor = OutboxActor::Engine;
        sent.at = 300;
        let done = db.outbox_step(&sent).unwrap().entry;

        assert_eq!(approved.entry.state, OutboxState::Approved);
        assert_eq!(approved.entry.decided_at, Some(200));
        assert_eq!(
            (done.state, done.finished_at, done.failure),
            (OutboxState::Sent, Some(300), None)
        );
        let log = db.outbox_log(&entry.id).unwrap();
        let steps: Vec<_> = log
            .iter()
            .map(|r| (r.actor, r.step, r.from, r.to))
            .collect();
        assert_eq!(
            steps,
            [
                (
                    OutboxActor::Engine,
                    OutboxStep::Create,
                    None,
                    OutboxState::Pending
                ),
                (
                    OutboxActor::Owner,
                    OutboxStep::Approve,
                    Some(OutboxState::Pending),
                    OutboxState::Approved
                ),
                (
                    OutboxActor::Engine,
                    OutboxStep::Send,
                    Some(OutboxState::Approved),
                    OutboxState::Sending
                ),
                (
                    OutboxActor::Engine,
                    OutboxStep::Sent,
                    Some(OutboxState::Sending),
                    OutboxState::Sent
                ),
            ]
        );
    }

    #[test]
    fn the_same_key_again_should_return_the_first_entry() {
        let (mut db, session) = db_with_session();
        let (first, _) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();

        let (again, created) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();

        assert!(!created);
        assert_eq!(again, first);
        let all = db
            .outbox_entries(&OutboxFilter {
                limit: 10,
                ..OutboxFilter::default()
            })
            .unwrap();
        assert_eq!(all.entries.len(), 1);
    }

    #[test]
    fn the_same_key_for_another_action_should_be_refused() {
        let (mut db, session) = db_with_session();
        db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        let mut other = new_entry(&session, "k1");
        other.text = "git push upstream main".to_owned();

        let result = db.enqueue_outbox(&other);

        assert!(matches!(result, Err(Error::OutboxKeyReused)), "{result:?}");
    }

    #[test]
    fn the_same_request_held_again_should_find_its_entry_whatever_it_shows_now() {
        let (mut db, session) = db_with_session();
        let (first, _) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        let first = db
            .pin_outbox_push(&first.id, "pin-a", "origin → main 1111")
            .unwrap();
        // The same request again, after a new commit: the target reads differently now.
        let mut again = new_entry(&session, "k1");
        again.recipient = "origin → main 2222".to_owned();

        let (found, created) = db.enqueue_outbox(&again).unwrap();

        assert!(!created);
        assert_eq!(found, first);
    }

    #[test]
    fn an_unknown_session_should_be_refused() {
        let mut db = Db::open_in_memory().unwrap();
        let result = db.enqueue_outbox(&new_entry(&SessionId("nope".to_owned()), "k1"));
        assert!(
            matches!(result, Err(Error::SessionNotFound(_))),
            "{result:?}"
        );
    }

    #[test]
    fn approving_twice_should_fail_unless_it_is_the_same_operation() {
        let (mut db, session) = db_with_session();
        let (entry, _) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        db.outbox_step(&change(&entry.id, OutboxStep::Approve, Some("op1")))
            .unwrap();

        let repeated = db
            .outbox_step(&change(&entry.id, OutboxStep::Approve, Some("op1")))
            .unwrap();
        let second = db.outbox_step(&change(&entry.id, OutboxStep::Approve, Some("op2")));
        let reused = db.outbox_step(&change(&entry.id, OutboxStep::Reject, Some("op1")));

        assert!(repeated.already_done);
        assert_eq!(repeated.entry.state, OutboxState::Approved);
        assert!(
            matches!(
                second,
                Err(Error::OutboxTransition {
                    from: OutboxState::Approved,
                    step: OutboxStep::Approve,
                    ..
                })
            ),
            "{second:?}"
        );
        assert!(
            matches!(reused, Err(Error::OutboxOperationReused)),
            "{reused:?}"
        );
        assert_eq!(db.outbox_log(&entry.id).unwrap().len(), 2);
    }

    #[test]
    fn approving_after_a_rejection_should_fail() {
        let (mut db, session) = db_with_session();
        let (entry, _) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        db.outbox_step(&change(&entry.id, OutboxStep::Reject, Some("op1")))
            .unwrap();

        let result = db.outbox_step(&change(&entry.id, OutboxStep::Approve, Some("op2")));

        assert!(
            matches!(
                result,
                Err(Error::OutboxTransition {
                    from: OutboxState::Rejected,
                    ..
                })
            ),
            "{result:?}"
        );
        let entry = db.outbox_entry(&entry.id).unwrap();
        assert_eq!(
            (entry.state, entry.decided_at, entry.finished_at),
            (OutboxState::Rejected, Some(200), Some(200))
        );
    }

    #[test]
    fn two_connections_starting_the_send_at_once_should_give_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let id = {
            let mut db = Db::open(&path).unwrap();
            let session = db.create_session(&new_session(r"C:\p")).unwrap();
            let (entry, _) = db.enqueue_outbox(&new_entry(&session.id, "k1")).unwrap();
            db.outbox_step(&change(&entry.id, OutboxStep::Approve, Some("op1")))
                .unwrap();
            entry.id
        };
        let barrier = Arc::new(Barrier::new(2));
        #[expect(
            clippy::needless_collect,
            reason = "every thread must start before the first join"
        )]
        let racers: Vec<_> = (0..2)
            .map(|_| {
                let path = path.clone();
                let id = id.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let mut db = Db::open(&path).unwrap();
                    barrier.wait();
                    let mut send = change(&id, OutboxStep::Send, None);
                    send.actor = OutboxActor::Engine;
                    db.outbox_step(&send).map(|s| s.entry.state)
                })
            })
            .collect();
        let results: Vec<_> = racers.into_iter().map(|t| t.join().unwrap()).collect();

        let won = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(won, 1, "{results:?}");
        assert!(results.iter().any(|r| matches!(
            r,
            Err(Error::OutboxTransition {
                from: OutboxState::Sending,
                step: OutboxStep::Send,
                ..
            })
        )));
        let db = Db::open(&path).unwrap();
        let sends = db
            .outbox_log(&id)
            .unwrap()
            .iter()
            .filter(|r| r.step == OutboxStep::Send)
            .count();
        assert_eq!(sends, 1);
    }

    #[test]
    fn two_connections_approving_at_once_should_give_one_winner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let id = {
            let mut db = Db::open(&path).unwrap();
            let session = db.create_session(&new_session(r"C:\p")).unwrap();
            db.enqueue_outbox(&new_entry(&session.id, "k1"))
                .unwrap()
                .0
                .id
        };
        let barrier = Arc::new(Barrier::new(2));
        #[expect(
            clippy::needless_collect,
            reason = "every thread must start before the first join"
        )]
        let racers: Vec<_> = ["op-a", "op-b"]
            .into_iter()
            .map(|op| {
                let path = path.clone();
                let id = id.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let mut db = Db::open(&path).unwrap();
                    barrier.wait();
                    db.outbox_step(&change(&id, OutboxStep::Approve, Some(op)))
                        .map(|s| s.already_done)
                })
            })
            .collect();
        let results: Vec<_> = racers.into_iter().map(|t| t.join().unwrap()).collect();

        assert_eq!(
            results.iter().filter(|r| matches!(r, Ok(false))).count(),
            1,
            "{results:?}"
        );
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(Error::OutboxTransition { .. })))
                .count(),
            1,
            "{results:?}"
        );
    }

    #[test]
    fn an_entry_left_sending_should_fail_as_interrupted_at_start_and_never_send_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let (sending, approved) = {
            let mut db = Db::open(&path).unwrap();
            let session = db.create_session(&new_session(r"C:\p")).unwrap();
            let one = db.enqueue_outbox(&new_entry(&session.id, "k1")).unwrap().0;
            let two = db.enqueue_outbox(&new_entry(&session.id, "k2")).unwrap().0;
            for id in [&one.id, &two.id] {
                db.outbox_step(&change(id, OutboxStep::Approve, None))
                    .unwrap();
            }
            db.outbox_step(&change(&one.id, OutboxStep::Send, None))
                .unwrap();
            (one.id, two.id)
            // The engine dies here, between the mark and the send.
        };

        let mut db = Db::open(&path).unwrap();
        let recovered = db.recover_outbox(500).unwrap();

        assert_eq!(recovered.len(), 1);
        let entry = db.outbox_entry(&sending).unwrap();
        assert_eq!(
            (entry.state, entry.failure, entry.finished_at),
            (
                OutboxState::Failed,
                Some(OutboxFailure::Interrupted),
                Some(500)
            )
        );
        let again = db.outbox_step(&change(&sending, OutboxStep::Send, None));
        assert!(matches!(again, Err(Error::OutboxTransition { .. })));
        // An approved entry that was not being sent stays approved.
        assert_eq!(
            db.outbox_entry(&approved).unwrap().state,
            OutboxState::Approved
        );
        assert!(db.recover_outbox(600).unwrap().is_empty());
    }

    #[test]
    fn an_edit_should_be_kept_only_while_the_entry_waits() {
        let (mut db, session) = db_with_session();
        let mut new = new_entry(&session, "k1");
        new.translation = Some("перевод".to_owned());
        let (entry, _) = db.enqueue_outbox(&new).unwrap();

        let edited = db
            .edit_outbox(&entry.id, "git push origin fix", None, 150)
            .unwrap();
        db.outbox_step(&change(&entry.id, OutboxStep::Reject, None))
            .unwrap();
        let late = db.edit_outbox(&entry.id, "other", None, 250);
        let empty = {
            let (other, _) = db.enqueue_outbox(&new_entry(&session, "k2")).unwrap();
            db.edit_outbox(&other.id, "", None, 250)
        };

        assert_eq!(
            (edited.text.as_str(), edited.edited, edited.translation),
            ("git push origin fix", true, None)
        );
        assert!(
            matches!(late, Err(Error::OutboxTransition { .. })),
            "{late:?}"
        );
        assert!(
            matches!(empty, Err(Error::OutboxInvalid(OutboxLimit::EmptyText))),
            "{empty:?}"
        );
        let steps: Vec<_> = db
            .outbox_log(&entry.id)
            .unwrap()
            .iter()
            .map(|r| r.step)
            .collect();
        assert_eq!(
            steps,
            [OutboxStep::Create, OutboxStep::Edit, OutboxStep::Reject]
        );
        // The engine puts the same action in again: the owner's edit is what stays.
        let (again, created) = db.enqueue_outbox(&new).unwrap();
        assert!(!created);
        assert_eq!(again.text, "git push origin fix");
    }

    #[test]
    fn waiting_entries_older_than_the_limit_should_expire() {
        let (mut db, session) = db_with_session();
        let old = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap().0;
        let mut fresh = new_entry(&session, "k2");
        fresh.created_at = 1_000;
        let fresh = db.enqueue_outbox(&fresh).unwrap().0;

        let expired = db.expire_outbox(500, 2_000).unwrap();

        assert_eq!(
            expired.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            [old.id.as_str()]
        );
        assert_eq!(
            db.outbox_entry(&old.id).unwrap().state,
            OutboxState::Expired
        );
        assert_eq!(
            db.outbox_entry(&fresh.id).unwrap().state,
            OutboxState::Pending
        );
    }

    #[test]
    fn listing_should_filter_and_page_newest_first() {
        let (mut db, session) = db_with_session();
        let other = db.create_session(&new_session(r"C:\q")).unwrap().id;
        let mut ids = Vec::new();
        for n in 0..5 {
            let owner = if n == 4 { &other } else { &session };
            ids.push(
                db.enqueue_outbox(&new_entry(owner, &format!("k{n}")))
                    .unwrap()
                    .0
                    .id,
            );
        }
        db.outbox_step(&change(&ids[0], OutboxStep::Reject, None))
            .unwrap();

        let first = db
            .outbox_entries(&OutboxFilter {
                state: Some(OutboxState::Pending),
                session_id: Some(session.clone()),
                before: None,
                limit: 2,
            })
            .unwrap();
        let second = db
            .outbox_entries(&OutboxFilter {
                state: Some(OutboxState::Pending),
                session_id: Some(session),
                before: first.next_before,
                limit: 2,
            })
            .unwrap();

        let names = |rows: &OutboxRows| {
            rows.entries
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&first), [ids[3].clone(), ids[2].clone()]);
        assert!(first.next_before.is_some());
        assert_eq!(names(&second), [ids[1].clone()]);
        assert_eq!(second.next_before, None);
    }

    #[test]
    fn a_page_should_end_early_when_the_texts_are_large() {
        let (mut db, session) = db_with_session();
        for n in 0..20 {
            let mut entry = new_entry(&session, &format!("k{n}"));
            entry.text = "x".repeat(navak_core::outbox::MAX_OUTBOX_TEXT_BYTES);
            db.enqueue_outbox(&entry).unwrap();
        }

        let page = db
            .outbox_entries(&OutboxFilter {
                limit: 200,
                ..OutboxFilter::default()
            })
            .unwrap();

        let bytes: usize = page.entries.iter().map(|e| e.text.len()).sum();
        assert!(bytes <= MAX_OUTBOX_PAGE_BYTES, "{bytes}");
        assert!(page.entries.len() < 20);
        assert!(page.next_before.is_some());
    }

    #[test]
    fn errors_should_not_carry_the_text_or_the_recipient() {
        let (mut db, session) = db_with_session();
        let mut new = new_entry(&session, "k1");
        new.text = "secret-text".to_owned();
        new.recipient = "secret-recipient".to_owned();
        let (entry, _) = db.enqueue_outbox(&new).unwrap();
        db.outbox_step(&change(&entry.id, OutboxStep::Reject, None))
            .unwrap();
        let mut reused = new.clone();
        reused.text = "secret-other".to_owned();

        let errors = [
            db.enqueue_outbox(&reused).unwrap_err(),
            db.outbox_step(&change(&entry.id, OutboxStep::Approve, None))
                .unwrap_err(),
            db.edit_outbox(&entry.id, "secret-new", None, 1)
                .unwrap_err(),
        ];

        for err in errors {
            let shown = format!("{err} {err:?}");
            assert!(!shown.contains("secret"), "{shown}");
        }
    }

    #[test]
    fn a_push_pin_should_be_kept_with_the_recipient_it_shows_and_replaced_whole() {
        let (mut db, session) = db_with_session();
        let (entry, _) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        assert_eq!(db.outbox_push_pin(&entry.id).unwrap(), None);

        let first = db
            .pin_outbox_push(&entry.id, "pin-a", "origin → a")
            .unwrap();
        let second = db
            .repin_outbox_push(&entry.id, "pin-b", "origin → b")
            .unwrap();

        assert_eq!(first.recipient, "origin → a");
        assert_eq!(second.recipient, "origin → b");
        assert_eq!(
            (entry.revision, first.revision, second.revision),
            (0, 0, 1),
            "the pin of the entry as held is no change; a target read anew is"
        );
        assert_eq!(
            db.outbox_push_pin(&entry.id).unwrap().as_deref(),
            Some("pin-b")
        );
        assert!(matches!(
            db.pin_outbox_push("nope", "x", "y"),
            Err(Error::OutboxNotFound(_))
        ));
        assert!(matches!(
            db.pin_outbox_push(&entry.id, "x", &"y".repeat(5000)),
            Err(Error::OutboxInvalid(OutboxLimit::RecipientTooLarge))
        ));
    }

    #[test]
    fn an_owner_approval_that_names_no_revision_should_be_refused() {
        let (mut db, session) = db_with_session();
        let (entry, _) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        let mut blind = change(&entry.id, OutboxStep::Approve, Some("op1"));
        blind.expected_revision = None;

        let refused = db.outbox_step(&blind).unwrap_err();

        assert!(
            matches!(refused, Error::OutboxRevisionRequired(_)),
            "{refused:?}"
        );
        assert_eq!(
            db.outbox_entry(&entry.id).unwrap().state,
            OutboxState::Pending
        );
        assert_eq!(db.outbox_log(&entry.id).unwrap().len(), 1);
    }

    #[test]
    fn an_edit_should_count_a_revision_and_a_decision_on_an_older_one_should_be_refused() {
        let (mut db, session) = db_with_session();
        let (entry, _) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        assert_eq!((entry.revision, entry.cwd.as_deref()), (0, Some(r"C:\p")));

        let edited = db
            .edit_outbox(&entry.id, "git push origin fix", None, 150)
            .unwrap();
        let mut stale = change(&entry.id, OutboxStep::Approve, Some("op1"));
        stale.expected_revision = Some(0);
        let refused = db.outbox_step(&stale).unwrap_err();
        let mut current = change(&entry.id, OutboxStep::Approve, Some("op2"));
        current.expected_revision = Some(1);
        let approved = db.outbox_step(&current).unwrap();

        assert_eq!(edited.revision, 1);
        assert!(
            matches!(
                refused,
                Error::OutboxRevision {
                    expected: 0,
                    found: 1,
                    ..
                }
            ),
            "{refused:?}"
        );
        assert_eq!(approved.entry.state, OutboxState::Approved);
        // The refused decision left no trace in the log.
        assert_eq!(db.outbox_log(&entry.id).unwrap().len(), 3);
    }

    #[test]
    fn the_shell_should_be_kept_and_another_shell_for_the_same_key_refused() {
        let (mut db, session) = db_with_session();
        let (entry, _) = db
            .enqueue_outbox_with_shell(&new_entry(&session, "k1"), Some(OutboxShell::PowerShell))
            .unwrap();
        let plain = db.enqueue_outbox(&new_entry(&session, "k2")).unwrap().0;

        let again = db
            .enqueue_outbox_with_shell(&new_entry(&session, "k1"), Some(OutboxShell::PowerShell))
            .unwrap();
        let other =
            db.enqueue_outbox_with_shell(&new_entry(&session, "k1"), Some(OutboxShell::Posix));

        assert_eq!(
            db.outbox_shell(&entry.id).unwrap(),
            Some(OutboxShell::PowerShell)
        );
        assert_eq!(db.outbox_shell(&plain.id).unwrap(), None);
        assert!(!again.1);
        assert!(matches!(other, Err(Error::OutboxKeyReused)), "{other:?}");
        assert!(matches!(
            db.outbox_shell("nope"),
            Err(Error::OutboxNotFound(_))
        ));
    }

    #[test]
    fn the_end_of_a_send_should_keep_its_result_and_approved_ids_should_be_listed() {
        let (mut db, session) = db_with_session();
        let (entry, _) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        let (waiting, _) = db.enqueue_outbox(&new_entry(&session, "k2")).unwrap();
        db.outbox_step(&change(&entry.id, OutboxStep::Approve, None))
            .unwrap();
        assert_eq!(
            db.outbox_ids_in(OutboxState::Approved).unwrap(),
            std::slice::from_ref(&entry.id)
        );
        db.outbox_step(&change(&entry.id, OutboxStep::Send, None))
            .unwrap();
        let result = OutboxResult {
            revision: 0,
            started_at: 210,
            duration_ms: 40,
            exit_code: Some(0),
            output_tail: "To origin\n   abc..def  main -> main\n".to_owned(),
            output_cut: false,
            check: navak_core::outbox::OutboxCheck::RemoteMatches,
            sent_id: None,
        };
        let mut sent = change(&entry.id, OutboxStep::Sent, None);
        sent.result = Some(result.clone());

        let done = db.outbox_step(&sent).unwrap().entry;

        assert_eq!(done.result.as_ref(), Some(&result));
        assert_eq!(db.outbox_entry(&entry.id).unwrap().result, Some(result));
        assert_eq!(db.outbox_entry(&waiting.id).unwrap().result, None);
        assert!(db.outbox_ids_in(OutboxState::Approved).unwrap().is_empty());
    }

    #[test]
    fn a_table_of_the_first_shape_should_get_the_new_columns_and_keep_its_entries() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        // The table as protocol 1.21 created it: no `cwd`, no `revision`.
        conn.execute_batch(
            "CREATE TABLE outbox (seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
                 session_id TEXT NOT NULL, class TEXT NOT NULL, recipient TEXT NOT NULL,
                 body TEXT NOT NULL, source TEXT NOT NULL, translation TEXT,
                 idempotency_key TEXT NOT NULL UNIQUE, state TEXT NOT NULL,
                 edited INTEGER NOT NULL DEFAULT 0, failure TEXT, created_at INTEGER NOT NULL,
                 decided_at INTEGER, finished_at INTEGER);
             INSERT INTO outbox (id, session_id, class, recipient, body, source,
                 idempotency_key, state, created_at)
             VALUES ('o1', 's1', 'git_push', 'origin', 'git push', 'agent', 'k1', 'pending', 1);",
        )
        .unwrap();

        ensure_tables(&conn).unwrap();
        ensure_tables(&conn).unwrap();

        let (_, entry) = read_entry(&conn, "o1").unwrap();
        assert_eq!((entry.cwd, entry.revision, entry.result), (None, 0, None));
    }

    /// An entry carried to `failed` with `failure` and a result.
    fn failed_entry(db: &mut Db, session: &SessionId, key: &str, failure: OutboxFailure) -> String {
        let (entry, _) = db.enqueue_outbox(&new_entry(session, key)).unwrap();
        db.outbox_step(&change(&entry.id, OutboxStep::Approve, Some("approve")))
            .unwrap();
        let mut send = change(&entry.id, OutboxStep::Send, None);
        send.actor = OutboxActor::Engine;
        db.outbox_step(&send).unwrap();
        let mut fail = change(&entry.id, OutboxStep::Fail, None);
        fail.actor = OutboxActor::Engine;
        fail.failure = Some(failure);
        fail.at = 300;
        fail.result = Some(OutboxResult {
            revision: 0,
            started_at: 250,
            duration_ms: 50,
            exit_code: Some(1),
            output_tail: "tail".to_owned(),
            output_cut: false,
            check: navak_core::outbox::OutboxCheck::NotChecked,
            sent_id: None,
        });
        db.outbox_step(&fail).unwrap();
        entry.id
    }

    fn retry(id: &str, operation: &str) -> OutboxChange {
        let mut retry = change(id, OutboxStep::Retry, Some(operation));
        retry.at = 400;
        retry
    }

    #[test]
    fn a_retry_should_approve_the_failed_entry_again_and_log_it() {
        let (mut db, session) = db_with_session();
        let id = failed_entry(&mut db, &session, "k1", OutboxFailure::ClassChanged);

        let retried = db.retry_outbox(&retry(&id, "r1"), false).unwrap();

        let entry = retried.entry;
        assert!(!retried.already_done);
        assert_eq!(
            (entry.state, entry.failure, entry.result, entry.finished_at),
            (OutboxState::Approved, None, None, None)
        );
        assert_eq!(entry.decided_at, Some(400));
        let last = db.outbox_log(&id).unwrap().pop().unwrap();
        assert_eq!(
            (last.actor, last.step, last.from, last.to),
            (
                OutboxActor::Owner,
                OutboxStep::Retry,
                Some(OutboxState::Failed),
                OutboxState::Approved
            )
        );
        assert_eq!(db.outbox_ids_in(OutboxState::Approved).unwrap(), [id]);
    }

    #[test]
    fn a_retry_of_what_may_have_left_should_need_the_confirmation() {
        let (mut db, session) = db_with_session();
        let id = failed_entry(&mut db, &session, "k1", OutboxFailure::NotVerified);
        let log_before = db.outbox_log(&id).unwrap().len();

        let refused = db.retry_outbox(&retry(&id, "r1"), false).unwrap_err();
        let entry = db.outbox_entry(&id).unwrap();
        let confirmed = db.retry_outbox(&retry(&id, "r2"), true).unwrap();

        assert!(
            matches!(
                refused,
                Error::OutboxRetryUnconfirmed {
                    failure: OutboxFailure::NotVerified,
                    ..
                }
            ),
            "{refused:?}"
        );
        assert_eq!(
            (entry.state, entry.failure),
            (OutboxState::Failed, Some(OutboxFailure::NotVerified))
        );
        assert_eq!(confirmed.entry.state, OutboxState::Approved);
        assert_eq!(db.outbox_log(&id).unwrap().len(), log_before + 1);
    }

    #[test]
    fn the_same_retry_twice_should_change_nothing_and_another_should_conflict() {
        let (mut db, session) = db_with_session();
        let id = failed_entry(&mut db, &session, "k1", OutboxFailure::SendFailed);

        let first = db.retry_outbox(&retry(&id, "r1"), true).unwrap();
        let again = db.retry_outbox(&retry(&id, "r1"), true).unwrap();
        let other = db.retry_outbox(&retry(&id, "r2"), true).unwrap_err();
        let reused = db.retry_outbox(&retry(&id, "approve"), true).unwrap_err();

        assert!(!first.already_done);
        assert!(again.already_done);
        assert!(matches!(
            other,
            Error::OutboxTransition {
                from: OutboxState::Approved,
                ..
            }
        ));
        assert!(matches!(reused, Error::OutboxOperationReused));
        let retries = db
            .outbox_log(&id)
            .unwrap()
            .iter()
            .filter(|r| r.step == OutboxStep::Retry)
            .count();
        assert_eq!(retries, 1);
    }

    #[test]
    fn a_sent_or_waiting_entry_should_not_be_retried_nor_a_retry_taken_as_a_step() {
        let (mut db, session) = db_with_session();
        let (waiting, _) = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap();
        let (sent, _) = db.enqueue_outbox(&new_entry(&session, "k2")).unwrap();
        db.outbox_step(&change(&sent.id, OutboxStep::Approve, Some("a")))
            .unwrap();
        for step in [OutboxStep::Send, OutboxStep::Sent] {
            let mut change = change(&sent.id, step, None);
            change.actor = OutboxActor::Engine;
            db.outbox_step(&change).unwrap();
        }
        let failed = failed_entry(&mut db, &session, "k3", OutboxFailure::ClassChanged);

        let on_sent = db.retry_outbox(&retry(&sent.id, "r1"), true).unwrap_err();
        let on_waiting = db
            .retry_outbox(&retry(&waiting.id, "r1"), true)
            .unwrap_err();
        let as_step = db.outbox_step(&retry(&failed, "r1")).unwrap_err();
        let without_operation = db
            .retry_outbox(&change(&failed, OutboxStep::Retry, None), true)
            .unwrap_err();

        assert!(matches!(
            on_sent,
            Error::OutboxTransition {
                from: OutboxState::Sent,
                ..
            }
        ));
        assert!(matches!(
            on_waiting,
            Error::OutboxTransition {
                from: OutboxState::Pending,
                ..
            }
        ));
        assert!(matches!(as_step, Error::OutboxTransition { .. }));
        assert!(matches!(without_operation, Error::OutboxTransition { .. }));
        assert_eq!(db.outbox_entry(&failed).unwrap().state, OutboxState::Failed);
    }

    fn mcp_entry(session: &SessionId, prefix: &str, at: Timestamp) -> NewOutboxEntry {
        NewOutboxEntry {
            session_id: session.clone(),
            class: "message".to_owned(),
            recipient: "to: ‹secret: known-secret›".to_owned(),
            text: "{\n  \"to\": \"a@b.c\"\n}".to_owned(),
            source: TextSource::Agent,
            translation: None,
            idempotency_key: format!("{prefix}:{at}"),
            cwd: None,
            created_at: at,
        }
    }

    fn mcp_call() -> OutboxMcpCall {
        OutboxMcpCall {
            server: "mail".to_owned(),
            tool: "send_message".to_owned(),
            arguments: r#"{"to":"a@b.c","token":"raw-secret"}"#.to_owned(),
            fingerprint: Some("f1".to_owned()),
        }
    }

    #[test]
    fn an_mcp_call_should_keep_its_raw_arguments_out_of_the_entry_and_show_its_server() {
        let (mut db, session) = db_with_session();
        let dedupe = McpDedupe {
            prefix: "mcp:s:abc".to_owned(),
            since: 0,
        };

        let (entry, created) = db
            .enqueue_mcp_outbox(&mcp_entry(&session, "mcp:s:abc", 100), &mcp_call(), &dedupe)
            .unwrap();

        assert!(created);
        assert_eq!(
            entry.mcp,
            Some(OutboxMcp {
                server: "mail".to_owned(),
                tool: "send_message".to_owned()
            })
        );
        assert!(!format!("{entry:?}").contains("raw-secret"));
        assert!(
            !serde_json::to_string(&entry)
                .unwrap()
                .contains("raw-secret")
        );
        assert_eq!(db.outbox_mcp_call(&entry.id).unwrap(), Some(mcp_call()));
        let command = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap().0;
        assert_eq!(db.outbox_mcp_call(&command.id).unwrap(), None);
        assert_eq!(command.mcp, None);
    }

    #[test]
    fn the_same_mcp_call_should_find_its_open_entry_at_any_age_and_a_finished_one_in_the_window() {
        let (mut db, session) = db_with_session();
        let prefix = "mcp:s:abc";
        let (first, _) = db
            .enqueue_mcp_outbox(
                &mcp_entry(&session, prefix, 100),
                &mcp_call(),
                &McpDedupe {
                    prefix: prefix.to_owned(),
                    since: 0,
                },
            )
            .unwrap();

        // Long after, while it still waits: the same entry.
        let late = McpDedupe {
            prefix: prefix.to_owned(),
            since: 10_000,
        };
        let (again, created) = db
            .enqueue_mcp_outbox(&mcp_entry(&session, prefix, 20_000), &mcp_call(), &late)
            .unwrap();
        assert_eq!((again.id.as_str(), created), (first.id.as_str(), false));

        // Rejected: inside the window still the same entry; past it a new one.
        db.outbox_step(&change(&first.id, OutboxStep::Reject, Some("op")))
            .unwrap();
        let inside = McpDedupe {
            prefix: prefix.to_owned(),
            since: 50,
        };
        let (found, created) = db
            .enqueue_mcp_outbox(&mcp_entry(&session, prefix, 150), &mcp_call(), &inside)
            .unwrap();
        assert_eq!(
            (found.id.as_str(), found.state, created),
            (first.id.as_str(), OutboxState::Rejected, false)
        );
        let (fresh, created) = db
            .enqueue_mcp_outbox(&mcp_entry(&session, prefix, 20_000), &mcp_call(), &late)
            .unwrap();
        assert!(created && fresh.id != first.id);

        // Another call (another prefix) is never taken for this one.
        let (other, created) = db
            .enqueue_mcp_outbox(
                &mcp_entry(&session, "mcp:s:abd", 20_001),
                &mcp_call(),
                &McpDedupe {
                    prefix: "mcp:s:abd".to_owned(),
                    since: 0,
                },
            )
            .unwrap();
        assert!(created && other.id != fresh.id);
    }

    #[test]
    fn an_mcp_entry_should_change_its_arguments_only_together_with_its_text() {
        let (mut db, session) = db_with_session();
        let dedupe = McpDedupe {
            prefix: "mcp:s:abc".to_owned(),
            since: 0,
        };
        let (entry, _) = db
            .enqueue_mcp_outbox(&mcp_entry(&session, "mcp:s:abc", 100), &mcp_call(), &dedupe)
            .unwrap();

        let text_only = db
            .edit_outbox(&entry.id, "{\"to\":\"x@y.z\"}", None, 150)
            .unwrap_err();
        let not_object = db
            .edit_mcp_outbox(&entry.id, "[1]", "[1]", "", 150)
            .unwrap_err();
        let edited = db
            .edit_mcp_outbox(
                &entry.id,
                "{\"to\":\"x@y.z\"}",
                r#"{"to":"x@y.z","token":"raw-secret"}"#,
                "to: x@y.z",
                160,
            )
            .unwrap();
        let command = db.enqueue_outbox(&new_entry(&session, "k1")).unwrap().0;
        let on_command = db
            .edit_mcp_outbox(&command.id, "{}", "{}", "", 170)
            .unwrap_err();

        assert!(matches!(
            text_only,
            Error::OutboxInvalid(OutboxLimit::BadArguments)
        ));
        assert!(matches!(
            not_object,
            Error::OutboxInvalid(OutboxLimit::BadArguments)
        ));
        assert!(matches!(
            on_command,
            Error::OutboxInvalid(OutboxLimit::BadArguments)
        ));
        assert!(edited.edited && edited.revision == 1);
        assert_eq!(edited.recipient, "to: x@y.z");
        assert_eq!(db.outbox_entry(&entry.id).unwrap().recipient, "to: x@y.z");
        assert_eq!(
            db.outbox_mcp_call(&entry.id).unwrap().unwrap().arguments,
            r#"{"to":"x@y.z","token":"raw-secret"}"#
        );
        let log = db.outbox_log(&entry.id).unwrap();
        let last = log.last().unwrap();
        assert_eq!(
            (last.actor, last.step),
            (OutboxActor::Owner, OutboxStep::Edit)
        );
    }

    #[test]
    fn the_digest_of_a_call_should_tell_its_parts_apart() {
        let a = mcp_call_digest("mail", "send", "{}");
        assert_eq!(a.len(), 32);
        assert_eq!(a, mcp_call_digest("mail", "send", "{}"));
        assert_ne!(a, mcp_call_digest("mails", "end", "{}"));
        assert_ne!(a, mcp_call_digest("mail", "send", "{\"a\":1}"));
    }
}

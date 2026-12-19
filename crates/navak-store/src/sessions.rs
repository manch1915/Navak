//! Sessions: what Navak knows about each conversation without reading its transcript.

use navak_core::model::{
    AgentKind, AttentionReason, DeliveryMode, FailureCode, NewSession, ProjectId, QueueItem,
    QueueItemId, Session, SessionClass, SessionId, SessionOrigin, SessionState, SessionWorktree,
    Timestamp,
};
use rusqlite::types::Value;
use rusqlite::{
    OptionalExtension, Row, Transaction, TransactionBehavior, params, params_from_iter,
};

use navak_core::provider::ProviderId;

use crate::codec::{self, Stored};
use crate::db::{Db, now_ms};
use crate::error::{Error, Result};
use crate::projects;

/// Session identifier, complete owner-supplied title, state, activity and current project path.
pub type PhoneSessionRow = (SessionId, String, SessionState, i64, String);

/// Bounded identity used when opening a local history file for a phone.
#[derive(PartialEq, Eq)]
pub struct PhoneHistorySource {
    /// Navak session ID.
    pub id: SessionId,
    /// Whether the owner works directly in this session.
    pub class: SessionClass,
    /// CLI that owns the history.
    pub agent: AgentKind,
    /// The CLI's original thread or session ID.
    pub agent_session_id: Option<String>,
    /// Expected historical working directory.
    pub cwd: String,
    /// Directory of the owning project, for its visibility policy.
    pub project: String,
    /// Registered local transcript path.
    pub transcript_path: Option<String>,
    /// Session creation in milliseconds.
    pub created_at: i64,
    /// Uses the agent's default configuration directory.
    pub builtin: bool,
    /// The selected custom provider, if any, independently of the underlying CLI.
    pub provider: Option<ProviderId>,
}

impl PhoneHistorySource {
    /// Whether a phone can read a conversation of this agent and account without starting a CLI.
    pub fn supports_phone_chat(&self) -> bool {
        match self.agent {
            AgentKind::Claude => self.builtin,
            AgentKind::Codex => {
                self.builtin || self.provider.as_ref().is_some_and(ProviderId::is_custom)
            }
            AgentKind::Other(_) => false,
        }
    }
}

// During an ongoing import merge, the superseded row remains reachable by
// its public ID for outstanding publication receipts, but loses its unique
// (agent,agent_session_id). Both projections share the same eligibility.
const PHONE_FROM: &str = "FROM sessions s JOIN projects p ON p.id=s.project_id
    WHERE s.archived=0 AND (s.origin <> 'imported' OR s.agent_session_id IS NOT NULL)
    AND length(CAST(p.path AS BLOB)) BETWEEN 1 AND 4096";

const PHONE_TITLE: &str = "CASE WHEN length(CAST(s.custom_title AS BLOB)) <= 65536
    THEN s.custom_title ELSE '' END";

/// The `queued` count is computed, not stored, so it can never drift from the
/// queue itself. The index on `(session_id, status, position)` makes it a range count.
const SELECT: &str = "
    SELECT s.id, s.agent, COALESCE(s.agent_session_id,
               (SELECT value FROM settings WHERE key = 'merging_import:' || s.id)),
           s.project_id, s.cwd,
           COALESCE(s.custom_title, s.title), s.state,
           s.class, s.origin, s.model, s.effort, s.permission_mode, s.transcript_path,
           s.last_error, s.created_at, s.last_activity_at,
           (SELECT COUNT(*) FROM queue_items q
             WHERE q.session_id = s.id AND q.status = 'queued'),
           s.mcp_profile, s.custom_title, s.pinned, s.archived, s.unread_since,
           (SELECT value FROM settings WHERE key = 'worktree:' || s.id),
           (SELECT value FROM settings WHERE key = 'handoff:' || s.id),
           s.provider
    FROM sessions s";

/// The key of the record that a session was made by a handoff, in the `settings` table,
/// like [`worktree_key`]: `{"from": <session id>}`.
pub(crate) fn handoff_key(id: &SessionId) -> String {
    format!("handoff:{}", id.as_str())
}

/// The key that finds what a handoff of `from` with the client's `operation` id did. The
/// id itself is not kept, only its SHA-256: clients choose it, and it may be anything.
fn handoff_operation_key(from: &SessionId, operation: &str) -> String {
    format!("handoff_op:{}:{}", from.as_str(), digest(operation))
}

/// SHA-256 of `text`, in lower-case hex.
fn digest(text: &str) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let hash = sha2::Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in hash {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The stored record of a handoff.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct HandoffRecord {
    from: SessionId,
    /// Written by 1.18 builds before the id was kept only as a digest; read and ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operation: Option<String>,
}

/// What a handoff did, kept under [`handoff_operation_key`] for its repeats, also after the
/// new session is deleted.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct OperationRecord {
    /// The new session.
    session: SessionId,
    /// Its agent, as stored in the sessions table.
    agent: String,
    /// The original destination, even if the new session later changes provider.
    #[serde(default)]
    provider: Option<ProviderId>,
    /// SHA-256 of the first message.
    text: String,
    /// The first message in the queue.
    item: i64,
    /// The new session was deleted: a repeat creates nothing.
    #[serde(default)]
    deleted: bool,
}

/// A handoff to store: the new session, where it works, and its first message.
#[derive(Debug, Clone, Copy)]
pub struct NewHandoff<'a> {
    /// The new session.
    pub session: &'a NewSession,
    /// Its worktree, when the old session had one.
    pub worktree: Option<&'a SessionWorktree>,
    /// The session handed over.
    pub from: &'a SessionId,
    /// The client's id of the handoff.
    pub operation: &'a str,
    /// The first message of the new session.
    pub text: &'a str,
}

/// What [`Db::create_handoff_session`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Handoff {
    /// The new session.
    pub session: Session,
    /// Its first message, as stored now.
    pub item: QueueItem,
    /// Whether this call made them; `false` for a repeat.
    pub created: bool,
}

/// The key of a session's worktree in the `settings` table. Kept there rather than in a
/// column so that the schema stays as it was and an older engine still opens the file
/// (see `docs/DECISIONS.md`, protocol 1.17).
pub(crate) fn worktree_key(id: &SessionId) -> String {
    format!("worktree:{}", id.as_str())
}

pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Session> {
    let last_error: Option<String> = row.get(13)?;
    Ok(Session {
        id: SessionId(row.get(0)?),
        agent: codec::column(row, 1)?,
        agent_session_id: row.get(2)?,
        project_id: ProjectId(row.get(3)?),
        cwd: row.get(4)?,
        title: row.get(5)?,
        state: codec::column(row, 6)?,
        class: codec::column(row, 7)?,
        origin: codec::column(row, 8)?,
        model: row.get(9)?,
        effort: row.get(10)?,
        permission_mode: row.get(11)?,
        transcript_path: row.get(12)?,
        failure: FailureCode::of_last_error(last_error.as_deref()),
        last_error,
        created_at: row.get(14)?,
        last_activity_at: row.get(15)?,
        queued: row.get(16)?,
        mcp_profile: row.get(17)?,
        custom_title: row.get(18)?,
        pinned: row.get(19)?,
        archived: row.get(20)?,
        unread_since: row.get(21)?,
        // A value that does not read is treated as no worktree, never as an error that
        // would hide the session.
        worktree: row
            .get::<_, Option<String>>(22)?
            .and_then(|json| serde_json::from_str(&json).ok()),
        handoff_from: row
            .get::<_, Option<String>>(23)?
            .and_then(|json| serde_json::from_str::<HandoffRecord>(&json).ok())
            .map(|record| record.from),
        provider: codec::provider_column(row, 24)?,
    })
}

/// Which sessions [`Db::sessions`] returns. Every field narrows the result;
/// the default returns the first page of everything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFilter {
    /// Only sessions of this project.
    pub project: Option<ProjectId>,
    /// Only sessions of this agent.
    pub agent: Option<AgentKind>,
    /// Only sessions in this state.
    pub state: Option<SessionState>,
    /// Only sessions of this class.
    pub class: Option<SessionClass>,
    /// Only sessions of this origin.
    pub origin: Option<SessionOrigin>,
    /// Only sessions whose display title contains this text, in any letter
    /// case (Unicode lower case, so Cyrillic too); matched literally.
    pub query: Option<String>,
    /// Only sessions whose id starts with this text (ids are lower-case
    /// UUIDs; the match is exact). A range scan on the primary key.
    pub id_prefix: Option<String>,
    /// Only archived sessions (`true`) or only the others (`false`).
    pub archived: Option<bool>,
    /// Only the session that wraps this conversation of its agent (the agent's own id
    /// of it); compared exactly.
    pub agent_session_id: Option<String>,
    /// Page size.
    pub limit: u32,
    /// Rows to skip.
    pub offset: u32,
}

impl Default for SessionFilter {
    fn default() -> Self {
        Self {
            project: None,
            agent: None,
            state: None,
            class: None,
            origin: None,
            query: None,
            id_prefix: None,
            archived: None,
            agent_session_id: None,
            limit: 100,
            offset: 0,
        }
    }
}

/// The condition that matches `query` anywhere in the display title, folded
/// as [`crate::db::fold`] folds, and its argument. The query is trimmed;
/// `instr` gives `%` and `_` no special meaning. `None` for a blank query.
pub(crate) fn title_search(query: Option<&str>, arg: usize) -> Option<(String, Value)> {
    let query = query.map(str::trim).filter(|q| !q.is_empty())?;
    Some((
        format!(
            "instr({FOLD}(COALESCE(s.custom_title, s.title)), ?{arg}) > 0",
            FOLD = crate::db::FOLD
        ),
        Value::Text(crate::db::fold(query)),
    ))
}

/// The `WHERE` conditions (never empty) and their arguments for `filter`.
fn where_clause(filter: &SessionFilter) -> (String, Vec<Value>) {
    let mut sql = "1 = 1".to_owned();
    let mut args: Vec<Value> = Vec::new();
    let mut add = |clause: &str, value: Value| {
        args.push(value);
        sql.push_str(&format!(" AND {clause} ?{}", args.len()));
    };
    if let Some(project) = filter.project {
        add("s.project_id =", Value::Integer(project.0));
    }
    if let Some(agent) = filter.agent {
        add("s.agent =", Value::Text(agent.as_db().to_owned()));
    }
    if let Some(state) = filter.state {
        add("s.state =", Value::Text(state.as_db().to_owned()));
    }
    if let Some(class) = filter.class {
        add("s.class =", Value::Text(class.as_db().to_owned()));
    }
    if let Some(origin) = filter.origin {
        add("s.origin =", Value::Text(origin.as_db().to_owned()));
    }
    if let Some(prefix) = &filter.id_prefix {
        // Every id that starts with `prefix` sorts at or after it and before
        // `prefix` followed by the highest code point.
        add("s.id >=", Value::Text(prefix.clone()));
        add("s.id <", Value::Text(format!("{prefix}\u{10FFFF}")));
    }
    if let Some(archived) = filter.archived {
        add("s.archived =", Value::Integer(i64::from(archived)));
    }
    if let Some(agent_session_id) = &filter.agent_session_id {
        add(
            "s.agent_session_id =",
            Value::Text(agent_session_id.clone()),
        );
    }
    if let Some((clause, value)) = title_search(filter.query.as_deref(), args.len() + 1) {
        args.push(value);
        sql.push_str(&format!(" AND {clause}"));
    }
    (sql, args)
}

/// Inserts a new session row (and its worktree record) inside `tx`.
fn insert_session(
    tx: &rusqlite::Transaction<'_>,
    new: &NewSession,
    worktree: Option<&SessionWorktree>,
) -> Result<SessionId> {
    let id = SessionId(uuid::Uuid::new_v4().to_string());
    let now = now_ms();
    // A worktree belongs to the project of its repository, not to a project of its own.
    let project_dir = worktree.map_or(new.cwd.as_str(), |w| w.repo.as_str());
    let project = projects::find_or_create(tx, project_dir)?;
    tx.prepare_cached(
        "INSERT INTO sessions (id, agent, project_id, cwd, title, state, class, origin,
                               model, effort, permission_mode, created_at, last_activity_at,
                               mcp_profile, provider)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12, ?13, ?14)",
    )?
    .execute(params![
        id.as_str(),
        new.agent.as_db(),
        project.id.0,
        new.cwd,
        new.title.as_deref().unwrap_or_default(),
        SessionState::Asleep.as_db(),
        new.class.as_db(),
        SessionOrigin::Navak.as_db(),
        new.model,
        new.effort,
        new.permission_mode,
        now,
        new.mcp_profile,
        new.provider.as_ref().map(|p| p.as_str()),
    ])?;
    if let Some(worktree) = worktree {
        let value =
            serde_json::to_string(worktree).map_err(|err| Error::Encode(err.to_string()))?;
        tx.prepare_cached("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)")?
            .execute(params![worktree_key(&id), value])?;
    }
    Ok(id)
}

pub(crate) fn sessions(
    conn: &rusqlite::Connection,
    filter: &SessionFilter,
) -> Result<Vec<Session>> {
    let (conditions, mut args) = where_clause(filter);
    let mut sql = format!("{SELECT} WHERE {conditions}");
    args.push(Value::Integer(i64::from(filter.limit)));
    args.push(Value::Integer(i64::from(filter.offset)));
    sql.push_str(&format!(
        " ORDER BY s.last_activity_at DESC, s.id LIMIT ?{} OFFSET ?{}",
        args.len() - 1,
        args.len()
    ));

    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args), from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn count_sessions(conn: &rusqlite::Connection, filter: &SessionFilter) -> Result<u64> {
    let (conditions, args) = where_clause(filter);
    let sql = format!("SELECT COUNT(*) FROM sessions s WHERE {conditions}");
    let count: i64 = conn
        .prepare_cached(&sql)?
        .query_row(params_from_iter(args), |r| r.get(0))?;
    Ok(u64::try_from(count).unwrap_or(0))
}

impl Db {
    /// Creates a session started through Navak: a fresh UUID, origin
    /// [`SessionOrigin::Navak`], state [`SessionState::Asleep`], and the project
    /// of its working directory (created on demand).
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn create_session(&mut self, new: &NewSession) -> Result<Session> {
        self.create_session_in(new, None)
    }

    /// [`create_session`](Self::create_session) for a session that works in a git
    /// worktree: the worktree is stored in the same transaction, so the session is never
    /// seen without it.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn create_session_in(
        &mut self,
        new: &NewSession,
        worktree: Option<&SessionWorktree>,
    ) -> Result<Session> {
        let tx = self.conn.transaction()?;
        let id = insert_session(&tx, new, worktree)?;
        tx.commit()?;
        self.session(&id)
    }

    /// Creates the session that takes over `from` through a handoff: like
    /// [`create_session_in`](Self::create_session_in), with the record that names `from`
    /// and `text` queued as its first message, all in one transaction: the session is
    /// never seen without its first message.
    ///
    /// `operation` is the client's id of the handoff. A repeat of the same handoff (the
    /// same agent and text) creates nothing and returns the session and the message made
    /// the first time, however long ago and whatever was queued since.
    ///
    /// # Errors
    /// [`Error::HandoffConflict`] when the id names a handoff of `from` to another agent or
    /// with another text; [`Error::HandoffDeleted`] when the session it made was deleted;
    /// a database error.
    pub fn create_handoff_session(&mut self, handoff: &NewHandoff<'_>) -> Result<Handoff> {
        let op_key = handoff_operation_key(handoff.from, handoff.operation);
        let agent = handoff.session.agent.as_db();
        let provider = handoff
            .session
            .provider
            .clone()
            .unwrap_or_else(|| ProviderId::builtin(handoff.session.agent));
        let text = digest(handoff.text);
        let tx = self.conn.transaction()?;
        let earlier: Option<String> = tx
            .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
            .query_row([&op_key], |row| row.get(0))
            .optional()?;
        if let Some(earlier) = earlier {
            // A record this build cannot read is never taken for permission to repeat.
            drop(tx);
            return self.handoff_result(&earlier, agent, &provider, &text);
        }
        let id = insert_session(&tx, handoff.session, handoff.worktree)?;
        let item = crate::queue::insert_queued(
            &tx,
            id.as_str(),
            handoff.text,
            None,
            DeliveryMode::AfterTurn,
            None,
        )?;
        let record = serde_json::to_string(&HandoffRecord {
            from: handoff.from.clone(),
            operation: None,
        })
        .map_err(|err| Error::Encode(err.to_string()))?;
        let operation = serde_json::to_string(&OperationRecord {
            session: id.clone(),
            agent: agent.to_owned(),
            provider: Some(provider),
            text,
            item: item.id.0,
            deleted: false,
        })
        .map_err(|err| Error::Encode(err.to_string()))?;
        let mut put =
            tx.prepare_cached("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)")?;
        put.execute(params![handoff_key(&id), record])?;
        put.execute(params![op_key, operation])?;
        drop(put);
        tx.commit()?;
        Ok(Handoff {
            session: self.session(&id)?,
            item: crate::queue::item(&self.conn, item.id)?,
            created: true,
        })
    }

    /// Looks up a confirmed handoff before checking whether its destination can
    /// start a new session. A retry needs no running CLI.
    ///
    /// # Errors
    /// A different destination or text conflicts; a deleted result is not found.
    pub fn prior_handoff(
        &self,
        from: &SessionId,
        operation: &str,
        agent: AgentKind,
        provider: &ProviderId,
        text: &str,
    ) -> Result<Option<Handoff>> {
        let record: Option<String> = self
            .conn
            .prepare_cached("SELECT value FROM settings WHERE key = ?1")?
            .query_row([handoff_operation_key(from, operation)], |row| row.get(0))
            .optional()?;
        record
            .map(|record| self.handoff_result(&record, agent.as_db(), provider, &digest(text)))
            .transpose()
    }

    fn handoff_result(
        &self,
        record: &str,
        agent: &str,
        provider: &ProviderId,
        text_hash: &str,
    ) -> Result<Handoff> {
        let earlier: OperationRecord =
            serde_json::from_str(record).map_err(|_| Error::HandoffConflict)?;
        if earlier.deleted {
            return Err(Error::HandoffDeleted);
        }
        let session = self.session(&earlier.session)?;
        if earlier.agent != agent
            || earlier.text != text_hash
            || &earlier
                .provider
                .unwrap_or_else(|| session.effective_provider())
                != provider
        {
            return Err(Error::HandoffConflict);
        }
        Ok(Handoff {
            session,
            item: crate::queue::item(&self.conn, QueueItemId(earlier.item))?,
            created: false,
        })
    }

    /// Sessions whose working directory is `dir` or lies below it, compared as Windows
    /// compares paths (letter case ignored, `/` read as `\`). At most `limit`.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn sessions_in_dir(&self, dir: &str, limit: u32) -> Result<Vec<Session>> {
        let dir = crate::db::fold(&dir.replace('/', "\\"));
        let dir = dir.trim_end_matches('\\');
        if dir.is_empty() {
            return Ok(Vec::new());
        }
        let below = format!("{dir}\\");
        let mut stmt = self.conn.prepare_cached(&format!(
            "{SELECT} WHERE {FOLD}(replace(s.cwd, '/', '\\')) = ?1
                 OR substr({FOLD}(replace(s.cwd, '/', '\\')), 1, length(?2)) = ?2
             ORDER BY s.created_at, s.id LIMIT ?3",
            FOLD = crate::db::FOLD
        ))?;
        let rows = stmt.query_map(params![dir, below, limit], from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One session.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn session(&self, id: &SessionId) -> Result<Session> {
        self.conn
            .prepare_cached(&format!("{SELECT} WHERE s.id = ?1"))?
            .query_row([id.as_str()], from_row)
            .optional()?
            .ok_or_else(|| Error::SessionNotFound(id.clone()))
    }

    /// The session that wraps the agent's own conversation `agent_session_id`.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn session_by_agent_id(
        &self,
        agent: AgentKind,
        agent_session_id: &str,
    ) -> Result<Option<Session>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "{SELECT} WHERE s.agent = ?1 AND s.agent_session_id = ?2"
            ))?
            .query_row(params![agent.as_db(), agent_session_id], from_row)
            .optional()?)
    }

    /// The Navak sessions that wrap the given conversations of their agents, as
    /// `(agent, agent session id) → session id`; conversations Navak does not know are
    /// left out. One indexed lookup each.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn session_ids_by_agent_ids(
        &self,
        wanted: &[(AgentKind, String)],
    ) -> Result<std::collections::HashMap<(AgentKind, String), SessionId>> {
        let mut found = std::collections::HashMap::new();
        let mut statement = self
            .conn
            .prepare_cached("SELECT id FROM sessions WHERE agent = ?1 AND agent_session_id = ?2")?;
        for (agent, agent_session_id) in wanted {
            if found.contains_key(&(*agent, agent_session_id.clone())) {
                continue;
            }
            let id: Option<String> = statement
                .query_row(params![agent.as_db(), agent_session_id], |row| row.get(0))
                .optional()?;
            if let Some(id) = id {
                found.insert((*agent, agent_session_id.clone()), SessionId(id));
            }
        }
        Ok(found)
    }

    /// Visit canonical rows in recent activity order, without reading titles.
    /// The internal keyset is never returned to a phone.
    pub fn phone_candidates(
        &self,
        after: Option<&(i64, SessionId)>,
        limit: u32,
    ) -> Result<Vec<(SessionId, i64, String)>> {
        let mut sql = format!("SELECT s.id,s.last_activity_at,p.path {PHONE_FROM}");
        let mut args = vec![Value::Integer(i64::from(limit.min(64)))];
        if let Some((activity, id)) = after {
            sql.push_str(" AND (s.last_activity_at,s.id) < (?2,?3)");
            args.push(Value::Integer(*activity));
            args.push(Value::Text(id.0.clone()));
        }
        sql.push_str(" ORDER BY s.last_activity_at DESC,s.id DESC LIMIT ?1");
        Ok(self
            .conn
            .prepare_cached(&sql)?
            .query_map(params_from_iter(args), |r| {
                Ok((SessionId(r.get(0)?), r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Visible interactive session metadata eligible to label a pending item on the phone.
    pub fn phone_pending_session(&self, id: &SessionId) -> Result<Option<(String, String)>> {
        Ok(Self::pending_session_in(&self.conn, id)?.map(|(path, title, _)| (path, title)))
    }

    pub(crate) fn pending_session_in(
        conn: &rusqlite::Connection,
        id: &SessionId,
    ) -> Result<Option<(String, String, String)>> {
        Ok(conn
            .prepare_cached(&format!(
                "SELECT p.path, {PHONE_TITLE}, s.cwd {PHONE_FROM} AND s.id=?1 AND s.class='interactive'"
            ))?
            .query_row([id.as_str()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?)
    }

    /// Re-read only the selected rows, including the one visible lookahead.
    /// Automatic titles may already be truncated. Only full custom titles
    /// are eligible for outbound masking.
    pub fn phone_sessions(&self, ids: &[SessionId]) -> Result<Vec<PhoneSessionRow>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT s.id, {PHONE_TITLE}, s.state, s.last_activity_at,p.path
             {PHONE_FROM} AND s.id=?1"
        ))?;
        let mut rows = Vec::with_capacity(ids.len().min(51));
        for id in ids.iter().take(51) {
            if let Some(row) = statement
                .query_row([id.as_str()], |r| {
                    Ok((
                        SessionId(r.get(0)?),
                        r.get(1)?,
                        codec::column(r, 2)?,
                        r.get(3)?,
                        r.get(4)?,
                    ))
                })
                .optional()?
            {
                rows.push(row);
            }
        }
        Ok(rows)
    }

    /// The current canonical row with only the fields needed to identify its history.
    pub fn phone_history_source(&self, id: &SessionId) -> Result<PhoneHistorySource> {
        Self::read_phone_history_source(&self.conn, id)
    }

    pub(crate) fn read_phone_history_source(
        conn: &rusqlite::Connection,
        id: &SessionId,
    ) -> Result<PhoneHistorySource> {
        conn.prepare_cached(&format!(
            "SELECT s.id, s.agent, s.agent_session_id, s.cwd, p.path, s.transcript_path,
                s.created_at, s.provider, s.class {PHONE_FROM} AND s.id=?1
                AND length(CAST(s.cwd AS BLOB)) BETWEEN 1 AND 32768
                AND (s.agent_session_id IS NULL OR length(CAST(s.agent_session_id AS BLOB))<=128)
                AND (s.transcript_path IS NULL OR length(CAST(s.transcript_path AS BLOB))<=32768)"
        ))?
        .query_row([id.as_str()], |r| {
            let provider = codec::provider_column(r, 7)?;
            Ok(PhoneHistorySource {
                class: codec::column(r, 8)?,
                id: SessionId(r.get(0)?),
                agent: codec::column(r, 1)?,
                agent_session_id: r.get(2)?,
                cwd: r.get(3)?,
                project: r.get(4)?,
                transcript_path: r.get(5)?,
                created_at: r.get(6)?,
                builtin: provider.is_none(),
                provider,
            })
        })
        .optional()?
        .ok_or_else(|| Error::SessionNotFound(id.clone()))
    }

    /// Sessions matching `filter`, most recently active first.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn sessions(&self, filter: &SessionFilter) -> Result<Vec<Session>> {
        sessions(&self.conn, filter)
    }

    /// How many sessions match `filter`; `limit` and `offset` are ignored.
    /// Counts without reading the rows.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn count_sessions(&self, filter: &SessionFilter) -> Result<u64> {
        count_sessions(&self.conn, filter)
    }

    /// Sessions that have at least one message waiting in their queue.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn sessions_with_queued(&self) -> Result<Vec<Session>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "{SELECT} WHERE s.id IN (SELECT session_id FROM queue_items WHERE status = 'queued')
             ORDER BY s.last_activity_at DESC, s.id"
        ))?;
        let rows = stmt.query_map([], from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Moves a session to `state`. `last_error` replaces the stored error, so
    /// passing `None` clears it, which is what every non-failed state wants.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    ///
    /// A move to [`SessionState::Failed`] also marks the session as wanting
    /// the user (reason `failed`): nobody asked for the failure.
    pub fn set_session_state(
        &mut self,
        id: &SessionId,
        state: SessionState,
        last_error: Option<&str>,
    ) -> Result<()> {
        self.update_one(
            id,
            "UPDATE sessions SET state = ?2, last_error = ?3,
                 unread_since = CASE WHEN ?2 = 'failed' THEN COALESCE(unread_since, ?4)
                                     ELSE unread_since END,
                 unread_reason = CASE WHEN ?2 = 'failed' THEN 'failed' ELSE unread_reason END
             WHERE id = ?1",
            params![id.as_str(), state.as_db(), last_error, now_ms()],
        )
    }

    /// Records the agent's own id of the conversation, used to resume it.
    ///
    /// If the history index has already imported that conversation as a separate
    /// row (the scan ran between the agent starting and reporting its id), the
    /// imported duplicate is removed: this session is the same conversation.
    /// If a publication is in flight, the imported row remains addressable until
    /// its last receipt. The new session owns the indexed agent id immediately.
    /// Returns a duplicate removed by this call, so it can be announced as deleted.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists; a constraint error when
    /// another Navak-created session already owns the id.
    pub fn set_agent_session_id(
        &mut self,
        id: &SessionId,
        agent_session_id: &str,
    ) -> Result<Option<SessionId>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let duplicate = tx
            .prepare_cached(
                "SELECT id FROM sessions
                 WHERE origin = 'imported' AND agent_session_id = ?2 AND id <> ?1
                   AND agent = (SELECT agent FROM sessions WHERE id = ?1)",
            )?
            .query_row(params![id.as_str(), agent_session_id], |r| {
                Ok(SessionId(r.get(0)?))
            })
            .optional()?;
        let mut removed = None;
        if let Some(other) = duplicate {
            if publication_sending(&tx, &other)? {
                tx.execute(
                    "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                    params![merging_import_key(&other), agent_session_id],
                )?;
                tx.execute(
                    "UPDATE sessions SET agent_session_id = NULL WHERE id = ?1",
                    [other.as_str()],
                )?;
            } else {
                tx.execute("DELETE FROM sessions WHERE id = ?1", [other.as_str()])?;
                removed = Some(other);
            }
        }
        let n = tx
            .prepare_cached("UPDATE sessions SET agent_session_id = ?2 WHERE id = ?1")?
            .execute(params![id.as_str(), agent_session_id])?;
        if n == 0 {
            return Err(Error::SessionNotFound(id.clone()));
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Changes what the next process of the session starts with: model,
    /// effort, permission mode and MCP profile. `None` leaves a value as it is.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn set_session_settings(
        &mut self,
        id: &SessionId,
        model: Option<&str>,
        effort: Option<&str>,
        permission_mode: Option<&str>,
        mcp_profile: Option<&str>,
    ) -> Result<()> {
        self.update_one(
            id,
            "UPDATE sessions SET model = COALESCE(?2, model), effort = COALESCE(?3, effort),
                    permission_mode = COALESCE(?4, permission_mode),
                    mcp_profile = COALESCE(?5, mcp_profile)
              WHERE id = ?1",
            params![id.as_str(), model, effort, permission_mode, mcp_profile],
        )
    }

    /// Moves the session to provider `provider` (`None`: the built-in provider of its
    /// agent). The caller checks that the provider's runtime is the session's agent and
    /// that the session has no process.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] or a database error.
    pub fn set_session_provider(
        &mut self,
        id: &SessionId,
        provider: Option<&ProviderId>,
    ) -> Result<()> {
        self.update_one(
            id,
            "UPDATE sessions SET provider = ?2 WHERE id = ?1",
            params![id.as_str(), provider.map(ProviderId::as_str)],
        )
    }

    /// Moves the session to provider `provider` (`None`: the built-in provider of its
    /// agent) together with the model and effort it runs there, each set as given:
    /// `None` clears it (the agent's default). One write, so the session never names a
    /// provider with a model of another.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] or a database error.
    pub fn move_session_to_provider(
        &mut self,
        id: &SessionId,
        provider: Option<&ProviderId>,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<()> {
        self.update_one(
            id,
            "UPDATE sessions SET provider = ?2, model = ?3, effort = ?4 WHERE id = ?1",
            params![id.as_str(), provider.map(ProviderId::as_str), model, effort],
        )
    }

    /// Records where the agent keeps the transcript.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn set_transcript_path(&mut self, id: &SessionId, path: &str) -> Result<()> {
        self.update_one(
            id,
            "UPDATE sessions SET transcript_path = ?2 WHERE id = ?1",
            params![id.as_str(), path],
        )
    }

    /// Sets the automatic title, but only while it is blank, whatever title
    /// of the user's covers it. Returns whether it was set.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn set_auto_title_if_blank(&mut self, id: &SessionId, title: &str) -> Result<bool> {
        self.change_one(
            id,
            "UPDATE sessions SET title = ?2 WHERE id = ?1 AND trim(title) = ''",
            params![id.as_str(), title],
        )
    }

    /// Changes the display title.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn set_session_title(&mut self, id: &SessionId, title: &str) -> Result<()> {
        self.update_one(
            id,
            "UPDATE sessions SET title = ?2 WHERE id = ?1",
            params![id.as_str(), title],
        )
    }

    /// Records activity at `at` (a message sent or received).
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn touch_session(&mut self, id: &SessionId, at: Timestamp) -> Result<()> {
        self.update_one(
            id,
            "UPDATE sessions SET last_activity_at = ?2 WHERE id = ?1",
            params![id.as_str(), at],
        )
    }

    /// Pins or unpins a session. Returns whether anything changed.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn set_session_pinned(&mut self, id: &SessionId, pinned: bool) -> Result<bool> {
        self.change_one(
            id,
            "UPDATE sessions SET pinned = ?2 WHERE id = ?1 AND pinned IS NOT ?2",
            params![id.as_str(), pinned],
        )
    }

    /// Sets the user's own title, or with `None` returns to the automatic one.
    /// Returns whether anything changed.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn set_custom_title(&mut self, id: &SessionId, title: Option<&str>) -> Result<bool> {
        self.change_one(
            id,
            "UPDATE sessions SET custom_title = ?2 WHERE id = ?1 AND custom_title IS NOT ?2",
            params![id.as_str(), title],
        )
    }

    /// The user has seen the session. Returns whether it wanted attention.
    /// A turn waiting for the user (a permission or a question) keeps its
    /// mark: seeing it is not answering it.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn mark_session_read(&mut self, id: &SessionId) -> Result<bool> {
        self.change_one(
            id,
            "UPDATE sessions SET unread_since = NULL, unread_reason = NULL
             WHERE id = ?1 AND unread_since IS NOT NULL
               AND unread_reason IS NOT 'permission' AND unread_reason IS NOT 'question'",
            params![id.as_str()],
        )
    }

    /// Moves a session to the archive, but only one that is asleep or failed
    /// and has no message waiting: the check and the write are one statement,
    /// so a message queued a moment earlier wins. Returns whether anything
    /// changed.
    ///
    /// # Errors
    /// [`Error::SessionBusy`] for a session that is working or has messages
    /// waiting, [`Error::SessionNotFound`] when no such row exists.
    pub fn archive_session(&mut self, id: &SessionId) -> Result<bool> {
        let n = self
            .conn
            .prepare_cached(
                "UPDATE sessions SET archived = 1
                 WHERE id = ?1 AND archived = 0 AND state IN ('asleep', 'failed')
                   AND NOT EXISTS (SELECT 1 FROM queue_items
                                    WHERE session_id = ?1 AND status IN ('queued', 'sending'))
                   AND NOT EXISTS (SELECT 1 FROM outbox e JOIN outbox_artifact_publications p
                                    ON p.entry_seq=e.seq WHERE e.session_id=?1 AND e.state='sending')",
            )?
            .execute([id.as_str()])?;
        if n > 0 {
            return Ok(true);
        }
        if self.session(id)?.archived {
            Ok(false)
        } else {
            Err(Error::SessionBusy(id.clone()))
        }
    }

    /// Takes a session out of the archive. Returns whether it was archived.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn unarchive_session(&mut self, id: &SessionId) -> Result<bool> {
        self.change_one(
            id,
            "UPDATE sessions SET archived = 0 WHERE id = ?1 AND archived = 1",
            params![id.as_str()],
        )
    }

    /// Records the end of a turn at `at`: activity, the first line of the
    /// answer when there is one, and with `attention` why the user should
    /// look. A session already waiting keeps its earlier time, so the
    /// longest-waiting session stays first; the newer reason wins.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn record_turn_end(
        &mut self,
        id: &SessionId,
        attention: Option<&AttentionReason>,
        preview: Option<&str>,
        at: Timestamp,
    ) -> Result<()> {
        let reason = attention.map(crate::summaries::reason_db);
        self.update_one(
            id,
            "UPDATE sessions
             SET last_activity_at = ?4,
                 last_result = COALESCE(?3, last_result),
                 unread_since = CASE WHEN ?2 IS NOT NULL THEN COALESCE(unread_since, ?4)
                                     ELSE unread_since END,
                 unread_reason = COALESCE(?2, unread_reason)
             WHERE id = ?1",
            params![id.as_str(), reason, preview, at],
        )
    }

    /// A turn waits for the user (`reason` is a permission or a question):
    /// the session wants attention from `at`, or from earlier when it
    /// already did. With `None` the wait is over: a mark that only said
    /// "waiting" is cleared, any other stays. Returns whether anything
    /// changed.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn set_waiting_for_user(
        &mut self,
        id: &SessionId,
        reason: Option<&AttentionReason>,
        at: Timestamp,
    ) -> Result<bool> {
        match reason {
            Some(reason) => self.change_one(
                id,
                "UPDATE sessions
                 SET unread_since = COALESCE(unread_since, ?3), unread_reason = ?2
                 WHERE id = ?1 AND (unread_reason IS NOT ?2 OR unread_since IS NULL)",
                params![id.as_str(), crate::summaries::reason_db(reason), at],
            ),
            None => self.change_one(
                id,
                "UPDATE sessions SET unread_since = NULL, unread_reason = NULL
                 WHERE id = ?1 AND unread_reason IN ('permission', 'question')",
                params![id.as_str()],
            ),
        }
    }

    /// A new message from the user: the unread turn is answered, and a
    /// session the user writes to leaves the archive. Returns whether
    /// anything changed.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when no such row exists.
    pub fn note_user_message(&mut self, id: &SessionId) -> Result<bool> {
        self.change_one(
            id,
            "UPDATE sessions
             SET unread_since = CASE WHEN unread_reason IN ('permission', 'question')
                                     THEN unread_since END,
                 unread_reason = CASE WHEN unread_reason IN ('permission', 'question')
                                      THEN unread_reason END,
                 archived = 0
             WHERE id = ?1 AND ((unread_since IS NOT NULL
                                 AND unread_reason NOT IN ('permission', 'question'))
                                OR (unread_since IS NOT NULL AND unread_reason IS NULL)
                                OR archived = 1)",
            params![id.as_str()],
        )
    }

    /// Deletes a session and its queue. The transcript file is left alone: it
    /// belongs to the agent. Returns whether the session existed.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn delete_session(&mut self, id: &SessionId) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if publication_sending(&tx, id)? {
            return Err(Error::SessionBusy(id.clone()));
        }
        let n = tx
            .prepare_cached("DELETE FROM sessions WHERE id = ?1")?
            .execute([id.as_str()])?;
        // What the session kept beside its row goes with it.
        tx.prepare_cached("DELETE FROM settings WHERE key IN (?1, ?2, ?3)")?
            .execute(params![
                worktree_key(id),
                crate::reviews::review_key(id),
                handoff_key(id)
            ])?;
        // What the handoff that made this session did stays, marked: a late repeat of it
        // is answered without making the deleted work again.
        tx.prepare_cached(
            "UPDATE settings SET value = json_set(value, '$.deleted', json('true'))
              WHERE substr(key, 1, 11) = 'handoff_op:'
                AND (CASE WHEN json_valid(value) THEN json_extract(value, '$.session') END) = ?1",
        )?
        .execute([id.as_str()])?;
        // Records of 1.18 builds before that held only the session's id.
        tx.prepare_cached(
            "DELETE FROM settings WHERE substr(key, 1, 11) = 'handoff_op:' AND value = ?1",
        )?
        .execute([id.as_str()])?;
        tx.commit()?;
        Ok(n > 0)
    }

    /// Runs an update that touches the row only when it would change it;
    /// `false` then means "already so", unless the row does not exist.
    fn change_one(
        &mut self,
        id: &SessionId,
        sql: &str,
        args: impl rusqlite::Params,
    ) -> Result<bool> {
        let n = self.conn.prepare_cached(sql)?.execute(args)?;
        if n == 0 {
            // Distinguish "unchanged" from "no such session".
            self.session(id)?;
        }
        Ok(n > 0)
    }

    fn update_one(&mut self, id: &SessionId, sql: &str, args: impl rusqlite::Params) -> Result<()> {
        let n = self.conn.prepare_cached(sql)?.execute(args)?;
        if n == 0 {
            return Err(Error::SessionNotFound(id.clone()));
        }
        Ok(())
    }
}

fn merging_import_key(id: &SessionId) -> String {
    format!("merging_import:{}", id.as_str())
}

fn publication_sending(tx: &Transaction<'_>, id: &SessionId) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM outbox e JOIN outbox_artifact_publications p
         ON p.entry_seq = e.seq WHERE e.session_id = ?1 AND e.state = 'sending')",
        [id.as_str()],
        |r| r.get(0),
    )?)
}

/// Called in the transaction that records a publication's result, including crash recovery.
pub(crate) fn finish_import_merge(tx: &Transaction<'_>, id: &SessionId) -> Result<()> {
    let key = merging_import_key(id);
    let old_id: Option<String> = tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [&key], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(old_id) = old_id else { return Ok(()) };
    if publication_sending(tx, id)? {
        return Ok(());
    }
    // The owner may have been deleted or rebound while the PUT was in flight.
    // Keep the import as the canonical row if there is no longer a duplicate.
    let removed = tx.execute(
        "DELETE FROM sessions AS imported
         WHERE id = ?1 AND origin = 'imported' AND agent_session_id IS NULL
           AND EXISTS (SELECT 1 FROM sessions s WHERE s.agent = imported.agent
                       AND s.agent_session_id = ?2)",
        params![id.as_str(), old_id],
    )?;
    if removed == 0 {
        tx.execute(
            "UPDATE sessions SET agent_session_id = ?2
             WHERE id = ?1 AND origin = 'imported' AND agent_session_id IS NULL",
            params![id.as_str(), old_id],
        )?;
    }
    tx.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn new_session(cwd: &str) -> NewSession {
        NewSession {
            agent: AgentKind::Claude,
            cwd: cwd.to_owned(),
            title: Some("first".to_owned()),
            class: SessionClass::Interactive,
            model: Some("opus".to_owned()),
            effort: None,
            permission_mode: None,
            mcp_profile: Some("web".to_owned()),
            provider: None,
        }
    }

    #[test]
    fn phone_excludes_an_import_row_retained_for_an_inflight_publication() {
        let mut db = Db::open_in_memory().unwrap();
        let old = db.create_session(&new_session(r"C:\project")).unwrap().id;
        let current = db.create_session(&new_session(r"C:\project")).unwrap().id;
        db.set_agent_session_id(&current, "agent-id").unwrap();
        db.conn
            .execute(
                "UPDATE sessions SET origin='imported', agent_session_id=NULL WHERE id=?1",
                [old.as_str()],
            )
            .unwrap();
        db.set_setting(&merging_import_key(&old), "agent-id")
            .unwrap();
        assert_eq!(
            db.session(&old).unwrap().agent_session_id.as_deref(),
            Some("agent-id")
        );
        assert!(matches!(
            db.phone_history_source(&old),
            Err(Error::SessionNotFound(_))
        ));
        assert_eq!(db.phone_history_source(&current).unwrap().id, current);
        let candidates = db.phone_candidates(None, 8).unwrap();
        assert_eq!(candidates.len(), 1);
        let rows = db.phone_sessions(&[old, current.clone()]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, current);
    }

    #[test]
    fn create_session_should_start_asleep_with_origin_navak() {
        let mut db = Db::open_in_memory().unwrap();

        let s = db.create_session(&new_session(r"C:\p")).unwrap();

        assert_eq!(
            (s.state, s.origin, s.queued, s.title.as_str(), s.id.0.len()),
            (SessionState::Asleep, SessionOrigin::Navak, 0, "first", 36)
        );
    }

    #[test]
    fn create_session_should_attach_the_project_of_its_cwd() {
        let mut db = Db::open_in_memory().unwrap();

        let s = db
            .create_session(&new_session(r"C:\Projects\navak"))
            .unwrap();

        assert_eq!(db.project(s.project_id).unwrap().name, "navak");
    }

    #[test]
    fn session_should_round_trip_every_field() {
        let mut db = Db::open_in_memory().unwrap();
        let created = db.create_session(&new_session(r"C:\p")).unwrap();

        assert_eq!(db.session(&created.id).unwrap(), created);
    }

    #[test]
    fn a_session_on_a_custom_provider_should_keep_it_and_be_moved_back() {
        let mut db = Db::open_in_memory().unwrap();
        let provider = ProviderId::parse("p-deepseek").unwrap();
        let created = db
            .create_session(&NewSession {
                provider: Some(provider.clone()),
                ..new_session(r"C:\p")
            })
            .unwrap();

        let stored = db.session(&created.id).unwrap();
        db.set_session_provider(&created.id, None).unwrap();

        assert_eq!(stored.provider, Some(provider));
        assert_eq!(db.session(&created.id).unwrap().provider, None);
        assert!(matches!(
            db.set_session_provider(&SessionId("missing".to_owned()), None),
            Err(Error::SessionNotFound(_))
        ));
    }

    #[test]
    fn moving_to_a_provider_should_set_its_model_and_clear_the_effort() {
        let mut db = Db::open_in_memory().unwrap();
        let provider = ProviderId::parse("p-deepseek").unwrap();
        let created = db
            .create_session(&NewSession {
                model: Some("opus".to_owned()),
                effort: Some("high".to_owned()),
                ..new_session(r"C:\p")
            })
            .unwrap();

        db.move_session_to_provider(&created.id, Some(&provider), Some("flash"), None)
            .unwrap();
        let moved = db.session(&created.id).unwrap();
        db.move_session_to_provider(&created.id, None, None, None)
            .unwrap();
        let back = db.session(&created.id).unwrap();

        assert_eq!(
            (moved.provider, moved.model.as_deref(), moved.effort),
            (Some(provider), Some("flash"), None)
        );
        assert_eq!((back.provider, back.model), (None, None));
    }

    #[test]
    fn a_provider_that_does_not_read_should_fail_the_row_not_fall_back() {
        let mut db = Db::open_in_memory().unwrap();
        let created = db.create_session(&new_session(r"C:\p")).unwrap();
        db.conn
            .execute(
                "UPDATE sessions SET provider = 'Not An Id' WHERE id = ?1",
                [created.id.as_str()],
            )
            .unwrap();

        assert!(db.session(&created.id).is_err());
    }

    #[test]
    fn session_should_fail_for_an_unknown_id() {
        let db = Db::open_in_memory().unwrap();

        assert!(matches!(
            db.session(&SessionId("nope".to_owned())),
            Err(Error::SessionNotFound(_))
        ));
    }

    #[test]
    fn set_session_state_should_store_and_clear_the_error() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();
        db.set_session_state(&s.id, SessionState::Failed, Some("boom"))
            .unwrap();
        let failed = db.session(&s.id).unwrap();

        db.set_session_state(&s.id, SessionState::Asleep, None)
            .unwrap();
        let cleared = db.session(&s.id).unwrap();

        assert_eq!(
            (
                failed.state,
                failed.last_error.as_deref(),
                cleared.last_error
            ),
            (SessionState::Failed, Some("boom"), None)
        );
    }

    #[test]
    fn a_stored_error_with_a_code_should_read_back_with_it_and_lose_it_when_cleared() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();
        db.set_session_state(
            &s.id,
            SessionState::Failed,
            Some("Codex's Windows sandbox is not set up (status notConfigured)"),
        )
        .unwrap();
        let failed = db.session(&s.id).unwrap();

        db.set_session_state(&s.id, SessionState::Asleep, None)
            .unwrap();
        let cleared = db.session(&s.id).unwrap();

        assert_eq!(
            (failed.failure, cleared.failure),
            (Some(FailureCode::CodexSandboxNotReady), None)
        );
    }

    #[test]
    fn setters_should_update_their_columns() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();

        db.set_agent_session_id(&s.id, "agent-1").unwrap();
        db.set_transcript_path(&s.id, r"C:\t.jsonl").unwrap();
        db.set_session_title(&s.id, "renamed").unwrap();
        db.touch_session(&s.id, 42).unwrap();

        let s = db.session(&s.id).unwrap();
        assert_eq!(
            (
                s.agent_session_id.as_deref(),
                s.transcript_path.as_deref(),
                s.title.as_str(),
                s.last_activity_at
            ),
            (Some("agent-1"), Some(r"C:\t.jsonl"), "renamed", 42)
        );
    }

    #[test]
    fn setters_should_fail_for_an_unknown_session() {
        let mut db = Db::open_in_memory().unwrap();

        let result = db.touch_session(&SessionId("nope".to_owned()), 1);

        assert!(matches!(result, Err(Error::SessionNotFound(_))));
    }

    #[test]
    fn session_by_agent_id_should_find_the_row() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();
        db.set_agent_session_id(&s.id, "agent-1").unwrap();

        let found = db
            .session_by_agent_id(AgentKind::Claude, "agent-1")
            .unwrap();

        assert_eq!(found.map(|f| f.id), Some(s.id));
    }

    #[test]
    fn delete_session_should_remove_the_row_and_its_queue() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();
        db.push_queue_item(&s.id, "hi").unwrap();

        let existed = db.delete_session(&s.id).unwrap();

        let left: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM queue_items", [], |r| r.get(0))
            .unwrap();
        assert_eq!((existed, left), (true, 0));
    }

    fn worktree(path: &str) -> SessionWorktree {
        SessionWorktree {
            path: path.to_owned(),
            repo: r"C:\src\Репо".to_owned(),
            branch: "navak/ab12cd34-fix".to_owned(),
            base: "a".repeat(40),
        }
    }

    #[test]
    fn a_session_in_a_worktree_should_read_back_with_it_everywhere_and_lose_it_on_delete() {
        let mut db = Db::open_in_memory().unwrap();
        let wt = worktree(r"C:\data\worktrees\ab12\Репо");
        let inside = db
            .create_session_in(&new_session(&wt.path), Some(&wt))
            .unwrap();
        let plain = db.create_session(&new_session(r"C:\p")).unwrap();

        let listed = db.sessions(&SessionFilter::default()).unwrap();
        let found = |id: &SessionId| listed.iter().find(|s| &s.id == id).unwrap().clone();

        assert_eq!(inside.worktree.as_ref(), Some(&wt));
        assert_eq!(inside.cwd, wt.path);
        assert_eq!(db.project(inside.project_id).unwrap().path, wt.repo);
        assert_eq!(found(&inside.id).worktree, Some(wt));
        assert_eq!((plain.worktree, found(&plain.id).worktree), (None, None));
        db.delete_session(&inside.id).unwrap();
        assert_eq!(
            db.setting(&worktree_key(&inside.id)).unwrap(),
            None,
            "the worktree record goes with the session"
        );
    }

    fn hand_over(
        db: &mut Db,
        to: &NewSession,
        from: &SessionId,
        operation: &str,
        text: &str,
    ) -> Result<Handoff> {
        db.create_handoff_session(&NewHandoff {
            session: to,
            worktree: None,
            from,
            operation,
            text,
        })
    }

    fn codex_session() -> NewSession {
        let mut to = new_session(r"C:\p");
        to.agent = AgentKind::Codex;
        to
    }

    #[test]
    fn a_repeat_on_another_account_of_the_same_agent_should_conflict() {
        let mut db = Db::open_in_memory().unwrap();
        let mut to = new_session(r"C:\p");
        let from = db.create_session(&to).unwrap();
        hand_over(&mut db, &to, &from.id, "op-1", "same text").unwrap();
        to.provider = Some(ProviderId::parse("p-another").unwrap());
        assert!(matches!(
            hand_over(&mut db, &to, &from.id, "op-1", "same text"),
            Err(Error::HandoffConflict)
        ));
    }

    #[test]
    fn a_handoff_should_name_its_source_and_a_repeat_should_create_nothing() {
        let mut db = Db::open_in_memory().unwrap();
        let from = db.create_session(&new_session(r"C:\p")).unwrap();
        let to = codex_session();

        let made = hand_over(&mut db, &to, &from.id, "op-1", "summary").unwrap();
        let again = hand_over(&mut db, &to, &from.id, "op-1", "summary").unwrap();
        let other = hand_over(&mut db, &to, &from.id, "op-2", "summary").unwrap();

        assert!(made.created);
        assert!(!again.created);
        assert_eq!(again.session.id, made.session.id);
        assert_eq!(again.item.id, made.item.id);
        assert_ne!(other.session.id, made.session.id);
        assert_eq!(made.session.handoff_from.as_ref(), Some(&from.id));
        assert_eq!(made.session.agent, AgentKind::Codex);
        assert_eq!(made.session.queued, 1);
        assert_eq!(
            (made.item.text.as_str(), made.item.status),
            ("summary", navak_core::model::QueueStatus::Queued)
        );
        assert_eq!(db.session(&from.id).unwrap().handoff_from, None);
        let listed = db.sessions(&SessionFilter::default()).unwrap();
        assert_eq!(listed.len(), 3);
        db.delete_session(&made.session.id).unwrap();
        assert_eq!(db.setting(&handoff_key(&made.session.id)).unwrap(), None);
    }

    #[test]
    fn a_handoff_should_be_stored_with_its_first_message_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let mut db = Db::open(&path).unwrap();
        let from = db.create_session(&new_session(r"C:\p")).unwrap();
        let to = codex_session();

        let made = hand_over(&mut db, &to, &from.id, "op-1", "# Handoff summary").unwrap();
        // The engine stops here, before anything else is written.
        drop(db);
        let mut db = Db::open(&path).unwrap();

        let texts: Vec<String> = db
            .queue(&made.session.id)
            .unwrap()
            .into_iter()
            .map(|i| i.text)
            .collect();
        assert_eq!(
            texts,
            ["# Handoff summary"],
            "the new session lost its first message"
        );

        // A failure while queueing the first message leaves no session behind.
        db.conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_queue BEFORE INSERT ON queue_items
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();
        let failed = hand_over(&mut db, &to, &from.id, "op-2", "# Second");
        db.conn.execute_batch("DROP TRIGGER fail_queue;").unwrap();
        let retried = hand_over(&mut db, &to, &from.id, "op-2", "# Second").unwrap();

        assert!(failed.is_err());
        assert!(retried.created, "the failed attempt left a record behind");
        assert_eq!(db.sessions(&SessionFilter::default()).unwrap().len(), 3);
    }

    #[test]
    fn a_repeat_for_another_agent_or_text_should_be_refused() {
        let mut db = Db::open_in_memory().unwrap();
        let from = db.create_session(&new_session(r"C:\p")).unwrap();
        let codex = codex_session();
        let claude = new_session(r"C:\p");

        let made = hand_over(&mut db, &codex, &from.id, "op-1", "summary").unwrap();
        let other_agent = hand_over(&mut db, &claude, &from.id, "op-1", "summary");
        let other_text = hand_over(&mut db, &codex, &from.id, "op-1", "edited");

        assert!(
            matches!(other_agent, Err(Error::HandoffConflict)),
            "a repeat for another agent answered with {other_agent:?}"
        );
        assert!(
            matches!(other_text, Err(Error::HandoffConflict)),
            "{other_text:?}"
        );
        assert_eq!(db.queue(&made.session.id).unwrap().len(), 1);
        assert_eq!(db.sessions(&SessionFilter::default()).unwrap().len(), 2);
    }

    #[test]
    fn a_repeat_after_the_session_was_deleted_should_create_nothing() {
        let mut db = Db::open_in_memory().unwrap();
        let from = db.create_session(&new_session(r"C:\p")).unwrap();
        let to = codex_session();
        let made = hand_over(&mut db, &to, &from.id, "op-1", "summary").unwrap();
        db.delete_session(&made.session.id).unwrap();

        let late = hand_over(&mut db, &to, &from.id, "op-1", "summary");
        let listed = db.sessions(&SessionFilter::default()).unwrap();

        assert!(
            matches!(late, Err(Error::HandoffDeleted)),
            "a late repeat answered with {late:?}"
        );
        assert_eq!(listed.len(), 1, "only the source is left");
    }

    #[test]
    fn a_repeat_should_find_its_message_whatever_was_queued_since() {
        let mut db = Db::open_in_memory().unwrap();
        let from = db.create_session(&new_session(r"C:\p")).unwrap();
        let to = codex_session();
        let made = hand_over(&mut db, &to, &from.id, "op-1", "summary").unwrap();
        for n in 0..300 {
            db.push_queue_item(&made.session.id, &format!("later {n}"))
                .unwrap();
        }

        let again = hand_over(&mut db, &to, &from.id, "op-1", "summary").unwrap();

        assert!(!again.created);
        assert_eq!(again.item.id, made.item.id);
        assert_eq!(db.queue(&made.session.id).unwrap().len(), 301);
    }

    #[test]
    fn the_operation_id_should_not_be_stored_or_echoed_as_given() {
        const ID: &str = "ghp_TestOnly1TestOnly1TestOnly1TestOnly1";
        let mut db = Db::open_in_memory().unwrap();
        let from = db.create_session(&new_session(r"C:\p")).unwrap();
        hand_over(&mut db, &codex_session(), &from.id, ID, "summary").unwrap();
        db.push_queue_item_once(
            &from.id,
            "one",
            &[],
            navak_core::model::DeliveryMode::AfterTurn,
            Some(ID),
            crate::RepeatWindow::default(),
        )
        .unwrap();

        let stored: Vec<(String, String)> = db
            .conn
            .prepare("SELECT key, value FROM settings")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        let reused = db
            .push_queue_item_once(
                &from.id,
                "two",
                &[],
                navak_core::model::DeliveryMode::AfterTurn,
                Some(ID),
                crate::RepeatWindow::default(),
            )
            .unwrap_err()
            .to_string();

        for (key, value) in &stored {
            assert!(
                !key.contains(ID) && !value.contains(ID),
                "stored as given: {key} = {value}"
            );
        }
        assert!(!reused.contains(ID), "echoed in {reused}");
    }

    #[test]
    fn an_unreadable_handoff_record_should_not_hide_the_session() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();
        db.set_setting(&handoff_key(&s.id), "{not json").unwrap();

        assert_eq!(db.session(&s.id).unwrap().handoff_from, None);
    }

    #[test]
    fn an_unreadable_worktree_record_should_not_hide_the_session() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();
        db.set_setting(&worktree_key(&s.id), "{not json").unwrap();

        assert_eq!(db.session(&s.id).unwrap().worktree, None);
    }

    #[test]
    fn sessions_in_dir_should_match_the_folder_and_below_in_any_case() {
        let mut db = Db::open_in_memory().unwrap();
        let wt = r"C:\Data\Worktrees\ab12\Репо";
        let at = db.create_session(&new_session(wt)).unwrap();
        let below = db
            .create_session(&new_session(r"c:/data/worktrees/AB12/репо/src"))
            .unwrap();
        db.create_session(&new_session(r"C:\Data\Worktrees\ab12\Репо2"))
            .unwrap();
        db.create_session(&new_session(r"C:\Data")).unwrap();

        let mut ids: Vec<SessionId> = db
            .sessions_in_dir(r"c:\data\worktrees\ab12\РЕПО\", 10)
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        ids.sort_by(|a, b| a.0.cmp(&b.0));
        let mut expected = vec![at.id, below.id];
        expected.sort_by(|a, b| a.0.cmp(&b.0));

        assert_eq!(ids, expected);
    }

    fn titles(db: &Db, filter: &SessionFilter) -> Vec<String> {
        db.sessions(filter)
            .unwrap()
            .into_iter()
            .map(|s| s.title)
            .collect()
    }

    fn seeded() -> (Db, ProjectId) {
        let mut db = Db::open_in_memory().unwrap();
        for (i, (cwd, title)) in [
            (r"C:\a", "fix 100% bug"),
            (r"C:\a", "Write docs"),
            (r"C:\b", "fix_login"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut new = new_session(cwd);
            new.title = Some(title.to_owned());
            if i == 2 {
                new.class = SessionClass::Background;
            }
            let s = db.create_session(&new).unwrap();
            db.touch_session(&s.id, 1000 + i as i64).unwrap();
        }
        let a = db.project_for_path(r"C:\a").unwrap().id;
        (db, a)
    }

    #[test]
    fn sessions_should_order_by_last_activity_descending() {
        let (db, _) = seeded();

        assert_eq!(
            titles(&db, &SessionFilter::default()),
            ["fix_login", "Write docs", "fix 100% bug"]
        );
    }

    #[test]
    fn sessions_should_filter_by_project_and_class() {
        let (db, a) = seeded();
        let by_project = SessionFilter {
            project: Some(a),
            ..SessionFilter::default()
        };
        let by_class = SessionFilter {
            class: Some(SessionClass::Background),
            ..SessionFilter::default()
        };

        assert_eq!(
            (titles(&db, &by_project), titles(&db, &by_class)),
            (
                vec!["Write docs".to_owned(), "fix 100% bug".to_owned()],
                vec!["fix_login".to_owned()]
            )
        );
    }

    #[test]
    fn sessions_should_match_query_case_insensitively_and_literally() {
        let (db, _) = seeded();
        let query = |q: &str| SessionFilter {
            query: Some(q.to_owned()),
            ..SessionFilter::default()
        };

        assert_eq!(
            (
                titles(&db, &query("WRITE")),
                titles(&db, &query("100%")),
                titles(&db, &query("x_l"))
            ),
            (
                vec!["Write docs".to_owned()],
                vec!["fix 100% bug".to_owned()],
                vec!["fix_login".to_owned()]
            )
        );
    }

    #[test]
    fn sessions_should_match_a_cyrillic_query_in_any_letter_case() {
        let mut db = Db::open_in_memory().unwrap();
        let mut new = new_session(r"C:\p");
        new.title = Some("Починить Сборку".to_owned());
        db.create_session(&new).unwrap();
        let query = |q: &str| SessionFilter {
            query: Some(q.to_owned()),
            ..SessionFilter::default()
        };

        assert_eq!(
            (
                titles(&db, &query("сборку")).len(),
                titles(&db, &query("ПОЧИНИТЬ")).len()
            ),
            (1, 1)
        );
    }

    #[test]
    fn archive_session_should_refuse_a_working_session_or_one_with_messages_waiting() {
        let mut db = Db::open_in_memory().unwrap();
        let idle = db.create_session(&new_session(r"C:\p")).unwrap();
        db.set_session_state(&idle.id, SessionState::Idle, None)
            .unwrap();
        let waiting = db.create_session(&new_session(r"C:\p")).unwrap();
        db.push_queue_item(&waiting.id, "later").unwrap();
        let asleep = db.create_session(&new_session(r"C:\p")).unwrap();

        let results = (
            matches!(db.archive_session(&idle.id), Err(Error::SessionBusy(_))),
            matches!(db.archive_session(&waiting.id), Err(Error::SessionBusy(_))),
            db.archive_session(&asleep.id).unwrap(),
            db.archive_session(&asleep.id).unwrap(),
        );

        assert_eq!(results, (true, true, true, false));
    }

    #[test]
    fn a_user_message_should_clear_unread_and_leave_the_archive() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();
        db.archive_session(&s.id).unwrap();
        db.record_turn_end(&s.id, Some(&AttentionReason::TurnFinished), None, 5)
            .unwrap();

        let changed = db.note_user_message(&s.id).unwrap();
        let again = db.note_user_message(&s.id).unwrap();
        let stored = db.session(&s.id).unwrap();

        assert_eq!(
            (changed, again, stored.archived, stored.unread_since),
            (true, false, false, None)
        );
    }

    #[test]
    fn a_custom_title_should_show_over_the_automatic_one_until_cleared() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();

        db.set_custom_title(&s.id, Some("Mine")).unwrap();
        db.set_session_title(&s.id, "auto").unwrap();
        let custom = db.session(&s.id).unwrap();
        db.set_custom_title(&s.id, None).unwrap();
        let cleared = db.session(&s.id).unwrap();

        assert_eq!(
            (
                custom.title.as_str(),
                custom.custom_title.as_deref(),
                cleared.title.as_str(),
                cleared.custom_title
            ),
            ("Mine", Some("Mine"), "auto", None)
        );
    }

    #[test]
    fn mark_changes_should_fail_for_an_unknown_session() {
        let mut db = Db::open_in_memory().unwrap();
        let id = SessionId("nope".to_owned());

        assert!(
            matches!(
                db.set_session_pinned(&id, true),
                Err(Error::SessionNotFound(_))
            ) && matches!(db.mark_session_read(&id), Err(Error::SessionNotFound(_)))
                && matches!(db.archive_session(&id), Err(Error::SessionNotFound(_)))
        );
    }

    #[test]
    fn sessions_should_page_with_limit_and_offset() {
        let (db, _) = seeded();
        let page = SessionFilter {
            limit: 1,
            offset: 1,
            ..SessionFilter::default()
        };

        assert_eq!(titles(&db, &page), ["Write docs"]);
    }

    #[test]
    fn count_sessions_should_count_what_the_filter_matches() {
        let (db, a) = seeded();
        let in_a = SessionFilter {
            project: Some(a),
            limit: 1,
            ..SessionFilter::default()
        };
        let titled = SessionFilter {
            query: Some("fix".to_owned()),
            ..SessionFilter::default()
        };

        assert_eq!(
            (
                db.count_sessions(&SessionFilter::default()).unwrap(),
                db.count_sessions(&in_a).unwrap(),
                db.count_sessions(&titled).unwrap()
            ),
            (3, 2, 2)
        );
    }

    #[test]
    fn id_prefix_should_match_only_that_prefix() {
        let (db, _) = seeded();
        let all = db.sessions(&SessionFilter::default()).unwrap();
        let target = &all[1].id;
        let prefix = &target.as_str()[..8];

        let by_prefix = |prefix: &str| SessionFilter {
            id_prefix: Some(prefix.to_owned()),
            ..SessionFilter::default()
        };

        let found = db.sessions(&by_prefix(prefix)).unwrap();
        let counted = db.count_sessions(&by_prefix(prefix)).unwrap();
        let none = db.sessions(&by_prefix("zzzz")).unwrap();

        assert!(
            found.iter().any(|s| s.id == *target)
                && found.iter().all(|s| s.id.as_str().starts_with(prefix))
                && counted == found.len() as u64
                && none.is_empty()
        );
    }

    #[test]
    fn the_agent_session_id_should_find_only_the_session_of_that_conversation() {
        let (mut db, _) = seeded();
        let all = db.sessions(&SessionFilter::default()).unwrap();
        db.set_agent_session_id(&all[1].id, "conv-1").unwrap();
        db.set_agent_session_id(&all[2].id, "conv-2").unwrap();
        let by = |id: &str| SessionFilter {
            agent_session_id: Some(id.to_owned()),
            ..SessionFilter::default()
        };

        let found = db.sessions(&by("conv-1")).unwrap();
        let counted = db.count_sessions(&by("conv-1")).unwrap();
        let none = db.sessions(&by("conv")).unwrap();
        let ids = db
            .session_ids_by_agent_ids(&[
                (all[1].agent, "conv-1".to_owned()),
                (all[2].agent, "conv-2".to_owned()),
                (all[2].agent, "conv-3".to_owned()),
            ])
            .unwrap();

        assert_eq!(
            found.iter().map(|s| &s.id).collect::<Vec<_>>(),
            [&all[1].id]
        );
        assert_eq!(counted, 1);
        assert!(none.is_empty());
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[&(all[2].agent, "conv-2".to_owned())], all[2].id);
    }

    #[test]
    fn sessions_with_queued_should_skip_sessions_without_waiting_messages() {
        let (mut db, _) = seeded();
        let all = db.sessions(&SessionFilter::default()).unwrap();
        let waiting = db.push_queue_item(&all[0].id, "x").unwrap();
        let sent = db.push_queue_item(&all[1].id, "y").unwrap();
        db.set_queue_status(sent.id, navak_core::model::QueueStatus::Done)
            .unwrap();

        let found: Vec<_> = db
            .sessions_with_queued()
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();

        assert_eq!(found, [waiting.session_id]);
    }

    #[test]
    fn sessions_should_filter_by_state_and_origin() {
        let (mut db, _) = seeded();
        let id = db.sessions(&SessionFilter::default()).unwrap()[0]
            .id
            .clone();
        db.set_session_state(&id, SessionState::Idle, None).unwrap();
        let filter = SessionFilter {
            state: Some(SessionState::Idle),
            origin: Some(SessionOrigin::Navak),
            ..SessionFilter::default()
        };

        assert_eq!(titles(&db, &filter), ["fix_login"]);
    }
}

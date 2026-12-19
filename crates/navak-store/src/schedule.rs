//! Scheduled tasks: `schedule_tasks` (one row per task, with the instant up to which its
//! start times have been handled) and `schedule_runs` (one row per start time handled:
//! run, skipped, overlapped or stopped).
//!
//! Schema step 22 gives each task a global identity and an execution owner. Older
//! engines must refuse this schema because their schedulers cannot check ownership.
//!
//! `UNIQUE (task_id, slot)` is what keeps a start time from running twice: a run is
//! claimed by inserting its row before anything starts, and a second claim of the same
//! start time, after any restart, inserts nothing.
//!
//! No error of this module carries a prompt, a name or a folder.

use navak_core::model::{AgentKind, SessionId, Timestamp};
use navak_core::schedule::{
    DEFAULT_CATCH_UP_DAYS, ImportKey, MAX_TASKS, RunReason, RunStatus, ScheduleRun, ScheduledTask,
    TaskDraft, TaskLimit,
};
use rusqlite::{OptionalExtension as _, Row, TransactionBehavior, params};

use crate::codec::Stored as _;
use crate::db::Db;
use crate::error::{Error, Result};

pub(crate) mod ownership;
pub use ownership::ScheduleIdentity;

/// Most runs one listing returns.
pub const MAX_RUNS_LISTED: usize = 200;

const TABLES: &str = r"
CREATE TABLE IF NOT EXISTS schedule_tasks (
    id              INTEGER PRIMARY KEY,
    name            TEXT NOT NULL,
    description     TEXT,
    prompt          TEXT NOT NULL,
    cron            TEXT,
    time_zone       TEXT NOT NULL,
    cwd             TEXT,
    agent           TEXT NOT NULL,
    model           TEXT,
    permission_mode TEXT,
    enabled         INTEGER NOT NULL,
    max_run_secs    INTEGER,
    max_turns       INTEGER,
    catch_up_days   INTEGER NOT NULL,
    import_name     TEXT,
    import_sha256   TEXT,
    -- Every start time at or before this instant (Unix ms) has been handled.
    last_seen       INTEGER NOT NULL,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS schedule_runs (
    id          INTEGER PRIMARY KEY,
    task_id     INTEGER NOT NULL REFERENCES schedule_tasks(id) ON DELETE CASCADE,
    -- The start time (Unix ms); one row per task and start time, ever.
    slot        INTEGER NOT NULL,
    last_slot   INTEGER,
    slot_count  INTEGER NOT NULL DEFAULT 1,
    status      TEXT NOT NULL,
    reason      TEXT NOT NULL,
    started_at  INTEGER,
    finished_at INTEGER,
    -- No foreign key: the record of a run outlives its session.
    session_id  TEXT,
    UNIQUE (task_id, slot)
);
CREATE INDEX IF NOT EXISTS schedule_runs_task ON schedule_runs(task_id, id);
CREATE INDEX IF NOT EXISTS schedule_runs_running ON schedule_runs(status)
    WHERE status = 'running';
";

/// Creates the tables when they are missing; see the module's documentation.
///
/// A table written by an engine of protocols 1.30 and 1.31 carries an `account` column
/// naming the account profile a task ran under. Profiles are gone, so the column is
/// dropped and every task keeps running under the user's own sign-in. Older engines
/// never see the result: schema step 9 already made them refuse the database.
pub(crate) fn ensure_tables(conn: &rusqlite::Connection) -> Result<()> {
    conn.execute_batch(TABLES)?;
    let has_account: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('schedule_tasks') WHERE name = 'account')",
        [],
        |row| row.get(0),
    )?;
    if has_account {
        conn.execute_batch("ALTER TABLE schedule_tasks DROP COLUMN account;")?;
    }
    // The custom provider of a task (protocol 1.33); NULL: the built-in provider of its
    // agent. Added at open: an engine that does not know it never opens the database,
    // because schema step 10 already makes it refuse.
    let has_provider: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('schedule_tasks') WHERE name = 'provider')",
        [],
        |row| row.get(0),
    )?;
    if !has_provider {
        conn.execute_batch("ALTER TABLE schedule_tasks ADD COLUMN provider TEXT;")?;
    }
    Ok(())
}

/// A start time that will not run, to be recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkippedSlots {
    /// The task.
    pub task_id: i64,
    /// The earliest start time of the group.
    pub first: Timestamp,
    /// The latest; equal to `first` for one start time.
    pub last: Timestamp,
    /// How many start times.
    pub count: u32,
    /// [`RunStatus::Skipped`] or [`RunStatus::Overlapped`].
    pub status: RunStatus,
    /// Why.
    pub reason: RunReason,
    /// When it was recorded (Unix ms).
    pub at: Timestamp,
}

/// One planned history write, using the task settings observed by the scheduler.
pub enum ScheduleSlot {
    /// Claim an exclusive run before launching its session.
    Start {
        /// Scheduled or manual start time.
        slot: Timestamp,
        /// Why this slot is starting.
        reason: RunReason,
        /// Claim time.
        at: Timestamp,
    },
    /// Record a group of skipped slots.
    Skip(SkippedSlots),
}

/// Which runs a listing returns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunFilter {
    /// Only runs of this task.
    pub task_id: Option<i64>,
    /// Only runs older than this run id ([`RunRows::next_before`]).
    pub before: Option<i64>,
    /// Most runs; at most [`MAX_RUNS_LISTED`].
    pub limit: usize,
}

/// A page of runs, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunRows {
    /// The runs.
    pub runs: Vec<ScheduleRun>,
    /// The cursor of the next page; none when this page is the last.
    pub next_before: Option<i64>,
}

const TASK_COLUMNS: &str = "id, name, description, prompt, cron, time_zone, cwd, agent, model,
    permission_mode, enabled, max_run_secs, max_turns, catch_up_days, import_name, import_sha256,
    created_at, updated_at, provider";

fn task_from_row(row: &Row<'_>) -> rusqlite::Result<ScheduledTask> {
    let agent: String = row.get(7)?;
    let import_name: Option<String> = row.get(14)?;
    let import_sha: Option<String> = row.get(15)?;
    Ok(ScheduledTask {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        prompt: row.get(3)?,
        cron: row.get(4)?,
        time_zone: row.get(5)?,
        cwd: row.get(6)?,
        agent: AgentKind::from_db(&agent).unwrap_or(AgentKind::Claude),
        model: row.get(8)?,
        permission_mode: row.get(9)?,
        enabled: row.get(10)?,
        max_run_secs: row.get(11)?,
        max_turns: row.get(12)?,
        catch_up_days: row.get(13)?,
        import_key: import_name
            .zip(import_sha)
            .map(|(name, prompt_sha256)| ImportKey {
                name,
                prompt_sha256,
            }),
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
        provider: crate::codec::provider_column(row, 18)?,
    })
}

const RUN_COLUMNS: &str =
    "id, task_id, slot, last_slot, slot_count, status, reason, started_at, finished_at, session_id";

fn run_from_row(row: &Row<'_>) -> rusqlite::Result<ScheduleRun> {
    let status: String = row.get(5)?;
    let reason: String = row.get(6)?;
    let session: Option<String> = row.get(9)?;
    Ok(ScheduleRun {
        id: row.get(0)?,
        task_id: row.get(1)?,
        slot: row.get(2)?,
        last_slot: row.get(3)?,
        slot_count: row.get(4)?,
        status: RunStatus::parse(&status),
        reason: RunReason::parse(&reason),
        started_at: row.get(7)?,
        finished_at: row.get(8)?,
        session_id: session.map(SessionId),
    })
}

fn read_task(conn: &rusqlite::Connection, id: i64) -> Result<ScheduledTask> {
    conn.prepare_cached(&format!(
        "SELECT {TASK_COLUMNS} FROM schedule_tasks WHERE id = ?1"
    ))?
    .query_row([id], task_from_row)
    .optional()?
    .ok_or(Error::ScheduleTaskNotFound(id))
}

fn schedule_still_current(
    conn: &rusqlite::Connection,
    expected: &ScheduledTask,
    cursor: Option<Timestamp>,
) -> Result<bool> {
    let current = conn
        .prepare_cached(&format!(
            "SELECT {TASK_COLUMNS}, last_seen FROM schedule_tasks WHERE id=?1"
        ))?
        .query_row([expected.id], |row| {
            Ok((task_from_row(row)?, row.get::<_, Timestamp>(19)?))
        })
        .optional()?;
    Ok(current.is_some_and(|(task, last_seen)| {
        task == *expected && cursor.is_none_or(|at| at == last_seen)
    }))
}

fn read_run(conn: &rusqlite::Connection, id: i64) -> Result<ScheduleRun> {
    conn.prepare_cached(&format!(
        "SELECT {RUN_COLUMNS} FROM schedule_runs WHERE id = ?1"
    ))?
    .query_row([id], run_from_row)
    .optional()?
    .ok_or(Error::ScheduleRunNotFound(id))
}

fn has_running(conn: &rusqlite::Connection, task_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM schedule_runs WHERE task_id = ?1 AND status = 'running')",
        )?
        .query_row([task_id], |row| row.get(0))?)
}

impl Db {
    /// Every task, oldest first; at most [`MAX_TASKS`].
    ///
    /// # Errors
    /// A database error.
    pub fn schedule_tasks(&self) -> Result<Vec<ScheduledTask>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {TASK_COLUMNS} FROM schedule_tasks ORDER BY id LIMIT ?1"
        ))?;
        let rows = statement.query_map([MAX_TASKS as i64], task_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Tasks whose timer belongs to this installation. Listing for display includes all tasks.
    ///
    /// # Errors
    /// A database error.
    pub fn local_schedule_tasks(&self) -> Result<Vec<ScheduledTask>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {TASK_COLUMNS} FROM schedule_tasks WHERE id IN
             (SELECT task_id FROM schedule_owners WHERE owner=?1) ORDER BY id LIMIT ?2"
        ))?;
        let rows =
            statement.query_map(params![&self.machine.0, MAX_TASKS as i64], task_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Get the owner's task for an explicit run, including when its timer is disabled.
    ///
    /// # Errors
    /// [`Error::ScheduleTaskNotFound`], [`Error::ScheduleNotOwned`] or a database error.
    pub fn local_schedule_task(&self, id: i64) -> Result<ScheduledTask> {
        let task = self.schedule_task(id)?;
        ownership::require(&self.conn, id, &self.machine)?;
        Ok(task)
    }

    /// One task.
    ///
    /// # Errors
    /// [`Error::ScheduleTaskNotFound`] or a database error.
    pub fn schedule_task(&self, id: i64) -> Result<ScheduledTask> {
        read_task(&self.conn, id)
    }

    /// For every task, the instant up to which its start times have been handled.
    ///
    /// # Errors
    /// A database error.
    pub fn schedule_cursors(&self) -> Result<Vec<(i64, Timestamp)>> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT id, last_seen FROM schedule_tasks ORDER BY id")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Moves the cursor of each named task to `at`: their start times up to `at` have
    /// been handled. The engine passes the current time even when it is earlier than
    /// the stored cursor (the clock went back); a start time that already ran cannot run
    /// again anyway, because its run row exists.
    ///
    /// # Errors
    /// A database error.
    pub fn advance_schedule_cursors(&mut self, ids: &[i64], at: Timestamp) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut statement = tx.prepare_cached(
                "UPDATE schedule_tasks SET last_seen = ?2 WHERE id = ?1 AND last_seen <> ?2
                 AND EXISTS(SELECT 1 FROM schedule_owners WHERE task_id=?1 AND owner=?3)",
            )?;
            for id in ids {
                statement.execute(params![id, at, &self.machine.0])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Advance only tasks whose schedule and cursor still match this tick. Switching a
    /// task on while a different one starts must keep the new cursor.
    ///
    /// # Errors
    /// A database error.
    pub fn advance_current_schedule_cursors(
        &mut self,
        tasks: &[(ScheduledTask, Timestamp)],
        at: Timestamp,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (task, cursor) in tasks {
            if *cursor != at && schedule_still_current(&tx, task, Some(*cursor))? {
                tx.prepare_cached(
                    "UPDATE schedule_tasks SET last_seen=?1 WHERE id=?2
                    AND EXISTS(SELECT 1 FROM schedule_owners WHERE task_id=?2 AND owner=?3)",
                )?
                .execute(params![at, task.id, &self.machine.0])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Record an automatic or manual decision only if the owner has kept the settings
    /// being acted on. A scheduled tick is also bound to its original catch-up cursor.
    ///
    /// # Errors
    /// [`Error::ScheduleTaskChanged`] for a discarded plan, [`Error::ScheduleNotOwned`]
    /// for a foreign task, [`Error::ScheduleTaskBusy`] for an overlapping start, or a database error.
    pub fn record_current_schedule_slot(
        &mut self,
        task: &ScheduledTask,
        cursor: Option<Timestamp>,
        action: ScheduleSlot,
    ) -> Result<Option<ScheduleRun>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !schedule_still_current(&tx, task, cursor)? {
            return Err(Error::ScheduleTaskChanged(task.id));
        }
        ownership::require(&tx, task.id, &self.machine)?;
        let run = match action {
            ScheduleSlot::Start { slot, reason, at } => {
                Self::insert_claim(&tx, task.id, slot, reason, at, true)?
            }
            ScheduleSlot::Skip(skip) if skip.task_id == task.id => Self::insert_skip(&tx, &skip)?,
            ScheduleSlot::Skip(_) => return Err(Error::ScheduleTaskChanged(task.id)),
        };
        tx.commit()?;
        Ok(run)
    }

    /// Creates a task (`draft.id` absent) or replaces one, whole. A new task, or one
    /// switched on, has its cursor at `now`: nothing before it is caught up.
    ///
    /// # Errors
    /// [`Error::ScheduleInvalid`], [`Error::ScheduleFull`], [`Error::ScheduleTaskNotFound`]
    /// or a database error. A second import of an existing key returns
    /// [`Error::ScheduleAlreadyImported`].
    pub fn save_schedule_task(
        &mut self,
        draft: &TaskDraft,
        import_key: Option<&ImportKey>,
        now: Timestamp,
    ) -> Result<ScheduledTask> {
        draft.check().map_err(Error::ScheduleInvalid)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let catch_up = draft.catch_up_days.unwrap_or(DEFAULT_CATCH_UP_DAYS);
        let name = draft.name.trim();
        let id = match draft.id {
            None => {
                // Other importers may have seen the same preview. The write lock covers this
                // lookup, the task insert and creation of its ownership record.
                if let Some(key) = import_key {
                    let already: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM schedule_tasks WHERE import_name=?1 AND import_sha256=?2)",
                        params![key.name, key.prompt_sha256],
                        |row| row.get(0),
                    )?;
                    if already {
                        return Err(Error::ScheduleAlreadyImported);
                    }
                }
                let count: i64 =
                    tx.query_row("SELECT COUNT(*) FROM schedule_tasks", [], |row| row.get(0))?;
                if count >= MAX_TASKS as i64 {
                    return Err(Error::ScheduleFull);
                }
                tx.prepare_cached(
                    "INSERT INTO schedule_tasks (name, description, prompt, cron, time_zone, cwd,
                         agent, model, permission_mode, enabled, max_run_secs, max_turns,
                         catch_up_days, import_name, import_sha256, last_seen, created_at,
                         updated_at, provider)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                         ?16, ?16, ?16, ?17)",
                )?
                .execute(params![
                    name,
                    draft.description,
                    draft.prompt,
                    draft.cron,
                    draft.time_zone,
                    draft.cwd,
                    draft.agent.as_db(),
                    draft.model,
                    draft.permission_mode,
                    draft.enabled,
                    draft.max_run_secs,
                    draft.max_turns,
                    catch_up,
                    import_key.map(|k| k.name.as_str()),
                    import_key.map(|k| k.prompt_sha256.as_str()),
                    now,
                    draft.provider.as_ref().map(|p| p.as_str()),
                ])?;
                let id = tx.last_insert_rowid();
                ownership::create(&tx, id, &self.machine)?;
                id
            }
            Some(id) => {
                let before = read_task(&tx, id)?;
                let switched_on = draft.enabled && !before.enabled;
                tx.prepare_cached(
                    "UPDATE schedule_tasks SET name = ?2, description = ?3, prompt = ?4,
                         cron = ?5, time_zone = ?6, cwd = ?7, agent = ?8, model = ?9,
                         permission_mode = ?10, enabled = ?11, max_run_secs = ?12,
                         max_turns = ?13, catch_up_days = ?14, updated_at = ?15,
                         last_seen = CASE WHEN ?16 THEN ?15 ELSE last_seen END,
                         provider = ?17
                     WHERE id = ?1",
                )?
                .execute(params![
                    id,
                    name,
                    draft.description,
                    draft.prompt,
                    draft.cron,
                    draft.time_zone,
                    draft.cwd,
                    draft.agent.as_db(),
                    draft.model,
                    draft.permission_mode,
                    draft.enabled,
                    draft.max_run_secs,
                    draft.max_turns,
                    catch_up,
                    now,
                    switched_on,
                    draft.provider.as_ref().map(|p| p.as_str()),
                ])?;
                id
            }
        };
        let task = read_task(&tx, id)?;
        tx.commit()?;
        Ok(task)
    }

    /// Switches a task on or off. Switching on puts its cursor at `now`, so the time it
    /// spent off is not caught up.
    ///
    /// # Errors
    /// [`Error::ScheduleInvalid`] when a task without a schedule or a folder is switched
    /// on, [`Error::ScheduleTaskNotFound`] or a database error.
    pub fn set_schedule_enabled(
        &mut self,
        id: i64,
        enabled: bool,
        now: Timestamp,
    ) -> Result<ScheduledTask> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = read_task(&tx, id)?;
        if enabled && (before.cron.is_none() || before.cwd.is_none()) {
            return Err(Error::ScheduleInvalid(TaskLimit::EnabledIncomplete));
        }
        if before.enabled != enabled {
            tx.prepare_cached(
                "UPDATE schedule_tasks SET enabled = ?2, updated_at = ?3,
                     last_seen = CASE WHEN ?2 THEN ?3 ELSE last_seen END
                 WHERE id = ?1",
            )?
            .execute(params![id, enabled, now])?;
        }
        let task = read_task(&tx, id)?;
        tx.commit()?;
        Ok(task)
    }

    /// Deletes an owned task and its runs. Refused while a run of it is going.
    ///
    /// # Errors
    /// [`Error::ScheduleNotOwned`], [`Error::ScheduleTaskBusy`], [`Error::ScheduleTaskNotFound`]
    /// or a database error.
    pub fn delete_schedule_task(&mut self, id: i64) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        read_task(&tx, id)?;
        ownership::require(&tx, id, &self.machine)?;
        if has_running(&tx, id)? {
            return Err(Error::ScheduleTaskBusy(id));
        }
        tx.execute("DELETE FROM schedule_tasks WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Claims the start time `slot` of a task for a run that starts now: the row is
    /// written, `running`, before anything starts. `None` when the start time already has
    /// a row (it ran, was skipped, or was claimed before a restart): nothing may start.
    ///
    /// With `exclusive`, the claim is also refused ([`Error::ScheduleTaskBusy`]) while
    /// another run of the task is going.
    ///
    /// # Errors
    /// [`Error::ScheduleTaskNotFound`], [`Error::ScheduleNotOwned`], [`Error::ScheduleTaskBusy`]
    /// or a database error.
    pub fn claim_schedule_run(
        &mut self,
        task_id: i64,
        slot: Timestamp,
        reason: RunReason,
        at: Timestamp,
        exclusive: bool,
    ) -> Result<Option<ScheduleRun>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        read_task(&tx, task_id)?;
        ownership::require(&tx, task_id, &self.machine)?;
        let run = Self::insert_claim(&tx, task_id, slot, reason, at, exclusive)?;
        tx.commit()?;
        Ok(run)
    }

    fn insert_claim(
        conn: &rusqlite::Connection,
        task_id: i64,
        slot: Timestamp,
        reason: RunReason,
        at: Timestamp,
        exclusive: bool,
    ) -> Result<Option<ScheduleRun>> {
        if exclusive && has_running(conn, task_id)? {
            return Err(Error::ScheduleTaskBusy(task_id));
        }
        let inserted = conn
            .prepare_cached(
                "INSERT OR IGNORE INTO schedule_runs (task_id, slot, status, reason, started_at)
                 VALUES (?1, ?2, 'running', ?3, ?4)",
            )?
            .execute(params![task_id, slot, reason.as_str(), at])?;
        if inserted == 0 {
            return Ok(None);
        }
        read_run(conn, conn.last_insert_rowid()).map(Some)
    }

    /// Records start times that will not run. A start time that already has a row keeps
    /// it; `None` then.
    ///
    /// # Errors
    /// A database error.
    pub fn record_schedule_skip(&mut self, skip: &SkippedSlots) -> Result<Option<ScheduleRun>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !ownership::owns(&tx, skip.task_id, &self.machine)? {
            return Ok(None);
        }
        let result = Self::insert_skip(&tx, skip)?;
        tx.commit()?;
        Ok(result)
    }

    fn insert_skip(
        conn: &rusqlite::Connection,
        skip: &SkippedSlots,
    ) -> Result<Option<ScheduleRun>> {
        let inserted = conn
            .prepare_cached(
                "INSERT OR IGNORE INTO schedule_runs
                     (task_id, slot, last_slot, slot_count, status, reason, finished_at)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
                 WHERE EXISTS (SELECT 1 FROM schedule_tasks WHERE id = ?1)",
            )?
            .execute(params![
                skip.task_id,
                skip.first,
                (skip.last != skip.first).then_some(skip.last),
                skip.count.max(1),
                skip.status.as_str(),
                skip.reason.as_str(),
                skip.at,
            ])?;
        if inserted == 0 {
            return Ok(None);
        }
        read_run(conn, conn.last_insert_rowid()).map(Some)
    }

    /// Notes the session an owned run started.
    ///
    /// # Errors
    /// [`Error::ScheduleRunNotFound`], [`Error::ScheduleNotOwned`] or a database error.
    pub fn attach_schedule_session(
        &mut self,
        run_id: i64,
        session: &SessionId,
    ) -> Result<ScheduleRun> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut run = read_run(&tx, run_id)?;
        ownership::require(&tx, run.task_id, &self.machine)?;
        tx.prepare_cached("UPDATE schedule_runs SET session_id = ?2 WHERE id = ?1")?
            .execute(params![run_id, session.as_str()])?;
        tx.commit()?;
        run.session_id = Some(session.clone());
        Ok(run)
    }

    /// Ends a running run. `None` when it is not running (already ended): nothing changes.
    ///
    /// # Errors
    /// [`Error::ScheduleRunNotFound`] or a database error.
    pub fn finish_schedule_run(
        &mut self,
        run_id: i64,
        status: RunStatus,
        reason: RunReason,
        at: Timestamp,
    ) -> Result<Option<ScheduleRun>> {
        let changed = self
            .conn
            .prepare_cached(
                "UPDATE schedule_runs SET status = ?2, reason = ?3, finished_at = ?4
                 WHERE id = ?1 AND status = 'running' AND task_id IN
                     (SELECT task_id FROM schedule_owners WHERE owner=?5)",
            )?
            .execute(params![
                run_id,
                status.as_str(),
                reason.as_str(),
                at,
                &self.machine.0
            ])?;
        let run = read_run(&self.conn, run_id)?;
        Ok((changed > 0).then_some(run))
    }

    /// One run.
    ///
    /// # Errors
    /// [`Error::ScheduleRunNotFound`] or a database error.
    pub fn schedule_run(&self, id: i64) -> Result<ScheduleRun> {
        read_run(&self.conn, id)
    }

    /// The newest run of each task that has one, by task id: one row per task, read
    /// through the `(task_id, id)` index.
    ///
    /// # Errors
    /// A database error.
    pub fn latest_schedule_runs(&self) -> Result<std::collections::HashMap<i64, ScheduleRun>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {RUN_COLUMNS} FROM schedule_runs
             WHERE id IN (SELECT MAX(id) FROM schedule_runs GROUP BY task_id)"
        ))?;
        let rows = statement.query_map([], run_from_row)?;
        rows.map(|run| run.map(|run| (run.task_id, run)))
            .collect::<rusqlite::Result<_>>()
            .map_err(Into::into)
    }

    /// The newest run of one task; `None` when it never ran.
    ///
    /// # Errors
    /// A database error.
    pub fn latest_schedule_run(&self, task_id: i64) -> Result<Option<ScheduleRun>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT {RUN_COLUMNS} FROM schedule_runs WHERE task_id = ?1 ORDER BY id DESC LIMIT 1"
            ))?
            .query_row([task_id], run_from_row)
            .optional()?)
    }

    /// Runs going on at this installation, oldest first. Foreign snapshots remain in run history.
    ///
    /// # Errors
    /// A database error.
    pub fn running_schedule_runs(&self) -> Result<Vec<ScheduleRun>> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {RUN_COLUMNS} FROM schedule_runs WHERE status = 'running'
             AND task_id IN (SELECT task_id FROM schedule_owners WHERE owner=?1) ORDER BY id"
        ))?;
        let rows = statement.query_map([&self.machine.0], run_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Runs, newest first.
    ///
    /// # Errors
    /// A database error.
    pub fn schedule_runs(&self, filter: &RunFilter) -> Result<RunRows> {
        let limit = filter.limit.clamp(1, MAX_RUNS_LISTED);
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {RUN_COLUMNS} FROM schedule_runs
             WHERE (?1 IS NULL OR task_id = ?1) AND (?2 IS NULL OR id < ?2)
             ORDER BY id DESC LIMIT ?3"
        ))?;
        let rows = statement.query_map(
            params![filter.task_id, filter.before, limit as i64 + 1],
            run_from_row,
        )?;
        let mut runs: Vec<ScheduleRun> = rows.collect::<rusqlite::Result<_>>()?;
        let next_before = if runs.len() > limit {
            runs.truncate(limit);
            runs.last().map(|run| run.id)
        } else {
            None
        };
        Ok(RunRows { runs, next_before })
    }

    /// Ends every run the previous engine left going as interrupted: its session was put
    /// to sleep with the engine. Returns them as ended.
    ///
    /// # Errors
    /// A database error.
    pub fn recover_schedule_runs(&mut self, at: Timestamp) -> Result<Vec<ScheduleRun>> {
        let running = self.running_schedule_runs()?;
        let mut ended = Vec::with_capacity(running.len());
        for run in running {
            if let Some(run) = self.finish_schedule_run(
                run.id,
                RunStatus::Interrupted,
                RunReason::EngineStopped,
                at,
            )? {
                ended.push(run);
            }
        }
        Ok(ended)
    }

    /// The keys of tasks imported from Claude Desktop.
    ///
    /// # Errors
    /// A database error.
    pub fn schedule_import_keys(&self) -> Result<Vec<ImportKey>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT import_name, import_sha256 FROM schedule_tasks
             WHERE import_name IS NOT NULL AND import_sha256 IS NOT NULL",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(ImportKey {
                name: row.get(0)?,
                prompt_sha256: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(enabled: bool) -> TaskDraft {
        TaskDraft {
            id: None,
            name: "report".to_owned(),
            description: None,
            prompt: "write it".to_owned(),
            cron: Some("0 9 * * *".to_owned()),
            time_zone: "Asia/Yerevan".to_owned(),
            cwd: Some(r"C:\p".to_owned()),
            agent: AgentKind::Claude,
            model: None,
            provider: None,
            permission_mode: None,
            enabled,
            max_run_secs: None,
            max_turns: Some(5),
            catch_up_days: None,
        }
    }

    #[test]
    fn migration_assigns_legacy_tasks_once_and_a_missing_owner_stays_unassigned() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let (task, history) = {
            let mut old = rusqlite::Connection::open(&path).unwrap();
            crate::migrate::migrate(&mut old, &crate::migrate::MIGRATIONS[..21]).unwrap();
            ensure_tables(&old).unwrap();
            old.execute_batch(
                "INSERT INTO schedule_tasks(id, name, prompt, cron, time_zone, agent, enabled,
                     max_turns, catch_up_days, last_seen, created_at, updated_at)
                 VALUES(7, 'report', 'write it', '0 9 * * *', 'Asia/Yerevan', 'codex', 1,
                     5, 1, 100, 100, 100);
                 INSERT INTO schedule_runs(id, task_id, slot, status, reason, started_at, finished_at)
                 VALUES(11, 7, 101, 'done', 'manual', 101, 102);",
            )
            .unwrap();
            let saved = read_task(&old, 7).unwrap();
            let history = read_run(&old, 11).unwrap();
            // Interrupt the real upgrade from v21, then retry against the same marker.
            old.execute_batch("CREATE VIEW schedule_owners AS SELECT 1")
                .unwrap();
            (saved, history)
        };
        let installation = crate::installation::read(&path).unwrap();
        assert!(Db::open(&path).is_err());
        {
            let old = rusqlite::Connection::open(&path).unwrap();
            let version: i64 = old
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert_eq!(version, 21);
            old.execute_batch("DROP VIEW schedule_owners").unwrap();
        }
        let identity = {
            let db = Db::open(&path).unwrap();
            assert_eq!(db.installation_id(), &installation);
            assert_eq!(db.local_schedule_task(task.id).unwrap(), task);
            assert_eq!(db.schedule_run(history.id).unwrap(), history);
            db.schedule_identity(task.id).unwrap().unwrap()
        };
        assert_eq!(identity.owner, installation);
        {
            let db = Db::open(&path).unwrap();
            assert_eq!(db.schedule_identity(task.id).unwrap(), Some(identity));
            db.conn
                .execute("DELETE FROM schedule_owners WHERE task_id=?1", [task.id])
                .unwrap();
        }
        let mut db = Db::open(&path).unwrap();
        assert!(db.schedule_identity(task.id).unwrap().is_none());
        assert!(db.local_schedule_tasks().unwrap().is_empty());
        assert!(matches!(
            db.claim_schedule_run(task.id, 200, RunReason::Manual, 200, true),
            Err(Error::ScheduleNotOwned(_))
        ));
    }

    #[test]
    fn a_change_of_owner_after_planning_prevents_claim_skip_cursor_and_history_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let mut db = Db::open(&path).unwrap();
        let task = db.save_schedule_task(&draft(true), None, 100).unwrap();
        let running = db
            .claim_schedule_run(task.id, 101, RunReason::Manual, 101, true)
            .unwrap()
            .unwrap();
        let changed = Db::open(&path).unwrap();
        changed
            .conn
            .execute(
                "UPDATE schedule_owners SET owner=?1 WHERE task_id=?2",
                params![crate::installation::fresh().0, task.id],
            )
            .unwrap();

        let skip = SkippedSlots {
            task_id: task.id,
            first: 200,
            last: 200,
            count: 1,
            status: RunStatus::Skipped,
            reason: RunReason::Missed,
            at: 200,
        };
        let start = |reason| ScheduleSlot::Start {
            slot: 200,
            at: 200,
            reason,
        };
        for (cursor, action) in [
            (Some(100), start(RunReason::OnTime)),
            (Some(100), ScheduleSlot::Skip(skip)),
            (None, start(RunReason::Manual)),
        ] {
            assert!(matches!(
                db.record_current_schedule_slot(&task, cursor, action),
                Err(Error::ScheduleNotOwned(_))
            ));
        }
        assert!(db.record_schedule_skip(&skip).unwrap().is_none());
        assert!(matches!(
            db.attach_schedule_session(running.id, &SessionId("s".into())),
            Err(Error::ScheduleNotOwned(_))
        ));
        assert!(db.recover_schedule_runs(200).unwrap().is_empty());
        db.advance_schedule_cursors(&[task.id], 200).unwrap();
        db.advance_current_schedule_cursors(&[(task.clone(), 100)], 200)
            .unwrap();
        assert_eq!(db.schedule_cursors().unwrap(), [(task.id, 100)]);
        assert_eq!(
            db.schedule_runs(&RunFilter::default()).unwrap().runs,
            [running]
        );
    }

    #[test]
    fn edited_settings_at_the_same_timestamp_cannot_claim_or_skip_the_old_plan() {
        let mut db = Db::open_in_memory().unwrap();
        let mut settings = draft(true);
        let original = db.save_schedule_task(&settings, None, 100).unwrap();
        settings.id = Some(original.id);
        settings.prompt = "revised prompt".to_owned();
        settings.max_turns = Some(1);
        let revised = db.save_schedule_task(&settings, None, 100).unwrap();
        assert_eq!(original.updated_at, revised.updated_at);

        let claim = |reason| ScheduleSlot::Start {
            slot: 200,
            reason,
            at: 200,
        };
        for (cursor, action) in [
            (Some(100), claim(RunReason::OnTime)),
            (None, claim(RunReason::Manual)),
            (
                Some(100),
                ScheduleSlot::Skip(SkippedSlots {
                    task_id: original.id,
                    first: 200,
                    last: 200,
                    count: 1,
                    status: RunStatus::Skipped,
                    reason: RunReason::Missed,
                    at: 200,
                }),
            ),
        ] {
            assert!(matches!(
                db.record_current_schedule_slot(&original, cursor, action),
                Err(Error::ScheduleTaskChanged(_))
            ));
        }
        db.advance_current_schedule_cursors(&[(original, 100)], 200)
            .unwrap();
        assert_eq!(db.schedule_cursors().unwrap(), [(revised.id, 100)]);
        assert!(db.latest_schedule_run(revised.id).unwrap().is_none());
        let run = db
            .record_current_schedule_slot(&revised, Some(100), claim(RunReason::OnTime))
            .unwrap()
            .unwrap();
        assert_eq!(
            (run.task_id, run.reason, run.status),
            (revised.id, RunReason::OnTime, RunStatus::Running)
        );
    }

    #[test]
    fn a_task_of_an_account_profile_should_stay_and_lose_only_its_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let id = {
            let mut db = Db::open(&path).unwrap();
            db.save_schedule_task(&draft(true), None, 1000).unwrap().id
        };
        // What an engine of protocol 1.30 left: the column, and a task under a profile.
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "ALTER TABLE schedule_tasks ADD COLUMN account TEXT;
                 UPDATE schedule_tasks SET account = 'work';",
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();

        let task = db.schedule_task(id).unwrap();
        let columns: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('schedule_tasks') WHERE name = 'account'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            (task.name.as_str(), task.enabled, columns),
            ("report", true, 0)
        );
    }

    #[test]
    fn a_task_should_keep_its_provider_and_a_table_without_the_column_should_gain_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let provider = navak_core::provider::ProviderId::parse("p-deepseek").unwrap();
        let id = {
            let mut db = Db::open(&path).unwrap();
            db.save_schedule_task(&draft(true), None, 1000).unwrap().id
        };
        // What an engine of protocol 1.32 left: no provider column.
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch("ALTER TABLE schedule_tasks DROP COLUMN provider;")
                .unwrap();
        }

        let mut db = Db::open(&path).unwrap();
        let old = db.schedule_task(id).unwrap();
        let changed = db
            .save_schedule_task(
                &TaskDraft {
                    id: Some(id),
                    provider: Some(provider.clone()),
                    ..draft(true)
                },
                None,
                2000,
            )
            .unwrap();
        let created = db
            .save_schedule_task(
                &TaskDraft {
                    provider: Some(provider.clone()),
                    ..draft(false)
                },
                None,
                3000,
            )
            .unwrap();

        assert_eq!(old.provider, None);
        assert_eq!(changed.provider.as_ref(), Some(&provider));
        assert_eq!(
            db.schedule_task(created.id).unwrap().provider,
            Some(provider)
        );
    }

    #[test]
    fn a_saved_task_should_read_back_with_its_cursor_at_creation() {
        let mut db = Db::open_in_memory().unwrap();

        let task = db.save_schedule_task(&draft(true), None, 1000).unwrap();

        assert_eq!(db.schedule_task(task.id).unwrap(), task);
        assert_eq!(
            (task.catch_up_days, task.max_turns, task.enabled),
            (DEFAULT_CATCH_UP_DAYS, Some(5), true)
        );
        assert_eq!(db.schedule_cursors().unwrap(), vec![(task.id, 1000)]);
    }

    #[test]
    fn the_latest_run_of_each_task_should_be_its_newest_whatever_its_status() {
        let mut db = Db::open_in_memory().unwrap();
        let a = db.save_schedule_task(&draft(true), None, 1).unwrap();
        let b = db.save_schedule_task(&draft(true), None, 1).unwrap();
        let never = db.save_schedule_task(&draft(true), None, 1).unwrap();
        let first = db
            .claim_schedule_run(a.id, 10, RunReason::OnTime, 10, false)
            .unwrap()
            .unwrap();
        db.finish_schedule_run(first.id, RunStatus::Done, RunReason::OnTime, 20)
            .unwrap();
        let second = db
            .claim_schedule_run(a.id, 30, RunReason::OnTime, 30, false)
            .unwrap()
            .unwrap();
        let only = db
            .claim_schedule_run(b.id, 15, RunReason::Manual, 15, false)
            .unwrap()
            .unwrap();

        let latest = db.latest_schedule_runs().unwrap();

        assert_eq!(latest.len(), 2);
        assert_eq!(latest[&a.id].id, second.id);
        assert_eq!(latest[&b.id].id, only.id);
        assert_eq!(db.latest_schedule_run(a.id).unwrap(), Some(second));
        assert_eq!(db.latest_schedule_run(never.id).unwrap(), None);
    }

    #[test]
    fn a_start_time_should_be_claimed_once_even_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let task = {
            let mut db = Db::open(&path).unwrap();
            let task = db.save_schedule_task(&draft(true), None, 1).unwrap();
            let first = db
                .claim_schedule_run(task.id, 5000, RunReason::OnTime, 5001, false)
                .unwrap();
            assert!(first.is_some());
            task
        };

        let mut db = Db::open(&path).unwrap();
        let again = db
            .claim_schedule_run(task.id, 5000, RunReason::OnTime, 9000, false)
            .unwrap();
        let recovered = db.recover_schedule_runs(9000).unwrap();

        assert_eq!(again, None);
        assert_eq!(
            recovered
                .iter()
                .map(|r| (r.slot, r.status, r.reason))
                .collect::<Vec<_>>(),
            vec![(5000, RunStatus::Interrupted, RunReason::EngineStopped)]
        );
    }

    #[test]
    fn an_exclusive_claim_should_be_refused_while_a_run_goes_and_a_finished_run_should_stay() {
        let mut db = Db::open_in_memory().unwrap();
        let task = db.save_schedule_task(&draft(true), None, 1).unwrap();
        let run = db
            .claim_schedule_run(task.id, 10, RunReason::OnTime, 10, false)
            .unwrap()
            .unwrap();

        let busy = db.claim_schedule_run(task.id, 20, RunReason::Manual, 20, true);
        let delete = db.delete_schedule_task(task.id);
        let done = db
            .finish_schedule_run(run.id, RunStatus::Done, RunReason::OnTime, 30)
            .unwrap();
        let twice = db
            .finish_schedule_run(run.id, RunStatus::Failed, RunReason::TurnFailed, 40)
            .unwrap();

        assert!(matches!(busy, Err(Error::ScheduleTaskBusy(_))));
        assert!(matches!(delete, Err(Error::ScheduleTaskBusy(_))));
        assert_eq!(
            done.map(|r| (r.status, r.finished_at)),
            Some((RunStatus::Done, Some(30)))
        );
        assert_eq!(twice, None);
        db.delete_schedule_task(task.id).unwrap();
        assert!(
            db.schedule_runs(&RunFilter::default())
                .unwrap()
                .runs
                .is_empty()
        );
    }

    #[test]
    fn a_skipped_group_should_keep_its_range_and_not_overwrite_a_run() {
        let mut db = Db::open_in_memory().unwrap();
        let task = db.save_schedule_task(&draft(true), None, 1).unwrap();
        db.claim_schedule_run(task.id, 100, RunReason::CatchUp, 500, false)
            .unwrap();
        let group = SkippedSlots {
            task_id: task.id,
            first: 10,
            last: 90,
            count: 9,
            status: RunStatus::Skipped,
            reason: RunReason::Missed,
            at: 500,
        };
        let clash = SkippedSlots {
            first: 100,
            last: 100,
            count: 1,
            ..group
        };

        let recorded = db.record_schedule_skip(&group).unwrap().unwrap();
        let ignored = db.record_schedule_skip(&clash).unwrap();

        assert_eq!(
            (
                recorded.slot,
                recorded.last_slot,
                recorded.slot_count,
                recorded.reason
            ),
            (10, Some(90), 9, RunReason::Missed)
        );
        assert_eq!(ignored, None);
    }

    #[test]
    fn switching_on_should_move_the_cursor_and_an_incomplete_task_should_stay_off() {
        let mut db = Db::open_in_memory().unwrap();
        let task = db.save_schedule_task(&draft(false), None, 1).unwrap();
        let mut no_cwd = draft(false);
        no_cwd.cwd = None;
        let bare = db.save_schedule_task(&no_cwd, None, 1).unwrap();

        db.set_schedule_enabled(task.id, true, 777).unwrap();
        let refused = db.set_schedule_enabled(bare.id, true, 777);

        assert!(matches!(
            refused,
            Err(Error::ScheduleInvalid(TaskLimit::EnabledIncomplete))
        ));
        assert_eq!(
            db.schedule_cursors().unwrap(),
            vec![(task.id, 777), (bare.id, 1)]
        );
    }

    #[test]
    fn runs_should_page_newest_first() {
        let mut db = Db::open_in_memory().unwrap();
        let task = db.save_schedule_task(&draft(true), None, 1).unwrap();
        for slot in 1..=5 {
            db.claim_schedule_run(task.id, slot, RunReason::OnTime, slot, false)
                .unwrap();
        }

        let first = db
            .schedule_runs(&RunFilter {
                task_id: Some(task.id),
                before: None,
                limit: 3,
            })
            .unwrap();
        let second = db
            .schedule_runs(&RunFilter {
                task_id: Some(task.id),
                before: first.next_before,
                limit: 3,
            })
            .unwrap();

        let slots = |rows: &RunRows| rows.runs.iter().map(|r| r.slot).collect::<Vec<_>>();
        assert_eq!((slots(&first), slots(&second)), (vec![5, 4, 3], vec![2, 1]));
        assert_eq!(second.next_before, None);
    }

    #[test]
    fn concurrent_imports_claim_the_key_once_and_preserve_existing_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("schedule.db");
        let first = Db::open(&path).unwrap();
        let second = Db::open(&path).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let key = ImportKey {
            name: "daily".into(),
            prompt_sha256: "aa".repeat(32),
        };

        let created = std::thread::scope(|scope| {
            let claims = [first, second].map(|mut db| {
                let barrier = &barrier;
                let key = &key;
                scope.spawn(move || {
                    assert!(db.schedule_import_keys().unwrap().is_empty());
                    barrier.wait();
                    match db.save_schedule_task(&draft(false), Some(key), 1) {
                        Ok(_) => true,
                        Err(Error::ScheduleAlreadyImported) => false,
                        Err(error) => panic!("{error}"),
                    }
                })
            });
            claims.map(|claim| claim.join().unwrap())
        });
        assert_eq!(created.iter().filter(|&&created| created).count(), 1);

        let mut db = Db::open(&path).unwrap();
        let tasks = db.schedule_tasks().unwrap();
        assert_eq!(tasks.len(), 1);
        let mut edited = draft(true);
        edited.id = Some(tasks[0].id);
        edited.name = "edited by owner".into();
        db.save_schedule_task(&edited, None, 2).unwrap();
        assert!(matches!(
            db.save_schedule_task(&draft(false), Some(&key), 3),
            Err(Error::ScheduleAlreadyImported)
        ));
        let saved = db.schedule_task(tasks[0].id).unwrap();
        assert_eq!(saved.name, "edited by owner");
        assert!(saved.enabled);
        let distinct = ImportKey {
            name: key.name.clone(),
            prompt_sha256: "bb".repeat(32),
        };
        db.save_schedule_task(&draft(false), Some(&distinct), 4)
            .unwrap();

        // Existing duplicates may have been written by an earlier engine.
        db.conn
            .execute(
                "UPDATE schedule_tasks SET import_sha256=? WHERE import_name=?",
                params![key.prompt_sha256, key.name],
            )
            .unwrap();
        assert!(matches!(
            db.save_schedule_task(&draft(false), Some(&key), 5),
            Err(Error::ScheduleAlreadyImported)
        ));
        assert_eq!(db.schedule_tasks().unwrap().len(), 2);
    }

    #[test]
    fn an_imported_task_should_keep_its_key() {
        let mut db = Db::open_in_memory().unwrap();
        let key = ImportKey {
            name: "daily".to_owned(),
            prompt_sha256: "ab".to_owned(),
        };

        db.save_schedule_task(&draft(false), Some(&key), 1).unwrap();

        assert_eq!(db.schedule_import_keys().unwrap(), vec![key]);
    }
}

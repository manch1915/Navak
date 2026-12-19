//! Global schedule IDs and execution ownership. Local INTEGER keys remain unchanged.

use navak_remote::MachineId;
use rusqlite::{Connection, OptionalExtension as _, params};
use uuid::Uuid;

use crate::{Db, Error, Result};

/// Stable identity of a schedule and the installation responsible for running it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduleIdentity {
    /// The global ID used in `schedule.<id>.owner`, independent of each database's row ID.
    pub id: Uuid,
    /// The installation entitled to claim automatic and manual runs.
    pub owner: MachineId,
}

pub(crate) fn create(conn: &Connection, task: i64, machine: &MachineId) -> Result<()> {
    conn.execute(
        "INSERT INTO schedule_owners(task_id,sync_id,owner) VALUES(?1,?2,?3)",
        params![task, Uuid::new_v4().to_string(), &machine.0],
    )?;
    Ok(())
}

/// Called only inside migration 22. Missing ownership in an upgraded store is never reassigned.
pub(crate) fn migrate_legacy(conn: &Connection, machine: &MachineId) -> Result<()> {
    super::ensure_tables(conn)?;
    let mut tasks = conn.prepare("SELECT id FROM schedule_tasks")?;
    for task in tasks.query_map([], |row| row.get::<_, i64>(0))? {
        create(conn, task?, machine)?;
    }
    Ok(())
}

pub(super) fn owns(conn: &Connection, task: i64, machine: &MachineId) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM schedule_owners WHERE task_id=?1 AND owner=?2)",
        )?
        .query_row(params![task, &machine.0], |row| row.get(0))?)
}

pub(super) fn require(conn: &Connection, task: i64, machine: &MachineId) -> Result<()> {
    if owns(conn, task, machine)? {
        Ok(())
    } else {
        Err(Error::ScheduleNotOwned(task))
    }
}

impl Db {
    /// Read this task's global identity. An absent owner prevents execution.
    ///
    /// # Errors
    /// A database error or a malformed stored identity.
    pub fn schedule_identity(&self, task: i64) -> Result<Option<ScheduleIdentity>> {
        let row: Option<(String, String)> = self
            .conn
            .prepare_cached("SELECT sync_id,owner FROM schedule_owners WHERE task_id=?1")?
            .query_row([task], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        row.map(|(id, owner)| {
            let id = Uuid::parse_str(&id).map_err(|_| Error::ScheduleNotOwned(task))?;
            Ok(ScheduleIdentity {
                id,
                owner: MachineId(owner),
            })
        })
        .transpose()
    }
}

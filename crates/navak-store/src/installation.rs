//! A local installation has its own durable identity independently of the database it opens.

use std::path::Path;

use navak_remote::MachineId;
use rusqlite::{Connection, TransactionBehavior};
use uuid::Uuid;

use crate::{Error, Result};

const MARKER: &str = "navak-installation.sqlite3";

pub(crate) fn fresh() -> MachineId {
    MachineId(Uuid::new_v4().to_string())
}

pub(crate) fn read(database: &Path) -> Result<MachineId> {
    // Keep the marker separate even when a caller supplies an arbitrary database filename.
    if database
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(MARKER))
    {
        return Err(Error::InstallationIdentity);
    }
    let marker = database.with_file_name(MARKER);
    let mut conn = Connection::open(marker)?;
    conn.busy_timeout(super::db::BUSY_TIMEOUT)?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='installation')",
        [],
        |row| row.get(0),
    )?;
    let machine = if exists {
        let raw: String =
            tx.query_row("SELECT machine FROM installation WHERE id=1", [], |row| {
                row.get(0)
            })?;
        if navak_core::appearance::installation_uuid(&raw).is_none() {
            return Err(Error::InstallationIdentity);
        }
        MachineId(raw)
    } else {
        let populated: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%')",
            [],
            |row| row.get(0),
        )?;
        if populated {
            return Err(Error::InstallationIdentity);
        }
        let machine = fresh();
        tx.execute_batch("CREATE TABLE installation (id INTEGER PRIMARY KEY CHECK(id=1), machine TEXT NOT NULL) STRICT")?;
        tx.execute(
            "INSERT INTO installation(id,machine) VALUES(1,?1)",
            [&machine.0],
        )?;
        machine
    };
    // Pin this value on disk before stamping any legacy tasks in the main database.
    tx.commit()?;
    Ok(machine)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn concurrent_first_opens_commit_one_marker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let start = Barrier::new(6);
        let ids = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..6)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        read(&path).unwrap()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        let persisted = read(&path).unwrap();
        assert!(ids.iter().all(|id| *id == persisted));
        let marker_path = dir.path().join(MARKER);
        assert!(matches!(
            read(&marker_path),
            Err(Error::InstallationIdentity)
        ));
        let marker = Connection::open(marker_path).unwrap();
        for invalid in ["invalid", "11223344-5566-4788-19aa-bbccddeeff00"] {
            marker
                .execute("UPDATE installation SET machine=?1", [invalid])
                .unwrap();
            assert!(matches!(read(&path), Err(Error::InstallationIdentity)));
            let unchanged: String = marker
                .query_row("SELECT machine FROM installation", [], |r| r.get(0))
                .unwrap();
            assert_eq!(unchanged, invalid);
        }
    }
}

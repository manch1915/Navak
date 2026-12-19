use std::path::Path;

use crate::{Result, SessionFilter, db, projects, sessions};
use navak_core::model::{Project, ProjectId, Session};
use rusqlite::{Connection, OpenFlags};

/// An existing SQLite catalog opened without migrations or installation bookkeeping.
pub struct Catalog(Connection);

impl Catalog {
    /// Opens a reader without creating a database.
    ///
    /// # Errors
    /// Returns a storage error if the database cannot be opened.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db::register_fold(&conn)?;
        Ok(Self(conn))
    }

    /// Lists projects in the same order as the writable store.
    ///
    /// # Errors
    /// Returns a storage error when the query fails.
    pub fn projects(&self, limit: u32) -> Result<Vec<Project>> {
        let rows = projects::projects_with_activity(&self.0, i64::from(limit))?;
        let mut projects: Vec<_> = rows.into_iter().map(|row| row.project).collect();
        Project::qualify_names(&mut projects);
        Ok(projects)
    }

    /// Read raw names after `after`, in ascending ID order. The first read fixes the upper ID.
    /// A nonempty continuation is that same upper ID; the last returned row supplies the next start.
    ///
    /// # Errors
    /// Returns a storage error if the snapshot cannot be read.
    pub fn project_page(
        &mut self,
        after: Option<ProjectId>,
        through: Option<ProjectId>,
        limit: u32,
    ) -> Result<(Vec<Project>, Option<ProjectId>)> {
        if limit == 0 {
            return Ok((Vec::new(), None));
        }
        let lower = match after {
            Some(ProjectId(i64::MAX)) => return Ok((Vec::new(), None)),
            Some(id) => id.0 + 1,
            None => i64::MIN,
        };
        let tx = self.0.transaction()?;
        let upper = match through {
            Some(id) => id,
            None => ProjectId(tx.query_row(
                "SELECT COALESCE(MAX(id), 0) FROM projects",
                [],
                |row| row.get(0),
            )?),
        };
        let mut rows = tx.prepare_cached(
            "SELECT p.id, p.path, p.name FROM projects p
             WHERE p.id BETWEEN ?1 AND ?2 AND EXISTS (SELECT 1 FROM sessions s WHERE s.project_id = p.id)
             ORDER BY p.id LIMIT ?3",
        )?.query_map(rusqlite::params![lower, upper.0, i64::from(limit)+1], projects::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
        tx.commit()?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        Ok((rows, more.then_some(upper)))
    }

    /// Reads a page and its matching count in a single snapshot.
    ///
    /// # Errors
    /// Returns a storage error when either query fails.
    pub fn page(&mut self, filter: &SessionFilter) -> Result<(Vec<Session>, u64)> {
        let tx = self.0.transaction()?;
        let rows = sessions::sessions(&tx, filter)?;
        let total = if filter.offset == 0 && rows.len() < filter.limit as usize {
            rows.len() as u64
        } else {
            sessions::count_sessions(&tx, filter)?
        };
        tx.commit()?;
        Ok((rows, total))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_pages_keep_raw_names_and_the_first_upper_id() -> crate::Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        let db = Connection::open(&path)?;
        db.execute_batch("CREATE TABLE projects(id INTEGER PRIMARY KEY,path TEXT,name TEXT);
            CREATE TABLE sessions(project_id INTEGER,last_activity_at INTEGER);
            INSERT INTO projects VALUES(1,'/fixture/left/same','same'),(2,'/fixture/empty','empty'),(3,'/fixture/right/same','same');
            INSERT INTO sessions VALUES(1,1),(3,2);")?;
        let mut catalog = Catalog::open(&path)?;
        let (mut rows, ceiling) = catalog.project_page(None, None, 1)?;
        assert_eq!(ceiling, Some(ProjectId(3)));
        assert_eq!(rows[0].name, "same");
        db.execute_batch("INSERT INTO projects VALUES(4,'/fixture/late','late'); INSERT INTO sessions VALUES(4,3);")?;
        let (last, next) = catalog.project_page(Some(rows[0].id), ceiling, 1)?;
        assert_eq!(next, None);
        assert_eq!(
            last.iter().map(|p| p.id).collect::<Vec<_>>(),
            [ProjectId(3)]
        );
        rows.extend(last);
        Project::qualify_names(&mut rows);
        assert_eq!(
            rows.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["same (left)", "same (right)"]
        );
        Ok(())
    }
}

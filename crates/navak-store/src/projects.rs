//! Projects: the directories sessions run in.

use navak_core::model::{Project, ProjectId};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::db::Db;
use crate::error::{Error, Result};

const COLUMNS: &str = "id, path, name";

pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: ProjectId(row.get(0)?),
        path: row.get(1)?,
        name: row.get(2)?,
        hidden: None,
    })
}

/// Default display name: the last path component, accepting both separators
/// because agents report Windows paths with either.
pub(crate) fn default_name(path: &str) -> String {
    path.split(['\\', '/'])
        .rfind(|part| !part.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// Shared by [`Db::project_for_path`] and the bulk import, which runs inside its
/// own transaction.
pub(crate) fn find_or_create(conn: &Connection, path: &str) -> Result<Project> {
    let mut find =
        conn.prepare_cached(&format!("SELECT {COLUMNS} FROM projects WHERE path = ?1"))?;
    if let Some(project) = find.query_row([path], from_row).optional()? {
        return Ok(project);
    }
    let name = default_name(path);
    conn.prepare_cached("INSERT INTO projects (path, name) VALUES (?1, ?2)")?
        .execute(params![path, name])?;
    Ok(Project {
        id: ProjectId(conn.last_insert_rowid()),
        path: path.to_owned(),
        name,
        hidden: None,
    })
}

/// A project with a summary of its sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectActivity {
    /// The project row.
    pub project: Project,
    /// How many sessions it holds.
    pub sessions: usize,
    /// The latest activity among its sessions.
    pub last_activity_at: i64,
}

pub(crate) fn projects_with_activity(
    conn: &Connection,
    limit: i64,
) -> Result<Vec<ProjectActivity>> {
    let mut stmt = conn.prepare_cached(
        "SELECT p.id, p.path, p.name, COUNT(s.id), MAX(s.last_activity_at)
             FROM projects p JOIN sessions s ON s.project_id = p.id
             GROUP BY p.id
             ORDER BY MAX(s.last_activity_at) DESC, p.id LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit], |row| {
        let count = |n: i64| usize::try_from(n).unwrap_or(0);
        Ok(ProjectActivity {
            project: from_row(row)?,
            sessions: count(row.get(3)?),
            last_activity_at: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Db {
    /// Returns the project for `path`, creating it when it does not exist yet.
    ///
    /// Paths compare case-insensitively (Windows semantics); the first spelling
    /// seen is kept.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn project_for_path(&mut self, path: &str) -> Result<Project> {
        find_or_create(&self.conn, path)
    }

    /// Every project, ordered by name.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn projects(&self) -> Result<Vec<Project>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM projects ORDER BY name COLLATE NOCASE, id"
        ))?;
        let rows = stmt.query_map([], from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every project that has sessions, with how many and the latest
    /// activity among them, newest first.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn projects_with_activity(&self) -> Result<Vec<ProjectActivity>> {
        projects_with_activity(&self.conn, -1)
    }

    /// Moves every session of project `from` to the project of `to_path`
    /// (created when missing). The row of `from` stays, without sessions.
    /// Returns how many sessions moved.
    ///
    /// # Errors
    /// Fails on a database error; nothing is moved then.
    pub fn move_project_sessions(&mut self, from: ProjectId, to_path: &str) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let to = find_or_create(&tx, to_path)?;
        if to.id == from {
            return Ok(0);
        }
        let moved = tx
            .prepare_cached("UPDATE sessions SET project_id = ?2 WHERE project_id = ?1")?
            .execute(params![from.0, to.id.0])?;
        tx.commit()?;
        Ok(moved)
    }

    /// One project.
    ///
    /// # Errors
    /// [`Error::ProjectNotFound`] when no such row exists.
    pub fn project(&self, id: ProjectId) -> Result<Project> {
        self.conn
            .prepare_cached(&format!("SELECT {COLUMNS} FROM projects WHERE id = ?1"))?
            .query_row([id.0], from_row)
            .optional()?
            .ok_or(Error::ProjectNotFound(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_name_should_be_the_last_component() {
        let names: Vec<_> = [r"C:\Projects\navak", "/home/a/b/", r"C:\"]
            .into_iter()
            .map(default_name)
            .collect();

        assert_eq!(names, ["navak", "b", "C:"]);
    }

    #[test]
    fn project_for_path_should_return_the_same_row_for_the_same_path() {
        let mut db = Db::open_in_memory().unwrap();

        let first = db.project_for_path(r"C:\Projects\navak").unwrap();
        let again = db.project_for_path(r"c:\projects\NAVAK").unwrap();

        assert_eq!(first, again);
    }

    #[test]
    fn projects_should_list_created_rows() {
        let mut db = Db::open_in_memory().unwrap();
        db.project_for_path(r"C:\b").unwrap();
        db.project_for_path(r"C:\a").unwrap();

        let names: Vec<_> = db.projects().unwrap().into_iter().map(|p| p.name).collect();

        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn projects_with_activity_should_skip_empty_projects_and_put_the_newest_first() {
        let mut db = Db::open_in_memory().unwrap();
        db.project_for_path(r"C:\empty").unwrap();
        let old = crate::sessions::tests::new_session(r"C:\old");
        let new = crate::sessions::tests::new_session(r"C:\new");
        let a = db.create_session(&old).unwrap();
        let b = db.create_session(&new).unwrap();
        db.touch_session(&a.id, 10).unwrap();
        db.touch_session(&b.id, 20).unwrap();

        let listed: Vec<_> = db
            .projects_with_activity()
            .unwrap()
            .into_iter()
            .map(|p| (p.project.name, p.sessions))
            .collect();

        assert_eq!(listed, [("new".into(), 1), ("old".into(), 1)]);
    }

    #[test]
    fn move_project_sessions_should_rehome_every_session() {
        let mut db = Db::open_in_memory().unwrap();
        let s = db
            .create_session(&crate::sessions::tests::new_session(
                r"C:\repo\.claude\worktrees\x",
            ))
            .unwrap();

        let moved = db.move_project_sessions(s.project_id, r"C:\repo").unwrap();

        let repo = db.project_for_path(r"C:\repo").unwrap();
        assert_eq!((moved, db.session(&s.id).unwrap().project_id), (1, repo.id));
    }

    #[test]
    fn project_should_fail_for_an_unknown_id() {
        let db = Db::open_in_memory().unwrap();

        assert!(matches!(
            db.project(ProjectId(42)),
            Err(Error::ProjectNotFound(_))
        ));
    }
}

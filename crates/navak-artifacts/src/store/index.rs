use std::fs;
use std::io::ErrorKind;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, Params, TransactionBehavior, params};

use super::paths::{self, HeldDir};
use super::{
    ArtifactError, ArtifactKind, ArtifactMeta, ArtifactSummary, Result, VersionInfo, check_hash,
    check_id, verify_blob,
};

const APPLICATION_ID: i64 = 0x534b_4146; // "SKAF"

pub(super) fn open(
    legacy: &HeldDir,
    library: &HeldDir,
    blobs: &HeldDir,
    #[cfg(windows)] pin: &paths::IndexPin,
    max_bytes: usize,
) -> Result<Connection> {
    let path = library.path.join("index.sqlite3");
    #[cfg(windows)]
    if pin.needs_schema_check(APPLICATION_ID as u32)? {
        // An unrecognized file, including an old database, must identify itself before
        // any write-capable connection can recover a journal or checkpoint a WAL.
        let mut reader = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        reader.busy_timeout(Duration::from_secs(30))?;
        let snapshot = reader.transaction()?;
        identity(&snapshot)?;
    }
    let mut db = Connection::open_with_flags(
        &path,
        OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(30))?;
    db.pragma_update(None, "foreign_keys", true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (application, version) = identity(&tx)?;
    match version {
        1 | 2 => {}
        0 => {
            tx.execute_batch(
                "CREATE TABLE artifacts (
                     id TEXT PRIMARY KEY NOT NULL,
                     title TEXT NOT NULL,
                     kind TEXT NOT NULL CHECK (kind IN ('html', 'markdown', 'mermaid')),
                     session_id TEXT,
                     created_at INTEGER NOT NULL,
                     deleted_at INTEGER
                 );
                 CREATE INDEX artifacts_live ON artifacts(created_at DESC, id DESC) WHERE deleted_at IS NULL;
                 CREATE INDEX artifacts_session ON artifacts(session_id, created_at DESC, id DESC) WHERE deleted_at IS NULL;
                 CREATE INDEX artifacts_trash ON artifacts(deleted_at DESC, id DESC) WHERE deleted_at IS NOT NULL;
                 CREATE TABLE artifact_versions (
                     artifact_id TEXT NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE,
                     n INTEGER NOT NULL CHECK (n > 0),
                     sha256 TEXT NOT NULL CHECK (length(sha256) = 64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
                     size INTEGER NOT NULL CHECK (size >= 0),
                     created_at INTEGER NOT NULL,
                     PRIMARY KEY (artifact_id, n)
                 ) WITHOUT ROWID;
                 CREATE INDEX artifact_version_hash ON artifact_versions(sha256);",
            )?;
            import_legacy(&tx, legacy, blobs, max_bytes)?;
        }
        version => {
            return Err(ArtifactError::BadIndex(format!(
                "unknown schema version {version}"
            )));
        }
    }
    if version < 2 {
        tx.execute_batch(
            "CREATE INDEX artifacts_trash_session ON artifacts(session_id, deleted_at DESC, id DESC)
             WHERE deleted_at IS NOT NULL;",
        )?;
        tx.pragma_update(None, "user_version", 2)?;
    }
    if application == 0 {
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    }
    tx.commit()?;
    Ok(db)
}

// Older releases used no application_id. Recognize their tables before any migration;
// a blank schema also occurs after a previously rolled-back first import.
fn identity(db: &Connection) -> Result<(i64, i64)> {
    let version = db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))?;
    let application = db.pragma_query_value(None, "application_id", |row| row.get::<_, i64>(0))?;
    if !matches!(application, 0 | APPLICATION_ID) || !artifact_schema(db, version)? {
        return Err(ArtifactError::BadIndex(
            "unexpected database at artifact index path".into(),
        ));
    }
    Ok((application, version))
}

fn artifact_schema(db: &Connection, version: i64) -> Result<bool> {
    if version == 0 {
        return Ok(
            !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                r.get::<_, bool>(0)
            })?,
        );
    }
    if !matches!(version, 1 | 2) {
        return Ok(false);
    }
    let two_tables = db.query_row(
        "SELECT count(*)=2 AND count(*) FILTER (WHERE name IN ('artifacts','artifact_versions'))=2
         FROM sqlite_schema WHERE type='table' AND name NOT GLOB 'sqlite_*'",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    if !two_tables {
        return Ok(false);
    }
    db.prepare("SELECT id,title,kind,session_id,created_at,deleted_at FROM artifacts LIMIT 0")?;
    db.prepare("SELECT artifact_id,n,sha256,size,created_at FROM artifact_versions LIMIT 0")?;
    Ok(true)
}

fn import_legacy(
    db: &Connection,
    legacy: &HeldDir,
    blobs: &HeldDir,
    max_bytes: usize,
) -> Result<()> {
    let mut old_blobs = None;
    for (directory, in_trash) in [("items", false), ("trash", true)] {
        let dir = match legacy.child(directory, false) {
            Ok(dir) => dir,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in fs::read_dir(&dir.path)? {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let mut meta: ArtifactMeta = serde_json::from_reader(paths::read_file(&path)?)
                .map_err(|error| ArtifactError::BadIndex(format!("{}: {error}", path.display())))?;
            check_id(&meta.id)?;
            if path.file_stem().and_then(|s| s.to_str()) != Some(meta.id.as_str())
                || meta.deleted_at.is_some() != in_trash
                || meta.versions.is_empty()
            {
                return Err(ArtifactError::BadIndex(format!(
                    "invalid metadata in {}",
                    path.display()
                )));
            }
            if in_trash && let Some(live) = get_live_if_present(db, &meta.id)? {
                // The old delete and restore each wrote the destination before removing the
                // source. Keep a usable live copy when the two snapshots otherwise agree.
                meta.deleted_at = None;
                if meta == live {
                    continue;
                }
                return Err(ArtifactError::BadIndex(format!(
                    "conflicting live and trash records for {}",
                    meta.id
                )));
            }
            db.execute(
                "INSERT INTO artifacts(id,title,kind,session_id,created_at,deleted_at)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    meta.id,
                    meta.title,
                    meta.kind.as_str(),
                    meta.session_id,
                    meta.created_at,
                    meta.deleted_at
                ],
            )?;
            for (index, version) in meta.versions.iter().enumerate() {
                if version.n as usize != index + 1 {
                    return Err(ArtifactError::BadIndex(format!(
                        "invalid version number for {}",
                        meta.id
                    )));
                }
                check_hash(&version.sha256)?;
                let previous: Option<u64> = db
                    .query_row(
                        "SELECT size FROM artifact_versions WHERE sha256 = ?1 LIMIT 1",
                        [&version.sha256],
                        |row| row.get(0),
                    )
                    .optional()?;
                match previous {
                    Some(size) if size != version.size => {
                        return Err(ArtifactError::Corrupt(version.sha256.clone()));
                    }
                    Some(_) => {}
                    None => {
                        let directory = match &mut old_blobs {
                            Some(dir) => dir,
                            empty @ None => empty.insert(legacy.child("blobs", false)?),
                        };
                        copy_verified(directory, blobs, version, max_bytes)?;
                    }
                }
                insert_version(db, &meta.id, version)?;
            }
        }
    }
    Ok(())
}

fn get_live_if_present(db: &Connection, id: &str) -> Result<Option<ArtifactMeta>> {
    match live(db, id) {
        Ok(live) => Ok(Some(live)),
        Err(ArtifactError::NotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

fn copy_verified(
    source: &HeldDir,
    destination: &HeldDir,
    version: &VersionInfo,
    max_bytes: usize,
) -> Result<()> {
    let input = paths::read_file(&source.path.join(&version.sha256))?;
    let mut output = paths::temp(&destination.path)?;
    verify_blob(input, version, max_bytes, &mut output)?;
    output.as_file().sync_all()?;
    let path = destination.path.join(&version.sha256);
    // A failed earlier import may have left a complete file here. Atomic replacement renames
    // our validated new file under its hash without modifying the existing file's contents.
    paths::safe_leaf(&path)?;
    output.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn insert_version(db: &Connection, id: &str, version: &VersionInfo) -> Result<()> {
    db.execute(
        "INSERT INTO artifact_versions(artifact_id,n,sha256,size,created_at) VALUES (?1,?2,?3,?4,?5)",
        params![id, version.n, version.sha256, version.size, version.created_at],
    )?;
    Ok(())
}

pub(super) fn live(db: &Connection, id: &str) -> Result<ArtifactMeta> {
    check_id(id)?;
    select(db, "a.id = ?1 AND a.deleted_at IS NULL ORDER BY v.n", [id])?
        .pop()
        .ok_or_else(|| ArtifactError::NotFound(id.to_owned()))
}

pub(super) fn list(db: &Connection, session: Option<&str>) -> Result<Vec<ArtifactMeta>> {
    match session {
        Some(session) => select(
            db,
            "a.session_id = ?1 AND a.deleted_at IS NULL ORDER BY a.created_at DESC, a.id DESC, v.n",
            [session],
        ),
        None => select(
            db,
            "a.deleted_at IS NULL ORDER BY a.created_at DESC, a.id DESC, v.n",
            [],
        ),
    }
}

pub(super) fn trash(db: &Connection) -> Result<Vec<ArtifactMeta>> {
    select(
        db,
        "a.deleted_at IS NOT NULL ORDER BY a.deleted_at DESC, a.id DESC, v.n",
        [],
    )
}

pub(super) fn page(
    db: &Connection,
    session: Option<&str>,
    trash: bool,
    offset: u32,
    page_size: u32,
) -> Result<(Vec<ArtifactSummary>, Option<u32>)> {
    let (state, timestamp) = if trash {
        ("a.deleted_at IS NOT NULL", "a.deleted_at")
    } else {
        ("a.deleted_at IS NULL", "a.created_at")
    };
    let session_filter = if session.is_some() {
        "AND a.session_id = ?3"
    } else {
        ""
    };
    let mut statement = db.prepare(&format!(
        "SELECT a.id, a.title, a.kind,
             (SELECT max(n) FROM artifact_versions WHERE artifact_id = a.id)
         FROM artifacts a WHERE {state} {session_filter}
         ORDER BY {timestamp} DESC, a.id DESC LIMIT ?1 OFFSET ?2"
    ))?;
    let mut rows = match session {
        Some(id) => statement.query(params![page_size + 1, offset, id])?,
        None => statement.query(params![page_size + 1, offset])?,
    };
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        if items.len() == page_size as usize {
            return Ok((items, offset.checked_add(page_size)));
        }
        let id: String = row.get(0)?;
        check_id(&id)?;
        items.push(ArtifactSummary {
            id,
            title: row.get(1)?,
            kind: ArtifactKind::parse(&row.get::<_, String>(2)?)?,
            latest: row.get(3)?,
        });
    }
    Ok((items, None))
}

fn select(db: &Connection, clause: &'static str, params: impl Params) -> Result<Vec<ArtifactMeta>> {
    let mut statement = db.prepare(&format!(
        "SELECT a.id,a.title,a.kind,a.session_id,a.created_at,a.deleted_at,v.n,v.sha256,v.size,v.created_at
         FROM artifacts a JOIN artifact_versions v ON v.artifact_id = a.id WHERE {clause}"
    ))?;
    let mut rows = statement.query(params)?;
    let mut result: Vec<ArtifactMeta> = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        let version = VersionInfo {
            n: row.get(6)?,
            sha256: row.get(7)?,
            size: row.get(8)?,
            created_at: row.get(9)?,
        };
        if let Some(meta) = result.last_mut()
            && meta.id == id
        {
            meta.versions.push(version);
        } else {
            result.push(ArtifactMeta {
                id: id.to_owned(),
                title: row.get(1)?,
                kind: ArtifactKind::parse(&row.get::<_, String>(2)?)?,
                session_id: row.get(3)?,
                created_at: row.get(4)?,
                deleted_at: row.get(5)?,
                versions: vec![version],
            });
        }
    }
    Ok(result)
}

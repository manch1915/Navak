mod index;
#[cfg(test)]
mod index_tests;
mod paths;
pub(crate) use paths::PendingGif;

use std::io::{Read, Write};

use paths::{HeldDir, LIBRARY};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    ArtifactError, ArtifactKind, ExportFormat, PublishRequest, PublishTarget, Result, VersionDiff,
    diff_sources, export_file, render_page,
};

/// Size and count limits of the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Largest content of one version, in bytes.
    pub max_version_bytes: usize,
    /// Most versions one artifact may hold.
    pub max_versions: u32,
    /// Longest title, in characters.
    pub max_title_chars: usize,
    /// How long a deleted artifact stays in the trash before cleanup removes it.
    pub trash_retention: Duration,
}

const MAX_VERSION_BYTES: usize = 2 * 1024 * 1024;

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_version_bytes: MAX_VERSION_BYTES,
            max_versions: 200,
            max_title_chars: 200,
            trash_retention: Duration::from_secs(30 * 24 * 60 * 60),
        }
    }
}

/// One stored version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionInfo {
    /// Version number, from 1.
    pub n: u32,
    /// SHA-256 of the content, hex; also the blob file name.
    pub sha256: String,
    /// Content size in bytes.
    pub size: u64,
    /// Unix seconds.
    pub created_at: u64,
}

/// An artifact and its version history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactMeta {
    /// Id handed out by the store, `art-` and 16 hex characters.
    pub id: String,
    /// Title shown in the panel.
    pub title: String,
    /// Kind of content.
    pub kind: ArtifactKind,
    /// Session the artifact was created in, if any.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Unix seconds.
    pub created_at: u64,
    /// Versions, oldest first.
    pub versions: Vec<VersionInfo>,
    /// Set while the artifact is in the trash.
    #[serde(default)]
    pub deleted_at: Option<u64>,
}

/// Metadata for one library row without loading the version history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactSummary {
    /// Store-assigned identifier.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Source format.
    pub kind: ArtifactKind,
    /// Number of the newest version.
    pub latest: u32,
}

impl ArtifactMeta {
    /// The newest version.
    pub fn latest(&self) -> Option<&VersionInfo> {
        self.versions.last()
    }

    fn version(&self, n: u32) -> Result<&VersionInfo> {
        self.versions
            .iter()
            .find(|v| v.n == n)
            .ok_or_else(|| ArtifactError::VersionNotFound {
                id: self.id.clone(),
                version: n,
            })
    }
}

/// A rendered version written to disk for the browser helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayPage {
    /// Isolated origin used for the prepared document.
    pub host: String,
    /// Digest of the prepared HTML from the selected version before writing.
    pub html_sha256: String,
    /// Address to navigate to.
    pub url: String,
    /// Folder holding `index.html`.
    pub folder: PathBuf,
    /// Headers to send with `index.html`, repeating the policy.
    pub response_headers: Vec<(String, String)>,
}

/// Versioned artifacts under one folder (`%NAVAK_HOME%/artifacts`).
///
/// SQLite indexes live and trashed artifacts and their versions. Content is stored in
/// `library-v1/blobs/<sha256>`; display pages under `library-v1/render/` are rebuilt on demand.
#[derive(Debug)]
pub struct ArtifactStore {
    limits: Limits,
    db: Mutex<Connection>,
    _index_pin: paths::IndexPin,
    blobs: HeldDir,
    render: HeldDir,
}

impl ArtifactStore {
    /// Opens a store, importing legacy JSON metadata on the first successful open.
    pub fn open(root: impl Into<PathBuf>, mut limits: Limits) -> Result<Self> {
        limits.max_version_bytes = limits.max_version_bytes.min(MAX_VERSION_BYTES);
        let legacy = HeldDir::open(&root.into(), true)?;
        let library = legacy.child(LIBRARY, true)?;
        let blobs = library.child("blobs", true)?;
        let render = library.child("render", true)?;
        let index_pin = paths::pin_index_files(&library)?;
        let db = Mutex::new(index::open(
            &legacy,
            &library,
            &blobs,
            #[cfg(windows)]
            &index_pin,
            limits.max_version_bytes,
        )?);
        Ok(Self {
            limits,
            db,
            _index_pin: index_pin,
            blobs,
            render,
        })
    }

    /// Limits in force.
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Creates an artifact with its first version.
    pub fn create(
        &self,
        title: &str,
        kind: ArtifactKind,
        content: &str,
        session_id: Option<&str>,
    ) -> Result<ArtifactMeta> {
        self.create_guarded(title, kind, content, session_id, || Some(()))
    }

    /// Acquires the writer first, then holds the returned authorization until commit.
    pub fn create_guarded<G>(
        &self,
        title: &str,
        kind: ArtifactKind,
        content: &str,
        session_id: Option<&str>,
        authorize: impl FnOnce() -> Option<G>,
    ) -> Result<ArtifactMeta> {
        let title = self.check_title(title)?;
        self.check_size(content)?;
        if self.limits.max_versions == 0 {
            return Err(ArtifactError::TooManyVersions { limit: 0 });
        }
        self.with_guarded_writer(authorize, |db| {
            let now = now_secs();
            let id: String = db.query_row(
                "INSERT INTO artifacts(id,title,kind,session_id,created_at)
                 VALUES ('art-' || lower(hex(randomblob(8))),?1,?2,?3,?4) RETURNING id",
                params![title, kind.as_str(), session_id, now],
                |row| row.get(0),
            )?;
            let version = self.store_blob(content.as_bytes(), 1, now)?;
            index::insert_version(db, &id, &version)?;
            Ok(ArtifactMeta {
                id,
                title,
                kind,
                session_id: session_id.map(str::to_owned),
                created_at: now,
                versions: vec![version],
                deleted_at: None,
            })
        })
    }

    /// Adds a version. Repeated content shares its blob and receives a new version number.
    pub fn update(&self, id: &str, content: &str) -> Result<VersionInfo> {
        self.update_guarded(id, content, || Some(()))
    }

    /// Adds a version only while the authorization obtained after taking the writer is held.
    pub fn update_guarded<G>(
        &self,
        id: &str,
        content: &str,
        authorize: impl FnOnce() -> Option<G>,
    ) -> Result<VersionInfo> {
        self.check_size(content)?;
        check_id(id)?;
        self.with_guarded_writer(authorize, |db| {
            let last: u32 = db
                .query_row(
                    "SELECT (SELECT max(n) FROM artifact_versions WHERE artifact_id = a.id)
                 FROM artifacts a WHERE a.id = ?1 AND a.deleted_at IS NULL",
                    [id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| ArtifactError::NotFound(id.to_owned()))?;
            if last >= self.limits.max_versions {
                return Err(ArtifactError::TooManyVersions {
                    limit: self.limits.max_versions,
                });
            }
            let version = self.store_blob(content.as_bytes(), last + 1, now_secs())?;
            index::insert_version(db, id, &version)?;
            Ok(version)
        })
    }

    /// Renames an artifact.
    pub fn rename(&self, id: &str, title: &str) -> Result<ArtifactMeta> {
        let title = self.check_title(title)?;
        check_id(id)?;
        self.with_writer(|db| {
            db.execute(
                "UPDATE artifacts SET title = ?1 WHERE id = ?2 AND deleted_at IS NULL",
                params![title, id],
            )?;
            index::live(db, id)
        })
    }

    /// Live artifacts, newest first; `session_id` narrows to one session.
    pub fn list(&self, session_id: Option<&str>) -> Result<Vec<ArtifactMeta>> {
        index::list(&self.connection(), session_id)
    }

    /// Artifacts in the trash, most recently deleted first.
    pub fn list_trash(&self) -> Result<Vec<ArtifactMeta>> {
        index::trash(&self.connection())
    }

    /// A page of live or trashed artifacts in display order and the next offset, if any.
    /// The requested page size is clamped to 1–32 rows.
    pub fn page(
        &self,
        session_id: Option<&str>,
        trash: bool,
        offset: u32,
        page_size: u32,
    ) -> Result<(Vec<ArtifactSummary>, Option<u32>)> {
        index::page(
            &self.connection(),
            session_id,
            trash,
            offset,
            page_size.clamp(1, 32),
        )
    }

    /// One live artifact with its versions.
    pub fn get(&self, id: &str) -> Result<ArtifactMeta> {
        index::live(&self.connection(), id)
    }

    /// Versions of a live artifact, oldest first.
    pub fn versions(&self, id: &str) -> Result<Vec<VersionInfo>> {
        Ok(self.get(id)?.versions)
    }

    /// Content of version `n` (`None` for the newest), checked against its hash.
    pub fn read(&self, id: &str, n: Option<u32>) -> Result<(VersionInfo, String)> {
        self.with_writer(|db| {
            let (_, version, text) = self.source(db, id, n)?;
            Ok((version, text))
        })
    }

    fn source(
        &self,
        db: &Connection,
        id: &str,
        n: Option<u32>,
    ) -> Result<(ArtifactMeta, VersionInfo, String)> {
        let meta = index::live(db, id)?;
        let version = match n {
            Some(n) => meta.version(n)?,
            None => meta
                .latest()
                .ok_or_else(|| ArtifactError::BadIndex(format!("{id} has no versions")))?,
        }
        .clone();
        let bytes = self.read_blob(&version)?;
        let text =
            String::from_utf8(bytes).map_err(|_| ArtifactError::Corrupt(version.sha256.clone()))?;
        Ok((meta, version, text))
    }

    /// Line diff between two versions of one artifact.
    pub fn diff(&self, id: &str, old: u32, new: u32) -> Result<VersionDiff> {
        let (_, old_text) = self.read(id, Some(old))?;
        let (_, new_text) = self.read(id, Some(new))?;
        Ok(diff_sources(&old_text, &new_text))
    }

    /// Writes the display page of a version under `render/` and says how to serve it.
    pub fn prepare_display(&self, id: &str, n: Option<u32>) -> Result<DisplayPage> {
        self.with_writer(|db| {
            let (meta, _, source) = self.source(db, id, n)?;
            self.cache_display(meta.kind, &source)
        })
    }

    /// Builds the selected Mermaid page only after applying the owner's current mask.
    pub fn prepare_diagram(
        &self,
        id: &str,
        version: u32,
        mask: impl FnOnce(&str) -> String,
    ) -> Result<DisplayPage> {
        self.masked_page(id, version, true, mask)
    }

    /// Prepares a masked HTML or Markdown version for the isolated document reader.
    pub fn prepare_document(
        &self,
        id: &str,
        version: u32,
        mask: impl FnOnce(&str) -> String,
    ) -> Result<DisplayPage> {
        self.masked_page(id, version, false, mask)
    }

    fn masked_page(
        &self,
        id: &str,
        version: u32,
        diagram: bool,
        mask: impl FnOnce(&str) -> String,
    ) -> Result<DisplayPage> {
        self.with_writer(|db| {
            let (meta, _, source) = self.source(db, id, Some(version))?;
            match (diagram, meta.kind) {
                (true, ArtifactKind::Html | ArtifactKind::Markdown) => {
                    return Err(ArtifactError::NotDiagram);
                }
                (false, ArtifactKind::Mermaid) => return Err(ArtifactError::NotDocument),
                _ => {}
            }
            let source = mask(&source);
            self.check_size(&source)?;
            self.cache_display(meta.kind, &source)
        })
    }

    fn cache_display(&self, kind: ArtifactKind, source: &str) -> Result<DisplayPage> {
        let page = crate::render::render_bounded(kind, source, crate::render::MAX_DISPLAY_BYTES)?;
        let label = page.host.split('.').next().unwrap_or_default();
        let folder = self.render.child(label, true)?;
        let index = folder.path.join("index.html");
        paths::safe_leaf(&index)?;
        // Refresh from the verified blob. An earlier installation may have written an older CSP.
        let mut temp = paths::temp(&folder.path)?;
        temp.write_all(page.html.as_bytes())?;
        temp.persist(index).map_err(|e| e.error)?;
        Ok(DisplayPage {
            url: page.url(),
            html_sha256: format!("{:x}", Sha256::digest(page.html.as_bytes())),
            host: page.host,
            folder: folder.path,
            response_headers: page.response_headers,
        })
    }

    /// Exports a version into a folder the owner picked; see [`export_file`] for the path rules.
    pub fn export_version(
        &self,
        id: &str,
        n: Option<u32>,
        format: ExportFormat,
        dir: &Path,
        file_name: &str,
        overwrite: bool,
    ) -> Result<PathBuf> {
        let (meta, _, source) = self.with_writer(|db| self.source(db, id, n))?;
        let bytes = match format {
            ExportFormat::Source => source.into_bytes(),
            ExportFormat::Page => render_page(meta.kind, &source).html.into_bytes(),
        };
        export_file(dir, file_name, &bytes, overwrite)
    }

    /// Describes publishing a version for the outbox; nothing is sent.
    pub fn publish_request(
        &self,
        id: &str,
        n: Option<u32>,
        target: PublishTarget,
        redact: &dyn Fn(&str) -> String,
    ) -> Result<PublishRequest> {
        let (meta, version, source) = self.with_writer(|db| self.source(db, id, n))?;
        PublishRequest::new(
            id,
            version.n,
            &meta.title,
            meta.kind,
            source.as_bytes(),
            target,
            redact,
        )
    }

    /// Moves an artifact to the trash; its content stays until the trash is emptied.
    pub fn delete(&self, id: &str) -> Result<()> {
        check_id(id)?;
        let changed = self.connection().execute(
            "UPDATE artifacts SET deleted_at = ?1 WHERE id = ?2 AND deleted_at IS NULL",
            params![now_secs(), id],
        )?;
        if changed == 0 {
            return Err(ArtifactError::NotFound(id.to_owned()));
        }
        Ok(())
    }

    /// Brings an artifact back from the trash.
    pub fn restore(&self, id: &str) -> Result<ArtifactMeta> {
        check_id(id)?;
        self.with_writer(|db| {
            if db.execute(
                "UPDATE artifacts SET deleted_at = NULL WHERE id = ?1 AND deleted_at IS NOT NULL",
                [id],
            )? == 0
            {
                return Err(ArtifactError::NotFound(id.to_owned()));
            }
            index::live(db, id)
        })
    }

    /// Purges expired trash, unreferenced blobs, the display cache and stray temporary files.
    /// Returns the number of permanently removed artifacts.
    pub fn cleanup(&self, now: u64) -> Result<usize> {
        let retention = self.limits.trash_retention.as_secs();
        let purged = match now.checked_sub(retention) {
            Some(cutoff) => self.connection().execute(
                "DELETE FROM artifacts WHERE deleted_at <= ?1",
                [i64::try_from(cutoff).unwrap_or(i64::MAX)],
            )?,
            None => 0,
        };

        // Commit the purge before unlinking anything: a failed sweep must never roll back a
        // reference to content it already removed. Hold SQLite's writer lock throughout the sweep
        // so another handle cannot publish a new reference between the lookup and the unlink.
        self.with_writer(|db| {
            let mut referenced =
                db.prepare("SELECT EXISTS(SELECT 1 FROM artifact_versions WHERE sha256 = ?1)")?;
            for entry in std::fs::read_dir(&self.blobs.path)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if check_hash(name).is_err() && !paths::is_owned_temp(name) {
                    continue;
                }
                let meta = std::fs::symlink_metadata(entry.path())?;
                if !meta.is_file() || paths::is_link(&meta) {
                    continue;
                }
                let keep: bool = referenced.query_row([name], |row| row.get(0))?;
                if !keep {
                    std::fs::remove_file(entry.path())?;
                }
            }
            for entry in std::fs::read_dir(&self.render.path)? {
                let entry = entry?;
                let label = entry.file_name();
                let Some(label) = label.to_str() else {
                    continue;
                };
                if label.len() != 32 || !lower_hex(label) {
                    continue;
                }
                let meta = std::fs::symlink_metadata(entry.path())?;
                if !meta.is_dir() || paths::is_link(&meta) {
                    continue;
                }
                let folder = self.render.child(label, false)?;
                for file in std::fs::read_dir(&folder.path)? {
                    let file = file?;
                    let name = file.file_name();
                    let Some(name) = name.to_str() else { continue };
                    if name == "index.html" || paths::is_owned_temp(name) {
                        let meta = std::fs::symlink_metadata(file.path())?;
                        if meta.is_file() && !paths::is_link(&meta) {
                            std::fs::remove_file(file.path())?;
                        }
                    }
                }
            }
            Ok(purged)
        })
    }

    fn connection(&self) -> MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // File access coupled to an index lookup must share the writer lock with cleanup.
    fn with_writer<T>(&self, operation: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self.connection();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = operation(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    fn with_guarded_writer<T, G>(
        &self,
        authorize: impl FnOnce() -> Option<G>,
        operation: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let mut db = self.connection();
        // Acquire SQLite's readers and writer before taking the short-lived grant lock.
        let tx = db.transaction_with_behavior(TransactionBehavior::Exclusive)?;
        let _permit = authorize().ok_or(ArtifactError::AccessDenied)?;
        let result = operation(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    fn check_title(&self, title: &str) -> Result<String> {
        let title: String = title
            .trim()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if title.is_empty() || title.chars().count() > self.limits.max_title_chars {
            return Err(ArtifactError::InvalidTitle);
        }
        Ok(title)
    }

    fn check_size(&self, content: &str) -> Result<()> {
        if content.len() > self.limits.max_version_bytes {
            return Err(ArtifactError::TooLarge {
                size: content.len(),
                limit: self.limits.max_version_bytes,
            });
        }
        Ok(())
    }

    fn store_blob(&self, bytes: &[u8], n: u32, now: u64) -> Result<VersionInfo> {
        let version = VersionInfo {
            n,
            sha256: format!("{:x}", Sha256::digest(bytes)),
            size: bytes.len() as u64,
            created_at: now,
        };
        let path = self.blobs.path.join(&version.sha256);
        match paths::read_file(&path) {
            Ok(existing) => verify_blob(
                existing,
                &version,
                self.limits.max_version_bytes,
                std::io::sink(),
            )?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                write_atomic(&self.blobs.path, &path, bytes)?;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(version)
    }

    fn read_blob(&self, version: &VersionInfo) -> Result<Vec<u8>> {
        check_hash(&version.sha256)?;
        let file = paths::read_file(&self.blobs.path.join(&version.sha256))?;
        let mut bytes = Vec::new();
        verify_blob(file, version, self.limits.max_version_bytes, &mut bytes)?;
        Ok(bytes)
    }
}

fn verify_blob(
    file: std::fs::File,
    version: &VersionInfo,
    limit: usize,
    mut output: impl Write,
) -> Result<()> {
    let expected = version.size;
    if expected > limit as u64 {
        return Err(ArtifactError::TooLarge {
            size: usize::try_from(expected).unwrap_or(usize::MAX),
            limit,
        });
    }
    let corrupt = || ArtifactError::Corrupt(version.sha256.clone());
    if file.metadata()?.len() != expected {
        return Err(corrupt());
    }
    let mut input = file.take(expected + 1);
    let mut buf = [0u8; 16 * 1024];
    let mut hash = Sha256::new();
    let mut seen = 0;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        seen += n as u64;
        if seen > expected {
            return Err(corrupt());
        }
        hash.update(&buf[..n]);
        output.write_all(&buf[..n])?;
    }
    if seen != expected || format!("{:x}", hash.finalize()) != version.sha256 {
        return Err(corrupt());
    }
    Ok(())
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn check_hash(hash: &str) -> Result<()> {
    if hash.len() != 64 || !lower_hex(hash) {
        return Err(ArtifactError::BadIndex("bad hash in index".into()));
    }
    Ok(())
}

fn write_atomic(dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let mut temp = paths::temp(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path)
        .map_err(|e| ArtifactError::Io(e.error))?;
    Ok(())
}

/// Ids come from tool arguments; only the exact shape the store hands out may become a path.
fn check_id(id: &str) -> Result<()> {
    let hex = id.strip_prefix("art-").ok_or(ArtifactError::InvalidId)?;
    if hex.len() == 16
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(ArtifactError::InvalidId)
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, ArtifactStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(dir.path().join("artifacts"), Limits::default()).unwrap();
        (dir, store)
    }

    fn blob_count(dir: &tempfile::TempDir) -> usize {
        std::fs::read_dir(dir.path().join("artifacts/library-v1/blobs"))
            .unwrap()
            .count()
    }

    #[test]
    fn two_identical_versions_share_one_blob() {
        let (dir, store) = store();
        let meta = store
            .create("Page", ArtifactKind::Html, "<p>same</p>", Some("s1"))
            .unwrap();
        let v2 = store.update(&meta.id, "<p>same</p>").unwrap();
        assert_eq!(v2.n, 2);
        assert_eq!(v2.sha256, meta.versions[0].sha256);
        assert_eq!(blob_count(&dir), 1);
        store.update(&meta.id, "<p>other</p>").unwrap();
        assert_eq!(blob_count(&dir), 2);
        // Another artifact with the same content reuses the blob as well.
        store
            .create("Copy", ArtifactKind::Html, "<p>same</p>", None)
            .unwrap();
        assert_eq!(blob_count(&dir), 2);
    }

    #[test]
    fn versions_are_listed_and_read_back() {
        let (dir, store) = store();
        let meta = store
            .create("Doc", ArtifactKind::Markdown, "# one\n", Some("s1"))
            .unwrap();
        store.update(&meta.id, "# two\n").unwrap();
        let versions = store.versions(&meta.id).unwrap();
        assert_eq!(versions.iter().map(|v| v.n).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(store.read(&meta.id, Some(1)).unwrap().1, "# one\n");
        let (latest, text) = store.read(&meta.id, None).unwrap();
        assert_eq!((latest.n, text.as_str()), (2, "# two\n"));
        assert!(matches!(
            store.read(&meta.id, Some(3)),
            Err(ArtifactError::VersionNotFound { version: 3, .. })
        ));
        let diff = store.diff(&meta.id, 1, 2).unwrap();
        assert_eq!((diff.inserted, diff.deleted), (1, 1));

        store
            .create(
                "Other",
                ArtifactKind::Mermaid,
                "graph TD\nA-->B",
                Some("s2"),
            )
            .unwrap();
        assert_eq!(store.list(None).unwrap().len(), 2);
        let s1 = store.list(Some("s1")).unwrap();
        assert_eq!(s1.len(), 1);
        assert_eq!(s1[0].title, "Doc");

        // A fresh store over the same folder sees the same data.
        let reopened =
            ArtifactStore::open(dir.path().join("artifacts"), Limits::default()).unwrap();
        assert_eq!(reopened.get(&meta.id).unwrap().versions.len(), 2);
    }

    #[test]
    fn version_over_the_count_limit_is_rejected() {
        let (_dir, store) = store();
        let meta = store
            .create("Many", ArtifactKind::Html, "v1", None)
            .unwrap();
        for i in 2..=200 {
            store.update(&meta.id, &format!("v{i}")).unwrap();
        }
        assert!(matches!(
            store.update(&meta.id, "v201"),
            Err(ArtifactError::TooManyVersions { limit: 200 })
        ));
        assert_eq!(store.versions(&meta.id).unwrap().len(), 200);
    }

    #[test]
    fn content_over_the_size_limit_is_rejected() {
        let (_dir, store) = store();
        let big = "x".repeat(2 * 1024 * 1024 + 1);
        assert!(matches!(
            store.create("Big", ArtifactKind::Html, &big, None),
            Err(ArtifactError::TooLarge { .. })
        ));
        let meta = store.create("Ok", ArtifactKind::Html, "x", None).unwrap();
        assert!(matches!(
            store.update(&meta.id, &big),
            Err(ArtifactError::TooLarge { .. })
        ));
        let exact = "x".repeat(2 * 1024 * 1024);
        store.update(&meta.id, &exact).unwrap();
        assert!(store.list(None).unwrap().len() == 1);
    }

    #[test]
    fn bad_ids_and_titles_are_rejected() {
        let (_dir, store) = store();
        for id in [
            "../items/x",
            "art-../../x",
            "art-0123456789ABCDEF",
            "art-0123",
            "",
        ] {
            assert!(
                matches!(store.get(id), Err(ArtifactError::InvalidId)),
                "{id}"
            );
        }
        assert!(matches!(
            store.create("   ", ArtifactKind::Html, "x", None),
            Err(ArtifactError::InvalidTitle)
        ));
        assert!(matches!(
            store.create(&"t".repeat(201), ArtifactKind::Html, "x", None),
            Err(ArtifactError::InvalidTitle)
        ));
        let meta = store.create("a\nb", ArtifactKind::Html, "x", None).unwrap();
        assert_eq!(meta.title, "a b");
    }

    #[test]
    fn delete_goes_to_trash_restore_brings_it_back_cleanup_purges() {
        let (dir, store) = store();
        let keep = store
            .create("Keep", ArtifactKind::Html, "keep", None)
            .unwrap();
        let gone = store
            .create("Gone", ArtifactKind::Html, "gone", None)
            .unwrap();
        store.delete(&gone.id).unwrap();
        assert!(matches!(
            store.get(&gone.id),
            Err(ArtifactError::NotFound(_))
        ));
        let trash = store.list_trash().unwrap();
        assert_eq!(trash.len(), 1);
        assert!(trash[0].deleted_at.is_some());
        // Content is still on disk while in the trash.
        assert_eq!(blob_count(&dir), 2);

        let restored = store.restore(&gone.id).unwrap();
        assert_eq!(restored.deleted_at, None);
        assert_eq!(store.read(&gone.id, None).unwrap().1, "gone");

        store.delete(&gone.id).unwrap();
        // Within retention nothing is purged.
        assert_eq!(store.cleanup(now_secs()).unwrap(), 0);
        assert_eq!(blob_count(&dir), 2);
        let later = now_secs() + store.limits().trash_retention.as_secs() + 1;
        assert_eq!(store.cleanup(later).unwrap(), 1);
        assert!(store.list_trash().unwrap().is_empty());
        assert_eq!(blob_count(&dir), 1);
        assert_eq!(store.read(&keep.id, None).unwrap().1, "keep");
    }

    #[test]
    fn cleanup_removes_stray_files_and_display_cache() {
        let (dir, store) = store();
        let meta = store
            .create("P", ArtifactKind::Html, "<p>x</p>", None)
            .unwrap();
        let page = store.prepare_display(&meta.id, None).unwrap();
        assert!(page.folder.join("index.html").exists());
        let blobs = dir.path().join("artifacts/library-v1/blobs");
        let own_temp = paths::temp(&blobs).unwrap().keep().unwrap().1;
        std::fs::write(blobs.join("owner.txt"), b"untouched").unwrap();
        std::fs::write(page.folder.join("owner.txt"), b"untouched").unwrap();
        std::fs::create_dir(dir.path().join("artifacts/items")).unwrap();
        let legacy_temp = dir.path().join("artifacts/items/.tmpX");
        std::fs::write(&legacy_temp, b"untouched").unwrap();
        store.cleanup(now_secs()).unwrap();
        assert!(!own_temp.exists());
        assert!(!page.folder.join("index.html").exists());
        assert_eq!(
            std::fs::read(page.folder.join("owner.txt")).unwrap(),
            b"untouched"
        );
        assert_eq!(
            std::fs::read(blobs.join("owner.txt")).unwrap(),
            b"untouched"
        );
        assert_eq!(std::fs::read(legacy_temp).unwrap(), b"untouched");
        assert_eq!(store.read(&meta.id, None).unwrap().1, "<p>x</p>");
    }

    #[test]
    fn corrupted_blob_is_reported_not_returned() {
        let (dir, store) = store();
        let meta = store
            .create("P", ArtifactKind::Html, "original", None)
            .unwrap();
        let sha = &meta.versions[0].sha256;
        std::fs::write(
            dir.path().join("artifacts/library-v1/blobs").join(sha),
            b"tampered",
        )
        .unwrap();
        assert!(matches!(
            store.read(&meta.id, None),
            Err(ArtifactError::Corrupt(_))
        ));
    }

    #[test]
    fn diagram_export_masks_the_selected_version_before_writing_or_reusing_its_page() {
        let (_dir, store) = store();
        let diagram = store
            .create(
                "Flow",
                ArtifactKind::Mermaid,
                "graph LR\nA[owner-fixture]-->B",
                None,
            )
            .unwrap();
        store.update(&diagram.id, "graph LR\nC-->D").unwrap();
        let prepare = || {
            store
                .prepare_diagram(&diagram.id, 1, |s| s.replace("owner-fixture", "Hidden"))
                .unwrap()
        };
        let page = prepare().folder.join("index.html");
        let expected = std::fs::read_to_string(&page).unwrap();
        assert!(
            expected.contains("Hidden")
                && !expected.contains("owner-fixture")
                && !expected.contains("C--")
        );
        std::fs::write(&page, "stale cache").unwrap();
        prepare();
        assert_eq!(std::fs::read_to_string(page).unwrap(), expected);
        let note = store
            .create("Notes", ArtifactKind::Markdown, "# Title", None)
            .unwrap();
        assert!(matches!(
            store.prepare_diagram(&note.id, 1, str::to_owned),
            Err(ArtifactError::NotDiagram)
        ));
        let masked = store
            .prepare_document(&note.id, 1, |text| text.replace("Title", "Report"))
            .unwrap();
        let html = std::fs::read_to_string(masked.folder.join("index.html")).unwrap();
        assert!(html.contains("Report") && !html.contains("Title"));
        assert!(matches!(
            store.prepare_document(&diagram.id, 1, str::to_owned),
            Err(ArtifactError::NotDocument)
        ));
    }

    #[test]
    fn display_page_is_written_with_policy_first() {
        let (_dir, store) = store();
        let meta = store
            .create(
                "P",
                ArtifactKind::Html,
                "<head><meta http-equiv=\"Content-Security-Policy\" content=\"default-src *\"></head><script>x()</script>",
                None,
            )
            .unwrap();
        let page = store.prepare_display(&meta.id, None).unwrap();
        assert!(page.host.ends_with(".navak-artifact.invalid"));
        assert_eq!(page.url, format!("https://{}/index.html", page.host));
        let html = std::fs::read_to_string(page.folder.join("index.html")).unwrap();
        let after_head = html.split_once("<head>").map(|(_, rest)| rest).unwrap();
        assert!(after_head.starts_with(
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none';"
        ));
        assert!(page.response_headers.iter().any(|(name, value)| {
            name == "Content-Security-Policy" && value.starts_with("default-src 'none';")
        }));
    }

    #[test]
    fn export_and_publish_from_the_store() {
        let (dir, store) = store();
        let meta = store
            .create("Notes", ArtifactKind::Markdown, "# v1\n", None)
            .unwrap();
        store
            .update(&meta.id, "# v2\n<script>x</script>\n")
            .unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let md = store
            .export_version(
                &meta.id,
                Some(1),
                ExportFormat::Source,
                &out,
                "notes.md",
                false,
            )
            .unwrap();
        assert_eq!(std::fs::read(&md).unwrap(), b"# v1\n");
        let html = store
            .export_version(
                &meta.id,
                None,
                ExportFormat::Page,
                &out,
                "notes.html",
                false,
            )
            .unwrap();
        let html = std::fs::read_to_string(html).unwrap();
        assert!(html.contains("Content-Security-Policy"));
        assert!(!html.contains("<script>x"));
        assert!(matches!(
            store.export_version(
                &meta.id,
                None,
                ExportFormat::Source,
                &out,
                "../escape.md",
                false
            ),
            Err(ArtifactError::ExportPath(_))
        ));
        assert!(!dir.path().join("escape.md").exists());

        let req = store
            .publish_request(
                &meta.id,
                Some(2),
                PublishTarget::WebdavPut {
                    url: "https://files.example.test/notes.md".into(),
                },
                &|s: &str| s.to_owned(),
            )
            .unwrap();
        assert_eq!(req.version, 2);
        assert_eq!(req.sha256, store.versions(&meta.id).unwrap()[1].sha256);
        req.verify_content(store.read(&meta.id, Some(2)).unwrap().1.as_bytes())
            .unwrap();
    }
}

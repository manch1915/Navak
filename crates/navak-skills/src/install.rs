//! Installing a skill in two steps: stage and check, then move into place on request.
//!
//! [`stage`] writes a fetched folder into a fresh temporary folder, refusing any path that
//! could leave it, links, duplicates and anything past the [`InstallLimits`]; then it
//! parses and scans the staged copy and returns a [`StagedSkill`] whose
//! [`InstallCard`] is what the person sees. Nothing reaches a skills folder yet; dropping
//! the [`StagedSkill`] removes the staging folder.
//!
//! [`StagedSkill::install`] runs only on an explicit confirmation. It hashes the staged
//! files again and refuses if they no longer match the card, copies them next to the
//! target inside a [`STAGING_DIR`] folder (same volume, two levels down, so no agent sees
//! a half-copied skill) and renames the copy into place. An existing skill is replaced
//! only with [`InstallRequest::overwrite`]; it is first moved aside and restored if the
//! final rename fails.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tempfile::TempDir;

use crate::catalog::{CommitId, FetchedKind, FetchedSkill, SkillSourceRef};
use crate::error::{Error, Result};
use crate::fsutil::{self, Links, WalkOptions};
use crate::hash;
use crate::paths;
use crate::scan::{ScanReport, Scanner};
use crate::skill::{self, ReadLimits, SKILL_MD, Skill};

/// Folder inside a skills folder where copies are assembled before the final rename.
/// Listings skip it.
pub const STAGING_DIR: &str = ".navak-staging";

/// Limits for a fetched skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallLimits {
    /// Most files.
    pub max_files: usize,
    /// Largest single file.
    pub max_file_bytes: u64,
    /// Largest total.
    pub max_total_bytes: u64,
    /// Deepest path, in folders.
    pub max_depth: usize,
}

impl Default for InstallLimits {
    fn default() -> Self {
        Self {
            max_files: 500,
            max_file_bytes: 2 * 1024 * 1024,
            max_total_bytes: 10 * 1024 * 1024,
            max_depth: 12,
        }
    }
}

impl InstallLimits {
    fn read_limits(&self) -> ReadLimits {
        ReadLimits {
            max_files: self.max_files,
            max_depth: self.max_depth.saturating_add(1),
            max_file_bytes: self.max_file_bytes,
            max_total_bytes: self.max_total_bytes,
        }
    }
}

/// What the person sees before installing.
#[derive(Debug, Clone, PartialEq)]
pub struct InstallCard {
    /// Where it comes from.
    pub source: SkillSourceRef,
    /// The pinned commit.
    pub commit: CommitId,
    /// The parsed skill, with every file.
    pub skill: Skill,
    /// The scan.
    pub report: ScanReport,
    /// Content hash ([`crate::hash`]); confirmation must repeat it.
    pub hash: String,
    /// The folder name it will get.
    pub install_name: String,
}

/// A checked skill in a temporary folder.
#[derive(Debug)]
pub struct StagedSkill {
    _dir: TempDir,
    root: PathBuf,
    card: InstallCard,
    limits: InstallLimits,
}

/// Where and how to install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRequest {
    /// The skills folder (`~/.claude/skills`, `.agents/skills`, …); created if missing.
    pub target_root: PathBuf,
    /// The hash shown on the card.
    pub expected_hash: String,
    /// Replace a skill of the same name.
    pub overwrite: bool,
}

/// What was installed, for the record kept to update and compare later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstallRecord {
    /// The folder name.
    pub name: String,
    /// The installed folder.
    pub dir: PathBuf,
    /// Where it came from.
    pub source: SkillSourceRef,
    /// The pinned commit.
    pub commit: CommitId,
    /// Content hash.
    pub hash: String,
}

/// Stages what a [`crate::catalog::SkillFetcher`] returned for `commit`, after checking
/// that it is that commit.
///
/// The fetch is the only asynchronous step; this one writes to disk, hashes and scans,
/// all blocking. Call it from a blocking context (for example inside
/// `tokio::task::spawn_blocking`), never directly on an async runtime thread:
///
/// ```ignore
/// let fetched = fetcher.fetch(&source, &commit).await?;
/// let staged = tokio::task::spawn_blocking(move || {
///     prepare(fetched, source, &commit, &staging_root, &limits, &scanner)
/// })
/// .await??;
/// ```
///
/// # Errors
/// [`Error::InvalidCommit`] when the fetched commit differs, or what [`stage`] returns.
pub fn prepare(
    fetched: FetchedSkill,
    source: SkillSourceRef,
    commit: &CommitId,
    staging_root: &Path,
    limits: &InstallLimits,
    scanner: &Scanner,
) -> Result<StagedSkill> {
    if fetched.commit != *commit {
        return Err(Error::InvalidCommit(fetched.commit.as_str().to_owned()));
    }
    stage(fetched, source, staging_root, limits, scanner)
}

/// Writes a fetched skill into a new temporary folder under `staging_root`, then parses,
/// hashes and scans it.
///
/// # Errors
/// [`Error::UnsafePath`] for a path that could leave the folder, a link or a duplicate
/// name; [`Error::Limit`] past `limits`; [`Error::MissingSkillMd`] without a top-level
/// `SKILL.md`; [`Error::InvalidName`] when no usable folder name can be derived;
/// [`Error::Io`] when writing fails. The temporary folder is removed on every error.
pub fn stage(
    fetched: FetchedSkill,
    source: SkillSourceRef,
    staging_root: &Path,
    limits: &InstallLimits,
    scanner: &Scanner,
) -> Result<StagedSkill> {
    check_entries(&fetched, limits)?;
    std::fs::create_dir_all(staging_root).map_err(|e| Error::io(staging_root, e))?;
    paths::check_component(source.folder())?;
    let dir = tempfile::Builder::new()
        .prefix("skill-")
        .tempdir_in(staging_root)
        .map_err(|e| Error::io(staging_root, e))?;
    let root = dir.path().join(source.folder());
    std::fs::create_dir(&root).map_err(|e| Error::io(&root, e))?;
    for entry in &fetched.entries {
        // The `skills` installer does not copy these either; the hash leaves them out.
        if hash::is_excluded(&entry.path) {
            continue;
        }
        let dest = paths::join_checked(&root, &entry.path)?;
        match &entry.kind {
            FetchedKind::Dir => {
                std::fs::create_dir_all(&dest).map_err(|e| Error::io(&dest, e))?;
            }
            FetchedKind::File(bytes) => {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| Error::io(parent, e))?;
                }
                write_new(&dest, bytes)?;
            }
            FetchedKind::Symlink(_) => {
                return Err(Error::UnsafePath {
                    path: entry.path.clone(),
                    reason: "link inside skill folder",
                });
            }
        }
    }
    let read = limits.read_limits();
    let skill = skill::read_skill_dir(&root, &read)?;
    let hash = hash::hash_files(&skill.files)?;
    let install_name = install_name(&skill, &source)?;
    let report = scanner.scan(&skill);
    Ok(StagedSkill {
        _dir: dir,
        root,
        card: InstallCard {
            source,
            commit: fetched.commit,
            skill,
            report,
            hash,
            install_name,
        },
        limits: *limits,
    })
}

fn write_new(dest: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(|e| Error::io(dest, e))?;
    f.write_all(bytes).map_err(|e| Error::io(dest, e))
}

fn check_entries(fetched: &FetchedSkill, limits: &InstallLimits) -> Result<()> {
    if fetched.entries.len() > limits.max_files {
        return Err(Error::Limit(format!(
            "{} entries, at most {} allowed",
            fetched.entries.len(),
            limits.max_files
        )));
    }
    let mut total: u64 = 0;
    let mut seen = std::collections::HashMap::new();
    let mut has_skill_md = false;
    for entry in &fetched.entries {
        let parts = paths::check_relative_path(&entry.path)?;
        if parts.len() > limits.max_depth {
            return Err(Error::Limit(format!("{} is too deep", entry.path)));
        }
        let is_file = matches!(entry.kind, FetchedKind::File(_));
        if let Some(was_file) = seen.insert(paths::fold_key(&entry.path), is_file)
            && (was_file || is_file)
        {
            return Err(Error::UnsafePath {
                path: entry.path.clone(),
                reason: "duplicate path (names differ only in case)",
            });
        }
        match &entry.kind {
            FetchedKind::File(bytes) => {
                let size = bytes.len() as u64;
                if size > limits.max_file_bytes {
                    return Err(Error::Limit(format!("{} is too large", entry.path)));
                }
                total = total.saturating_add(size);
                if total > limits.max_total_bytes {
                    return Err(Error::Limit("skill is too large".into()));
                }
                if entry.path == SKILL_MD {
                    has_skill_md = true;
                }
            }
            FetchedKind::Dir => {}
            FetchedKind::Symlink(_) => {
                return Err(Error::UnsafePath {
                    path: entry.path.clone(),
                    reason: "link inside skill folder",
                });
            }
        }
    }
    // A file may not also be a folder prefix of another path (`a` and `a/b`).
    for entry in &fetched.entries {
        let key = paths::fold_key(&entry.path);
        let mut prefix = String::new();
        for part in key.split('/') {
            if !prefix.is_empty() {
                if seen.get(&prefix) == Some(&true) {
                    return Err(Error::UnsafePath {
                        path: entry.path.clone(),
                        reason: "path goes through a file",
                    });
                }
                prefix.push('/');
            }
            prefix.push_str(part);
        }
    }
    if !has_skill_md {
        return Err(Error::MissingSkillMd(PathBuf::from(
            fetched.commit.as_str(),
        )));
    }
    Ok(())
}

/// The folder name: the `name` field when it follows the standard, else the upstream
/// folder name when that does.
fn install_name(skill: &Skill, source: &SkillSourceRef) -> Result<String> {
    let candidates = [
        skill.frontmatter.name.as_deref().map(str::trim),
        Some(source.folder()),
    ];
    for name in candidates.into_iter().flatten() {
        if skill::validate_name(name).is_ok() && paths::check_component(name).is_ok() {
            return Ok(name.to_owned());
        }
    }
    Err(Error::InvalidName {
        name: source.folder().to_owned(),
        reason: "neither the name field nor the folder is a valid skill name",
    })
}

impl StagedSkill {
    /// What to show.
    pub fn card(&self) -> &InstallCard {
        &self.card
    }

    /// The staging folder.
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Moves the staged skill into `request.target_root`. Consumes the staged skill; its
    /// temporary folder is removed whatever the outcome.
    ///
    /// # Errors
    /// [`Error::HashMismatch`] when the staged files or the expected hash differ from the
    /// card; [`Error::AlreadyExists`] when the target exists and `overwrite` is off;
    /// [`Error::UnsafePath`] when a link appeared in the staged folder or [`STAGING_DIR`] is a
    /// link or resolves outside `target_root`; [`Error::Io`]. On these errors the target is
    /// as it was before. The one exception is [`Error::RestoreFailed`]: the new version
    /// could not be moved in and the previous one could not be moved back; the target is
    /// then missing and the previous version is kept at the path the error names.
    pub fn install(self, request: &InstallRequest) -> Result<InstallRecord> {
        self.with_verified_copy(request, |ready| ready.place(request.overwrite))?
    }

    /// Prepare and hash the exact copy on the destination volume before the caller's
    /// final authorization. Dropping the copy without publishing it leaves the target intact.
    pub fn with_verified_copy<T>(
        self,
        request: &InstallRequest,
        finish: impl FnOnce(VerifiedCopy<'_>) -> T,
    ) -> Result<T> {
        let card = &self.card;
        if request.expected_hash != card.hash {
            return Err(Error::HashMismatch);
        }
        let (entries, notes) = fsutil::walk(
            &self.root,
            &WalkOptions {
                max_depth: self.limits.max_depth.saturating_add(1),
                max_entries: self.limits.max_files.saturating_add(1),
                links: Links::Refuse,
                skip_dirs: &[],
            },
        )?;
        if !notes.is_empty() || entries.len() > self.limits.max_files {
            return Err(Error::HashMismatch);
        }
        if staged_hash(&entries, &self.limits)? != card.hash {
            return Err(Error::HashMismatch);
        }
        let name = card.install_name.clone();
        paths::check_component(&name)?;
        let root = &request.target_root;
        std::fs::create_dir_all(root).map_err(|e| Error::io(root, e))?;
        let target = root.join(&name);
        let exists = std::fs::symlink_metadata(&target).is_ok();
        if exists && !request.overwrite {
            return Err(Error::AlreadyExists(target));
        }
        let area = root.join(STAGING_DIR);
        if let Ok(m) = std::fs::symlink_metadata(&area)
            && (m.file_type().is_symlink() || !m.is_dir())
        {
            return Err(Error::UnsafePath {
                path: area.display().to_string(),
                reason: "staging folder is a link or not a folder",
            });
        }
        std::fs::create_dir_all(&area).map_err(|e| Error::io(&area, e))?;
        let inside = match (std::fs::canonicalize(&area), std::fs::canonicalize(root)) {
            (Ok(a), Ok(r)) => a.starts_with(&r),
            _ => false,
        };
        if !inside {
            let _ = std::fs::remove_dir(&area);
            return Err(Error::UnsafePath {
                path: area.display().to_string(),
                reason: "staging folder resolves outside the skills folder",
            });
        }
        let record = InstallRecord {
            name,
            dir: target,
            source: card.source.clone(),
            commit: card.commit.clone(),
            hash: card.hash.clone(),
        };
        let result = with_copy(&entries, &area, record, &self.limits, finish);
        let _ = std::fs::remove_dir(&area);
        result
    }
}

fn staged_hash(entries: &[fsutil::WalkEntry], limits: &InstallLimits) -> Result<String> {
    let mut files = Vec::with_capacity(entries.len());
    for e in entries {
        if hash::is_excluded(&e.rel) {
            continue;
        }
        let bytes = skill::read_limited(&e.path, limits.max_file_bytes)
            .map_err(|err| Error::io(&e.path, err))?
            .ok_or(Error::HashMismatch)?;
        files.push((e.rel.clone(), bytes));
    }
    Ok(hash::content_hash(
        files.iter().map(|(p, b)| (p.as_str(), b.as_slice())),
    ))
}

fn with_copy<T>(
    entries: &[fsutil::WalkEntry],
    area: &Path,
    record: InstallRecord,
    limits: &InstallLimits,
    finish: impl FnOnce(VerifiedCopy<'_>) -> T,
) -> Result<T> {
    let mut work = tempfile::Builder::new()
        .prefix("install-")
        .tempdir_in(area)
        .map_err(|e| Error::io(area, e))?;
    let copy = work.path().join("new");
    fsutil::copy_tree(entries, &copy)?;
    let read = limits.read_limits();
    if hash::hash_dir(&copy, &read)? != record.hash {
        return Err(Error::HashMismatch);
    }
    Ok(finish(VerifiedCopy {
        work: &mut work,
        copy,
        record,
    }))
}

/// A hash-checked local copy. The final operation only renames directories.
pub struct VerifiedCopy<'a> {
    work: &'a mut tempfile::TempDir,
    copy: PathBuf,
    record: InstallRecord,
}

impl VerifiedCopy<'_> {
    /// Publish once, refusing any existing target at the point of publication.
    pub fn publish(self) -> Result<InstallRecord> {
        self.place(false)
    }

    fn place(self, overwrite: bool) -> Result<InstallRecord> {
        let Self { work, copy, record } = self;
        let target = &record.dir;
        let exists = std::fs::symlink_metadata(target).is_ok();
        if exists && !overwrite {
            return Err(Error::AlreadyExists(target.clone()));
        }
        let old = work.path().join("old");
        if exists {
            fsutil::rename(target, &old).map_err(|e| Error::io(target, e))?;
        }
        if let Err(e) = fsutil::rename(&copy, target) {
            if exists && fsutil::rename(&old, target).is_err() {
                // The previous version cannot go back: keep it where it is, marked so that
                // `cleanup_leftovers` leaves it alone, and say where it is.
                let _ = std::fs::write(work.path().join(KEPT_MARKER), b"");
                work.disable_cleanup(true);
                let kept_dir = work.path();
                return Err(Error::RestoreFailed {
                    target: target.to_path_buf(),
                    kept: kept_dir.join("old"),
                    source: e,
                });
            }
            return Err(Error::io(target, e));
        }
        Ok(record)
    }
}

/// File that marks a work folder holding a previous version that could not be put back.
pub const KEPT_MARKER: &str = ".navak-kept";

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Removes a link (a directory junction or symbolic link, or a file link) without
/// touching what it points to.
fn remove_link(path: &Path) -> std::io::Result<()> {
    std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path))
}

/// Removes copies left in `target_root`'s [`STAGING_DIR`] by an install that was cut off
/// (power loss, killed process). Returns how many were removed.
///
/// Links are removed as links: nothing behind a link is entered or deleted, including
/// when [`STAGING_DIR`] itself is a link. Work folders marked with [`KEPT_MARKER`] hold a
/// previous version that could not be restored ([`Error::RestoreFailed`]) and are left
/// alone.
///
/// # Errors
/// [`Error::Io`] when the folder cannot be read.
pub fn cleanup_leftovers(target_root: &Path) -> Result<usize> {
    let area = target_root.join(STAGING_DIR);
    match std::fs::symlink_metadata(&area) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(Error::io(&area, e)),
        Ok(m) if m.file_type().is_symlink() => {
            remove_link(&area).map_err(|e| Error::io(&area, e))?;
            return Ok(1);
        }
        Ok(m) if !m.is_dir() => return Ok(0),
        Ok(_) => {}
    }
    let reader = std::fs::read_dir(&area).map_err(|e| Error::io(&area, e))?;
    let mut removed = 0;
    for item in reader.flatten() {
        let path = item.path();
        let ok = if is_link(&path) {
            remove_link(&path)
        } else if path.join(KEPT_MARKER).exists() {
            continue;
        } else if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if ok.is_ok() {
            removed += 1;
        }
    }
    let _ = std::fs::remove_dir(&area);
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::FetchedEntry;

    #[test]
    fn interrupted_copy_leaves_no_partial_skill() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        let target = tmp.path().join("skills");
        let entries = (0..5)
            .map(|i| FetchedEntry {
                path: format!("docs/{i}.md"),
                kind: FetchedKind::File(b"text".to_vec()),
            })
            .chain(std::iter::once(FetchedEntry {
                path: SKILL_MD.into(),
                kind: FetchedKind::File(b"---\nname: cut\ndescription: d\n---\n".to_vec()),
            }))
            .collect();
        let fetched = FetchedSkill {
            commit: CommitId::parse(&"a".repeat(40)).unwrap(),
            entries,
        };
        let source = SkillSourceRef::new("o/r", "cut").unwrap();
        let scanner = Scanner::builtin().unwrap();
        let staged = stage(
            fetched,
            source,
            &staging,
            &InstallLimits::default(),
            &scanner,
        )
        .unwrap();
        let hash = staged.card().hash.clone();
        fsutil::FAIL_AFTER.with(|f| f.set(Some(3)));
        let result = staged.install(&InstallRequest {
            target_root: target.clone(),
            expected_hash: hash,
            overwrite: false,
        });
        fsutil::FAIL_AFTER.with(|f| f.set(None));
        assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
        assert!(!target.join("cut").exists());
        assert!(!target.join(STAGING_DIR).exists());
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    }

    fn files_with(dir: &Path, content: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else {
            return out;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(files_with(&p, content));
            } else if std::fs::read_to_string(&p).is_ok_and(|t| t == content) {
                out.push(p);
            }
        }
        out
    }

    #[test]
    fn fix4_failed_swap_and_restore_keeps_the_old_version() {
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        let target = tmp.path().join("skills");
        std::fs::create_dir_all(target.join("pdf")).unwrap();
        std::fs::write(target.join("pdf").join("SKILL.md"), "old version").unwrap();
        let fetched = FetchedSkill {
            commit: CommitId::parse(&"a".repeat(40)).unwrap(),
            entries: vec![FetchedEntry {
                path: SKILL_MD.into(),
                kind: FetchedKind::File(b"---\nname: pdf\ndescription: d\n---\n".to_vec()),
            }],
        };
        let scanner = Scanner::builtin().unwrap();
        let staged = stage(
            fetched,
            SkillSourceRef::new("o/r", "pdf").unwrap(),
            &staging,
            &InstallLimits::default(),
            &scanner,
        )
        .unwrap();
        let hash = staged.card().hash.clone();
        // The first rename (old version aside) works; the swap and the restore fail.
        fsutil::FAIL_RENAMES_AFTER.with(|f| f.set(Some(1)));
        let result = staged.install(&InstallRequest {
            target_root: target.clone(),
            expected_hash: hash,
            overwrite: true,
        });
        fsutil::FAIL_RENAMES_AFTER.with(|f| f.set(None));
        assert!(result.is_err());
        let kept = files_with(&target, "old version");
        assert_eq!(kept.len(), 1, "old version lost: {result:?}");
        let message = result
            .as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(
            message.contains(&*kept[0].parent().unwrap().to_string_lossy()),
            "error does not name the kept copy: {result:?}"
        );
        cleanup_leftovers(&target).unwrap();
        assert_eq!(
            files_with(&target, "old version").len(),
            1,
            "cleanup removed it"
        );
    }
}

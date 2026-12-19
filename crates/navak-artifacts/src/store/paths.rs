use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

pub(super) const LIBRARY: &str = "library-v1";

/// Keeps every directory component open for the lifetime of a path-based operation.
#[derive(Debug)]
pub(super) struct HeldDir {
    pub(super) path: PathBuf,
    handles: Vec<Arc<File>>,
}

impl HeldDir {
    pub(super) fn open(path: &Path, create: bool) -> io::Result<Self> {
        if path.components().any(|part| part == Component::ParentDir) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid artifact directory",
            ));
        }
        let path = std::path::absolute(path)?;
        #[cfg(windows)]
        {
            let unsupported = || {
                io::Error::new(
                    ErrorKind::Unsupported,
                    "artifact directory requires a local NTFS volume",
                )
            };
            let Some(Component::Prefix(prefix)) = path.components().next() else {
                return Err(unsupported());
            };
            let (std::path::Prefix::Disk(drive) | std::path::Prefix::VerbatimDisk(drive)) =
                prefix.kind()
            else {
                return Err(unsupported());
            };
            // Check before creating directories. Mount points below the drive root are
            // rejected by open_part, so the checked path never crosses to another volume.
            if !navak_win::file_links::is_local_ntfs(drive).map_err(io::Error::other)? {
                return Err(unsupported());
            }
        }
        let mut current = PathBuf::new();
        let mut handles = Vec::new();
        for component in path.components() {
            current.push(component);
            if !matches!(component, Component::Normal(_)) {
                continue;
            }
            let handle = open_dir(&current, create)?;
            #[cfg(windows)]
            if let Some(previous) = handles.last_mut()
                && let Some(parent) = current.parent()
            {
                // Handoff: the old guard still denies writes while we pin this real child.
                // With a child that cannot be removed, the parent cannot become a junction
                // (NTFS requires an empty directory). Keep denying parent rename/delete but
                // allow ordinary sibling files to be renamed in the owner's directory.
                *previous = Arc::new(open_part(parent, Entry::Ancestor)?);
            }
            handles.push(Arc::new(handle));
        }
        Ok(Self { path, handles })
    }

    pub(super) fn child(&self, name: &str, create: bool) -> io::Result<Self> {
        if Path::new(name).file_name() != Some(std::ffi::OsStr::new(name)) || name.contains(':') {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid artifact child",
            ));
        }
        // Inherit the checked path and its live handles; only open the new owned component.
        let path = self.path.join(name);
        let mut handles = self.handles.clone();
        handles.push(Arc::new(open_dir(&path, create)?));
        Ok(Self { path, handles })
    }
}

fn open_dir(path: &Path, create: bool) -> io::Result<File> {
    match open_part(path, Entry::Directory) {
        Err(error) if create && error.kind() == ErrorKind::NotFound => {
            // The parent is still pinned. A concurrent opener can create the same part.
            match fs::create_dir(path) {
                Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
                _ => {}
            }
            open_part(path, Entry::Directory)
        }
        result => result,
    }
}

enum Entry {
    File,
    Directory,
    #[cfg(windows)]
    Ancestor,
}

pub(super) fn read_file(path: &Path) -> io::Result<File> {
    open_part(path, Entry::File)
}

fn open_part(path: &Path, entry: Entry) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // OPEN_REPARSE_POINT | BACKUP_SEMANTICS. No component ever shares DELETE.
        let share = if matches!(entry, Entry::Ancestor) {
            3
        } else {
            1
        };
        options
            .custom_flags(0x0020_0000 | 0x0200_0000)
            .share_mode(share);
    }
    #[cfg(not(windows))]
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "linked artifact path",
        ));
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    let directory = !matches!(entry, Entry::File);
    if is_link(&meta) || (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "unexpected artifact path type",
        ));
    }
    Ok(file)
}

pub(super) fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        meta.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

pub(super) fn is_owned_temp(name: &str) -> bool {
    name.strip_prefix(".navak-artifact-")
        .and_then(|s| s.strip_suffix(".tmp"))
        .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[cfg(not(windows))]
type ArtifactTemp = tempfile::NamedTempFile;

#[cfg(windows)]
pub(super) struct ArtifactTemp {
    // File must close before TempPath removes the exclusively opened staging file.
    file: navak_win::file_rename::StagedFile,
    path: tempfile::TempPath,
}

#[cfg(windows)]
impl ArtifactTemp {
    pub(super) fn as_file(&self) -> &File {
        self.file.file()
    }

    pub(super) fn persist(self, path: impl AsRef<Path>) -> Result<(), tempfile::PathPersistError> {
        self.publish(path.as_ref(), true)
    }

    pub(super) fn persist_noclobber(
        self,
        path: impl AsRef<Path>,
    ) -> Result<(), tempfile::PathPersistError> {
        self.publish(path.as_ref(), false)
    }

    fn publish(self, target: &Path, replace: bool) -> Result<(), tempfile::PathPersistError> {
        let Self { file, mut path } = self;
        let result = (|| {
            let name = target
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|name| {
                    target.parent() == path.parent()
                        && (*name == "index.html" || super::check_hash(name).is_ok())
                })
                .ok_or_else(|| {
                    io::Error::new(ErrorKind::InvalidInput, "unexpected artifact destination")
                })?;
            file.rename_in_parent(name, replace)
        })();
        drop(file);
        if let Err(error) = result {
            return Err(tempfile::PathPersistError { error, path });
        }
        path.disable_cleanup(true);
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn keep(self) -> io::Result<(navak_win::file_rename::StagedFile, PathBuf)> {
        tempfile::NamedTempFile::from_parts(self.file, self.path)
            .keep()
            .map_err(|e| e.error)
    }
}

#[cfg(windows)]
impl io::Write for ArtifactTemp {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.file().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.file().flush()
    }
}

pub(super) fn temp(dir: &Path) -> io::Result<ArtifactTemp> {
    let mut builder = tempfile::Builder::new();
    builder
        .prefix(".navak-artifact-")
        .suffix(".tmp")
        .rand_bytes(6);
    #[cfg(not(windows))]
    {
        builder.tempfile_in(dir)
    }
    #[cfg(windows)]
    {
        let (file, path) = builder
            .make_in(dir, navak_win::file_rename::StagedFile::create)?
            .into_parts();
        Ok(ArtifactTemp { file, path })
    }
}

// Keep the output directory pinned until publication or cleanup. Drop the staging
// handle before releasing its directory guards, including when the owner cancels.
pub(crate) struct PendingGif {
    tmp: ArtifactTemp,
    target: PathBuf,
    _dir: HeldDir,
}

impl PendingGif {
    pub(crate) fn stage(session_dir: &Path, bytes: Vec<u8>, create: bool) -> io::Result<Self> {
        use io::Write as _;
        if !session_dir.is_absolute() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "expected an absolute session directory",
            ));
        }
        let dir = HeldDir::open(session_dir, create)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix("preview-").rand_bytes(16).suffix(".part");
        #[cfg(windows)]
        let (mut tmp, target) = {
            let (file, path) = builder
                .make_in(&dir.path, navak_win::file_rename::StagedFile::create)?
                .into_parts();
            let target = path.with_extension("gif");
            (ArtifactTemp { file, path }, target)
        };
        #[cfg(not(windows))]
        let (mut tmp, target) = {
            let tmp = builder.tempfile_in(&dir.path)?;
            let target = tmp.path().with_extension("gif");
            (tmp, target)
        };
        tmp.write_all(&bytes)?;
        drop(bytes);
        tmp.as_file().sync_all()?;
        Ok(Self {
            tmp,
            target,
            _dir: dir,
        })
    }

    pub(crate) fn publish(self) -> io::Result<PathBuf> {
        #[cfg(windows)]
        {
            let mut tmp = self.tmp;
            let name = self
                .target
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| {
                    io::Error::new(ErrorKind::InvalidInput, "invalid recording filename")
                })?;
            tmp.file.rename_in_parent(name, false)?;
            tmp.path.disable_cleanup(true);
        }
        #[cfg(not(windows))]
        self.tmp
            .persist_noclobber(&self.target)
            .map_err(|e| e.error)?;
        Ok(self.target)
    }
}

pub(super) fn safe_leaf(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link(&meta) || !meta.is_file() => Err(io::Error::new(
            ErrorKind::InvalidData,
            "unexpected artifact file type",
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Keep the checked Windows database name fixed for the lifetime of SQLite's connection.
#[derive(Debug)]
pub(super) struct IndexPin {
    #[cfg(windows)]
    file: File,
}

#[cfg(windows)]
impl IndexPin {
    /// A matching ID permits SQLite to perform crash recovery on a database we recognize.
    pub(super) fn needs_schema_check(&self, application: u32) -> io::Result<bool> {
        use std::io::Read as _;
        let length = self.file.metadata()?.len();
        if length == 0 {
            return Ok(false);
        }
        let mut header = [0; 72];
        if length < header.len() as u64 {
            return Ok(true);
        }
        (&self.file).read_exact(&mut header)?;
        Ok(&header[..16] != b"SQLite format 3\0" || header[68..72] != application.to_be_bytes())
    }
}

pub(super) fn pin_index_files(library: &HeldDir) -> io::Result<IndexPin> {
    let primary = library.path.join("index.sqlite3");
    #[cfg(windows)]
    let file = sqlite_leaf(&primary, true)?;
    #[cfg(not(windows))]
    sqlite_leaf(&primary)?;

    for name in [
        "index.sqlite3-journal",
        "index.sqlite3-wal",
        "index.sqlite3-shm",
    ] {
        let path = library.path.join(name);
        #[cfg(windows)]
        let checked = sqlite_leaf(&path, false).map(drop);
        #[cfg(not(windows))]
        let checked = sqlite_leaf(&path);
        match checked {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            other => other?,
        }
    }
    Ok(IndexPin {
        #[cfg(windows)]
        file,
    })
}

#[cfg(windows)]
fn sqlite_leaf(path: &Path, primary: bool) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    // OPEN_ALWAYS creates only an absent primary; it never truncates an existing file.
    // SQLite owns the sidecar lifecycle and may remove a journal as another opener checks.
    let file = OpenOptions::new()
        .read(true)
        .write(primary)
        .create(primary)
        .truncate(false)
        .custom_flags(0x0020_0000 | 0x0200_0000)
        .share_mode(if primary { 3 } else { 7 })
        .open(path)?;
    let meta = file.metadata()?;
    check_sqlite_leaf(
        &meta,
        navak_win::file_links::link_count(&file).map_err(io::Error::other)? as u64,
    )?;
    Ok(file)
}

#[cfg(unix)]
fn sqlite_leaf(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    // Merely opening and closing the inode could release POSIX byte-range locks
    // belonging to an existing SQLite connection in this process.
    match fs::symlink_metadata(path) {
        Ok(meta) => check_sqlite_leaf(&meta, meta.nlink()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn check_sqlite_leaf(meta: &Metadata, names: u64) -> io::Result<()> {
    if is_link(meta) || !meta.is_file() || names != 1 {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "artifact index files require one ordinary filename",
        ));
    }
    Ok(())
}

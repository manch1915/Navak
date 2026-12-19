//! Pin the original local spelling and all its ancestors before operating on search data.
use std::fs;
use std::io::{self, Read as _};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use navak_files::{HeldRoot, RelPath, Root};

pub(super) struct LocalRoot {
    path: PathBuf,
    held: HeldRoot,
}

fn io_error(error: navak_files::Error) -> io::Error {
    match error {
        navak_files::Error::NotFound => io::ErrorKind::NotFound.into(),
        navak_files::Error::Denied => io::ErrorKind::PermissionDenied.into(),
        navak_files::Error::Io { source, .. } => source,
        _ => io::Error::new(
            io::ErrorKind::InvalidData,
            "search data must be an ordinary local path",
        ),
    }
}

impl LocalRoot {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let held = Root::pin_local_dir(&path).map_err(io_error)?;
        Ok(Self { path, held })
    }

    /// Denying writes to the directory object also prevents converting the last,
    /// now-empty directory into a junction in place. Child files may still be
    /// created or unlinked. Windows write-through rename needs this guard released.
    pub(super) fn freeze(&self) -> io::Result<fs::File> {
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let dir = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(self.checked()?)?;
        let meta = dir.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.checked()?;
        Ok(dir)
    }

    /// Create a missing path component only under a pinned, verified local parent.
    pub(super) fn ensure(path: &Path) -> io::Result<Self> {
        let path = std::path::absolute(path)?;
        let mut parent = path.as_path();
        let mut missing = Vec::new();
        let mut pin = loop {
            match Self::open(parent) {
                Ok(pin) => break pin,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    missing.push(parent);
                    parent = parent.parent().ok_or(e)?;
                }
                Err(e) => return Err(e),
            }
        };
        for child in missing.into_iter().rev() {
            let frozen = pin.freeze()?;
            match fs::create_dir(child) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            let next = Self::open(child)?;
            drop(frozen);
            drop(pin);
            pin = next;
        }
        Ok(pin)
    }

    pub(super) fn checked(&self) -> io::Result<&Path> {
        self.held.check_unchanged().map_err(io_error)?;
        Ok(&self.path)
    }
}

/// The reading handle is the one whose type was checked. The parent handles stay
/// pinned through the final check. The byte limit is checked before allocation and
/// also applies when a writer extends the file after metadata was sampled.
pub(super) fn open_file(path: &Path) -> io::Result<Option<navak_files::PinnedLocalFile>> {
    let root = std::path::absolute(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let name = RelPath::parse(name).map_err(io_error)?;
    match Root::pin_local_file(&root, &name) {
        Ok(pin) => Ok(Some(pin)),
        Err(navak_files::Error::NotFound) => Ok(None),
        Err(e) => Err(io_error(e)),
    }
}

pub(super) fn read_handle(
    pin: &mut navak_files::PinnedLocalFile,
    limit: Option<usize>,
) -> io::Result<Vec<u8>> {
    pin.check_plain().map_err(io_error)?;
    let mut bytes = Vec::new();
    if let Some(limit) = limit {
        if pin.file().metadata()?.len() > limit as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        pin.file().take(limit as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(io::ErrorKind::InvalidData.into());
        }
    } else {
        pin.file().read_to_end(&mut bytes)?;
    }
    pin.check_plain().map_err(io_error)?;
    Ok(bytes)
}

pub(super) fn read_file(path: &Path, limit: Option<usize>) -> io::Result<Option<Vec<u8>>> {
    open_file(path)?
        .map(|mut pin| read_handle(&mut pin, limit))
        .transpose()
}

/// Failure to replace a journal must not allow a direct write through its leaf.
/// Open the reparse point itself and verify that exact handle before truncating.
pub(super) fn overwrite_plain(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    let parent = LocalRoot::open(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let _frozen = parent.freeze()?;
    let checked = parent
        .checked()?
        .join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(0x0020_0000)
        .open(checked)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & 0x400 != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.set_len(0)?;
    file.write_all(contents)?;
    file.sync_all()
}

pub(super) fn remove_reserved(path: &Path) -> io::Result<()> {
    let root = LocalRoot::open(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let _frozen = root.freeze()?;
    fs::remove_file(
        root.checked()?
            .join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?),
    )
}

pub(super) use navak_search::VERSION_FILE;

/// A pinned ordinary marker keeps the index directory nonempty throughout Tantivy
/// use. Initial creation is done under an exclusive directory-mutation guard.
pub(super) fn hold_index_marker(
    root: &LocalRoot,
) -> Result<navak_files::PinnedLocalFile, navak_search::SearchError> {
    use std::io::Write as _;
    let path = root.checked()?.join(VERSION_FILE);
    if let Some(file) = open_file(&path)? {
        return Ok(file);
    }
    let _frozen = root.freeze()?;
    if let Some(file) = open_file(&path)? {
        return Ok(file);
    }
    if fs::read_dir(root.checked()?)?.next().is_some() {
        return Err(navak_search::SearchError::Foreign);
    }
    let mut new = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    new.write_all(navak_search::version_marker().as_bytes())?;
    new.sync_all()?;
    let pin = open_file(&path)?.ok_or(io::Error::from(io::ErrorKind::NotFound))?;
    Ok(pin)
}

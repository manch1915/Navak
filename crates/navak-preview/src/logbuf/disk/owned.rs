//! The supervisor is Windows-only. Keep the complete local directory walk pinned and
//! compare the captured file ID *inside* the operation that will change its bytes.

#[cfg(windows)]
pub(super) mod platform {
    use super::super::receipt::{self, Receipt};
    use navak_files::{HeldRoot, RelPath, Root};
    use navak_win::{file_rename::file_identity, file_transaction};
    use std::fs;
    use std::io;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};

    pub(in super::super) struct OwnedFile {
        receipt: Receipt,
        catalog: HeldRoot,
        index_path: PathBuf,
        index_id: [u8; 24],
        parent: HeldRoot,
        pub(in super::super) directory_id: [u8; 24],
        _identity_handle: std::sync::Arc<fs::File>,
        path: PathBuf,
        id: [u8; 24],
    }

    // Keep the ordinary-name validation, then use the extended spelling for NTFS calls.
    // CreateFileTransactedW otherwise refuses a receipt path once it reaches MAX_PATH.
    pub(in super::super) fn disk_path(held: &HeldRoot) -> io::Result<PathBuf> {
        let plain = held.launch_path().map_err(io::Error::other)?;
        let mut full = std::ffi::OsString::from(r"\\?\");
        full.push(plain);
        Ok(PathBuf::from(full))
    }

    // While this directory is empty, denying writes to its directory object prevents
    // turning it into a junction in place. Its non-empty ancestors cannot be redirected.
    pub(in super::super) fn freeze(held: &HeldRoot) -> io::Result<fs::File> {
        let path = disk_path(held)?;
        let guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(0x0020_0000 | 0x0200_0000)
            .open(path)?;
        let m = guard.metadata()?;
        if !m.is_dir() || m.file_attributes() & 0x400 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(guard)
    }

    pub(super) fn directory(path: &Path) -> io::Result<HeldRoot> {
        match Root::pin_local_dir(path) {
            Ok(held) => return Ok(held),
            Err(navak_files::Error::NotFound) => {}
            Err(err) => return Err(io::Error::other(err)),
        }
        // Only create a missing component while its validated parent is held.
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(io::ErrorKind::InvalidInput)?;
        RelPath::root().join(name).map_err(io::Error::other)?;
        let parent = directory(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let _guard = freeze(&parent)?;
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
        Root::pin_local_dir(path).map_err(io::Error::other)
    }

    impl OwnedFile {
        pub(in super::super) fn new(
            path: &Path,
            generation: &mut crate::logbuf::DiskGeneration,
        ) -> io::Result<Self> {
            use std::path::{Component, Prefix};
            let path = std::path::absolute(path)?;
            let Some(Component::Prefix(prefix)) = path.components().next() else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            if !navak_win::file_links::is_local_ntfs(drive).map_err(io::Error::other)? {
                return Err(io::ErrorKind::Unsupported.into());
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or(io::ErrorKind::InvalidInput)?;
            RelPath::root().join(name).map_err(io::Error::other)?;
            let parent = directory(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
            let root = disk_path(&parent)?;
            let path = root.join(name);
            let frozen = freeze(&parent)?;
            let dir_id = file_identity(&frozen)?;
            let catalog = directory(&root.join(receipt::CATALOG))?;
            let catalog_path = disk_path(&catalog)?;
            let _catalog_guard = freeze(&catalog)?;
            let previous = generation.object.as_ref().map(|(_, id)| *id);
            let establish = |path: &Path| {
                file_transaction::Transaction::run(|tx| {
                    let index_path = receipt::name(&catalog_path, path)?;
                    let (mut index, expected) = match tx.file(&index_path, false) {
                        Ok(mut index) => {
                            let expected = match tx.file(path, false) {
                                Ok(mut data) => {
                                    let id = file_identity(&data)?;
                                    if previous.is_some_and(|previous| previous != id) {
                                        return Err(io::ErrorKind::InvalidData.into());
                                    }
                                    Receipt::verify(&mut index, dir_id, &mut data, path)?;
                                    Some(id)
                                }
                                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                                    // The owner moved the public copy. Only reuse authenticated
                                    // metadata; CREATE_NEW will never overwrite a returning file.
                                    let id = Receipt::identity(&mut index, dir_id, path)?;
                                    if previous.is_some_and(|previous| previous != id) {
                                        return Err(io::ErrorKind::InvalidData.into());
                                    }
                                    None
                                }
                                Err(e) => return Err(e),
                            };
                            (index, expected)
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {
                            if previous.is_some() {
                                return Err(io::ErrorKind::InvalidData.into());
                            }
                            (tx.file(&index_path, true)?, None)
                        }
                        Err(e) => return Err(e),
                    };
                    let (handle, id) = tx.generation(path, expected)?;
                    let receipt = Receipt::create(&mut index, dir_id, id, path)?;
                    Ok((handle, id, receipt, file_identity(&index)?))
                })
            };
            let (path, (handle, id, receipt, index_id)) = match establish(&path) {
                Ok(value) => (path, value),
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        || (previous.is_some() && e.kind() == io::ErrorKind::InvalidData) =>
                {
                    let alternate = path.with_added_extension("v2.log");
                    let value = establish(&alternate)?;
                    (alternate, value)
                }
                Err(e) => return Err(e),
            };
            let handle = std::sync::Arc::new(handle);
            generation.object = Some((handle.clone(), id));
            Ok(Self {
                index_path: receipt::name(&catalog_path, &path)?,
                catalog,
                parent,
                directory_id: dir_id,
                path,
                id,
                receipt,
                index_id,
                _identity_handle: handle,
            })
        }
        pub(in super::super) fn path(&self) -> &Path {
            &self.path
        }
        pub(in super::super) fn publish(
            &mut self,
            bytes: &super::super::WriteBatch,
            offset: Option<usize>,
        ) -> io::Result<()> {
            let _frozen = freeze(&self.parent)?;
            let _catalog_guard = freeze(&self.catalog)?;
            let revision = file_transaction::Transaction::run(|tx| {
                let mut index = tx.file(&self.index_path, false)?;
                let mut file = tx.file(&self.path, false)?;
                if file_identity(&file)? != self.id || file_identity(&index)? != self.index_id {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.receipt.publish(&mut index, &mut file, bytes, offset)
            })?;
            self.receipt.committed(revision);
            Ok(())
        }
    }
}

#[cfg(unix)]
mod platform {
    use rustix::fs::{Mode, OFlags, mkdirat, openat};
    use rustix::io::Errno;
    use std::collections::HashMap;
    use std::fs::{self, File};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path, PathBuf};
    use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
    use tempfile::NamedTempFile;

    // Unix has no durable NTFS receipt. Rotation can use a still-live handle to
    // a generation published by this process under the same directory and name.
    type UnixName = (u64, u64, std::ffi::OsString);
    static LIVE: LazyLock<Mutex<HashMap<UnixName, Weak<File>>>> = LazyLock::new(Mutex::default);

    pub(in super::super) struct OwnedFile {
        dir: File,
        path: PathBuf,
        file: Arc<File>,
        name: UnixName,
    }

    fn directory(path: &Path) -> io::Result<File> {
        if !path.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut dir = File::open("/")?;
        for component in path.components() {
            let name = match component {
                Component::RootDir => continue,
                Component::Normal(n) => n,
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            };
            let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
            let open = || openat(&dir, name, flags, Mode::empty());
            let next = match open() {
                Err(Errno::NOENT) => {
                    match mkdirat(&dir, name, Mode::RWXU) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                    open()?
                }
                result => result?,
            };
            dir = File::from(next);
        }
        Ok(dir)
    }

    impl OwnedFile {
        pub(in super::super) fn new(
            path: &Path,
            _: &mut crate::logbuf::DiskGeneration,
        ) -> io::Result<Self> {
            let dir = directory(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
            let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
            // Use the captured directory even if a spelling above it is subsequently replaced.
            let prefix = if cfg!(target_os = "linux") {
                "/proc/self/fd"
            } else {
                "/dev/fd"
            };
            let parent = PathBuf::from(prefix).join(dir.as_raw_fd().to_string());
            let path = parent.join(name);
            let meta = dir.metadata()?;
            let name = (meta.dev(), meta.ino(), name.to_owned());
            dir.lock()?;
            let temp = NamedTempFile::new_in(parent)?;
            let mut live = LIVE.lock().unwrap_or_else(PoisonError::into_inner);
            live.retain(|_, file| file.strong_count() > 0);
            let file = match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && meta.nlink() == 1 => {
                    let prior = live
                        .get(&name)
                        .and_then(Weak::upgrade)
                        .ok_or(io::ErrorKind::InvalidData)?;
                    let held = prior.metadata()?;
                    if (held.dev(), held.ino()) != (meta.dev(), meta.ino()) {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    temp.persist(&path)?
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => temp.persist_noclobber(&path)?,
                _ => return Err(io::ErrorKind::InvalidData.into()),
            };
            dir.unlock()?;
            let file = Arc::new(file);
            live.insert(name.clone(), Arc::downgrade(&file));
            Ok(Self {
                dir,
                path,
                file,
                name,
            })
        }

        pub(in super::super) fn publish(
            &mut self,
            bytes: &super::super::WriteBatch,
            _: Option<usize>,
        ) -> io::Result<()> {
            // Only write freshly created staging inodes: creation of a hard link during
            // publication cannot redirect an append into a second file name.
            let parent = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            let mut temp = NamedTempFile::new_in(parent)?;
            bytes.write_to(&mut temp)?;
            temp.as_file().sync_all()?;
            self.dir.lock()?;
            let result = (|| {
                let m = fs::symlink_metadata(&self.path)?;
                let owned = self.file.metadata()?;
                if !m.is_file()
                    || m.nlink() != 1
                    || m.dev() != owned.dev()
                    || m.ino() != owned.ino()
                {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.file = Arc::new(temp.persist(&self.path)?);
                LIVE.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(self.name.clone(), Arc::downgrade(&self.file));
                Ok(())
            })();
            self.dir.unlock()?;
            result
        }
    }
}
pub(super) use platform::OwnedFile;

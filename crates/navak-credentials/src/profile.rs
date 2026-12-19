//! Persistent profile identity, publication marker and cross-process serialization.
use crate::{Error, Result, directory};
use ring::rand::{SecureRandom as _, SystemRandom};
use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, FlockOperation, OFlags};
use rustix::io::Errno;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};

const GUARD: &str = "profile.guard";
const MAGIC: &[u8; 8] = b"SKPROF01";
const SIZE: usize = MAGIC.len() + 32 + 1;

pub(super) struct Profile {
    path: PathBuf,
    pub(super) dir: OwnedFd,
    guard: File,
    pub(super) id: [u8; 32],
}

fn same(a: &fs::Stat, b: &fs::Stat) -> bool {
    (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino)
}

fn validate_names(path: &Path, dir: &OwnedFd, held: &File, acquired: &File) -> Result<()> {
    let current = directory::existing_vault(path)?;
    if !same(
        &fs::fstat(dir).map_err(|_| Error::Unavailable)?,
        &fs::fstat(&current).map_err(|_| Error::Unavailable)?,
    ) {
        return Err(Error::Unavailable);
    }
    let named =
        fs::statat(dir, GUARD, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| Error::Unavailable)?;
    let held = fs::fstat(held).map_err(|_| Error::Unavailable)?;
    let acquired = fs::fstat(acquired).map_err(|_| Error::Unavailable)?;
    if !same(&named, &held)
        || !same(&held, &acquired)
        || held.st_nlink != 1
        || held.st_mode & 0o077 != 0
        || held.st_uid != rustix::process::geteuid().as_raw()
    {
        return Err(Error::Unavailable);
    }
    Ok(())
}

fn tag(file: &File) -> Result<([u8; 32], bool)> {
    if file.metadata().map_err(|_| Error::Unavailable)?.len() != SIZE as u64 {
        return Err(Error::Damaged);
    }
    let mut raw = [0; SIZE];
    file.read_exact_at(&mut raw, 0)
        .map_err(|_| Error::Damaged)?;
    if !raw.starts_with(MAGIC) || raw[SIZE - 1] > 1 {
        return Err(Error::Damaged);
    }
    Ok((
        raw[MAGIC.len()..SIZE - 1]
            .try_into()
            .map_err(|_| Error::Damaged)?,
        raw[SIZE - 1] == 1,
    ))
}

impl Profile {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let dir = directory::vault(path)?;
        let guard = match directory::open_private(&dir, GUARD, OFlags::RDWR)? {
            Some(file) => file,
            None => match fs::statat(&dir, crate::vault::FILE, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(_) => {
                    directory::open_private(&dir, GUARD, OFlags::RDWR)?.ok_or(Error::Damaged)?
                }
                Err(Errno::NOENT) => {
                    directory::open_private(&dir, GUARD, OFlags::RDWR | OFlags::CREATE)?
                        .ok_or(Error::Unavailable)?
                }
                Err(_) => return Err(Error::Unavailable),
            },
        };
        validate_names(path, &dir, &guard, &guard)?;
        let initializing = guard.metadata().map_err(|_| Error::Unavailable)?.len() != SIZE as u64;
        if initializing {
            fs::flock(&guard, FlockOperation::LockExclusive).map_err(|_| Error::Unavailable)?;
            validate_names(path, &dir, &guard, &guard)?;
        }
        if initializing && guard.metadata().map_err(|_| Error::Unavailable)?.len() == 0 {
            match fs::statat(&dir, crate::vault::FILE, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => {}
                Ok(_) => return Err(Error::Damaged),
                Err(_) => return Err(Error::Unavailable),
            }
            let mut raw = [0; SIZE];
            raw[..MAGIC.len()].copy_from_slice(MAGIC);
            SystemRandom::new()
                .fill(&mut raw[MAGIC.len()..SIZE - 1])
                .map_err(|_| Error::Unavailable)?;
            guard
                .write_all_at(&raw, 0)
                .and_then(|()| guard.sync_all())
                .map_err(|_| Error::Unavailable)?;
            fs::fsync(&dir).map_err(|_| Error::Unavailable)?;
        }
        let (id, _) = tag(&guard)?;
        let profile = Self {
            path: path.into(),
            dir,
            guard,
            id,
        };
        profile.validate(&profile.guard)?;
        if initializing {
            fs::flock(&profile.guard, FlockOperation::Unlock).map_err(|_| Error::Unavailable)?;
        }
        Ok(profile)
    }

    pub(super) fn validate(&self, lock: &File) -> Result<()> {
        validate_names(&self.path, &self.dir, &self.guard, lock)?;
        if tag(lock)?.0 != self.id {
            return Err(Error::Damaged);
        }
        Ok(())
    }

    pub(super) fn namespace(&self) -> Result<String> {
        self.validate(&self.guard)?;
        Ok(self.id.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    pub(super) fn lock(&self) -> Result<(File, bool)> {
        self.acquire(FlockOperation::LockExclusive)
    }

    pub(super) fn desktop_operation<T>(&self, work: impl FnOnce(&str) -> Result<T>) -> Result<T> {
        // A dialog belonging to a different owner operation must never stall a
        // background read of the masking set. The caller can retry a busy profile.
        let (guard, _) = self.acquire(FlockOperation::NonBlockingLockExclusive)?;
        let result = work(&self.namespace()?);
        self.validate(&guard)?;
        result
    }

    fn acquire(&self, operation: FlockOperation) -> Result<(File, bool)> {
        let file =
            directory::open_private(&self.dir, GUARD, OFlags::RDWR)?.ok_or(Error::Unavailable)?;
        self.validate(&file)?;
        fs::flock(&file, operation).map_err(|e| {
            if e == Errno::AGAIN {
                Error::Busy
            } else {
                Error::Unavailable
            }
        })?;
        self.validate(&file)?;
        let (id, published) = tag(&file)?;
        if id != self.id {
            return Err(Error::Damaged);
        }
        Ok((file, published))
    }

    pub(super) fn mark(&self, file: &File) -> Result<()> {
        self.validate(file)?;
        file.write_all_at(&[1], (SIZE - 1) as u64)
            .and_then(|()| file.sync_all())
            .map_err(|_| Error::Unavailable)?;
        fs::fsync(&self.dir).map_err(|_| Error::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cooperating_desktop_mutations_and_mask_reads_share_one_profile_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let directory = tmp.path().join("shared");
        let first = Profile::open(&directory).unwrap();
        let second = Profile::open(&directory).unwrap();
        first
            .desktop_operation(|_| {
                assert!(matches!(
                    second.desktop_operation(|_| Ok(())),
                    Err(Error::Busy)
                ));
                Ok(())
            })
            .unwrap();
        assert!(second.desktop_operation(|_| Ok(())).is_ok());
    }
    #[test]
    fn the_keyring_namespace_follows_the_physical_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("old");
        let handle = Profile::open(&dir).unwrap();
        let id = handle.namespace().unwrap();
        let renamed = tmp.path().join("renamed");
        std::fs::rename(&dir, &renamed).unwrap();
        assert!(handle.namespace().is_err());
        assert_eq!(Profile::open(&renamed).unwrap().namespace().unwrap(), id);
        assert_ne!(Profile::open(&dir).unwrap().namespace().unwrap(), id);
    }
}

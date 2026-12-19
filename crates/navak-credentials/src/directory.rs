//! Private files are accessed relative to pinned, non-symlink directories.
use crate::{Error, Result};
use rustix::fd::OwnedFd;
use rustix::fs::{self, FileType, Mode, OFlags};
use rustix::io::Errno;
use std::fs::File;
use std::path::{Component, Path};

const DIR: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const PRIVATE: Mode = Mode::RUSR.union(Mode::WUSR);

fn directory(path: &Path, create: bool) -> Result<OwnedFd> {
    let uid = rustix::process::geteuid().as_raw();
    let mut components = path.components().peekable();
    if components.next() != Some(Component::RootDir) || components.peek().is_none() {
        return Err(Error::Invalid);
    }
    let mut fd =
        fs::open("/", OFlags::PATH | DIR, Mode::empty()).map_err(|_| Error::Unavailable)?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(Error::Invalid);
        };
        let last = components.peek().is_none();
        let flags = if last && create {
            OFlags::RDONLY | DIR
        } else {
            OFlags::PATH | DIR
        };
        fd = match fs::openat(&fd, name, flags, Mode::empty()) {
            Ok(next) => next,
            Err(Errno::NOENT) if create => {
                match fs::mkdirat(&fd, name, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(_) => return Err(Error::Unavailable),
                }
                fs::openat(&fd, name, flags, Mode::empty()).map_err(|_| Error::Unavailable)?
            }
            Err(_) => return Err(Error::Unavailable),
        };
        let s = fs::fstat(&fd).map_err(|_| Error::Unavailable)?;
        let owner = s.st_uid == uid || s.st_uid == 0;
        let sticky_root = s.st_uid == 0 && s.st_mode & 0o1000 != 0;
        if !owner || (s.st_mode & 0o022 != 0 && !sticky_root) {
            return Err(Error::Unavailable);
        }
        if last && create && (s.st_uid != uid || s.st_mode & 0o077 != 0) {
            return Err(Error::Unavailable);
        }
    }
    Ok(fd)
}

pub(super) fn vault(path: &Path) -> Result<OwnedFd> {
    directory(path, true)
}

pub(super) fn existing_vault(path: &Path) -> Result<OwnedFd> {
    let fd = directory(path, false)?;
    let stat = fs::fstat(&fd).map_err(|_| Error::Unavailable)?;
    if stat.st_uid != rustix::process::geteuid().as_raw() || stat.st_mode & 0o077 != 0 {
        return Err(Error::Unavailable);
    }
    Ok(fd)
}

fn regular(fd: &OwnedFd, root_ok: bool) -> Result<()> {
    let s = fs::fstat(fd).map_err(|_| Error::Unavailable)?;
    let owner = s.st_uid == rustix::process::geteuid().as_raw() || (root_ok && s.st_uid == 0);
    if !owner
        || FileType::from_raw_mode(s.st_mode) != FileType::RegularFile
        || s.st_mode & 0o077 != 0
        || s.st_nlink != 1
    {
        return Err(Error::Unavailable);
    }
    Ok(())
}

pub(super) fn systemd_key(path: &Path) -> Result<File> {
    let dir = directory(path, false)?;
    let fd = fs::openat(
        &dir,
        "navak-vault-key",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .map_err(|_| Error::Unavailable)?;
    regular(&fd, true)?;
    Ok(fd.into())
}

pub(super) fn open_private(dir: &OwnedFd, name: &str, flags: OFlags) -> Result<Option<File>> {
    let fd = match fs::openat(
        dir,
        name,
        flags | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        PRIVATE,
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(_) => return Err(Error::Unavailable),
    };
    regular(&fd, false)?;
    Ok(Some(fd.into()))
}

//! Pin the data directory and the address separately. Lock files stay in place so
//! a new process always locks the same inode, including after a crash.

use super::Error;
use navak_core::paths::Paths;
use rustix::fd::OwnedFd;
use rustix::fs::{self, AtFlags, FileType, FlockOperation, Mode, OFlags};
use rustix::io::Errno;
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd as _;
use std::os::unix::net::{SocketAddr, UnixListener as StdListener};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::path::{Component, Path};
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}
#[cfg(target_os = "linux")]
const DIR_ACCESS: OFlags = OFlags::PATH;
#[cfg(target_os = "macos")]
const DIR_ACCESS: OFlags = OFlags::RDONLY;
const DIRECTORY: OFlags = DIR_ACCESS
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW);

enum Missing {
    Create,
    Refuse,
}

#[derive(Clone, Copy)]
enum DirectoryKind {
    Data,
    Runtime,
}

fn directory(path: &Path, uid: u32, kind: DirectoryKind, missing: Missing) -> io::Result<OwnedFd> {
    if !path.is_absolute() {
        return Err(invalid("engine directories must be absolute"));
    }
    let mut fd = fs::open("/", DIRECTORY, Mode::empty())?;
    let mut components = path.components().peekable();
    if components.next() != Some(Component::RootDir) || components.peek().is_none() {
        return Err(invalid("invalid engine directory"));
    }
    while let Some(part) = components.next() {
        let Component::Normal(name) = part else {
            return Err(invalid("invalid engine directory component"));
        };
        fd = match fs::openat(&fd, name, DIRECTORY, Mode::empty()) {
            Ok(dir) => dir,
            Err(Errno::NOENT) if matches!(missing, Missing::Create) => {
                match fs::mkdirat(&fd, name, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                fs::openat(&fd, name, DIRECTORY, Mode::empty())?
            }
            Err(e) => return Err(e.into()),
        };
        let info = fs::fstat(&fd)?;
        let mode = info.st_mode;
        if components.peek().is_none() {
            if info.st_uid != uid {
                return Err(invalid("engine directory must be owned by this user"));
            }
            match kind {
                // The data lock can already exist in a read-only private directory.
                // openat/flock check access to the actual file.
                DirectoryKind::Data if mode & 0o077 != 0 || mode & 0o100 == 0 => {
                    return Err(invalid(
                        "engine data directory must be private and searchable",
                    ));
                }
                DirectoryKind::Runtime if mode & 0o777 != 0o700 => {
                    return Err(invalid("engine runtime directory must have mode 0700"));
                }
                _ => {}
            }
        } else if (info.st_uid != uid && info.st_uid != 0)
            || (mode & 0o022 != 0 && !(info.st_uid == 0 && mode & 0o1000 != 0))
        {
            return Err(invalid("engine directory has an untrusted ancestor"));
        }
    }
    Ok(fd)
}

fn lock(dir: &OwnedFd, name: &str, uid: u32) -> Result<OwnedFd, Error> {
    let fd = fs::openat(
        dir,
        name,
        OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(io::Error::from)?;
    let info = fs::fstat(&fd).map_err(io::Error::from)?;
    if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile
        || info.st_uid != uid
        || info.st_nlink != 1
        || info.st_mode & 0o777 != 0o600
    {
        return Err(invalid("invalid engine lock file").into());
    }
    match fs::flock(&fd, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(fd),
        Err(Errno::WOULDBLOCK) => Err(Error::AlreadyRunning),
        Err(e) => Err(io::Error::from(e).into()),
    }
}

struct SocketPath {
    dir: OwnedFd,
    #[cfg(target_os = "linux")]
    node: OwnedFd,
    #[cfg(target_os = "macos")]
    node: fs::Stat,
    uid: u32,
}
const SOCKET: &str = "engine.sock";

fn same_node(a: &fs::Stat, b: &fs::Stat) -> bool {
    (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino)
}

fn public_directory(
    path: &Path,
    pinned: &OwnedFd,
    uid: u32,
    kind: DirectoryKind,
) -> io::Result<OwnedFd> {
    let public = directory(path, uid, kind, Missing::Refuse)?;
    if !same_node(&fs::fstat(&public)?, &fs::fstat(pinned)?) {
        return Err(invalid("engine directory changed during startup"));
    }
    Ok(public)
}

// Linux has no bindat/connectat for filesystem Unix sockets. procfs exposes the
// pinned directory even when its old name is moved while the service starts.
#[cfg(target_os = "linux")]
fn socket_address(dir: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(SOCKET)
}

impl SocketPath {
    fn matches(&self, dir: &OwnedFd) -> io::Result<bool> {
        let named = fs::statat(dir, SOCKET, AtFlags::SYMLINK_NOFOLLOW)?;
        #[cfg(target_os = "linux")]
        let expected = &fs::fstat(&self.node)?;
        #[cfg(target_os = "macos")]
        let expected = &self.node;
        Ok(same_node(&named, expected)
            && named.st_uid == self.uid
            && FileType::from_raw_mode(named.st_mode) == FileType::Socket)
    }
}

impl Drop for SocketPath {
    fn drop(&mut self) {
        if self.matches(&self.dir).unwrap_or(false) {
            let _ = fs::unlinkat(&self.dir, SOCKET, AtFlags::empty());
        }
    }
}

pub(super) struct Endpoint {
    pub(super) listener: UnixListener,
    // Release the name before either lock.
    _socket: SocketPath,
    _address_lock: OwnedFd,
    _data_lock: OwnedFd,
}
impl Endpoint {
    pub(super) async fn bind(paths: &Paths, uid: u32) -> Result<Self, Error> {
        // The advertised address must also fit sockaddr_un when used by a client.
        SocketAddr::from_pathname(navak_ipc::unix_socket_path(paths))?;
        let data = directory(paths.data_dir(), uid, DirectoryKind::Data, Missing::Create)?;
        let data_lock = lock(&data, "engine.lock", uid)?;
        let runtime = paths.runtime_dir();
        let dir = directory(&runtime, uid, DirectoryKind::Runtime, Missing::Create)?;
        let address_lock = lock(&dir, "endpoint.lock", uid)?;
        let (socket, socket_path) = bind_socket(&runtime, dir, uid).await?;
        public_directory(paths.data_dir(), &data, uid, DirectoryKind::Data)?;
        Ok(Self {
            listener: UnixListener::from_std(socket)?,
            _socket: socket_path,
            _address_lock: address_lock,
            _data_lock: data_lock,
        })
    }
}

async fn bind_socket(
    runtime: &Path,
    dir: OwnedFd,
    uid: u32,
) -> Result<(StdListener, SocketPath), Error> {
    #[cfg(target_os = "linux")]
    let address = socket_address(&dir);
    #[cfg(target_os = "macos")]
    let address = {
        public_directory(runtime, &dir, uid, DirectoryKind::Runtime)?;
        runtime.join(SOCKET)
    };
    match fs::statat(&dir, SOCKET, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(info) => {
            if info.st_uid != uid
                || FileType::from_raw_mode(info.st_mode) != FileType::Socket
                || info.st_mode & 0o777 != 0o600
            {
                return Err(invalid("unexpected object at the engine socket path").into());
            }
            // A foreign listener might use this reserved address without our locks.
            require_stale(
                tokio::time::timeout(Duration::from_millis(300), UnixStream::connect(&address))
                    .await,
            )?;
            public_directory(runtime, &dir, uid, DirectoryKind::Runtime)?;
            let current =
                fs::statat(&dir, SOCKET, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)?;
            if !same_node(&info, &current) {
                return Err(invalid("engine socket changed").into());
            }
            fs::unlinkat(&dir, SOCKET, AtFlags::empty()).map_err(io::Error::from)?;
        }
        Err(Errno::NOENT) => {}
        Err(e) => return Err(io::Error::from(e).into()),
    }
    // This dedicated current-thread process has not spawned any workers yet. Linux
    // applies the umask at bind, so the socket is private from its first instant.
    let saved = rustix::process::umask(Mode::from_raw_mode(0o177));
    let socket = StdListener::bind(&address);
    rustix::process::umask(saved);
    let socket = socket?;
    #[cfg(target_os = "linux")]
    let node = fs::openat(
        &dir,
        SOCKET,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(io::Error::from)?;
    #[cfg(target_os = "macos")]
    let node = fs::statat(&dir, SOCKET, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)?;
    #[cfg(target_os = "macos")]
    let info = &node;
    #[cfg(target_os = "linux")]
    let info = fs::fstat(&node).map_err(io::Error::from)?;
    if FileType::from_raw_mode(info.st_mode) != FileType::Socket
        || info.st_uid != uid
        || info.st_mode & 0o777 != 0o600
    {
        return Err(invalid("invalid bound engine socket").into());
    }
    let socket_path = SocketPath { dir, node, uid };
    socket.set_nonblocking(true)?;
    let public = public_directory(runtime, &socket_path.dir, uid, DirectoryKind::Runtime)?;
    if !socket_path.matches(&public)? {
        return Err(invalid("engine socket changed during startup").into());
    }
    Ok((socket, socket_path))
}

fn require_stale(
    outcome: Result<io::Result<UnixStream>, tokio::time::error::Elapsed>,
) -> Result<(), Error> {
    match outcome {
        Ok(Ok(_)) => Err(Error::AlreadyRunning),
        Ok(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused => Ok(()),
        Ok(Err(e)) => Err(e.into()),
        Err(e) => Err(io::Error::new(io::ErrorKind::TimedOut, e).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn relocating_the_runtime_during_startup_leaves_neither_directory_with_a_socket() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let runtime = root.join("run");
        let previous = root.join("previous");
        let uid = rustix::process::geteuid().as_raw();
        let pinned = directory(&runtime, uid, DirectoryKind::Runtime, Missing::Create).unwrap();
        std::fs::rename(&runtime, &previous).unwrap();
        // Verification of a missing public address must not recreate it.
        assert_eq!(
            public_directory(&runtime, &pinned, uid, DirectoryKind::Runtime)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert!(!runtime.exists());
        let _replacement =
            directory(&runtime, uid, DirectoryKind::Runtime, Missing::Create).unwrap();
        let sentinel = runtime.join("ordinary-file");
        std::fs::write(&sentinel, b"retained").unwrap();

        assert!(matches!(
            bind_socket(&runtime, pinned, uid).await,
            Err(Error::Io(_))
        ));
        assert_eq!(std::fs::read(sentinel).unwrap(), b"retained");
        assert!(!previous.join(SOCKET).exists());
        assert!(!runtime.join(SOCKET).exists());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn darwin_binds_the_longest_socket_path_and_rejects_one_extra_byte() {
        let temp = tempfile::tempdir_in("/private/tmp").unwrap();
        let uid = rustix::process::geteuid().as_raw();
        let path = navak_ipc::unix_socket_path(&Paths::under(temp.path()));
        let padding = 103 - path.as_os_str().len() - 1;
        for (extra, fits) in [(0, true), (1, false)] {
            let paths = Paths::under(&temp.path().join("x".repeat(padding + extra)));
            let path = navak_ipc::unix_socket_path(&paths);
            let endpoint = Endpoint::bind(&paths, uid).await;
            if fits {
                let endpoint = endpoint.unwrap();
                let client = UnixStream::connect(&path).await.unwrap();
                assert_eq!(client.peer_cred().unwrap().uid(), uid);
                drop(endpoint);
                assert!(!path.exists());
            } else {
                assert!(matches!(endpoint, Err(Error::Io(_))));
                assert!(!paths.data_dir().exists());
            }
        }
    }

    #[tokio::test]
    async fn only_a_live_probe_is_a_duplicate_and_only_a_refusal_is_stale() {
        let (peer, _other) = UnixStream::pair().unwrap();
        assert!(matches!(
            require_stale(Ok(Ok(peer))),
            Err(Error::AlreadyRunning)
        ));
        assert!(require_stale(Ok(Err(io::ErrorKind::ConnectionRefused.into()))).is_ok());
        for kind in [
            io::ErrorKind::NotFound,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::InvalidInput,
        ] {
            assert!(
                matches!(require_stale(Ok(Err(kind.into()))), Err(Error::Io(e)) if e.kind() == kind)
            );
        }
        let waited = tokio::time::timeout(Duration::ZERO, std::future::pending()).await;
        assert!(
            matches!(require_stale(waited), Err(Error::Io(e)) if e.kind() == io::ErrorKind::TimedOut)
        );
    }
}

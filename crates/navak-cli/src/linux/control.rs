//! Explicit start and stop for the installed Linux engine. The diagnostics socket stays read-only.
use std::fs;
use std::io::{Error as IoError, ErrorKind};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use navak_core::paths::Paths;
use navak_ipc::{Call, EngineStatus, FrameError, unix_socket_path};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fd::OwnedFd;
use rustix::fs::{
    CWD, FileType, Mode, OFlags, ResolveFlags, Stat, fstat, major, minor, open, openat2,
};
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal, geteuid, pidfd_open, pidfd_send_signal};
use tokio::time::{Instant, sleep, timeout};

use super::{TIMEOUT, connect, request};

const START_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_TIMEOUT: Duration = Duration::from_secs(45);

struct Instance {
    pid: Pid,
    handle: OwnedFd,
}

// The runtime address and the data directory can be configured independently.
// Only accept the kernel's write lock on the selected data inode, even when two
// profiles run the same installed executable.
fn owns_data_lock(pid: Pid, data: &Path) -> Result<bool> {
    let locked = openat2(
        CWD,
        data.join("engine.lock"),
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?;
    let st = fstat(&locked)?;
    let key = format!(
        "{:02x}:{:02x}:{}",
        major(st.st_dev),
        minor(st.st_dev),
        st.st_ino
    );
    let owner = pid.to_string();
    let proc = Path::new("/proc").join(&owner);
    for entry in fs::read_dir(proc.join("fd"))? {
        let entry = entry?;
        let meta = match fs::metadata(entry.path()) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if (meta.dev(), meta.ino()) != (st.st_dev, st.st_ino) {
            continue;
        }
        let info = fs::read_to_string(proc.join("fdinfo").join(entry.file_name()))?;
        if info
            .lines()
            .filter_map(|s| s.strip_prefix("lock:"))
            .any(|s| {
                s.split_ascii_whitespace()
                    .skip(1)
                    .eq(["FLOCK", "ADVISORY", "WRITE", &owner, &key, "0", "EOF"])
            })
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn instance(paths: &Paths, image: &Path) -> Result<Option<Instance>> {
    let socket = match openat2(
        CWD,
        unix_socket_path(paths),
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    ) {
        Ok(node) => node,
        Err(Errno::NOENT) => return Ok(None),
        Err(e) => return Err(e).context("pinning the profile's Unix socket"),
    };
    let node = fstat(&socket)?;
    if node.st_nlink == 0 {
        return Ok(None);
    }
    ensure!(
        FileType::from_raw_mode(node.st_mode) == FileType::Socket
            && node.st_uid == geteuid().as_raw()
            && node.st_mode & 0o077 == 0
            && node.st_nlink == 1,
        "invalid private engine socket"
    );
    let program = open(image, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())
        .with_context(|| format!("checking {}", image.display()))?;
    let installed = fstat(&program)?;
    // A racing stop can close an accepted connection before its final status reply.
    // Retry only on this socket inode. A replacement engine at the public pathname
    // must not receive a signal intended for its predecessor.
    let address = std::path::PathBuf::from(format!("/proc/self/fd/{}", socket.as_raw_fd()));
    timeout(TIMEOUT, async {
        loop {
            match verified_peer(paths, &installed, &address).await {
                Err(_) if fstat(&socket)?.st_nlink == 0 => return Ok(None),
                Err(e) if disconnected(&e) => sleep(Duration::from_millis(25)).await,
                result => return result,
            }
        }
    })
    .await
    .context("engine identity check timed out")?
}

fn disconnected(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let io = match cause.downcast_ref::<FrameError>() {
            Some(FrameError::Io(io)) => Some(io),
            _ => cause.downcast_ref::<IoError>(),
        };
        io.is_some_and(|e| {
            matches!(
                e.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::NotFound
            )
        }) || cause.downcast_ref::<Errno>() == Some(&Errno::SRCH)
    })
}

async fn verified_peer(
    paths: &Paths,
    installed: &Stat,
    address: &Path,
) -> Result<Option<Instance>> {
    let Some((mut stream, welcome)) = connect(address, geteuid().as_raw()).await? else {
        return Ok(None);
    };
    let pid = Pid::from_raw(i32::try_from(welcome.pid)?).context("invalid engine PID")?;
    let handle = pidfd_open(pid, PidfdFlags::empty()).context("pinning the engine process")?;
    let running = fs::metadata(format!("/proc/{}/exe", welcome.pid))?;
    ensure!(
        (running.dev(), running.ino()) == (installed.st_dev, installed.st_ino),
        "the socket peer is not the installed Navak engine"
    );
    ensure!(
        owns_data_lock(pid, paths.data_dir())?,
        "the engine does not own this data directory"
    );
    // Confirm the same connection still answers after the process handle and
    // profile have been checked. A subsequent PID reuse cannot retarget the handle.
    let status: EngineStatus = request(&mut stream, 2, Call::EngineStatus).await?;
    ensure!(
        status.pid == welcome.pid,
        "engine status does not match the socket peer PID"
    );
    Ok(Some(Instance { pid, handle }))
}

pub(super) async fn start(paths: &Paths, foreground: bool) -> Result<ExitCode> {
    let image = std::env::current_exe()?.with_file_name("navak-engine");
    if let Some(running) = instance(paths, &image).await? {
        println!("the Navak engine is already running (pid {})", running.pid);
        return Ok(ExitCode::SUCCESS);
    }
    let mut command = navak_win::spawn::command(&image);
    if foreground {
        return Err(command.arg("--foreground").exec())
            .with_context(|| format!("starting {}", image.display()));
    }
    let mut child = command
        .arg("--detached")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {}", image.display()))?;
    let pid = match wait_started(paths, &image, &mut child).await {
        Ok(pid) => pid,
        Err(error) => {
            cancel_start(&mut child)
                .with_context(|| format!("rolling back failed start: {error:#}"))?;
            return Err(error);
        }
    };
    println!("Navak engine started (pid {pid})");
    Ok(ExitCode::SUCCESS)
}

async fn wait_started(paths: &Paths, image: &Path, child: &mut Child) -> Result<Pid> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Some(running) = instance(paths, image).await? {
            return Ok(running.pid);
        }
        if let Some(status) = child.try_wait()? {
            // Another start may already own the locks while its socket is coming up.
            ensure!(
                status.code() == Some(3),
                "the engine exited during startup: {status}"
            );
        }
        if Instant::now() >= deadline {
            bail!("the engine did not become ready within {START_TIMEOUT:?}");
        }
        sleep(Duration::from_millis(100)).await;
    }
}

fn cancel_start(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    let stopped = match pidfd_open(Pid::from_child(child), PidfdFlags::empty()) {
        Ok(handle) => {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            terminate(&handle).is_ok()
        }
        Err(_) => false,
    };
    // Forced cleanup is limited to the direct child of this failed startup.
    if !stopped && child.try_wait()?.is_none() {
        child.kill()?;
    }
    child.wait()?;
    Ok(())
}

pub(super) async fn stop(paths: &Paths) -> Result<ExitCode> {
    let image = std::env::current_exe()?.with_file_name("navak-engine");
    let Some(running) = instance(paths, &image).await? else {
        println!("the Navak engine is not running");
        return Ok(ExitCode::SUCCESS);
    };
    terminate(&running.handle)?;
    println!("Navak engine stopped (pid {})", running.pid);
    Ok(ExitCode::SUCCESS)
}

fn terminate(handle: &OwnedFd) -> Result<()> {
    match pidfd_send_signal(handle, Signal::TERM) {
        Ok(()) | Err(Errno::SRCH) => {}
        Err(e) => return Err(e).context("requesting engine shutdown"),
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    let mut fds = [PollFd::new(handle, PollFlags::IN)];
    loop {
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .try_into()?;
        match poll(&mut fds, Some(&remaining)) {
            Err(Errno::INTR) => {}
            Err(error) => return Err(error).context("waiting for engine exit"),
            Ok(0) => bail!("the engine did not stop within {STOP_TIMEOUT:?}"),
            Ok(_) => {
                ensure!(
                    fds[0].revents().intersects(PollFlags::IN | PollFlags::HUP),
                    "unexpected process handle state"
                );
                return Ok(());
            }
        }
    }
}

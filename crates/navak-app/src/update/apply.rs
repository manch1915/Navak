//! Handing a verified package to Velopack's `Update.exe`.
//!
//! The window opens the package in the updates folder without sharing it for writing
//! or deletion, hashes it through that handle and checks the size and SHA-256 the signed
//! manifest gave. Only then it writes the marker ([`super::after`]) and starts
//! `Update.exe apply --waitPid <window> --package <the same path>`; the handle stays open
//! until the window exits, so nobody can replace the file between the check and the
//! moment the window leaves. `Update.exe` waits for that exit, runs the installer hooks
//! (the old engine saves and exits), swaps `current\` and starts the new window.
//!
//! What it cannot cover: the instant between the window's exit and `Update.exe` opening
//! the file (`docs/DEBT.md`).

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use super::{Failure, PreparedUpdate, Version};
use crate::install_layout::Layout;

/// Name of `Update.exe`'s log in the updates folder.
pub const LOG_NAME: &str = "update-apply.log";

/// How long the window watches a started `Update.exe` for an early failure (bad
/// arguments, a broken updater) before it leaves.
pub const EARLY_EXIT_WATCH: Duration = Duration::from_millis(1500);

/// Windows' `FILE_SHARE_READ`: others may read the file, not write, rename or delete it.
const SHARE_READ_ONLY: u32 = 0x0000_0001;

/// What `Update.exe` gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyJob {
    /// The verified package.
    pub prepared: PreparedUpdate,
    /// The installed copy.
    pub layout: Layout,
    /// The updates folder the package must be in.
    pub updates_dir: PathBuf,
    /// The running version.
    pub from: Version,
    /// The window's process id: `Update.exe` waits for it to exit.
    pub pid: u32,
    /// Arguments for the window `Update.exe` starts afterwards.
    pub restart_args: Vec<String>,
}

/// `Update.exe` runs; keep this until the window exits.
#[derive(Debug)]
pub struct Launched {
    /// The package, open without write or delete sharing.
    _package: File,
    /// `Update.exe`'s log.
    pub log: PathBuf,
}

/// `Update.exe`'s arguments: apply `package` once `pid` exited, no dialogs, log to `log`,
/// start the window again with `restart_args`.
pub fn updater_args(
    package: &Path,
    pid: u32,
    log: &Path,
    restart_args: &[String],
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "apply".into(),
        "--silent".into(),
        "--waitPid".into(),
        pid.to_string().into(),
        "--package".into(),
        package.as_os_str().to_owned(),
        "--log".into(),
        log.as_os_str().to_owned(),
    ];
    if !restart_args.is_empty() {
        args.push("--".into());
        args.extend(restart_args.iter().map(OsString::from));
    }
    args
}

/// Opens the package of `prepared` for the hand-over: a plain file directly in
/// `updates_dir`, of the signed size and SHA-256, held without write or delete sharing.
///
/// # Errors
/// [`Failure::Damaged`] when it is anything else (a link, moved, changed, cut short);
/// [`Failure::Disk`] when the folder cannot be read.
pub fn open_verified(prepared: &PreparedUpdate, updates_dir: &Path) -> Result<File, Failure> {
    let in_folder = prepared
        .path
        .parent()
        .zip(prepared.path.file_name())
        .is_some_and(|(parent, _)| same_dir(parent, updates_dir));
    if !in_folder {
        return Err(Failure::Damaged);
    }
    match std::fs::symlink_metadata(&prepared.path) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => return Err(Failure::Damaged),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Failure::Damaged);
        }
        Err(_) => return Err(Failure::Disk),
    }
    let file = open_shared_for_reading(&prepared.path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Failure::Damaged
        } else {
            Failure::Disk
        }
    })?;
    let len = file.metadata().map_err(|_| Failure::Disk)?.len();
    if len != prepared.size {
        return Err(Failure::Damaged);
    }
    let actual = navak_update::sha256_of(&file).map_err(|_| Failure::Disk)?;
    if actual != prepared.sha256 {
        tracing::warn!("the update package changed after it was verified");
        return Err(Failure::Damaged);
    }
    Ok(file)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(windows)]
fn open_shared_for_reading(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_ONLY)
        .open(path)
}

#[cfg(not(windows))]
fn open_shared_for_reading(path: &Path) -> std::io::Result<File> {
    let _ = SHARE_READ_ONLY;
    File::open(path)
}

/// Checks the package, writes the marker and starts `Update.exe`; on success the window
/// should exit at once. Blocking: run it off the interface thread.
///
/// # Errors
/// Why nothing was started (or `Update.exe` failed right away). The marker is removed
/// again, and the running version stays as it is.
pub fn launch(job: &ApplyJob) -> Result<Launched, Failure> {
    let package = open_verified(&job.prepared, &job.updates_dir)?;
    super::after::write_marker(&job.updates_dir, &job.from, &job.prepared.version)
        .map_err(|_| Failure::Disk)?;
    start_updater(
        &job.layout,
        &job.prepared.path,
        package,
        &job.updates_dir,
        job.pid,
        &job.restart_args,
    )
    .inspect_err(|_| super::after::clear_marker(&job.updates_dir))
}

/// Going back to an older full package Velopack keeps in `<root>\packages\`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackJob {
    /// The installed copy.
    pub layout: Layout,
    /// The older package ([`super::after::find_rollback`]).
    pub package: PathBuf,
    /// The updates folder, for the log.
    pub updates_dir: PathBuf,
    /// The window's process id.
    pub pid: u32,
}

/// Starts `Update.exe` with the older package; on success the window should exit.
///
/// The package is in no signed manifest: Setup.exe put it into the install folder, which
/// only the user can write, like the executables themselves. It must still be a plain
/// file directly in `packages\`.
///
/// # Errors
/// Why nothing was started.
pub fn launch_rollback(job: &RollbackJob) -> Result<Launched, Failure> {
    let in_packages = job
        .package
        .parent()
        .is_some_and(|parent| same_dir(parent, &job.layout.packages_dir()));
    let plain =
        std::fs::symlink_metadata(&job.package).is_ok_and(|meta| meta.file_type().is_file());
    if !in_packages || !plain {
        return Err(Failure::Damaged);
    }
    let package = open_shared_for_reading(&job.package).map_err(|_| Failure::Disk)?;
    std::fs::create_dir_all(&job.updates_dir).map_err(|_| Failure::Disk)?;
    start_updater(
        &job.layout,
        &job.package,
        package,
        &job.updates_dir,
        job.pid,
        &[],
    )
}

fn start_updater(
    layout: &Layout,
    package_path: &Path,
    package: File,
    updates_dir: &Path,
    pid: u32,
    restart_args: &[String],
) -> Result<Launched, Failure> {
    let log = updates_dir.join(LOG_NAME);
    let started = navak_win::spawn::command(layout.updater())
        .args(updater_args(package_path, pid, &log, restart_args))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let child = match started {
        Ok(child) => child,
        Err(error) => {
            tracing::error!(kind = ?error.kind(), "Update.exe did not start");
            return Err(Failure::UpdaterNotStarted);
        }
    };
    watch_early_exit(child, EARLY_EXIT_WATCH).map(|()| Launched {
        _package: package,
        log,
    })
}

/// Waits up to `watch` for `child` to fail; one still running (waiting for the window)
/// is fine, and so is one that ended well.
fn watch_early_exit(mut child: Child, watch: Duration) -> Result<(), Failure> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                tracing::error!(code = ?status.code(), "Update.exe failed at once");
                return Err(Failure::UpdaterFailed {
                    code: status.code(),
                });
            }
            Ok(None) if started.elapsed() >= watch => return Ok(()),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return Ok(()),
        }
    }
}

//! Which process is on the other end of a named pipe, and whether it runs inside a job.
//!
//! The engine gives a connection fewer rights when the client is a process an agent started.
//! Every process an agent session starts is born inside that session's [`Job`] and cannot leave
//! it (the job does not allow breaking away), so job membership of the client process tells the
//! two apart without trusting anything the client says about itself.
//!
//! A process outside every agent job counts as the person's only when it runs a program from
//! the folder Navak is installed in ([`InstallDirs`], [`AgentJobs::classify_client`]): the
//! window, the console client and the engine live there, while an agent's tools, shells and
//! servers do not.
//!
//! Every way the answer can be uncertain ends in [`PeerClass::Unknown`], and callers treat that
//! like a process inside a job: a client that cannot be checked gets the smaller rights.
//!
//! - The client process may have exited between connecting and the check.
//! - Its process id may already belong to a newer, unrelated process. The kernel keeps the id
//!   the client had when it connected, so a process created after the connection was accepted
//!   cannot be the client, and is reported as unknown.
//! - The process may refuse to be opened (another user, or a protected process).
//!
//! What is left: the moment of the connection is when the server learned of it, which can be
//! later than when the client opened the pipe. A client that wrote its requests and exited in
//! between may have its id taken by a process created in that gap, and the server still reads
//! what the client wrote. That process passes only if it runs a program from the install
//! folder outside every agent job, that is, the window or the console client started by the
//! person at that very moment; a process an agent starts directly never does.

use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;

use windows_sys::Win32::Foundation::{FILETIME, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, WaitForSingleObject,
};

use crate::{Error, Job, handle};

/// A process opened for the queries this module needs, kept open so its id cannot be reused
/// while it is being checked.
#[derive(Debug)]
pub struct PeerProcess {
    pid: u32,
    handle: OwnedHandle,
}

impl PeerProcess {
    /// Opens the client process of a connected named pipe, from the server's end.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if `pipe` is not the server end of a connected pipe, or the
    /// process cannot be opened (it has exited and nothing holds it, or access is denied).
    pub fn of_pipe_client(pipe: &impl AsHandle) -> Result<Self, Error> {
        let pid = pipe_client_pid(pipe)?;
        Self::open(pid)
    }

    /// Opens a process for identity queries and nonblocking lifetime checks.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the process cannot be opened.
    pub fn open(pid: u32) -> Result<Self, Error> {
        let handle = handle::open_process(
            PROCESS_QUERY_LIMITED_INFORMATION
                | windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE,
            pid,
        )?;
        Ok(Self { pid, handle })
    }

    /// The process id.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Whether the held process is still running, for every possible exit code.
    ///
    /// # Errors
    ///
    /// Returns an OS error when the state of the kernel object cannot be queried.
    pub fn is_running(&self) -> Result<bool, Error> {
        // SAFETY: this held process handle has SYNCHRONIZE access. A zero timeout never blocks.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(true),
            WAIT_OBJECT_0 => Ok(false),
            _ => Err(Error::last_os_error("WaitForSingleObject")),
        }
    }

    /// Whether this held process runs as the current user.
    pub fn owned_by_current_user(&self) -> Result<bool, Error> {
        let sid = crate::pipe_owner::process_handle_user(self.handle.as_handle())?;
        crate::pipe_owner::is_owned_by_current_user(&sid)
    }

    /// When the process was created.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the kernel refuses the query, and [`Error::InvalidArgument`]
    /// if the creation time lies before 1970, which no real process has.
    pub fn created_at(&self) -> Result<SystemTime, Error> {
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: `self.handle` is an open process handle with
        // `PROCESS_QUERY_LIMITED_INFORMATION`, which `GetProcessTimes` needs; all four
        // pointers are live, writable `FILETIME`s.
        let ok = unsafe {
            GetProcessTimes(
                self.handle.as_raw_handle(),
                &raw mut created,
                &raw mut exited,
                &raw mut kernel,
                &raw mut user,
            )
        };
        if ok == 0 {
            return Err(Error::last_os_error("GetProcessTimes"));
        }
        let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        system_time_from_ticks(ticks).ok_or(Error::InvalidArgument {
            reason: "process creation time lies before 1970",
        })
    }

    /// Whether the process is in `job`, directly or through a job nested inside it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the kernel refuses the query.
    pub fn is_in(&self, job: &Job) -> Result<bool, Error> {
        job.contains(self)
    }

    /// The full path of the program the process runs, in the form `C:\…\name.exe`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the kernel refuses the query (for example once the process
    /// has fully gone), or the path does not fit the largest path Windows has.
    pub fn image_path(&self) -> Result<PathBuf, Error> {
        use std::os::windows::ffi::OsStringExt;

        // Long paths go up to 32 767 characters; one buffer of that size covers every one.
        const MAX_LONG_PATH: usize = 32_768;
        let mut buffer = vec![0u16; MAX_LONG_PATH];
        let mut len = u32::try_from(buffer.len()).map_err(|_| Error::InvalidArgument {
            reason: "path buffer too large",
        })?;
        // SAFETY: `self.handle` is an open process handle with
        // `PROCESS_QUERY_LIMITED_INFORMATION`, which this query needs; `buffer` is a live,
        // writable buffer of `len` UTF-16 units, and `len` is a live `u32` the call updates to
        // the number of units written, not counting the terminating NUL.
        let ok = unsafe {
            QueryFullProcessImageNameW(
                self.handle.as_raw_handle(),
                PROCESS_NAME_WIN32,
                buffer.as_mut_ptr(),
                &raw mut len,
            )
        };
        if ok == 0 {
            return Err(Error::last_os_error("QueryFullProcessImageNameW"));
        }
        let written = usize::try_from(len).map_or(buffer.len(), |n| n.min(buffer.len()));
        Ok(PathBuf::from(std::ffi::OsString::from_wide(
            &buffer[..written],
        )))
    }
}

/// The folders whose programs may act for the person: the folder Navak is installed in, where
/// the window (`navak-app.exe`), the console client (`navak.exe`) and the engine live, and the
/// folders under it.
///
/// Folders under it count too because a build keeps its test programs in `deps` and
/// `examples` below the folder of the engine; an installation keeps nothing else there, and
/// whoever can write below the install folder can write into it as well.
///
/// Paths are compared after resolving links and `..`, without regard to letter case, as the
/// file system compares them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallDirs {
    dirs: Vec<InstallDir>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InstallDir {
    /// Preserve the kernel's full spelling for the exact desktop executable check.
    canonical: PathBuf,
    /// Existing owner-role comparison, including build subdirectories.
    folded: PathBuf,
}

impl InstallDirs {
    /// The given folders. A folder that cannot be resolved (it does not exist) is left out,
    /// so it trusts nothing.
    pub fn new(dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            dirs: dirs
                .into_iter()
                .filter_map(|dir| {
                    let canonical = std::fs::canonicalize(dir).ok()?;
                    Some(InstallDir {
                        folded: fold(&canonical),
                        canonical,
                    })
                })
                .collect(),
        }
    }

    /// The folder of this process's own program. Empty (trusting no folder) if the program's
    /// path cannot be read.
    pub fn of_current_exe() -> Self {
        Self::new(
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf)),
        )
    }

    /// Whether the program `image` lies in one of the folders or below one.
    pub fn holds(&self, image: &Path) -> bool {
        self.program(image).is_some()
    }

    /// Whether the resolved image is the named file directly inside a trusted folder.
    pub fn direct_program(&self, image: &Path, name: &str) -> bool {
        let Ok(image) = std::fs::canonicalize(image) else {
            return false;
        };
        image
            .file_name()
            .is_some_and(|file| file.eq_ignore_ascii_case(std::ffi::OsStr::new(name)))
            && self.dirs.iter().any(|dir| {
                image.parent() == Some(dir.canonical.as_path())
                    && std::fs::canonicalize(dir.canonical.join(name))
                        .is_ok_and(|expected| expected == image)
            })
    }

    /// The existing owner check, with a stricter identity for the window.
    fn program(&self, image: &Path) -> Option<InstalledProgram> {
        let image = std::fs::canonicalize(image).ok()?;
        let folded = fold(&image);
        if !self.dirs.iter().any(|dir| folded.starts_with(&dir.folded)) {
            return None;
        }
        let desktop_name = std::ffi::OsStr::new("navak-app.exe");
        // A nested build helper can be an owner. Only the canonical, direct
        // installation entry qualifies as the window. Do not use the lossy,
        // case-folded owner path as proof on case-sensitive Windows folders.
        let desktop = image
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(desktop_name))
            && self.dirs.iter().any(|dir| {
                image.parent() == Some(dir.canonical.as_path())
                    && std::fs::canonicalize(dir.canonical.join(desktop_name))
                        .is_ok_and(|expected| expected == image)
            });
        Some(if desktop {
            InstalledProgram::DesktopWindow
        } else {
            InstalledProgram::Other
        })
    }

    fn identify(
        &self,
        placement: PeerClass<Option<String>>,
        image: impl FnOnce() -> Result<PathBuf, Error>,
    ) -> (PeerClass<Option<String>>, bool) {
        match placement {
            PeerClass::Outside => match image() {
                Ok(image) => match self.program(&image) {
                    Some(program) => (
                        PeerClass::Outside,
                        program == InstalledProgram::DesktopWindow,
                    ),
                    None => (PeerClass::Unknown(UnknownPeer::ForeignProgram), false),
                },
                Err(_) => (PeerClass::Unknown(UnknownPeer::ProgramUnknown), false),
            },
            other => (other, false),
        }
    }

    /// Whether no folder is trusted.
    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty()
    }
}

/// The particular installed program of a verified owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstalledProgram {
    DesktopWindow,
    Other,
}

fn fold(canonical: &Path) -> PathBuf {
    PathBuf::from(canonical.as_os_str().to_string_lossy().to_lowercase())
}

impl AsHandle for PeerProcess {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.handle.as_handle()
    }
}

/// The id of the process that opened the client end of a connected named pipe.
///
/// The kernel records it when the client connects; it does not change if that process hands
/// its handle to another one, and it outlives the process.
///
/// # Errors
///
/// Returns [`Error::Os`] if `pipe` is not the server end of a connected named pipe.
pub fn pipe_client_pid(pipe: &impl AsHandle) -> Result<u32, Error> {
    let mut pid = 0u32;
    // SAFETY: the pipe handle is borrowed from a live owner for the duration of the call, and
    // `pid` is a live, writable `u32`. The function only reads the handle.
    let ok = unsafe { GetNamedPipeClientProcessId(pipe.as_handle().as_raw_handle(), &raw mut pid) };
    if ok == 0 {
        return Err(Error::last_os_error("GetNamedPipeClientProcessId"));
    }
    Ok(pid)
}

/// Why the client process of a pipe could not be placed for sure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnknownPeer {
    /// The pipe did not name a client process.
    NoClientId,
    /// The client process could not be opened: it is gone, or access was refused.
    CannotOpen,
    /// The client process has already exited.
    Exited,
    /// The process now under the client's id was created after the connection was accepted,
    /// so it reuses the id of a client that is gone; or its creation time could not be read.
    NotTheClient,
    /// The kernel refused to say whether the process is in one of the jobs.
    MembershipUnknown,
    /// The process is in none of the jobs, but runs a program from outside the install
    /// folder ([`AgentJobs::classify_client`]).
    ForeignProgram,
    /// The path of the process's program could not be read.
    ProgramUnknown,
}

/// Where the client process of a pipe runs, as [`AgentJobs::classify_client`] or
/// [`job_of_pipe_client`] found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerClass<K> {
    /// A live process that is in none of the jobs. From [`AgentJobs::classify_client`] it also
    /// runs a program of the install folder; from [`job_of_pipe_client`] and [`job_of_process`]
    /// its program is not checked, so on its own it never makes a client the owner.
    Outside,
    /// A live process in the job with this key; the first matching job in the order given.
    Inside(K),
    /// The process could not be checked. Treat it like [`PeerClass::Inside`] with no key.
    Unknown(UnknownPeer),
}

/// Finds out whether the client of a connected pipe runs inside one of `jobs`, and nothing
/// else: [`PeerClass::Outside`] here does not look at the client's program, so it is no answer
/// to "is this the owner"; that is [`AgentJobs::classify_client`].
///
/// `connected_at` is the moment the server learned of the connection, taken right after the
/// connect completed: the client existed then, so a process created later is not the client.
/// Jobs are tried in order and the first that holds the process wins, so list the more
/// specific jobs (one session's) before the broader ones.
///
/// Never fails: every doubt is [`PeerClass::Unknown`].
pub fn job_of_pipe_client<'a, K>(
    pipe: &impl AsHandle,
    connected_at: SystemTime,
    jobs: impl IntoIterator<Item = (K, &'a Job)>,
) -> PeerClass<K> {
    let Ok(pid) = pipe_client_pid(pipe) else {
        return PeerClass::Unknown(UnknownPeer::NoClientId);
    };
    let Ok(process) = PeerProcess::open(pid) else {
        return PeerClass::Unknown(UnknownPeer::CannotOpen);
    };
    job_of_process(&process, connected_at, jobs)
}

/// [`job_of_pipe_client`] for a process that is already open, for example one whose id came
/// from somewhere other than a pipe. As there, [`PeerClass::Outside`] does not check the
/// program.
pub fn job_of_process<'a, K>(
    process: &PeerProcess,
    connected_at: SystemTime,
    jobs: impl IntoIterator<Item = (K, &'a Job)>,
) -> PeerClass<K> {
    if !matches!(process.is_running(), Ok(true)) {
        return PeerClass::Unknown(UnknownPeer::Exited);
    }
    match process.created_at() {
        Ok(created) if created <= connected_at => {}
        _ => return PeerClass::Unknown(UnknownPeer::NotTheClient),
    }
    for (key, job) in jobs {
        match process.is_in(job) {
            Ok(true) => return PeerClass::Inside(key),
            Ok(false) => {}
            Err(_) => return PeerClass::Unknown(UnknownPeer::MembershipUnknown),
        }
    }
    PeerClass::Outside
}

/// The jobs whose processes act for an agent, held weakly: a job is listed for as long as
/// anything keeps it open, and a job that has closed (and so killed its processes) drops out.
///
/// Every place that starts code on an agent's behalf creates its job through [`new_agent_job`]
/// (a session's agent, a one-shot or short-lived agent process, an MCP server, a command run
/// from the outbox, git with the repository's hooks, a dev server of the preview), and the
/// pipe server asks [`AgentJobs::classify_client`] about each new client. One instance per
/// process is reachable through [`agent_jobs`], so crates that start such processes need no
/// handle passed down to them.
///
/// The only way to a client outside the jobs is [`AgentJobs::classify_client`], which also
/// checks the program; membership alone is not offered:
///
/// ```compile_fail
/// let jobs = navak_win::pipe_peer::AgentJobs::new();
/// let me = navak_win::pipe_peer::PeerProcess::open(std::process::id()).unwrap();
/// let _ = jobs.classify_process(&me, std::time::SystemTime::now());
/// ```
///
/// ```compile_fail
/// let jobs = navak_win::pipe_peer::AgentJobs::new();
/// let me = navak_win::pipe_peer::PeerProcess::open(std::process::id()).unwrap();
/// let _ = jobs.classify_pipe_client(&me, std::time::SystemTime::now());
/// ```
#[derive(Debug, Default)]
pub struct AgentJobs {
    jobs: Mutex<Vec<(Option<String>, Weak<Job>)>>,
}

impl AgentJobs {
    /// An empty list.
    pub const fn new() -> Self {
        Self {
            jobs: Mutex::new(Vec::new()),
        }
    }

    /// Lists `job`; `session` is the id of the agent session it belongs to, if it belongs to
    /// one. Registering the same job twice lists it once.
    pub fn register(&self, session: Option<&str>, job: &Arc<Job>) {
        let mut jobs = self.lock();
        jobs.retain(|(_, weak)| weak.strong_count() > 0);
        if !jobs
            .iter()
            .any(|(_, weak)| weak.as_ptr() == Arc::as_ptr(job))
        {
            jobs.push((session.map(str::to_owned), Arc::downgrade(job)));
        }
    }

    /// How many listed jobs are still open.
    pub fn len(&self) -> usize {
        self.lock()
            .iter()
            .filter(|(_, weak)| weak.strong_count() > 0)
            .count()
    }

    /// Whether no listed job is open.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Places the client of a connected pipe for the engine: [`PeerClass::Inside`] when it
    /// runs in a listed job; [`PeerClass::Outside`] only when it runs in none of them *and*
    /// its program lies in `install`; [`PeerClass::Unknown`] otherwise
    /// ([`UnknownPeer::ForeignProgram`] for any other program outside the jobs).
    ///
    /// Never fails: every doubt is [`PeerClass::Unknown`].
    pub fn classify_client(
        &self,
        pipe: &impl AsHandle,
        connected_at: SystemTime,
        install: &InstallDirs,
    ) -> PeerClass<Option<String>> {
        self.identify_client(pipe, connected_at, install).0
    }

    /// Classifies the pipe peer once, returning the existing role placement and
    /// an open process handle only when that peer is the installed desktop window.
    pub fn identify_client(
        &self,
        pipe: &impl AsHandle,
        connected_at: SystemTime,
        install: &InstallDirs,
    ) -> (PeerClass<Option<String>>, Option<PeerProcess>) {
        let Ok(pid) = pipe_client_pid(pipe) else {
            return (PeerClass::Unknown(UnknownPeer::NoClientId), None);
        };
        let Ok(process) = PeerProcess::open(pid) else {
            return (PeerClass::Unknown(UnknownPeer::CannotOpen), None);
        };
        let (class, desktop) = self.identify_opened(&process, connected_at, install);
        (class, desktop.then_some(process))
    }

    /// [`AgentJobs::classify_client`] for a process that is already open.
    pub fn classify_opened(
        &self,
        process: &PeerProcess,
        connected_at: SystemTime,
        install: &InstallDirs,
    ) -> PeerClass<Option<String>> {
        self.identify_opened(process, connected_at, install).0
    }

    fn identify_opened(
        &self,
        process: &PeerProcess,
        connected_at: SystemTime,
        install: &InstallDirs,
    ) -> (PeerClass<Option<String>>, bool) {
        install.identify(self.job_of(process, connected_at), || process.image_path())
    }

    /// [`job_of_process`] against every open job, those of a session first; the key of
    /// [`PeerClass::Inside`] is the session id, `None` for a job of no session. Private: its
    /// [`PeerClass::Outside`] does not check the program.
    fn job_of(&self, process: &PeerProcess, connected_at: SystemTime) -> PeerClass<Option<String>> {
        // The kernel calls run outside the lock. A strong reference taken here may outlive the
        // job's owner by these few calls, and the job's processes then die when they end.
        let mut open: Vec<(Option<String>, Arc<Job>)> = self
            .lock()
            .iter()
            .filter_map(|(session, weak)| weak.upgrade().map(|job| (session.clone(), job)))
            .collect();
        open.sort_by_key(|(session, _)| session.is_none());
        job_of_process(
            process,
            connected_at,
            open.iter().map(|(session, job)| (session.clone(), &**job)),
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(Option<String>, Weak<Job>)>> {
        // The list stays consistent after a panic elsewhere: every change is one push or retain.
        self.jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The list of agent jobs of this process.
pub fn agent_jobs() -> &'static AgentJobs {
    static JOBS: AgentJobs = AgentJobs::new();
    &JOBS
}

/// A fresh [`Job`] for processes that act for an agent, listed in [`agent_jobs`] under
/// `session` before anything runs in it.
///
/// Every place that starts such a process creates its job here, before the process exists:
/// the process is then never in an unlisted job, not even for the moment between its
/// resumption and the caller getting around to listing it. Keep the returned `Arc` as the
/// job's one strong owner; the list only holds it weakly.
///
/// # Errors
///
/// As [`Job::new`].
pub fn new_agent_job(session: Option<&str>) -> Result<Arc<Job>, Error> {
    let job = Arc::new(Job::new()?);
    agent_jobs().register(session, &job);
    Ok(job)
}

/// `FILETIME` ticks (100 ns since 1601) as a [`SystemTime`], or `None` before 1970.
fn system_time_from_ticks(ticks: u64) -> Option<SystemTime> {
    /// Ticks between 1601-01-01 and 1970-01-01.
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let since_epoch = ticks.checked_sub(UNIX_EPOCH_TICKS)?;
    SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_nanos(
        since_epoch.checked_mul(100)?,
    ))
}

/// Observes loss of a Windows byte-pipe reader without sending an MCP frame.
pub struct PipeReaderProbe(std::fs::File);

impl PipeReaderProbe {
    /// Attach only to a byte-mode pipe. Regular files, consoles and message pipes have different semantics.
    pub fn new(output: &impl AsHandle) -> Option<Self> {
        use windows_sys::Win32::System::Pipes::{GetNamedPipeInfo, PIPE_TYPE_MESSAGE};
        let handle = output.as_handle();
        let mut flags = 0;
        // SAFETY: the borrowed handle is live and flags is the sole requested output.
        let ok = unsafe {
            GetNamedPipeInfo(
                handle.as_raw_handle(),
                &raw mut flags,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || flags & PIPE_TYPE_MESSAGE != 0 {
            return None;
        }
        Some(Self(std::fs::File::from(handle.try_clone_to_owned().ok()?)))
    }

    /// A zero-byte write emits no bytes. Only terminal pipe errors prove that the peer has left.
    pub fn reader_gone(&mut self) -> bool {
        use std::io::Write as _;
        use windows_sys::Win32::Foundation::{
            ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED,
        };
        self.0
            .write(&[])
            .err()
            .and_then(|error| error.raw_os_error())
            .and_then(|code| u32::try_from(code).ok())
            .is_some_and(|code| {
                matches!(
                    code,
                    ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    #[test]
    #[ignore = "child of exited_process_is_not_a_live_peer"]
    fn peer_exits_with_still_active_code() {
        use std::io::Read as _;
        std::io::stdin().read_exact(&mut [0]).unwrap();
        std::process::exit(259);
    }

    #[test]
    fn exited_process_is_not_a_live_peer() {
        use std::io::Write as _;
        let mut child = crate::spawn::command(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "pipe_peer::tests::peer_exits_with_still_active_code",
            ])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let peer = PeerProcess::open(child.id()).unwrap();
        assert!(peer.is_running().unwrap());
        child.stdin.take().unwrap().write_all(&[1]).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(259));
        assert!(!peer.is_running().unwrap());
    }

    #[test]
    fn ticks_should_convert_to_unix_time() {
        let ticks = 116_444_736_000_000_000 + 10_000_000;

        assert_eq!(
            system_time_from_ticks(ticks),
            Some(UNIX_EPOCH + Duration::from_secs(1))
        );
    }

    #[test]
    fn ticks_before_1970_should_have_no_time() {
        assert_eq!(system_time_from_ticks(5), None);
    }

    #[test]
    fn the_own_process_should_be_running_and_created_in_the_past() {
        let process = PeerProcess::open(std::process::id()).expect("open own process");

        assert!(process.is_running().expect("exit code"));
        let created = process.created_at().expect("creation time");
        assert!(created <= SystemTime::now());
        assert!(created > UNIX_EPOCH);
    }

    #[test]
    fn the_own_process_should_be_outside_a_fresh_job() {
        let process = PeerProcess::open(std::process::id()).expect("open own process");
        let job = Job::new().expect("job");

        let class = job_of_process(&process, SystemTime::now(), [("fresh", &job)]);

        assert_eq!(class, PeerClass::Outside);
    }

    #[test]
    fn a_process_created_after_the_connection_should_not_count_as_the_client() {
        let process = PeerProcess::open(std::process::id()).expect("open own process");
        let job = Job::new().expect("job");

        let class = job_of_process(&process, UNIX_EPOCH, [("fresh", &job)]);

        assert_eq!(class, PeerClass::Unknown(UnknownPeer::NotTheClient));
    }

    #[test]
    fn a_job_should_be_listed_once_and_drop_out_when_closed() {
        let jobs = AgentJobs::new();
        let job = Arc::new(Job::new().expect("job"));

        jobs.register(Some("s1"), &job);
        jobs.register(Some("s1"), &job);
        assert_eq!(jobs.len(), 1);

        drop(job);
        assert!(jobs.is_empty());
    }

    #[test]
    fn the_own_process_should_be_outside_the_listed_jobs() {
        let jobs = AgentJobs::new();
        let job = Arc::new(Job::new().expect("job"));
        jobs.register(None, &job);
        let process = PeerProcess::open(std::process::id()).expect("open own process");

        assert_eq!(jobs.job_of(&process, SystemTime::now()), PeerClass::Outside);
    }

    #[test]
    fn the_own_image_should_be_the_own_program() {
        let process = PeerProcess::open(std::process::id()).expect("open own process");

        let image = process.image_path().expect("image path");

        let exe = std::env::current_exe().expect("current_exe");
        assert_eq!(
            std::fs::canonicalize(image).unwrap(),
            std::fs::canonicalize(exe).unwrap()
        );
    }

    #[test]
    fn only_the_window_directly_in_the_install_folder_proves_desktop_identity() {
        let root = tempfile::tempdir().unwrap();
        let foreign = tempfile::tempdir().unwrap();
        let nested = root.path().join("deps");
        std::fs::create_dir(&nested).unwrap();
        let desktop = root.path().join("navak-app.exe");
        let cli = root.path().join("navak.exe");
        let helper = nested.join("navak-app.exe");
        let outside = foreign.path().join("navak-app.exe");
        for path in [&desktop, &cli, &helper, &outside] {
            std::fs::write(path, b"fixture").unwrap();
        }
        let dirs = InstallDirs::new([root.path().to_owned()]);
        let inspect = |path: &Path| dirs.identify(PeerClass::Outside, || Ok(path.to_owned()));
        assert_eq!(inspect(&desktop), (PeerClass::Outside, true));
        assert_eq!(inspect(&cli), (PeerClass::Outside, false));
        assert_eq!(inspect(&helper), (PeerClass::Outside, false));
        let denied = (PeerClass::Unknown(UnknownPeer::ForeignProgram), false);
        assert_eq!(inspect(&outside), denied);
        assert_eq!(inspect(&root.path().join("gone.exe")), denied);
        let unresolved = InstallDirs::new([root.path().join("missing")]);
        assert_eq!(
            unresolved.identify(PeerClass::Outside, || Ok(desktop.clone())),
            denied
        );
        for placement in [
            PeerClass::Inside(Some("session".to_owned())),
            PeerClass::Inside(None),
            PeerClass::Unknown(UnknownPeer::MembershipUnknown),
            PeerClass::Unknown(UnknownPeer::Exited),
            PeerClass::Unknown(UnknownPeer::NotTheClient),
        ] {
            assert_eq!(
                dirs.identify(placement.clone(), || panic!(
                    "job and liveness precede image lookup"
                )),
                (placement, false)
            );
        }
    }

    #[test]
    fn the_install_folder_should_hold_its_programs_and_those_below_whatever_the_case() {
        let root = tempfile::tempdir().expect("temp dir");
        let below = root.path().join("deps");
        std::fs::create_dir(&below).expect("subfolder");
        let program = below.join("Tool.exe");
        std::fs::write(&program, b"").expect("program file");
        let upper = PathBuf::from(root.path().to_string_lossy().to_uppercase())
            .join("DEPS")
            .join("TOOL.EXE");

        let dirs = InstallDirs::new([root.path().to_path_buf()]);

        assert!(dirs.holds(&program));
        assert!(dirs.holds(&upper));
        assert!(!InstallDirs::new([below.clone()]).holds(&root.path().join("x.exe")));
    }

    #[test]
    fn a_program_elsewhere_or_missing_should_not_be_held() {
        let install = tempfile::tempdir().expect("install dir");
        let other = tempfile::tempdir().expect("other dir");
        let program = other.path().join("navak.exe");
        std::fs::write(&program, b"").expect("program file");
        // A sibling whose name starts like the install folder is not inside it.
        let sibling = PathBuf::from(format!("{}-x", install.path().display()));
        std::fs::create_dir(&sibling).expect("sibling");
        let in_sibling = sibling.join("navak.exe");
        std::fs::write(&in_sibling, b"").expect("program file");

        let dirs = InstallDirs::new([install.path().to_path_buf()]);

        assert!(!dirs.holds(&program));
        assert!(!dirs.holds(&in_sibling));
        assert!(!dirs.holds(&install.path().join("gone.exe")));
        assert!(InstallDirs::new([install.path().join("missing")]).is_empty());
        let _ = std::fs::remove_dir_all(&sibling);
    }

    #[test]
    fn the_own_process_should_be_outside_only_with_its_folder_trusted() {
        let jobs = AgentJobs::new();
        let process = PeerProcess::open(std::process::id()).expect("open own process");
        let elsewhere = tempfile::tempdir().expect("temp dir");

        let trusted =
            jobs.classify_opened(&process, SystemTime::now(), &InstallDirs::of_current_exe());
        let foreign = jobs.classify_opened(
            &process,
            SystemTime::now(),
            &InstallDirs::new([elsewhere.path().to_path_buf()]),
        );
        let nothing = jobs.classify_opened(&process, SystemTime::now(), &InstallDirs::default());

        assert_eq!(trusted, PeerClass::Outside);
        assert_eq!(foreign, PeerClass::Unknown(UnknownPeer::ForeignProgram));
        assert_eq!(nothing, PeerClass::Unknown(UnknownPeer::ForeignProgram));
    }

    #[test]
    fn a_handle_that_is_no_pipe_should_name_no_client() {
        let job = Job::new().expect("job");
        let process = PeerProcess::open(std::process::id()).expect("open own process");

        let class = job_of_pipe_client(&process, SystemTime::now(), [("fresh", &job)]);

        assert_eq!(class, PeerClass::Unknown(UnknownPeer::NoClientId));
    }
}

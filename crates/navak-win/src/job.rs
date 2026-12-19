//! Job objects that tie the lifetime of child process trees to their owner.
//!
//! A [`Job`] is created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. The kernel closes every
//! handle of a process when it exits, however it exits, so once the last handle to the job is
//! gone every process in it is killed. That is what guarantees no agent CLI outlives the engine,
//! even when the engine crashes or is killed and no destructor runs.
//!
//! Processes started by a process in the job join the job automatically, so assigning the
//! direct child is enough to cover its whole tree.

use std::os::windows::io::{AsHandle, AsRawHandle, RawHandle};
use std::ptr;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
};

use crate::Error;

/// What a job object has counted since it was created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobAccounting {
    /// User-mode processor time of every process the job ever held, in 100 ns ticks.
    pub user_ticks: u64,
    /// Kernel-mode processor time of the same, in 100 ns ticks.
    pub kernel_ticks: u64,
    /// Processes in the job right now.
    pub active_processes: u32,
    /// Processes the job has held, including those that have exited.
    pub total_processes: u32,
}

impl JobAccounting {
    /// User and kernel time together, in milliseconds.
    pub fn cpu_time_ms(&self) -> u64 {
        self.user_ticks.saturating_add(self.kernel_ticks) / 10_000
    }
}

/// An unnamed job object whose processes are killed when it is closed.
///
/// Dropping the `Job` closes its handle and kills every process still in it. If the owning
/// process dies without running destructors, the kernel closes the handle and the effect is
/// the same.
#[derive(Debug)]
pub struct Job {
    handle: HANDLE,
}

// SAFETY: a job object handle is a kernel handle, not a pointer into this process's memory.
// Win32 job functions are thread-safe and may be called with the same handle from any thread
// concurrently. `Job` never hands the handle out mutably and closes it only in `Drop`, which
// requires exclusive ownership, so sharing or moving it across threads cannot race a close.
unsafe impl Send for Job {}

// SAFETY: see the `Send` impl above; every method takes `&self` and only passes the handle
// to thread-safe kernel calls.
unsafe impl Sync for Job {}

impl Job {
    /// Creates an unnamed job object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the job cannot be created or configured.
    pub fn new() -> Result<Self, Error> {
        // SAFETY: both pointer arguments may be null: default security attributes (handle not
        // inheritable, so children cannot keep the job alive) and no name (no other process
        // can open this job by name).
        let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if handle.is_null() {
            return Err(Error::last_os_error("CreateJobObjectW"));
        }
        // Own the handle right away so it is closed if configuration fails below.
        let job = Self { handle };

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // The struct is a few hundred bytes at most, so the cast cannot truncate.
        let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        // SAFETY: `job.handle` is a valid job handle owned by `job`; `info` is a live,
        // properly initialised struct of the type the information class expects, and `size`
        // is its exact size. The call only reads from the pointer.
        let ok = unsafe {
            SetInformationJobObject(
                job.handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size,
            )
        };
        if ok == 0 {
            return Err(Error::last_os_error("SetInformationJobObject"));
        }
        Ok(job)
    }

    /// The job's handle, for a process attribute that names the job at creation.
    pub(crate) fn raw(&self) -> HANDLE {
        self.handle
    }

    /// Adds a running process, and every process it starts from now on, to the job.
    ///
    /// Works with [`std::process::Child`] and anything else that can lend a process handle.
    /// The process handle needs `PROCESS_SET_QUOTA` and `PROCESS_TERMINATE` access, which
    /// handles returned by process creation always have.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the process has already exited, the handle lacks access, or
    /// the process belongs to a job that does not allow nesting.
    pub fn assign(&self, process: &impl AsHandle) -> Result<(), Error> {
        let handle = process.as_handle().as_raw_handle();
        // SAFETY: the handle is borrowed from a live owner for the duration of this call, so
        // it is open and refers to the object the owner intends.
        unsafe { self.assign_raw(handle) }
    }

    /// Adds the process behind a raw handle to the job.
    ///
    /// Use this for handle owners that do not implement [`AsHandle`], such as
    /// `tokio::process::Child::raw_handle`.
    ///
    /// # Safety
    ///
    /// `process` must be an open process handle for the whole call. A stale handle value may
    /// have been reused for an unrelated object, and assigning it would put the wrong process
    /// into the job.
    ///
    /// # Errors
    ///
    /// Same as [`Job::assign`].
    pub unsafe fn assign_raw(&self, process: RawHandle) -> Result<(), Error> {
        // SAFETY: `self.handle` is a valid job handle; the caller guarantees `process` is an
        // open process handle.
        let ok = unsafe { AssignProcessToJobObject(self.handle, process) };
        if ok == 0 {
            return Err(Error::last_os_error("AssignProcessToJobObject"));
        }
        Ok(())
    }

    /// Adds the process with the given id, and every process it starts from now on, to the job.
    ///
    /// For process owners that expose only a PID or a raw handle, such as
    /// `tokio::process::Child`. The caller should still hold the process's own handle (an
    /// unreaped child does): an open handle keeps the process object alive, so the PID cannot be
    /// recycled for an unrelated process between spawning and this call.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the process cannot be opened (it has exited, or access is
    /// denied) or cannot be assigned, see [`Job::assign`].
    pub fn assign_pid(&self, pid: u32) -> Result<(), Error> {
        // SAFETY: plain FFI call with a PID and an access mask; no handle is inherited
        // (`bInheritHandle` is 0). Failure is reported as a null handle and checked below.
        let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
        if process.is_null() {
            return Err(Error::last_os_error("OpenProcess"));
        }
        // SAFETY: `process` was just opened with the access `AssignProcessToJobObject`
        // needs and stays open until the `CloseHandle` below.
        let result = unsafe { self.assign_raw(process) };
        // SAFETY: `process` is open, owned by this function and closed exactly once, here.
        // The job keeps its own reference to the process, so closing ours changes nothing.
        unsafe {
            CloseHandle(process);
        }
        result
    }

    /// Puts the calling process into the job, so every process it starts afterwards is born
    /// inside the job.
    ///
    /// This closes the race left by [`Job::assign`]: a child assigned after spawning can start
    /// its own children before the assignment lands, and those escape. A child of a process
    /// that is already in the job is in the job from its first instruction.
    ///
    /// Consequences the caller accepts:
    ///
    /// - **The calling process cannot leave the job.** Membership is permanent until exit.
    /// - **Dropping this `Job` kills the calling process itself**, because the job is
    ///   kill-on-close and the caller is now one of its processes. Keep the `Job` alive for the
    ///   whole life of the process (for example in `main` or a `static`), and let process exit
    ///   close it. That is also what makes every child die with the engine.
    /// - Children cannot break away (`CREATE_BREAKAWAY_FROM_JOB` fails), since the job does not
    ///   set `JOB_OBJECT_LIMIT_BREAKAWAY_OK`.
    /// - Nesting still works on Windows 8 and later: a child can additionally be assigned to
    ///   its own per-session [`Job`], and [`Job::terminate`] on that inner job kills only the
    ///   child's tree, not the caller. The `nested_jobs` integration test checks this.
    /// - If the caller is already in a job that forbids nesting (one with UI restrictions, or a
    ///   pre-Windows 8 system), this fails and the caller should fall back to per-child
    ///   assignment.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the kernel refuses the assignment.
    pub fn assign_current_process(&self) -> Result<(), Error> {
        // SAFETY: `GetCurrentProcess` returns a constant pseudo-handle that is always valid for
        // the calling process, needs no closing, and carries full access.
        let current = unsafe { GetCurrentProcess() };
        // SAFETY: `current` is a valid process handle for the duration of the call.
        unsafe { self.assign_raw(current) }
    }

    /// Reports whether a process is in this job (directly or through a nested child job).
    ///
    /// The handle needs `PROCESS_QUERY_LIMITED_INFORMATION` access, which handles returned by
    /// process creation always have.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the handle lacks access.
    pub fn contains(&self, process: &impl AsHandle) -> Result<bool, Error> {
        let mut result = 0;
        // SAFETY: both handles are open for the duration of the call (the process handle is
        // borrowed from a live owner) and `result` is a live, writable `BOOL`.
        let ok = unsafe {
            IsProcessInJob(
                process.as_handle().as_raw_handle(),
                self.handle,
                &raw mut result,
            )
        };
        if ok == 0 {
            return Err(Error::last_os_error("IsProcessInJob"));
        }
        Ok(result != 0)
    }

    /// Processor time and process counts the kernel keeps for the job.
    ///
    /// One call on the job handle, without opening any of its processes, so it costs the
    /// same however many processes the job holds. Exited processes stay counted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the kernel refuses the query.
    pub fn accounting(&self) -> Result<JobAccounting, Error> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // The struct is a few dozen bytes, so the cast cannot truncate.
        let size = size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32;
        // SAFETY: `self.handle` is a valid job handle with full access; `info` is a live,
        // writable struct of the type the information class fills and `size` is its exact
        // size. The returned-length pointer may be null.
        let ok = unsafe {
            QueryInformationJobObject(
                self.handle,
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(Error::last_os_error("QueryInformationJobObject"));
        }
        // The kernel never reports negative times.
        Ok(JobAccounting {
            user_ticks: u64::try_from(info.TotalUserTime).unwrap_or(0),
            kernel_ticks: u64::try_from(info.TotalKernelTime).unwrap_or(0),
            active_processes: info.ActiveProcesses,
            total_processes: info.TotalProcesses,
        })
    }

    /// Kills every process currently in the job with `exit_code`.
    ///
    /// Termination is asynchronous: processes may still be exiting when this returns.
    /// Do not reuse the job afterwards: Windows refuses new processes in a terminated job
    /// (`AssignProcessToJobObject` fails with "Access is denied") for an unspecified time,
    /// even after it counts no active process. Start the next process in a new job.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Os`] if the kernel refuses to terminate the job.
    pub fn terminate(&self, exit_code: u32) -> Result<(), Error> {
        // SAFETY: `self.handle` is a valid job handle with full access, as created by `new`.
        let ok = unsafe { TerminateJobObject(self.handle, exit_code) };
        if ok == 0 {
            return Err(Error::last_os_error("TerminateJobObject"));
        }
        Ok(())
    }
}

impl AsRawHandle for Job {
    fn as_raw_handle(&self) -> RawHandle {
        self.handle
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is a valid handle owned exclusively by this `Job` and is
        // closed exactly once, here. A failure leaves nothing to recover, so it is ignored.
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

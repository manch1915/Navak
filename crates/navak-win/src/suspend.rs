//! Starting a child suspended and resuming it once it is in its job.
//!
//! Assigning a child to a per-session [`Job`](crate::Job) after spawning leaves a window in
//! which the child can start a grandchild that escapes the job; with an npm shim (`claude.cmd`)
//! the direct child is `cmd.exe`, which starts `node` within milliseconds. Starting the child
//! with [`CREATE_SUSPENDED`] closes the window: it runs no code until it is resumed, and by
//! then it is already in the job.
//!
//! Callers keep using `std::process::Command` or `tokio::process::Command` and pass the flag
//! through `creation_flags`. Neither exposes the main thread handle that `CreateProcessW`
//! returns (both close it right away), so [`resume_process`] finds the thread itself.
//!
//! # Why a thread snapshot
//!
//! Two ways to resume a process without its thread handle:
//!
//! - `NtResumeProcess` from ntdll: one call on a process handle. It is undocumented, absent
//!   from `windows-sys`, and would need a hand-written `extern` block.
//! - A ToolHelp thread snapshot (`TH32CS_SNAPTHREAD`) filtered by owner PID, then
//!   `OpenThread` + `ResumeThread` per thread. Every call is documented and in `windows-sys`.
//!
//! The snapshot is chosen. It lists the threads of the whole system, but that costs a few
//! milliseconds at most and happens once per spawn. A process created suspended has exactly
//! one thread (the loader runs on the main thread, so no loader workers exist yet), so the
//! result is the same as `NtResumeProcess`.

use std::mem::size_of;
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{ResumeThread, THREAD_SUSPEND_RESUME};

use crate::Error;
use crate::handle::{open_thread, toolhelp_snapshot};

/// Process creation flag: create the process with its main thread suspended.
///
/// Pass it to `Command::creation_flags`, assign the child to its job, then call
/// [`resume_process`].
pub const CREATE_SUSPENDED: u32 = windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

/// Process creation flag: run a console program without creating a console window.
pub const CREATE_NO_WINDOW: u32 = windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// `ResumeThread` signals failure with `(DWORD)-1`.
const RESUME_FAILED: u32 = u32::MAX;

/// Resumes every thread of the process with id `pid` once.
///
/// Meant for a child started with [`CREATE_SUSPENDED`] after it has been assigned to its job.
/// The caller should still hold the child's process handle (an unreaped `Child` does), so the
/// PID cannot have been recycled for an unrelated process. Calling it on a process that is not
/// suspended is harmless: `ResumeThread` on a running thread changes nothing.
///
/// # Errors
///
/// - [`Error::NoThreads`] if no thread belongs to `pid` (the process does not exist or has
///   exited).
/// - [`Error::Os`] if the snapshot fails or a thread cannot be opened or resumed. Threads that
///   were already resumed stay resumed.
pub fn resume_process(pid: u32) -> Result<(), Error> {
    let snapshot_owner = toolhelp_snapshot(TH32CS_SNAPTHREAD)?;
    let snapshot = snapshot_owner.as_raw_handle();
    let mut entry = THREADENTRY32 {
        // The struct is 28 bytes, so the cast cannot truncate.
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = 0_usize;
    // SAFETY: `snapshot` is an open thread snapshot owned above for the whole loop; `entry` is
    // a live struct with `dwSize` set, as `Thread32First` requires.
    let mut more = unsafe { Thread32First(snapshot, &raw mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            let thread = open_thread(THREAD_SUSPEND_RESUME, entry.th32ThreadID)?;
            // SAFETY: `thread` is an open thread handle with `THREAD_SUSPEND_RESUME`, owned
            // and closed by the `OwnedHandle` at the end of this block.
            let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
            if previous == RESUME_FAILED {
                return Err(Error::last_os_error("ResumeThread"));
            }
            resumed += 1;
        }
        // SAFETY: same as for `Thread32First`.
        more = unsafe { Thread32Next(snapshot, &raw mut entry) } != 0;
    }
    if resumed == 0 {
        return Err(Error::NoThreads { pid });
    }
    Ok(())
}

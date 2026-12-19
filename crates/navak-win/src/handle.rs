//! Owned kernel handles shared by every module.
//!
//! All handles this crate opens go straight into [`std::os::windows::io::OwnedHandle`], whose
//! `Drop` calls `CloseHandle`. That keeps "every handle closed on every path" a property of the
//! types instead of something each early return has to remember.

use std::os::windows::io::{FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CREATE_TOOLHELP_SNAPSHOT_FLAGS, CreateToolhelp32Snapshot,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenThread, PROCESS_ACCESS_RIGHTS, THREAD_ACCESS_RIGHTS,
};

use crate::Error;

/// Takes ownership of a handle returned by a Win32 call that signals failure with null.
fn owned_or_null(handle: HANDLE, api: &'static str) -> Result<OwnedHandle, Error> {
    if handle.is_null() {
        return Err(Error::last_os_error(api));
    }
    // SAFETY: the handle is non-null, was just returned by `api` as a fresh handle owned by
    // the caller, and is not owned by anything else, so the `OwnedHandle` may close it.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Opens a process by id with `access`; the handle is not inheritable.
pub(crate) fn open_process(access: PROCESS_ACCESS_RIGHTS, pid: u32) -> Result<OwnedHandle, Error> {
    // SAFETY: plain FFI call with an access mask and a PID; `bInheritHandle` is 0 so no child
    // can keep the process object alive. Failure is a null handle, checked by `owned_or_null`.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    owned_or_null(handle, "OpenProcess")
}

/// Opens a thread by id with `access`; the handle is not inheritable.
pub(crate) fn open_thread(access: THREAD_ACCESS_RIGHTS, tid: u32) -> Result<OwnedHandle, Error> {
    // SAFETY: as for `open_process`, with a thread id.
    let handle = unsafe { OpenThread(access, 0, tid) };
    owned_or_null(handle, "OpenThread")
}

/// Takes a ToolHelp snapshot of the whole system (`th32ProcessID` 0).
pub(crate) fn toolhelp_snapshot(
    flags: CREATE_TOOLHELP_SNAPSHOT_FLAGS,
) -> Result<OwnedHandle, Error> {
    // SAFETY: plain FFI call; process id 0 means "all processes", which both process and
    // thread snapshots accept. Unlike most calls this one signals failure with
    // `INVALID_HANDLE_VALUE`, checked below.
    let handle = unsafe { CreateToolhelp32Snapshot(flags, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(Error::last_os_error("CreateToolhelp32Snapshot"));
    }
    owned_or_null(handle, "CreateToolhelp32Snapshot")
}

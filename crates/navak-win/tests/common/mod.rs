//! Helpers shared by the process-spawning integration tests.

// Each test binary uses a different subset of these helpers.
#![allow(dead_code, reason = "not every test file uses every helper")]
// Helpers fail the test by panicking, outside `#[test]` functions where clippy's exemption
// does not reach.
#![allow(
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, RawHandle};
use std::process::Child;
use std::time::{Duration, Instant};

use navak_win::process;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    TerminateProcess, WaitForSingleObject,
};

/// How long a process may take to appear or exit. Generous for a loaded machine; passing
/// runs return as soon as the condition holds.
pub(crate) const DEADLINE: Duration = Duration::from_secs(10);

/// Kills and reaps the child when dropped, whatever the test outcome.
pub(crate) struct ChildGuard(pub(crate) Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A process handle opened by PID that terminates the process when dropped.
///
/// Holding it pins the process object, so the PID cannot be reused while the test waits.
pub(crate) struct ProcessGuard(HANDLE);

impl ProcessGuard {
    pub(crate) fn open(pid: u32) -> Self {
        let access = PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
        // SAFETY: plain FFI call with a PID; failure is reported as a null handle.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        assert!(
            !handle.is_null(),
            "OpenProcess({pid}) failed: {}",
            std::io::Error::last_os_error()
        );
        Self(handle)
    }
}

impl AsRawHandle for ProcessGuard {
    fn as_raw_handle(&self) -> RawHandle {
        self.0
    }
}

impl AsHandle for ProcessGuard {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        // SAFETY: the handle stays open for as long as `self`, which bounds the borrow.
        unsafe { BorrowedHandle::borrow_raw(self.0) }
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        // SAFETY: the handle is open, owned by this guard, and closed exactly once here.
        unsafe {
            TerminateProcess(self.0, 1);
            CloseHandle(self.0);
        }
    }
}

/// Waits until the process behind `process` exits; returns whether it did before `timeout`.
pub(crate) fn exits_within(process: &impl AsRawHandle, timeout: Duration) -> bool {
    let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: the handle is borrowed from a live owner and has SYNCHRONIZE access.
    unsafe { WaitForSingleObject(process.as_raw_handle(), millis) == WAIT_OBJECT_0 }
}

/// Descendants of `root_pid` named `name` (case-insensitive) in a fresh snapshot.
pub(crate) fn descendants_named(root_pid: u32, name: &str) -> Vec<u32> {
    let snapshot = process::snapshot().expect("process snapshot");
    process::tree(root_pid, &snapshot)
        .into_iter()
        .skip(1)
        .filter(|p| p.name.eq_ignore_ascii_case(name))
        .map(|p| p.pid)
        .collect()
}

/// Polls until `root_pid` has a descendant named `name`, and opens it.
pub(crate) fn wait_for_descendant(root_pid: u32, name: &str) -> ProcessGuard {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(&pid) = descendants_named(root_pid, name).first() {
            return ProcessGuard::open(pid);
        }
        assert!(
            Instant::now() < deadline,
            "no {name} below {root_pid} appeared"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

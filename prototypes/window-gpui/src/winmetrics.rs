//! Process memory and CPU counters read from the Windows API.

use std::time::Duration;

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// Memory counters of the current process, in bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Memory {
    /// "Private Bytes": committed private memory (`PrivateUsage`).
    pub private_bytes: u64,
    /// Total working set, shared pages included.
    pub working_set: u64,
    pub peak_working_set: u64,
}

pub fn memory() -> Memory {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the pseudo handle from GetCurrentProcess is always valid, and the
    // pointer refers to a properly sized, writable PROCESS_MEMORY_COUNTERS_EX
    // whose size is passed in `cb`.
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
    };
    if ok == 0 {
        return Memory::default();
    }
    Memory {
        private_bytes: counters.PrivateUsage as u64,
        working_set: counters.WorkingSetSize as u64,
        peak_working_set: counters.PeakWorkingSetSize as u64,
    }
}

fn filetime_to_duration(time: FILETIME) -> Duration {
    let ticks = (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    Duration::from_nanos(ticks * 100)
}

/// User plus kernel CPU time consumed by the current process so far.
pub fn cpu_time() -> Duration {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: the pseudo handle is valid and all four out-pointers refer to
    // live, writable FILETIME values on this stack frame.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return Duration::ZERO;
    }
    filetime_to_duration(kernel) + filetime_to_duration(user)
}

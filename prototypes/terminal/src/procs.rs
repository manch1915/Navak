//! Process lists and memory counters (Toolhelp, psapi).

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::Duration;

use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_READ,
    WaitForSingleObject,
};

#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    pub name: String,
}

pub fn list() -> Vec<Proc> {
    let mut out = Vec::new();
    // SAFETY: snapshot of all processes.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return out;
    }
    // SAFETY: fresh handle.
    let snap = unsafe { OwnedHandle::from_raw_handle(snap) };
    // SAFETY: plain C struct.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: open snapshot, sized entry.
    let mut ok = unsafe { Process32FirstW(snap.as_raw_handle(), &raw mut entry) };
    while ok != 0 {
        let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
        out.push(Proc {
            pid: entry.th32ProcessID,
            parent: entry.th32ParentProcessID,
            name: String::from_utf16_lossy(&entry.szExeFile[..len]),
        });
        // SAFETY: as above.
        ok = unsafe { Process32NextW(snap.as_raw_handle(), &raw mut entry) };
    }
    out
}

/// Console hosts started by this process (children named conhost.exe or OpenConsole.exe).
pub fn our_hosts() -> Vec<Proc> {
    let me = std::process::id();
    list()
        .into_iter()
        .filter(|p| p.parent == me && (p.name.eq_ignore_ascii_case("conhost.exe") || p.name.eq_ignore_ascii_case("OpenConsole.exe")))
        .collect()
}

pub fn open(pid: u32) -> Option<OwnedHandle> {
    // SAFETY: plain open by pid.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE, 0, pid) };
    if raw.is_null() {
        None
    } else {
        // SAFETY: fresh handle.
        Some(unsafe { OwnedHandle::from_raw_handle(raw) })
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Mem {
    pub private: usize,
    pub working_set: usize,
    pub peak_working_set: usize,
}

fn mem_of(raw: windows_sys::Win32::Foundation::HANDLE) -> Option<Mem> {
    // SAFETY: plain C struct.
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: open handle with query + read rights; the EX struct starts with the base one.
    let ok = unsafe { GetProcessMemoryInfo(raw, (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb) };
    (ok != 0).then_some(Mem {
        private: c.PrivateUsage,
        working_set: c.WorkingSetSize,
        peak_working_set: c.PeakWorkingSetSize,
    })
}

pub fn mem(handle: &OwnedHandle) -> Option<Mem> {
    mem_of(handle.as_raw_handle())
}

pub fn own_mem() -> Option<Mem> {
    // SAFETY: pseudo handle of this process.
    mem_of(unsafe { GetCurrentProcess() })
}

/// Waits up to `timeout` for the process to end; true if it did.
pub fn wait(handle: &OwnedHandle, timeout: Duration) -> bool {
    let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: open handle with SYNCHRONIZE.
    unsafe { WaitForSingleObject(handle.as_raw_handle(), ms) == WAIT_OBJECT_0 }
}

pub fn mb(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

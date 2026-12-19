//! A cheap snapshot of every running process, and the process tree of one root.
//!
//! The engine uses this to show what each session costs: [`snapshot`] lists all processes
//! once, [`tree`] picks a session's root and its descendants out of that list. Taking one
//! snapshot and querying it for many sessions is much cheaper than walking the system per
//! session.

use std::collections::{HashMap, HashSet, VecDeque};
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, OwnedHandle};

use navak_core::model::ProcessInfo;
use windows_sys::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemProcessInformation,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
use windows_sys::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;

use crate::Error;
use crate::handle::open_process;

/// Memory use of one process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessMemory {
    /// Physical memory in use (working set), in bytes.
    pub working_set_bytes: u64,
    /// Memory committed privately to the process (private bytes), in bytes.
    pub private_bytes: u64,
    /// Physical memory only this process uses, in bytes. `None` on Windows builds whose
    /// `K32GetProcessMemoryInfo` does not know `PROCESS_MEMORY_COUNTERS_EX2` (before the
    /// 2023 updates of Windows 10 22H2).
    pub private_working_set_bytes: Option<u64>,
}

/// One process in a [`Snapshot`], with what `tree` needs beyond [`ProcessInfo`].
#[derive(Debug, Clone)]
struct Entry {
    info: ProcessInfo,
    /// Creation time as a `FILETIME` tick count, or `None` for the Idle process.
    created: Option<u64>,
}

/// Every process that was running when [`snapshot`] was called.
///
/// Besides the public [`ProcessInfo`] of each process it keeps their creation times, which
/// [`Snapshot::tree`] needs to tell a real child from a process that merely reuses the PID of
/// a parent that has exited.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    entries: Vec<Entry>,
}

impl Snapshot {
    /// The processes, in the order the system listed them.
    pub fn processes(&self) -> impl ExactSizeIterator<Item = &ProcessInfo> {
        self.entries.iter().map(|entry| &entry.info)
    }

    /// Consumes the snapshot and returns its processes.
    pub fn into_processes(self) -> Vec<ProcessInfo> {
        self.entries.into_iter().map(|entry| entry.info).collect()
    }

    /// The process with id `pid`, if it was running.
    pub fn get(&self, pid: u32) -> Option<&ProcessInfo> {
        self.entries
            .iter()
            .find(|entry| entry.info.pid == pid)
            .map(|entry| &entry.info)
    }

    /// Creation time of the process with id `pid` as `FILETIME` ticks (100 ns since 1601),
    /// if it was running and has one.
    pub fn created(&self, pid: u32) -> Option<u64> {
        self.entries
            .iter()
            .find(|entry| entry.info.pid == pid)
            .and_then(|entry| entry.created)
    }

    /// Number of processes.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the snapshot holds no process.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `root_pid` and all its descendants, root first, then breadth-first.
    ///
    /// Returns an empty list if `root_pid` is not in the snapshot.
    ///
    /// Windows records only the parent's PID, and PIDs are reused. A process whose parent has
    /// exited may therefore name a PID that now belongs to an unrelated, younger process. A
    /// process counts as a child only if it was created after its parent. A process without a
    /// creation time (only the Idle process) is never anyone's child.
    pub fn tree(&self, root_pid: u32) -> Vec<ProcessInfo> {
        let Some(root) = self.entries.iter().position(|e| e.info.pid == root_pid) else {
            return Vec::new();
        };
        let mut children: HashMap<u32, Vec<usize>> = HashMap::new();
        for (index, entry) in self.entries.iter().enumerate() {
            children
                .entry(entry.info.parent_pid)
                .or_default()
                .push(index);
        }

        let mut seen = HashSet::from([root]);
        let mut queue = VecDeque::from([root]);
        let mut tree = Vec::new();
        while let Some(index) = queue.pop_front() {
            let parent = &self.entries[index];
            tree.push(parent.info.clone());
            let Some(candidates) = children.get(&parent.info.pid) else {
                continue;
            };
            for &child in candidates {
                // `seen` guards against cycles; with strict creation order they cannot
                // happen, but PID 0 names itself as its own parent.
                if is_child_of(&self.entries[child], parent) && seen.insert(child) {
                    queue.push_back(child);
                }
            }
        }
        tree
    }
}

impl Snapshot {
    /// [`Snapshot::tree`] of `root_pid`, but only if the process listed under
    /// that pid was created no later than `not_after`: the moment its pid was
    /// read from whoever started it. A younger process reuses the pid of one
    /// that has ended since, and is not counted as it.
    pub fn tree_created_by(
        &self,
        root_pid: u32,
        not_after: std::time::SystemTime,
    ) -> Vec<ProcessInfo> {
        let Some(root) = self.entries.iter().find(|e| e.info.pid == root_pid) else {
            return Vec::new();
        };
        match (root.created, filetime_ticks(not_after)) {
            (Some(created), Some(limit)) if created <= limit => self.tree(root_pid),
            _ => Vec::new(),
        }
    }
}

/// `time` as `FILETIME` ticks (100 ns since 1601), like process creation times.
fn filetime_ticks(time: std::time::SystemTime) -> Option<u64> {
    /// Ticks between 1601-01-01 and 1970-01-01.
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let since = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    let ticks = u64::try_from(since.as_nanos() / 100).ok()?;
    ticks.checked_add(UNIX_EPOCH_TICKS)
}

/// Whether `child` was created after `parent`, i.e. is not a PID-reuse impostor.
///
/// A parent without a creation time (the Idle process) accepts every child that has one; a
/// child without one is rejected, since nothing proves it is younger.
fn is_child_of(child: &Entry, parent: &Entry) -> bool {
    match (child.created, parent.created) {
        (Some(child), Some(parent)) => child > parent,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Lists every running process with its parent, executable name and memory.
///
/// One `NtQuerySystemInformation(SystemProcessInformation)` call returns all of it, for
/// every process including protected ones, without opening any process. That matters: on a
/// machine with security software hooking handle creation, opening each process costs about
/// 0.15 ms, so the ToolHelp + `OpenProcess` + `K32GetProcessMemoryInfo` route took
/// 80-150 ms for 600 processes, against 12-16 ms for this call. ToolHelp's own process
/// snapshot is built from this same call.
///
/// The parent PID and creation time live in fields the public header calls reserved. Their
/// layout has not changed since Windows NT, and unit tests compare them with ToolHelp and
/// `GetProcessTimes` so a change would fail the build's tests instead of passing silently.
///
/// # Errors
///
/// Returns [`Error::Os`] if the process list cannot be read.
pub fn snapshot() -> Result<Snapshot, Error> {
    let storage = query_process_information(INITIAL_QUERY_BYTES)?;
    let buffer = storage.bytes();
    let mut entries = Vec::with_capacity(512);
    let mut offset = 0_usize;
    while let Some(record) = buffer.get(offset..offset + size_of::<SYSTEM_PROCESS_INFORMATION>()) {
        // SAFETY: `record` is exactly `size_of::<SYSTEM_PROCESS_INFORMATION>()` initialised
        // bytes inside `buffer`, written by the kernel as such a record; the struct is plain
        // old data, and `read_unaligned` does not require the slice to be aligned.
        let info: SYSTEM_PROCESS_INFORMATION =
            unsafe { std::ptr::read_unaligned(record.as_ptr().cast()) };
        entries.push(Entry {
            info: ProcessInfo {
                // Process ids are `HANDLE`-typed in this struct but always fit in 32 bits.
                pid: info.UniqueProcessId as usize as u32,
                parent_pid: info.Reserved2 as usize as u32,
                name: image_name(buffer, &info.ImageName),
                working_set_bytes: info.WorkingSetSize as u64,
                // `PagefileUsage` is the process's private commit, the same number
                // `PROCESS_MEMORY_COUNTERS_EX::PrivateUsage` reports.
                private_bytes: info.PagefileUsage as u64,
                private_working_set_bytes: reserved_u64(&info, PRIVATE_WORKING_SET_OFFSET),
                cpu_time_ms: cpu_time_ms(&info),
                created_at: creation_ticks(&info),
            },
            created: creation_ticks(&info),
        });
        if info.NextEntryOffset == 0 {
            break;
        }
        offset += info.NextEntryOffset as usize;
    }
    Ok(Snapshot { entries })
}

/// The raw output of `NtQuerySystemInformation(SystemProcessInformation)`.
///
/// Kept in the allocation the kernel wrote into, because each record's `ImageName.Buffer`
/// is an absolute pointer into it; copying the bytes elsewhere would orphan those pointers.
struct ProcessBuffer {
    /// `u64` storage keeps the records 8-byte aligned, as the kernel expects.
    storage: Vec<u64>,
    /// Number of bytes the kernel filled.
    len: usize,
}

impl ProcessBuffer {
    fn bytes(&self) -> &[u8] {
        // SAFETY: reinterpreting initialised `u64`s as bytes is always valid, and `len` never
        // exceeds the allocation (see `query_process_information`).
        unsafe { std::slice::from_raw_parts(self.storage.as_ptr().cast::<u8>(), self.len) }
    }
}

/// First buffer size for the process query: the output is about 1 MB on a machine with
/// 600 processes, so one call usually suffices.
const INITIAL_QUERY_BYTES: usize = 1 << 20;

/// Runs `NtQuerySystemInformation(SystemProcessInformation)` into a buffer that fits,
/// starting at `initial_bytes` and growing when the kernel reports it too small.
fn query_process_information(initial_bytes: usize) -> Result<ProcessBuffer, Error> {
    let mut size = initial_bytes.max(size_of::<u64>());
    for _ in 0..QUERY_ATTEMPTS {
        let mut storage = vec![0_u64; size / size_of::<u64>()];
        let mut needed = 0_u32;
        let bytes = storage.len() * size_of::<u64>();
        // SAFETY: the buffer pointer and length describe `storage`, which lives across the
        // call; the kernel writes at most `bytes` bytes and the needed size into `needed`.
        // `bytes` is a few MB at most, so the cast cannot truncate.
        let status = unsafe {
            NtQuerySystemInformation(
                SystemProcessInformation,
                storage.as_mut_ptr().cast(),
                bytes as u32,
                &raw mut needed,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            // `needed` is a hint that is stale by the next call, so add headroom and at least
            // double, in case the kernel reports no size at all.
            size = (needed as usize + (256 << 10)).max(size * 2);
            continue;
        }
        if status < 0 {
            return Err(Error::Os {
                api: "NtQuerySystemInformation",
                // SAFETY: `RtlNtStatusToDosError` is a pure lookup on a status value.
                source: std::io::Error::from_raw_os_error(
                    unsafe { RtlNtStatusToDosError(status) } as i32
                ),
            });
        }
        return Ok(ProcessBuffer {
            storage,
            len: (needed as usize).min(bytes),
        });
    }
    Err(Error::Os {
        api: "NtQuerySystemInformation",
        source: std::io::Error::other("process list kept growing"),
    })
}

/// How often [`query_process_information`] retries when the buffer turns out too small.
const QUERY_ATTEMPTS: usize = 4;

/// Offset of `CreateTime` inside `Reserved1`: the struct's `CreateTime` is at byte 0x20 and
/// `Reserved1` starts at byte 0x08.
const CREATE_TIME_OFFSET: usize = 0x20 - 0x08;

/// Offset of `WorkingSetPrivateSize` inside `Reserved1`: the struct's field is at byte
/// 0x08, which is where `Reserved1` starts. Task Manager's "Memory (private working set)".
const PRIVATE_WORKING_SET_OFFSET: usize = 0;

/// Offset of `UserTime` inside `Reserved1` (byte 0x28 of the struct); `KernelTime`
/// follows at 0x30. Both count 100 ns ticks.
const USER_TIME_OFFSET: usize = 0x28 - 0x08;

/// Offset of `KernelTime` inside `Reserved1` (byte 0x30 of the struct).
const KERNEL_TIME_OFFSET: usize = 0x30 - 0x08;

/// 100 ns ticks per millisecond.
const TICKS_PER_MS: u64 = 10_000;

/// The little-endian `u64` at `offset` inside `Reserved1`, if it lies inside it.
fn reserved_u64(info: &SYSTEM_PROCESS_INFORMATION, offset: usize) -> Option<u64> {
    let raw = info.Reserved1.get(offset..offset + size_of::<u64>())?;
    Some(u64::from_le_bytes(raw.try_into().ok()?))
}

/// Creation time as `FILETIME` ticks, or `None` for the Idle process, which has none.
fn creation_ticks(info: &SYSTEM_PROCESS_INFORMATION) -> Option<u64> {
    reserved_u64(info, CREATE_TIME_OFFSET).filter(|&ticks| ticks != 0)
}

/// User and kernel time together, in milliseconds.
fn cpu_time_ms(info: &SYSTEM_PROCESS_INFORMATION) -> Option<u64> {
    let user = reserved_u64(info, USER_TIME_OFFSET)?;
    let kernel = reserved_u64(info, KERNEL_TIME_OFFSET)?;
    Some(user.saturating_add(kernel) / TICKS_PER_MS)
}

/// Decodes an image name whose `Buffer` points into `buffer`.
///
/// The Idle process has no name; it is reported as `[System Process]`, as ToolHelp does.
fn image_name(buffer: &[u8], name: &UNICODE_STRING) -> String {
    if name.Buffer.is_null() || name.Length == 0 {
        return IDLE_NAME.to_owned();
    }
    let start = (name.Buffer as usize).wrapping_sub(buffer.as_ptr() as usize);
    let Some(bytes) = buffer.get(start..start.saturating_add(usize::from(name.Length))) else {
        // The kernel always points into the returned buffer; anything else is ignored
        // rather than read.
        return String::new();
    };
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    String::from_utf16_lossy(&units)
}

/// Name ToolHelp gives the Idle process (PID 0).
const IDLE_NAME: &str = "[System Process]";

/// `root_pid` and all its descendants in `snapshot`, root first.
///
/// Shorthand for [`Snapshot::tree`]; see there for how PID reuse is handled.
pub fn tree(root_pid: u32, snapshot: &Snapshot) -> Vec<ProcessInfo> {
    snapshot.tree(root_pid)
}

/// Memory use of the process with id `pid`.
///
/// # Errors
///
/// Returns [`Error::Os`] if the process does not exist, cannot be opened, or cannot be queried.
pub fn memory_of(pid: u32) -> Result<ProcessMemory, Error> {
    let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid)?;
    query_memory(&process)
}

/// What [`terminate_if_created`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Terminated {
    /// The process was ended.
    Ended,
    /// A process runs under the pid, but it was created at another time: the pid was
    /// reused, and nothing was done.
    OtherProcess,
}

/// Ends the process `pid` only if it was created at `created` (`FILETIME` ticks, as
/// [`Snapshot::created`] reports). The creation time is read through the same handle the
/// process is ended with, so a pid reused between the check and the end cannot be hit.
///
/// # Errors
///
/// [`Error::Os`] if no such process runs, it cannot be opened, or ending it fails.
pub fn terminate_if_created(pid: u32, created: u64) -> Result<Terminated, Error> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, PROCESS_TERMINATE, TerminateProcess,
    };

    let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, pid)?;
    let mut times = [FILETIME::default(); 4];
    let [made, exited, kernel, user] = &mut times;
    // SAFETY: `process` is open with query access; the four out-pointers are live locals.
    let ok = unsafe { GetProcessTimes(process.as_raw_handle(), made, exited, kernel, user) };
    if ok == 0 {
        return Err(Error::last_os_error("GetProcessTimes"));
    }
    let ticks = (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime);
    if ticks != created {
        return Ok(Terminated::OtherProcess);
    }
    // SAFETY: `process` is open with `PROCESS_TERMINATE` and stays open for the call.
    let ok = unsafe { TerminateProcess(process.as_raw_handle(), 1) };
    if ok == 0 {
        return Err(Error::last_os_error("TerminateProcess"));
    }
    Ok(Terminated::Ended)
}

/// Id of the calling process.
pub fn current_pid() -> u32 {
    std::process::id()
}

/// Reads working set and private bytes through an open process handle.
fn query_memory(process: &OwnedHandle) -> Result<ProcessMemory, Error> {
    let mut extended = PROCESS_MEMORY_COUNTERS_EX2 {
        // The struct is under 100 bytes, so the cast cannot truncate.
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    // SAFETY: as below; `cb` equals the size of the live `PROCESS_MEMORY_COUNTERS_EX2`. A
    // Windows build that does not know this size fails the call and writes nothing useful.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            process.as_raw_handle(),
            (&raw mut extended).cast::<PROCESS_MEMORY_COUNTERS>(),
            extended.cb,
        )
    };
    if ok != 0 {
        return Ok(ProcessMemory {
            working_set_bytes: extended.WorkingSetSize as u64,
            private_bytes: extended.PrivateUsage as u64,
            private_working_set_bytes: Some(extended.PrivateWorkingSetSize as u64),
        });
    }
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        // The struct is under 100 bytes, so the cast cannot truncate.
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: `process` is open with `PROCESS_QUERY_LIMITED_INFORMATION`, which the call
    // accepts since Windows 7. The function takes a `PROCESS_MEMORY_COUNTERS` pointer but,
    // like the documented `PROCESS_MEMORY_COUNTERS_EX` usage, writes the extended struct when
    // `cb` says it is that large; `cb` equals the size of the live buffer.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            process.as_raw_handle(),
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
    };
    if ok == 0 {
        return Err(Error::last_os_error("K32GetProcessMemoryInfo"));
    }
    Ok(ProcessMemory {
        working_set_bytes: counters.WorkingSetSize as u64,
        private_bytes: counters.PrivateUsage as u64,
        private_working_set_bytes: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(pid: u32, parent_pid: u32, created: Option<u64>) -> Entry {
        Entry {
            info: ProcessInfo {
                pid,
                parent_pid,
                name: format!("p{pid}.exe"),
                working_set_bytes: 0,
                private_bytes: 0,
                private_working_set_bytes: None,
                cpu_time_ms: None,
                created_at: None,
            },
            created,
        }
    }

    fn pids(tree: &[ProcessInfo]) -> Vec<u32> {
        tree.iter().map(|p| p.pid).collect()
    }

    #[test]
    fn tree_should_list_root_first_then_descendants() {
        let snapshot = Snapshot {
            entries: vec![
                entry(30, 20, Some(3)),
                entry(10, 1, Some(1)),
                entry(99, 1, Some(1)),
                entry(20, 10, Some(2)),
                entry(21, 10, Some(2)),
            ],
        };

        assert_eq!(pids(&snapshot.tree(10)), [10, 20, 21, 30]);
    }

    #[test]
    fn tree_should_skip_older_process_naming_a_reused_pid_as_parent() {
        // 50 was created before the current owner of PID 10, so its real parent was an
        // earlier process that also had PID 10.
        let snapshot = Snapshot {
            entries: vec![
                entry(10, 1, Some(100)),
                entry(50, 10, Some(40)),
                entry(51, 10, Some(150)),
            ],
        };

        assert_eq!(pids(&snapshot.tree(10)), [10, 51]);
    }

    #[test]
    fn tree_should_skip_child_with_unknown_creation_time() {
        let snapshot = Snapshot {
            entries: vec![entry(10, 1, Some(100)), entry(50, 10, None)],
        };

        assert_eq!(pids(&snapshot.tree(10)), [10]);
    }

    #[test]
    fn tree_should_terminate_on_self_parented_process() {
        let snapshot = Snapshot {
            entries: vec![entry(0, 0, None), entry(4, 0, Some(1))],
        };

        assert_eq!(pids(&snapshot.tree(0)), [0, 4]);
    }

    #[test]
    fn tree_should_be_empty_for_unknown_root() {
        let snapshot = Snapshot {
            entries: vec![entry(10, 1, Some(1))],
        };

        assert!(snapshot.tree(77).is_empty());
    }

    /// The parent PID read from a reserved field must match what ToolHelp reports.
    #[test]
    fn snapshot_parent_pid_should_match_toolhelp() {
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        };

        let me = std::process::id();
        let snapshot = crate::handle::toolhelp_snapshot(TH32CS_SNAPPROCESS).expect("toolhelp");
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut toolhelp_parent = None;
        // SAFETY: open snapshot handle and a live entry with `dwSize` set.
        let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
        while more {
            if entry.th32ProcessID == me {
                toolhelp_parent = Some(entry.th32ParentProcessID);
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot.as_raw_handle(), &raw mut entry) } != 0;
        }

        let ours = super::snapshot().expect("snapshot");

        assert_eq!(ours.get(me).map(|p| p.parent_pid), toolhelp_parent);
    }

    /// The creation time read from a reserved field must match `GetProcessTimes`.
    #[test]
    fn snapshot_creation_time_should_match_get_process_times() {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

        let mut times = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut times;
        // SAFETY: the pseudo-handle is always valid; the four out-pointers are live.
        let ok = unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) };
        assert_ne!(ok, 0);
        let expected =
            (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime);

        let ours = super::snapshot().expect("snapshot");
        let me = ours
            .entries
            .iter()
            .find(|e| e.info.pid == std::process::id())
            .expect("current process listed");

        assert_eq!(me.created, Some(expected));
    }

    /// A child that lives for a minute unless the guard kills it first.
    struct Ping(std::process::Child);

    impl Ping {
        fn spawn() -> Self {
            let child = crate::spawn::command("ping")
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn ping");
            Self(child)
        }
    }

    /// A pid whose creation time differs (a reused pid) is left alone; the right one ends.
    #[test]
    fn terminate_if_created_should_refuse_another_creation_time_and_end_the_right_one() {
        let mut ping = Ping::spawn();
        let pid = ping.0.id();
        let created = snapshot().expect("snapshot").created(pid).expect("created");
        assert_eq!(
            terminate_if_created(pid, created + 1).expect("open"),
            Terminated::OtherProcess
        );
        assert!(ping.0.try_wait().expect("wait").is_none());
        assert_eq!(
            terminate_if_created(pid, created).expect("end"),
            Terminated::Ended
        );
        assert_eq!(ping.0.wait().expect("wait").code(), Some(1));
    }

    impl Drop for Ping {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// User plus kernel time of `pid` from `GetProcessTimes`, in milliseconds.
    fn process_times_ms(pid: u32) -> u64 {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetProcessTimes;

        let process = open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid).expect("open");
        let mut times = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut times;
        // SAFETY: the handle is open with query access; the four out-pointers are live.
        let ok = unsafe { GetProcessTimes(process.as_raw_handle(), created, exited, kernel, user) };
        assert_ne!(ok, 0);
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        (ticks(times[2]) + ticks(times[3])) / TICKS_PER_MS
    }

    /// Processor time read from the reserved fields must match `GetProcessTimes` of the
    /// same process: it lies between two readings taken around the snapshot.
    #[test]
    fn snapshot_cpu_time_should_match_get_process_times() {
        let ping = Ping::spawn();
        let pid = ping.0.id();
        // Processor time is accounted in clock ticks, so a test binary that has just started can
        // still read as zero: work until the first tick is charged, then compare.
        let started = std::time::Instant::now();
        while process_times_ms(std::process::id()) == 0
            && started.elapsed() < std::time::Duration::from_secs(10)
        {
            std::hint::black_box((0..10_000u64).sum::<u64>());
        }
        // The child may not have used any processor time yet.
        for pid in [std::process::id(), pid] {
            let before = process_times_ms(pid);
            let ours = super::snapshot().expect("snapshot");
            let after = process_times_ms(pid);

            let cpu = ours.get(pid).and_then(|p| p.cpu_time_ms).expect("cpu time");

            assert!(
                before <= cpu && cpu <= after,
                "{before} <= {cpu} <= {after}"
            );
        }
        assert!(process_times_ms(std::process::id()) > 0);
    }

    /// The private working set read from the reserved field must match
    /// `K32GetProcessMemoryInfo` for an idle child, within what an idle process drifts.
    #[test]
    fn snapshot_private_working_set_should_match_process_memory_info() {
        let ping = Ping::spawn();
        let pid = ping.0.id();
        // Let the child finish starting, so its memory stands still.
        std::thread::sleep(std::time::Duration::from_millis(500));

        let before = memory_of(pid).expect("memory before");
        let ours = super::snapshot().expect("snapshot");
        let after = memory_of(pid).expect("memory after");

        let listed = ours.get(pid).expect("child listed");
        let private = listed
            .private_working_set_bytes
            .expect("private working set");
        assert!(private > 0 && private <= listed.working_set_bytes);
        if let (Some(a), Some(b)) = (
            before.private_working_set_bytes,
            after.private_working_set_bytes,
        ) {
            const DRIFT: u64 = 256 << 10;
            assert!(
                a.min(b).saturating_sub(DRIFT) <= private && private <= a.max(b) + DRIFT,
                "{a} / {private} / {b}"
            );
        }
    }

    #[test]
    fn query_should_grow_a_too_small_buffer() {
        let buffer = query_process_information(64).expect("query with tiny first buffer");

        assert!(buffer.bytes().len() > size_of::<SYSTEM_PROCESS_INFORMATION>());
    }

    #[test]
    fn snapshot_should_name_current_executable() {
        let exe = std::env::current_exe().expect("current_exe");
        let file = exe
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .into_owned();

        let ours = super::snapshot().expect("snapshot");

        assert_eq!(
            ours.get(std::process::id()).map(|p| p.name.clone()),
            Some(file)
        );
    }
}

//! Peak memory of this process (Windows).

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn K32GetProcessMemoryInfo(
        process: isize,
        counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
}

/// Peak working set and peak private bytes (commit), in bytes.
pub fn peak() -> (u64, u64) {
    let mut c = ProcessMemoryCounters {
        cb: size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: the pseudo handle from GetCurrentProcess is always valid, and `c`
    // is a live, correctly sized PROCESS_MEMORY_COUNTERS whose size is passed.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    if ok == 0 {
        return (0, 0);
    }
    (c.peak_working_set_size as u64, c.peak_pagefile_usage as u64)
}

/// Total size of the files under `path` (a file or a directory).
pub fn disk_size(path: &std::path::Path) -> u64 {
    let Ok(md) = std::fs::metadata(path) else {
        return 0;
    };
    if md.is_file() {
        return md.len();
    }
    std::fs::read_dir(path).map_or(0, |rd| rd.flatten().map(|e| disk_size(&e.path())).sum())
}

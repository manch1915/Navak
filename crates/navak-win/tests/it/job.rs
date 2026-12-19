//! Real-process tests for `navak_win::Job`.
//!
//! Every spawned process is wrapped in a guard that kills it on drop, so a failing assertion
//! does not leave `ping.exe` running for a minute. Waits use `WaitForSingleObject` with a
//! deadline instead of fixed sleeps.

#![cfg(windows)]
// Shared helpers live outside `#[test]` functions, where clippy's test exemption does not
// reach; panicking there is still the right way to fail a test.
#![expect(
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use navak_win::Job;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

/// How long a killed process may take to actually exit. Generous because CI machines and this
/// one under build load can be slow; a passing run returns as soon as the process is gone.
const EXIT_DEADLINE: Duration = Duration::from_secs(10);

/// Kills and reaps the child when dropped, whatever the test outcome.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// An owned process handle opened by PID that terminates the process when dropped.
///
/// Holding the handle also pins the process object, so the PID cannot be reused for an
/// unrelated process while we wait on it.
struct ProcessGuard(HANDLE);

impl ProcessGuard {
    fn open(pid: u32) -> Self {
        // SAFETY: plain FFI call with a PID; failure is reported as a null handle.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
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
fn exits_within(process: &impl AsRawHandle, timeout: Duration) -> bool {
    let millis = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: the handle is borrowed from a live owner and has SYNCHRONIZE access.
    unsafe { WaitForSingleObject(process.as_raw_handle(), millis) == WAIT_OBJECT_0 }
}

fn spawn_ping() -> ChildGuard {
    let child = navak_win::spawn::command("ping")
        .args(["-n", "60", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ping");
    ChildGuard(child)
}

/// Finds a running `ping.exe` whose parent is `parent_pid`.
fn find_ping_child(parent_pid: u32) -> Option<u32> {
    // SAFETY: plain FFI call; the snapshot handle is checked and closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    assert!(
        snapshot != INVALID_HANDLE_VALUE,
        "CreateToolhelp32Snapshot failed: {}",
        std::io::Error::last_os_error()
    );
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    // SAFETY: `snapshot` is a valid snapshot handle and `entry` is a live struct with
    // `dwSize` set, as both functions require.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        if entry.th32ParentProcessID == parent_pid && name.eq_ignore_ascii_case("ping.exe") {
            found = Some(entry.th32ProcessID);
            break;
        }
        // SAFETY: same as for `Process32FirstW`.
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY: the snapshot handle is open and closed exactly once here.
    unsafe { CloseHandle(snapshot) };
    found
}

/// Polls the process list until `parent_pid` has a `ping.exe` child or the deadline passes.
fn wait_for_ping_child(parent_pid: u32) -> ProcessGuard {
    let deadline = Instant::now() + EXIT_DEADLINE;
    loop {
        if let Some(pid) = find_ping_child(parent_pid) {
            return ProcessGuard::open(pid);
        }
        assert!(
            Instant::now() < deadline,
            "no ping.exe child of {parent_pid} appeared"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Path of the `job_holder` example, which `cargo test` builds into `target/<profile>/examples`.
///
/// The test binary's own location depends on the cargo version: older layouts put it in
/// `target/<profile>/deps/`, newer ones deeper under `target/<profile>/build/<pkg>/<hash>/out/`.
/// Walking up the ancestors finds the profile directory in both.
fn job_holder_path() -> PathBuf {
    example_path("job_holder")
}

/// Path of a built example; see [`job_holder_path`] for why it walks up the ancestors.
fn example_path(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    let file = format!("{name}.exe");
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join("examples").join(&file))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "examples/{file} not found above {}; run through `cargo test`, \
                 which builds examples",
                exe.display()
            )
        })
}

#[test]
fn drop_should_kill_assigned_process() {
    let job = Job::new().expect("create job");
    let ping = spawn_ping();
    job.assign(&ping.0).expect("assign ping");

    drop(job);

    assert!(exits_within(&ping.0, EXIT_DEADLINE));
}

#[test]
fn assign_pid_should_put_process_into_job() {
    let job = Job::new().expect("create job");
    let ping = spawn_ping();
    job.assign_pid(ping.0.id()).expect("assign ping by pid");

    drop(job);

    assert!(exits_within(&ping.0, EXIT_DEADLINE));
}

#[test]
fn assign_pid_should_fail_for_unopenable_pid() {
    let job = Job::new().expect("create job");

    // PID 0 is the System Idle Process, which `OpenProcess` always refuses. A reaped child's
    // PID is not used here: it may already belong to an unrelated process, which dropping the
    // job would then kill.
    let result = job.assign_pid(0);

    assert!(result.is_err());
}

#[test]
fn terminate_should_kill_assigned_process() {
    let job = Job::new().expect("create job");
    let ping = spawn_ping();
    job.assign(&ping.0).expect("assign ping");

    job.terminate(1).expect("terminate job");

    assert!(exits_within(&ping.0, EXIT_DEADLINE));
}

/// A terminated job is not reused: Windows refuses `AssignProcessToJobObject` with
/// "Access is denied" for a while after `TerminateJobObject`, even once the job counts no
/// active process, and longer when a console host was in the job (no console, as in CI).
/// Every start therefore takes a new job, as sessions and MCP servers do; this checks that
/// the new one holds its process after the old one was terminated.
#[test]
fn a_new_job_after_a_terminated_one_should_hold_its_process() {
    let job = Job::new().expect("create job");
    let first = spawn_ping();
    job.assign(&first.0).expect("assign first ping");
    job.terminate(1).expect("terminate job");
    assert!(exits_within(&first.0, EXIT_DEADLINE));

    let next = Job::new().expect("create the next job");
    let second = spawn_ping();
    next.assign(&second.0).expect("assign second ping");
    // Closing the job must kill the second process, proving it really joined the job.
    drop(next);

    assert!(exits_within(&second.0, EXIT_DEADLINE));
}

/// User plus kernel time of a process, in milliseconds, from `GetProcessTimes`.
fn process_times_ms(process: &impl AsRawHandle) -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;

    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the handle is borrowed from a live owner (the child, not reaped yet) and the
    // four out-pointers are live.
    let ok = unsafe { GetProcessTimes(process.as_raw_handle(), created, exited, kernel, user) };
    assert_ne!(
        ok,
        0,
        "GetProcessTimes: {}",
        std::io::Error::last_os_error()
    );
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (ticks(times[2]) + ticks(times[3])) / 10_000
}

#[test]
fn accounting_should_keep_the_processor_time_of_processes_that_exited() {
    let job = Job::new().expect("create job");
    let fresh = job.accounting().expect("accounting of an empty job");
    // `cmd` counts in a busy loop, then exits: a process that used processor time and is
    // gone by the time the job is asked.
    let mut busy = ChildGuard(
        navak_win::spawn::command("cmd")
            .args(["/d", "/c", "set /p _= & for /L %i in (1,1,300000) do @rem"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn cmd"),
    );
    job.assign(&busy.0).expect("assign cmd");
    // Whether the job counts time from before the assignment is not promised; the loop
    // runs only after it.
    let before_assignment = process_times_ms(&busy.0);
    let running = job.accounting().expect("accounting while it runs");
    let mut stdin = busy.0.stdin.take().expect("cmd stdin");
    stdin.write_all(b"go\r\n").expect("release cmd");
    drop(stdin);
    assert!(exits_within(&busy.0, EXIT_DEADLINE), "the loop did not end");
    let own_time = process_times_ms(&busy.0);

    // Without a console of its own (as in CI) `cmd` got a console host in the job, which
    // outlives it briefly: the job is done when it counts no active process.
    let deadline = Instant::now() + EXIT_DEADLINE;
    let mut done = job.accounting().expect("accounting after exit");
    while done.active_processes > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
        done = job.accounting().expect("accounting after exit");
    }

    assert_eq!((fresh.active_processes, fresh.total_processes), (0, 0));
    assert!(running.active_processes >= 1, "{running:?}");
    assert_eq!(done.active_processes, 0, "{done:?}");
    assert!(done.total_processes >= 1, "{done:?}");
    // The job may also have held a console host for `cmd`, so at least its own time.
    let loop_time = own_time - before_assignment;
    assert!(loop_time > 0, "the loop used no processor time");
    assert!(done.cpu_time_ms() >= loop_time, "{done:?} < {loop_time} ms");
}

#[test]
fn drop_should_kill_grandchild_process() {
    let job = Job::new().expect("create job");
    // `set /p` blocks cmd on stdin, so ping is started only after cmd is in the job.
    // Otherwise ping could be created before the assignment and escape the job.
    let mut cmd = ChildGuard(
        navak_win::spawn::command("cmd")
            .args(["/d", "/c", "set /p _= & ping -n 60 127.0.0.1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn cmd"),
    );
    job.assign(&cmd.0).expect("assign cmd");
    let mut stdin = cmd.0.stdin.take().expect("cmd stdin");
    stdin.write_all(b"go\r\n").expect("release cmd");
    drop(stdin);
    let grandchild = wait_for_ping_child(cmd.0.id());

    drop(job);

    assert!(exits_within(&grandchild, EXIT_DEADLINE));
}

#[test]
fn owner_death_should_kill_assigned_process() {
    let mut holder = ChildGuard(
        navak_win::spawn::command(job_holder_path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn job_holder"),
    );
    let stdout = holder.0.stdout.take().expect("job_holder stdout");
    let mut line = String::new();
    BufReader::new(stdout)
        .read_line(&mut line)
        .expect("read ping pid");
    let ping_pid: u32 = line.trim().parse().expect("ping pid is a number");
    let ping = ProcessGuard::open(ping_pid);

    // TerminateProcess: the holder runs no destructors, so only the kernel closing its
    // handles can kill the ping.
    holder.0.kill().expect("kill job_holder");
    holder.0.wait().expect("reap job_holder");

    assert!(exits_within(&ping, EXIT_DEADLINE));
}

#[test]
fn assign_current_process_should_cover_children_and_allow_nested_child_job() {
    // The helper joins an outer job itself; the test runner must not, see `nested_jobs.rs`.
    // Killing the helper (the guard does on failure) closes the outer job and takes ping too.
    let mut helper = ChildGuard(
        navak_win::spawn::command(example_path("nested_jobs"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn nested_jobs"),
    );
    let mut stdin = helper.0.stdin.take().expect("helper stdin");
    let mut stdout = BufReader::new(helper.0.stdout.take().expect("helper stdout"));
    let mut line = String::new();
    stdout.read_line(&mut line).expect("read ping report");
    let report: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(report.len(), 3, "unexpected report {line:?}");
    let ping_pid: u32 = report[0].parse().expect("ping pid is a number");
    let ping = ProcessGuard::open(ping_pid);
    // Born inside the outer job because its parent was already in it, then also put into
    // the inner one.
    assert_eq!(report[1..], ["true", "true"], "ping job membership");

    stdin
        .write_all(b"terminate\n")
        .expect("ask helper to terminate inner job");
    line.clear();
    stdout.read_line(&mut line).expect("read child-exited");
    assert_eq!(line.trim(), "child-exited");
    assert!(
        exits_within(&ping, EXIT_DEADLINE),
        "ping survived the inner job"
    );
    assert!(
        helper.0.try_wait().expect("query helper").is_none(),
        "terminating the inner job killed the outer process"
    );

    stdin.write_all(b"exit\n").expect("ask helper to exit");
    drop(stdin);
    let status = helper.0.wait().expect("reap helper");
    assert!(status.success(), "helper failed: {status}");
}

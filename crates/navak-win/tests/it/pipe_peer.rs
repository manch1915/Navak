//! Real-pipe tests for `navak_win::pipe_peer`: the client of a pipe is found by its process,
//! and a client started inside a job is told apart from one outside it.

#![cfg(windows)]
#![expect(
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use navak_win::Job;
use navak_win::pipe_peer::{
    AgentJobs, InstallDirs, PeerClass, UnknownPeer, agent_jobs, job_of_pipe_client, new_agent_job,
    pipe_client_pid,
};
use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};

/// Kills and reaps the child when dropped, whatever the test outcome.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A pipe name no other test run uses.
fn unique_pipe_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        r"\\.\pipe\navak-win-peer-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Creates the server end of a local byte pipe, one instance.
fn create_server(name: &str) -> OwnedHandle {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 name that outlives the call; the security
    // attributes pointer may be null (default descriptor, not inheritable).
    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(
        handle,
        INVALID_HANDLE_VALUE,
        "CreateNamedPipeW failed: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: the handle is valid, fresh and owned by nobody else.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

/// Completes the connection of a client that has already opened the pipe.
fn accept_connected(server: &OwnedHandle) {
    // SAFETY: `server` is an open pipe server handle; the overlapped pointer may be null for
    // a synchronous handle. A client that is already connected makes the call fail at once
    // with `ERROR_PIPE_CONNECTED`, which is success here.
    let ok = unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) };
    // SAFETY: plain FFI call reading the thread's last error right after the failing call.
    let error = unsafe { GetLastError() };
    assert!(
        ok != 0 || error == ERROR_PIPE_CONNECTED,
        "ConnectNamedPipe failed: {error}"
    );
}

/// Path of a built example; walks up from the test binary to the profile directory.
fn example_path(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    let file = format!("{name}.exe");
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join("examples").join(&file))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("examples/{file} not found above {}", exe.display()))
}

/// The build profile folder, which holds the examples: it stands for the install folder.
fn profile_dir() -> PathBuf {
    example_path("pipe_client")
        .parent()
        .and_then(Path::parent)
        .expect("profile folder")
        .to_path_buf()
}

/// Starts the `pipe_client` helper, waiting for the word to connect to `pipe`.
fn start_helper(pipe: &str) -> (ChildGuard, ChildStdin, BufReader<ChildStdout>) {
    start_helper_from(&example_path("pipe_client"), pipe)
}

/// [`start_helper`] for a copy of the helper at `exe`.
fn start_helper_from(exe: &Path, pipe: &str) -> (ChildGuard, ChildStdin, BufReader<ChildStdout>) {
    let mut child = navak_win::spawn::command(exe)
        .arg(pipe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start pipe_client");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = BufReader::new(child.stdout.take().expect("stdout"));
    (ChildGuard(child), stdin, stdout)
}

/// Tells the helper to connect and waits until it says it has.
fn connect_helper(stdin: &mut ChildStdin, stdout: &mut BufReader<ChildStdout>) {
    writeln!(stdin, "go").expect("write gate");
    stdin.flush().expect("flush gate");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("read helper");
    assert_eq!(line.trim(), "connected", "helper did not connect");
}

#[test]
fn a_client_in_this_process_should_be_this_process_and_outside_a_fresh_job() {
    let name = unique_pipe_name();
    let server = create_server(&name);
    let _client = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&name)
        .expect("open client end");
    accept_connected(&server);
    let job = Job::new().expect("job");

    let pid = pipe_client_pid(&server).expect("client pid");
    let class = job_of_pipe_client(&server, SystemTime::now(), [("fresh", &job)]);

    assert_eq!(pid, std::process::id());
    assert_eq!(class, PeerClass::Outside);
}

#[test]
fn a_client_started_inside_a_job_should_be_found_in_that_job_only() {
    let name = unique_pipe_name();
    let server = create_server(&name);
    let session = Job::new().expect("session job");
    let other = Job::new().expect("other job");
    let (mut helper, mut stdin, mut stdout) = start_helper(&name);
    session.assign(&helper.0).expect("assign helper");
    connect_helper(&mut stdin, &mut stdout);
    accept_connected(&server);
    let connected_at = SystemTime::now();

    let pid = pipe_client_pid(&server).expect("client pid");
    let in_session = job_of_pipe_client(
        &server,
        connected_at,
        [("other", &other), ("session", &session)],
    );
    let in_other_only = job_of_pipe_client(&server, connected_at, [("other", &other)]);

    assert_eq!(pid, helper.0.id());
    assert_eq!(in_session, PeerClass::Inside("session"));
    assert_eq!(in_other_only, PeerClass::Outside);

    // A client that has died since connecting is never placed outside the jobs.
    helper.0.kill().expect("kill helper");
    helper.0.wait().expect("reap helper");
    let after_exit = job_of_pipe_client(&server, connected_at, [("other", &other)]);
    assert_eq!(after_exit, PeerClass::Unknown(UnknownPeer::Exited));

    drop(stdin);
    drop(helper);
    let after_release = job_of_pipe_client(&server, connected_at, [("other", &other)]);
    assert!(
        matches!(after_release, PeerClass::Unknown(_)),
        "a released client was placed: {after_release:?}"
    );
}

#[test]
fn a_client_in_a_session_job_nested_in_another_agent_job_should_belong_to_the_session() {
    let name = unique_pipe_name();
    let server = create_server(&name);
    let jobs = AgentJobs::new();
    // Registered before the session's job, so only the ordering by session puts it first.
    let outer = Arc::new(Job::new().expect("outer job"));
    let session = Arc::new(Job::new().expect("session job"));
    jobs.register(None, &outer);
    jobs.register(Some("s1"), &session);
    let (helper, mut stdin, mut stdout) = start_helper(&name);
    outer.assign(&helper.0).expect("assign to the outer job");
    session
        .assign(&helper.0)
        .expect("assign to the nested session job");
    connect_helper(&mut stdin, &mut stdout);
    accept_connected(&server);

    let class = jobs.classify_client(
        &server,
        SystemTime::now(),
        &InstallDirs::new([profile_dir()]),
    );

    assert_eq!(class, PeerClass::Inside(Some("s1".to_owned())));
    drop(stdin);
}

#[test]
fn a_program_of_the_install_folder_outside_the_jobs_should_be_outside() {
    let name = unique_pipe_name();
    let server = create_server(&name);
    let jobs = AgentJobs::new();
    let listed = Arc::new(Job::new().expect("listed job"));
    jobs.register(Some("s1"), &listed);
    let (helper, mut stdin, mut stdout) = start_helper(&name);
    connect_helper(&mut stdin, &mut stdout);
    accept_connected(&server);
    let connected_at = SystemTime::now();
    let elsewhere = tempfile::tempdir().expect("temp dir");

    let trusted = jobs.classify_client(&server, connected_at, &InstallDirs::new([profile_dir()]));
    let untrusted = jobs.classify_client(
        &server,
        connected_at,
        &InstallDirs::new([elsewhere.path().to_path_buf()]),
    );

    assert_eq!(trusted, PeerClass::Outside);
    assert_eq!(untrusted, PeerClass::Unknown(UnknownPeer::ForeignProgram));
    drop(stdin);
    drop(helper);
}

#[test]
fn a_copy_of_the_program_in_another_folder_should_be_a_foreign_program() {
    let name = unique_pipe_name();
    let server = create_server(&name);
    let elsewhere = tempfile::tempdir().expect("temp dir");
    let copy = elsewhere.path().join("navak.exe");
    std::fs::copy(example_path("pipe_client"), &copy).expect("copy helper");
    let (helper, mut stdin, mut stdout) = start_helper_from(&copy, &name);
    connect_helper(&mut stdin, &mut stdout);
    accept_connected(&server);

    let class = AgentJobs::new().classify_client(
        &server,
        SystemTime::now(),
        &InstallDirs::new([profile_dir()]),
    );

    assert_eq!(class, PeerClass::Unknown(UnknownPeer::ForeignProgram));
    drop(stdin);
    drop(helper);
}

#[test]
fn a_client_in_a_new_agent_job_should_belong_to_its_session_whatever_its_program() {
    let name = unique_pipe_name();
    let server = create_server(&name);
    let job = new_agent_job(Some("s-agent-job")).expect("agent job");
    let (helper, mut stdin, mut stdout) = start_helper(&name);
    job.assign(&helper.0).expect("assign helper");
    connect_helper(&mut stdin, &mut stdout);
    accept_connected(&server);

    let class = agent_jobs().classify_client(
        &server,
        SystemTime::now(),
        &InstallDirs::new([profile_dir()]),
    );

    assert_eq!(class, PeerClass::Inside(Some("s-agent-job".to_owned())));
    drop(stdin);
    drop(helper);
    drop(job);
}

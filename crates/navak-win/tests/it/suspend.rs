//! Real-process tests for starting a child suspended and resuming it inside a job.

#![cfg(windows)]

use crate::common;

use std::os::windows::process::CommandExt;
use std::process::Stdio;
use std::time::Duration;

use common::{ChildGuard, DEADLINE, descendants_named, exits_within, wait_for_descendant};
use navak_win::{CREATE_SUSPENDED, Error, Job, resume_process};

/// How long a suspended `cmd` gets to prove it runs nothing. A running `cmd` starts `ping`
/// within tens of milliseconds, so half a second is a wide margin.
const SUSPENDED_GRACE: Duration = Duration::from_millis(500);

#[test]
fn suspended_child_should_start_grandchild_inside_job_only_after_resume() {
    let cmd = ChildGuard(
        navak_win::spawn::command("cmd")
            .args(["/d", "/c", "ping -n 60 127.0.0.1"])
            .creation_flags(navak_win::spawn::no_window_flags(CREATE_SUSPENDED))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn suspended cmd"),
    );
    let cmd_pid = cmd.0.id();

    std::thread::sleep(SUSPENDED_GRACE);
    assert!(
        descendants_named(cmd_pid, "ping.exe").is_empty(),
        "cmd ran before resume"
    );

    let job = Job::new().expect("create job");
    job.assign(&cmd.0).expect("assign suspended cmd");
    resume_process(cmd_pid).expect("resume cmd");
    let ping = wait_for_descendant(cmd_pid, "ping.exe");
    assert!(
        job.contains(&ping).expect("query ping job"),
        "ping escaped the job"
    );

    job.terminate(1).expect("terminate job");

    assert!(exits_within(&ping, DEADLINE));
}

#[test]
fn resume_process_should_fail_for_missing_process() {
    // Process ids are multiples of four, so an odd id never names a process.
    let result = resume_process(u32::MAX - 2);

    assert!(matches!(result, Err(Error::NoThreads { .. })));
}

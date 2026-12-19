//! Real-process tests for `navak_win::process`.

#![cfg(windows)]

use crate::common;

use std::process::Stdio;
use std::time::Instant;

use common::{ChildGuard, wait_for_descendant};
use navak_win::process::{current_pid, memory_of, snapshot, tree};

#[test]
fn snapshot_should_include_current_process_with_memory() {
    let snapshot = snapshot().expect("snapshot");

    let me = snapshot.get(current_pid()).expect("current process listed");

    assert!(me.name.to_ascii_lowercase().ends_with(".exe"), "{me:?}");
    assert!(me.working_set_bytes > 0 && me.private_bytes > 0, "{me:?}");
}

#[test]
fn snapshot_should_be_cheap() {
    // Warm-up, so the measured call does not pay for first-use page faults.
    snapshot().expect("warm-up snapshot");
    let started = Instant::now();
    let snapshot = snapshot().expect("snapshot");
    let elapsed = started.elapsed();
    println!("snapshot of {} processes took {elapsed:?}", snapshot.len());

    // The budget is tens of ms (about 15 ms measured for 630 processes); the bound is loose
    // so a loaded CI machine does not flake.
    assert!(elapsed.as_millis() < 250, "{elapsed:?}");
}

#[test]
fn tree_should_list_child_and_grandchild_root_first() {
    let cmd = ChildGuard(
        navak_win::spawn::command("cmd")
            .args(["/d", "/c", "ping -n 60 127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn cmd"),
    );
    // Kept alive so ping is killed even if the assertion fails; cmd's guard does not reach it.
    let _ping = wait_for_descendant(cmd.0.id(), "ping.exe");
    let snapshot = snapshot().expect("snapshot");

    let names: Vec<String> = tree(cmd.0.id(), &snapshot)
        .into_iter()
        .map(|p| p.name.to_ascii_lowercase())
        // A console program started without a console window gets a console host of its
        // own, as a child; it is part of the tree but not what this checks.
        .filter(|name| name != "conhost.exe")
        .collect();

    assert_eq!(names, ["cmd.exe", "ping.exe"]);
}

#[test]
fn tree_of_current_process_should_start_with_it() {
    let snapshot = snapshot().expect("snapshot");

    let tree = tree(current_pid(), &snapshot);

    assert_eq!(tree.first().map(|p| p.pid), Some(current_pid()));
}

#[test]
fn memory_of_should_report_current_process() {
    let memory = memory_of(current_pid()).expect("memory of current process");

    assert!(
        memory.working_set_bytes > 0 && memory.private_bytes > 0,
        "{memory:?}"
    );
}

#[test]
fn memory_of_should_fail_for_missing_process() {
    // Process ids are multiples of four, so an odd id never names a process.
    assert!(memory_of(u32::MAX - 2).is_err());
}

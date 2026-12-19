//! Real-process tests for `navak_win::spawn_detached`, through the `detach_parent` example.

#![cfg(windows)]
#![expect(
    clippy::expect_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use common::{ChildGuard, ProcessGuard, exits_within};

/// Path of a built example; walks up because the test binary's depth depends on cargo's layout.
fn example_path(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    let file = format!("{name}.exe");
    exe.ancestors()
        .skip(1)
        .map(|dir| dir.join("examples").join(&file))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("examples/{file} not found; run through `cargo test`"))
}

#[test]
fn a_detached_child_should_survive_its_parent_being_killed() {
    let mut parent = ChildGuard(
        navak_win::spawn::command(example_path("detach_parent"))
            .arg("wait")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn detach_parent"),
    );
    let mut line = String::new();
    BufReader::new(parent.0.stdout.take().expect("stdout"))
        .read_line(&mut line)
        .expect("read the child pid");
    let child = ProcessGuard::open(line.trim().parse().expect("a pid"));

    parent.0.kill().expect("kill the parent");
    parent.0.wait().expect("reap the parent");

    assert!(
        !exits_within(&child, Duration::from_secs(1)),
        "the detached child died with its parent"
    );
}

/// The regression behind this function: a child started with inherited handles keeps the
/// parent's stdout pipe open, so a reader of the parent's output hangs until the child exits.
#[test]
fn a_parent_whose_stdout_is_a_pipe_should_finish_while_its_detached_child_runs() {
    let started = Instant::now();
    let output = navak_win::spawn::command(example_path("detach_parent"))
        .arg("exit")
        .stderr(Stdio::null())
        .output()
        .expect("run detach_parent");
    let took = started.elapsed();
    let text = String::from_utf8_lossy(&output.stdout);
    let child = ProcessGuard::open(text.trim().parse().expect("a pid"));

    assert!(output.status.success(), "detach_parent failed: {text}");
    assert!(
        took < Duration::from_secs(10),
        "reading the parent's output took {took:?}"
    );
    assert!(
        !exits_within(&child, Duration::from_millis(200)),
        "the detached child should still run"
    );
}

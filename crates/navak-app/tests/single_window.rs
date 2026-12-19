//! End-to-end: one window per engine pipe.
//!
//! Real `navak-app` processes, each with a home and a pipe of its own, so the
//! owner's window is never asked to show itself. A second start on the same
//! pipe must leave without a window and the first window must take the
//! request the icon would have written; a window on another pipe must run
//! next to it. No engine is needed: the windows run with `--no-engine-start`
//! and `--no-focus`, so none takes focus from whoever works at this machine.
//!
//! What a window took is read from its `WINDOW_REQUEST <origin> <kind>` lines.

#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking"
)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Upper bound for a window to show its first frame; a debug build is slow
/// while other tests build or run.
const WINDOW_WAIT: Duration = Duration::from_secs(90);

/// Upper bound for a second start to give way.
const SECOND_EXIT: Duration = Duration::from_secs(30);

/// What `stderr` of the window says when no window can be opened here.
const NO_WINDOW: &str = "failed to open the window";

fn window_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_navak-app"))
}

fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{}-{nanos}", std::process::id())
}

/// One installation: a home with the icon switched off and a pipe.
struct Install {
    home: tempfile::TempDir,
    pipe: String,
}

impl Install {
    fn new(name: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(home.path().join("data")).unwrap();
        std::fs::write(
            config.join("config.toml"),
            "schema_version = 4\n[tray]\nenabled = false\n[search]\nenabled = false\n",
        )
        .unwrap();
        Self {
            home,
            pipe: format!(r"\\.\pipe\navak-test-single-{name}-{}", unique()),
        }
    }

    fn request_file(&self) -> PathBuf {
        self.home
            .path()
            .join("data")
            .join(navak_app::window_request::request_file_name(&self.pipe))
    }
}

/// A started window and the files its output goes to.
struct Window {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl Window {
    fn start(install: &Install, name: &str) -> Self {
        let stdout = install.home.path().join(format!("{name}-stdout.txt"));
        let stderr = install.home.path().join(format!("{name}-stderr.txt"));
        let mut command: Command = navak_win::spawn::command(window_exe());
        command
            .args(["--no-focus", "--offscreen", "--no-engine-start"])
            .current_dir(install.home.path())
            .stdin(Stdio::null())
            .stdout(File::create(&stdout).unwrap())
            .stderr(File::create(&stderr).unwrap())
            .env("NAVAK_HOME", install.home.path())
            .env(navak_ipc::PIPE_ENV, &install.pipe)
            .env(
                "NAVAK_SECRET_PREFIX",
                format!("NavakTest/single-{}/", unique()),
            );
        Self {
            child: command.spawn().unwrap(),
            stdout,
            stderr,
        }
    }

    fn output(&self) -> String {
        std::fs::read_to_string(&self.stdout).unwrap_or_default()
    }

    fn errors(&self) -> String {
        std::fs::read_to_string(&self.stderr).unwrap_or_default()
    }

    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Waits until the window printed `line`. `false` when no window can be
    /// opened on this machine (no interactive desktop): the test then skips.
    fn wait_for(&mut self, line: &str) -> bool {
        let deadline = Instant::now() + WINDOW_WAIT;
        loop {
            if self.output().lines().any(|seen| seen.trim() == line) {
                return true;
            }
            if let Some(status) = self.child.try_wait().unwrap() {
                let errors = self.errors();
                if errors.contains(NO_WINDOW) {
                    eprintln!("SKIPPED: no window can be opened here: {errors}");
                    return false;
                }
                panic!("the window exited with {status} before printing {line:?}: {errors}");
            }
            assert!(
                Instant::now() < deadline,
                "the window did not print {line:?} within {WINDOW_WAIT:?}; stdout: {}; stderr: {}",
                self.output(),
                self.errors()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_until(what: &str, limit: Duration, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !check() {
        assert!(
            Instant::now() < deadline,
            "timed out after {limit:?} waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn exists(path: &Path) -> bool {
    path.exists()
}

#[test]
fn a_second_start_should_raise_the_first_window_and_another_pipe_should_get_its_own() {
    let install = Install::new("a");
    let mut first = Window::start(&install, "first");
    if !first.wait_for("WINDOW_REQUEST start open") {
        return;
    }
    assert!(
        navak_win::single_instance::is_window_running(&install.pipe).unwrap(),
        "the first window holds no claim on its pipe"
    );

    // What the icon does before it asks: one line in the data folder.
    let request = install.request_file();
    std::fs::write(&request, "session 0f1e2d3c-aaaa-4bbb-8ccc-123456789abc\n").unwrap();
    let mut second = Window::start(&install, "second");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = second.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            started.elapsed() < SECOND_EXIT,
            "the second start is still running after {SECOND_EXIT:?}: it opened a window of its own"
        );
        std::thread::sleep(Duration::from_millis(20));
    };

    assert!(
        status.success(),
        "the second start exited with {status}: {}",
        second.errors()
    );
    assert!(
        !second.output().contains("WINDOW_REQUEST"),
        "the second start opened a window: {}",
        second.output()
    );
    first.wait_for("WINDOW_REQUEST show session");
    wait_until("the request file to be taken", WINDOW_WAIT, || {
        !exists(&request)
    });
    assert!(
        !first.output().contains("0f1e2d3c"),
        "the window printed the session id"
    );
    assert!(first.running(), "the first window exited");

    // Another pipe is another engine: its window runs next to the first.
    let other = Install::new("b");
    let mut beside = Window::start(&other, "beside");
    if !beside.wait_for("WINDOW_REQUEST start open") {
        return;
    }
    assert!(first.running() && beside.running());
    assert!(navak_win::single_instance::is_window_running(&other.pipe).unwrap());
    assert_eq!(
        first
            .output()
            .lines()
            .filter(|line| line.starts_with("WINDOW_REQUEST"))
            .filter(|line| !line.starts_with("WINDOW_REQUEST file "))
            .count(),
        2,
        "the first window took a request meant for the other pipe: {}",
        first.output()
    );
}

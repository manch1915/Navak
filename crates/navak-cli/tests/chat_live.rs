//! Live test: when the `navak` process itself dies, the agent tree dies with it.
//!
//! Ignored because it drives the real `claude` CLI and spends a little of the
//! subscription; `just live` runs it with the other ignored tests.
//!
//! `navak chat` is killed with `TerminateProcess`, so no destructor and no
//! shutdown path runs. Only the kernel closing the job handle can take
//! `claude`, its shell and `ping` down, which is exactly what is checked.

#![cfg(windows)]

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long the agent may take to start the tool call.
const TOOL_DEADLINE: Duration = Duration::from_secs(120);
/// How long the started tool call may take to reach `ping.exe`.
const PING_DEADLINE: Duration = Duration::from_secs(30);
/// How long killed processes may take to disappear.
const EXIT_DEADLINE: Duration = Duration::from_secs(10);

const LONG_PING: &str = "Use the Bash tool to run exactly: ping -n 40 127.0.0.1  \
                         Do not do anything else first.";

/// A process identity that survives PID reuse: PID plus creation time in
/// .NET ticks.
type ProcessKey = (u32, u64);

struct ProcessInfo {
    parent: u32,
    created: u64,
    name: String,
}

/// Every process with its parent, creation time and image name.
fn process_table() -> HashMap<u32, ProcessInfo> {
    let output = navak_win::spawn::command("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId) $($_.CreationDate.Ticks) $($_.Name)\" }",
        ])
        .output()
        .unwrap_or_else(|err| panic!("powershell failed to start: {err}"));
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, ' ');
            let pid = parts.next()?.parse().ok()?;
            let parent = parts.next()?.parse().ok()?;
            let created = parts.next()?.parse().ok()?;
            let name = parts.next()?.trim().to_owned();
            Some((
                pid,
                ProcessInfo {
                    parent,
                    created,
                    name,
                },
            ))
        })
        .collect()
}

/// `pid` and its descendants (each created after its parent), with names.
fn process_tree(pid: u32) -> Vec<(ProcessKey, String)> {
    let table = process_table();
    let Some(root) = table.get(&pid) else {
        panic!("process {pid} is not running");
    };
    let mut tree = vec![((pid, root.created), root.name.clone())];
    let mut seen = BTreeSet::from([pid]);
    let mut stack = vec![(pid, root.created)];
    while let Some((parent, parent_created)) = stack.pop() {
        for (&child, info) in &table {
            if info.parent == parent && info.created >= parent_created && seen.insert(child) {
                tree.push(((child, info.created), info.name.clone()));
                stack.push((child, info.created));
            }
        }
    }
    tree
}

/// The captured processes that are still running.
fn still_running(keys: &[ProcessKey]) -> Vec<ProcessKey> {
    let table = process_table();
    keys.iter()
        .copied()
        .filter(|(pid, created)| table.get(pid).is_some_and(|info| info.created == *created))
        .collect()
}

/// Kills and reaps `navak` when dropped, whatever the test outcome.
struct NavakGuard(Child);

impl Drop for NavakGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Force-kills whatever is left of a captured tree when dropped, so a failing
/// assertion cannot leave `claude` or `ping` running.
struct TreeGuard(Vec<ProcessKey>);

impl Drop for TreeGuard {
    fn drop(&mut self) {
        // Re-checked by creation time right before killing, so a recycled PID
        // is never touched.
        for (pid, _) in still_running(&self.0) {
            let _ = navak_win::spawn::command("taskkill")
                .args(["/F", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[test]
#[ignore = "drives the real claude CLI and uses the subscription"]
fn killing_navak_kills_the_agent_tree() {
    let cwd = tempfile::tempdir().unwrap();
    // Removes what the real CLI wrote for `cwd` into the user's Claude
    // history once the test is over; declared after `cwd`, so it runs first.
    let _history = ForgetHistory(cwd.path().to_path_buf());
    let home = tempfile::tempdir().unwrap();
    let mut navak = NavakGuard(
        navak_win::spawn::command(env!("CARGO_BIN_EXE_navak"))
            .args(["chat", "--model", "haiku", "--no-mcp", "--no-settings"])
            .args(["--mode", "bypass", "--cwd"])
            .arg(cwd.path())
            // Keeps the test's config and logs away from the user's own.
            .env("NAVAK_HOME", home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let stdout = navak.0.stdout.take().unwrap();
    let (lines_tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    // Stdin stays open: end of input would make navak shut down on its own.
    let mut stdin = navak.0.stdin.take().unwrap();
    writeln!(stdin, "{LONG_PING}").unwrap();
    stdin.flush().unwrap();

    let deadline = Instant::now() + TOOL_DEADLINE;
    let mut seen = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = lines
            .recv_timeout(left)
            .unwrap_or_else(|err| panic!("no tool call ({err}); output so far: {seen:?}"));
        let started = line.contains("> Bash") || line.contains("> PowerShell");
        seen.push(line);
        if started {
            break;
        }
    }
    // The shell chain can take several seconds to reach ping; wait until the
    // tree really has claude and ping below navak.
    let ping_deadline = Instant::now() + PING_DEADLINE;
    let tree = loop {
        let tree = process_tree(navak.0.id());
        let has = |image: &str| {
            tree.iter()
                .any(|(_, name)| name.eq_ignore_ascii_case(image))
        };
        if has("claude.exe") && has("PING.EXE") {
            break tree;
        }
        if Instant::now() >= ping_deadline {
            let _cleanup = TreeGuard(tree.iter().map(|(key, _)| *key).collect());
            panic!("expected claude and ping below navak, got {tree:?}");
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let keys: Vec<ProcessKey> = tree.iter().map(|(key, _)| *key).collect();
    // Armed only now: dropping it force-kills survivors, which must not
    // happen while the tree is still being observed.
    let _cleanup = TreeGuard(keys.clone());
    eprintln!("tree before kill: {tree:?}");

    // TerminateProcess: navak runs no destructors.
    navak.0.kill().unwrap();
    navak.0.wait().unwrap();

    let start = Instant::now();
    loop {
        let alive = still_running(&keys);
        if alive.is_empty() {
            break;
        }
        assert!(
            start.elapsed() < EXIT_DEADLINE,
            "still running {EXIT_DEADLINE:?} after navak was killed: {alive:?}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// On drop, removes the Claude history of a test's temporary folder.
struct ForgetHistory(std::path::PathBuf);

impl Drop for ForgetHistory {
    fn drop(&mut self) {
        let _ = navak_agents::claude::history::forget_temp_history(&self.0);
    }
}

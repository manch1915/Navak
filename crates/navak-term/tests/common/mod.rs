//! Helpers shared by the session tests: start a program, wait for a screen condition.

#![allow(dead_code, unreachable_pub)]

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use navak_term::{Conpty, Session, SessionOptions, Snapshot, TermEvent};

/// Long enough for a slow, loaded machine; conditions are polled, so a fast one never waits.
pub const DEADLINE: Duration = Duration::from_secs(60);

pub fn system32(program: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").expect("SystemRoot is set");
    PathBuf::from(root).join("System32").join(program)
}

pub fn cmd() -> PathBuf {
    system32("cmd.exe")
}

pub fn powershell() -> PathBuf {
    system32(r"WindowsPowerShell\v1.0\powershell.exe")
}

pub fn open(program: PathBuf, args: &[&str]) -> (Session, Receiver<TermEvent>) {
    open_with(SessionOptions {
        program: Some(program),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        ..SessionOptions::default()
    })
}

/// Copies the shipped ConPTY from the cache `just conpty-local` fills into the folder of this
/// test binary, where the loader looks for it (and checks its hashes). Nothing when the cache
/// is empty.
fn place_shipped_conpty() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let cache = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.local/conpty")
            .join(navak_win::pty::BUNDLED_VERSION);
        let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(std::path::Path::to_owned))
        else {
            return;
        };
        for name in [navak_win::pty::CONPTY_DLL, navak_win::pty::OPEN_CONSOLE_EXE] {
            if !dir.join(name).exists() && cache.join(name).is_file() {
                std::fs::copy(cache.join(name), dir.join(name)).ok();
            }
        }
    });
}

/// Ask an interactive PowerShell for its width before and after a resize, with a wrapped prompt.
pub fn check_powershell_resize(conpty: Option<Conpty>) {
    let temp = std::env::temp_dir();
    let prefix = "p".repeat(134_usize.saturating_sub(temp.to_string_lossy().chars().count()));
    let dir = tempfile::Builder::new()
        .prefix(&prefix)
        .tempdir_in(temp)
        .unwrap();
    let (session, events) = open_with(SessionOptions {
        program: Some(powershell()),
        args: vec!["-NoLogo".to_owned(), "-NoProfile".to_owned()],
        cwd: Some(dir.path().to_owned()),
        conpty,
        ..SessionOptions::default()
    });
    // A resized PowerShell prompt can leave text in the console buffer below the command.
    // Write the complete measurement row so the test checks the width returned by PowerShell.
    let query = b"[Console]::WriteLine(([string][Console]::WindowWidth).PadRight([Console]::WindowWidth))\r";
    session.write(query).unwrap();
    wait_for_line(&session, &events, "120");

    session.resize(61, 20).unwrap();
    session.write(query).unwrap();
    let snapshot = wait_for_line(&session, &events, "61");
    assert_eq!(snapshot.columns, 61);
    assert_eq!(snapshot.lines.len(), 20);
    session.close();
}

/// Both ConPTY variants when the shipped one is in the cache `just conpty-local` fills, else
/// the system one alone, with a note that the shipped one was skipped.
pub fn variants() -> Vec<Conpty> {
    place_shipped_conpty();
    let mut variants = vec![Conpty::system()];
    match Conpty::bundled() {
        Ok(bundled) => variants.push(bundled),
        Err(error) => eprintln!(
            "skipped the bundled ConPTY ({error}); `just conpty-local` puts it next to the test binary"
        ),
    }
    variants
}

/// Like [`open`], on the given ConPTY.
pub fn open_on(conpty: Conpty, program: PathBuf, args: &[&str]) -> (Session, Receiver<TermEvent>) {
    open_with(SessionOptions {
        program: Some(program),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        conpty: Some(conpty),
        ..SessionOptions::default()
    })
}

pub fn open_with(options: SessionOptions) -> (Session, Receiver<TermEvent>) {
    try_open_with(options).expect("open a session")
}

pub fn try_open_with(
    options: SessionOptions,
) -> Result<(Session, Receiver<TermEvent>), navak_term::Error> {
    let (events, received) = mpsc::channel();
    let session = Session::open(options, move |event| {
        events.send(event).ok();
    })?;
    Ok((session, received))
}

pub fn screen_text(snapshot: &Snapshot) -> String {
    snapshot
        .lines
        .iter()
        .map(navak_term::Line::text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Waits until `done` holds for the screen, checking after every change event.
pub fn wait_for_screen(
    session: &Session,
    events: &Receiver<TermEvent>,
    what: &str,
    done: impl Fn(&Snapshot) -> bool,
) -> Snapshot {
    let start = Instant::now();
    loop {
        let snapshot = session.snapshot();
        if done(&snapshot) {
            return snapshot;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "timed out waiting for {what}; the screen:\n{}",
            screen_text(&snapshot)
        );
        match events.recv_timeout(Duration::from_millis(500)) {
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                let snapshot = session.snapshot();
                assert!(
                    done(&snapshot),
                    "the session ended before {what}; the screen:\n{}",
                    screen_text(&snapshot)
                );
                return snapshot;
            }
        }
    }
}

/// Waits for the screen to show a line equal to `line` (trailing blanks ignored).
pub fn wait_for_line(session: &Session, events: &Receiver<TermEvent>, line: &str) -> Snapshot {
    wait_for_screen(session, events, &format!("the line {line:?}"), |snapshot| {
        snapshot.lines.iter().any(|l| l.text() == line)
    })
}

/// Waits for the exit event and returns its code and the number of change events before it.
pub fn wait_for_exit(events: &Receiver<TermEvent>, deadline: Duration) -> (u32, usize) {
    let (exit, changes) = observe_exit(events, deadline);
    (
        exit.unwrap_or_else(|error| panic!("no exit event within {deadline:?}: {error}")),
        changes,
    )
}

/// Keep the change count on timeout so each ConPTY can report its own burst result.
pub fn observe_exit(
    events: &Receiver<TermEvent>,
    deadline: Duration,
) -> (Result<u32, RecvTimeoutError>, usize) {
    let start = Instant::now();
    let mut changes = 0;
    loop {
        let left = deadline.saturating_sub(start.elapsed());
        match events.recv_timeout(left) {
            Ok(TermEvent::Changed) => changes += 1,
            Ok(TermEvent::Exited { code }) => return (Ok(code), changes),
            Err(error) => return (Err(error), changes),
        }
    }
}

/// Whether a process with this id is running, by a fresh snapshot of all processes.
pub fn is_running(pid: u32) -> bool {
    navak_win::process::snapshot()
        .expect("snapshot processes")
        .get(pid)
        .is_some()
}

/// Waits until `check` holds, polling.
pub fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

//! Memory of the screen and of a whole session, counted by a counting allocator (step 8.4).
//!
//! The heap counter is global to this test binary, so the tests take one lock and run one at
//! a time. Numbers are printed for the record (`--nocapture`); the assertions are budgets.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::Write as _;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use common::*;
use navak_term::{Screen, SessionOptions};
use navak_win::heap;

#[global_allocator]
static HEAP: heap::Counting = heap::Counting;

static SERIAL: Mutex<()> = Mutex::new(());

const COLUMNS: u16 = 120;
const ROWS: u16 = 30;
const MB: f64 = 1_000_000.0;

/// A full 120-column line with a color change every ten columns.
fn colored_line(n: usize) -> String {
    let mut line = String::new();
    for block in 0..12 {
        line.push_str(&format!("\x1b[3{}m{:0>10}", block % 8, n));
    }
    line.push_str("\x1b[0m\r\n");
    line
}

/// Writes `lines` numbered 119-column lines and an end marker to `path`.
fn write_lines(path: &Path, lines: usize) {
    let mut file = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    for n in 0..lines {
        writeln!(file, "{n:08} {}\r", "x".repeat(110)).unwrap();
    }
    writeln!(file, "end of lines\r").unwrap();
}

/// Private bytes of the console hosts this process started (`conhost.exe` of the system
/// ConPTY, `OpenConsole.exe` of the shipped one).
fn console_host_private_bytes() -> u64 {
    let me = std::process::id();
    navak_win::process::snapshot()
        .unwrap()
        .processes()
        .filter(|p| {
            p.parent_pid == me
                && (p.name.eq_ignore_ascii_case("conhost.exe")
                    || p.name.eq_ignore_ascii_case("OpenConsole.exe"))
        })
        .map(|p| p.private_bytes)
        .sum()
}

#[test]
fn a_full_scrollback_should_cost_what_its_cells_cost() {
    let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    for history in [2_000_usize, 10_000] {
        let before = heap::live();
        let mut screen = Screen::new(COLUMNS, ROWS, history);
        for n in 0..history + usize::from(ROWS) + 100 {
            screen.advance(colored_line(n).as_bytes());
        }
        let used = heap::live().saturating_sub(before);

        assert_eq!(screen.history_len(), history);
        // 24 bytes per cell (char, two colors, flags, extra pointer) plus row overhead.
        let cells = (history + usize::from(ROWS)) * usize::from(COLUMNS);
        let budget = cells * 24 * 3 / 2;
        eprintln!(
            "screen {COLUMNS}x{ROWS}, history {history}: {:.1} MB ({} bytes per cell)",
            used as f64 / MB,
            used / cells
        );
        assert!(
            used <= budget,
            "history {history}: {used} bytes, budget {budget}"
        );
        drop(screen);
    }
}

#[test]
fn parsing_should_keep_up_with_a_flood() {
    let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    let chunk: String = (0..1_000).map(colored_line).collect();
    let mut screen = Screen::new(COLUMNS, ROWS, 2_000);
    let start = Instant::now();
    let mut parsed = 0;
    while parsed < 50_000_000 {
        screen.advance(chunk.as_bytes());
        parsed += chunk.len();
    }
    let elapsed = start.elapsed();

    eprintln!(
        "parsed {:.0} MB of colored lines in {elapsed:?} ({:.1} MB/s, this build's opt level)",
        parsed as f64 / MB,
        parsed as f64 / MB / elapsed.as_secs_f64()
    );
    assert_eq!(screen.history_len(), 2_000);
}

#[test]
fn one_session_should_cost_its_scrollback_and_a_console_host() {
    let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    for history in [2_000_usize, 10_000] {
        let path = dir.path().join(format!("lines-{history}.txt"));
        write_lines(&path, history + 500);
        let before = heap::live();
        let (session, events) = open_with(SessionOptions {
            program: Some(cmd()),
            // `/k` keeps the shell, and so its console host, alive for the measurement.
            args: vec![
                "/d".into(),
                "/q".into(),
                "/k".into(),
                "type".into(),
                path.display().to_string(),
            ],
            history_lines: history,
            ..SessionOptions::default()
        });
        wait_for_line(&session, &events, "end of lines");
        let heap_used = heap::live().saturating_sub(before);
        let host = console_host_private_bytes();
        let snapshot = session.snapshot();
        session.close();

        eprintln!(
            "session, history {history} ({} kept): heap {:.1} MB, conhost private {:.1} MB",
            snapshot.history_len,
            heap_used as f64 / MB,
            host as f64 / MB
        );
        assert_eq!(snapshot.history_len, history);
        let budget = (history + usize::from(ROWS)) * usize::from(COLUMNS) * 36 + 2_000_000;
        assert!(heap_used <= budget, "heap {heap_used}, budget {budget}");
    }
}

#[test]
fn a_50_mb_flood_should_finish_without_growing_past_the_scrollback() {
    // 50 MB of numbered lines, printed by `type` as fast as the console can take them.
    let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    const LINES: usize = 500_000;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flood.txt");
    write_lines(&path, LINES - 1);
    assert!(std::fs::metadata(&path).unwrap().len() >= 50_000_000);
    let interval = Duration::from_millis(50);
    let before = heap::reset_peak();
    let (session, events) = open_with(SessionOptions {
        program: Some(cmd()),
        // cmd does not parse `\"` escapes, so the path goes as a bare argument; the temporary
        // directory has no spaces on a standard profile.
        args: vec![
            "/d".into(),
            "/c".into(),
            "type".into(),
            path.display().to_string(),
        ],
        history_lines: 2_000,
        min_event_interval: interval,
        ..SessionOptions::default()
    });
    let start = Instant::now();

    let (code, changes) = wait_for_exit(&events, Duration::from_secs(900));
    let elapsed = start.elapsed();

    assert_eq!(code, 0);
    let snapshot = session.snapshot();
    let peak = heap::peak().saturating_sub(before);
    let live = heap::live().saturating_sub(before);
    eprintln!(
        "50 MB through ConPTY: {elapsed:?} ({:.1} MB/s), {changes} change events, heap live \
         {:.1} MB, peak {:.1} MB",
        50.0 / elapsed.as_secs_f64(),
        live as f64 / MB,
        peak as f64 / MB
    );
    assert_eq!(snapshot.history_len, 2_000);
    assert!(
        snapshot
            .lines
            .iter()
            .any(|line| line.text() == "end of lines"),
        "the last line is on the screen:\n{}",
        screen_text(&snapshot)
    );
    let allowed = elapsed.as_millis() / interval.as_millis() + 2;
    assert!(
        changes as u128 <= allowed,
        "{changes} change events in {elapsed:?} with a {interval:?} limit"
    );
    // The 2 000-line scrollback is under 9 MB; the output itself is never buffered.
    assert!(peak < 16_000_000, "heap peak {peak} bytes");
    session.close();
}

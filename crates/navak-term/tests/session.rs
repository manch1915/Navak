//! Sessions on a real pseudoconsole with `cmd.exe` and Windows PowerShell.
//!
//! The checks avoid localized text: they look at program output that is the same in every
//! system language (numbers, echoed text), and wait for conditions instead of sleeping.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use navak_term::{Error, Session, SessionOptions, TermEvent};

#[test]
fn cmd_should_echo_input_and_print_the_answer() {
    let (session, events) = open(cmd(), &["/d", "/q"]);

    session.write(b"set /a 6*7\r").unwrap();

    let snapshot = wait_for_line(&session, &events, "42");
    assert!(
        screen_text(&snapshot).contains("set /a 6*7"),
        "the typed command is echoed"
    );
}

#[test]
fn cyrillic_input_and_output_should_survive_the_round_trip() {
    let (session, events) = open(cmd(), &["/d", "/q"]);

    session.write("echo привет, мир\r".as_bytes()).unwrap();

    wait_for_line(&session, &events, "привет, мир");
}

#[test]
fn powershell_should_print_cyrillic_it_builds_itself() {
    // The text is built from code points, so the source encoding of the command line plays
    // no part: only the console's own output path is tested.
    let (session, events) = open(
        powershell(),
        &[
            "-NoLogo",
            "-NoProfile",
            "-Command",
            "Write-Output ([string]::new([char[]](0x44F,0x433,0x43E,0x434,0x430)))",
        ],
    );

    wait_for_line(&session, &events, "ягода");
}

#[test]
fn resize_should_reach_the_program_and_the_screen() {
    check_powershell_resize(None);
}

#[test]
fn the_exit_code_should_be_reported_last() {
    let (session, events) = open(cmd(), &["/d", "/c", "echo done& exit 7"]);

    let (code, _) = wait_for_exit(&events, DEADLINE);

    assert_eq!(code, 7);
    assert_eq!(session.exit_code(), Some(7));
    assert!(
        session
            .snapshot()
            .lines
            .iter()
            .any(|line| line.text() == "done"),
        "output before the exit is on the screen"
    );
    assert!(matches!(session.resize(10, 10), Err(Error::Closed)));
    assert_eq!(session.close(), Some(7));
}

#[test]
fn a_missing_program_should_fail_to_open() {
    let result = Session::open(
        SessionOptions {
            program: Some(r"C:\definitely\not\here.exe".into()),
            ..SessionOptions::default()
        },
        |_| {},
    );

    assert!(matches!(result, Err(Error::Windows(_))));
}

#[test]
fn closing_should_kill_the_whole_process_tree() {
    let (session, events) = open(cmd(), &["/d", "/q"]);
    session
        .write(b"powershell -NoLogo -NoProfile -Command \"Start-Sleep 300\"\r")
        .unwrap();
    let mut child = None;
    eventually("the nested powershell to start", || {
        let snapshot = navak_win::process::snapshot().unwrap();
        child = snapshot
            .tree(session.pid())
            .into_iter()
            .find(|process| process.name.eq_ignore_ascii_case("powershell.exe"))
            .map(|process| process.pid);
        child.is_some()
    });
    let (shell, child) = (session.pid(), child.unwrap());
    drop(events);

    assert_eq!(session.close(), Some(1));

    eventually("the shell and its child to exit", || {
        !is_running(shell) && !is_running(child)
    });
}

#[test]
fn closing_during_output_should_not_hang() {
    let (session, events) = open(
        powershell(),
        &[
            "-NoLogo",
            "-NoProfile",
            "-Command",
            "while ($true) { 'flood ' * 15 }",
        ],
    );
    wait_for_screen(&session, &events, "the flood to start", |snapshot| {
        snapshot
            .lines
            .iter()
            .any(|line| line.text().starts_with("flood flood"))
    });

    let (done, closed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        done.send(session.close()).ok();
    });

    let code = closed
        .recv_timeout(DEADLINE)
        .expect("close returns while the program is still printing");
    assert_eq!(code, Some(1));
    assert!(
        events
            .try_iter()
            .any(|event| event == TermEvent::Exited { code: 1 }),
        "the exit event arrives before close returns"
    );
}

#[test]
fn input_after_the_exit_should_be_refused_or_dropped_without_panic() {
    let (session, events) = open(cmd(), &["/d", "/c", "exit 0"]);
    wait_for_exit(&events, DEADLINE);

    // The input queue may still be open for a moment; either answer is fine, a hang is not.
    let _ = session.write(b"ignored\r");
    assert_eq!(session.close(), Some(0));
}

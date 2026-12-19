//! Closing a session leaves no console host behind, on either ConPTY variant.
//!
//! A test binary of its own with one test: every console host this process starts belongs to
//! the session under test, so "a child host of this process" identifies them exactly.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;

/// Console hosts (`conhost.exe` or `OpenConsole.exe`) started by this process.
fn hosts(name: &str) -> Vec<u32> {
    let me = std::process::id();
    navak_win::process::snapshot()
        .unwrap()
        .processes()
        .filter(|p| p.parent_pid == me && p.name.eq_ignore_ascii_case(name))
        .map(|p| p.pid)
        .collect()
}

#[test]
fn closing_should_leave_no_console_host_on_every_variant() {
    for conpty in variants() {
        let host = conpty.variant().host_exe();
        let (session, events) = open_on(conpty, cmd(), &["/d", "/q"]);
        session.write(b"echo started\r").unwrap();
        wait_for_line(&session, &events, "started");
        let started = hosts(host);
        assert!(
            !started.is_empty(),
            "no {host} runs for the {} ConPTY",
            conpty.variant().name()
        );

        session.close();

        eventually(&format!("every {host} to exit"), || {
            started.iter().all(|pid| !is_running(*pid))
        });
        assert!(hosts(host).is_empty(), "an orphan {host} is left");
    }
}

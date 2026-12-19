//! Terminals of a session end to end: the real engine, `cmd` on the system's pseudoconsole,
//! the session's folder as the working folder.

#![allow(
    clippy::unwrap_used,
    reason = "helpers shared by the tests fail the test by panicking"
)]

use crate::common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::TestEnv;
use navak_core::model::SessionId;
use navak_ipc::{
    Client, ClientError, ErrorCode, Event, EventStream, OpenTerminal, TermLine, TerminalId,
    TerminalShell, TerminalSnapshot, TerminalSnapshotQuery,
};

/// Long enough for a slow machine to start `cmd` and run a command.
const WAIT: Duration = Duration::from_secs(30);

fn open(session: &SessionId, cols: u16, rows: u16) -> OpenTerminal {
    OpenTerminal {
        session_id: session.clone(),
        cols,
        rows,
        shell: Some(TerminalShell::Cmd),
    }
}

fn code(result: Result<impl std::fmt::Debug, ClientError>) -> ErrorCode {
    match result {
        Err(ClientError::Rpc(err)) => err.code,
        other => panic!("expected an error from the engine, got {other:?}"),
    }
}

fn line_text(line: &TermLine) -> String {
    let text: String = line.runs.iter().map(|run| run.text.as_str()).collect();
    text.trim_end().to_owned()
}

fn screen_lines(shot: &TerminalSnapshot) -> Vec<String> {
    shot.history
        .iter()
        .chain(&shot.lines)
        .map(line_text)
        .collect()
}

async fn snapshot(client: &Client, id: &TerminalId) -> TerminalSnapshot {
    client
        .terminal_snapshot(TerminalSnapshotQuery {
            id: id.clone(),
            history_start: None,
            history_count: Some(200),
            lines_start: None,
        })
        .await
        .unwrap()
}

/// Waits until a line of the screen or the scrollback satisfies `check`.
async fn wait_line(client: &Client, id: &TerminalId, check: impl Fn(&str) -> bool) -> Vec<String> {
    let deadline = Instant::now() + WAIT;
    loop {
        let lines = screen_lines(&snapshot(client, id).await);
        if lines.iter().any(|line| check(line)) {
            return lines;
        }
        assert!(
            Instant::now() < deadline,
            "the line did not come: {lines:#?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The next terminal event matching `want` within `within`.
async fn next_event(
    events: &mut EventStream,
    within: Duration,
    want: impl Fn(&Event) -> bool,
) -> Option<Event> {
    tokio::time::timeout(within, async {
        loop {
            match events.next().await {
                Some(event) if want(&event) => return Some(event),
                Some(_) => {}
                None => return None,
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn exited_of(id: &TerminalId) -> impl Fn(&Event) -> bool + '_ {
    move |event| matches!(event, Event::TerminalExited { id: got, .. } if got == id)
}

/// Whether `terminal.exited` came for every one of `ids`, in any order, within the wait.
async fn exits(events: &mut EventStream, ids: &[&TerminalId]) -> bool {
    let mut left: Vec<&TerminalId> = ids.to_vec();
    let deadline = tokio::time::Instant::now() + WAIT;
    while !left.is_empty() {
        let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.next()).await else {
            return false;
        };
        if let Event::TerminalExited { id, .. } = &event {
            left.retain(|want| *want != id);
        }
    }
    true
}

/// Every file under `dir`, read as text.
fn all_text(dir: &Path) -> String {
    let mut text = String::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                text.push_str(&all_text(&path));
            } else if let Ok(bytes) = std::fs::read(&path) {
                text.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    text
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cmd_terminal_should_run_in_the_session_folder_echo_resize_and_close() {
    let mut env = TestEnv::for_terminal("term-echo");
    let engine = env.start_engine().await;
    let client = env.client().await;
    let mut events = client.events();
    let session = client.create_session(env.new_session()).await.unwrap();
    // A long working directory wraps across terminal rows. Read a relative file
    // whose contents never appear in the command line to check the directory.
    let cwd_proof = format!("cwd-{}", std::process::id());
    std::fs::write(env.work.join("cwd-check.txt"), format!("{cwd_proof}\r\n")).unwrap();
    // Only the fixture shell, in its private profile and with AutoRun disabled, emits the proof.
    std::fs::write(
        env.work.join("check-start.cmd"),
        concat!(
            "@echo off\r\n",
            "setlocal\r\n",
            "set \"launch=%cmdcmdline%\"\r\n",
            "if /i \"%launch:~-2%\"==\"/d\" if /i \"%HOME%\"==\"%NAVAK_HOME%\\user\" ",
            "if /i \"%USERPROFILE%\"==\"%HOME%\" type cwd-check.txt\r\n",
        ),
    )
    .unwrap();
    let marker = format!("navak-private-{}", std::process::id());

    let info = client
        .terminal_open(open(&session.id, 80, 24))
        .await
        .unwrap();
    client
        .terminal_input(
            info.id.clone(),
            format!("rem {marker}\rcheck-start.cmd\rset /a 40+2\r"),
        )
        .await
        .unwrap();
    let lines = wait_line(&client, &info.id, |line| line == "42").await;
    let first_output = next_event(
        &mut events,
        WAIT,
        |event| matches!(event, Event::TerminalOutput(output) if !output.lines.is_empty()),
    )
    .await;
    client
        .terminal_resize(info.id.clone(), 100, 30)
        .await
        .unwrap();
    let resized = next_event(
        &mut events,
        WAIT,
        |event| matches!(event, Event::TerminalOutput(output) if output.cols == 100),
    )
    .await;
    let after_resize = snapshot(&client, &info.id).await;
    let listed = client.terminals(Some(session.id.clone())).await.unwrap();
    let too_small = client.terminal_resize(info.id.clone(), 0, 30).await;
    let unknown = client
        .terminal_input(TerminalId("t-nope".to_owned()), "x")
        .await;
    let too_long = client
        .terminal_input(
            info.id.clone(),
            "x".repeat(navak_ipc::MAX_TERMINAL_INPUT_BYTES + 1),
        )
        .await;
    let other_shell = client
        .terminal_open(OpenTerminal {
            shell: Some(TerminalShell::Other),
            ..open(&session.id, 80, 24)
        })
        .await;
    client.terminal_close(info.id.clone()).await.unwrap();
    let exited = next_event(&mut events, WAIT, exited_of(&info.id)).await;
    let after_close = client.terminals(None).await.unwrap();
    let gone = client
        .terminal_snapshot(TerminalSnapshotQuery {
            id: info.id.clone(),
            history_start: None,
            history_count: None,
            lines_start: None,
        })
        .await;

    assert!(
        lines.iter().any(|line| line == &cwd_proof),
        "cmd did not confirm its startup flags, profile and session directory: {lines:#?}"
    );
    match first_output {
        Some(Event::TerminalOutput(output)) => {
            assert_eq!(output.session_id, session.id);
            assert!(output.seq >= 1);
        }
        other => panic!("no output came: {other:?}"),
    }
    assert!(resized.is_some(), "no output after the resize");
    assert_eq!((after_resize.cols, after_resize.rows), (100, 30));
    assert_eq!(after_resize.lines.len(), 30);
    assert_eq!(listed.terminals.len(), 1);
    assert_eq!(listed.terminals[0].shell, TerminalShell::Cmd);
    assert!(listed.shells.contains(&TerminalShell::Cmd));
    assert_eq!(code(too_small), ErrorCode::BadRequest);
    assert_eq!(code(unknown), ErrorCode::NotFound);
    assert_eq!(code(too_long), ErrorCode::TooLarge);
    assert_eq!(code(other_shell), ErrorCode::BadRequest);
    assert!(exited.is_some(), "no terminal.exited after close");
    assert!(after_close.terminals.is_empty());
    assert_eq!(code(gone), ErrorCode::NotFound);
    // Stopped, so the log is complete on disk.
    client.shutdown_engine().await.unwrap();
    drop(client);
    env.wait_engine_exit(engine).await;
    let logs = all_text(env.home());
    assert!(
        logs.contains("terminal opened"),
        "the engine log is elsewhere"
    );
    assert!(
        !logs.contains(&marker),
        "what was typed into the terminal reached the log"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminals_should_go_when_their_session_is_killed_or_deleted() {
    let mut env = TestEnv::for_terminal("term-session");
    env.start_engine().await;
    let client = env.client().await;
    let mut events = client.events();
    let killed = client.create_session(env.new_session()).await.unwrap();
    let deleted = client.create_session(env.new_session()).await.unwrap();
    let kept = client.create_session(env.new_session()).await.unwrap();

    let a = client
        .terminal_open(open(&killed.id, 80, 10))
        .await
        .unwrap();
    let b = client
        .terminal_open(open(&killed.id, 80, 10))
        .await
        .unwrap();
    let c = client
        .terminal_open(open(&deleted.id, 80, 10))
        .await
        .unwrap();
    let d = client.terminal_open(open(&kept.id, 80, 10)).await.unwrap();
    wait_line(&client, &a.id, |line| line.ends_with('>')).await;

    client.kill(killed.id.clone()).await.unwrap();
    // The two close at once: their exits come in either order.
    let both_exited = exits(&mut events, &[&a.id, &b.id]).await;
    client.delete_session(deleted.id.clone()).await.unwrap();
    let c_exited = exits(&mut events, &[&c.id]).await;
    let left = client.terminals(None).await.unwrap();
    let for_deleted = client.terminals(Some(deleted.id.clone())).await;
    let into_deleted = client.terminal_open(open(&deleted.id, 80, 10)).await;

    assert!(both_exited, "kill left a terminal");
    assert!(c_exited, "delete left a terminal");
    let ids: Vec<&TerminalId> = left.terminals.iter().map(|t| &t.id).collect();
    assert_eq!(ids, [&d.id]);
    assert_eq!(code(for_deleted), ErrorCode::NotFound);
    assert_eq!(code(into_deleted), ErrorCode::NotFound);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn limits_should_refuse_with_their_code_and_a_disconnected_client_should_unsubscribe() {
    let mut env = TestEnv::for_terminal("term-limits");
    let config = std::fs::read_to_string(env.config_path()).unwrap();
    std::fs::write(
        env.config_path(),
        format!("{config}[terminal]\nmax_per_session = 1\nmax_total = 2\nidle_seconds = 1\n"),
    )
    .unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let one = client.create_session(env.new_session()).await.unwrap();
    let two = client.create_session(env.new_session()).await.unwrap();
    let three = client.create_session(env.new_session()).await.unwrap();

    let first = client.terminal_open(open(&one.id, 80, 10)).await.unwrap();
    let same_session = client.terminal_open(open(&one.id, 80, 10)).await;
    let second = client.terminal_open(open(&two.id, 80, 10)).await.unwrap();
    let over_total = client.terminal_open(open(&three.id, 80, 10)).await;

    // Another client watches `second`, makes its shell exit and goes away: with nobody
    // subscribed, the exited terminal is removed after the idle time.
    let watcher = env.client().await;
    let mut watched = watcher.events();
    watcher.terminal_subscribe(second.id.clone()).await.unwrap();
    client
        .terminal_unsubscribe(second.id.clone())
        .await
        .unwrap();
    watcher
        .terminal_input(second.id.clone(), "exit 7\r")
        .await
        .unwrap();
    let exit = next_event(&mut watched, WAIT, exited_of(&second.id)).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let still_watched = client.terminals(None).await.unwrap();
    drop(watched);
    drop(watcher);
    let deadline = Instant::now() + WAIT;
    let swept = loop {
        let list = client.terminals(None).await.unwrap();
        if list.terminals.iter().all(|t| t.id != second.id) || Instant::now() > deadline {
            break list;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let now_room = client.terminal_open(open(&three.id, 80, 10)).await;

    assert_eq!(code(same_session), ErrorCode::LimitReached);
    assert_eq!(code(over_total), ErrorCode::LimitReached);
    match exit {
        Some(Event::TerminalExited { code, .. }) => assert_eq!(code, 7),
        other => panic!("no exit came: {other:?}"),
    }
    assert!(
        still_watched
            .terminals
            .iter()
            .any(|t| t.id == second.id && t.exit_code == Some(7)),
        "a watched terminal went: {still_watched:?}"
    );
    assert!(
        swept.terminals.iter().all(|t| t.id != second.id),
        "the subscription of a gone client kept the terminal: {swept:?}"
    );
    assert!(
        swept.terminals.iter().any(|t| t.id == first.id),
        "a running shell went"
    );
    assert!(now_room.is_ok(), "{now_room:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_console_should_open_list_type_into_and_close_a_terminal() {
    let mut env = TestEnv::for_terminal("term-cli");
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let text = |output: &std::process::Output| {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    let opened = text(&env.navak(&["term", "open", &session.id.0, "--shell", "cmd"]));
    let id = opened.lines().next().unwrap().trim().to_owned();
    let listed = text(&env.navak(&["term", "list", &session.id.0]));
    let terminal = TerminalId(id.clone());
    wait_line(&client, &terminal, |line| !line.is_empty()).await;
    let typed = text(&env.navak(&["term", "input", &id, "set /a 6*7", "--wait-ms", "3000"]));
    wait_line(&client, &terminal, |line| line.trim() == "42").await;
    let shown = text(&env.navak(&["term", "show", &id]));
    text(&env.navak(&["term", "close", &id]));
    let after = client.terminals(None).await.unwrap();

    assert!(id.starts_with("t-"), "{opened}");
    assert!(listed.contains(&id) && listed.contains("cmd"), "{listed}");
    assert!(listed.contains("shells: "), "{listed}");
    assert!(
        !typed.trim().is_empty(),
        "input should print the current screen"
    );
    assert!(shown.lines().any(|line| line.trim() == "42"), "{shown}");
    assert!(after.terminals.is_empty());
}

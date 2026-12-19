//! Starts the real host binary the way a browser would, without any window.

use std::io::{Cursor, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use navak_browser_host::extension_origin;
use navak_browser_host::frame::{encode_frame, read_frame};
use navak_browser_host::relay::{EXIT_ENGINE_UNAVAILABLE, EXIT_FOREIGN_CALLER};
use serde_json::json;

fn host() -> Command {
    // The test must not flash a console on the owner's desktop.
    let mut cmd = navak_win::spawn::command(env!("CARGO_BIN_EXE_navak-browser-host"));
    cmd.env(
        "NAVAK_PIPE",
        format!(r"\\.\pipe\navak-no-engine-{}", uuid::Uuid::new_v4()),
    );
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

#[cfg(windows)]
#[test]
fn firefox_launch_checks_the_installed_manifest_before_reading_native_frames() {
    use navak_browser_host::FIREFOX_EXTENSION_ID;
    use navak_browser_host::manifest::{Family, FirefoxManifest};
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("navak-browser-host.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_navak-browser-host"), &exe).unwrap();
    std::fs::write(dir.path().join("navak-engine.exe"), b"fixture file only").unwrap();
    let local = dir.path().join("Local files");
    let manifest = Family::Firefox.path(&local);
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    let doc = FirefoxManifest::for_exe(&exe).unwrap();
    std::fs::write(&manifest, serde_json::to_vec(&doc).unwrap()).unwrap();
    let command = || {
        let mut c = navak_win::spawn::command(&exe);
        c.env("LOCALAPPDATA", &local).env(
            "NAVAK_PIPE",
            format!(r"\\.\pipe\navak-no-engine-{}", uuid::Uuid::new_v4()),
        );
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    };
    let text = manifest.to_str().unwrap();
    let other = Family::Chromium.path(&local);
    for args in [
        vec![text, "other@example.invalid"],
        vec![other.to_str().unwrap(), FIREFOX_EXTENSION_ID],
        vec![text, FIREFOX_EXTENSION_ID, "unexpected"],
    ] {
        let out = command().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(i32::from(EXIT_FOREIGN_CALLER)));
        assert!(out.stdout.is_empty());
    }
    let mut child = command()
        .args([text, FIREFOX_EXTENSION_ID])
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let hello = json!({"type":"hello","proto":1,"browser":"firefox","ext_version":"fixture","stopped":true,"stop_id":"fixture"});
    stdin
        .write_all(&encode_frame(&hello, 1024).unwrap())
        .unwrap();
    let status = finishes_before(&mut child, Instant::now() + Duration::from_secs(10)).unwrap();
    drop(stdin);
    assert_eq!(status.code(), Some(i32::from(EXIT_ENGINE_UNAVAILABLE)));
    let mut out = Cursor::new(child.wait_with_output().unwrap().stdout);
    assert_eq!(
        read_frame(&mut out, 1024).unwrap(),
        Some(json!({"type":"status","engine":"unavailable"}))
    );
    assert!(read_frame(&mut out, 1024).unwrap().is_none());
    let other_bin = dir.path().join("other");
    std::fs::create_dir(&other_bin).unwrap();
    for binary in ["navak-browser-host.exe", "navak-engine.exe"] {
        std::fs::write(other_bin.join(binary), b"inert").unwrap();
    }
    let foreign = FirefoxManifest::for_exe(&other_bin.join("navak-browser-host.exe")).unwrap();
    std::fs::write(&manifest, serde_json::to_vec(&foreign).unwrap()).unwrap();
    let out = command()
        .args([text, FIREFOX_EXTENSION_ID])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(i32::from(EXIT_FOREIGN_CALLER)));
    assert!(out.stdout.is_empty());
}

fn finishes_before(
    child: &mut std::process::Child,
    deadline: Instant,
) -> std::io::Result<std::process::ExitStatus> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "native host did not exit before the deadline",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(windows)]
#[test]
fn clean_eof_before_hello_closes_the_host_without_a_reply() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut child = host().arg(extension_origin()).spawn().unwrap();
    drop(child.stdin.take());
    assert_eq!(
        finishes_before(&mut child, deadline).unwrap().code(),
        Some(0)
    );
    assert!(child.wait_with_output().unwrap().stdout.is_empty());
}

#[cfg(windows)]
#[test]
fn an_open_input_without_a_greeting_does_not_keep_an_unconnected_host_alive() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut child = host().arg(extension_origin()).spawn().unwrap();
    let input = child.stdin.take().unwrap();
    let status = finishes_before(&mut child, deadline).unwrap();
    drop(input);
    let mut bytes = Cursor::new(child.wait_with_output().unwrap().stdout);
    assert_eq!(status.code(), Some(i32::from(EXIT_ENGINE_UNAVAILABLE)));
    assert_eq!(
        read_frame(&mut bytes, 1024).unwrap(),
        Some(json!({"type":"status","engine":"unavailable"}))
    );
    assert!(read_frame(&mut bytes, 1024).unwrap().is_none());
}

#[test]
fn foreign_origin_exits_with_error_and_writes_nothing() {
    let out = host()
        .args([
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/",
            "--parent-window=0",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(i32::from(EXIT_FOREIGN_CALLER)));
    assert!(out.stdout.is_empty(), "stdout must carry only frames");
    assert!(String::from_utf8_lossy(&out.stderr).contains("not allowed"));
}

#[test]
fn missing_origin_exits_with_error() {
    let out = host().output().unwrap();
    assert_eq!(out.status.code(), Some(i32::from(EXIT_FOREIGN_CALLER)));
    assert!(out.stdout.is_empty());
}

#[test]
fn our_origin_without_engine_reports_and_exits_within_five_seconds() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut child = host()
        .args([extension_origin().as_str(), "--parent-window=0"])
        .spawn()
        .unwrap();
    // A stopped extension's ordinary handshake cannot turn a missing engine into
    // an active link. Keep stdin open until the retry window ends.
    let mut stdin = child.stdin.take().unwrap();
    for frame in [
        json!({"type":"hello","proto":1,"browser":"chrome","ext_version":"test","stopped":true,"stop_id":"fixture"}),
        json!({"type":"resume","by":"owner","stop_id":"retired"}),
        json!({"type":"ping","id":1}),
    ] {
        stdin
            .write_all(&encode_frame(&frame, 1024).unwrap())
            .unwrap();
    }
    let status = finishes_before(&mut child, deadline).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert_eq!(status.code(), Some(i32::from(EXIT_ENGINE_UNAVAILABLE)));
    let mut cur = Cursor::new(out.stdout);
    assert_eq!(
        read_frame(&mut cur, 1024).unwrap(),
        Some(json!({"type": "status", "engine": "unavailable"}))
    );
    assert!(read_frame(&mut cur, 1024).unwrap().is_none());
}

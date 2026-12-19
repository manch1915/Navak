//! A fresh process reopens real files created by the fixture under the system temp directory.
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
use navak_preview::{
    MemoryApprovals, Options, Supervisor, SystemClock,
    logbuf::{LogSink, LogStream},
};
use navak_redact::{Lang, LiveRedactor, Rules, SharedKnown};
use std::{
    fs, io,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const MARK: &str = "temporary-fixture-marker";
fn mask(known: SharedKnown) -> Arc<LiveRedactor> {
    Arc::new(LiveRedactor::new(Rules::empty(), known, Lang::En))
}
fn wait_mask(path: &Path) {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(bytes) = fs::read_to_string(path)
            && bytes.contains("known-secret")
            && !bytes.contains(MARK)
        {
            assert!(bytes.contains("out: before\nerr: inside "));
            assert!(bytes.ends_with(" safe [line cut]\nnavak: ready\n"));
            return;
        }
        assert!(
            Instant::now() < until,
            "complete masked log was never published"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn supervisor_recovers_a_closed_log_after_restart() {
    const CHILD: &str = "NAVAK_SYNTHETIC_PREVIEW_LOG_CHILD";
    if let Some(dir) = std::env::var_os(CHILD) {
        let path = Path::new(&dir).join("preview.log");
        let log = LogSink::new(mask(SharedKnown::new()), 1, 8192, Some(&path));
        log.push(
            LogStream::Stdout,
            &format!("before\nerr: inside {MARK} safe [line cut]"),
        );
        log.push(LogStream::Navak, "ready");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preview.log");
    let status = navak_win::spawn::command(std::env::current_exe().unwrap())
        .args(["--exact", "supervisor_recovers_a_closed_log_after_restart"])
        .env(CHILD, dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let old = fs::read_to_string(&path).unwrap();
    assert!(old.contains(MARK));

    // Copying even a genuine receipt and public log to another name conveys no ownership.
    let foreign = dir.path().join("foreign.log");
    fs::copy(&path, &foreign).unwrap();
    fs::copy(
        dir.path()
            .join(".navak-preview-owners/preview.log.navak-owner"),
        dir.path()
            .join(".navak-preview-owners/foreign.log.navak-owner"),
    )
    .unwrap();
    let known = SharedKnown::new();
    let guard = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    let registration = known.scope(MARK).unwrap();
    let _supervisor = Supervisor::new(
        Arc::new(MemoryApprovals::default()),
        mask(known.clone()),
        Arc::new(SystemClock::new()),
        Options {
            log_dir: Some(dir.path().to_owned()),
            ..Options::default()
        },
    );
    drop(registration);
    thread::sleep(Duration::from_millis(250));
    assert_eq!(fs::read_to_string(&path).unwrap(), old);
    drop(guard);
    wait_mask(&path);
    assert_eq!(fs::read_to_string(&foreign).unwrap(), old);
    let new = LogSink::new(mask(known), 2, 8192, Some(&path));
    new.push(LogStream::Navak, "next generation");
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "navak: next generation\n"
    );
}

#[test]
fn a_foreign_first_file_survives_two_runs_and_keeps_its_name() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("preview.log");
    fs::write(&path, "out: legacy or unrelated\n")?;
    for text in ["first", "second"] {
        LogSink::new(mask(SharedKnown::new()), 1, 8192, Some(&path)).push(LogStream::Stderr, text);
    }
    assert_eq!(fs::read_to_string(&path)?, "out: legacy or unrelated\n");
    assert_eq!(
        fs::read_to_string(path.with_added_extension("v2.log"))?,
        "err: second\n"
    );
    Ok(())
}

#[test]
fn a_replaced_leaf_and_a_modified_owned_log_survive_reopen() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("preview.log");
    let open = || LogSink::new(mask(SharedKnown::new()), 1, 8192, Some(&path));
    open().push(LogStream::Navak, "old owned file");
    fs::write(&path, "navak: changed record\n")?;
    open().push(LogStream::Stdout, "next run");
    assert_eq!(fs::read_to_string(&path)?, "navak: changed record\n");
    fs::rename(&path, dir.path().join("moved"))?;
    fs::write(&path, "out: replacement\n")?;
    open().push(LogStream::Stdout, "another run");
    assert_eq!(fs::read_to_string(path)?, "out: replacement\n");
    Ok(())
}

#[test]
fn restoring_an_older_public_generation_does_not_restore_its_authority() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("preview.log");
    let archive = dir.path().join("older");
    let write = |text: &str| {
        LogSink::new(mask(SharedKnown::new()), 2, 8192, Some(&path)).push(LogStream::Stdout, text)
    };
    write("older");
    fs::rename(&path, &archive)?;
    write("current");
    assert_eq!(fs::read_to_string(&path)?, "out: current\n");
    fs::rename(&path, dir.path().join("current"))?;
    fs::rename(&archive, &path)?;
    write("replacement attempt");
    assert_eq!(fs::read_to_string(&path)?, "out: older\n");
    Ok(())
}

#[test]
fn renaming_a_genuine_pair_cannot_grant_ownership_under_another_leaf() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let old = dir.path().join("preview.log");
    let new = dir.path().join("foreign.log");
    LogSink::new(mask(SharedKnown::new()), 2, 8192, Some(&old))
        .push(LogStream::Stdout, "owned fixture");
    fs::rename(&old, &new)?;
    let registry = dir.path().join(".navak-preview-owners");
    fs::rename(
        registry.join("preview.log.navak-owner"),
        registry.join("foreign.log.navak-owner"),
    )?;
    LogSink::new(mask(SharedKnown::new()), 2, 8192, Some(&new))
        .push(LogStream::Navak, "replacement attempt");
    assert_eq!(fs::read_to_string(new)?, "out: owned fixture\n");
    Ok(())
}

//! The installer's hook arguments end the window process at once, before any window.
//!
//! Run from the build folder, which is not an installed layout, a hook must change nothing
//! and exit 0: trying it on a development machine may not touch its `PATH` or engine.

use std::time::{Duration, Instant};

#[test]
fn hook_outside_an_installation_exits_at_once_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    for hook in [
        "--veloapp-install",
        "--veloapp-obsolete",
        "--veloapp-updated",
        "--veloapp-uninstall",
    ] {
        let log = dir.path().join(format!("{hook}.log"));
        let started = Instant::now();
        let status = navak_win::spawn::command(env!("CARGO_BIN_EXE_navak-app"))
            .args([hook, "1.2.3"])
            .env("NAVAK_HOOK_LOG", &log)
            .env("NAVAK_HOME", dir.path())
            .env("NAVAK_PIPE", r"\\.\pipe\navak-hook-test-none")
            .status()
            .unwrap_or_else(|e| panic!("{hook}: {e}"));
        let took = started.elapsed();

        assert!(status.success(), "{hook}: {status:?}");
        assert!(took < Duration::from_secs(10), "{hook} took {took:?}");
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(
            text.contains("installed layout: false"),
            "{hook} log: {text}"
        );
        assert!(
            !text.contains("ok   ") && !text.contains("FAIL"),
            "{hook} ran steps outside an installation: {text}"
        );
    }
}

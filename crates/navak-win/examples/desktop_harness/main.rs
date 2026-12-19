//! Exercise Windows UI Automation and masked window capture on an editor created by this process.
//! Run `cargo run --frozen -p navak-win --example desktop_harness` on Windows.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod fixture;
#[cfg(windows)]
mod frame;

#[cfg(windows)]
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[cfg(windows)]
fn check(condition: bool, failure: &'static str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(failure.into())
    }
}

#[cfg(windows)]
fn win_error(api: &str) -> std::io::Error {
    std::io::Error::other(format!("{api}: {}", std::io::Error::last_os_error()))
}

#[cfg(windows)]
fn main() -> Result<()> {
    #[cfg(feature = "approved-window-capture")]
    if let Some(status) = navak_desktop::approved_capture::capture_worker_entry() {
        return check(
            status == std::process::ExitCode::SUCCESS,
            "capture worker refused",
        );
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [mode, token] = args.as_slice() {
        return match mode.as_str() {
            "--notepad-worker" => fixture::editor::worker(true, token),
            "--synthetic-editor-worker" => fixture::editor::worker(false, token),
            "--synthetic-editor-target" => fixture::editor::synthetic_target(token),
            _ => Err("unexpected desktop harness arguments".into()),
        };
    }
    if let [mode] = args.as_slice() {
        match mode.as_str() {
            #[cfg(feature = "approved-window-capture")]
            "--run-approved-source-suite" => return fixture::approved::run_clean_authority(),
            #[cfg(feature = "approved-window-capture")]
            "--approved-test-authority" => return fixture::approved::authority_entry(),
            #[cfg(feature = "approved-window-capture")]
            "--approved-test-source" => return fixture::approved::source(),
            "--system-notepad" => return fixture::editor::run(true),
            "--synthetic-editor" => return fixture::editor::run(false),
            "--run-snapshot-suite" => return fixture::snapshot_suite(),
            "--snapshot-fixture" => return fixture::serve_snapshot_target(1, false),
            "--two-window-snapshot-fixture" => return fixture::serve_snapshot_target(2, false),
            "--no-window-snapshot-fixture" => return fixture::serve_snapshot_target(0, false),
            "--foreign-desktop-snapshot-fixture" => return fixture::serve_snapshot_target(1, true),
            _ => {}
        }
    }
    check(
        std::env::args_os().len() == 1,
        "desktop_harness takes no arguments",
    )?;
    let result = fixture::run()?;
    #[cfg(feature = "approved-window-capture")]
    fixture::approved::run_clean_authority()?;
    println!(
        "Read {} UIA nodes in {} µs. PNG {}×{}, {} protected pixels, {} changed, {} preserved outside. Public edit value read back after SetValue. Foreground window unchanged.",
        result.nodes,
        result.tree_time.as_micros(),
        result.frame.width,
        result.frame.height,
        result.frame.covered,
        result.frame.changed,
        result.frame.outside
    );
    Ok(())
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("desktop_harness requires Windows");
    std::process::ExitCode::FAILURE
}

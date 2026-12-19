//! Test helper for `spawn_detached`: starts a long-running `ping` detached, prints its PID as
//! one line on stdout, then either exits at once (`exit`) or sleeps until it is killed (`wait`).
//!
//! The `detach` integration test reads the PID, then checks that the `ping` survives this
//! process and that this process's stdout pipe closes when it exits.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    use std::path::PathBuf;

    let ping = PathBuf::from(std::env::var("SystemRoot")?)
        .join("System32")
        .join("PING.EXE");
    let pid = navak_win::spawn_detached(&ping, &["-n", "60", "127.0.0.1"], None)?;

    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{pid}")?;
    stdout.flush()?;
    drop(stdout);

    if std::env::args().nth(1).as_deref() == Some("wait") {
        std::thread::sleep(std::time::Duration::from_secs(120));
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {}

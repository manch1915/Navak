//! Test helper: proves that a process inside an engine-wide job can still give a child its own
//! inner job, and that terminating the inner job spares the outer process.
//!
//! The `job` integration test drives it over stdin/stdout, one line per step:
//!
//! 1. The helper joins an outer job, starts `ping`, puts it into an inner job and prints
//!    `<ping pid> <ping in outer job> <ping in inner job>`.
//! 2. On any stdin line it terminates the inner job, waits for `ping` to exit and prints
//!    `child-exited`.
//! 3. On the next stdin line it exits with status 0, proving it survived step 2.
//!
//! It must run as a separate process: joining a kill-on-close job is permanent, so the test
//! runner itself must never do it.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead, Write};
    use std::process::Stdio;

    let outer = navak_win::Job::new()?;
    outer.assign_current_process()?;

    let mut ping = navak_win::spawn::command("ping")
        .args(["-n", "60", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let inner = navak_win::Job::new()?;
    inner.assign(&ping)?;

    let mut stdout = std::io::stdout().lock();
    let mut stdin = std::io::stdin().lock();
    let mut line = String::new();

    writeln!(
        stdout,
        "{} {} {}",
        ping.id(),
        outer.contains(&ping)?,
        inner.contains(&ping)?
    )?;
    stdout.flush()?;

    stdin.read_line(&mut line)?;
    inner.terminate(1)?;
    ping.wait()?;
    writeln!(stdout, "child-exited")?;
    stdout.flush()?;

    line.clear();
    stdin.read_line(&mut line)?;
    drop(stdout);
    // Exit without dropping `outer`: closing a kill-on-close job that contains this process
    // would kill it mid-exit with an arbitrary status. Process exit closes the handle instead.
    std::process::exit(0)
}

#[cfg(not(windows))]
fn main() {}

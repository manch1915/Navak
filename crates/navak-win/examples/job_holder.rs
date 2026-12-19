//! Test helper: owns a job with a long-running `ping` in it, then waits to be killed.
//!
//! The `job` integration test kills this process with `TerminateProcess`, so no destructor
//! runs, and checks that the kernel still kills the `ping` when the job handle goes away.
//! Protocol: prints the `ping` PID as one line on stdout, then sleeps.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    use std::process::Stdio;

    let job = navak_win::Job::new()?;
    let ping = navak_win::spawn::command("ping")
        .args(["-n", "60", "127.0.0.1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    job.assign(&ping)?;

    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{}", ping.id())?;
    stdout.flush()?;
    drop(stdout);

    // Long enough to outlast any test deadline; the test kills us well before this ends.
    std::thread::sleep(std::time::Duration::from_secs(120));
    drop(job);
    Ok(())
}

#[cfg(not(windows))]
fn main() {}

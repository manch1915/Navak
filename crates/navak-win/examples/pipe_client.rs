//! Test helper: connects to a named pipe as a client when told to, then waits to be released.
//!
//! The `pipe_peer` integration test starts it, puts it into a job, and only then lets it
//! connect, so the connection is made from inside the job.
//! Protocol: the pipe name is the only argument. One line on stdin means "connect"; the helper
//! answers with the line `connected` on stdout. Closing stdin ends it. Whatever happens, it
//! exits on its own after 30 seconds, so a failed test never leaves it running.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead, Read, Write};
    use std::time::Duration;

    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(30));
        std::process::exit(3);
    });

    let pipe_name = std::env::args()
        .nth(1)
        .ok_or("usage: pipe_client <pipe name>")?;
    let mut stdin = std::io::stdin().lock();
    let mut gate = String::new();
    if stdin.read_line(&mut gate)? == 0 {
        return Ok(());
    }
    let pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pipe_name)?;

    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "connected")?;
    stdout.flush()?;
    drop(stdout);

    // Hold the connection until the test closes stdin.
    let mut rest = Vec::new();
    stdin.read_to_end(&mut rest)?;
    drop(pipe);
    Ok(())
}

#[cfg(not(windows))]
fn main() {}

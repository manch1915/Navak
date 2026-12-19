//! Test helper: a client of the engine's pipe that sends request lines as it is told.
//!
//! The `roles` integration test starts it, places it (into a job, or not), and lets it talk to a
//! real server, so the server sees a real process on the other end.
//! Protocol: the pipe name is the only argument. Each line on stdin is one order: `connect`
//! opens the pipe; any other line is written to the pipe as one request, and the next line the
//! pipe sends back is printed on stdout. Closing stdin ends it. Whatever happens, it exits on
//! its own after 30 seconds, so a failed test never leaves it running.

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{BufRead, BufReader, Write};
    use std::time::Duration;

    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(30));
        std::process::exit(3);
    });

    let pipe_name = std::env::args()
        .nth(1)
        .ok_or("usage: pipe_caller <pipe name>")?;
    let stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    let mut pipe: Option<(std::fs::File, BufReader<std::fs::File>)> = None;
    for order in stdin.lines() {
        let order = order?;
        if order == "connect" {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&pipe_name)?;
            let reader = BufReader::new(file.try_clone()?);
            pipe = Some((file, reader));
            continue;
        }
        let (writer, reader) = pipe.as_mut().ok_or("`connect` must come first")?;
        writer.write_all(order.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        let mut answer = String::new();
        reader.read_line(&mut answer)?;
        writeln!(stdout, "{}", answer.trim_end())?;
        stdout.flush()?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {}

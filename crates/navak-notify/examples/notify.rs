//! Shows one real toast and prints the process working set before and after.
//!
//! `cargo run -p navak-notify --example notify -- "title" "body" [wait-seconds]`
//!
//! The optional wait (default 2 s) shows whether memory and threads settle after the toast.

use std::time::{Duration, Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let title = args.next().unwrap_or_else(|| "Navak".to_owned());
    let body = args
        .next()
        .unwrap_or_else(|| "Test notification".to_owned());
    let wait_secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(2);

    print_memory("before")?;
    let started = Instant::now();
    navak_notify::notify(&navak_notify::Notification {
        title,
        body,
        kind: navak_notify::Kind::NeedsInput,
        session_key: "example-session".to_owned(),
        session_title: "notify example".to_owned(),
    })?;
    println!("notify: Ok in {} ms", started.elapsed().as_millis());
    print_memory("after")?;

    let started = Instant::now();
    navak_notify::notify(&navak_notify::Notification {
        title: "Replaced".to_owned(),
        body: "Second notification of the same session replaces the first".to_owned(),
        kind: navak_notify::Kind::TurnCompleted,
        session_key: "example-session".to_owned(),
        session_title: "notify example".to_owned(),
    })?;
    println!("second notify: Ok in {} ms", started.elapsed().as_millis());

    std::thread::sleep(Duration::from_secs(wait_secs));
    print_memory(&format!("after {wait_secs} s"))?;
    println!(
        "in Action Center: {}",
        navak_notify::is_in_action_center("example-session")?
    );
    Ok(())
}

#[cfg(windows)]
fn print_memory(label: &str) -> Result<(), Box<dyn std::error::Error>> {
    let memory = navak_win::process::memory_of(navak_win::process::current_pid())?;
    println!(
        "{label}: working set {:.1} MB, private {:.1} MB",
        mb(memory.working_set_bytes),
        mb(memory.private_bytes)
    );
    Ok(())
}

#[cfg(not(windows))]
fn print_memory(_label: &str) -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}

#[cfg(windows)]
fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

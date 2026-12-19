//! A stand-in dev server for the tests of `navak-preview`.
//!
//! It listens on `PORT` (or `--port N`), prints a Vite-like "Local: http://localhost:N/" line
//! and answers every HTTP request with `200 ok`. It always ends by itself after `--lifetime`
//! seconds (30 by default), so a test that fails to stop it leaves nothing running for long.
//!
//! Flags:
//! - `--port N`: listen on N instead of `PORT`.
//! - `--elsewhere`: listen on a free port of its own choosing and announce that one.
//! - `--silent`: print no address line.
//! - `--no-listen`: never listen.
//! - `--ready-after-ms N`: wait before listening.
//! - `--print TEXT`: print TEXT on standard output first.
//! - `--marker PATH`: create PATH at start, to prove that it ran.
//! - `--child`: start a copy of itself with `--sleeper` and print `child pid N`.
//! - `--sleeper`: do nothing until the lifetime ends.
//! - `--exit-code N`: exit at once with N.
//! - `--lifetime S`: end after S seconds.
//! - `--viewport-log PATH`: serve a local CSS test page and record only its fixed events.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener};
use std::time::{Duration, Instant};
#[path = "fake_dev_server/viewport.rs"]
mod viewport;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|arg| arg == name);
    let value = |name: &str| {
        args.iter()
            .position(|arg| arg == name)
            .and_then(|at| args.get(at + 1))
            .cloned()
    };
    let lifetime = Duration::from_secs(
        value("--lifetime")
            .and_then(|v| v.parse().ok())
            .unwrap_or(30),
    );
    let started = Instant::now();
    let alive = || started.elapsed() < lifetime;

    if let Some(text) = value("--print") {
        println!("{text}");
    }
    if let Some(path) = value("--marker") {
        let _ = std::fs::write(path, "started");
    }
    if let Some(code) = value("--exit-code").and_then(|v| v.parse::<i32>().ok()) {
        eprintln!("failing on purpose with {code}");
        std::process::exit(code);
    }
    if flag("--sleeper") {
        while alive() {
            std::thread::sleep(Duration::from_millis(100));
        }
        return;
    }
    if flag("--child") {
        let exe = std::env::current_exe().unwrap_or_default();
        match navak_win::spawn::command(exe)
            .args(["--sleeper", "--lifetime", &lifetime.as_secs().to_string()])
            .spawn()
        {
            Ok(child) => println!("child pid {}", child.id()),
            Err(err) => eprintln!("cannot start the child: {err}"),
        }
    }
    if let Some(ms) = value("--ready-after-ms").and_then(|v| v.parse().ok()) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    if flag("--no-listen") {
        println!("compiling forever");
        while alive() {
            std::thread::sleep(Duration::from_millis(100));
        }
        return;
    }
    let port: u16 = if flag("--elsewhere") {
        0
    } else {
        value("--port")
            .or_else(|| std::env::var("PORT").ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(3000)
    };
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("Error: cannot listen on {port}: {err}");
            std::process::exit(2);
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    if !flag("--silent") {
        println!("  Local:   http://localhost:{port}/");
    }
    let _ = listener.set_nonblocking(true);
    let viewport_log = value("--viewport-log");
    while alive() {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                if let Some(log) = &viewport_log {
                    let _ = viewport::respond(&mut stream, log);
                    continue;
                }
                let mut buf = [0_u8; 2048];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

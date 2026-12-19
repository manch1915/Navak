//! The same terminal scenarios on both ConPTY variants: the system one and the shipped
//! `conpty.dll` + `OpenConsole.exe`. Without the shipped files next to the test binary
//! (`just conpty-local`) only the system variant runs, and the skip is printed.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::{self, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

use common::*;
use navak_term::{Color, ConptyVariant, SessionOptions};

#[test]
fn input_should_be_echoed_on_every_variant() {
    for conpty in variants() {
        let (session, events) = open_on(conpty, cmd(), &["/d", "/q"]);
        assert_eq!(session.conpty(), conpty.variant());

        session
            .write(b"echo navak-echo-%COMSPEC:~0,0%ok\r")
            .unwrap();

        wait_for_line(&session, &events, "navak-echo-ok");
        session.close();
    }
}

#[test]
fn a_256_colour_index_should_survive_on_the_bundled_variant() {
    for conpty in variants() {
        let (session, events) = open_on(
            conpty,
            cmd(),
            &["/d", "/c", "echo \x1b[38;5;123mC256\x1b[0m"],
        );

        let snapshot = wait_for_line(&session, &events, "C256");
        let run = snapshot
            .lines
            .iter()
            .flat_map(|line| &line.runs)
            .find(|run| run.text.contains("C256"))
            .expect("the coloured run");
        match conpty.variant() {
            ConptyVariant::Bundled => assert_eq!(run.style.fg, Color::Indexed(123)),
            // conhost of Windows 10 turns the index into the palette's RGB; Windows 11 keeps it.
            ConptyVariant::System => assert!(
                matches!(
                    run.style.fg,
                    Color::Indexed(123) | Color::Rgb(135, 255, 255)
                ),
                "{:?}",
                run.style.fg
            ),
        }
        session.close();
    }
}

/// PowerShell that switches its input to raw VT, turns SGR mouse reports on, reads input
/// up to the first `M` and prints what it got with ESC shown as `^[`.
const MOUSE_SCRIPT: &str = r#"
$s = '[DllImport("kernel32.dll")] public static extern System.IntPtr GetStdHandle(int n);
[DllImport("kernel32.dll")] public static extern bool SetConsoleMode(System.IntPtr h, uint m);'
$k = Add-Type -MemberDefinition $s -Name Console -Namespace NavakTest -PassThru
# ENABLE_EXTENDED_FLAGS | ENABLE_VIRTUAL_TERMINAL_INPUT
[void]$k::SetConsoleMode($k::GetStdHandle(-10), 0x280)
$e = [char]27
[Console]::Write("$e[?1000h$e[?1006hMOUSE-READY`r`n")
$got = ''
while (-not $got.EndsWith('M')) { $got += [Console]::ReadKey($true).KeyChar }
[Console]::Write("$e[?1006l$e[?1000lGOT " + $got.Replace([string]$e, '^[') + "`r`n")
"#;

/// Base64 of the UTF-16LE text, as `powershell -EncodedCommand` takes it.
fn encoded_command(script: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0_u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[test]
fn an_sgr_mouse_event_should_reach_the_program_on_the_bundled_variant() {
    for conpty in variants() {
        if conpty.variant() == ConptyVariant::System {
            eprintln!("skipped the system ConPTY: Windows 10 conhost passes no mouse input");
            continue;
        }
        let script = encoded_command(MOUSE_SCRIPT);
        let (session, events) = open_on(
            conpty,
            powershell(),
            &["-NoLogo", "-NoProfile", "-EncodedCommand", &script],
        );
        let ready = wait_for_line(&session, &events, "MOUSE-READY");
        assert!(ready.mouse_reporting, "the mouse mode reached the screen");

        session.write(b"\x1b[<0;5;3M").unwrap();

        wait_for_line(&session, &events, "GOT ^[[<0;5;3M");
        session.close();
    }
}

#[test]
fn resize_should_reach_the_program_on_every_variant() {
    for conpty in variants() {
        check_powershell_resize(Some(conpty));
    }
}

const BURST_WATCHDOG: Duration = Duration::from_secs(600);

/// Read directly into a circular buffer. Check the tail once at EOF, with no parsing,
/// logging, sleeps or memory allocations in the timed read loop.
fn drain_tail(mut pipe: impl io::Read) -> io::Result<(u64, bool)> {
    let mut tail = vec![0_u8; 65536];
    let mut bytes = 0_u64;
    let mut pos = 0;
    loop {
        match pipe.read(&mut tail[pos..]) {
            Ok(0) => break,
            Ok(n) => {
                bytes += n as u64;
                pos = (pos + n) % tail.len();
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => break,
            Err(e) => return Err(e),
        }
    }
    if bytes < tail.len() as u64 {
        tail.truncate(pos);
    } else {
        tail.rotate_left(pos);
    }
    let marker = b"end of burst";
    Ok((bytes, tail.windows(marker.len()).any(|w| w == marker)))
}

#[test]
fn raw_reader_should_verify_a_marker_split_across_buffer_wrap() {
    let mut stream = vec![b'x'; 65530];
    stream.extend_from_slice(b"end of burst\r\n");
    assert_eq!(
        drain_tail(&stream[..]).unwrap(),
        (stream.len() as u64, true)
    );
    stream[65530] = b'X';
    assert_eq!(
        drain_tail(&stream[..]).unwrap(),
        (stream.len() as u64, false)
    );
}

fn raw_cmd(
    conpty: navak_term::Conpty,
    fixture: &Path,
) -> Result<(Duration, u64), Box<dyn std::error::Error>> {
    use navak_win::pty::{PseudoConsole, PtySize};
    let defaults = SessionOptions::default();
    let size = PtySize {
        columns: defaults.columns,
        rows: defaults.rows,
    };
    let start = Instant::now();
    let job = navak_win::Job::new()?;
    let (console, pipes) = PseudoConsole::with_conpty(conpty, size)?;
    let path = fixture.to_str().ok_or("Invalid benchmark path")?;
    let process = match console.spawn(&cmd(), &["/d", "/c", "type", path], None, &job) {
        Ok(p) => p,
        Err(e) => {
            drop(pipes);
            drop(console);
            return Err(e.into());
        }
    };
    let reader = std::thread::spawn(move || drain_tail(pipes.output));
    let exit = process.wait(Some(BURST_WATCHDOG.saturating_sub(start.elapsed())));
    if !matches!(exit, Ok(Some(_))) {
        let _ = job.terminate(1);
    }
    drop(console);
    drop(pipes.input);
    let (bytes, marker) = reader.join().map_err(|_| "Control reader panicked")??;
    let took = start.elapsed();
    let code = exit?;
    if code != Some(0) || !marker || bytes == 0 {
        return Err(format!(
            "Raw cmd: {took:.1?}, exit {code:?}, bytes {bytes}, final marker {marker}"
        )
        .into());
    }
    Ok((took, bytes))
}

#[test]
#[ignore = "throughput budget for an isolated Windows runner; use scripts/check-conpty-throughput.ps1"]
fn a_50_mb_burst_should_pass_within_its_time_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("burst.txt");
    {
        let line = format!(
            "{}\r\n",
            "0123456789abcdefghijklmnopqrstuvwxyz-burst-".repeat(2)
        );
        let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        let mut written = 0;
        while written < 50 * 1024 * 1024 {
            file.write_all(line.as_bytes()).unwrap();
            written += line.len();
        }
        file.write_all(b"end of burst\r\n").unwrap();
        file.flush().unwrap();
    }
    let bytes = path.metadata().unwrap().len();
    assert_eq!(bytes, 52_428_830);
    let writer = std::env::var_os("NAVAK_TEST_BURST_WRITER")
        .expect("scripts/check-conpty-throughput.ps1 supplies the compiled burst writer");
    let mut failures = Vec::new();
    // The published budget was established with blocks of approximately 25 KiB.
    // Keep the command-interpreter workload as a separate end-to-end measurement.
    for (producer, program, args) in [
        (
            "batch",
            std::path::PathBuf::from(writer),
            vec![path.display().to_string()],
        ),
        (
            "cmd-type",
            cmd(),
            vec![
                "/d".into(),
                "/c".into(),
                "type".into(),
                path.display().to_string(),
            ],
        ),
    ] {
        for conpty in variants() {
            let (system, bundled) = if cfg!(debug_assertions) {
                (180, 90)
            } else {
                (60, 15)
            };
            let limit = Duration::from_secs(match conpty.variant() {
                ConptyVariant::System => system,
                ConptyVariant::Bundled => bundled,
            });
            let variant = conpty.variant().name();
            let mut windows_over_budget = false;
            if producer == "cmd-type" {
                match raw_cmd(conpty, &path) {
                    Ok((elapsed, vt_bytes)) => {
                        windows_over_budget = elapsed >= limit;
                        eprintln!(
                            "burst producer=windows-cmd backend={variant} bytes={bytes} elapsed_ms={} budget_ms={} within_budget={} exit=Ok(0) final_line=true vt_bytes={vt_bytes}",
                            elapsed.as_millis(),
                            limit.as_millis(),
                            !windows_over_budget
                        );
                    }
                    Err(error) => {
                        failures.push(format!("Windows {variant} control failed: {error}"))
                    }
                }
            }
            let start = Instant::now();
            let options = SessionOptions {
                conpty: Some(conpty),
                program: Some(program.clone()),
                args: args.clone(),
                ..SessionOptions::default()
            };
            let (session, events) = match try_open_with(options) {
                Ok(pair) => pair,
                Err(error) => {
                    failures.push(format!("{producer} {variant} ConPTY did not open: {error}"));
                    continue;
                }
            };

            // Observe completion even when the budget has already elapsed.
            // The watchdog bounds a stalled backend even for the advisory shell check.
            let (exit, changes) =
                observe_exit(&events, BURST_WATCHDOG.saturating_sub(start.elapsed()));
            let took = start.elapsed();
            let marker = exit == Ok(0)
                && session
                    .snapshot()
                    .lines
                    .iter()
                    .any(|line| line.text() == "end of burst");
            session.close();
            let within_budget = took < limit;
            eprintln!(
                "burst producer={producer} backend={variant} bytes={bytes} elapsed_ms={} budget_ms={} within_budget={within_budget} exit={exit:?} final_line={marker} changes={changes}",
                took.as_millis(),
                limit.as_millis()
            );
            if producer == "cmd-type" && windows_over_budget {
                eprintln!(
                    "cmd-limit backend={variant} applicable=false reason=raw-windows-cmd-exceeded-original-budget"
                );
            }
            // CI reports the release-mode system shell latency in its own check.
            // The exit status and final screen line are required for every producer.
            let advisory = !cfg!(debug_assertions)
                && producer == "cmd-type"
                && conpty.variant() == ConptyVariant::System;
            if exit != Ok(0) || !marker || (!within_budget && !windows_over_budget && !advisory) {
                failures.push(format!("{producer} {variant}: {took:.1?}, exit {exit:?}, final line {marker}, budget {limit:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

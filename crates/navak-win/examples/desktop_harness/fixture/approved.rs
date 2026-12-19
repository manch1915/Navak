//! Exercise an external grant with three processes: source, authority and disposable capture child.
use super::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowDisplayAffinity, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR,
    WDA_NONE,
};

fn affinity(hwnd: HWND) -> Result<u32> {
    let mut value = 0;
    // SAFETY: the caller supplies the source's verified synthetic top-level window.
    if unsafe { GetWindowDisplayAffinity(hwnd, &raw mut value) } == 0 {
        return Err(win_error("GetWindowDisplayAffinity").into());
    }
    Ok(value)
}
use navak_desktop::approved_capture::{ApprovedRender, CaptureError, capture_approved_png};
use navak_desktop::scale::ScaleLimits;
use navak_win::pipe_peer::PeerProcess;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::windows::process::CommandExt,
    process::Stdio,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
};
use windows_sys::Win32::{System::StationsAndDesktops::OpenDesktopW, UI::HiDpi::GetDpiForWindow};

#[derive(Serialize, Deserialize)]
struct Statement {
    desk: String,
    pid: u32,
    created: SystemTime,
    hwnd: isize,
    tid: u32,
    dpi: u32,
    bounds: [i32; 4],
    mask: [i32; 4],
    pixels: [u8; 32],
    masked_png: [u8; 32],
}
fn rect(r: Rect) -> [i32; 4] {
    [r.x, r.y, r.width, r.height]
}
fn physical([x, y, width, height]: [i32; 4]) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

pub(in super::super) fn source() -> Result<()> {
    // SAFETY: only compare the foreground handle.
    let before = unsafe { GetForegroundWindow() };
    let desk = PrivateDesktop::create()?;
    let name = PrivateDesktop::name(desk.0)?;
    let pause = AtomicU8::new(0);
    let result = thread::scope(|s| {
        s.spawn(|| {
            gui(&desk, Some(&pause), |window, _, password| {
                let held = PeerProcess::open(std::process::id())?;
                let hwnd = window.checked()?;
                let frame = frame::capture(window)?;
                let mask = password.bounds()?;
                let mut png = Vec::new();
                frame.write_masked_png(ScaleLimits::default(), &[mask], &mut png)?;
                let stmt = Statement {
                    desk: name,
                    pid: held.pid(),
                    created: held.created_at()?,
                    hwnd: hwnd as isize,
                    tid: window.owner_thread,
                    // SAFETY: fixture-owned HWND with independently checked identity.
                    dpi: unsafe { GetDpiForWindow(hwnd) },
                    bounds: rect(frame.source),
                    mask: rect(mask),
                    pixels: Sha256::digest(frame.bgra).into(),
                    masked_png: Sha256::digest(png).into(),
                };
                let mut out = std::io::stdout().lock();
                serde_json::to_writer(&mut out, &stmt)?;
                out.write_all(b"\n")?;
                out.flush()?;
                let mut stdin = std::io::stdin().lock();
                let mut cmd = [0];
                while stdin.read(&mut cmd)? == 1 {
                    let value = match cmd[0] {
                        b'M' => WDA_MONITOR,
                        b'E' => WDA_EXCLUDEFROMCAPTURE,
                        b'N' => WDA_NONE,
                        _ => break,
                    };
                    // SAFETY: the source changes only its own verified top-level fixture window.
                    if unsafe { SetWindowDisplayAffinity(window.checked()?, value) } == 0 {
                        return Err(win_error("SetWindowDisplayAffinity").into());
                    }
                    writeln!(out, "{}", affinity(window.checked()?)?)?;
                    out.flush()?;
                }
                if cmd[0] == b'P' {
                    pause.store(1, Ordering::Release);
                    let until = Instant::now() + Duration::from_secs(3);
                    while pause.load(Ordering::Acquire) != 2 && Instant::now() < until {
                        thread::sleep(Duration::from_millis(2));
                    }
                    check(
                        pause.load(Ordering::Acquire) == 2,
                        "window did not stop pumping",
                    )?;
                    out.write_all(b"paused\n")?;
                    out.flush()?;
                    stdin.read_exact(&mut cmd)?;
                }
                Ok(())
            })
        })
        .join()
    });
    desk.close()?;
    check(
        // SAFETY: compare only, after our private window is destroyed.
        unsafe { GetForegroundWindow() } == before,
        "source changed foreground",
    )?;
    result.map_err(|_| "external source panicked")?
}

pub(in super::super) fn run_clean_authority() -> Result<()> {
    let job = navak_win::Job::new()?;
    let mut child = navak_win::spawn::command(std::env::current_exe()?)
        .arg("--approved-test-authority")
        .stdin(Stdio::piped())
        .spawn()?;
    if let Err(err) = job.assign(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err.into());
    }
    child
        .stdin
        .take()
        .ok_or("authority start pipe")?
        .write_all(b"A")?;
    let status = child.wait()?;
    let accounting = job.accounting()?;
    println!(
        "Clean authority job: {} total processes, {} remaining.",
        accounting.total_processes, accounting.active_processes
    );
    check(
        accounting.active_processes == 0,
        "capture job retained a process",
    )?;
    check(status.success(), "isolated capture authority failed")
}

pub(in super::super) fn authority_entry() -> Result<()> {
    let mut start = [0];
    std::io::stdin().read_exact(&mut start)?;
    check(start == *b"A", "missing test job handoff")?;
    external()
}

fn external() -> Result<()> {
    // SAFETY: compare only the handle before and after the private-desktop suite.
    let before = unsafe { GetForegroundWindow() };
    let job = navak_win::Job::new()?;
    let mut target = navak_win::spawn::command(std::env::current_exe()?)
        .arg("--approved-test-source")
        .creation_flags(navak_win::spawn::no_window_flags(
            navak_win::CREATE_SUSPENDED,
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Err(e) = job.assign(&target) {
        let _ = target.kill();
        let _ = target.wait();
        return Err(e.into());
    }
    navak_win::resume_process(target.id())?;
    let mut input = target.stdin.take().ok_or("external source stdin")?;
    let mut output = BufReader::new(target.stdout.take().ok_or("external source stdout")?);
    let mut line = String::new();
    output.read_line(&mut line)?;
    let stmt: Statement = serde_json::from_str(&line)?;
    check(
        stmt.pid == target.id()
            && stmt
                .desk
                .starts_with(&format!("NavakDesktopHarness-{}-", target.id())),
        "wrong source desktop",
    )?;
    let name = wide(&stmt.desk);
    // SAFETY: the authenticated fixture supplied its own private desktop. No switching right.
    let handle = unsafe {
        OpenDesktopW(
            name.as_ptr(),
            0,
            0,
            DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS | DESKTOP_ENUMERATE | DESKTOP_CREATEWINDOW,
        )
    };
    check(!handle.is_null(), "external desktop unavailable")?;
    let desk = PrivateDesktop(handle, true);
    let result = thread::scope(|s| {
        s.spawn(|| {
            desk.attach_thread()?;
            let held = PeerProcess::open(target.id())?;
            let approved = ApprovedRender {
                pid: stmt.pid,
                created: stmt.created,
                hwnd: stmt.hwnd,
                tid: stmt.tid,
                dpi: stmt.dpi,
                bounds: physical(stmt.bounds),
                revision: 1,
                bgra_sha256: stmt.pixels,
                masks: vec![physical(stmt.mask)],
            };
            let stop = AtomicBool::new(false);
            let capture = || {
                capture_approved_png(
                    &held,
                    || Some(approved.clone()),
                    ScaleLimits::default(),
                    &stop,
                )
            };
            let result = capture()?;
            check(
                <[u8; 32]>::from(Sha256::digest(&result.png)) == stmt.masked_png,
                "external protected PNG differs from sovereign fixture",
            )?;
            println!(
                "Separate source {} and authority {}: {:?}, masked PNG matches source.",
                stmt.pid,
                std::process::id(),
                result.backend
            );
            let start_handles = frame::handles()?;
            for _ in 0..6 {
                let repeat = capture()?;
                check(repeat.png == result.png,"external window changed during the handle series")?;
            }
            let end_handles = frame::handles()?;
            println!("Clean authority process/GDI handles across six captures: {start_handles:?} -> {end_handles:?}.");
            check(end_handles == start_handles,"clean authority handle count changed")?;
            let hwnd = approved.hwnd as HWND;
            check(affinity(hwnd)? == WDA_NONE, "ordinary fixture has display protection")?;
            for (command, value) in [
                (b'M', WDA_MONITOR),
                (b'E', WDA_EXCLUDEFROMCAPTURE),
                (b'N', WDA_NONE),
            ] {
                input.write_all(&[command])?;
                input.flush()?;
                line.clear();
                output.read_line(&mut line)?;
                check(
                    line.trim().parse::<u32>()? == value && affinity(hwnd)? == value,
                    "external display affinity did not match source",
                )?;
                if value != WDA_NONE {
                    let mut calls = 0;
                    let denied = capture_approved_png(&held, || {
                        calls += 1;
                        // Even a broken guard cannot start a child for this protected window.
                        (calls == 1).then(|| approved.clone())
                    }, ScaleLimits::default(), &stop);
                    check(matches!(denied, Err(CaptureError::Unavailable)) && calls == 1,
                        "protected window passed pre-capture validation")?;
                    println!("External display affinity {value:#04x} denied before child activation, provider calls {calls}.");
                }
            }
            let before_handles = frame::handles()?;
            input.write_all(b"P")?;
            input.flush()?;
            line.clear();
            output.read_line(&mut line)?;
            check(
                line.trim() == "paused",
                "source never paused its message pump",
            )?;
            let cancelled = thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(350));
                    stop.store(true, Ordering::Release)
                });
                capture()
            });
            check(
                matches!(cancelled, Err(CaptureError::Cancelled)),
                "paused capture ignored cancellation",
            )?;
            stop.store(false, Ordering::Release);
            let begin = Instant::now();
            let expired = capture();
            check(
                matches!(
                    expired,
                    Err(CaptureError::Native("window capture worker deadline"))
                ),
                "stalled worker did not reach deadline",
            )?;
            println!(
                "Stalled external capture cancelled; next worker deadline in {:?}.",
                begin.elapsed()
            );
            let after_handles=frame::handles()?;
            check(after_handles.0<=before_handles.0 && after_handles.1<=before_handles.1,
                "capture worker left process or GDI handles after cancellation or deadline")?;
            println!("Authority process/GDI handles across cancellation and deadline: {before_handles:?} -> {after_handles:?}.");
            input.write_all(b"Q")?;
            input.flush()?;
            check(
                target.wait()?.success(),
                "source failed to close its desktop",
            )?;
            check(
                matches!(capture(), Err(CaptureError::Unavailable)),
                "closed external source released a frame",
            )?;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        })
        .join()
    });
    desk.close()?;
    drop(job);
    check(
        // SAFETY: no access to the foreground window's contents.
        unsafe { GetForegroundWindow() } == before,
        "external suite changed foreground",
    )?;
    result.map_err(|_| "external capture authority panicked")?
}

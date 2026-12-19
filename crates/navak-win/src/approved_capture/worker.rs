use std::{
    io::{self, Read, Write},
    os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    process::{Child, ExitCode, Stdio},
    thread,
    time::{Duration, Instant, SystemTime},
};

use navak_core::desktop::geometry::Rect;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{
        CompareObjectHandles, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    System::{
        JobObjects::IsProcessInJob,
        Pipes::GetNamedPipeServerProcessId,
        StationsAndDesktops::{
            CloseDesktop, DESKTOP_CREATEWINDOW, DESKTOP_ENUMERATE, DESKTOP_READOBJECTS,
            DESKTOP_WRITEOBJECTS, GetThreadDesktop, GetUserObjectInformationW, OpenDesktopW,
            SetThreadDesktop, UOI_NAME,
        },
        Threading::{GetCurrentProcess, GetCurrentThreadId, WaitForSingleObject},
    },
    UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
};

use super::{
    ApprovedRender, CaptureBackend, CaptureError, EncodedWindow, MaskedEncoder, Result,
    capture_in_worker,
};
use crate::{Job, pipe_peer::PeerProcess};

const SWITCH: &str = "--internal-window-capture-worker";
const DEADLINE: Duration = Duration::from_secs(6);
const MAX_REQUEST: usize = 512 * 1024;

#[derive(Serialize, Deserialize)]
struct Request {
    desktop: Vec<u16>,
    process: (u32, SystemTime),
    window: (isize, u32, u32),
    bounds: [i32; 4],
    revision: u64,
    digest: [u8; 32],
    masks: Vec<[i32; 4]>,
    limits: (u32, u64),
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
fn unavailable<E>(_: E) -> CaptureError {
    CaptureError::Unavailable
}

fn desktop_name() -> Result<Vec<u16>> {
    let mut text = [0u16; 256];
    let mut bytes = 0;
    // SAFETY: borrowed desktop of the current thread and a bounded writable UTF-16 buffer.
    let ok = unsafe {
        GetUserObjectInformationW(
            GetThreadDesktop(GetCurrentThreadId()),
            UOI_NAME,
            text.as_mut_ptr().cast(),
            size_of_val(&text) as u32,
            &raw mut bytes,
        )
    };
    if ok == 0 || bytes < 4 || bytes as usize > size_of_val(&text) || bytes % 2 != 0 {
        return Err(CaptureError::Unavailable);
    }
    let name = &text[..bytes as usize / 2];
    if name.last() != Some(&0) || name[..name.len() - 1].contains(&0) {
        return Err(CaptureError::Unavailable);
    }
    Ok(name.to_vec())
}

struct Worker {
    child: Child,
    job: Job,
}
impl Drop for Worker {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub(super) fn request(
    approved: &ApprovedRender,
    limits: (u32, u64),
    max_output: u64,
    mut active: impl FnMut() -> Result<()>,
) -> Result<EncodedWindow> {
    let request = Request {
        desktop: desktop_name()?,
        process: (approved.pid, approved.created),
        window: (approved.hwnd, approved.tid, approved.dpi),
        bounds: rect(approved.bounds),
        revision: approved.revision,
        digest: approved.bgra_sha256,
        masks: approved.masks.iter().copied().map(rect).collect(),
        limits,
    };
    let bytes = serde_json::to_vec(&request).map_err(unavailable)?;
    if bytes.len() > MAX_REQUEST {
        return Err(CaptureError::Unavailable);
    }
    active()?;
    let job = Job::new().map_err(unavailable)?;
    let child = crate::spawn::command(std::env::current_exe().map_err(unavailable)?)
        .arg(SWITCH)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(unavailable)?;
    let mut worker = Worker { child, job };
    worker.job.assign(&worker.child).map_err(unavailable)?;
    // The standard streams alone are insufficient authority. Only this launcher transfers an
    // additional private read endpoint into this particular child. A general-purpose process
    // launcher cannot submit a render attestation by writing JSON to the worker's stdin.
    let (grant_reader, mut input) = io::pipe().map_err(unavailable)?;
    // SAFETY: borrowed, live source and child handles. The duplicate exists only in that child.
    let remote = unsafe { duplicate(grant_reader.as_raw_handle(), worker.child.as_raw_handle()) }?;
    drop(grant_reader);
    let mut bootstrap = worker.child.stdin.take().ok_or(CaptureError::Unavailable)?;
    bootstrap
        .write_all(&(remote as usize).to_le_bytes())
        .map_err(unavailable)?;
    drop(bootstrap);
    let output = worker
        .child
        .stdout
        .take()
        .ok_or(CaptureError::Unavailable)?;
    let reply = thread::scope(move |scope| {
        // The local guard is destroyed before the scope joins either pipe thread on any error or panic.
        let mut worker = worker;
        let writer = scope.spawn(move || input.write_all(&bytes));
        let reader = scope.spawn(move || {
            let mut result = Vec::new();
            output.take(max_output + 1).read_to_end(&mut result)?;
            Ok::<_, io::Error>(result)
        });
        let deadline = Instant::now() + DEADLINE;
        loop {
            active()?;
            if Instant::now() >= deadline {
                return Err(CaptureError::Native("window capture worker deadline"));
            }
            // SAFETY: this process handle stays live until our child is reaped.
            match unsafe { WaitForSingleObject(worker.child.as_raw_handle(), 20) } {
                WAIT_OBJECT_0 => break,
                WAIT_TIMEOUT => {}
                _ => return Err(CaptureError::Unavailable),
            }
        }
        if !worker.child.wait().map_err(unavailable)?.success() {
            return Err(CaptureError::Unavailable);
        }
        writer.join().map_err(unavailable)?.map_err(unavailable)?;
        reader.join().map_err(unavailable)?.map_err(unavailable)
    })?;
    if reply.len() as u64 > max_output {
        return Err(CaptureError::Unavailable);
    }
    let end = reply
        .iter()
        .take(160)
        .position(|&c| c == b'\n')
        .ok_or(CaptureError::Unavailable)?;
    let backend: CaptureBackend = serde_json::from_slice(&reply[..end]).map_err(unavailable)?;
    if !reply[end + 1..].starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(CaptureError::Unavailable);
    }
    let mut png = reply;
    png.drain(..=end);
    Ok(EncodedWindow { png, backend })
}

fn pipe_server(pipe: &impl AsHandle) -> Result<u32> {
    let mut pid = 0;
    // SAFETY: stdio handle is borrowed; Windows checks that this is a connected pipe.
    let ok = unsafe { GetNamedPipeServerProcessId(pipe.as_handle().as_raw_handle(), &raw mut pid) };
    if ok == 0 || pid == 0 {
        return Err(CaptureError::Unavailable);
    }
    Ok(pid)
}

// Caller supplies a source handle value for Windows to validate, and a borrowed target process.
// When the target is this process the returned duplicate is owned by the caller.
unsafe fn duplicate(source: HANDLE, target: HANDLE) -> Result<HANDLE> {
    let mut result = std::ptr::null_mut();
    // SAFETY: DuplicateHandle validates the handle numbers and writes one duplicate to result.
    if unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            source,
            target,
            &raw mut result,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        return Err(CaptureError::Unavailable);
    }
    Ok(result)
}

fn grant_pipe(parent: u32) -> Result<std::fs::File> {
    let mut ticket = [0u8; size_of::<usize>()];
    io::stdin().read_exact(&mut ticket).map_err(unavailable)?;
    // SAFETY: the OS validates even an invalid bootstrap value, and the new duplicate is
    // owned locally. Never close or borrow the untrusted numeric handle directly.
    let handle = unsafe { duplicate(usize::from_le_bytes(ticket) as _, GetCurrentProcess()) }?;
    // SAFETY: DuplicateHandle succeeded and this process now owns the fresh duplicate.
    let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
    if pipe_server(&owned)? != parent {
        return Err(CaptureError::Unavailable);
    }
    for stdio in [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ] {
        // SAFETY: compare the live local duplicate against OS standard handles; no content read.
        if unsafe { CompareObjectHandles(handle, stdio) } != 0 {
            return Err(CaptureError::Unavailable);
        }
    }
    Ok(owned.into())
}

/// Dispatches only the private capture child before normal process startup. It
/// requires both pipes to originate in a live instance of this same executable
/// and a job-assigned child. An ordinary invocation returns `None`.
pub fn capture_worker_entry(encode: MaskedEncoder) -> Option<ExitCode> {
    if !std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from(SWITCH)])
    {
        return None;
    }
    Some(if run(encode).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn run(encode: MaskedEncoder) -> Result<()> {
    let pid = pipe_server(&io::stdin())?;
    if pipe_server(&io::stdout())? != pid || pid == std::process::id() {
        return Err(CaptureError::Unavailable);
    }
    let parent = PeerProcess::open(pid).map_err(unavailable)?;
    let me = PeerProcess::open(std::process::id()).map_err(unavailable)?;
    if !parent.is_running().map_err(unavailable)?
        || parent.created_at().map_err(unavailable)? > me.created_at().map_err(unavailable)?
        || parent.image_path().map_err(unavailable)? != me.image_path().map_err(unavailable)?
    {
        return Err(CaptureError::Unavailable);
    }
    // Until assignment the child waits only for its private handoff; parent exit closes stdin.
    let input = grant_pipe(pid)?;
    let mut in_job = 0;
    // SAFETY: test this process's actual membership, without relying on caller-provided data.
    if unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &raw mut in_job) } == 0
        || in_job == 0
    {
        return Err(CaptureError::Unavailable);
    }
    let mut buf = Vec::new();
    input
        .take((MAX_REQUEST + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(unavailable)?;
    if buf.len() > MAX_REQUEST {
        return Err(CaptureError::Unavailable);
    }
    let req: Request = serde_json::from_slice(&buf).map_err(unavailable)?;
    if !(2..=256).contains(&req.desktop.len())
        || req.desktop.last() != Some(&0)
        || req.desktop[..req.desktop.len() - 1].contains(&0)
        || req.masks.len() > 8192
    {
        return Err(CaptureError::Unavailable);
    }
    // SAFETY: checked, terminated desktop name on the inherited window station. No SWITCHDESKTOP right.
    let desk = unsafe {
        OpenDesktopW(
            req.desktop.as_ptr(),
            0,
            0,
            DESKTOP_ENUMERATE | DESKTOP_READOBJECTS | DESKTOP_CREATEWINDOW | DESKTOP_WRITEOBJECTS,
        )
    };
    if desk.is_null() {
        return Err(CaptureError::Unavailable);
    }
    let handle = desk as usize;
    let result = thread::scope(|s| {
        s.spawn(move || {
            // SAFETY: new worker before window/COM creation; main closes this desktop only after join.
            if unsafe { SetThreadDesktop(handle as _) } == 0 {
                return Err(CaptureError::Unavailable);
            }
            // SAFETY: restrict geometry reads on this dedicated thread to physical coordinates.
            if unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
                .is_null()
            {
                return Err(CaptureError::Unavailable);
            }
            if desktop_name()? != req.desktop {
                return Err(CaptureError::Unavailable);
            }
            let approved = ApprovedRender {
                pid: req.process.0,
                created: req.process.1,
                hwnd: req.window.0,
                tid: req.window.1,
                dpi: req.window.2,
                bounds: physical(req.bounds),
                revision: req.revision,
                bgra_sha256: req.digest,
                masks: req.masks.into_iter().map(physical).collect(),
            };
            capture_in_worker(&approved, req.limits, encode)
        })
        .join()
    });
    // SAFETY: worker detached by exiting; this closes only the handle we opened.
    if unsafe { CloseDesktop(desk) } == 0 {
        return Err(CaptureError::Unavailable);
    }
    let result = result.map_err(unavailable)??;
    if !parent.is_running().map_err(unavailable)? {
        return Err(CaptureError::Unavailable);
    }
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &result.backend).map_err(unavailable)?;
    out.write_all(b"\n")
        .and_then(|_| out.write_all(&result.png))
        .and_then(|_| out.flush())
        .map_err(unavailable)
}

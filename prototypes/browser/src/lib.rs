//! Shared pieces of the embedded-browser prototype: process trees and their
//! memory, a kill-on-close job, the helper's line protocol, a local HTTP
//! server, a foreground-window trace and window captures.

#![allow(clippy::missing_safety_doc)]

pub mod artifact_policy;
pub mod browser_process;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Value, json};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowThreadProcessId,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// `CREATE_NO_WINDOW`: children get no console window.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// One process as the system snapshot sees it.
#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub exe: String,
}

/// All processes right now.
pub fn snapshot() -> Result<Vec<ProcInfo>> {
    let mut out = Vec::new();
    // SAFETY: plain Toolhelp snapshot; the handle is closed below and the
    // entry struct carries its own size as the API requires.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            out.push(ProcInfo {
                pid: entry.th32ProcessID,
                ppid: entry.th32ParentProcessID,
                exe: String::from_utf16_lossy(&entry.szExeFile[..len]),
            });
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    Ok(out)
}

/// Creation time of `pid` as a raw FILETIME value; `None` when it is gone or
/// cannot be opened. Guards against a PID being reused.
pub fn creation_time(pid: u32) -> Option<u64> {
    // SAFETY: the handle is closed before returning; the out-params are
    // local FILETIMEs.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let r = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
        let mut code = 0u32;
        let alive = GetExitCodeProcess(h, &mut code).is_ok() && code == 259;
        let _ = CloseHandle(h);
        r.ok()?;
        alive.then_some(((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64)
    }
}

/// Memory of one process in bytes: private commit, working set, private
/// working set.
#[derive(Clone, Copy, Debug, Default)]
pub struct Mem {
    pub private: u64,
    pub working_set: u64,
    pub private_ws: u64,
}

pub fn memory(pid: u32) -> Option<Mem> {
    // SAFETY: the counters struct is sized for EX2 and passed with that
    // size; the handle is closed before returning.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut c = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        let r = GetProcessMemoryInfo(
            h,
            &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        );
        let _ = CloseHandle(h);
        r.ok()?;
        Some(Mem {
            private: c.PrivateUsage as u64,
            working_set: c.WorkingSetSize as u64,
            private_ws: c.PrivateWorkingSetSize as u64,
        })
    }
}

/// Every descendant of `root` (and `root` itself) in `procs`. A process
/// only counts as a child when it started after its parent: the parent PID
/// in the snapshot can be stale and reused.
pub fn tree(procs: &[ProcInfo], root: u32) -> Vec<ProcInfo> {
    let mut keep: BTreeSet<u32> = BTreeSet::from([root]);
    let mut born: BTreeMap<u32, u64> = BTreeMap::new();
    let mut created = |pid: u32| {
        *born
            .entry(pid)
            .or_insert_with(|| creation_time(pid).unwrap_or(u64::MAX))
    };
    loop {
        let before = keep.len();
        for p in procs {
            if keep.contains(&p.ppid)
                && !keep.contains(&p.pid)
                && p.pid != p.ppid
                && created(p.pid) >= created(p.ppid)
            {
                keep.insert(p.pid);
            }
        }
        if keep.len() == before {
            break;
        }
    }
    procs
        .iter()
        .filter(|p| keep.contains(&p.pid))
        .cloned()
        .collect()
}

/// Memory of a set of processes, summed and per process.
pub fn tree_memory(procs: &[ProcInfo]) -> Value {
    let mut sum = Mem::default();
    let mut rows = Vec::new();
    let mut by_exe: BTreeMap<String, usize> = BTreeMap::new();
    for p in procs {
        let m = memory(p.pid).unwrap_or_default();
        sum.private += m.private;
        sum.working_set += m.working_set;
        sum.private_ws += m.private_ws;
        *by_exe.entry(p.exe.clone()).or_default() += 1;
        rows.push(json!({"pid": p.pid, "ppid": p.ppid, "exe": p.exe,
            "private_mb": mb(m.private), "ws_mb": mb(m.working_set), "private_ws_mb": mb(m.private_ws)}));
    }
    json!({
        "count": procs.len(),
        "by_exe": by_exe,
        "private_mb": mb(sum.private),
        "ws_mb": mb(sum.working_set),
        "private_ws_mb": mb(sum.private_ws),
        "processes": rows,
    })
}

pub fn mb(bytes: u64) -> f64 {
    (bytes as f64 / 1_048_576.0 * 10.0).round() / 10.0
}

/// A job object that kills everything in it when its last handle closes.
pub struct Job(pub HANDLE);

// SAFETY: a job handle is a kernel handle, usable from any thread.
unsafe impl Send for Job {}

impl Job {
    pub fn new() -> Result<Self> {
        // SAFETY: anonymous job; the limit struct is fully initialised and
        // passed with its own size.
        unsafe {
            let h = CreateJobObjectW(None, windows::core::PCWSTR::null())?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
            Ok(Self(h))
        }
    }

    pub fn assign(&self, child: &Child) -> Result<()> {
        // SAFETY: both handles are live: the job is ours, the process handle
        // belongs to `child`, which outlives the call.
        unsafe { AssignProcessToJobObject(self.0, HANDLE(child.as_raw_handle()))? };
        Ok(())
    }

    /// PIDs the job currently holds.
    pub fn pids(&self) -> Result<Vec<u32>> {
        // Header: two u32 counters, then an array of ULONG_PTR ids.
        let mut buf = vec![0usize; 1026];
        // SAFETY: `buf` is large enough for the header plus 1024 ids and is
        // passed with its byte length.
        unsafe {
            QueryInformationJobObject(
                Some(self.0),
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr() as *mut _,
                (buf.len() * size_of::<usize>()) as u32,
                None,
            )?;
        }
        let in_list = (buf[0] >> 32) as usize;
        Ok(buf[1..1 + in_list.min(1024)]
            .iter()
            .map(|p| *p as u32)
            .collect())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: closing our own handle; kill-on-close ends the members.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The helper process and its line protocol: commands in on stdin, JSON
/// events out on stdout.
pub struct Helper {
    pub child: Child,
    stdin: ChildStdin,
    events: Receiver<Value>,
    next_id: u64,
    pub log: Arc<Mutex<Vec<Value>>>,
}

pub fn helper_exe() -> Result<PathBuf> {
    let me = std::env::current_exe()?;
    Ok(me.with_file_name("browser_helper.exe"))
}

impl Helper {
    /// Starts the helper with `args`, puts it in `job` before it does
    /// anything (it waits for `go`), with no console window.
    pub fn spawn(args: &[String], job: &Job) -> Result<Self> {
        let mut child = Command::new(helper_exe()?)
            .args(args)
            .env_remove("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS")
            .env_remove("WEBVIEW2_USER_DATA_FOLDER")
            .env_remove("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .context("spawn helper")?;
        job.assign(&child)?;
        let stdin = child.stdin.take().context("helper stdin")?;
        let stdout = child.stdout.take().context("helper stdout")?;
        let (tx, events) = channel();
        let log = Arc::new(Mutex::new(Vec::new()));
        let log_in = log.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let value: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|_| json!({"ev": "raw", "line": line}));
                if let Ok(mut l) = log_in.lock() {
                    l.push(value.clone());
                }
                if tx.send(value).is_err() {
                    break;
                }
            }
        });
        let mut helper = Self {
            child,
            stdin,
            events,
            next_id: 1,
            log,
        };
        helper.raw("go")?;
        Ok(helper)
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    fn raw(&mut self, line: &str) -> Result<()> {
        writeln!(self.stdin, "{line}")?;
        self.stdin.flush()?;
        Ok(())
    }

    /// Waits for the next event named `ev`, dropping others (they stay in
    /// `log`).
    pub fn wait_event(&self, ev: &str, timeout: Duration) -> Result<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(v) if v["ev"] == ev => return Ok(v),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => bail!("timeout waiting for {ev}"),
                Err(RecvTimeoutError::Disconnected) => {
                    bail!("helper closed stdout waiting for {ev}")
                }
            }
        }
    }

    /// Sends a command and waits for its reply.
    pub fn call(&mut self, verb: &str, rest: &str, timeout: Duration) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.raw(&format!("{id} {verb} {rest}"))?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(v) if v["ev"] == "reply" && v["id"] == id => return Ok(v),
                Ok(_) => {}
                Err(_) => bail!("no reply to {verb} {rest}"),
            }
        }
    }

    /// A CDP call; returns the parsed result or an error with its text.
    pub fn cdp(&mut self, method: &str, params: Value) -> Result<Value> {
        let v = self.call(
            "cdp",
            &format!("{method} {params}"),
            Duration::from_secs(20),
        )?;
        if v["ok"] == true {
            Ok(v["result"].clone())
        } else {
            Err(anyhow!("{method}: {}", v["error"]))
        }
    }

    /// `Runtime.evaluate` of an expression, returning its value.
    pub fn eval(&mut self, expr: &str) -> Result<Value> {
        let r = self.cdp(
            "Runtime.evaluate",
            json!({"expression": expr, "returnByValue": true}),
        )?;
        Ok(r["result"]["value"].clone())
    }

    /// Waits for the process to exit; returns whether it did in time.
    pub fn wait_exit(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

/// Which of the processes recorded as `(pid, creation time)` still run.
pub fn still_alive(recorded: &[(u32, u64, String)]) -> Vec<Value> {
    recorded
        .iter()
        .filter(|(pid, created, _)| creation_time(*pid) == Some(*created))
        .map(|(pid, _, exe)| json!({"pid": pid, "exe": exe}))
        .collect()
}

/// Records the helper's process tree with creation times.
pub fn record_tree(root: u32) -> Result<Vec<(u32, u64, String)>> {
    let procs = snapshot()?;
    Ok(tree(&procs, root)
        .into_iter()
        .filter_map(|p| creation_time(p.pid).map(|c| (p.pid, c, p.exe)))
        .collect())
}

/// The local test page. The button sits at a fixed place so a click by
/// coordinates can hit it: centre (140, 160) in CSS pixels.
pub const PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Navak proto page</title>
<style>html,body{margin:0;height:100%;background:#2050ff;color:#fff;font:16px sans-serif;overflow:hidden}
#btn{position:absolute;left:40px;top:120px;width:200px;height:80px;background:#ffd000;color:#000;border:0;font-size:18px}
#inp{position:absolute;left:40px;top:240px;width:200px}</style></head>
<body><h1>Embedded browser prototype</h1><p>Local page served from 127.0.0.1.</p>
<button id="btn">Click me</button><input id="inp">
<script>
window.__clicks=0;window.__keys=0;window.__events=[];
btn.addEventListener('click',function(){window.__clicks++;document.title='clicked '+window.__clicks;});
addEventListener('keydown',function(e){window.__keys++;window.__events.push('key:'+e.key);});
addEventListener('focus',function(){window.__events.push('focus');});
addEventListener('blur',function(){window.__events.push('blur');});
addEventListener('mousedown',function(e){window.__events.push('down:'+e.clientX+','+e.clientY);});
</script></body></html>"#;

/// Serves [`PAGE`] on 127.0.0.1 at an ephemeral port; returns the URL.
pub fn serve_page() -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let request = String::from_utf8_lossy(&buf);
                let (status, body) = if request.starts_with("GET / ") {
                    ("200 OK", PAGE)
                } else {
                    ("404 Not Found", "")
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    Ok(format!("http://127.0.0.1:{port}/"))
}

#[derive(serde::Serialize)]
struct ForegroundChange {
    t_ms: u128,
    hwnd: isize,
    pid: u32,
    class: String,
}

/// Samples `GetForegroundWindow` about every 5 ms and keeps the changes.
pub struct ForegroundTrace {
    stop: Arc<AtomicBool>,
    changes: Arc<Mutex<Vec<ForegroundChange>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

pub fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: any HWND value is accepted; the buffer is local.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: any HWND value is accepted; `pid` is a local out-param.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

impl ForegroundTrace {
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let changes = Arc::new(Mutex::new(Vec::new()));
        let (stop_in, changes_in) = (stop.clone(), changes.clone());
        let handle = std::thread::spawn(move || {
            let t0 = Instant::now();
            let mut last = isize::MIN;
            while !stop_in.load(Ordering::Relaxed) {
                // SAFETY: no preconditions.
                let fg = unsafe { GetForegroundWindow() };
                let raw = fg.0 as isize;
                if raw != last {
                    last = raw;
                    let entry = ForegroundChange {
                        t_ms: t0.elapsed().as_millis(),
                        hwnd: raw,
                        pid: window_pid(fg),
                        class: window_class(fg),
                    };
                    if let Ok(mut c) = changes_in.lock() {
                        c.push(entry);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Self {
            stop,
            changes,
            handle: Some(handle),
        }
    }

    /// Stops and reports: every change, and whether any foreground window
    /// belonged to one of `ours` (PIDs).
    pub fn finish(mut self, ours: &BTreeSet<u32>) -> Value {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let changes = self
            .changes
            .lock()
            .map(|mut c| std::mem::take(&mut *c))
            .unwrap_or_default();
        let ours_in_foreground = changes.iter().any(|change| ours.contains(&change.pid));
        json!({
            "changes": changes,
            "ours_in_foreground": ours_in_foreground,
        })
    }
}

/// The top-left corner just past the right and bottom edges of the virtual
/// desktop.
pub fn offscreen_origin() -> (i32, i32) {
    // SAFETY: no preconditions.
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    (x + w + 64, y + h + 64)
}

/// A window's own pixels (`PrintWindow` with `PW_RENDERFULLCONTENT`),
/// BGRA top-down.
pub struct Capture {
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u8>,
}

pub fn capture(hwnd: HWND) -> Result<Capture> {
    let mut rect = RECT::default();
    // SAFETY: all GDI objects are created here and released before return;
    // the DIB buffer is sized width*height*4 for a 32-bit top-down DIB.
    unsafe {
        GetWindowRect(hwnd, &mut rect)?;
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        if w <= 0 || h <= 0 {
            bail!("empty window");
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        let printed = PrintWindow(hwnd, mem, PRINT_WINDOW_FLAGS(2)).as_bool();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        SelectObject(mem, old);
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(bgra.as_mut_ptr() as *mut _),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !printed {
            bail!("PrintWindow failed");
        }
        if lines == 0 {
            bail!("GetDIBits failed");
        }
        Ok(Capture {
            width: w,
            height: h,
            bgra,
        })
    }
}

/// The window as DWM composes it (Windows.Graphics.Capture): child windows
/// and DirectComposition visuals in their real order, unlike `PrintWindow`,
/// which draws child windows over the parent regardless.
pub fn capture_composed(hwnd: HWND) -> Result<Capture> {
    use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        D3D11CreateDevice, ID3D11Device, ID3D11Resource, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::core::Interface;

    // SAFETY: COM/WinRT calls on objects created here; the staging texture
    // is mapped and unmapped within the block and rows are copied with the
    // driver's pitch.
    unsafe {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = interop.CreateForWindow(hwnd).context("CreateForWindow")?;
        let mut d3d: Option<ID3D11Device> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        )?;
        let d3d = d3d.context("no d3d device")?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            size,
        )
        .context("CreateFreeThreaded")?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        session.StartCapture().context("StartCapture")?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let frame = loop {
            if let Ok(f) = pool.TryGetNextFrame() {
                break f;
            }
            if Instant::now() > deadline {
                let _ = session.Close();
                let _ = pool.Close();
                bail!("no frame from Windows.Graphics.Capture in 3 s");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let tex: ID3D11Texture2D = access.GetInterface()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        let mut staging: Option<ID3D11Texture2D> = None;
        d3d.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging = staging.context("no staging texture")?;
        let ctx = d3d.GetImmediateContext()?;
        ctx.CopyResource(
            &staging.cast::<ID3D11Resource>()?,
            &tex.cast::<ID3D11Resource>()?,
        );
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let (w, h) = (desc.Width as i32, desc.Height as i32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for row in 0..h as usize {
            let src = std::slice::from_raw_parts(
                (mapped.pData as *const u8).add(row * mapped.RowPitch as usize),
                (w * 4) as usize,
            );
            bgra[row * (w * 4) as usize..(row + 1) * (w * 4) as usize].copy_from_slice(src);
        }
        ctx.Unmap(&staging, 0);
        let _ = frame.Close();
        let _ = session.Close();
        let _ = pool.Close();
        Ok(Capture {
            width: w,
            height: h,
            bgra,
        })
    }
}

impl Capture {
    pub fn save_png(&self, path: &Path) -> Result<()> {
        let mut rgba = self.bgra.clone();
        for px in rgba.chunks_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        write_png(path, self.width as u32, self.height as u32, &rgba)
    }

    /// Share of pixels in the rectangle `(x, y, w, h)` within `tol` of `rgb`.
    pub fn share(&self, (x, y, w, h): (i32, i32, i32, i32), rgb: (u8, u8, u8), tol: i32) -> f64 {
        let (mut hit, mut all) = (0u64, 0u64);
        for yy in y.max(0)..(y + h).min(self.height) {
            for xx in x.max(0)..(x + w).min(self.width) {
                let i = ((yy * self.width + xx) * 4) as usize;
                let (b, g, r) = (
                    self.bgra[i] as i32,
                    self.bgra[i + 1] as i32,
                    self.bgra[i + 2] as i32,
                );
                all += 1;
                if (r - rgb.0 as i32).abs() <= tol
                    && (g - rgb.1 as i32).abs() <= tol
                    && (b - rgb.2 as i32).abs() <= tol
                {
                    hit += 1;
                }
            }
        }
        if all == 0 {
            0.0
        } else {
            (hit as f64 / all as f64 * 1000.0).round() / 1000.0
        }
    }
}

pub fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> Result<()> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?;
    writer.write_image_data(rgba)?;
    Ok(())
}

/// A fresh temporary folder for one helper run's WebView2 user data.
pub fn temp_udf(tag: &str) -> Result<PathBuf> {
    anyhow::ensure!(
        !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid measurement tag"
    );
    fresh_temp(&format!("navak-browser-proto-{}-{tag}", std::process::id()))
}

/// The installed renderer's temporary folder is already within a unique engine
/// lease. Keep this component short for WebView2's own nested profile paths.
pub fn artifact_temp() -> Result<PathBuf> {
    fresh_temp(&format!("a{:x}", std::process::id()))
}

fn fresh_temp(prefix: &str) -> Result<PathBuf> {
    for attempt in 0..100 {
        let name = format!("{prefix}-{attempt}");
        let dir = std::env::temp_dir().join(name);
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    anyhow::bail!("could not allocate a fresh measurement profile")
}

/// Removes a user-data folder, retrying while WebView2 files are still
/// being released.
pub fn remove_udf(dir: &Path) -> bool {
    for _ in 0..20 {
        if std::fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

/// Results folder next to the package (`prototypes/browser/results`).
pub fn results_dir() -> Result<PathBuf> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("results");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

//! ConPTY from one of two places: kernel32 (the system's, Windows 10 19045 here) or Microsoft's
//! `conpty.dll` from the `Microsoft.Windows.Console.ConPTY` package, which starts the
//! `OpenConsole.exe` lying next to it instead of the system `conhost.exe`.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{HANDLE, HMODULE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Console::{COORD, HPCON};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, STARTUPINFOW,
};

type CreateFn = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> i32;
type ResizeFn = unsafe extern "system" fn(HPCON, COORD) -> i32;
type CloseFn = unsafe extern "system" fn(HPCON);

/// Which ConPTY a session uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    System,
    Bundled,
}

impl Variant {
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Bundled => "bundled",
        }
    }

    /// Process name of the console host this variant starts.
    pub fn host_exe(self) -> &'static str {
        match self {
            Self::System => "conhost.exe",
            Self::Bundled => "OpenConsole.exe",
        }
    }
}

/// The three ConPTY functions of one variant.
#[derive(Clone, Copy)]
pub struct Api {
    pub variant: Variant,
    create: CreateFn,
    resize: ResizeFn,
    close: CloseFn,
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

fn symbol(module: HMODULE, names: &[&str]) -> io::Result<unsafe extern "system" fn() -> isize> {
    for name in names {
        let c = format!("{name}\0");
        // SAFETY: `module` is a loaded module, `c` a NUL-terminated ANSI name.
        if let Some(f) = unsafe { GetProcAddress(module, c.as_ptr()) } {
            return Ok(f);
        }
    }
    Err(io::Error::other(format!("none of {names:?} is exported")))
}

impl Api {
    /// `dll` is the path of the bundled `conpty.dll`; `None` takes the system's from kernel32.
    pub fn load(dll: Option<&Path>) -> io::Result<Self> {
        let (variant, module, prefix) = match dll {
            None => {
                let name = wide(OsStr::new("kernel32.dll"));
                // SAFETY: NUL-terminated wide name; kernel32 is always loaded.
                let m = unsafe { GetModuleHandleW(name.as_ptr()) };
                (Variant::System, m, "")
            }
            Some(path) => {
                let name = wide(path.as_os_str());
                // SAFETY: NUL-terminated absolute path; altered search path makes the DLL's own
                // folder the place its dependencies are looked up in.
                let m = unsafe {
                    LoadLibraryExW(name.as_ptr(), ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH)
                };
                (Variant::Bundled, m, "Conpty")
            }
        };
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        let create = symbol(module, &[&format!("{prefix}CreatePseudoConsole"), "CreatePseudoConsole"])?;
        let resize = symbol(module, &[&format!("{prefix}ResizePseudoConsole"), "ResizePseudoConsole"])?;
        let close = symbol(module, &[&format!("{prefix}ClosePseudoConsole"), "ClosePseudoConsole"])?;
        // SAFETY: the exported functions have exactly these signatures (consoleapi.h / conpty.h).
        unsafe {
            Ok(Self {
                variant,
                create: std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateFn>(create),
                resize: std::mem::transmute::<unsafe extern "system" fn() -> isize, ResizeFn>(resize),
                close: std::mem::transmute::<unsafe extern "system" fn() -> isize, CloseFn>(close),
            })
        }
    }
}

fn coord(columns: u16, rows: u16) -> COORD {
    COORD {
        X: i16::try_from(columns).unwrap_or(i16::MAX),
        Y: i16::try_from(rows).unwrap_or(i16::MAX),
    }
}

fn hr(result: i32, api: &str) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::other(format!("{api} failed: HRESULT {result:#x}")))
    } else {
        Ok(())
    }
}

/// An open pseudoconsole; dropping closes it (may block until clients detach on Windows 10).
pub struct Console {
    api: Api,
    handle: HPCON,
}

// SAFETY: an HPCON is a pointer to a heap struct of handles; using it from another thread is
// what every terminal does (close from the waiter thread).
unsafe impl Send for Console {}

pub struct Pipes {
    pub input: File,
    pub output: File,
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read: HANDLE = ptr::null_mut();
    let mut write: HANDLE = ptr::null_mut();
    // SAFETY: live out-pointers; default security (not inheritable), default size.
    if unsafe { CreatePipe(&raw mut read, &raw mut write, ptr::null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fresh handles owned by us.
    Ok(unsafe { (OwnedHandle::from_raw_handle(read), OwnedHandle::from_raw_handle(write)) })
}

impl Console {
    pub fn new(api: Api, columns: u16, rows: u16) -> io::Result<(Self, Pipes)> {
        let (console_in, input) = pipe()?;
        let (output, console_out) = pipe()?;
        let mut handle: HPCON = 0;
        // SAFETY: open pipe handles, writable out-pointer; flags 0.
        let r = unsafe {
            (api.create)(
                coord(columns, rows),
                console_in.as_raw_handle(),
                console_out.as_raw_handle(),
                0,
                &raw mut handle,
            )
        };
        hr(r, "CreatePseudoConsole")?;
        Ok((
            Self { api, handle },
            Pipes {
                input: File::from(input),
                output: File::from(output),
            },
        ))
    }

    pub fn resize(&self, columns: u16, rows: u16) -> io::Result<()> {
        // SAFETY: open pseudoconsole.
        hr(unsafe { (self.api.resize)(self.handle, coord(columns, rows)) }, "ResizePseudoConsole")
    }

    /// Starts `command_line` attached to this console, created suspended inside `job`.
    pub fn spawn(&self, command_line: &str, cwd: Option<&Path>, job: &Job) -> io::Result<(OwnedHandle, u32)> {
        let mut line = wide(OsStr::new(command_line));
        let dir = cwd.map(|d| wide(d.as_os_str()));
        let jobs: Box<[HANDLE; 1]> = Box::new([job.0.as_raw_handle()]);
        let mut size = 0_usize;
        // SAFETY: sizing call.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &raw mut size) };
        let mut buffer = vec![0_usize; size.div_ceil(size_of::<usize>())];
        let list = buffer.as_mut_ptr().cast::<core::ffi::c_void>();
        // SAFETY: buffer of `size` bytes, aligned.
        if unsafe { InitializeProcThreadAttributeList(list, 2, 0, &raw mut size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            // SAFETY: initialised list; HPCON passed by value as documented; jobs outlive the list.
            unsafe {
                if windows_sys::Win32::System::Threading::UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    self.handle as *const core::ffi::c_void,
                    size_of::<HPCON>(),
                    ptr::null_mut(),
                    ptr::null(),
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                if windows_sys::Win32::System::Threading::UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                    jobs.as_ptr().cast(),
                    size_of_val(&*jobs),
                    ptr::null_mut(),
                    ptr::null(),
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            let startup = STARTUPINFOEXW {
                StartupInfo: STARTUPINFOW {
                    cb: size_of::<STARTUPINFOEXW>() as u32,
                    dwFlags: STARTF_USESTDHANDLES,
                    hStdInput: INVALID_HANDLE_VALUE,
                    hStdOutput: INVALID_HANDLE_VALUE,
                    hStdError: INVALID_HANDLE_VALUE,
                    // SAFETY: all-zero is the documented default for the rest.
                    ..unsafe { std::mem::zeroed() }
                },
                lpAttributeList: list,
            };
            // SAFETY: plain C struct.
            let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: live NUL-terminated buffers; no inheritance; extended startup info.
            let ok = unsafe {
                CreateProcessW(
                    ptr::null(),
                    line.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
                    ptr::null(),
                    dir.as_ref().map_or(ptr::null(), |d| d.as_ptr()),
                    (&raw const startup).cast(),
                    &raw mut info,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: fresh handles from CreateProcessW.
            let (process, thread) = unsafe {
                (OwnedHandle::from_raw_handle(info.hProcess), OwnedHandle::from_raw_handle(info.hThread))
            };
            // SAFETY: open thread handle of the suspended process.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            Ok((process, info.dwProcessId))
        })();
        // SAFETY: initialised list, deleted once.
        unsafe { DeleteProcThreadAttributeList(list) };
        result
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: open pseudoconsole, closed once.
        unsafe { (self.api.close)(self.handle) };
    }
}

/// A job object that kills its processes when closed.
pub struct Job(OwnedHandle);

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: anonymous job, default security.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fresh handle.
        let job = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
        // SAFETY: plain C struct.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: open job; struct of the declared class and size.
        let ok = unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    pub fn terminate(&self) {
        // SAFETY: open job handle; failure means it is already empty.
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }
}

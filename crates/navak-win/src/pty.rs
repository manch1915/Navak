//! Pseudoconsoles (ConPTY): a console program whose screen goes to a pipe instead of a window.
//!
//! [`PseudoConsole::new`] creates the pseudoconsole and the two synchronous pipes it talks
//! through; [`PseudoConsole::spawn`] starts a program attached to it inside a [`Job`], so the
//! program's whole tree dies with the job. The caller reads [`PtyPipes::output`] and writes
//! [`PtyPipes::input`] on **separate threads**: ConPTY does synchronous I/O on both pipes, and
//! serving them from one thread can deadlock when one pipe is full while the thread waits on
//! the other.
//!
//! Closing (dropping the [`PseudoConsole`]) has the documented trap of Windows before 11 24H2:
//! `ClosePseudoConsole` waits until every attached program has disconnected, and the console
//! may write a last frame meanwhile. Keep a thread reading the output pipe until it reports end
//! of file, and close the pseudoconsole from a different thread, after the attached programs
//! are gone (for example after [`Job::terminate`]).
//!
//! No console window appears: the attached programs and the console host of the pseudoconsole
//! run headless, whether or not the caller has a console of its own.
//!
//! The ConPTY functions come from the shipped `conpty.dll` when it is next to the executable
//! and intact, else from Windows itself; see [`Conpty`].

mod loader;

pub use loader::{
    BUNDLED_VERSION, BundledError, CONPTY_DLL, CONPTY_DLL_SHA256, Conpty, ConptyVariant, FORCE_ENV,
    OPEN_CONSOLE_EXE, OPEN_CONSOLE_EXE_SHA256,
};

use std::ffi::OsStr;
use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{COORD, HPCON};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};

use crate::{Error, Job};

/// Size of a pseudoconsole screen in character cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtySize {
    /// Columns, at least 1.
    pub columns: u16,
    /// Rows, at least 1.
    pub rows: u16,
}

impl PtySize {
    /// The size as the `COORD` ConPTY expects, or an error for zero or oversized values.
    fn coord(self) -> Result<COORD, Error> {
        let columns = i16::try_from(self.columns).ok().filter(|c| *c > 0);
        let rows = i16::try_from(self.rows).ok().filter(|r| *r > 0);
        match (columns, rows) {
            (Some(x), Some(y)) => Ok(COORD { X: x, Y: y }),
            _ => Err(Error::InvalidArgument {
                reason: "a pseudoconsole needs 1 to 32767 columns and rows",
            }),
        }
    }
}

/// Our ends of the pseudoconsole's pipes.
#[derive(Debug)]
pub struct PtyPipes {
    /// Write keystrokes and other input, encoded as UTF-8 with VT sequences, here.
    pub input: File,
    /// Read the screen output, UTF-8 with VT sequences, from here. End of file means the
    /// pseudoconsole has closed.
    pub output: File,
}

/// A pseudoconsole; dropping it closes it, see the module notes on blocking.
#[derive(Debug)]
pub struct PseudoConsole {
    handle: HPCON,
    conpty: Conpty,
}

impl PseudoConsole {
    /// Creates a pseudoconsole of `size` and the pipes to talk to it, on
    /// [`Conpty::preferred`].
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a zero or oversized `size`; [`Error::Os`] if a pipe or
    /// the pseudoconsole cannot be created (Windows older than 10 1809 has no ConPTY).
    pub fn new(size: PtySize) -> Result<(Self, PtyPipes), Error> {
        Self::with_conpty(Conpty::preferred(), size)
    }

    /// Like [`PseudoConsole::new`], on the given ConPTY.
    ///
    /// # Errors
    ///
    /// As [`PseudoConsole::new`].
    pub fn with_conpty(conpty: Conpty, size: PtySize) -> Result<(Self, PtyPipes), Error> {
        let coord = size.coord()?;
        // Our input write end feeds the console's input read end, and the console's output
        // write end feeds our output read end.
        let (console_input, input) = pipe()?;
        let (output, console_output) = pipe()?;
        let mut handle: HPCON = 0;
        // SAFETY: both pipe handles are open and owned by this function for the whole call.
        // Flags 0: no cursor inheritance, so the console never waits for a cursor position
        // reply.
        let result = unsafe {
            conpty.create(
                coord,
                console_input.as_raw_handle(),
                console_output.as_raw_handle(),
                &mut handle,
            )
        };
        if result < 0 {
            return Err(Error::Os {
                api: "CreatePseudoConsole",
                source: std::io::Error::from_raw_os_error(result),
            });
        }
        // The console host has its own copies of `console_input` and `console_output`; ours
        // are dropped here, so our reads see end of file once the console lets go of its copy.
        Ok((
            Self { handle, conpty },
            PtyPipes {
                input: File::from(input),
                output: File::from(output),
            },
        ))
    }

    /// Changes the screen size; the console redraws into the output pipe.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a zero or oversized `size`; [`Error::Os`] if ConPTY
    /// refuses.
    pub fn resize(&self, size: PtySize) -> Result<(), Error> {
        let coord = size.coord()?;
        // SAFETY: `self.handle` is an open pseudoconsole created by `self.conpty`, owned by
        // `self`.
        let result = unsafe { self.conpty.resize(self.handle, coord) };
        if result < 0 {
            return Err(Error::Os {
                api: "ResizePseudoConsole",
                source: std::io::Error::from_raw_os_error(result),
            });
        }
        Ok(())
    }

    /// Which ConPTY this pseudoconsole runs on.
    pub fn variant(&self) -> ConptyVariant {
        self.conpty.variant()
    }

    /// Starts `program` with `args` attached to this pseudoconsole, inside `job`.
    ///
    /// The program is created suspended and already inside `job` (the job is named in its
    /// creation attributes), and only then resumed, so neither it nor anything it starts can
    /// escape the job, not even when this process dies between the steps. It inherits no handle of ours and gets no
    /// console window; the environment is ours, the working directory `cwd` or ours. The
    /// program is searched for on `PATH` the way `CreateProcessW` does when the path is bare
    /// (`cmd.exe`).
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] on a NUL character in the program, an argument or `cwd`;
    /// [`Error::Os`] if the process cannot be created inside `job` or resumed (it is killed then).
    pub fn spawn(
        &self,
        program: &Path,
        args: &[&str],
        cwd: Option<&Path>,
        job: &Job,
    ) -> Result<PtyProcess, Error> {
        let (process, thread) = self.create_suspended(program, args, cwd, job)?;
        // SAFETY: `thread` is the open main-thread handle of the suspended process.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            let error = Error::last_os_error("ResumeThread");
            process.kill();
            return Err(error);
        }
        Ok(process)
    }

    /// Creates the program suspended: the process and its main thread.
    fn create_suspended(
        &self,
        program: &Path,
        args: &[&str],
        cwd: Option<&Path>,
        job: &Job,
    ) -> Result<(PtyProcess, OwnedHandle), Error> {
        let mut line = wide_nul(OsStr::new(&crate::autostart::command_line(program, args)))?;
        let directory = cwd.map(|dir| wide_nul(dir.as_os_str())).transpose()?;
        // The job is named at creation: no moment exists in which the process lives outside
        // it, so an engine that dies right after creation leaves nothing the job cannot end.
        let jobs: Box<[HANDLE; 1]> = Box::new([job.raw()]);
        let attributes = AttributeList::new(&self.handle, &jobs)?;
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                // The struct is about a hundred bytes; the cast cannot truncate.
                cb: size_of::<STARTUPINFOEXW>() as u32,
                // Explicit invalid standard handles keep the child from picking up ours when
                // they are pipes (a test run, a detached engine); it then uses the
                // pseudoconsole it is attached to. WezTerm does the same.
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: INVALID_HANDLE_VALUE,
                hStdOutput: INVALID_HANDLE_VALUE,
                hStdError: INVALID_HANDLE_VALUE,
                // SAFETY: the rest of `STARTUPINFOW` is plain C data for which all-zero is the
                // documented "no special start-up options" value.
                ..unsafe { std::mem::zeroed() }
            },
            lpAttributeList: attributes.as_ptr(),
        };
        // SAFETY: plain C struct of handles and ids that `CreateProcessW` fills in.
        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `line` and `directory` are live NUL-terminated UTF-16 buffers, `line` mutable
        // as required; null security attributes give non-inheritable handles; no handle is
        // inherited; a null environment is ours. `startup` is a `STARTUPINFOEXW` (announced by
        // `EXTENDED_STARTUPINFO_PRESENT`) whose attribute list stays alive in `attributes`
        // until after the call. `info` is writable.
        let created = unsafe {
            CreateProcessW(
                ptr::null(),
                line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED,
                ptr::null(),
                directory.as_ref().map_or(ptr::null(), |d| d.as_ptr()),
                (&raw const startup).cast(),
                &raw mut info,
            )
        };
        if created == 0 {
            return Err(Error::last_os_error("CreateProcessW"));
        }
        // SAFETY: on success both handles are fresh, valid and owned by us alone.
        let (process, thread) = unsafe {
            (
                OwnedHandle::from_raw_handle(info.hProcess),
                OwnedHandle::from_raw_handle(info.hThread),
            )
        };
        let process = PtyProcess {
            process,
            pid: info.dwProcessId,
        };
        Ok((process, thread))
    }
}

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is an open pseudoconsole created by `self.conpty`, owned
        // exclusively by `self` and closed exactly once, here. The call may block until attached
        // programs disconnect, see the module notes.
        unsafe { self.conpty.close(self.handle) };
    }
}

/// A program attached to a pseudoconsole.
#[derive(Debug)]
pub struct PtyProcess {
    process: OwnedHandle,
    pid: u32,
}

impl PtyProcess {
    /// Process id.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Waits up to `timeout` (forever for `None`) for the process to exit and returns its exit
    /// code, or `None` if it is still running.
    ///
    /// # Errors
    ///
    /// [`Error::Os`] if the wait or the exit code query fails.
    pub fn wait(&self, timeout: Option<Duration>) -> Result<Option<u32>, Error> {
        let millis = timeout.map_or(INFINITE, |t| {
            u32::try_from(t.as_millis()).map_or(INFINITE - 1, |ms| ms.min(INFINITE - 1))
        });
        // SAFETY: `self.process` is an open process handle with `SYNCHRONIZE` access, as
        // process creation returns it.
        let waited = unsafe { WaitForSingleObject(self.process.as_raw_handle(), millis) };
        match waited {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Ok(None),
            _ => return Err(Error::last_os_error("WaitForSingleObject")),
        }
        let mut code = 0_u32;
        // SAFETY: open handle with query access; `code` is a live, writable `u32`.
        if unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &raw mut code) } == 0 {
            return Err(Error::last_os_error("GetExitCodeProcess"));
        }
        Ok(Some(code))
    }

    /// Kills the process alone (not its children; use the [`Job`] for the tree). Ignores a
    /// process that has already exited.
    pub fn kill(&self) {
        // SAFETY: `self.process` is an open process handle with `PROCESS_TERMINATE` access.
        // Failure means the process is already gone, which is what was wanted.
        unsafe { TerminateProcess(self.process.as_raw_handle(), 1) };
    }
}

impl AsHandle for PtyProcess {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.process.as_handle()
    }
}

/// A process thread attribute list holding one attribute: the pseudoconsole.
struct AttributeList {
    /// `usize` elements keep the opaque list pointer-aligned.
    buffer: Vec<usize>,
}

impl AttributeList {
    /// Builds the list: the pseudoconsole and the job list. `console` and `jobs` must outlive
    /// the list: the attributes store pointers to them.
    fn new(console: &HPCON, jobs: &[HANDLE; 1]) -> Result<Self, Error> {
        let mut size = 0_usize;
        // SAFETY: sizing call with a null list, as documented; it fails with
        // `ERROR_INSUFFICIENT_BUFFER` and writes the needed size into `size`.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &raw mut size) };
        if size == 0 {
            return Err(Error::last_os_error("InitializeProcThreadAttributeList"));
        }
        let mut list = Self {
            buffer: vec![0; size.div_ceil(size_of::<usize>())],
        };
        // SAFETY: the buffer is at least `size` bytes, writable and pointer-aligned.
        if unsafe { InitializeProcThreadAttributeList(list.as_ptr(), 2, 0, &raw mut size) } == 0 {
            // Not initialised: forget the delete in `Drop`.
            list.buffer.clear();
            return Err(Error::last_os_error("InitializeProcThreadAttributeList"));
        }
        // SAFETY: `list` is initialised for two attributes. For the pseudoconsole attribute
        // the value is the `HPCON` itself, passed as the pointer value with its size, as the
        // ConPTY documentation shows; `console` outlives the list.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list.as_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                *console as *const core::ffi::c_void,
                size_of::<HPCON>(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if ok == 0 {
            return Err(Error::last_os_error("UpdateProcThreadAttribute"));
        }
        // SAFETY: the list has room for a second attribute. The job list value is a pointer
        // to an array of job handles with its size in bytes; `jobs` outlives the list and its
        // handle stays open while the process is created (Windows 10 and later).
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list.as_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                jobs.as_ptr().cast(),
                size_of_val(jobs),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if ok == 0 {
            return Err(Error::last_os_error("UpdateProcThreadAttribute"));
        }
        Ok(list)
    }

    fn as_ptr(&self) -> *mut core::ffi::c_void {
        self.buffer.as_ptr().cast_mut().cast()
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        if !self.buffer.is_empty() {
            // SAFETY: the list was initialised by `InitializeProcThreadAttributeList` and is
            // deleted exactly once, here, before its buffer is freed.
            unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
        }
    }
}

/// An anonymous synchronous pipe: (read end, write end), neither inheritable.
fn pipe() -> Result<(OwnedHandle, OwnedHandle), Error> {
    let mut read: HANDLE = ptr::null_mut();
    let mut write: HANDLE = ptr::null_mut();
    // SAFETY: both out-pointers are live and writable; null security attributes make the
    // handles non-inheritable; 0 asks for the default buffer size.
    if unsafe { CreatePipe(&raw mut read, &raw mut write, ptr::null(), 0) } == 0 {
        return Err(Error::last_os_error("CreatePipe"));
    }
    // SAFETY: on success both handles are fresh and owned by us alone.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    })
}

/// NUL-terminated UTF-16, rejecting interior NULs that would silently truncate the text.
fn wide_nul(text: &OsStr) -> Result<Vec<u16>, Error> {
    let mut wide: Vec<u16> = text.encode_wide().collect();
    if wide.contains(&0) {
        return Err(Error::InvalidArgument {
            reason: "a program path, argument or directory contains a NUL character",
        });
    }
    wide.push(0);
    Ok(wide)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_or_oversized_size_should_be_rejected() {
        for size in [
            PtySize {
                columns: 0,
                rows: 24,
            },
            PtySize {
                columns: 80,
                rows: 0,
            },
            PtySize {
                columns: 40_000,
                rows: 24,
            },
        ] {
            assert!(matches!(
                PseudoConsole::new(size),
                Err(Error::InvalidArgument { .. })
            ));
        }
    }

    #[test]
    fn a_nul_in_the_program_should_be_rejected() {
        assert!(matches!(
            wide_nul(OsStr::new("cmd\0.exe")),
            Err(Error::InvalidArgument { .. })
        ));
    }

    #[test]
    fn a_program_should_be_inside_its_job_from_the_moment_it_exists() {
        let job = Job::new().unwrap_or_else(|e| panic!("{e}"));
        let (console, _pipes) = PseudoConsole::new(PtySize {
            columns: 80,
            rows: 24,
        })
        .unwrap_or_else(|e| panic!("{e}"));
        let cmd = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let (process, _thread) = console
            .create_suspended(Path::new(&cmd), &["/d", "/c", "exit"], None, &job)
            .unwrap_or_else(|e| panic!("{e}"));
        let mut inside = 0;
        // SAFETY: both handles are open for the duration of the call; `inside` is writable.
        let ok = unsafe {
            windows_sys::Win32::System::JobObjects::IsProcessInJob(
                process.process.as_raw_handle(),
                job.raw(),
                &raw mut inside,
            )
        };
        process.kill();
        assert_ne!(ok, 0, "IsProcessInJob failed");
        assert_ne!(inside, 0, "the suspended program was outside its job");
    }
}

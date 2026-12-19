//! The supervisor stays on the input desktop. Only its bounded child performs UIA and GDI.
use std::ffi::OsStr;
use std::os::windows::{
    ffi::OsStrExt as _,
    io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
};
use std::path::Path;
use std::{
    ptr, thread,
    time::{Duration, Instant},
};

use navak_win::Job;
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetExitCodeProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOEXW,
    STARTUPINFOW, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;

use super::super::{PrivateDesktop, Result, check, win_error};

fn terminated(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

// Allocate the SDK attribute list at pointer alignment. The process enters its job
// in CreateProcessW, including if the supervisor exits at the instant of launch.
struct Attributes(Vec<usize>);

impl Attributes {
    fn job(handle: &HANDLE) -> Result<Self> {
        let mut bytes = 0;
        // SAFETY: the sizing call intentionally supplies a null list.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &raw mut bytes) };
        check(bytes != 0, "job attributes unavailable")?;
        let mut words = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let list = words.as_mut_ptr().cast();
        // SAFETY: words remains alive and covers the requested SDK buffer.
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &raw mut bytes) } == 0 {
            return Err(win_error("InitializeProcThreadAttributeList").into());
        }
        let attributes = Self(words);
        // SAFETY: the caller retains this job and the handle storage through CreateProcessW.
        if unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                (handle as *const HANDLE).cast(),
                size_of::<HANDLE>(),
                ptr::null_mut(),
                ptr::null(),
            )
        } == 0
        {
            return Err(win_error("UpdateProcThreadAttribute(job)").into());
        }
        Ok(attributes)
    }

    fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the initialized list is destroyed before its storage is freed.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) }
    }
}

pub(super) struct Child {
    handle: OwnedHandle,
    pub(super) pid: u32,
}

impl Child {
    pub(super) fn start(
        job: &Job,
        desktop: &PrivateDesktop,
        exe: &Path,
        arg: &str,
        dir: &Path,
    ) -> Result<Self> {
        let image = terminated(exe.as_os_str());
        let cwd = terminated(dir.as_os_str());
        let mut name = super::super::wide(&PrivateDesktop::name(desktop.0)?);
        let mut line = vec![b'"' as u16];
        line.extend(exe.as_os_str().encode_wide());
        line.extend(format!("\" {arg}").encode_utf16());
        line.push(0);
        let job_handle = job.as_raw_handle();
        let mut attributes = Attributes::job(&job_handle)?;
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                lpDesktop: name.as_mut_ptr(),
                dwFlags: STARTF_USESHOWWINDOW,
                wShowWindow: SW_SHOWNOACTIVATE as u16,
                ..Default::default()
            },
            lpAttributeList: attributes.ptr(),
        };
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: both paths and the explicit private desktop are terminated. The command
        // line is writable and the extended job attributes are live. No handles are inherited.
        if unsafe {
            CreateProcessW(
                image.as_ptr(),
                line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
                ptr::null(),
                cwd.as_ptr(),
                &startup.StartupInfo,
                &raw mut info,
            )
        } == 0
        {
            return Err(win_error("CreateProcessW").into());
        }
        // SAFETY: successful CreateProcessW returned two independent, owned handles.
        let handle = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };
        // SAFETY: hThread is the separately owned primary thread handle from the same call.
        drop(unsafe { OwnedHandle::from_raw_handle(info.hThread) });
        Ok(Self {
            handle,
            pid: info.dwProcessId,
        })
    }

    pub(super) fn status(&self, millis: u32) -> Result<Option<u32>> {
        // SAFETY: the creating handle pins the original process even if Windows later reuses a PID.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), millis) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                // SAFETY: the process handle is live and code is a writable DWORD.
                if unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &raw mut code) } == 0 {
                    return Err(win_error("GetExitCodeProcess").into());
                }
                Ok(Some(code))
            }
            _ => Err(win_error("WaitForSingleObject").into()),
        }
    }
}

pub(super) fn drain(job: &Job) -> Result<()> {
    if job.accounting()?.active_processes != 0 {
        job.terminate(1)?;
        let end = Instant::now() + Duration::from_secs(2);
        while job.accounting()?.active_processes != 0 {
            check(Instant::now() < end, "private job did not terminate")?;
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

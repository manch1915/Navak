//! The native endpoint only serves its installed engine and window.
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use windows::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::core::PWSTR;

use super::Refused;

fn pipe_creator(pipe: HANDLE) -> Result<u32> {
    let mut pid = 0;
    // SAFETY: standard IO owns the open handle for the lifetime of this query.
    unsafe { GetNamedPipeServerProcessId(pipe, &mut pid)? };
    ensure!(pid != 0, Refused("controller"));
    Ok(pid)
}

fn installed(pid: u32, image: &Path) -> Result<OwnedHandle> {
    // SAFETY: query and synchronize access only. Ownership transfers to OwnedHandle.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )?
    };
    let owner = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    let mut path = vec![0u16; 32768];
    let mut length = path.len() as u32;
    // SAFETY: path has room for length UTF-16 code units. The process remains pinned.
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )?
    };
    let actual = PathBuf::from(OsString::from_wide(&path[..length as usize]));
    ensure!(
        actual.canonicalize()? == image.canonicalize()?,
        Refused("controller")
    );
    Ok(owner)
}

pub struct Controller {
    engine: OwnedHandle,
    window: OwnedHandle,
}

pub struct Engine {
    process: OwnedHandle,
    window_image: PathBuf,
}

impl Engine {
    pub fn connect(input: HANDLE, output: HANDLE) -> Result<Self> {
        let pid = pipe_creator(input)?;
        ensure!(pid == pipe_creator(output)?, Refused("controller"));
        let helper = std::env::current_exe()?.canonicalize()?;
        let install = helper.parent().ok_or(Refused("controller"))?;
        Ok(Self {
            process: installed(pid, &install.join("navak-engine.exe"))?,
            window_image: install.join("navak-app.exe"),
        })
    }

    pub fn with_window(self, window_pid: u32) -> Result<Controller> {
        let controller = Controller {
            engine: self.process,
            window: installed(window_pid, &self.window_image)?,
        };
        controller.verify()?;
        Ok(controller)
    }
}

impl Controller {
    pub fn geometry_requested(&self) -> bool {
        self.capability_requested(crate::agent_wire::CAPABILITY_ENV)
    }
    pub fn snapshot_requested(&self) -> bool {
        self.capability_requested(crate::agent_wire::SNAPSHOT_ENV)
    }
    fn capability_requested(&self, name: &str) -> bool {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetProcessId, GetProcessTimes};
        let process = HANDLE(self.engine.as_raw_handle());
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: this is the live, pinned engine process with query access.
        let pid = unsafe { GetProcessId(process) };
        // SAFETY: the pinned process and all four output buffers live through the call.
        if pid == 0
            || unsafe {
                GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user)
            }
            .is_err()
        {
            return false;
        }
        let ticks = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
        let Some(ms) = (ticks / 10_000).checked_sub(11_644_473_600_000) else {
            return false;
        };
        std::env::var(name).ok().as_ref()
            == Some(&crate::agent_wire::capability_marker(pid, u128::from(ms)))
    }

    pub fn verify(&self) -> Result<()> {
        for owner in [&self.engine, &self.window] {
            // SAFETY: both handles were opened with synchronize access and are held here.
            ensure!(
                unsafe { WaitForSingleObject(HANDLE(owner.as_raw_handle()), 0) } == WAIT_TIMEOUT,
                Refused("controller")
            );
        }
        Ok(())
    }
}

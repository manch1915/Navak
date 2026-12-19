//! Observe the Windows process of a particular WebView2 controller until it exits.
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};

use anyhow::{Context, Result, ensure};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

pub struct BrowserProcess {
    id: u32,
    handle: OwnedHandle,
}

impl BrowserProcess {
    pub fn pin(view: &ICoreWebView2) -> Result<Self> {
        let mut id = 0;
        // SAFETY: the live view is accessed on its creating STA.
        unsafe { view.BrowserProcessId(&mut id) }.context("identify WebView browser")?;
        ensure!(id != 0, "WebView reported no browser process");
        // SAFETY: request synchronization only, then take ownership of the new handle.
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, id) }?;
        let handle = unsafe { OwnedHandle::from_raw_handle(raw.0) };
        Ok(Self { id, handle })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn exited_within(&self, millis: u32) -> Result<bool> {
        // SAFETY: the owned handle pins this process object across shutdown and PID reuse.
        match unsafe { WaitForSingleObject(HANDLE(self.handle.as_raw_handle()), millis) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(std::io::Error::last_os_error()).context("observe WebView browser exit"),
        }
    }
}

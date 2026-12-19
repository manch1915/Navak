//! Resolve graphics entry points only inside the capture worker, from System32.
use super::{CaptureError, Result, wgc::native};
use std::{
    ffi::{CStr, c_void},
    ptr,
};
use windows::{
    Graphics::DirectX::Direct3D11::IDirect3DDevice,
    Win32::{
        Foundation::{HMODULE, HWND, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL},
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION,
                ID3D11Device, ID3D11DeviceContext,
            },
            Dwm::DWMWA_EXTENDED_FRAME_BOUNDS,
            Dxgi::IDXGIDevice,
        },
    },
    core::{HRESULT, IInspectable, Interface},
};
use windows_sys::Win32::{
    Foundation::FreeLibrary,
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
};

pub(super) struct Library(windows_sys::Win32::Foundation::HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: release our successful load after its callers' COM references drop.
        unsafe { FreeLibrary(self.0) };
    }
}
impl Library {
    fn system(name: windows::core::PCWSTR) -> Result<Self> {
        // SAFETY: both callers supply fixed terminated system library names.
        let module =
            unsafe { LoadLibraryExW(name.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err(CaptureError::Native("system graphics library"));
        }
        Ok(Self(module))
    }
    fn export(&self, name: &CStr) -> Result<unsafe extern "system" fn() -> isize> {
        // SAFETY: borrowed live module and an exact, terminated SDK entry point name.
        unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }
            .ok_or(CaptureError::Native("graphics export"))
    }
    pub(super) fn d3d() -> Result<Self> {
        Self::system(windows::core::w!("d3d11.dll"))
    }
    pub(super) fn devices(&self) -> Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)> {
        type Create = unsafe extern "system" fn(
            *mut c_void,
            D3D_DRIVER_TYPE,
            HMODULE,
            D3D11_CREATE_DEVICE_FLAG,
            *const D3D_FEATURE_LEVEL,
            u32,
            u32,
            *mut *mut c_void,
            *mut D3D_FEATURE_LEVEL,
            *mut *mut c_void,
        ) -> HRESULT;
        type Wrap = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
        // SAFETY: the exact function in the system D3D11 library has the SDK signature above.
        let create: Create = unsafe { std::mem::transmute(self.export(c"D3D11CreateDevice")?) };
        // SAFETY: the second export's two COM pointer parameters match its WinRT interop signature.
        let wrap: Wrap =
            unsafe { std::mem::transmute(self.export(c"CreateDirect3D11DeviceFromDXGIDevice")?) };
        let (mut dev, mut ctx) = (ptr::null_mut(), ptr::null_mut());
        native(
            "D3D11CreateDevice",
            // SAFETY: default hardware adapter, default feature levels and two writable COM outputs.
            unsafe {
                create(
                    ptr::null_mut(),
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    ptr::null(),
                    0,
                    D3D11_SDK_VERSION,
                    &raw mut dev,
                    ptr::null_mut(),
                    &raw mut ctx,
                )
            }
            .ok(),
        )?;
        // SAFETY: on success each non-null SDK output owns a reference to the corresponding interface.
        let dev = (!dev.is_null()).then(|| unsafe { ID3D11Device::from_raw(dev) });
        // SAFETY: same call transferred the immediate context reference.
        let ctx = (!ctx.is_null()).then(|| unsafe { ID3D11DeviceContext::from_raw(ctx) });
        let dev = dev.ok_or(CaptureError::Native("D3D11 device"))?;
        let ctx = ctx.ok_or(CaptureError::Native("D3D11 context"))?;
        let dxgi: IDXGIDevice = native("DXGI device", dev.cast())?;
        let mut inspectable = ptr::null_mut();
        native(
            "WinRT Direct3D device",
            // SAFETY: the borrowed DXGI device is live and inspectable is a writable COM out pointer.
            unsafe { wrap(dxgi.as_raw(), &raw mut inspectable) }.ok(),
        )?;
        if inspectable.is_null() {
            return Err(CaptureError::Native("WinRT Direct3D device"));
        }
        // SAFETY: successful interop call returned an owned IInspectable reference.
        let direct = native(
            "WinRT Direct3D device",
            unsafe { IInspectable::from_raw(inspectable) }.cast(),
        )?;
        Ok((dev, ctx, direct))
    }
}

pub(super) fn visible_bounds(hwnd: HWND) -> Result<RECT> {
    type Attribute = unsafe extern "system" fn(HWND, u32, *mut c_void, u32) -> HRESULT;
    let dwm = Library::system(windows::core::w!("dwmapi.dll"))?;
    // SAFETY: the fixed System32 DWM export has exactly the SDK signature above.
    let get: Attribute = unsafe { std::mem::transmute(dwm.export(c"DwmGetWindowAttribute")?) };
    let mut r = RECT::default();
    native(
        "DWM visible bounds",
        // SAFETY: a verified HWND, an attribute returning RECT and a matching writable buffer.
        unsafe {
            get(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS.0 as u32,
                (&raw mut r).cast(),
                size_of::<RECT>() as u32,
            )
        }
        .ok(),
    )?;
    Ok(r)
}

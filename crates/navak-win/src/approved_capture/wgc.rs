use std::{
    ops::Deref,
    sync::{atomic::AtomicBool, mpsc},
    thread,
    time::{Duration, Instant},
};

use super::{CaptureError, Result, byte_len, check_cancel};
use navak_core::desktop::geometry::Rect;
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::DirectXPixelFormat,
    },
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_ERROR_WAS_STILL_DRAWING},
        },
        System::WinRT::{
            Direct3D11::IDirect3DDxgiInterfaceAccess,
            Graphics::Capture::IGraphicsCaptureItemInterop, RO_INIT_MULTITHREADED, RoInitialize,
            RoUninitialize,
        },
    },
    core::{Interface, factory},
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: balances one successful RoInitialize on this thread, after all interfaces drop.
        unsafe { RoUninitialize() };
    }
}

struct Close<T>(T, fn(&T) -> windows::core::Result<()>);
impl<T> Deref for Close<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T> Drop for Close<T> {
    fn drop(&mut self) {
        let _ = (self.1)(&self.0);
    }
}

pub(super) fn native<T>(stage: &'static str, result: windows::core::Result<T>) -> Result<T> {
    result.map_err(|err| CaptureError::Graphics(stage, err.code().0))
}

pub(super) fn capture(hwnd: isize, bounds: Rect, stop: &AtomicBool) -> Result<Vec<u8>> {
    // SAFETY: initialize WinRT on the calling worker; successful calls are balanced by Apartment.
    native("RoInitialize", unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)
    })?;
    let _apartment = Apartment;
    let hwnd = HWND(hwnd as _);
    let interop = native(
        "capture factory",
        factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>(),
    )?;
    // SAFETY: the grant selected this single HWND. No monitor or picker is used.
    let item: GraphicsCaptureItem =
        native("CreateForWindow", unsafe { interop.CreateForWindow(hwnd) })?;
    let size = native("item size", item.Size())?;
    let visible = super::graphics::visible_bounds(hwnd)?;
    if (size.Width, size.Height) != (bounds.width, bounds.height)
        || (visible.left, visible.top) != (bounds.x, bounds.y)
        || (Some(visible.right), Some(visible.bottom))
            != (
                bounds.x.checked_add(bounds.width),
                bounds.y.checked_add(bounds.height),
            )
    {
        return Err(CaptureError::Native("WGC physical extent"));
    }
    let d3d = super::graphics::Library::d3d()?;
    let (dev, ctx, direct) = d3d.devices()?;
    let pool = Close(
        native(
            "CreateFreeThreaded",
            Direct3D11CaptureFramePool::CreateFreeThreaded(
                &direct,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                1,
                size,
            ),
        )?,
        Direct3D11CaptureFramePool::Close,
    );
    let (tx, rx) = mpsc::sync_channel(1);
    native(
        "FrameArrived",
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = tx.try_send(());
            Ok(())
        })),
    )?;
    let session = Close(
        native("CreateCaptureSession", pool.CreateCaptureSession(&item))?,
        GraphicsCaptureSession::Close,
    );
    native("disable cursor", session.SetIsCursorCaptureEnabled(false))?;
    // Secondary windows are opt-in; leave the default on systems predating that property.
    check_cancel(stop)?;
    native("StartCapture", session.StartCapture())?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        check_cancel(stop)?;
        if Instant::now() >= deadline {
            return Err(CaptureError::Native("frame timeout"));
        }
        match rx.recv_timeout(Duration::from_millis(15)) {
            Ok(()) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(CaptureError::Native("frame pool closed"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    let frame = Close(
        native("TryGetNextFrame", pool.TryGetNextFrame())?,
        Direct3D11CaptureFrame::Close,
    );
    if native("ContentSize", frame.ContentSize())? != size {
        return Err(CaptureError::Unavailable);
    }
    let access: IDirect3DDxgiInterfaceAccess =
        native("frame surface", frame.Surface().and_then(|s| s.cast()))?;
    // SAFETY: the surface implements DXGI interop and the requested IID is for an owned texture reference.
    let texture: ID3D11Texture2D = native("frame texture", unsafe { access.GetInterface() })?;
    read_pixels(&dev, &ctx, &texture, bounds, stop, deadline)
}

fn read_pixels(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    bounds: Rect,
    stop: &AtomicBool,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: writable SDK descriptor and a live texture.
    unsafe { texture.GetDesc(&raw mut desc) };
    if desc.Width != bounds.width as u32
        || desc.Height != bounds.height as u32
        || desc.MipLevels != 1
        || desc.ArraySize != 1
        || desc.SampleDesc.Count != 1
        || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
    {
        return Err(CaptureError::Unavailable);
    }
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;
    let mut staging = None;
    // SAFETY: validated single-subresource descriptor and writable COM output.
    native("staging texture", unsafe {
        dev.CreateTexture2D(&desc, None, Some(&raw mut staging))
    })?;
    let staging = staging.ok_or(CaptureError::Native("staging texture"))?;
    // SAFETY: both textures are from this device with matching dimensions/format.
    unsafe { ctx.CopyResource(&staging, texture) };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    loop {
        check_cancel(stop)?;
        if Instant::now() >= deadline {
            return Err(CaptureError::Native("staging timeout"));
        }
        // SAFETY: single-subresource staging texture with CPU read access and writable descriptor.
        match unsafe {
            ctx.Map(
                &staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&raw mut mapped),
            )
        } {
            Ok(()) => break,
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(_) => return Err(CaptureError::Native("Map")),
        }
    }
    struct Mapping<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);
    impl Drop for Mapping<'_> {
        fn drop(&mut self) {
            // SAFETY: balances the one successful Map of subresource zero, on the same context.
            unsafe { self.0.Unmap(self.1, 0) };
        }
    }
    let _mapping = Mapping(ctx, &staging);
    let stride = mapped.RowPitch as usize;
    let row = desc.Width as usize * 4;
    if mapped.pData.is_null()
        || stride < row
        || stride
            .checked_mul(desc.Height as usize)
            .is_none_or(|n| n > navak_core::desktop::geometry::MAX_SURFACE_BYTES)
    {
        return Err(CaptureError::Unavailable);
    }
    let mut pixels = Vec::with_capacity(byte_len(bounds)?);
    for y in 0..desc.Height as usize {
        // SAFETY: every row is inside the mapped texture with this pitch, excluding padding.
        pixels.extend_from_slice(unsafe {
            std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(y * stride), row)
        });
    }
    Ok(pixels)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs a Windows D3D11 hardware adapter"]
    fn staging_reads_only_the_packed_pixels_of_a_synthetic_texture() -> Result<()> {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        // SAFETY: this standalone worker balances WinRT initialization before returning.
        native("RoInitialize", unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)
        })?;
        let _apt = Apartment;
        let d3d = super::super::graphics::Library::d3d()?;
        let (dev, ctx, _direct) = d3d.devices()?;
        let bounds = Rect {
            x: 3400,
            y: -10,
            width: 3,
            height: 7,
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 3,
            Height: 7,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            ..Default::default()
        };
        let bytes: Vec<u8> = (0..84u8).collect();
        let initial = D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr().cast(),
            SysMemPitch: 12,
            SysMemSlicePitch: 0,
        };
        let mut texture = None;
        // SAFETY: the fixture supplies exactly seven 12-byte rows for the single subresource.
        native("test texture", unsafe {
            dev.CreateTexture2D(&desc, Some(&initial), Some(&raw mut texture))
        })?;
        let texture = texture.ok_or(CaptureError::Unavailable)?;
        let stop = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_secs(3);
        assert_eq!(
            read_pixels(&dev, &ctx, &texture, bounds, &stop, deadline)?,
            bytes
        );
        let resized = Rect { width: 4, ..bounds };
        assert!(matches!(
            read_pixels(&dev, &ctx, &texture, resized, &stop, deadline),
            Err(CaptureError::Unavailable)
        ));
        Ok(())
    }
}

use std::{mem::size_of, ptr};

use navak_core::desktop::geometry::Rect;
use windows_sys::Win32::{
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ, SelectObject,
    },
    Storage::Xps::PrintWindow,
};

use super::{CaptureError, Result, byte_len};

struct Dc(HDC);
impl Drop for Dc {
    fn drop(&mut self) {
        // SAFETY: this thread owns the memory DC.
        unsafe { DeleteDC(self.0) };
    }
}
struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: the selection guard restores the initial bitmap before this drops.
        unsafe { DeleteObject(self.0) };
    }
}
struct Selected<'a> {
    dc: &'a Dc,
    _bitmap: &'a Bitmap,
    previous: HGDIOBJ,
}
impl Drop for Selected<'_> {
    fn drop(&mut self) {
        // SAFETY: both the DC and our bitmap are live when restoring its initial object.
        unsafe { SelectObject(self.dc.0, self.previous) };
    }
}

pub(super) fn capture(hwnd: isize, bounds: Rect) -> Result<Vec<u8>> {
    let len = byte_len(bounds)?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bounds.width,
            biHeight: -bounds.height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: no source DC; only a blank memory DC is created.
    let dc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
    if dc.is_null() {
        return Err(CaptureError::Native("CreateCompatibleDC"));
    }
    let dc = Dc(dc);
    let mut pixels = ptr::null_mut();
    // SAFETY: bounded top-down 32-bit surface; GDI writes the allocated memory address.
    let bitmap =
        unsafe { CreateDIBSection(dc.0, &info, DIB_RGB_COLORS, &mut pixels, ptr::null_mut(), 0) };
    if bitmap.is_null() {
        return Err(CaptureError::Native("CreateDIBSection"));
    }
    let bitmap = Bitmap(bitmap);
    if pixels.is_null() {
        return Err(CaptureError::Native("DIB address"));
    }
    // SAFETY: this tightly packed section holds len bytes for the validated dimensions.
    unsafe { ptr::write_bytes(pixels.cast::<u8>(), 0, len) };
    // SAFETY: owned live bitmap and DC, restored before either is released.
    let previous = unsafe { SelectObject(dc.0, bitmap.0) };
    if previous.is_null() || previous as isize == -1 {
        return Err(CaptureError::Native("SelectObject"));
    }
    let _selected = Selected {
        dc: &dc,
        _bitmap: &bitmap,
        previous,
    };
    // SAFETY: verified cooperating window is the only source, and both GDI objects remain live.
    if unsafe { PrintWindow(hwnd as _, dc.0, 0) } == 0 {
        return Err(CaptureError::Native("PrintWindow"));
    }
    // SAFETY: synchronize this thread's GDI drawing before reading the section.
    if unsafe { GdiFlush() } == 0 {
        return Err(CaptureError::Native("GdiFlush"));
    }
    // SAFETY: initialized bounded pixels are readable until the bitmap drops.
    let mut bgra = unsafe { std::slice::from_raw_parts(pixels.cast::<u8>(), len) }.to_vec();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    Ok(bgra)
}

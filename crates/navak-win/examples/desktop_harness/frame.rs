use std::{collections::HashSet, io::Cursor, mem::size_of, ptr};

use navak_desktop::{ports::Frame, scale::ScaleLimits, tree::Rect};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows_sys::Win32::Storage::Xps::PrintWindow;

use super::{Result, check, fixture::FixtureWindow, win_error};

pub(super) struct Counts {
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) covered: usize,
    pub(super) changed: usize,
    pub(super) outside: usize,
}

struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: The memory DC returned by CreateCompatibleDC is owned by this thread.
        unsafe { DeleteDC(self.0) };
    }
}

struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: The selection guard restores the initial object before this bitmap drops.
        unsafe { DeleteObject(self.0) };
    }
}

struct Selection<'a> {
    dc: &'a MemoryDc,
    _bitmap: &'a Bitmap,
    previous: HGDIOBJ,
}
impl Drop for Selection<'_> {
    fn drop(&mut self) {
        // SAFETY: Both objects still exist; put the object returned by SelectObject back.
        unsafe { SelectObject(self.dc.0, self.previous) };
    }
}

pub(super) fn capture(window: FixtureWindow) -> Result<Frame> {
    capture_checked(window.bounds()?, || window.checked())
}

pub(super) fn capture_checked(
    source: Rect,
    checked: impl FnOnce() -> Result<windows_sys::Win32::Foundation::HWND>,
) -> Result<Frame> {
    check(
        (1..=1024).contains(&source.width) && (1..=600).contains(&source.height),
        "fixture frame size out of range",
    )?;
    let len = source.width as usize * source.height as usize * 4;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: source.width,
            biHeight: -source.height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: A null source creates an empty compatible memory DC. No display pixels are read.
    let hdc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
    if hdc.is_null() {
        return Err(win_error("CreateCompatibleDC").into());
    }
    let dc = MemoryDc(hdc);
    let mut pixels = ptr::null_mut();
    // SAFETY: The SDK header describes a bounded top-down BGRA buffer. GDI allocates the
    // section and writes its address into pixels; no file mapping is supplied.
    let dib =
        unsafe { CreateDIBSection(dc.0, &info, DIB_RGB_COLORS, &mut pixels, ptr::null_mut(), 0) };
    if dib.is_null() {
        return Err(win_error("CreateDIBSection").into());
    }
    let bitmap = Bitmap(dib);
    check(!pixels.is_null(), "DIB did not provide a pixel buffer")?;
    // SAFETY: Four bytes per pixel make every scanline DWORD-aligned, and the new section
    // holds exactly len accessible bytes. Initialize pixels the window might leave unpainted.
    unsafe { ptr::write_bytes(pixels.cast::<u8>(), 0, len) };
    // SAFETY: The bitmap and memory DC belong to this function and are live throughout capture.
    let previous = unsafe { SelectObject(dc.0, bitmap.0) };
    if previous.is_null() || previous as isize == -1 {
        return Err(win_error("SelectObject").into());
    }
    let _selected = Selection {
        dc: &dc,
        _bitmap: &bitmap,
        previous,
    };
    let hwnd = checked()?;
    // SAFETY: checked verified the live fixture PID and GUI thread. The GUI thread pumps
    // messages while PrintWindow draws this exact window into our selected bitmap.
    if unsafe { PrintWindow(hwnd, dc.0, 0) } == 0 {
        return Err(win_error("PrintWindow").into());
    }
    // SAFETY: Finish this thread's GDI batch before reading the bitmap on the CPU.
    if unsafe { GdiFlush() } == 0 {
        return Err(win_error("GdiFlush").into());
    }
    // SAFETY: Drawing is complete and the initialized bitmap still owns len readable bytes.
    let mut bgra = unsafe { std::slice::from_raw_parts(pixels.cast::<u8>(), len) }.to_vec();
    for p in bgra.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    Ok(Frame { source, bgra })
}

fn enclosed(outer: Rect, inner: Rect) -> bool {
    !inner.is_empty()
        && outer.contains(inner.x, inner.y)
        && i64::from(inner.x) + i64::from(inner.width)
            <= i64::from(outer.x) + i64::from(outer.width)
        && i64::from(inner.y) + i64::from(inner.height)
            <= i64::from(outer.y) + i64::from(outer.height)
}

pub(super) fn verify(window: FixtureWindow, public: Rect, mask: Rect) -> Result<Counts> {
    let frame = capture(window)?;
    let source = frame.source;
    check(
        enclosed(source, mask) && enclosed(source, public),
        "edit rectangles exceed the captured window",
    )?;
    let mut encoded = Vec::new();
    let geometry = frame.write_masked_png(ScaleLimits::default(), &[mask], &mut encoded)?;
    check(
        (geometry.image_width, geometry.image_height)
            == (source.width as u32, source.height as u32),
        "unexpected PNG scale",
    )?;
    #[cfg(feature = "approved-window-capture")]
    let encoded = approved_capture(window, &frame, mask)?;
    let mut reader = png::Decoder::new(Cursor::new(encoded)).read_info()?;
    check(
        reader.output_buffer_size() == Some(frame.bgra.len()),
        "unexpected decoded buffer size",
    )?;
    let mut rgba = vec![0; frame.bgra.len()];
    let image = reader.next_frame(&mut rgba)?;
    check(
        image.color_type == png::ColorType::Rgba
            && image.bit_depth == png::BitDepth::Eight
            && (image.width, image.height) == (geometry.image_width, geometry.image_height)
            && image.buffer_size() == frame.bgra.len(),
        "unexpected PNG format",
    )?;
    let mut result = Counts {
        width: source.width,
        height: source.height,
        covered: 0,
        changed: 0,
        outside: 0,
    };
    let mut protected_colours = HashSet::new();
    let mut public_colours = HashSet::new();
    let raw_pixels = frame.bgra.as_chunks::<4>().0;
    let decoded_pixels = rgba.as_chunks::<4>().0;
    for (index, (raw, &decoded)) in raw_pixels.iter().zip(decoded_pixels).enumerate() {
        let x = source.x + (index % source.width as usize) as i32;
        let y = source.y + (index / source.width as usize) as i32;
        let original = [raw[2], raw[1], raw[0], 255];
        if mask.contains(x, y) {
            check(decoded == [0, 0, 0, 255], "protected pixel was not black")?;
            protected_colours.insert(original);
            result.covered += 1;
            result.changed += usize::from(decoded != original);
        } else {
            check(decoded == original, "public pixel changed during masking")?;
            result.outside += 1;
            if public.contains(x, y) {
                public_colours.insert(original);
            }
        }
    }
    check(
        result.covered == mask.width as usize * mask.height as usize && result.changed > 0,
        "protected rectangle was not fully exercised",
    )?;
    check(
        protected_colours.len() > 1 && public_colours.len() > 1,
        "edit controls were not painted",
    )?;
    Ok(result)
}
#[cfg(feature = "approved-window-capture")]
fn approved_capture(window: FixtureWindow, frame: &Frame, mask: Rect) -> Result<Vec<u8>> {
    use navak_desktop::approved_capture::{ApprovedRender, CaptureError, capture_approved_png};
    use navak_win::pipe_peer::PeerProcess;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::UI::{
        HiDpi::GetDpiForWindow, WindowsAndMessaging::GetWindowThreadProcessId,
    };

    let held = PeerProcess::open(std::process::id())?;
    let hwnd = window.checked()?;
    let mut pid = 0;
    // SAFETY: the window is the fixture's own and pid is writable.
    let (tid, dpi) = unsafe {
        (
            GetWindowThreadProcessId(hwnd, &raw mut pid),
            GetDpiForWindow(hwnd),
        )
    };
    // This fixture owns every child and fixes its layout while capture is in flight.
    // Its separate render and independently checked password bounds describe the whole scene.
    let approved = ApprovedRender {
        pid,
        tid,
        hwnd: hwnd as isize,
        created: held.created_at()?,
        dpi,
        bounds: frame.source,
        revision: 1,
        bgra_sha256: Sha256::digest(&frame.bgra).into(),
        masks: vec![mask],
    };
    let stop = AtomicBool::new(false);
    let limits = ScaleLimits::default();
    let capture = |render: &ApprovedRender| {
        capture_approved_png(&held, || Some(render.clone()), limits, &stop)
    };
    check(
        matches!(
            capture_approved_png(&held, || None, limits, &stop),
            Err(CaptureError::Unavailable)
        ),
        "missing attestation was accepted",
    )?;
    let mut other = approved.clone();
    other.hwnd = 0;
    check(
        matches!(capture(&other), Err(CaptureError::Unavailable)),
        "different window was accepted",
    )?;
    other = approved.clone();
    other.bounds.x += 1;
    check(
        matches!(capture(&other), Err(CaptureError::Unavailable)),
        "stale physical geometry was accepted",
    )?;
    other = approved.clone();
    other.dpi += 1;
    check(
        matches!(capture(&other), Err(CaptureError::Unavailable)),
        "wrong DPI was accepted",
    )?;
    other = approved.clone();
    other.bgra_sha256[0] ^= 1;
    match capture(&other) {
        Err(CaptureError::Unavailable) => {}
        Err(error) => return Err(error.into()),
        Ok(_) => return Err("mismatched pixels were accepted".into()),
    }
    let mut first = true;
    check(
        matches!(
            capture_approved_png(
                &held,
                || {
                    let mut render = approved.clone();
                    if !first {
                        render.revision += 1;
                        render.masks.clear();
                    }
                    first = false;
                    Some(render)
                },
                limits,
                &stop
            ),
            Err(CaptureError::Unavailable)
        ),
        "changed masks were accepted",
    )?;
    let cancelled = capture_approved_png(
        &held,
        || {
            stop.store(true, Ordering::Release);
            Some(approved.clone())
        },
        limits,
        &stop,
    );
    check(
        matches!(cancelled, Err(CaptureError::Cancelled)),
        "cancelled frame was released",
    )?;
    stop.store(false, Ordering::Release);
    let img = capture(&approved)?;
    let before = handles()?;
    for _ in 0..3 {
        let repeat = capture(&approved)?;
        check(repeat.png == img.png, "repeated frame differs")?;
    }
    let after = handles()?;
    println!("UIA host process/GDI handles across three captures: {before:?} -> {after:?}.");
    check(
        after.0 <= before.0 && after.1 <= before.1,
        "handle count grew during repeated capture",
    )?;
    check(
        img.geometry.source == frame.source,
        "unexpected approved frame geometry",
    )?;
    println!(
        "Approved PNG via {:?}, missing proof, stale window/geometry/DPI/pixels/masks and cancellation refused.",
        img.backend
    );
    Ok(img.png)
}

#[cfg(feature = "approved-window-capture")]
pub(super) fn handles() -> Result<(u32, u32)> {
    use windows_sys::Win32::System::Threading::{
        GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources, GetProcessHandleCount,
    };
    let mut count = 0;
    // SAFETY: read counts for this process only, with a writable output.
    let (ok, gdi) = unsafe {
        let process = GetCurrentProcess();
        (
            GetProcessHandleCount(process, &raw mut count),
            GetGuiResources(process, GR_GDIOBJECTS),
        )
    };
    check(ok != 0, "fixture handle counts unavailable")?;
    Ok((count, gdi))
}

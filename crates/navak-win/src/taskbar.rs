//! A count on the window's taskbar button: the overlay icon of
//! `ITaskbarList3`, a red disc with white digits, cleared at zero.
//!
//! The picture is drawn into a pixel buffer here ([`badge_pixels`], tested
//! without Windows) and only turned into an icon at the end, so no GDI text
//! drawing is involved.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows::core::HSTRING;
use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, ICONINFO};

use crate::Error;

/// The badge's side in pixels: the size of a small icon at 100 %.
pub const SIDE: usize = 16;

/// 3×5 digits, one row per byte, the three low bits left to right.
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// Red of the disc, `0xAARRGGBB`.
const DISC: u32 = 0xFFD9_2D20;
/// The digits.
const INK: u32 = 0xFFFF_FFFF;

/// The badge for `count` as `SIDE × SIDE` pixels, rows top to bottom, each
/// `0xAARRGGBB` (transparent outside the disc). Counts above 9 read "9+".
pub fn badge_pixels(count: u32) -> Vec<u32> {
    let mut pixels = vec![0u32; SIDE * SIDE];
    let centre = (SIDE as f32 - 1.0) / 2.0;
    let radius = SIDE as f32 / 2.0;
    for y in 0..SIDE {
        for x in 0..SIDE {
            let dx = x as f32 - centre;
            let dy = y as f32 - centre;
            if dx * dx + dy * dy <= radius * radius {
                pixels[y * SIDE + x] = DISC;
            }
        }
    }
    // Each glyph is drawn two pixels wide per bit for one digit, one for two.
    let glyphs: Vec<usize> = if count > 9 {
        vec![9, 10]
    } else {
        vec![count as usize]
    };
    let scale = if glyphs.len() == 1 { 2 } else { 1 };
    let glyph_w = 3 * scale;
    let gap = 1;
    let total_w = glyphs.len() * glyph_w + (glyphs.len() - 1) * gap;
    let glyph_h = 5 * scale;
    let left = (SIDE - total_w) / 2;
    let top = (SIDE - glyph_h) / 2;
    for (i, glyph) in glyphs.iter().enumerate() {
        let x0 = left + i * (glyph_w + gap);
        let rows: [u8; 5] = match DIGITS.get(*glyph) {
            Some(rows) => *rows,
            // "+"
            None => [0b000, 0b010, 0b111, 0b010, 0b000],
        };
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..3 {
                if bits & (0b100 >> col) == 0 {
                    continue;
                }
                for sy in 0..scale {
                    for sx in 0..scale {
                        let x = x0 + col * scale + sx;
                        let y = top + row * scale + sy;
                        if x < SIDE && y < SIDE {
                            pixels[y * SIDE + x] = INK;
                        }
                    }
                }
            }
        }
    }
    pixels
}

/// Shows `count` on the taskbar button of the window `hwnd`, or clears the
/// badge at zero. `description` is read out by screen readers.
///
/// # Errors
/// [`Error::Os`] when COM, the taskbar or the icon refuse; the window has no
/// taskbar button yet, for one.
pub fn set_badge(hwnd: isize, count: u32, description: &str) -> Result<(), Error> {
    let com = |api: &'static str| {
        move |err: windows::core::Error| Error::Os {
            api,
            source: std::io::Error::from_raw_os_error(err.code().0),
        }
    };
    // SAFETY: initialising COM on this thread has no preconditions; a thread
    // already initialised (also in another mode) is reported and fine.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    // SAFETY: the class id names the shell's taskbar object; no aggregation.
    let taskbar: ITaskbarList3 =
        unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) }
            .map_err(com("CoCreateInstance"))?;
    // SAFETY: `HrInit` must precede the other calls on a new object.
    unsafe { taskbar.HrInit() }.map_err(com("ITaskbarList::HrInit"))?;
    let window = HWND(hwnd as *mut std::ffi::c_void);
    if count == 0 {
        // SAFETY: a null icon removes the overlay; `window` is only passed on.
        return unsafe { taskbar.SetOverlayIcon(window, HICON::default(), &HSTRING::new()) }
            .map_err(com("ITaskbarList3::SetOverlayIcon"));
    }
    let icon = make_icon(&badge_pixels(count))?;
    // SAFETY: `icon` is a live icon made above; the taskbar keeps its own
    // copy, so it is destroyed right after.
    let set = unsafe { taskbar.SetOverlayIcon(window, HICON(icon), &HSTRING::from(description)) };
    // SAFETY: `icon` was made by `CreateIconIndirect` and is used no more.
    unsafe {
        DestroyIcon(icon);
    }
    set.map_err(com("ITaskbarList3::SetOverlayIcon"))
}

/// An icon from `SIDE × SIDE` `0xAARRGGBB` pixels.
fn make_icon(pixels: &[u32]) -> Result<windows_sys::Win32::UI::WindowsAndMessaging::HICON, Error> {
    let mask = [0u8; SIDE * SIDE / 8];
    // SAFETY: both buffers hold the whole bitmap (32 bits a pixel for the
    // colour, one for the mask) and outlive the calls; the bitmaps are
    // deleted once the icon holds its own copies.
    unsafe {
        let color = CreateBitmap(SIDE as i32, SIDE as i32, 1, 32, pixels.as_ptr().cast());
        let mono = CreateBitmap(SIDE as i32, SIDE as i32, 1, 1, mask.as_ptr().cast());
        if color.is_null() || mono.is_null() {
            let error = Error::last_os_error("CreateBitmap");
            DeleteObject(color);
            DeleteObject(mono);
            return Err(error);
        }
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mono,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info);
        let error = icon
            .is_null()
            .then(|| Error::last_os_error("CreateIconIndirect"));
        DeleteObject(color);
        DeleteObject(mono);
        match error {
            Some(error) => Err(error),
            None => Ok(icon),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_badge_should_draw_white_digits_on_a_red_disc_and_cap_at_nine_plus() {
        let three = badge_pixels(3);
        let many = badge_pixels(42);
        let ink = |pixels: &[u32]| pixels.iter().filter(|p| **p == INK).count();

        assert_eq!(three.len(), SIDE * SIDE);
        assert_eq!(three[0], 0, "a corner should be transparent");
        assert_eq!(three[SIDE / 2 * SIDE + 1], DISC);
        // "3": 11 lit bits, each 2×2.
        assert_eq!(ink(&three), 11 * 4);
        // "9+": 12 bits of the nine and 5 of the plus.
        assert_eq!(ink(&many), 12 + 5);
    }
}

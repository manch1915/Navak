//! What Windows says about colours: the high contrast switch, the system
//! colours a contrast theme defines, the user's accent colour and whether the
//! taskbar is light or dark.
//!
//! Reads only: nothing here changes a system setting.

use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};

use crate::Error;

/// An opaque sRGB colour, one byte per channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// `0xRRGGBB` as a colour.
    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: (hex >> 16) as u8,
            g: (hex >> 8) as u8,
            b: hex as u8,
        }
    }

    /// A `COLORREF` (`0x00BBGGRR`, what `GetSysColor` returns) as a colour.
    const fn from_colorref(value: u32) -> Self {
        Self {
            r: value as u8,
            g: (value >> 8) as u8,
            b: (value >> 16) as u8,
        }
    }
}

/// The eight system colours that stay meaningful under a Windows 10 contrast
/// theme. Microsoft documents every other `GetSysColor` index as unsupported
/// there, so these are all a contrast theme defines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemColors {
    /// `COLOR_WINDOW`: background of content.
    pub window: Rgb,
    /// `COLOR_WINDOWTEXT`: text on `window`.
    pub window_text: Rgb,
    /// `COLOR_HOTLIGHT`: hyperlinks.
    pub hotlight: Rgb,
    /// `COLOR_GRAYTEXT`: disabled text.
    pub gray_text: Rgb,
    /// `COLOR_HIGHLIGHT`: background of selected text and items.
    pub highlight: Rgb,
    /// `COLOR_HIGHLIGHTTEXT`: text on `highlight`.
    pub highlight_text: Rgb,
    /// `COLOR_BTNFACE`: background of buttons.
    pub button_face: Rgb,
    /// `COLOR_BTNTEXT`: text on `button_face`.
    pub button_text: Rgb,
}

fn sys_color(index: SYS_COLOR_INDEX) -> Rgb {
    // SAFETY: `GetSysColor` takes a plain index and has no other preconditions;
    // every index passed here is one Windows 10 documents as supported, and an
    // unsupported one would only return 0 (black), never fail unsafely.
    Rgb::from_colorref(unsafe { GetSysColor(index) })
}

/// The current system colours. Under a contrast theme they are the theme's
/// colours; otherwise they are the ordinary (light) ones.
///
/// `GetSysColor` has no failure mode for these indexes, so this cannot fail.
pub fn system_colors() -> SystemColors {
    SystemColors {
        window: sys_color(COLOR_WINDOW),
        window_text: sys_color(COLOR_WINDOWTEXT),
        hotlight: sys_color(COLOR_HOTLIGHT),
        gray_text: sys_color(COLOR_GRAYTEXT),
        highlight: sys_color(COLOR_HIGHLIGHT),
        highlight_text: sys_color(COLOR_HIGHLIGHTTEXT),
        button_face: sys_color(COLOR_BTNFACE),
        button_text: sys_color(COLOR_BTNTEXT),
    }
}

/// Whether a Windows contrast theme (high contrast) is on.
///
/// # Errors
/// [`Error::Os`] if `SystemParametersInfoW` refuses the query.
pub fn high_contrast() -> Result<bool, Error> {
    let mut info = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..HIGHCONTRASTW::default()
    };
    // SAFETY: `info` is a valid, writable `HIGHCONTRASTW` whose `cbSize` is set
    // as `SPI_GETHIGHCONTRAST` requires, and `uiParam` is its size. Windows
    // writes the flags and a pointer to a scheme name it owns; that pointer is
    // never read here.
    let ok = unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, info.cbSize, (&raw mut info).cast(), 0)
    };
    if ok == 0 {
        return Err(Error::last_os_error("SystemParametersInfoW"));
    }
    Ok(info.dwFlags & HCF_HIGHCONTRASTON != 0)
}

/// The user's accent colour (Settings → Personalisation → Colours), as
/// `UISettings` reports it to apps. The alpha channel is always opaque
/// there and is dropped.
///
/// # Errors
/// [`Error::Os`] if the WinRT call fails, for example when the `UISettings`
/// class cannot be activated.
pub fn accent_color() -> Result<Rgb, Error> {
    let winrt = |error: windows::core::Error| Error::Os {
        api: "UISettings::GetColorValue",
        source: std::io::Error::from_raw_os_error(error.code().0),
    };
    let settings = UISettings::new().map_err(winrt)?;
    let color = settings.GetColorValue(UIColorType::Accent).map_err(winrt)?;
    Ok(Rgb {
        r: color.R,
        g: color.G,
        b: color.B,
    })
}

/// Key under `HKEY_CURRENT_USER` where Windows keeps the light/dark choice.
const PERSONALIZE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

/// Whether the taskbar (and the rest of the shell) uses the light theme:
/// `SystemUsesLightTheme` under the personalisation key.
///
/// This is separate from the apps' theme (`AppsUseLightTheme`): Windows 10
/// lets the two differ, and the notification-area icon sits on the taskbar,
/// so its colour follows this one. Windows 10 before 1903 has no light
/// taskbar and no such value; a missing value means a dark taskbar.
///
/// # Errors
/// [`Error::Os`] if the value exists but cannot be read as a `DWORD`.
pub fn taskbar_uses_light_theme() -> Result<bool, Error> {
    let key: Vec<u16> = PERSONALIZE_KEY.encode_utf16().chain([0]).collect();
    let name: Vec<u16> = "SystemUsesLightTheme".encode_utf16().chain([0]).collect();
    let mut value: u32 = 0;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: `key` and `name` are live NUL-terminated UTF-16 buffers; `value`
    // is a writable `u32` whose size is in `bytes`, which is exactly what
    // `RRF_RT_REG_DWORD` writes. `HKEY_CURRENT_USER` is a predefined handle.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &raw mut bytes,
        )
    };
    match code {
        ERROR_SUCCESS => Ok(value != 0),
        ERROR_FILE_NOT_FOUND => Ok(false),
        other => Err(Error::from_code("RegGetValueW", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorref_is_read_as_bgr() {
        assert_eq!(Rgb::from_colorref(0x0011_2233), Rgb::from_hex(0x33_22_11));
        assert_eq!(
            Rgb::from_hex(0x1a_eb_ff),
            Rgb {
                r: 0x1a,
                g: 0xeb,
                b: 0xff
            }
        );
    }

    #[test]
    fn reading_the_system_colours_returns_eight_values() {
        // The values depend on the machine's theme, so only the shape is
        // checked: eight colours, read without a panic.
        let colors = system_colors();
        let all = [
            colors.window,
            colors.window_text,
            colors.hotlight,
            colors.gray_text,
            colors.highlight,
            colors.highlight_text,
            colors.button_face,
            colors.button_text,
        ];
        assert_eq!(all.len(), 8);
        // Every theme Windows ships keeps text apart from its background.
        assert_ne!(colors.window, colors.window_text);
    }

    #[test]
    fn the_high_contrast_query_answers() {
        assert!(high_contrast().is_ok());
    }

    #[test]
    fn the_taskbar_theme_is_readable() {
        // Either answer is valid; reading must not fail on a stock Windows.
        let answer = taskbar_uses_light_theme();
        assert!(answer.is_ok(), "{answer:?}");
    }

    #[test]
    fn the_accent_colour_is_readable() {
        assert!(accent_color().is_ok(), "{:?}", accent_color());
    }
}

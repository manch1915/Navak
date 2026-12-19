//! The typefaces of the window.
//!
//! The interface is set in Segoe UI, the face Windows itself uses: it ships
//! with every Windows 10, so nothing is installed or embedded, and DirectWrite
//! hints it for the screen. Code is JetBrains Mono under the SIL Open Font
//! License 1.1 with full Cyrillic (`docs/DECISIONS.md`), handed to the text
//! system from static bytes. When the embedded face is refused, code falls
//! back to Consolas instead of the library's generic fallback, which is not
//! monospaced.

use std::borrow::Cow;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};

use gpui_kit::{App, FontWeight};

/// Family name of the interface face: ships with Windows.
pub const SYSTEM_UI_FONT: &str = "Segoe UI";
/// Family name of the embedded code face.
pub const EMBEDDED_MONO_FONT: &str = "JetBrains Mono";
/// Code face when the embedded one did not load: ships with Windows.
pub const SYSTEM_MONO_FONT: &str = "Consolas";

/// The files of [`SYSTEM_UI_FONT`] the interface draws with, in the Windows
/// fonts folder: Regular (400) and Semibold (600).
pub const SYSTEM_UI_FONT_FILES: [&str; 2] = ["segoeui.ttf", "seguisb.ttf"];

/// The weight of emphasis in lists, buttons and the selected row. Segoe UI
/// has no Medium face: a request for 500 resolves to Regular and the
/// emphasis disappears, so emphasis takes the Semibold face.
pub const EMPHASIS: FontWeight = FontWeight::SEMIBOLD;

const MONO_FACES: [&[u8]; 2] = [
    include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-Regular.ttf"),
    include_bytes!("../../assets/fonts/jetbrains-mono/JetBrainsMono-Medium.ttf"),
];

const UNKNOWN: u8 = 0;
const EMBEDDED: u8 = 1;
const SYSTEM: u8 = 2;

/// Until [`register`] runs (tests, the theme parser) the embedded name is
/// assumed: it is what a running window paints code with.
static MONO_STATE: AtomicU8 = AtomicU8::new(UNKNOWN);

/// Which faces are on screen after [`register`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registered {
    /// The text system knows the interface face.
    pub ui: bool,
    /// The embedded code face loaded.
    pub mono: bool,
}

/// Hands the embedded faces to the text system and records which loaded.
/// Call once, before the theme is installed: the type scale reads
/// [`ui_font`] and [`mono_font`] when it is built.
pub fn register(cx: &mut App) -> Registered {
    let faces: Vec<Cow<'static, [u8]>> = MONO_FACES
        .iter()
        .map(|bytes| Cow::Borrowed(*bytes))
        .collect();
    if let Err(error) = cx.text_system().add_fonts(faces) {
        tracing::warn!(%error, "cannot load the embedded fonts, using the system ones");
    }
    let names = cx.text_system().all_font_names();
    let has = |family: &str| names.iter().any(|name| name == family);
    let registered = Registered {
        ui: has(SYSTEM_UI_FONT),
        mono: has(EMBEDDED_MONO_FONT),
    };
    if !registered.ui || !registered.mono {
        // Without Segoe UI the text system takes the system's own interface
        // font for the family it does not know.
        tracing::warn!(?registered, "a font is missing, using a fallback");
    }
    MONO_STATE.store(
        if registered.mono { EMBEDDED } else { SYSTEM },
        Ordering::Relaxed,
    );
    registered
}

/// The interface family.
pub fn ui_font() -> &'static str {
    SYSTEM_UI_FONT
}

/// The code family on screen.
pub fn mono_font() -> &'static str {
    match MONO_STATE.load(Ordering::Relaxed) {
        SYSTEM => SYSTEM_MONO_FONT,
        _ => EMBEDDED_MONO_FONT,
    }
}

/// Whether every file of the interface face is in `fonts_dir` (on Windows,
/// `%WINDIR%\Fonts`).
pub fn ui_font_installed(fonts_dir: &Path) -> bool {
    SYSTEM_UI_FONT_FILES
        .iter()
        .all(|file| fonts_dir.join(file).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The family the themes name for the interface is one this machine
    /// draws with: installed with Windows, Regular and Semibold both.
    #[cfg(windows)]
    #[test]
    fn the_interface_family_resolves_to_an_installed_font() {
        let themes = match super::super::data::embedded() {
            Ok(themes) => themes,
            Err(error) => panic!("embedded themes do not parse: {error}"),
        };
        for config in [&themes.dark.config, &themes.light.config] {
            assert_eq!(config.font_family.as_deref(), Some(SYSTEM_UI_FONT));
        }
        assert_eq!(ui_font(), SYSTEM_UI_FONT);
        let windows = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        let fonts = Path::new(&windows).join("Fonts");
        assert!(
            ui_font_installed(&fonts),
            "{SYSTEM_UI_FONT} is not in {}",
            fonts.display()
        );
    }

    #[test]
    fn a_folder_without_the_files_is_not_an_installed_font() {
        assert!(!ui_font_installed(Path::new("no such folder")));
    }
}

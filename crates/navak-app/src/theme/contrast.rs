//! The third theme: Windows high contrast, built from the system colours.
//!
//! Under a contrast theme Windows defines eight colours and expects apps to
//! use only them (Microsoft, "Contrast themes"): no tints, no shadows,
//! surfaces told apart by lines rather than by shade. So every Navak role
//! and every library colour key is one of the eight, chosen by meaning:
//! text is `WindowText`, links `Hotlight`, selection and the accent
//! `Highlight` with `HighlightText` on it, disabled `GrayText` and nothing
//! else. The mapping is a pure function of the eight colours, so it is
//! tested on the two contrast themes Windows ships without switching the
//! machine into one.

use gpui_kit::component::{ThemeConfig, ThemeMode};
use gpui_kit::{Hsla, Rgba};
use serde_json::Value;

use super::color::{self, luminance};
use super::data::{RoleMap, ThemeDataError};
use super::tokens::{NavakTokens, Shadows};

/// One of the eight colours of a contrast theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemColor {
    /// Background of content.
    Window,
    /// Text on `Window`.
    WindowText,
    /// Hyperlinks.
    Hotlight,
    /// Disabled text, and nothing else.
    GrayText,
    /// Background of selected items.
    Highlight,
    /// Text on `Highlight`.
    HighlightText,
    /// Background of buttons.
    ButtonFace,
    /// Text on `ButtonFace`.
    ButtonText,
}

impl SystemColor {
    /// The `GetSysColor` index name, as the gallery shows the source.
    pub fn api_name(self) -> &'static str {
        match self {
            Self::Window => "COLOR_WINDOW",
            Self::WindowText => "COLOR_WINDOWTEXT",
            Self::Hotlight => "COLOR_HOTLIGHT",
            Self::GrayText => "COLOR_GRAYTEXT",
            Self::Highlight => "COLOR_HIGHLIGHT",
            Self::HighlightText => "COLOR_HIGHLIGHTTEXT",
            Self::ButtonFace => "COLOR_BTNFACE",
            Self::ButtonText => "COLOR_BTNTEXT",
        }
    }
}

/// The eight colours of a contrast theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContrastPalette {
    /// `COLOR_WINDOW`.
    pub window: Hsla,
    /// `COLOR_WINDOWTEXT`.
    pub window_text: Hsla,
    /// `COLOR_HOTLIGHT`.
    pub hotlight: Hsla,
    /// `COLOR_GRAYTEXT`.
    pub gray_text: Hsla,
    /// `COLOR_HIGHLIGHT`.
    pub highlight: Hsla,
    /// `COLOR_HIGHLIGHTTEXT`.
    pub highlight_text: Hsla,
    /// `COLOR_BTNFACE`.
    pub button_face: Hsla,
    /// `COLOR_BTNTEXT`.
    pub button_text: Hsla,
}

fn rgb(hex: u32) -> Hsla {
    gpui_kit::rgb(hex).into()
}

fn from_system(color: navak_win::appearance::Rgb) -> Hsla {
    Rgba {
        r: f32::from(color.r) / 255.,
        g: f32::from(color.g) / 255.,
        b: f32::from(color.b) / 255.,
        a: 1.,
    }
    .into()
}

impl ContrastPalette {
    /// Windows 10 "High Contrast Black": the gallery shows it when the
    /// system is not in a contrast theme, so the theme can be looked at
    /// without switching the machine.
    pub fn windows_black() -> Self {
        Self {
            window: rgb(0x000000),
            window_text: rgb(0xffffff),
            hotlight: rgb(0xffff00),
            gray_text: rgb(0x3ff23f),
            highlight: rgb(0x1aebff),
            highlight_text: rgb(0x000000),
            button_face: rgb(0x000000),
            button_text: rgb(0xffffff),
        }
    }

    /// Windows 10 "High Contrast White".
    pub fn windows_white() -> Self {
        Self {
            window: rgb(0xffffff),
            window_text: rgb(0x000000),
            hotlight: rgb(0x00009f),
            gray_text: rgb(0x600000),
            highlight: rgb(0x37006e),
            highlight_text: rgb(0xffffff),
            button_face: rgb(0xffffff),
            button_text: rgb(0x000000),
        }
    }

    /// The colours Windows reports.
    pub fn from_system(colors: navak_win::appearance::SystemColors) -> Self {
        Self {
            window: from_system(colors.window),
            window_text: from_system(colors.window_text),
            hotlight: from_system(colors.hotlight),
            gray_text: from_system(colors.gray_text),
            highlight: from_system(colors.highlight),
            highlight_text: from_system(colors.highlight_text),
            button_face: from_system(colors.button_face),
            button_text: from_system(colors.button_text),
        }
    }

    /// The colour of `which`.
    pub fn get(&self, which: SystemColor) -> Hsla {
        match which {
            SystemColor::Window => self.window,
            SystemColor::WindowText => self.window_text,
            SystemColor::Hotlight => self.hotlight,
            SystemColor::GrayText => self.gray_text,
            SystemColor::Highlight => self.highlight,
            SystemColor::HighlightText => self.highlight_text,
            SystemColor::ButtonFace => self.button_face,
            SystemColor::ButtonText => self.button_text,
        }
    }

    /// Dark when the window background is: the library then takes its dark
    /// fallbacks for anything this theme does not set.
    pub fn mode(&self) -> ThemeMode {
        if luminance(self.window) < 0.18 {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        }
    }
}

use SystemColor::{
    ButtonFace, ButtonText, GrayText, Highlight, HighlightText, Hotlight, Window, WindowText,
};

/// Where every Navak role comes from under a contrast theme.
///
/// Surfaces are all `Window`: the contrast theme has one background, and
/// regions are told apart by the hairline, which is `WindowText` here. The
/// hover is `Window` too: `Highlight` would need `HighlightText` on top,
/// and rows keep their own text colour. Secondary text is `WindowText`,
/// never `GrayText`, which Windows reserves for disabled text. The session
/// states differ by shape first; their colours are the palette's distinct
/// ones: waiting uses the accent (`Highlight`), an error `Hotlight`, the
/// only other colour that is not text, and sleeping `GrayText` for its
/// glyph only.
///
/// The roles added for the "Signal" look follow the same rules: tints (the
/// waiting row, the question card, diff lines, card insets, shortcut caps)
/// are `Window`, their outlines and the journal rail `WindowText`; the
/// amber "waits for you" becomes the accent pair `Highlight` /
/// `HighlightText`, as the waiting state already does.
pub const ROLE_SOURCES: [(&str, SystemColor); 62] = [
    ("surface.app", Window),
    ("surface.panel", Window),
    ("surface.canvas", Window),
    ("surface.raised", Window),
    ("surface.hover", Window),
    ("surface.selected", Window),
    ("text.primary", WindowText),
    ("text.secondary", WindowText),
    ("text.tertiary", WindowText),
    ("text.disabled", GrayText),
    ("text.accent", Hotlight),
    ("border.hairline", WindowText),
    ("border.control", WindowText),
    ("border.focus", Highlight),
    ("accent.solid", Highlight),
    ("accent.solid_hover", Highlight),
    ("accent.on_solid", HighlightText),
    ("signal.success", WindowText),
    ("attention.text", Highlight),
    ("attention.solid", Highlight),
    ("attention.solid_hover", Highlight),
    ("attention.on_solid", HighlightText),
    ("attention.row", Window),
    ("attention.card", Window),
    ("attention.border", Highlight),
    ("card.background", Window),
    ("card.border", WindowText),
    ("card.inset", Window),
    ("journal.line", WindowText),
    ("journal.node", WindowText),
    ("diff.added", Window),
    ("diff.removed", Window),
    ("diff.added_text", WindowText),
    ("diff.removed_text", WindowText),
    ("syntax.keyword", WindowText),
    ("syntax.type", WindowText),
    ("syntax.function", WindowText),
    ("syntax.string", WindowText),
    ("syntax.number", WindowText),
    ("syntax.comment", WindowText),
    ("kbd.background", Window),
    ("kbd.border", WindowText),
    ("session.working.icon", WindowText),
    ("session.working.label", Window),
    ("session.working.label_text", WindowText),
    ("session.waiting.icon", Highlight),
    ("session.waiting.label", Window),
    ("session.waiting.label_text", Highlight),
    ("session.sleeping.icon", GrayText),
    ("session.sleeping.label", Window),
    ("session.sleeping.label_text", WindowText),
    ("session.error.icon", Hotlight),
    ("session.error.label", Window),
    ("session.error.label_text", Hotlight),
    ("surface.well", Window),
    ("surface.fill", Window),
    ("text.faint", WindowText),
    ("border.strong", WindowText),
    ("accent.ring", Highlight),
    ("signal.danger", WindowText),
    ("attention.outline", Highlight),
    ("agent.claude", WindowText),
];

/// The system colour a role takes under a contrast theme.
pub fn role_source(role: &str) -> Option<SystemColor> {
    ROLE_SOURCES
        .iter()
        .find(|(name, _)| *name == role)
        .map(|(_, source)| *source)
}

/// Every Navak role from `palette`. Pure.
pub fn tokens(palette: &ContrastPalette) -> Result<NavakTokens, ThemeDataError> {
    let mut roles = RoleMap::new(
        "Navak High Contrast",
        ROLE_SOURCES
            .iter()
            .map(|(role, source)| ((*role).to_owned(), palette.get(*source)))
            .collect(),
    );
    let mut tokens = NavakTokens::from_roles(&mut roles)?;
    // Contrast themes draw no shadows: depth is a line, not a shade.
    tokens.shadow = Shadows::NONE;
    Ok(tokens)
}

/// The system colour a library colour key takes, with an opacity for the
/// two layers drawn over content (selection and the dialog overlay).
fn library_source(key: &str) -> (SystemColor, f32) {
    match key {
        "primary.background"
        | "primary.hover.background"
        | "primary.active.background"
        | "button.primary.background"
        | "button.primary.hover.background"
        | "button.primary.active.background"
        | "accent.background"
        | "sidebar.accent.background"
        | "sidebar.primary.background"
        | "progress.bar.background"
        | "info.background"
        | "info.hover.background"
        | "info.active.background" => (Highlight, 1.),
        "primary.foreground"
        | "button.primary.foreground"
        | "accent.foreground"
        | "sidebar.accent.foreground"
        | "sidebar.primary.foreground"
        | "info.foreground" => (HighlightText, 1.),
        "ring"
        | "list.active.border"
        | "table.active.border"
        | "drag.border"
        | "scrollbar.thumb.hover.background" => (Highlight, 1.),
        // Selected text keeps its own colour, so the highlight stays
        // translucent enough for `WindowText` to read through it.
        "selection.background" => (Highlight, 0.4),
        "overlay" => (Window, 0.6),
        "link" | "link.hover" | "link.active" | "list.highlight.foreground" => (Hotlight, 1.),
        "button.background"
        | "button.hover.background"
        | "button.active.background"
        | "secondary.background"
        | "secondary.hover.background"
        | "secondary.active.background"
        | "button.secondary.background"
        | "button.secondary.hover.background"
        | "button.secondary.active.background" => (ButtonFace, 1.),
        "button.foreground" | "secondary.foreground" | "button.secondary.foreground" => {
            (ButtonText, 1.)
        }
        "skeleton.background" => (GrayText, 1.),
        // The track of an unchecked switch; a checked one takes the primary
        // colour, so on and off differ by colour as well as by the thumb.
        "scrollbar.thumb.background"
        | "slider.thumb.background"
        | "caret"
        | "switch.background" => (WindowText, 1.),
        "switch.thumb.background" => (Window, 1.),
        _ if key.ends_with("foreground") || key.ends_with("border") || key == "border" => {
            (WindowText, 1.)
        }
        _ if key.starts_with("chart.") || key.starts_with("base.") => (WindowText, 1.),
        _ if key.ends_with("background") => (Window, 1.),
        _ => (WindowText, 1.),
    }
}

/// The library half of the contrast theme: `base` (the Navak theme of the
/// same mode, for fonts and radii) with every colour key the library knows
/// set from `palette`, and no shadows. Pure.
pub fn config(
    palette: &ContrastPalette,
    base: &ThemeConfig,
) -> Result<ThemeConfig, ThemeDataError> {
    let mut value = serde_json::to_value(base)?;
    // Serialising writes every key the library knows, set or not, so keys
    // the theme file leaves to library fallbacks (tints of the accent and
    // the signals) are replaced too.
    if let Some(colors) = value.get_mut("colors").and_then(Value::as_object_mut) {
        for (key, slot) in colors.iter_mut() {
            let (source, alpha) = library_source(key);
            let mut color = palette.get(source);
            color.a = alpha;
            *slot = Value::String(color::hex(color));
        }
    }
    if let Some(theme) = value.as_object_mut() {
        theme.insert("name".into(), Value::String("Navak High Contrast".into()));
        theme.insert("shadow".into(), Value::Bool(false));
        let mode = match palette.mode() {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
        };
        theme.insert("mode".into(), Value::String(mode.into()));
    }
    Ok(serde_json::from_value(value)?)
}

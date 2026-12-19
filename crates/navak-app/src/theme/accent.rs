//! The system accent colour as Navak's accent.
//!
//! The user's accent is chosen for Windows' own chrome, not for text on our
//! surfaces: a yellow is unreadable on white, a navy on our dark canvas. So
//! it is never used as is. Its hue and saturation are kept and only the
//! lightness moves, step by step, until every role derived from it meets the
//! same contrast as Navak's own accent: text and the focus ring against every
//! surface, the label of the waiting state, and the text on the filled
//! control. A colour that is a grey (white, black, any neutral) is no accent
//! at all on our neutral surfaces; it, and any colour no lightness can save,
//! is refused and the caller keeps Navak's accent.
//!
//! The accent is the cool colour of controls: links, the focus ring, the
//! filled default button. It never touches the session states or the amber
//! "waits for you": those are meanings, and an orange or yellow accent would
//! otherwise make a running session look like one that waits.

use gpui_kit::Hsla;

use super::color::{NON_TEXT_CONTRAST, TEXT_CONTRAST, contrast, luminance};
use super::tokens::NavakTokens;

/// Which accent the interface uses; kept by [`crate::look`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccentChoice {
    /// Navak's own blue iris, as the themes are written.
    #[default]
    Navak,
    /// A teal, adapted to the theme like the system accent.
    Teal,
    /// A violet.
    Violet,
    /// A green.
    Green,
    /// A rose.
    Rose,
    /// The Windows accent colour, adapted to the theme.
    System,
}

impl AccentChoice {
    /// The colour a preset starts from; [`derive`] moves its lightness until
    /// it meets the theme's contrast. `None` for Navak's own and the system's.
    pub fn preset(self) -> Option<Hsla> {
        let rgb = match self {
            Self::Navak | Self::System => return None,
            Self::Teal => 0x22b8c6,
            Self::Violet => 0xa48bfa,
            Self::Green => 0x3fb96a,
            Self::Rose => 0xf0679a,
        };
        Some(gpui_kit::rgb(rgb).into())
    }
}

/// Why a system accent was not used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccentError {
    /// The colour has (almost) no hue, so it would look like text.
    #[error("the colour is a grey and cannot stand apart from text")]
    Achromatic,
    /// No lightness of this hue meets the contrast thresholds.
    #[error("no lightness of the colour meets the contrast thresholds")]
    NoLightness,
}

/// Every accent-derived role for one theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AccentRoles {
    /// Accent text and links.
    pub text: Hsla,
    /// Keyboard focus ring.
    pub focus: Hsla,
    /// Filled control at rest.
    pub solid: Hsla,
    /// Filled control under the pointer.
    pub solid_hover: Hsla,
    /// Text on the fill.
    pub on_solid: Hsla,
    /// A quiet tint of the accent: the library's active list row.
    pub tint: Hsla,
}

/// Below this saturation a colour reads as grey.
const MIN_SATURATION: f32 = 0.2;
/// Lightness step of the search.
const STEP: f32 = 0.01;
/// How far the hover fill sits from the rest fill.
const HOVER_SHIFT: f32 = 0.05;

fn with_lightness(color: Hsla, l: f32) -> Hsla {
    Hsla {
        l: l.clamp(0., 1.),
        a: 1.,
        ..color
    }
}

/// Lightness values from `start` towards `toward` (0 or 1), `start` first.
fn steps(start: f32, toward: f32) -> impl Iterator<Item = f32> {
    let direction = if toward > start { STEP } else { -STEP };
    let count = ((toward - start).abs() / STEP).ceil() as usize + 1;
    (0..count).map(move |i| (start + direction * i as f32).clamp(0., 1.))
}

fn min_contrast(color: Hsla, backgrounds: &[Hsla]) -> f32 {
    backgrounds
        .iter()
        .map(|background| contrast(color, *background))
        .fold(f32::INFINITY, f32::min)
}

/// Adapts `accent` to the theme whose roles are `base`. Pure.
///
/// # Errors
/// [`AccentError`] when the colour cannot serve as an accent here; the
/// caller then keeps the theme's own accent.
pub fn derive(accent: Hsla, base: &NavakTokens) -> Result<AccentRoles, AccentError> {
    if accent.s < MIN_SATURATION || accent.l <= 0.03 || accent.l >= 0.97 {
        return Err(AccentError::Achromatic);
    }
    let surfaces = [
        base.surface.app,
        base.surface.panel,
        base.surface.canvas,
        base.surface.raised,
        base.surface.hover,
        base.surface.selected,
        // Links and the focus ring also sit on cards and their insets.
        base.card.background,
        base.card.inset,
    ];
    let dark = luminance(base.surface.canvas) < 0.18;
    // Text has to stand out from the surfaces: lighter on dark, darker on
    // light. The tint moves a little from the canvas towards the hue.
    let away_from_surface = if dark { 1. } else { 0. };
    let tint = Hsla {
        h: accent.h,
        s: accent.s.min(0.35),
        l: base.surface.canvas.l + if dark { 0.06 } else { -0.06 },
        a: 1.,
    };

    let mut backgrounds = surfaces.to_vec();
    backgrounds.push(tint);
    let text = steps(accent.l, away_from_surface)
        .map(|l| with_lightness(accent, l))
        .find(|color| min_contrast(*color, &backgrounds) >= TEXT_CONTRAST)
        .ok_or(AccentError::NoLightness)?;
    // Text contrast implies the 3:1 a focus ring needs; checked anyway so a
    // change of thresholds cannot slip through.
    if min_contrast(text, &surfaces) < NON_TEXT_CONTRAST {
        return Err(AccentError::NoLightness);
    }

    // The fill keeps as much of the original as it can: try white text
    // (darken the fill) and near-black text (lighten it) and take the one
    // that moves the lightness least.
    let candidates = [(base.accent.on_solid, 0.), (base.text.primary, 1.)]
        .into_iter()
        .chain([(white(), 0.), (black(), 1.)])
        .filter_map(|(on, toward)| {
            steps(accent.l, toward)
                .map(|l| (l, with_lightness(accent, l)))
                .find(|(l, fill)| {
                    let hover = with_lightness(accent, hover_lightness(*l, toward));
                    contrast(on, *fill) >= TEXT_CONTRAST && contrast(on, hover) >= TEXT_CONTRAST
                })
                .map(|(l, fill)| (l, fill, on, toward))
        });
    let (l, solid, on_solid, toward) = candidates
        .min_by(|a, b| (a.0 - accent.l).abs().total_cmp(&(b.0 - accent.l).abs()))
        .ok_or(AccentError::NoLightness)?;
    Ok(AccentRoles {
        text,
        focus: text,
        solid,
        solid_hover: with_lightness(accent, hover_lightness(l, toward)),
        on_solid,
        tint,
    })
}

/// The hover fill moves further from the text on it, so it never loses
/// contrast the rest fill has.
fn hover_lightness(l: f32, toward: f32) -> f32 {
    if toward > l {
        l + HOVER_SHIFT
    } else {
        l - HOVER_SHIFT
    }
}

fn white() -> Hsla {
    gpui_kit::rgb(0xffffff).into()
}

fn black() -> Hsla {
    gpui_kit::rgb(0x000000).into()
}

impl AccentRoles {
    /// `tokens` with its accent replaced.
    pub fn apply(&self, tokens: NavakTokens) -> NavakTokens {
        let mut tokens = tokens;
        tokens.text.accent = self.text;
        tokens.border.focus = self.focus;
        tokens.accent.solid = self.solid;
        tokens.accent.solid_hover = self.solid_hover;
        tokens.accent.on_solid = self.on_solid;
        tokens
    }

    /// The library colour keys that carry the accent, with their new values.
    pub fn library_overrides(&self) -> Vec<(&'static str, Hsla)> {
        let mut selection = self.solid;
        selection.a = 0.4;
        vec![
            ("primary.background", self.solid),
            ("primary.hover.background", self.solid_hover),
            ("primary.active.background", self.solid_hover),
            ("primary.foreground", self.on_solid),
            ("info.background", self.solid),
            ("info.foreground", self.on_solid),
            ("ring", self.focus),
            ("caret", self.focus),
            ("link", self.text),
            ("base.blue", self.text),
            ("list.active.background", self.tint),
            ("list.active.border", self.solid),
            ("selection.background", selection),
        ]
    }

    /// Role names that come from the accent, for the gallery.
    pub const ROLES: [&'static str; 5] = [
        "text.accent",
        "border.focus",
        "accent.solid",
        "accent.solid_hover",
        "accent.on_solid",
    ];
}

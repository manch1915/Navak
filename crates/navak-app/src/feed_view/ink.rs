//! The colours and sizes the feed and the request card are drawn in.
//!
//! Each colour stands for a role of the theme, so the centre of the window
//! follows the theme, its tint, its accent and its contrast palette.

use gpui_kit::{Hsla, Rems, rems};

use crate::theme::NavakTokens;
use crate::theme::metrics::REFERENCE_REM_PX;

/// The palette of the centre column in one theme.
#[derive(Clone, Copy, Debug)]
pub struct Ink {
    /// The dark theme.
    pub dark: bool,
    /// The feed's background.
    pub canvas: Hsla,
    /// Side surfaces: floating pills over the feed.
    pub side: Hsla,
    /// A raised surface: the user's bubble.
    pub raised: Hsla,
    /// The sunk surface of a code block.
    pub well: Hsla,
    /// Hairlines.
    pub line: Hsla,
    /// Frames of cards, buttons and key caps.
    pub line_strong: Hsla,
    /// Main text.
    pub text: Hsla,
    /// Second level of text.
    pub text2: Hsla,
    /// Captions, times, icons.
    pub muted: Hsla,
    /// The quietest marks: chevrons, the time by a bubble.
    pub faint: Hsla,
    /// The one colour of an action: the default answer's fill.
    pub blue: Hsla,
    /// Work under way: its text and mark.
    pub blue_text: Hsla,
    /// Text on blue.
    pub on_blue: Hsla,
    /// Waiting on the user.
    pub amber: Hsla,
    /// Added lines.
    pub green: Hsla,
    /// Failure.
    pub red: Hsla,
}

impl Ink {
    /// The palette of the theme `t` belongs to.
    pub fn of(t: &NavakTokens) -> Self {
        Self {
            dark: t.surface.canvas.l < 0.5,
            canvas: t.surface.canvas,
            side: t.surface.panel,
            raised: t.surface.fill,
            well: t.surface.well,
            line: t.border.hairline,
            line_strong: t.border.strong,
            text: t.text.primary,
            text2: t.text.secondary,
            muted: t.text.tertiary,
            faint: t.text.faint,
            blue: t.accent.solid,
            blue_text: t.session.working.icon,
            on_blue: t.accent.on_solid,
            amber: t.attention.text,
            green: t.diff.added_text,
            red: t.session.error.icon,
        }
    }

    /// The frame of a request card.
    pub fn amber_frame(&self) -> Hsla {
        self.amber.alpha(if self.dark { 0.5 } else { 0.55 })
    }

    /// The fill of a request card.
    pub fn amber_fill(&self) -> Hsla {
        self.amber.alpha(if self.dark { 0.08 } else { 0.07 })
    }

    /// The fill under a failed command's output.
    pub fn red_fill(&self) -> Hsla {
        self.red.alpha(if self.dark { 0.08 } else { 0.06 })
    }

    /// The ring around the default answer.
    pub fn blue_ring(&self) -> Hsla {
        self.blue.alpha(if self.dark { 0.45 } else { 0.3 })
    }
}

/// Logical pixels as rems, for sizes with a fraction (13.5 px text).
pub fn px_f(px: f32) -> Rems {
    rems(px / REFERENCE_REM_PX)
}

/// A colour as `0xRRGGBB`, for comparing colours that took different paths.
#[cfg(test)]
pub(crate) fn hex_of(color: Hsla) -> u32 {
    let rgba = gpui_kit::Rgba::from(color);
    let byte = |v: f32| (v * 255.).round().clamp(0., 255.) as u32;
    byte(rgba.r) << 16 | byte(rgba.g) << 8 | byte(rgba.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_palettes_keep_text_apart_from_their_canvas() {
        let themes = crate::theme::embedded_themes().expect("embedded themes");
        for (tokens, dark) in [(&themes.dark.tokens, true), (&themes.light.tokens, false)] {
            let ink = Ink::of(tokens);
            assert_eq!(ink.dark, dark);
            // Measured as contrast rather than lightness: the dark canvas
            // is grey now, and the ratio is what the eye reads.
            let contrast = crate::theme::color::contrast;
            assert!(contrast(ink.text, ink.canvas) >= 7., "dark: {dark}");
            assert!(
                contrast(ink.muted, ink.canvas) >= crate::theme::color::TEXT_CONTRAST,
                "dark: {dark}"
            );
        }
    }

    /// The centre column paints with the theme's roles, so a change of the
    /// palette reaches the feed without a second copy here.
    #[test]
    fn the_feed_paints_with_the_themes_roles() {
        let themes = crate::theme::embedded_themes().expect("embedded themes");
        for tokens in [&themes.dark.tokens, &themes.light.tokens] {
            let ink = Ink::of(tokens);
            let got = [
                ink.canvas, ink.side, ink.raised, ink.well, ink.line, ink.text, ink.text2,
                ink.muted, ink.faint, ink.blue, ink.amber, ink.green, ink.red,
            ]
            .map(hex_of);
            let want = [
                tokens.surface.canvas,
                tokens.surface.panel,
                tokens.surface.fill,
                tokens.surface.well,
                tokens.border.hairline,
                tokens.text.primary,
                tokens.text.secondary,
                tokens.text.tertiary,
                tokens.text.faint,
                tokens.accent.solid,
                tokens.attention.text,
                tokens.diff.added_text,
                tokens.session.error.icon,
            ]
            .map(hex_of);
            assert_eq!(got, want, "dark: {}", ink.dark);
        }
    }
}

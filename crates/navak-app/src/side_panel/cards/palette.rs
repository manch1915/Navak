//! Colours and sizes of the cards and the rail, every colour a role of the
//! theme.

use gpui_kit::{BoxShadow, Hsla, point, px};

use crate::theme::NavakTokens;

/// The cards' colours.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Whether the theme is dark.
    pub dark: bool,
    /// Cards and rail.
    pub side: Hsla,
    /// Hairlines inside a card, tracks of bars.
    pub line: Hsla,
    /// The card's frame.
    pub line_strong: Hsla,
    /// Hover of a row.
    pub hover: Hsla,
    /// Main text.
    pub text: Hsla,
    /// Second level: files, legend.
    pub text2: Hsla,
    /// Captions, icons.
    pub muted: Hsla,
    /// Chevrons.
    pub faint: Hsla,
    /// Waits for the owner.
    pub amber: Hsla,
    /// Added lines.
    pub green: Hsla,
    /// Removed lines, a server down.
    pub red: Hsla,
}

impl Palette {
    /// The palette of the theme `t` belongs to.
    pub fn of(t: &NavakTokens) -> Self {
        Self {
            dark: t.surface.canvas.l < 0.5,
            side: t.card.background,
            line: t.border.hairline,
            line_strong: t.card.border,
            hover: t.surface.fill,
            text: t.text.primary,
            text2: t.text.secondary,
            muted: t.text.tertiary,
            faint: t.text.faint,
            amber: t.attention.text,
            green: t.diff.added_text,
            red: t.session.error.icon,
        }
    }

    /// The light theme lifts the cards off the white canvas a little; the
    /// dark one draws no shadow (it does not show on black).
    pub fn shadow(&self) -> Vec<BoxShadow> {
        if self.dark {
            return Vec::new();
        }
        vec![
            BoxShadow {
                color: gpui_kit::hsla(0., 0., 0., 0.04),
                offset: point(px(0.), px(1.)),
                blur_radius: px(2.),
                spread_radius: px(0.),
                inset: false,
            },
            BoxShadow {
                color: gpui_kit::hsla(0., 0., 0., 0.05),
                offset: point(px(0.), px(6.)),
                blur_radius: px(16.),
                spread_radius: px(-4.),
                inset: false,
            },
        ]
    }

    /// The context bar's segments, darkest first.
    pub fn segment(&self, index: usize) -> Hsla {
        const SHADES: [f32; 5] = [0.92, 0.7, 0.5, 0.34, 0.2];
        self.text.alpha(SHADES[index % SHADES.len()])
    }
}

/// Width of a card.
pub const CARD_W: f32 = 296.;
/// Width of the rail.
pub const RAIL_W: f32 = 56.;
/// Space between the cards (or the rail) and the window's right edge.
pub const EDGE: f32 = 16.;
/// Space between the cards, and above the first.
pub const GAP: f32 = 12.;
/// Space under the window's top bar.
pub const TOP: f32 = 6.;
/// Radius of a card and of the rail.
pub const RADIUS: f32 = 16.;
/// Height of a card's row.
pub const ROW_H: f32 = 34.;
/// Height of a file's row.
pub const FILE_H: f32 = 24.;
/// Height of a section's caption.
pub const CAPTION_H: f32 = 30.;
/// Height of a legend row.
pub const LEGEND_H: f32 = 22.;
/// Padding at the sides of a card.
pub const PAD_X: f32 = 14.;
/// Left edge of the text nested under a row's icon.
pub const NESTED: f32 = 39.;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed_view::ink::hex_of;

    /// The cards paint with the theme's roles, so a change of the palette
    /// reaches them without a second copy here.
    #[test]
    fn the_cards_paint_with_the_themes_roles() {
        let themes = crate::theme::embedded_themes().expect("embedded themes");
        for tokens in [&themes.dark.tokens, &themes.light.tokens] {
            let p = Palette::of(tokens);
            let got = [
                p.side, p.line, p.hover, p.text, p.text2, p.muted, p.faint, p.amber, p.green, p.red,
            ]
            .map(hex_of);
            let want = [
                tokens.card.background,
                tokens.border.hairline,
                tokens.surface.fill,
                tokens.text.primary,
                tokens.text.secondary,
                tokens.text.tertiary,
                tokens.text.faint,
                tokens.attention.text,
                tokens.diff.added_text,
                tokens.session.error.icon,
            ]
            .map(hex_of);
            assert_eq!(got, want, "dark: {}", p.dark);
        }
        // The frame: a little see-through in the dark theme, solid in the
        // light one.
        let dark = Palette::of(&themes.dark.tokens).line_strong.a;
        assert!((dark - 0.9).abs() < 0.01, "{dark}");
        let light = Palette::of(&themes.light.tokens).line_strong.a;
        assert!((light - 1.).abs() < f32::EPSILON, "{light}");
    }
}

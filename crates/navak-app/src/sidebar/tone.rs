//! Colours and sizes of the session list, read from the theme's roles so
//! the list follows the theme, its tint and its contrast palette. Only the
//! six project colours are the list's own.

use gpui_kit::{App, Hsla, Rems, rems, rgb};

use crate::theme::ActiveTokens as _;
use crate::theme::NavakTokens;
use crate::theme::metrics::REFERENCE_REM_PX;

/// The list's palette in one theme.
#[derive(Clone, Copy, Debug)]
pub struct Tone {
    /// Whether the theme is dark.
    pub dark: bool,
    /// The list's own surface (`surface.panel`).
    pub side: Hsla,
    /// The selected row (`surface.selected`).
    pub selected_plate: Hsla,
    /// A row under the pointer (`surface.hover`).
    pub hover_plate: Hsla,
    /// The feed's canvas (`surface.canvas`).
    pub canvas: Hsla,
    /// Hairlines (`border.hairline`).
    pub line: Hsla,
    /// Edges of controls and key caps (`border.strong`).
    pub line_strong: Hsla,
    /// Main text (`text.primary`).
    pub text: Hsla,
    /// Second level: project rows (`text.secondary`).
    pub text2: Hsla,
    /// Captions, last lines, icons (`text.tertiary`).
    pub muted: Hsla,
    /// Chevrons, counts (`text.faint`).
    pub faint: Hsla,
    /// "Working" (`session.working.icon`).
    pub blue_text: Hsla,
    /// "Waits for you" (`attention.text`).
    pub amber: Hsla,
    /// Errors (`session.error.icon`).
    pub red: Hsla,
    /// Claude Code's mark (`agent.claude`).
    pub claude: Hsla,
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// The six project colours, in turn.
const PROJECT_HUES: [u32; 6] = [0xf0609e, 0x3fa7f5, 0xf28a3c, 0x2fbf8f, 0xa78bfa, 0x9ca3af];

impl Tone {
    /// The palette of the theme on screen.
    pub fn of(cx: &App) -> Self {
        Self::from_tokens(cx.tokens())
    }

    /// The palette of the theme whose roles are `t`.
    pub fn from_tokens(t: &NavakTokens) -> Self {
        Self {
            dark: t.surface.canvas.l < 0.5,
            side: t.surface.panel,
            selected_plate: t.surface.selected,
            hover_plate: t.surface.hover,
            canvas: t.surface.canvas,
            line: t.border.hairline,
            line_strong: t.border.strong,
            text: t.text.primary,
            text2: t.text.secondary,
            muted: t.text.tertiary,
            faint: t.text.faint,
            blue_text: t.session.working.icon,
            amber: t.attention.text,
            red: t.session.error.icon,
            claude: t.agent.claude,
        }
    }

    /// The selected row's plate.
    pub fn selected(&self) -> Hsla {
        self.selected_plate
    }

    /// A row under the pointer.
    pub fn hover(&self) -> Hsla {
        self.hover_plate
    }

    /// The letters of project number `index`'s two-letter mark; its plate
    /// is the same colour, see [`Tone::project_plate`].
    pub fn project_letters(&self, index: i64) -> Hsla {
        let hue = PROJECT_HUES[index.rem_euclid(PROJECT_HUES.len() as i64) as usize];
        let mut color = c(hue);
        if !self.dark {
            color.l *= 0.78;
        }
        color
    }

    /// The plate behind project number `index`'s letters.
    pub fn project_plate(&self, index: i64) -> Hsla {
        let hue = PROJECT_HUES[index.rem_euclid(PROJECT_HUES.len() as i64) as usize];
        c(hue).alpha(if self.dark { 0.16 } else { 0.13 })
    }
}

/// Logical pixels at 100 % as rems, for the fractional sizes of the
/// scale (13.5, 8.5); the theme's own helper takes whole pixels.
pub fn lp(px: f32) -> Rems {
    rems(px / REFERENCE_REM_PX)
}

/// Two letters of a project's name: the first letters of its first two
/// words (split on `-`, `_`, `.` and spaces), or its first two letters.
pub fn project_letters(name: &str) -> String {
    let words: Vec<&str> = name
        .split(['-', '_', '.', ' '])
        .filter(|word| !word.is_empty())
        .collect();
    let letters: String = if words.len() >= 2 {
        words
            .iter()
            .filter_map(|word| word.chars().next())
            .take(2)
            .collect()
    } else {
        name.chars()
            .filter(|c| c.is_alphanumeric())
            .take(2)
            .collect()
    };
    letters.to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn themes() -> crate::theme::ThemePair {
        match crate::theme::embedded_themes() {
            Ok(themes) => themes,
            Err(error) => panic!("embedded themes do not parse: {error}"),
        }
    }

    #[test]
    fn a_project_mark_takes_two_words_or_two_letters() {
        assert_eq!(project_letters("orbita-api"), "OA");
        assert_eq!(project_letters("navak"), "NA");
        assert_eq!(project_letters("лоция"), "ЛО");
        assert_eq!(project_letters("my_big.app"), "MB");
        assert_eq!(project_letters(""), "");
    }

    #[test]
    fn project_colours_go_round_for_any_id() {
        let tone = Tone::from_tokens(&themes().dark.tokens);
        assert_eq!(tone.project_letters(1), tone.project_letters(7));
        assert_eq!(tone.project_letters(-1), tone.project_letters(5));
    }

    /// The list paints with the theme's roles: the selected row stands off
    /// the list and off the pointer's plate in both themes.
    #[test]
    fn the_list_takes_its_plates_from_the_theme() {
        let themes = themes();
        for (tokens, dark) in [(&themes.dark.tokens, true), (&themes.light.tokens, false)] {
            let tone = Tone::from_tokens(tokens);
            assert_eq!(tone.dark, dark);
            assert_eq!(tone.side, tokens.surface.panel);
            assert_eq!(tone.selected(), tokens.surface.selected);
            assert_ne!(tone.selected(), tone.side);
            assert_ne!(tone.hover(), tone.side);
            assert_ne!(tone.hover(), tone.selected());
        }
    }
}

//! The cast of the neutral colours: graphite as written, a pure grey, or a
//! warm grey.
//!
//! Only hue and saturation of the neutral roles move; their lightness stays,
//! so every contrast the themes were checked for holds within a rounding
//! step. Colours with a meaning (the accent, amber, the session states, the
//! diff and syntax roles) are never touched.

use gpui_kit::Hsla;

use super::tokens::NavakTokens;

/// The cast of the neutral surfaces and text. Not a theme of its own: it
/// applies to the dark and the light theme alike.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tint {
    /// The themes as written: a cool graphite.
    #[default]
    Graphite,
    /// No cast at all: pure greys.
    Neutral,
    /// A warm, paper-like grey.
    Warm,
}

/// Hue (0–1) and saturation every neutral takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cast {
    /// Hue as a fraction of the circle.
    pub hue: f32,
    /// Saturation, kept low so the lightness reads the same.
    pub saturation: f32,
}

impl Tint {
    /// Every cast, in the order the palette offers them.
    pub const ALL: [Self; 3] = [Self::Graphite, Self::Neutral, Self::Warm];

    /// The cast to apply; `None` keeps the themes as written.
    pub fn cast(self) -> Option<Cast> {
        match self {
            Self::Graphite => None,
            Self::Neutral => Some(Cast {
                hue: 0.,
                saturation: 0.,
            }),
            Self::Warm => Some(Cast {
                hue: 35. / 360.,
                saturation: 0.07,
            }),
        }
    }
}

impl Cast {
    /// `color` with this cast; its lightness and alpha stay.
    pub fn apply(self, color: Hsla) -> Hsla {
        Hsla {
            h: self.hue,
            s: self.saturation,
            ..color
        }
    }
}

/// Library colour keys that hold neutrals in both themes.
pub const NEUTRAL_LIBRARY_KEYS: &[&str] = &[
    "background",
    "foreground",
    "border",
    "input.border",
    "muted.background",
    "muted.foreground",
    "accent.background",
    "accent.foreground",
    "secondary.background",
    "secondary.hover.background",
    "secondary.active.background",
    "secondary.foreground",
    "button.hover.background",
    "button.active.background",
    "popover.background",
    "popover.foreground",
    "sidebar.background",
    "sidebar.foreground",
    "sidebar.border",
    "sidebar.accent.background",
    "sidebar.accent.foreground",
    "title_bar.background",
    "title_bar.border",
    "status_bar.background",
    "status_bar.border",
    "list.background",
    "list.hover.background",
    "list.active.background",
    "scrollbar.thumb.background",
    "scrollbar.thumb.hover.background",
    "window.border",
];

impl NavakTokens {
    /// The same roles with `cast` on every neutral one.
    pub fn tinted(self, cast: Cast) -> Self {
        let c = |color: Hsla| cast.apply(color);
        let mut t = self;
        t.surface.app = c(t.surface.app);
        t.surface.panel = c(t.surface.panel);
        t.surface.canvas = c(t.surface.canvas);
        t.surface.raised = c(t.surface.raised);
        t.surface.hover = c(t.surface.hover);
        t.surface.selected = c(t.surface.selected);
        t.surface.well = c(t.surface.well);
        t.surface.fill = c(t.surface.fill);
        t.text.faint = c(t.text.faint);
        t.border.strong = c(t.border.strong);
        t.text.primary = c(t.text.primary);
        t.text.secondary = c(t.text.secondary);
        t.text.tertiary = c(t.text.tertiary);
        t.text.disabled = c(t.text.disabled);
        t.border.hairline = c(t.border.hairline);
        t.border.control = c(t.border.control);
        t.card.background = c(t.card.background);
        t.card.border = c(t.card.border);
        t.card.inset = c(t.card.inset);
        t.journal.line = c(t.journal.line);
        t.journal.node = c(t.journal.node);
        t.kbd.background = c(t.kbd.background);
        t.kbd.border = c(t.kbd.border);
        t.syntax.comment = c(t.syntax.comment);
        t.session.sleeping.icon = c(t.session.sleeping.icon);
        t.session.sleeping.label = c(t.session.sleeping.label);
        t.session.sleeping.label_text = c(t.session.sleeping.label_text);
        t
    }
}

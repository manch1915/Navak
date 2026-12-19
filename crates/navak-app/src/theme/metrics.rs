//! Sizes that depend on the density: the type scale, spacing and the heights
//! of rows and controls. Colours live in the theme data; these do not change
//! with the theme.
//!
//! Every length is a whole number of pixels at the reference rem and stored
//! in rems, so the interface zoom (the library's base font) scales Navak's
//! own layout together with library components, and at 100 % no text size,
//! line or gap lands between pixels.

use std::sync::OnceLock;

use gpui_kit::component::Size;
use gpui_kit::{FontFeatures, FontWeight, Rems, Styled, rems};

/// The library's base font at 100 % zoom: the window rem every role is
/// expressed against. The themes name it explicitly (a test checks), so a
/// change of the library default cannot shift Navak's whole scale.
pub const REFERENCE_REM_PX: f32 = 16.;

/// Interface typeface: Segoe UI, the face Windows ships (see
/// [`super::fonts`]). Named instead of `.SystemUIFont`: that name follows
/// the icon-title font, which a user can change to anything.
pub const UI_FONT: &str = super::fonts::SYSTEM_UI_FONT;

/// Code typeface: JetBrains Mono, embedded. Screens read
/// [`super::fonts::mono_font`], which falls back to Consolas.
pub const MONO_FONT: &str = super::fonts::EMBEDDED_MONO_FONT;

/// No text is smaller: below it the interface face loses legibility at 100 %.
pub const MIN_TEXT_PX: u16 = 11;

/// Height of the header of every right-hand panel (changes, files,
/// terminal, MCP and resources), so switching panels never moves the line.
pub const PANEL_HEADER_PX: u16 = 40;

/// The base the design scale is written at; other densities scale it.
const DESIGN_BASE_PX: f32 = 13.;

/// A tight line of interface text: Segoe UI's ascent plus descent is
/// 1.33 em, so accents and descenders stay inside the line.
pub const UI_CONTENT_EM: f32 = 1.33;

/// What an interface line adds to its text: 14 px text on a 20 px line.
pub const UI_LINE_EXTRA_PX: u16 = 6;

/// Leading of reading text in the feed: 14 px prose gets a 21 px line.
pub const PROSE_LEADING: f32 = 1.5;

/// How much fits on the screen. Not stored on disk yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Density {
    /// Smaller text and tighter rows: many sessions on one screen.
    Compact,
    /// The default: 14 px text.
    #[default]
    Standard,
    /// Larger text and roomier rows.
    Comfortable,
}

impl Density {
    /// All densities, from the tightest.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Standard, Self::Comfortable];

    /// Size of body text, the base of the type scale.
    pub fn base_px(self) -> u16 {
        match self {
            Self::Compact => 13,
            Self::Standard => 14,
            Self::Comfortable => 15,
        }
    }

    /// Spacing steps `xxs..xxl` in pixels.
    fn space_px(self) -> [u16; 7] {
        match self {
            Self::Compact => [2, 4, 4, 6, 8, 12, 16],
            Self::Standard => [2, 4, 6, 8, 12, 16, 24],
            Self::Comfortable => [2, 4, 8, 12, 16, 24, 32],
        }
    }

    /// Heights in pixels: one-line row and control, two-line session row,
    /// status bar, state dot.
    fn heights_px(self) -> Heights {
        match self {
            Self::Compact => Heights {
                row: 24,
                session_row: 46,
                status_bar: 22,
                status_dot: 6,
            },
            Self::Standard => Heights {
                row: 28,
                session_row: 48,
                status_bar: 24,
                status_dot: 8,
            },
            Self::Comfortable => Heights {
                row: 32,
                session_row: 52,
                status_bar: 28,
                status_dot: 10,
            },
        }
    }

    /// The library's control size whose frame is closest to [`Sizes::row`].
    /// The library has 20, 24 and 32 px frames and no 28; see DECISIONS.
    fn library_size(self) -> Size {
        match self {
            Self::Compact | Self::Standard => Size::Small,
            Self::Comfortable => Size::Medium,
        }
    }
}

struct Heights {
    row: u16,
    session_row: u16,
    status_bar: u16,
    status_dot: u16,
}

/// Pixels at 100 % as rems against [`REFERENCE_REM_PX`]. Exact: a whole
/// number divided by a power of two is representable in `f32`.
pub fn px_rems(px: u16) -> Rems {
    rems(f32::from(px) / REFERENCE_REM_PX)
}

/// Rounds up to the next even pixel, so a line box splits into two equal
/// whole halves around its text.
fn even_ceil(value: f32) -> u16 {
    let whole = value.ceil() as u16;
    whole + whole % 2
}

/// One step of the type scale: everything a text needs besides its colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextRole {
    /// Typeface.
    pub family: &'static str,
    /// Font size.
    pub size: Rems,
    /// Line box height.
    pub line_height: Rems,
    /// Weight: regular, medium for emphasis in lists and controls, semibold
    /// for headings; never bold.
    pub weight: FontWeight,
}

impl TextRole {
    fn ui(size_px: u16, line_px: u16, weight: FontWeight) -> Self {
        Self {
            family: super::fonts::ui_font(),
            size: px_rems(size_px),
            line_height: px_rems(line_px),
            weight,
        }
    }
}

/// The type scale. Interface text uses a tight line, the feed a loose one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Typography {
    /// Status bar, timestamps, counters, hints.
    pub caption: TextRole,
    /// Interface text: lists, controls, labels. Secondary text has this size
    /// and the secondary colour: a separate step between caption and body
    /// would collapse into one of them in the compact density.
    pub body: TextRole,
    /// Emphasised body: session titles in the list, buttons.
    pub strong: TextRole,
    /// Reading text of the feed: body size with a loose line.
    pub prose: TextRole,
    /// Session title, section headings.
    pub subtitle: TextRole,
    /// Dialog titles, empty states.
    pub title: TextRole,
    /// Code, paths and commands; its line matches prose so code blocks keep
    /// the feed's rhythm.
    pub code: TextRole,
}

impl Typography {
    /// The scale for body text of `base` pixels. The steps are written at a
    /// 13 px base (12 / 13 / 14 prose / 16 / 18, `docs/design/tokens-0.3.md`)
    /// and scale with it, rounded to whole pixels; the caption never goes
    /// under [`MIN_TEXT_PX`]. Interface lines are the size plus
    /// [`UI_LINE_EXTRA_PX`] (14 px text on a 20 px line), reading lines one
    /// and a half sizes (15 on 23). Segoe UI draws a smaller eye than the
    /// face the scale was written for, so the default density reads it at a
    /// 14 px base: the feed's 15 px matches the owner's reference app.
    pub fn for_base(base: u16) -> Self {
        let scaled = |design_px: f32| -> u16 {
            (design_px * f32::from(base) / DESIGN_BASE_PX).round() as u16
        };
        let tight =
            |size: u16| (size + UI_LINE_EXTRA_PX).max(even_ceil(f32::from(size) * UI_CONTENT_EM));
        let loose = |size: u16| (f32::from(size) * PROSE_LEADING).ceil() as u16;

        let caption = scaled(12.).max(MIN_TEXT_PX);
        let prose = scaled(14.);
        let subtitle = scaled(16.);
        let title = scaled(18.);
        // JetBrains Mono is wide: one pixel under the body keeps a code line
        // as long as the prose around it.
        let code = base.saturating_sub(1).max(MIN_TEXT_PX);
        Self {
            caption: TextRole::ui(caption, tight(caption), FontWeight::NORMAL),
            body: TextRole::ui(base, tight(base), FontWeight::NORMAL),
            strong: TextRole::ui(base, tight(base), super::fonts::EMPHASIS),
            prose: TextRole::ui(prose, loose(prose), FontWeight::NORMAL),
            subtitle: TextRole::ui(subtitle, tight(subtitle), FontWeight::SEMIBOLD),
            title: TextRole::ui(title, tight(title), FontWeight::SEMIBOLD),
            code: TextRole {
                family: super::fonts::mono_font(),
                size: px_rems(code),
                line_height: px_rems(loose(code)),
                weight: FontWeight::NORMAL,
            },
        }
    }

    /// Every role with its name, from the smallest; for tests and the
    /// specimen page.
    pub fn roles(&self) -> [(&'static str, TextRole); 7] {
        [
            ("caption", self.caption),
            ("body", self.body),
            ("strong", self.strong),
            ("prose", self.prose),
            ("subtitle", self.subtitle),
            ("title", self.title),
            ("code", self.code),
        ]
    }
}

/// Spacing on a 4 px grid with the 2 px half step for optical adjustment.
/// The names keep their relationships across densities; the values change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spacing {
    /// Optical correction.
    pub xxs: Rems,
    /// Parts of one control.
    pub xs: Rems,
    /// Icon to its label.
    pub sm: Rems,
    /// Inside controls and rows.
    pub md: Rems,
    /// Between groups.
    pub lg: Rems,
    /// Panel padding.
    pub xl: Rems,
    /// Between sections.
    pub xxl: Rems,
}

impl Spacing {
    /// Every step, from the smallest.
    pub fn steps(&self) -> [Rems; 7] {
        [
            self.xxs, self.xs, self.sm, self.md, self.lg, self.xl, self.xxl,
        ]
    }
}

/// Heights of repeated elements.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    /// A one-line list, menu or command row, and Navak's own controls.
    pub row: Rems,
    /// A session in the list: title and preview on two lines.
    pub session_row: Rems,
    /// The status bar.
    pub status_bar: Rems,
    /// Diameter of a state dot.
    pub status_dot: Rems,
}

/// Everything that changes with the density.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    /// Spacing scale.
    pub space: Spacing,
    /// Heights.
    pub size: Sizes,
    /// Type scale.
    pub font: Typography,
    /// Size tier passed to library controls (`Sizable::with_size`).
    pub control: Size,
}

impl Metrics {
    /// The metrics of one density.
    pub fn for_density(density: Density) -> Self {
        let [xxs, xs, sm, md, lg, xl, xxl] = density.space_px().map(px_rems);
        let heights = density.heights_px();
        Self {
            space: Spacing {
                xxs,
                xs,
                sm,
                md,
                lg,
                xl,
                xxl,
            },
            size: Sizes {
                row: px_rems(heights.row),
                session_row: px_rems(heights.session_row),
                status_bar: px_rems(heights.status_bar),
                status_dot: px_rems(heights.status_dot),
            },
            font: Typography::for_base(density.base_px()),
            control: density.library_size(),
        }
    }
}

/// Equal-width digits (OpenType `tnum`). Segoe UI draws proportional
/// digits by default, so counters and times ask for them explicitly.
fn tabular_features() -> FontFeatures {
    static TNUM: OnceLock<FontFeatures> = OnceLock::new();
    TNUM.get_or_init(|| FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)])))
        .clone()
}

/// Applies a [`TextRole`] to any element.
pub trait TextRoleStyle: Styled + Sized {
    /// Sets family, size, line height and weight from `role`.
    fn text_role(self, role: TextRole) -> Self {
        self.font_family(role.family)
            .text_size(role.size)
            .line_height(role.line_height)
            .font_weight(role.weight)
    }

    /// Digits of equal width, for numbers that change in place.
    fn tabular_figures(self) -> Self {
        self.font_features(tabular_features())
    }
}

impl<T: Styled> TextRoleStyle for T {}

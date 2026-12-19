//! The role layer: what interface code reads instead of colours and numbers.
//!
//! Colours differ per theme and come from the embedded theme data; radii,
//! line widths and shadows are the same in both themes and live here;
//! spacing, heights and the type scale depend on the density and come from
//! [`super::metrics`].
//!
//! The look is direction 0.3 (`docs/design/tokens-0.3.md`): a true-black
//! (or white) canvas with three neutral surface tones, hairlines, a single
//! blue for every action and amber only for what waits for the user.

use gpui_kit::component::Size;
use gpui_kit::{BoxShadow, Hsla, Pixels, px};

use super::color;
use super::data::{RoleMap, ThemeDataError};
use super::metrics::{Density, Metrics, Sizes, Spacing, Typography};

/// Every role a Navak screen may use, resolved for one theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavakTokens {
    /// Background levels, from the window frame up to menus and dialogs.
    pub surface: Surfaces,
    /// Text levels.
    pub text: TextColors,
    /// Lines around and between things.
    pub border: Borders,
    /// The single accent, as a filled control.
    pub accent: AccentColors,
    /// Outcome colours that are not session states.
    pub signal: Signals,
    /// "Waits for you": the one amber role of the interface.
    pub attention: AttentionColors,
    /// Colours of the four session states.
    pub session: SessionColors,
    /// Cards in the feed: tool calls, sub-tasks, code.
    pub card: CardColors,
    /// The rail a turn hangs on in the feed, and its nodes.
    pub journal: JournalColors,
    /// Added and removed lines of a diff.
    pub diff: DiffColors,
    /// Colours of code by role.
    pub syntax: SyntaxColors,
    /// Keyboard shortcut caps.
    pub kbd: KbdColors,
    /// Marks of the agents a session runs.
    pub agent: AgentColors,
    /// Spacing scale of the active density.
    pub space: Spacing,
    /// Corner radii.
    pub radius: Radii,
    /// Line widths.
    pub stroke: Strokes,
    /// Shadows; none at rest except the message field.
    pub shadow: Shadows,
    /// Heights of the active density.
    pub size: Sizes,
    /// Type scale of the active density.
    pub font: Typography,
    /// Size tier for library controls in the active density.
    pub control: Size,
}

/// Four surface levels; in the dark theme a higher level is lighter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surfaces {
    /// Window frame: title bar and status bar.
    pub app: Hsla,
    /// Side panels: the session list, the right panel.
    pub panel: Hsla,
    /// The main reading area: the session feed.
    pub canvas: Hsla,
    /// Cards, the message field, menus, popovers and dialogs.
    pub raised: Hsla,
    /// A row or ghost control under the pointer, on any lower level.
    pub hover: Hsla,
    /// The selected row of a side panel.
    pub selected: Hsla,
    /// Code blocks and the message field: a step off the canvas.
    pub well: Hsla,
    /// A filled quiet control: a toggle that is on, the user's own message,
    /// the send button.
    pub fill: Hsla,
}

/// Three text levels plus the accent used for links.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextColors {
    /// Body text and titles.
    pub primary: Hsla,
    /// Secondary text, placeholders and hints; still meets 4.5:1.
    pub secondary: Hsla,
    /// Metadata a step quieter than secondary: times, counts, previews,
    /// group headings, shortcut caps; still meets 4.5:1.
    pub tertiary: Hsla,
    /// Disabled controls only: WCAG exempts them, so this one does not meet
    /// 4.5:1 and must never carry information.
    pub disabled: Hsla,
    /// Chevrons, separators and counts beside a label: the quietest text
    /// that still says something. Below 4.5:1, so it only repeats what a
    /// label next to it already says.
    pub faint: Hsla,
    /// Links and accent text.
    pub accent: Hsla,
}

/// Lines.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Borders {
    /// Decorative separators between regions; no contrast requirement.
    pub hairline: Hsla,
    /// Outline of an input or control that is only recognisable by it (3:1).
    pub control: Hsla,
    /// Keyboard focus ring (3:1).
    pub focus: Hsla,
    /// Outline of cards, the message field, buttons and key caps: they are
    /// told apart by their fill and place, the line only finishes the shape.
    pub strong: Hsla,
}

/// The accent as a filled control: the default button, a selected toggle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AccentColors {
    /// Fill at rest.
    pub solid: Hsla,
    /// Fill under the pointer.
    pub solid_hover: Hsla,
    /// Text and icons on the fill.
    pub on_solid: Hsla,
    /// The ring around the selected answer of a request: translucent.
    pub ring: Hsla,
}

/// Outcome colours usable as text or icons on any surface.
///
/// There is no "warning": amber means "waits for you" and nothing else, so a
/// second amber meaning would blur the one signal the user scans for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Signals {
    /// Something is healthy or done.
    pub success: Hsla,
    /// Something failed: a command, a server.
    pub danger: Hsla,
}

/// "Waits for you": a question, a permission, an outgoing message. Amber is
/// spent on this alone; the system accent never replaces it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttentionColors {
    /// Text: the group heading, the waiting time (4.5:1 on every surface,
    /// on `row` and on `card`).
    pub text: Hsla,
    /// Fill of the main answer button.
    pub solid: Hsla,
    /// That fill under the pointer.
    pub solid_hover: Hsla,
    /// Text and shortcut caps on the fill.
    pub on_solid: Hsla,
    /// Background of a waiting row in the session list; also the halo of a
    /// waiting node on the journal rail.
    pub row: Hsla,
    /// Background of a question card in the feed.
    pub card: Hsla,
    /// Outline of a question card (3:1 against the canvas and the card).
    pub border: Hsla,
    /// The quieter translucent outline of the permission card, whose fill
    /// and title already mark it.
    pub outline: Hsla,
}

/// Cards in the feed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CardColors {
    /// Card background.
    pub background: Hsla,
    /// Card outline and the line between its header and body; decorative.
    pub border: Hsla,
    /// Inset body of a card: command output, a diff, code.
    pub inset: Hsla,
}

/// The rail of a turn in the feed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JournalColors {
    /// The vertical line; decorative, the nodes carry the meaning.
    pub line: Hsla,
    /// Ring of a plain step node and the fill of a text node (3:1). Done
    /// steps take `signal.success`, waiting ones `session.waiting.icon`.
    pub node: Hsla,
}

/// Lines of a diff.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiffColors {
    /// Background of an added line; code text keeps `text.primary`.
    pub added: Hsla,
    /// Background of a removed line.
    pub removed: Hsla,
    /// The `+N` count.
    pub added_text: Hsla,
    /// The `−N` count.
    pub removed_text: Hsla,
}

/// Code by role, on `card.inset`; plain code is `text.primary`. Every role
/// is text (4.5:1) and none is amber, which means "waits for you".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SyntaxColors {
    /// Keywords: `fn`, `if`, `let`.
    pub keyword: Hsla,
    /// Type and class names.
    pub type_name: Hsla,
    /// Function names.
    pub function: Hsla,
    /// String literals.
    pub string: Hsla,
    /// Numbers and constants.
    pub number: Hsla,
    /// Comments.
    pub comment: Hsla,
}

/// A shortcut cap next to an action.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KbdColors {
    /// Cap background; its text is `text.tertiary`.
    pub background: Hsla,
    /// Cap outline; decorative.
    pub border: Hsla,
}

/// Marks of the agents. Codex takes `text.primary`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgentColors {
    /// The warm mark of Claude Code.
    pub claude: Hsla,
}

/// The session states of `docs/DESIGN.md`. Colour only repeats what the
/// shape and the label already say.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SessionColors {
    /// A turn is running: the cool accent hue.
    pub working: StateColors,
    /// The session waits for the user: amber, as `attention`.
    pub waiting: StateColors,
    /// No process; memory is free.
    pub sleeping: StateColors,
    /// The session failed and needs a look.
    pub error: StateColors,
}

/// How one session state is painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StateColors {
    /// The state glyph on any surface (3:1).
    pub icon: Hsla,
    /// Background of the state label.
    pub label: Hsla,
    /// Text of the state label, on `label` (4.5:1).
    pub label_text: Hsla,
}

/// Corner radii (`docs/design/tokens-0.3.md`). `md` and `lg` match the
/// library theme's `radius` and `radius.lg`, so our shapes and library
/// components round alike.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Radii {
    /// Project marks, shortcut caps, legend squares.
    pub sm: Pixels,
    /// Square icon buttons and the toggles of the title bar.
    pub icon: Pixels,
    /// Buttons, inputs, chips, one-line rows.
    pub md: Pixels,
    /// Three-line session rows, command output, rail cells.
    pub row: Pixels,
    /// Code blocks and dialogs.
    pub lg: Pixels,
    /// Floating cards and the rail.
    pub card: Pixels,
    /// The message field and the user's bubble.
    pub xl: Pixels,
    /// As round as the shape allows: dots and counters.
    pub full: Pixels,
}

const RADII: Radii = Radii {
    sm: px(4.),
    icon: px(7.),
    md: px(8.),
    row: px(10.),
    lg: px(12.),
    card: px(16.),
    xl: px(18.),
    full: px(9999.),
};

/// Line widths. Pixels, not rems: a hairline stays one device pixel thick
/// at any zoom instead of blurring across two.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strokes {
    /// Region separators, card and control outlines.
    pub hairline: Pixels,
    /// The journal rail and the ring of its nodes.
    pub rail: Pixels,
}

const STROKES: Strokes = Strokes {
    hairline: px(1.),
    rail: px(1.5),
};

/// One drop shadow, as data so the tokens stay `Copy`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    /// Vertical offset.
    pub y: Pixels,
    /// Blur radius.
    pub blur: Pixels,
    /// Spread; negative pulls the shadow in under the shape.
    pub spread: Pixels,
    /// Colour, a translucent black.
    pub color: Hsla,
}

impl Shadow {
    /// The GPUI shadow.
    pub fn to_box_shadow(self) -> BoxShadow {
        BoxShadow::new(px(0.), self.y, self.color)
            .blur_radius(self.blur)
            .spread_radius(self.spread)
    }
}

/// Shadows. Surfaces are flat and the dark theme draws none: a shadow does
/// not show on black, levels are told by tone and line. The light theme
/// lifts the floating cards off the white canvas a little.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadows {
    /// Under the message field; none in either theme, kept for callers.
    pub composer: Option<Shadow>,
    /// Under floating cards, the rail and popovers: two layers.
    pub card: [Option<Shadow>; 2],
}

impl Shadows {
    /// No shadow anywhere: the dark and the contrast theme.
    pub const NONE: Self = Self {
        composer: None,
        card: [None, None],
    };

    /// The shadows of the message field, for `Styled::shadow`.
    pub fn composer(&self) -> Vec<BoxShadow> {
        self.composer
            .map(Shadow::to_box_shadow)
            .into_iter()
            .collect()
    }

    /// The shadows of a floating card, for `Styled::shadow`.
    pub fn card(&self) -> Vec<BoxShadow> {
        self.card
            .iter()
            .flatten()
            .map(|shadow| shadow.to_box_shadow())
            .collect()
    }
}

/// Black at `alpha`; black stays black in grey.
const fn black(alpha: f32) -> Hsla {
    Hsla {
        h: 0.,
        s: 0.,
        l: 0.,
        a: alpha,
    }
}

/// The light theme's shadows.
const LIGHT_SHADOWS: Shadows = Shadows {
    composer: None,
    card: [
        Some(Shadow {
            y: px(1.),
            blur: px(2.),
            spread: px(0.),
            color: black(0.04),
        }),
        Some(Shadow {
            y: px(6.),
            blur: px(16.),
            spread: px(-4.),
            color: black(0.05),
        }),
    ],
};

impl NavakTokens {
    /// Builds the tokens from one theme's resolved `navak` section, taking
    /// every role out of `roles`; a missing role is an error.
    pub(super) fn from_roles(roles: &mut RoleMap) -> Result<Self, ThemeDataError> {
        let state = |roles: &mut RoleMap, name: &str| -> Result<StateColors, ThemeDataError> {
            Ok(StateColors {
                icon: roles.take(&format!("session.{name}.icon"))?,
                label: roles.take(&format!("session.{name}.label"))?,
                label_text: roles.take(&format!("session.{name}.label_text"))?,
            })
        };
        let metrics = Metrics::for_density(Density::default());
        let canvas = roles.take("surface.canvas")?;
        // Only the light theme lifts its floating cards.
        let shadow = if color::luminance(canvas) < 0.18 {
            Shadows::NONE
        } else {
            LIGHT_SHADOWS
        };
        Ok(Self {
            surface: Surfaces {
                app: roles.take("surface.app")?,
                panel: roles.take("surface.panel")?,
                canvas,
                raised: roles.take("surface.raised")?,
                hover: roles.take("surface.hover")?,
                selected: roles.take("surface.selected")?,
                well: roles.take("surface.well")?,
                fill: roles.take("surface.fill")?,
            },
            text: TextColors {
                primary: roles.take("text.primary")?,
                secondary: roles.take("text.secondary")?,
                tertiary: roles.take("text.tertiary")?,
                disabled: roles.take("text.disabled")?,
                faint: roles.take("text.faint")?,
                accent: roles.take("text.accent")?,
            },
            border: Borders {
                hairline: roles.take("border.hairline")?,
                control: roles.take("border.control")?,
                focus: roles.take("border.focus")?,
                strong: roles.take("border.strong")?,
            },
            accent: AccentColors {
                solid: roles.take("accent.solid")?,
                solid_hover: roles.take("accent.solid_hover")?,
                on_solid: roles.take("accent.on_solid")?,
                ring: roles.take("accent.ring")?,
            },
            signal: Signals {
                success: roles.take("signal.success")?,
                danger: roles.take("signal.danger")?,
            },
            attention: AttentionColors {
                text: roles.take("attention.text")?,
                solid: roles.take("attention.solid")?,
                solid_hover: roles.take("attention.solid_hover")?,
                on_solid: roles.take("attention.on_solid")?,
                row: roles.take("attention.row")?,
                card: roles.take("attention.card")?,
                border: roles.take("attention.border")?,
                outline: roles.take("attention.outline")?,
            },
            session: SessionColors {
                working: state(roles, "working")?,
                waiting: state(roles, "waiting")?,
                sleeping: state(roles, "sleeping")?,
                error: state(roles, "error")?,
            },
            card: CardColors {
                background: roles.take("card.background")?,
                border: roles.take("card.border")?,
                inset: roles.take("card.inset")?,
            },
            journal: JournalColors {
                line: roles.take("journal.line")?,
                node: roles.take("journal.node")?,
            },
            diff: DiffColors {
                added: roles.take("diff.added")?,
                removed: roles.take("diff.removed")?,
                added_text: roles.take("diff.added_text")?,
                removed_text: roles.take("diff.removed_text")?,
            },
            syntax: SyntaxColors {
                keyword: roles.take("syntax.keyword")?,
                type_name: roles.take("syntax.type")?,
                function: roles.take("syntax.function")?,
                string: roles.take("syntax.string")?,
                number: roles.take("syntax.number")?,
                comment: roles.take("syntax.comment")?,
            },
            kbd: KbdColors {
                background: roles.take("kbd.background")?,
                border: roles.take("kbd.border")?,
            },
            agent: AgentColors {
                claude: roles.take("agent.claude")?,
            },
            radius: RADII,
            stroke: STROKES,
            shadow,
            space: metrics.space,
            size: metrics.size,
            font: metrics.font,
            control: metrics.control,
        })
    }

    /// Whether these are the colours of a dark theme: tints and plates take
    /// a little more opacity on black than on white.
    pub fn is_dark(&self) -> bool {
        color::luminance(self.surface.canvas) < 0.18
    }

    /// The same colours with the metrics of `density`.
    pub fn with_density(self, density: Density) -> Self {
        let metrics = Metrics::for_density(density);
        Self {
            space: metrics.space,
            size: metrics.size,
            font: metrics.font,
            control: metrics.control,
            ..self
        }
    }

    /// Every colour replaced by the grey of the same luminance; metrics stay.
    pub fn grayscale(self) -> Self {
        let g = color::grayscale;
        let state = |s: StateColors| StateColors {
            icon: g(s.icon),
            label: g(s.label),
            label_text: g(s.label_text),
        };
        Self {
            surface: Surfaces {
                app: g(self.surface.app),
                panel: g(self.surface.panel),
                canvas: g(self.surface.canvas),
                raised: g(self.surface.raised),
                hover: g(self.surface.hover),
                selected: g(self.surface.selected),
                well: g(self.surface.well),
                fill: g(self.surface.fill),
            },
            text: TextColors {
                primary: g(self.text.primary),
                secondary: g(self.text.secondary),
                tertiary: g(self.text.tertiary),
                disabled: g(self.text.disabled),
                faint: g(self.text.faint),
                accent: g(self.text.accent),
            },
            border: Borders {
                hairline: g(self.border.hairline),
                control: g(self.border.control),
                focus: g(self.border.focus),
                strong: g(self.border.strong),
            },
            accent: AccentColors {
                solid: g(self.accent.solid),
                solid_hover: g(self.accent.solid_hover),
                on_solid: g(self.accent.on_solid),
                ring: g(self.accent.ring),
            },
            signal: Signals {
                success: g(self.signal.success),
                danger: g(self.signal.danger),
            },
            attention: AttentionColors {
                text: g(self.attention.text),
                solid: g(self.attention.solid),
                solid_hover: g(self.attention.solid_hover),
                on_solid: g(self.attention.on_solid),
                row: g(self.attention.row),
                card: g(self.attention.card),
                border: g(self.attention.border),
                outline: g(self.attention.outline),
            },
            session: SessionColors {
                working: state(self.session.working),
                waiting: state(self.session.waiting),
                sleeping: state(self.session.sleeping),
                error: state(self.session.error),
            },
            card: CardColors {
                background: g(self.card.background),
                border: g(self.card.border),
                inset: g(self.card.inset),
            },
            journal: JournalColors {
                line: g(self.journal.line),
                node: g(self.journal.node),
            },
            diff: DiffColors {
                added: g(self.diff.added),
                removed: g(self.diff.removed),
                added_text: g(self.diff.added_text),
                removed_text: g(self.diff.removed_text),
            },
            syntax: SyntaxColors {
                keyword: g(self.syntax.keyword),
                type_name: g(self.syntax.type_name),
                function: g(self.syntax.function),
                string: g(self.syntax.string),
                number: g(self.syntax.number),
                comment: g(self.syntax.comment),
            },
            kbd: KbdColors {
                background: g(self.kbd.background),
                border: g(self.kbd.border),
            },
            agent: AgentColors {
                claude: g(self.agent.claude),
            },
            ..self
        }
    }
}

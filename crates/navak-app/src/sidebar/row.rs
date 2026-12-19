//! What one row of the session list looks like: a section heading, a
//! session in three lines, a project's heading, a session inside a project
//! on one line, a project's "N more" row and a placeholder while the list
//! loads.
//!
//! Presentation only; the window's panel and the gallery's sample page draw
//! the same rows from here. Each piece is a [`RenderOnce`] element with
//! builder methods, so a caller says what the row shows and the look stays
//! in one place. Colours the theme's roles do not carry yet come from
//! [`Tone`].

use gpui_kit::assets::IconName as I;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use std::ops::Range;

use gpui_kit::{
    AnyElement, App, ElementId, FontWeight, HighlightStyle, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Pixels, Point, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, Transformation, UnderlineStyle,
    Window, div, percentage, relative,
};

use navak_core::model::{AgentKind, AttentionReason, SessionState, SessionSummary};

use crate::session_status::{SPIN_STEPS, SessionStatus};
use crate::theme::fonts::EMPHASIS;
use crate::theme::{ActiveTokens as _, TextRoleStyle as _, mono_font};

use super::tone::{Tone, lp, project_letters};

/// Width of the session panel in a window from [`WIDE_WINDOW_PX`] wide.
pub const PANEL_PX: u16 = 272;
/// Width of the session panel in a narrower window.
pub const NARROW_PANEL_PX: u16 = 256;
/// Window width from which the panel takes [`PANEL_PX`].
pub const WIDE_WINDOW_PX: f32 = 1280.;
/// Height of a section heading ("Needs attention"), its gaps included:
/// 10 above, 24 itself, 2 below.
pub const GROUP_HEADING_PX: u16 = 36;
/// Height of a session in three lines: 6 + 18 + 1 + 19 + 1 + 18 + 6.
pub const SESSION_ROW_PX: u16 = 69;
/// Height of a project's heading: a comfortable target with air around
/// the name, like the rows of the owner's reference app.
pub const PROJECT_ROW_PX: u16 = 36;
/// Height of a session inside a project and of the "N more" row.
pub const MEMBER_ROW_PX: u16 = 34;
/// Leading edge of a project's name, from the row's edge: inset, then the
/// mark and its gap. Sessions inside the project start on the same line, so
/// the name heads them.
const NAME_INSET_PX: f32 = ROW_INSET_PX + 19. + ROW_GAP_PX;
/// Inset of a row's content from its plate.
const ROW_INSET_PX: f32 = 10.;
/// Space between the parts of a row.
const ROW_GAP_PX: f32 = 8.;
/// Text of a project or a session inside it.
const ROW_TEXT_PX: f32 = 14.;
/// Line of [`ROW_TEXT_PX`].
const ROW_LINE_PX: f32 = 20.;
/// Counts, times and other quiet figures beside a row's title.
const ROW_FIGURE_PX: f32 = 12.;

/// The panel's width for a window `window_width` logical pixels wide.
pub fn panel_px(window_width: f32) -> u16 {
    if window_width >= WIDE_WINDOW_PX {
        PANEL_PX
    } else {
        NARROW_PANEL_PX
    }
}

/// What one click does.
type ClickHandler = Box<dyn Fn(&mut Window, &mut App) + 'static>;
/// What a right click does, given the pointer's window position.
type MenuHandler = Box<dyn Fn(Point<Pixels>, &mut Window, &mut App) + 'static>;

/// How the working icon of a row turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spin {
    /// It stands still.
    Own,
    /// The caller drives every icon from one clock; this is the position.
    Step(u8),
}

/// What a row says about its session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    /// The session waits for the user.
    Waiting,
    /// The last start or turn failed.
    Failed,
    /// A turn runs.
    Working,
    /// The process is starting.
    Starting,
    /// Nothing to do: the row shows when it was last active.
    Quiet,
}

impl From<SessionStatus> for RowState {
    fn from(status: SessionStatus) -> Self {
        match status {
            SessionStatus::Waiting => Self::Waiting,
            SessionStatus::Working => Self::Working,
            SessionStatus::Error => Self::Failed,
            SessionStatus::Sleeping => Self::Quiet,
        }
    }
}

/// The state a row shows for `summary`: a failed turn the user has not
/// seen reads as an error, anything else waiting as "waiting".
pub fn row_state(summary: &SessionSummary) -> RowState {
    if let Some(attention) = &summary.attention {
        return if matches!(attention.reason, AttentionReason::Failed) {
            RowState::Failed
        } else {
            RowState::Waiting
        };
    }
    match summary.state {
        SessionState::Waking => RowState::Starting,
        SessionState::Active => RowState::Working,
        SessionState::Failed => RowState::Failed,
        SessionState::Asleep | SessionState::Idle => RowState::Quiet,
    }
}

impl RowState {
    /// The state's icon and colour; `None` for a quiet row.
    fn icon(self, tone: &Tone) -> Option<(I, Hsla)> {
        match self {
            Self::Waiting => Some((I::CircleAlert, tone.amber)),
            Self::Failed => Some((I::CircleX, tone.red)),
            Self::Working => Some((I::LoaderCircle, tone.blue_text)),
            Self::Starting => Some((I::CircleDashed, tone.muted)),
            Self::Quiet => None,
        }
    }

    /// The state's word.
    pub fn label(self, strings: &crate::i18n::Strings) -> &'static str {
        let s = &strings.sidebar;
        match self {
            Self::Waiting => s.state_waiting,
            Self::Failed => s.state_failed,
            Self::Working => s.state_working,
            Self::Starting => s.state_starting,
            Self::Quiet => "",
        }
    }
}

/// The state icon in its colour, turned to `spin`'s position when working.
fn state_icon(state: RowState, tone: &Tone, size: f32, spin: Spin) -> Option<AnyElement> {
    let (name, color) = state.icon(tone)?;
    let icon = Icon::new(name).size(lp(size)).text_color(color);
    Some(match (state, spin) {
        (RowState::Working, Spin::Step(step)) if step > 0 => {
            let turn = f32::from(step % SPIN_STEPS) / f32::from(SPIN_STEPS);
            icon.transform(Transformation::rotate(percentage(turn)))
                .into_any_element()
        }
        _ => icon.into_any_element(),
    })
}

/// A project's two letters on a plate of its colour.
pub fn project_badge(tone: &Tone, index: i64, name: &str) -> impl IntoElement {
    div()
        .flex_none()
        .w(lp(19.))
        .h(lp(15.))
        .rounded(lp(4.))
        .bg(tone.project_plate(index))
        .flex()
        .items_center()
        .justify_center()
        .text_size(lp(8.5))
        .line_height(lp(15.))
        .font_weight(FontWeight::BOLD)
        .text_color(tone.project_letters(index))
        .child(project_letters(name))
}

/// The agent's mark: a round plate with "C" for Claude Code, ">_" for
/// Codex. Round, so it never reads as a project's square mark.
pub fn agent_mark(tone: &Tone, agent: AgentKind, size: f32) -> impl IntoElement {
    let (fg, bg, glyph, mono) = match agent {
        AgentKind::Claude => (
            tone.claude,
            tone.claude.alpha(if tone.dark { 0.22 } else { 0.2 }),
            "C",
            false,
        ),
        AgentKind::Codex => (
            tone.text,
            tone.text.alpha(if tone.dark { 0.16 } else { 0.12 }),
            ">_",
            true,
        ),
        AgentKind::Other(_) => (
            tone.text,
            tone.text.alpha(if tone.dark { 0.16 } else { 0.12 }),
            crate::agent_mark::glyph(agent).0,
            true,
        ),
    };
    div()
        .flex_none()
        .size(lp(size))
        .rounded_full()
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .text_color(fg)
        .font_weight(FontWeight::BOLD)
        .line_height(lp(size))
        .when(mono, |d| {
            d.font_family(mono_font()).text_size(lp(size * 0.56))
        })
        .when(!mono, |d| d.text_size(lp(size * 0.62)))
        .child(glyph)
}

/// A key cap: the key that does what stands next to it.
pub fn key_cap(tone: &Tone, label: &'static str) -> impl IntoElement {
    div()
        .flex_none()
        .px(lp(5.))
        .h(lp(17.))
        .rounded(lp(4.))
        .border_1()
        .border_color(tone.line_strong)
        .text_size(lp(10.5))
        .line_height(lp(15.))
        .text_color(tone.faint)
        .child(label)
}

/// The keyboard focus ring of a row, or a clear edge of the same width.
fn ring(focused: bool, cx: &App) -> Hsla {
    if focused {
        cx.tokens().border.focus
    } else {
        gpui_kit::transparent_black()
    }
}

/// What a heading heads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadingKind {
    /// A state group: its glyph and colour.
    State(SessionStatus),
    /// A project, in the project grouping.
    Project,
    /// A section of the overview; `urgent` puts its count in amber.
    Section {
        /// Whether the count is something waiting for the user.
        urgent: bool,
    },
}

/// A section's heading: name, count and a chevron, in small grey type.
#[derive(IntoElement)]
pub struct GroupHeading {
    id: ElementId,
    kind: HeadingKind,
    label: SharedString,
    count: usize,
    collapsed: bool,
    focused: bool,
    on_click: Option<ClickHandler>,
}

impl GroupHeading {
    /// A heading with its element id, kind, name and number of entries.
    pub fn new(
        id: impl Into<ElementId>,
        kind: HeadingKind,
        label: impl Into<SharedString>,
        count: usize,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            label: label.into(),
            count,
            collapsed: false,
            focused: false,
            on_click: None,
        }
    }

    /// Shows the group folded.
    pub fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    /// Draws the keyboard focus ring.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Kept for callers that drive arcs; a heading has none now.
    pub fn spin(self, _spin: Spin) -> Self {
        self
    }

    /// Runs `handler` on a click (folding the group, in the window).
    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for GroupHeading {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tone = Tone::of(cx);
        let urgent = match self.kind {
            HeadingKind::Section { urgent } => urgent && self.count > 0,
            HeadingKind::State(SessionStatus::Waiting) => self.count > 0,
            _ => false,
        };
        let clickable = self.on_click.is_some();
        // As in the reference: the name, its chevron right after it, the
        // count at the far edge.
        div().pt(lp(10.)).pb(lp(2.)).child(
            h_flex()
                .id(self.id)
                .h(lp(24.))
                .px(lp(ROW_INSET_PX))
                .gap(lp(4.))
                .items_center()
                .rounded(lp(8.))
                .border_1()
                .border_color(ring(self.focused, cx))
                .text_size(lp(13.))
                .line_height(lp(19.))
                .child(
                    div()
                        .flex_initial()
                        .min_w_0()
                        .truncate()
                        .font_weight(EMPHASIS)
                        .text_color(tone.muted)
                        .child(self.label),
                )
                .child(
                    Icon::new(if self.collapsed {
                        I::ChevronRight
                    } else {
                        I::ChevronDown
                    })
                    .size(lp(13.))
                    .text_color(tone.faint),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .flex_none()
                        .text_size(lp(ROW_FIGURE_PX))
                        .tabular_figures()
                        .text_color(if urgent { tone.amber } else { tone.faint })
                        .when(urgent, |count| count.font_weight(EMPHASIS))
                        .child(self.count.to_string()),
                )
                .when(clickable, |row| row.hover(|row| row.bg(tone.hover())))
                .when_some(self.on_click, |row, handler| {
                    row.on_click(move |_, window, cx| handler(window, cx))
                }),
        )
    }
}

/// A project's heading in the overview: chevron, mark, name, a sign of who
/// waits, failed or works inside while folded, and its number of sessions.
#[derive(IntoElement)]
pub struct ProjectHeading {
    id: ElementId,
    index: i64,
    name: SharedString,
    count: usize,
    collapsed: bool,
    focused: bool,
    marks: crate::sessions::Marks,
    tips: [SharedString; 3],
    spin: Spin,
    on_click: Option<ClickHandler>,
}

impl ProjectHeading {
    /// The heading of project `index` (its id, for the colour), its name and
    /// number of sessions.
    pub fn new(
        id: impl Into<ElementId>,
        index: i64,
        name: impl Into<SharedString>,
        count: usize,
    ) -> Self {
        Self {
            id: id.into(),
            index,
            name: name.into(),
            count,
            collapsed: true,
            focused: false,
            marks: crate::sessions::Marks::default(),
            tips: Default::default(),
            spin: Spin::Own,
            on_click: None,
        }
    }

    /// Shows the project folded, with its sign.
    pub fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }

    /// Draws the keyboard focus ring.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Who waits, failed or works inside, with the tooltips of the three
    /// signs (waiting, failed, working).
    pub fn marks(mut self, marks: crate::sessions::Marks, tips: [SharedString; 3]) -> Self {
        self.marks = marks;
        self.tips = tips;
        self
    }

    /// How the working sign turns.
    pub fn spin(mut self, spin: Spin) -> Self {
        self.spin = spin;
        self
    }

    /// Runs `handler` on a click (folding or opening the project).
    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

/// A small sign with a tooltip.
fn sign(id: &'static str, tip: SharedString, body: impl IntoElement) -> impl IntoElement {
    div()
        .id(id)
        .flex_none()
        .role(gpui_kit::Role::Label)
        .aria_value(tip.clone())
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
        })
        .child(body)
}

impl RenderOnce for ProjectHeading {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tone = Tone::of(cx);
        let open = !self.collapsed;
        let marks = self.marks;
        let [tip_waiting, tip_failed, tip_working] = self.tips;
        let show = !open;
        // The mark, the name with its chevron right after it (as group
        // headings in the reference), then the signs and the count at the
        // far edge. An open project's name is heavier: it heads the
        // sessions below.
        h_flex()
            .id(self.id)
            .flex_none()
            .h(lp(f32::from(PROJECT_ROW_PX)))
            .px(lp(ROW_INSET_PX))
            .gap(lp(ROW_GAP_PX))
            .items_center()
            .rounded(lp(8.))
            .border_1()
            .border_color(ring(self.focused, cx))
            .text_size(lp(ROW_TEXT_PX))
            .line_height(lp(ROW_LINE_PX))
            .child(project_badge(&tone, self.index, &self.name))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(lp(4.))
                    .items_center()
                    .child(
                        div()
                            .flex_initial()
                            .min_w_0()
                            .truncate()
                            .text_color(if open { tone.text } else { tone.text2 })
                            .when(open, |name| name.font_weight(EMPHASIS))
                            .child(self.name),
                    )
                    .child(
                        Icon::new(if open {
                            I::ChevronDown
                        } else {
                            I::ChevronRight
                        })
                        .flex_none()
                        .size(lp(13.))
                        .text_color(tone.faint),
                    ),
            )
            .when(show && marks.waiting > 0, |row| {
                row.child(sign(
                    "sign-waiting",
                    tip_waiting,
                    h_flex()
                        .gap(lp(3.))
                        .items_center()
                        .child(
                            Icon::new(I::CircleAlert)
                                .size(lp(12.))
                                .text_color(tone.amber),
                        )
                        .child(
                            div()
                                .text_size(lp(11.5))
                                .text_color(tone.amber)
                                .child(marks.waiting.to_string()),
                        ),
                ))
            })
            .when(show && marks.failed > 0, |row| {
                row.child(sign(
                    "sign-failed",
                    tip_failed,
                    Icon::new(I::CircleX).size(lp(12.)).text_color(tone.red),
                ))
            })
            .when(show && marks.working > 0, |row| {
                let spin = self.spin;
                row.child(sign(
                    "sign-working",
                    tip_working,
                    div().children(state_icon(RowState::Working, &tone, 12., spin)),
                ))
            })
            .child(
                div()
                    .flex_none()
                    .min_w(lp(16.))
                    .text_size(lp(ROW_FIGURE_PX))
                    .tabular_figures()
                    .text_right()
                    .text_color(tone.faint)
                    .child(self.count.to_string()),
            )
            .when(self.on_click.is_some(), |row| {
                row.hover(|row| row.bg(tone.hover()))
            })
            .when_some(self.on_click, |row, handler| {
                row.on_click(move |_, window, cx| handler(window, cx))
            })
    }
}

/// `text` with the byte ranges `marks` drawn as matched characters.
fn marked(text: SharedString, marks: Vec<Range<usize>>, style: HighlightStyle) -> AnyElement {
    if marks.is_empty() {
        return text.into_any_element();
    }
    StyledText::new(text)
        .with_highlights(marks.into_iter().map(move |range| (range, style)))
        .into_any_element()
}

/// The highlight of matched characters: the accent colour, heavier and
/// underlined, so the mark does not rest on colour alone.
fn match_style(cx: &App) -> HighlightStyle {
    let t = cx.tokens();
    HighlightStyle {
        color: Some(t.text.accent),
        font_weight: Some(FontWeight::SEMIBOLD),
        underline: Some(UnderlineStyle {
            thickness: t.stroke.hairline,
            color: Some(t.text.accent),
            wavy: false,
        }),
        ..HighlightStyle::default()
    }
}

/// One session in three lines: project with the state on the right, the
/// title, then the last line with the agent's mark.
#[derive(IntoElement)]
pub struct SessionRow {
    id: ElementId,
    state: RowState,
    title: SharedString,
    project: SharedString,
    project_index: i64,
    agent: Option<AgentKind>,
    preview: Option<SharedString>,
    time: SharedString,
    state_label: SharedString,
    pinned: bool,
    /// Works in a worktree of its own: the mark's tooltip.
    worktree: Option<&'static str>,
    selected: bool,
    focused: bool,
    badge: Option<u32>,
    spin: Spin,
    title_marks: Vec<Range<usize>>,
    project_marks: Vec<Range<usize>>,
    editor: Option<AnyElement>,
    note: Option<SharedString>,
    on_click: Option<ClickHandler>,
    on_menu: Option<MenuHandler>,
}

impl SessionRow {
    /// A row with its element id, state and title.
    pub fn new(
        id: impl Into<ElementId>,
        status: SessionStatus,
        title: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            state: status.into(),
            title: title.into(),
            project: SharedString::default(),
            project_index: 0,
            agent: None,
            preview: None,
            time: SharedString::default(),
            state_label: SharedString::default(),
            pinned: false,
            worktree: None,
            selected: false,
            focused: false,
            badge: None,
            spin: Spin::Own,
            title_marks: Vec::new(),
            project_marks: Vec::new(),
            editor: None,
            note: None,
            on_click: None,
            on_menu: None,
        }
    }

    /// What the row says about the session, with its word.
    pub fn state(mut self, state: RowState, label: impl Into<SharedString>) -> Self {
        self.state = state;
        self.state_label = label.into();
        self
    }

    /// Puts `editor` (the title field while renaming) where the title is.
    pub fn editor(mut self, editor: AnyElement) -> Self {
        self.editor = Some(editor);
        self
    }

    /// A problem to show instead of the last line, in the error colour (a
    /// title that is too long, while renaming).
    pub fn note(mut self, note: Option<SharedString>) -> Self {
        self.note = note;
        self
    }

    /// Runs `handler` on a right click (the row's action menu, in the window).
    pub fn on_menu(
        mut self,
        handler: impl Fn(Point<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_menu = Some(Box::new(handler));
        self
    }

    /// The session's agent, marked at the end of the last line.
    pub fn agent(mut self, agent: AgentKind) -> Self {
        self.agent = Some(agent);
        self
    }

    /// The project's name on the first line.
    pub fn project(mut self, project: impl Into<SharedString>) -> Self {
        self.project = project.into();
        self
    }

    /// The project's id, for the colour of its mark.
    pub fn project_index(mut self, index: i64) -> Self {
        self.project_index = index;
        self
    }

    /// The session's last line: an answer's start or an error.
    pub fn preview(mut self, preview: Option<SharedString>) -> Self {
        self.preview = preview;
        self
    }

    /// When the session was last active: shown on a quiet row.
    pub fn time(mut self, time: impl Into<SharedString>) -> Self {
        self.time = time.into();
        self
    }

    /// Marks a session that works in a worktree of its own.
    pub fn worktree(mut self, worktree: bool, label: &'static str) -> Self {
        self.worktree = worktree.then_some(label);
        self
    }

    /// Marks a pinned session.
    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    /// The open session: a plate under the row and a heavier title.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Draws the keyboard focus ring.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// A count on the last line: how many things wait in the session.
    pub fn badge(mut self, badge: Option<u32>) -> Self {
        self.badge = badge;
        self
    }

    /// How the working icon turns.
    pub fn spin(mut self, spin: Spin) -> Self {
        self.spin = spin;
        self
    }

    /// Characters a search matched, as byte ranges of the title and of the
    /// project name.
    pub fn matches(mut self, title: Vec<Range<usize>>, project: Vec<Range<usize>>) -> Self {
        self.title_marks = title;
        self.project_marks = project;
        self
    }

    /// Runs `handler` on a click (selecting the session, in the window).
    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for SessionRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tone = Tone::of(cx);
        let style = match_style(cx);
        let error_text = cx.tokens().session.error.label_text;
        let state_tag: AnyElement = match state_icon(self.state, &tone, 13., self.spin) {
            Some(icon)
                if matches!(self.state, RowState::Working | RowState::Starting)
                    && !self.state_label.is_empty()
                    && !self.focused
                    && !self.selected =>
            {
                sign("session-state", self.state_label, icon).into_any_element()
            }
            Some(icon) => {
                let color = self.state.icon(&tone).map_or(tone.muted, |(_, c)| c);
                h_flex()
                    .flex_none()
                    .gap(lp(5.))
                    .items_center()
                    .child(icon)
                    .when(!self.state_label.is_empty(), |tag| {
                        tag.child(
                            div()
                                .text_color(color)
                                .when(self.state != RowState::Starting, |t| {
                                    t.font_weight(EMPHASIS)
                                })
                                .child(self.state_label),
                        )
                    })
                    .into_any_element()
            }
            None => div()
                .flex_none()
                .tabular_figures()
                .text_color(tone.muted)
                .child(self.time)
                .into_any_element(),
        };
        let title: AnyElement = match self.editor {
            Some(editor) => editor,
            None => marked(self.title, self.title_marks, style),
        };
        let last_line: AnyElement = match self.note {
            Some(note) => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(error_text)
                .child(note)
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(tone.muted)
                .children(self.preview)
                .into_any_element(),
        };
        v_flex()
            .id(self.id)
            .flex_none()
            .h(lp(f32::from(SESSION_ROW_PX)))
            .px(lp(ROW_INSET_PX))
            .py(lp(5.))
            .gap(lp(1.))
            .rounded(lp(10.))
            .border_1()
            .border_color(if self.focused {
                cx.tokens().border.focus
            } else if self.selected && !tone.dark {
                tone.line_strong
            } else {
                gpui_kit::transparent_black()
            })
            .when(self.selected, |row| row.bg(tone.selected()))
            .when(!self.selected, |row| row.hover(|row| row.bg(tone.hover())))
            .child(
                h_flex()
                    .h(lp(18.))
                    .gap(lp(7.))
                    .items_center()
                    .text_size(lp(12.))
                    .line_height(lp(19.))
                    .child(project_badge(&tone, self.project_index, &self.project))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(tone.muted)
                            .child(marked(self.project, self.project_marks, style)),
                    )
                    .when_some(self.worktree, |line, label| {
                        line.child(sign(
                            "worktree-mark",
                            label.into(),
                            Icon::new(I::GitBranch).size(lp(12.)).text_color(tone.faint),
                        ))
                    })
                    .when(self.pinned, |line| {
                        line.child(Icon::new(I::Pin).size(lp(12.)).text_color(tone.faint))
                    })
                    .child(state_tag),
            )
            .child(
                div()
                    .h(lp(ROW_LINE_PX))
                    .text_size(lp(ROW_TEXT_PX))
                    .line_height(lp(ROW_LINE_PX))
                    .text_color(tone.text)
                    .when(self.selected, |t| t.font_weight(EMPHASIS))
                    .truncate()
                    .child(title),
            )
            .child(
                h_flex()
                    .h(lp(18.))
                    .gap(lp(8.))
                    .items_center()
                    .text_size(lp(12.))
                    .line_height(lp(19.))
                    .child(last_line)
                    .children(self.badge.filter(|count| *count > 0).map(|count| {
                        div()
                            .flex_none()
                            .px(lp(5.))
                            .h(lp(15.))
                            .rounded(lp(8.))
                            .bg(tone.line_strong)
                            .text_size(lp(10.))
                            .line_height(lp(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tone.text)
                            .child(count.to_string())
                    }))
                    .children(self.agent.map(|agent| agent_mark(&tone, agent, 15.))),
            )
            .when_some(self.on_click, |row, handler| {
                row.on_click(move |_, window, cx| handler(window, cx))
            })
            .when_some(self.on_menu, |row, handler| {
                row.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                    handler(event.position, window, cx);
                })
            })
    }
}

/// A session inside an opened project, on one line: the title, then the
/// state's icon, or the time of a quiet one.
#[derive(IntoElement)]
pub struct MemberRow {
    id: ElementId,
    state: RowState,
    title: SharedString,
    time: SharedString,
    tip: SharedString,
    pinned: bool,
    selected: bool,
    focused: bool,
    spin: Spin,
    title_marks: Vec<Range<usize>>,
    editor: Option<AnyElement>,
    on_click: Option<ClickHandler>,
    on_menu: Option<MenuHandler>,
}

impl MemberRow {
    /// A row with its element id, state and title.
    pub fn new(id: impl Into<ElementId>, state: RowState, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            state,
            title: title.into(),
            time: SharedString::default(),
            tip: SharedString::default(),
            pinned: false,
            selected: false,
            focused: false,
            spin: Spin::Own,
            title_marks: Vec::new(),
            editor: None,
            on_click: None,
            on_menu: None,
        }
    }

    /// When the session was last active, shown on a quiet row; the state's
    /// word, the icon's tooltip otherwise.
    pub fn time(mut self, time: impl Into<SharedString>, tip: impl Into<SharedString>) -> Self {
        self.time = time.into();
        self.tip = tip.into();
        self
    }

    /// Marks a pinned session.
    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    /// The open session.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Draws the keyboard focus ring.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// How the working icon turns.
    pub fn spin(mut self, spin: Spin) -> Self {
        self.spin = spin;
        self
    }

    /// Characters a search matched in the title.
    pub fn matches(mut self, title: Vec<Range<usize>>) -> Self {
        self.title_marks = title;
        self
    }

    /// Puts `editor` (the title field while renaming) where the title is.
    pub fn editor(mut self, editor: AnyElement) -> Self {
        self.editor = Some(editor);
        self
    }

    /// Runs `handler` on a click.
    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    /// Runs `handler` on a right click.
    pub fn on_menu(
        mut self,
        handler: impl Fn(Point<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_menu = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for MemberRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tone = Tone::of(cx);
        let style = match_style(cx);
        let right: AnyElement = match state_icon(self.state, &tone, 13., self.spin) {
            Some(icon) => sign("member-state", self.tip, icon).into_any_element(),
            None => div()
                .flex_none()
                .text_size(lp(ROW_FIGURE_PX))
                .tabular_figures()
                .text_color(tone.faint)
                .child(self.time)
                .into_any_element(),
        };
        let title: AnyElement = match self.editor {
            Some(editor) => editor,
            None => marked(self.title, self.title_marks, style),
        };
        h_flex()
            .id(self.id)
            .flex_none()
            .h(lp(f32::from(MEMBER_ROW_PX)))
            .pl(lp(NAME_INSET_PX))
            .pr(lp(ROW_INSET_PX))
            .gap(lp(ROW_GAP_PX))
            .items_center()
            .rounded(lp(8.))
            .border_1()
            .border_color(if !self.focused && self.selected && !tone.dark {
                tone.line_strong
            } else {
                ring(self.focused, cx)
            })
            .text_size(lp(ROW_TEXT_PX))
            .line_height(lp(ROW_LINE_PX))
            .when(self.selected, |row| row.bg(tone.selected()))
            .when(!self.selected, |row| row.hover(|row| row.bg(tone.hover())))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if self.selected { tone.text } else { tone.text2 })
                    .when(self.selected, |t| t.font_weight(EMPHASIS))
                    .child(title),
            )
            .when(self.pinned, |row| {
                row.child(Icon::new(I::Pin).size(lp(12.)).text_color(tone.faint))
            })
            .child(right)
            .when_some(self.on_click, |row, handler| {
                row.on_click(move |_, window, cx| handler(window, cx))
            })
            .when_some(self.on_menu, |row, handler| {
                row.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                    handler(event.position, window, cx);
                })
            })
    }
}

/// An opened project's "N more" row: lists the rest of its quiet sessions.
#[derive(IntoElement)]
pub struct MoreRow {
    id: ElementId,
    label: SharedString,
    focused: bool,
    on_click: Option<ClickHandler>,
}

impl MoreRow {
    /// The row with its element id and words.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            focused: false,
            on_click: None,
        }
    }

    /// Draws the keyboard focus ring.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Runs `handler` on a click.
    pub fn on_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for MoreRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tone = Tone::of(cx);
        h_flex()
            .id(self.id)
            .flex_none()
            .h(lp(f32::from(MEMBER_ROW_PX)))
            .pl(lp(NAME_INSET_PX))
            .pr(lp(ROW_INSET_PX))
            .items_center()
            .rounded(lp(8.))
            .border_1()
            .border_color(ring(self.focused, cx))
            .text_size(lp(13.))
            .text_color(tone.muted)
            .hover(|row| row.bg(tone.hover()).text_color(tone.text2))
            .child(self.label)
            .when_some(self.on_click, |row, handler| {
                row.on_click(move |_, window, cx| handler(window, cx))
            })
    }
}

/// A grey stand-in for a session row while the first list is read: the
/// shape of the rows to come, without motion.
#[derive(IntoElement)]
pub struct PlaceholderRow {
    /// Varies the bar lengths, so the column does not look like a pattern.
    seed: usize,
}

impl PlaceholderRow {
    /// The `seed`-th placeholder.
    pub fn new(seed: usize) -> Self {
        Self { seed }
    }
}

impl RenderOnce for PlaceholderRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tone = Tone::of(cx);
        const PROJECT: [f32; 4] = [0.34, 0.42, 0.28, 0.38];
        const TITLE: [f32; 4] = [0.72, 0.55, 0.84, 0.63];
        const LINE: [f32; 4] = [0.48, 0.66, 0.38, 0.57];
        let bar = |width: f32, height: f32| {
            div()
                .w(relative(width))
                .h(lp(height))
                .rounded(lp(3.))
                .bg(tone.hover())
        };
        let n = self.seed % TITLE.len();
        v_flex()
            .h(lp(f32::from(SESSION_ROW_PX)))
            .px(lp(10.))
            .py(lp(10.))
            .gap(lp(8.))
            .child(bar(PROJECT[n], 8.))
            .child(bar(TITLE[n], 10.))
            .child(bar(LINE[n], 8.))
    }
}

#[cfg(test)]
mod tests {
    use navak_core::model::{Attention, ProjectId, SessionId};

    use super::*;

    fn summary(state: SessionState, attention: Option<AttentionReason>) -> SessionSummary {
        SessionSummary {
            id: SessionId("s".to_owned()),
            agent: AgentKind::Claude,
            project_id: ProjectId(1),
            title: "t".to_owned(),
            state,
            attention: attention.map(|reason| Attention { reason, since: 0 }),
            pinned: false,
            archived: false,
            created_at: 0,
            last_activity_at: 0,
            preview: None,
            provider: None,
        }
    }

    #[test]
    fn a_row_should_say_what_the_session_needs() {
        let cases = [
            (summary(SessionState::Idle, None), RowState::Quiet),
            (summary(SessionState::Asleep, None), RowState::Quiet),
            (summary(SessionState::Active, None), RowState::Working),
            (summary(SessionState::Waking, None), RowState::Starting),
            (summary(SessionState::Failed, None), RowState::Failed),
            (
                summary(SessionState::Idle, Some(AttentionReason::Permission)),
                RowState::Waiting,
            ),
            (
                summary(SessionState::Idle, Some(AttentionReason::Failed)),
                RowState::Failed,
            ),
        ];
        for (summary, state) in cases {
            assert_eq!(row_state(&summary), state, "{summary:?}");
        }
    }

    #[test]
    fn the_panel_narrows_below_a_wide_window() {
        assert_eq!(panel_px(1440.), PANEL_PX);
        assert_eq!(panel_px(1280.), PANEL_PX);
        assert_eq!(panel_px(1100.), NARROW_PANEL_PX);
    }
}

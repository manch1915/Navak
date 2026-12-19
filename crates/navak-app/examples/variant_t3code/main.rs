//! Main-screen variant after T3 Code's manner: a true-black canvas with
//! three surface tones, a session list with the sessions that need the user
//! on top and every project below, a narrow feed without cards, floating
//! cards on the right (a rail of icons in a narrow window) and a single blue
//! for every action.
//!
//! ```text
//! cargo build -j 1 -p navak-app --example variant_t3code
//! powershell -File scripts\variant-shot.ps1 -Name t3code -Theme dark -Size 1440x900
//! ```

#[path = "../variant_kit/mod.rs"]
mod kit;

use std::process::ExitCode;

use gpui_kit::assets::IconName as I;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, BoxShadow, Context, Div, Font, FontWeight, Hsla, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, StyledText, TextRun, Window, div, font, linear_color_stop,
    linear_gradient, point, px, relative, rgb,
};
use navak_app::theme::{mono_font, ui_font};

use kit::Theme;
use kit::data::{
    self, Agent, Block, FeedItem, Inline, PermissionRequest, Session, SessionState, ToolCall,
    ToolKind, Workspace,
};

/// Height of the top bar on both sides of the window.
const BAR_H: f32 = 44.;
/// Width of the session list in a window of 1280 px and wider.
const SIDEBAR_W: f32 = 272.;
/// Width of the session list in a narrower window.
const SIDEBAR_NARROW_W: f32 = 256.;
/// Windows at least this tall show the open session's project opened.
const TALL_FROM: f32 = 1000.;
/// Windows narrower than this fold the cards into a rail of icons.
const CARDS_FROM: f32 = 1280.;
/// Width of a floating card.
const CARD_W: f32 = 296.;
/// Width of the rail that stands in for the cards in a narrow window.
const RAIL_W: f32 = 56.;
/// Space between the cards (or the rail) and the window's right edge.
const EDGE: f32 = 16.;
/// The feed and the message field never grow wider than this.
const FEED_MAX: f32 = 760.;
/// The least space on either side of the feed column.
const GUTTER: f32 = 36.;
/// Space between two entries of the feed.
const FEED_GAP: f32 = 14.;
/// Space under the last entry of the feed, above the message field.
const FEED_PB: f32 = 14.;
/// Height of the message field with its queue, toolbar and the line under it.
const COMPOSER_H: f32 = 188.;
/// Height of the fade under the top bar.
const FADE_H: f32 = 64.;
/// Its top part, where the canvas covers the feed fully.
const FADE_SOLID: f32 = 10.;
/// Space left on top below which the next older entry is not shown cut.
const PARTIAL_MIN: f32 = 72.;
/// Code lines shown before the block folds.
const CODE_LINES: usize = 3;
/// Rows of a project's sessions shown before the rest fold into one line.
const PROJECT_ROWS: usize = 6;
/// Projects shown opened in the list; in a window of [`TALL_FROM`] px and
/// taller the open session's project is opened too.
const OPEN_PROJECTS: [usize; 1] = [3];

fn main() -> ExitCode {
    kit::run("Navak — t3code", |theme, _window, _cx| Screen {
        p: Palette::of(theme),
        dark: theme.is_dark(),
        data: data::sample(),
    })
}

/// This variant's colours: three surface tones, four greys of text and four
/// signal colours, each with a meaning.
#[derive(Clone, Copy)]
struct Palette {
    /// The feed's canvas.
    canvas: Hsla,
    /// The session list and the floating cards.
    side: Hsla,
    /// Selected row, user message, quiet buttons.
    raised: Hsla,
    /// Code wells and the message field.
    well: Hsla,
    /// Hairlines between parts.
    line: Hsla,
    /// Borders of cards, buttons and the field.
    line_strong: Hsla,
    text: Hsla,
    text2: Hsla,
    muted: Hsla,
    faint: Hsla,
    /// The one action colour.
    blue: Hsla,
    /// Blue for text and icons ("working").
    blue_text: Hsla,
    on_blue: Hsla,
    /// "Waits for you".
    amber: Hsla,
    /// Added lines.
    green: Hsla,
    /// Errors and removed lines.
    red: Hsla,
    /// Claude Code's mark.
    claude: Hsla,
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

impl Palette {
    fn of(theme: Theme) -> Self {
        if theme.is_dark() {
            Self {
                canvas: c(0x000000),
                side: c(0x0a0a0a),
                raised: c(0x1a1a1a),
                well: c(0x0d0d0d),
                line: c(0x1c1c1c),
                line_strong: c(0x2a2a2a),
                text: c(0xededed),
                text2: c(0xb4b4b4),
                muted: c(0x7c7c7c),
                faint: c(0x555555),
                blue: c(0x2f6fec),
                blue_text: c(0x6aa1ff),
                on_blue: c(0xffffff),
                amber: c(0xf5a524),
                green: c(0x3ccf7a),
                red: c(0xf05a5a),
                claude: c(0xe07a5f),
            }
        } else {
            Self {
                canvas: c(0xffffff),
                side: c(0xf7f7f7),
                raised: c(0xececec),
                well: c(0xfafafa),
                line: c(0xe8e8e8),
                line_strong: c(0xdadada),
                text: c(0x161616),
                text2: c(0x4a4a4a),
                muted: c(0x6b6b6b),
                faint: c(0xa3a3a3),
                blue: c(0x1f55d6),
                blue_text: c(0x1f55d6),
                on_blue: c(0xffffff),
                amber: c(0xa86200),
                green: c(0x16803c),
                red: c(0xc8322f),
                claude: c(0xc9603f),
            }
        }
    }

    fn state(&self, state: SessionState) -> Hsla {
        match state {
            SessionState::Waiting => self.amber,
            SessionState::Working => self.blue_text,
            SessionState::Failed => self.red,
            SessionState::Queued | SessionState::Idle => self.muted,
        }
    }
}

/// Where the main area's parts go for the window's size.
#[derive(Clone, Copy)]
struct Layout {
    sidebar: f32,
    /// Cards on the right; a rail of icons when false.
    cards: bool,
    /// Space between the session list and the feed column.
    feed_left: f32,
    feed_w: f32,
    /// Height the feed's entries may take.
    feed_room: f32,
    /// Room for a second opened project in the list.
    tall: bool,
}

impl Layout {
    fn of(width: f32, height: f32) -> Self {
        let cards = width >= CARDS_FROM;
        let sidebar = if cards { SIDEBAR_W } else { SIDEBAR_NARROW_W };
        let main = width - sidebar;
        let side = if cards { CARD_W + EDGE } else { RAIL_W + EDGE };
        let free = main - side;
        let feed_w = FEED_MAX.min(free - 2. * GUTTER);
        // Centred in the whole main area, as long as that keeps a gutter
        // before the cards; otherwise centred in what the cards leave.
        let centred = (main - feed_w) / 2.;
        let feed_left = if cards {
            centred.min(free - GUTTER - feed_w).max(GUTTER)
        } else {
            (free - feed_w) / 2.
        };
        Self {
            sidebar,
            cards,
            feed_left,
            feed_w,
            feed_room: height - BAR_H - COMPOSER_H - FEED_PB,
            tall: height >= TALL_FROM,
        }
    }
}

struct Screen {
    p: Palette,
    dark: bool,
    data: Workspace,
}

impl Render for Screen {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.p;
        let size = window.viewport_size();
        let l = Layout::of(f32::from(size.width), f32::from(size.height));
        h_flex()
            .size_full()
            .font_family(ui_font())
            .text_size(px(13.))
            .line_height(px(19.))
            .text_color(p.text)
            .bg(p.canvas)
            .child(self.sidebar(l))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.top_bar(l))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .items_start()
                            .child(div().flex_none().w(px(l.feed_left)))
                            .child(
                                v_flex()
                                    .flex_none()
                                    .w(px(l.feed_w))
                                    .h_full()
                                    .child(self.feed(l))
                                    .child(self.composer()),
                            )
                            .child(div().flex_1())
                            .child(if l.cards {
                                self.cards().into_any_element()
                            } else {
                                self.rail().into_any_element()
                            }),
                    ),
            )
    }
}

// ---------------------------------------------------------------- small parts

fn icon(name: impl Into<Icon>, size: f32, color: Hsla) -> Icon {
    Icon::new(name).size(px(size)).text_color(color)
}

fn text(s: impl Into<SharedString>, color: Hsla) -> Div {
    div().text_color(color).child(s.into())
}

fn medium() -> FontWeight {
    FontWeight::MEDIUM
}

/// A square button that holds one icon.
fn icon_button(name: I, size: f32, color: Hsla) -> Div {
    div()
        .flex_none()
        .w(px(28.))
        .h(px(28.))
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(name, size, color))
}

/// Two letters of a project on a tinted plate.
fn badge(project: usize, name: &str, quiet: bool, p: Palette, dark: bool) -> Div {
    let hue = match project % 6 {
        0 => 0xf0609e,
        1 => 0x3fa7f5,
        2 => 0xf28a3c,
        3 => 0x2fbf8f,
        4 => 0xa78bfa,
        _ => 0x9ca3af,
    };
    let mut fg = c(hue);
    if quiet {
        fg = p.muted;
    } else if !dark {
        fg.l *= 0.78;
    }
    let letters: String = name
        .split('-')
        .filter_map(|part| part.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    div()
        .flex_none()
        .w(px(19.))
        .h(px(15.))
        .rounded(px(4.))
        .bg(fg.alpha(if dark { 0.16 } else { 0.13 }))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(8.5))
        .line_height(px(15.))
        .font_weight(FontWeight::BOLD)
        .text_color(fg)
        .child(letters)
}

/// The agent's own neutral mark: a round plate with a glyph, warm for
/// Claude Code ("C"), grey for Codex (a prompt, ">_"). Round, so it never
/// reads as a project's square badge.
fn agent_mark(agent: Agent, size: f32, p: Palette, dark: bool) -> Div {
    let (fg, bg, glyph, mono) = match agent {
        Agent::ClaudeCode => (
            p.claude,
            p.claude.alpha(if dark { 0.22 } else { 0.2 }),
            "C",
            false,
        ),
        Agent::Codex => (
            p.text,
            p.text.alpha(if dark { 0.16 } else { 0.12 }),
            ">_",
            true,
        ),
    };
    div()
        .flex_none()
        .w(px(size))
        .h(px(size))
        .rounded(px(size / 2.))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .text_color(fg)
        .font_weight(FontWeight::BOLD)
        .line_height(px(size))
        .when(mono, |d| {
            d.font_family(mono_font())
                .text_size(px(size * 0.56))
                .font_weight(FontWeight::BOLD)
        })
        .when(!mono, |d| d.text_size(px(size * 0.62)))
        .child(glyph)
}

/// A key cap shown next to an answer the user gives with that key.
fn key(label: &'static str, color: Hsla, border: Hsla) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .h(px(17.))
        .rounded(px(4.))
        .border_1()
        .border_color(border)
        .text_size(px(10.5))
        .line_height(px(15.))
        .text_color(color)
        .child(label)
}

/// One run of text with its own font and colour.
struct Run {
    text: String,
    font: Font,
    color: Hsla,
}

fn styled(runs: Vec<Run>) -> StyledText {
    let mut all = String::new();
    let mut text_runs = Vec::new();
    for run in runs {
        all.push_str(&run.text);
        text_runs.push(TextRun {
            len: run.text.len(),
            font: run.font,
            color: run.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    StyledText::new(all).with_runs(text_runs)
}

fn inline_runs(parts: &[Inline], p: Palette) -> StyledText {
    styled(
        parts
            .iter()
            .map(|part| match part {
                Inline::Text(t) => Run {
                    text: (*t).to_owned(),
                    font: font(ui_font()),
                    color: p.text,
                },
                Inline::Code(t) => Run {
                    text: (*t).to_owned(),
                    font: font(mono_font()),
                    color: p.text,
                },
            })
            .collect(),
    )
}

fn divider(p: Palette) -> Div {
    div().flex_none().h(px(1.)).w_full().bg(p.line)
}

/// A fade from `color` to transparent, `angle` as CSS gradients count it.
fn fade(color: Hsla, height: f32, angle: f32) -> Div {
    div().h(px(height)).w_full().bg(linear_gradient(
        angle,
        linear_color_stop(color, 0.),
        linear_color_stop(color.alpha(0.), 1.),
    ))
}

/// The light theme's floating cards lift off the white canvas a little; the
/// dark theme draws none (a shadow does not show on black).
fn card_shadow() -> Vec<BoxShadow> {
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

/// Rows that come first in a project: those that need the user, then the
/// running ones, then the rest by time.
fn urgency(state: SessionState) -> u8 {
    match state {
        SessionState::Waiting | SessionState::Failed => 0,
        SessionState::Working | SessionState::Queued => 1,
        SessionState::Idle => 2,
    }
}

// --------------------------------------------------------------- the session list

impl Screen {
    fn sidebar(&self, l: Layout) -> impl IntoElement {
        let p = self.p;
        let d = &self.data;
        let attention: Vec<usize> = (0..d.sessions.len())
            .filter(|&i| urgency(d.sessions[i].state) == 0)
            .collect();
        let running: Vec<usize> = (0..d.sessions.len())
            .filter(|&i| urgency(d.sessions[i].state) == 1)
            .collect();

        let mut list = v_flex().px(px(8.)).pb(px(24.));
        list = list.child(self.group("Требуют внимания", attention.len(), !attention.is_empty()));
        for &i in &attention {
            list = list.child(self.session_row(i));
        }
        list = list.child(self.group("В работе", running.len(), false));
        for &i in &running {
            list = list.child(self.session_row(i));
        }
        list = list.child(self.group("Проекты", d.projects.len(), false));
        for n in 0..d.projects.len() {
            list = list.child(self.project(n, l.tall));
        }

        v_flex()
            .flex_none()
            .w(px(l.sidebar))
            .h_full()
            .bg(p.side)
            .border_r_1()
            .border_color(p.line)
            .child(
                h_flex()
                    .flex_none()
                    .h(px(BAR_H))
                    .px(px(16.))
                    .gap(px(12.))
                    .child(icon(I::PanelLeft, 16., p.muted))
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Navak"),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .mx(px(8.))
                    .mb(px(2.))
                    .pl(px(10.))
                    .pr(px(2.))
                    .h(px(32.))
                    .gap(px(9.))
                    .child(icon(I::Search, 15., p.muted))
                    .child(text("Поиск", p.muted).text_size(px(13.5)).flex_1())
                    .child(key("Ctrl K", p.faint, p.line_strong))
                    .child(icon_button(I::ListFilter, 15., p.muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .child(list)
                    // The list scrolls on; its cut edge fades into the footer.
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .child(fade(p.side, 36., 0.)),
                    ),
            )
            .child(self.sidebar_footer())
    }

    fn group(&self, title: &'static str, count: usize, urgent: bool) -> impl IntoElement {
        let p = self.p;
        h_flex()
            .flex_none()
            .h(px(24.))
            .mt(px(10.))
            .mb(px(2.))
            .px(px(10.))
            .gap(px(6.))
            .child(
                text(title, p.muted)
                    .text_size(px(12.))
                    .font_weight(medium())
                    .flex_1(),
            )
            .child(
                text(count.to_string(), if urgent { p.amber } else { p.faint })
                    .text_size(px(12.))
                    .when(urgent, |t| t.font_weight(medium())),
            )
            .child(icon(I::ChevronDown, 13., p.faint))
    }

    /// The word and icon at the top right of a row; idle rows show the time.
    fn state_tag(&self, s: &Session) -> AnyElement {
        let p = self.p;
        let color = p.state(s.state);
        let (name, label) = match s.state {
            SessionState::Waiting => (I::CircleAlert, "Ждёт ответа"),
            SessionState::Working => (I::LoaderCircle, "Работает"),
            SessionState::Queued => (I::CircleDashed, "В очереди"),
            SessionState::Failed => (I::CircleX, "Ошибка"),
            SessionState::Idle => {
                return text(s.time, p.muted).text_size(px(12.)).into_any_element();
            }
        };
        h_flex()
            .flex_none()
            .gap(px(5.))
            .child(icon(name, 13., color))
            .child(
                text(label, color)
                    .text_size(px(12.))
                    .when(s.state != SessionState::Queued, |t| t.font_weight(medium())),
            )
            .into_any_element()
    }

    fn selected_bg(&self) -> Hsla {
        if self.dark {
            self.p.raised
        } else {
            self.p.canvas
        }
    }

    /// A session of the two groups on top: project, title, last line.
    fn session_row(&self, index: usize) -> impl IntoElement {
        let p = self.p;
        let d = &self.data;
        let s = &d.sessions[index];
        let project = d.project_of(s);
        let open = index == d.open.session;
        v_flex()
            .flex_none()
            .px(px(10.))
            .py(px(6.))
            .gap(px(1.))
            .rounded(px(10.))
            .when(open, |row| {
                row.bg(self.selected_bg())
                    .when(!self.dark, |row| row.border_1().border_color(p.line_strong))
            })
            .child(
                h_flex()
                    .h(px(18.))
                    .gap(px(7.))
                    .child(badge(s.project, project.name, false, p, self.dark))
                    .child(
                        text(project.name, p.muted)
                            .text_size(px(12.))
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .when(s.pinned, |row| row.child(icon(I::Pin, 12., p.faint)))
                    .child(self.state_tag(s)),
            )
            .child(
                div()
                    .text_size(px(13.5))
                    .line_height(px(19.))
                    .text_color(p.text)
                    .when(open, |t| t.font_weight(medium()))
                    .truncate()
                    .child(s.title),
            )
            .child(
                h_flex()
                    .h(px(18.))
                    .gap(px(8.))
                    .child(
                        text(s.last_line, p.muted)
                            .text_size(px(12.))
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .when(s.unread > 0, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .px(px(5.))
                                .h(px(15.))
                                .rounded(px(8.))
                                .bg(p.line_strong)
                                .text_size(px(10.))
                                .line_height(px(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .child(s.unread.to_string()),
                        )
                    })
                    .child(agent_mark(s.agent, 15., p, self.dark)),
            )
    }

    /// A project's line: arrow, badge, name, a sign of who waits or works
    /// inside, the number of sessions; opened, its sessions follow.
    fn project(&self, n: usize, tall: bool) -> impl IntoElement {
        let p = self.p;
        let d = &self.data;
        let project = &d.projects[n];
        let open = OPEN_PROJECTS.contains(&n) || (n == 0 && tall);
        let mut sessions: Vec<usize> = (0..d.sessions.len())
            .filter(|&i| d.sessions[i].project == n)
            .collect();
        sessions.sort_by_key(|&i| urgency(d.sessions[i].state));
        let waits = sessions
            .iter()
            .filter(|&&i| d.sessions[i].state == SessionState::Waiting)
            .count();
        let failed = sessions
            .iter()
            .any(|&i| d.sessions[i].state == SessionState::Failed);
        let works = sessions
            .iter()
            .any(|&i| d.sessions[i].state == SessionState::Working);

        let head = h_flex()
            .flex_none()
            .h(px(28.))
            .px(px(6.))
            .gap(px(7.))
            .child(icon(
                if open {
                    I::ChevronDown
                } else {
                    I::ChevronRight
                },
                13.,
                p.faint,
            ))
            .child(badge(n, project.name, false, p, self.dark))
            .child(
                text(project.name, p.text2)
                    .text_size(px(13.))
                    .when(open, |t| t.text_color(p.text))
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .when(!open && waits > 0, |row| {
                row.child(
                    h_flex()
                        .gap(px(3.))
                        .child(icon(I::CircleAlert, 12., p.amber))
                        .child(text(waits.to_string(), p.amber).text_size(px(11.5))),
                )
            })
            .when(!open && failed, |row| {
                row.child(icon(I::CircleX, 12., p.red))
            })
            .when(!open && works, |row| {
                row.child(icon(I::LoaderCircle, 12., p.blue_text))
            })
            .child(
                text(sessions.len().to_string(), p.faint)
                    .text_size(px(12.))
                    .min_w(px(16.))
                    .text_right(),
            );

        let mut block = v_flex().flex_none().child(head);
        if open {
            for &i in sessions.iter().take(PROJECT_ROWS) {
                block = block.child(self.project_session(i));
            }
            let rest = sessions.len().saturating_sub(PROJECT_ROWS);
            if rest > 0 {
                block = block.child(
                    h_flex()
                        .h(px(26.))
                        .pl(px(32.))
                        .child(text(format!("Ещё {rest} старых"), p.muted).text_size(px(12.))),
                );
            }
        }
        block
    }

    /// One session inside an opened project, on one line.
    fn project_session(&self, index: usize) -> impl IntoElement {
        let p = self.p;
        let d = &self.data;
        let s = &d.sessions[index];
        let open = index == d.open.session;
        let right: AnyElement = match s.state {
            SessionState::Idle => text(s.time, p.faint).text_size(px(12.)).into_any_element(),
            SessionState::Waiting => icon(I::CircleAlert, 13., p.amber).into_any_element(),
            SessionState::Working => icon(I::LoaderCircle, 13., p.blue_text).into_any_element(),
            SessionState::Queued => icon(I::CircleDashed, 13., p.muted).into_any_element(),
            SessionState::Failed => icon(I::CircleX, 13., p.red).into_any_element(),
        };
        h_flex()
            .flex_none()
            .h(px(26.))
            .pl(px(32.))
            .pr(px(10.))
            .gap(px(8.))
            .rounded(px(8.))
            .child(
                text(s.title, if open { p.text } else { p.text2 })
                    .when(open, |t| t.font_weight(medium()))
                    .text_size(px(13.))
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .child(right)
    }

    /// New session with its key and the settings: what one reaches for
    /// without looking.
    fn sidebar_footer(&self) -> impl IntoElement {
        let p = self.p;
        h_flex()
            .flex_none()
            .h(px(48.))
            .px(px(8.))
            .gap(px(4.))
            .border_t_1()
            .border_color(p.line)
            .child(
                h_flex()
                    .flex_1()
                    .h(px(32.))
                    .px(px(10.))
                    .gap(px(9.))
                    .rounded(px(8.))
                    .child(icon(I::SquarePen, 15., p.text2))
                    .child(text("Новая сессия", p.text).text_size(px(13.)).flex_1())
                    .child(key("Ctrl N", p.faint, p.line_strong)),
            )
            .child(icon_button(I::Settings, 16., p.muted).w(px(32.)).h(px(32.)))
    }
}

// --------------------------------------------------------------- top bar and feed

/// The feed's entries: a run of tool calls is one entry.
enum Entry<'a> {
    Item(&'a FeedItem),
    Tools(Vec<&'a ToolCall>),
}

fn entries(feed: &[FeedItem]) -> Vec<Entry<'_>> {
    let mut out: Vec<Entry<'_>> = Vec::new();
    for item in feed {
        match item {
            FeedItem::Tool(tool) => match out.last_mut() {
                Some(Entry::Tools(run)) => run.push(tool),
                _ => out.push(Entry::Tools(vec![tool])),
            },
            other => out.push(Entry::Item(other)),
        }
    }
    out
}

/// Lines `chars` characters of text take in `width` px at `size` px.
fn lines(chars: usize, size: f32, width: f32) -> f32 {
    let per_line = (width / (size * 0.56)).max(1.);
    (chars as f32 / per_line).ceil().max(1.)
}

fn inline_len(parts: &[Inline]) -> usize {
    parts
        .iter()
        .map(|part| match part {
            Inline::Text(t) | Inline::Code(t) => t.chars().count(),
        })
        .sum()
}

/// How tall an entry draws in a column `width` px wide; a little more
/// rather than less, so the first entry shown is never cut.
fn entry_height(entry: &Entry<'_>, width: f32) -> f32 {
    match entry {
        Entry::Tools(tools) => {
            let failed: f32 = tools
                .iter()
                .filter(|t| t.failed)
                .map(|t| 6. + 20. + 6. + 16. + 18. * t.output.unwrap_or("").lines().count() as f32)
                .sum();
            20. + failed
        }
        Entry::Item(item) => match item {
            FeedItem::User { text: t, .. } => {
                lines(t.chars().count(), 14., width * 0.78 - 30.) * 21. + 20.
            }
            FeedItem::TurnSummary { .. } => 31.,
            FeedItem::Answer(blocks) => {
                let mut h = 8. * (blocks.len().saturating_sub(1)) as f32;
                for block in blocks {
                    h += match block {
                        Block::Heading(_) => 22.,
                        Block::Paragraph(parts) => lines(inline_len(parts), 14., width) * 21.,
                        Block::List(items) => items
                            .iter()
                            .map(|parts| lines(inline_len(parts), 14., width - 18.) * 21. + 2.)
                            .sum(),
                        Block::Code { code, .. } => {
                            34. + 18. * code.lines().count().min(CODE_LINES) as f32 + 8.
                        }
                    };
                }
                h
            }
            FeedItem::Permission(_) => 146.,
            FeedItem::Streaming(_) => 20.,
            FeedItem::Tool(_) => 20.,
        },
    }
}

impl Screen {
    fn top_bar(&self, l: Layout) -> impl IntoElement {
        let p = self.p;
        let d = &self.data;
        let s = d.open_session();
        let toggle = |name: I, on: bool| {
            icon_button(name, 15., if on { p.text } else { p.muted }).when(on, |b| b.bg(p.raised))
        };
        let window_button = |name: I| {
            div()
                .flex_none()
                .w(px(46.))
                .h(px(BAR_H))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(name, 15., p.text2))
        };
        h_flex()
            .flex_none()
            .h(px(BAR_H))
            .pl(px(20.))
            .gap(px(9.))
            .child(badge(s.project, d.project_of(s).name, false, p, self.dark))
            .child(text(d.project_of(s).name, p.text2).text_size(px(14.)))
            .child(text("/", p.faint).text_size(px(14.)))
            .child(
                text(s.title, p.text)
                    .text_size(px(14.))
                    .font_weight(medium())
                    .min_w_0()
                    .truncate(),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .gap(px(4.))
                    .child(toggle(I::FileText, false))
                    .child(toggle(I::PanelBottom, false))
                    .child(toggle(I::PanelRight, l.cards)),
            )
            .child(div().w(px(1.)).h(px(18.)).mx(px(8.)).bg(p.line_strong))
            .child(window_button(I::WindowMinimize))
            .child(window_button(I::WindowMaximize))
            .child(window_button(I::WindowClose))
    }

    /// The open session's feed, scrolled to its end. Only entries that fit
    /// whole are drawn; a line on top says how many are above.
    fn feed(&self, l: Layout) -> impl IntoElement {
        let p = self.p;
        let all = entries(&self.data.open.feed);
        let mut room = l.feed_room;
        let mut first = all.len();
        for (n, entry) in all.iter().enumerate().rev() {
            let h = entry_height(entry, l.feed_w) + FEED_GAP;
            if h > room {
                break;
            }
            room -= h;
            first = n;
        }
        // Rather than a hole on top, the next entry shows cut under the fade,
        // as a feed scrolled to its end does; a sliver of it would not.
        if first > 0 && room > PARTIAL_MIN {
            first -= 1;
        }
        let hidden = first;

        let mut column = v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .relative()
            .justify_end()
            .pb(px(FEED_PB))
            .gap(px(FEED_GAP));
        column = column.child(div().flex_1());
        for entry in &all[first..] {
            column = column.child(match entry {
                Entry::Tools(tools) => self.tools(tools),
                Entry::Item(item) => match item {
                    FeedItem::User { text: t, time } => self.user(t, time),
                    FeedItem::TurnSummary {
                        duration, errors, ..
                    } => self.summary(duration, *errors),
                    FeedItem::Answer(blocks) => self.answer(blocks),
                    FeedItem::Permission(request) => self.permission(request),
                    FeedItem::Streaming(t) => self.streaming(t),
                    FeedItem::Tool(_) => div().into_any_element(),
                },
            });
        }
        // What is above fades under the bar; the way to the start floats on it.
        column.child(
            v_flex()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .child(div().h(px(FADE_SOLID)).w_full().bg(p.canvas))
                .child(fade(p.canvas, FADE_H - FADE_SOLID, 180.))
                .when(hidden > 0, |top| {
                    top.child(
                        h_flex()
                            .absolute()
                            .top(px(10.))
                            .left_0()
                            .right_0()
                            .justify_center()
                            .child(
                                h_flex()
                                    .h(px(26.))
                                    .px(px(11.))
                                    .gap(px(6.))
                                    .rounded(px(13.))
                                    .border_1()
                                    .border_color(p.line_strong)
                                    .bg(p.side)
                                    .child(icon(I::ArrowUp, 12., p.text2))
                                    .child(text("К началу сессии", p.text2).text_size(px(12.)))
                                    .child(text("14:02", p.faint).text_size(px(12.))),
                            ),
                    )
                }),
        )
    }

    fn user(&self, t: &str, time: &str) -> AnyElement {
        let p = self.p;
        h_flex()
            .w_full()
            .flex_none()
            .justify_end()
            .items_center()
            .gap(px(10.))
            .child(text(time.to_owned(), p.faint).text_size(px(11.5)))
            .child(
                div()
                    .max_w(relative(0.78))
                    .px(px(15.))
                    .py(px(10.))
                    .rounded(px(18.))
                    .bg(p.raised)
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .child(t.to_owned()),
            )
            .into_any_element()
    }

    /// "Worked for …" over a hairline; the summary's counts follow, the
    /// error count in red.
    fn summary(&self, duration: &str, errors: u32) -> AnyElement {
        let p = self.p;
        let line = h_flex()
            .gap(px(8.))
            .child(text(format!("Работал {duration}"), p.text2).text_size(px(13.5)))
            .child(icon(I::ChevronRight, 13., p.muted))
            .child(text("думал 2 раза · 3 команды ·", p.muted).text_size(px(13.)))
            .when(errors > 0, |row| {
                row.child(text(format!("{errors} ошибка"), p.red).text_size(px(13.)))
            });
        v_flex()
            .flex_none()
            .w_full()
            .gap(px(10.))
            .child(line)
            .child(divider(p))
            .into_any_element()
    }

    fn answer(&self, blocks: &[Block]) -> AnyElement {
        let p = self.p;
        let mut answer = v_flex()
            .flex_none()
            .w_full()
            .gap(px(8.))
            .text_size(px(14.))
            .line_height(px(21.));
        for block in blocks {
            answer = answer.child(match block {
                Block::Heading(t) => div()
                    .text_size(px(16.))
                    .line_height(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(*t)
                    .into_any_element(),
                Block::Paragraph(parts) => div().child(inline_runs(parts, p)).into_any_element(),
                Block::List(items) => {
                    let mut list = v_flex().gap(px(2.));
                    for parts in items {
                        list = list.child(
                            h_flex()
                                .items_start()
                                .gap(px(10.))
                                .pl(px(4.))
                                .child(
                                    div()
                                        .mt(px(9.))
                                        .flex_none()
                                        .w(px(4.))
                                        .h(px(4.))
                                        .rounded(px(2.))
                                        .bg(p.text2),
                                )
                                .child(div().flex_1().child(inline_runs(parts, p))),
                        );
                    }
                    list.into_any_element()
                }
                Block::Code { language, code } => self.code(language, code),
            });
        }
        answer.into_any_element()
    }

    fn code(&self, language: &str, code: &str) -> AnyElement {
        let p = self.p;
        const KEYWORDS: [&str; 10] = [
            "pub", "async", "fn", "let", "mut", "for", "in", "match", "return", "if",
        ];
        let lines: Vec<&str> = code.lines().collect();
        let mut body = v_flex()
            .px(px(14.))
            .pb(px(10.))
            .font_family(mono_font())
            .text_size(px(12.))
            .line_height(px(18.));
        for line in lines.iter().take(CODE_LINES) {
            let mut runs = Vec::new();
            let mut word = String::new();
            let flush = |word: &mut String, runs: &mut Vec<Run>| {
                if word.is_empty() {
                    return;
                }
                let color = if KEYWORDS.contains(&word.as_str()) {
                    p.muted
                } else {
                    p.text
                };
                runs.push(Run {
                    text: std::mem::take(word),
                    font: font(mono_font()),
                    color,
                });
            };
            for ch in line.chars() {
                if ch.is_alphanumeric() || ch == '_' {
                    word.push(ch);
                } else {
                    flush(&mut word, &mut runs);
                    runs.push(Run {
                        text: ch.to_string(),
                        font: font(mono_font()),
                        color: p.muted,
                    });
                }
            }
            flush(&mut word, &mut runs);
            if runs.is_empty() {
                runs.push(Run {
                    text: " ".into(),
                    font: font(mono_font()),
                    color: p.text,
                });
            }
            body = body.child(div().whitespace_nowrap().child(styled(runs)));
        }
        let hidden = lines.len().saturating_sub(CODE_LINES);
        v_flex()
            .w_full()
            .overflow_hidden()
            .rounded(px(12.))
            .border_1()
            .border_color(p.line)
            .bg(p.well)
            .child(
                h_flex()
                    .h(px(32.))
                    .px(px(14.))
                    .gap(px(8.))
                    .child(
                        text(language.to_owned(), p.muted)
                            .text_size(px(12.))
                            .flex_1(),
                    )
                    .when(hidden > 0, |row| {
                        row.child(text(format!("ещё {hidden} строк"), p.muted).text_size(px(12.)))
                            .child(icon(I::ChevronDown, 13., p.muted))
                    })
                    .child(div().w(px(6.)))
                    .child(icon(I::Copy, 14., p.muted)),
            )
            .child(body)
            .into_any_element()
    }

    /// The turn's tool calls: folded to one line, with a failed call opened
    /// under it.
    fn tools(&self, tools: &[&ToolCall]) -> AnyElement {
        let p = self.p;
        let ok: Vec<String> = tools
            .iter()
            .filter(|t| !t.failed)
            .map(|t| {
                let target = t.target.rsplit('/').next().unwrap_or(t.target);
                match t.kind {
                    ToolKind::Read => format!("прочитан {target}"),
                    ToolKind::Edit => format!("изменён {target} +{} −{}", t.added, t.removed),
                    ToolKind::Search => "поиск".to_owned(),
                    ToolKind::Subagent => "субагент".to_owned(),
                    ToolKind::Command => "команда".to_owned(),
                }
            })
            .collect();
        let mut block = v_flex().flex_none().w_full().gap(px(6.)).child(
            h_flex()
                .h(px(20.))
                .gap(px(8.))
                .child(icon(I::ChevronRight, 13., p.muted))
                .child(
                    text(format!("{} вызовов", tools.len()), p.text2)
                        .text_size(px(13.))
                        .flex_none(),
                )
                .child(
                    text(ok.join(", "), p.muted)
                        .text_size(px(13.))
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                ),
        );
        for tool in tools.iter().filter(|t| t.failed) {
            block = block.child(self.failed_tool(tool));
        }
        block.into_any_element()
    }

    fn failed_tool(&self, tool: &ToolCall) -> AnyElement {
        let p = self.p;
        let mut output = v_flex()
            .ml(px(21.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(10.))
            .bg(p.red.alpha(if self.dark { 0.08 } else { 0.06 }))
            .font_family(mono_font())
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(p.red);
        for line in tool.output.unwrap_or("").lines() {
            output = output.child(div().whitespace_nowrap().child(line.trim().to_owned()));
        }
        v_flex()
            .gap(px(6.))
            .child(
                h_flex()
                    .h(px(20.))
                    .gap(px(8.))
                    .child(icon(I::CircleX, 13., p.red))
                    .child(text(tool.verb, p.text2).text_size(px(13.)))
                    .child(
                        text(tool.target, p.text)
                            .font_family(mono_font())
                            .text_size(px(12.5)),
                    )
                    .child(div().flex_1())
                    .child(
                        text(
                            format!(
                                "код выхода {} · {}",
                                tool.exit_code.unwrap_or_default(),
                                tool.duration
                            ),
                            p.red,
                        )
                        .text_size(px(12.)),
                    ),
            )
            .child(output)
            .into_any_element()
    }

    /// The question the user answers with a key: the loudest thing in the
    /// feed, the only place amber fills an area. "Allow once" is the
    /// default, ringed, and Enter gives it.
    fn permission(&self, request: &PermissionRequest) -> AnyElement {
        let p = self.p;
        const DEFAULT: usize = 1;
        let on_blue_cap = |cap: &'static str| key(cap, p.on_blue.alpha(0.85), p.on_blue.alpha(0.4));
        let button = |label: &'static str, cap: &'static str, primary: bool| {
            h_flex()
                .flex_none()
                .h(px(32.))
                .px(px(12.))
                .gap(px(8.))
                .rounded(px(9.))
                .when(primary, |b| {
                    b.bg(p.blue).shadow(vec![BoxShadow {
                        color: p.blue.alpha(if self.dark { 0.45 } else { 0.3 }),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(3.),
                        inset: false,
                    }])
                })
                .when(!primary, |b| {
                    b.border_1().border_color(p.line_strong).bg(p.canvas)
                })
                .child(
                    text(label, if primary { p.on_blue } else { p.text })
                        .text_size(px(13.))
                        .font_weight(medium()),
                )
                .when(primary, |b| {
                    b.child(on_blue_cap(cap)).child(on_blue_cap("Enter"))
                })
                .when(!primary, |b| b.child(key(cap, p.muted, p.line_strong)))
        };
        let caps = ["1", "2", "3"];
        let mut buttons = h_flex().gap(px(10.)).pt(px(2.));
        for (n, option) in request.options.iter().enumerate() {
            buttons = buttons.child(button(
                option,
                caps.get(n).copied().unwrap_or(""),
                n == DEFAULT,
            ));
        }
        v_flex()
            .flex_none()
            .w_full()
            .p(px(14.))
            .gap(px(10.))
            .rounded(px(14.))
            .border_1()
            .border_color(p.amber.alpha(if self.dark { 0.5 } else { 0.55 }))
            .bg(p.amber.alpha(if self.dark { 0.08 } else { 0.07 }))
            .child(
                h_flex()
                    .h(px(22.))
                    .gap(px(8.))
                    .child(icon(I::CircleAlert, 16., p.amber))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(15.5))
                            .line_height(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(request.question),
                    )
                    .child(text("ждёт с 14:05", p.amber).text_size(px(12.))),
            )
            .child(
                h_flex()
                    .px(px(12.))
                    .h(px(34.))
                    .gap(px(10.))
                    .rounded(px(9.))
                    .bg(if self.dark { c(0x000000) } else { p.canvas })
                    .border_1()
                    .border_color(p.line_strong)
                    .font_family(mono_font())
                    .text_size(px(12.5))
                    .child(icon(I::SquareTerminal, 14., p.muted))
                    .child(text(request.detail, p.text)),
            )
            .child(buttons)
            .into_any_element()
    }

    fn streaming(&self, t: &str) -> AnyElement {
        let p = self.p;
        h_flex()
            .flex_none()
            .w_full()
            .h(px(20.))
            .gap(px(9.))
            .child(icon(I::LoaderCircle, 14., p.blue_text))
            .child(
                text(format!("{t}…"), p.text2)
                    .text_size(px(13.5))
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .child(
                text("Остановить", p.text)
                    .text_size(px(13.))
                    .font_weight(medium()),
            )
            .into_any_element()
    }
}

// --------------------------------------------------------------- the message field

impl Screen {
    fn composer(&self) -> impl IntoElement {
        let p = self.p;
        let d = &self.data;
        let t = &d.turn;
        let chip = |name: I, label: String| {
            h_flex()
                .flex_none()
                .h(px(28.))
                .px(px(8.))
                .gap(px(6.))
                .rounded(px(8.))
                .child(icon(name, 14., p.muted))
                .child(text(label, p.text2).text_size(px(12.5)))
        };

        let mut queue = v_flex().px(px(8.)).pt(px(6.)).pb(px(4.));
        for (n, q) in d.queue.iter().enumerate() {
            queue = queue.child(
                h_flex()
                    .h(px(26.))
                    .px(px(8.))
                    .gap(px(10.))
                    .child(icon(I::CircleDashed, 13., p.muted))
                    .child(
                        text(q.text, p.text2)
                            .text_size(px(13.))
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .when(n == 0, |row| {
                        row.child(text("в очереди за этим ходом", p.muted).text_size(px(12.)))
                    }),
            );
        }

        let field = v_flex()
            .w_full()
            .rounded(px(18.))
            .border_1()
            .border_color(p.line_strong)
            .bg(p.well)
            .child(queue)
            .child(divider(p))
            .child(
                div()
                    .px(px(16.))
                    .pt(px(11.))
                    .h(px(40.))
                    .text_size(px(14.))
                    .text_color(p.muted)
                    .child("Сообщение агенту. @ файлы, / команды"),
            )
            .child(
                h_flex()
                    .px(px(8.))
                    .pb(px(8.))
                    .gap(px(2.))
                    .child(icon_button(I::Paperclip, 16., p.muted))
                    .child(chip(I::Eye, t.mode.to_owned()))
                    .child(chip(I::Network, format!("MCP: {}", t.mcp_profile)))
                    .child(div().flex_1())
                    .child(
                        h_flex()
                            .flex_none()
                            .h(px(28.))
                            .px(px(8.))
                            .gap(px(7.))
                            .child(agent_mark(t.agent, 16., p, self.dark))
                            .child(
                                text(t.agent.name(), p.text)
                                    .text_size(px(13.))
                                    .font_weight(medium()),
                            )
                            .child(
                                text(format!("{} {}", t.model, t.reasoning), p.text2)
                                    .text_size(px(13.)),
                            )
                            .child(icon(I::ChevronDown, 13., p.muted)),
                    )
                    .child(icon_button(I::Mic, 16., p.muted).w(px(30.)).h(px(30.)))
                    .child(
                        div()
                            .flex_none()
                            .ml(px(4.))
                            .w(px(32.))
                            .h(px(32.))
                            .rounded(px(16.))
                            .bg(p.raised)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(I::ArrowUp, 16., p.muted)),
                    ),
            );

        let place = |name: I, label: &str| {
            h_flex()
                .gap(px(6.))
                .child(icon(name, 13., p.faint))
                .child(text(label.to_owned(), p.muted).text_size(px(12.)))
        };
        v_flex()
            .flex_none()
            .w_full()
            .pb(px(12.))
            .gap(px(8.))
            .child(field)
            .child(
                h_flex()
                    .h(px(18.))
                    .px(px(10.))
                    .gap(px(18.))
                    .child(place(I::HardDrive, t.computer))
                    .child(place(I::Folder, t.project))
                    .child(place(I::GitBranch, t.branch)),
            )
    }
}

// --------------------------------------------------------------- the floating cards

impl Screen {
    fn card(&self) -> Div {
        let p = self.p;
        v_flex()
            .w_full()
            .py(px(6.))
            .rounded(px(16.))
            .border_1()
            .border_color(p.line_strong.alpha(if self.dark { 0.9 } else { 1. }))
            .bg(p.side)
            .when(!self.dark, |card| card.shadow(card_shadow()))
    }

    fn card_row(&self, name: I, label: impl Into<SharedString>) -> Div {
        let p = self.p;
        h_flex()
            .h(px(34.))
            .px(px(14.))
            .gap(px(10.))
            .child(icon(name, 15., p.muted))
            .child(
                text(label, p.text)
                    .text_size(px(13.5))
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
    }

    fn card_caption(&self, label: &'static str) -> Div {
        h_flex()
            .h(px(30.))
            .px(px(14.))
            .child(text(label, self.p.muted).text_size(px(12.)).flex_1())
    }

    fn counts(&self, added: u32, removed: u32) -> Div {
        let p = self.p;
        h_flex()
            .flex_none()
            .gap(px(6.))
            .font_family(mono_font())
            .text_size(px(11.5))
            .child(text(format!("+{added}"), p.green))
            .child(text(format!("−{removed}"), p.red))
    }

    fn cards(&self) -> impl IntoElement {
        let p = self.p;
        let d = &self.data;
        let added: u32 = d.changed_files.iter().map(|f| f.added).sum();
        let removed: u32 = d.changed_files.iter().map(|f| f.removed).sum();

        let mut files = v_flex().pb(px(4.));
        for f in &d.changed_files {
            files = files.child(
                h_flex()
                    .h(px(24.))
                    .pl(px(39.))
                    .pr(px(14.))
                    .gap(px(8.))
                    .child(
                        text(f.path, p.text2)
                            .text_size(px(12.5))
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(self.counts(f.added, f.removed)),
            );
        }

        let shades = [0.92, 0.7, 0.5, 0.34, 0.2];
        let mut bar = h_flex()
            .h(px(6.))
            .w_full()
            .rounded(px(3.))
            .overflow_hidden()
            .gap(px(2.));
        let mut legend = v_flex().pt(px(6.));
        for (n, share) in d.context.shares.iter().enumerate() {
            let shade = p.text.alpha(shades[n % shades.len()]);
            bar = bar.child(
                div()
                    .h_full()
                    .w(relative(share.percent as f32 / 100.))
                    .bg(shade),
            );
            legend = legend.child(
                h_flex()
                    .h(px(22.))
                    .gap(px(9.))
                    .child(div().w(px(8.)).h(px(8.)).rounded(px(2.)).bg(shade))
                    .child(text(share.category, p.text2).text_size(px(12.5)).flex_1())
                    .child(text(format!("{} %", share.percent), p.muted).text_size(px(12.))),
            );
        }
        let used = d.context.used_percent as f32 / 100.;
        let project = &d.projects[d.open_session().project];

        let session = self
            .card()
            .child(self.card_row(I::Folder, project.name).child(icon(
                I::ExternalLink,
                14.,
                p.muted,
            )))
            .child(
                text(project.path, p.muted)
                    .pl(px(39.))
                    .pb(px(6.))
                    .mt(px(-6.))
                    .text_size(px(12.)),
            )
            .child(
                self.card_row(I::FileText, "Изменения")
                    .child(self.counts(added, removed)),
            )
            .child(files)
            .child(divider(p))
            .child(
                v_flex()
                    .px(px(14.))
                    .pt(px(10.))
                    .pb(px(6.))
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .child(
                                text(format!("Контекст · {} %", d.context.used_percent), p.muted)
                                    .text_size(px(12.))
                                    .flex_1(),
                            )
                            .child(
                                text(
                                    format!(
                                        "{} из {}",
                                        d.context.used_tokens, d.context.window_tokens
                                    ),
                                    p.muted,
                                )
                                .text_size(px(12.)),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(6.))
                            .rounded(px(3.))
                            .bg(p.line)
                            .child(div().h_full().w(relative(used)).child(bar)),
                    )
                    .child(legend),
            );

        // Everything outside the session: what waits to go out, the MCP
        // servers and the subscription's limits.
        let mut outbox = v_flex();
        for item in &d.outbox {
            let name = if item.kind.starts_with("git") {
                I::GitBranch
            } else {
                I::Github
            };
            outbox = outbox.child(
                h_flex()
                    .px(px(14.))
                    .py(px(5.))
                    .gap(px(10.))
                    .items_start()
                    .child(div().pt(px(2.)).child(icon(name, 15., p.muted)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(text(item.kind, p.text).text_size(px(13.)))
                            .child(text(item.summary, p.muted).text_size(px(12.)).truncate()),
                    )
                    .child(div().pt(px(2.)).child(icon(I::ChevronRight, 14., p.muted))),
            );
        }
        let mut limits = v_flex().px(px(14.)).pt(px(2.)).pb(px(8.)).gap(px(12.));
        for l in &d.limits {
            let color = if l.used_percent >= 80 {
                p.amber
            } else {
                p.text2
            };
            limits = limits.child(
                v_flex()
                    .gap(px(5.))
                    .child(
                        h_flex()
                            .child(text(l.label, p.text).text_size(px(13.)).flex_1())
                            .child(
                                text(
                                    format!("{} % · сброс через {}", l.used_percent, l.resets_in),
                                    p.muted,
                                )
                                .text_size(px(12.)),
                            ),
                    )
                    .child(
                        div().w_full().h(px(4.)).rounded(px(2.)).bg(p.line).child(
                            div()
                                .h_full()
                                .rounded(px(2.))
                                .w(relative(l.used_percent as f32 / 100.))
                                .bg(color),
                        ),
                    ),
            );
        }
        let services = self
            .card()
            .child(self.card_caption("Исходящие").child(
                text(format!("{} ждут подтверждения", d.outbox.len()), p.amber).text_size(px(12.)),
            ))
            .child(outbox)
            .child(div().h(px(6.)))
            .child(divider(p))
            .child(self.card_row(I::Network, "Серверы MCP").child(
                text(format!("{} из {}", d.mcp_up(), d.mcp.len()), p.text2).text_size(px(12.5)),
            ))
            .children(d.mcp.iter().filter(|m| !m.up).map(|m| {
                h_flex()
                    .pl(px(39.))
                    .pr(px(14.))
                    .pb(px(8.))
                    .gap(px(6.))
                    .child(icon(I::CircleX, 12., p.red))
                    .child(
                        text(format!("{}: {}", m.name, m.error.unwrap_or("")), p.red)
                            .text_size(px(12.))
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
            }))
            .child(divider(p))
            .child(self.card_caption("Лимиты подписки"))
            .child(limits);

        v_flex()
            .flex_none()
            .w(px(CARD_W + EDGE))
            .h_full()
            .pt(px(6.))
            .pr(px(EDGE))
            .gap(px(12.))
            .child(session)
            .child(services)
    }

    /// The cards folded into a floating column of icons, each with the one
    /// figure worth seeing without opening it.
    fn rail(&self) -> impl IntoElement {
        let p = self.p;
        let d = &self.data;
        let added: u32 = d.changed_files.iter().map(|f| f.added).sum();
        let item = |name: I, figure: String, color: Hsla| {
            v_flex()
                .flex_none()
                .w(px(44.))
                .py(px(7.))
                .gap(px(3.))
                .items_center()
                .rounded(px(10.))
                .child(icon(name, 16., p.text2))
                .child(text(figure, color).text_size(px(10.5)).line_height(px(13.)))
        };
        let limit = d.limits.first().map_or(0, |l| l.used_percent);
        v_flex()
            .flex_none()
            .w(px(RAIL_W + EDGE))
            .h_full()
            .pt(px(6.))
            .pr(px(EDGE))
            .child(
                v_flex()
                    .w(px(RAIL_W))
                    .py(px(6.))
                    .gap(px(2.))
                    .items_center()
                    .rounded(px(16.))
                    .border_1()
                    .border_color(p.line_strong)
                    .bg(p.side)
                    .when(!self.dark, |rail| rail.shadow(card_shadow()))
                    .child(item(I::FileText, format!("+{added}"), p.green))
                    .child(item(
                        I::ChartPie,
                        format!("{} %", d.context.used_percent),
                        p.muted,
                    ))
                    .child(div().w(px(28.)).h(px(1.)).my(px(4.)).bg(p.line))
                    .child(item(I::Inbox, d.outbox.len().to_string(), p.amber))
                    .child(item(
                        I::Network,
                        format!("{}/{}", d.mcp_up(), d.mcp.len()),
                        p.red,
                    ))
                    .child(item(I::Hourglass, format!("{limit} %"), p.muted)),
            )
    }
}

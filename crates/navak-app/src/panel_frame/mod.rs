//! The frame and the parts of every panel that opens beside the feed (the
//! MCP servers and resources, the tool rules, the files, the history
//! search, the limits, the scheduled tasks): a floating card in the side
//! tone like the overview cards, a header with the panel's icon, title, key
//! and a close button, section captions, rows and their highlight, notices
//! in three tones, action buttons with their key and their states, chips
//! and a line of key hints at the foot.
//!
//! Pieces are plain styled elements built from the theme's roles; the caller
//! adds ids, handlers and children. Nothing here holds state. [`key_hints`]
//! turns a panel's line of keys into pairs to draw as key caps, and is
//! tested without a window.

pub mod strings;

use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, BoxShadow, Div, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, div,
    point, px,
};

use crate::feed_view::ink::Ink;
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};
use crate::ui::{self, half_px};

/// Space between the card and the window's right edge.
pub const EDGE_PX: u16 = 16;
/// Space under the window's top bar.
pub const TOP_PX: u16 = 6;
/// Space between the feed and the card.
pub const GAP_PX: u16 = 12;
/// Height of the header.
pub const HEADER_PX: u16 = 44;
/// Height of a section caption.
pub const CAPTION_PX: u16 = 30;
/// Height of a one-line row.
pub const ROW_PX: u16 = 34;
/// Padding at the card's sides.
pub const PAD_PX: u16 = 14;
/// Inset of a row's highlight from the card's sides.
pub const INSET_PX: u16 = 6;

/// A key and what it does, as a line of hints shows them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyHint {
    /// The key as its cap shows it: `Ctrl Enter`, `↑↓`.
    pub key: String,
    /// What it does.
    pub label: String,
}

/// Splits a line of key hints such as `↑↓ — выбор · Enter открыть ·
/// Ctrl+Enter save` into keys and labels: parts are split at ` · `, the key
/// is a part's first word (`+` between keys shown as a space), and a dash
/// after it is dropped. A part of one word is a key without a label.
pub fn key_hints(line: &str) -> Vec<KeyHint> {
    line.split(" · ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (key, label) = part.split_once(char::is_whitespace).unwrap_or((part, ""));
            let label = label.trim_start();
            let label = label
                .strip_prefix('—')
                .or_else(|| label.strip_prefix('-'))
                .unwrap_or(label)
                .trim();
            KeyHint {
                key: key_caption(key),
                label: label.to_owned(),
            }
        })
        .collect()
}

/// `text` without the mark it starts with (`● On`, `⚠ The schedule…`), for
/// a place that draws its own icon beside it.
pub fn plain(text: &str) -> &str {
    let rest = text.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '«' && c != '"');
    if rest.len() < text.len() && text[..text.len() - rest.len()].ends_with(char::is_whitespace) {
        rest
    } else {
        text
    }
}

/// `Ctrl+Enter` as `Ctrl Enter`; a lone `+` or `Ctrl++` keeps its plus.
pub fn key_caption(key: &str) -> String {
    if key == "+" {
        return key.to_owned();
    }
    let mut parts: Vec<&str> = key.split('+').collect();
    // `Ctrl++` splits into ["Ctrl", "", ""]: the last key is a plus.
    if key.ends_with("++") {
        parts.truncate(parts.len().saturating_sub(2));
        parts.push("+");
    }
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Below this window width a panel's card takes its narrow width.
pub const NARROW_WINDOW_PX: f32 = 1280.;
/// Height of an action button.
pub const ACTION_PX: u16 = 28;

/// The card's width in a window `window_px` wide: the first of `widths` in
/// a wide window, the second below [`NARROW_WINDOW_PX`].
pub fn card_width(window_px: f32, widths: (u16, u16)) -> u16 {
    if window_px >= NARROW_WINDOW_PX {
        widths.0
    } else {
        widths.1
    }
}

/// The colours of the panels that still read the feed's palette (the
/// muted grey and the state colours the theme has no exact role for yet).
pub fn ink(t: &NavakTokens) -> Ink {
    Ink::of(t)
}

/// The card: the side tone, the card's frame, radius and shadow; `focused`
/// frames it in the focus colour, so where the keys go is always visible.
fn card(t: &NavakTokens, focused: bool, fill: bool) -> Div {
    v_flex()
        .w_full()
        .when(fill, |card| card.h_full())
        .max_h_full()
        .min_h_0()
        .overflow_hidden()
        .bg(t.card.background)
        .border_1()
        .border_color(if focused {
            t.border.focus.alpha(0.6)
        } else {
            t.card.border
        })
        .rounded(t.radius.card)
        .shadow(t.shadow.card())
}

/// The column that holds the card at its place beside the feed.
fn column(t: &NavakTokens, id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    v_flex()
        .id(id)
        .aria_label(label)
        .h_full()
        .pt(px_rems(TOP_PX))
        .pr(px_rems(EDGE_PX))
        .pb(px_rems(EDGE_PX))
        .pl(px_rems(GAP_PX))
        .bg(t.surface.canvas)
}

/// The panel's outer column and its card: the floating card at its place
/// beside the feed, `width_px` wide, as tall as the window allows (`fill`)
/// or as its content.
pub fn frame(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    label: &'static str,
    width_px: u16,
    focused: bool,
    fill: bool,
) -> (Stateful<Div>, Div) {
    let outer = column(t, id, label)
        .w(px_rems(width_px + EDGE_PX + GAP_PX))
        .flex_shrink_0();
    (outer, card(t, focused, fill))
}

/// As [`frame`] for a panel that takes the room the feed leaves, at least
/// `min_px` wide (the rules, the files); its card fills the window's height.
pub fn frame_wide(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    label: &'static str,
    min_px: u16,
    focused: bool,
) -> (Stateful<Div>, Div) {
    let outer = column(t, id, label)
        .flex_1()
        .min_w(px_rems(min_px + EDGE_PX + GAP_PX));
    (outer, card(t, focused, true))
}

/// The header's row without its parts: the caller adds them, usually
/// [`header_icon`], [`title`], [`panel_key`] and [`close_button`].
pub fn header_bar() -> Div {
    h_flex()
        .flex_none()
        .h(px_rems(HEADER_PX))
        .pl(px_rems(PAD_PX))
        .pr(px_rems(8))
        .gap(px_rems(10))
        .items_center()
}

/// The panel's icon in the header.
pub fn header_icon(t: &NavakTokens, icon: impl Into<Icon>) -> Icon {
    ui::icon(icon, 15, t.text.tertiary)
}

/// The panel's title in the header; it takes the room left and shortens.
pub fn title(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_size(half_px(13.5))
        .line_height(px_rems(19))
        .font_weight(crate::theme::fonts::EMPHASIS)
        .text_color(t.text.primary)
        .child(text.into())
}

/// The cap of the key that opens and closes the panel.
pub fn panel_key(t: &NavakTokens, key: &str) -> Div {
    ui::key(t, key_caption(key))
}

/// A quiet square button with one icon in the header (back, read again).
pub fn header_button(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    icon: IconName,
    on_press: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> Stateful<Div> {
    ui::icon_button(t, icon, false)
        .id(id)
        .cursor_pointer()
        .on_click(move |_, window, cx| on_press(window, cx))
}

/// The header's close button.
pub fn close_button(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    on_close: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> Stateful<Div> {
    header_button(t, id, IconName::Close, on_close)
}

/// The header: an icon, the title, the panel's key and a close button
/// that calls `on_close`.
pub fn header(
    t: &NavakTokens,
    icon: impl Into<Icon>,
    title_text: &'static str,
    key: &str,
    close_id: &'static str,
    on_close: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> Div {
    header_bar()
        .child(header_icon(t, icon))
        .child(title(t, title_text))
        .child(panel_key(t, key))
        .child(close_button(t, close_id, on_close))
}

/// A tab in the header of a panel with two faces (MCP and resources): its
/// name, on the raised fill when it shows.
pub fn tab(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    tab_skin(h_flex().id(id), t, on).child(label.into())
}

/// A tab in a keyboard-navigable GPUI tab list.
pub(crate) fn keyboard_tab(
    t: &NavakTokens,
    id: &'static str,
    label: &'static str,
    on: bool,
) -> gpui_kit::base::Tab {
    let focus = t.border.focus;
    tab_skin(
        gpui_kit::base::Tab::new(id)
            .selected(on)
            .accessibility_label(label),
        t,
        on,
    )
    .border_1()
    .border_color(gpui_kit::transparent_black())
    .focus_visible(move |tab| tab.border_color(focus))
    .child(label)
}

fn tab_skin<T: IntoElement + gpui_kit::Styled + gpui_kit::StatefulInteractiveElement>(
    tab: T,
    t: &NavakTokens,
    on: bool,
) -> T {
    tab.flex_none()
        .h(px_rems(26))
        .px(px_rems(9))
        .items_center()
        .rounded(t.radius.md)
        .cursor_pointer()
        .text_size(half_px(13.5))
        .line_height(px_rems(19))
        .font_weight(crate::theme::fonts::EMPHASIS)
        .when(on, |tab| tab.bg(t.surface.fill).text_color(t.text.primary))
        .when(!on, |tab| {
            tab.text_color(t.text.tertiary)
                .hover(|tab| tab.bg(t.surface.hover).text_color(t.text.secondary))
        })
}

/// A section's caption: quiet text, `CAPTION_PX` high, shortened when it
/// does not fit. The caller places it; [`caption_row`] is the padded one.
pub fn section(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    h_flex()
        .flex_shrink_0()
        .h(px_rems(CAPTION_PX))
        .items_center()
        .gap(px_rems(8))
        .text_role(t.font.caption)
        .font_weight(crate::theme::fonts::EMPHASIS)
        .text_color(t.text.tertiary)
        .child(div().flex_1().min_w_0().truncate().child(text.into()))
}

/// A section's caption on its own line at the card's side padding, the
/// text sitting on the line's foot.
pub fn caption_row(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    section(t, text)
        .px(px_rems(PAD_PX))
        .items_end()
        .pb(px_rems(6))
}

/// Quiet text: captions, times, notes.
pub fn quiet(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    div()
        .text_role(t.font.caption)
        .text_color(t.text.tertiary)
        .child(text.into())
}

/// Main text at the window's base size.
pub fn body(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    div()
        .text_role(t.font.body)
        .text_color(t.text.primary)
        .child(text.into())
}

/// How a notice reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Something to know: quiet.
    Note,
    /// Something waits on the owner, is off or wants fixing by hand: amber.
    Attention,
    /// Something failed: red.
    Failure,
}

/// A notice's text colour, fill and icon.
fn notice_look(t: &NavakTokens, tone: Tone) -> (Hsla, Hsla, IconName) {
    match tone {
        Tone::Note => (t.text.secondary, t.surface.fill, IconName::Info),
        Tone::Attention => (
            t.attention.text,
            t.attention
                .text
                .alpha(if t.is_dark() { 0.08 } else { 0.07 }),
            IconName::TriangleAlert,
        ),
        Tone::Failure => (
            t.signal.danger,
            t.signal.danger.alpha(if t.is_dark() { 0.08 } else { 0.06 }),
            IconName::CircleAlert,
        ),
    }
}

/// A notice: an icon and text on a faint tint of its tone. The caller
/// places it; [`notice_row`] is the one inset at the card's sides.
pub fn notice(t: &NavakTokens, tone: Tone, text: impl Into<SharedString>) -> Div {
    let (color, fill, icon) = notice_look(t, tone);
    h_flex()
        .flex_none()
        .px(px_rems(10))
        .py(px_rems(7))
        .gap(px_rems(8))
        .items_start()
        .rounded(t.radius.row)
        .bg(fill)
        .child(div().pt(px_rems(2)).child(ui::icon(icon, 13, color)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_role(t.font.caption)
                .text_color(color)
                .child(text.into()),
        )
}

/// A [`notice`] with its id, inset at the card's side padding.
pub fn notice_row(
    t: &NavakTokens,
    id: &'static str,
    tone: Tone,
    text: impl Into<SharedString>,
) -> Stateful<Div> {
    notice(t, tone, text).id(id).mx(px_rems(PAD_PX))
}

/// How a list row is highlighted: its fill and its frame.
pub fn row_paint(t: &NavakTokens, cursor: bool, focused: bool) -> (Hsla, Hsla) {
    let clear = gpui_kit::transparent_black();
    match (cursor, focused) {
        // As the open session in the list: the raised tone, framed in the
        // light theme where the tone alone is faint.
        (true, true) => (
            t.surface.fill,
            if t.is_dark() { clear } else { t.border.strong },
        ),
        // Focus is elsewhere: only the frame keeps the place.
        (true, false) => (clear, t.border.strong),
        (false, _) => (clear, clear),
    }
}

/// A list row's highlight (see [`row_paint`]); other rows take a faint
/// fill under the pointer.
pub fn highlight(
    t: &NavakTokens,
    row: Stateful<Div>,
    cursor: bool,
    focused: bool,
) -> Stateful<Div> {
    let (fill, frame) = row_paint(t, cursor, focused);
    let hover = t.surface.hover;
    row.rounded(t.radius.md)
        .border_1()
        .border_color(frame)
        .bg(fill)
        .when(!cursor, |r| r.hover(move |r| r.bg(hover)))
}

/// A row's frame inset from the card's sides, highlighted as the cursor
/// when `selected`.
pub fn row_frame(t: &NavakTokens, id: impl Into<ElementId>, selected: bool) -> Stateful<Div> {
    let row = h_flex()
        .id(id)
        .mx(px_rems(INSET_PX))
        .px(px_rems(PAD_PX - INSET_PX - 1))
        .gap(px_rems(10))
        .items_center()
        .cursor_pointer();
    highlight(t, row, selected, true)
}

/// What an action button says by its look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// The one action of a place: blue fill.
    Primary,
    /// Another action: a strong line, no fill.
    Quiet,
    /// The quietest: no line and no fill until the pointer is over it.
    Ghost,
    /// Destroys something: red text on a faint red.
    Danger,
}

/// How an action button stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stance {
    /// It cannot be pressed now.
    pub disabled: bool,
    /// Its action runs.
    pub loading: bool,
    /// The choice `Enter` takes in a confirmation: a ring around it.
    pub chosen: bool,
}

impl Stance {
    /// Pressable or not, nothing else.
    pub fn enabled(enabled: bool) -> Self {
        Self {
            disabled: !enabled,
            ..Self::default()
        }
    }
}

/// A button's colours by `kind` and `stance`: text, fill, frame, hover
/// fill.
fn colours(t: &NavakTokens, kind: ActionKind, stance: Stance) -> (Hsla, Hsla, Hsla, Hsla) {
    let clear = gpui_kit::transparent_black();
    if stance.disabled {
        return (t.text.faint, clear, t.border.hairline, clear);
    }
    let danger = t.signal.danger;
    match kind {
        ActionKind::Primary => (
            t.accent.on_solid,
            t.accent.solid,
            t.accent.solid,
            t.accent.solid_hover,
        ),
        ActionKind::Quiet => (t.text.primary, clear, t.border.strong, t.surface.hover),
        ActionKind::Ghost => (t.text.primary, clear, clear, t.surface.hover),
        ActionKind::Danger => (
            danger,
            danger.alpha(if t.is_dark() { 0.08 } else { 0.06 }),
            danger.alpha(if t.is_dark() { 0.5 } else { 0.55 }),
            danger.alpha(0.14),
        ),
    }
}

/// The ring around the choice `Enter` takes.
fn chosen_ring(t: &NavakTokens) -> Hsla {
    t.accent.solid.alpha(if t.is_dark() { 0.45 } else { 0.3 })
}

/// An action button with `label` and, after it, the cap of its `key`. The
/// caller adds the click handler, and only when `stance.disabled` is false;
/// [`key_button`] does both.
pub fn action(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    key: Option<&str>,
    kind: ActionKind,
    stance: Stance,
) -> Stateful<Div> {
    action_parts(t, id, None, Some(label.into()), key, kind, stance)
}

/// An [`action`] that shows `icon` in place of its words (a narrow header);
/// the words are its tooltip and its name for screen readers.
pub fn icon_action(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: &'static str,
    key: Option<&str>,
    kind: ActionKind,
    stance: Stance,
) -> Stateful<Div> {
    let (text, ..) = colours(t, kind, stance);
    action_parts(
        t,
        id,
        Some(ui::icon(icon, 14, text)),
        None,
        key,
        kind,
        stance,
    )
    .aria_label(label)
    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx))
}

/// Whether a panel's header in a window `window_px` wide shows its action
/// as an icon: in a narrow window the action gives way, not the title.
pub fn header_action_compact(window_px: f32) -> bool {
    window_px < NARROW_WINDOW_PX
}

fn action_parts(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    lead: Option<Icon>,
    label: Option<SharedString>,
    key: Option<&str>,
    kind: ActionKind,
    stance: Stance,
) -> Stateful<Div> {
    let (text, fill, frame, hover) = colours(t, kind, stance);
    let on_blue = kind == ActionKind::Primary && !stance.disabled;
    h_flex()
        .id(id)
        .flex_none()
        .h(px_rems(ACTION_PX))
        .px(px_rems(10))
        .gap(px_rems(7))
        .items_center()
        .rounded(t.radius.md)
        .border_1()
        .border_color(frame)
        .bg(fill)
        .text_size(px_rems(13))
        .line_height(px_rems(19))
        .font_weight(crate::theme::fonts::EMPHASIS)
        .text_color(text)
        .when(stance.chosen && !stance.disabled, |b| {
            b.shadow(vec![BoxShadow {
                color: chosen_ring(t),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(3.),
                inset: false,
            }])
        })
        .when(!stance.disabled, |b| {
            b.cursor_pointer().hover(move |b| b.bg(hover))
        })
        .when(stance.loading, |b| {
            b.child(ui::icon(IconName::LoaderCircle, 13, text))
        })
        .children(lead)
        .children(label)
        .children(key.map(|key| {
            if on_blue {
                ui::key_on_solid(t, key_caption(key))
            } else {
                ui::key(t, key_caption(key))
            }
        }))
}

/// An [`action`] that calls `on_press` when pressed; `enabled` false draws
/// it quiet and takes no presses.
pub fn key_button(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    kind: ActionKind,
    label: impl Into<SharedString>,
    key: Option<&str>,
    enabled: bool,
    on_press: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> Stateful<Div> {
    let button = action(t, id, label, key, kind, Stance::enabled(enabled));
    if enabled {
        button.on_click(move |_, window, cx| on_press(window, cx))
    } else {
        button
    }
}

/// `button` drawn as an [`action`] of `kind` with `label` and the cap of
/// its `key`, for a place whose buttons must keep the toolkit button's own
/// behaviour: a `Tab` stop, and `Enter` or `Space` on the focused button
/// pressing that button and no other. The caller keeps the click handler
/// and the tooltip; `stance.disabled` also disables the button.
pub fn styled_button(
    t: &NavakTokens,
    cx: &gpui_kit::App,
    button: gpui_kit::component::button::Button,
    label: impl Into<SharedString>,
    key: Option<&str>,
    kind: ActionKind,
    stance: Stance,
) -> gpui_kit::component::button::Button {
    use gpui_kit::component::Disableable as _;
    use gpui_kit::component::button::{ButtonCustomVariant, ButtonRounded, ButtonVariants as _};
    let (text, fill, frame, hover) = colours(t, kind, stance);
    let on_blue = kind == ActionKind::Primary && !stance.disabled;
    let label = label.into();
    let tip = button_tooltip(&label, key);
    button
        .custom(
            ButtonCustomVariant::new(cx)
                .color(fill)
                .foreground(text)
                .hover(hover)
                .active(hover)
                .shadow(false),
        )
        .rounded(ButtonRounded::Size(t.radius.md))
        .disabled(stance.disabled)
        .accessibility_label(label.clone())
        .h(px_rems(ACTION_PX))
        // A label longer than the room shortens with an ellipsis instead of
        // being cut off; the tooltip carries it whole.
        .max_w_full()
        .min_w_0()
        .flex_shrink(1.)
        .tooltip(tip)
        .px(px_rems(10))
        .border_1()
        .border_color(frame)
        .bg(fill)
        .text_color(text)
        .when(stance.chosen && !stance.disabled, |b| {
            b.shadow(vec![BoxShadow {
                color: chosen_ring(t),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(3.),
                inset: false,
            }])
        })
        .child(
            h_flex()
                .min_w_0()
                .gap(px_rems(7))
                .items_center()
                .when(stance.loading, |b| {
                    b.child(ui::icon(IconName::LoaderCircle, 13, text))
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px_rems(13))
                        .line_height(px_rems(19))
                        .font_weight(crate::theme::fonts::EMPHASIS)
                        .text_color(text)
                        .child(label),
                )
                .children(key.map(|key| {
                    if on_blue {
                        ui::key_on_solid(t, key_caption(key))
                    } else {
                        ui::key(t, key_caption(key))
                    }
                })),
        )
}

/// The tooltip of an action button: its whole label, which the button may
/// shorten, and the key that does the same.
pub fn button_tooltip(label: &str, key: Option<&str>) -> SharedString {
    match key {
        Some(key) => format!("{label} · {}", key_caption(key)).into(),
        None => SharedString::from(label.to_owned()),
    }
}

/// A chip that is on or off (a filter, a choice of agent): the raised fill
/// when on, a line when off.
pub fn chip(
    t: &NavakTokens,
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .h(px_rems(26))
        .px(px_rems(9))
        .gap(px_rems(6))
        .items_center()
        .rounded(t.radius.md)
        .border_1()
        .cursor_pointer()
        .text_size(half_px(12.5))
        .line_height(px_rems(19))
        .when(on, |chip| {
            chip.bg(t.surface.fill)
                .border_color(t.border.strong)
                .text_color(t.text.primary)
        })
        .when(!on, |chip| {
            chip.border_color(t.border.hairline)
                .text_color(t.text.secondary)
                .hover(|chip| chip.bg(t.surface.hover))
        })
        .child(label.into())
}

/// One key hint written as a pair: the keys on a cap and what they do.
pub type Hint = (&'static str, &'static str);

/// Hints written as pairs, as caps to draw.
pub fn pairs(hints: &[Hint]) -> Vec<KeyHint> {
    hints
        .iter()
        .map(|(key, label)| KeyHint {
            key: key_caption(key),
            label: (*label).to_owned(),
        })
        .collect()
}

/// The hints of `line` whose keys are not among `shown` (keys already
/// drawn on a button of the screen), compared as their caps read.
pub fn hints_left(line: &str, shown: &[&str]) -> Vec<KeyHint> {
    let shown: Vec<String> = shown.iter().map(|key| key_caption(key)).collect();
    key_hints(line)
        .into_iter()
        .filter(|hint| !shown.contains(&hint.key))
        .collect()
}

/// Key hints as caps with what they do, wrapping to more lines when they do
/// not fit; a confirmation's own line of keys.
pub fn key_row(t: &NavakTokens, hints: Vec<KeyHint>) -> Div {
    h_flex()
        .flex_wrap()
        .gap_x(px_rems(12))
        .gap_y(px_rems(6))
        .items_center()
        .children(hints.into_iter().map(|hint| {
            h_flex()
                .flex_none()
                .gap(px_rems(5))
                .items_center()
                .child(ui::key(t, hint.key))
                .when(!hint.label.is_empty(), |pair| {
                    pair.child(
                        div()
                            .text_role(t.font.caption)
                            .text_color(t.text.tertiary)
                            .child(hint.label),
                    )
                })
        }))
}

/// The foot of the card holding `hints`, under a hairline.
fn foot(t: &NavakTokens, hints: Vec<KeyHint>) -> Div {
    key_row(t, hints)
        .flex_none()
        .px(px_rems(PAD_PX))
        .py(px_rems(9))
        .border_t_1()
        .border_color(t.border.hairline)
}

/// The foot of the card: the panel's line of keys as caps with what they
/// do; keys in `shown` are on the screen's buttons already and are left
/// out.
pub fn key_bar(t: &NavakTokens, line: &str, shown: &[&str]) -> Div {
    foot(t, hints_left(line, shown))
}

/// The foot of the card from hints written as pairs.
pub fn hint_bar(t: &NavakTokens, hints: &[Hint]) -> Div {
    foot(t, pairs(hints))
}

/// A small icon in `color`, for state marks in rows.
pub fn mark(name: impl Into<Icon>, color: Hsla) -> Icon {
    ui::icon(name, 13, color)
}

/// A dot of `color`, for a state with no icon of its own (a server that
/// runs).
pub fn dot(color: Hsla) -> Div {
    div().flex_none().size(px_rems(7)).rounded_full().bg(color)
}

/// The panel's scrolling body between the header and the key bar.
pub fn scroll_body(id: &'static str) -> Stateful<Div> {
    v_flex()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .pb(px_rems(8))
}

/// The empty, loading or failed middle of a panel: an icon, a title and a
/// hint, centred.
pub fn middle(
    t: &NavakTokens,
    icon: IconName,
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
) -> AnyElement {
    div()
        .flex_1()
        .min_h(px_rems(160))
        .px(px_rems(PAD_PX))
        .child(ui::empty_state(t, icon, title, hint))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed_view::ink::hex_of;

    #[test]
    fn a_button_tooltip_carries_the_whole_label_and_its_key() {
        let long = "Send the email to someone.with.a.very.long.address@example.org";
        assert_eq!(
            button_tooltip(long, Some("Enter ×2")).as_ref(),
            format!("{long} · {}", key_caption("Enter ×2"))
        );
        assert_eq!(button_tooltip(long, None).as_ref(), long);
    }

    fn pairs(line: &str) -> Vec<(String, String)> {
        key_hints(line)
            .into_iter()
            .map(|hint| (hint.key, hint.label))
            .collect()
    }

    #[test]
    fn a_line_of_keys_splits_into_caps_and_labels() {
        assert_eq!(
            pairs("↑↓ — выбор · Enter — открыть · Alt+A агент · Esc — закрыть"),
            [
                ("↑↓".into(), "выбор".into()),
                ("Enter".into(), "открыть".into()),
                ("Alt A".into(), "агент".into()),
                ("Esc".into(), "закрыть".into()),
            ]
        );
        assert_eq!(
            pairs("Delete дважды удаляет · Shift+↑↓ прогоны · Ctrl+Enter save"),
            [
                ("Delete".into(), "дважды удаляет".into()),
                ("Shift ↑↓".into(), "прогоны".into()),
                ("Ctrl Enter".into(), "save".into()),
            ]
        );
        assert_eq!(pairs("Esc"), [("Esc".into(), String::new())]);
        assert!(pairs("").is_empty());
        assert!(pairs(" ·  · ").is_empty());
    }

    #[test]
    fn a_leading_mark_goes_where_an_icon_stands_for_it() {
        assert_eq!(plain("● Включена"), "Включена");
        assert_eq!(plain("▶ Идёт прогон"), "Идёт прогон");
        assert_eq!(
            plain("⚠ The schedule cannot be used: x"),
            "The schedule cannot be used: x"
        );
        assert_eq!(plain("Включена"), "Включена");
        assert_eq!(plain("«quoted» text"), "«quoted» text");
        assert_eq!(plain("—"), "—");
        assert_eq!(plain(""), "");
    }

    #[test]
    fn keys_on_buttons_leave_the_bar() {
        let left: Vec<String> = hints_left(
            "↑↓ задачи · N новая · Delete дважды · Esc закрыть",
            &["N", "Delete"],
        )
        .into_iter()
        .map(|hint| hint.key)
        .collect();
        assert_eq!(left, ["↑↓", "Esc"]);
        assert!(hints_left("Alt+A агент", &["Alt+A"]).is_empty());
    }

    #[test]
    fn a_plus_key_keeps_its_plus() {
        assert_eq!(key_caption("+"), "+");
        assert_eq!(key_caption("Ctrl++"), "Ctrl +");
        assert_eq!(key_caption("Ctrl+Shift+F"), "Ctrl Shift F");
        assert_eq!(key_caption("ctrl-k"), "ctrl-k");
    }

    fn themes() -> crate::theme::ThemePair {
        match crate::theme::embedded_themes() {
            Ok(themes) => themes,
            Err(error) => panic!("{error}"),
        }
    }

    #[test]
    fn a_disabled_button_says_nothing_loud_and_has_no_fill() {
        let themes = themes();
        for tokens in [&themes.dark.tokens, &themes.light.tokens] {
            for kind in [
                ActionKind::Quiet,
                ActionKind::Primary,
                ActionKind::Ghost,
                ActionKind::Danger,
            ] {
                let (text, fill, _, hover) = colours(tokens, kind, Stance::enabled(false));
                assert_eq!(hex_of(text), hex_of(tokens.text.faint), "{kind:?}");
                assert!(fill.a < f32::EPSILON, "{kind:?}");
                assert!(hover.a < f32::EPSILON, "{kind:?}");
            }
        }
    }

    #[test]
    fn the_cursor_shows_with_focus_and_without_it_and_no_other_row_does() {
        let themes = themes();
        for tokens in [&themes.dark.tokens, &themes.light.tokens] {
            let (fill, _) = row_paint(tokens, true, true);
            assert!(fill.a > 0.5, "the cursor where focus is has a fill");
            let (away_fill, away_frame) = row_paint(tokens, true, false);
            assert!(away_fill.a < f32::EPSILON && away_frame.a > 0.5);
            let (other_fill, other_frame) = row_paint(tokens, false, true);
            assert!(other_fill.a < f32::EPSILON && other_frame.a < f32::EPSILON);
        }
    }

    #[test]
    fn only_the_primary_button_is_blue_and_danger_is_red() {
        let themes = themes();
        for tokens in [&themes.dark.tokens, &themes.light.tokens] {
            let (_, fill, _, _) = colours(tokens, ActionKind::Primary, Stance::default());
            assert_eq!(hex_of(fill), hex_of(tokens.accent.solid));
            for quiet in [ActionKind::Quiet, ActionKind::Ghost] {
                let (_, fill, _, _) = colours(tokens, quiet, Stance::default());
                assert!(fill.a < f32::EPSILON, "{quiet:?}");
            }
            let (_, _, frame, _) = colours(tokens, ActionKind::Ghost, Stance::default());
            assert!(frame.a < f32::EPSILON, "a ghost button has no line");
            let (text, _, _, _) = colours(tokens, ActionKind::Danger, Stance::default());
            assert_eq!(hex_of(text), hex_of(tokens.signal.danger));
        }
    }

    #[test]
    fn the_three_notice_tones_differ() {
        let themes = themes();
        for tokens in [&themes.dark.tokens, &themes.light.tokens] {
            let colors: Vec<u32> = [Tone::Note, Tone::Attention, Tone::Failure]
                .into_iter()
                .map(|tone| hex_of(notice_look(tokens, tone).0))
                .collect();
            assert_ne!(colors[0], colors[1]);
            assert_ne!(colors[1], colors[2]);
            assert_ne!(colors[0], colors[2]);
        }
    }

    #[test]
    fn hints_written_as_pairs_read_as_caps() {
        let hints = super::pairs(&[("Ctrl+Enter", "save"), ("Del ×2", "delete")]);
        assert_eq!(hints[0].key, "Ctrl Enter");
        assert_eq!(hints[0].label, "save");
        assert_eq!(hints[1].key, "Del ×2");
    }

    #[test]
    fn a_narrow_window_turns_the_header_action_to_an_icon() {
        assert!(header_action_compact(1100.));
        assert!(!header_action_compact(1440.));
    }

    #[test]
    fn a_narrow_window_takes_the_narrow_card() {
        assert_eq!(card_width(1440., (440, 360)), 440);
        assert_eq!(card_width(1280., (440, 360)), 440);
        assert_eq!(card_width(1100., (440, 360)), 360);
    }

    /// Every panel's line of keys reads as caps with labels in both
    /// languages: no part loses its key.
    #[test]
    fn every_panel_line_reads_as_caps() {
        for language in [
            crate::i18n::Language::Russian,
            crate::i18n::Language::English,
        ] {
            let s = language.strings();
            for line in [
                s.history_search.keys,
                s.limits.keys,
                s.schedule.keys,
                s.schedule.keys_form,
                s.schedule.keys_import,
                s.palette.footer,
                s.palette.keys_footer,
            ] {
                let hints = key_hints(line);
                assert!(!hints.is_empty(), "{line}");
                for hint in hints {
                    assert!(!hint.key.is_empty(), "{line}");
                    assert!(!hint.label.is_empty(), "{line}: {}", hint.key);
                }
            }
        }
    }
}

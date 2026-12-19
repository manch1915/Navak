//! The chosen look ("Signal" with Harbor's tinted ground) assembled from the
//! tokens: a session list grouped by state, a turn on the journal rail with
//! tool cards, a diff and a question, and the message field. Static: no
//! engine data, no virtual list. It is the place to judge the tokens on
//! real components; with grayscale on, the states must stay apart by shape.
//!
//! The session list uses the window's own row components. At most two
//! glyphs turn here (the working group heading and its row), in steps: every
//! step redraws the whole gallery window.

use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::{Icon, IconName, Sizable as _, Size, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Rems,
    SharedString, Styled as _, Window, div, relative,
};
use serde_json::{Value, json};
use navak_app::code::CodeKey;
use navak_app::code::view::{self as code_view, Block};
use navak_app::feed::{EntryId, ToolCard, ToolOutcome};
use navak_app::feed_view::{row as feed_row, tool_body};
use navak_app::i18n::{SampleRow, SampleStrings};
use navak_app::media::{self, ImageFailure, MediaShared};
use navak_app::session_status::SessionStatus;
use navak_core::event::ImageRef;
use navak_app::sidebar::row::{GroupHeading, HeadingKind, PANEL_PX, SessionRow};
use navak_app::theme::{mono_font, NavakTokens, TextRoleStyle as _, px_rems};

use super::common::note;
use crate::registry::{Page, PageContext};

pub(crate) const PAGE: Page = Page {
    id: "sample",
    title: |strings| strings.page_sample,
    render,
};

/// Height of a card header row and of a question card's header.
const CARD_ROW_PX: u16 = 32;
/// Width of the column the journal rail and its nodes live in.
const RAIL_COLUMN_PX: u16 = 18;
/// Diameter of a journal node, without its ring.
const NODE_PX: u16 = 8;
/// The canvas-coloured ring that cuts a node out of the rail.
const NODE_RING_PX: u16 = 3;
/// The amber halo around a waiting node, outside the ring.
const HALO_PX: u16 = 2;
/// Small icons in rows and card headers.
const ICON_PX: u16 = 14;
/// Width of one line-number column of the diff.
const LINE_NUMBER_PX: u16 = 30;
/// The context meter under the message field.
const METER_PX: u16 = 72;
/// The text caret drawn in the field.
const CARET_PX: u16 = 16;

fn icon(name: IconName, color: Hsla) -> Icon {
    Icon::new(name).size(px_rems(ICON_PX)).text_color(color)
}

/// A shortcut cap in Navak's roles.
fn kbd(t: &NavakTokens, label: &'static str) -> Kbd {
    Kbd::label(label)
        .bg(t.kbd.background)
        .border_1()
        .border_color(t.kbd.border)
        .text_color(t.text.tertiary)
        .rounded(t.radius.sm)
}

/// Monospaced text at caption size: paths and commands in card headers.
fn mono(t: &NavakTokens, text: &'static str, color: Hsla) -> gpui_kit::Div {
    div()
        .text_role(t.font.caption)
        .font_family(mono_font())
        .text_color(color)
        .truncate()
        .child(text)
}

fn caption(t: &NavakTokens, text: impl Into<SharedString>, color: Hsla) -> gpui_kit::Div {
    div()
        .flex_shrink_0()
        .text_role(t.font.caption)
        .tabular_figures()
        .text_color(color)
        .child(text.into())
}

// --- The session list -------------------------------------------------------

/// The window's own rows (`navak_app::sidebar::row`), with made-up content.
fn session_list(t: &NavakTokens, s: &SampleStrings) -> impl IntoElement {
    let [waiting_a, waiting_b, working, failed, asleep] = &s.rows;
    let row = |id: &'static str, status: SessionStatus, row: &SampleRow| {
        SessionRow::new(id, status, row.title)
            .agent(navak_core::model::AgentKind::Claude)
            .project(row.project)
            .preview(Some(row.preview.into()))
            .time(row.time)
    };
    let heading = |id: &'static str, status: SessionStatus, label: &'static str, count| {
        GroupHeading::new(id, HeadingKind::State(status), label, count)
    };
    v_flex()
        .w(px_rems(PANEL_PX))
        .flex_shrink_0()
        .px(t.space.sm)
        .pt(t.space.xs)
        .pb(t.space.md)
        .gap(t.space.xxs)
        .bg(t.surface.panel)
        .border_r_1()
        .border_color(t.border.hairline)
        .rounded_l(t.radius.lg)
        .child(heading("sample-group-wait", SessionStatus::Waiting, s.groups[0], 2))
        .child(row("sample-wait-a", SessionStatus::Waiting, waiting_a).badge(Some(2)))
        .child(row("sample-wait-b", SessionStatus::Waiting, waiting_b).badge(Some(1)))
        .child(heading("sample-group-work", SessionStatus::Working, s.groups[1], 1))
        .child(
            row("sample-work", SessionStatus::Working, working)
                .agent(navak_core::model::AgentKind::Codex)
                .selected(true),
        )
        .child(heading("sample-group-error", SessionStatus::Error, s.groups[2], 1))
        .child(row("sample-error", SessionStatus::Error, failed))
        .child(heading("sample-group-sleep", SessionStatus::Sleeping, s.groups[3], 1))
        .child(row("sample-sleep", SessionStatus::Sleeping, asleep).pinned(true))
}

// --- The journal rail ---------------------------------------------------------

/// What a node on the rail says about its step.
#[derive(Clone, Copy)]
enum Node {
    /// Answer text: a filled grey dot.
    Text,
    /// A tool step: an empty ring.
    Step,
    /// A finished step: a filled green dot.
    Done,
    /// A step that waits for the user: amber with a halo.
    Waiting,
}

fn node(t: &NavakTokens, kind: Node) -> AnyElement {
    let dot = |fill: Hsla| {
        div()
            .size(px_rems(NODE_PX + 2 * NODE_RING_PX))
            .rounded(t.radius.full)
            .border(px_rems(NODE_RING_PX))
            .border_color(t.surface.canvas)
            .bg(fill)
    };
    match kind {
        Node::Text => dot(t.journal.node).into_any_element(),
        Node::Done => dot(t.signal.success).into_any_element(),
        // The ring alone carries this one; inside it shows the canvas.
        Node::Step => div()
            .size(px_rems(NODE_PX + 2 * NODE_RING_PX))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .size(px_rems(NODE_PX))
                    .rounded(t.radius.full)
                    .border(t.stroke.rail)
                    .border_color(t.journal.node)
                    .bg(t.surface.canvas),
            )
            .into_any_element(),
        Node::Waiting => div()
            .size(px_rems(NODE_PX + 2 * (NODE_RING_PX + HALO_PX)))
            .p(px_rems(HALO_PX))
            .rounded(t.radius.full)
            .bg(t.attention.row)
            .child(dot(t.session.waiting.icon))
            .into_any_element(),
    }
}

/// One step on the rail: its node, centred on the line, beside the content.
/// `node_top` lines the node up with the content's first line.
fn step(t: &NavakTokens, kind: Node, node_top: Rems, content: impl IntoElement) -> impl IntoElement {
    h_flex()
        .items_start()
        .gap(t.space.sm)
        .child(
            div()
                .w(px_rems(RAIL_COLUMN_PX))
                .flex_shrink_0()
                .pt(node_top)
                .flex()
                .justify_center()
                .child(node(t, kind)),
        )
        .child(div().flex_1().min_w_0().child(content))
}

// --- Cards -----------------------------------------------------------------------

fn card(t: &NavakTokens) -> gpui_kit::Div {
    v_flex()
        .rounded(t.radius.lg)
        .bg(t.card.background)
        .border_1()
        .border_color(t.card.border)
}

fn card_row(t: &NavakTokens) -> gpui_kit::Div {
    h_flex()
        .h(px_rems(CARD_ROW_PX))
        .pl(t.space.sm)
        .pr(t.space.md)
        .gap(t.space.sm)
        .items_center()
        .text_role(t.font.body)
        .text_color(t.text.secondary)
}

fn verb(t: &NavakTokens, text: &'static str) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .text_role(t.font.strong)
        .text_color(t.text.primary)
        .child(text)
}

fn counts(t: &NavakTokens) -> impl IntoElement {
    h_flex()
        .flex_shrink_0()
        .gap(t.space.xs)
        .text_role(t.font.caption)
        .font_weight(t.font.strong.weight)
        .tabular_figures()
        .child(div().text_color(t.diff.added_text).child("+48"))
        .child(div().text_color(t.diff.removed_text).child("\u{2212}6"))
}

fn diff_line(t: &NavakTokens, text: &'static str, added: bool) -> impl IntoElement {
    let number = |shown: bool| {
        div()
            .w(px_rems(LINE_NUMBER_PX))
            .flex_shrink_0()
            .pr(t.space.sm)
            .flex()
            .justify_end()
            .text_color(t.text.tertiary)
            .when(shown, |cell| cell.child("39"))
    };
    h_flex()
        .text_role(t.font.caption)
        .font_family(mono_font())
        .line_height(t.font.code.line_height)
        .bg(if added { t.diff.added } else { t.diff.removed })
        .child(number(!added))
        .child(number(added))
        .child(div().text_color(t.text.primary).child(text))
}

fn tool_group(t: &NavakTokens, s: &SampleStrings) -> impl IntoElement {
    card(t)
        .child(
            card_row(t)
                .child(icon(IconName::ChevronRight, t.text.tertiary))
                .child(icon(IconName::File, t.text.secondary))
                .child(verb(t, s.read[0]))
                .child(mono(t, s.read[1], t.text.secondary).flex_1().min_w_0())
                .child(caption(t, s.read[2], t.text.tertiary)),
        )
        .child(
            card_row(t)
                .border_t_1()
                .border_color(t.card.border)
                .child(icon(IconName::ChevronDown, t.text.tertiary))
                .child(icon(IconName::FileText, t.text.secondary))
                .child(verb(t, s.edit[0]))
                .child(mono(t, s.edit[1], t.text.secondary).flex_1().min_w_0())
                .child(counts(t))
                .child(
                    Button::new("sample-open-diff")
                        .label(s.open_diff)
                        .with_size(Size::XSmall),
                ),
        )
        .child(
            v_flex()
                .py(t.space.xxs)
                .bg(t.card.inset)
                .border_t_1()
                .border_color(t.card.border)
                .rounded_b(t.radius.lg)
                .child(diff_line(t, s.diff_lines[0], false))
                .child(diff_line(t, s.diff_lines[1], true)),
        )
}

fn run_card(t: &NavakTokens, s: &SampleStrings) -> impl IntoElement {
    card(t)
        .child(
            card_row(t)
                .child(icon(IconName::ChevronDown, t.text.tertiary))
                .child(icon(IconName::SquareTerminal, t.text.secondary))
                .child(verb(t, s.run[0]))
                .child(mono(t, s.run[1], t.text.secondary).flex_1().min_w_0())
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .gap(t.space.xs)
                        .items_center()
                        .text_role(t.font.caption)
                        .font_weight(t.font.strong.weight)
                        .text_color(t.signal.success)
                        .child(icon(IconName::Check, t.signal.success))
                        .child(s.run[2]),
                )
                .child(caption(t, s.run[3], t.text.tertiary)),
        )
        .child(
            div()
                .px(t.space.md)
                .py(t.space.sm)
                .bg(t.card.inset)
                .border_t_1()
                .border_color(t.card.border)
                .rounded_b(t.radius.lg)
                .child(mono(t, s.run_output, t.text.secondary)),
        )
}

fn ask_card(t: &NavakTokens, s: &SampleStrings, cx: &App) -> impl IntoElement {
    // Amber is spent here: the main answer is the one filled button.
    let allow = ButtonCustomVariant::new(cx)
        .foreground(t.attention.on_solid)
        .hover(t.attention.solid_hover)
        .active(t.attention.solid_hover);
    v_flex()
        .rounded(t.radius.lg)
        .bg(t.attention.card)
        .border_1()
        .border_color(t.attention.border)
        .pb(t.space.md)
        .child(
            card_row(t)
                .pl(t.space.md)
                .child(icon(IconName::FolderOpen, t.session.waiting.icon))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_role(t.font.strong)
                        .text_color(t.text.primary)
                        .truncate()
                        .child(s.ask[0]),
                )
                .child(caption(t, s.ask[1], t.attention.text)),
        )
        .child(
            // Lined up with the question text: the same inset and an empty
            // slot where the header has its icon.
            h_flex()
                .pl(t.space.md)
                .pr(t.space.md)
                .gap(t.space.sm)
                .items_center()
                .child(div().w(px_rems(ICON_PX)).flex_shrink_0())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            mono(t, s.ask[2], t.text.secondary)
                                .px(t.space.xs)
                                .rounded(t.radius.sm)
                                .bg(t.kbd.background)
                                .max_w_full(),
                        ),
                )
                .child(
                    Button::new("sample-allow")
                        .custom(allow)
                        .bg(t.attention.solid)
                        .with_size(t.control)
                        .h(t.size.row)
                        .label(s.ask_buttons[0])
                        .child(
                            Kbd::label("Enter")
                                .bg(t.attention.solid_hover)
                                .text_color(t.attention.on_solid)
                                .rounded(t.radius.sm),
                        ),
                )
                .child(
                    Button::new("sample-allow-session")
                        .with_size(t.control)
                        .h(t.size.row)
                        .label(s.ask_buttons[1])
                        .child(kbd(t, "A")),
                )
                .child(
                    Button::new("sample-deny")
                        .ghost()
                        .with_size(t.control)
                        .h(t.size.row)
                        .label(s.ask_buttons[2])
                        .child(kbd(t, "Esc")),
                ),
        )
}

fn answer(t: &NavakTokens, s: &SampleStrings) -> impl IntoElement {
    v_flex()
        .child(
            div()
                .text_role(t.font.subtitle)
                .text_color(t.text.primary)
                .child(s.answer_heading),
        )
        .children(s.answer_points.iter().map(|point| {
            h_flex()
                .items_start()
                .gap(t.space.sm)
                .text_role(t.font.prose)
                .child(div().text_color(t.text.tertiary).child("•"))
                .child(div().flex_1().text_color(t.text.primary).child(*point))
        }))
}

fn turn(t: &NavakTokens, s: &SampleStrings, cx: &App) -> impl IntoElement {
    // Nodes sit level with the first line: the subtitle line, or the
    // middle of a 32 px card header.
    let card_top = px_rems((CARD_ROW_PX - NODE_PX - 2 * NODE_RING_PX) / 2);
    let text_top = px_rems(4);
    let halo_top = px_rems((CARD_ROW_PX - NODE_PX - 2 * (NODE_RING_PX + HALO_PX)) / 2);
    // Centred on the node column to within a quarter pixel.
    let rail_left = px_rems(RAIL_COLUMN_PX / 2 - 1);
    div()
        .relative()
        .child(
            // The rail runs behind the nodes; their canvas ring cuts it.
            div()
                .absolute()
                .top(t.space.xs)
                .bottom(t.space.xs)
                .left(rail_left)
                .w(t.stroke.rail)
                .bg(t.journal.line),
        )
        .child(
            v_flex()
                .gap(t.space.sm)
                .child(step(t, Node::Text, text_top, answer(t, s)))
                .child(step(t, Node::Step, card_top, tool_group(t, s)))
                .child(step(t, Node::Done, card_top, run_card(t, s)))
                .child(step(t, Node::Waiting, halo_top, ask_card(t, s, cx))),
        )
}

// --- The message field ------------------------------------------------------------

fn switch(id: &'static str, icon_name: Option<IconName>, label: String, t: &NavakTokens) -> impl IntoElement {
    let button = Button::new(id)
        .ghost()
        .with_size(t.control)
        .label(label)
        .dropdown_caret(true);
    match icon_name {
        Some(name) => button.icon(name),
        None => button,
    }
}

fn composer(t: &NavakTokens, s: &SampleStrings, cx: &App) -> impl IntoElement {
    let send = ButtonCustomVariant::new(cx)
        .foreground(t.surface.canvas)
        .hover(t.text.secondary)
        .active(t.text.secondary);
    let [cli, model, effort, mode, profile] = s.switches;
    v_flex()
        .rounded(t.radius.xl)
        .bg(t.surface.raised)
        .border_1()
        .border_color(t.card.border)
        .shadow(t.shadow.composer())
        .child(
            h_flex()
                .flex_wrap()
                .gap(t.space.sm)
                .items_center()
                .px(t.space.md)
                .pt(t.space.sm)
                .text_role(t.font.prose)
                .text_color(t.text.primary)
                .child(
                    h_flex()
                        .gap(t.space.xs)
                        .items_center()
                        .px(t.space.xs)
                        .rounded(t.radius.sm)
                        .bg(t.kbd.background)
                        .border_1()
                        .border_color(t.kbd.border)
                        .text_role(t.font.caption)
                        .child(icon(IconName::File, t.text.tertiary))
                        .child(s.attachment[0])
                        .child(caption(t, s.attachment[1], t.text.tertiary)),
                )
                .child(
                    h_flex()
                        .items_center()
                        .child(s.draft)
                        .child(
                            div()
                                .ml(px_rems(1))
                                .w(t.stroke.rail)
                                .h(px_rems(CARET_PX))
                                .bg(t.border.focus),
                        ),
                ),
        )
        .child(
            h_flex()
                .gap(t.space.xxs)
                .items_center()
                .px(t.space.xs)
                .py(t.space.xs)
                .child(switch("sample-cli", Some(IconName::Bot), cli.to_owned(), t))
                .child(switch("sample-model", None, format!("{model} · {effort}"), t))
                .child(switch("sample-mode", Some(IconName::Settings2), mode.to_owned(), t))
                .child(switch("sample-mcp", Some(IconName::Network), format!("{profile} · 6"), t))
                .child(div().flex_1())
                .child(
                    h_flex()
                        .gap(t.space.sm)
                        .items_center()
                        .mr(t.space.sm)
                        .child(caption(t, s.context[0], t.text.tertiary))
                        .child(
                            div()
                                .w(px_rems(METER_PX))
                                .h(px_rems(4))
                                .rounded(t.radius.full)
                                .bg(t.border.hairline)
                                .child(
                                    div()
                                        .h_full()
                                        .w(relative(0.62))
                                        .rounded(t.radius.full)
                                        .bg(t.session.working.icon),
                                ),
                        )
                        .child(caption(t, s.context[1], t.text.secondary)),
                )
                .child(
                    Button::new("sample-send")
                        .custom(send)
                        .bg(t.text.primary)
                        .with_size(t.control)
                        .icon(IconName::ArrowUp)
                        .tooltip(s.send),
                ),
        )
}

// --- Code and tool cards, drawn by the feed's own code ------------------------------

const SAMPLE_CODE: &str = "/// One card of the feed.\npub struct ToolCard {\n    summary: SharedString, // «Прочитан feed.rs»\n    output: Option<Truncated<40>>,\n}\n\nfn lines(text: &str) -> usize {\n    text.lines().count() + 1\n}\n";

const READ_OUTPUT: &str = "   120\u{2192}fn sync(&mut self, cx: &mut Context<Self>) {\n   121\u{2192}    let changes = self.model.take_changes();\n   122\u{2192}    if changes.is_empty() {\n   123\u{2192}        return; // nothing new\n   124\u{2192}    }\n   125\u{2192}    self.apply(&changes, 0x10);\n   126\u{2192}}\n";

/// One sample card: the call, its result, and whether it is open.
struct SampleCard {
    name: &'static str,
    input: Value,
    result: Option<(&'static str, bool)>,
    open: bool,
}

fn sample_cards() -> Vec<SampleCard> {
    vec![
        SampleCard {
            name: "Read",
            input: json!({ "file_path": "crates/navak-app/src/feed_view/mod.rs" }),
            result: Some((READ_OUTPUT, false)),
            open: true,
        },
        SampleCard {
            name: "Edit",
            input: json!({
                "file_path": "crates/navak-app/src/feed/tool_card.rs",
                "old_string": "h_flex().gap_2().child(self.name.clone())\n",
                "new_string": "h_flex().gap_2().child(self.summary.clone())\n    .child(self.time())\n",
            }),
            result: Some(("The file was updated.", false)),
            open: true,
        },
        SampleCard {
            name: "Bash",
            input: json!({ "command": "cargo test -p navak-app tool_card", "description": "Run the card tests" }),
            result: Some(("Exit code 101\ntest feed::tool_card::truncates ... FAILED\nerror: test failed", true)),
            open: true,
        },
        SampleCard {
            name: "Grep",
            input: json!({ "pattern": "remeasure_items" }),
            result: Some(("Found 3 files\nsrc/feed_view/mod.rs\nsrc/feed/mod.rs\ndocs/DECISIONS.md", false)),
            open: false,
        },
        SampleCard {
            name: "Task",
            input: json!({ "description": "Ревью диффа" }),
            result: Some(("Два замечания: нет теста на ровно 40 строк.", false)),
            open: false,
        },
        SampleCard {
            name: "WebFetch",
            input: json!({ "url": "https://docs.rs/syntect/5.3.0/syntect/" }),
            result: Some(("parse_line returns the scope operations of one line.", false)),
            open: false,
        },
        SampleCard {
            name: "mcp__github__get_issue",
            input: json!({ "owner": "navak", "issue_number": 42 }),
            result: None,
            open: false,
        },
    ]
}

/// A code block of an answer and a run of tool cards of every kind, open
/// and closed, a failure and one still working.
fn code_and_cards(ctx: &PageContext<'_>, cx: &mut App) -> impl IntoElement {
    let t = ctx.tokens;
    let s = &ctx.app_strings.feed;
    let block = code_view::render(
        t,
        s,
        &ctx.demo.code,
        Block {
            key: CodeKey {
                entry: EntryId::sample(1),
                at: 0,
            },
            lang: "rust".into(),
            label: Some("rust".into()),
            code: SAMPLE_CODE.into(),
            closed: true,
            first_line: None,
            header: true,
        },
        cx,
    );
    let cards = sample_cards();
    let mut column = v_flex();
    for (n, sample) in cards.iter().enumerate() {
        let result = sample.result.map(|(content, is_error)| ToolOutcome {
            content,
            is_error,
            truncated: None,
            images: &[],
        });
        let tool = ToolCard {
            id: "sample",
            name: Some(sample.name),
            kind: None,
            canonical: None,
            input: Some(&sample.input),
            partial_input: None,
            result,
            sub_steps: if sample.name == "Task" { 14 } else { 0 },
            streaming: false,
            duration_ms: Some(8_400),
        };
        let summary = tool.summary();
        let entry = EntryId::sample(10 + n as u32);
        let mut reads = tool_body::ReadCache::default();
        let read = reads.range(entry, 0, &tool);
        let extras = tool_body::header_extras(s, &summary, &tool, read);
        let running = tool.is_running();
        let mut frame = feed_row::card(t, sample.open).child(feed_row::card_header(
            t,
            s,
            &summary,
            sample.name,
            sample.open,
            running,
            tool.is_error(),
            extras,
        ));
        if sample.open {
            let file = reads.file(entry, 0, &tool);
            if let Some(body) = tool_body::body(
                t,
                s,
                &ctx.demo.code,
                &ctx.demo.diffs,
                entry,
                0,
                &summary,
                &tool,
                file,
                cx,
            ) {
                frame = frame.child(body);
            }
            if tool_body::shows_output(&summary, &tool, read)
                && let Some(result) = &tool.result
            {
                frame = frame.child(feed_row::output_body(t, s, result.content, result.is_error));
            }
        }
        column = column.child(frame);
    }
    let pictures = sample_pictures(&ctx.demo.media);
    let open: media::view::OpenImage = std::sync::Arc::new(|_, _, _| {});
    let thumbnails = media::view::thumbnails(t, s, &ctx.demo.media, 1, &pictures, 1., open);
    v_flex()
        .gap(t.space.sm)
        .child(block)
        .child(column)
        .children(thumbnails)
}

/// A picture of every state: shown, too large, gone, on the way. The first
/// is drawn in code and goes through the store as the feed's do.
fn sample_pictures(media: &MediaShared) -> Vec<ImageRef> {
    let picture = |id: &str, bytes: u64, width: u32, height: u32| ImageRef {
        id: id.to_owned(),
        media_type: "image/png".to_owned(),
        bytes,
        width: Some(width),
        height: Some(height),
    };
    let pictures = vec![
        picture("sample-ready", 48_000, 640, 400),
        picture("sample-large", 9_400_000, 6000, 4000),
        picture("sample-gone", 0, 800, 600),
        picture("sample-loading", 120_000, 300, 300),
    ];
    let mut store = media.lock();
    store.next_frame();
    if matches!(
        store.observe(&pictures[0], (320, 200)),
        media::Thumb::Loading
    ) && store.to_ask().is_some()
    {
        let ticket = store.arrived("sample-ready").thumb.map_or(0, |(_, t)| t);
        let gradient = image::RgbImage::from_fn(640, 400, |x, y| {
            image::Rgb([(x / 3) as u8, (y / 2) as u8, 160])
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        let encoded = image::DynamicImage::ImageRgb8(gradient)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .is_ok();
        let decoded = encoded
            .then(|| {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
            })
            .and_then(|data| media::decode_scaled(&data, 320, 200).ok());
        match decoded {
            Some(decoded) => {
                let size = decoded.bgra.len();
                match media::render_image(decoded) {
                    Some(image) => store.decoded("sample-ready", ticket, image, size),
                    None => store.failed("sample-ready", None, ImageFailure::Broken),
                }
            }
            None => store.failed("sample-ready", None, ImageFailure::Broken),
        }
    }
    if matches!(
        store.observe(&pictures[1], (320, 213)),
        media::Thumb::Loading
    ) && store.to_ask().is_some()
    {
        store.failed("sample-large", None, ImageFailure::TooLarge);
    }
    drop(store);
    pictures
}

fn render(ctx: &PageContext<'_>, _window: &mut Window, cx: &mut App) -> AnyElement {
    let t = ctx.tokens;
    let s = &ctx.strings.sample;
    v_flex()
        .gap(t.space.lg)
        .child(note(t, s.note))
        .child(
            h_flex()
                .id("sample-window")
                .items_stretch()
                .rounded(t.radius.lg)
                .border_1()
                .border_color(t.border.hairline)
                .child(session_list(t, s))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(t.space.lg)
                        .p(t.space.xl)
                        .bg(t.surface.canvas)
                        .rounded_r(t.radius.lg)
                        .child(turn(t, s, cx))
                        .child(code_and_cards(ctx, cx))
                        .child(composer(t, s, cx)),
                ),
        )
        .into_any_element()
}

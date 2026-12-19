//! The MCP tab of the right-hand panel: the servers as a list (virtualised),
//! the highlighted server's details with its actions, its journal when
//! opened, and the profiles.
//!
//! A state is told by a mark and a word, never by colour alone.

use std::ops::Range;

use gpui_kit::assets::IconName as Lucide;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, relative, uniform_list,
};
use navak_core::mcp::{CallOutcome, Policy, ServerName, ServerState};

use super::{Blocked, ListState, McpPanel, Outcome, ServerAction, ServerRow};
use crate::feed_view::ink::Ink;
use crate::i18n::{Strings, group_digits};
use crate::panel_frame as look;
use crate::requests::display::label;
use crate::side_panel::strings::PanelStrings;
use crate::side_panel::view::{
    CONFIRM_CONTEXT, ConfirmCancel, ConfirmChoose, ConfirmSwitch, SidePanelView, bytes, now_ms,
    reason,
};
use crate::switches::{LabelValue, Note, Switch};
use crate::theme::{NavakTokens, TextRoleStyle as _, mono_font, px_rems};
use crate::ui::half_px;

/// Server rows shown before the list scrolls.
const VISIBLE_SERVERS: usize = 8;

fn state_index(state: ServerState) -> usize {
    match state {
        ServerState::Stopped => 0,
        ServerState::Starting => 1,
        ServerState::Running => 2,
        ServerState::Backoff => 3,
        ServerState::Failed => 4,
    }
}

fn action_index(action: ServerAction) -> usize {
    match action {
        ServerAction::Restart => 0,
        ServerAction::Stop => 1,
        ServerAction::Release => 2,
    }
}

/// The state word of a row, with the back-off's countdown.
pub fn state_text(s: &PanelStrings, row: &ServerRow, now: i64) -> String {
    let word = s.states[state_index(row.status.state)];
    match McpPanel::countdown(row, now) {
        Some(left) => format!("{word}, {}", s.backoff_in.replace("{n}", &left.to_string())),
        None => word.to_owned(),
    }
}

fn policy_label(s: &PanelStrings, policy: Policy) -> &'static str {
    s.policies[match policy {
        Policy::Parallel => 0,
        Policy::Serial => 1,
        Policy::Exclusive => 2,
    }]
}

/// The selected server's complete policy, load, lease and counters.
pub fn detail_text(s: &PanelStrings, row: &ServerRow) -> String {
    let status = &row.status;
    let mut parts = vec![policy_label(s, status.policy).to_owned()];
    if let Some(tools) = status.tool_count {
        parts.push(s.tools.replace("{n}", &tools.to_string()));
    }
    if status.in_flight > 0 {
        parts.push(s.in_flight.replace("{n}", &status.in_flight.to_string()));
    }
    if status.queued > 0 {
        parts.push(s.queued.replace("{n}", &status.queued.to_string()));
    }
    if let Some(holder) = &status.lease_holder {
        parts.push(s.held_by.replace("{client}", &label(holder, NAME_BYTES)));
    }
    if let Some(calls) = status.calls {
        parts.push(
            s.calls
                .replace("{calls}", &calls.to_string())
                .replace("{errors}", &status.errors.unwrap_or(0).to_string()),
        );
    }
    if status.restarts > 0 {
        parts.push(s.restarts.replace("{n}", &status.restarts.to_string()));
    }
    parts.join(" · ")
}

/// What the action under way or the last one says, if anything.
pub fn action_text(s: &PanelStrings, row: &ServerRow, now: i64) -> Option<(String, bool)> {
    if let Some(running) = row.running {
        let seconds = ((now - running.since).max(0) / 1_000).to_string();
        return Some((
            s.running[action_index(running.action)].replace("{s}", &seconds),
            false,
        ));
    }
    Some(match row.outcome? {
        Outcome::Done(action) => (s.done[action_index(action)].to_owned(), false),
        Outcome::NotHeld => (s.not_held.to_owned(), false),
        Outcome::Failed(action, error) => (
            s.action_failed
                .replace("{action}", s.actions[action_index(action)])
                .replace("{reason}", reason(s, error)),
            true,
        ),
    })
}

/// Bytes of a name from the gateway (a tool, a client) shown at most.
const NAME_BYTES: usize = 256;

/// Bytes of a diagnostic from the engine shown at most.
const DIAGNOSTIC_BYTES: usize = 512;

/// The line saying why `mcp.toml` is not used. The engine's words may
/// quote the file, controls and all.
pub fn config_error_line(s: &PanelStrings, error: &str) -> String {
    s.mcp_config_error
        .replace("{error}", &label(error, DIAGNOSTIC_BYTES))
}

/// The line with a server's last failure, as a server wrote it.
pub fn last_error_line(s: &PanelStrings, error: &str) -> String {
    format!("{}: {}", s.last_error, label(error, DIAGNOSTIC_BYTES))
}

/// What a call of the journal was: its tool's name, as the server named
/// it, else its kind.
pub fn call_name(call: &navak_core::mcp::CallRecord) -> String {
    match &call.name {
        Some(name) => label(name, NAME_BYTES),
        None => format!("{:?}", call.kind).to_lowercase(),
    }
}

/// How a server's state is drawn: a mark (a dot or an icon) and the colour
/// of its word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateMark {
    /// A hollow ring: stopped.
    Ring,
    /// A filled dot: runs.
    Dot,
    /// A spinner: starting.
    Spinner,
    /// A circling arrow: waits to try again.
    Retry,
    /// A crossed circle: failed.
    Cross,
}

/// The mark of a server in `state`; a state is told by the mark and the
/// word together, never by colour alone.
pub fn state_mark(state: ServerState) -> StateMark {
    match state {
        ServerState::Stopped => StateMark::Ring,
        ServerState::Starting => StateMark::Spinner,
        ServerState::Running => StateMark::Dot,
        ServerState::Backoff => StateMark::Retry,
        ServerState::Failed => StateMark::Cross,
    }
}

fn state_color(ink: &Ink, state: ServerState) -> Hsla {
    match state {
        ServerState::Stopped => ink.faint,
        ServerState::Starting => ink.blue_text,
        ServerState::Running => ink.green,
        ServerState::Backoff => ink.amber,
        ServerState::Failed => ink.red,
    }
}

/// The colour of a state's word: quiet for a server that runs or is
/// stopped, the state's colour for one that needs a look.
fn word_color(ink: &Ink, state: ServerState) -> Hsla {
    match state {
        ServerState::Running => ink.text2,
        ServerState::Stopped => ink.muted,
        other => state_color(ink, other),
    }
}

fn mark_element(ink: &Ink, state: ServerState) -> AnyElement {
    let color = state_color(ink, state);
    let boxed = |inner: AnyElement| {
        div()
            .flex_none()
            .size(px_rems(14))
            .flex()
            .items_center()
            .justify_center()
            .child(inner)
            .into_any_element()
    };
    match state_mark(state) {
        StateMark::Dot => boxed(look::dot(color).into_any_element()),
        StateMark::Ring => boxed(
            div()
                .size(px_rems(8))
                .rounded_full()
                .border_1()
                .border_color(color)
                .into_any_element(),
        ),
        StateMark::Spinner => boxed(look::mark(IconName::LoaderCircle, color).into_any_element()),
        StateMark::Retry => boxed(look::mark(IconName::RefreshCw, color).into_any_element()),
        StateMark::Cross => boxed(look::mark(IconName::CircleX, color).into_any_element()),
    }
}

/// How the count of working servers is coloured: red when one failed,
/// amber when one waits to try again or is stopped, quiet when all work.
pub fn summary_level(servers: &[ServerRow]) -> Option<look::Tone> {
    if servers
        .iter()
        .any(|row| row.status.state == ServerState::Failed)
    {
        Some(look::Tone::Failure)
    } else if servers
        .iter()
        .any(|row| row.status.state != ServerState::Running)
    {
        Some(look::Tone::Attention)
    } else {
        None
    }
}

#[derive(Clone)]
struct Line {
    name: ServerName,
    state_kind: ServerState,
    state: SharedString,
    policy: Policy,
    tools: Option<u32>,
    in_flight: u32,
    queued: u32,
    errors: Option<u64>,
    memory: Option<SharedString>,
    selected: bool,
}

impl Line {
    fn figures(&self, strings: &Strings, ink: &Ink) -> gpui_kit::Div {
        let s = &strings.panels;
        let count = |icon, value: u32, pattern: &str, color| {
            let number = group_digits(u64::from(value));
            crate::ui::figure(icon, pattern.replace("{n}", &number), Some(number), color)
        };
        h_flex()
            .w_full()
            .min_w_0()
            .pl(px_rems(22))
            .gap(px_rems(11))
            .items_center()
            .overflow_hidden()
            .text_size(px_rems(12))
            .line_height(px_rems(18))
            .tabular_figures()
            .text_color(ink.muted)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(policy_label(s, self.policy)),
            )
            .children(
                self.tools
                    .map(|n| count(Lucide::Wrench, n, s.tools, ink.muted)),
            )
            .when(self.in_flight > 0, |line| {
                line.child(count(
                    Lucide::Activity,
                    self.in_flight,
                    s.in_flight,
                    ink.blue_text,
                ))
            })
            .when(self.queued > 0, |line| {
                line.child(count(Lucide::Hourglass, self.queued, s.queued, ink.amber))
            })
            .children(self.errors.filter(|n| *n > 0).map(|n| {
                crate::ui::figure(
                    Lucide::CircleAlert,
                    strings.feed.count(n, strings.tasks.errors),
                    Some(group_digits(n)),
                    ink.red,
                )
            }))
    }
}

fn tool_button(id: impl Into<ElementId>, mark: Lucide, label: impl Into<SharedString>) -> Button {
    let label = label.into();
    Button::new(id)
        .ghost()
        .small()
        .icon(Icon::new(mark).size(px_rems(15)))
        .accessibility_label(label.clone())
        .tooltip(label)
}

/// Height of a server's row: two lines.
const SERVER_ROW_PX: u16 = 50;

/// The tab's content.
pub fn render(
    this: &SidePanelView,
    t: &NavakTokens,
    cx: &mut Context<SidePanelView>,
) -> AnyElement {
    let s = &this.strings.panels;
    let keys = this.strings.panel_frame.mcp_keys;
    let model = &this.mcp;
    let ink = look::ink(t);
    let now = now_ms();
    let mut body = v_flex()
        .id("mcp-panel")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px_rems(10))
        .pt(px_rems(6))
        .pb(px_rems(12))
        .gap(px_rems(10));

    if let Some(error) = model.config_error() {
        body = body.child(look::notice(
            t,
            look::Tone::Attention,
            config_error_line(s, error),
        ));
    }
    body = body.children(super::form_view::held(this, t, cx));
    match super::form_view::form(this, t, cx) {
        Some(form) => body = body.child(form),
        None => body = body.children(super::form_view::refusal(this, t, cx)),
    }
    body = body.children(super::form_view::removal(this, t, cx));
    let frame = |body: gpui_kit::Stateful<gpui_kit::Div>| {
        v_flex()
            .flex_1()
            .min_h_0()
            .child(body)
            .child(look::hint_bar(t, keys))
            .into_any_element()
    };
    // An open form is the panel's one task: the list and the profiles come
    // back with Save or Cancel, and nothing half-shown peeks out under it.
    if model.form().is_some() {
        return frame(body);
    }
    if let Some(import) = super::import::render(this, t, cx) {
        return import;
    }
    if model.connectors_open() {
        return super::connectors::render(this, t, cx);
    }
    let can_edit = model.config().is_some() && !model.edit_unsupported();
    let add_server = can_edit.then(|| {
        let view = cx.entity();
        tool_button("mcp-add-server", Lucide::Plus, s.edit.add_server)
            .when(model.servers().is_empty(), |button| {
                button.outline().label(s.edit.add_server)
            })
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.mcp_new_server(window, cx));
            })
    });
    let import_button = model
        .can_open_import()
        .then(|| super::import::button(this, model.servers().is_empty(), cx));
    match model.list_state() {
        ListState::Unknown => {
            return frame(body.child(look::quiet(t, s.loading).px(px_rems(4))));
        }
        ListState::Failed(error) => {
            return frame(body.child(look::notice(
                t,
                look::Tone::Failure,
                s.mcp_list_failed.replace("{reason}", reason(s, error)),
            )));
        }
        ListState::Ready if model.servers().is_empty() => {
            return frame(
                body.child(look::notice(t, look::Tone::Note, s.mcp_empty))
                    .child(super::connectors::button(this, true, cx))
                    .child(
                        h_flex()
                            .gap(px_rems(8))
                            .children(import_button)
                            .children(add_server),
                    )
                    .child(profiles(this, t, cx)),
            );
        }
        ListState::Ready => {}
    }
    let mut heading = look::section(t, this.strings.panel_frame.mcp_servers).px(px_rems(4));
    if let Some((ok, total)) = model.summary() {
        let color = match summary_level(model.servers()) {
            Some(look::Tone::Failure) => ink.red,
            Some(look::Tone::Attention) => ink.amber,
            _ => ink.muted,
        };
        heading = heading.child(
            div()
                .flex_none()
                .font_weight(gpui_kit::FontWeight::NORMAL)
                .tabular_figures()
                .text_color(color)
                .child(
                    s.mcp_summary
                        .replace("{ok}", &ok.to_string())
                        .replace("{n}", &total.to_string()),
                ),
        );
    }
    body = body.child(
        heading
            .child(super::connectors::button(this, false, cx))
            .children(add_server)
            .children(import_button),
    );

    let selected = model.selected().cloned();
    let lines: Vec<Line> = model
        .servers()
        .iter()
        .map(|row| Line {
            name: row.status.name.clone(),
            state_kind: row.status.state,
            state: state_text(s, row, now).into(),
            policy: row.status.policy,
            tools: row.status.tool_count,
            in_flight: row.status.in_flight,
            queued: row.status.queued,
            errors: row.status.errors,
            memory: row.status.memory.map(|memory| {
                let judged = if memory.private_working_set_bytes > 0 {
                    memory.private_working_set_bytes
                } else {
                    memory.working_set_bytes
                };
                bytes(s, judged).into()
            }),
            selected: selected.as_ref() == Some(&row.status.name),
        })
        .collect();
    let count = lines.len();
    let row_h = px_rems(SERVER_ROW_PX);
    let tokens = *t;
    let view = cx.entity();
    let strings = this.strings;
    let list = uniform_list("mcp-servers", count, move |range: Range<usize>, _, _| {
        let ink = look::ink(&tokens);
        range
            .filter_map(|index| lines.get(index).cloned())
            .map(|line| {
                let pick = view.clone();
                let name = line.name.clone();
                let figures = line.figures(strings, &ink);
                let row = div().id(SharedString::from(format!(
                    "mcp-server-{}",
                    line.name.as_str()
                )));
                look::highlight(&tokens, row, line.selected, true)
                    .w_full()
                    .h(row_h)
                    .px(px_rems(10))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px_rems(1))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        pick.update(cx, |this, cx| this.select_server(&name, cx));
                    })
                    .child(
                        h_flex()
                            .gap(px_rems(8))
                            .items_center()
                            .child(mark_element(&ink, line.state_kind))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(relative(0.55))
                                    .truncate()
                                    .text_size(half_px(13.5))
                                    .line_height(px_rems(19))
                                    .font_weight(if line.selected {
                                        crate::theme::fonts::EMPHASIS
                                    } else {
                                        gpui_kit::FontWeight::NORMAL
                                    })
                                    .text_color(ink.text)
                                    .child(SharedString::from(line.name.as_str().to_owned())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px_rems(12))
                                    .line_height(px_rems(19))
                                    .font_weight(crate::theme::fonts::EMPHASIS)
                                    .text_color(word_color(&ink, line.state_kind))
                                    .child(line.state),
                            )
                            .children(line.memory.map(|memory| {
                                div()
                                    .flex_none()
                                    .text_size(px_rems(12))
                                    .line_height(px_rems(19))
                                    .tabular_figures()
                                    .text_color(ink.muted)
                                    .child(memory)
                            })),
                    )
                    .child(figures)
            })
            .collect()
    })
    .track_scroll(&this.mcp_scroll)
    .w_full()
    .h(row_h * (count.min(VISIBLE_SERVERS) as f32))
    // The body scrolls as a whole; its parts keep their height.
    .flex_shrink_0();
    body = body.child(list);
    if let Some(row) = selected.as_ref().and_then(|name| model.row(name)) {
        body = body.child(details(this, t, row, now, cx));
    }
    frame(body.child(profiles(this, t, cx)))
}

/// A framed block inside the panel: the side tone with a strong line.
fn block(t: &NavakTokens) -> gpui_kit::Div {
    let ink = look::ink(t);
    v_flex()
        .flex_shrink_0()
        .rounded(t.radius.lg)
        .border_1()
        .border_color(ink.line_strong)
        .px(px_rems(12))
        .py(px_rems(10))
        .gap(px_rems(8))
}

/// The highlighted server: its actions, what they did, its last failure,
/// its queue and, when opened, its journal.
fn details(
    this: &SidePanelView,
    t: &NavakTokens,
    row: &ServerRow,
    now: i64,
    cx: &mut Context<SidePanelView>,
) -> AnyElement {
    let s = &this.strings.panels;
    let ink = look::ink(t);
    let model = &this.mcp;
    let name = &row.status.name;
    let button = |action: ServerAction, id: &'static str, keys: &'static str| {
        let view = cx.entity();
        // The button acts on the server it is drawn for, not on whatever
        // is highlighted when the click is handled.
        let target = name.clone();
        let blocked = model.can(name, action).is_err();
        let stance = look::Stance {
            disabled: blocked,
            loading: row.running.is_some_and(|running| running.action == action),
            chosen: false,
        };
        look::action(
            t,
            id,
            s.actions[action_index(action)],
            Some(keys),
            look::ActionKind::Quiet,
            stance,
        )
        .when(!blocked, |b| {
            b.on_click(move |_, window, cx| {
                view.update(cx, |this, cx| {
                    this.press_server(&target, action, window, cx)
                });
            })
        })
    };
    let release = row.status.policy == Policy::Exclusive
        && model.can(name, ServerAction::Release) != Err(Blocked::NotExclusive);
    let mut card = block(t).child(look::quiet(t, detail_text(s, row))).child(
        h_flex()
            .gap(px_rems(8))
            .flex_wrap()
            .child(button(ServerAction::Restart, "mcp-restart", "R"))
            .child(button(ServerAction::Stop, "mcp-stop", "S"))
            .when(release, |actions| {
                actions.child(button(ServerAction::Release, "mcp-release", "L"))
            })
            .when(
                model.spec(name).is_some() && !model.edit_unsupported(),
                |actions| {
                    let edit_view = cx.entity();
                    let remove_view = cx.entity();
                    let edit_target = name.clone();
                    let remove_target = name.clone();
                    let busy = model.writing().is_some();
                    actions
                        .child(
                            tool_button(
                                "mcp-edit",
                                Lucide::SquarePen,
                                format!("{} · {name}", s.edit.edit),
                            )
                            .disabled(busy)
                            .when(!busy, |b| {
                                b.on_click(move |_, window, cx| {
                                    edit_view.update(cx, |this, cx| {
                                        this.mcp_edit_server(&edit_target, window, cx)
                                    });
                                })
                            }),
                        )
                        .child(
                            look::action(
                                t,
                                "mcp-remove",
                                s.edit.remove,
                                None,
                                look::ActionKind::Danger,
                                look::Stance::enabled(!busy),
                            )
                            .when(!busy, |b| {
                                b.on_click(move |_, _, cx| {
                                    let removal =
                                        super::edit::Removal::Server(remove_target.clone());
                                    remove_view.update(cx, |this, cx| {
                                        let ask = this.mcp.remove(removal);
                                        if let Some(ask) = ask {
                                            cx.emit(crate::side_panel::view::PanelCommand(ask));
                                        }
                                        cx.notify();
                                    });
                                })
                            }),
                        )
                },
            ),
    );
    if let Some((server, action)) = model.confirming()
        && server == name
    {
        card = card.child(confirm(this, t, row, action, cx));
    }
    if let Some((text, bad)) = action_text(s, row, now) {
        card = card.child(look::quiet(t, text).when(bad, |c| c.text_color(ink.red)));
    }
    if let Some(error) = &row.status.last_error {
        card = card.child(
            h_flex()
                .gap(px_rems(8))
                .items_start()
                .child(
                    div()
                        .pt(px_rems(2))
                        .child(look::mark(IconName::CircleX, ink.red)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(half_px(12.5))
                        .line_height(px_rems(18))
                        .text_color(ink.red)
                        .child(last_error_line(s, error)),
                ),
        );
    }
    if let Some(pid) = row.status.pid {
        card = card.child(look::quiet(t, format!("pid {pid}")).tabular_figures());
    }
    if !row.status.queue.is_empty() {
        card = card.child(look::section(t, s.queue_heading).h(px_rems(22)));
        for waiting in row.status.queue.iter().take(10) {
            let seconds = ((now - waiting.since).max(0) / 1_000).to_string();
            card = card.child(look::quiet(
                t,
                s.queue_entry
                    .replace("{client}", &label(&waiting.client, NAME_BYTES))
                    .replace("{s}", &seconds),
            ));
        }
    }
    let journal = model.journal();
    if journal.server.as_ref() == Some(name) {
        card = card.child(
            v_flex()
                .gap(px_rems(2))
                .pt(px_rems(4))
                .border_t_1()
                .border_color(ink.line)
                .child(
                    look::section(t, s.journal.replace("{server}", name.as_str())).h(px_rems(26)),
                ),
        );
        if journal.failed {
            card = card.child(look::quiet(t, s.journal_failed).text_color(ink.red));
        } else if journal.reading.is_some() && journal.calls.is_empty() {
            card = card.child(look::quiet(t, s.loading));
        } else if journal.calls.is_empty() {
            card = card.child(look::quiet(t, s.journal_empty));
        }
        let mut calls = v_flex();
        for call in &journal.calls {
            let outcome = s.outcomes[match call.outcome {
                CallOutcome::Ok => 0,
                CallOutcome::ToolError => 1,
                CallOutcome::Timeout => 2,
                CallOutcome::Cancelled => 3,
                CallOutcome::Rejected => 4,
                CallOutcome::UpstreamFailure => 5,
            }];
            let bad = !matches!(call.outcome, CallOutcome::Ok | CallOutcome::Cancelled);
            let what = call_name(call);
            calls = calls.child(
                h_flex()
                    .h(px_rems(24))
                    .gap(px_rems(10))
                    .items_center()
                    .text_size(half_px(12.5))
                    .line_height(px_rems(19))
                    .tabular_figures()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px_rems(12))
                            .text_color(ink.text2)
                            .child(what),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px_rems(12))
                            .text_color(ink.muted)
                            .child(format!("{} ms", call.duration_ms)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px_rems(12))
                            .text_color(if bad { ink.red } else { ink.muted })
                            .child(outcome),
                    ),
            );
        }
        card = card.child(calls);
    }
    card.into_any_element()
}

/// The heading of the confirmation of `action` on a busy server.
pub fn confirm_title(s: &PanelStrings, action: ServerAction, server: &ServerName) -> String {
    s.mcp_confirm_title
        .replace("{action}", s.actions[action_index(action)])
        .replace("{server}", server.as_str())
}

/// A confirmation's frame: a faint red plate with a red line, as the
/// permission card is amber, so the one destructive question stands out.
pub(crate) fn confirm_frame(t: &NavakTokens) -> gpui_kit::Div {
    let ink = look::ink(t);
    v_flex()
        .gap(px_rems(10))
        .p(px_rems(12))
        .rounded(t.radius.row)
        .bg(ink.red_fill())
        .border_1()
        .border_color(ink.red.alpha(if ink.dark { 0.5 } else { 0.55 }))
}

/// The confirmation of a stop or restart that interrupts calls under way:
/// names the server, says how many calls, focus on "Cancel" first.
fn confirm(
    this: &SidePanelView,
    t: &NavakTokens,
    row: &ServerRow,
    action: ServerAction,
    cx: &mut Context<SidePanelView>,
) -> AnyElement {
    let s = &this.strings.panels;
    let ink = look::ink(t);
    let title = confirm_title(s, action, &row.status.name);
    let on_act = this.confirm_on_kill;
    let cancel_view = cx.entity();
    let act_view = cx.entity();
    confirm_frame(t)
        .id("mcp-confirm")
        .key_context(CONFIRM_CONTEXT)
        .track_focus(&this.confirm_focus)
        .on_action(cx.listener(|this, _: &ConfirmSwitch, _, cx| {
            this.confirm_on_kill = !this.confirm_on_kill;
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &ConfirmChoose, window, cx| {
            let act = this.confirm_on_kill;
            this.confirm_choose(act, window, cx);
        }))
        .on_action(cx.listener(|this, _: &ConfirmCancel, window, cx| {
            this.confirm_choose(false, window, cx);
        }))
        .aria_label(SharedString::from(title.clone()))
        .child(
            div()
                .text_size(px_rems(14))
                .line_height(px_rems(20))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(ink.text)
                .child(title),
        )
        .child(
            div()
                .text_size(half_px(12.5))
                .line_height(px_rems(18))
                .text_color(ink.text2)
                .child(
                    s.mcp_confirm_body
                        .replace("{n}", &row.status.in_flight.to_string()),
                ),
        )
        .child(
            h_flex()
                .gap(px_rems(8))
                .justify_end()
                .child(
                    look::action(
                        t,
                        "mcp-confirm-cancel",
                        s.kill_cancel,
                        None,
                        look::ActionKind::Quiet,
                        look::Stance {
                            chosen: !on_act,
                            ..look::Stance::default()
                        },
                    )
                    .on_click(move |_, window, cx| {
                        cancel_view.update(cx, |this, cx| this.confirm_choose(false, window, cx));
                    }),
                )
                .child(
                    look::action(
                        t,
                        "mcp-confirm-act",
                        s.actions[action_index(action)],
                        None,
                        look::ActionKind::Danger,
                        look::Stance {
                            chosen: on_act,
                            ..look::Stance::default()
                        },
                    )
                    .on_click(move |_, window, cx| {
                        act_view.update(cx, |this, cx| this.confirm_choose(true, window, cx));
                    }),
                ),
        )
        .child(look::key_row(
            t,
            look::pairs(this.strings.panel_frame.confirm_keys),
        ))
        .into_any_element()
}

/// The profiles, read only, and the open session's.
fn profiles(this: &SidePanelView, t: &NavakTokens, cx: &mut Context<SidePanelView>) -> AnyElement {
    let s = &this.strings.panels;
    let ink = look::ink(t);
    let Some(list) = this.mcp.profiles() else {
        return div().into_any_element();
    };
    let switches = this.switches.read(cx).model();
    let session = switches.session().cloned();
    let mut current_profile = None;
    let session_line = switches.session().map(|id| {
        let label = switches.label(Switch::Mcp);
        let name = match label.value {
            LabelValue::Profile(Some(name)) => name,
            _ => list.default_profile.clone(),
        };
        current_profile = Some(
            this.mcp
                .session_view(id)
                .map(|view| view.profile.clone())
                .unwrap_or_else(|| name.clone()),
        );
        let on_wake = label.note == Some(Note::OnWake)
            || this.mcp.session_apply(id) == Some(navak_ipc::McpApply::NextStart);
        let next_turn = this.mcp.session_apply(id) == Some(navak_ipc::McpApply::NextTurn);
        let mut text = s.session_profile.replace("{profile}", &name);
        if on_wake {
            text = format!("{text} · {}", s.profile_on_wake);
        } else if next_turn {
            text = format!("{text} · {}", s.edit.next_turn);
        }
        look::quiet(t, text)
            .px(px_rems(4))
            .pb(px_rems(4))
            .text_color(if on_wake || next_turn {
                ink.amber
            } else {
                ink.text2
            })
    });
    let editable = this.mcp.config().is_some()
        && !this.mcp.edit_unsupported()
        && this.mcp.form().is_none()
        && this.mcp.writing().is_none();
    let in_file: Vec<String> = this
        .mcp
        .config()
        .map(|config| config.profiles.iter().map(|p| p.name.clone()).collect())
        .unwrap_or_default();
    let new_profile = editable.then(|| {
        let view = cx.entity();
        tool_button("mcp-new-profile", Lucide::Plus, s.edit.new_profile)
            .when(list.profiles.is_empty(), |button| {
                button.outline().label(s.edit.new_profile)
            })
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.mcp_new_profile(window, cx));
            })
    });
    let profile_actions = |name: &str, cx: &mut Context<SidePanelView>| {
        let mut row = h_flex().gap(px_rems(6)).flex_wrap().pt(px_rems(4));
        if !editable {
            return row;
        }
        if let Some(session) = session.clone()
            && current_profile.as_deref() != Some(name)
        {
            let view = cx.entity();
            let profile = name.to_owned();
            row = row.child(
                look::action(
                    t,
                    SharedString::from(format!("mcp-use-{name}")),
                    s.edit.use_profile,
                    None,
                    look::ActionKind::Quiet,
                    look::Stance::default(),
                )
                .on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| {
                        if let Some(ask) = this.mcp.use_profile(&session, &profile) {
                            cx.emit(crate::side_panel::view::PanelCommand(ask));
                        }
                        cx.notify();
                    });
                }),
            );
        }
        if in_file.iter().any(|known| known == name) {
            let edit_view = cx.entity();
            let remove_view = cx.entity();
            let edit_name = name.to_owned();
            let remove_name = name.to_owned();
            row = row
                .child(
                    tool_button(
                        SharedString::from(format!("mcp-edit-profile-{name}")),
                        Lucide::SquarePen,
                        format!("{} · {name}", s.edit.edit),
                    )
                    .on_click(move |_, window, cx| {
                        edit_view
                            .update(cx, |this, cx| this.mcp_edit_profile(&edit_name, window, cx));
                    }),
                )
                .child(
                    look::action(
                        t,
                        SharedString::from(format!("mcp-remove-profile-{name}")),
                        s.edit.remove,
                        None,
                        look::ActionKind::Danger,
                        look::Stance::default(),
                    )
                    .on_click(move |_, _, cx| {
                        let removal = super::edit::Removal::Profile(remove_name.clone());
                        remove_view.update(cx, |this, cx| {
                            if let Some(ask) = this.mcp.remove(removal) {
                                cx.emit(crate::side_panel::view::PanelCommand(ask));
                            }
                            cx.notify();
                        });
                    }),
                );
        }
        row
    };
    let actions: Vec<_> = list
        .profiles
        .iter()
        .map(|profile| profile_actions(&profile.name, cx))
        .collect();
    let rows = list.profiles.iter().zip(actions).map(|(profile, actions)| {
        let servers = if profile.servers.is_empty() {
            s.profile_no_servers.to_owned()
        } else {
            profile
                .servers
                .iter()
                .map(ServerName::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let default = profile.name == list.default_profile;
        v_flex()
            .px(px_rems(4))
            .py(px_rems(4))
            .child(
                h_flex()
                    .gap(px_rems(8))
                    .items_center()
                    .child(
                        div()
                            .text_size(px_rems(13))
                            .line_height(px_rems(19))
                            .text_color(ink.text)
                            .child(profile.name.clone()),
                    )
                    .when(default, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .px(px_rems(6))
                                .h(px_rems(17))
                                .rounded(t.radius.sm)
                                .border_1()
                                .border_color(ink.line_strong)
                                .text_size(half_px(10.5))
                                .line_height(px_rems(15))
                                .text_color(ink.muted)
                                .child(s.profile_default),
                        )
                    }),
            )
            .child(look::quiet(t, servers))
            .child(actions)
    });
    let sidebar = this.sidebar.read(cx);
    let codex = codex_lines(s, this.mcp.codex_unmanaged(), |id| {
        sidebar.summary_of(id).map(|summary| summary.title.clone())
    });
    v_flex()
        .flex_shrink_0()
        .child(
            look::section(t, s.profiles)
                .px(px_rems(4))
                .children(new_profile),
        )
        .children(session_line)
        .children(rows)
        .child(
            look::section(t, s.codex_heading)
                .px(px_rems(4))
                .mt(px_rems(6)),
        )
        .children(
            codex
                .into_iter()
                .map(|line| look::quiet(t, line).px(px_rems(4)).pb(px_rems(4))),
        )
        .into_any_element()
}

/// The lines of the Codex block: how Codex gets the profile's servers,
/// then each live Codex session with servers of Codex's own settings
/// (`title_of` names a session the list knows; else its id).
pub fn codex_lines(
    s: &PanelStrings,
    unmanaged: &[navak_ipc::CodexUnmanagedServers],
    title_of: impl Fn(&navak_core::model::SessionId) -> Option<String>,
) -> Vec<String> {
    let mut lines = vec![s.codex_gateway.to_owned()];
    let own: Vec<String> = unmanaged
        .iter()
        .filter(|entry| entry.servers > 0)
        .map(|entry| {
            let title =
                title_of(&entry.session_id).unwrap_or_else(|| entry.session_id.as_str().to_owned());
            s.codex_unmanaged
                .replace("{title}", &title)
                .replace("{n}", &entry.servers.to_string())
        })
        .collect();
    if own.is_empty() {
        lines.push(s.codex_none.to_owned());
    } else {
        lines.extend(own);
    }
    lines
}

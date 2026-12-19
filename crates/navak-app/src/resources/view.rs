//! The resources tab of the right-hand panel: totals and the engine against
//! its budget, a table "group → processes" (virtualised), the highlighted
//! session's actions, and the kill confirmation.
//!
//! The confirmation names the session, says what is lost (a running turn, a
//! question waiting for an answer) and holds focus on "Cancel" first:
//! `Enter` right after `Delete` cancels.

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::{IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    uniform_list,
};
use navak_core::model::{KillOutcome, SessionId, SessionState};

use super::{
    ActOutcome, ENGINE_BUDGET_BYTES, Entry, Freshness, Group, Line, SessionAct, SortKey,
    process_memory,
};
use crate::panel_frame as look;
use crate::requests::display::label;
use crate::side_panel::strings::PanelStrings;
use crate::side_panel::view::{
    CONFIRM_CONTEXT, ConfirmCancel, ConfirmChoose, ConfirmSwitch, SidePanelView, bytes, now_ms,
    reason,
};
use crate::theme::{NavakTokens, TextRoleStyle as _, mono_font, px_rems};
use crate::ui::half_px;

/// Widths of the number columns.
const MEMORY_COLUMN_PX: u16 = 72;
/// Wide enough for a share of several cores (`1200.0%`); the rest goes to
/// the name.
const CPU_COLUMN_PX: u16 = 56;
const COUNT_COLUMN_PX: u16 = 40;
/// Height of a table row.
const ROW_PX: u16 = 28;

/// What the table needs to know of a session from the rest of the window.
#[derive(Clone, Debug, Default)]
pub struct SessionFacts {
    /// Its title.
    pub title: Option<String>,
    /// It is running a turn.
    pub in_turn: bool,
    /// Its agent waits for an answer.
    pub asks: bool,
}

fn facts(this: &SidePanelView, session: &SessionId, cx: &Context<SidePanelView>) -> SessionFacts {
    let summary = this.sidebar.read(cx).summary_of(session);
    SessionFacts {
        title: summary.map(|summary| summary.title.clone()),
        in_turn: summary.is_some_and(|summary| {
            matches!(summary.state, SessionState::Active | SessionState::Waking)
        }),
        asks: this.requests.read(cx).model().count(session) > 0,
    }
}

/// Bytes of a session title or a process name the panel shows at most.
const NAME_BYTES: usize = 256;

/// A session's title as the panel shows it: an imported or generated title
/// may carry controls that would reorder the words around it.
fn shown_title(session: &SessionId, title: Option<&str>) -> String {
    label(title.unwrap_or(&session.0), NAME_BYTES)
}

/// The heading of the kill confirmation for `session`, titled `title`.
pub fn kill_title(s: &PanelStrings, session: &SessionId, title: Option<&str>) -> String {
    s.kill_title
        .replace("{title}", &shown_title(session, title))
}

/// A process's line in an opened group: its image name and id. The name
/// is the system's and may carry controls that would move the id.
pub fn process_line(info: &navak_core::model::ProcessInfo) -> String {
    format!("{} · {}", label(&info.name, NAME_BYTES), info.pid)
}

/// The name of a group.
pub fn group_name(s: &PanelStrings, group: &Group, title: Option<&str>) -> String {
    match group {
        Group::Session(id) => shown_title(id, title),
        Group::Mcp(server) => s.res_mcp.replace("{name}", server.as_str()),
        Group::Engine => s.res_engine.to_owned(),
    }
}

/// A share of one core, `12.5%`.
pub fn cpu_text(permille: Option<u32>) -> String {
    permille.map_or_else(
        || "–".to_owned(),
        |permille| format!("{}.{}%", permille / 10, permille % 10),
    )
}

/// How full the engine's bar is: its memory against its budget, at most
/// full; and whether it is over.
pub fn engine_fill(memory: u64, budget: u64) -> (f32, bool) {
    if budget == 0 {
        return (1., memory > 0);
    }
    (
        (memory as f64 / budget as f64).min(1.) as f32,
        memory > budget,
    )
}

fn sort_index(key: SortKey) -> usize {
    match key {
        SortKey::Memory => 0,
        SortKey::Cpu => 1,
        SortKey::Processes => 2,
    }
}

#[derive(Clone)]
struct Cell {
    group: Group,
    name: SharedString,
    depth: u8,
    memory: SharedString,
    cpu: SharedString,
    count: SharedString,
    is_group: bool,
    open: Option<bool>,
    selected: bool,
    attention: bool,
    /// The process of a process line.
    pid: Option<u32>,
}

/// The tab's content.
pub fn render(
    this: &SidePanelView,
    t: &NavakTokens,
    window: &mut Window,
    cx: &mut Context<SidePanelView>,
) -> AnyElement {
    let _ = window;
    let s = &this.strings.panels;
    let look_s = &this.strings.panel_frame;
    let ink = look::ink(t);
    let model = &this.resources;
    let now = now_ms();
    let mut head = v_flex()
        .flex_shrink_0()
        .gap(px_rems(6))
        .px(px_rems(14))
        .pt(px_rems(10))
        .pb(px_rems(4));
    match model.freshness(now) {
        Freshness::Loading => head = head.child(look::quiet(t, s.loading)),
        Freshness::Fresh => {}
        Freshness::Stale { age_secs, error } => {
            let text = match (error, age_secs) {
                (Some(error), _) => s.res_stale_error.replace("{reason}", reason(s, error)),
                (None, Some(age)) => s.res_stale.replace("{s}", &age.to_string()),
                (None, None) => s.loading.to_owned(),
            };
            head = head.child(look::notice(t, look::Tone::Attention, text));
        }
    }
    let sort_view = cx.entity();
    let sort = look::action(
        t,
        "resources-sort",
        s.res_sort_label
            .replace("{key}", s.res_sort[sort_index(model.sort())]),
        Some("O"),
        look::ActionKind::Quiet,
        look::Stance::default(),
    )
    .on_click(move |_, _, cx| sort_view.update(cx, |this, cx| this.sort(cx)));
    if model.entries().is_empty() {
        head = head.child(h_flex().justify_end().child(sort));
    } else {
        let total = model.total();
        let judged = if total.private_working_set_bytes > 0 {
            total.private_working_set_bytes
        } else {
            total.working_set_bytes
        };
        head = head.child(
            h_flex()
                .gap(px_rems(10))
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(half_px(13.5))
                        .line_height(px_rems(19))
                        .font_weight(crate::theme::fonts::EMPHASIS)
                        .tabular_figures()
                        .text_color(ink.text)
                        .child(
                            s.res_total
                                .replace("{memory}", &bytes(s, judged))
                                .replace("{n}", &total.processes.to_string()),
                        ),
                )
                .child(sort),
        );
        if let Some(engine) = model.entries().iter().find(|e| e.group == Group::Engine) {
            let (share, over) = engine_fill(engine.memory(), ENGINE_BUDGET_BYTES);
            let mut text = s
                .res_engine_budget
                .replace("{memory}", &bytes(s, engine.memory()))
                .replace("{budget}", &bytes(s, ENGINE_BUDGET_BYTES));
            if over {
                text = format!("{text} · {}", s.res_over_budget);
            }
            head = head.child(
                v_flex()
                    .gap(px_rems(5))
                    .child(look::quiet(t, text).tabular_figures().text_color(if over {
                        ink.red
                    } else {
                        ink.text2
                    }))
                    .child(crate::ui::progress(
                        t,
                        share,
                        4,
                        if over { ink.red } else { ink.text.alpha(0.7) },
                    )),
            );
        }
        if let (Some(took), Some(system)) = (model.took_us(), model.system_processes()) {
            head = head.child(
                crate::side_panel::view::caption(
                    t,
                    s.res_cost
                        .replace("{ms}", &format!("{:.1}", took as f64 / 1_000.0))
                        .replace("{n}", &system.to_string()),
                )
                .tabular_figures(),
            );
        }
    }

    // The facts of every session are read once per render, not per row.
    let mut known: std::collections::HashMap<SessionId, SessionFacts> =
        std::collections::HashMap::new();
    for entry in model.entries() {
        if let Group::Session(id) = &entry.group {
            known.insert(id.clone(), facts(this, id, cx));
        }
    }
    let selected = model.selected().cloned();
    let cells: Rc<Vec<Cell>> = Rc::new(
        model
            .lines()
            .iter()
            .filter_map(|line| cell(s, model.entries(), *line, &known, selected.as_ref(), model))
            .collect(),
    );
    let count = cells.len();
    let tokens = *t;
    let view = cx.entity();
    let rows = cells;
    let table = uniform_list(
        "resources-lines",
        count,
        move |range: Range<usize>, _, _| {
            let ink = look::ink(&tokens);
            range
                .filter_map(|index| rows.get(index).cloned().map(|cell| (index, cell)))
                .map(|(index, cell)| {
                    let pick = view.clone();
                    let pick_process = view.clone();
                    let group = cell.group.clone();
                    let process_group = cell.group.clone();
                    let pid = cell.pid;
                    let toggle = cell.is_group;
                    let indent = if cell.is_group {
                        0
                    } else {
                        u16::from(cell.depth) * 12 + 20
                    };
                    let row = h_flex().id(("resources-line", index));
                    look::highlight(&tokens, row, cell.selected, true)
                        .w_full()
                        .h(px_rems(ROW_PX))
                        .px(px_rems(6))
                        .gap(px_rems(6))
                        .items_center()
                        .when(toggle, |row| {
                            row.cursor_pointer().on_click(move |event, _, cx| {
                                let twice = event.click_count() > 1;
                                pick.update(cx, |this, cx| {
                                    this.select_group(&group, cx);
                                    if twice {
                                        this.expand(None, cx);
                                    }
                                });
                            })
                        })
                        .when_some(pid, |row, pid| {
                            row.cursor_pointer().on_click(move |_, _, cx| {
                                pick_process.update(cx, |this, cx| {
                                    this.select_process(&process_group, pid, cx);
                                });
                            })
                        })
                        .child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .pl(px_rems(indent))
                                .gap(px_rems(6))
                                .items_center()
                                .children(cell.open.map(|open| {
                                    look::mark(
                                        if open {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        },
                                        ink.faint,
                                    )
                                }))
                                .when(cell.attention, |row| {
                                    row.child(look::mark(IconName::CircleAlert, ink.amber))
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .when(cell.is_group, |name| {
                                            name.text_size(px_rems(13))
                                                .line_height(px_rems(19))
                                                .text_color(ink.text)
                                        })
                                        .when(!cell.is_group, |name| {
                                            name.font_family(mono_font())
                                                .text_size(px_rems(12))
                                                .line_height(px_rems(19))
                                                .text_color(ink.text2)
                                        })
                                        .child(cell.name),
                                ),
                        )
                        .child(number(
                            MEMORY_COLUMN_PX,
                            cell.memory,
                            if cell.is_group { ink.text2 } else { ink.muted },
                        ))
                        .child(number(
                            CPU_COLUMN_PX,
                            cell.cpu,
                            if cell.is_group { ink.text2 } else { ink.muted },
                        ))
                        .child(number(COUNT_COLUMN_PX, cell.count, ink.muted))
                })
                .collect()
        },
    )
    .track_scroll(&this.resources_scroll)
    .w_full()
    .flex_1()
    .min_h_0();

    let column = |width: u16, text: &'static str| {
        div()
            .w(px_rems(width))
            .flex_shrink_0()
            .flex()
            .justify_end()
            .child(text)
    };
    let columns = h_flex()
        .flex_shrink_0()
        .mx(px_rems(8))
        .px(px_rems(7))
        .gap(px_rems(6))
        .h(px_rems(28))
        .items_center()
        .border_b_1()
        .border_color(ink.line)
        .text_size(px_rems(12))
        .line_height(px_rems(19))
        .font_weight(crate::theme::fonts::EMPHASIS)
        .text_color(ink.muted)
        .child(div().flex_1().child(s.res_columns[0]))
        .child(column(MEMORY_COLUMN_PX, s.res_columns[1]))
        .child(column(CPU_COLUMN_PX, s.res_columns[2]))
        .child(column(COUNT_COLUMN_PX, s.res_columns[3]));

    let has_sessions = model
        .entries()
        .iter()
        .any(|entry| matches!(entry.group, Group::Session(_)));
    let middle: AnyElement = if model.entries().is_empty() {
        div().flex_1().into_any_element()
    } else {
        v_flex()
            .flex_1()
            .min_h_0()
            .child(columns)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .px(px_rems(8))
                    .pt(px_rems(4))
                    .child(table),
            )
            .when(!has_sessions, |list| {
                list.child(look::quiet(t, s.res_empty).px(px_rems(14)).py(px_rems(6)))
            })
            .into_any_element()
    };

    let process_shown = model.selected_process().cloned();
    let footer = match (
        model.confirming_process().cloned(),
        process_shown,
        model.confirming().cloned(),
        selected,
    ) {
        (Some(target), ..) => confirm_process(this, t, &target, cx),
        (None, Some(info), None, Some(group)) => process_actions(this, t, &group, &info, cx),
        (None, _, Some(session), _) => confirm(
            this,
            t,
            &session,
            known.get(&session).cloned().unwrap_or_default(),
            cx,
        ),
        (None, _, None, Some(Group::Session(session))) => actions(
            this,
            t,
            &session,
            known.get(&session).cloned().unwrap_or_default(),
            cx,
        ),
        _ => div().into_any_element(),
    };

    v_flex()
        .flex_1()
        .min_h_0()
        .gap(px_rems(8))
        .child(head)
        .child(middle)
        .child(div().flex_shrink_0().px(px_rems(10)).child(footer))
        .child(look::hint_bar(t, look_s.res_keys))
        .into_any_element()
}

fn number(width: u16, text: SharedString, color: Hsla) -> impl IntoElement {
    div()
        .w(px_rems(width))
        .flex_shrink_0()
        .flex()
        .justify_end()
        .text_size(px_rems(12))
        .line_height(px_rems(19))
        .tabular_figures()
        .text_color(color)
        .child(text)
}

fn cell(
    s: &PanelStrings,
    entries: &[Entry],
    line: Line,
    known: &std::collections::HashMap<SessionId, SessionFacts>,
    selected: Option<&Group>,
    model: &super::ResourcesPanel,
) -> Option<Cell> {
    match line {
        Line::Group(index) => {
            let entry = entries.get(index)?;
            let facts = match &entry.group {
                Group::Session(id) => known.get(id).cloned().unwrap_or_default(),
                _ => SessionFacts::default(),
            };
            Some(Cell {
                group: entry.group.clone(),
                name: group_name(s, &entry.group, facts.title.as_deref()).into(),
                depth: 0,
                memory: bytes(s, entry.memory()).into(),
                cpu: cpu_text(entry.cpu_permille).into(),
                count: entry.totals.processes.to_string().into(),
                is_group: true,
                open: Some(model.is_expanded(&entry.group)),
                selected: selected == Some(&entry.group) && model.selected_process().is_none(),
                attention: facts.asks,
                pid: None,
            })
        }
        Line::Process { entry, process } => {
            let entry = entries.get(entry)?;
            let (info, depth) = entry.processes.get(process)?;
            Some(Cell {
                group: entry.group.clone(),
                name: process_line(info).into(),
                depth: *depth,
                memory: bytes(s, process_memory(info)).into(),
                // The same unit as the group's line: a share of one core,
                // never the process's lifetime seconds.
                cpu: cpu_text(entry.process_permille.get(process).copied().flatten()).into(),
                count: SharedString::default(),
                is_group: false,
                open: None,
                selected: selected == Some(&entry.group)
                    && model
                        .selected_process()
                        .is_some_and(|shown| shown.pid == info.pid),
                attention: false,
                pid: Some(info.pid),
            })
        }
    }
}

/// A framed block under the table: the side tone with a strong line.
fn block(t: &NavakTokens) -> gpui_kit::Div {
    let ink = look::ink(t);
    v_flex()
        .rounded(t.radius.lg)
        .border_1()
        .border_color(ink.line_strong)
        .px(px_rems(12))
        .py(px_rems(10))
        .gap(px_rems(8))
}

/// The highlighted session's actions and what the last one did.
fn actions(
    this: &SidePanelView,
    t: &NavakTokens,
    session: &SessionId,
    facts: SessionFacts,
    cx: &mut Context<SidePanelView>,
) -> AnyElement {
    let s = &this.strings.panels;
    let ink = look::ink(t);
    let model = &this.resources;
    let running = model.running(session);
    let free = model.can(session);
    let sleep_view = cx.entity();
    let kill_view = cx.entity();
    // Each button acts on the session it is drawn for, not on whatever is
    // highlighted when the click is handled.
    let sleep_target = session.clone();
    let kill_target = session.clone();
    let mut card = block(t).child(
        v_flex()
            .child(look::quiet(t, this.strings.panel_frame.res_session))
            .child(
                div()
                    .truncate()
                    .text_size(half_px(13.5))
                    .line_height(px_rems(19))
                    .font_weight(crate::theme::fonts::EMPHASIS)
                    .text_color(ink.text)
                    .child(shown_title(session, facts.title.as_deref())),
            ),
    );
    if facts.asks {
        card = card.child(
            h_flex()
                .gap(px_rems(6))
                .items_center()
                .child(look::mark(IconName::CircleAlert, ink.amber))
                .child(look::quiet(t, s.res_waiting).text_color(ink.amber)),
        );
    }
    card = card.child(
        h_flex()
            .gap(px_rems(8))
            .flex_wrap()
            .child(
                look::action(
                    t,
                    "resources-sleep",
                    s.res_actions[0],
                    Some("Z"),
                    look::ActionKind::Quiet,
                    look::Stance {
                        disabled: !free,
                        loading: running == Some(SessionAct::Sleep),
                        chosen: false,
                    },
                )
                .when(free, |b| {
                    b.on_click(move |_, _, cx| {
                        sleep_view.update(cx, |this, cx| this.press_sleep(&sleep_target, cx));
                    })
                }),
            )
            .child(
                look::action(
                    t,
                    "resources-kill",
                    s.res_actions[1],
                    Some("Del"),
                    look::ActionKind::Danger,
                    look::Stance {
                        disabled: !free,
                        loading: running == Some(SessionAct::Kill),
                        chosen: false,
                    },
                )
                .when(free, |b| {
                    b.on_click(move |_, window, cx| {
                        kill_view.update(cx, |this, cx| this.press_kill(&kill_target, window, cx));
                    })
                }),
            ),
    );
    let note = match (running, model.outcome(session)) {
        (Some(SessionAct::Sleep), _) => Some((s.res_running[0].to_owned(), false)),
        (Some(SessionAct::Kill), _) => Some((s.res_running[1].to_owned(), false)),
        (None, Some(ActOutcome::Slept)) => Some((s.res_slept.to_owned(), false)),
        (None, Some(ActOutcome::Killed(killed))) => Some((
            s.res_killed[match killed {
                KillOutcome::Killed => 0,
                KillOutcome::NotRunning => 1,
                KillOutcome::StartCancelled => 2,
            }]
            .to_owned(),
            false,
        )),
        (None, Some(ActOutcome::Failed(act, error))) => Some((
            format!(
                "{}: {}",
                s.res_actions[match act {
                    SessionAct::Sleep => 0,
                    SessionAct::Kill => 1,
                }]
                .trim_end_matches('…'),
                reason(s, error)
            ),
            true,
        )),
        (None, None) => None,
    };
    if let Some((text, bad)) = note {
        card = card.child(look::quiet(t, text).text_color(if bad { ink.red } else { ink.text2 }));
    }
    // A process of this session ended (or not): its line is gone by now.
    if let Some((target, outcome)) = model.process_outcome()
        && &target.session == session
    {
        let (text, bad) = process_note(s, target, outcome);
        card = card.child(look::quiet(t, text).text_color(if bad { ink.red } else { ink.text2 }));
    }
    card.into_any_element()
}

/// What came of ending `target`, and whether it went wrong.
pub fn process_note(
    s: &PanelStrings,
    target: &super::ProcessTarget,
    outcome: &super::ProcessOutcome,
) -> (String, bool) {
    use super::ProcessOutcome as O;
    let p = &s.process;
    match outcome {
        O::Ended => (p.done.replace("{pid}", &target.pid.to_string()), false),
        O::Gone => (p.gone.to_owned(), false),
        O::Conflict(message) if message.is_empty() => (p.reused.to_owned(), true),
        O::Conflict(message) => (format!("{} · {message}", p.reused), true),
        O::EngineItself => (p.engine_itself.to_owned(), true),
        O::Unsupported => (p.unsupported.to_owned(), true),
        O::Failed(error) => (p.failed.replace("{reason}", reason(s, *error)), true),
    }
}

/// The highlighted process: its name and id, and "End process" for a
/// process of a session.
fn process_actions(
    this: &SidePanelView,
    t: &NavakTokens,
    group: &Group,
    info: &navak_core::model::ProcessInfo,
    cx: &mut Context<SidePanelView>,
) -> AnyElement {
    let s = &this.strings.panels;
    let ink = look::ink(t);
    let model = &this.resources;
    let mut card = block(t).child(
        v_flex().child(look::quiet(t, s.process.heading)).child(
            div()
                .truncate()
                .font_family(mono_font())
                .text_size(px_rems(13))
                .line_height(px_rems(19))
                .font_weight(crate::theme::fonts::EMPHASIS)
                .text_color(ink.text)
                .child(process_line(info)),
        ),
    );
    let Group::Session(session) = group else {
        return card
            .child(look::quiet(t, s.process.not_session).text_color(ink.text2))
            .into_any_element();
    };
    let free = model.can_end_process();
    let running = model
        .process_running()
        .is_some_and(|target| target.pid == info.pid);
    let view = cx.entity();
    let target = session.clone();
    let pid = info.pid;
    card = card.child(
        h_flex().gap(px_rems(8)).flex_wrap().child(
            look::action(
                t,
                "resources-end-process",
                s.process.end,
                Some("Del"),
                look::ActionKind::Danger,
                look::Stance {
                    disabled: !free,
                    loading: running,
                    chosen: false,
                },
            )
            .when(free, |b| {
                b.on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| {
                        this.press_kill_process(&target, pid, window, cx);
                    });
                })
            }),
        ),
    );
    if running {
        card = card.child(look::quiet(t, s.process.running).text_color(ink.text2));
    } else if let Some((done, outcome)) = model.process_outcome()
        && done.pid == info.pid
    {
        let (text, bad) = process_note(s, done, outcome);
        card = card.child(look::quiet(t, text).text_color(if bad { ink.red } else { ink.text2 }));
    }
    card.into_any_element()
}

/// The title of the confirmation to end `target`.
pub fn process_title(s: &PanelStrings, target: &super::ProcessTarget) -> String {
    s.process
        .confirm_title
        .replace("{name}", &label(&target.name, NAME_BYTES))
        .replace("{pid}", &target.pid.to_string())
}

/// The confirmation to end one process: names it, focus on "Cancel" first.
fn confirm_process(
    this: &SidePanelView,
    t: &NavakTokens,
    target: &super::ProcessTarget,
    cx: &mut Context<SidePanelView>,
) -> AnyElement {
    let s = &this.strings.panels;
    let ink = look::ink(t);
    let title = process_title(s, target);
    let on_kill = this.confirm_on_kill;
    let cancel_view = cx.entity();
    let kill_view = cx.entity();
    crate::mcp_panel::view::confirm_frame(t)
        .id("process-confirm")
        .key_context(CONFIRM_CONTEXT)
        .track_focus(&this.confirm_focus)
        .on_action(cx.listener(|this, _: &ConfirmSwitch, _, cx| {
            this.confirm_on_kill = !this.confirm_on_kill;
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &ConfirmChoose, window, cx| {
            let kill = this.confirm_on_kill;
            this.confirm_choose(kill, window, cx);
        }))
        .on_action(cx.listener(|this, _: &ConfirmCancel, window, cx| {
            this.confirm_choose(false, window, cx);
        }))
        .aria_label(SharedString::from(title.clone()))
        .child(
            div()
                .text_size(px_rems(14))
                .line_height(px_rems(20))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ink.text)
                .child(title),
        )
        .child(
            div()
                .text_size(half_px(12.5))
                .line_height(px_rems(18))
                .text_color(ink.text2)
                .child(s.process.confirm_body),
        )
        .child(
            h_flex()
                .gap(px_rems(8))
                .justify_end()
                .child(
                    look::action(
                        t,
                        "process-cancel",
                        s.kill_cancel,
                        None,
                        look::ActionKind::Quiet,
                        look::Stance {
                            chosen: !on_kill,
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
                        "process-confirm-button",
                        s.process.confirm,
                        None,
                        look::ActionKind::Danger,
                        look::Stance {
                            chosen: on_kill,
                            ..look::Stance::default()
                        },
                    )
                    .on_click(move |_, window, cx| {
                        kill_view.update(cx, |this, cx| this.confirm_choose(true, window, cx));
                    }),
                ),
        )
        .child(look::key_row(
            t,
            look::pairs(this.strings.panel_frame.confirm_keys),
        ))
        .into_any_element()
}

/// The kill confirmation: names the session, says what is lost, focus on
/// "Cancel" first.
fn confirm(
    this: &SidePanelView,
    t: &NavakTokens,
    session: &SessionId,
    facts: SessionFacts,
    cx: &mut Context<SidePanelView>,
) -> AnyElement {
    let s = &this.strings.panels;
    let ink = look::ink(t);
    let title = kill_title(s, session, facts.title.as_deref());
    let on_kill = this.confirm_on_kill;
    let cancel_view = cx.entity();
    let kill_view = cx.entity();
    let warn = |text: &'static str, color: Hsla| {
        h_flex()
            .gap(px_rems(8))
            .items_start()
            .child(
                div()
                    .pt(px_rems(2))
                    .child(look::mark(IconName::TriangleAlert, color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(half_px(12.5))
                    .line_height(px_rems(18))
                    .text_color(color)
                    .child(text),
            )
    };
    crate::mcp_panel::view::confirm_frame(t)
        .id("kill-confirm")
        .key_context(CONFIRM_CONTEXT)
        .track_focus(&this.confirm_focus)
        .on_action(cx.listener(|this, _: &ConfirmSwitch, _, cx| {
            this.confirm_on_kill = !this.confirm_on_kill;
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &ConfirmChoose, window, cx| {
            let kill = this.confirm_on_kill;
            this.confirm_choose(kill, window, cx);
        }))
        .on_action(cx.listener(|this, _: &ConfirmCancel, window, cx| {
            this.confirm_choose(false, window, cx);
        }))
        .aria_label(SharedString::from(title.clone()))
        .child(
            div()
                .text_size(px_rems(14))
                .line_height(px_rems(20))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ink.text)
                .child(title),
        )
        .child(
            div()
                .text_size(half_px(12.5))
                .line_height(px_rems(18))
                .text_color(ink.text2)
                .child(s.kill_body),
        )
        .when(facts.in_turn, |card| card.child(warn(s.kill_turn, ink.red)))
        .when(facts.asks, |card| {
            card.child(warn(s.kill_request, ink.amber))
        })
        .child(
            h_flex()
                .gap(px_rems(8))
                .justify_end()
                .child(
                    look::action(
                        t,
                        "kill-cancel",
                        s.kill_cancel,
                        None,
                        look::ActionKind::Quiet,
                        look::Stance {
                            chosen: !on_kill,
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
                        "kill-confirm-button",
                        s.kill_confirm,
                        None,
                        look::ActionKind::Danger,
                        look::Stance {
                            chosen: on_kill,
                            ..look::Stance::default()
                        },
                    )
                    .on_click(move |_, window, cx| {
                        kill_view.update(cx, |this, cx| this.confirm_choose(true, window, cx));
                    }),
                ),
        )
        .child(look::key_row(
            t,
            look::pairs(this.strings.panel_frame.confirm_keys),
        ))
        .into_any_element()
}

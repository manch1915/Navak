//! The command palette (`Ctrl+K`) and the keys screen (`Ctrl+/`): overlays
//! over the main window.
//!
//! The palette is the library's `Command` with its own filtering turned
//! off: what it lists comes from [`crate::commands::model::rank`], computed
//! on the background executor for every query, so a keystroke's handler
//! only starts the work (the latest query wins). The window builds the
//! corpus when it opens the palette ([`PaletteView::open`]): the commands
//! the situation allows and the sessions the panel shows.
//!
//! Choosing an entry closes the palette and gives focus back to where it
//! was *before* the window runs it ([`PaletteRun`]): an action then goes
//! through `FocusHandle::dispatch_action` on the node it belongs to, as its
//! key would. Each row's key hint is read from the real key map for that
//! node. `Esc` clears the query, then closes and gives focus back.

pub mod keys;
pub mod lists;
pub(crate) mod plugins;
pub mod probe;

use std::sync::Arc;
use std::time::Instant;

// Named apart from `std::process::Command`: the spawn guard test looks for
// that one's constructor.
use gpui_kit::component::command::{
    Command as CommandPalette, CommandGroup, CommandItem, CommandState,
};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, FontWeight,
    HighlightStyle, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render,
    SharedString, Styled as _, StyledText, Task, Window, div,
};

use crate::commands::model::{Choice, Corpus, Entry, Ranked, SectionKind, rank};
use crate::commands::usage::{self, Usage};
use crate::commands::{PALETTE_CONTEXT, Situation, spec_of, text_of};
use crate::i18n::Strings;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};
use lists::{Drawn, Lists};

/// The palette's width.
const WIDTH_PX: u16 = 640;
/// The list's height before it scrolls.
const LIST_PX: u16 = 440;
/// Room above the palette.
const TOP_PX: u16 = 88;
/// The widest a row's detail grows (a project, a folder's path).
const DETAIL_PX: u16 = 240;
/// Height of a row's content.
const ROW_PX: u16 = 22;
/// Width of a row's leading mark.
const LEAD_PX: u16 = 20;
/// Height of the "nothing matches" place.
const EMPTY_PX: u16 = 200;

/// An entry was chosen. Focus is already back on `focus`, the element
/// that had it before the palette opened; the window runs the choice.
#[derive(Clone, Debug)]
pub struct PaletteRun {
    /// What was chosen.
    pub choice: Choice,
    /// Where focus was before the palette opened.
    pub focus: Option<FocusHandle>,
}

impl EventEmitter<PaletteRun> for PaletteView {}

/// Timings of the palette, for the check.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// The longest a query handler took, in microseconds.
    pub handler_max_us: u64,
    /// How long the last ranking took on the background executor.
    pub rank_us: u64,
    /// How many rankings were applied.
    pub ranks: u64,
}

/// The palette and the keys screen.
pub struct PaletteView {
    strings: &'static Strings,
    command: Entity<CommandState>,
    /// The palette's frame: its field is inside.
    frame_focus: FocusHandle,
    open: bool,
    return_focus: Option<FocusHandle>,
    lists: Lists,
    extensions: plugins::Discovery,
    generation: u64,
    ranking: Option<Task<()>>,
    usage: Arc<Usage>,
    usage_path: Option<std::path::PathBuf>,
    usage_read: bool,
    stats: Stats,
    keys: keys::KeysScreen,
    /// The choice made last, for the check.
    last_run: Option<Choice>,
    /// What the open palette lists when it is not the command palette:
    /// its tag and the field's placeholder (a new session's agents, then
    /// its folders).
    picker: Option<(&'static str, SharedString)>,
    runs: u64,
    probe: Option<probe::PaletteProbe>,
    _subscriptions: Vec<gpui_kit::Subscription>,
}

impl PaletteView {
    /// A closed palette.
    pub fn new(strings: &'static Strings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let command = cx.new(|cx| CommandState::new(window, cx));
        let usage_path = navak_core::paths::Paths::from_env()
            .ok()
            .map(|paths| usage::path_in(paths.data_dir()));
        let frame_focus = cx.focus_handle();
        let keys_focus = cx.focus_handle();
        // Focus taken elsewhere (`F6`, a click on the window) closes the
        // overlay without moving focus back: it went where it was sent.
        let subscriptions = vec![
            cx.on_focus_out(&frame_focus, window, |this, _, _, cx| {
                if this.open {
                    this.open = false;
                    this.extensions.reset();
                    this.ranking = None;
                    this.lists.close();
                    this.return_focus = None;
                    cx.notify();
                }
            }),
            cx.on_focus_out(&keys_focus, window, |this, _, _, cx| {
                if this.keys.is_open() {
                    this.keys.close();
                    cx.notify();
                }
            }),
        ];
        Self {
            strings,
            command,
            frame_focus,
            open: false,
            return_focus: None,
            lists: Lists::default(),
            extensions: plugins::Discovery::default(),
            generation: 0,
            ranking: None,
            usage: Arc::default(),
            usage_path,
            usage_read: false,
            stats: Stats::default(),
            keys: keys::KeysScreen::new(keys_focus),
            last_run: None,
            picker: None,
            runs: 0,
            probe: None,
            _subscriptions: subscriptions,
        }
    }

    /// Arms the check (`--palette-act=…`).
    pub fn arm(&mut self, probe: Option<probe::PaletteProbe>) {
        self.probe = probe;
    }

    /// The armed check.
    pub fn probe(&self) -> Option<&probe::PaletteProbe> {
        self.probe.as_ref()
    }

    /// Whether the palette shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the keys screen shows.
    pub fn keys_open(&self) -> bool {
        self.keys.is_open()
    }

    /// What the palette lists now.
    pub fn ranked(&self) -> &Ranked {
        self.lists.ranked()
    }

    /// The entries it lists from.
    pub fn corpus(&self) -> &Corpus {
        self.lists.corpus()
    }

    /// Its timings.
    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// The last choice made and how many were made.
    pub fn last_run(&self) -> (Option<&Choice>, u64) {
        (self.last_run.as_ref(), self.runs)
    }

    /// The query typed.
    pub fn query(&self, cx: &App) -> SharedString {
        self.command.read(cx).query(cx)
    }

    /// Whether the palette's field or the keys screen holds focus.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        (self.open && self.frame_focus.contains_focused(window, cx)) || self.keys.is_focused(window)
    }

    /// What the open palette lists, when it is a list of its own: the tag
    /// [`Self::open_picker`] got.
    pub fn picker(&self) -> Option<&'static str> {
        self.open.then_some(self.picker.as_ref()?.0)
    }

    /// Opens over the window with a list of its own (`corpus` of agents or
    /// folders), tagged `tag`, the field saying `placeholder`.
    pub fn open_picker(
        &mut self,
        corpus: Corpus,
        tag: &'static str,
        placeholder: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open(corpus, window, cx);
        self.picker = Some((tag, placeholder));
    }

    /// The open list's entries changed (an agent's availability came):
    /// the same query is ranked again over them.
    pub fn refresh(&mut self, corpus: Corpus, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.lists.replace(corpus);
        let query = self.query(cx).to_string();
        self.schedule(&query, window, cx);
        cx.notify();
    }

    /// Opens over the window with `corpus`, remembering where focus is.
    pub fn open(&mut self, corpus: Corpus, window: &mut Window, cx: &mut Context<Self>) {
        self.extensions.reset();
        self.picker = None;
        if self.keys.is_open() {
            // The keys screen gives way; focus goes back where it was
            // before it, which is where the palette returns it too.
            let back = self.keys.close();
            self.return_focus = back;
        } else if !self.open {
            self.return_focus = window.focused(cx);
        }
        self.open = true;
        self.lists.open(corpus);
        self.read_usage(cx);
        self.command.update(cx, |state, cx| {
            state.set_query("", window, cx);
            state.set_loading(true, window, cx);
            state.focus(window, cx);
        });
        self.schedule("", window, cx);
        cx.notify();
    }

    /// Closes and gives focus back to where it was.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.open = false;
        self.extensions.reset();
        self.ranking = None;
        self.lists.close();
        if let Some(focus) = self.return_focus.take() {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Types `query` as if typed (the check).
    pub fn set_query(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let query = query.to_owned();
        self.command
            .update(cx, |state, cx| state.set_query(query.clone(), window, cx));
        // `set_query` calls the query callback only from a render's model:
        // ranking here keeps the check independent of that.
        self.schedule(&query, window, cx);
    }

    /// Reads the usage file once, in the background.
    fn read_usage(&mut self, cx: &mut Context<Self>) {
        if self.usage_read {
            return;
        }
        self.usage_read = true;
        let Some(path) = self.usage_path.clone() else {
            return;
        };
        let read = cx.background_spawn(async move { Usage::read(&path) });
        cx.spawn(async move |this, cx| {
            let file = read.await;
            let _ = this.update(cx, |this, _| {
                Arc::make_mut(&mut this.usage).merge(file);
            });
        })
        .detach();
    }

    /// Starts ranking `query`; the latest query wins. Returns at once.
    fn schedule(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let started = Instant::now();
        self.generation += 1;
        let generation = self.generation;
        let corpus = self.lists.corpus_handle();
        let usage = self.usage.clone();
        let query = query.to_owned();
        let now = now_ms();
        let work = cx.background_spawn(async move {
            let started = Instant::now();
            let ranked = rank(&corpus, &query, &usage, now);
            (ranked, started.elapsed())
        });
        self.ranking = Some(cx.spawn_in(window, async move |this, cx| {
            let (ranked, took) = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation || !this.open {
                    return;
                }
                this.lists.set_ranked(ranked);
                this.stats.rank_us = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
                this.stats.ranks += 1;
                this.command
                    .update(cx, |state, cx| state.set_loading(false, window, cx));
                cx.notify();
            });
        }));
        let spent = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.stats.handler_max_us = self.stats.handler_max_us.max(spent);
    }

    /// Runs the entry at `section`, `row` of the list as it is now.
    pub fn confirm(
        &mut self,
        section: usize,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(choice) = self.lists.choice(section, row) {
            self.run(choice, window, cx);
        }
    }

    /// Runs the entry at `section`, `row` of the list as `drawn` showed it.
    fn confirm_drawn(
        &mut self,
        drawn: &Drawn,
        section: usize,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open
            && let Some(choice) = self.lists.pressed(drawn, section, row)
        {
            self.run(choice, window, cx);
        }
    }

    /// Runs `choice`: counts its use, closes, and asks the window. An
    /// inert entry (listed with the reason it cannot be chosen) leaves the
    /// palette as it is.
    pub fn run(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(choice, Choice::Plugin { .. })
            && (!self.open || !self.corpus().entries.iter().any(|e| e.choice == choice))
        {
            return;
        }
        let inert = self
            .lists
            .corpus()
            .entries
            .iter()
            .any(|entry| entry.choice == choice && entry.inert);
        if inert {
            return;
        }
        if choice.counted() {
            Arc::make_mut(&mut self.usage).record(choice.usage_key(), now_ms());
            self.save_usage(cx);
        }
        let focus = self.return_focus.clone();
        self.close(window, cx);
        self.last_run = Some(choice.clone());
        self.runs += 1;
        cx.emit(PaletteRun { choice, focus });
    }

    fn save_usage(&self, cx: &mut Context<Self>) {
        let Some(path) = self.usage_path.clone() else {
            return;
        };
        let usage = self.usage.clone();
        cx.background_spawn(async move {
            if let Err(error) = usage.write(&path) {
                tracing::warn!(%error, "cannot write the palette's usage");
            }
        })
        .detach();
    }

    /// Shows the keys screen, or closes it.
    pub fn toggle_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.keys.is_open() {
            self.close_keys(window, cx);
            return;
        }
        let back = if self.open {
            self.open = false;
            self.extensions.reset();
            self.ranking = None;
            self.lists.close();
            self.return_focus.take()
        } else {
            window.focused(cx)
        };
        self.keys.open(self.strings, back, window, cx);
        cx.notify();
    }

    /// Closes the keys screen and gives focus back.
    pub fn close_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.keys.close() {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn render_palette(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = *cx.tokens();
        let s = &self.strings.palette;
        let focus = self.return_focus.clone();
        let drawn = self.lists.drawn();
        let corpus = self.lists.corpus();
        let groups: Vec<CommandGroup> = self
            .lists
            .ranked()
            .sections
            .iter()
            .map(|section| {
                let heading = match section.kind {
                    SectionKind::Recent => s.recent,
                    SectionKind::Sessions => s.sessions,
                    SectionKind::Commands(group) => s.groups[group.index()],
                    SectionKind::Agents => self.strings.agents.heading_agents,
                    SectionKind::Folders => self.strings.agents.heading_folders,
                };
                CommandGroup::new()
                    .label(heading)
                    .items(section.hits.iter().filter_map(|hit| {
                        let entry = corpus.entries.get(hit.entry)?.clone();
                        let highlights = hit.highlights.clone();
                        let focus = focus.clone();
                        let label = if matches!(entry.choice, Choice::Plugin { .. }) {
                            format!("{} · {}", entry.title, entry.detail)
                        } else {
                            entry.title.clone()
                        };
                        Some(CommandItem::new().label(label).child(move |window, _| {
                            row(&tokens, &entry, &highlights, focus.as_ref(), window)
                        }))
                    }))
            })
            .collect();
        let this = cx.entity().downgrade();
        let on_query = this.clone();
        let on_confirm = this.clone();
        let on_cancel = this.clone();
        let palette = CommandPalette::new(&self.command)
            .filterable(false)
            .bordered(false)
            .large()
            .max_h(px_rems(LIST_PX))
            .placeholder(
                self.picker
                    .as_ref()
                    .map_or_else(|| SharedString::from(s.placeholder), |(_, p)| p.clone()),
            )
            .empty({
                let (empty, hint) = (s.empty, s.empty_hint);
                move |_, _, _| {
                    div().h(px_rems(EMPTY_PX)).child(crate::ui::empty_state(
                        &tokens,
                        IconName::Search,
                        empty,
                        hint,
                    ))
                }
            })
            .footer({
                let footer = s.footer;
                move |_, _, _| crate::panel_frame::key_bar(&tokens, footer, &[])
            })
            .on_query(move |query, window, cx| {
                let query = query.to_owned();
                let _ = on_query.update(cx, |this, cx| this.schedule(&query, window, cx));
            })
            .on_confirm(move |path, window, cx| {
                let _ = on_confirm.update(cx, |this, cx| {
                    this.confirm_drawn(&drawn, path.section, path.row, window, cx);
                });
            })
            .on_cancel(move |window, cx| {
                // Deferred: the library's own dispatch still holds the
                // palette's state.
                let this = on_cancel.clone();
                window.defer(cx, move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.close(window, cx));
                });
            })
            .groups_from(groups);
        let close = this;
        div()
            .id("palette-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .pt(px_rems(TOP_PX))
            // A quiet veil keeps the palette in front of a busy window.
            .bg(gpui_kit::hsla(
                0.,
                0.,
                0.,
                if tokens.is_dark() { 0.35 } else { 0.12 },
            ))
            .occlude()
            // A press outside closes it, as `Esc` does.
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                let _ = close.update(cx, |this, cx| this.close(window, cx));
            })
            .child(
                v_flex()
                    .id("palette")
                    .key_context(PALETTE_CONTEXT)
                    .track_focus(&self.frame_focus)
                    .w(px_rems(WIDTH_PX))
                    .max_w(gpui_kit::relative(0.9))
                    .overflow_hidden()
                    .rounded(tokens.radius.card)
                    .bg(tokens.card.background)
                    .border_1()
                    .border_color(tokens.border.strong)
                    .shadow(palette_shadow(&tokens))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(palette),
            )
            .into_any_element()
    }
}

/// The palette floats over everything: a deeper shadow than the cards in
/// the light theme, and a soft dark halo in the dark one.
fn palette_shadow(t: &NavakTokens) -> Vec<gpui_kit::BoxShadow> {
    let (near, far) = if t.is_dark() {
        (0.5, 0.6)
    } else {
        (0.06, 0.14)
    };
    vec![
        gpui_kit::BoxShadow {
            color: gpui_kit::hsla(0., 0., 0., near),
            offset: gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(2.)),
            blur_radius: gpui_kit::px(6.),
            spread_radius: gpui_kit::px(0.),
            inset: false,
        },
        gpui_kit::BoxShadow {
            color: gpui_kit::hsla(0., 0., 0., far),
            offset: gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(18.)),
            blur_radius: gpui_kit::px(48.),
            spread_radius: gpui_kit::px(-8.),
            inset: false,
        },
    ]
}

// Adds every group to a palette.
trait GroupsFrom {
    fn groups_from(self, groups: Vec<CommandGroup>) -> Self;
}

impl GroupsFrom for CommandPalette {
    fn groups_from(self, groups: Vec<CommandGroup>) -> Self {
        groups.into_iter().fold(self, CommandPalette::group)
    }
}

/// The icon of a command group, so a long list reads by kind at a glance.
fn group_icon(group: crate::commands::Group) -> gpui_kit::component::Icon {
    use crate::commands::Group;
    match group {
        Group::Session => IconName::Bot.into(),
        Group::Navigation => IconName::ArrowRight.into(),
        Group::View => IconName::PanelLeft.into(),
        Group::Feed => IconName::FileText.into(),
        Group::Field => gpui_kit::assets::IconName::SquarePen.into(),
        Group::Panel => IconName::PanelRight.into(),
        Group::Plugins => IconName::ChevronRight.into(),
    }
}

/// The leading mark of a row: a session's project, an agent's mark, a
/// folder, or the icon of a command's group.
fn lead(tokens: &NavakTokens, entry: &Entry) -> AnyElement {
    let boxed = |inner: AnyElement| {
        div()
            .flex_none()
            .w(px_rems(LEAD_PX))
            .flex()
            .items_center()
            .justify_center()
            .child(inner)
            .into_any_element()
    };
    let color = if entry.inert {
        tokens.text.disabled
    } else {
        tokens.text.tertiary
    };
    match &entry.choice {
        Choice::Session(_) if !entry.words.is_empty() => {
            boxed(crate::ui::project_mark(tokens, &entry.words, false).into_any_element())
        }
        Choice::Session(_) => boxed(crate::ui::icon(IconName::Bot, 15, color).into_any_element()),
        Choice::Agent(agent) => boxed(crate::agent_mark::mark(tokens, *agent)),
        Choice::Folder(_) => boxed(crate::ui::icon(IconName::Folder, 15, color).into_any_element()),
        Choice::Provider(_) | Choice::AcpCommand | Choice::AcpAdd => {
            boxed(crate::ui::icon(IconName::Bot, 15, color).into_any_element())
        }
        Choice::WorktreeFolder(_) => boxed(
            crate::ui::icon(gpui_kit::assets::IconName::GitBranch, 15, color).into_any_element(),
        ),
        Choice::Command(_) | Choice::Plugin { .. } => boxed(
            crate::ui::icon(
                entry
                    .group
                    .map_or_else(|| IconName::ChevronRight.into(), group_icon),
                15,
                color,
            )
            .into_any_element(),
        ),
    }
}

/// The key cap text of the first keystroke bound to `action` where focus
/// was, or anywhere: `Ctrl Shift P`.
fn key_text(
    action: &dyn gpui_kit::Action,
    focus: Option<&FocusHandle>,
    window: &Window,
) -> Option<String> {
    let binding = focus
        .and_then(|focus| window.highest_precedence_binding_for_action_in(action, focus))
        .or_else(|| window.highest_precedence_binding_for_action(action))?;
    let first = binding.keystrokes().first()?;
    let keystroke = gpui_kit::Keystroke {
        modifiers: *first.modifiers(),
        key: first.key().into(),
        key_char: None,
    };
    Some(crate::panel_frame::key_caption(&Kbd::format(&keystroke)))
}

/// Whether a row's detail is an explanation to read in full (what checking
/// an ACP command does, the warning before adding one) rather than a short
/// label beside the title.
fn explains(choice: &Choice) -> bool {
    matches!(choice, Choice::AcpCommand | Choice::AcpAdd)
}

/// One row: a leading mark, the title with its matched characters in the
/// main text colour and heavier over a quieter rest (never by colour
/// alone), the detail, and the key cap from the real key map for the
/// element that had focus.
fn row(
    tokens: &NavakTokens,
    entry: &Entry,
    highlights: &[std::ops::Range<usize>],
    focus: Option<&FocusHandle>,
    window: &mut Window,
) -> AnyElement {
    let runs: Vec<(std::ops::Range<usize>, HighlightStyle)> = highlights
        .iter()
        .map(|range| {
            (
                range.clone(),
                HighlightStyle {
                    color: Some(tokens.text.primary),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..HighlightStyle::default()
                },
            )
        })
        .collect();
    let hint = match &entry.choice {
        Choice::Command(id) => spec_of(id).and_then(|spec| {
            let action = spec.action.make();
            key_text(action.as_ref(), focus, window)
        }),
        Choice::Plugin { .. }
        | Choice::Session(_)
        | Choice::Agent(_)
        | Choice::Folder(_)
        | Choice::WorktreeFolder(_)
        | Choice::Provider(_)
        | Choice::AcpCommand
        | Choice::AcpAdd => None,
    };
    let title_color = if entry.inert {
        tokens.text.disabled
    } else if highlights.is_empty() {
        tokens.text.primary
    } else {
        tokens.text.secondary
    };
    if explains(&entry.choice) && !entry.detail.is_empty() {
        // The detail carries what the row does and its warning: the whole
        // of it shows, wrapped under the title, never cut.
        return h_flex()
            .w_full()
            .min_w_0()
            .gap(px_rems(10))
            .items_start()
            .child(
                div()
                    .h(px_rems(ROW_PX))
                    .flex()
                    .items_center()
                    .child(lead(tokens, entry)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .py(px_rems(2))
                    .child(
                        div()
                            .text_size(crate::ui::half_px(13.5))
                            .line_height(px_rems(19))
                            .text_color(title_color)
                            .child(StyledText::new(entry.title.clone()).with_highlights(runs)),
                    )
                    .child(
                        div()
                            .text_role(tokens.font.caption)
                            .text_color(tokens.text.tertiary)
                            .child(SharedString::from(entry.detail.clone())),
                    ),
            )
            .into_any_element();
    }
    h_flex()
        .w_full()
        .min_w_0()
        .h(px_rems(ROW_PX))
        .gap(px_rems(10))
        .items_center()
        .child(lead(tokens, entry))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(crate::ui::half_px(13.5))
                .line_height(px_rems(19))
                .text_color(title_color)
                .child(StyledText::new(entry.title.clone()).with_highlights(runs)),
        )
        .when(!entry.detail.is_empty(), |row| {
            row.child(
                div()
                    .flex_shrink_0()
                    .max_w(px_rems(DETAIL_PX))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_role(tokens.font.caption)
                    .text_color(if matches!(entry.choice, Choice::Plugin { .. }) {
                        tokens.text.secondary
                    } else {
                        tokens.text.tertiary
                    })
                    .child(SharedString::from(entry.detail.clone())),
            )
        })
        .children(hint.map(|keys| crate::ui::key(tokens, keys)))
        .into_any_element()
}

// The corpus for `situation`: the commands it allows, then `sessions`
/// (id, title, project, pinned, archived) in the panel's order.
pub fn corpus(
    strings: &'static Strings,
    situation: Situation,
    sessions: impl IntoIterator<Item = (String, String, String, bool, bool)>,
) -> Corpus {
    let s = &strings.palette;
    let mut entries: Vec<Entry> = crate::commands::available(situation)
        .map(|spec| {
            let (title, words) = text_of(strings, spec.id());
            Entry {
                choice: Choice::Command(spec.id()),
                title: title.to_owned(),
                detail: String::new(),
                words: words.to_owned(),
                group: Some(spec.group),
                inert: false,
            }
        })
        .collect();
    entries.extend(
        sessions
            .into_iter()
            .map(|(id, title, project, pinned, archived)| {
                let mut detail = project.clone();
                for (on, mark) in [(pinned, s.pinned), (archived, s.archived)] {
                    if on {
                        if !detail.is_empty() {
                            detail.push_str(" · ");
                        }
                        detail.push_str(mark);
                    }
                }
                Entry {
                    choice: Choice::Session(id),
                    title,
                    detail,
                    words: project,
                    group: None,
                    inert: false,
                }
            }),
    );
    Corpus { entries }
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

impl Render for PaletteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The view's own root is a child of the window's column: shown, it
        // covers the whole window so the layers inside can too; hidden, it
        // takes no room.
        let layer = if self.open || self.keys.is_open() {
            div().absolute().top_0().left_0().size_full()
        } else {
            div()
        };
        if self.open {
            layer.child(self.render_palette(cx))
        } else if self.keys.is_open() {
            let entity = cx.entity().downgrade();
            layer.child(self.keys.render(self.strings, entity, window, cx))
        } else {
            layer
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[gpui_kit::test]
    fn chosen_plugin_reads_the_focused_session_after_the_palette_closes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        check_discovered_session_command(cx, "reader", "read-session");
    }

    #[gpui_kit::test]
    fn chosen_plugin_sends_to_the_focused_session_after_the_palette_closes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        check_discovered_session_command(cx, "writer", "send-to-session");
    }

    #[gpui_kit::test]
    fn chosen_plugin_proposes_for_the_focused_session_after_the_palette_closes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        check_discovered_session_command(cx, "publisher", "outbox-propose");
    }

    fn check_discovered_session_command(
        cx: &mut gpui_kit::TestAppContext,
        package: &str,
        permission: &str,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            // The virtual notification center records deliveries only for an identified app.
            cx.set_app_identity("org.navak.test.palette", "Navak palette test");
        });
        for language in [Language::English, Language::Russian] {
            for theme in [
                crate::theme::ThemeChoice::Dark,
                crate::theme::ThemeChoice::Light,
            ] {
                check_session_selection(cx, package, permission, language, theme);
            }
        }
    }

    fn check_session_selection(
        cx: &mut gpui_kit::TestAppContext,
        package: &str,
        permission: &str,
        language: Language,
        theme: crate::theme::ThemeChoice,
    ) {
        use crate::engine::PanelReply;
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, WindowOptions};
        use navak_core::model::SessionId;
        use navak_ipc::{PluginInfo, PluginRequest, PluginResult};
        use std::{cell::RefCell, rc::Rc};
        let strings = language.strings();
        let (handle, palette) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                crate::theme::install(
                    crate::theme::embedded_themes().unwrap(),
                    theme,
                    crate::theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                gpui_kit::component::Theme::global_mut(cx)
                    .notification
                    .delivery =
                    gpui_kit::component::notification::NotificationDelivery::InAppAndSystem;
                cx.new(|cx| PaletteView::new(strings, window, cx))
            })
            .unwrap()
        });
        let emitted = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let emitted = emitted.clone();
            cx.subscribe(&palette, move |_, req: &crate::engine::PanelRequest, _| {
                if let crate::engine::PanelOp::Plugins(op) = &req.op {
                    emitted.borrow_mut().push((req.request, op.clone()));
                }
            })
            .detach();
        });
        let owner = SessionId("11111111-1111-4111-8111-111111111111".into());
        let shown_before = cx.shown_system_notifications().len();
        cx.update_window(handle, |_, window, cx| {
            palette.update(cx, |p, cx| {
                p.usage_path = None;
                let mut entries = corpus(strings, Situation::default(), []);
                entries.entries.clear();
                p.open(entries, window, cx);
                p.discover_plugins(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let (list, op) = emitted.borrow_mut().pop().expect("list installed plugins");
        assert!(matches!(op, PluginRequest::List { after: None }));
        let info: PluginInfo = serde_json::from_value(serde_json::json!({
            "id":package, "name":"Fixture", "version":"1.0.0", "publisher":"tester",
            "digest":"fixture", "review":"checked", "operations":[permission], "http_hosts":[],
            "installed":true, "trusted":true, "enabled":true, "panels":[]
        }))
        .unwrap();
        cx.update_window(handle, |_, window, cx| {
            palette.update(cx, |p, cx| {
                p.plugin_answer(
                    list,
                    Ok(PanelReply::Plugins(Box::new(PluginResult::Page {
                        plugins: vec![info],
                        next_after: None,
                    }))),
                    window,
                    cx,
                )
            });
        })
        .unwrap();
        cx.run_until_parked();
        let (commands, op) = emitted
            .borrow_mut()
            .pop()
            .expect("list registered commands");
        assert!(
            matches!(op, PluginRequest::ListCommands { id, review } if id == package && review == "checked")
        );
        cx.update_window(handle, |_, window, cx| {
            palette.update(cx, |p, cx| {
                p.plugin_answer(
                    commands,
                    Ok(PanelReply::Plugins(Box::new(PluginResult::Commands {
                        commands: vec![("check".into(), "Fixture command".into())],
                    }))),
                    window,
                    cx,
                );
                p.set_query(">Fixture command", window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            palette.update(cx, |p, cx| {
                assert!(!p.open);
                let chosen = p.last_run.clone().unwrap();
                p.run_plugin(&chosen, None, window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert!(emitted.borrow().is_empty());
        assert_command_notice(
            cx,
            handle,
            shown_before,
            strings.palette.command_session_required,
        );
        cx.update_window(handle, |_, window, cx| {
            palette.update(cx, |p, cx| {
                let chosen = p.last_run.clone().unwrap();
                p.run_plugin(&chosen, Some(owner.clone()), window, cx);
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(emitted.borrow().len(), 1);
        assert_eq!(cx.shown_system_notifications().len(), shown_before + 1);
        let (request, op) = emitted.borrow_mut().pop().unwrap();
        assert!(
            matches!(op, navak_ipc::PluginRequest::InSession { id, review, session, operation:navak_ipc::SessionPluginAction::Command(command) }
        if id==package && review=="checked" && session==owner && command=="check")
        );
        cx.update_window(handle, |_, window, cx| {
            palette.update(cx, |p, cx| {
                p.plugin_answer(
                    request,
                    Err(crate::engine::ActionError::Unavailable),
                    window,
                    cx,
                );
            })
        })
        .unwrap();
        cx.run_until_parked();
        assert_command_notice(
            cx,
            handle,
            shown_before + 1,
            strings.palette.command_unconfirmed,
        );
        assert_ne!(
            strings.palette.command_session_required,
            strings.palette.command_unconfirmed
        );
    }

    fn assert_command_notice(
        cx: &mut gpui_kit::TestAppContext,
        window: gpui_kit::AnyWindowHandle,
        already_shown: usize,
        expected: &str,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        let shown = cx.shown_system_notifications();
        assert_eq!(shown.len(), already_shown + 1);
        assert_eq!(shown[already_shown].title.as_ref(), expected);
        // Toasts enter with zero opacity and the stack measures its height on the first frame.
        // Advance only the test clock, well before the normal five-second autohide.
        for _ in 0..60 {
            let visible = cx
                .update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    window
                        .find_all("notification")
                        .iter()
                        .any(|note| note.visible() && note.role() == Some(gpui_kit::Role::Alert))
                })
                .unwrap();
            if visible {
                return;
            }
            cx.background_executor
                .advance_clock(std::time::Duration::from_millis(16));
            cx.run_until_parked();
        }
        panic!("the command notification did not become visible during its entrance");
    }

    #[test]
    fn identical_extension_titles_keep_the_builtin_and_both_packages_addressable() {
        let mut corpus = corpus(Language::English.strings(), Situation::default(), []);
        let builtin = corpus.entries[0].clone();
        let Choice::Command(action) = builtin.choice else {
            panic!("expected builtin")
        };
        for source in ["first", "second"] {
            corpus.entries.push(Entry {
                choice: Choice::Plugin {
                    id: source.into(),
                    review: format!("receipt-{source}"),
                    command: action.into(),
                    uses_session: false,
                },
                title: builtin.title.clone(),
                detail: source.into(),
                words: source.into(),
                group: Some(crate::commands::Group::Plugins),
                inert: false,
            });
        }
        let choices = |query: &str| {
            rank(&corpus, query, &Usage::default(), 0)
                .sections
                .into_iter()
                .flat_map(|s| s.hits)
                .map(|hit| corpus.entries[hit.entry].choice.clone())
                .collect::<Vec<_>>()
        };
        let found = choices(&format!(">{}", builtin.title));
        assert!(found.contains(&builtin.choice));
        for extension in &corpus.entries[corpus.entries.len() - 2..] {
            assert!(found.contains(&extension.choice));
            assert_ne!(extension.choice.usage_key(), builtin.choice.usage_key());
            assert_eq!(
                choices(&format!(">{} {}", builtin.title, extension.detail)).as_slice(),
                std::slice::from_ref(&extension.choice)
            );
        }
    }

    #[test]
    fn the_corpus_holds_allowed_commands_then_sessions_with_marks() {
        let strings = Language::Russian.strings();
        let corpus = corpus(
            strings,
            Situation::default(),
            [
                (
                    "s1".to_owned(),
                    "Сборка".to_owned(),
                    "navak".to_owned(),
                    true,
                    false,
                ),
                (
                    "s2".to_owned(),
                    "Архивная".to_owned(),
                    String::new(),
                    false,
                    true,
                ),
            ],
        );
        assert!(
            !corpus
                .entries
                .iter()
                .any(|entry| entry.choice == Choice::Command("sidebar::TogglePin")),
            "no session selected: no pin"
        );
        let sessions: Vec<&Entry> = corpus
            .entries
            .iter()
            .filter(|entry| matches!(entry.choice, Choice::Session(_)))
            .collect();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].detail, "navak · закреплена");
        assert_eq!(sessions[1].detail, "в архиве");
        let first_session = corpus
            .entries
            .iter()
            .position(|entry| matches!(entry.choice, Choice::Session(_)));
        let last_command = corpus
            .entries
            .iter()
            .rposition(|entry| matches!(entry.choice, Choice::Command(_)));
        assert!(last_command < first_session);
        assert!(
            corpus
                .entries
                .iter()
                .filter(|entry| matches!(entry.choice, Choice::Command(_)))
                .all(|entry| !entry.title.is_empty())
        );
    }
}

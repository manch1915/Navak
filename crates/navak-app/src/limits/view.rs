//! The limits as GPUI draws them: a quiet gauge per agent in the status bar
//! and the disclosure beside the feed. The model is [`super::LimitsBoard`];
//! keys and clicks here only call it and pass what it asks of the engine out
//! as [`LimitsCommand`]s.
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Alt+L` (and the palette's "Limits") shows
//! the disclosure or hides it; in it `R` reads again and `Esc` closes.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
};
use jiff::tz::TimeZone;
use navak_core::model::Timestamp;
use navak_ipc::Event;

use super::words;
use super::{LimitsBoard, Shown, Tone, WindowRow};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::panel_frame as frame;
use crate::panel_frame::ActionKind;
use crate::sidebar::WINDOW_CONTEXT;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};

gpui_kit::actions!(
    limits,
    [
        /// Shows the subscription limits in detail, or hides them.
        ShowLimits,
        /// Closes the limits.
        LimitsClose,
        /// Reads the limits again.
        LimitsRefresh,
    ]
);

/// Key context of the disclosure.
pub const PANEL_CONTEXT: &str = "Limits";

/// The disclosure's key: L for limits.
pub const SHOW_KEYS: &str = "ctrl-alt-l";

/// Icon size beside a caption.
const ICON_PX: u16 = 12;

/// Every binding of the limits.
pub fn bindings() -> Vec<KeyBinding> {
    let at = Some(PANEL_CONTEXT);
    vec![
        KeyBinding::new(SHOW_KEYS, ShowLimits, Some(WINDOW_CONTEXT)),
        KeyBinding::new("escape", LimitsClose, at),
        KeyBinding::new("r", LimitsRefresh, at),
    ]
}

/// Registers the limits' keys.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The limits' window-wide command on `element`, the window's root.
pub fn window_keys(view: &Entity<LimitsPanel>, element: Div) -> Div {
    let show = view.clone();
    element.on_action(move |_: &ShowLimits, window, cx| {
        show.update(cx, |this, cx| this.toggle(window, cx));
    })
}

/// The wall clock in Unix milliseconds.
pub fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// What the limits ask of the window.
#[derive(Clone, Debug)]
pub enum LimitsCommand {
    /// A call for the engine.
    Call(PanelRequest),
    /// What holds the queues may have changed: the panes' queues take it
    /// again.
    Holds,
}

impl EventEmitter<LimitsCommand> for LimitsPanel {}

/// The gauge's owner and the disclosure. See the module documentation.
pub struct LimitsPanel {
    pub(crate) strings: &'static Strings,
    pub(crate) model: LimitsBoard,
    pub(crate) focus_handle: FocusHandle,
    tz: TimeZone,
    return_focus: Option<FocusHandle>,
    /// Redraws the open disclosure once a minute; dropped when it closes.
    tick: Option<Task<()>>,
}

impl LimitsPanel {
    /// Nothing known, the disclosure closed.
    pub fn new(strings: &'static Strings, cx: &mut Context<Self>) -> Self {
        Self {
            strings,
            model: LimitsBoard::new(),
            focus_handle: cx.focus_handle(),
            tz: TimeZone::system(),
            return_focus: None,
            tick: None,
        }
    }

    /// The model.
    pub fn model(&self) -> &LimitsBoard {
        &self.model
    }

    /// Whether an answer is the limits'.
    pub fn owns(request: RequestId) -> bool {
        LimitsBoard::owns(request)
    }

    fn emit_all(&mut self, asks: impl IntoIterator<Item = PanelRequest>, cx: &mut Context<Self>) {
        for ask in asks {
            cx.emit(LimitsCommand::Call(ask));
        }
    }

    // --- From the window -------------------------------------------------------

    /// Whether every `limits.changed` reaches the window.
    pub fn set_engine_events(&mut self, on: bool) {
        self.model.set_engine_events(on);
    }

    /// The link is up again.
    pub fn on_connected(&mut self, cx: &mut Context<Self>) {
        let ask = self
            .model
            .on_connected(now_ms())
            .into_iter()
            .chain(self.model.read_catalog());
        self.emit_all(ask, cx);
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        let ask = self.model.on_answer(request, outcome, now_ms());
        self.emit_all(ask, cx);
        cx.emit(LimitsCommand::Holds);
        cx.notify();
    }

    /// `limits.changed`.
    pub fn on_event(&mut self, event: &Event, cx: &mut Context<Self>) {
        if let Event::LimitsChanged { limits } = event {
            self.model.on_changed((**limits).clone(), now_ms());
            cx.emit(LimitsCommand::Holds);
            cx.notify();
        }
    }

    /// A catalog edit while the disclosure is open changes the names it shows.
    pub fn on_providers(&mut self, event: &Event, cx: &mut Context<Self>) {
        if matches!(
            event,
            Event::ProvidersChanged { .. } | Event::ProvidersRemoved { .. }
        ) {
            let ask = self.model.read_catalog();
            self.emit_all(ask, cx);
        }
    }

    /// Something that may bring new values happened (a turn ended, a queue
    /// was held or let go): reads again unless it just did.
    pub fn nudge(&mut self, cx: &mut Context<Self>) {
        let ask = self.model.maybe_refresh(now_ms());
        self.emit_all(ask, cx);
    }

    // --- Showing ---------------------------------------------------------------

    /// `Ctrl+Alt+L`: shows the disclosure with focus in it; from inside hides
    /// it; from elsewhere brings focus back to it.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_open() {
            self.show(window, cx);
        } else if self.focus_handle.contains_focused(window, cx) {
            self.hide(window, cx);
        } else {
            self.return_focus = window.focused(cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    /// Shows the disclosure and reads fresh values.
    pub fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.contains_focused(window, cx) {
            self.return_focus = window.focused(cx);
        }
        let ask = self.model.open(now_ms());
        self.emit_all(ask, cx);
        self.start_tick(cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Hides the disclosure; focus goes back where it was.
    pub fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.close();
        self.tick = None;
        if let Some(back) = self.return_focus.take() {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let ask = self
            .model
            .read(now_ms())
            .into_iter()
            .chain(self.model.read_catalog());
        self.emit_all(ask, cx);
        cx.notify();
    }

    /// "In N min" and the ages move once a minute while the disclosure is
    /// open; only this view redraws, and nothing runs while it is closed.
    fn start_tick(&mut self, cx: &mut Context<Self>) {
        if self.tick.is_some() {
            return;
        }
        self.tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(super::TICK).await;
                let open = this
                    .update(cx, |this, cx| {
                        if this.model.is_open() {
                            cx.notify();
                        }
                        this.model.is_open()
                    })
                    .unwrap_or(false);
                if !open {
                    break;
                }
            }
        }));
    }
}

impl Render for LimitsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render(self, window, cx)
    }
}

/// The limits of a new window, with the subscription that takes their calls
/// to the bridge and their holds to the panes' queues.
pub fn attach(
    strings: &'static Strings,
    window: &mut Window,
    cx: &mut Context<crate::window::MainWindow>,
) -> (Entity<LimitsPanel>, Subscription) {
    let view = cx.new(|cx| LimitsPanel::new(strings, cx));
    let subscription =
        cx.subscribe_in(
            &view,
            window,
            |this, _, command: &LimitsCommand, _, cx| match command {
                LimitsCommand::Call(request) => this.send_limits(request.clone(), cx),
                LimitsCommand::Holds => this.sync_limit_holds(cx),
            },
        );
    (view, subscription)
}

impl crate::window::MainWindow {
    /// Passes a call of the limits to the bridge; one that cannot go is
    /// answered "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_limits(&mut self, request: PanelRequest, cx: &mut Context<Self>) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            let limits = self.limits.clone();
            cx.defer(move |cx| {
                limits.update(cx, |limits, cx| {
                    limits.on_answer(id, Err(ActionError::Unavailable), cx);
                });
            });
        }
    }
}

// --- The status bar -----------------------------------------------------------------

/// The gauges of the status bar: one per agent with data, in its state's
/// colour and with its state in words or an icon; a click opens the details.
/// Nothing while no agent reported limits.
pub fn status_mark(
    strings: &'static Strings,
    t: &NavakTokens,
    view: &Entity<LimitsPanel>,
    cx: &App,
) -> AnyElement {
    let panel = view.read(cx);
    let now = now_ms();
    let gauges = panel.model.gauges(now);
    if gauges.is_empty() {
        return div().into_any_element();
    }
    let s = &strings.limits;
    let open = view.clone();
    h_flex()
        .id("limits-gauge")
        .aria_label(s.gauge_label)
        .gap(t.space.sm)
        .items_center()
        .cursor_pointer()
        .children(gauges.iter().map(|gauge| {
            let text = words::gauge(s, gauge, now, &panel.tz);
            let (color, icon) = match gauge.tone {
                Tone::Normal => (
                    if gauge.stale {
                        t.text.tertiary
                    } else {
                        t.text.secondary
                    },
                    None,
                ),
                Tone::Warning => (t.attention.text, Some(IconName::TriangleAlert)),
                Tone::Paused => (t.attention.on_solid, Some(IconName::Pause)),
            };
            h_flex()
                .gap(t.space.xxs)
                .items_center()
                .px(t.space.xxs)
                .rounded(t.radius.sm)
                .when(gauge.tone == Tone::Paused, |chip| {
                    chip.bg(t.attention.solid)
                })
                .text_color(color)
                .children(icon.map(|icon| Icon::new(icon).size(px_rems(ICON_PX)).text_color(color)))
                .child(text)
        }))
        .on_click(move |_, window, cx| {
            open.update(cx, |this, cx| this.toggle(window, cx));
        })
        .into_any_element()
}

// --- The disclosure -----------------------------------------------------------------

/// Width of the disclosure's card.
const PANEL_PX: u16 = 340;

/// The colour of a state: quiet when all is well, amber near the limit and
/// when the queue is held.
fn tone_color(t: &NavakTokens, tone: Tone) -> gpui_kit::Hsla {
    match tone {
        Tone::Normal => t.text.secondary,
        Tone::Warning | Tone::Paused => t.attention.text,
    }
}

fn window_block(panel: &LimitsPanel, t: &NavakTokens, window: &WindowRow, now: Timestamp) -> Div {
    let s = &panel.strings.limits;
    let bar = if window.current {
        match window.tone {
            Tone::Normal => t.text.primary.alpha(0.7),
            other => tone_color(t, other),
        }
    } else {
        t.text.faint
    };
    v_flex()
        .px(px_rems(frame::PAD_PX))
        .gap(px_rems(5))
        .child(
            h_flex()
                .gap(px_rems(8))
                .items_center()
                .child(
                    div()
                        .flex_none()
                        .text_role(t.font.body)
                        .text_color(t.text.primary)
                        .child(words::window_name(s, &window.window)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_right()
                        .text_role(t.font.caption)
                        .tabular_figures()
                        .text_color(match (window.current, window.tone) {
                            (true, Tone::Warning | Tone::Paused) => tone_color(t, window.tone),
                            _ => t.text.tertiary,
                        })
                        .child(words::used(s, window)),
                ),
        )
        .children(
            window
                .used
                .map(|used| crate::ui::progress(t, used as f32, 4, bar)),
        )
        .child(
            frame::quiet(
                t,
                format!(
                    "{} · {}",
                    words::reset(s, window, now, &panel.tz),
                    words::age(s, window.age)
                ),
            )
            .tabular_figures(),
        )
}

fn account_block(
    panel: &LimitsPanel,
    t: &NavakTokens,
    provider: &super::providers::ProviderRow,
    now: Timestamp,
) -> Div {
    let s = &panel.strings.limits;
    let Some(row) = &provider.limits else {
        return v_flex()
            .px(px_rems(frame::PAD_PX))
            .py(px_rems(6))
            .gap(px_rems(4))
            .child(
                h_flex()
                    .gap(px_rems(8))
                    .items_center()
                    .child(crate::agent_mark::mark(t, provider.agent))
                    .child(frame::body(t, provider.name.clone())),
            )
            .child(frame::quiet(t, s.no_data_provider));
    };
    let state_color = tone_color(t, row.tone);
    let mut block = v_flex().gap(px_rems(12)).pb(px_rems(6)).child(
        h_flex()
            .h(px_rems(frame::CAPTION_PX))
            .px(px_rems(frame::PAD_PX))
            .gap(px_rems(8))
            .items_center()
            .child(crate::agent_mark::mark(t, row.agent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_role(t.font.strong)
                    .text_color(t.text.primary)
                    .child(provider.name.clone()),
            )
            .children(
                match row.tone {
                    Tone::Normal => None,
                    Tone::Warning => Some(IconName::TriangleAlert),
                    Tone::Paused => Some(IconName::Pause),
                }
                .map(|icon| frame::mark(icon, state_color)),
            )
            .child(
                div()
                    .flex_none()
                    .text_role(t.font.caption)
                    .text_color(state_color)
                    .child(words::state(s, row)),
            ),
    );
    if let Some(line) = words::resume(s, row, now, &panel.tz) {
        block = block.child(frame::notice_row(
            t,
            "limits-resume",
            frame::Tone::Attention,
            line,
        ));
    }
    if row.refused {
        block = block.child(frame::notice_row(
            t,
            "limits-refused",
            frame::Tone::Failure,
            s.refused,
        ));
    }
    for window in &row.windows {
        block = block.child(window_block(panel, t, window, now));
    }
    if row.stale {
        block = block.child(frame::notice_row(
            t,
            "limits-stale",
            frame::Tone::Attention,
            s.stale,
        ));
    }
    block.child(
        div()
            .px(px_rems(frame::PAD_PX))
            .child(frame::quiet(t, s.no_spend))
            .when(!provider.custom, |details| {
                details.child(frame::quiet(t, words::note(s, row.agent)))
            }),
    )
}

/// A line between two accounts.
fn rule(t: &NavakTokens) -> Div {
    div()
        .px(px_rems(frame::PAD_PX))
        .py(px_rems(4))
        .child(crate::ui::divider(t))
}

/// The whole disclosure; an empty element while it is closed.
pub fn render(
    this: &mut LimitsPanel,
    window: &mut Window,
    cx: &mut Context<LimitsPanel>,
) -> AnyElement {
    if !this.model.is_open() {
        return div().id("limits-panel").into_any_element();
    }
    let t = *cx.tokens();
    let strings = this.strings;
    let s = &strings.limits;
    let now = now_ms();
    let focused = this.focus_handle.contains_focused(window, cx);
    let (refresh, close) = (cx.entity(), cx.entity());
    let header = frame::header(
        &t,
        IconName::ChartPie,
        s.title,
        "Ctrl+Alt+L",
        "limits-close",
        move |window, cx| close.update(cx, |this, cx| this.hide(window, cx)),
    );
    let refresh_button = frame::key_button(
        &t,
        "limits-refresh",
        ActionKind::Quiet,
        s.refresh,
        Some("R"),
        true,
        move |_, cx| refresh.update(cx, |this, cx| this.refresh(cx)),
    );
    // The card is as tall as its content: the body shrinks and scrolls
    // only when the window is shorter than that.
    let mut main = v_flex()
        .id("limits-body")
        .flex_shrink(1.)
        .min_h_0()
        .overflow_y_scroll()
        .pt(px_rems(6))
        .pb(px_rems(10))
        .gap(px_rems(6));
    if this.model.catalog_failed {
        main = main.child(frame::notice_row(
            &t,
            "limits-catalog-problem",
            frame::Tone::Failure,
            s.catalog_failed,
        ));
    }
    if let Some(super::Problem::Failed(error)) = this.model.problem()
        && this.model.shown() == Shown::Accounts
    {
        main = main.child(frame::notice_row(
            &t,
            "limits-problem",
            frame::Tone::Failure,
            words::failed(strings, error),
        ));
    }
    main = match this.model.shown() {
        Shown::Loading => main.child(frame::middle(&t, IconName::LoaderCircle, s.loading, "")),
        Shown::Unsupported => {
            main.child(frame::middle(&t, IconName::CircleAlert, s.unsupported, ""))
        }
        Shown::Failed(error) => main.child(frame::middle(
            &t,
            IconName::CircleAlert,
            words::failed(strings, error),
            "",
        )),
        Shown::Empty => main.child(frame::middle(
            &t,
            IconName::ChartPie,
            s.empty,
            format!("{} · {}", s.claude_note, s.codex_note),
        )),
        Shown::Accounts => {
            let mut list = v_flex();
            for (at, row) in this.model.provider_rows(s, now).iter().enumerate() {
                if at > 0 {
                    list = list.child(rule(&t));
                }
                list = list.child(account_block(this, &t, row, now));
            }
            main.child(list)
        }
    };
    if let Some(thresholds) = this.model.thresholds() {
        main = main.child(rule(&t)).child(
            div()
                .px(px_rems(frame::PAD_PX))
                .child(frame::quiet(&t, words::thresholds(s, thresholds))),
        );
    }
    let keyed = div()
        .id("limits-main")
        .key_context(PANEL_CONTEXT)
        .track_focus(&this.focus_handle)
        .on_action(cx.listener(|this, _: &LimitsClose, window, cx| this.hide(window, cx)))
        .on_action(cx.listener(|this, _: &LimitsRefresh, _, cx| this.refresh(cx)))
        .flex_shrink(1.)
        .min_h_0()
        .flex()
        .flex_col()
        .child(main)
        .child(
            h_flex()
                .flex_none()
                .px(px_rems(frame::PAD_PX))
                .pb(px_rems(10))
                .child(refresh_button),
        )
        .child(frame::key_bar(&t, s.keys, &["R"]));
    let (outer, card) = frame::frame(&t, "limits-panel", s.title, PANEL_PX, focused, false);
    outer
        .child(
            card.child(header)
                .child(crate::ui::divider(&t))
                .child(keyed),
        )
        .into_any_element()
}

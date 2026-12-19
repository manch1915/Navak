//! The switches on the message field's bottom row: permission mode and MCP
//! profile at its start, agent and model with effort at its end.
//!
//! A thin view over [`crate::switches::Switches`]: it draws the four
//! switches and their notes, the open menu as a layer above its switch, and
//! turns keys and clicks into the model's calls. What the model asks of the
//! engine leaves as [`SwitchesCommand`]; the window passes it to the bridge,
//! never on this thread.
//!
//! The opening keys work from the message field (the window holds them, see
//! [`field_keys`]); an open menu takes focus and gives it back to where it
//! was when it closes.

pub mod fit;
pub mod probe;
pub mod strings;

use gpui_kit::assets::IconName as I;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    anchored, canvas, deferred, div, px,
};
use navak_core::model::{AgentKind, SessionId};
use navak_ipc::Event;

use crate::composer::keys::FIELD_CONTEXT;
use crate::composer_view::look::{self, FieldLook, r, size};
use crate::engine::{ActionError, RequestId, SwitchReply, SwitchRequest};
use crate::i18n::Strings;
use crate::switches::keys::{KEYS, KeyScope, MENU_CONTEXT, SwitchKey};
use crate::switches::{
    Blocked, Heading, Label, LabelValue, MenuStatus, ModeGap, Note, Row, RowKind, Switch, Switches,
    modes,
};
use crate::theme::{
    ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems, ui_font,
};
use strings::SwitchStrings;

gpui_kit::actions!(
    switches,
    [
        /// Opens the agent menu.
        OpenAgentSwitch,
        /// Opens the model menu.
        OpenModelSwitch,
        /// Opens the model menu at the effort levels.
        OpenEffortSwitch,
        /// Opens the permission mode menu.
        OpenModeSwitch,
        /// Opens the MCP profile menu.
        OpenMcpSwitch,
        /// The next row of the open menu.
        SwitchNext,
        /// The previous row.
        SwitchPrevious,
        /// Chooses the row.
        SwitchPick,
        /// Closes the menu.
        SwitchClose,
    ]
);

/// The menu's width.
const MENU_WIDTH_PX: u16 = 340;

/// Registers the keys of the switches, from [`KEYS`].
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}

/// The bindings: opening keys in the field and in an open menu, the
/// menu's own keys in the menu.
pub fn bindings() -> Vec<KeyBinding> {
    let mut bindings = Vec::new();
    for entry in KEYS {
        let contexts: &[&str] = match entry.scope {
            KeyScope::FieldAndMenu => &[FIELD_CONTEXT, MENU_CONTEXT],
            KeyScope::Menu => &[MENU_CONTEXT],
        };
        for context in contexts {
            let context = Some(*context);
            bindings.push(match entry.action {
                SwitchKey::Open(Switch::Agent) => {
                    KeyBinding::new(entry.keys, OpenAgentSwitch, context)
                }
                SwitchKey::Open(Switch::Model) => {
                    KeyBinding::new(entry.keys, OpenModelSwitch, context)
                }
                SwitchKey::Open(Switch::Mode) => {
                    KeyBinding::new(entry.keys, OpenModeSwitch, context)
                }
                SwitchKey::Open(Switch::Mcp) => KeyBinding::new(entry.keys, OpenMcpSwitch, context),
                SwitchKey::OpenEffort => KeyBinding::new(entry.keys, OpenEffortSwitch, context),
                SwitchKey::Next => KeyBinding::new(entry.keys, SwitchNext, context),
                SwitchKey::Previous => KeyBinding::new(entry.keys, SwitchPrevious, context),
                // Choosing a row is the key handler's (see `pick_key`): a
                // binding turns a held key's repeats into fresh actions.
                SwitchKey::Pick => continue,
                SwitchKey::Close => KeyBinding::new(entry.keys, SwitchClose, context),
            });
        }
    }
    bindings
}

/// The opening keys on `element`, which holds the message field: an action
/// from the field bubbles up to it.
pub fn field_keys(switches: &Entity<SwitchesView>, element: Div) -> Div {
    let open = |switch: Switch| {
        let view = switches.clone();
        move |window: &mut Window, cx: &mut App| {
            view.update(cx, |this, cx| this.open(switch, window, cx));
        }
    };
    let agent = open(Switch::Agent);
    let model = open(Switch::Model);
    let mode = open(Switch::Mode);
    let mcp = open(Switch::Mcp);
    let effort = switches.clone();
    element
        .on_action(move |_: &OpenAgentSwitch, window, cx| agent(window, cx))
        .on_action(move |_: &OpenModelSwitch, window, cx| model(window, cx))
        .on_action(move |_: &OpenModeSwitch, window, cx| mode(window, cx))
        .on_action(move |_: &OpenMcpSwitch, window, cx| mcp(window, cx))
        .on_action(move |_: &OpenEffortSwitch, window, cx| {
            effort.update(cx, |this, cx| this.open_effort(window, cx));
        })
}

/// Whether `keys` choose the highlighted row of an open menu.
pub fn pick_key(keys: &str) -> bool {
    KEYS.iter()
        .any(|entry| entry.action == SwitchKey::Pick && entry.keys == keys)
}
/// An operation for the engine; the window passes it to the bridge.
#[derive(Clone, Debug)]
pub struct SwitchesCommand(pub SwitchRequest);

impl EventEmitter<SwitchesCommand> for SwitchesView {}

/// The switches. See the module documentation.
pub struct SwitchesView {
    strings: &'static Strings,
    model: Switches,
    focus_handle: FocusHandle,
    menu_scroll: gpui_kit::ScrollHandle,
    /// Where focus goes back when the menu closes.
    return_focus: Option<FocusHandle>,
    probe: Option<probe::SwitchesProbe>,
    /// Focus leaving the menu, or the window going inactive, disarms a
    /// dangerous row; hooked at the first render, which has the window.
    focus_watch: Vec<Subscription>,
    /// Whether the agent's name fits in the row, from its last layout.
    fit: fit::SharedFit,
}

impl SwitchesView {
    /// No session.
    pub fn new(strings: &'static Strings, cx: &mut Context<Self>) -> Self {
        Self {
            strings,
            model: Switches::new(),
            focus_handle: cx.focus_handle(),
            menu_scroll: gpui_kit::ScrollHandle::new(),
            return_focus: None,
            probe: None,
            focus_watch: Vec::new(),
            fit: fit::SharedFit::default(),
        }
    }

    fn watch_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_watch.is_empty() {
            return;
        }
        self.focus_watch = vec![
            cx.on_focus_out(&self.focus_handle, window, |this, _, _, cx| {
                this.model.focus_left();
                cx.notify();
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.model.focus_left();
                    cx.notify();
                }
            }),
        ];
    }

    /// The model, for probes.
    pub fn model(&self) -> &Switches {
        &self.model
    }

    /// Arms the check (`--switches-act=…`): it starts once a session's
    /// settings are read.
    pub fn arm(&mut self, probe: Option<probe::SwitchesProbe>) {
        self.probe = probe;
    }

    /// Moves the request ids up by `base`, before the first: each pane of a
    /// split window has a range of its own (`crate::split::request_base`).
    pub fn set_request_base(&mut self, base: u64) {
        self.model.shift_requests(base);
    }

    /// Whether an engine event is for the switches.
    pub fn wants(event: &Event) -> bool {
        matches!(
            event,
            Event::SessionUpdated { .. } | Event::SessionState { .. }
        )
    }

    /// An event [`Self::wants`].
    pub fn on_event(&mut self, event: &Event, cx: &mut Context<Self>) {
        match event {
            Event::ProvidersChanged { .. } | Event::ProvidersRemoved { .. } => {
                self.model.on_provider_event(event);
                cx.notify();
            }
            Event::SessionUpdated {
                session,
                live_settings,
            } => {
                self.model
                    .on_session_updated(session, live_settings.as_ref());
                cx.notify();
            }
            Event::SessionState {
                session_id, state, ..
            } => {
                if let Some(read) = self.model.on_state(session_id, *state) {
                    cx.emit(SwitchesCommand(read));
                }
                cx.notify();
            }
            _ => {}
        }
    }

    /// A `session.runtime` event: the outbox mark follows it when the
    /// engine sends the field (`engine_events`, protocol 1.28).
    pub fn on_runtime(&mut self, event: &Event, engine_events: bool, cx: &mut Context<Self>) {
        if let Event::SessionRuntime {
            session_id,
            outbox_unguarded,
            ..
        } = event
            && self
                .model
                .on_runtime(session_id, *outbox_unguarded, engine_events)
        {
            cx.notify();
        }
    }

    /// Another session is shown, or none.
    pub fn set_session(
        &mut self,
        session: Option<SessionId>,
        agent: Option<AgentKind>,
        cx: &mut Context<Self>,
    ) {
        if let Some(read) = self.model.set_session(session, agent) {
            cx.emit(SwitchesCommand(read));
        }
        cx.notify();
    }

    /// The connection is back: events may have been missed.
    pub fn on_reconnected(&mut self, cx: &mut Context<Self>) {
        if let Some(read) = self.model.reread() {
            cx.emit(SwitchesCommand(read));
        }
    }

    /// The field sent a message into `session`.
    pub fn message_sent(&mut self, session: &SessionId, cx: &mut Context<Self>) {
        self.model.message_sent(session);
        cx.notify();
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<SwitchReply, ActionError>,
        cx: &mut Context<Self>,
    ) {
        if let Some(next) = self.model.on_answer(request, outcome) {
            cx.emit(SwitchesCommand(next));
        }
        cx.notify();
    }

    fn after_open(
        &mut self,
        ask: Option<SwitchRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ask) = ask {
            cx.emit(SwitchesCommand(ask));
        }
        if self.model.menu().is_some() && !self.focus_handle.is_focused(window) {
            self.return_focus = window.focused(cx);
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    /// Opens the menu of `switch`; a second press of its key closes it.
    pub fn open(&mut self, switch: Switch, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.menu().is_some_and(|m| m.switch() == switch) {
            self.close(window, cx);
            return;
        }
        let ask = self.model.open(switch);
        self.after_open(ask, window, cx);
    }

    /// Opens the model menu at the effort levels.
    pub fn open_effort(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ask = self.model.open_effort();
        self.after_open(ask, window, cx);
    }

    /// Closes the menu and gives focus back.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.close();
        self.give_focus_back(window, cx);
        cx.notify();
    }

    fn give_focus_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = self.return_focus.take()
            && self.focus_handle.is_focused(window)
        {
            window.focus(&back, cx);
        }
    }

    /// Chooses the highlighted row.
    pub fn pick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_from(false, window, cx);
    }

    /// Chooses the highlighted row from a key; `held` says it repeats.
    fn pick_from(&mut self, held: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(change) = self.model.pick_from(held) {
            cx.emit(SwitchesCommand(change));
        }
        if self.model.menu().is_none() {
            self.give_focus_back(window, cx);
        }
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.model.step(forward);
        if let Some(index) = self.model.menu().and_then(|m| m.selected()) {
            self.menu_scroll.scroll_to_item(index);
        }
        cx.notify();
    }
}

impl Focusable for SwitchesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The name of an agent.
pub fn agent_name(s: &SwitchStrings, agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => s.agent_claude,
        AgentKind::Codex => s.agent_codex,
        AgentKind::Other(id) => id.as_str(),
    }
}

/// The name and the line about a mode of `agent`, when this build knows it.
fn mode_words(
    s: &SwitchStrings,
    agent: AgentKind,
    mode: &str,
) -> Option<(&'static str, &'static str)> {
    let index = modes(agent).iter().position(|m| *m == mode)?;
    Some(match agent {
        AgentKind::Claude => (s.modes[index], s.mode_details[index]),
        AgentKind::Codex => (s.codex_modes[index], s.codex_mode_details[index]),
        AgentKind::Other(_) => return None,
    })
}

/// The name of a permission mode of `agent`; an unknown one as the engine
/// wrote it.
pub fn mode_name(s: &SwitchStrings, agent: AgentKind, mode: &str) -> SharedString {
    mode_words(s, agent, mode).map_or_else(
        || SharedString::from(mode.to_owned()),
        |(name, _)| name.into(),
    )
}

/// Why a change failed, in words.
pub fn reason(s: &SwitchStrings, error: ActionError) -> &'static str {
    match error {
        ActionError::Busy => s.reason_busy,
        ActionError::Unavailable => s.reason_unavailable,
        ActionError::Rejected => s.reason_rejected,
        ActionError::NotFound => s.reason_not_found,
        ActionError::Failed
        | ActionError::Unknown
        | ActionError::TooLarge
        | ActionError::Lost
        | ActionError::IdTaken
        | ActionError::PickUnsupported
        | ActionError::PickExpired => s.reason_failed,
    }
}

/// The words next to a switch of a session of `agent`, and whether they
/// report a failure.
pub fn note_text(s: &SwitchStrings, agent: AgentKind, note: &Note) -> (SharedString, bool) {
    match note {
        Note::ProviderLive => (s.move_live.into(), true),
        Note::NextStart => (s.note_next_start.into(), false),
        Note::Unknown => (s.note_unknown.into(), true),
        Note::Unsupported => (s.note_unsupported.into(), true),
        Note::OnWake => (s.note_on_wake.into(), false),
        Note::ModeChanged(mode) => (
            s.note_mode_changed
                .replace("{mode}", &mode_name(s, agent, mode))
                .into(),
            false,
        ),
        Note::Failed(error) => (
            s.note_failed.replace("{reason}", reason(s, *error)).into(),
            true,
        ),
    }
}

/// The words beside a mode in force that the stored one differs from, and
/// whether the mode shown is only possibly in force.
pub fn gap_text(s: &SwitchStrings, agent: AgentKind, gap: &ModeGap) -> (SharedString, bool) {
    let template = if gap.unsure {
        s.mode_gap_unsure
    } else {
        s.mode_gap
    };
    (
        template
            .replace("{mode}", &mode_name(s, agent, &gap.stored))
            .into(),
        gap.unsure,
    )
}

/// Why a row is greyed, in words.
pub fn blocked_text(s: &SwitchStrings, blocked: Blocked) -> &'static str {
    match blocked {
        Blocked::ProviderLive => s.move_live,
        Blocked::ProviderUnavailable => s.account_unavailable,
        Blocked::ProviderNeedsHandoff => s.move_handoff,
        Blocked::AgentLocked => s.agent_locked,
        Blocked::AgentNotRunnable => s.blocked_not_runnable,
        Blocked::AgentChangeUnsupported => s.blocked_change_unsupported,
        Blocked::AgentCannot => s.blocked_agent_cannot,
        Blocked::Refused => s.blocked_refused,
    }
}

/// What a switch of a session of `agent` shows as its value.
pub fn label_text(s: &SwitchStrings, agent: AgentKind, label: &Label) -> SharedString {
    match &label.value {
        LabelValue::Agent(agent) => agent_name(s, *agent).into(),
        LabelValue::Model(model) => {
            let name = model.clone().unwrap_or_else(|| s.default_model.to_owned());
            match &label.effort {
                Some(effort) => format!("{name} · {effort}").into(),
                None => name.into(),
            }
        }
        LabelValue::Mode(mode) => mode_name(s, agent, mode),
        LabelValue::Profile(profile) => format!(
            "{}: {}",
            s.mcp,
            profile.as_deref().unwrap_or(s.default_profile)
        )
        .into(),
    }
}

/// The main text and the detail of a row.
fn row_text(
    s: &SwitchStrings,
    agent: AgentKind,
    row: &Row,
    engine_line: impl Fn(&str) -> Option<String>,
) -> (SharedString, Option<SharedString>) {
    match &row.kind {
        RowKind::Heading(Heading::Providers) => (s.accounts.into(), None),
        RowKind::Provider { name, .. } => (name.clone().into(), None),
        RowKind::Heading(Heading::Models) => (s.heading_models.into(), None),
        RowKind::Heading(Heading::Effort) => (s.heading_effort.into(), None),
        RowKind::Agent(agent) => (agent_name(s, *agent).into(), None),
        RowKind::Model { name, .. } => (name.clone().into(), None),
        RowKind::Effort(level) => (level.clone().into(), None),
        // A mode this build has no words for: the engine's own line.
        RowKind::Mode(mode) => (
            mode_name(s, agent, mode),
            mode_words(s, agent, mode)
                .map(|(_, detail)| detail.into())
                .or_else(|| engine_line(mode).map(SharedString::from)),
        ),
        RowKind::Profile { name, servers } => (
            name.clone().into(),
            Some(s.servers.replace("{n}", &servers.to_string()).into()),
        ),
    }
}

fn switch_name(s: &SwitchStrings, switch: Switch) -> &'static str {
    match switch {
        Switch::Agent => s.agent,
        Switch::Model => s.model,
        Switch::Mode => s.mode,
        Switch::Mcp => s.mcp,
    }
}

fn switch_id(switch: Switch) -> &'static str {
    match switch {
        Switch::Agent => "switch-agent",
        Switch::Model => "switch-model",
        Switch::Mode => "switch-mode",
        Switch::Mcp => "switch-mcp",
    }
}

impl SwitchesView {
    fn menu_layer(
        &self,
        t: &NavakTokens,
        look: &FieldLook,
        side: Side,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let s = &self.strings.switches;
        let menu = self.model.menu()?;
        let selected = menu.selected();
        let armed = menu.armed();
        let agent = self.model.agent();
        let confirm = match agent {
            AgentKind::Claude => s.confirm_dangerous,
            AgentKind::Codex | AgentKind::Other(_) => s.confirm_codex_dangerous,
        };
        let view = cx.entity();
        let rows = menu.rows().iter().enumerate().map(|(index, row)| {
            let (text, detail) = row_text(s, agent, row, |mode| {
                self.model
                    .mode_info(mode)
                    .map(|info| info.description.clone())
                    .filter(|line| !line.is_empty())
            });
            if matches!(row.kind, RowKind::Heading(_)) {
                let text = if matches!(row.kind, RowKind::Heading(Heading::Models))
                    && let Some(account) = self.model.browsing_name()
                {
                    format!("{text} · {account}").into()
                } else {
                    text
                };
                return div()
                    .px(t.space.sm)
                    .pt(t.space.xs)
                    .text_role(t.font.caption)
                    .text_color(t.text.tertiary)
                    .truncate()
                    .child(text)
                    .into_any_element();
            }
            let chosen = selected == Some(index);
            let enabled = row.blocked.is_none();
            let detail = match (row.blocked, armed == Some(index)) {
                (Some(blocked), _) => Some(SharedString::from(blocked_text(s, blocked))),
                (None, true) => Some(match self.model.browsing_name() {
                    Some(name) if matches!(row.kind, RowKind::Model { .. }) => s
                        .move_confirm
                        .replace("{model}", text.as_ref())
                        .replace("{account}", name)
                        .into(),
                    _ => confirm.into(),
                }),
                (None, false) => detail,
            };
            let warn = armed == Some(index);
            let pick = view.clone();
            let hover = view.clone();
            let accessible = match &detail {
                Some(reason) => format!("{text} · {reason}"),
                None => text.to_string(),
            };
            div()
                .id(("switch-row", index))
                .role(gpui_kit::Role::MenuItem)
                .aria_label(accessible)
                .aria_selected(row.current)
                .when(chosen, |r| r.aria_active_descendant())
                .w_full()
                .flex()
                .items_center()
                .gap(t.space.sm)
                .px(t.space.sm)
                .py(t.space.xxs)
                .rounded(t.radius.sm)
                .border_l_2()
                // The highlighted row is marked twice, filled and with an
                // accent bar, so it shows in both themes and not by colour
                // alone.
                .when(chosen, |row| row.bg(look.raised).border_color(look.accent))
                .when(!chosen, |row| {
                    row.border_color(gpui_kit::transparent_black())
                })
                .when(enabled, |row| {
                    row.cursor_pointer()
                        .hover(|row| row.bg(look.raised))
                        .on_mouse_move(move |_, _, cx| {
                            hover.update(cx, |this, cx| {
                                if this.model.menu().and_then(|m| m.selected()) != Some(index) {
                                    this.model.select_row(index);
                                    cx.notify();
                                }
                            });
                        })
                        .on_click(move |_, window, cx| {
                            pick.update(cx, |this, cx| {
                                this.model.select_row(index);
                                this.pick(window, cx);
                            });
                        })
                })
                .child(
                    div()
                        .w(px_rems(14))
                        .flex_shrink_0()
                        .text_role(t.font.caption)
                        .text_color(t.text.accent)
                        .when(row.current, |mark| mark.child("✓")),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .text_role(t.font.body)
                                .text_color(if enabled { look.text } else { look.faint })
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(text),
                        )
                        .children(detail.map(|detail| {
                            div()
                                .text_role(t.font.caption)
                                .text_color(if warn { look.red } else { look.muted })
                                .child(detail)
                        })),
                )
                .into_any_element()
        });
        let status = match menu.status() {
            MenuStatus::Ready => None,
            MenuStatus::Loading => Some((s.loading, false)),
            MenuStatus::Failed => Some((s.failed_list, true)),
        }
        .map(|(line, error)| {
            div()
                .px(t.space.sm)
                .py(t.space.xs)
                .text_role(t.font.caption)
                .text_color(if error {
                    t.session.error.icon
                } else {
                    t.text.secondary
                })
                .child(line)
        });
        let warning = menu.cost_warning().then(|| {
            div()
                .px(t.space.sm)
                .py(t.space.xs)
                .rounded(t.radius.sm)
                .bg(t.surface.hover)
                .text_role(t.font.caption)
                .text_color(t.text.secondary)
                .child(s.cost_warning)
        });
        let close = view.clone();
        let panel = v_flex()
            .id("switch-menu")
            .role(gpui_kit::Role::Menu)
            .w(px_rems(MENU_WIDTH_PX))
            .p(r(4.))
            .gap(r(2.))
            .rounded(r(12.))
            .bg(look.well)
            .border_1()
            .border_color(look.line_strong)
            .font_family(ui_font())
            .when(!look.dark, |panel| panel.shadow(t.shadow.composer()))
            .occlude()
            .on_mouse_down_out(move |_, window, cx| {
                close.update(cx, |this, cx| this.close(window, cx));
            })
            .children(warning)
            .children(status)
            .child(
                v_flex()
                    .id("switch-options")
                    .max_h(r(280.))
                    .overflow_y_scroll()
                    .track_scroll(&self.menu_scroll)
                    .children(rows),
            )
            .child(
                div()
                    .px(t.space.sm)
                    .pt(t.space.xxs)
                    .border_t_1()
                    .border_color(look.line)
                    .text_role(t.font.caption)
                    .text_color(look.muted)
                    .child(s.menu_keys),
            );
        Some(
            deferred(
                anchored()
                    .anchor(match side {
                        Side::Start => Anchor::BottomLeft,
                        Side::End => Anchor::BottomRight,
                    })
                    .offset(gpui_kit::point(px(0.), px(-6.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(panel),
            )
            .with_priority(gpui_kit::base::POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    /// One switch as a chip of the field's bottom row.
    fn switch(
        &self,
        t: &NavakTokens,
        look: &FieldLook,
        switch: Switch,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = &self.strings.switches;
        let label = self.model.label(switch);
        let agent = self.model.agent();
        let open = self.model.menu().is_some_and(|m| m.switch() == switch);
        let text = label_text(s, agent, &label);
        let keys = KEYS
            .iter()
            .find(|entry| entry.action == SwitchKey::Open(switch))
            .map(|entry| entry.keys.replace('-', "+"));
        let tooltip: SharedString = match (&keys, label.locked) {
            (_, true) => s.agent_locked.into(),
            (Some(keys), false) => format!("{} · {keys}", switch_name(s, switch)).into(),
            (None, false) => switch_name(s, switch).into(),
        };
        let view = cx.entity();
        // Bypass of Claude Code, full access of Codex: never a plain chip.
        let dangerous = switch == Switch::Mode && self.model.full_access();
        let (lead, ink, weight, text_px): (Option<AnyElement>, _, _, f32) = match switch {
            Switch::Agent => (
                Some(agent_mark(look, agent)),
                look.text,
                look::MEDIUM,
                size::ROW,
            ),
            Switch::Model => (None, look.text2, FontWeight::NORMAL, size::ROW),
            Switch::Mode => match fit::mode_tone(dangerous) {
                fit::ModeTone::Warning => (
                    Some(
                        Icon::new(I::TriangleAlert)
                            .size(r(14.))
                            .text_color(t.attention.text)
                            .into_any_element(),
                    ),
                    t.attention.text,
                    look::MEDIUM,
                    size::CHIP,
                ),
                fit::ModeTone::Plain => (
                    Some(chip_icon(I::Eye, look)),
                    look.text2,
                    FontWeight::NORMAL,
                    size::CHIP,
                ),
            },
            Switch::Mcp => (
                Some(chip_icon(I::Network, look)),
                look.text2,
                FontWeight::NORMAL,
                size::CHIP,
            ),
        };
        // Only the model carries a caret: the agent and the model read as
        // one control, as the mode and the profile read as plain settings.
        let caret =
            (switch == Switch::Model && !label.locked).then(|| chip_icon(I::ChevronDown, look));
        let gap = if switch == Switch::Agent { 7. } else { 6. };
        // A narrow row gives words up (see `fit`): the agent's name first,
        // then the mode's and the profile's (never a dangerous mode's); the
        // tooltip then says them.
        let room = self.fit.get().room;
        let named = fit::shows_words(room, switch, dangerous);
        let shortens = fit::shortens(room, switch);
        let tooltip: SharedString = if named && switch != Switch::Model {
            tooltip
        } else {
            format!("{text} · {tooltip}").into()
        };
        let button = Button::new(switch_id(switch))
            .accessibility_label(format!("{} · {text}", switch_name(s, switch)))
            .when(switch == Switch::Model, |b| b.max_w(r(170.)))
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(if open { look.text } else { ink })
                    .hover_foreground(look.text)
                    .hover(look.raised)
                    .active(look.raised),
            )
            .when(open, |button| button.bg(look.raised))
            .when(shortens, |button| button.flex_shrink(1.).min_w_0())
            .h(r(look::CHIP_H))
            .px(r(8.))
            .rounded(px(look::CHIP_RADIUS))
            .child(
                h_flex()
                    .min_w_0()
                    .gap(r(gap))
                    .items_center()
                    .children(lead)
                    .when(named, |chip| {
                        chip.child(
                            div()
                                .min_w_0()
                                .text_size(r(text_px))
                                .line_height(r(size::LINE))
                                .font_weight(weight)
                                .whitespace_nowrap()
                                .when(switch == Switch::Model, |text| text.truncate())
                                .child(text),
                        )
                    })
                    .children(caret),
            )
            .tooltip(tooltip)
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.open(switch, window, cx));
            });
        let side = placement(switch);
        h_flex()
            .when(shortens, |chip| chip.flex_shrink(1.).min_w_0())
            .when(!shortens, |chip| chip.flex_shrink_0())
            .gap(t.space.xxs)
            .items_center()
            .child(div().min_w_0().child(button).when(open, |anchor| {
                anchor.children(self.menu_layer(t, look, side, cx))
            }))
            .children(label.unguarded.then(|| unguarded_mark(s, look)))
            .into_any_element()
    }

    /// The mark of a session on a custom provider: its short name, or its
    /// icon alone in a narrow row; nothing on the agent's own sign-in.
    fn provider_mark(&self, look: &FieldLook) -> Option<AnyElement> {
        let name = self.model.provider_label()?;
        let tooltip: SharedString = self
            .strings
            .switches
            .provider
            .replace("{provider}", &name)
            .into();
        let named = fit::provider_named(self.fit.get().room);
        Some(
            h_flex()
                .id("switch-provider")
                .role(gpui_kit::Role::Label)
                .aria_label(tooltip.clone())
                .max_w(r(120.))
                .flex_shrink_0()
                .h(r(look::CHIP_H))
                .px(r(6.))
                .gap(r(6.))
                .items_center()
                .child(
                    Icon::new(IconName::Globe)
                        .size(r(14.))
                        .text_color(look.muted),
                )
                .when(named, |mark| {
                    mark.child(
                        div()
                            .text_size(r(size::CHIP))
                            .line_height(r(size::LINE))
                            .text_color(look.text2)
                            .min_w_0()
                            .truncate()
                            .child(name),
                    )
                })
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                })
                .into_any_element(),
        )
    }

    /// What is said about the switches now: a change on its way, the
    /// mode in force differing from the stored one, a failure. Above the
    /// row, so the row itself keeps its place.
    fn notes(&self, look: &FieldLook) -> Vec<AnyElement> {
        let s = &self.strings.switches;
        let agent = self.model.agent();
        let mut lines = Vec::new();
        for switch in self.model.shown() {
            let label = self.model.label(*switch);
            let name = switch_name(s, *switch);
            let mut said: Vec<(SharedString, bool)> = Vec::new();
            if label.pending {
                said.push((s.applying.into(), false));
            }
            if let Some(gap) = label.mode_gap.as_ref() {
                said.push(gap_text(s, agent, gap));
            }
            if let Some(note) = label.note.as_ref() {
                said.push(note_text(s, agent, note));
            }
            for (line, warn) in said {
                lines.push(
                    div()
                        .text_size(r(size::CAPTION))
                        .line_height(r(size::LINE))
                        .text_color(if warn { look.red } else { look.muted })
                        .child(format!("{name}: {line}"))
                        .into_any_element(),
                );
            }
        }
        lines
    }
}

/// Which end of the field's bottom row a switch stands at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// After the paperclip: how the agent may act.
    Start,
    /// Before the send button: who answers.
    End,
}

/// The end of the row `switch` stands at: the permission mode and the MCP
/// profile at the start, the agent and its model at the end.
pub fn placement(switch: Switch) -> Side {
    match switch {
        Switch::Mode | Switch::Mcp => Side::Start,
        Switch::Agent | Switch::Model => Side::End,
    }
}

/// `shown` split by [`placement`], each end in reading order: mode before
/// profile, agent before model.
pub fn by_side(shown: &[Switch]) -> (Vec<Switch>, Vec<Switch>) {
    let order = |switch: &Switch| match switch {
        Switch::Mode => 0,
        Switch::Mcp => 1,
        Switch::Agent => 2,
        Switch::Model => 3,
    };
    let mut shown = shown.to_vec();
    shown.sort_by_key(order);
    shown
        .into_iter()
        .partition(|switch| placement(*switch) == Side::Start)
}

fn chip_icon(icon: I, look: &FieldLook) -> AnyElement {
    Icon::new(icon)
        .size(r(14.))
        .text_color(look.muted)
        .into_any_element()
}

/// The agent's mark on a round plate: a letter for Claude Code, a prompt
/// for Codex.
fn agent_mark(look: &FieldLook, agent: AgentKind) -> AnyElement {
    let (glyph, ink, plate, mono) = look.agent_mark(agent);
    let side = look::AGENT_MARK;
    div()
        .flex_shrink_0()
        .size(r(side))
        .rounded(px(side / 2.))
        .bg(plate)
        .flex()
        .items_center()
        .justify_center()
        .text_color(ink)
        .font_weight(FontWeight::BOLD)
        .line_height(r(side))
        .text_size(r(if mono { side * 0.5 } else { side * 0.6 }))
        .when(mono, |mark| mark.font_family(mono_font()))
        .child(glyph)
        .into_any_element()
}

/// The mark beside the mode of a session the outbox does not guard: in the
/// colour of things that want a look, not of errors, since the owner chose
/// it in the settings. The reason is its tooltip and its name for screen
/// readers.
fn unguarded_mark(s: &SwitchStrings, look: &FieldLook) -> AnyElement {
    let why = s.outbox_unguarded_why;
    h_flex()
        .id("switch-outbox-unguarded")
        .aria_label(why)
        .gap(r(4.))
        .items_center()
        .text_size(r(size::CAPTION))
        .text_color(look.amber)
        .whitespace_nowrap()
        .child(Icon::new(IconName::Info).size(r(12.)))
        .child(s.outbox_unguarded)
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(why).build(window, cx)
        })
        .into_any_element()
}

/// The least room between the row's two ends.
const SPACER_MIN_PX: f32 = 8.;

/// After a layout of the row: the room its chips left decides how many
/// words it shows; a change redraws.
fn measure(
    shared: fit::SharedFit,
    spacer_at: usize,
) -> impl Fn(Vec<gpui_kit::Bounds<gpui_kit::Pixels>>, &mut Window, &mut App) + 'static {
    move |bounds, window, _| {
        let Some((row, chips)) = bounds.split_last() else {
            return;
        };
        let (Some(first), Some(last), Some(spacer)) =
            (chips.first(), chips.last(), chips.get(spacer_at))
        else {
            return;
        };
        let rem = f32::from(window.rem_size());
        let row_px = f32::from(row.size.width);
        let free = fit::free_room(
            row_px,
            f32::from(last.right() - first.left()),
            f32::from(spacer.size.width),
            SPACER_MIN_PX * rem / crate::theme::metrics::REFERENCE_REM_PX,
        );
        let before = shared.get();
        let after = fit::next(before, row_px, free);
        shared.set(after);
        if after.room != before.room {
            window.refresh();
        }
    }
}

impl Render for SwitchesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_focus(window, cx);
        if self.model.loaded()
            && let Some(probe) = &self.probe
        {
            probe.start(cx.entity(), window);
        }
        let t = *cx.tokens();
        let look = FieldLook::of(&t);
        if self.model.session().is_none() {
            return div().id("switches").into_any_element();
        }
        let (start, end) = by_side(self.model.shown());
        let spacer_at = start.len();
        let start: Vec<AnyElement> = start
            .into_iter()
            .map(|switch| self.switch(&t, &look, switch, cx))
            .collect();
        let end: Vec<AnyElement> = end
            .into_iter()
            .map(|switch| self.switch(&t, &look, switch, cx))
            .collect();
        let notes = self.notes(&look);
        let provider = self.provider_mark(&look);
        v_flex()
            .id("switches")
            .role(gpui_kit::Role::Group)
            .key_context(MENU_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &SwitchNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SwitchPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SwitchPick, window, cx| this.pick(window, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let keystroke = &event.keystroke;
                if this.model.menu().is_some()
                    && !keystroke.modifiers.modified()
                    && pick_key(&keystroke.key)
                {
                    cx.stop_propagation();
                    this.pick_from(event.is_held, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SwitchClose, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &OpenAgentSwitch, window, cx| {
                this.open(Switch::Agent, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenModelSwitch, window, cx| {
                this.open(Switch::Model, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenModeSwitch, window, cx| {
                this.open(Switch::Mode, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenMcpSwitch, window, cx| {
                this.open(Switch::Mcp, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenEffortSwitch, window, cx| {
                this.open_effort(window, cx);
            }))
            .aria_label(self.strings.switches.label)
            .w_full()
            .min_w_0()
            .font_family(ui_font())
            .when(!notes.is_empty(), |column| {
                column.child(v_flex().px(r(8.)).pb(r(2.)).children(notes))
            })
            .child(
                h_flex()
                    .relative()
                    .w_full()
                    .min_w_0()
                    // Past the last step a chip is cut, never drawn over the
                    // field's buttons.
                    .overflow_hidden()
                    .gap(r(2.))
                    .items_center()
                    .children(start)
                    .child(div().flex_1().min_w(r(SPACER_MIN_PX)))
                    .children(provider)
                    .children(end)
                    // Last: as wide as the row, for the measure below.
                    .child(canvas(|_, _, _| (), |_, _, _, _| {}).absolute().size_full())
                    .on_children_prepainted(measure(self.fit.clone(), spacer_at)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choosing_a_row_is_left_to_the_key_handler_that_sees_repeats() {
        // A binding turns a held key's repeats into fresh actions, which
        // would confirm the dangerous mode without a second press.
        let picks = bindings()
            .iter()
            .filter(|binding| binding.action().partial_eq(&SwitchPick))
            .count();
        assert_eq!(picks, 0, "Enter or Space bound as an action");
        for keys in ["enter", "space"] {
            assert!(pick_key(keys), "{keys}");
        }
        assert!(!pick_key("down"));
    }

    #[test]
    fn how_the_agent_may_act_starts_the_row_and_who_answers_ends_it() {
        let (start, end) = by_side(Switch::shown_for(AgentKind::Claude));
        assert_eq!(start, vec![Switch::Mode, Switch::Mcp]);
        assert_eq!(end, vec![Switch::Agent, Switch::Model]);
        // Codex has no MCP profile: the row keeps the same ends.
        let (start, end) = by_side(Switch::shown_for(AgentKind::Codex));
        assert_eq!(start, vec![Switch::Mode]);
        assert_eq!(end, vec![Switch::Agent, Switch::Model]);
    }

    #[test]
    fn the_unguarded_mark_says_why_and_how_back_in_both_languages() {
        for s in [&strings::SWITCHES_EN, &strings::SWITCHES_RU] {
            assert!(!s.outbox_unguarded.is_empty());
            assert!(s.outbox_unguarded_why.contains("allow_unguarded_modes"));
            // It names the mode that brings the check back as the menu does.
            assert!(s.outbox_unguarded_why.contains(s.codex_modes[0]));
        }
    }

    #[test]
    fn both_modes_are_named_in_both_languages() {
        let gap = ModeGap {
            stored: "plan".to_owned(),
            unsure: false,
        };
        for s in [&strings::SWITCHES_EN, &strings::SWITCHES_RU] {
            let (line, unsure) = gap_text(s, AgentKind::Claude, &gap);
            assert!(line.contains(s.modes[0]), "{line}");
            assert!(!unsure);
            let (line, unsure) = gap_text(
                s,
                AgentKind::Claude,
                &ModeGap {
                    unsure: true,
                    ..gap.clone()
                },
            );
            assert!(
                line.contains(s.modes[0]) && !line.contains("{mode}"),
                "{line}"
            );
            assert!(unsure);
        }
    }

    #[test]
    fn codex_presets_have_their_own_names_and_never_borrow_claude_s() {
        for s in [&strings::SWITCHES_EN, &strings::SWITCHES_RU] {
            for (index, mode) in crate::switches::CODEX_MODES.iter().enumerate() {
                let name = mode_name(s, AgentKind::Codex, mode);
                assert_eq!(name.as_ref(), s.codex_modes[index]);
                assert!(!s.codex_mode_details[index].is_empty());
            }
            // `auto` is a mode of both, under different names.
            assert_ne!(
                mode_name(s, AgentKind::Codex, "auto"),
                mode_name(s, AgentKind::Claude, "auto")
            );
            // A Claude mode in a Codex session is shown as the engine wrote it.
            assert_eq!(mode_name(s, AgentKind::Codex, "plan").as_ref(), "plan");
            let (line, _) = note_text(
                s,
                AgentKind::Codex,
                &Note::ModeChanged("full-access".to_owned()),
            );
            assert!(line.contains(s.codex_modes[2]), "{line}");
        }
    }
}

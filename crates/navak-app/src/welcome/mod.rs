//! The window's empty states, in place of the session area: the first
//! start (no session yet), no agent CLI on this computer, and the engine
//! not connected before any list came in.
//!
//! Which one shows is decided without the interface ([`welcome_of`]). The
//! first start asks the engine once which agents can start a session
//! ([`crate::new_session::NewSession::check_agents`]) and lists them; with
//! none, the screen says how to install one and offers to check again.
//! Every action has its key: `Ctrl+N` starts a session, `Ctrl+K` lists the
//! commands, `Ctrl+,` opens the settings, `Ctrl+/` shows the keys.

pub mod strings;

use gpui_kit::component::{IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use navak_core::model::AgentKind;

use crate::engine::{LinkState, UnavailableReason};
use crate::i18n::Strings;
use crate::new_session::{AgentRow, Availability};
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, px_rems};
use crate::ui::{ButtonKind, button, key, key_on_solid};
use crate::window::MainWindow;

gpui_kit::actions!(
    welcome,
    [
        /// Asks the engine again which agents can start a session.
        CheckAgents,
    ]
);

/// The width of the empty state's column.
const COLUMN_PX: u16 = 460;

/// Which empty state the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Welcome {
    /// No list came in and the engine cannot be reached.
    EngineDown(UnavailableReason),
    /// Connected, no session at all yet.
    FirstRun,
    /// Connected, no session, and no agent can start one.
    NoCli,
}

/// The empty state for this link, list and agents, if any: `loaded` says
/// the session list came in, `sessions` how many it holds,
/// `no_agent_can_start` that every agent was answered missing.
pub fn welcome_of(
    link: &LinkState,
    loaded: bool,
    sessions: usize,
    no_agent_can_start: bool,
) -> Option<Welcome> {
    match link {
        LinkState::Unavailable(reason) if !loaded => Some(Welcome::EngineDown(*reason)),
        LinkState::Connected { .. } if loaded && sessions == 0 => Some(if no_agent_can_start {
            Welcome::NoCli
        } else {
            Welcome::FirstRun
        }),
        _ => None,
    }
}

/// The install command shown for an agent whose CLI is missing.
pub fn install_command(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => strings::INSTALL_CLAUDE_COMMAND,
        AgentKind::Codex => strings::INSTALL_CODEX_COMMAND,
        // An added agent is installed by its own instructions.
        AgentKind::Other(_) => "",
    }
}

impl MainWindow {
    /// The empty state the window shows now, if any.
    pub(crate) fn welcome(&self, cx: &gpui_kit::App) -> Option<Welcome> {
        let sidebar = self.sidebar().read(cx);
        welcome_of(
            self.link(),
            sidebar.is_loaded(),
            sidebar.listed().len(),
            self.new_session.no_agent_can_start(),
        )
    }

    /// `CheckAgents`: asks the engine again which agents can start one.
    pub(crate) fn check_agents(
        &mut self,
        _: &CheckAgents,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asks = self.new_session.check_agents();
        if asks.is_empty() {
            return;
        }
        for ask in asks {
            self.send_new_session(ask, window, cx);
        }
        cx.notify();
    }

    /// The empty state `welcome`, in place of the session area. The first
    /// time the agents are not known yet, they are asked for.
    pub(crate) fn welcome_view(
        &mut self,
        welcome: Welcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !matches!(welcome, Welcome::EngineDown(_)) && self.new_session.agents().is_empty() {
            cx.defer_in(window, |this, window, cx| {
                this.check_agents(&CheckAgents, window, cx);
            });
        }
        let tokens = *cx.tokens();
        let strings = self.strings();
        let link = crate::window::link_text(strings, self.link());
        render(strings, &tokens, welcome, self.new_session.agents(), &link)
    }
}

/// The empty state drawn: see the module documentation.
pub fn render(
    strings: &Strings,
    t: &NavakTokens,
    welcome: Welcome,
    agents: &[AgentRow],
    link: &str,
) -> AnyElement {
    let s = &strings.welcome;
    let (icon, title, hint) = match welcome {
        Welcome::FirstRun => (
            gpui_kit::component::Icon::new(gpui_kit::assets::IconName::SquarePen),
            s.first_title,
            s.first_hint,
        ),
        Welcome::NoCli => (
            gpui_kit::component::Icon::new(IconName::TriangleAlert),
            s.no_cli_title,
            s.no_cli_hint,
        ),
        Welcome::EngineDown(_) => (
            gpui_kit::component::Icon::new(IconName::CircleAlert),
            s.engine_title,
            s.engine_hint,
        ),
    };
    let tile_color = match welcome {
        Welcome::FirstRun => t.text.secondary,
        Welcome::NoCli => t.attention.text,
        Welcome::EngineDown(_) => t.session.error.icon,
    };
    let mut column = v_flex()
        .w(px_rems(COLUMN_PX))
        .max_w_full()
        .gap(px_rems(6))
        .child(
            div()
                .size(px_rems(40))
                .mb(px_rems(10))
                .flex()
                .items_center()
                .justify_center()
                .rounded(t.radius.row)
                .border_1()
                .border_color(t.border.strong)
                .bg(t.surface.raised)
                .child(crate::ui::icon(icon, 18, tile_color)),
        )
        .child(
            div()
                .text_role(t.font.title)
                .text_color(t.text.primary)
                .child(title),
        )
        .child(
            div()
                .text_role(t.font.body)
                .text_color(t.text.tertiary)
                .child(hint),
        );
    match welcome {
        Welcome::FirstRun => {
            column = column
                .child(
                    h_flex().mt(px_rems(16)).child(
                        button(t, ButtonKind::Primary, s.new_session)
                            .id("welcome-new-session")
                            .cursor_pointer()
                            .child(caps_on_solid(t, crate::new_session::view::NEW_SESSION_KEYS))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(
                                    Box::new(crate::new_session::view::StartNewSession),
                                    cx,
                                );
                            }),
                    ),
                )
                .child(agents_card(strings, t, agents, false));
        }
        Welcome::NoCli => {
            column = column.child(agents_card(strings, t, agents, true));
        }
        Welcome::EngineDown(_) => {
            column = column.child(engine_card(strings, t, link));
        }
    }
    let keys = [
        (s.keys_palette, crate::commands::keymap::PALETTE_KEYS),
        (s.keys_settings, crate::settings_view::SHOW_SETTINGS_KEYS),
        (s.keys_map, crate::commands::keymap::KEYS_SCREEN_KEYS),
    ];
    column = column.child(
        v_flex()
            .mt(px_rems(18))
            .pt(px_rems(6))
            .border_t_1()
            .border_color(t.border.hairline)
            .children(keys.into_iter().map(|(what, keys)| {
                h_flex()
                    .h(px_rems(30))
                    .items_center()
                    .gap(px_rems(4))
                    .child(
                        div()
                            .flex_1()
                            .text_role(t.font.body)
                            .text_color(t.text.secondary)
                            .child(what),
                    )
                    .children(caps(keys).into_iter().map(|cap| key(t, cap)))
            })),
    );
    v_flex()
        .id("welcome")
        .size_full()
        .min_w_0()
        .items_center()
        .justify_center()
        .overflow_y_scroll()
        .px(px_rems(24))
        .bg(t.surface.canvas)
        .child(column)
        .into_any_element()
}

/// The caps of keys in the key table's spelling (`ctrl-,` → `Ctrl`, `,`).
pub fn caps(keys: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = keys;
    while !rest.is_empty() {
        // A `-` right at the start is the key itself (`ctrl--`).
        let first = rest.chars().next().map_or(0, char::len_utf8);
        match rest[first..].find('-').map(|at| at + first) {
            Some(at) => {
                out.push(cap_name(&rest[..at]));
                rest = &rest[at + 1..];
            }
            None => {
                out.push(cap_name(rest));
                rest = "";
            }
        }
    }
    out
}

fn cap_name(part: &str) -> String {
    match part {
        "ctrl" => "Ctrl".to_owned(),
        "alt" => "Alt".to_owned(),
        "shift" => "Shift".to_owned(),
        "enter" => "Enter".to_owned(),
        "escape" => "Esc".to_owned(),
        other => other.to_uppercase(),
    }
}

fn caps_on_solid(t: &NavakTokens, keys: &str) -> Div {
    h_flex()
        .gap(px_rems(3))
        .children(caps(keys).into_iter().map(|cap| key_on_solid(t, cap)))
}

/// A card with a hairline between its rows.
fn card(t: &NavakTokens, heading: Option<&'static str>, rows: Vec<AnyElement>) -> Div {
    let last = rows.len().saturating_sub(1);
    v_flex()
        .mt(px_rems(20))
        .w_full()
        .rounded(t.radius.card)
        .border_1()
        .border_color(t.card.border)
        .bg(t.surface.raised)
        .shadow(t.shadow.card())
        .children(heading.map(|heading| {
            div()
                .px(px_rems(14))
                .pt(px_rems(10))
                .pb(px_rems(4))
                .text_role(t.font.caption)
                .text_color(t.text.tertiary)
                .child(heading)
        }))
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .w_full()
                .when(index < last, |row| {
                    row.border_b_1().border_color(t.border.hairline)
                })
                .child(row)
        }))
}

fn code_line(t: &NavakTokens, label: &'static str, command: &'static str) -> Div {
    h_flex()
        .flex_wrap()
        .gap(px_rems(8))
        .items_center()
        .child(
            div()
                .text_role(t.font.caption)
                .text_color(t.text.tertiary)
                .child(label),
        )
        .child(
            div()
                .px(px_rems(6))
                .py(px_rems(1))
                .rounded(t.radius.sm)
                .bg(t.surface.well)
                .border_1()
                .border_color(t.border.hairline)
                .text_role(t.font.code)
                .text_color(t.text.primary)
                .child(command),
        )
}

fn agents_card(strings: &Strings, t: &NavakTokens, agents: &[AgentRow], retry: bool) -> Div {
    let s = &strings.welcome;
    let rows: Vec<AnyElement> = agents
        .iter()
        .map(|row| {
            let (status, color): (&str, Hsla) = match row.availability {
                Availability::Ready => (s.found, t.signal.success),
                Availability::Checking => (s.checking, t.text.tertiary),
                Availability::Missing(missing) => (
                    crate::new_session::view::missing_text(strings, missing),
                    t.attention.text,
                ),
            };
            let install = matches!(row.availability, Availability::Missing(_)).then(|| {
                let label = match row.agent {
                    AgentKind::Claude => s.install_claude,
                    AgentKind::Codex => s.install_codex,
                    AgentKind::Other(id) => id.as_str(),
                };
                code_line(t, label, install_command(row.agent))
            });
            v_flex()
                .px(px_rems(14))
                .py(px_rems(10))
                .gap(px_rems(6))
                .child(
                    h_flex()
                        .gap(px_rems(10))
                        .items_center()
                        .child(crate::agent_mark::mark(t, row.agent))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_role(t.font.strong)
                                .text_color(t.text.primary)
                                .child(crate::switches_view::agent_name(
                                    &strings.switches,
                                    row.agent,
                                )),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .gap(px_rems(6))
                                .items_center()
                                .child(div().size(px_rems(6)).rounded_full().bg(color))
                                .child(
                                    div()
                                        .text_role(t.font.caption)
                                        .text_color(
                                            if matches!(row.availability, Availability::Missing(_))
                                            {
                                                t.attention.text
                                            } else {
                                                t.text.secondary
                                            },
                                        )
                                        .child(SharedString::from(status)),
                                ),
                        ),
                )
                .children(install)
                .into_any_element()
        })
        .collect();
    let mut card = card(t, Some(s.agents), rows);
    if retry {
        card = card.child(
            h_flex()
                .px(px_rems(14))
                .py(px_rems(10))
                .border_t_1()
                .border_color(t.border.hairline)
                .child(
                    button(t, ButtonKind::Secondary, s.check_again)
                        .id("welcome-check-again")
                        .cursor_pointer()
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(CheckAgents), cx);
                        }),
                ),
        );
    }
    card
}

fn engine_card(strings: &Strings, t: &NavakTokens, link: &str) -> Div {
    let s = &strings.welcome;
    card(
        t,
        None,
        vec![
            h_flex()
                .px(px_rems(14))
                .py(px_rems(10))
                .gap(px_rems(10))
                .items_center()
                .child(
                    div()
                        .flex_none()
                        .size(px_rems(8))
                        .rounded_full()
                        .bg(t.session.error.icon),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_role(t.font.body)
                        .text_color(t.text.primary)
                        .child(SharedString::from(link.to_string())),
                )
                .into_any_element(),
            div()
                .px(px_rems(14))
                .py(px_rems(10))
                .child(code_line(t, s.engine_start, strings::ENGINE_START_COMMAND))
                .into_any_element(),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> LinkState {
        LinkState::Connected {
            engine_version: String::new(),
        }
    }

    #[test]
    fn a_first_start_shows_until_the_first_session() {
        assert_eq!(
            welcome_of(&connected(), true, 0, false),
            Some(Welcome::FirstRun)
        );
        assert_eq!(welcome_of(&connected(), true, 3, false), None);
        assert_eq!(
            welcome_of(&connected(), false, 0, false),
            None,
            "the list is still coming"
        );
    }

    #[test]
    fn no_cli_shows_only_when_every_agent_was_answered_missing() {
        assert_eq!(
            welcome_of(&connected(), true, 0, true),
            Some(Welcome::NoCli)
        );
        assert_eq!(welcome_of(&connected(), true, 2, true), None);
    }

    #[test]
    fn the_engine_down_shows_only_before_any_list() {
        let down = LinkState::Unavailable(UnavailableReason::NotRunning);
        assert_eq!(
            welcome_of(&down, false, 0, false),
            Some(Welcome::EngineDown(UnavailableReason::NotRunning))
        );
        // A list already in stays on screen; the status bar says the rest.
        assert_eq!(welcome_of(&down, true, 4, false), None);
        assert_eq!(welcome_of(&LinkState::Connecting, false, 0, false), None);
        assert_eq!(welcome_of(&LinkState::Reconnecting, true, 0, false), None);
    }

    #[test]
    fn caps_read_the_key_table() {
        assert_eq!(caps("ctrl-,"), ["Ctrl", ","]);
        assert_eq!(caps("ctrl-n"), ["Ctrl", "N"]);
        assert_eq!(caps("ctrl-/"), ["Ctrl", "/"]);
        assert_eq!(caps("ctrl--"), ["Ctrl", "-"]);
    }
}

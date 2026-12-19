//! Owner-facing comparison and decisions for a single native browser port.
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    Context, Div, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div,
};
use navak_ipc::{
    BrowserPairPort, BrowserPairRequest as Request, BrowserPairState, NativeBrowserFamily,
};

use super::{
    Action, Page,
    browsers::{Choice, Problem, comparison},
};
use crate::requests::display::label;
use crate::settings_view::{
    SettingsView,
    section::{SectionCx, group},
};
use crate::theme::{TextRoleStyle as _, px_rems};

#[derive(Debug)]
pub(super) struct Words {
    entry: &'static str,
    heading: &'static str,
    back: &'static str,
    refresh: &'static str,
    empty: &'static str,
    loading: &'static str,
    offline: &'static str,
    refused: &'static str,
    incompatible: &'static str,
    stopped: &'static str,
    unknown: &'static str,
    available: &'static str,
    paired: &'static str,
    compare: &'static str,
    confirmed: &'static str,
    invalid: &'static str,
    offer: &'static str,
    decline: &'static str,
    confirm: &'static str,
    resume: &'static str,
    legacy_block: &'static str,
    applying: &'static str,
    revoke: &'static str,
    code: &'static str,
}

pub(super) const EN: Words = Words {
    entry: "Browser pairing",
    heading: "Browsers",
    back: "Back to devices",
    refresh: "Refresh",
    empty: "Open the Navak extension in your browser to pair it.",
    loading: "Checking browser connections…",
    offline: "Browser connections are unavailable.",
    refused: "The change was not accepted. Refresh the list.",
    incompatible: "Browser pairing requires an engine with IPC 1.81 or later.",
    stopped: "Browser control is stopped.",
    unknown: "Browser",
    available: "Not paired",
    paired: "Paired",
    compare: "Compare all eight digits with the code in the extension, then confirm there.",
    confirmed: "Confirmed in the extension. Check that all eight digits match.",
    invalid: "The comparison code is unavailable.",
    offer: "Request a code",
    decline: "Decline",
    confirm: "Codes match · Pair",
    resume: "Codes match · Resume",
    legacy_block: "Update or disconnect the older browser connection to resume.",
    applying: "Waiting for the extension.",
    revoke: "Unpair",
    code: "Comparison code",
};
pub(super) const RU: Words = Words {
    entry: "Сопряжение браузеров",
    heading: "Браузеры",
    back: "К устройствам",
    refresh: "Обновить",
    empty: "Откройте расширение Navak в браузере, чтобы связать его.",
    loading: "Проверяем подключения браузеров…",
    offline: "Подключения браузеров недоступны.",
    refused: "Не удалось применить действие. Обновите список.",
    incompatible: "Для сопряжения браузеров нужен движок с IPC 1.81 или новее.",
    stopped: "Управление браузером остановлено.",
    unknown: "Браузер",
    available: "Не связан",
    paired: "Связан",
    compare: "Сверьте все восемь цифр с кодом в расширении и подтвердите его там.",
    confirmed: "Подтверждено в расширении. Проверьте, что все восемь цифр совпадают.",
    invalid: "Код для сверки недоступен.",
    offer: "Запросить код",
    decline: "Отклонить",
    confirm: "Коды совпадают · Связать",
    resume: "Коды совпадают · Возобновить",
    legacy_block: "Для возобновления обновите или отключите старое подключение браузера.",
    applying: "Ждём ответа расширения.",
    revoke: "Отозвать связь",
    code: "Код для сверки",
};

fn button(
    page: &Entity<Page>,
    scx: &SectionCx,
    cx: &mut Context<SettingsView>,
    choice: Choice,
    text: &'static str,
    spoken: String,
) -> Option<Div> {
    let action = Action::Browser(choice);
    let model = page.read(cx);
    let index = model
        .actions()
        .iter()
        .position(|candidate| *candidate == action)?;
    let id = SharedString::from(format!("browser-pair-{}-{index}", model.browsers.revision));
    let page = page.clone();
    let control = Button::new(id)
        .small()
        .ghost()
        .label(text)
        .accessibility_label(spoken)
        .on_click(cx.listener(move |view, _, window, cx| {
            if page.read(cx).actions().get(index) == Some(&action) {
                // The next browser state can remove the activated button.
                view.focus.focus(window, cx);
                view.activate_option(index, window, cx);
            }
        }));
    Some(super::view::focused_button(control, scx, index))
}

pub(super) fn entry(page: &Entity<Page>, scx: &SectionCx, cx: &mut Context<SettingsView>) -> Div {
    let s = &scx.strings.settings.devices.browsers;
    h_flex().children(button(page, scx, cx, Choice::Open, s.entry, s.entry.into()))
}

fn identity(port: &BrowserPairPort, ports: &[BrowserPairPort], s: &Words) -> String {
    let family = match port.family {
        NativeBrowserFamily::Chromium => "Chromium",
        NativeBrowserFamily::Firefox => "Firefox",
        NativeBrowserFamily::Unknown => s.unknown,
    };
    let start = port.port.char_indices().rev().nth(7).map_or(0, |(i, _)| i);
    let suffix = &port.port[start..];
    let visible_id = if ports
        .iter()
        .any(|p| p.port != port.port && p.port.ends_with(suffix))
    {
        &port.port
    } else {
        suffix
    };
    format!("{family} · {}", label(visible_id, 80))
}

// A controller using accessibility can retain the same public connection and offer identity as
// a rendered button. The comparison digits stay in the owner's label.
fn row_id(port: &BrowserPairPort) -> String {
    match &port.pairing {
        BrowserPairState::Available => format!("navak.browserpair.available/{}", port.port),
        BrowserPairState::Suspended { .. } => format!("navak.browserpair.stopped/{}", port.port),
        BrowserPairState::Recovering { ticket, .. } => {
            format!("navak.browserpair.recover/{}/{}", port.port, ticket.id)
        }
        BrowserPairState::Offered { ticket, .. } => {
            format!("navak.browserpair.offered/{}/{}", port.port, ticket.id)
        }
        BrowserPairState::Paired { grant } => {
            format!("navak.browserpair.paired/{}/{}", port.port, grant)
        }
    }
}

pub(super) fn screen(page: &Entity<Page>, scx: &SectionCx, cx: &mut Context<SettingsView>) -> Div {
    let s = &scx.strings.settings.devices.browsers;
    let t = scx.tokens;
    let model = &page.read(cx).browsers;
    let state = model.state.clone();
    let problem = model.problem;
    let actions = model.actions();
    let status = |line: &'static str| {
        div()
            .id("browser-pair-status")
            .role(gpui_kit::Role::Status)
            .accessibility_id(if line == s.stopped {
                "navak.browserpair.stopped"
            } else {
                "navak.browserpair.status"
            })
            .aria_label(line)
            .text_role(t.font.body)
            .text_color(t.text.secondary)
            .child(line)
            .test_support()
    };
    let mut screen = v_flex().w_full().min_w_0().gap(px_rems(12)).child(
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(px_rems(8))
            .children(button(page, scx, cx, Choice::Back, s.back, s.back.into()))
            .child(
                div()
                    .flex_1()
                    .text_role(t.font.title)
                    .text_color(t.text.primary)
                    .child(s.heading),
            )
            .children(button(
                page,
                scx,
                cx,
                Choice::Refresh,
                s.refresh,
                s.refresh.into(),
            )),
    );
    let Some(state) = state else {
        return screen.child(status(match problem {
            Some(Problem::Incompatible) => s.incompatible,
            Some(Problem::Offline) => s.offline,
            Some(Problem::Refused) => s.refused,
            None => s.loading,
        }));
    };
    if state.stopped {
        screen = screen.child(status(s.stopped));
    }
    if state.browser_ports.is_empty() {
        return if state.stopped {
            screen
        } else {
            screen.child(status(s.empty))
        };
    }
    let mut rows = Vec::new();
    for (row_index, port) in state.browser_ports.iter().enumerate() {
        let name = identity(port, &state.browser_ports, s);
        let mut row = v_flex()
            .min_w_0()
            .gap(px_rems(6))
            .px(px_rems(16))
            .py(px_rems(12))
            .child(
                div()
                    .text_role(t.font.strong)
                    .text_color(t.text.primary)
                    .child(name.clone()),
            );
        let caption = match &port.pairing {
            BrowserPairState::Available => s.available,
            BrowserPairState::Paired { .. } => s.paired,
            BrowserPairState::Suspended { legacy_port: true } => s.legacy_block,
            BrowserPairState::Suspended { legacy_port: false } => s.stopped,
            BrowserPairState::Offered { ticket, .. }
            | BrowserPairState::Recovering { ticket, .. } => {
                let waiting_for_port = matches!(
                    &port.pairing,
                    BrowserPairState::Recovering {
                        phase: navak_ipc::BrowserResumePhase::DesktopConfirmed,
                        ..
                    }
                );
                let confirmed = matches!(
                    &port.pairing,
                    BrowserPairState::Offered {
                        browser_confirmed: true,
                        ..
                    } | BrowserPairState::Recovering {
                        phase: navak_ipc::BrowserResumePhase::PopupConfirmed,
                        ..
                    }
                );
                if let Some(code) = comparison(ticket) {
                    let spoken = SharedString::from(format!("{} · {code} · {name}", s.code));
                    row = row.child(
                        div()
                            .id(("browser-pair-code", row_index))
                            .role(gpui_kit::Role::Label)
                            .accessibility_id(format!(
                                "navak.browserpair.code/{}/{}",
                                port.port, ticket.id
                            ))
                            .aria_label(spoken.clone())
                            // Windows UI Automation takes the name of a static label from its value.
                            .aria_value(spoken)
                            .text_role(t.font.title)
                            .text_color(t.text.primary)
                            .child(code)
                            .test_support(),
                    );
                    if waiting_for_port {
                        s.applying
                    } else if confirmed {
                        s.confirmed
                    } else {
                        s.compare
                    }
                } else {
                    s.invalid
                }
            }
        };
        row = row.child(
            div()
                .id(("browser-pair-port-status", row_index))
                .role(gpui_kit::Role::Status)
                .aria_label(format!("{name} · {caption}"))
                .text_role(t.font.body)
                .text_color(t.text.secondary)
                .child(caption),
        );
        let mut controls = h_flex().flex_wrap().items_center().gap(px_rems(6));
        for choice in &actions {
            let Choice::Change(_, request) = choice else {
                continue;
            };
            let (id, title) = match request {
                Request::Offer { port } => (port, s.offer),
                Request::Resume { port, .. } => (port, s.resume),
                Request::Decline { port, .. } => (port, s.decline),
                Request::Confirm { port, .. } => (port, s.confirm),
                Request::Revoke { port, .. } => (port, s.revoke),
                Request::List => continue,
            };
            if id == &port.port {
                let spoken = if let Request::Confirm { ticket, .. }
                | Request::Resume { ticket, .. } = request
                {
                    format!("{title} · {name} · {}", ticket.code)
                } else {
                    format!("{title} · {name}")
                };
                controls = controls.children(button(page, scx, cx, choice.clone(), title, spoken));
            }
        }
        let identity = SharedString::from(row_id(port));
        rows.push(
            row.id(identity.clone())
                .role(gpui_kit::Role::Group)
                .accessibility_id(identity)
                .aria_label(name)
                .child(controls)
                .into_any_element(),
        );
    }
    screen.child(group(t, rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessible_rows_bind_the_complete_port_offer_and_grant() {
        let mut p = BrowserPairPort {
            port: "port-a".into(),
            family: NativeBrowserFamily::Chromium,
            pairing: BrowserPairState::Available,
        };
        assert_eq!(row_id(&p), "navak.browserpair.available/port-a");
        p.pairing = BrowserPairState::Offered {
            ticket: navak_ipc::BrowserPairTicket {
                id: "ticket-b".into(),
                code: "01234567".into(),
            },
            browser_confirmed: false,
        };
        assert_eq!(row_id(&p), "navak.browserpair.offered/port-a/ticket-b");
        p.pairing = BrowserPairState::Paired {
            grant: "grant-c".into(),
        };
        assert_eq!(row_id(&p), "navak.browserpair.paired/port-a/grant-c");
    }

    #[test]
    fn browser_family_and_connection_remain_distinct_in_both_languages() {
        let port = |id: &str| BrowserPairPort {
            port: id.into(),
            family: NativeBrowserFamily::Unknown,
            pairing: BrowserPairState::Available,
        };
        let items = [port("aaaa12345678"), port("bbbb12345678")];
        for words in [&RU, &EN] {
            assert_ne!(
                identity(&items[0], &items, words),
                identity(&items[1], &items, words)
            );
            assert!(identity(&items[0], &items, words).contains(words.unknown));
        }
    }

    #[test]
    fn the_code_status_and_keyboard_ring_are_legible_in_both_themes() {
        use crate::theme::{color::contrast, embedded_themes};
        let themes = embedded_themes().unwrap();
        for theme in [&themes.light, &themes.dark] {
            let t = &theme.tokens;
            for surface in [t.surface.canvas, t.surface.raised] {
                assert!(
                    contrast(t.text.primary, surface) >= 4.5
                        && contrast(t.text.secondary, surface) >= 4.5
                );
                assert!(contrast(t.border.focus, surface) >= 3.);
            }
        }
    }
}

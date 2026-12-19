//! Appearance pairing. Each approval shows both endpoints and the whole comparison digest.
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    Context, Div, Entity, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div,
};
use navak_ipc::ThemePeerPhase;

use super::{
    Action, Page,
    theme_peer::{Choice, Problem},
};
use crate::settings_view::{SettingsView, section::SectionCx};
use crate::theme::{TextRoleStyle as _, px_rems};

#[derive(Debug)]
pub(super) struct Words {
    open: &'static str,
    heading: &'static str,
    show_details: &'static str,
    hide_details: &'static str,
    fingerprint_label: &'static str,
    theme_only: &'static str,
    with_colors: &'static str,
    local: &'static str,
    remote: &'static str,
    address_off: &'static str,
    new_offer: &'static str,
    copy: &'static str,
    copied: &'static str,
    paste: &'static str,
    cancel: &'static str,
    compare: &'static str,
    confirm: &'static str,
    keep: &'static str,
    revoke: &'static str,
    revoke_question: &'static str,
    expired: &'static str,
    refresh: &'static str,
    back: &'static str,
    busy: &'static str,
    invalid: &'static str,
    mismatch: &'static str,
    refused: &'static str,
    update: &'static str,
    states: [&'static str; 5],
}

pub(super) const EN: Words = Words {
    open: "Set up appearance sync",
    heading: "Appearance sync",
    show_details: "Show link details",
    hide_details: "Hide link details",
    fingerprint_label: "Fingerprint",
    theme_only: "Theme only",
    with_colors: "Theme, accent and tint",
    local: "This computer",
    remote: "Other computer",
    address_off: "Enable the HTTPS listener to create an invitation.",
    new_offer: "Create invitation",
    copy: "Copy my invitation",
    copied: "Invitation copied",
    paste: "Paste other invitation",
    cancel: "Cancel invitation",
    compare: "Compare the entire fingerprint on both computers.",
    confirm: "Fingerprints match — link",
    keep: "Keep link",
    revoke: "Unlink",
    revoke_question: "Unlink this computer?",
    expired: "Invitation expired",
    refresh: "Refresh status",
    back: "Back to devices",
    busy: "Checking…",
    mismatch: "Choose the same settings to share on both computers.",
    invalid: "Invalid invitation. Copy a new card from the other computer.",
    refused: "The change was not confirmed. Refresh the status.",
    update: "Theme sync needs IPC 1.64 or later. Color sync needs 1.66 or later.",
    states: [
        "Waiting for the other computer",
        "Connected",
        "Unavailable",
        "Incompatible",
        "Pair again",
    ],
};
pub(super) const RU: Words = Words {
    open: "Настроить обмен оформлением",
    heading: "Обмен оформлением",
    show_details: "Показать данные связи",
    hide_details: "Скрыть данные связи",
    fingerprint_label: "Отпечаток",
    theme_only: "Только тема",
    with_colors: "Тема, акцент и оттенок",
    local: "Этот компьютер",
    remote: "Другой компьютер",
    address_off: "Включите HTTPS в движке, чтобы создать приглашение.",
    new_offer: "Создать приглашение",
    copy: "Скопировать своё приглашение",
    copied: "Приглашение скопировано",
    paste: "Вставить чужое приглашение",
    cancel: "Отменить приглашение",
    compare: "Сверьте весь отпечаток на обоих компьютерах.",
    confirm: "Отпечатки совпадают — связать",
    keep: "Сохранить связь",
    revoke: "Разорвать связь",
    revoke_question: "Разорвать связь с этим компьютером?",
    expired: "Срок приглашения истёк",
    refresh: "Обновить статус",
    back: "К устройствам",
    busy: "Проверяем…",
    mismatch: "Выберите одинаковый состав приглашения на обоих компьютерах.",
    invalid: "Приглашение недействительно. Скопируйте новую карточку на другом компьютере.",
    refused: "Изменение не подтверждено. Обновите статус.",
    update: "Для обмена темой нужен IPC 1.64 или новее, для цветов — 1.66 или новее.",
    states: [
        "Ждём другой компьютер",
        "Подключено",
        "Недоступно",
        "Несовместимо",
        "Нужно связать заново",
    ],
};

fn button(
    page: &Entity<Page>,
    scx: &SectionCx,
    cx: &mut Context<SettingsView>,
    choice: Choice,
    title: &'static str,
    spoken: String,
) -> Option<Div> {
    let icon = match &choice {
        Choice::Back => Some(IconName::ArrowLeft),
        Choice::Refresh => Some(IconName::RefreshCw),
        Choice::Details(link) => Some(
            if page.read(cx).theme_peer.expanded.as_ref() == Some(link) {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
        ),
        _ => None,
    };
    let action = Action::Theme(choice);
    let index = page.read(cx).actions().iter().position(|a| a == &action)?;
    let page = page.clone();
    let control = Button::new(("theme-peer-action", index))
        .small()
        .ghost()
        .accessibility_label(spoken.clone())
        .on_click(cx.listener(move |view, _, window, cx| {
            if page.read(cx).actions().get(index) == Some(&action) {
                view.activate_option(index, window, cx);
            }
        }));
    let control = match icon {
        Some(icon) => control.icon(icon).tooltip(spoken),
        None => control.label(title),
    };
    Some(super::view::focused_button(control, scx, index))
}

pub(super) fn entry(page: &Entity<Page>, scx: &SectionCx, cx: &mut Context<SettingsView>) -> Div {
    let s = &scx.strings.settings.devices.theme;
    h_flex().children(button(page, scx, cx, Choice::Open, s.open, s.open.into()))
}

fn status(phase: ThemePeerPhase, s: &Words) -> &'static str {
    s.states[match phase {
        ThemePeerPhase::Waiting => 0,
        ThemePeerPhase::Connected => 1,
        ThemePeerPhase::Unavailable => 2,
        ThemePeerPhase::Incompatible => 3,
        ThemePeerPhase::NeedsPairing => 4,
    }]
}

fn fingerprint(link: &str) -> String {
    link.chars()
        .enumerate()
        .fold(String::new(), |mut out, (i, c)| {
            if i > 0 && i % 8 == 0 {
                out.push(' ');
            }
            out.push(c);
            out
        })
}

pub(super) fn screen(page: &Entity<Page>, scx: &SectionCx, cx: &mut Context<SettingsView>) -> Div {
    let s = &scx.strings.settings.devices.theme;
    let t = scx.tokens;
    let controls = || h_flex().w_full().flex_wrap().items_center().gap(px_rems(6));
    let text = |value: String| {
        div()
            .text_role(t.font.body)
            .text_color(t.text.primary)
            .child(value)
    };
    let caption = |value: String| {
        div()
            .text_role(t.font.caption)
            .text_color(t.text.secondary)
            .child(value)
    };
    let identity = |name: String, origin: &str, id: Option<&str>| {
        v_flex()
            .min_w_0()
            .gap(px_rems(3))
            .child(caption(name))
            .child(text(origin.into()).whitespace_normal())
            .children(id.map(|value| caption(format!("ID · {value}"))))
    };
    let actions = page.read(cx).theme_peer.actions();
    let heading = controls()
        .children(button(page, scx, cx, Choice::Back, s.back, s.back.into()))
        .child(
            div()
                .flex_1()
                .min_w_0()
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
        ));
    let mut screen = v_flex().w_full().min_w_0().gap(px_rems(10)).child(heading);
    let peer = &page.read(cx).theme_peer;
    let problem = peer.problem;
    let copied = peer.copied;
    let expanded = peer.expanded.clone();
    let state = peer.state.clone();
    let preview = peer.preview().cloned();
    if let Some(problem) = problem {
        let message = match problem {
            Problem::Incompatible => s.update,
            Problem::Invalid => s.invalid,
            Problem::ScopeMismatch => s.mismatch,
            Problem::Refused => s.refused,
            Problem::Offline => s.states[2],
        };
        screen = screen.child(
            div()
                .id("theme-peer-feedback")
                .role(gpui_kit::Role::Status)
                .aria_label(message)
                .child(text(message.into())),
        );
    }
    let Some(state) = state else {
        return if problem.is_none() {
            screen.child(caption(s.busy.into()))
        } else {
            screen
        };
    };
    let scope = |colors| if colors { s.with_colors } else { s.theme_only };
    let invitation = state
        .origin
        .as_ref()
        .filter(|_| state.offer.is_none())
        .map(|origin| {
            let invite = |choice, label: &'static str, cx: &mut Context<SettingsView>| {
                button(
                    page,
                    scx,
                    cx,
                    choice,
                    label,
                    format!("{} · {label}", s.new_offer),
                )
            };
            controls()
                .child(caption(s.new_offer.into()))
                .children(invite(Choice::Offer(origin.clone()), s.theme_only, cx))
                .children(invite(
                    Choice::OfferColors(origin.clone()),
                    s.with_colors,
                    cx,
                ))
        });
    screen = screen.child(
        controls()
            .justify_between()
            .child(identity(
                s.local.into(),
                state.origin.as_deref().unwrap_or(s.address_off),
                (state.offer.is_some() || expanded.is_some())
                    .then_some(state.installation.as_str()),
            ))
            .children(invitation),
    );
    if let Some(offer) = &state.offer {
        if let Ok(card) = serde_json::from_str::<navak_remote::theme_peer::Card>(&offer.card) {
            screen = screen.child(text(
                scope(card.v == navak_remote::theme_peer::COLORS_VERSION).into(),
            ));
        }
        if offer.expires_at <= super::pairing::now() {
            screen = screen.child(caption(s.expired.into()));
        }
        let copy = if copied { s.copied } else { s.copy };
        screen = screen.child(
            controls()
                .children(button(
                    page,
                    scx,
                    cx,
                    Choice::Copy(offer.id.clone()),
                    copy,
                    copy.into(),
                ))
                .children(button(
                    page,
                    scx,
                    cx,
                    Choice::Paste(offer.id.clone()),
                    s.paste,
                    s.paste.into(),
                ))
                .children(button(
                    page,
                    scx,
                    cx,
                    Choice::Cancel(offer.id.clone()),
                    s.cancel,
                    s.cancel.into(),
                )),
        );
        if let Some(p) = preview {
            let spoken = SharedString::from(p.link.clone());
            screen = screen
                .child(identity(s.remote.into(), &p.origin, Some(&p.installation)))
                .child(caption(s.compare.into()))
                .child(
                    div()
                        .id("theme-peer-fingerprint")
                        .role(gpui_kit::Role::Label)
                        .aria_label(spoken.clone())
                        .aria_value(spoken)
                        .text_role(t.font.strong)
                        .text_color(t.text.primary)
                        .child(fingerprint(&p.link))
                        .test_support(),
                )
                .child(controls().children(button(
                    page,
                    scx,
                    cx,
                    Choice::Confirm(offer.id.clone(), p.link, p.colors),
                    s.confirm,
                    format!("{} · {}", s.confirm, scope(p.colors)),
                )));
        }
    }
    for info in &state.peers {
        let link = &info.peer.link;
        let phase = status(info.phase, s);
        let details = expanded.as_ref() == Some(link);
        let toggle = if details {
            s.hide_details
        } else {
            s.show_details
        };
        let armed = actions.contains(&Choice::Revoke(link.clone()));
        let card = v_flex()
            .w_full()
            .min_w_0()
            .p(px_rems(10))
            .rounded(t.radius.card)
            .bg(t.surface.raised);
        let card = if details || armed {
            card
        } else {
            card.flex_row().flex_wrap().items_center().justify_between()
        };
        screen = screen.child(
            card.child(identity(
                format!("{phase} · {}", scope(info.peer.colors)),
                &info.peer.origin,
                details.then_some(info.peer.installation.as_str()),
            ))
            .children(details.then(|| {
                let spoken = SharedString::from(format!("{} · {link}", s.fingerprint_label));
                caption(format!("{} · {}", s.fingerprint_label, fingerprint(link)))
                    .id("theme-peer-details-fingerprint")
                    .role(gpui_kit::Role::Label)
                    .aria_label(spoken.clone())
                    .aria_value(spoken)
                    .test_support()
            }))
            .children(armed.then(|| text(s.revoke_question.into())))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px_rems(6))
                    .children(button(
                        page,
                        scx,
                        cx,
                        Choice::Details(link.clone()),
                        toggle,
                        format!("{toggle} · {}", info.peer.origin),
                    ))
                    .children(button(
                        page,
                        scx,
                        cx,
                        Choice::Arm(link.clone()),
                        s.revoke,
                        format!("{} · {}", s.revoke, info.peer.origin),
                    ))
                    .children(button(
                        page,
                        scx,
                        cx,
                        Choice::Keep(link.clone()),
                        s.keep,
                        format!("{} · {}", s.keep, info.peer.origin),
                    ))
                    .children(button(
                        page,
                        scx,
                        cx,
                        Choice::Revoke(link.clone()),
                        s.revoke,
                        format!("{} · {}", s.revoke, info.peer.origin),
                    )),
            ),
        );
    }
    screen
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_fingerprint_and_all_five_states_have_readable_labels() {
        let digest = "0123456789abcdef".repeat(4);
        let shown = fingerprint(&digest);
        assert_eq!(shown.split_whitespace().count(), 8);
        assert_eq!(shown.replace(' ', ""), digest);
        for words in [&EN, &RU] {
            let states = [
                ThemePeerPhase::Waiting,
                ThemePeerPhase::Connected,
                ThemePeerPhase::Unavailable,
                ThemePeerPhase::Incompatible,
                ThemePeerPhase::NeedsPairing,
            ];
            let unique: std::collections::HashSet<_> =
                states.into_iter().map(|s| status(s, words)).collect();
            assert_eq!(unique.len(), 5);
        }
    }
    #[test]
    fn peer_text_fingerprint_and_focus_meet_contrast_in_both_themes() {
        use crate::theme::{color::contrast, embedded_themes};
        let themes = embedded_themes().unwrap();
        for data in [&themes.dark, &themes.light] {
            let t = &data.tokens;
            for bg in [t.surface.canvas, t.surface.raised] {
                assert!(
                    contrast(t.text.primary, bg) >= 4.5 && contrast(t.text.secondary, bg) >= 4.5
                );
                assert!(contrast(t.border.focus, bg) >= 3.);
            }
        }
    }
}

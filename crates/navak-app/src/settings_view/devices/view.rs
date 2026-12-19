//! The local-owner device list, using the settings window's keyboard cursor.
use gpui_kit::component::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div,
};
use navak_ipc::TrustedDevice;

use super::{Action, Labels, Page};
use crate::requests::display::label;
use crate::settings_view::SettingsView;
use crate::settings_view::section::{Section, SectionCx, group, row};
use crate::settings_view::strings::SettingsStrings;
use crate::theme::{TextRoleStyle as _, px_rems};

pub(in crate::settings_view) struct Devices {
    page: Entity<Page>,
    watch: Option<Subscription>,
    poll: Option<Task<()>>,
    rendered: Vec<Action>,
}

impl Devices {
    pub(in crate::settings_view) fn new(page: Entity<Page>) -> Self {
        Self {
            page,
            watch: None,
            poll: None,
            rendered: Vec::new(),
        }
    }
}

// Use the shortest unique suffix of at least eight characters on this page.
// Valid device IDs contain 32 ASCII hex digits.
fn caption(device: &TrustedDevice, devices: &[TrustedDevice]) -> String {
    let mut chars = device.id.char_indices().rev();
    let mut start = chars.nth(7).map_or(0, |(i, _)| i);
    while start > 0
        && devices
            .iter()
            .any(|other| other.id != device.id && other.id.ends_with(&device.id[start..]))
    {
        start = chars.next().map_or(0, |(i, _)| i);
    }
    format!(
        "{} · {}",
        label(&device.name, 80),
        label(&device.id[start..], 32)
    )
}

fn scopes(device: &TrustedDevice, s: &Labels) -> String {
    let rights: Vec<_> = device
        .scopes
        .iter()
        .map(|scope| match scope.as_str() {
            "read" => s.scopes[0].to_owned(),
            "send" => s.scopes[1].to_owned(),
            "approve" => s.scopes[2].to_owned(),
            other => label(other, 32),
        })
        .collect();
    if rights.is_empty() {
        s.no_scopes.to_owned()
    } else {
        rights.join(", ")
    }
}

pub(super) fn focused_button(control: Button, scx: &SectionCx, index: usize) -> Div {
    let t = scx.tokens;
    let wrapper = div()
        .rounded(t.radius.md)
        .border_2()
        .border_color(if scx.focused(index) {
            t.border.focus
        } else {
            gpui_kit::transparent_black()
        })
        .child(control);
    let Some(scroll) = scx.reveal.clone().filter(|_| scx.focused(index)) else {
        return wrapper;
    };
    wrapper.on_children_prepainted(move |children, window, _| {
        let Some(bounds) = children.first() else {
            return;
        };
        // Include the focus ring and move only far enough to reveal it.
        let viewport = scroll.bounds();
        let ring = gpui_kit::px(2.);
        let top = bounds.top() - ring;
        let bottom = bounds.bottom() + ring;
        let delta = if top < viewport.top() {
            viewport.top() - top
        } else if bottom > viewport.bottom() {
            viewport.bottom() - bottom
        } else {
            return;
        };
        let offset = scroll.offset();
        scroll.set_offset(gpui_kit::point(offset.x, offset.y + delta));
        window.refresh();
    })
}

impl Section for Devices {
    fn id(&self) -> &'static str {
        "devices"
    }
    fn icon(&self) -> Icon {
        Icon::new(gpui_kit::assets::IconName::Smartphone)
    }
    fn title(&self, s: &SettingsStrings) -> &'static str {
        s.devices.title
    }
    fn options(&self, cx: &App) -> usize {
        self.page.read(cx).actions().len()
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<SettingsView>) {
        let Some(action) = self.page.read(cx).actions().get(index).cloned() else {
            return;
        };
        let shown = self.rendered.get(index);
        if (matches!(&action, Action::Browser(_)) || matches!(shown, Some(Action::Browser(_))))
            && shown != Some(&action)
        {
            return;
        }
        if let Action::Arm(id) = &action {
            // Arming a different row can collapse the old prompt above it.
            let cancel = Action::Cancel(id.clone());
            let page = self.page.clone();
            cx.defer_in(window, move |view, _, cx| {
                let actions = page.read(cx).actions();
                if let Some(at) = actions.iter().position(|a| a == &cancel) {
                    view.cursor.point(at, actions.len());
                    cx.notify();
                }
            });
        }
        let next_focus = match &action {
            Action::Theme(super::theme_peer::Choice::Open) => {
                Some(Action::Theme(super::theme_peer::Choice::Back))
            }
            Action::Theme(super::theme_peer::Choice::Back) => {
                Some(Action::Theme(super::theme_peer::Choice::Open))
            }
            Action::Browser(super::browsers::Choice::Open) => {
                Some(Action::Browser(super::browsers::Choice::Back))
            }
            Action::Browser(super::browsers::Choice::Back) => {
                Some(Action::Browser(super::browsers::Choice::Open))
            }
            _ => None,
        };
        self.page.update(cx, |p, cx| p.activate(action, cx));
        if let Some(choice) = next_focus {
            let page = self.page.clone();
            cx.defer_in(window, move |view, _, cx| {
                let actions = page.read(cx).actions();
                if let Some(i) = actions.iter().position(|a| a == &choice) {
                    view.cursor.point(i, actions.len());
                    cx.notify();
                }
            });
        }
    }

    fn escape(&mut self, cx: &mut Context<SettingsView>) -> Option<usize> {
        let (back, entry) = if self.page.read(cx).browsers.open {
            (
                Action::Browser(super::browsers::Choice::Back),
                Action::Browser(super::browsers::Choice::Open),
            )
        } else if self.page.read(cx).theme_peer.open {
            (
                Action::Theme(super::theme_peer::Choice::Back),
                Action::Theme(super::theme_peer::Choice::Open),
            )
        } else {
            return None;
        };
        self.page.update(cx, |p, cx| p.activate(back, cx));
        self.page
            .read(cx)
            .actions()
            .iter()
            .position(|a| *a == entry)
    }

    fn shown(&mut self, _: &mut Window, cx: &mut Context<SettingsView>) {
        let shot = std::env::var("NAVAK_TEST_OFFSCREEN").as_deref() == Ok("1")
            && std::env::var("NAVAK_TEST_SETTINGS").as_deref() == Ok("devices");
        let scene = std::env::var("NAVAK_TEST_DEVICE_PAIRING")
            .ok()
            .filter(|_| shot);
        let mut started = false;
        let mut ready = false;
        let mut prior = Vec::<Action>::new();
        self.watch = Some(cx.observe(&self.page, move |view, page, cx| {
            let choices = page.read(cx).actions();
            // A phone request temporarily removes the focused phone control. Keep
            // the independent browser entry available without handing it a held Enter.
            if matches!(
                choices.as_slice(),
                [Action::Browser(super::browsers::Choice::Open)]
            ) && view
                .cursor
                .focused_option()
                .and_then(|i| prior.get(i))
                .is_some_and(|old| !matches!(old, Action::Browser(_)))
            {
                view.cursor.point(0, choices.len());
                view.cursor.leave();
            }
            if choices != prior
                && let Some(index) = view.cursor.focused_option()
                && let Some(Action::Browser(previous)) = prior.get(index)
                && let Some(next) = choices
                    .iter()
                    .position(|a| matches!(a, Action::Browser(c) if c.same_control(previous)))
                    .or_else(|| {
                        choices.iter().position(|a| {
                            matches!(
                                a,
                                Action::Browser(
                                    super::browsers::Choice::Back | super::browsers::Choice::Open
                                )
                            )
                        })
                    })
            {
                view.cursor.point(next, choices.len());
                view.reveal_option = true;
            }
            prior = choices;
            let fixture = shot
                && page.read(cx).data.as_ref().is_some_and(|data| {
                    data.devices.iter().any(|d| {
                        d.id == "00000000000000000000000000000011" && d.revoked_at.is_none()
                    }) && data.devices.iter().any(|d| {
                        d.id == "00000000000000000000000000000022" && d.revoked_at.is_some()
                    })
                });
            if fixture && !ready {
                let pair = &page.read(cx).pairing;
                if scene.as_deref() == Some("theme") {
                    if !started {
                        started = true;
                        page.update(cx, |p, cx| {
                            p.activate(Action::Theme(super::theme_peer::Choice::Open), cx)
                        });
                    } else if page.read(cx).theme_peer.state.as_ref().is_some_and(|s| {
                        s.peers.iter().any(|p| {
                            p.peer.origin == "https://laptop.example.test"
                                && p.phase == navak_ipc::ThemePeerPhase::Connected
                        })
                    }) {
                        ready = true;
                        println!("DEVICES pairing theme ready");
                    }
                } else if let Some(scene) = scene.as_deref() {
                    if !started && pair.origin.as_deref() == Some("https://desk.example.test") {
                        started = true;
                        page.update(cx, |p, cx| {
                            p.activate(
                                Action::Pair(super::pairing::Choice::Add(
                                    "https://desk.example.test".into(),
                                )),
                                cx,
                            )
                        });
                    } else if matches!(
                        (scene, &pair.step),
                        ("scan", super::pairing::Step::Scan(_))
                            | ("review", super::pairing::Step::Review { .. })
                            | ("ended", super::pairing::Step::Ended)
                    ) {
                        ready = true;
                        println!("DEVICES pairing {scene} ready");
                    }
                } else if pair.loaded {
                    ready = true;
                    println!("DEVICES fixture ready");
                }
            }
            cx.notify();
        }));
        self.page.update(cx, |p, cx| {
            p.visible = true;
            p.pairing.poll(cx);
            if p.pending.is_none() {
                p.read(cx);
            }
        });
        let page = self.page.downgrade();
        self.poll = Some(cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                if page
                    .update(cx, |p, cx| {
                        if p.visible {
                            if p.browsers.open {
                                p.browsers.poll(cx);
                                return;
                            }
                            if p.theme_peer.open {
                                p.theme_peer.poll(cx);
                                return;
                            }
                            p.pairing.poll(cx);
                            if matches!(
                                p.pairing.step,
                                super::pairing::Step::Scan(_) | super::pairing::Step::Review { .. }
                            ) {
                                cx.notify();
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn hidden(&mut self, _: &mut Window, cx: &mut Context<SettingsView>) {
        self.watch = None;
        self.poll = None;
        self.rendered.clear();
        self.page.update(cx, |p, cx| p.hide(cx));
    }

    fn render(
        &mut self,
        scx: &SectionCx,
        _: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        self.rendered = self.page.read(cx).actions();
        if self.page.read(cx).browsers.open {
            return super::browsers_view::screen(&self.page, scx, cx).into_any_element();
        }
        if self.page.read(cx).theme_peer.open {
            return super::theme_peer_view::screen(&self.page, scx, cx).into_any_element();
        }
        let list = self.device_list(scx, cx);
        if matches!(self.page.read(cx).pairing.step, super::pairing::Step::List) {
            return v_flex()
                .gap(px_rems(12))
                .child(list)
                .child(super::theme_peer_view::entry(&self.page, scx, cx))
                .child(super::browsers_view::entry(&self.page, scx, cx))
                .into_any_element();
        }
        list
    }
}

impl Devices {
    fn device_list(&self, scx: &SectionCx, cx: &mut Context<SettingsView>) -> AnyElement {
        let pair = super::pairing_view::render(&self.page, scx, cx);
        let p = self.page.read(cx);
        if !matches!(p.pairing.step, super::pairing::Step::List) {
            return pair.into_any_element();
        }
        let s = &scx.strings.settings.devices;
        let t = scx.tokens;
        let options = p.actions();
        let button = |action: Action, text: &'static str, name: String, icon: Option<IconName>| {
            let i = options.iter().position(|a| *a == action)?;
            let show_text = matches!(action, Action::CheckAddress(_));
            let page = self.page.clone();
            let control = Button::new(("device-control", i))
                .small()
                .ghost()
                .accessibility_label(name.clone())
                .tooltip(name)
                .on_click(cx.listener(move |view, _, window, cx| {
                    if page.read(cx).actions().get(i) == Some(&action) {
                        view.activate_option(i, window, cx);
                    }
                }));
            let control = match icon {
                Some(icon) => control
                    .icon(Icon::new(icon))
                    .when(show_text, |b| b.label(text)),
                None => control.label(text),
            };
            Some(
                div()
                    .rounded(t.radius.md)
                    .border_1()
                    .border_color(if scx.focused(i) {
                        t.border.focus
                    } else {
                        t.surface.raised
                    })
                    .child(control),
            )
        };
        let toolbar = h_flex()
            .items_center()
            .gap(px_rems(4))
            .children(button(
                Action::Refresh,
                s.refresh,
                s.refresh.into(),
                Some(IconName::RefreshCw),
            ))
            .children(button(
                Action::Previous,
                s.previous,
                s.previous.into(),
                Some(IconName::ChevronLeft),
            ))
            .children(button(
                Action::Next,
                s.next,
                s.next.into(),
                Some(IconName::ChevronRight),
            ));
        let mut body = v_flex().w_full().gap(px_rems(8)).child(
            h_flex()
                .w_full()
                .items_start()
                .gap(px_rems(8))
                .child(pair.flex_1())
                .child(toolbar.flex_none()),
        );
        if let Some(origin) = &p.pairing.origin
            && !p.pairing.failed
        {
            let check = button(
                Action::CheckAddress(origin.clone()),
                s.check_address,
                format!("{} · {origin}", s.check_address),
                Some(IconName::Globe),
            );
            body = body.child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px_rems(8))
                    .children(check)
                    .when_some(p.address_label(s), |line, message| {
                        line.child(
                            div()
                                .id("device-address-status")
                                .role(gpui_kit::Role::Status)
                                .aria_label(message)
                                .text_role(t.font.caption)
                                .text_color(t.text.secondary)
                                .child(message),
                        )
                    }),
            );
        }
        let Some(data) = &p.data else {
            return body
                .child(div().text_color(t.text.secondary).child(if p.failed {
                    s.failed
                } else {
                    s.loading
                }))
                .into_any_element();
        };
        if data.devices.is_empty() {
            return body
                .child(div().text_color(t.text.secondary).child(s.empty))
                .into_any_element();
        }
        let tz = jiff::tz::TimeZone::system();
        let now = jiff::Timestamp::now().as_millisecond();
        let names: Vec<_> = data
            .devices
            .iter()
            .map(|device| label(&device.name, 80))
            .collect();
        let mut name_counts = std::collections::HashMap::new();
        for name in &names {
            *name_counts.entry(name.as_str()).or_insert(0usize) += 1;
        }
        let mut rows = Vec::new();
        for (device, name) in data.devices.iter().zip(&names) {
            let identity = caption(device, &data.devices);
            let title = if name_counts[name.as_str()] > 1 {
                identity.clone()
            } else {
                name.clone()
            };
            let time = crate::history_search::words::local_time(
                &scx.strings.history_search,
                i64::try_from(device.last_seen_at).unwrap_or(i64::MAX),
                now,
                &tz,
            );
            let status = if device.revoked_at.is_some() {
                s.revoked
            } else {
                s.active
            };
            let meta = format!("{status} · {} · {} {time}", scopes(device, s), s.last_used);
            let revoke = format!("{} · {identity}", s.revoke);
            let id = &device.id;
            let armed = p.armed.as_ref() == Some(id);
            let (copy_text, copy_icon) = if p.copied_id.as_ref() == Some(id) {
                (s.copied_id, IconName::Check)
            } else {
                (s.copy_id, IconName::Copy)
            };
            let control = h_flex()
                .flex_wrap()
                .gap(px_rems(4))
                .children(button(
                    Action::CopyId(id.clone()),
                    copy_text,
                    format!("{copy_text} · {identity}"),
                    Some(copy_icon),
                ))
                .children(button(
                    Action::Arm(id.clone()),
                    s.revoke,
                    revoke.clone(),
                    None,
                ))
                .children(button(
                    Action::Cancel(id.clone()),
                    s.cancel,
                    s.cancel.into(),
                    None,
                ))
                .children(button(
                    Action::Revoke(id.clone()),
                    s.revoke,
                    revoke.clone(),
                    None,
                ));
            rows.push(
                v_flex()
                    .child(row(t, title, Some(meta.into()), control))
                    .when(armed, |r| {
                        r.child(
                            div()
                                .px(px_rems(16))
                                .pb(px_rems(10))
                                .text_role(t.font.caption)
                                .text_color(t.text.secondary)
                                .child(format!("{revoke}? {}", s.confirm)),
                        )
                    })
                    .into_any_element(),
            );
        }
        body = body.child(group(t, rows));
        body.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_names_use_distinct_suffixes_and_escape_controls() {
        let device = |id: &str| TrustedDevice {
            id: id.into(),
            name: "Desk\u{202e}\nPhone".into(),
            scopes: vec![],
            created_at: 0,
            last_seen_at: 0,
            revoked_at: None,
        };
        let rows = [
            device("000000000000000000000001abcd1234"),
            device("000000000000000000000002abcd1234"),
        ];
        let a = caption(&rows[0], &rows);
        assert!(a.ends_with("1abcd1234"));
        assert!(caption(&rows[1], &rows).ends_with("2abcd1234"));
        assert!(a.contains(r"\u{202E}\u{A}"));
    }
}

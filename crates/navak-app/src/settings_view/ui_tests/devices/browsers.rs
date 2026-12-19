use super::*;
use gpui_kit::test::TestQueryExt as _;
use navak_ipc::{
    BrowserPairPort, BrowserPairPorts, BrowserPairRequest as Request, BrowserPairState as State,
    BrowserPairTicket as Ticket, NativeBrowserFamily,
};

const PORT: &str = "00000000-0000-4000-8000-000000000051";
const OTHER: &str = "00000000-0000-4000-8000-000000000052";

fn ticket(id: &str, code: &str) -> Ticket {
    Ticket {
        id: id.into(),
        code: code.into(),
    }
}
fn port(id: &str, pairing: State) -> BrowserPairPort {
    BrowserPairPort {
        port: id.into(),
        family: NativeBrowserFamily::Chromium,
        pairing,
    }
}
fn offered(ticket: &Ticket, confirmed: bool) -> State {
    State::Offered {
        ticket: ticket.clone(),
        browser_confirmed: confirmed,
    }
}
fn ports(stopped: bool, browser_ports: Vec<BrowserPairPort>) -> PanelReply {
    PanelReply::BrowserPairs(BrowserPairPorts {
        stopped,
        browser_ports,
    })
}
fn draw(w: &DevicesWindow, cx: &mut TestAppContext) {
    cx.update_window(w.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
}
fn enter(cx: &mut TestAppContext) -> (DevicesWindow, RequestId) {
    let w = DevicesWindow::new(cx);
    let list_id = w.only(PanelOp::DevicesList(None));
    w.answer(cx, list_id, list(&[], None));
    draw(&w, cx);
    w.keys(cx, &["enter", "down", "down", "enter"]);
    let list_id = w.only(PanelOp::BrowserPair(Request::List));
    (w, list_id)
}
fn poll(w: &DevicesWindow, cx: &mut TestAppContext) -> RequestId {
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    w.only(PanelOp::BrowserPair(Request::List))
}

fn click_confirm(
    w: &DevicesWindow,
    cx: &mut TestAppContext,
    code: &str,
    between: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App),
) {
    let name = format!("Коды совпадают · Связать · Chromium · 00000051 · {code}");
    click_button(w, cx, &name, between);
}

fn click_button(
    w: &DevicesWindow,
    cx: &mut TestAppContext,
    name: &str,
    between: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App),
) {
    use gpui_kit::{InputEvent as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    cx.update_window(w.handle, |_, window, cx| {
        window.render_frame(cx);
        let target = window.find_by_label(name);
        assert!(target.visible());
        let position = target.bounds().center();
        window.simulate_mouse_move(position, cx);
        window.dispatch_event(
            MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }
            .to_platform_input(),
            cx,
        );
        between(window, cx);
        window.dispatch_event(
            MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::default(),
                click_count: 1,
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn opening_browser_pairing_by_button_routes_down_from_back_to_refresh(cx: &mut TestAppContext) {
    let w = DevicesWindow::new(cx);
    let devices = w.only(PanelOp::DevicesList(None));
    w.answer(cx, devices, list(&[], None));
    cx.update_window(w.handle, |_, window, cx| window.blur(cx))
        .unwrap();
    click_button(&w, cx, "Сопряжение браузеров", |_, _| {});
    let browsers = w.only(PanelOp::BrowserPair(Request::List));
    w.answer(cx, browsers, ports(false, Vec::new()));
    draw(&w, cx);
    assert_eq!(
        w.view.read_with(cx, |v, _| v.cursor.focused_option()),
        Some(0)
    );
    w.keys(cx, &["down"]);
    assert_eq!(
        w.view.read_with(cx, |v, _| v.cursor.focused_option()),
        Some(1)
    );
    w.keys(cx, &["enter"]);
    w.only(PanelOp::BrowserPair(Request::List));
}

#[gpui_kit::test]
fn declining_the_current_browser_offer_keeps_arrows_in_settings(cx: &mut TestAppContext) {
    for release_without_focus in [false, true] {
        let w = DevicesWindow::new(cx);
        let device_list = w.only(PanelOp::DevicesList(None));
        w.answer(cx, device_list, list(&[], None));
        draw(&w, cx);
        click_button(&w, cx, "Сопряжение браузеров", |_, _| {});
        let listing = w.only(PanelOp::BrowserPair(Request::List));
        let old = ticket("old-offer", "01234567");
        w.answer(
            cx,
            listing,
            ports(false, vec![port(PORT, offered(&old, false))]),
        );
        draw(&w, cx);
        click_button(
            &w,
            cx,
            "Отклонить · Chromium · 00000051",
            |window, cx| {
                if release_without_focus {
                    window.blur(cx);
                }
            },
        );
        let decline = w.only(PanelOp::BrowserPair(Request::Decline {
            port: PORT.into(),
            ticket: old,
        }));
        w.answer(
            cx,
            decline,
            ports(false, vec![port(PORT, State::Available)]),
        );
        draw(&w, cx);
        assert_eq!(
            w.view.read_with(cx, |v, _| v.cursor.focused_option()),
            Some(0)
        );
        w.keys(cx, &["down"]);
        assert_eq!(
            w.view.read_with(cx, |v, _| v.cursor.focused_option()),
            Some(1)
        );
        assert!(w.sent.borrow().is_empty());
    }
}

#[gpui_kit::test]
fn a_new_dialog_retains_focus_after_opening_browser_pairing(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt as _;

    for change_section in [false, true] {
        let w = DevicesWindow::new(cx);
        let devices = w.only(PanelOp::DevicesList(None));
        w.answer(cx, devices, list(&[], None));
        draw(&w, cx);
        let kept_focus = Rc::new(std::cell::Cell::new(None));
        cx.update_window(w.handle, |_, window, cx| {
            w.view.update(cx, |view, cx| {
                view.activate_option(2, window, cx);
                if change_section {
                    view.open(Some("appearance"), window, cx);
                }
            });
            window.open_dialog(cx, |dialog, _, _| dialog);
            let dialog = window.focused(cx).expect("the newly opened dialog");
            let kept_focus = kept_focus.clone();
            window.defer(cx, move |window, cx| {
                kept_focus.set(Some(dialog.is_focused(window)));
                window.close_dialog(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        w.only(PanelOp::BrowserPair(Request::List));
        assert_eq!(kept_focus.get(), Some(true));
    }
}

#[gpui_kit::test]
fn browser_pairing_does_not_wait_for_the_phone_device_list(cx: &mut TestAppContext) {
    let w = DevicesWindow::new(cx);
    let devices = w.only(PanelOp::DevicesList(None));
    draw(&w, cx);
    w.keys(cx, &["enter", "enter"]);
    let browsers = w.only(PanelOp::BrowserPair(Request::List));
    w.answer(cx, devices, list(&[], None));
    w.answer(cx, browsers, ports(false, Vec::new()));
    cx.update_window(w.handle, |_, window, cx| {
        window.render_frame(cx);
        window.find_by_label("Откройте расширение Navak в браузере, чтобы связать его.");
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_late_device_list_keeps_the_browser_entry_focused(cx: &mut TestAppContext) {
    let w = DevicesWindow::new(cx);
    let listing = w.only(PanelOp::DevicesList(None));
    draw(&w, cx);
    w.keys(cx, &["enter"]);
    assert_eq!(
        w.view.read_with(cx, |v, _| v.cursor.focused_option()),
        Some(0)
    );
    w.answer(cx, listing, list(&[], None));
    draw(&w, cx);
    assert_eq!(
        w.view.read_with(cx, |v, _| v.cursor.focused_option()),
        Some(2)
    );
    w.keys(cx, &["enter"]);
    w.only(PanelOp::BrowserPair(Request::List));
}

#[gpui_kit::test]
fn browser_pairing_compares_all_digits_and_submits_only_the_exact_connection(
    cx: &mut TestAppContext,
) {
    let (w, list) = enter(cx);
    let t = ticket("first-offer", "01234567");
    w.answer(cx, list, ports(false, vec![port(PORT, offered(&t, false))]));
    cx.update_window(w.handle, |_, window, cx| {
        window.render_frame(cx);
        let code = "Код для сверки · 0123 4567 · Chromium · 00000051";
        assert_eq!(window.find_by_label(code).value(), Some(code));
    })
    .unwrap();
    w.choose(cx, 3);
    assert!(w.sent.borrow().is_empty());
    let list = poll(&w, cx);
    w.answer(cx, list, ports(false, vec![port(PORT, offered(&t, true))]));
    cx.update_window(w.handle, |_, window, cx| {
        window.render_frame(cx);
        window.find_by_label("Коды совпадают · Связать · Chromium · 00000051 · 01234567");
        w.view.update(cx, |view, cx| {
            view.strings = crate::i18n::Language::English.strings();
            cx.notify();
        });
        window.render_frame(cx);
        let code = "Comparison code · 0123 4567 · Chromium · 00000051";
        assert_eq!(window.find_by_label(code).value(), Some(code));
        window.find_by_label("Codes match · Pair · Chromium · 00000051 · 01234567");
    })
    .unwrap();
    w.keys(cx, &["down", "down", "down", "enter"]);
    let id = w.only(PanelOp::BrowserPair(Request::Confirm {
        port: PORT.into(),
        ticket: t,
    }));
    w.answer(
        cx,
        id,
        ports(
            false,
            vec![port(
                PORT,
                State::Paired {
                    grant: "grant-1".into(),
                },
            )],
        ),
    );
    draw(&w, cx);
    w.choose(cx, 2);
    let id = w.only(PanelOp::BrowserPair(Request::Revoke {
        port: PORT.into(),
        grant: "grant-1".into(),
    }));
    w.answer(cx, id, ports(false, vec![port(PORT, State::Available)]));
    draw(&w, cx);
    w.choose(cx, 2);
    let id = w.only(PanelOp::BrowserPair(Request::Offer { port: PORT.into() }));
    let second = ticket("different-offer", "76543210");
    w.answer(
        cx,
        id,
        ports(false, vec![port(PORT, offered(&second, false))]),
    );
    draw(&w, cx);
    w.choose(cx, 2);
    w.only(PanelOp::BrowserPair(Request::Decline {
        port: PORT.into(),
        ticket: second,
    }));
}

#[gpui_kit::test]
fn browser_pairing_follows_focus_by_ticket_and_blocks_a_stale_pointer_release(
    cx: &mut TestAppContext,
) {
    let (w, id) = enter(cx);
    let mut current = ticket("old", "01234567");
    let other = port(OTHER, State::Available);
    w.answer(
        cx,
        id,
        ports(
            false,
            vec![port(PORT, offered(&current, true)), other.clone()],
        ),
    );
    draw(&w, cx);
    w.keys(cx, &["down", "down", "down"]);
    assert_eq!(
        w.view.read_with(cx, |v, _| v.cursor.focused_option()),
        Some(3)
    );
    let id = poll(&w, cx);
    w.answer(
        cx,
        id,
        ports(
            false,
            vec![other.clone(), port(PORT, offered(&current, true))],
        ),
    );
    assert_eq!(
        w.view.read_with(cx, |v, _| v.cursor.focused_option()),
        Some(4)
    );
    for (redraw, next) in [
        (false, ticket("next", "12234567")),
        (true, ticket("another", "22234567")),
    ] {
        let id = poll(&w, cx);
        if w.view.read_with(cx, |v, _| v.cursor.focused_option()) != Some(4) {
            w.keys(cx, &["down", "down", "down", "down"]);
        }
        assert_eq!(
            w.view.read_with(cx, |v, _| v.cursor.focused_option()),
            Some(4)
        );
        click_confirm(&w, cx, &current.code, |window, cx| {
            w.page.update(cx, |p, cx| {
                p.answer(
                    id,
                    Ok(ports(
                        false,
                        vec![other.clone(), port(PORT, offered(&next, true))],
                    )),
                    cx,
                )
            });
            if redraw {
                window.render_frame(cx);
            }
        });
        assert!(w.sent.borrow().is_empty());
        assert_eq!(
            w.view.read_with(cx, |v, _| v.cursor.focused_option()),
            Some(0)
        );
        current = next;
    }
    w.keys(cx, &["down", "down", "down", "down"]);
    click_confirm(&w, cx, &current.code, |_, _| {});
    let confirmed = w.only(PanelOp::BrowserPair(Request::Confirm {
        port: PORT.into(),
        ticket: current,
    }));
    w.answer(
        cx,
        confirmed,
        ports(
            false,
            vec![port(
                PORT,
                State::Paired {
                    grant: "retired".into(),
                },
            )],
        ),
    );
    draw(&w, cx);
    let replacement = poll(&w, cx);
    cx.update_window(w.handle, |_, window, cx| {
        w.page.update(cx, |p, cx| {
            p.answer(
                replacement,
                Ok(ports(
                    false,
                    vec![port(
                        OTHER,
                        State::Paired {
                            grant: "current".into(),
                        },
                    )],
                )),
                cx,
            )
        });
        w.view
            .update(cx, |view, cx| view.activate_option(2, window, cx));
    })
    .unwrap();
    assert!(w.sent.borrow().is_empty());
    draw(&w, cx);
    w.choose(cx, 2);
    w.only(PanelOp::BrowserPair(Request::Revoke {
        port: OTHER.into(),
        grant: "current".into(),
    }));
}

#[gpui_kit::test]
fn browser_pairing_stop_and_hidden_pages_cannot_send_a_positive_decision(cx: &mut TestAppContext) {
    let (w, id) = enter(cx);
    let t = ticket("offered", "00000001");
    w.answer(
        cx,
        id,
        ports(
            true,
            vec![port(PORT, offered(&t, true)), port(OTHER, State::Available)],
        ),
    );
    draw(&w, cx);
    w.choose(cx, 3);
    assert!(w.sent.borrow().is_empty());
    w.choose(cx, 2);
    let declined = w.only(PanelOp::BrowserPair(Request::Decline {
        port: PORT.into(),
        ticket: t,
    }));
    w.keys(cx, &["escape"]);
    draw(&w, cx);
    w.keys(cx, &["enter"]);
    assert!(w.sent.borrow().is_empty());
    w.answer(
        cx,
        declined,
        ports(
            false,
            vec![port(
                PORT,
                State::Paired {
                    grant: "stale".into(),
                },
            )],
        ),
    );
    let fresh = w.only(PanelOp::BrowserPair(Request::List));
    w.answer(
        cx,
        fresh,
        PanelReply::TailRefused {
            refusal: crate::engine::TailRefusal::Unsupported,
            message: String::new(),
        },
    );
    draw(&w, cx);
    w.choose(cx, 2);
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(6));
    cx.run_until_parked();
    assert!(w.sent.borrow().is_empty());
    w.keys(cx, &["escape", "escape"]);
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(6));
    cx.run_until_parked();
    assert!(
        !w.sent
            .borrow()
            .iter()
            .any(|r| matches!(&r.op, PanelOp::BrowserPair(_)))
    );
}

#[gpui_kit::test]
fn browser_resume_shows_the_fresh_code_and_sends_only_the_selected_stopped_port(
    cx: &mut TestAppContext,
) {
    use navak_ipc::BrowserResumePhase as Phase;
    let (w, listing) = enter(cx);
    let t = ticket("fresh-resume", "02830475");
    let state = |phase| {
        ports(
            true,
            vec![
                port(
                    PORT,
                    State::Recovering {
                        ticket: t.clone(),
                        phase,
                    },
                ),
                port(OTHER, State::Suspended { legacy_port: false }),
            ],
        )
    };
    w.answer(cx, listing, state(Phase::Offered));
    draw(&w, cx);
    w.choose(cx, 2);
    assert!(w.sent.borrow().is_empty());
    let listing = poll(&w, cx);
    w.answer(cx, listing, state(Phase::PopupConfirmed));
    cx.update_window(w.handle, |_, window, cx| {
        window.render_frame(cx);
        let code = "Код для сверки · 0283 0475 · Chromium · 00000051";
        assert_eq!(window.find_by_label(code).value(), Some(code));
        assert!(
            window
                .find_by_label("Коды совпадают · Возобновить · Chromium · 00000051 · 02830475")
                .visible()
        );
        w.view.update(cx, |view, cx| {
            view.strings = crate::i18n::Language::English.strings();
            cx.notify();
        });
        window.render_frame(cx);
        assert!(
            window
                .find_by_label("Codes match · Resume · Chromium · 00000051 · 02830475")
                .visible()
        );
    })
    .unwrap();
    w.keys(cx, &["down", "down", "enter"]);
    w.only(PanelOp::BrowserPair(Request::Resume {
        port: PORT.into(),
        ticket: t,
    }));
}

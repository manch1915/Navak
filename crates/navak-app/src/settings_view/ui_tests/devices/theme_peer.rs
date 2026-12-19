//! Local settings with the real key bindings and an in-memory IPC reply sink.
use super::*;
use navak_ipc::{
    ThemePeerInfo, ThemePeerOffer, ThemePeerPhase, ThemePeerPreview, ThemePeerRequest as Request,
    ThemePeerState,
};
use navak_remote::theme_peer::{Card, link_id};

fn card(host: &str, digit: char) -> Card {
    Card {
        v: 1,
        origin: format!("https://{host}.example.test"),
        installation: format!("00000000-0000-4000-8000-00000000000{digit}"),
        key: digit.to_string().repeat(64),
        expires_at: jiff::Timestamp::now().as_millisecond() as u64
            + navak_remote::theme_peer::OFFER_TTL,
    }
}

fn open_peer(cx: &mut TestAppContext) -> (DevicesWindow, RequestId) {
    let w = DevicesWindow::new(cx);
    let list_id = w.only(PanelOp::DevicesList(None));
    w.answer(cx, list_id, list(&[], None));
    cx.update_window(w.handle, |_, window, cx| {
        use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
        window.render_frame(cx);
        window.find_by_label("Настроить обмен оформлением");
    })
    .unwrap();
    w.keys(cx, &["enter", "down", "enter"]);
    let status = w.only(PanelOp::ThemePeer(Request::Status));
    (w, status)
}

fn state(local: &Card) -> ThemePeerState {
    ThemePeerState {
        supports_colors: false,
        installation: local.installation.clone(),
        origin: Some(local.origin.clone()),
        offer: None,
        preview: None,
        peers: vec![],
    }
}

fn answer(w: &DevicesWindow, cx: &mut TestAppContext, id: RequestId, state: &ThemePeerState) {
    w.answer(cx, id, PanelReply::ThemePeer(Box::new(state.clone())));
}

#[gpui_kit::test]
fn theme_pairing_uses_the_displayed_card_and_restores_the_link_on_reopen(cx: &mut TestAppContext) {
    pairing_round_trip(cx, false);
}

#[gpui_kit::test]
fn theme_pairing_shares_colors_only_after_a_scoped_comparison(cx: &mut TestAppContext) {
    pairing_round_trip(cx, true);
}

fn pairing_round_trip(cx: &mut TestAppContext, colors: bool) {
    let (w, status) = open_peer(cx);
    let mut local = card("desk", '1');
    let mut remote = card("laptop", '2');
    if colors {
        local.v = navak_remote::theme_peer::COLORS_VERSION;
        remote.v = local.v;
    }
    let link = link_id(&local, &remote).unwrap();
    let text = serde_json::to_string(&remote).unwrap();
    let mut state = state(&local);
    state.supports_colors = colors;
    answer(&w, cx, status, &state);
    if colors {
        cx.update_window(w.handle, |_, window, cx| {
            use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
            window.render_frame(cx);
            window.find_by_label("Создать приглашение · Только тема");
            window.find_by_label("Создать приглашение · Тема, акцент и оттенок");
        })
        .unwrap();
    }
    w.choose(cx, if colors { 3 } else { 2 });
    let origin = local.origin.clone();
    let create = w.only(PanelOp::ThemePeer(if colors {
        Request::OfferColors { origin }
    } else {
        Request::Offer { origin }
    }));
    state.offer = Some(ThemePeerOffer {
        id: local.key.clone(),
        card: serde_json::to_string(&local).unwrap(),
        expires_at: local.expires_at,
    });
    answer(&w, cx, create, &state);
    w.choose(cx, 2);
    cx.update(|cx| {
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            state.offer.as_ref().map(|o| o.card.clone())
        );
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
    });
    if colors {
        // The original colour invitation is already stored in `text`.
        remote.v = navak_remote::theme_peer::VERSION;
        cx.update(|cx| {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                serde_json::to_string(&remote).unwrap(),
            ))
        });
        w.choose(cx, 3);
        assert!(w.sent.borrow().is_empty());
        cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone())));
    }
    w.choose(cx, 3);
    let mut compare = w.only(PanelOp::ThemePeer(Request::Preview {
        offer: local.key.clone(),
        card: text.clone(),
    }));
    let peer = ThemePeerPreview {
        colors,
        link: link.clone(),
        installation: remote.installation,
        origin: remote.origin,
    };
    if colors {
        // The correct digest and endpoints cannot authorize a different scope.
        state.preview = Some(ThemePeerPreview {
            colors: false,
            ..peer.clone()
        });
        answer(&w, cx, compare, &state);
        w.choose(cx, 5);
        assert!(w.sent.borrow().is_empty());
        w.choose(cx, 3);
        compare = w.only(PanelOp::ThemePeer(Request::Preview {
            offer: local.key.clone(),
            card: text.clone(),
        }));
    }
    state.preview = Some(peer.clone());
    answer(&w, cx, compare, &state);
    cx.update_window(w.handle, |_, window, cx| {
        use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
        window.render_frame(cx);
        assert_eq!(window.find_by_label(&link).value(), Some(link.as_str()));
        let scope = if colors {
            "Тема, акцент и оттенок"
        } else {
            "Только тема"
        };
        window.find_by_label(&format!("Отпечатки совпадают — связать · {scope}"));
    })
    .unwrap();
    // Changing the clipboard after the comparison cannot change the approved card.
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("unrelated".into())));
    w.choose(cx, 5);
    let confirm = w.only(PanelOp::ThemePeer(Request::Confirm {
        offer: local.key,
        card: text,
        link: link.clone(),
    }));
    state.offer = None;
    state.preview = None;
    state.peers.push(ThemePeerInfo {
        peer,
        phase: ThemePeerPhase::Waiting,
    });
    answer(&w, cx, confirm, &state);
    w.keys(cx, &["escape", "enter"]);
    let restored = w.only(PanelOp::ThemePeer(Request::Status));
    state.peers[0].phase = ThemePeerPhase::Connected;
    answer(&w, cx, restored, &state);
    let details = if colors { 4 } else { 3 };
    w.choose(cx, details);
    let origin = &state.peers[0].peer.origin;
    let detail_label = |cx: &mut TestAppContext, label: &str| {
        cx.update_window(w.handle, |_, window, cx| {
            use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
            window.render_frame(cx);
            window.find_by_label(&format!("{label} · {origin}"));
        })
        .unwrap();
    };
    detail_label(cx, "Скрыть данные связи");
    w.keys(cx, &["enter"]);
    detail_label(cx, "Показать данные связи");
    w.choose(cx, details + 1); // Arm the named link, then deliberately choose Unlink.
    assert!(w.sent.borrow().is_empty());
    w.choose(cx, details + 2);
    w.only(PanelOp::ThemePeer(Request::Revoke { link }));
}

#[gpui_kit::test]
fn keyboard_reveals_the_last_peers_fingerprint_and_control_above_the_footer(
    cx: &mut TestAppContext,
) {
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    let (w, id) = open_peer(cx);
    let mut state = state(&card("desk", '1'));
    for index in 0..8 {
        state.peers.push(ThemePeerInfo {
            peer: ThemePeerPreview {
                colors: false,
                link: format!("{index:064x}"),
                origin: format!("https://desk{index}.example.test"),
                installation: format!("00000000-0000-4000-8000-00000000000{index}"),
            },
            phase: ThemePeerPhase::Waiting,
        });
    }
    answer(&w, cx, id, &state);
    let last = &state.peers.last().unwrap().peer;
    let details = 3 + (state.peers.len() - 1) * 2;
    for _ in 0..=details {
        if w.view.read_with(cx, |view, _| view.cursor.focused_option()) == Some(details) {
            break;
        }
        w.keys(cx, &["down"]);
    }
    w.keys(cx, &["enter"]);
    cx.update_window(w.handle, |_, window, cx| {
        window.render_frame(cx);
        let visible = w.view.read(cx).scroll.bounds();
        let label = format!("Отпечаток · {}", last.link);
        let digest = window.find_by_label(&label);
        assert_eq!(digest.value(), Some(label.as_str()));
        for target in [
            digest,
            window.find_by_label(&format!("Скрыть данные связи · {}", last.origin)),
        ] {
            assert!(target.visible());
            let bounds = target.bounds();
            assert!(bounds.top() >= visible.top() && bounds.bottom() <= visible.bottom());
        }
    })
    .unwrap();
}

#[gpui_kit::test]
fn theme_pairing_requires_a_supported_status_and_a_matching_preview(cx: &mut TestAppContext) {
    let (w, id) = open_peer(cx);
    w.answer(
        cx,
        id,
        PanelReply::TailRefused {
            refusal: crate::engine::TailRefusal::Unsupported,
            message: String::new(),
        },
    );
    w.choose(cx, 2);
    assert!(w.sent.borrow().is_empty());
    w.choose(cx, 1);
    let id = w.only(PanelOp::ThemePeer(Request::Status));
    let local = card("desk", '1');
    let other = card("laptop", '2');
    let mut state = state(&local);
    state.offer = Some(ThemePeerOffer {
        id: local.key.clone(),
        card: serde_json::to_string(&local).unwrap(),
        expires_at: local.expires_at,
    });
    answer(&w, cx, id, &state);
    cx.update(|cx| {
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
            "not a public invitation".into(),
        ))
    });
    w.choose(cx, 3);
    assert!(w.sent.borrow().is_empty());
    let text = serde_json::to_string(&other).unwrap();
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone())));
    w.choose(cx, 3);
    let id = w.only(PanelOp::ThemePeer(Request::Preview {
        offer: local.key.clone(),
        card: text,
    }));
    state.preview = Some(ThemePeerPreview {
        colors: false,
        link: "0".repeat(64),
        origin: other.origin,
        installation: other.installation,
    });
    answer(&w, cx, id, &state);
    w.choose(cx, 5);
    assert!(w.sent.borrow().is_empty());
    w.choose(cx, 4);
    w.only(PanelOp::ThemePeer(Request::Cancel { offer: local.key }));
}

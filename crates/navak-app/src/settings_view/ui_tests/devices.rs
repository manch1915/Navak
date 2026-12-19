//! Exercise the section through the settings window's actual key bindings.
use super::*;
use crate::engine::{PanelOp, PanelReply, PanelRequest, RequestId};
use crate::settings_view::devices::Page;
use navak_ipc::{DevicePage, DeviceRevoked, TrustedDevice};

const FIRST: &str = "00000000000000000000000000000001";
const SECOND: &str = "00000000000000000000000000000002";

#[gpui_kit::test]
fn devices_address_check_uses_the_selected_origin_only_after_enter(cx: &mut TestAppContext) {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("https://{address}");
    let w = DevicesWindow::with_origin(cx, Some(&origin));
    cx.update(|cx| {
        w.page
            .update(cx, |p, _| p.http_fixture_port = Some(address.port()))
    });
    let initial = w.only(PanelOp::DevicesList(None));
    w.answer(cx, initial, list(&[], None));
    let caption = |cx: &TestAppContext| {
        w.page.read_with(cx, |p, _| {
            p.address_label(&crate::i18n::Language::Russian.strings().settings.devices)
        })
    };
    w.keys(cx, &["enter", "down"]);
    assert_eq!(caption(cx), None);
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    listener.set_nonblocking(false).unwrap();

    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    let redirect = format!(
        "Location: http://{}/elsewhere\r\n",
        trap.local_addr().unwrap()
    );
    let server = std::thread::spawn(move || {
        let manifest = include_str!("../../../../../web/phone/manifest.webmanifest");
        for (status, mime, extra, body) in [
            ("200 OK", "application/manifest+json", "", manifest),
            ("200 OK", "text/html", "", "<title>Navak</title>"),
            (
                "200 OK",
                "application/manifest+json",
                "",
                r#"{"name":"Other"}"#,
            ),
            ("302 Found", "text/plain", redirect.as_str(), ""),
            ("401 Unauthorized", "text/plain", "", ""),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut input = BufReader::new(&stream);
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            assert_eq!(line, "GET /manifest.webmanifest HTTP/1.1\r\n");
            loop {
                line.clear();
                assert!(input.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                let name = line.split_once(':').unwrap().0.to_ascii_lowercase();
                assert!(!matches!(
                    name.as_str(),
                    "cookie"
                        | "authorization"
                        | "proxy-authorization"
                        | "referer"
                        | "x-claim-secret"
                        | "x-navak-device-proof"
                ));
            }
            write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    for expected in [
        "Navak отвечает по этому адресу.",
        "Адрес отвечает, но проверить Navak не удалось.",
        "Адрес отвечает, но проверить Navak не удалось.",
        "Адрес отвечает, но проверить Navak не удалось.",
        "Для доступа к Navak войдите через прокси.",
    ] {
        w.keys(cx, &["enter"]);
        assert_eq!(caption(cx), Some(expected));
    }
    server.join().unwrap();
    trap.set_nonblocking(true).unwrap();
    assert_eq!(
        trap.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    w.keys(cx, &["enter"]);
    assert_eq!(caption(cx), Some("Адрес не отвечает по HTTPS."));
    w.keys(cx, &["escape"]);
    assert_eq!(caption(cx), None);
    assert!(w.sent.borrow().is_empty());
}

struct DevicesWindow {
    handle: AnyWindowHandle,
    view: Entity<SettingsView>,
    page: Entity<Page>,
    sent: Rc<RefCell<Vec<PanelRequest>>>,
}
impl DevicesWindow {
    fn new(cx: &mut TestAppContext) -> Self {
        Self::with_origin(cx, None)
    }

    fn with_origin(cx: &mut TestAppContext, origin: Option<&str>) -> Self {
        let page = cx.update(|cx| cx.new(|_| Page::default()));
        let (handle, harness, _, _) = open_with_pages(
            cx,
            false,
            crate::voice_models::VoiceModels::fixture(None).0,
            Some(page.clone()),
        );
        let view = settings(cx, &harness);
        let sent = Rc::new(RefCell::new(Vec::new()));
        let log = sent.clone();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |v, cx| {
                cx.subscribe(&page, move |_, _, req: &PanelRequest, _| {
                    log.borrow_mut().push(req.clone())
                })
                .detach();
                v.open(Some("devices"), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let w = Self {
            handle,
            view,
            page,
            sent,
        };
        let ready = {
            let mut sent = w.sent.borrow_mut();
            let at = sent
                .iter()
                .position(|r| r.op == PanelOp::PairingList)
                .unwrap();
            sent.remove(at)
        };
        w.answer(
            cx,
            ready.request,
            PanelReply::PairingList(navak_ipc::PairingList {
                origin: origin.map(str::to_owned),
                pairings: vec![],
            }),
        );
        w
    }

    fn only(&self, op: PanelOp) -> RequestId {
        let mut requests = self.sent.borrow_mut();
        assert_eq!(
            requests.len(),
            1,
            "expected exactly one request: {requests:?}"
        );
        let request = requests.remove(0);
        assert_eq!(request.op, op);
        request.request
    }

    fn answer(&self, cx: &mut TestAppContext, id: RequestId, reply: PanelReply) {
        cx.update(|cx| self.page.update(cx, |p, cx| p.answer(id, Ok(reply), cx)));
        cx.run_until_parked();
    }

    fn choose(&self, cx: &mut TestAppContext, option: usize) {
        cx.update_window(self.handle, |_, window, cx| {
            self.view
                .update(cx, |v, cx| v.activate_option(option, window, cx))
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn keys(&self, cx: &mut TestAppContext, keys: &[&str]) {
        for key in keys {
            press(cx, self.handle, key);
        }
    }
}

fn list(ids: &[(&str, bool)], next: Option<&str>) -> PanelReply {
    PanelReply::Devices(DevicePage {
        devices: ids
            .iter()
            .map(|&(id, revoked)| TrustedDevice {
                id: id.into(),
                name: "Tablet".into(),
                scopes: vec!["read".into()],
                created_at: 1,
                last_seen_at: 2,
                revoked_at: revoked.then_some(3),
            })
            .collect(),
        next_cursor: next.map(str::to_owned),
    })
}

const ORIGIN: &str = "https://office.example.test";

fn start_pair(cx: &mut TestAppContext) -> (DevicesWindow, RequestId) {
    let w = DevicesWindow::with_origin(cx, Some(ORIGIN));
    let list_id = w.only(PanelOp::DevicesList(None));
    w.answer(cx, list_id, list(&[], None));
    w.keys(cx, &["enter", "enter"]);
    let offer = w.only(PanelOp::PairingOffer(ORIGIN.into()));
    (w, offer)
}

fn offer(expires_at: u64) -> PanelReply {
    PanelReply::PairingOffered(navak_ipc::PairingOffered {
        id: FIRST.into(),
        code: "dummy-one-time-code".into(),
        expires_at,
        qr_width: 21,
        qr_modules: vec![true; 21 * 21],
    })
}

fn claims(rows: &[(&str, &str)]) -> PanelReply {
    PanelReply::PairingList(navak_ipc::PairingList {
        origin: Some(ORIGIN.into()),
        pairings: rows
            .iter()
            .map(|(id, key)| navak_ipc::PairingSummary {
                id: (*id).into(),
                expires_at: u64::MAX,
                state: navak_ipc::PairingPhase::AwaitingConfirmation {
                    device_name: "Phone".into(),
                    key_fingerprint: (*key).into(),
                    check_code: "07".into(),
                },
            })
            .collect(),
    })
}

#[gpui_kit::test]
fn devices_pairing_copies_only_on_request_and_checks_the_claim_before_granting(
    cx: &mut TestAppContext,
) {
    use navak_ipc::{PairingConfirm, PairingScope::*};
    let (w, create) = start_pair(cx);
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".to_owned())));
    w.answer(cx, create, offer(u64::MAX));
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("before")
    );
    w.choose(cx, 1);
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("dummy-one-time-code")
    );
    let read = w.only(PanelOp::PairingList);
    w.answer(cx, read, claims(&[(SECOND, "other"), (FIRST, "first-key")]));
    w.choose(cx, 3); // Approve requests.
    w.choose(cx, 5); // The two numbers match, but elevated access still needs consent.
    w.choose(cx, 6);
    assert!(w.sent.borrow().is_empty());
    w.choose(cx, 4); // Explicit consent to making decisions.
    w.choose(cx, 6);
    w.only(PanelOp::PairingConfirm(PairingConfirm {
        id: FIRST.into(),
        key_fingerprint: "first-key".into(),
        check_code: "07".into(),
        scopes: vec![Read, Approve],
    }));
    w.choose(cx, 6);
    assert!(w.sent.borrow().is_empty());
}

#[gpui_kit::test]
fn devices_pairing_changed_candidate_resets_optional_rights_and_code_consent(
    cx: &mut TestAppContext,
) {
    use navak_ipc::{PairingConfirm, PairingScope};
    let (w, create) = start_pair(cx);
    w.answer(cx, create, offer(u64::MAX));
    let read = w.only(PanelOp::PairingList);
    w.answer(cx, read, claims(&[(FIRST, "old-key")]));
    w.choose(cx, 2); // Send messages.
    w.choose(cx, 4); // Codes match.
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    let next = w.only(PanelOp::PairingList);
    w.answer(cx, next, claims(&[(FIRST, "new-key")]));
    w.choose(cx, 5);
    assert!(w.sent.borrow().is_empty());
    w.choose(cx, 4);
    w.choose(cx, 5);
    w.only(PanelOp::PairingConfirm(PairingConfirm {
        id: FIRST.into(),
        key_fingerprint: "new-key".into(),
        check_code: "07".into(),
        scopes: vec![PairingScope::Read],
    }));
}

#[gpui_kit::test]
fn devices_pairing_hidden_offer_is_refused_and_hidden_tab_stops_polling(cx: &mut TestAppContext) {
    let (w, create) = start_pair(cx);
    w.keys(cx, &["escape"]);
    w.answer(cx, create, offer(u64::MAX));
    let refuse = w.only(PanelOp::PairingRefuse(FIRST.into()));
    w.answer(cx, refuse, PanelReply::Done);
    cx.background_executor
        .advance_clock(std::time::Duration::from_secs(8));
    cx.run_until_parked();
    assert!(w.sent.borrow().is_empty());
}

#[gpui_kit::test]
fn devices_pairing_missing_or_expired_offer_can_retry_without_deciding_another_claim(
    cx: &mut TestAppContext,
) {
    let (w, create) = start_pair(cx);
    w.answer(cx, create, offer(u64::MAX));
    let read = w.only(PanelOp::PairingList);
    w.answer(cx, read, claims(&[(SECOND, "other")]));
    w.choose(cx, 1);
    let retry = w.only(PanelOp::PairingOffer(ORIGIN.into()));
    w.answer(cx, retry, offer(1));
    w.only(PanelOp::PairingRefuse(FIRST.into()));
    w.answer(cx, read, claims(&[(FIRST, "stale-key")]));
    w.choose(cx, 5);
    assert!(w.sent.borrow().is_empty());
}

#[gpui_kit::test]
fn devices_copy_only_the_selected_public_id_on_request(cx: &mut TestAppContext) {
    let w = DevicesWindow::new(cx);
    let initial = w.only(PanelOp::DevicesList(None));
    cx.update(|cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("before".to_owned())));
    w.answer(cx, initial, list(&[(FIRST, false), (SECOND, false)], None));
    let clipboard = |cx: &mut TestAppContext| cx.read_from_clipboard().and_then(|item| item.text());
    w.keys(cx, &["enter", "down"]);
    assert_eq!(clipboard(cx).as_deref(), Some("before"));
    w.keys(cx, &["enter"]);
    assert_eq!(clipboard(cx).as_deref(), Some(FIRST));
    w.keys(cx, &["down", "down", "enter"]);
    assert_eq!(clipboard(cx).as_deref(), Some(SECOND));
    assert!(w.sent.borrow().is_empty());
}

#[gpui_kit::test]
fn devices_revoke_needs_explicit_confirmation_for_the_selected_id(cx: &mut TestAppContext) {
    let w = DevicesWindow::new(cx);
    let initial = w.only(PanelOp::DevicesList(None));
    w.answer(cx, initial, list(&[(FIRST, false), (SECOND, false)], None));
    w.keys(
        cx,
        &["enter", "down", "down", "down", "down", "enter", "enter"],
    );
    assert!(w.sent.borrow().is_empty(), "double Enter must cancel");
    w.keys(cx, &["enter", "down", "enter", "enter"]);
    let revoke = w.only(PanelOp::DevicesRevoke(SECOND.into()));
    w.answer(
        cx,
        revoke,
        PanelReply::DeviceRevoked(DeviceRevoked { revoked: true }),
    );
    let refresh = w.only(PanelOp::DevicesList(None));
    w.answer(cx, refresh, list(&[(FIRST, false), (SECOND, true)], None));
    assert_eq!(w.view.read_with(cx, |v, cx| v.options(cx)), 5);
    assert!(w.sent.borrow().is_empty());
}

#[gpui_kit::test]
fn devices_paging_ignores_stale_answers_and_preserves_the_previous_cursor(cx: &mut TestAppContext) {
    let w = DevicesWindow::new(cx);
    let first = w.only(PanelOp::DevicesList(None));
    w.answer(cx, first, list(&[(FIRST, false)], Some(FIRST)));
    w.keys(cx, &["enter", "down", "enter"]);
    let second = w.only(PanelOp::DevicesList(Some(FIRST.into())));
    w.answer(cx, first, list(&[], None));
    assert_eq!(
        w.view.read_with(cx, |v, _| v.cursor.focused_option()),
        None,
        "a vanished phone control does not select browser pairing"
    );
    assert_eq!(
        w.view.read_with(cx, |v, cx| v.options(cx)),
        1,
        "only the independent browser entry is available while the second phone page is pending"
    );
    w.answer(cx, second, list(&[(SECOND, true)], None));
    assert_eq!(
        w.view.read_with(cx, |v, cx| v.options(cx)),
        4,
        "refresh, previous, link a computer and browser pairing"
    );
    w.keys(cx, &["enter", "down", "enter"]);
    let back = w.only(PanelOp::DevicesList(None));
    w.answer(cx, second, list(&[], None));
    assert_eq!(w.view.read_with(cx, |v, cx| v.options(cx)), 1);
    w.answer(cx, back, list(&[(FIRST, false)], Some(FIRST)));
    assert_eq!(w.view.read_with(cx, |v, cx| v.options(cx)), 6);
    assert!(w.sent.borrow().is_empty());
}

mod browsers;
mod theme_peer;

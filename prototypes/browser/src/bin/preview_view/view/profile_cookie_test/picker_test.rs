use super::*;
use serde_json::Value;
use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetForegroundWindow, GetSystemMetrics, GetWindowLongW, GetWindowRect,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW,
};

// The fixed button covers (4, 4) in CSS pixels, independent of the offscreen host's scale.
const HTML: &str = r#"<!doctype html><html><head><title>Test</title><style>button{position:fixed;left:0;top:0;width:100px;height:72px;background:rgb(24,160,96);border:0;border-radius:0}</style></head><body><aside></aside> text <button data-testid="fixture-private" value="omitted">Select</button></body></html>"#;

fn page(mut stream: TcpStream) -> std::io::Result<()> {
    if fixture_request(&stream)?.is_some() {
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{HTML}",
            HTML.len()
        )?;
    }
    Ok(())
}

fn fixture_request_cdp(view: &ICoreWebView2, method: PCWSTR, params: PCWSTR) -> Result<Value> {
    let (tx, rx) = channel();
    let reply =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
            let result = status
                .is_ok()
                .then(|| serde_json::from_str(&json).ok())
                .flatten();
            let _ = tx.send(result);
            Ok(())
        }));
    // SAFETY: each call uses a fixed method and a fixed argument on the fixture's STA.
    unsafe { view.CallDevToolsProtocolMethod(method, params, &reply)? };
    wait(&rx, Instant::now() + Duration::from_secs(4), || Ok(()))?
        .context("missing fixture response")
}

fn button_in_fixture(node: &Value) -> Option<u32> {
    if node["localName"] == "button" {
        return node["backendNodeId"].as_u64()?.try_into().ok();
    }
    node["children"]
        .as_array()?
        .iter()
        .find_map(button_in_fixture)
}

#[test]
#[ignore = "requires installed WebView2 and a disposable offscreen window"]
fn real_project_button_yields_only_its_structural_reference() -> Result<()> {
    with_fixture("manual-pick", page, |host, udf, origin| {
        with_controller(host, udf, origin, Profile::Owner, |_, view, fault| {
            navigate_fixture(view, origin, origin.to_owned(), fault)?;
            let request = |method, params| fixture_request_cdp(view, method, params);
            request(w!("DOM.enable"), w!("{}"))?;
            let doc = request(w!("DOM.getDocument"), w!(r#"{"depth":4,"pierce":false}"#))?;
            let id = button_in_fixture(&doc["root"]).context("button missing in local fixture")?;
            // The helper starts with fresh frontend bindings after a real manual click.
            request(w!("DOM.disable"), w!("{}"))?;
            request(w!("DOM.enable"), w!("{}"))?;
            let element = picker::read_selected(view, id, None, &mut || {
                ensure!(!fault.get(), "local page invalidated");
                Ok(())
            })?
            .context("local button could not be projected")?;
            ensure!(element.tag == "button");
            ensure!(element.inner.as_deref() == Some("…"));
            ensure!(element.selector == ":root > :nth-child(2) > :nth-child(2)");
            request(w!("DOM.disable"), w!("{}"))?;
            Ok(())
        })
    })
}

fn click_fixture_button(view: &ICoreWebView2) -> Result<()> {
    // Only the disposable renderer receives these three events. No Win32 input or focus calls.
    let end = Instant::now() + Duration::from_secs(4);
    for params in [
        w!(r#"{"type":"mouseMoved","x":4,"y":4}"#),
        w!(r#"{"type":"mousePressed","x":4,"y":4,"button":"left","buttons":1,"clickCount":1}"#),
        w!(r#"{"type":"mouseReleased","x":4,"y":4,"button":"left","buttons":0,"clickCount":1}"#),
    ] {
        let (tx, rx) = channel();
        let completed =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
                let _ = tx.send(status.is_ok() && json.trim() == "{}");
                Ok(())
            }));
        // SAFETY: this controller is owned by the hidden fixture STA. Method and coordinates are literals.
        unsafe {
            view.CallDevToolsProtocolMethod(w!("Input.dispatchMouseEvent"), params, &completed)?;
        }
        ensure!(wait(&rx, end, || Ok(()))?, "fixture mouse event refused");
    }
    Ok(())
}

pub(super) struct FixtureWindow {
    host: HWND,
    foreground: HWND,
}

impl FixtureWindow {
    pub(super) fn present(host: HWND) -> Result<Self> {
        // SAFETY: the fixture owns this hidden popup throughout the scope. Position it while
        // still hidden, and verify its actual OS rectangle and styles before revealing it.
        unsafe {
            ensure!(
                !IsWindowVisible(host).as_bool(),
                "fixture was already visible"
            );
            let guard = Self {
                host,
                foreground: GetForegroundWindow(),
            };
            let (x, y) = browser_proto::offscreen_origin();
            SetWindowPos(host, None, x, y, 320, 180, SWP_NOACTIVATE | SWP_NOZORDER)?;
            guard.verify(false)?;
            SetWindowPos(
                host,
                None,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            )?;
            guard.verify(true)?;
            Ok(guard)
        }
    }

    pub(super) fn verify(&self, shown: bool) -> Result<()> {
        // SAFETY: read-only queries against this test's HWND and the current virtual desktop.
        unsafe {
            let style = GetWindowLongW(self.host, GWL_EXSTYLE) as u32;
            let required = WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;
            let mut rect = RECT::default();
            GetWindowRect(self.host, &mut rect)?;
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            ensure!(
                w > 0
                    && h > 0
                    && rect.right > rect.left
                    && rect.bottom > rect.top
                    && i64::from(rect.left)
                        >= i64::from(GetSystemMetrics(SM_XVIRTUALSCREEN)) + i64::from(w)
                    && i64::from(rect.top)
                        >= i64::from(GetSystemMetrics(SM_YVIRTUALSCREEN)) + i64::from(h)
                    && MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).is_invalid(),
                "fixture intersects the desktop"
            );
            ensure!(
                style & required == required
                    && IsWindowVisible(self.host).as_bool() == shown
                    && GetForegroundWindow() == self.foreground
                    && self.host != self.foreground,
                "fixture presentation changed"
            );
        }
        Ok(())
    }
}

impl Drop for FixtureWindow {
    fn drop(&mut self) {
        // SAFETY: hide immediately on every exit, before the controller and fixture are destroyed.
        unsafe {
            let _ = ShowWindow(self.host, SW_HIDE);
        }
    }
}

fn verify_fixture_paint(view: &ICoreWebView2, surface: &FixtureWindow) -> Result<()> {
    use base64::Engine as _;
    let (tx, rx) = channel();
    let completed =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, json| {
            let _ = tx.send((status.is_ok() && json.len() <= 16 * 1024).then_some(json));
            Ok(())
        }));
    // SAFETY: this fixed 8x8 viewport sample belongs only to the local disposable fixture.
    unsafe {
        let clip = w!(
            r#"{"format":"png","captureBeyondViewport":false,"clip":{"x":0,"y":0,"width":8,"height":8,"scale":1}}"#
        );
        view.CallDevToolsProtocolMethod(w!("Page.captureScreenshot"), clip, &completed)?;
    }
    let reply = wait(&rx, Instant::now() + Duration::from_secs(4), || {
        surface.verify(true)
    })?
    .context("no fixture paint")?;
    let frame: Value = serde_json::from_str(&reply)?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(frame["data"].as_str().context("missing frame")?)?;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png)).read_info()?;
    let len = decoder
        .output_buffer_size()
        .filter(|&n| n <= 16 * 1024)
        .context("invalid fixture sample")?;
    let mut pixels = vec![0; len];
    let info = decoder.next_frame(&mut pixels)?;
    ensure!(
        matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
            && info.bit_depth == png::BitDepth::Eight
            && pixels.starts_with(&[24, 160, 96]),
        "fixture button did not paint"
    );
    Ok(())
}

#[test]
#[ignore = "requires installed WebView2 and a disposable offscreen window"]
fn capture_frame_from_the_presented_fixture_uses_native_webview_pixels() -> Result<()> {
    use base64::Engine as _;
    with_fixture("owner-preview-frame", page, |host, udf, origin| {
        with_controller(host, udf, origin, Profile::Owner, |session, view, fault| {
            let surface = FixtureWindow::present(host)?;
            ensure!(session.history_move.frame_revision().is_none());
            unsafe {
                session.controller.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: 320,
                    bottom: 180,
                })?;
                session.controller.SetIsVisible(true)?;
            }
            navigate_fixture(view, origin, origin.to_owned(), fault)?;
            let revision = session
                .history_move
                .frame_revision()
                .context("fixture was not committed")?;
            let size =
                capture::Size::controller(&session.controller).context("fixture is not visible")?;
            let image = capture::png(view, size, || {
                ensure!(!fault.get() && session.history_move.frame_revision() == Some(revision));
                surface.verify(true)
            })?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(image)?;
            let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info()?;
            let len = reader
                .output_buffer_size()
                .filter(|&n| n <= 320 * 180 * 4)
                .context("unexpected fixture image")?;
            let mut pixels = vec![0; len];
            let info = reader.next_frame(&mut pixels)?;
            ensure!(
                (info.width, info.height) == (320, 180)
                    && matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
                    && pixels.starts_with(&[24, 160, 96]),
                "fixture button was not captured"
            );
            let hidden_during_capture = capture::png(view, size, || {
                unsafe {
                    session.controller.SetIsVisible(false)?;
                }
                ensure!(
                    capture::Size::controller(&session.controller) == Some(size),
                    Refused("capture")
                );
                Ok(())
            });
            ensure!(
                hidden_during_capture.is_err(),
                "hidden capture returned pixels"
            );
            ensure!(capture::Size::controller(&session.controller).is_none());
            navigate_fixture(view, origin, origin.to_owned(), fault)?;
            ensure!(
                session
                    .history_move
                    .frame_revision()
                    .is_some_and(|next| next != revision)
            );
            Ok(())
        })
    })
}

#[test]
#[ignore = "requires installed WebView2 and a disposable offscreen window"]
fn document_commit_pin_refuses_full_navigation_until_publication_releases_it() -> Result<()> {
    with_fixture("document-commit-pin", page, |host, udf, origin| {
        with_controller(host, udf, origin, Profile::Owner, |session, view, fault| {
            navigate_fixture(view, origin, origin.to_owned(), fault)?;
            let history = &session.history_move;
            let doc = history
                .frame_revision()
                .context("fixture has no document")?;
            let pin = history.pin(doc).context("could not pin fixture")?;
            let next = format!("{origin}?after-pin");
            let (tx, rx) = channel();
            let mut token = 0;
            // SAFETY: controller, handler and local fixture are confined to this STA.
            unsafe {
                view.add_NavigationCompleted(
                    &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                        if let Some(args) = args {
                            let mut success = windows::core::BOOL::default();
                            args.IsSuccess(&mut success)?;
                            let _ = tx.send(success.as_bool());
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
                view.Navigate(&HSTRING::from(next.as_str()))?;
                let completed = wait(&rx, Instant::now() + Duration::from_secs(5), || Ok(()));
                view.remove_NavigationCompleted(token)?;
                ensure!(!completed?, "navigation committed while pinned");
            }
            ensure!(browser_proto::artifact_policy::url(view)? == origin);
            drop(pin);
            navigate_fixture(view, &next, next.clone(), fault)?;
            ensure!(history.frame_revision().is_some_and(|n| n != doc));
            Ok(())
        })
    })
}

#[test]
#[ignore = "requires installed WebView2 and a disposable offscreen window"]
fn native_overlay_click_selects_the_known_fixture_button() -> Result<()> {
    with_fixture("overlay-click", page, |host, udf, origin| {
        with_controller(host, udf, origin, Profile::Owner, |tab, view, fault| {
            let surface = FixtureWindow::present(host)?;
            // SAFETY: the sole fixture controller is fully outside the virtual desktop.
            unsafe {
                tab.controller.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: 320,
                    bottom: 180,
                })?;
                tab.controller.SetIsVisible(true)?;
            }
            navigate_fixture(view, origin, origin.to_owned(), fault)?;
            ensure!(browser_proto::artifact_policy::url(view)? == origin);
            verify_fixture_paint(view, &surface)?;
            let element = picker::from_fixture_click(
                tab,
                view,
                fault,
                || surface.verify(true),
                click_fixture_button,
                None,
            )?;
            ensure!(
                (element.tag, element.selector.as_str())
                    == ("button", ":root > :nth-child(2) > :nth-child(2)")
            );
            ensure!(element.inner.as_deref() == Some("…"));
            surface.verify(true)
        })
    })
}

fn rich_page(mut stream: TcpStream) -> std::io::Result<()> {
    if fixture_request(&stream)?.is_some() {
        // Only the green container accepts pointer input. Children carry synthetic privacy cases.
        let html = format!(
            r#"<!doctype html><meta charset="utf-8"><style>main{{position:fixed;inset:0;background:rgb(24,160,96)}}main *{{pointer-events:none}}</style><main id="9:план.1" data-api-key="private-attribute"><input type="password" value="private-password"><textarea>private-edited-text</textarea>{}</main>"#,
            "<span class='row'></span>".repeat(220)
        );
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{html}",
            html.len()
        )?;
    }
    Ok(())
}

#[test]
#[ignore = "requires installed WebView2 and a disposable offscreen window"]
fn selected_markup_from_native_click() -> Result<()> {
    with_fixture("picker-markup", rich_page, |host, udf, origin| {
        with_controller(host, udf, origin, Profile::Owner, |tab, view, fault| {
            let surface = FixtureWindow::present(host)?;
            // SAFETY: only the verified offscreen fixture's controller is presented.
            unsafe {
                tab.controller.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: 320,
                    bottom: 180,
                })?;
                tab.controller.SetIsVisible(true)?;
            }
            navigate_fixture(view, origin, origin.to_owned(), fault)?;
            for css in [true, false] {
                let element = picker::from_fixture_click(
                    tab,
                    view,
                    fault,
                    || surface.verify(true),
                    click_fixture_button,
                    Some(css),
                )?;
                let details = element
                    .details
                    .context("click returned only the legacy projection")?;
                ensure!(
                    element.tag == "main"
                        && details.selector == r"#\39 \3a \43f \43b \430 \43d \2e 1",
                    "wrong CSS selector"
                );
                ensure!(
                    details.html_truncated
                        && details.html.ends_with(crate::details::CUT)
                        && details.html.len() <= 4096
                );
                ensure!(
                    details.html.contains("type=\"password\"")
                        && details.html.contains("value=\"…\"")
                        && details.html.contains("<textarea>…</textarea>")
                );
                ensure!(!details.html.contains("private-"));
                if css {
                    ensure!(details.computed.as_ref().is_some_and(|rows|rows.contains(&("position".into(),"fixed".into()))));
                } else {
                    ensure!(
                        details.computed.is_none(),
                        "disabled CSS unexpectedly returned properties"
                    );
                }
                fixture_request_cdp(view, w!("DOM.enable"), w!("{}"))?;
                let root = fixture_request_cdp(
                    view,
                    w!("DOM.getDocument"),
                    w!(r#"{"depth":0,"pierce":false}"#),
                )?;
                let query=HSTRING::from(serde_json::json!({"nodeId":root["root"]["nodeId"],"selector":details.selector}).to_string());
                let ids =
                    fixture_request_cdp(view, w!("DOM.querySelectorAll"), PCWSTR(query.as_ptr()))?;
                ensure!(ids["nodeIds"].as_array().is_some_and(|v| v.len() == 1));
                fixture_request_cdp(view, w!("DOM.disable"), w!("{}"))?;
                surface.verify(true)?;
                eprintln!(
                    "selected markup: matches=1 masked=true truncated=true html_bytes={} css_available={} foreground_unchanged=true",
                    details.html.len(),
                    details.computed.is_some()
                );
            }
            Ok(())
        })
    })
}

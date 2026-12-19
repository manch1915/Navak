use super::*;
use picker_test::FixtureWindow;
use windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE;
use wire::Preset::{Phone, Responsive, Tablet};

// The disposable page publishes only its own sequence and its actual computed CSS.
// Two animation frames give WebView2 a chance to present the layout that changed.
const PAGE: &str = r#"<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1">
<style>
:root { --layout: other; }
@media (width: 500px) { :root { --layout: desktop; } }
@media (device-width:375px) and (min-width:375px) and (max-width:375px) { :root { --layout: phone; } }
@media (device-width:768px) and (min-width:768px) and (max-width:768px) { :root { --layout: tablet; } }
</style><body><script>
function sample() {
  const layout = getComputedStyle(document.documentElement).getPropertyValue('--layout').trim();
  const value = location.pathname + ' ' + layout;
  if (document.title !== value) document.title = value;
  requestAnimationFrame(sample);
}
requestAnimationFrame(() => requestAnimationFrame(sample));
</script>"#;

fn page(mut stream: TcpStream) -> std::io::Result<()> {
    if fixture_request(&stream)?.is_some() {
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type:text/html\r\nCache-Control:no-store\r\nConnection:close\r\nContent-Length:{}\r\n\r\n{PAGE}",
            PAGE.len()
        )?;
    }
    Ok(())
}

fn rendered(
    session: &Session<'_>,
    view: &ICoreWebView2,
    fault: &Cell<bool>,
    surface: &FixtureWindow,
    sequence: usize,
    layout: &str,
) -> Result<()> {
    let url = format!("{}measure/{sequence}", session.origin.page());
    navigate_fixture(view, &url, url.clone(), fault)?;
    let expected = format!("/measure/{sequence} {layout}");
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        surface.verify(true)?;
        ensure!(!fault.get(), "fixture navigation failed");
        // SAFETY: read only the title of this fixture's WebView on its STA.
        let title = policy::string(|out| unsafe { view.DocumentTitle(out) })?;
        if title == expected {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "expected rendered {expected:?}, observed {title:?}"
        );
        pump(Duration::from_millis(15));
    }
}

#[test]
#[ignore = "requires installed WebView2 and a disposable offscreen window"]
fn exact_mobile_css_and_responsive_after_monitor_scale_change() -> Result<()> {
    with_fixture("viewport-css", page, |host, udf, origin| {
        with_controller(host, udf, origin, Profile::Owner, |session, view, fault| {
            let surface = FixtureWindow::present(host)?;
            let controller = &session.controller;
            let c3 = controller.cast::<ICoreWebView2Controller3>()?;
            let mut viewport = Viewport::default();
            let raster = || -> Result<f64> {
                let mut value = 0.0;
                unsafe {
                    c3.RasterizationScale(&mut value)?;
                }
                Ok(value)
            };
            let poll = || surface.verify(true);
            let end = || Instant::now() + Duration::from_secs(4);
            let system_raster = raster()?;
            // SAFETY: only this offscreen controller receives the simulated monitor densities.
            // No change to Windows display settings, desktop input or user zoom.
            unsafe {
                c3.SetShouldDetectMonitorScaleChanges(false)?;
            }
            let cases = [
                (Responsive, 625, 720, Some(1.25), "desktop", 1.25),
                (Phone, 270, 900, None, "phone", 469.0 / 375.0),
                (Phone, 600, 400, None, "phone", 469.0 / 375.0),
                (Tablet, 420, 720, None, "tablet", 1.25),
                (Responsive, 625, 720, None, "desktop", 1.25),
                (Phone, 420, 720, None, "phone", 469.0 / 375.0),
                (Phone, 546, 800, Some(1.5), "phone", 563.0 / 375.0),
                (Tablet, 420, 720, None, "tablet", 1.5),
                (Responsive, 750, 720, None, "desktop", 1.5),
            ];
            for (sequence, (preset, w, h, change, layout, expected_raster)) in
                cases.into_iter().enumerate()
            {
                unsafe {
                    SetWindowPos(
                        host,
                        None,
                        0,
                        0,
                        w,
                        h,
                        SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER,
                    )?;
                    controller.SetBounds(RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    })?;
                    controller.SetIsVisible(true)?;
                    if let Some(density) = change {
                        c3.SetRasterizationScale(density)?;
                    }
                }
                let rect = [0, 0, w, h];
                if viewport.matches(preset) {
                    viewport.refit(controller, view, rect, end(), poll)?;
                } else {
                    viewport.select(preset, controller, view, rect, end(), poll)?;
                }
                rendered(session, view, fault, &surface, sequence, layout)?;
                let mut zoom = 0.0;
                let mut auto = BOOL::default();
                unsafe {
                    controller.ZoomFactor(&mut zoom)?;
                    c3.ShouldDetectMonitorScaleChanges(&mut auto)?;
                }
                ensure!(
                    zoom == 1.0 && !auto.as_bool() && (raster()? - expected_raster).abs() < 1e-9,
                    "unexpected controller state after {preset:?}"
                );
            }
            unsafe {
                c3.SetShouldDetectMonitorScaleChanges(true)?;
            }
            let deadline = end();
            while raster()? != system_raster {
                poll()?;
                ensure!(
                    Instant::now() < deadline,
                    "controller did not restore automatic scale"
                );
                pump(Duration::from_millis(15));
            }
            let rect = [0, 0, 750, 720];
            viewport.select(Phone, controller, view, rect, end(), poll)?;
            rendered(session, view, fault, &surface, cases.len(), "phone")?;
            viewport.select(Responsive, controller, view, rect, end(), poll)?;
            let mut automatic = BOOL::default();
            unsafe {
                c3.ShouldDetectMonitorScaleChanges(&mut automatic)?;
                controller.SetIsVisible(false)?;
            }
            ensure!(
                automatic.as_bool() && raster()? == system_raster,
                "automatic scale changed"
            );
            Ok(())
        })
    })
}

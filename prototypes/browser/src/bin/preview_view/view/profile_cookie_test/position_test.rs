use super::*;
use picker_test::FixtureWindow;
use windows::Win32::UI::WindowsAndMessaging::{SWP_NOSIZE, WS_CHILD, WS_VISIBLE};

fn page(mut stream: TcpStream) -> std::io::Result<()> {
    if fixture_request(&stream)?.is_some() {
        let html = "<script>setInterval(() => document.title = window.screenX + ',' + window.screenY, 30)</script>";
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{html}",
            html.len()
        )?;
    }
    Ok(())
}

fn wait_position(
    view: &ICoreWebView2,
    surface: &FixtureWindow,
    accept: impl Fn((i32, i32)) -> bool,
) -> Result<(i32, i32)> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        surface.verify(true)?;
        let title = policy::string(|out| unsafe { view.DocumentTitle(out) })?;
        if let Some((x, y)) = title.split_once(',')
            && let (Ok(x), Ok(y)) = (x.parse(), y.parse())
            && accept((x, y))
        {
            return Ok((x, y));
        }
        ensure!(
            Instant::now() < deadline,
            "unexpected page screen position {title:?}"
        );
        pump(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires installed WebView2 and a disposable offscreen window"]
fn moved_ancestor_updates_page_screen_position_without_resizing() -> Result<()> {
    with_fixture("screen-position", page, |root, udf, origin| {
        // The page's immediate parent stays at the same offset throughout the move.
        let host = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_CHILD | WS_VISIBLE,
                7,
                9,
                240,
                140,
                Some(root),
                None::<HMENU>,
                None,
                None,
            )?
        };
        with_controller(host, udf, origin, Profile::Owner, |session, view, fault| {
            let surface = FixtureWindow::present(root)?;
            let mut presentation = Presentation::new(&session.controller, view)?;
            unsafe {
                session.controller.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: 240,
                    bottom: 140,
                })?
            };
            presentation.sync(host)?;
            let url = session.origin.page();
            navigate_fixture(view, url, url.to_owned(), fault)?;
            let prior = wait_position(view, &surface, |_| true)?;
            let (x, y) = browser_proto::offscreen_origin();
            unsafe {
                SetWindowPos(
                    root,
                    None,
                    x + 160,
                    y + 96,
                    0,
                    0,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
                )?
            };
            presentation.sync(host)?;
            let current = wait_position(view, &surface, |(x, y)| x > prior.0 && y > prior.1)?;

            // As with the palette, hide the native surface while the owner moves.
            unsafe {
                let _ = ShowWindow(host, SW_HIDE);
            }
            presentation.sync(host)?;
            unsafe {
                SetWindowPos(
                    root,
                    None,
                    x,
                    y,
                    0,
                    0,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
                )?;
                let _ = ShowWindow(host, SW_SHOWNOACTIVATE);
            }
            presentation.sync(host)?;
            wait_position(view, &surface, |point| point == prior)?;
            eprintln!("page screen position {prior:?} -> {current:?}");
            Ok(())
        })
    })
}

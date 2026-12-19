use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, TryRecvError};

use browser_proto::artifact_policy;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HMENU, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::w;

use super::*;

mod agent_test;
mod browser_exit;
mod owner_open_test;
mod picker_test;
mod position_test;
mod viewport_test;

const MARKER: &str = "navak_fixture=owner_only";

fn respond(mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    let mut headers = BufReader::new((&stream).take(8192)).lines();
    let request = headers.next().transpose()?.unwrap_or_default();
    let mut marked = false;
    for header in headers {
        let header = header?;
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("cookie")
        {
            marked |= value.split(';').any(|cookie| cookie.trim() == MARKER);
        }
    }
    let (status, set_cookie) = match request.split_whitespace().nth(1) {
        Some("/write") if !marked => ("200 OK", true),
        Some("/agent") if !marked => ("200 OK", false),
        Some("/owner") if marked => ("200 OK", false),
        _ => ("409 Conflict", false),
    };
    write!(stream, "HTTP/1.1 {status}\r\n")?;
    if set_cookie {
        write!(
            stream,
            "Set-Cookie: {MARKER}; Max-Age=600; Path=/; HttpOnly; SameSite=Lax\r\n"
        )?;
    }
    stream.write_all(b"Content-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: 15\r\n\r\n<!doctype html>")
}

fn serve(
    listener: TcpListener,
    quit: Receiver<()>,
    mut respond: impl FnMut(TcpStream) -> std::io::Result<()>,
) -> std::io::Result<()> {
    while matches!(quit.try_recv(), Err(TryRecvError::Empty)) {
        match listener.accept() {
            Ok((stream, _)) => {
                // Chromium may close an unused speculative connection without sending a request.
                let _ = respond(stream);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let _ = quit.recv_timeout(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn check_memory_transitions(
    host: HWND,
    controller: &ICoreWebView2Controller,
    view: &ICoreWebView2,
) -> Result<()> {
    let mut presentation = Presentation::new(controller, view)?;
    let api = view.cast::<ICoreWebView2_19>()?;
    let check = |level| -> Result<()> {
        let mut actual = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL::default();
        // SAFETY: the test STA owns this live view. The parent stays hidden throughout.
        unsafe {
            api.MemoryUsageTargetLevel(&mut actual)?;
            ensure!(!IsWindowVisible(host).as_bool(), "test host became visible");
        }
        ensure!(actual == level, "unexpected memory target {actual:?}");
        Ok(())
    };
    presentation.sync(host)?;
    check(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW)?;
    presentation.set_visible(true)?;
    check(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL)?;
    presentation.sync(host)?;
    check(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW)
}

fn with_controller(
    host: HWND,
    udf: &Path,
    origin: &str,
    profile: Profile,
    check: impl FnOnce(&Session<'_>, &ICoreWebView2, &Cell<bool>) -> Result<()>,
) -> Result<()> {
    with_environment(host, udf, origin, profile, |project, browser| {
        let session = project
            .session(Instant::now() + Duration::from_secs(20), || Ok(()))
            .context("fixture: create WebView2 controller")?;
        let result = (|| {
            // SAFETY: the fixture owns this hidden controller on the COM STA.
            let view = unsafe { session.controller.CoreWebView2() }
                .context("fixture: get controller WebView")?;
            *browser = Some(browser_exit::Browser::pin(&view)?);
            let fault = policy::install(
                &session.controller,
                project.env,
                session.origin.clone(),
                session.history_move.clone(),
            )?;
            check(&session, &view, &fault)
        })();
        let started = Instant::now();
        let closed = session.controller.close_for_fixture();
        let elapsed_ms = started.elapsed().as_millis();
        match &closed {
            Ok(()) => eprintln!(
                "fixture controller close: profile={} elapsed_ms={elapsed_ms} ok",
                profile.name()
            ),
            Err(error) => eprintln!(
                "fixture controller close: profile={} elapsed_ms={elapsed_ms} hresult={:#010x}",
                profile.name(),
                error.code().0
            ),
        }
        artifact_policy::finish(result, closed.context("fixture: close WebView2 controller"))
    })
}

fn with_environment(
    host: HWND,
    udf: &Path,
    origin: &str,
    profile: Profile,
    check: impl FnOnce(tabs::Project<'_>, &mut Option<browser_exit::Browser>) -> Result<()>,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let local = Rc::new(LocalOrigin::parse(origin)?);
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: all WebView interfaces and callbacks below belong to this test STA.
    unsafe {
        options.set_exclusive_user_data_folder_access(true);
        options.set_are_browser_extensions_enabled(false);
        options.set_additional_browser_arguments(local.network_options());
        let options: ICoreWebView2EnvironmentOptions = options.into();
        let (tx, rx) = channel();
        let created =
            CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |s, env| {
                let _ = tx.send(s.map(|()| env));
                Ok(())
            }));
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(udf.as_os_str()),
            &options,
            &created,
        )
        .context("fixture: start WebView2 environment creation")?;
        let env = wait(&rx, deadline, || Ok(()))
            .context("fixture: wait for WebView2 environment")?
            .context("fixture: complete WebView2 environment creation")?
            .context("no test environment")?;
        let actual =
            policy::string(|out| env.cast::<ICoreWebView2Environment7>()?.UserDataFolder(out))?;
        ensure!(
            Path::new(&actual) == udf || Path::new(&actual) == udf.canonicalize()?,
            "runtime did not select the disposable UDF"
        );
        let (exit_tx, exit_rx) = channel();
        let mut token = 0;
        let env5 = env.cast::<ICoreWebView2Environment5>()?;
        env5.add_BrowserProcessExited(
            &BrowserProcessExitedEventHandler::create(Box::new(move |_, args| {
                let observed = args.and_then(|args| {
                    let mut pid = 0;
                    let mut kind = COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND::default();
                    args.BrowserProcessId(&mut pid).ok()?;
                    args.BrowserProcessExitKind(&mut kind).ok()?;
                    Some((pid, kind, Instant::now()))
                });
                let _ = exit_tx.send(observed);
                Ok(())
            })),
            &mut token,
        )?;
        let mut browser = None;
        let result = check(
            tabs::Project {
                host,
                udf,
                env: &env,
                profile,
                origin: local,
            },
            &mut browser,
        );
        // Each subsequent visit opens a new browser process, so the final read requires disk persistence.
        let exited = browser
            .context("fixture: no live WebView browser process to verify")
            .and_then(|browser| browser_exit::wait(browser, profile, &exit_rx));
        let result = artifact_policy::finish(result, exited);
        artifact_policy::finish(
            result,
            env5.remove_BrowserProcessExited(token)
                .context("fixture: remove browser exit listener"),
        )
    }
}

fn with_fixture(
    label: &str,
    respond: impl FnMut(TcpStream) -> std::io::Result<()> + Send,
    check: impl FnOnce(HWND, &Path, &str) -> Result<()>,
) -> Result<()> {
    artifact_policy::check_environment()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let origin = format!("http://{}/", listener.local_addr()?);
    let udf = browser_proto::temp_udf(label)?;
    let result = std::thread::scope(|scope| -> Result<()> {
        let (stop, quit) = channel();
        let server = scope.spawn(move || serve(listener, quit, respond));
        // SAFETY: the host is never shown or activated, and COM teardown follows all visits.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        let result = (|| -> Result<()> {
            let (x, y) = browser_proto::offscreen_origin();
            let host = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    x,
                    y,
                    16,
                    16,
                    None,
                    None::<HMENU>,
                    None,
                    None,
                )?
            };
            let result = check(host, &udf, &origin);
            artifact_policy::finish(result, unsafe { DestroyWindow(host) }.map_err(Into::into))
        })();
        unsafe { CoUninitialize() };
        drop(stop);
        server
            .join()
            .map_err(|_| anyhow::anyhow!("fixture server panicked"))??;
        result
    });
    let cleanup = browser_proto::remove_udf(&udf)
        .then_some(())
        .context("could not remove the disposable UDF");
    artifact_policy::finish(result, cleanup)
}

fn navigate_fixture(
    view: &ICoreWebView2,
    url: &str,
    expected: String,
    fault: &Cell<bool>,
) -> Result<()> {
    let (tx, rx) = channel();
    let mut token = 0;
    // SAFETY: this hidden controller and its callback run on the test STA.
    unsafe {
        view.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |view, args| {
                if let (Some(view), Some(args)) = (view, args)
                    && artifact_policy::url(&view)? == expected
                {
                    let mut status = 0;
                    args.cast::<ICoreWebView2NavigationCompletedEventArgs2>()?
                        .HttpStatusCode(&mut status)?;
                    let _ = tx.send(status);
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.Navigate(&HSTRING::from(url))
            .context("fixture: start navigation")?;
        let status = wait(&rx, Instant::now() + Duration::from_secs(15), || {
            ensure!(!fault.get(), "test navigation blocked");
            Ok(())
        })
        .context("fixture: wait for NavigationCompleted");
        let cleanup = view
            .remove_NavigationCompleted(token)
            .context("fixture: remove navigation listener");
        let status = artifact_policy::finish(status, cleanup)?;
        ensure!(status == 200, "fixture returned HTTP {status}");
    }
    Ok(())
}

#[test]
#[ignore = "requires the installed WebView2 Runtime; creates an invisible test window"]
fn owner_cookie_persists_across_restart_and_is_absent_from_agent() -> Result<()> {
    with_fixture("profile-cookie", respond, |host, udf, origin| {
        for (profile, route) in [
            (Profile::Owner, "write"),
            (Profile::Agent, "agent"),
            (Profile::Owner, "owner"),
        ] {
            with_controller(host, udf, origin, profile, |session, view, fault| {
                if route == "write" {
                    check_memory_transitions(host, &session.controller, view)?;
                }
                let url = format!("{origin}{route}");
                navigate_fixture(view, &url, url.clone(), fault)
            })
            .with_context(|| format!("fixture: {} visit {route}", profile.name()))?;
        }
        Ok(())
    })
}

#[test]
#[ignore = "requires the installed WebView2 Runtime; creates an invisible test window"]
fn reload_gets_current_route_after_post_hash_change_and_redirect() -> Result<()> {
    let (sent, requests) = channel();
    let mut reloads = 0;
    let respond = move |mut stream: TcpStream| -> std::io::Result<()> {
        let Some(line) = fixture_request(&stream)? else {
            return Ok(());
        };
        let (method, route) = line.split_once(' ').unwrap();
        let route = route.split_once(' ').unwrap().0;
        if route != "/favicon.ico" {
            sent.send(format!("{method} {route}")).unwrap();
        }
        let mut status = "200 OK";
        let mut location = "";
        let body = match (method, route) {
            ("GET", "/form") => {
                r#"<form method="post" action="/record?mode=form"></form><script>document.forms[0].submit()</script>"#
            }
            ("GET", "/record?mode=form") => {
                reloads += 1;
                match reloads {
                    1 => "<script>location.hash='part'</script>",
                    3 => {
                        status = "303 See Other";
                        location = "Location: /result?from=record#server\r\n";
                        ""
                    }
                    _ => "<!doctype html>",
                }
            }
            _ => "<!doctype html>",
        };
        write!(
            stream,
            "HTTP/1.1 {status}\r\n{location}Content-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    with_fixture("reload-route", respond, |host, udf, origin| {
        with_controller(host, udf, origin, Profile::Owner, |session, view, fault| {
            let deadline = || Instant::now() + Duration::from_secs(15);
            let poll = || {
                ensure!(!fault.get(), "test navigation blocked");
                Ok(())
            };
            session.navigate_get(view, session.origin.page(), deadline(), poll)?;
            let record = format!("{origin}record?mode=form");
            navigate_fixture(view, &format!("{origin}form"), record.clone(), fault)?;
            for expected in [
                format!("{record}#part"),
                format!("{record}#part"),
                format!("{origin}result?from=record#server"),
            ] {
                session.reload(view, deadline(), poll)?;
                ensure!(
                    artifact_policy::url(view)? == expected,
                    "unexpected reload destination"
                );
            }
            Ok(())
        })
    })?;
    ensure!(
        requests.into_iter().collect::<Vec<_>>()
            == [
                "GET /",
                "GET /form",
                "POST /record?mode=form",
                "GET /record?mode=form",
                "GET /record?mode=form",
                "GET /record?mode=form",
                "GET /result?from=record",
            ],
        "unexpected fixture request sequence"
    );
    Ok(())
}

fn fixture_request(stream: &TcpStream) -> std::io::Result<Option<String>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.set_write_timeout(Some(Duration::from_millis(500)))?;
    let mut headers = BufReader::new(stream.take(8192)).lines();
    let line = headers.next().transpose()?;
    for header in headers {
        if header?.is_empty() {
            break;
        }
    }
    Ok(line)
}

fn tab_fixture_check(view: &ICoreWebView2, expression: &str) -> Result<()> {
    let (tx, rx) = channel();
    let completed =
        webview2_com::ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
            let _ = tx.send(status.is_ok() && value == "true");
            Ok(())
        }));
    // SAFETY: only the invisible fixture document receives these static test expressions.
    unsafe { view.ExecuteScript(&HSTRING::from(expression), &completed)? };
    ensure!(
        wait(&rx, Instant::now() + Duration::from_secs(5), || Ok(()))?,
        "fixture document check failed"
    );
    Ok(())
}

#[test]
#[ignore = "requires the installed WebView2 Runtime; creates two controllers in one invisible test window"]
fn project_tabs_keep_documents_history_and_input_and_survive_a_failed_open() -> Result<()> {
    use crate::TabAction::{Close, New, Read, Select};
    use std::sync::atomic::{AtomicBool, Ordering};

    let deny_next_root = AtomicBool::new(false);
    let respond = |mut stream: TcpStream| -> std::io::Result<()> {
        let Some(line) = fixture_request(&stream)? else {
            return Ok(());
        };
        if line.starts_with("GET / ") && deny_next_root.swap(false, Ordering::SeqCst) {
            let port = stream.local_addr()?.port();
            return write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: http://localhost:{port}/denied\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        let body = r#"<!doctype html><meta name="viewport" content="width=device-width"><input id="draft">"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    with_fixture("project-tabs", respond, |host, udf, origin| {
        with_environment(host, udf, origin, Profile::Owner, |project, browser| {
            let deadline = || Instant::now() + Duration::from_secs(15);
            let rect = [0, 0, 375, 810];
            let mut pages = tabs::TabSet::open(project, None, deadline(), || Ok(()))?;
            *browser = Some(browser_exit::Browser::pin(&pages.current().view)?);
            let result = (|| -> Result<()> {
                let command = |pages: &mut tabs::TabSet<'_>, action| {
                    pages.apply(action, rect, deadline(), || Ok(()))
                };
                let first = command(&mut pages, Read)?.active;
                let initial = pages.current();
                let state = initial.session.navigate(
                    &initial.view,
                    crate::NavigationAction::Visit("/edited?record=1#details".into()),
                    deadline(),
                    || Ok(()),
                )?;
                ensure!(!state.rejected && state.can_back);
                tab_fixture_check(
                    &initial.view,
                    "(document.getElementById('draft').value = 'first tab') === 'first tab'",
                )?;
                let first_view = initial.view.clone();
                let first_controller = initial.session.controller.clone();
                pages.set_viewport(wire::Preset::Phone, rect, deadline(), || Ok(()))?;
                let opened = command(&mut pages, New)?;
                let second = opened.active;
                ensure!(!opened.rejected && second > first && opened.items == [first, second]);
                let mut visible = BOOL::default();
                let mut level = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL::default();
                // SAFETY: the fixture holds these interfaces while both controllers remain live on this STA.
                unsafe {
                    first_controller.IsVisible(&mut visible)?;
                    first_view
                        .cast::<ICoreWebView2_19>()?
                        .MemoryUsageTargetLevel(&mut level)?;
                }
                ensure!(!visible.as_bool() && level == COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
                let next = pages.current();
                let state = next.session.navigate(
                    &next.view,
                    crate::NavigationAction::Read,
                    deadline(),
                    || Ok(()),
                )?;
                ensure!(state.address.as_deref() == Some("/") && !state.can_back);
                tab_fixture_check(
                    &next.view,
                    "document.getElementById('draft').value === '' && navigator.maxTouchPoints > 0",
                )?;
                tab_fixture_check(
                    &next.view,
                    "(document.getElementById('draft').value = 'second tab') === 'second tab'",
                )?;
                ensure!(command(&mut pages, Select(first))?.active == first);
                let restored = pages.current();
                let state = restored.session.navigate(
                    &restored.view,
                    crate::NavigationAction::Read,
                    deadline(),
                    || Ok(()),
                )?;
                ensure!(
                    state.address.as_deref() == Some("/edited?record=1#details") && state.can_back
                );
                tab_fixture_check(
                    &restored.view,
                    "document.getElementById('draft').value === 'first tab'",
                )?;
                // Fail the destination's preparation before either controller changes visibility.
                for (id, closing) in [(second, false), (first, true)] {
                    let refused =
                        pages.select_or_close(id, closing, |_| Err(Refused("viewport").into()))?;
                    ensure!(
                        refused.rejected
                            && refused.active == first
                            && refused.items == [first, second]
                    );
                    tab_fixture_check(
                        &pages.current().view,
                        "document.getElementById('draft').value === 'first tab'",
                    )?;
                }
                pages.set_viewport(wire::Preset::Tablet, rect, deadline(), || Ok(()))?;
                let interrupted = pages.apply(Select(second), rect, deadline(), || {
                    Err(crate::Closed.into())
                });
                ensure!(interrupted.err().is_some_and(|e| e.is::<crate::Closed>()));
                deny_next_root.store(true, Ordering::SeqCst);
                let failed = command(&mut pages, New)?;
                ensure!(
                    failed.rejected && failed.active == first && failed.items == [first, second]
                );
                tab_fixture_check(
                    &pages.current().view,
                    "document.getElementById('draft').value === 'first tab'",
                )?;
                ensure!(command(&mut pages, Close(first))?.active == second);
                tab_fixture_check(
                    &pages.current().view,
                    "document.getElementById('draft').value === 'second tab'",
                )?;
                ensure!(command(&mut pages, Select(first))?.rejected);
                ensure!(command(&mut pages, Close(second))?.rejected);
                let third = command(&mut pages, New)?.active;
                ensure!(third > second);
                ensure!(command(&mut pages, Close(second))?.active == third);
                Ok(())
            })();
            artifact_policy::finish(result, pages.close_all())
        })
    })
}

#[test]
#[ignore = "requires the installed WebView2 Runtime; creates an invisible test window"]
fn manual_history_reads_page_navigation_and_never_resends_a_form() -> Result<()> {
    use crate::NavigationAction::{Back, Forward, Read, Visit};

    let (posted, posts) = channel();
    let (fetched, first_page) = channel();
    let respond = move |mut stream: TcpStream| -> std::io::Result<()> {
        let Some(line) = fixture_request(&stream)? else {
            return Ok(());
        };
        if line.starts_with("POST ") {
            posted.send(()).unwrap();
        }
        if line.starts_with("GET /one ") {
            fetched.send(()).unwrap();
        }
        if line.starts_with("GET /slow ") {
            std::thread::sleep(Duration::from_millis(800));
        }
        let body = if line.starts_with("GET /form ") {
            r#"<form method="post" action="/receipt"></form><script>document.forms[0].submit()</script>"#
        } else if line.starts_with("GET /same-address ") {
            "<script>history.pushState({},'', '#equal'); history.pushState({},'', '#equal')</script>"
        } else {
            "<!doctype html>"
        };
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    with_fixture("manual-history", respond, |host, udf, origin| {
        with_controller(host, udf, origin, Profile::Owner, |session, view, fault| {
            let deadline = || Instant::now() + Duration::from_secs(15);
            let poll = || {
                ensure!(!fault.get(), "navigation policy fault");
                Ok(())
            };
            session.navigate_get(view, session.origin.page(), deadline(), poll)?;
            let nav = |action| session.navigate(view, action, deadline(), poll);
            ensure!(nav(Forward)?.rejected, "unavailable direction accepted");
            let mut step = 0;
            let mut check = |action, address: &str| -> Result<wire::Navigation> {
                step += 1;
                let state = nav(action)?;
                ensure!(
                    !state.rejected && state.address.as_deref() == Some(address),
                    "step {step}: expected fixture route {address}, got {:?}, rejected={}",
                    state.address,
                    state.rejected
                );
                Ok(state)
            };
            check(Visit("/one#anchor".into()), "/one#anchor")?;
            let second = format!("{origin}two?day=1#first");
            navigate_fixture(view, &second, second.clone(), fault)?;
            ensure!(check(Read, "/two?day=1#first")?.can_back);
            ensure!(check(Back, "/one#anchor")?.can_forward);
            let _ = first_page.try_iter().count();
            session.reload(view, deadline(), poll)?;
            ensure!(
                first_page.try_iter().count() == 1,
                "reload did not fetch the document exactly once"
            );
            ensure!(check(Read, "/one#anchor")?.can_forward);
            ensure!(!check(Forward, "/two?day=1#first")?.can_forward);
            check(Visit("/two?day=1#second".into()), "/two?day=1#second")?;
            check(Back, "/two?day=1#first")?;
            check(Forward, "/two?day=1#second")?;
            let invalid = nav(Visit("//foreign.invalid/".into()))?;
            ensure!(invalid.rejected && invalid.address.as_deref() == Some("/two?day=1#second"));
            let slow = session.navigate(
                view,
                Visit("/slow".into()),
                Instant::now() + Duration::from_millis(150),
                poll,
            )?;
            ensure!(slow.rejected, "slow navigation acknowledged");
            check(Read, "/two?day=1#second")?;
            check(Back, "/two?day=1#first")?;
            navigate_fixture(
                view,
                &format!("{origin}same-address"),
                format!("{origin}same-address#equal"),
                fault,
            )?;
            let cursor = || {
                history::Cursor::read(view, deadline(), &mut { poll })?
                    .context("missing history in fixture")
            };
            let before = cursor()?;
            check(Back, "/same-address#equal")?;
            ensure!(
                Some(cursor()?.current) == before.previous,
                "acknowledged another history entry with the same address"
            );
            navigate_fixture(
                view,
                &format!("{origin}form"),
                format!("{origin}receipt"),
                fault,
            )?;
            check(Visit("/after-form".into()), "/after-form")?;
            let restored = nav(Back)?;
            ensure!(restored.rejected || restored.address.as_deref() == Some("/receipt"));
            Ok(())
        })
    })?;
    ensure!(
        posts.into_iter().count() == 1,
        "form submitted more than once"
    );
    Ok(())
}

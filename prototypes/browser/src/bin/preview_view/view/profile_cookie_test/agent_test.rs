use super::*;
use crate::{
    AgentAction,
    agent_wire::{Data, Step},
    profile_store,
};
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::os::windows::process::CommandExt as _;
use std::process::Command;
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

mod cookie_probe;

fn process_stamp(pid: u32) -> Result<u64> {
    // SAFETY: the query-only handle is transferred directly to OwnedHandle.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }?;
    // SAFETY: OpenProcess returned a new handle that has exactly one owner here.
    let owner = unsafe { OwnedHandle::from_raw_handle(raw.0) };
    let (mut born, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: four live output buffers, and the process remains pinned throughout.
    unsafe {
        GetProcessTimes(
            HANDLE(owner.as_raw_handle()),
            &mut born,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }?;
    Ok((u64::from(born.dwHighDateTime) << 32) | u64::from(born.dwLowDateTime))
}

fn record_host(host: HWND, browser: u32) -> Result<()> {
    let mut owner = 0;
    let mut rect = RECT::default();
    // SAFETY: the fixture owns this top-level window on its STA. These calls only read it.
    let (visible, left, top, width, height) = unsafe {
        ensure!(GetWindowThreadProcessId(host, Some(&mut owner)) != 0);
        GetWindowRect(host, &mut rect)?;
        (
            IsWindowVisible(host).as_bool(),
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    let outside = rect.right <= left
        || rect.left >= left.saturating_add(width)
        || rect.bottom <= top
        || rect.top >= top.saturating_add(height);
    ensure!(
        !visible && outside && owner == std::process::id(),
        "unexpected fixture window"
    );
    eprintln!(
        "fixture native host: hwnd={} hwnd_pid={} hwnd_created={} browser_pid={} browser_created={} visible={} outside={} rect=[{},{},{},{}]",
        host.0 as usize,
        owner,
        process_stamp(owner)?,
        browser,
        process_stamp(browser)?,
        visible,
        outside,
        rect.left,
        rect.top,
        rect.right,
        rect.bottom
    );
    Ok(())
}

// A speculative TCP connection and a complete HTTP request are separate observations.
fn observe_other_origin(
    listener: TcpListener,
    stop: std::sync::mpsc::Receiver<()>,
) -> std::io::Result<(usize, usize)> {
    let mut connections = 0;
    let mut requests = 0;
    serve(listener, stop, |mut socket| {
        connections += 1;
        if let Some(line) = fixture_request(&socket)? {
            if line
                .split_whitespace()
                .last()
                .is_some_and(|part| part.starts_with("HTTP/"))
            {
                requests += 1;
            }
            socket.write_all(
                b"HTTP/1.1 204 No Content\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
            )?;
        }
        Ok(())
    })?;
    Ok((connections, requests))
}

// Launch the actual helper test binary in a fresh home. No process environment is
// modified in the parent test runner and no installed profile is opened.
#[test]
#[ignore = "requires installed WebView2; uses a hidden disposable window"]
fn private_preview_reads_geometry_and_rejects_stale_documents() -> Result<()> {
    const NAME: &str = "view::profile_cookie_test::agent_test::private_preview_reads_geometry_and_rejects_stale_documents";
    const CHILD: &str = "NAVAK_PRIVATE_PREVIEW_FIXTURE";
    if std::env::var_os(CHILD).is_none() {
        let home = browser_proto::temp_udf("local-preview")?;
        // SAFETY: the fixture records a handle value without accessing the foreground window.
        let before = unsafe { GetForegroundWindow() };
        let result = Command::new(std::env::current_exe()?)
            .creation_flags(0x0800_0000)
            .env(CHILD, &home)
            .env("NAVAK_HOME", &home)
            .env("NAVAK_TEST_OFFSCREEN", "1")
            .args([
                "--ignored",
                "--exact",
                NAME,
                "--nocapture",
                "--test-threads=1",
            ])
            .status();
        let clean = browser_proto::remove_udf(&home);
        // SAFETY: this repeats the read-only foreground query after child cleanup.
        ensure!(
            clean && unsafe { GetForegroundWindow() } == before,
            "fixture cleanup or foreground changed"
        );
        ensure!(result?.success(), "private preview fixture failed");
        return Ok(());
    }
    let home = std::env::var_os(CHILD).context("missing fixture home")?;
    ensure!(
        std::env::var_os("NAVAK_HOME") == Some(home.clone()),
        "fixture home differs"
    );
    let data = PathBuf::from(home).join("data");
    std::fs::create_dir(&data)?;
    let exe = std::env::current_exe()?.canonicalize()?;
    let directory = profile_store::Directory::open(
        &data,
        exe.parent().context("missing helper directory")?,
        None,
    )
    .map_err(|_| anyhow::anyhow!("invalid isolated profile"))?;
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    other.set_nonblocking(true)?;
    let trap = other.local_addr()?;
    let (stop, quit) = channel();
    let observer = std::thread::spawn(move || observe_other_origin(other, quit));
    let html = format!(
        r#"<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><img src="http://{trap}/blocked"><p>Fixture</p>"#
    );
    let (private_hit, visits) = channel();
    let (owner_hit, owner_visit) = channel();
    let scenario = with_fixture(
        "private-view",
        move |mut stream| {
            // Windows accepted sockets inherit the listener's nonblocking mode.
            stream.set_nonblocking(false)?;
            stream.set_write_timeout(Some(Duration::from_millis(500)))?;
            stream.set_read_timeout(Some(Duration::from_millis(500)))?;
            let Some((request, has_owner)) = cookie_probe::request(&stream)? else {
                return Ok(());
            };
            let cookie = match request.split_whitespace().nth(1) {
                Some("/owner-seed") => {
                    eprintln!("fixture HTTP seed received");
                    "Set-Cookie: private_fixture=owner; Path=/; HttpOnly; SameSite=Lax\r\n"
                }
                Some("/owner-check") => {
                    let _ = owner_hit.send(has_owner);
                    ""
                }
                Some("/") => {
                    eprintln!("fixture HTTP private root: owner_cookie={has_owner}");
                    let _ = private_hit.send(has_owner);
                    ""
                }
                _ => "",
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\n{cookie}Content-Type: text/html\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{html}",
                html.len()
            )?;
            Ok(())
        },
        |host, _, origin| {
            with_environment(
                host,
                &directory.path,
                origin,
                Profile::Owner,
                |project, browser| {
                    let deadline = || Instant::now() + Duration::from_secs(15);
                    let owner = project.session(deadline(), || Ok(()))?;
                    // SAFETY: the fixture created this hidden controller on the current STA.
                    let owner_view = unsafe { owner.controller.CoreWebView2()? };
                    let pid = Session::browser_pid(&owner_view)?;
                    *browser = Some(browser_exit::Browser::pin(&owner_view)?);
                    record_host(host, pid)?;
                    let mut private = None;
                    let scenario = (|| -> Result<()> {
                        let owner_fault = policy::install(
                            &owner.controller,
                            project.env,
                            project.origin.clone(),
                            owner.history_move.clone(),
                        )?;
                        let seed = format!("{}owner-seed", project.origin.page());
                        owner
                            .navigate_get(&owner_view, &seed, deadline(), || {
                                ensure!(!owner_fault.get());
                                Ok(())
                            })
                            .context("owner cookie seed navigation")?;
                        eprintln!("fixture owner cookie seed delivered");
                        let check = format!("{}owner-check", project.origin.page());
                        owner.navigate_get(&owner_view, &check, deadline(), || {
                            ensure!(!owner_fault.get());
                            Ok(())
                        })?;
                        ensure!(
                            owner_visit.try_recv() == Ok(true),
                            "the owner did not return its freshly seeded cookie"
                        );
                        eprintln!("fixture HTTP owner marker confirmed");
                        let mut apply = |action| {
                            let stage = match &action {
                                AgentAction::Open => "open".to_owned(),
                                AgentAction::Document => "existing_document".to_owned(),
                                AgentAction::Close => "close".to_owned(),
                                AgentAction::Step(_, step) => format!("{step:?}"),
                            };
                            tabs::agent::apply(
                                &mut private,
                                &project,
                                pid,
                                action,
                                [0, 0, 800, 600],
                                deadline(),
                                || Ok(()),
                            )
                            .with_context(|| format!("private preview operation {stage}"))
                            .inspect(|data| {
                                if let Data::Layout { width, height } = data {
                                    eprintln!(
                                        "fixture private layout: width={width} height={height}"
                                    );
                                } else if matches!(data, Data::FrameResized {}) {
                                    eprintln!("fixture private resize signal received");
                                }
                            })
                        };
                        let Data::Document { revision } = apply(AgentAction::Open)? else {
                            anyhow::bail!("missing document")
                        };
                        ensure!(matches!(
                            apply(AgentAction::Step(revision, Step::EnablePage))?,
                            Data::Applied {}
                        ));
                        let original = apply(AgentAction::Step(revision, Step::Layout))?;
                        ensure!(matches!(original, Data::Layout { .. }));
                        ensure!(matches!(
                            apply(AgentAction::Step(revision, Step::Phone))?,
                            Data::Applied {}
                        ));
                        ensure!(matches!(
                            apply(AgentAction::Step(revision, Step::TouchOn))?,
                            Data::Applied {}
                        ));
                        let size = apply(AgentAction::Step(revision, Step::Layout))?;
                        ensure!(
                            matches!(
                                size,
                                Data::Layout {
                                    width: 375,
                                    height: 812
                                }
                            ),
                            "unexpected phone layout {size:?}"
                        );
                        let end = deadline();
                        loop {
                            match apply(AgentAction::Step(revision, Step::NextEvent))? {
                                Data::FrameResized {} => break,
                                Data::NoEvent {} | Data::DocumentUpdated {}
                                    if Instant::now() < end =>
                                {
                                    pump(Duration::from_millis(15))
                                }
                                _ => anyhow::bail!("missing document-bound resize event"),
                            }
                        }
                        ensure!(matches!(
                            apply(AgentAction::Step(revision, Step::Tablet))?,
                            Data::Applied {}
                        ));
                        ensure!(matches!(
                            apply(AgentAction::Step(revision, Step::Layout))?,
                            Data::Layout {
                                width: 768,
                                height: 1024
                            }
                        ));
                        ensure!(matches!(
                            apply(AgentAction::Step(revision, Step::Responsive))?,
                            Data::Applied {}
                        ));
                        ensure!(matches!(
                            apply(AgentAction::Step(revision, Step::TouchOff))?,
                            Data::Applied {}
                        ));
                        ensure!(apply(AgentAction::Step(revision, Step::Layout))? == original);
                        ensure!(
                            apply(AgentAction::Step(
                                revision.checked_add(1).context("revision")?,
                                Step::Layout
                            ))
                            .is_err()
                        );
                        ensure!(matches!(apply(AgentAction::Close)?, Data::Applied {}));
                        ensure!(apply(AgentAction::Step(revision, Step::Layout)).is_err());
                        ensure!(
                            apply(AgentAction::Document).is_err(),
                            "a snapshot preflight must not create a controller"
                        );
                        let Data::Document { revision: next } = apply(AgentAction::Open)? else {
                            anyhow::bail!("missing new document");
                        };
                        ensure!(
                            apply(AgentAction::Step(revision, Step::Snapshot)).is_err(),
                            "a replacement document must reject the old snapshot before any AX read"
                        );
                        ensure!(
                            next != revision
                                && apply(AgentAction::Step(revision, Step::Layout)).is_err()
                        );
                        ensure!(matches!(apply(AgentAction::Close)?, Data::Applied {}));
                        let mut visible = BOOL::default();
                        // SAFETY: read only the visibility of the fixture's own live controller.
                        unsafe {
                            owner.controller.IsVisible(&mut visible)?;
                        }
                        ensure!(!visible.as_bool());
                        Ok(())
                    })();
                    if let Err(error) = &scenario {
                        eprintln!("fixture operation failed before cleanup: {error:#}");
                    }
                    let agent_closed = tabs::agent::close(&mut private)
                        .context("close private fixture controller");
                    let owner_closed = owner
                        .controller
                        .close_for_fixture()
                        .context("close owner fixture controller");
                    artifact_policy::finish(
                        scenario,
                        artifact_policy::finish(agent_closed, owner_closed),
                    )
                },
            )
        },
    );
    drop(stop);
    let (connections, requests) = observer
        .join()
        .map_err(|_| anyhow::anyhow!("fixture sink thread"))??;
    let visits = visits.try_iter().collect::<Vec<_>>();
    let owner_cookie = visits.contains(&true);
    eprintln!("fixture cross-origin sink: connections={connections} http_requests={requests}");
    eprintln!(
        "fixture private page requests: count={} owner_cookie={owner_cookie}",
        visits.len()
    );
    let isolation = (|| -> Result<()> {
        ensure!(requests == 0, "cross-origin HTTP reached the fixture");
        ensure!(connections == 0, "cross-origin TCP reached the fixture");
        ensure!(
            !owner_cookie,
            "an owner cookie reached the private controller"
        );
        Ok(())
    })();
    artifact_policy::finish(scenario, isolation)?;
    ensure!(
        visits.len() == 2,
        "the private preview was not loaded twice"
    );
    Ok(())
}

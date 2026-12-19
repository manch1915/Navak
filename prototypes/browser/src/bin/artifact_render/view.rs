use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use browser_proto::artifact_policy::{self, Document, finish};
use browser_proto::browser_process::BrowserProcess;
use serde_json::Value;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2Controller, ICoreWebView2Environment,
    ICoreWebView2Environment5, ICoreWebView2Environment10, ICoreWebView2EnvironmentOptions,
};
use webview2_com::{
    BrowserProcessExitedEventHandler, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler,
};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, HMENU, MSG, PM_REMOVE, PeekMessageW,
    TranslateMessage, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{HSTRING, Interface, PCWSTR, w};

use super::{artifact_export, page, request::Operation};

pub(super) fn pump(deadline: Instant) -> Result<()> {
    ensure!(Instant::now() < deadline, "WebView2 timed out");
    let mut msg = MSG::default();
    // SAFETY: dispatch a bounded batch of messages on the owning STA.
    unsafe {
        for _ in 0..32 {
            if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    std::thread::sleep(Duration::from_millis(5));
    Ok(())
}

pub(super) fn receive<T>(rx: &Receiver<T>, deadline: Instant) -> Result<T> {
    loop {
        match rx.try_recv() {
            Ok(result) => return Ok(result),
            Err(TryRecvError::Disconnected) => bail!("WebView2 callback disconnected"),
            Err(TryRecvError::Empty) => pump(deadline)?,
        }
    }
}

pub(super) fn render(
    doc: Document,
    operation: Operation,
    root: &Path,
    deadline: Instant,
    managed: Option<&super::managed::ManagedLease>,
) -> Result<Value> {
    // SAFETY: one STA and one invisible, non-activating parent HWND on the main thread.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let mut browser = None;
    let result = (|| {
        let (x, y) = browser_proto::offscreen_origin();
        let host = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                x,
                y,
                1024,
                768,
                None,
                None::<HMENU>,
                None,
                None,
            )?
        };
        let result = open(host, doc, operation, root, deadline, &mut browser, managed);
        finish(result, unsafe { DestroyWindow(host) }.map_err(Into::into))
    })();
    // SAFETY: every COM interface has left scope, and initialization above succeeded.
    unsafe { CoUninitialize() };
    if let Some(browser) = browser {
        // The host HWND and the STA must release their WebView resources before
        // the exclusive browser can finish. Its process handle survives both.
        match browser.exited_within(6000) {
            Ok(true) => result,
            Ok(false) if managed.is_some() => result.map(|mut image| {
                image["pending_job_cleanup"] = serde_json::json!(browser.id());
                image
            }),
            Ok(false) => finish(result, Err(anyhow::anyhow!("browser exit unconfirmed"))),
            Err(err) => finish(result, Err(err)),
        }
    } else {
        result
    }
}

fn open(
    host: HWND,
    doc: Document,
    operation: Operation,
    root: &Path,
    deadline: Instant,
    browser: &mut Option<BrowserProcess>,
    managed: Option<&super::managed::ManagedLease>,
) -> Result<Value> {
    let profile = root.join("p");
    let options: ICoreWebView2EnvironmentOptions = doc.offline_options(&profile)?.into();
    let (tx, rx) = channel();
    let created =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, env| {
            let _ = tx.send(status.map(|()| env));
            Ok(())
        }));
    // SAFETY: loader and callbacks run on this STA; profile is unique per invocation.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(profile.as_os_str()),
            &options,
            &created,
        )?
    };
    let env = receive(&rx, deadline)
        .context("waiting for WebView2 environment")??
        .context("no WebView2 environment")?;
    artifact_policy::verify_profile(&env, &profile)?;
    let (exited_tx, exited_rx) = channel();
    let mut token = 0;
    let env5 = env.cast::<ICoreWebView2Environment5>()?;
    unsafe {
        env5.add_BrowserProcessExited(
            &BrowserProcessExitedEventHandler::create(Box::new(move |_, _| {
                let _ = exited_tx.send(());
                Ok(())
            })),
            &mut token,
        )?;
    }

    let result = (|| {
        let (tx, rx) = channel();
        let created = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |status, controller| {
                if let Err(err) = tx.send(status.map(|()| controller))
                    && let Ok(Some(late)) = err.0
                {
                    // The operation timed out before the callback was delivered.
                    unsafe { late.Close()? };
                }
                Ok(())
            },
        ));
        let env10 = env.cast::<ICoreWebView2Environment10>()?;
        // SAFETY: configure this disposable profile on the environment's STA.
        unsafe {
            let options = env10.CreateCoreWebView2ControllerOptions()?;
            options.SetProfileName(w!("a"))?;
            options.SetIsInPrivateModeEnabled(true)?;
            env10.CreateCoreWebView2ControllerWithOptions(host, &options, &created)?;
        }
        let controller = receive(&rx, deadline)
            .context("waiting for WebView2 controller")??
            .context("no WebView2 controller")?;
        let result = (|| {
            // SAFETY: this STA owns the live controller.
            let process = BrowserProcess::pin(&unsafe { controller.CoreWebView2()? })?;
            let pid = process.id();
            *browser = Some(process);
            if let Some(lease) = managed {
                lease.confirm_browser(pid, deadline)?;
            }
            let image = export(&controller, &env, doc, operation, deadline)?;
            let mut after = 0;
            // SAFETY: the controller is still open on this STA.
            unsafe { controller.CoreWebView2()?.BrowserProcessId(&mut after)? };
            ensure!(after == pid, "browser process changed during export");
            Ok(image)
        })();
        // SAFETY: close even after partial policy installation or failed navigation.
        finish(result, unsafe { controller.Close() }.map_err(Into::into))
    })();
    if browser.is_some() {
        return result;
    }
    // Controller creation failed before a browser could be identified.
    let shutdown = receive(&exited_rx, Instant::now() + Duration::from_secs(6))
        .context("browser exit unconfirmed");
    finish(result, shutdown)
}

fn export(
    controller: &ICoreWebView2Controller,
    env: &ICoreWebView2Environment,
    doc: Document,
    operation: Operation,
    deadline: Instant,
) -> Result<Value> {
    let url = doc.url.clone();
    let required_assets = doc.asset_count();
    let events = artifact_policy::install(controller, env, doc)?;
    // SAFETY: the fixed document policy is installed before the first navigation.
    let view = unsafe {
        controller.SetBounds(RECT {
            left: 0,
            top: 0,
            right: if matches!(operation, Operation::Page { .. }) {
                page::SIDE as i32
            } else {
                1024
            },
            bottom: 768,
        })?;
        controller.SetIsVisible(true)?;
        let view = controller.CoreWebView2()?;
        if let Operation::Page { theme, .. } = operation {
            page::configure(&view, theme, deadline).context("configuring the page viewport")?;
        }
        view.Navigate(&HSTRING::from(&url))?;
        view
    };
    while events.documents.get() != 1
        || (events.assets.get() as usize) < required_assets
        || artifact_policy::url(&view)? != url
    {
        let stage = if events.documents.get() != 1 {
            "waiting for the prepared document"
        } else if (events.assets.get() as usize) < required_assets {
            "waiting for the prepared document assets"
        } else {
            "waiting for the prepared document address"
        };
        pump(deadline).context(stage)?;
    }
    let format = match operation {
        Operation::Page { index, .. } => {
            return page::capture(&view, &url, index, deadline)
                .context("capturing the document page");
        }
        Operation::Diagram(format) => format,
    };
    loop {
        let (tx, rx) = channel();
        artifact_export::start(Some(&view), &events, format, move |reply| {
            let _ = tx.send(reply);
        })?;
        let reply = receive(&rx, deadline)?;
        if reply["ok"] == true {
            return Ok(reply);
        }
        let message = reply["error"].as_str().unwrap_or("diagram export failed");
        // The module and bundle can already be served while Mermaid is still laying out text.
        ensure!(message == "No rendered Mermaid diagram", "{message}");
        let retry = Instant::now() + Duration::from_millis(100);
        while Instant::now() < retry {
            pump(deadline)?;
        }
    }
}

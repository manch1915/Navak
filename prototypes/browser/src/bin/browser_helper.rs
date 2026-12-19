//! The browser helper: owns one WebView2 environment and one tab, places it
//! in a host window (its own, a child of a foreign window, or a popup owned
//! by a foreign window) and answers CDP calls through the COM bridge.
//!
//! Protocol: it waits for a `go` line on stdin, then emits JSON events on
//! stdout (`ready`, `focus`, `browser_exited`, ...) and answers command lines
//! `<id> <verb> <rest>` with `{"ev":"reply","id":<id>,...}`.
//!
//! Usage: `browser_helper --mode standalone|child|owned [--parent HWND]
//! --rect X,Y,W,H --udf DIR --url URL [--hosting windowed|w2v]
//! [--browser-args ARGS]`
//!
//! A prepared document uses `--artifact html|markdown|mermaid --index PATH --library DIR`
//! with the same host geometry. A rendered Mermaid page also supports the argument-free
//! `artifact-export-svg` and `artifact-export-png` commands.

#![windows_subsystem = "windows"]

#[path = "browser_helper/artifact.rs"]
mod artifact;
#[path = "browser_helper/artifact_export.rs"]
mod artifact_export;

use std::cell::{Cell, RefCell};
use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use browser_proto::artifact_policy::{Document, Events, finish};
use serde_json::{Value, json};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC,
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2_19,
    ICoreWebView2AcceleratorKeyPressedEventArgs, ICoreWebView2Controller, ICoreWebView2Environment,
    ICoreWebView2Environment5, ICoreWebView2EnvironmentOptions,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BrowserProcessExitedEventHandler,
    CallDevToolsProtocolMethodCompletedHandler, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    FocusChangedEventHandler, MoveFocusRequestedEventHandler, NavigationCompletedEventHandler,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EVENT_OBJECT_LOCATIONCHANGE,
    EnumChildWindows, GetClientRect, GetMessageW, GetWindowRect, GetWindowThreadProcessId, HMENU,
    MSG, OBJID_WINDOW, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
    WINEVENT_OUTOFCONTEXT, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};
use windows::core::{HSTRING, Interface, PCWSTR, w};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Standalone,
    Child,
    Owned,
}

struct Args {
    mode: Mode,
    parent: isize,
    rect: (i32, i32, i32, i32),
    udf: String,
    url: String,
    hosting: String,
    browser_args: String,
    artifact: Option<Document>,
}

fn parse_args() -> Result<Args> {
    let mut a = Args {
        mode: Mode::Standalone,
        parent: 0,
        rect: (0, 0, 1024, 768),
        udf: String::new(),
        url: String::new(),
        hosting: "windowed".into(),
        browser_args: String::new(),
        artifact: None,
    };
    let (mut kind, mut index, mut library) = (None, None, None);
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--mode" => {
                a.mode = match value.as_str() {
                    "standalone" => Mode::Standalone,
                    "child" => Mode::Child,
                    "owned" => Mode::Owned,
                    other => bail!("unknown mode {other}"),
                }
            }
            "--parent" => a.parent = value.parse()?,
            "--rect" => {
                let v: Vec<i32> = value.split(',').map(str::parse).collect::<Result<_, _>>()?;
                if v.len() != 4 {
                    bail!("--rect needs X,Y,W,H");
                }
                a.rect = (v[0], v[1], v[2], v[3]);
            }
            "--udf" => a.udf = value,
            "--url" => a.url = value,
            "--hosting" => a.hosting = value,
            "--browser-args" => a.browser_args = value,
            "--artifact" => kind = Some(value),
            "--index" => index = Some(value),
            "--library" => library = Some(value),
            other => bail!("unknown flag {other}"),
        }
    }
    if let Some(kind) = kind {
        anyhow::ensure!(
            a.udf.is_empty() && a.url.is_empty() && a.browser_args.is_empty(),
            "artifact mode owns its URL, profile and browser arguments"
        );
        let doc = artifact::document(
            &kind,
            index.as_deref().context("missing --index")?,
            library.as_deref().context("missing --library")?,
        )?;
        a.url = doc.url.clone();
        a.artifact = Some(doc);
    } else if index.is_some() || library.is_some() {
        bail!("--index and --library require --artifact");
    } else if a.udf.is_empty() || a.url.is_empty() {
        bail!("--udf and --url are required");
    }
    Ok(a)
}

fn emit(v: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

thread_local! {
    static START: Cell<Option<Instant>> = const { Cell::new(None) };
    // Owned popup: the owner, our popup and the popup's offset from the
    // owner's client origin.
    static FOLLOW: Cell<(isize, isize, i32, i32)> = const { Cell::new((0, 0, 0, 0)) };
}

fn ms() -> f64 {
    START.with(|s| s.get().map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0))
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: default processing for a window this thread created.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Keeps the owned popup glued to its owner's client area.
extern "system" fn follow_owner(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let (owner, popup, dx, dy) = FOLLOW.with(Cell::get);
    if hwnd.0 as isize != owner || id_object != OBJID_WINDOW.0 {
        return;
    }
    let mut origin = POINT { x: dx, y: dy };
    // SAFETY: `owner` is a window handle (a stale one makes the calls fail
    // harmlessly); the popup belongs to this thread.
    unsafe {
        let _ = ClientToScreen(HWND(owner as *mut _), &mut origin);
        let _ = SetWindowPos(
            HWND(popup as *mut _),
            None,
            origin.x,
            origin.y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn create_host(args: &Args) -> Result<HWND> {
    // SAFETY: registering a class with a static wndproc and creating a
    // window on this thread; the parent/owner handle comes from the caller
    // and a bad one makes CreateWindowExW fail with an error.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("NavakBrowserHost");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let (x, y, cw, ch) = args.rect;
        let parent = HWND(args.parent as *mut _);
        let hwnd = match args.mode {
            Mode::Standalone => {
                let (ox, oy) = browser_proto::offscreen_origin();
                let h = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    class,
                    w!("navak browser"),
                    WS_POPUP | WS_CLIPCHILDREN,
                    ox,
                    oy,
                    cw,
                    ch,
                    None,
                    None::<HMENU>,
                    Some(instance.into()),
                    None,
                )?;
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                h
            }
            Mode::Child => CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("navak browser"),
                WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                x,
                y,
                cw,
                ch,
                Some(parent),
                None::<HMENU>,
                Some(instance.into()),
                None,
            )?,
            Mode::Owned => {
                let mut origin = POINT { x, y };
                let _ = ClientToScreen(parent, &mut origin);
                let h = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    class,
                    w!("navak browser"),
                    WS_POPUP | WS_CLIPCHILDREN,
                    origin.x,
                    origin.y,
                    cw,
                    ch,
                    Some(parent),
                    None::<HMENU>,
                    Some(instance.into()),
                    None,
                )?;
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                FOLLOW.with(|f| f.set((args.parent, h.0 as isize, x, y)));
                let mut owner_pid = 0u32;
                let owner_tid = GetWindowThreadProcessId(parent, Some(&mut owner_pid));
                let hook = SetWinEventHook(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(follow_owner),
                    owner_pid,
                    owner_tid,
                    WINEVENT_OUTOFCONTEXT,
                );
                if hook.is_invalid() {
                    emit(json!({"ev": "warn", "what": "SetWinEventHook failed"}));
                }
                h
            }
        };
        let _ = WINDOW_STYLE(0);
        Ok(hwnd)
    }
}

struct Tab {
    env: ICoreWebView2Environment,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    host: HWND,
    browser_exited: Rc<Cell<bool>>,
    artifact_events: Option<Rc<Events>>,
}

fn create_tab(args: &Args, host: HWND) -> Result<Tab> {
    let options = if let Some(doc) = &args.artifact {
        doc.offline_options(Path::new(&args.udf))?
    } else {
        let options = CoreWebView2EnvironmentOptions::default();
        if !args.browser_args.is_empty() {
            // SAFETY: options belong to this measurement controller.
            unsafe { options.set_additional_browser_arguments(args.browser_args.clone()) };
        }
        options
    };
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let udf = HSTRING::from(args.udf.as_str());
    let (tx, rx) = channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            // SAFETY: arguments are live COM objects and strings for the
            // duration of the call.
            unsafe {
                CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &udf, &options, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }
        }),
        Box::new(move |result, env| {
            result?;
            let _ = tx.send(env);
            Ok(())
        }),
    )
    .map_err(|e| anyhow::anyhow!("environment: {e:?}"))?;
    let env = rx.recv()?.context("no environment")?;
    if args.artifact.is_some() {
        artifact::verify_profile(&env, Path::new(&args.udf))?;
    }
    emit(json!({"ev": "phase", "what": "environment", "ms": ms()}));

    let browser_exited = Rc::new(Cell::new(false));
    if let Ok(env5) = env.cast::<ICoreWebView2Environment5>() {
        let flag = browser_exited.clone();
        let mut token = 0i64;
        // SAFETY: registering an event handler on a live environment.
        unsafe {
            env5.add_BrowserProcessExited(
                &BrowserProcessExitedEventHandler::create(Box::new(move |_, _| {
                    flag.set(true);
                    emit(json!({"ev": "browser_exited", "ms": ms()}));
                    Ok(())
                })),
                &mut token,
            )?;
        }
    }

    let (tx, rx) = channel();
    let env_for_call = env.clone();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            // SAFETY: `host` is our live window; `handler` is a live COM object.
            unsafe {
                env_for_call
                    .CreateCoreWebView2Controller(host, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }
        }),
        Box::new(move |result, controller| {
            result?;
            let _ = tx.send(controller);
            Ok(())
        }),
    )
    .map_err(|e| anyhow::anyhow!("controller: {e:?}"))?;
    let controller = rx.recv()?.context("no controller")?;
    emit(json!({"ev": "phase", "what": "controller", "ms": ms()}));

    // SAFETY: calls on live COM objects created above, on their thread.
    let webview = unsafe {
        let mut rect = RECT::default();
        GetClientRect(host, &mut rect)?;
        controller.SetBounds(rect)?;
        controller.SetIsVisible(true)?;
        let mut token = 0i64;
        controller.add_GotFocus(
            &FocusChangedEventHandler::create(Box::new(|_, _| {
                emit(json!({"ev": "focus", "what": "got", "ms": ms()}));
                Ok(())
            })),
            &mut token,
        )?;
        controller.add_LostFocus(
            &FocusChangedEventHandler::create(Box::new(|_, _| {
                emit(json!({"ev": "focus", "what": "lost", "ms": ms()}));
                Ok(())
            })),
            &mut token,
        )?;
        controller.add_MoveFocusRequested(
            &MoveFocusRequestedEventHandler::create(Box::new(|_, _| {
                emit(json!({"ev": "move_focus_requested", "ms": ms()}));
                Ok(())
            })),
            &mut token,
        )?;
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(
                |_, args: Option<ICoreWebView2AcceleratorKeyPressedEventArgs>| {
                    let mut vk = 0u32;
                    if let Some(a) = args {
                        let _ = a.VirtualKey(&mut vk);
                    }
                    emit(json!({"ev": "accelerator_key", "vk": vk, "ms": ms()}));
                    Ok(())
                },
            )),
            &mut token,
        )?;
        let webview = controller.CoreWebView2()?;
        let expected = args.artifact.as_ref().map(|doc| doc.url.clone());
        let mut first = true;
        webview.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |wv, args| {
                if let Some(expected) = &expected
                    && wv.as_ref().map(artifact::url).transpose()?.as_ref() != Some(expected)
                {
                    return Ok(());
                }
                let mut ok = windows::core::BOOL(0);
                let mut error = webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                if let Some(a) = args {
                    let _ = a.IsSuccess(&mut ok);
                    let _ = a.WebErrorStatus(&mut error);
                }
                let mut pid = 0u32;
                if let Some(wv) = wv {
                    let _ = wv.BrowserProcessId(&mut pid);
                }
                emit(json!({"ev": if first { "ready" } else { "navigated" },
                    "ms": ms(), "success": ok.as_bool(), "web_error": error.0, "browser_pid": pid}));
                first = false;
                Ok(())
            })),
            &mut token,
        )?;
        webview
    };
    Ok(Tab {
        artifact_events: None,
        env,
        controller: Some(controller),
        webview: Some(webview),
        host,
        browser_exited,
    })
}

fn child_windows(parent: HWND) -> Vec<Value> {
    extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> windows::core::BOOL {
        // SAFETY: `lp` is the address of the Vec below, alive for the
        // duration of EnumChildWindows.
        let list = unsafe { &mut *(lp.0 as *mut Vec<Value>) };
        let mut r = RECT::default();
        // SAFETY: plain query on a window handle given by the enumeration.
        let _ = unsafe { GetWindowRect(hwnd, &mut r) };
        list.push(
            json!({"hwnd": hwnd.0 as isize, "class": browser_proto::window_class(hwnd),
            "pid": browser_proto::window_pid(hwnd), "rect": [r.left, r.top, r.right, r.bottom]}),
        );
        windows::core::BOOL(1)
    }
    let mut list: Vec<Value> = Vec::new();
    // SAFETY: the callback only touches `list`, which outlives the call.
    unsafe {
        let _ = EnumChildWindows(
            Some(parent),
            Some(collect),
            LPARAM(&mut list as *mut _ as isize),
        );
    }
    list
}

fn handle(tab: &Rc<RefCell<Tab>>, line: &str) -> bool {
    let mut parts = line.splitn(3, ' ');
    let id: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let verb = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").to_string();
    let reply = move |v: Value| {
        let mut v = v;
        v["ev"] = json!("reply");
        v["id"] = json!(id);
        v["ms"] = json!(ms());
        emit(v);
    };
    let t = tab.borrow();
    if let Some(events) = &t.artifact_events
        && verb != "exit"
    {
        let result = match (verb, rest.is_empty()) {
            ("artifact-state", true) => artifact::state(t.webview.as_ref(), events, id),
            ("artifact-export-svg", true) => artifact_export::start(
                t.webview.as_ref(),
                events,
                artifact_export::Format::Svg,
                reply,
            ),
            ("artifact-export-png", true) => artifact_export::start(
                t.webview.as_ref(),
                events,
                artifact_export::Format::Png,
                reply,
            ),
            _ => Err(anyhow::anyhow!(
                "command or arguments unavailable in artifact mode"
            )),
        };
        if let Err(error) = result {
            reply(json!({"ok":false,"error":error.to_string()}));
        }
        return true;
    }
    match verb {
        "cdp" | "shot" => {
            let Some(webview) = t.webview.clone() else {
                reply(json!({"ok": false, "error": "no tab"}));
                return true;
            };
            let (method, params, path) = if verb == "shot" {
                (
                    "Page.captureScreenshot".to_string(),
                    r#"{"format":"png"}"#.to_string(),
                    Some(rest.clone()),
                )
            } else {
                let mut p = rest.splitn(2, ' ');
                (
                    p.next().unwrap_or("").to_string(),
                    p.next().unwrap_or("{}").to_string(),
                    None,
                )
            };
            let started = Instant::now();
            let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                move |result, json_text: String| {
                    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
                    match result {
                        Err(e) => reply(
                            json!({"ok": false, "error": format!("{e:?} {json_text}"), "call_ms": elapsed}),
                        ),
                        Ok(()) => {
                            let value: Value =
                                serde_json::from_str(&json_text).unwrap_or(Value::Null);
                            if let Some(path) = &path {
                                let data = value["data"].as_str().unwrap_or("");
                                match base64::engine::general_purpose::STANDARD.decode(data) {
                                    Ok(bytes) => {
                                        let (w, h) = if bytes.len() > 24 {
                                            (
                                                u32::from_be_bytes([
                                                    bytes[16], bytes[17], bytes[18], bytes[19],
                                                ]),
                                                u32::from_be_bytes([
                                                    bytes[20], bytes[21], bytes[22], bytes[23],
                                                ]),
                                            )
                                        } else {
                                            (0, 0)
                                        };
                                        let saved = std::fs::write(path, &bytes).is_ok();
                                        reply(
                                            json!({"ok": saved, "bytes": bytes.len(), "width": w, "height": h, "call_ms": elapsed}),
                                        );
                                    }
                                    Err(e) => reply(json!({"ok": false, "error": e.to_string()})),
                                }
                            } else {
                                reply(json!({"ok": true, "result": value, "call_ms": elapsed}));
                            }
                        }
                    }
                    Ok(())
                },
            ));
            // SAFETY: CDP call on a live webview from its own thread.
            let r = unsafe {
                webview.CallDevToolsProtocolMethod(
                    &HSTRING::from(method.as_str()),
                    &HSTRING::from(params.as_str()),
                    &handler,
                )
            };
            if let Err(e) = r {
                emit(json!({"ev": "reply", "id": id, "ok": false, "error": format!("{e:?}")}));
            }
        }
        "focus" => {
            let r = t.controller.as_ref().map(|c| {
                // SAFETY: call on a live controller from its own thread.
                unsafe { c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) }
            });
            reply(json!({"ok": matches!(r, Some(Ok(()))), "error": format!("{r:?}")}));
        }
        "memlow" => {
            let r = t
                .webview
                .as_ref()
                .and_then(|w| w.cast::<ICoreWebView2_19>().ok())
                // SAFETY: call on a live webview from its own thread.
                .map(|w| unsafe {
                    w.SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW)
                });
            reply(json!({"ok": matches!(r, Some(Ok(()))), "error": format!("{r:?}")}));
        }
        "info" => {
            let mut r = RECT::default();
            // SAFETY: plain query on our own window.
            let _ = unsafe { GetWindowRect(t.host, &mut r) };
            reply(json!({"ok": true, "host": t.host.0 as isize,
                "host_rect": [r.left, r.top, r.right, r.bottom],
                "children": child_windows(t.host)}));
        }
        "close-tab" => {
            drop(t);
            let mut t = tab.borrow_mut();
            let r = t.controller.take().map(|c| {
                // SAFETY: closing a live controller from its own thread.
                unsafe { c.Close() }
            });
            t.webview = None;
            reply(json!({"ok": matches!(r, Some(Ok(()))), "error": format!("{r:?}")}));
        }
        "exit" => {
            drop(t);
            {
                let mut t = tab.borrow_mut();
                if let Some(c) = t.controller.take() {
                    // SAFETY: as above.
                    let _ = unsafe { c.Close() };
                }
                t.webview = None;
            }
            // Wait for the whole WebView2 process group to leave before the
            // helper goes, pumping messages so the event can arrive.
            let flag = tab.borrow().browser_exited.clone();
            let started = Instant::now();
            while !flag.get() && started.elapsed() < Duration::from_secs(5) {
                pump_once();
            }
            reply(json!({"ok": true, "browser_exited": flag.get(),
                "waited_ms": started.elapsed().as_secs_f64() * 1000.0}));
            return false;
        }
        other => reply(json!({"ok": false, "error": format!("unknown verb {other}")})),
    }
    true
}

fn pump_once() {
    let mut msg = MSG::default();
    // SAFETY: standard message pump step on this thread; a 10 ms timer
    // keeps GetMessageW from blocking for long.
    unsafe {
        if GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn stdin_reader() -> Receiver<String> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

// Artifact commands are argument-free and need at most a decimal id and verb.
// A long/unfinished frame closes this view without buffering its remaining bytes.
fn artifact_frames() -> Receiver<String> {
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        loop {
            let mut bytes = Vec::with_capacity(128);
            if input
                .by_ref()
                .take(129)
                .read_until(b'\n', &mut bytes)
                .is_err()
                || bytes.len() > 128
                || bytes.last() != Some(&b'\n')
            {
                break;
            }
            let Ok(line) = String::from_utf8(bytes) else {
                break;
            };
            if tx
                .send(line.trim_end_matches(['\r', '\n']).to_owned())
                .is_err()
            {
                break;
            }
        }
    });
    rx
}

fn run() -> Result<()> {
    let mut args = parse_args()?;
    // Wait for the parent to put this process in its job first.
    let mut go = String::new();
    if args.artifact.is_some() {
        std::io::stdin().lock().take(5).read_line(&mut go)?;
        anyhow::ensure!(
            go == "go\n" || go == "go\r\n",
            "invalid artifact start frame"
        );
    } else {
        std::io::stdin().lock().read_line(&mut go)?;
    }
    if args.artifact.is_some() {
        let root = browser_proto::temp_udf("artifact-view")?;
        let result = (|| {
            args.udf = root
                .join("profile")
                .to_str()
                .context("invalid UDF path")?
                .to_owned();
            run_tab(args, Some(&root))
        })();
        let cleanup = if browser_proto::remove_udf(&root) {
            Ok(())
        } else {
            Err(anyhow::anyhow!(
                "temporary profile still in use: {}",
                root.display()
            ))
        };
        return finish(result, cleanup);
    }
    run_tab(args, None)
}

fn run_tab(mut args: Args, profile_root: Option<&Path>) -> Result<()> {
    START.with(|s| s.set(Some(Instant::now())));
    if args.hosting == "w2v" {
        // SAFETY: single-threaded at this point; nothing reads the
        // environment concurrently.
        unsafe {
            std::env::set_var(
                "COREWEBVIEW2_FORCED_HOSTING_MODE",
                "COREWEBVIEW2_HOSTING_MODE_WINDOW_TO_VISUAL",
            )
        };
    }
    // SAFETY: process-wide setup calls made once, before any window exists.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let host = create_host(&args)?;
    emit(json!({"ev": "phase", "what": "host_window", "ms": ms(), "host": host.0 as isize}));
    let tab = Rc::new(RefCell::new(create_tab(&args, host)?));
    if let Some(doc) = args.artifact.take() {
        let mut tab = tab.borrow_mut();
        let controller = tab
            .controller
            .as_ref()
            .context("missing artifact controller")?;
        let events = match browser_proto::artifact_policy::install(controller, &tab.env, doc) {
            Ok(events) => events,
            Err(error) => {
                // SAFETY: release partially installed handlers before leaving the STA.
                return finish(
                    Err(error),
                    unsafe { controller.Close() }.map_err(Into::into),
                );
            }
        };
        tab.artifact_events = Some(events);
    }
    if let Some(webview) = tab.borrow().webview.clone() {
        // SAFETY: navigation on a live webview from its own thread.
        if let Err(error) = unsafe { webview.Navigate(&HSTRING::from(args.url.as_str())) } {
            if profile_root.is_some()
                && let Some(controller) = tab.borrow().controller.as_ref()
            {
                return finish(
                    Err(error.into()),
                    unsafe { controller.Close() }.map_err(Into::into),
                );
            }
            return Err(error.into());
        }
    }
    let commands = if profile_root.is_some() {
        artifact_frames()
    } else {
        stdin_reader()
    };

    // A thread timer wakes the pump so stdin commands are seen promptly.
    // SAFETY: thread timer without a window or callback.
    unsafe { SetTimer(None, 0, 10, None) };
    loop {
        loop {
            match commands.try_recv() {
                Ok(line) if !handle(&tab, &line) => return Ok(()),
                Ok(_) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) if profile_root.is_some() => {
                    let _ = handle(&tab, "0 exit");
                    return Ok(());
                }
                Err(_) => break,
            }
        }
        pump_once();
        let _ = &tab.borrow().env;
    }
}

fn main() {
    if let Err(e) = run() {
        emit(json!({"ev": "fatal", "error": format!("{e:#}")}));
        std::process::exit(1);
    }
}

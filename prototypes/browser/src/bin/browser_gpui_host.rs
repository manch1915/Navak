//! A minimal gpui-kit window with the browser helper embedded over its right
//! half: variant A (the helper's host window is a `WS_CHILD` of the gpui
//! window), B (an owned popup), or C (a controller on the gpui UI thread).
//! Checks that both draw, that gpui keeps rendering, and what happens to
//! mouse, keyboard and focus. The window lives off screen and never
//! activates.
//!
//! Usage: `browser_gpui_host --variant a|b|c --dcomp on|off
//! [--hosting windowed|w2v] [--hole]`

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use browser_proto::{
    ForegroundTrace, Helper, Job, capture, memory, record_tree, remove_udf, results_dir,
    serve_page, snapshot, still_alive, temp_udf, tree, tree_memory, window_class,
};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, FocusHandle, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, Styled as _, Window, WindowBackgroundAppearance,
    WindowBounds, WindowOptions, div, point, px, rgb, size,
};
use serde_json::{Value, json};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GW_OWNER, GWL_EXSTYLE, GetClientRect, GetGUIThreadInfo, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
};
#[path = "browser_gpui_host/inline.rs"]
mod inline;

static FRAMES: AtomicU64 = AtomicU64::new(0);
static CLICKS: AtomicU64 = AtomicU64::new(0);
static KEYS: AtomicU64 = AtomicU64::new(0);
static POPOVER: AtomicBool = AtomicBool::new(false);

/// Width of the gpui-drawn left panel, in logical pixels.
const LEFT: f32 = 300.0;
const WIDTH: f32 = 900.0;
const HEIGHT: f32 = 560.0;

#[derive(Clone)]
struct Opts {
    variant: String,
    dcomp: bool,
    hosting: String,
    hole: bool,
    /// Manual check only, never in scripted runs: a normal visible window
    /// held open for `hold` so a person can look, click and type.
    onscreen: bool,
    hold: Duration,
}

fn parse() -> Result<Opts> {
    let mut o = Opts {
        variant: "a".into(),
        dcomp: true,
        hosting: "windowed".into(),
        hole: false,
        onscreen: false,
        hold: Duration::from_secs(30),
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        if flag == "--hole" {
            o.hole = true;
            continue;
        }
        if flag == "--onscreen" {
            o.onscreen = true;
            continue;
        }
        let v = it.next().with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--variant" => o.variant = v,
            "--dcomp" => o.dcomp = v == "on",
            "--hosting" => o.hosting = v,
            "--hold-secs" => o.hold = Duration::from_secs_f64(v.parse()?),
            other => bail!("unknown flag {other}"),
        }
    }
    if !matches!(o.variant.as_str(), "a" | "b" | "c") {
        bail!("--variant a|b|c");
    }
    if o.variant == "c" && (o.onscreen || o.hosting != "windowed") {
        bail!("variant c uses the offscreen windowed controller");
    }
    Ok(o)
}

struct HostView {
    focus: FocusHandle,
    hole: bool,
    inline: Option<inline::Host>,
}

impl Render for HostView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let n = FRAMES.fetch_add(1, Ordering::Relaxed);
        // Keep drawing every frame so the frame counter shows whether gpui
        // still renders.
        window.request_animation_frame();
        if let Some(host) = &self.inline {
            host.poll();
        }
        let right = div().flex_1().h_full();
        let right = if self.hole {
            right
        } else {
            right.bg(rgb(0x808080))
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .child(
                div()
                    .id("left")
                    .w(px(LEFT))
                    .h_full()
                    .bg(rgb(0xd02020))
                    .text_color(rgb(0xffffff))
                    .track_focus(&self.focus)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            CLICKS.fetch_add(1, Ordering::Relaxed);
                            window.focus(&this.focus, cx);
                        }),
                    )
                    .on_key_down(cx.listener(|_, _, _, _| {
                        KEYS.fetch_add(1, Ordering::Relaxed);
                    }))
                    .child(format!("gpui frame {n}"))
                    .child(format!("clicks {}", CLICKS.load(Ordering::Relaxed)))
                    .child(format!("keys {}", KEYS.load(Ordering::Relaxed))),
            )
            .child(right)
            .children(POPOVER.load(Ordering::Relaxed).then(|| {
                div()
                    .absolute()
                    .left(px(LEFT + 20.0))
                    .top(px(90.0))
                    .w(px(90.0))
                    .h(px(60.0))
                    .bg(rgb(0x22dd55))
            }))
    }
}

fn hwnd_of(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// The same parking the app does for check runs: a tool window that never
/// activates, past the desktop's edge, shown without activation.
fn park_offscreen(hwnd: isize, w: i32, h: i32) {
    let hwnd = HWND(hwnd as *mut _);
    let (x, y) = browser_proto::offscreen_origin();
    // SAFETY: `hwnd` is this process's live gpui window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let style = (style & !(WS_EX_APPWINDOW.0 as isize))
            | WS_EX_TOOLWINDOW.0 as isize
            | WS_EX_NOACTIVATE.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            w,
            h,
            SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

fn cpu_ms() -> f64 {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: query on our own process with local out-params.
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    let t = |f: FILETIME| {
        (((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64) as f64 / 10_000.0
    };
    t(k) + t(u)
}

/// Frames per second and CPU per frame over `secs`.
fn frame_rate(secs: f64) -> Value {
    let (f0, c0, t0) = (FRAMES.load(Ordering::Relaxed), cpu_ms(), Instant::now());
    std::thread::sleep(Duration::from_secs_f64(secs));
    let (f1, c1, dt) = (
        FRAMES.load(Ordering::Relaxed),
        cpu_ms(),
        t0.elapsed().as_secs_f64(),
    );
    let frames = f1 - f0;
    json!({
        "fps": (frames as f64 / dt * 10.0).round() / 10.0,
        "cpu_ms_per_frame": if frames > 0 { ((c1 - c0) / frames as f64 * 100.0).round() / 100.0 } else { -1.0 },
        "cpu_percent_one_core": ((c1 - c0) / (dt * 1000.0) * 1000.0).round() / 10.0,
    })
}

fn rect_of(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: plain query; a stale handle leaves the rect empty.
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

fn client_origin(hwnd: HWND) -> POINT {
    let mut p = POINT::default();
    // SAFETY: plain query on a window handle.
    let _ = unsafe { ClientToScreen(hwnd, &mut p) };
    p
}

fn lparam_xy(x: i32, y: i32) -> LPARAM {
    LPARAM((((y & 0xffff) << 16) | (x & 0xffff)) as isize)
}

/// Posts a left click at client `(x, y)` of `hwnd`.
fn post_click(hwnd: HWND, x: i32, y: i32) {
    // SAFETY: posting standard mouse messages; a stale handle fails.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(0), lparam_xy(x, y));
        let _ = PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), lparam_xy(x, y));
        let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), lparam_xy(x, y));
    }
}

/// Posts the key `A` (down, char, up) to `hwnd`.
fn post_key(hwnd: HWND) {
    let scan = 0x1e_isize << 16;
    // SAFETY: posting standard keyboard messages; a stale handle fails.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(0x41), LPARAM(1 | scan));
        let _ = PostMessageW(Some(hwnd), WM_CHAR, WPARAM('a' as usize), LPARAM(1 | scan));
        let _ = PostMessageW(
            Some(hwnd),
            WM_KEYUP,
            WPARAM(0x41),
            LPARAM(1 | scan | (0xc000_0000u32 as isize)),
        );
    }
}

fn gui_focus(hwnd: HWND) -> Value {
    // SAFETY: plain queries; GUITHREADINFO carries its own size.
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd, None);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut info).is_err() {
            return json!({"error": "GetGUIThreadInfo"});
        }
        json!({
            "focus": info.hwndFocus.0 as isize,
            "focus_class": window_class(info.hwndFocus),
            "focus_pid": browser_proto::window_pid(info.hwndFocus),
            "active": info.hwndActive.0 as isize,
            "active_class": window_class(info.hwndActive),
        })
    }
}

fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> Option<f64> {
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if f() {
            return Some(t0.elapsed().as_secs_f64() * 1000.0);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    None
}

fn own_memory() -> Value {
    let m = memory(std::process::id()).unwrap_or_default();
    json!({"private_mb": browser_proto::mb(m.private), "ws_mb": browser_proto::mb(m.working_set),
        "private_ws_mb": browser_proto::mb(m.private_ws)})
}

fn popover_probe(hwnd: HWND, scale: f32, popup: Option<HWND>) -> Value {
    let frames = FRAMES.load(Ordering::Relaxed);
    POPOVER.store(true, Ordering::Relaxed);
    let painted = wait_until(Duration::from_secs(3), || {
        FRAMES.load(Ordering::Relaxed) > frames + 2
    });
    let pixels = |n: f32| (n * scale).round() as i32;
    let (x, y) = (pixels(LEFT + 30.0), pixels(102.0));
    let (w, h) = (pixels(44.0), pixels(29.0));
    let green = (0x22, 0xdd, 0x55);
    let origin = client_origin(hwnd);
    let window = rect_of(hwnd);
    let print = capture(hwnd).map(|shot| shot.share((x, y, w, h), green, 14));
    let composed = browser_proto::capture_composed(hwnd).map(|shot| {
        shot.share(
            (x + origin.x - window.left, y + origin.y - window.top, w, h),
            green,
            14,
        )
    });
    // Capturing the gpui top-level excludes its independently composed owned popup.
    let owned_covering = popup.map(|host| {
        let r = rect_of(host);
        // SAFETY: both handles belong to this test and the helper is still running.
        let visible_owner = unsafe {
            IsWindowVisible(host).as_bool() && GetWindow(host, GW_OWNER).ok() == Some(hwnd)
        };
        visible_owner
            && r.left <= origin.x + x
            && r.top <= origin.y + y
            && r.right >= origin.x + x + w
            && r.bottom >= origin.y + y + h
    });
    POPOVER.store(false, Ordering::Relaxed);
    let sample = |result: Result<f64>| match result {
        Ok(share) => json!({"green_share": share}),
        Err(error) => json!({"error": error.to_string()}),
    };
    json!({"painted": painted.is_some(), "print_window": sample(print), "composed": sample(composed),
        "visible_owned_window_covers_sample": owned_covering})
}

fn orchestrate(
    o: Opts,
    gpui: isize,
    scale: f32,
    trace: ForegroundTrace,
    inline: Sender<inline::Command>,
) -> Result<Value> {
    let gpui = HWND(gpui as *mut _);
    let out_dir = results_dir()?;
    let tag = format!(
        "{}-dcomp-{}-{}{}",
        o.variant,
        if o.dcomp { "on" } else { "off" },
        o.hosting,
        if o.hole { "-hole" } else { "" }
    ) + if o.onscreen { "-onscreen" } else { "" };
    // SAFETY: gpui keeps its window alive for the duration of the measurement.
    let dpi = unsafe { GetDpiForWindow(gpui) };
    let mut report = json!({"tag": tag, "scale": scale, "dpi": dpi});
    // Let gpui settle, then a baseline without the browser.
    wait_until(Duration::from_secs(10), || {
        FRAMES.load(Ordering::Relaxed) > 30
    });
    std::thread::sleep(Duration::from_secs(1));
    report["gpui_alone"] = json!({"frames": frame_rate(3.0), "memory": own_memory()});
    let mut client = RECT::default();
    // SAFETY: plain query on our own window.
    unsafe { GetClientRect(gpui, &mut client)? };
    let left = (LEFT * scale).round() as i32;
    let (cw, ch) = (client.right - left, client.bottom);
    report["client"] = json!([client.right, client.bottom]);
    if let Ok(c) = capture(gpui) {
        let _ = c.save_png(&out_dir.join(format!("gpui-{tag}-before.png")));
        report["capture_before"] = json!({
            "left_red": c.share((10, 40, left - 20, 200), (0xd0, 0x20, 0x20), 12),
            "right_gray": c.share((left + 10, 40, cw - 20, 200), (0x80, 0x80, 0x80), 12),
        });
    }

    let url = serve_page()?;
    let udf = temp_udf(&tag)?;
    if o.variant == "c" {
        let (ready, page) = channel();
        let start = Instant::now();
        inline.send(inline::Command::Open {
            profile: udf.clone(),
            url,
            bounds: RECT {
                left,
                top: 0,
                right: client.right,
                bottom: ch,
            },
            ready,
        })?;
        let browser = page
            .recv_timeout(Duration::from_secs(25))?
            .map_err(anyhow::Error::msg)?;
        report["ready_ms_from_spawn"] = json!(start.elapsed().as_secs_f64() * 1000.);
        report["gpui_with_browser"] = json!({"frames": frame_rate(3.0), "memory": own_memory()});
        report["focus"] = gui_focus(gpui);
        report["popover"] = popover_probe(gpui, scale, None);
        let recorded = record_tree(browser)?;
        let processes = tree(&snapshot()?, browser);
        report["browser_tree"] = tree_memory(&processes);
        let mut ours = BTreeSet::from([std::process::id()]);
        ours.extend(recorded.iter().map(|p| p.0));
        let (done, closed) = channel();
        inline.send(inline::Command::Close(done))?;
        closed
            .recv_timeout(Duration::from_secs(5))?
            .map_err(anyhow::Error::msg)?;
        wait_until(Duration::from_secs(5), || still_alive(&recorded).is_empty());
        let left = still_alive(&recorded);
        report["exit"] = json!({"remaining_browser_processes": left.len()});
        if left.is_empty() {
            report["udf_removed"] = json!(remove_udf(&udf));
        }
        report["gpui_after_browser_gone"] =
            json!({"frames": frame_rate(2.0), "memory": own_memory()});
        report["foreground"] = trace.finish(&ours);
        std::fs::write(
            out_dir.join(format!("gpui-{tag}.json")),
            serde_json::to_string_pretty(&report)?,
        )?;
        return Ok(report);
    }
    let job = Job::new()?;
    let args: Vec<String> = vec![
        "--mode".into(),
        if o.variant == "a" { "child" } else { "owned" }.into(),
        "--parent".into(),
        (gpui.0 as isize).to_string(),
        "--rect".into(),
        format!("{left},0,{cw},{ch}"),
        "--udf".into(),
        udf.to_string_lossy().into_owned(),
        "--url".into(),
        url,
        "--hosting".into(),
        o.hosting.clone(),
    ];
    let t0 = Instant::now();
    let mut h = Helper::spawn(&args, &job)?;
    let mut ours = BTreeSet::from([std::process::id(), h.pid()]);
    let ready = h.wait_event("ready", Duration::from_secs(60));
    report["ready_ms_from_spawn"] = json!(t0.elapsed().as_secs_f64() * 1000.0);
    report["ready"] = match &ready {
        Ok(v) => v.clone(),
        Err(e) => json!({"error": format!("{e:#}")}),
    };
    if let Err(error) = ready {
        report["helper_log"] = json!(h.log.lock().map(|l| l.clone()).unwrap_or_default());
        std::fs::write(
            out_dir.join(format!("gpui-{tag}.json")),
            serde_json::to_string_pretty(&report)?,
        )?;
        return Err(error).context("waiting for browser helper");
    }
    for p in record_tree(h.pid())? {
        ours.insert(p.0);
    }
    std::thread::sleep(Duration::from_millis(1500));
    let info = h.call("info", "", Duration::from_secs(5))?;
    let host = HWND(info["host"].as_i64().unwrap_or(0) as isize as *mut _);
    report["windows"] = info.clone();

    // Does gpui still render, and is the page visible?
    report["gpui_with_browser"] = json!({"frames": frame_rate(3.0), "memory": own_memory()});
    report["popover"] = popover_probe(gpui, scale, (o.variant == "b").then_some(host));
    if let Ok(c) = capture(gpui) {
        let _ = c.save_png(&out_dir.join(format!("gpui-{tag}-embedded.png")));
        report["capture_embedded"] = json!({
            "left_red": c.share((10, 40, left - 20, 200), (0xd0, 0x20, 0x20), 12),
            "right_page_blue": c.share((left + 10, 40, cw - 20, 60), (0x20, 0x50, 0xff), 16),
            "right_gray": c.share((left + 10, 40, cw - 20, 200), (0x80, 0x80, 0x80), 12),
        });
    }
    // As DWM composes it: the real answer for DirectComposition.
    {
        let wr = rect_of(gpui);
        let co = client_origin(gpui);
        let (dx, dy) = (co.x - wr.left, co.y - wr.top);
        report["capture_composed"] = match browser_proto::capture_composed(gpui) {
            Ok(c) => {
                let _ = c.save_png(&out_dir.join(format!("gpui-{tag}-composed.png")));
                json!({
                    "size": [c.width, c.height],
                    "left_red": c.share((dx + 10, dy + 40, left - 20, 200), (0xd0, 0x20, 0x20), 12),
                    "right_page_blue": c.share((dx + left + 10, dy + 40, cw - 20, 60), (0x20, 0x50, 0xff), 16),
                    "right_gray": c.share((dx + left + 10, dy + 40, cw - 20, 200), (0x80, 0x80, 0x80), 12),
                    "right_black_or_clear": c.share((dx + left + 10, dy + 40, cw - 20, 200), (0, 0, 0), 8),
                })
            }
            Err(e) => json!({"error": format!("{e:#}")}),
        };
    }
    if o.variant == "b" {
        if let Ok(c) = capture(host) {
            let _ = c.save_png(&out_dir.join(format!("gpui-{tag}-popup.png")));
            report["capture_popup"] = json!({
                "page_blue": c.share((10, 40, c.width - 20, 60), (0x20, 0x50, 0xff), 16),
            });
        }
    }
    // Where is the host relative to the panel?
    let origin = client_origin(gpui);
    let hr = rect_of(host);
    report["placement"] = json!({
        "expected": [origin.x + left, origin.y],
        "host": [hr.left, hr.top, hr.right - hr.left, hr.bottom - hr.top],
    });

    // CDP basics through the same helper.
    report["cdp"] = json!({
        "title": h.eval("document.title").unwrap_or_else(|e| json!(e.to_string())),
        "text_len": h.eval("document.body.innerText.length").unwrap_or_else(|e| json!(e.to_string())),
        "screenshot": h.call("shot", &out_dir.join(format!("gpui-{tag}-cdp.png")).to_string_lossy(), Duration::from_secs(20))
            .unwrap_or_else(|e| json!(e.to_string())),
    });
    let _ = h.cdp(
        "Input.dispatchMouseEvent",
        json!({"type": "mousePressed", "x": 140, "y": 160, "button": "left", "clickCount": 1}),
    );
    let _ = h.cdp(
        "Input.dispatchMouseEvent",
        json!({"type": "mouseReleased", "x": 140, "y": 160, "button": "left", "clickCount": 1}),
    );
    report["cdp"]["clicks_after_cdp_click"] = h.eval("window.__clicks").unwrap_or(Value::Null);

    // Window messages, as the OS would route real input.
    let render_widget = info["children"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["class"] == "Chrome_RenderWidgetHostHWND")
        .cloned();
    let before_clicks = h.eval("window.__clicks").unwrap_or(Value::Null);
    let target = match &render_widget {
        Some(w) => HWND(w["hwnd"].as_i64().unwrap_or(0) as isize as *mut _),
        None => host,
    };
    let (bx, by) = ((140.0 * scale) as i32, (160.0 * scale) as i32);
    post_click(target, bx, by);
    std::thread::sleep(Duration::from_millis(400));
    report["posted_input"] = json!({
        "page_target_class": window_class(target),
        "page_clicks_before": before_clicks,
        "page_clicks_after_posted_click": h.eval("window.__clicks").unwrap_or(Value::Null),
    });
    let gpui_clicks_before = CLICKS.load(Ordering::Relaxed);
    post_click(gpui, 50, 50);
    std::thread::sleep(Duration::from_millis(300));
    report["posted_input"]["gpui_clicks"] =
        json!([gpui_clicks_before, CLICKS.load(Ordering::Relaxed)]);

    // Focus: hand it to the page, type, hand it back to gpui.
    report["focus"] = json!({"start": gui_focus(gpui)});
    let moved = h.call("focus", "", Duration::from_secs(5))?;
    std::thread::sleep(Duration::from_millis(300));
    report["focus"]["move_focus_reply"] = moved;
    report["focus"]["after_move_focus"] = gui_focus(gpui);
    report["focus"]["page_has_focus"] = h.eval("document.hasFocus()").unwrap_or(Value::Null);
    let keys_before = h.eval("window.__keys").unwrap_or(Value::Null);
    let focus_now = HWND(
        report["focus"]["after_move_focus"]["focus"]
            .as_i64()
            .unwrap_or(0) as isize as *mut _,
    );
    post_key(if focus_now.0.is_null() {
        target
    } else {
        focus_now
    });
    std::thread::sleep(Duration::from_millis(300));
    report["focus"]["page_keys"] =
        json!([keys_before, h.eval("window.__keys").unwrap_or(Value::Null)]);
    let gk = KEYS.load(Ordering::Relaxed);
    post_click(gpui, 60, 60);
    std::thread::sleep(Duration::from_millis(300));
    report["focus"]["after_click_on_gpui"] = gui_focus(gpui);
    post_key(gpui);
    std::thread::sleep(Duration::from_millis(300));
    report["focus"]["gpui_keys"] = json!([gk, KEYS.load(Ordering::Relaxed)]);
    report["focus"]["page_events"] = h.eval("window.__events").unwrap_or(Value::Null);

    // Move the gpui window: does the page follow?
    let gr = rect_of(gpui);
    // SAFETY: moving our own window without activation or resizing.
    unsafe {
        SetWindowPos(
            gpui,
            None,
            gr.left + 50,
            gr.top + 30,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
    }
    let follow_ms = wait_until(Duration::from_millis(1000), || {
        let o = client_origin(gpui);
        let r = rect_of(host);
        r.left == o.x + left && r.top == o.y
    });
    report["follow_after_move_ms"] = json!(follow_ms);

    std::thread::sleep(Duration::from_millis(500));
    report["gpui_after_input"] = json!({"frames": frame_rate(2.0)});
    if let Ok(c) = capture(gpui) {
        let _ = c.save_png(&out_dir.join(format!("gpui-{tag}-after.png")));
        report["capture_after"] = json!({
            "left_red": c.share((10, 40, left - 20, 200), (0xd0, 0x20, 0x20), 12),
            "right_page_blue": c.share((left + 10, 40, cw - 20, 60), (0x20, 0x50, 0xff), 16),
        });
    }
    report["browser_tree"] = match snapshot() {
        Ok(p) => tree_memory(&tree(&p, h.pid())),
        Err(e) => json!(e.to_string()),
    };

    if o.onscreen {
        // A person checks by eye and hand: click and type in both halves.
        let page_before = (h.eval("window.__clicks"), h.eval("window.__keys"));
        let gpui_before = (CLICKS.load(Ordering::Relaxed), KEYS.load(Ordering::Relaxed));
        println!(
            "ON SCREEN for {} s: look at both halves, click the yellow button, type in the page field, then click the red half and type.",
            o.hold.as_secs()
        );
        std::thread::sleep(o.hold);
        report["manual"] = json!({
            "page_clicks": [page_before.0.ok(), h.eval("window.__clicks").ok()],
            "page_keys": [page_before.1.ok(), h.eval("window.__keys").ok()],
            "gpui_clicks": [gpui_before.0, CLICKS.load(Ordering::Relaxed)],
            "gpui_keys": [gpui_before.1, KEYS.load(Ordering::Relaxed)],
            "page_events": h.eval("window.__events").ok(),
            "frames": frame_rate(1.0),
        });
    }
    let recorded = record_tree(h.pid())?;
    let exit = h.call("exit", "", Duration::from_secs(15));
    report["exit"] = json!({
        "reply": exit.unwrap_or_else(|e| json!(e.to_string())),
        "helper_exited": h.wait_exit(Duration::from_secs(10)),
    });
    std::thread::sleep(Duration::from_secs(2));
    report["exit"]["left_before_job_close"] = json!(still_alive(&recorded));
    drop(job);
    report["udf_removed"] = json!(remove_udf(&udf));
    report["gpui_after_browser_gone"] = json!({"frames": frame_rate(2.0)});
    report["helper_log"] = json!(h.log.lock().map(|l| l.clone()).unwrap_or_default());
    report["foreground"] = trace.finish(&ours);
    let path = out_dir.join(format!("gpui-{tag}.json"));
    std::fs::write(&path, serde_json::to_string_pretty(&report)?)?;
    report["report_path"] = json!(path);
    Ok(report)
}

fn main() -> Result<()> {
    let o = parse()?;
    // SAFETY: still single-threaded; gpui reads the variable when its
    // platform starts below.
    unsafe {
        if o.dcomp {
            std::env::remove_var("GPUI_DISABLE_DIRECT_COMPOSITION");
        } else {
            std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "true");
        }
    }
    let trace = ForegroundTrace::start();
    let (tx, rx) = channel::<(isize, f32)>();
    let (inline_tx, inline_rx) = channel();
    let opts = o.clone();
    std::thread::spawn(move || {
        let offscreen = !opts.onscreen;
        let result = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok((hwnd, scale)) => orchestrate(opts, hwnd, scale, trace, inline_tx),
            Err(_) => Err(anyhow::anyhow!("no gpui window")),
        };
        match result {
            Ok(r) => {
                println!(
                    "{} | ready_ms={} | alone fps={} cpu/frame={} mem={} | with browser fps={} cpu/frame={} mem={} | capture={} popup={} | placement={} | cdp={} | posted={} | focus={} | follow_ms={} | after_input={} | tree_private={} tree_pws={} procs={} | exit={} | fg_ours={} | after_gone={}",
                    r["tag"],
                    r["ready_ms_from_spawn"],
                    r["gpui_alone"]["frames"]["fps"],
                    r["gpui_alone"]["frames"]["cpu_ms_per_frame"],
                    r["gpui_alone"]["memory"],
                    r["gpui_with_browser"]["frames"]["fps"],
                    r["gpui_with_browser"]["frames"]["cpu_ms_per_frame"],
                    r["gpui_with_browser"]["memory"],
                    json!({"printwindow": r["capture_embedded"], "composed": r["capture_composed"]}),
                    r["capture_popup"],
                    r["placement"],
                    json!({"title": r["cdp"]["title"], "len": r["cdp"]["text_len"], "shot_ok": r["cdp"]["screenshot"]["ok"], "clicks": r["cdp"]["clicks_after_cdp_click"]}),
                    r["posted_input"],
                    r["focus"],
                    r["follow_after_move_ms"],
                    r["gpui_after_input"]["frames"],
                    r["browser_tree"]["private_mb"],
                    r["browser_tree"]["private_ws_mb"],
                    r["browser_tree"]["count"],
                    r["exit"],
                    r["foreground"]["ours_in_foreground"],
                    r["gpui_after_browser_gone"]["frames"]
                );
                if offscreen && r["foreground"]["ours_in_foreground"] != false {
                    eprintln!("offscreen run failed the foreground check");
                    std::process::exit(1);
                }
                std::process::exit(0);
            }
            Err(e) => {
                println!("error: {e:#}");
                std::process::exit(1);
            }
        }
    });
    run_window(o, tx, inline_rx);
    Ok(())
}

fn run_window(o: Opts, tx: Sender<(isize, f32)>, requests: Receiver<inline::Command>) {
    let application = gpui_kit::application();
    application.run(move |cx: &mut App| {
        gpui_kit::init(cx);
        let onscreen = o.onscreen;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(if onscreen {
                Bounds::centered(None, size(px(WIDTH), px(HEIGHT)), cx)
            } else {
                Bounds {
                    origin: point(px(0.), px(0.)),
                    size: size(px(WIDTH), px(HEIGHT)),
                }
            })),
            focus: onscreen,
            show: onscreen,
            // The window is never active; without this gpui throttles it
            // and the frame numbers would only show the throttle.
            inactive_frame_interval: None,
            window_background: if o.hole {
                WindowBackgroundAppearance::Transparent
            } else {
                WindowBackgroundAppearance::Opaque
            },
            ..WindowOptions::default()
        };
        let hole = o.hole;
        let measure_inline = o.variant == "c";
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            let scale = window.scale_factor();
            if let Some(hwnd) = hwnd_of(window) {
                let (w, h) = ((WIDTH * scale) as i32, (HEIGHT * scale) as i32);
                let tx = tx.clone();
                cx.spawn(async move |_| {
                    if !onscreen {
                        park_offscreen(hwnd, w, h);
                    }
                    let _ = tx.send((hwnd, scale));
                })
                .detach();
            }
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let inline = if measure_inline {
                hwnd_of(window).map(|hwnd| inline::Host::new(requests, HWND(hwnd as *mut _)))
            } else {
                None
            };
            cx.new(|_| HostView {
                focus,
                hole,
                inline,
            })
        });
        if let Err(e) = opened {
            println!("error: open window: {e:#}");
            std::process::exit(1);
        }
    });
}

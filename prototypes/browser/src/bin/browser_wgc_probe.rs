//! Which off-screen, never-activated window styles does
//! Windows.Graphics.Capture accept? Creates small plain windows past the
//! desktop's edge, shown without activation, and tries a composed capture.

use std::time::Duration;

use serde_json::json;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
    RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP,
};
use windows::core::w;

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: default processing for our own window.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn pump() {
    let mut msg = MSG::default();
    // SAFETY: standard non-blocking pump on this thread.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn main() -> anyhow::Result<()> {
    let trace = browser_proto::ForegroundTrace::start();
    // SAFETY: class registration and window creation on this thread; every
    // window is created hidden and shown without activation past the
    // desktop's edge.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("NavakWgcProbe");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let (x, y) = browser_proto::offscreen_origin();
        // Hidden owner: owned windows get no taskbar button.
        let owner = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            w!("owner"),
            WS_POPUP,
            x,
            y,
            10,
            10,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let cases: [(&str, WINDOW_EX_STYLE, bool); 4] = [
            (
                "toolwindow+noactivate",
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                false,
            ),
            ("toolwindow", WS_EX_TOOLWINDOW, false),
            ("owned+noactivate", WS_EX_NOACTIVATE, true),
            ("owned", WINDOW_EX_STYLE(0), true),
        ];
        for (name, ex, owned) in cases {
            let h = CreateWindowExW(
                ex,
                class,
                w!("probe"),
                WS_OVERLAPPEDWINDOW,
                x,
                y,
                300,
                200,
                if owned { Some(owner) } else { None },
                None,
                Some(instance.into()),
                None,
            )?;
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            for _ in 0..20 {
                pump();
                std::thread::sleep(Duration::from_millis(10));
            }
            let r = browser_proto::capture_composed(h);
            println!(
                "{}",
                json!({"case": name, "ok": r.is_ok(), "error": r.err().map(|e| format!("{e:#}"))})
            );
            let _ = DestroyWindow(h);
        }
        let _ = DestroyWindow(owner);
    }
    // Control: is the API usable at all? Only the item is created for the
    // current foreground window; no capture session starts, nothing is read.
    {
        use windows::Graphics::Capture::GraphicsCaptureItem;
        use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        // SAFETY: item creation only, for a window handle from the system.
        let r = unsafe {
            windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .and_then(|i| i.CreateForWindow::<GraphicsCaptureItem>(GetForegroundWindow()))
        };
        println!(
            "control item for an on-screen window: ok={} {:?}",
            r.is_ok(),
            r.err()
        );
    }
    let ours = std::collections::BTreeSet::from([std::process::id()]);
    println!("foreground: {}", trace.finish(&ours)["ours_in_foreground"]);
    Ok(())
}

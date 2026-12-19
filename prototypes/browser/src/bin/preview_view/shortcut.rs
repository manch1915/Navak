use std::cell::Cell;

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{AcceleratorKeyPressedEventHandler, FocusChangedEventHandler};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetFocus, GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_K, VK_LWIN,
    VK_MENU, VK_P, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_INVOKED, GA_ROOT, GUITHREADINFO, GetAncestor, GetGUIThreadInfo, GetParent,
    IsChild, IsIconic, IsWindowVisible, PostMessageW, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_NCDESTROY, WM_SHOWWINDOW, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

#[path = "../../../../../crates/navak-win/src/preview_host/palette_object.rs"]
mod palette_object;

fn palette_chord(key: u32, ctrl: bool, shift: bool, alt: bool, win: bool) -> bool {
    ctrl && !alt
        && !win
        && if shift {
            key == u32::from(VK_P.0)
        } else {
            key == u32::from(VK_K.0)
        }
}

fn first_press(
    kind: COREWEBVIEW2_KEY_EVENT_KIND,
    status: COREWEBVIEW2_PHYSICAL_KEY_STATUS,
) -> bool {
    kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
        && !status.WasKeyDown.as_bool()
        && !status.IsKeyReleased.as_bool()
        && !status.IsMenuKeyDown.as_bool()
        && status.RepeatCount == 1
}

fn down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: reads the modifier state for the current input queue.
    unsafe { GetKeyState(i32::from(key.0)) < 0 }
}

#[derive(PartialEq, Debug)]
enum Response {
    Pass,
    Capture,
    Consume,
    OpenPalette,
}

fn held_input(armed: &Cell<Option<u32>>, key: u32, released: bool) -> Response {
    if armed.get() != Some(key) {
        return Response::Pass;
    }
    if released {
        armed.set(None);
        Response::OpenPalette
    } else {
        Response::Consume
    }
}

fn handle_press(
    armed: &Cell<Option<u32>>,
    key: u32,
    kind: COREWEBVIEW2_KEY_EVENT_KIND,
    status: COREWEBVIEW2_PHYSICAL_KEY_STATUS,
    chord: bool,
) -> Response {
    if armed.get().is_some() {
        return held_input(
            armed,
            key,
            kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP
                || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_UP,
        );
    }
    if chord && first_press(kind, status) {
        armed.set(Some(key));
        Response::Capture
    } else {
        Response::Pass
    }
}

#[derive(Clone, Copy)]
struct Target {
    host: HWND,
    parent: HWND,
    pid: u32,
    page_focus: HWND,
}

impl Target {
    fn focus(self) -> Option<HWND> {
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: queries only. The helper never takes keyboard focus from another view or window.
        unsafe {
            (super::check_parent(self.parent, self.pid).is_ok()
                && GetParent(self.host).is_ok_and(|current| current == self.parent)
                && IsWindowVisible(self.host).as_bool()
                && GetGUIThreadInfo(0, &mut gui).is_ok()
                && gui.hwndActive == GetAncestor(self.parent, GA_ROOT)
                && !IsIconic(gui.hwndActive).as_bool()
                && (gui.hwndFocus == self.host || IsChild(self.host, gui.hwndFocus).as_bool()))
            .then_some(gui.hwndFocus)
        }
    }
    fn open(self) {
        if let Some(focus) = self.focus() {
            // SAFETY: restore the page's original focused child before notifying the
            // desktop. A detached receiver then leaves normal page typing available.
            unsafe {
                if focus == self.host && IsChild(self.host, self.page_focus).as_bool() {
                    let _ = SetFocus(Some(self.page_focus));
                }
                NotifyWinEvent(
                    EVENT_OBJECT_INVOKED,
                    self.host,
                    palette_object::OPEN_PALETTE,
                    0,
                );
            }
        }
    }
}

// All tabs on this STA share one host and a single active keyboard gesture.
thread_local! {
    static LETTER: Cell<Option<u32>> = const { Cell::new(None) };
    static TARGET: Cell<Option<Target>> = const { Cell::new(None) };
    static TAKING_FOCUS: Cell<bool> = const { Cell::new(false) };
}
const CAPTURE: u32 = WM_APP + 1;

pub(super) fn cancel() {
    LETTER.set(None);
    TARGET.set(None);
}

unsafe extern "system" fn host_input(
    host: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    subclass: usize,
    _: usize,
) -> LRESULT {
    if let Some(target) = TARGET.get().filter(|target| target.host == host)
        && let Some(letter) = LETTER.get()
    {
        match msg {
            CAPTURE => {
                if target.focus() != Some(target.page_focus) {
                    cancel();
                } else {
                    // SAFETY: the helper's own STATIC accepts the subsequent unmodified
                    // repeats and release even if WebView2 stops reporting accelerators.
                    unsafe {
                        TAKING_FOCUS.set(true);
                        let _ = SetFocus(Some(host));
                        TAKING_FOCUS.set(false);
                        if GetFocus() != host {
                            cancel();
                        } else if GetAsyncKeyState(letter as i32) >= 0 {
                            // The key may have been released before this posted handoff.
                            cancel();
                            target.open();
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
                let released = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
                if let Ok(key) = u32::try_from(wp.0) {
                    match LETTER.with(|armed| held_input(armed, key, released)) {
                        Response::Consume => return LRESULT(0),
                        Response::OpenPalette => {
                            TARGET.set(None);
                            target.open();
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }
            }
            WM_KILLFOCUS | WM_NCDESTROY => cancel(),
            WM_SHOWWINDOW if wp.0 == 0 => cancel(),
            _ => {}
        }
    }
    // SAFETY: forward the original message and remove this host-only subclass on teardown.
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(host, Some(host_input), subclass);
        }
        DefSubclassProc(host, msg, wp, lp)
    }
}

pub(super) fn install(
    controller: &ICoreWebView2Controller,
    host: HWND,
    parent: HWND,
    pid: u32,
) -> windows::core::Result<()> {
    let mut token = 0;
    // SAFETY: this STA owns the STATIC until after its controller is closed.
    unsafe {
        SetWindowSubclass(host, Some(host_input), 1, 0).ok()?;
        controller.add_LostFocus(
            &FocusChangedEventHandler::create(Box::new(move |_, _| {
                // Changing from the page to this helper's own key-release target
                // is intentional. Any other focus loss abandons the gesture.
                if !TAKING_FOCUS.get()
                    && GetFocus() != host
                    && TARGET.get().is_some_and(|target| target.host == host)
                {
                    cancel();
                }
                Ok(())
            })),
            &mut token,
        )?;
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |source, args| {
                let (Some(source), Some(args)) = (source, args) else {
                    return Ok(());
                };
                let mut visible = windows::core::BOOL::default();
                source.IsVisible(&mut visible)?;
                if !visible.as_bool() {
                    return Ok(());
                }
                let mut key = 0;
                args.VirtualKey(&mut key)?;
                let chord = palette_chord(
                    key,
                    down(VK_CONTROL),
                    down(VK_SHIFT),
                    down(VK_MENU),
                    down(VK_LWIN) || down(VK_RWIN),
                );
                if !chord && LETTER.get().is_none() {
                    return Ok(());
                }
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                let mut status = COREWEBVIEW2_PHYSICAL_KEY_STATUS::default();
                args.KeyEventKind(&mut kind)?;
                args.PhysicalKeyStatus(&mut status)?;
                let mut target = Target {
                    host,
                    parent,
                    pid,
                    page_focus: HWND::default(),
                };
                if let Some(focus) = target.focus() {
                    match LETTER.with(|armed| handle_press(armed, key, kind, status, chord)) {
                        Response::Pass => {}
                        Response::Capture => {
                            target.page_focus = focus;
                            TARGET.set(Some(target));
                            // The browser waits for this callback. Take focus only once
                            // its synchronous AcceleratorKeyPressed call has returned.
                            if let Err(error) = args.SetHandled(true) {
                                cancel();
                                return Err(error);
                            }
                            if PostMessageW(Some(host), CAPTURE, WPARAM(0), LPARAM(0)).is_err() {
                                cancel();
                            }
                        }
                        Response::Consume => args.SetHandled(true)?,
                        Response::OpenPalette => {
                            args.SetHandled(true)?;
                            if let Some(target) = TARGET.take() {
                                target.open();
                            }
                        }
                    }
                } else {
                    cancel();
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_two_exact_palette_chords_match() {
        for modifiers in 0..16 {
            for key in 0..=255 {
                assert_eq!(
                    palette_chord(
                        key,
                        modifiers & 1 != 0,
                        modifiers & 2 != 0,
                        modifiers & 4 != 0,
                        modifiers & 8 != 0
                    ),
                    (key == u32::from(VK_K.0) && modifiers == 1)
                        || (key == u32::from(VK_P.0) && modifiers == 3)
                );
            }
        }
    }
    #[test]
    fn releases_system_keys_and_repeat_messages_do_not_open_the_palette() {
        let down = COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
        let status = COREWEBVIEW2_PHYSICAL_KEY_STATUS {
            RepeatCount: 1,
            ..Default::default()
        };
        assert!(first_press(down, status));
        assert!(!first_press(COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP, status));
        assert!(!first_press(
            COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
            status
        ));
        assert!(!first_press(
            down,
            COREWEBVIEW2_PHYSICAL_KEY_STATUS {
                WasKeyDown: true.into(),
                ..status
            }
        ));
        assert!(!first_press(
            down,
            COREWEBVIEW2_PHYSICAL_KEY_STATUS {
                RepeatCount: 2,
                ..status
            }
        ));
    }
    #[test]
    fn holding_a_chord_consumes_repeats_after_control_is_released_until_the_letter_is_up() {
        let down = COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
        let up = COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP;
        let first = COREWEBVIEW2_PHYSICAL_KEY_STATUS {
            RepeatCount: 1,
            ..Default::default()
        };
        let repeat = COREWEBVIEW2_PHYSICAL_KEY_STATUS {
            WasKeyDown: true.into(),
            ..first
        };
        for letter in [VK_K, VK_P] {
            let letter = u32::from(letter.0);
            let armed = Cell::new(None);
            assert_eq!(
                handle_press(&armed, letter, down, repeat, true),
                Response::Pass
            );
            assert_eq!(
                handle_press(&armed, letter, down, first, true),
                Response::Capture
            );
            assert_eq!(
                handle_press(&armed, letter, down, repeat, true),
                Response::Consume
            );
            assert_eq!(
                handle_press(&armed, u32::from(VK_CONTROL.0), up, first, false),
                Response::Pass
            );
            assert_eq!(
                handle_press(&armed, letter, down, repeat, false),
                Response::Consume
            );
            assert_eq!(
                handle_press(&armed, letter, up, first, false),
                Response::OpenPalette
            );
            assert_eq!(
                handle_press(&armed, letter, up, first, true),
                Response::Pass
            );
        }
    }
}

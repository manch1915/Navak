//! The child side: this same exe, started by the shell inside the pseudoconsole, writes test
//! output and reports what the console tells it (its size, its cursor, the input it got).

use std::io::{self, Write as _};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO, ENABLE_EXTENDED_FLAGS, ENABLE_MOUSE_INPUT,
    ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
    GetConsoleScreenBufferInfo, GetStdHandle, INPUT_RECORD, ReadConsoleInputW, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleMode,
};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

fn out_handle() -> HANDLE {
    // SAFETY: standard handle query.
    unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }
}

fn enable_vt() {
    let h = out_handle();
    let mut mode: CONSOLE_MODE = 0;
    // SAFETY: console output handle, writable mode.
    unsafe {
        GetConsoleMode(h, &raw mut mode);
        SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
    }
}

fn info() -> CONSOLE_SCREEN_BUFFER_INFO {
    // SAFETY: plain C struct filled by the call.
    let mut i: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: console output handle.
    unsafe { GetConsoleScreenBufferInfo(out_handle(), &raw mut i) };
    i
}

fn cursor_x() -> i16 {
    info().dwCursorPosition.X
}

fn out(text: &str) {
    let mut o = io::stdout().lock();
    o.write_all(text.as_bytes()).ok();
    o.flush().ok();
}

pub fn run(what: &str, arg: Option<&str>) -> i32 {
    enable_vt();
    match what {
        "colors" => {
            out("\x1b[31mC16\x1b[0m \x1b[38;5;123mC256\x1b[0m \x1b[38;2;10;200;30mCRGB\x1b[0m \x1b[48;2;200;10;30mBRGB\x1b[0m\r\n");
        }
        "size" => {
            let i = info();
            let w = i.srWindow.Right - i.srWindow.Left + 1;
            let h = i.srWindow.Bottom - i.srWindow.Top + 1;
            out(&format!("SIZE {w}x{h} BUF {}x{}\r\n", i.dwSize.X, i.dwSize.Y));
        }
        "lines" => {
            let n: usize = arg.and_then(|a| a.parse().ok()).unwrap_or(30);
            let mut s = String::new();
            for k in 1..=n {
                s.push_str(&format!("line {k:03} abcdefghijklmnopqrstuvwxyz 0123456789 ABCDEFGHIJ\r\n"));
            }
            out(&s);
        }
        "wide" => {
            let mut xs = Vec::new();
            for (tag, text) in [("W1", "A中B|"), ("W2", "x😀y|"), ("W3", "e\u{301}z|"), ("W4", "Привет, мир|")] {
                out(&format!("{tag} {text}"));
                xs.push(format!("{tag}={}", cursor_x()));
                out("\r\n");
            }
            out(&format!("CUR {}\r\n", xs.join(" ")));
        }
        "russian" => out("RU Привет, мир! Ёжик съел щи\r\n"),
        "burst" => {
            let mb: usize = arg.and_then(|a| a.parse().ok()).unwrap_or(50);
            let t0 = Instant::now();
            let line_plain = format!("{}\r\n", "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-burst-line-of-text-0123456789+++");
            let line_color = format!("\x1b[32m{}\x1b[0m\r\n", "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ-burst-colored-line-0123456789++");
            let mut chunk = String::new();
            for k in 0..256 {
                chunk.push_str(if k % 10 == 0 { &line_color } else { &line_plain });
            }
            let total = mb * 1024 * 1024;
            let mut written = 0;
            let mut o = io::stdout().lock();
            while written < total {
                if o.write_all(chunk.as_bytes()).is_err() {
                    break;
                }
                written += chunk.len();
            }
            o.flush().ok();
            drop(o);
            out(&format!("BURST-DONE {} MB {:.1}s\r\n", written / (1024 * 1024), t0.elapsed().as_secs_f64()));
        }
        "mouse" => return mouse(),
        other => {
            eprintln!("unknown emit {other}");
            return 2;
        }
    }
    0
}

fn mouse() -> i32 {
    // SAFETY: standard handle query.
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    // SAFETY: console input handle. Raw VT input plus mouse records, no quick edit.
    unsafe { SetConsoleMode(input, ENABLE_EXTENDED_FLAGS | ENABLE_MOUSE_INPUT | ENABLE_VIRTUAL_TERMINAL_INPUT) };
    out("\x1b[?1000h\x1b[?1006hMOUSE-READY\r\n");
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut keys = String::new();
    let mut mice = Vec::new();
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        // SAFETY: console input handle.
        if unsafe { WaitForSingleObject(input, u32::try_from(left.as_millis()).unwrap_or(0)) } != WAIT_OBJECT_0 {
            break;
        }
        // SAFETY: plain C structs.
        let mut recs: [INPUT_RECORD; 32] = unsafe { std::mem::zeroed() };
        let mut n = 0_u32;
        // SAFETY: buffer of 32 records, writable count.
        if unsafe { ReadConsoleInputW(input, recs.as_mut_ptr(), 32, &raw mut n) } == 0 {
            break;
        }
        for r in &recs[..n as usize] {
            match u32::from(r.EventType) {
                1 => {
                    // SAFETY: EventType 1 = KEY_EVENT.
                    let k = unsafe { r.Event.KeyEvent };
                    // SAFETY: the union holds the UTF-16 unit.
                    let ch = unsafe { k.uChar.UnicodeChar };
                    if k.bKeyDown != 0 && ch != 0 {
                        keys.push(char::from_u32(u32::from(ch)).unwrap_or('?'));
                    }
                }
                2 => {
                    // SAFETY: EventType 2 = MOUSE_EVENT.
                    let m = unsafe { r.Event.MouseEvent };
                    mice.push(format!("({},{},b{},f{})", m.dwMousePosition.X, m.dwMousePosition.Y, m.dwButtonState, m.dwEventFlags));
                }
                _ => {}
            }
        }
        if keys.contains("[<0;5;3m") || keys.contains('q') || mice.len() >= 2 {
            break;
        }
    }
    let keys = keys.replace('\x1b', "^[");
    out(&format!("\x1b[?1006l\x1b[?1000lGOT keys={keys} mouse={}\r\n", mice.join("")));
    0
}

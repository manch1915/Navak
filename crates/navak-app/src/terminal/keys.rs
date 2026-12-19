//! Keys to the bytes a terminal program reads (xterm's conventions, which
//! ConPTY passes on), pasted text to what goes to the shell, and which of
//! the window's own keys still work while focus is in the terminal.

use navak_ipc::TermModes;

/// One key press, as the window saw it, without GPUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Press<'a> {
    /// The key's name: `a`, `enter`, `up`, `f5`; for letters the Latin
    /// letter of the key whatever the layout.
    pub key: &'a str,
    /// What the key types in the current layout (`ф` on the Russian one),
    /// when it types something.
    pub key_char: Option<&'a str>,
    /// `Ctrl` held.
    pub ctrl: bool,
    /// `Alt` held.
    pub alt: bool,
    /// `Shift` held.
    pub shift: bool,
}

/// Window actions that keep working while focus is in the terminal; every
/// other key the window binds goes to the terminal instead. `docs/KEYS.md`
/// lists them.
pub const WINDOW_ACTIONS_IN_TERMINAL: [&str; 4] = [
    "palette::OpenPalette",
    "feed::FocusFeed",
    "composer::FocusPreviousRegion",
    "terminal::ShowTerminal",
];

/// Whether a binding to `action` is left to the window while focus is in
/// the terminal: the terminal's own actions and [`WINDOW_ACTIONS_IN_TERMINAL`].
pub fn left_to_window(action: &str) -> bool {
    action.starts_with("terminal::") || WINDOW_ACTIONS_IN_TERMINAL.contains(&action)
}

/// Whether `key` is a modifier alone, which types nothing.
pub fn is_modifier(key: &str) -> bool {
    matches!(
        key,
        "shift" | "control" | "alt" | "platform" | "function" | "capslock"
    )
}

/// The xterm modifier number: 1, plus 1 for Shift, 2 for Alt, 4 for Ctrl.
fn modifier_code(press: &Press<'_>) -> u8 {
    1 + u8::from(press.shift) + 2 * u8::from(press.alt) + 4 * u8::from(press.ctrl)
}

/// A cursor key: `ESC [ X`, `ESC O X` in application mode, `ESC [ 1 ; m X`
/// with modifiers.
fn cursor_key(letter: char, press: &Press<'_>, modes: TermModes) -> String {
    let code = modifier_code(press);
    if code > 1 {
        format!("\x1b[1;{code}{letter}")
    } else if modes.app_cursor_keys {
        format!("\x1bO{letter}")
    } else {
        format!("\x1b[{letter}")
    }
}

/// A key of the `ESC [ n ~` kind.
fn tilde_key(number: u8, press: &Press<'_>) -> String {
    let code = modifier_code(press);
    if code > 1 {
        format!("\x1b[{number};{code}~")
    } else {
        format!("\x1b[{number}~")
    }
}

/// `F1`–`F4`: `ESC O P`… without modifiers, `ESC [ 1 ; m P`… with.
fn pf_key(letter: char, press: &Press<'_>) -> String {
    let code = modifier_code(press);
    if code > 1 {
        format!("\x1b[1;{code}{letter}")
    } else {
        format!("\x1bO{letter}")
    }
}

/// The control character `Ctrl` with `key` types, if any.
fn control_char(key: &str) -> Option<char> {
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return match key {
            "space" => Some('\0'),
            _ => None,
        };
    }
    match ch {
        'a'..='z' => Some(char::from(ch as u8 - b'a' + 1)),
        'A'..='Z' => Some(char::from(ch as u8 - b'A' + 1)),
        '@' | '2' => Some('\0'),
        '[' | '3' => Some('\x1b'),
        '\\' | '4' => Some('\x1c'),
        ']' | '5' => Some('\x1d'),
        '^' | '6' => Some('\x1e'),
        '_' | '-' | '/' | '7' => Some('\x1f'),
        '8' => Some('\x7f'),
        _ => None,
    }
}

/// The bytes `press` sends, or `None` for a key that sends nothing.
pub fn bytes(press: &Press<'_>, modes: TermModes) -> Option<String> {
    if is_modifier(press.key) {
        return None;
    }
    let esc = |text: &str| -> String {
        if press.alt {
            format!("\x1b{text}")
        } else {
            text.to_owned()
        }
    };
    let special = match press.key {
        "enter" => Some(esc("\r")),
        "tab" if press.shift => Some("\x1b[Z".to_owned()),
        "tab" => Some(esc("\t")),
        "backspace" if press.ctrl => Some(esc("\x08")),
        "backspace" => Some(esc("\x7f")),
        "escape" => Some(esc("\x1b")),
        "up" => Some(cursor_key('A', press, modes)),
        "down" => Some(cursor_key('B', press, modes)),
        "right" => Some(cursor_key('C', press, modes)),
        "left" => Some(cursor_key('D', press, modes)),
        "home" => Some(cursor_key('H', press, modes)),
        "end" => Some(cursor_key('F', press, modes)),
        "insert" => Some(tilde_key(2, press)),
        "delete" => Some(tilde_key(3, press)),
        "pageup" => Some(tilde_key(5, press)),
        "pagedown" => Some(tilde_key(6, press)),
        "f1" => Some(pf_key('P', press)),
        "f2" => Some(pf_key('Q', press)),
        "f3" => Some(pf_key('R', press)),
        "f4" => Some(pf_key('S', press)),
        "f5" => Some(tilde_key(15, press)),
        "f6" => Some(tilde_key(17, press)),
        "f7" => Some(tilde_key(18, press)),
        "f8" => Some(tilde_key(19, press)),
        "f9" => Some(tilde_key(20, press)),
        "f10" => Some(tilde_key(21, press)),
        "f11" => Some(tilde_key(23, press)),
        "f12" => Some(tilde_key(24, press)),
        _ => None,
    };
    if special.is_some() {
        return special;
    }
    let typed = press
        .key_char
        .filter(|text| !text.is_empty() && !text.chars().any(char::is_control));
    if press.ctrl && press.alt {
        // AltGr is Ctrl+Alt on Windows: what it types is text.
        if let Some(text) = typed {
            return Some(text.to_owned());
        }
        return control_char(press.key).map(|ch| format!("\x1b{ch}"));
    }
    if press.ctrl {
        return control_char(press.key).map(|ch| esc(&ch.to_string()));
    }
    let text = match typed {
        Some(text) => text.to_owned(),
        None if press.key == "space" => " ".to_owned(),
        None if press.key.chars().count() == 1 => {
            if press.shift {
                press.key.to_uppercase()
            } else {
                press.key.to_owned()
            }
        }
        None => return None,
    };
    Some(esc(&text))
}

/// The most a paste may hold; a larger one is refused whole.
pub const PASTE_LIMIT: usize = 1024 * 1024;

/// How pasted text goes to the terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Paste {
    /// Send this.
    Send(String),
    /// More than one line into a shell that did not ask for bracketed
    /// paste: each line would run as a command. Ask first.
    Confirm {
        /// What would be sent.
        data: String,
        /// Lines in it.
        lines: usize,
    },
    /// Nothing to send.
    Empty,
    /// Larger than [`PASTE_LIMIT`].
    TooLarge,
}

/// What pasting `text` sends: line breaks as `\r` (Enter), and with
/// bracketed paste the text between `ESC [ 200 ~` and `ESC [ 201 ~` with
/// every `ESC` taken out, so the text cannot end the bracket itself.
pub fn paste(text: &str, modes: TermModes) -> Paste {
    if text.is_empty() {
        return Paste::Empty;
    }
    if text.len() > PASTE_LIMIT {
        return Paste::TooLarge;
    }
    let normal = text.replace("\r\n", "\r").replace('\n', "\r");
    if modes.bracketed_paste {
        let inner: String = normal.chars().filter(|ch| *ch != '\x1b').collect();
        return Paste::Send(format!("\x1b[200~{inner}\x1b[201~"));
    }
    let breaks = normal.matches('\r').count();
    let ends_with_break = normal.ends_with('\r');
    let lines = breaks + usize::from(!ends_with_break);
    if breaks == 0 || (breaks == 1 && ends_with_break) {
        // One line (even with its Enter) is what typing it would do.
        return Paste::Send(normal);
    }
    Paste::Confirm {
        data: normal,
        lines,
    }
}

/// The first `chars` characters of a paste, line breaks shown as `⏎`, for
/// the confirmation.
pub fn paste_head(data: &str, chars: usize) -> String {
    let mut out: String = data
        .chars()
        .take(chars)
        .map(|ch| match ch {
            '\r' => '⏎',
            ch if ch.is_control() => ' ',
            ch => ch,
        })
        .collect();
    if data.chars().count() > chars {
        out.push('…');
    }
    out
}

/// Cuts `data` into pieces of at most `limit` bytes on character
/// boundaries.
pub fn chunks(data: &str, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let mut end = rest.len().min(limit.max(4));
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        out.push(rest[..end].to_owned());
        rest = &rest[end..];
    }
    out
}

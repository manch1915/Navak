//! Parsing key presses such as `Enter` or `Control+a` into `Input.dispatchKeyEvent`.
//!
//! Text goes through `browser_type`, which checks the target field. So this tool refuses
//! keys that print a character (a letter would land in whatever field has focus, a
//! password field included) and paste shortcuts (they would leak the owner's clipboard).

use serde_json::{Value, json};

use crate::error::ToolError;

const ALT: i64 = 1;
const CTRL: i64 = 2;
const META: i64 = 4;
const SHIFT: i64 = 8;

/// One key press ready to send: the `keyDown` and `keyUp` parameters.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KeyPress {
    pub down: Value,
    pub up: Value,
}

fn named(key: &str) -> Option<(&'static str, &'static str, i64, Option<&'static str>)> {
    // (key, code, Windows virtual key, text the key produces)
    Some(match key.to_ascii_lowercase().as_str() {
        "enter" | "return" => ("Enter", "Enter", 13, Some("\r")),
        "tab" => ("Tab", "Tab", 9, None),
        "escape" | "esc" => ("Escape", "Escape", 27, None),
        "backspace" => ("Backspace", "Backspace", 8, None),
        "delete" => ("Delete", "Delete", 46, None),
        "space" => (" ", "Space", 32, Some(" ")),
        "arrowup" | "up" => ("ArrowUp", "ArrowUp", 38, None),
        "arrowdown" | "down" => ("ArrowDown", "ArrowDown", 40, None),
        "arrowleft" | "left" => ("ArrowLeft", "ArrowLeft", 37, None),
        "arrowright" | "right" => ("ArrowRight", "ArrowRight", 39, None),
        "home" => ("Home", "Home", 36, None),
        "end" => ("End", "End", 35, None),
        "pageup" => ("PageUp", "PageUp", 33, None),
        "pagedown" => ("PageDown", "PageDown", 34, None),
        "f1" => ("F1", "F1", 112, None),
        "f2" => ("F2", "F2", 113, None),
        "f3" => ("F3", "F3", 114, None),
        "f4" => ("F4", "F4", 115, None),
        "f5" => ("F5", "F5", 116, None),
        "f6" => ("F6", "F6", 117, None),
        "f7" => ("F7", "F7", 118, None),
        "f8" => ("F8", "F8", 119, None),
        "f9" => ("F9", "F9", 120, None),
        "f10" => ("F10", "F10", 121, None),
        "f11" => ("F11", "F11", 122, None),
        "f12" => ("F12", "F12", 123, None),
        _ => return None,
    })
}

/// Parses `Control+Shift+ArrowLeft`, `Enter`, `Control+a`.
pub(crate) fn parse(spec: &str) -> Result<KeyPress, ToolError> {
    let parts: Vec<&str> = spec
        .split('+')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let Some((last, mods)) = parts.split_last() else {
        return Err(ToolError::InvalidArgs("empty key".into()));
    };
    let mut m = 0;
    for p in mods {
        m |= match p.to_ascii_lowercase().as_str() {
            "control" | "ctrl" => CTRL,
            "alt" => ALT,
            "shift" => SHIFT,
            "meta" | "win" | "cmd" => META,
            other => return Err(ToolError::InvalidArgs(format!("unknown modifier {other}"))),
        };
    }
    let (key, code, vk, text) = if let Some(n) = named(last) {
        n_owned(n)
    } else {
        let mut chars = last.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            return Err(ToolError::InvalidArgs(format!("unknown key {last}")));
        };
        if !c.is_ascii_alphanumeric() {
            return Err(ToolError::InvalidArgs(format!(
                "key {last} types a character; use browser_type for text"
            )));
        }
        // Only shortcuts: a bare or shifted letter would type into the focused field.
        if m & (CTRL | ALT | META) == 0 {
            return Err(ToolError::InvalidArgs(format!(
                "key {spec} types a character; use browser_type for text"
            )));
        }
        let up = c.to_ascii_uppercase();
        let code = if c.is_ascii_digit() {
            format!("Digit{c}")
        } else {
            format!("Key{up}")
        };
        (
            c.to_ascii_lowercase().to_string(),
            code,
            i64::from(up as u8),
            None,
        )
    };
    let paste = (m & (CTRL | META) != 0 && key == "v") || (m & SHIFT != 0 && key == "Insert");
    if paste {
        return Err(ToolError::InvalidArgs(
            "paste shortcuts are not allowed".into(),
        ));
    }
    // A modifier turns Enter or Space into a shortcut that types nothing.
    let text = if m & (CTRL | ALT | META) == 0 {
        text
    } else {
        None
    };
    let mut down = json!({
        "type": if text.is_some() { "keyDown" } else { "rawKeyDown" },
        "modifiers": m, "key": key, "code": code,
        "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk,
    });
    if let Some(t) = text {
        down["text"] = json!(t);
        down["unmodifiedText"] = json!(t);
    }
    let up = json!({
        "type": "keyUp", "modifiers": m, "key": key, "code": code,
        "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk,
    });
    Ok(KeyPress { down, up })
}

fn n_owned(
    n: (&'static str, &'static str, i64, Option<&'static str>),
) -> (String, String, i64, Option<&'static str>) {
    (n.0.to_owned(), n.1.to_owned(), n.2, n.3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_and_shortcuts() {
        let Ok(k) = parse("Enter") else { panic!() };
        assert_eq!(k.down["type"], "keyDown");
        assert_eq!(k.down["text"], "\r");
        let Ok(k) = parse("Control+a") else { panic!() };
        assert_eq!(k.down["modifiers"], 2);
        assert_eq!(k.down["code"], "KeyA");
        assert_eq!(k.down["windowsVirtualKeyCode"], 65);
        assert!(k.down.get("text").is_none());
        let Ok(k) = parse("Shift+Tab") else { panic!() };
        assert_eq!(k.down["modifiers"], 8);
    }

    #[test]
    fn refuses_printing_keys_and_paste() {
        for bad in [
            "a",
            "Shift+a",
            "!",
            "Control+v",
            "Meta+V",
            "Shift+Insert",
            "",
            "Hyper+x",
            "Control+Bogus",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}

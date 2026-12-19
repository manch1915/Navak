//! Relative paths inside a package that cannot leave the plugin folder.
//!
//! The same rules as for installed skills: stricter than Windows needs, because a plugin has
//! no reason to use any of the refused forms.

/// Longest relative path accepted, in bytes.
pub(crate) const MAX_PATH_BYTES: usize = 512;
/// Most parts a relative path may have.
pub(crate) const MAX_PATH_DEPTH: usize = 8;
/// Longest single name accepted, in bytes.
const MAX_COMPONENT_BYTES: usize = 128;

/// Checks a relative path written with `/` separators and returns its parts.
///
/// Refused: an empty path, absolute paths (`/x`, `C:x`, `\\server`), backslashes, empty
/// parts (`a//b`, a trailing `/`), `.` and `..`, control characters, `< > : " | ? *`, a
/// trailing dot or space, and Windows device names (`CON`, `NUL`, `COM1`, `nul.txt`).
///
/// # Errors
/// The reason, in a few words.
pub fn check_relative_path(path: &str) -> Result<Vec<&str>, &'static str> {
    if path.is_empty() {
        return Err("empty path");
    }
    if path.len() > MAX_PATH_BYTES {
        return Err("path too long");
    }
    if path.contains('\\') {
        return Err("backslash in path");
    }
    if path.starts_with('/') {
        return Err("absolute path");
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() > MAX_PATH_DEPTH {
        return Err("path too deep");
    }
    for part in &parts {
        check_component(part)?;
    }
    Ok(parts)
}

fn check_component(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("empty name");
    }
    if name == "." || name == ".." {
        return Err("dot segment");
    }
    if name.len() > MAX_COMPONENT_BYTES {
        return Err("name too long");
    }
    if name.chars().any(char::is_control) {
        return Err("control character in name");
    }
    if name.contains(':') {
        return Err("colon in name (drive or data stream)");
    }
    if name
        .chars()
        .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err("character not allowed in Windows names");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err("trailing dot or space");
    }
    if is_reserved_device_name(name) {
        return Err("reserved device name");
    }
    Ok(())
}

/// Whether Windows treats `name` as a device (`nul.txt` is still `NUL`).
fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let Some(rest) = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
    else {
        return false;
    };
    let mut chars = rest.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => c.is_ascii_digit() || matches!(c, '¹' | '²' | '³'),
        _ => false,
    }
}

/// A key for comparing two relative paths the way Windows does: case-insensitive.
pub(crate) fn fold_key(rel: &str) -> String {
    rel.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_paths_pass() {
        assert_eq!(
            check_relative_path("assets/icon.svg").unwrap(),
            ["assets", "icon.svg"]
        );
        assert!(check_relative_path("plugin.wasm").is_ok());
    }

    #[test]
    fn paths_that_could_leave_the_folder_are_refused() {
        for bad in [
            "",
            "../x",
            "a/../../x",
            "./x",
            "/etc/passwd",
            "C:/Windows/x",
            "C:x",
            "a\\b",
            "\\\\server\\share",
            "a//b",
            "a/",
            "nul",
            "NUL.txt",
            "com1",
            "x.",
            "x ",
            "a:stream",
            "a\u{1}b",
            "a*b",
        ] {
            assert!(check_relative_path(bad).is_err(), "{bad:?} passed");
        }
        let deep = ["d"; MAX_PATH_DEPTH + 1].join("/");
        assert!(check_relative_path(&deep).is_err());
        assert!(check_relative_path(&"a".repeat(MAX_PATH_BYTES + 1)).is_err());
    }
}

//! Relative paths that cannot leave their folder.
//!
//! Every path that comes from outside (a catalog, a fetched file list, a settings key used
//! as a folder name) goes through [`check_relative_path`] or [`check_component`] before it
//! touches the disk. The rules are stricter than Windows needs: a skill has no reason to
//! use any of the refused forms.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Longest relative path accepted, in bytes.
pub const MAX_PATH_BYTES: usize = 1024;
/// Most folders a relative path may go down.
pub const MAX_PATH_DEPTH: usize = 32;
/// Longest single name accepted, in bytes.
pub const MAX_COMPONENT_BYTES: usize = 255;

/// Checks a relative path written with `/` separators and returns its parts.
///
/// Refused: an empty path, absolute paths (`/x`, `C:x`, `\\server`), backslashes, empty
/// parts (`a//b`, a trailing `/`), `.` and `..`, and any part [`check_component`] refuses.
///
/// # Errors
/// [`Error::UnsafePath`] with the reason.
pub fn check_relative_path(path: &str) -> Result<Vec<&str>> {
    let refuse = |reason| Error::UnsafePath {
        path: path.to_owned(),
        reason,
    };
    if path.is_empty() {
        return Err(refuse("empty path"));
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(refuse("path too long"));
    }
    if path.contains('\\') {
        return Err(refuse("backslash in path"));
    }
    if path.starts_with('/') {
        return Err(refuse("absolute path"));
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() > MAX_PATH_DEPTH {
        return Err(refuse("path too deep"));
    }
    for part in &parts {
        check_component_inner(part).map_err(refuse)?;
    }
    Ok(parts)
}

/// Checks one file or folder name.
///
/// Refused: empty, `.`, `..`, longer than [`MAX_COMPONENT_BYTES`], control characters,
/// `< > : " / \ | ? *` (the colon also covers drive letters and alternate data streams),
/// a trailing dot or space, and the reserved device names (`CON`, `PRN`, `AUX`, `NUL`,
/// `COM0`–`COM9`, `LPT0`–`LPT9`, their superscript-digit forms, `CONIN$`, `CONOUT$`) with
/// or without an extension.
///
/// # Errors
/// [`Error::UnsafePath`] with the reason.
pub fn check_component(name: &str) -> Result<()> {
    check_component_inner(name).map_err(|reason| Error::UnsafePath {
        path: name.to_owned(),
        reason,
    })
}

fn check_component_inner(name: &str) -> std::result::Result<(), &'static str> {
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
        .any(|c| matches!(c, '<' | '>' | '"' | '/' | '\\' | '|' | '?' | '*'))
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
pub fn is_reserved_device_name(name: &str) -> bool {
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

/// Joins a checked relative path onto `root`.
///
/// # Errors
/// [`Error::UnsafePath`] when [`check_relative_path`] refuses `rel`.
pub fn join_checked(root: &Path, rel: &str) -> Result<PathBuf> {
    let parts = check_relative_path(rel)?;
    let mut out = root.to_path_buf();
    for part in parts {
        out.push(part);
    }
    Ok(out)
}

/// A key for comparing two relative paths the way Windows does: case-insensitive.
pub(crate) fn fold_key(rel: &str) -> String {
    rel.to_lowercase()
}

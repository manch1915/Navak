//! «Open in the external editor» and «Show in Explorer» for a file of the
//! session's folder.
//!
//! Both go through Windows' own `explorer.exe` from the system folder, with
//! the path as an argument and no shell in between: `explorer.exe <file>`
//! opens the file with the program Windows associates with its type, and
//! `explorer.exe /select,<file>` opens its folder with it selected.
//!
//! Explorer runs whatever it is given, so the path is checked first:
//!
//! - it is built from the folder the engine named and the tree's relative
//!   path, part by part; `..`, `.`, drive letters and control characters
//!   are refused, and the result must stay inside the folder;
//! - a program or a script (`.exe`, `.bat`, `.ps1`, a shortcut…) is never
//!   opened, only shown in its folder: an agent may have written it;
//! - Explorer splits its command line at commas, so a path with one is
//!   refused rather than read as two;
//! - right before the start the file must exist as a plain file, not a
//!   link (checked off the interface thread).

use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// Why the file was not opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExternalError {
    /// The folder or the path is not one the tree could have given.
    #[error("the path is not inside the session's folder")]
    BadPath,
    /// A program or a script: only shown in its folder.
    #[error("the file is a program or a script")]
    Risky,
    /// Explorer would read the comma as a separator.
    #[error("the path has a comma")]
    Comma,
    /// Not there any more, or not a plain file.
    #[error("the file is not there or not a plain file")]
    NotAFile,
    /// Explorer did not start.
    #[error("explorer did not start")]
    Spawn,
}

/// Extensions Windows runs or follows rather than opens as a document.
const RISKY: &[&str] = &[
    "exe",
    "com",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "psd1",
    "vbs",
    "vbe",
    "js",
    "jse",
    "wsf",
    "wsh",
    "msi",
    "msp",
    "msc",
    "lnk",
    "url",
    "scr",
    "pif",
    "hta",
    "cpl",
    "reg",
    "jar",
    "appref-ms",
    "application",
    "gadget",
    "inf",
    "scf",
    "sys",
    "dll",
    "ocx",
    "chm",
    "library-ms",
    "settingcontent-ms",
    "website",
    "xll",
    "appx",
    "msix",
    "appinstaller",
];

/// Whether Windows would run or follow a file of this name.
pub fn is_risky(name: &str) -> bool {
    let trimmed = name.trim_end_matches(['.', ' ']);
    let Some((_, extension)) = trimmed.rsplit_once('.') else {
        return false;
    };
    let extension = extension.to_ascii_lowercase();
    RISKY.iter().any(|risky| *risky == extension)
}

/// The full path of `relative` (`/`-separated, as the tree has it) in
/// `root` (the folder the engine named).
///
/// # Errors
/// [`ExternalError::BadPath`] for a relative or odd root, or a part that
/// is empty, `.`, `..`, holds `:`, `\` or a control character.
pub fn full_path(root: &str, relative: &str) -> Result<PathBuf, ExternalError> {
    let root = Path::new(root);
    if !root.is_absolute()
        || root
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(ExternalError::BadPath);
    }
    if relative.is_empty() {
        return Err(ExternalError::BadPath);
    }
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        let bad = part.is_empty()
            || part == "."
            || part == ".."
            || part.contains([':', '\\'])
            || part.chars().any(char::is_control);
        if bad {
            return Err(ExternalError::BadPath);
        }
        path.push(part);
    }
    if !path.starts_with(root) {
        return Err(ExternalError::BadPath);
    }
    Ok(path)
}

/// `explorer.exe` of the system folder; never one found by name.
pub fn explorer() -> PathBuf {
    let system = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    system.join("explorer.exe")
}

/// What to start: opening `path` with its program, or showing it in its
/// folder.
///
/// # Errors
/// [`ExternalError::Risky`] when opening a program or a script;
/// [`ExternalError::Comma`] for a path Explorer would split.
pub fn command(path: &Path, reveal: bool) -> Result<Command, ExternalError> {
    let text = path.to_str().ok_or(ExternalError::BadPath)?;
    if text.contains(',') {
        return Err(ExternalError::Comma);
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    // No console window flag: Explorer has none anyway, and every child of
    // the window goes through the one helper.
    let mut command = navak_win::spawn::command(explorer());
    if reveal {
        command.arg(format!("/select,{text}"));
    } else {
        if is_risky(name) {
            return Err(ExternalError::Risky);
        }
        command.arg(text);
    }
    Ok(command)
}

/// Checks the file and starts Explorer. Blocks on the disk: run it off the
/// interface thread.
///
/// # Errors
/// See [`ExternalError`].
pub fn run(path: &Path, reveal: bool) -> Result<(), ExternalError> {
    let mut command = command(path, reveal)?;
    let meta = std::fs::symlink_metadata(path).map_err(|_| ExternalError::NotAFile)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(ExternalError::NotAFile);
    }
    // Explorer hands the file over and exits; nothing waits on it.
    command.spawn().map(drop).map_err(|_| ExternalError::Spawn)
}

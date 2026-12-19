//! The current user's `PATH` in `HKCU\Environment`, and removal of per-user registry keys.
//!
//! An installation into the user's profile puts its folder on the per-user `PATH` so a new
//! terminal finds `navak`, and takes it off again on uninstall. Only `HKEY_CURRENT_USER` is
//! touched: no elevation is needed and other users are unaffected. The value keeps its type
//! (`REG_EXPAND_SZ` as Windows creates it, or `REG_SZ`) and every other entry stays as typed,
//! `%VAR%` references included.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};

use crate::Error;

mod registrations;
pub use registrations::{
    DefaultRemoval, register_default_paths, remove_matching_default_path_spellings,
    remove_matching_default_paths,
};

/// The per-user environment key, relative to `HKEY_CURRENT_USER`.
const ENVIRONMENT_KEY: &str = "Environment";
/// The value holding the per-user part of `PATH`.
const PATH_VALUE: &str = "Path";
/// How long one window may take to answer the environment broadcast, in milliseconds.
const BROADCAST_TIMEOUT_MS: u32 = 1000;
/// How often a read retries when the value grows between sizing and reading it.
const READ_ATTEMPTS: usize = 3;

/// The per-user environment key, for [`add_to_path_value`] and [`remove_from_path_value`].
pub const USER_ENVIRONMENT_KEY: &str = ENVIRONMENT_KEY;

/// What an addition to a `PATH` value found, so the removal can put it back as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathAdded {
    /// The value existed before the addition (possibly empty); when false the addition
    /// created it, and the removal of the last entry deletes it again.
    pub value_existed: bool,
}

/// Adds `dir` to the end of the per-user `PATH` unless an equal entry is already there.
///
/// Returns what the addition found, or `None` when the entry was there already and nothing
/// changed: then the entry is not this caller's to remove. Entries compare without regard to
/// case or a trailing backslash. Running programs keep their environment; call
/// [`broadcast_environment_change`] so Explorer, and the terminals it starts afterwards, see
/// the new value.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `dir` is empty, contains `;` or a NUL character.
/// - [`Error::Os`] if the registry refuses the read or the write.
pub fn add_to_user_path(dir: &Path) -> Result<Option<PathAdded>, Error> {
    add_to_path_value(ENVIRONMENT_KEY, PATH_VALUE, dir)
}

/// Removes every entry equal to `dir` from the per-user `PATH`, which an earlier
/// [`add_to_user_path`] returned `added` for.
///
/// Returns whether the value changed. Other entries keep their order and spelling, and the
/// value keeps its type. When nothing else is left, a value the addition created is deleted;
/// one that existed before is kept, empty.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `dir` is empty, contains `;` or a NUL character.
/// - [`Error::Os`] if the registry refuses the read, the write or the deletion.
pub fn remove_from_user_path(dir: &Path, added: PathAdded) -> Result<bool, Error> {
    remove_from_path_value(ENVIRONMENT_KEY, PATH_VALUE, dir, added)
}

/// Whether the per-user `PATH` holds an entry equal to `dir`.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `dir` is empty, contains `;` or a NUL character.
/// - [`Error::Os`] if the value exists but cannot be read.
pub fn user_path_contains(dir: &Path) -> Result<bool, Error> {
    let entry = entry_text(dir)?;
    let current = read_string(ENVIRONMENT_KEY, PATH_VALUE)?;
    Ok(current.is_some_and(|(text, _)| split(&text).any(|e| same_entry(e, &entry))))
}

/// Tells running programs that the user's environment changed (`WM_SETTINGCHANGE` with
/// `"Environment"`), so Explorer reloads it for the programs it starts next.
///
/// Best effort: a window that does not answer within a second is skipped. Returns whether
/// the broadcast went out to every window in time.
pub fn broadcast_environment_change() -> bool {
    let Ok(area) = wide("Environment") else {
        return false;
    };
    let mut answer: usize = 0;
    // SAFETY: `area` is a live NUL-terminated UTF-16 buffer for the whole call, which is what
    // `WM_SETTINGCHANGE` expects in `lParam`; `answer` is a valid place for the result. The
    // call only reads the string and blocks at most `BROADCAST_TIMEOUT_MS` per window.
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            area.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            BROADCAST_TIMEOUT_MS,
            &raw mut answer,
        )
    };
    sent != 0
}

/// Deletes the key `subkey` of `HKEY_CURRENT_USER` with everything under it.
///
/// Returns whether the key existed. `subkey` must name at least two levels
/// (`Software\Something`): a shorter path would take a whole top-level branch of the user's
/// registry with it, so it is refused before any call.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `subkey` names fewer than two levels, starts with `\`, or
///   contains a NUL character.
/// - [`Error::Os`] if the registry refuses the deletion.
pub fn delete_user_key_tree(subkey: &str) -> Result<bool, Error> {
    if subkey.starts_with('\\') || subkey.split('\\').filter(|s| !s.trim().is_empty()).count() < 2 {
        return Err(Error::InvalidArgument {
            reason: "a registry key to delete must name at least two levels",
        });
    }
    let key = wide(subkey)?;
    // SAFETY: `key` is a live NUL-terminated UTF-16 buffer naming a subkey at least two levels
    // below the predefined `HKEY_CURRENT_USER` handle, which needs no opening or closing.
    let code = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
    match code {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        other => Err(Error::from_code("RegDeleteTreeW", other)),
    }
}

/// `path` with `entry` appended, or `None` when an equal entry is already in it.
///
/// Empty entries (`;;`, a trailing `;`) are dropped from the result.
pub fn path_with(path: &str, entry: &str) -> Option<String> {
    if split(path).any(|e| same_entry(e, entry)) {
        return None;
    }
    let mut entries: Vec<&str> = split(path).collect();
    entries.push(entry);
    Some(entries.join(";"))
}

/// `path` without any entry equal to `entry`, or `None` when there was none.
///
/// Empty entries are dropped from the result.
pub fn path_without(path: &str, entry: &str) -> Option<String> {
    if !split(path).any(|e| same_entry(e, entry)) {
        return None;
    }
    Some(
        split(path)
            .filter(|e| !same_entry(e, entry))
            .collect::<Vec<_>>()
            .join(";"),
    )
}

/// [`add_to_user_path`] on the value `value` of `HKEY_CURRENT_USER\<subkey>`; tests point it
/// at a key of their own.
///
/// # Errors
/// As [`add_to_user_path`].
pub fn add_to_path_value(
    subkey: &str,
    value: &str,
    dir: &Path,
) -> Result<Option<PathAdded>, Error> {
    let entry = entry_text(dir)?;
    let found = read_string(subkey, value)?;
    let value_existed = found.is_some();
    let (current, kind) = found.unwrap_or((String::new(), REG_EXPAND_SZ));
    match path_with(&current, &entry) {
        Some(next) => {
            write_string(subkey, value, &next, kind).map(|()| Some(PathAdded { value_existed }))
        }
        None => Ok(None),
    }
}

/// [`remove_from_user_path`] on the value `value` of `HKEY_CURRENT_USER\<subkey>`.
///
/// # Errors
/// As [`remove_from_user_path`].
pub fn remove_from_path_value(
    subkey: &str,
    value: &str,
    dir: &Path,
    added: PathAdded,
) -> Result<bool, Error> {
    let entry = entry_text(dir)?;
    let Some((current, kind)) = read_string(subkey, value)? else {
        return Ok(false);
    };
    match path_without(&current, &entry) {
        Some(next) if next.is_empty() && !added.value_existed => {
            delete_value(subkey, value).map(|()| true)
        }
        Some(next) => write_string(subkey, value, &next, kind).map(|()| true),
        None => Ok(false),
    }
}

/// Reads a string value of `HKEY_CURRENT_USER\<subkey>` as stored, with its type
/// (`REG_SZ` = 1, `REG_EXPAND_SZ` = 2); `None` when it does not exist. For tests.
///
/// # Errors
/// [`Error::Os`] when it exists but cannot be read.
pub fn read_string_value(subkey: &str, value: &str) -> Result<Option<(String, u32)>, Error> {
    read_string(subkey, value)
}

/// Writes a string value of `HKEY_CURRENT_USER\<subkey>`, creating the key; `kind` is
/// `REG_SZ` (1) or `REG_EXPAND_SZ` (anything else). For tests.
///
/// # Errors
/// [`Error::Os`] when the registry refuses the write.
pub fn write_string_value(subkey: &str, value: &str, text: &str, kind: u32) -> Result<(), Error> {
    write_string(subkey, value, text, kind)
}

/// The non-empty entries of a `PATH` value, trimmed.
fn split(path: &str) -> impl Iterator<Item = &str> {
    path.split(';').map(str::trim).filter(|e| !e.is_empty())
}

/// Whether two `PATH` entries name the same folder: case and a trailing separator aside.
fn same_entry(a: &str, b: &str) -> bool {
    let trim = |s: &str| s.trim().trim_end_matches(['\\', '/']).to_lowercase();
    trim(a) == trim(b)
}

/// `dir` as a `PATH` entry, refusing what would split or truncate the value.
fn entry_text(dir: &Path) -> Result<String, Error> {
    let text = dir.to_string_lossy().trim().to_owned();
    if text.is_empty() || text.contains(';') || text.contains('\0') {
        return Err(Error::InvalidArgument {
            reason: "a PATH entry must be a non-empty folder without ';'",
        });
    }
    Ok(text)
}

/// Reads a `REG_SZ` or `REG_EXPAND_SZ` value as stored, with its type; `None` if the key or
/// the value does not exist.
fn read_string(subkey: &str, value: &str) -> Result<Option<(String, u32)>, Error> {
    let key = wide(subkey)?;
    let name = wide(value)?;
    let mut buffer: Vec<u16> = Vec::new();
    for _ in 0..READ_ATTEMPTS {
        // `buffer` never grows beyond what the registry reported, which fits in `u32`.
        let mut bytes = (buffer.len() * size_of::<u16>()) as u32;
        let mut kind: u32 = 0;
        let data = if buffer.is_empty() {
            ptr::null_mut()
        } else {
            buffer.as_mut_ptr().cast()
        };
        // SAFETY: `key` and `name` are live NUL-terminated UTF-16 buffers. `data` is either
        // null (a size query) or points to `buffer`, whose size in bytes is in `bytes`; the
        // call writes at most that many bytes and stores the real size back into `bytes`, and
        // the value's type into `kind`. `RRF_NOEXPAND` keeps `%VAR%` text as stored, which
        // `RRF_RT_REG_EXPAND_SZ` requires.
        let code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
                &raw mut kind,
                data,
                &raw mut bytes,
            )
        };
        match code {
            ERROR_FILE_NOT_FOUND => return Ok(None),
            ERROR_SUCCESS if !buffer.is_empty() => {
                // The returned size includes the terminating NUL.
                let len = (bytes as usize / size_of::<u16>()).min(buffer.len());
                let text = &buffer[..len];
                let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
                return Ok(Some((String::from_utf16_lossy(&text[..end]), kind)));
            }
            // A size query succeeded, or the value grew since we sized the buffer: retry
            // with the size the registry just reported.
            ERROR_SUCCESS | ERROR_MORE_DATA => {
                buffer = vec![0; (bytes as usize).div_ceil(size_of::<u16>()).max(1)];
            }
            other => return Err(Error::from_code("RegGetValueW", other)),
        }
    }
    Err(Error::from_code("RegGetValueW", ERROR_MORE_DATA))
}

/// Writes a string value of type `kind` (`REG_SZ` or `REG_EXPAND_SZ`), creating the key.
fn write_string(subkey: &str, value: &str, text: &str, kind: u32) -> Result<(), Error> {
    let kind = if kind == REG_SZ {
        REG_SZ
    } else {
        REG_EXPAND_SZ
    };
    let key = wide(subkey)?;
    let name = wide(value)?;
    let data = wide(text)?;
    let bytes =
        u32::try_from(data.len() * size_of::<u16>()).map_err(|_| Error::InvalidArgument {
            reason: "registry string is too long",
        })?;
    // SAFETY: `key`, `name` and `data` are live NUL-terminated UTF-16 buffers; `bytes` is the
    // exact size of `data` including its terminator, as string values require.
    let code = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            kind,
            data.as_ptr().cast(),
            bytes,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(Error::from_code("RegSetKeyValueW", code));
    }
    Ok(())
}

fn delete_value(subkey: &str, value: &str) -> Result<(), Error> {
    let key = wide(subkey)?;
    let name = wide(value)?;
    // SAFETY: `key` and `name` are live NUL-terminated UTF-16 buffers; `HKEY_CURRENT_USER`
    // is a predefined handle.
    let code = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
    if code != ERROR_SUCCESS && code != ERROR_FILE_NOT_FOUND {
        return Err(Error::from_code("RegDeleteKeyValueW", code));
    }
    Ok(())
}

/// Encodes `text` as NUL-terminated UTF-16, rejecting interior NULs that would truncate it.
fn wide(text: &str) -> Result<Vec<u16>, Error> {
    if text.contains('\0') {
        return Err(Error::InvalidArgument {
            reason: "text passed to the registry contains a NUL character",
        });
    }
    Ok(OsStr::new(text).encode_wide().chain([0]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway key under `HKCU\Software`, deleted again when the test ends.
    struct ScratchKey(String);

    impl ScratchKey {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            Self(format!(
                r"Software\NavakTest-{tag}-{}-{nanos}",
                std::process::id()
            ))
        }
    }

    impl Drop for ScratchKey {
        fn drop(&mut self) {
            let _ = delete_user_key_tree(&self.0);
        }
    }

    #[test]
    fn path_with_should_append_once() {
        assert_eq!(
            path_with(r"C:\a;%USERPROFILE%\b", r"C:\Navak\current").as_deref(),
            Some(r"C:\a;%USERPROFILE%\b;C:\Navak\current")
        );
        assert_eq!(
            path_with(r"C:\a;c:\navak\CURRENT\", r"C:\Navak\current"),
            None
        );
        assert_eq!(path_with("", r"C:\x").as_deref(), Some(r"C:\x"));
    }

    #[test]
    fn path_without_should_keep_the_other_entries_in_order() {
        assert_eq!(
            path_without(r"C:\a;C:\Navak\current\;C:\b;;", r"c:\navak\current").as_deref(),
            Some(r"C:\a;C:\b")
        );
        assert_eq!(path_without(r"C:\a;C:\b", r"C:\Navak"), None);
        assert_eq!(path_without(r"C:\Navak", r"C:\Navak").as_deref(), Some(""));
    }

    #[test]
    fn entry_with_a_separator_should_be_refused() {
        let result = add_to_path_value("Software\\x", "Path", Path::new(r"C:\a;C:\b"));

        assert!(matches!(result, Err(Error::InvalidArgument { .. })));
    }

    #[test]
    fn delete_user_key_tree_should_refuse_a_top_level_branch() {
        for subkey in ["", "Software", r"Software\", r"\Software\X", r"\\"] {
            assert!(
                matches!(
                    delete_user_key_tree(subkey),
                    Err(Error::InvalidArgument { .. })
                ),
                "{subkey:?} was not refused"
            );
        }
    }

    #[test]
    fn path_round_trip_should_keep_type_and_other_entries() {
        let key = ScratchKey::new("path");
        write_string(&key.0, "Path", r"%USERPROFILE%\bin;C:\tools", REG_EXPAND_SZ)
            .unwrap_or_else(|e| panic!("seed: {e}"));
        let dir = Path::new(r"C:\Users\Тест\AppData\Local\Navak.Desktop\current");

        let added = add_to_path_value(&key.0, "Path", dir)
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("not added"));
        assert!(added.value_existed);
        assert_eq!(
            add_to_path_value(&key.0, "Path", dir).ok(),
            Some(None),
            "added twice"
        );
        let (text, kind) = read_string(&key.0, "Path")
            .ok()
            .flatten()
            .unwrap_or_default();
        assert_eq!(kind, REG_EXPAND_SZ);
        assert_eq!(
            text,
            r"%USERPROFILE%\bin;C:\tools;C:\Users\Тест\AppData\Local\Navak.Desktop\current"
        );

        assert!(remove_from_path_value(&key.0, "Path", dir, added).unwrap_or(false));
        let after = read_string(&key.0, "Path").ok().flatten();
        assert_eq!(
            after,
            Some((r"%USERPROFILE%\bin;C:\tools".to_owned(), REG_EXPAND_SZ))
        );
    }

    #[test]
    fn removing_the_last_entry_should_delete_a_value_the_addition_created() {
        let key = ScratchKey::new("last");
        let dir = Path::new(r"C:\Navak\current");

        let added = add_to_path_value(&key.0, "Path", dir)
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("not added"));
        assert!(!added.value_existed);
        assert!(remove_from_path_value(&key.0, "Path", dir, added).unwrap_or(false));

        assert_eq!(read_string(&key.0, "Path").ok().flatten(), None);
        assert!(!remove_from_path_value(&key.0, "Path", dir, added).unwrap_or(true));
    }

    #[test]
    fn removing_the_last_entry_should_keep_an_empty_value_that_existed_with_its_type() {
        let key = ScratchKey::new("keep");
        write_string(&key.0, "Path", "", REG_SZ).unwrap_or_else(|e| panic!("seed: {e}"));
        let dir = Path::new(r"C:\Navak\current");

        let added = add_to_path_value(&key.0, "Path", dir)
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("not added"));
        assert!(added.value_existed);
        assert!(remove_from_path_value(&key.0, "Path", dir, added).unwrap_or(false));

        assert_eq!(
            read_string(&key.0, "Path").ok().flatten(),
            Some((String::new(), REG_SZ))
        );
    }

    #[test]
    fn delete_user_key_tree_should_remove_nested_keys() {
        let key = ScratchKey::new("tree");
        let nested = format!(r"{}\AppUserModelId\Navak.Engine", key.0);
        write_string(&nested, "DisplayName", "Navak", REG_SZ)
            .unwrap_or_else(|e| panic!("seed: {e}"));

        assert!(delete_user_key_tree(&key.0).unwrap_or(false));
        assert_eq!(read_string(&nested, "DisplayName").ok().flatten(), None);
        assert!(!delete_user_key_tree(&key.0).unwrap_or(true));
    }
}

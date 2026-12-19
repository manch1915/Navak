//! Starting a program at user sign-in through the per-user `Run` key.
//!
//! Windows runs every `REG_SZ` value under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` as a command line when the user signs
//! in. The per-user key needs no elevation and affects only the current user.
//!
//! Starting the engine at sign-in is on by default: a fresh installation registers it
//! ([`apply_install_default`]) unless the user turned it off before. That choice is kept as a
//! small file in the settings folder ([`CHOICE_FILE`]), written only when the user flips the
//! setting ([`turn_on_by_user`], [`turn_off_by_user`]). Updates never touch the entry, and
//! uninstalling removes the entry ([`remove_if_inside`]) but keeps the choice with the rest
//! of the user's settings, so a later installation follows it.
//!
//! Everything that reads or writes entries goes through [`SignInStore`], so the decisions
//! are tested against a map instead of the user's registry.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
    RegSetKeyValueW,
};

use crate::Error;

/// The per-user `Run` key, relative to `HKEY_CURRENT_USER`.
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// How often [`is_enabled`] retries when the value grows between sizing and reading it.
const READ_ATTEMPTS: usize = 3;

/// Registers `command_line` to run at sign-in under `value_name`, replacing any earlier value.
///
/// `command_line` is stored verbatim; build it with [`command_line`] so a program path with
/// spaces is quoted.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `value_name` is empty (that would address the key's default
///   value) or either argument contains a NUL character.
/// - [`Error::Os`] if the registry refuses the write.
pub fn enable(value_name: &str, command_line: &str) -> Result<(), Error> {
    let name = value_name_wide(value_name)?;
    let data = wide(command_line)?;
    let key = wide(RUN_KEY)?;
    // `data` holds at most a command line, far below `u32::MAX` bytes.
    let bytes = (data.len() * size_of::<u16>()) as u32;
    // SAFETY: `key`, `name` and `data` are live NUL-terminated UTF-16 buffers; `bytes` is the
    // exact size of `data` including its terminator, as `REG_SZ` requires. The predefined
    // `HKEY_CURRENT_USER` handle needs no opening or closing.
    let code = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            data.as_ptr().cast(),
            bytes,
        )
    };
    if code != ERROR_SUCCESS {
        return Err(Error::from_code("RegSetKeyValueW", code));
    }
    Ok(())
}

/// Removes the value `value_name` from the `Run` key. Removing a missing value succeeds.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `value_name` is empty or contains a NUL character.
/// - [`Error::Os`] if the registry refuses the deletion.
pub fn disable(value_name: &str) -> Result<(), Error> {
    let name = value_name_wide(value_name)?;
    let key = wide(RUN_KEY)?;
    // SAFETY: `key` and `name` are live NUL-terminated UTF-16 buffers; `HKEY_CURRENT_USER`
    // is a predefined handle.
    let code = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
    if code != ERROR_SUCCESS && code != ERROR_FILE_NOT_FOUND {
        return Err(Error::from_code("RegDeleteKeyValueW", code));
    }
    Ok(())
}

/// The command line registered under `value_name`, or `None` if there is none.
///
/// # Errors
///
/// - [`Error::InvalidArgument`] if `value_name` is empty or contains a NUL character.
/// - [`Error::Os`] if the value exists but cannot be read, for example because it is not a
///   `REG_SZ` string.
pub fn is_enabled(value_name: &str) -> Result<Option<String>, Error> {
    let name = value_name_wide(value_name)?;
    let key = wide(RUN_KEY)?;
    let mut buffer: Vec<u16> = Vec::new();
    for _ in 0..READ_ATTEMPTS {
        // `buffer` never grows beyond what the registry reported, which fits in `u32`.
        let mut bytes = (buffer.len() * size_of::<u16>()) as u32;
        let data = if buffer.is_empty() {
            ptr::null_mut()
        } else {
            buffer.as_mut_ptr().cast()
        };
        // SAFETY: `key` and `name` are live NUL-terminated UTF-16 buffers. `data` is either
        // null (a size query) or points to `buffer`, whose size in bytes is in `bytes`; the
        // call writes at most that many bytes and stores the real size back into `bytes`.
        // `RRF_NOEXPAND` is irrelevant for `REG_SZ` and keeps any `%VAR%` text as stored.
        let code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ | RRF_NOEXPAND,
                ptr::null_mut(),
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
                return Ok(Some(String::from_utf16_lossy(&text[..end])));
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

/// Builds a command line that runs `program` with `args`, quoted for the `Run` key.
///
/// The program path is quoted when it contains a space or tab; a path with spaces left
/// unquoted would make Windows try `C:\Program.exe` first. Arguments follow the
/// `CommandLineToArgvW` rules, so the program receives them exactly as given.
pub fn command_line(program: &Path, args: &[&str]) -> String {
    let program = program.to_string_lossy();
    let mut line = if program.contains([' ', '\t']) {
        // A Windows path cannot contain `"`, and `CreateProcess` takes the program part up to
        // the closing quote literally, so no escaping is needed inside.
        format!("\"{program}\"")
    } else {
        program.into_owned()
    };
    for arg in args {
        line.push(' ');
        push_quoted_arg(&mut line, arg);
    }
    line
}

/// Appends one argument quoted by the `CommandLineToArgvW` rules.
fn push_quoted_arg(line: &mut String, arg: &str) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        line.push_str(arg);
        return;
    }
    line.push('"');
    let mut backslashes = 0_usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote are escapes: double them, then escape the quote.
                line.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                line.push('"');
                backslashes = 0;
            }
            _ => {
                line.extend(std::iter::repeat_n('\\', backslashes));
                line.push(c);
                backslashes = 0;
            }
        }
    }
    // Trailing backslashes precede the closing quote, so they must be doubled too.
    line.extend(std::iter::repeat_n('\\', backslashes * 2));
    line.push('"');
}

/// The arguments the engine is registered with: it starts detached, without a console.
pub const ENGINE_ARGS: &[&str] = &["--detach"];

/// Where sign-in entries are kept: the `Run` key ([`RunKey`]) or, in tests, a map.
pub trait SignInStore {
    /// The command line registered under `value_name`, if any.
    ///
    /// # Errors
    /// The store could not be read.
    fn get(&self, value_name: &str) -> Result<Option<String>, Error>;
    /// Registers `command_line` under `value_name`, replacing any earlier one.
    ///
    /// # Errors
    /// The store refused the write.
    fn set(&self, value_name: &str, command_line: &str) -> Result<(), Error>;
    /// Removes `value_name`; a missing value is not an error.
    ///
    /// # Errors
    /// The store refused the removal.
    fn remove(&self, value_name: &str) -> Result<(), Error>;
}

/// The per-user `Run` key: [`enable`], [`disable`] and [`is_enabled`].
#[derive(Debug, Clone, Copy, Default)]
pub struct RunKey;

impl SignInStore for RunKey {
    fn get(&self, value_name: &str) -> Result<Option<String>, Error> {
        is_enabled(value_name)
    }

    fn set(&self, value_name: &str, command_line: &str) -> Result<(), Error> {
        enable(value_name, command_line)
    }

    fn remove(&self, value_name: &str) -> Result<(), Error> {
        disable(value_name)
    }
}

/// The file in the settings folder that remembers what the user chose: `on` or `off`.
/// Missing (or anything else) means the user never chose, and the default applies.
pub const CHOICE_FILE: &str = "autostart-choice";

/// What the user chose for starting the engine at sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// The user turned it on.
    On,
    /// The user turned it off; no installation may turn it on again.
    Off,
}

/// The choice recorded in `config_dir`; `None` when the user never chose.
pub fn read_choice(config_dir: &Path) -> Option<Choice> {
    try_read_choice(config_dir).ok().flatten()
}

/// Reads a saved preference, distinguishing an absent file from a read error.
///
/// # Errors
/// Returns the I/O error when an existing preference cannot be read.
pub fn try_read_choice(config_dir: &Path) -> std::io::Result<Option<Choice>> {
    let file = config_dir.join(CHOICE_FILE);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && choice_is_absent(&file)? => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    Ok(match text.trim() {
        "on" => Some(Choice::On),
        "off" => Some(Choice::Off),
        _ => None,
    })
}

// Windows also returns NotFound when an intermediate component is a regular file.
fn choice_is_absent(file: &Path) -> std::io::Result<bool> {
    let absolute = std::path::absolute(file)?;
    for component in absolute.ancestors() {
        match std::fs::symlink_metadata(component) {
            Ok(_) => return Ok(component != absolute && std::fs::metadata(component)?.is_dir()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// Records `choice` in `config_dir`, creating the folder if needed.
///
/// # Errors
/// The folder or the file could not be written.
pub fn record_choice(config_dir: &Path, choice: Choice) -> std::io::Result<()> {
    std::fs::create_dir_all(config_dir)?;
    let text = match choice {
        Choice::On => "on\n",
        Choice::Off => "off\n",
    };
    std::fs::write(config_dir.join(CHOICE_FILE), text)
}

/// Why a change the user asked for did not go through completely.
#[derive(Debug, thiserror::Error)]
pub enum ChoiceError {
    /// The sign-in entry could not be changed; nothing was recorded.
    #[error(transparent)]
    Entry(#[from] Error),
    /// The entry was changed, but the choice could not be remembered.
    #[error("the sign-in entry changed, but the choice was not saved: {0}")]
    Record(#[source] std::io::Error),
}

/// Registers `engine` to start at sign-in because the user asked, and remembers that in
/// `config_dir` (when given). Returns the registered command line.
///
/// # Errors
/// [`ChoiceError::Entry`] when the entry could not be written, [`ChoiceError::Record`] when
/// it was written but the choice could not be saved.
pub fn turn_on_by_user(
    store: &impl SignInStore,
    value_name: &str,
    engine: &Path,
    config_dir: Option<&Path>,
) -> Result<String, ChoiceError> {
    let line = command_line(engine, ENGINE_ARGS);
    store.set(value_name, &line)?;
    if let Some(dir) = config_dir {
        record_choice(dir, Choice::On).map_err(ChoiceError::Record)?;
    }
    Ok(line)
}

/// Removes the sign-in entry because the user asked, and remembers that in `config_dir`
/// (when given), so neither an update nor a later installation turns it on again.
///
/// # Errors
/// As for [`turn_on_by_user`].
pub fn turn_off_by_user(
    store: &impl SignInStore,
    value_name: &str,
    config_dir: Option<&Path>,
) -> Result<(), ChoiceError> {
    store.remove(value_name)?;
    if let Some(dir) = config_dir {
        record_choice(dir, Choice::Off).map_err(ChoiceError::Record)?;
    }
    Ok(())
}

/// What a fresh installation did with the sign-in entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The engine of this installation now starts at sign-in; the command line.
    Registered(String),
    /// An entry already started an engine of this installation.
    AlreadyOn,
    /// The user turned starting at sign-in off before; it stays off.
    LeftOffAsChosen,
    /// The entry starts another copy that exists (a build of the user's own); it was kept.
    KeptOtherCopy,
}

/// The default of a fresh installation: start `engine` (inside `root`) at sign-in, unless
/// the user turned that off before (`choice`) or the entry already starts another copy that
/// still exists. An entry whose program is gone is replaced.
///
/// Called on a fresh installation only. An update never calls it, so whatever the user set
/// stays as it is.
///
/// # Errors
/// The store or a program path could not be checked, the new engine does not exist,
/// or the store refused the change.
pub fn apply_install_default(
    store: &impl SignInStore,
    value_name: &str,
    engine: &Path,
    root: &Path,
    choice: Option<Choice>,
) -> Result<InstallOutcome, Error> {
    if choice == Some(Choice::Off) {
        return Ok(InstallOutcome::LeftOffAsChosen);
    }
    if let Some(line) = store.get(value_name)?
        && let Some(program) = program_of(&line)
        && is_program_file(Path::new(program))?
    {
        return Ok(if points_into(&line, root) {
            InstallOutcome::AlreadyOn
        } else {
            InstallOutcome::KeptOtherCopy
        });
    }
    if !is_program_file(engine)? {
        return Err(Error::InvalidArgument {
            reason: "the engine to register at sign-in is missing or is not a file",
        });
    }
    let line = command_line(engine, ENGINE_ARGS);
    store.set(value_name, &line)?;
    Ok(InstallOutcome::Registered(line))
}

// A failed read is not evidence that an existing registration is stale.
fn is_program_file(path: &Path) -> Result<bool, Error> {
    match std::fs::metadata(path) {
        Ok(info) => Ok(info.is_file()),
        Err(source) => match source.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => Ok(false),
            _ => Err(Error::Os {
                api: "reading sign-in program metadata",
                source,
            }),
        },
    }
}

/// What uninstalling did with the sign-in entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UninstallOutcome {
    /// The entry started an engine of this installation and was removed.
    Removed,
    /// The entry starts another copy and was kept.
    KeptOtherCopy,
    /// There was no entry.
    NoEntry,
}

/// Removes the entry if it starts a program inside `root`. The user's recorded choice is
/// left alone: it is a setting, and settings outlive the installation.
///
/// # Errors
/// The store could not be read or written.
pub fn remove_if_inside(
    store: &impl SignInStore,
    value_name: &str,
    root: &Path,
) -> Result<UninstallOutcome, Error> {
    match store.get(value_name)? {
        Some(line) if points_into(&line, root) => {
            store.remove(value_name)?;
            Ok(UninstallOutcome::Removed)
        }
        Some(_) => Ok(UninstallOutcome::KeptOtherCopy),
        None => Ok(UninstallOutcome::NoEntry),
    }
}

/// The program part of a sign-in command line: the quoted first part, or its first word.
fn program_of(command_line: &str) -> Option<&str> {
    let line = command_line.trim_start();
    let program = match line.strip_prefix('"') {
        Some(rest) => rest.split('"').next(),
        None => line.split_whitespace().next(),
    };
    program.filter(|p| !p.is_empty())
}

/// Whether a sign-in command line starts a program inside `root`.
///
/// The program is the quoted first part of the line, or its first word; both paths are
/// compared after resolving `.` and `..` and without regard to case, so
/// `<root>\current\..\..\other\x.exe` is not inside.
pub fn points_into(command_line: &str, root: &Path) -> bool {
    let (Some(program), Some(root)) = (
        program_of(command_line).and_then(normalize),
        normalize(&root.to_string_lossy()),
    ) else {
        return false;
    };
    program.len() > root.len()
        && program.starts_with(&root)
        && program[root.len()..].starts_with('\\')
}

/// `path` with `/` as `\`, `.` and `..` resolved lexically and in lower case; `None` for a
/// path that is not absolute (`C:\…` or `\\server\share\…`) or climbs above its root.
fn normalize(path: &str) -> Option<String> {
    let path = path.trim().replace('/', "\\").to_lowercase();
    let (prefix, rest) = if let Some(unc) = path.strip_prefix("\\\\") {
        let mut parts = unc.splitn(3, '\\');
        let server = parts.next().filter(|p| !p.is_empty())?;
        let share = parts.next().filter(|p| !p.is_empty())?;
        (
            format!("\\\\{server}\\{share}"),
            parts.next().unwrap_or_default().to_owned(),
        )
    } else {
        let bytes = path.as_bytes();
        if bytes.len() < 3
            || !bytes[0].is_ascii_alphabetic()
            || bytes[1] != b':'
            || bytes[2] != b'\\'
        {
            return None;
        }
        (path[..2].to_owned(), path[3..].to_owned())
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    let mut out = prefix;
    for part in parts {
        out.push('\\');
        out.push_str(part);
    }
    Some(out)
}

/// Validates a value name and encodes it for the registry.
fn value_name_wide(value_name: &str) -> Result<Vec<u16>, Error> {
    if value_name.is_empty() {
        return Err(Error::InvalidArgument {
            reason: "autostart value name is empty",
        });
    }
    wide(value_name)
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

    #[test]
    fn command_line_should_quote_program_with_spaces() {
        let line = command_line(Path::new(r"C:\Program Files\Navak\navak.exe"), &[]);

        assert_eq!(line, r#""C:\Program Files\Navak\navak.exe""#);
    }

    #[test]
    fn command_line_should_leave_simple_program_and_args_bare() {
        let line = command_line(Path::new(r"C:\Navak\navak.exe"), &["--background"]);

        assert_eq!(line, r"C:\Navak\navak.exe --background");
    }

    #[test]
    fn command_line_should_escape_args_by_argv_rules() {
        let line = command_line(
            Path::new(r"C:\s.exe"),
            &["a b", "", r#"say "hi""#, r"C:\dir with space\"],
        );

        assert_eq!(
            line,
            r#"C:\s.exe "a b" "" "say \"hi\"" "C:\dir with space\\""#
        );
    }

    #[test]
    fn enable_should_reject_empty_value_name() {
        let result = enable("", "x.exe");

        assert!(matches!(result, Err(Error::InvalidArgument { .. })));
    }

    #[test]
    fn disable_should_reject_value_name_with_nul() {
        let result = disable("a\0b");

        assert!(matches!(result, Err(Error::InvalidArgument { .. })));
    }

    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;

    /// Sign-in entries in a map: no test here touches the user's registry.
    #[derive(Default)]
    struct Memory {
        entries: RefCell<HashMap<String, String>>,
        writes: RefCell<usize>,
        refuse_writes: bool,
    }

    impl Memory {
        fn with(value: &str, line: &str) -> Self {
            let memory = Self::default();
            memory
                .entries
                .borrow_mut()
                .insert(value.to_owned(), line.to_owned());
            memory
        }

        fn entry(&self, value: &str) -> Option<String> {
            self.entries.borrow().get(value).cloned()
        }
    }

    impl SignInStore for Memory {
        fn get(&self, value_name: &str) -> Result<Option<String>, Error> {
            Ok(self.entry(value_name))
        }

        fn set(&self, value_name: &str, command_line: &str) -> Result<(), Error> {
            if self.refuse_writes {
                return Err(Error::InvalidArgument { reason: "refused" });
            }
            *self.writes.borrow_mut() += 1;
            self.entries
                .borrow_mut()
                .insert(value_name.to_owned(), command_line.to_owned());
            Ok(())
        }

        fn remove(&self, value_name: &str) -> Result<(), Error> {
            if self.refuse_writes {
                return Err(Error::InvalidArgument { reason: "refused" });
            }
            *self.writes.borrow_mut() += 1;
            self.entries.borrow_mut().remove(value_name);
            Ok(())
        }
    }

    const VALUE: &str = "Navak";

    /// An install root, its engine and a settings folder, all in a throwaway folder.
    struct Install {
        _dir: tempfile::TempDir,
        root: PathBuf,
        engine: PathBuf,
        config: PathBuf,
    }

    fn install() -> Install {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = dir.path().join("Navak.Desktop");
        let engine = root.join("current").join("navak-engine.exe");
        std::fs::create_dir_all(root.join("current")).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&engine, b"fixture").unwrap_or_else(|e| panic!("{e}"));
        let config = dir.path().join("Roaming").join("Navak");
        Install {
            _dir: dir,
            root,
            engine,
            config,
        }
    }

    #[test]
    fn a_fresh_install_repairs_a_missing_engine_inside_its_own_root() {
        let at = install();
        let removed = at.root.join("app-older").join("navak-engine.exe");
        let old = command_line(&removed, ENGINE_ARGS);
        let store = Memory::with(VALUE, &old);
        let expected = command_line(&at.engine, ENGINE_ARGS);

        let first = apply_install_default(&store, VALUE, &at.engine, &at.root, None)
            .unwrap_or_else(|e| panic!("{e}"));
        let second = apply_install_default(&store, VALUE, &at.engine, &at.root, None)
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(first, InstallOutcome::Registered(expected.clone()));
        assert_eq!(second, InstallOutcome::AlreadyOn);
        assert_eq!(store.entry(VALUE), Some(expected));
        assert_eq!(*store.writes.borrow(), 1);
    }

    #[test]
    fn a_missing_new_engine_does_not_replace_a_sign_in_entry() {
        let at = install();
        std::fs::remove_file(&at.engine).unwrap_or_else(|e| panic!("{e}"));
        let old = command_line(
            &at.root.join("previous").join("navak-engine.exe"),
            ENGINE_ARGS,
        );
        let store = Memory::with(VALUE, &old);

        assert!(apply_install_default(&store, VALUE, &at.engine, &at.root, None).is_err());
        assert_eq!((store.entry(VALUE), *store.writes.borrow()), (Some(old), 0));
    }

    #[test]
    fn a_fresh_install_should_register_the_engine_by_default() {
        let at = install();
        let store = Memory::default();

        let outcome = apply_install_default(&store, VALUE, &at.engine, &at.root, None)
            .unwrap_or_else(|e| panic!("{e}"));

        let line = command_line(&at.engine, ENGINE_ARGS);
        assert_eq!(outcome, InstallOutcome::Registered(line.clone()));
        assert_eq!(store.entry(VALUE), Some(line));
    }

    #[test]
    fn a_fresh_install_should_follow_a_choice_to_keep_it_on() {
        let at = install();
        let store = Memory::default();

        let outcome = apply_install_default(&store, VALUE, &at.engine, &at.root, Some(Choice::On))
            .unwrap_or_else(|e| panic!("{e}"));

        assert!(
            matches!(outcome, InstallOutcome::Registered(_)),
            "{outcome:?}"
        );
    }

    #[test]
    fn an_install_after_the_user_turned_it_off_should_leave_it_off() {
        let at = install();
        let store = Memory::default();
        turn_off_by_user(&store, VALUE, Some(&at.config)).unwrap_or_else(|e| panic!("{e}"));
        let writes = *store.writes.borrow();

        let outcome =
            apply_install_default(&store, VALUE, &at.engine, &at.root, read_choice(&at.config))
                .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(outcome, InstallOutcome::LeftOffAsChosen);
        assert_eq!(store.entry(VALUE), None);
        assert_eq!(
            *store.writes.borrow(),
            writes,
            "the install wrote the store"
        );
    }

    #[test]
    fn an_install_should_not_rewrite_an_entry_of_this_installation() {
        let at = install();
        let line = format!("\"{}\" --detach --custom", at.engine.display());
        let store = Memory::with(VALUE, &line);

        let outcome = apply_install_default(&store, VALUE, &at.engine, &at.root, None)
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            (outcome, store.entry(VALUE), *store.writes.borrow()),
            (InstallOutcome::AlreadyOn, Some(line), 0)
        );
    }

    #[test]
    fn an_install_should_keep_an_entry_of_another_existing_copy() {
        let at = install();
        let other = at._dir.path().join("build").join("navak-engine.exe");
        std::fs::create_dir_all(other.parent().unwrap_or(&at.root))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&other, b"").unwrap_or_else(|e| panic!("{e}"));
        let line = command_line(&other, ENGINE_ARGS);
        let store = Memory::with(VALUE, &line);

        let outcome = apply_install_default(&store, VALUE, &at.engine, &at.root, None)
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            (outcome, store.entry(VALUE)),
            (InstallOutcome::KeptOtherCopy, Some(line))
        );
    }

    #[test]
    fn an_install_should_replace_an_entry_whose_program_is_gone() {
        let at = install();
        let gone = at._dir.path().join("old").join("navak-engine.exe");
        let store = Memory::with(VALUE, &command_line(&gone, ENGINE_ARGS));

        let outcome = apply_install_default(&store, VALUE, &at.engine, &at.root, None)
            .unwrap_or_else(|e| panic!("{e}"));

        let line = command_line(&at.engine, ENGINE_ARGS);
        assert_eq!(
            (outcome, store.entry(VALUE)),
            (InstallOutcome::Registered(line.clone()), Some(line))
        );
    }

    #[test]
    fn an_install_should_report_a_store_that_refuses_the_write() {
        let at = install();
        let store = Memory {
            refuse_writes: true,
            ..Memory::default()
        };

        let result = apply_install_default(&store, VALUE, &at.engine, &at.root, None);

        assert!(result.is_err(), "{result:?}");
    }

    #[test]
    fn turning_it_off_should_remove_the_entry_and_remember_the_choice() {
        let at = install();
        let store = Memory::default();
        turn_on_by_user(&store, VALUE, &at.engine, Some(&at.config))
            .unwrap_or_else(|e| panic!("{e}"));
        let on = (store.entry(VALUE).is_some(), read_choice(&at.config));

        turn_off_by_user(&store, VALUE, Some(&at.config)).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(on, (true, Some(Choice::On)));
        assert_eq!(
            (store.entry(VALUE), read_choice(&at.config)),
            (None, Some(Choice::Off))
        );
    }

    #[test]
    fn turning_it_on_should_register_the_detached_engine() {
        let at = install();
        let store = Memory::default();

        let line =
            turn_on_by_user(&store, VALUE, &at.engine, None).unwrap_or_else(|e| panic!("{e}"));

        assert!(line.ends_with(" --detach"), "{line}");
        assert_eq!(store.entry(VALUE), Some(line));
    }

    #[test]
    fn a_refused_change_should_record_no_choice() {
        let at = install();
        let store = Memory {
            refuse_writes: true,
            ..Memory::default()
        };

        let result = turn_off_by_user(&store, VALUE, Some(&at.config));

        assert!(matches!(result, Err(ChoiceError::Entry(_))), "{result:?}");
        assert_eq!(read_choice(&at.config), None);
    }

    #[test]
    fn a_choice_file_with_anything_else_should_count_as_no_choice() {
        let at = install();
        std::fs::create_dir_all(&at.config).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(at.config.join(CHOICE_FILE), "maybe").unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(read_choice(&at.config), None);
        assert_eq!(read_choice(&at.root), None);
    }

    #[test]
    fn uninstall_should_remove_only_an_entry_of_this_installation_and_keep_the_choice() {
        let at = install();
        let store = Memory::default();
        turn_on_by_user(&store, VALUE, &at.engine, Some(&at.config))
            .unwrap_or_else(|e| panic!("{e}"));

        let removed = remove_if_inside(&store, VALUE, &at.root).unwrap_or_else(|e| panic!("{e}"));
        let again = remove_if_inside(&store, VALUE, &at.root).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            (removed, again, store.entry(VALUE)),
            (UninstallOutcome::Removed, UninstallOutcome::NoEntry, None)
        );
        assert_eq!(read_choice(&at.config), Some(Choice::On));
    }

    #[test]
    fn uninstall_should_keep_an_entry_of_another_copy() {
        let at = install();
        let line = r"C:\Projects\navak\target\release\navak-engine.exe --detach";
        let store = Memory::with(VALUE, line);

        let outcome = remove_if_inside(&store, VALUE, &at.root).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            (outcome, store.entry(VALUE)),
            (UninstallOutcome::KeptOtherCopy, Some(line.to_owned()))
        );
    }

    /// Install, the user turns it off, update (no call), uninstall, install again: off
    /// all the way. And the same without the user's choice: on after each installation.
    #[test]
    fn the_user_choice_should_survive_update_and_reinstall() {
        let at = install();
        let store = Memory::default();
        let fresh = |store: &Memory| {
            apply_install_default(store, VALUE, &at.engine, &at.root, read_choice(&at.config))
                .unwrap_or_else(|e| panic!("{e}"))
        };

        let first = fresh(&store);
        turn_off_by_user(&store, VALUE, Some(&at.config)).unwrap_or_else(|e| panic!("{e}"));
        let after_update = store.entry(VALUE);
        remove_if_inside(&store, VALUE, &at.root).unwrap_or_else(|e| panic!("{e}"));
        let reinstalled = fresh(&store);

        assert!(matches!(first, InstallOutcome::Registered(_)), "{first:?}");
        assert_eq!(after_update, None);
        assert_eq!(reinstalled, InstallOutcome::LeftOffAsChosen);
        assert_eq!(store.entry(VALUE), None);
    }

    #[test]
    fn autostart_is_ours_only_inside_the_root() {
        let root = Path::new(r"C:\Users\u\AppData\Local\Navak.Desktop");
        assert!(points_into(
            r#""C:\Users\u\AppData\Local\Navak.Desktop\current\navak-engine.exe" --detach"#,
            root
        ));
        assert!(points_into(
            r"c:\users\u\appdata\local\navak.desktop\current\navak-engine.exe --detach",
            root
        ));
        assert!(!points_into(
            r"C:\Projects\navak\target\release\navak-engine.exe --detach",
            root
        ));
        // A sibling folder whose name starts the same is not inside.
        assert!(!points_into(
            r"C:\Users\u\AppData\Local\Navak.Desktop2\navak-engine.exe",
            root
        ));
        // A path that starts inside and climbs out is not inside.
        assert!(!points_into(
            r#""C:\Users\u\AppData\Local\Navak.Desktop\current\..\..\other\x.exe" --detach"#,
            root
        ));
        assert!(!points_into(
            r"C:\Users\u\AppData\Local\Navak.Desktop\..\Navak.Desktop2\x.exe",
            root
        ));
        // `..` that stays inside, and forward slashes, still count.
        assert!(points_into(
            r#""C:/Users/u/AppData/Local/Navak.Desktop/current/../current/navak-engine.exe""#,
            root
        ));
        assert!(!points_into("navak-engine.exe --detach", root));
        assert!(!points_into("", root));
    }
}

//! What the window does when the installer calls it instead of opening it.
//!
//! The installer (Velopack) runs the main executable with `--veloapp-install <version>`
//! after unpacking, `--veloapp-obsolete <version>` on the old version before an update
//! replaces it, `--veloapp-updated <version>` on the new one afterwards, and
//! `--veloapp-uninstall <version>` before removing everything. Each call must finish within
//! 15 s (update) or 30 s (install, uninstall), show nothing and exit; the installer kills
//! whatever still runs from the install folder right after. So [`run_from_args`] runs
//! before anything else in `main`, does a few quick steps and returns the exit code.
//!
//! Steps act only on an installed layout: the executable in `<root>\current` with
//! `Update.exe` in `<root>`. Run from a build folder, a hook changes nothing, so trying a
//! hook on a development machine cannot touch its `PATH` or stop its engine.
//!
//! User data lives outside the install folder (`%LOCALAPPDATA%\Navak`, `%APPDATA%\Navak`)
//! and no hook writes or deletes anything there: uninstalling leaves the database, history,
//! settings (including the user's autostart choice) and the secrets in the Windows credential
//! store in place, and a later installation picks them up.
//!
//! A fresh installation starts the engine at sign-in by default; an update does not touch
//! that entry, and uninstalling removes it (see [`plan`]).
//!
//! With `NAVAK_HOOK_LOG=<file>` every step is appended to that file, for the installer's
//! smoke test; the hook has no console to print to. The log names steps, outcomes, times
//! and exit codes only: no path of the user's profile and nothing the console client
//! printed (its output can carry session ids).
//!
//! The `PATH` entry is removed on uninstall only if this installation added it: the
//! install hook leaves a mark ([`PATH_MARK`]) in the install root when it did, with what
//! it found, so the removal puts the value back as it was.

use std::ffi::OsString;
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};

/// Environment variable naming a file the hooks append their steps to.
pub const HOOK_LOG_ENV: &str = "NAVAK_HOOK_LOG";
/// Overrides the sign-in value name, as `navak engine autostart` does.
const AUTOSTART_VALUE_ENV: &str = "NAVAK_AUTOSTART_VALUE";
/// The sign-in value `navak engine autostart on` writes under `HKCU\…\Run`.
const AUTOSTART_VALUE: &str = "Navak";
/// The engine the sign-in entry starts, next to the window in `current`.
const ENGINE_EXE: &str = "navak-engine.exe";
/// Where the engine registers its toast identity (`navak_notify::REGISTRATION_KEY`).
pub const TOAST_REGISTRATION_KEY: &str = r"Software\Classes\AppUserModelId\Navak.Engine";

/// The mark of a `PATH` entry this installation added, in the install root. Velopack keeps
/// the root across updates and deletes it after the uninstall hook.
pub const PATH_MARK: &str = "path-entry-added";

/// Time the old engine gets to save and exit before an update: the whole hook has 15 s.
const PREPARE_DEADLINE: Duration = Duration::from_secs(12);
/// Seconds a running turn may go on during that time.
const PREPARE_TURN_WAIT: &str = "5";
/// Time the engine gets to stop before uninstall: the hook has 30 s.
const STOP_DEADLINE: Duration = Duration::from_secs(20);

/// One of the installer's calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    /// After unpacking a fresh installation.
    Install,
    /// On the old version, before an update replaces it.
    Obsolete,
    /// On the new version, after an update.
    Updated,
    /// Before the installation is removed.
    Uninstall,
}

impl Hook {
    /// The hook named by the first command-line argument, if it is one.
    pub fn from_arg(arg: &OsString) -> Option<Self> {
        match arg.to_str()? {
            "--veloapp-install" => Some(Self::Install),
            "--veloapp-obsolete" => Some(Self::Obsolete),
            "--veloapp-updated" => Some(Self::Updated),
            "--veloapp-uninstall" => Some(Self::Uninstall),
            _ => None,
        }
    }
}

pub use crate::install_layout::Layout;

/// One thing a hook does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Put the folder on the user's `PATH`, so a new terminal finds `navak`.
    AddToPath(PathBuf),
    /// Take the folder off the user's `PATH`.
    RemoveFromPath(PathBuf),
    /// `navak engine prepare-update`: sessions sleep, the queue is saved, the engine exits.
    PrepareEngineForUpdate,
    /// `navak engine stop`.
    StopEngine,
    /// Start the engine of this installation at sign-in, unless the user turned that off
    /// before: the default of a fresh installation. The install root.
    AutostartOnByDefault(PathBuf),
    /// Remove the sign-in entry if it starts an engine from this installation.
    AutostartOffIfInside(PathBuf),
    /// Remove the engine's toast identity from the user's registry.
    ForgetToastIdentity,
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // Folder names only: the full paths name the user's profile.
            Self::AddToPath(dir) => write!(f, "add {} to the user PATH", leaf(dir)),
            Self::RemoveFromPath(dir) => write!(f, "remove {} from the user PATH", leaf(dir)),
            Self::PrepareEngineForUpdate => f.write_str("navak engine prepare-update"),
            Self::StopEngine => f.write_str("navak engine stop"),
            Self::AutostartOnByDefault(_) => {
                f.write_str("autostart on unless the user turned it off")
            }
            Self::AutostartOffIfInside(_) => {
                f.write_str("autostart off if it points into the installation")
            }
            Self::ForgetToastIdentity => write!(f, "delete HKCU\\{TOAST_REGISTRATION_KEY}"),
        }
    }
}

/// The last component of `path`, for the log.
fn leaf(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// What `hook` does in `layout`; nothing outside an installed layout.
///
/// The engine is not started by any hook: the installer kills every process running from
/// the install folder right after each hook, and the window starts the engine itself.
/// Starting at sign-in is on by default: only a fresh installation registers it, and only
/// when the user has not turned it off before. An update leaves it as the user set it (the
/// folder stays, so the entry stays valid). The tray icon needs no step: `tray.enabled` is on
/// unless the user's `config.toml` says otherwise, and no hook writes that file.
pub fn plan(hook: Hook, layout: Option<&Layout>) -> Vec<Step> {
    let Some(layout) = layout else {
        return Vec::new();
    };
    match hook {
        Hook::Install => vec![
            Step::AddToPath(layout.bin_dir.clone()),
            Step::AutostartOnByDefault(layout.root.clone()),
        ],
        Hook::Updated => vec![Step::AddToPath(layout.bin_dir.clone())],
        Hook::Obsolete => vec![Step::PrepareEngineForUpdate],
        // Velopack kills the processes of the install folder before this hook, so the stop
        // finds an engine only when one runs from elsewhere; it is there for that case and
        // for installers that call the hook first.
        Hook::Uninstall => vec![
            Step::StopEngine,
            Step::AutostartOffIfInside(layout.root.clone()),
            Step::RemoveFromPath(layout.bin_dir.clone()),
            Step::ForgetToastIdentity,
        ],
    }
}

/// Runs the installer hook named on the command line, if any, and returns its exit code.
///
/// `None` means the window was started normally and `main` goes on. Call it first thing.
pub fn run_from_args() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    let hook = Hook::from_arg(&args.next()?)?;
    // A version is digits, letters, `.`, `+` and `-`; anything else is left out of the log.
    let version: String = args
        .next()
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
        .take(64)
        .collect();
    let log = HookLog::from_env();
    let exe = std::env::current_exe().ok();
    let layout = exe.as_deref().and_then(Layout::detect);
    log.line(&format!(
        "{hook:?} {version}: exe {}, installed layout: {}",
        exe.as_deref().map(leaf).unwrap_or_default(),
        layout.is_some()
    ));
    let mut failed = false;
    for step in plan(hook, layout.as_ref()) {
        let started = Instant::now();
        let outcome = run_step(&step, layout.as_ref());
        let ms = started.elapsed().as_millis();
        match outcome {
            Ok(note) => log.line(&format!("ok   {step} ({ms} ms){note}")),
            Err(error) => {
                failed = true;
                log.line(&format!("FAIL {step} ({ms} ms): {error}"));
            }
        }
    }
    log.line(&format!("{hook:?} done, failed: {failed}"));
    Some(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn run_step(step: &Step, layout: Option<&Layout>) -> Result<String, String> {
    match step {
        Step::AddToPath(dir) => {
            let root = layout
                .map(|l| l.root.as_path())
                .ok_or("not an installed layout")?;
            let changed = add_path(root, dir, navak_win::user_env::USER_ENVIRONMENT_KEY)?;
            let told = changed && navak_win::user_env::broadcast_environment_change();
            Ok(format!(": changed {changed}, broadcast {told}"))
        }
        Step::RemoveFromPath(dir) => {
            let root = layout
                .map(|l| l.root.as_path())
                .ok_or("not an installed layout")?;
            let changed = remove_path(root, dir, navak_win::user_env::USER_ENVIRONMENT_KEY)?;
            let told = changed && navak_win::user_env::broadcast_environment_change();
            Ok(format!(": changed {changed}, broadcast {told}"))
        }
        Step::PrepareEngineForUpdate => {
            let first = run_client(
                layout,
                &["engine", "prepare-update", "--turn-wait", PREPARE_TURN_WAIT],
                PREPARE_DEADLINE,
            );
            match first {
                Ok(out) => Ok(out),
                // An engine older than protocol 1.14 does not know the method; a plain stop
                // still saves everything, if there is time left for it.
                Err(error) => run_client(layout, &["engine", "stop"], Duration::from_secs(2))
                    .map(|out| format!(": prepare-update failed ({error}), stop{out}")),
            }
        }
        Step::StopEngine => run_client(layout, &["engine", "stop"], STOP_DEADLINE),
        Step::AutostartOnByDefault(root) => {
            let layout = layout.ok_or("not an installed layout")?;
            autostart_on_by_default(
                &navak_win::autostart::RunKey,
                &autostart_value(),
                &layout.bin_dir.join(ENGINE_EXE),
                root,
                choice_dir().as_deref(),
            )
        }
        Step::AutostartOffIfInside(root) => {
            autostart_off_if_inside(&navak_win::autostart::RunKey, &autostart_value(), root)
        }
        Step::ForgetToastIdentity => {
            navak_win::user_env::delete_user_key_tree(TOAST_REGISTRATION_KEY)
                .map(|existed| format!(": existed {existed}"))
                .map_err(|e| e.to_string())
        }
    }
}

/// The `Path` value under `HKEY_CURRENT_USER\<key>`.
const PATH_VALUE: &str = "Path";

/// Adds `dir` to the `PATH` value under `key` and, when this call added it, leaves the mark
/// in `root` with what it found. An entry that was there already stays the user's.
fn add_path(root: &Path, dir: &Path, key: &str) -> Result<bool, String> {
    let added =
        navak_win::user_env::add_to_path_value(key, PATH_VALUE, dir).map_err(|e| e.to_string())?;
    let Some(added) = added else {
        return Ok(false);
    };
    let mark = if added.value_existed {
        "value-existed"
    } else {
        "value-created"
    };
    std::fs::write(root.join(PATH_MARK), mark)
        .map_err(|e| format!("writing the PATH mark: {:?}", e.kind()))?;
    Ok(true)
}

/// Removes `dir` from the `PATH` value under `key` only when the mark in `root` says this
/// installation added it, and the mark with it.
fn remove_path(root: &Path, dir: &Path, key: &str) -> Result<bool, String> {
    let mark_path = root.join(PATH_MARK);
    let mark = match std::fs::read_to_string(&mark_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("reading the PATH mark: {:?}", error.kind())),
    };
    let added = navak_win::user_env::PathAdded {
        // Anything but "created" keeps the value: deleting what the user had is worse.
        value_existed: mark.trim() != "value-created",
    };
    let changed = navak_win::user_env::remove_from_path_value(key, PATH_VALUE, dir, added)
        .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&mark_path);
    Ok(changed)
}

/// The sign-in value name: `NAVAK_AUTOSTART_VALUE`, else the real one.
pub(crate) fn autostart_value() -> String {
    std::env::var(AUTOSTART_VALUE_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| AUTOSTART_VALUE.to_owned())
}

/// The user's settings folder, where the autostart choice is kept; `None` without a profile.
pub(crate) fn choice_dir() -> Option<PathBuf> {
    navak_core::paths::Paths::from_env()
        .ok()
        .map(|paths| paths.config_dir().to_path_buf())
}

/// The fresh-install default, through `store`. The log names the outcome and the value
/// name, never the command line: it holds the user's profile path.
fn autostart_on_by_default(
    store: &impl navak_win::autostart::SignInStore,
    value: &str,
    engine: &Path,
    root: &Path,
    choice_dir: Option<&Path>,
) -> Result<String, String> {
    use navak_win::autostart::InstallOutcome;
    let Some(dir) = choice_dir else {
        return Ok(": settings folder unavailable, kept the sign-in entry".into());
    };
    let choice = match navak_win::autostart::try_read_choice(dir) {
        Ok(choice) => choice,
        Err(error) => {
            return Ok(format!(
                ": settings read failed ({}), kept the sign-in entry",
                error.kind()
            ));
        }
    };
    let outcome = navak_win::autostart::apply_install_default(store, value, engine, root, choice)
        .map_err(|e| e.to_string())?;
    Ok(match outcome {
        InstallOutcome::Registered(_) => format!(": registered {value:?}"),
        InstallOutcome::AlreadyOn => format!(": {value:?} already starts this installation"),
        InstallOutcome::LeftOffAsChosen => {
            format!(": the user turned {value:?} off before, left off")
        }
        InstallOutcome::KeptOtherCopy => format!(": {value:?} starts another copy, kept"),
    })
}

fn autostart_off_if_inside(
    store: &impl navak_win::autostart::SignInStore,
    value: &str,
    root: &Path,
) -> Result<String, String> {
    use navak_win::autostart::UninstallOutcome;
    match navak_win::autostart::remove_if_inside(store, value, root).map_err(|e| e.to_string())? {
        UninstallOutcome::Removed => Ok(format!(": removed {value:?}")),
        UninstallOutcome::KeptOtherCopy => Ok(format!(": {value:?} starts another copy, kept")),
        UninstallOutcome::NoEntry => Ok(": no entry".to_owned()),
    }
}

/// Runs the console client next to this executable with `args`, waiting at most `deadline`.
/// Returns a summary on exit code 0 ([`client_summary`]), never the output itself.
fn run_client(
    layout: Option<&Layout>,
    args: &[&str],
    deadline: Duration,
) -> Result<String, String> {
    let layout = layout.ok_or("not an installed layout")?;
    let program = layout.bin_dir.join("navak.exe");
    let mut child = navak_win::spawn::command(&program)
        .args(args)
        // Never start an engine to answer: a hook only stops one that runs.
        .arg("--no-autostart")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("starting navak.exe: {:?}", e.kind()))?;
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("waiting for navak.exe: {e}")),
        }
    };
    let collect = |h: Option<std::thread::JoinHandle<String>>| {
        h.and_then(|h| h.join().ok()).unwrap_or_default()
    };
    let text = format!("{}{}", collect(stdout), collect(stderr));
    client_summary(status.map(|s| s.code()), &text, deadline)
}

/// What the log says of a console client run: its exit and, for `prepare-update`, whether
/// the engine said it can be replaced. Never the output itself: it names sessions and paths.
fn client_summary(
    exit: Option<Option<i32>>,
    output: &str,
    deadline: Duration,
) -> Result<String, String> {
    let ready = output.contains("can be replaced now");
    match exit {
        Some(Some(0)) => Ok(format!(": exit 0, ready for replacement: {ready}")),
        Some(code) => Err(format!("exit {code:?}")),
        None => Err(format!("no exit within {deadline:?}, killed")),
    }
}

fn drain(mut pipe: impl std::io::Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Lines appended to the file in `NAVAK_HOOK_LOG`; nothing when it is not set.
struct HookLog(Option<PathBuf>);

impl HookLog {
    fn from_env() -> Self {
        Self(
            std::env::var_os(HOOK_LOG_ENV)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        )
    }

    fn line(&self, text: &str) {
        let Some(path) = &self.0 else { return };
        let since_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default();
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "[{since_epoch}] pid {} {text}", std::process::id());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(dir: &Path) -> Layout {
        let root = dir.join("Navak.Desktop");
        let bin_dir = root.join("current");
        std::fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(root.join("Update.exe"), b"").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(bin_dir.join(ENGINE_EXE), b"fixture").unwrap_or_else(|e| panic!("{e}"));
        Layout { bin_dir, root }
    }

    #[test]
    fn hook_arguments_are_recognised() {
        let hook = |s: &str| Hook::from_arg(&OsString::from(s));
        assert_eq!(hook("--veloapp-install"), Some(Hook::Install));
        assert_eq!(hook("--veloapp-obsolete"), Some(Hook::Obsolete));
        assert_eq!(hook("--veloapp-updated"), Some(Hook::Updated));
        assert_eq!(hook("--veloapp-uninstall"), Some(Hook::Uninstall));
        assert_eq!(hook("--theme=dark"), None);
        assert_eq!(hook("--veloapp-firstrun"), None);
    }

    #[test]
    fn layout_needs_current_and_the_updater() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(dir.path());

        assert_eq!(
            Layout::detect(&layout.bin_dir.join("navak-app.exe")),
            Some(layout.clone())
        );
        let build = dir.path().join("target").join("release");
        std::fs::create_dir_all(&build).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Layout::detect(&build.join("navak-app.exe")), None);
        std::fs::remove_file(layout.root.join("Update.exe")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Layout::detect(&layout.bin_dir.join("navak-app.exe")), None);
    }

    #[test]
    fn outside_an_installation_no_hook_does_anything() {
        for hook in [
            Hook::Install,
            Hook::Obsolete,
            Hook::Updated,
            Hook::Uninstall,
        ] {
            assert!(plan(hook, None).is_empty(), "{hook:?}");
        }
    }

    #[test]
    fn hooks_plan_their_steps() {
        let layout = Layout {
            bin_dir: PathBuf::from(r"C:\Users\u\AppData\Local\Navak.Desktop\current"),
            root: PathBuf::from(r"C:\Users\u\AppData\Local\Navak.Desktop"),
        };
        assert_eq!(
            plan(Hook::Install, Some(&layout)),
            vec![
                Step::AddToPath(layout.bin_dir.clone()),
                Step::AutostartOnByDefault(layout.root.clone()),
            ]
        );
        assert_eq!(
            plan(Hook::Updated, Some(&layout)),
            vec![Step::AddToPath(layout.bin_dir.clone())]
        );
        assert_eq!(
            plan(Hook::Obsolete, Some(&layout)),
            vec![Step::PrepareEngineForUpdate]
        );
        assert_eq!(
            plan(Hook::Uninstall, Some(&layout)),
            vec![
                Step::StopEngine,
                Step::AutostartOffIfInside(layout.root.clone()),
                Step::RemoveFromPath(layout.bin_dir.clone()),
                Step::ForgetToastIdentity,
            ]
        );
    }

    /// A throwaway key under `HKCU\Software`, deleted when the test ends.
    struct ScratchKey(String);

    impl ScratchKey {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            Self(format!(
                r"Software\NavakHookTest-{tag}-{}-{nanos}",
                std::process::id()
            ))
        }

        fn path(&self) -> Option<(String, u32)> {
            navak_win::user_env::read_string_value(&self.0, PATH_VALUE)
                .unwrap_or_else(|e| panic!("{e}"))
        }
    }

    impl Drop for ScratchKey {
        fn drop(&mut self) {
            let _ = navak_win::user_env::delete_user_key_tree(&self.0);
        }
    }

    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    #[test]
    fn a_path_entry_the_user_had_before_stays_after_uninstall() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(dir.path());
        let key = ScratchKey::new("had");
        let before = layout.bin_dir.display().to_string();
        navak_win::user_env::write_string_value(&key.0, PATH_VALUE, &before, REG_SZ)
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(add_path(&layout.root, &layout.bin_dir, &key.0), Ok(false));
        assert!(!layout.root.join(PATH_MARK).exists());
        assert_eq!(
            remove_path(&layout.root, &layout.bin_dir, &key.0),
            Ok(false)
        );

        assert_eq!(key.path(), Some((before, REG_SZ)));
    }

    #[test]
    fn a_path_entry_this_installation_added_goes_and_the_value_is_as_it_was() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(dir.path());
        let key = ScratchKey::new("ours");
        navak_win::user_env::write_string_value(&key.0, PATH_VALUE, r"%USERPROFILE%\bin", REG_SZ)
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(add_path(&layout.root, &layout.bin_dir, &key.0), Ok(true));
        // An update runs the install step again: the entry is there, the mark stays.
        assert_eq!(add_path(&layout.root, &layout.bin_dir, &key.0), Ok(false));
        assert!(layout.root.join(PATH_MARK).is_file());
        assert_eq!(remove_path(&layout.root, &layout.bin_dir, &key.0), Ok(true));

        assert_eq!(key.path(), Some((r"%USERPROFILE%\bin".to_owned(), REG_SZ)));
        assert!(!layout.root.join(PATH_MARK).exists());
    }

    #[test]
    fn a_path_value_this_installation_created_is_deleted_again() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(dir.path());
        let key = ScratchKey::new("created");

        assert_eq!(add_path(&layout.root, &layout.bin_dir, &key.0), Ok(true));
        assert_eq!(key.path().map(|(_, kind)| kind), Some(REG_EXPAND_SZ));
        assert_eq!(remove_path(&layout.root, &layout.bin_dir, &key.0), Ok(true));
        assert_eq!(key.path(), None);
    }

    #[test]
    fn the_hook_log_names_no_profile_path_and_no_client_output() {
        let output = "the engine saved everything and is exiting\n\
            turns stopped when the wait ran out: 0193a5f2-7c1e-7d2b-9e44-1f6c2a9b0d17\n\
            log: C:\\Users\\Тест\\AppData\\Local\\Navak\\logs\n\
            Navak engine stopped; it can be replaced now\n";
        let ok = client_summary(Some(Some(0)), output, PREPARE_DEADLINE)
            .unwrap_or_else(|e| panic!("{e}"));
        let failed = client_summary(Some(Some(3)), output, PREPARE_DEADLINE).unwrap_err();
        let killed = client_summary(None, output, PREPARE_DEADLINE).unwrap_err();
        assert!(ok.contains("ready for replacement: true"), "{ok}");
        for line in [&ok, &failed, &killed] {
            assert!(!line.contains("0193a5f2"), "{line}");
            assert!(!line.contains(r"C:\Users"), "{line}");
            assert!(!line.contains("Тест"), "{line}");
        }

        let layout = Layout {
            bin_dir: PathBuf::from(r"C:\Users\Тест\AppData\Local\Navak.Desktop\current"),
            root: PathBuf::from(r"C:\Users\Тест\AppData\Local\Navak.Desktop"),
        };
        for hook in [
            Hook::Install,
            Hook::Obsolete,
            Hook::Updated,
            Hook::Uninstall,
        ] {
            for step in plan(hook, Some(&layout)) {
                let text = step.to_string();
                assert!(!text.contains("Users") && !text.contains("Тест"), "{text}");
            }
        }
    }

    #[test]
    fn prepare_turn_wait_matches_the_confirmation() {
        assert_eq!(
            PREPARE_TURN_WAIT,
            crate::update::census::TURN_WAIT_SECS.to_string()
        );
    }

    /// Sign-in entries in a map, so the hook steps run without the user's registry.
    #[derive(Default)]
    struct Entries(std::cell::RefCell<std::collections::HashMap<String, String>>);

    impl navak_win::autostart::SignInStore for Entries {
        fn get(&self, value_name: &str) -> Result<Option<String>, navak_win::Error> {
            Ok(self.0.borrow().get(value_name).cloned())
        }

        fn set(&self, value_name: &str, command_line: &str) -> Result<(), navak_win::Error> {
            self.0
                .borrow_mut()
                .insert(value_name.to_owned(), command_line.to_owned());
            Ok(())
        }

        fn remove(&self, value_name: &str) -> Result<(), navak_win::Error> {
            self.0.borrow_mut().remove(value_name);
            Ok(())
        }
    }

    #[test]
    fn only_a_fresh_install_turns_autostart_on() {
        let layout = Layout {
            bin_dir: PathBuf::from(r"C:\Users\u\AppData\Local\Navak.Desktop\current"),
            root: PathBuf::from(r"C:\Users\u\AppData\Local\Navak.Desktop"),
        };
        let turns_on = |hook| {
            plan(hook, Some(&layout))
                .iter()
                .any(|step| matches!(step, Step::AutostartOnByDefault(_)))
        };

        assert_eq!(
            [
                turns_on(Hook::Install),
                turns_on(Hook::Obsolete),
                turns_on(Hook::Updated),
                turns_on(Hook::Uninstall),
            ],
            [true, false, false, false]
        );
    }

    #[test]
    fn install_registers_the_engine_and_uninstall_removes_it_but_keeps_the_settings() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(dir.path());
        let settings = dir.path().join("Roaming").join("Navak");
        let config = settings.join("config.toml");
        std::fs::create_dir_all(&settings).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&config, "schema_version = 8\n").unwrap_or_else(|e| panic!("{e}"));
        let store = Entries::default();
        let engine = layout.bin_dir.join(ENGINE_EXE);

        let installed_note =
            autostart_on_by_default(&store, "Navak", &engine, &layout.root, Some(&settings))
                .unwrap_or_else(|e| panic!("{e}"));
        let registered = store.0.borrow().get("Navak").cloned();
        let removed_note = autostart_off_if_inside(&store, "Navak", &layout.root)
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(installed_note, ": registered \"Navak\"");
        assert_eq!(
            registered,
            Some(navak_win::autostart::command_line(
                &engine,
                navak_win::autostart::ENGINE_ARGS
            ))
        );
        assert_eq!(removed_note, ": removed \"Navak\"");
        assert!(store.0.borrow().is_empty());
        assert_eq!(
            std::fs::read_to_string(&config).ok().as_deref(),
            Some("schema_version = 8\n")
        );
    }

    #[test]
    fn install_leaves_autostart_off_when_the_user_turned_it_off() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(dir.path());
        let settings = dir.path().join("Roaming").join("Navak");
        navak_win::autostart::record_choice(&settings, navak_win::autostart::Choice::Off)
            .unwrap_or_else(|e| panic!("{e}"));
        let store = Entries::default();

        let note = autostart_on_by_default(
            &store,
            "Navak",
            &layout.bin_dir.join(ENGINE_EXE),
            &layout.root,
            Some(&settings),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(note, ": the user turned \"Navak\" off before, left off");
        assert!(store.0.borrow().is_empty());
    }

    #[test]
    fn a_locked_off_choice_is_preserved_through_installation() {
        use navak_win::autostart::{CHOICE_FILE, Choice, record_choice};
        use std::os::windows::fs::OpenOptionsExt as _;

        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(dir.path());
        let settings = dir.path().join("settings");
        record_choice(&settings, Choice::Off).unwrap_or_else(|e| panic!("{e}"));
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(settings.join(CHOICE_FILE))
            .unwrap_or_else(|e| panic!("{e}"));
        let store = Entries::default();
        let install = || {
            autostart_on_by_default(
                &store,
                "Navak",
                &layout.bin_dir.join(ENGINE_EXE),
                &layout.root,
                Some(&settings),
            )
            .unwrap_or_else(|e| panic!("{e}"))
        };

        let note = install();
        assert!(
            store.0.borrow().is_empty(),
            "install registered a locked off choice"
        );
        assert!(!note.contains(&settings.to_string_lossy()[..]));
        drop(lock);
        assert!(install().contains("left off"));
        assert!(store.0.borrow().is_empty());
    }

    #[test]
    fn absent_settings_folders_use_the_fresh_install_default() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(tmp.path());
        let settings = tmp.path().join("new profile").join("settings");
        let store = Entries::default();
        autostart_on_by_default(
            &store,
            "Navak",
            &layout.bin_dir.join(ENGINE_EXE),
            &layout.root,
            Some(&settings),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(store.0.borrow().contains_key("Navak"));
        assert!(!settings.exists());
    }

    #[test]
    fn a_file_in_the_settings_path_keeps_the_existing_sign_in_entry() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(tmp.path());
        let settings = tmp.path().join("blocked");
        std::fs::write(&settings, "fixture").unwrap_or_else(|e| panic!("{e}"));
        let nested = settings.join("profile").join("settings");
        for dir in [&settings, &nested] {
            let entries = Entries::default();
            entries
                .0
                .borrow_mut()
                .insert("Navak".into(), "previous command".into());
            autostart_on_by_default(
                &entries,
                "Navak",
                &layout.bin_dir.join(ENGINE_EXE),
                &layout.root,
                Some(dir),
            )
            .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                entries.0.borrow().get("Navak").map(String::as_str),
                Some("previous command")
            );
        }
    }

    #[test]
    fn missing_profile_preserves_the_existing_startup_entry() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(dir.path());
        let store = Entries::default();
        store
            .0
            .borrow_mut()
            .insert("Navak".to_owned(), "previous command".to_owned());
        autostart_on_by_default(
            &store,
            "Navak",
            &layout.bin_dir.join(ENGINE_EXE),
            &layout.root,
            None,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            store.0.borrow().get("Navak").map(String::as_str),
            Some("previous command")
        );
    }

    #[test]
    fn the_autostart_log_names_no_profile_path() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let layout = installed(
            &dir.path()
                .join("Users")
                .join("Тест")
                .join("AppData")
                .join("Local"),
        );
        let store = Entries::default();
        let settings = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));

        let note = autostart_on_by_default(
            &store,
            "Navak",
            &layout.bin_dir.join(ENGINE_EXE),
            &layout.root,
            Some(settings.path()),
        )
        .unwrap_or_else(|e| panic!("{e}"));

        assert!(note.contains("registered"));
        assert!(!note.contains("Users") && !note.contains("Тест"), "{note}");
    }

    #[test]
    fn toast_key_matches_the_engine_registration() {
        assert_eq!(TOAST_REGISTRATION_KEY, navak_notify::REGISTRATION_KEY);
    }
}

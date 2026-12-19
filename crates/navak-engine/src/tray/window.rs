//! Bringing up the window from the icon: ask the running window to show
//! itself, or start `navak-app.exe` next to the engine.
//!
//! What the window should show (a session, a new session) travels in a small
//! file in the data folder, named for the engine's pipe ([`request_file`]),
//! written before the window is asked or started. The window reads it when it
//! starts and on every request to show itself, then deletes it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use navak_core::model::SessionId;
use navak_win::single_instance::{self, ShowRequest};

/// Overrides the window executable; tests point it somewhere harmless.
pub(crate) const APP_ENV: &str = "NAVAK_APP";

/// Name of the window's executable, looked for next to the engine's.
const APP_EXE: &str = "navak-app.exe";

/// The start of the request file's name; the scope's key follows.
const REQUEST_PREFIX: &str = "window-request.";

/// The file in the data folder that tells the window of `scope` what to
/// show. Engines on different pipes can share a data folder, and each
/// window takes only its own engine's file.
///
/// The key is the one the scope's single-instance names end with: letters,
/// digits, `-`, `_` and `.` and a hash of the whole scope, so nothing in the
/// scope makes it a path. The window derives the same name.
pub(crate) fn request_file(scope: &str) -> String {
    let names = single_instance::names(scope);
    let last = names.mutex.rsplit('\\').next().unwrap_or_default();
    let key: String = last
        .trim_start_matches("Navak.Window.")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{REQUEST_PREFIX}{key}.txt")
}

/// What the window should show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WindowIntent {
    /// Just the window, as it was.
    Open,
    /// This session.
    Session(SessionId),
    /// A new, empty session.
    NewSession,
}

impl WindowIntent {
    /// The request file's one line: `open`, `session <id>` or `new-session`.
    pub(crate) fn line(&self) -> String {
        match self {
            Self::Open => "open".to_owned(),
            Self::Session(id) => format!("session {}", id.as_str()),
            Self::NewSession => "new-session".to_owned(),
        }
    }
}

/// How the window was brought up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opened {
    /// The running window was asked to show itself.
    Asked,
    /// No window ran; the window process with this id was started.
    Started(u32),
}

/// Where the window lives and how it is found.
#[derive(Debug, Clone)]
pub(crate) struct WindowLauncher {
    /// Scope of the window's single-instance names: the engine's pipe name.
    pub(crate) scope: String,
    /// The data folder, where the request file goes.
    pub(crate) data_dir: PathBuf,
    /// The window executable; `None` when it could not be located.
    pub(crate) app: Option<PathBuf>,
}

impl WindowLauncher {
    /// The window executable: [`APP_ENV`] when set, else `navak-app.exe`
    /// next to this executable.
    pub(crate) fn locate_app() -> Option<PathBuf> {
        app_path(std::env::var_os(APP_ENV), std::env::current_exe().ok())
    }

    /// Writes the request file, then asks the running window to show itself
    /// or, when none runs, starts one detached (no console, outside the
    /// engine's job, so the window outlives the engine).
    pub(crate) fn open(&self, intent: &WindowIntent) -> Result<Opened, String> {
        write_request(&self.data_dir, &self.scope, intent)
            .map_err(|err| format!("cannot write the window request: {err}"))?;
        match single_instance::request_show(&self.scope) {
            Ok(ShowRequest::Sent) => return Ok(Opened::Asked),
            Ok(ShowRequest::NoWindow) => {}
            Err(err) => return Err(format!("cannot ask the window to show itself: {err}")),
        }
        let app = self
            .app
            .as_deref()
            .ok_or_else(|| "the window executable could not be located".to_owned())?;
        // The messages end up in the log: no path, it names the user's folders.
        if !app.is_file() {
            return Err("the window is not installed".to_owned());
        }
        navak_win::spawn_detached(app, &[], None)
            .map(Opened::Started)
            .map_err(|err| format!("cannot start the window: {err}"))
    }
}

/// The window executable from the override `env` or, without one, the
/// engine executable `exe`.
fn app_path(env: Option<std::ffi::OsString>, exe: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(path) = env.filter(|value| !value.is_empty()) {
        let path = PathBuf::from(path);
        // A relative override would resolve against whatever folder the
        // engine was started in: whoever controls that folder would choose
        // the program the icon starts.
        if path.is_absolute() {
            return Some(path);
        }
        tracing::warn!("tray: the window override is not an absolute path; ignored");
        return None;
    }
    exe.map(|exe| exe.with_file_name(APP_EXE))
}

/// Replaces the request file of `scope` in one step, so the window never
/// reads half of it.
fn write_request(data_dir: &Path, scope: &str, intent: &WindowIntent) -> std::io::Result<()> {
    let staged = stage_request(data_dir, scope, intent)?;
    publish_request(data_dir, scope, &staged)
}

/// Writes `intent` to a file of its own beside the request file. The name is
/// unique to this writer: another engine sharing the data folder never
/// renames, or overwrites, what this one staged.
fn stage_request(data_dir: &Path, scope: &str, intent: &WindowIntent) -> std::io::Result<PathBuf> {
    static STAGED: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(data_dir)?;
    let partial = data_dir.join(format!(
        "{}.{}.{}.partial",
        request_file(scope),
        std::process::id(),
        STAGED.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&partial, format!("{}\n", intent.line()))?;
    Ok(partial)
}

/// Puts a staged request in place of the request file of `scope`.
fn publish_request(data_dir: &Path, scope: &str, staged: &Path) -> std::io::Result<()> {
    let published = std::fs::rename(staged, data_dir.join(request_file(scope)));
    if published.is_err() {
        let _ = std::fs::remove_file(staged);
    }
    published
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intents_should_have_one_line_each() {
        assert_eq!(WindowIntent::Open.line(), "open");
        assert_eq!(WindowIntent::NewSession.line(), "new-session");
        assert_eq!(
            WindowIntent::Session(SessionId("abc".to_owned())).line(),
            "session abc"
        );
    }

    const SCOPE: &str = r"\\.\pipe\navak-test";

    #[test]
    fn the_request_file_should_hold_the_latest_intent() {
        let dir = tempfile::tempdir().unwrap();

        write_request(dir.path(), SCOPE, &WindowIntent::NewSession).unwrap();
        write_request(dir.path(), SCOPE, &WindowIntent::Open).unwrap();

        let text = std::fs::read_to_string(dir.path().join(request_file(SCOPE))).unwrap();
        assert_eq!(text, "open\n");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
    }

    #[test]
    fn two_writers_should_each_publish_their_own_request() {
        let dir = tempfile::tempdir().unwrap();
        let read = || std::fs::read_to_string(dir.path().join(request_file(SCOPE))).unwrap();

        let first = stage_request(dir.path(), SCOPE, &WindowIntent::NewSession).unwrap();
        let second = stage_request(
            dir.path(),
            SCOPE,
            &WindowIntent::Session(SessionId("b".to_owned())),
        )
        .unwrap();
        publish_request(dir.path(), SCOPE, &first).unwrap();
        let after_first = read();
        let published_second = publish_request(dir.path(), SCOPE, &second);

        assert_eq!(after_first, "new-session\n");
        assert!(published_second.is_ok(), "{published_second:?}");
        assert_eq!(read(), "session b\n");
    }

    #[test]
    fn engines_on_two_pipes_should_not_publish_each_others_request() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (r"\\.\pipe\navak-test-a", r"\\.\pipe\navak-test-b");
        let read = |scope: &str| std::fs::read_to_string(dir.path().join(request_file(scope)));

        // The first writer pauses between staging and publishing while the
        // second does both.
        let staged_a = stage_request(dir.path(), a, &WindowIntent::NewSession).unwrap();
        write_request(
            dir.path(),
            b,
            &WindowIntent::Session(SessionId("b1".to_owned())),
        )
        .unwrap();
        publish_request(dir.path(), a, &staged_a).unwrap();

        assert_eq!(read(a).unwrap(), "new-session\n");
        assert_eq!(
            read(b).unwrap(),
            "session b1\n",
            "the window of one engine would take the other engine's request"
        );
    }

    #[test]
    fn the_request_file_should_be_named_for_the_scope_and_stay_a_plain_name() {
        // The window derives the same name: both sides pin this value.
        assert_eq!(
            request_file(r"\\.\pipe\navak-test"),
            "window-request.navak-test.4acd709e9c9426a9.txt"
        );
        let odd = request_file(r"\\.\pipe\..\..\x/y:z");
        assert!(odd.starts_with(REQUEST_PREFIX), "{odd}");
        assert!(!odd.contains(['\\', '/', ':']), "{odd}");
        assert_ne!(request_file("a"), request_file("b"));
    }

    #[test]
    fn a_failed_open_should_not_name_the_executable_path() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = WindowLauncher {
            scope: format!(r"\\.\pipe\navak-test-private-path-{}", std::process::id()),
            data_dir: dir.path().to_path_buf(),
            app: Some(dir.path().join("PATHMARK").join("navak-app.exe")),
        };

        let err = launcher.open(&WindowIntent::Open).unwrap_err();

        assert!(err.contains("not installed"), "{err}");
        assert!(!err.contains("PATHMARK"), "{err}");
    }

    #[test]
    fn a_relative_override_should_not_name_the_window() {
        let exe = PathBuf::from(r"C:\Program Files\Navak\navak.exe");

        assert_eq!(
            app_path(Some("navak-app.exe".into()), Some(exe.clone())),
            None
        );
        assert_eq!(
            app_path(Some(r"bin\navak-app.exe".into()), Some(exe.clone())),
            None
        );
        assert_eq!(
            app_path(Some(r"D:\navak\navak-app.exe".into()), Some(exe.clone())),
            Some(PathBuf::from(r"D:\navak\navak-app.exe"))
        );
        assert_eq!(
            app_path(None, Some(exe)),
            Some(PathBuf::from(r"C:\Program Files\Navak\navak-app.exe"))
        );
    }

    #[test]
    fn a_missing_window_executable_should_be_reported_not_started() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = WindowLauncher {
            scope: format!(r"\\.\pipe\navak-test-missing-app-{}", std::process::id()),
            data_dir: dir.path().to_path_buf(),
            app: Some(dir.path().join("no-such-app.exe")),
        };

        let opened = launcher.open(&WindowIntent::Open);

        assert!(
            opened
                .as_ref()
                .is_err_and(|err| err.contains("not installed")),
            "{opened:?}"
        );
    }
}

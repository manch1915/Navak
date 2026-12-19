//! What each menu row and the left click do: one handler for the icon and
//! for tests alike.
//!
//! The handler decides; anything that touches the system (the window, the
//! sign-in entry) goes through [`Effects`], so tests run every action without
//! starting a window or writing the registry.

use std::path::PathBuf;

use navak_core::tray::MenuAction;
use tokio::sync::watch;

use super::window::{Opened, WindowIntent, WindowLauncher};

/// What performing an action did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrayOutcome {
    /// The running window was asked to show itself.
    WindowAsked,
    /// The window was started; its process id.
    WindowStarted(u32),
    /// Starting at sign-in is now on (`true`) or off.
    Autostart(bool),
    /// The icon was hidden until the engine starts again.
    IconHidden,
    /// The engine is stopping.
    Quitting,
    /// The action is not offered by this engine (sign-in start from a test home).
    Unavailable,
    /// The action failed; the reason, for the log.
    Failed(String),
}

/// The system side of the actions.
pub(crate) trait Effects: Send + Sync {
    /// Shows or starts the window.
    fn open_window(&self, intent: &WindowIntent) -> Result<Opened, String>;
    /// Whether the engine starts at sign-in; `None` when this engine must not
    /// change it.
    fn autostart(&self) -> Option<bool>;
    /// Turns starting at sign-in on or off.
    fn set_autostart(&self, on: bool) -> Result<(), String>;
}

/// Performs [`MenuAction`]s.
pub(crate) struct Handler<E> {
    effects: E,
    stop: watch::Sender<bool>,
}

impl<E: Effects> Handler<E> {
    /// `stop` is the engine's own stop signal, the one `engine.shutdown` sets.
    pub(crate) fn new(effects: E, stop: watch::Sender<bool>) -> Self {
        Self { effects, stop }
    }

    /// The current sign-in setting, for the menu's check mark.
    pub(crate) fn autostart(&self) -> Option<bool> {
        self.effects.autostart()
    }

    /// Does what `action` asks. Hiding the icon is only reported: the icon
    /// belongs to the caller.
    pub(crate) fn perform(&self, action: &MenuAction) -> TrayOutcome {
        match action {
            MenuAction::OpenWindow => self.open(&WindowIntent::Open),
            MenuAction::OpenSession(id) => self.open(&WindowIntent::Session(id.clone())),
            MenuAction::NewSession => self.open(&WindowIntent::NewSession),
            MenuAction::ToggleAutostart => match self.effects.autostart() {
                None => TrayOutcome::Unavailable,
                Some(on) => match self.effects.set_autostart(!on) {
                    Ok(()) => TrayOutcome::Autostart(!on),
                    Err(err) => TrayOutcome::Failed(err),
                },
            },
            MenuAction::ToggleIcon => TrayOutcome::IconHidden,
            MenuAction::Quit => {
                self.stop.send_replace(true);
                TrayOutcome::Quitting
            }
        }
    }

    fn open(&self, intent: &WindowIntent) -> TrayOutcome {
        match self.effects.open_window(intent) {
            Ok(Opened::Asked) => TrayOutcome::WindowAsked,
            Ok(Opened::Started(pid)) => TrayOutcome::WindowStarted(pid),
            Err(err) => TrayOutcome::Failed(err),
        }
    }
}

/// The real effects: the window launcher and the `Run` key entry the
/// `navak engine autostart` command manages.
pub(crate) struct SystemEffects {
    pub(crate) window: WindowLauncher,
    /// The sign-in value name and the engine executable it starts; `None`
    /// when this engine must not touch the sign-in entry.
    pub(crate) autostart: Option<(String, PathBuf)>,
    /// The settings folder, where a change the user makes here is remembered so a later
    /// installation does not undo it; `None` when it cannot be found.
    pub(crate) choice_dir: Option<PathBuf>,
}

/// Overrides the sign-in value name, as for `navak engine autostart`.
const AUTOSTART_VALUE_ENV: &str = "NAVAK_AUTOSTART_VALUE";
/// The sign-in value name `navak engine autostart` uses.
const AUTOSTART_VALUE: &str = "Navak";
/// The engine's executable name; only it is registered to start at sign-in.
const ENGINE_EXE: &str = "navak-engine.exe";

impl SystemEffects {
    /// Which sign-in value this engine may manage: the one named by
    /// `NAVAK_AUTOSTART_VALUE`, else the real one, but only for the real
    /// engine: one that runs as `navak-engine.exe` on the default pipe and
    /// home. An engine in a test or a relocated home (`NAVAK_HOME`,
    /// `NAVAK_PIPE`, an in-process test) must never register itself, or the
    /// user's sign-in would start a test build.
    pub(crate) fn autostart_entry(
        value_override: Option<String>,
        relocated: bool,
        engine: Option<PathBuf>,
    ) -> Option<(String, PathBuf)> {
        let value = match value_override.filter(|value| !value.trim().is_empty()) {
            Some(value) => value,
            None if relocated => return None,
            None => AUTOSTART_VALUE.to_owned(),
        };
        engine.map(|engine| (value, engine))
    }

    /// [`autostart_entry`](Self::autostart_entry) for an engine serving
    /// `pipe_name`, from this process's environment.
    pub(crate) fn autostart_from_env(pipe_name: &str) -> Option<(String, PathBuf)> {
        let engine = std::env::current_exe().ok();
        let relocated = std::env::var_os(navak_core::paths::HOME_OVERRIDE_ENV)
            .is_some_and(|value| !value.is_empty())
            || pipe_name != navak_ipc::default_pipe_name()
            || !engine.as_ref().is_some_and(|exe| {
                exe.file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(ENGINE_EXE))
            });
        Self::autostart_entry(std::env::var(AUTOSTART_VALUE_ENV).ok(), relocated, engine)
    }

    /// The settings folder of this process's environment, for [`Self::choice_dir`].
    pub(crate) fn choice_dir_from_env() -> Option<PathBuf> {
        navak_core::paths::Paths::from_env()
            .ok()
            .map(|paths| paths.config_dir().to_path_buf())
    }
}

impl Effects for SystemEffects {
    fn open_window(&self, intent: &WindowIntent) -> Result<Opened, String> {
        self.window.open(intent)
    }

    fn autostart(&self) -> Option<bool> {
        let (value, _) = self.autostart.as_ref()?;
        match navak_win::autostart::is_enabled(value) {
            Ok(line) => Some(line.is_some()),
            Err(err) => {
                tracing::warn!(%err, "cannot read the sign-in entry");
                Some(false)
            }
        }
    }

    fn set_autostart(&self, on: bool) -> Result<(), String> {
        set_sign_in(
            &navak_win::autostart::RunKey,
            self.autostart.as_ref(),
            self.choice_dir.as_deref(),
            on,
        )
    }
}

/// Turns the sign-in `entry` (value name, engine) on or off in `store` as the user asked,
/// and remembers the choice in `choice_dir`.
fn set_sign_in(
    store: &impl navak_win::autostart::SignInStore,
    entry: Option<&(String, PathBuf)>,
    choice_dir: Option<&std::path::Path>,
    on: bool,
) -> Result<(), String> {
    let (value, engine) =
        entry.ok_or_else(|| "starting at sign-in is not available here".to_owned())?;
    let result = if on {
        navak_win::autostart::turn_on_by_user(store, value, engine, choice_dir).map(|_| ())
    } else {
        navak_win::autostart::turn_off_by_user(store, value, choice_dir)
    };
    match result {
        Ok(()) => Ok(()),
        // The entry did change; only a later installation could miss the choice.
        Err(navak_win::autostart::ChoiceError::Record(err)) => {
            tracing::warn!(%err, "the sign-in choice was not saved");
            Ok(())
        }
        Err(err) => Err(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use navak_core::model::SessionId;

    use super::*;

    /// Records what the handler asked of the system.
    #[derive(Default)]
    struct Fake {
        window_running: bool,
        autostart: Mutex<Option<bool>>,
        opened: Mutex<Vec<WindowIntent>>,
        fail_window: bool,
    }

    impl Effects for &Fake {
        fn open_window(&self, intent: &WindowIntent) -> Result<Opened, String> {
            self.opened.lock().unwrap().push(intent.clone());
            match (self.fail_window, self.window_running) {
                (true, _) => Err("no window".to_owned()),
                (false, true) => Ok(Opened::Asked),
                (false, false) => Ok(Opened::Started(42)),
            }
        }

        fn autostart(&self) -> Option<bool> {
            *self.autostart.lock().unwrap()
        }

        fn set_autostart(&self, on: bool) -> Result<(), String> {
            let mut current = self.autostart.lock().unwrap();
            assert!(current.is_some(), "set_autostart without the setting");
            *current = Some(on);
            Ok(())
        }
    }

    fn handler(fake: &Fake) -> (Handler<&Fake>, watch::Receiver<bool>) {
        let (stop, stopped) = watch::channel(false);
        (Handler::new(fake, stop), stopped)
    }

    #[test]
    fn open_actions_should_ask_the_window_with_their_intent() {
        let fake = Fake {
            window_running: true,
            ..Fake::default()
        };
        let (handler, _) = handler(&fake);
        let id = SessionId("s1".to_owned());

        let outcomes = [
            handler.perform(&MenuAction::OpenWindow),
            handler.perform(&MenuAction::OpenSession(id.clone())),
            handler.perform(&MenuAction::NewSession),
        ];

        assert!(
            outcomes.iter().all(|o| *o == TrayOutcome::WindowAsked),
            "{outcomes:?}"
        );
        assert_eq!(
            *fake.opened.lock().unwrap(),
            [
                WindowIntent::Open,
                WindowIntent::Session(id),
                WindowIntent::NewSession
            ]
        );
    }

    #[test]
    fn open_without_a_window_should_start_one_and_a_failure_should_be_reported() {
        let none = Fake::default();
        let broken = Fake {
            fail_window: true,
            ..Fake::default()
        };

        assert_eq!(
            handler(&none).0.perform(&MenuAction::OpenWindow),
            TrayOutcome::WindowStarted(42)
        );
        assert_eq!(
            handler(&broken).0.perform(&MenuAction::OpenWindow),
            TrayOutcome::Failed("no window".to_owned())
        );
    }

    #[test]
    fn autostart_should_flip_the_setting_and_be_unavailable_without_one() {
        let fake = Fake {
            autostart: Mutex::new(Some(false)),
            ..Fake::default()
        };
        let missing = Fake::default();
        let (handler, _) = handler(&fake);

        let on = handler.perform(&MenuAction::ToggleAutostart);
        let off = handler.perform(&MenuAction::ToggleAutostart);

        assert_eq!(
            (on, off, *fake.autostart.lock().unwrap()),
            (
                TrayOutcome::Autostart(true),
                TrayOutcome::Autostart(false),
                Some(false)
            )
        );
        assert_eq!(
            self::handler(&missing)
                .0
                .perform(&MenuAction::ToggleAutostart),
            TrayOutcome::Unavailable
        );
    }

    #[test]
    fn quit_should_set_the_engine_stop_signal_and_hiding_should_not() {
        let fake = Fake::default();
        let (handler, stopped) = handler(&fake);

        let hidden = handler.perform(&MenuAction::ToggleIcon);
        let still_running = !*stopped.borrow();
        let quitting = handler.perform(&MenuAction::Quit);

        assert_eq!(
            (hidden, still_running, quitting, *stopped.borrow()),
            (TrayOutcome::IconHidden, true, TrayOutcome::Quitting, true)
        );
        assert!(fake.opened.lock().unwrap().is_empty());
    }

    /// Sign-in entries in a map: the tests never touch the user's registry.
    #[derive(Default)]
    struct Entries(Mutex<std::collections::HashMap<String, String>>);

    impl navak_win::autostart::SignInStore for Entries {
        fn get(&self, value_name: &str) -> Result<Option<String>, navak_win::Error> {
            Ok(self.0.lock().unwrap().get(value_name).cloned())
        }

        fn set(&self, value_name: &str, command_line: &str) -> Result<(), navak_win::Error> {
            self.0
                .lock()
                .unwrap()
                .insert(value_name.to_owned(), command_line.to_owned());
            Ok(())
        }

        fn remove(&self, value_name: &str) -> Result<(), navak_win::Error> {
            self.0.lock().unwrap().remove(value_name);
            Ok(())
        }
    }

    #[test]
    fn turning_sign_in_off_should_remove_the_entry_and_remember_the_choice() {
        let dir = tempfile::tempdir().unwrap();
        let store = Entries::default();
        let entry = (
            "NavakTest".to_owned(),
            PathBuf::from(r"C:\Navak\current\navak-engine.exe"),
        );

        set_sign_in(&store, Some(&entry), Some(dir.path()), true).unwrap();
        let on = store.0.lock().unwrap().get("NavakTest").cloned();
        set_sign_in(&store, Some(&entry), Some(dir.path()), false).unwrap();

        assert_eq!(
            on.as_deref(),
            Some(r"C:\Navak\current\navak-engine.exe --detach")
        );
        assert!(store.0.lock().unwrap().is_empty());
        assert_eq!(
            navak_win::autostart::read_choice(dir.path()),
            Some(navak_win::autostart::Choice::Off)
        );
    }

    #[test]
    fn sign_in_without_an_entry_should_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Entries::default();

        let result = set_sign_in(&store, None, Some(dir.path()), true);

        assert!(result.is_err());
        assert!(store.0.lock().unwrap().is_empty());
        assert_eq!(navak_win::autostart::read_choice(dir.path()), None);
    }

    #[test]
    fn a_relocated_home_should_not_manage_the_real_sign_in_entry() {
        let engine = Some(PathBuf::from(r"C:\Navak\navak-engine.exe"));

        assert_eq!(
            SystemEffects::autostart_entry(None, true, engine.clone()),
            None
        );
        assert_eq!(
            SystemEffects::autostart_entry(Some(" ".to_owned()), true, engine.clone()),
            None
        );
        assert_eq!(
            SystemEffects::autostart_entry(Some("NavakTest-1".to_owned()), true, engine.clone())
                .map(|(value, _)| value),
            Some("NavakTest-1".to_owned())
        );
        assert_eq!(
            SystemEffects::autostart_entry(None, false, engine).map(|(value, _)| value),
            Some("Navak".to_owned())
        );
    }
}

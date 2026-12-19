//! The startup section: whether the engine starts when the user signs in to
//! Windows (the per-user `Run` entry, as `navak engine autostart` and the
//! engine's tray menu set it). The choice is remembered in the settings
//! folder, so an installation does not turn back on what the user turned
//! off.
//!
//! The entry is read when the section comes on screen and written when the
//! switch is turned, both off the interface thread.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{Icon, v_flex};
use gpui_kit::{
    AnyElement, App, Context, IntoElement, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Window, div,
};
use navak_win::autostart::{ChoiceError, SignInStore};

use super::SettingsView;
use super::section::{Section, SectionCx, group, row, switch};
use super::strings::SettingsStrings;
use crate::theme::{TextRoleStyle as _, px_rems};

/// What the section knows of the entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Being read or written.
    Busy,
    /// Read: on or off.
    Known(bool),
    /// Reading or writing failed; the last known state and why.
    Failed {
        /// The state before the failed change, if known.
        on: Option<bool>,
        /// The error in words.
        reason: String,
    },
}

/// Where the entry lives: the real `Run` key, or a stand-in in tests.
pub trait SignIn: Send + Sync {
    /// Whether the engine starts at sign-in.
    fn read(&self) -> Result<bool, String>;
    /// Turns it on or off as the user asked.
    fn set(&self, on: bool) -> Result<(), String>;
    /// Whether it can be turned on: an engine sits next to the window.
    fn can_turn_on(&self) -> bool;
}

/// Turns the entry `value` in `store` on (starting `engine`) or off, and
/// remembers the choice in `choice_dir`. A choice that could not be
/// remembered still counts: the entry did change.
pub fn set_entry(
    store: &impl SignInStore,
    value: &str,
    engine: Option<&Path>,
    choice_dir: Option<&Path>,
    on: bool,
) -> Result<(), String> {
    let result = if on {
        let engine = engine.ok_or_else(|| "no engine next to the window".to_owned())?;
        navak_win::autostart::turn_on_by_user(store, value, engine, choice_dir).map(|_| ())
    } else {
        navak_win::autostart::turn_off_by_user(store, value, choice_dir)
    };
    match result {
        Ok(()) => Ok(()),
        Err(ChoiceError::Record(error)) => {
            tracing::warn!(%error, "the sign-in choice was not saved");
            Ok(())
        }
        Err(error) => Err(error.to_string()),
    }
}

/// The per-user `Run` key, for the engine next to this window.
#[derive(Debug)]
pub struct RunKeySignIn {
    value: String,
    engine: Option<PathBuf>,
    choice_dir: Option<PathBuf>,
}

impl RunKeySignIn {
    /// The entry Navak registers (`NAVAK_AUTOSTART_VALUE` names another one
    /// for checks), for `navak-engine.exe` beside the window.
    pub fn new() -> Self {
        let engine = std::env::current_exe()
            .ok()
            .map(|exe| exe.with_file_name("navak-engine.exe"));
        Self {
            value: crate::install_hooks::autostart_value(),
            engine,
            choice_dir: crate::install_hooks::choice_dir(),
        }
    }
}

impl Default for RunKeySignIn {
    fn default() -> Self {
        Self::new()
    }
}

impl SignIn for RunKeySignIn {
    fn read(&self) -> Result<bool, String> {
        navak_win::autostart::is_enabled(&self.value)
            .map(|line| line.is_some())
            .map_err(|error| error.to_string())
    }

    fn set(&self, on: bool) -> Result<(), String> {
        let engine = self.engine.as_deref().filter(|path| path.is_file());
        set_entry(
            &navak_win::autostart::RunKey,
            &self.value,
            engine,
            self.choice_dir.as_deref(),
            on,
        )
    }

    fn can_turn_on(&self) -> bool {
        self.engine.as_deref().is_some_and(Path::is_file)
    }
}

/// What the section shows, shared with the reads and writes under way.
#[derive(Debug)]
struct Shown {
    state: State,
    can_turn_on: bool,
}

/// The startup section.
pub struct Startup {
    sign_in: Arc<dyn SignIn>,
    shown: Rc<RefCell<Shown>>,
}

impl Startup {
    /// Reads and writes `sign_in`.
    pub fn new(sign_in: Arc<dyn SignIn>) -> Self {
        Self {
            sign_in,
            shown: Rc::new(RefCell::new(Shown {
                state: State::Busy,
                can_turn_on: true,
            })),
        }
    }

    /// What the section knows now.
    pub fn state(&self) -> State {
        self.shown.borrow().state.clone()
    }

    fn on(&self) -> Option<bool> {
        match &self.shown.borrow().state {
            State::Known(on) => Some(*on),
            State::Failed { on, .. } => *on,
            State::Busy => None,
        }
    }

    fn can_turn_on(&self) -> bool {
        self.shown.borrow().can_turn_on
    }

    fn set_state(&self, state: State) {
        self.shown.borrow_mut().state = state;
    }
}

impl Section for Startup {
    fn id(&self) -> &'static str {
        "startup"
    }

    fn icon(&self) -> Icon {
        Icon::new(gpui_kit::assets::IconName::Power)
    }

    fn title(&self, s: &SettingsStrings) -> &'static str {
        s.startup
    }

    fn hint(&self, s: &SettingsStrings) -> &'static str {
        s.startup_hint
    }

    fn options(&self, _: &App) -> usize {
        1
    }

    fn shown(&mut self, _window: &mut Window, cx: &mut Context<SettingsView>) {
        let sign_in = Arc::clone(&self.sign_in);
        self.set_state(State::Busy);
        let shown = Rc::clone(&self.shown);
        let read = cx
            .background_executor()
            .spawn(async move { (sign_in.read(), sign_in.can_turn_on()) });
        cx.spawn(async move |this, cx| {
            let (read, can_turn_on) = read.await;
            {
                let mut shown = shown.borrow_mut();
                shown.can_turn_on = can_turn_on;
                shown.state = match read {
                    Ok(on) => State::Known(on),
                    Err(reason) => State::Failed { on: None, reason },
                };
            }
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn activate(&mut self, _: usize, _window: &mut Window, cx: &mut Context<SettingsView>) {
        let Some(on) = self.on() else {
            return;
        };
        let want = !on;
        if want && !self.can_turn_on() {
            return;
        }
        self.set_state(State::Busy);
        let sign_in = Arc::clone(&self.sign_in);
        let shown = Rc::clone(&self.shown);
        let write = cx
            .background_executor()
            .spawn(async move { sign_in.set(want) });
        cx.spawn(async move |this, cx| {
            let written = write.await;
            shown.borrow_mut().state = match written {
                Ok(()) => State::Known(want),
                Err(reason) => State::Failed {
                    on: Some(on),
                    reason,
                },
            };
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    fn render(
        &mut self,
        scx: &SectionCx,
        _window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let t = scx.tokens;
        let s = &scx.strings.settings;
        let on = self.on().unwrap_or(false);
        let state = self.state();
        let can_turn_on = self.can_turn_on();
        let words = match &state {
            State::Busy => s.reading,
            _ if on => s.on,
            _ => s.off,
        };
        let enabled = !matches!(state, State::Busy) && (on || can_turn_on);
        let control = switch(t, "settings-autostart", on, words, enabled, scx.focused(0))
            .on_click(cx.listener(|this, _, window, cx| this.activate_option(0, window, cx)));
        let note = match &state {
            State::Failed { reason, .. } => Some((
                s.autostart_failed.replace("{reason}", reason),
                t.attention.text,
            )),
            _ if !on && !can_turn_on => Some((s.autostart_unavailable.to_owned(), t.text.tertiary)),
            _ => None,
        };
        v_flex()
            .gap(px_rems(16))
            .child(group(
                t,
                vec![
                    v_flex()
                        .w_full()
                        .child(row(t, s.autostart, Some(s.autostart_hint.into()), control))
                        .children(note.map(|(text, color)| {
                            div()
                                .px(px_rems(16))
                                .pb(px_rems(12))
                                .text_role(t.font.caption)
                                .text_color(color)
                                .child(text)
                        }))
                        .into_any_element(),
                ],
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct Memory(Mutex<HashMap<String, String>>);

    impl SignInStore for Memory {
        fn get(&self, value: &str) -> Result<Option<String>, navak_win::Error> {
            Ok(self.0.lock().ok().and_then(|map| map.get(value).cloned()))
        }
        fn set(&self, value: &str, line: &str) -> Result<(), navak_win::Error> {
            if let Ok(mut map) = self.0.lock() {
                map.insert(value.to_owned(), line.to_owned());
            }
            Ok(())
        }
        fn remove(&self, value: &str) -> Result<(), navak_win::Error> {
            if let Ok(mut map) = self.0.lock() {
                map.remove(value);
            }
            Ok(())
        }
    }

    #[test]
    fn turning_it_on_and_off_writes_the_entry_and_remembers_the_choice() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        let store = Memory::default();
        let engine = dir.path().join("navak-engine.exe");
        set_entry(&store, "NavakCheck", Some(&engine), Some(dir.path()), true).expect("on");
        let line = store.get("NavakCheck").expect("read").expect("an entry");
        assert!(line.contains("navak-engine.exe") && line.contains("--detach"));
        assert_eq!(
            navak_win::autostart::read_choice(dir.path()),
            Some(navak_win::autostart::Choice::On)
        );
        set_entry(&store, "NavakCheck", None, Some(dir.path()), false).expect("off");
        assert_eq!(store.get("NavakCheck").expect("read"), None);
        assert_eq!(
            navak_win::autostart::read_choice(dir.path()),
            Some(navak_win::autostart::Choice::Off)
        );
    }

    #[test]
    fn without_an_engine_it_cannot_be_turned_on() {
        let store = Memory::default();
        assert!(set_entry(&store, "NavakCheck", None, None, true).is_err());
        assert_eq!(store.get("NavakCheck").expect("read"), None);
    }
}

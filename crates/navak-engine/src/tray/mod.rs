//! The engine's notification-area icon.
//!
//! A task on the engine's runtime keeps a [`TrayModel`] current from the
//! session manager's announcements and hands every change of picture,
//! tooltip and menu to the icon thread ([`icon`]). Clicks come back as
//! [`MenuAction`]s and go through one [`actions::Handler`], the same one a
//! test reaches through [`TrayControl::perform`]. Everything is driven by
//! events: no timer wakes the engine for the icon.
//!
//! The setting `tray.enabled` decides at start-up whether any of this
//! exists; off, neither the task nor the thread nor the hidden window is
//! created.

mod actions;
mod feed;
mod icon;
mod window;

use std::path::PathBuf;
use std::sync::Arc;

use navak_core::tray::{EN, MenuChecks, MenuItem, RU, TrayModel, TrayState, TrayStrings};
use navak_sessions::{ManagerEvent, SessionManager};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use actions::{Handler, SystemEffects};
use icon::{FromIcon, IconThread, ToIcon};
use window::WindowLauncher;

pub use actions::TrayOutcome;
pub use navak_core::tray::MenuAction;

/// The icon's hidden window class, for tests that look for the window.
pub const TRAY_WINDOW_CLASS: &str = icon::WINDOW_CLASS;

/// Highest shell id probed when looking for the icon (`tray-icon` keeps it
/// private and draws it from a counter).
const MAX_SHELL_ID: u32 = 64;

/// A request to the icon's task.
enum Command {
    Perform(MenuAction, oneshot::Sender<TrayOutcome>),
    Status(oneshot::Sender<TrayStatus>),
}

/// What the icon shows and where it lives, for tests and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrayStatus {
    /// The icon's hidden window (`HWND`), while the icon exists.
    pub window: Option<isize>,
    /// The id under which the shell has the icon registered now, if it has.
    pub shell_id: Option<u32>,
    /// The state the icon shows.
    pub state: TrayState,
    /// The tooltip.
    pub tooltip: String,
    /// The menu.
    pub menu: Vec<MenuItem>,
}

/// Reaches the icon's task: performs menu actions without a click and reads
/// what the icon shows. Cheap to clone.
#[derive(Debug, Clone)]
pub struct TrayControl(mpsc::UnboundedSender<Command>);

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Perform(action, _) => f.debug_tuple("Perform").field(action).finish(),
            Self::Status(_) => f.write_str("Status"),
        }
    }
}

impl TrayControl {
    /// Performs `action` exactly as the menu row (or, for
    /// [`MenuAction::OpenWindow`], the left click) would. `None` once the
    /// icon's task has ended.
    pub async fn perform(&self, action: MenuAction) -> Option<TrayOutcome> {
        let (reply, answer) = oneshot::channel();
        self.0.send(Command::Perform(action, reply)).ok()?;
        answer.await.ok()
    }

    /// What the icon shows now. `None` once the icon's task has ended.
    pub async fn status(&self) -> Option<TrayStatus> {
        let (reply, answer) = oneshot::channel();
        self.0.send(Command::Status(reply)).ok()?;
        answer.await.ok()
    }
}

/// The icon, set up by [`Engine::bind`](crate::Engine::bind) and started by
/// [`Engine::run`](crate::Engine::run).
#[derive(Debug)]
pub(crate) struct PendingTray {
    commands: mpsc::UnboundedReceiver<Command>,
    control: TrayControl,
    launcher: WindowLauncher,
}

impl PendingTray {
    /// Prepares the icon of the engine serving `pipe_name` with data in `data_dir`.
    pub(crate) fn new(pipe_name: &str, data_dir: PathBuf) -> Self {
        let (tx, commands) = mpsc::unbounded_channel();
        Self {
            commands,
            control: TrayControl(tx),
            launcher: WindowLauncher {
                scope: pipe_name.to_owned(),
                data_dir,
                app: WindowLauncher::locate_app(),
            },
        }
    }

    /// The control for tests.
    pub(crate) fn control(&self) -> TrayControl {
        self.control.clone()
    }

    /// Starts the icon's task. `stop` is the engine's stop signal, which
    /// "Quit" sets. The task ends when [`RunningTray::stop`] is called.
    pub(crate) fn start(
        self,
        manager: SessionManager,
        events: broadcast::Receiver<ManagerEvent>,
        stop: watch::Sender<bool>,
    ) -> RunningTray {
        let (quit, quit_requested) = oneshot::channel();
        let effects = SystemEffects {
            autostart: SystemEffects::autostart_from_env(&self.launcher.scope),
            choice_dir: SystemEffects::choice_dir_from_env(),
            window: self.launcher,
        };
        let task = tokio::spawn(drive(
            Driver {
                manager,
                handler: Arc::new(Handler::new(effects, stop)),
                strings: strings_for(sys_locale::get_locales()),
            },
            events,
            self.commands,
            quit_requested,
        ));
        RunningTray { quit, task }
    }
}

/// The icon's running task.
pub(crate) struct RunningTray {
    quit: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl RunningTray {
    /// Removes the icon and waits for its task and thread to end.
    pub(crate) async fn stop(self) {
        let _ = self.quit.send(());
        if let Err(err) = self.task.await {
            tracing::error!(%err, "tray: the icon task failed");
        }
    }
}

/// The strings for the user's preferred languages: Russian when it comes
/// before English, English otherwise.
pub(crate) fn strings_for(
    preferred: impl IntoIterator<Item = impl AsRef<str>>,
) -> &'static TrayStrings {
    for tag in preferred {
        let primary = tag.as_ref().split(['-', '_']).next().unwrap_or_default();
        if primary.eq_ignore_ascii_case("ru") {
            return &RU;
        }
        if primary.eq_ignore_ascii_case("en") {
            return &EN;
        }
    }
    &EN
}

struct Driver {
    manager: SessionManager,
    handler: Arc<Handler<SystemEffects>>,
    strings: &'static TrayStrings,
}

/// What the icon was last told, to skip changes that change nothing.
#[derive(Default)]
struct Shown {
    state: Option<TrayState>,
    tooltip: String,
    menu: Vec<MenuItem>,
}

impl Driver {
    fn menu(&self, model: &TrayModel, autostart: Option<bool>) -> Vec<MenuItem> {
        model.menu(
            self.strings,
            MenuChecks {
                autostart,
                icon: true,
            },
        )
    }

    /// Hands the icon whatever changed since `shown`.
    fn refresh(
        &self,
        model: &TrayModel,
        autostart: Option<bool>,
        icon: Option<&IconThread>,
        shown: &mut Shown,
    ) {
        let state = model.state();
        let tooltip = state.tooltip(self.strings);
        let menu = self.menu(model, autostart);
        let Some(icon) = icon else {
            *shown = Shown {
                state: Some(state),
                tooltip,
                menu,
            };
            return;
        };
        if shown.state != Some(state) || shown.tooltip != tooltip {
            icon.send(ToIcon::Show {
                icon: state.icon(),
                tooltip: tooltip.clone(),
            });
        }
        if shown.menu != menu {
            icon.send(ToIcon::Menu(menu.clone()));
        }
        *shown = Shown {
            state: Some(state),
            tooltip,
            menu,
        };
    }
}

/// The icon's task: starts the icon thread, follows the manager, performs
/// actions, and removes the icon when told to quit.
async fn drive(
    driver: Driver,
    mut events: broadcast::Receiver<ManagerEvent>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    mut quit: oneshot::Receiver<()>,
) {
    let mut model = feed::snapshot(&driver.manager).await;
    let mut autostart = driver.handler.autostart();
    let state = model.state();
    let (sender, mut from_icon) = mpsc::unbounded_channel();
    let mut icon = match IconThread::start(
        state.icon(),
        state.tooltip(driver.strings),
        driver.menu(&model, autostart),
        sender,
        &mut from_icon,
    )
    .await
    {
        Ok(icon) => {
            tracing::info!(window = icon.window(), "tray: icon shown");
            Some(icon)
        }
        Err(err) => {
            tracing::warn!(%err, "tray: no icon");
            None
        }
    };
    let mut shown = Shown::default();
    driver.refresh(&model, autostart, None, &mut shown);

    loop {
        tokio::select! {
            _ = &mut quit => break,
            event = events.recv() => match event {
                Ok(event) => {
                    feed::apply(&mut model, &driver.manager, feed::translate(&event)).await;
                    driver.refresh(&model, autostart, icon.as_ref(), &mut shown);
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::debug!(missed, "tray: missed manager events; reading the state again");
                    model = feed::snapshot(&driver.manager).await;
                    driver.refresh(&model, autostart, icon.as_ref(), &mut shown);
                }
                // The manager is gone: the engine is stopping.
                Err(broadcast::error::RecvError::Closed) => break,
            },
            Some(message) = from_icon.recv() => match message {
                FromIcon::Action(action) => {
                    let outcome = perform(&driver, &action, &mut icon, &mut autostart).await;
                    log_outcome(&action, &outcome);
                    if matches!(outcome, TrayOutcome::Failed(_)) {
                        // A check row the menu flipped on its own goes back.
                        shown.menu.clear();
                    }
                    driver.refresh(&model, autostart, icon.as_ref(), &mut shown);
                }
                FromIcon::Failed(err) => {
                    tracing::warn!(%err, "tray: the icon stopped");
                    if let Some(gone) = icon.take() {
                        stop_icon(gone).await;
                    }
                }
                FromIcon::Ready { .. } => {}
            },
            Some(command) = commands.recv() => match command {
                Command::Perform(action, reply) => {
                    let outcome = perform(&driver, &action, &mut icon, &mut autostart).await;
                    log_outcome(&action, &outcome);
                    if matches!(outcome, TrayOutcome::Failed(_)) {
                        shown.menu.clear();
                    }
                    driver.refresh(&model, autostart, icon.as_ref(), &mut shown);
                    let _ = reply.send(outcome);
                }
                Command::Status(reply) => {
                    let window = icon.as_ref().map(IconThread::window);
                    let _ = reply.send(TrayStatus {
                        window,
                        shell_id: window.and_then(|window| {
                            navak_win::notify_icon::registered_id(window, 1..=MAX_SHELL_ID)
                        }),
                        state: shown.state.unwrap_or(TrayState::Starting),
                        tooltip: shown.tooltip.clone(),
                        menu: shown.menu.clone(),
                    });
                }
            },
        }
    }
    if let Some(icon) = icon {
        stop_icon(icon).await;
    }
    tracing::info!("tray: icon removed");
}

async fn perform(
    driver: &Driver,
    action: &MenuAction,
    icon: &mut Option<IconThread>,
    autostart: &mut Option<bool>,
) -> TrayOutcome {
    // The handler may touch the registry or start a process: off the workers.
    let handler = Arc::clone(&driver.handler);
    let owned = action.clone();
    let outcome = tokio::task::spawn_blocking(move || handler.perform(&owned))
        .await
        .unwrap_or_else(|err| TrayOutcome::Failed(format!("the action task failed: {err}")));
    match &outcome {
        TrayOutcome::IconHidden => {
            if let Some(gone) = icon.take() {
                stop_icon(gone).await;
            }
        }
        TrayOutcome::Autostart(on) => *autostart = Some(*on),
        _ => {}
    }
    outcome
}

async fn stop_icon(icon: IconThread) {
    if let Err(err) = tokio::task::spawn_blocking(move || icon.stop()).await {
        tracing::error!(%err, "tray: stopping the icon failed");
    }
}

fn log_outcome(action: &MenuAction, outcome: &TrayOutcome) {
    match outcome {
        TrayOutcome::Failed(err) => tracing::warn!(?action, %err, "tray: action failed"),
        outcome => tracing::info!(?action, ?outcome, "tray: action"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_first_should_pick_russian_and_anything_else_english() {
        // Constants have no fixed address; the quit label tells them apart.
        let quit = |preferred: &[&str]| strings_for(preferred).quit;

        assert_eq!(quit(&["ru-RU", "en-US"]), RU.quit);
        assert_eq!(quit(&["en-GB", "ru-RU"]), EN.quit);
        assert_eq!(quit(&["hy-AM", "ru"]), RU.quit);
        assert_eq!(quit(&["de-DE"]), EN.quit);
        assert_eq!(quit(&[]), EN.quit);
    }
}

//! The thread that owns the notification-area icon.
//!
//! `tray-icon` creates a hidden window whose procedure receives the shell's
//! clicks, so the thread that builds the icon must pump messages; the icon is
//! also not `Send`. The thread therefore owns it for its whole life: commands
//! come in through [`Pending`] plus [`QueueHandle::wake`], clicks and menu
//! choices go out into `tokio` through the event handlers of `tray-icon` and
//! `muda`. Nothing polls: the thread sleeps in `GetMessageW` between events.
//!
//! The handlers of both libraries are process-wide, so one process has at
//! most one icon.

use std::sync::{Arc, Mutex, PoisonError};

use navak_core::model::SessionId;
use navak_core::tray::icons::{self, IconSize, Taskbar};
use navak_core::tray::{IconSpec, MenuAction, MenuItem};
use navak_win::message_loop::{self, QueueHandle};
use tokio::sync::mpsc;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, PredefinedMenuItem};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent, TrayIconId,
};

/// The window class `tray-icon` registers for its hidden window.
pub(crate) const WINDOW_CLASS: &str = "tray_icon_app";

/// Size of the drawn icon; the shell scales it to the size it shows.
const ICON_SIZE: IconSize = IconSize::S32;

/// Longest session title in the menu, in characters.
const MAX_LABEL_CHARS: usize = 60;

/// What the icon thread is asked to do.
#[derive(Debug, Clone)]
pub(crate) enum ToIcon {
    /// Show this picture and tooltip.
    Show {
        /// The picture.
        icon: IconSpec,
        /// The tooltip.
        tooltip: String,
    },
    /// Replace the menu.
    Menu(Vec<MenuItem>),
}

/// What the icon thread reports.
#[derive(Debug)]
pub(crate) enum FromIcon {
    /// The icon exists; `window` is its hidden window (`HWND`).
    Ready {
        /// The thread's queue, for waking and stopping it.
        queue: QueueHandle,
        /// The icon's hidden window.
        window: isize,
    },
    /// The user chose an action (a menu row or the left click).
    Action(MenuAction),
    /// The icon could not be created or its loop failed.
    Failed(String),
}

/// The running icon thread.
pub(crate) struct IconThread {
    queue: QueueHandle,
    window: isize,
    commands: Arc<Pending>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Commands handed to the icon thread and not yet taken by it: the latest
/// picture and the latest menu. Only the latest of each matters, so a slow
/// thread holds at most two, however many changes it missed.
#[derive(Debug, Default)]
pub(crate) struct Pending(Mutex<Slots>);

#[derive(Debug, Default)]
struct Slots {
    show: Option<ToIcon>,
    menu: Option<ToIcon>,
}

impl Pending {
    /// Hands `command` over, replacing an untaken one of its kind.
    pub(crate) fn put(&self, command: ToIcon) {
        let mut slots = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match command {
            ToIcon::Show { .. } => slots.show = Some(command),
            ToIcon::Menu(_) => slots.menu = Some(command),
        }
    }

    /// Everything handed over since the last call.
    pub(crate) fn take(&self) -> Vec<ToIcon> {
        let mut slots = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        [slots.show.take(), slots.menu.take()]
            .into_iter()
            .flatten()
            .collect()
    }

    /// How many commands wait.
    #[cfg(test)]
    fn len(&self) -> usize {
        let slots = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        usize::from(slots.show.is_some()) + usize::from(slots.menu.is_some())
    }
}

impl IconThread {
    /// Starts the thread with a first picture and menu, and waits until the
    /// icon exists. Clicks and menu choices arrive on `events` afterwards;
    /// the first message there is the thread's own `Ready` or `Failed`,
    /// which this function takes.
    pub(crate) async fn start(
        icon: IconSpec,
        tooltip: String,
        menu: Vec<MenuItem>,
        sender: mpsc::UnboundedSender<FromIcon>,
        events: &mut mpsc::UnboundedReceiver<FromIcon>,
    ) -> Result<Self, String> {
        let commands = Arc::new(Pending::default());
        let inbox = Arc::clone(&commands);
        let thread = std::thread::Builder::new()
            .name("navak-tray".into())
            .spawn(move || run(icon, tooltip, menu, sender, &inbox))
            .map_err(|err| format!("cannot start the icon thread: {err}"))?;
        let outcome = match events.recv().await {
            Some(FromIcon::Ready { queue, window }) => Ok((queue, window)),
            Some(FromIcon::Failed(err)) => Err(err),
            other => Err(format!(
                "the icon thread ended before the icon existed: {other:?}"
            )),
        };
        match outcome {
            Ok((queue, window)) => Ok(IconThread {
                queue,
                window,
                commands,
                thread: Some(thread),
            }),
            Err(err) => {
                if thread.join().is_err() {
                    tracing::error!("tray: the icon thread panicked");
                }
                Err(err)
            }
        }
    }

    /// The icon's hidden window.
    pub(crate) fn window(&self) -> isize {
        self.window
    }

    /// Hands `command` to the thread. A wake that cannot be posted is only
    /// logged: the command waits for the next one.
    pub(crate) fn send(&self, command: ToIcon) {
        self.commands.put(command);
        if let Err(err) = self.queue.wake() {
            tracing::warn!(%err, "tray: cannot wake the icon thread");
        }
    }

    /// Removes the icon and ends the thread. Blocks until it has ended.
    pub(crate) fn stop(mut self) {
        let queue = self.queue.clone();
        stop_thread(|| queue.quit(), self.thread.take());
    }
}

/// How many times a quit that cannot be posted is tried.
const QUIT_TRIES: u32 = 20;

/// Pause between those tries: a full queue drains meanwhile.
const QUIT_RETRY: std::time::Duration = std::time::Duration::from_millis(50);

/// Asks the icon thread to end, then waits for it. A thread that never got
/// the request is left behind rather than waited for: the engine's shutdown,
/// which comes after, must not hang on the icon.
fn stop_thread<E: std::fmt::Display>(
    mut quit: impl FnMut() -> Result<(), E>,
    thread: Option<std::thread::JoinHandle<()>>,
) {
    let Some(thread) = thread else {
        return;
    };
    let mut asked = false;
    for _ in 0..QUIT_TRIES {
        match quit() {
            Ok(()) => {
                asked = true;
                break;
            }
            Err(err) => {
                if thread.is_finished() {
                    break;
                }
                tracing::warn!(%err, "tray: cannot stop the icon thread; trying again");
                std::thread::sleep(QUIT_RETRY);
            }
        }
    }
    if !asked && !thread.is_finished() {
        tracing::error!("tray: the icon thread did not take the request to stop; leaving it");
        return;
    }
    if thread.join().is_err() {
        tracing::error!("tray: the icon thread panicked");
    }
}

impl Drop for IconThread {
    /// A thread left running would keep the icon on the taskbar after the
    /// engine has gone, so a forgotten `stop` still stops it.
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let queue = self.queue.clone();
            stop_thread(|| queue.quit(), Some(thread));
        }
    }
}

/// The body of the icon thread.
fn run(
    icon: IconSpec,
    tooltip: String,
    menu: Vec<MenuItem>,
    events: mpsc::UnboundedSender<FromIcon>,
    inbox: &Pending,
) {
    let queue = message_loop::prepare_queue();
    install_handlers(&events);
    let tray = match build(icon, &tooltip, &menu) {
        Ok(tray) => tray,
        Err(err) => {
            uninstall_handlers();
            let _ = events.send(FromIcon::Failed(err));
            return;
        }
    };
    let _ = events.send(FromIcon::Ready {
        queue,
        window: tray.window_handle() as isize,
    });
    let mut shown_menu = menu;
    let outcome = message_loop::run_with(|| {
        for command in inbox.take() {
            match command {
                ToIcon::Show { icon, tooltip } => {
                    match draw(icon) {
                        Ok(picture) => {
                            if let Err(err) = tray.set_icon(Some(picture)) {
                                tracing::warn!(%err, "tray: cannot change the icon");
                            }
                        }
                        Err(err) => tracing::warn!(%err, "tray: cannot draw the icon"),
                    }
                    if let Err(err) = tray.set_tooltip(Some(tooltip)) {
                        tracing::warn!(%err, "tray: cannot change the tooltip");
                    }
                }
                ToIcon::Menu(items) => {
                    if items != shown_menu {
                        match build_menu(&items) {
                            Ok(menu) => tray.set_menu(Some(Box::new(menu))),
                            Err(err) => tracing::warn!(%err, "tray: cannot build the menu"),
                        }
                        shown_menu = items;
                    }
                }
            }
        }
    });
    if let Err(err) = outcome {
        let _ = events.send(FromIcon::Failed(err.to_string()));
    }
    // Dropping the icon removes it from the notification area.
    drop(tray);
    uninstall_handlers();
}

fn install_handlers(events: &mpsc::UnboundedSender<FromIcon>) {
    let clicks = events.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = clicks.send(FromIcon::Action(MenuAction::OpenWindow));
        }
    }));
    let choices = events.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        match action_of(&event.id) {
            Some(action) => {
                let _ = choices.send(FromIcon::Action(action));
            }
            None => tracing::warn!(id = event.id.0, "tray: a menu row nobody knows"),
        }
    })));
}

/// Drops the handlers, and with them the senders they hold.
fn uninstall_handlers() {
    TrayIconEvent::set_event_handler(None::<fn(TrayIconEvent)>);
    MenuEvent::set_event_handler(None);
}

fn build(icon: IconSpec, tooltip: &str, menu: &[MenuItem]) -> Result<TrayIcon, String> {
    TrayIconBuilder::new()
        .with_id(TrayIconId::new("navak"))
        .with_menu(Box::new(build_menu(menu)?))
        .with_menu_on_left_click(false)
        .with_tooltip(tooltip)
        .with_icon(draw(icon).map_err(|err| err.to_string())?)
        .build()
        .map_err(|err| format!("cannot create the icon: {err}"))
}

/// Draws `spec` for the taskbar's current colour. Read on every change, so a
/// switch between light and dark taskbars shows at the next change.
fn draw(spec: IconSpec) -> Result<Icon, tray_icon::BadIcon> {
    let light = navak_win::appearance::taskbar_uses_light_theme().unwrap_or(false);
    let image = icons::render(spec, Taskbar::from_light(light), ICON_SIZE);
    let side = image.side();
    Icon::from_rgba(image.into_rgba(), side, side)
}

fn build_menu(items: &[MenuItem]) -> Result<Menu, String> {
    let menu = Menu::new();
    for item in items {
        let appended = match item {
            MenuItem::Separator => menu.append(&PredefinedMenuItem::separator()),
            MenuItem::Action {
                label,
                action,
                checked: Some(checked),
            } => menu.append(&CheckMenuItem::with_id(
                id_of(action),
                menu_label(label),
                true,
                *checked,
                None,
            )),
            MenuItem::Action {
                label,
                action,
                checked: None,
            } => menu.append(&tray_icon::menu::MenuItem::with_id(
                id_of(action),
                menu_label(label),
                true,
                None,
            )),
        };
        appended.map_err(|err| err.to_string())?;
    }
    Ok(menu)
}

/// A label as the menu shows it: `&` doubled (a single one marks a keyboard
/// shortcut), cut to [`MAX_LABEL_CHARS`].
pub(crate) fn menu_label(label: &str) -> String {
    let mut text: String = label.chars().take(MAX_LABEL_CHARS).collect();
    if label.chars().count() > MAX_LABEL_CHARS {
        text.push('…');
    }
    text.replace('&', "&&")
}

const SESSION_PREFIX: &str = "navak.session:";

/// The menu row id of `action`. Two "and N more" rows never exist, so an id
/// per action is unique within one menu.
pub(crate) fn id_of(action: &MenuAction) -> MenuId {
    MenuId::new(match action {
        MenuAction::OpenWindow => "navak.open".to_owned(),
        MenuAction::OpenSession(id) => format!("{SESSION_PREFIX}{}", id.as_str()),
        MenuAction::NewSession => "navak.new-session".to_owned(),
        MenuAction::ToggleAutostart => "navak.autostart".to_owned(),
        MenuAction::ToggleIcon => "navak.icon".to_owned(),
        MenuAction::Quit => "navak.quit".to_owned(),
    })
}

/// The action behind a menu row id.
pub(crate) fn action_of(id: &MenuId) -> Option<MenuAction> {
    Some(match id.0.as_str() {
        "navak.open" => MenuAction::OpenWindow,
        "navak.new-session" => MenuAction::NewSession,
        "navak.autostart" => MenuAction::ToggleAutostart,
        "navak.icon" => MenuAction::ToggleIcon,
        "navak.quit" => MenuAction::Quit,
        other => MenuAction::OpenSession(SessionId(
            other
                .strip_prefix(SESSION_PREFIX)
                .filter(|id| !id.is_empty())?
                .to_owned(),
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stalled_icon_thread_should_hold_only_the_latest_picture_and_menu() {
        let pending = Pending::default();
        let menu = |n: usize| {
            vec![MenuItem::Action {
                label: format!("session {n}"),
                action: MenuAction::OpenWindow,
                checked: None,
            }]
        };

        for n in 0..1_000 {
            pending.put(ToIcon::Show {
                icon: navak_core::tray::TrayState::Idle.icon(),
                tooltip: format!("tooltip {n}"),
            });
            pending.put(ToIcon::Menu(menu(n)));
        }

        assert!(pending.len() <= 2, "{} commands wait", pending.len());
        let taken = pending.take();
        assert!(
            taken
                .iter()
                .any(|c| matches!(c, ToIcon::Show { tooltip, .. } if tooltip == "tooltip 999"))
        );
        assert!(
            taken
                .iter()
                .any(|c| matches!(c, ToIcon::Menu(items) if *items == menu(999)))
        );
    }

    #[test]
    fn a_quit_that_cannot_be_posted_should_not_hang_the_stop() {
        // A thread that runs until the test lets it go, like an icon loop
        // that never sees its quit message.
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            let _ = blocked.recv();
        });
        let (done, stopped) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            stop_thread(|| Err("the queue is full"), Some(thread));
            let _ = done.send(());
        });
        let returned = stopped.recv_timeout(std::time::Duration::from_secs(5));
        drop(release);

        assert!(returned.is_ok(), "the stop waited for the icon thread");
    }

    #[test]
    fn every_action_should_survive_its_menu_id() {
        let actions = [
            MenuAction::OpenWindow,
            MenuAction::OpenSession(SessionId("0f3c-uuid".to_owned())),
            MenuAction::NewSession,
            MenuAction::ToggleAutostart,
            MenuAction::ToggleIcon,
            MenuAction::Quit,
        ];

        for action in actions {
            assert_eq!(
                action_of(&id_of(&action)),
                Some(action.clone()),
                "{action:?}"
            );
        }
        assert_eq!(action_of(&MenuId::new("navak.session:")), None);
        assert_eq!(action_of(&MenuId::new("something-else")), None);
    }

    #[test]
    fn labels_should_escape_ampersands_and_stay_short() {
        let long = "x".repeat(MAX_LABEL_CHARS + 10);

        assert_eq!(menu_label("Fix A & B"), "Fix A && B");
        assert_eq!(menu_label(&long).chars().count(), MAX_LABEL_CHARS + 1);
    }

    #[test]
    fn every_menu_the_model_makes_should_build() {
        let items = vec![
            MenuItem::Action {
                label: "Open".to_owned(),
                action: MenuAction::OpenWindow,
                checked: None,
            },
            MenuItem::Separator,
            MenuItem::Action {
                label: "Show icon".to_owned(),
                action: MenuAction::ToggleIcon,
                checked: Some(true),
            },
        ];

        assert!(build_menu(&items).is_ok());
    }
}

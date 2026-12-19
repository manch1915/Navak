//! What the notification-area icon shows, decided without any graphics.
//!
//! The engine feeds [`TrayModel`] the events it already has (engine phase,
//! session states, requests opened and closed); the model answers with one
//! [`TrayState`], the [`IconSpec`] to draw for it, the tooltip text and the
//! menu as plain data. Drawing the pixels is [`icons`]; owning the Windows
//! icon is the engine's job. Keeping the decision here means every rule
//! (which state wins, when the counter reads "9+") is a unit test, not a
//! screenshot.

pub mod icons;
mod text;

use std::collections::BTreeMap;

use crate::model::{SessionId, SessionState};
use crate::request::RequestId;

pub use text::{EN, RU, TrayStrings};

/// The largest count drawn as a digit; anything above is drawn as "9+".
pub const MAX_BADGE_DIGIT: u32 = 9;

/// How many waiting sessions the menu lists by name before it stops.
pub const MAX_WAITING_IN_MENU: usize = 5;

/// One thing that happened, as far as the icon cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEvent {
    /// The engine began starting (or restarting) and cannot answer yet.
    EngineStarting,
    /// The engine is up and its session list is current.
    EngineReady,
    /// The engine hit a failure of its own (not one session's), with a short reason.
    EngineFailed(String),
    /// A session appeared or changed state or title.
    Session {
        /// Which session.
        id: SessionId,
        /// Its lifecycle state now.
        state: SessionState,
        /// Its display title now, for the menu.
        title: String,
    },
    /// A session was deleted.
    SessionRemoved(SessionId),
    /// An agent asked the user something and waits for the answer.
    RequestOpened {
        /// The request.
        id: RequestId,
        /// The session whose turn waits.
        session: SessionId,
    },
    /// A request stopped waiting (answered, cancelled or expired).
    RequestClosed(RequestId),
}

/// The one thing the icon says right now.
///
/// When several apply, the earlier variant in this order wins:
/// `Starting`, `Waiting`, `Error`, `Working`, `Idle`. A question from an agent
/// is the only state that needs the user's hands, so it outranks a failure,
/// which the user can look at later; both outrank plain progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrayState {
    /// The engine is starting; nothing about the sessions is known yet.
    Starting,
    /// This many sessions (at least one) wait for an answer from the user.
    Waiting {
        /// Sessions with at least one open request.
        sessions: u32,
    },
    /// Something failed: this many sessions, or the engine itself when zero.
    Error {
        /// Sessions in the failed state; zero means the engine's own failure.
        sessions: u32,
    },
    /// This many sessions (at least one) are starting or running a turn.
    Working {
        /// Sessions that are waking or active.
        sessions: u32,
    },
    /// Nothing runs and nobody waits.
    Idle,
}

/// The base picture of the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Glyph {
    /// The plain mark.
    Idle,
    /// The mark dimmed: the engine is starting.
    Starting,
    /// The mark with an activity dot.
    Working,
    /// The mark with a counter badge.
    Waiting,
    /// The mark with an exclamation badge.
    Error,
}

impl Glyph {
    /// Every glyph, for building the full icon set.
    pub const ALL: [Glyph; 5] = [
        Glyph::Idle,
        Glyph::Starting,
        Glyph::Working,
        Glyph::Waiting,
        Glyph::Error,
    ];
}

/// The counter drawn over the waiting icon.
///
/// The notification area has no badges of its own, so a count is a different
/// icon; capping it keeps the set finite and the digit legible at 16 px.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Badge {
    /// A single digit, 1 to [`MAX_BADGE_DIGIT`].
    Digit(u8),
    /// More than [`MAX_BADGE_DIGIT`].
    NinePlus,
}

impl Badge {
    /// The badge for `count`, or `None` for zero.
    pub fn for_count(count: u32) -> Option<Self> {
        match count {
            0 => None,
            // The guard keeps the value within one digit, so the cast is exact.
            n if n <= MAX_BADGE_DIGIT => Some(Self::Digit(n as u8)),
            _ => Some(Self::NinePlus),
        }
    }

    /// The text drawn inside the badge.
    pub fn label(self) -> String {
        match self {
            Self::Digit(n) => n.to_string(),
            Self::NinePlus => format!("{MAX_BADGE_DIGIT}+"),
        }
    }

    /// Every badge, for building the full icon set.
    pub fn all() -> impl Iterator<Item = Badge> {
        (1..=MAX_BADGE_DIGIT as u8)
            .map(Badge::Digit)
            .chain([Badge::NinePlus])
    }
}

/// Which icon to show: a glyph and, for the waiting state, a counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IconSpec {
    /// The base picture.
    pub glyph: Glyph,
    /// The counter, only ever present with [`Glyph::Waiting`].
    pub badge: Option<Badge>,
}

impl IconSpec {
    /// Every icon the tray can ask for: four plain glyphs and the waiting
    /// glyph with each counter.
    pub fn all() -> impl Iterator<Item = IconSpec> {
        Glyph::ALL
            .into_iter()
            .filter(|glyph| *glyph != Glyph::Waiting)
            .map(|glyph| IconSpec { glyph, badge: None })
            .chain(Badge::all().map(|badge| IconSpec {
                glyph: Glyph::Waiting,
                badge: Some(badge),
            }))
    }
}

impl TrayState {
    /// The icon for this state.
    pub fn icon(self) -> IconSpec {
        let (glyph, badge) = match self {
            Self::Starting => (Glyph::Starting, None),
            Self::Waiting { sessions } => (Glyph::Waiting, Badge::for_count(sessions)),
            Self::Error { .. } => (Glyph::Error, None),
            Self::Working { .. } => (Glyph::Working, None),
            Self::Idle => (Glyph::Idle, None),
        };
        IconSpec { glyph, badge }
    }

    /// The tooltip for this state in the language of `strings`.
    ///
    /// Windows cuts a notification-area tooltip at 127 characters; every
    /// line here is far shorter.
    pub fn tooltip(self, strings: &TrayStrings) -> String {
        let line = match self {
            Self::Starting => strings.starting.to_owned(),
            Self::Idle => strings.idle.to_owned(),
            Self::Working { sessions } => (strings.working)(sessions),
            Self::Waiting { sessions } => (strings.waiting)(sessions),
            Self::Error { sessions: 0 } => strings.engine_error.to_owned(),
            Self::Error { sessions } => (strings.failed)(sessions),
        };
        format!("{} — {line}", strings.app_name)
    }
}

/// What a menu item does when chosen.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MenuAction {
    /// Show the window (start it if it is not running).
    OpenWindow,
    /// Show the window on this session.
    OpenSession(SessionId),
    /// Show the window with a new, empty session.
    NewSession,
    /// Turn starting the engine at sign-in on or off.
    ToggleAutostart,
    /// Turn the notification-area icon off.
    ToggleIcon,
    /// Quit.
    Quit,
}

/// One row of the menu, as data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuItem {
    /// A clickable row.
    Action {
        /// Text of the row.
        label: String,
        /// What it does.
        action: MenuAction,
        /// `Some` for a row with a check mark, telling whether it is checked.
        checked: Option<bool>,
    },
    /// A dividing line.
    Separator,
}

/// Settings the menu reflects with check marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MenuChecks {
    /// Whether the engine starts at sign-in; `None` leaves the row out, for
    /// an engine that cannot change it (one running from a test home).
    pub autostart: Option<bool>,
    /// The icon is shown.
    pub icon: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Tracked {
    state: SessionState,
    title: String,
    /// Order in which the session first appeared; keeps the menu stable.
    seen: u64,
}

/// The icon's picture of the engine, built from [`TrayEvent`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayModel {
    starting: bool,
    engine_error: Option<String>,
    sessions: BTreeMap<SessionId, Tracked>,
    requests: BTreeMap<RequestId, SessionId>,
    next_seen: u64,
}

impl Default for TrayModel {
    fn default() -> Self {
        Self::new()
    }
}

impl TrayModel {
    /// A model for an engine that is still starting.
    pub fn new() -> Self {
        Self {
            starting: true,
            engine_error: None,
            sessions: BTreeMap::new(),
            requests: BTreeMap::new(),
            next_seen: 0,
        }
    }

    /// Takes one event into account.
    pub fn apply(&mut self, event: TrayEvent) {
        match event {
            TrayEvent::EngineStarting => {
                // A restart forgets everything: the engine will send the
                // current list again once it is ready.
                *self = Self::new();
            }
            TrayEvent::EngineReady => {
                self.starting = false;
                self.engine_error = None;
            }
            TrayEvent::EngineFailed(reason) => self.engine_error = Some(reason),
            TrayEvent::Session { id, state, title } => {
                if let Some(tracked) = self.sessions.get_mut(&id) {
                    tracked.state = state;
                    tracked.title = title;
                } else {
                    let seen = self.next_seen;
                    self.next_seen += 1;
                    self.sessions
                        .insert(id.clone(), Tracked { state, title, seen });
                }
                self.forget_if_at_rest(&id);
            }
            TrayEvent::SessionRemoved(id) => {
                self.sessions.remove(&id);
                self.requests.retain(|_, session| *session != id);
            }
            TrayEvent::RequestOpened { id, session } => {
                self.requests.insert(id, session);
            }
            TrayEvent::RequestClosed(id) => {
                if let Some(session) = self.requests.remove(&id) {
                    self.forget_if_at_rest(&session);
                }
            }
        }
    }

    /// Drops a session the icon no longer shows: at rest, with nothing
    /// waiting for the user. A long-lived engine would otherwise keep every
    /// session that ever woke.
    fn forget_if_at_rest(&mut self, id: &SessionId) {
        let at_rest = self.sessions.get(id).is_some_and(|tracked| {
            matches!(tracked.state, SessionState::Idle | SessionState::Asleep)
        });
        if at_rest && !self.requests.values().any(|session| session == id) {
            self.sessions.remove(id);
        }
    }

    /// The title of session `id` as last told, or `None` for a session the
    /// model has not heard of.
    pub fn title(&self, id: &SessionId) -> Option<&str> {
        self.sessions.get(id).map(|tracked| tracked.title.as_str())
    }

    /// The reason the engine reported for its own failure, if any.
    pub fn engine_error(&self) -> Option<&str> {
        self.engine_error.as_deref()
    }

    /// What the icon says now.
    pub fn state(&self) -> TrayState {
        if self.starting {
            return TrayState::Starting;
        }
        let waiting = count(self.waiting_ids().len());
        if waiting > 0 {
            return TrayState::Waiting { sessions: waiting };
        }
        let failed = self.count_in(|state| state == SessionState::Failed);
        if failed > 0 || self.engine_error.is_some() {
            return TrayState::Error { sessions: failed };
        }
        let working =
            self.count_in(|state| matches!(state, SessionState::Waking | SessionState::Active));
        if working > 0 {
            return TrayState::Working { sessions: working };
        }
        TrayState::Idle
    }

    /// Sessions waiting for the user, oldest first, as `(id, title)`.
    pub fn waiting_sessions(&self) -> Vec<(SessionId, String)> {
        let mut ids = self.waiting_ids();
        ids.sort_by_key(|id| self.sessions.get(*id).map_or(u64::MAX, |t| t.seen));
        ids.into_iter()
            .map(|id| {
                let title = self
                    .sessions
                    .get(id)
                    .map(|tracked| tracked.title.clone())
                    .unwrap_or_default();
                (id.clone(), title)
            })
            .collect()
    }

    /// The menu, top to bottom.
    pub fn menu(&self, strings: &TrayStrings, checks: MenuChecks) -> Vec<MenuItem> {
        let action = |label: &str, action: MenuAction, checked: Option<bool>| MenuItem::Action {
            label: label.to_owned(),
            action,
            checked,
        };
        let mut items = vec![action(strings.open, MenuAction::OpenWindow, None)];
        let waiting = self.waiting_sessions();
        if !waiting.is_empty() {
            items.push(MenuItem::Separator);
            for (id, title) in waiting.iter().take(MAX_WAITING_IN_MENU) {
                let label = if title.trim().is_empty() {
                    strings.untitled
                } else {
                    title
                };
                items.push(action(label, MenuAction::OpenSession(id.clone()), None));
            }
            let rest = waiting.len().saturating_sub(MAX_WAITING_IN_MENU);
            if rest > 0 {
                // "And N more" opens the window, where the full list is.
                items.push(action(
                    &(strings.more_waiting)(count(rest)),
                    MenuAction::OpenWindow,
                    None,
                ));
            }
        }
        items.push(MenuItem::Separator);
        items.push(action(strings.new_session, MenuAction::NewSession, None));
        items.push(MenuItem::Separator);
        if let Some(on) = checks.autostart {
            items.push(action(
                strings.autostart,
                MenuAction::ToggleAutostart,
                Some(on),
            ));
        }
        items.push(action(
            strings.show_icon,
            MenuAction::ToggleIcon,
            Some(checks.icon),
        ));
        items.push(MenuItem::Separator);
        items.push(action(strings.quit, MenuAction::Quit, None));
        items
    }

    /// Distinct sessions with at least one open request. A request for a
    /// session the model has not heard of still counts: the request is the
    /// stronger evidence, and the session row may simply arrive later.
    fn waiting_ids(&self) -> Vec<&SessionId> {
        let mut ids: Vec<&SessionId> = self.requests.values().collect();
        ids.sort();
        ids.dedup();
        ids
    }

    fn count_in(&self, wanted: impl Fn(SessionState) -> bool) -> u32 {
        count(
            self.sessions
                .values()
                .filter(|tracked| wanted(tracked.state))
                .count(),
        )
    }
}

/// Folds a whole sequence of events, starting from a fresh model.
pub fn state_after(events: impl IntoIterator<Item = TrayEvent>) -> TrayState {
    let mut model = TrayModel::new();
    for event in events {
        model.apply(event);
    }
    model.state()
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests;

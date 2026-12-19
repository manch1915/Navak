//! The agents' subscription limits as the window shows them (protocol 1.26,
//! `limits.*`), without GPUI: what the engine last said, how old it is, the
//! quiet gauge of the status bar, the disclosure with every window, and the
//! line a queue held by a limit shows.
//!
//! The window reads `limits.get` on every connection and when the
//! disclosure opens. From then on an engine of 1.28 sends every
//! `limits.changed` to the window (`engine.subscribe`,
//! [`LimitsBoard::set_engine_events`]). An older engine sends it only to a
//! connection that follows a session, so with it the window also reads at
//! most once per [`REREAD_EVERY`] when the session list or a session's
//! runtime changes (a turn that ended may have brought new values).
//!
//! Ages are counted from the moment a value reached the window plus the age
//! the engine gave it then, so a clock that differs between the two never
//! makes a value look newer than it is.

mod providers;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;
pub mod words;

use navak_core::limits::{LimitState, LimitWindow};
use navak_core::model::{AgentKind, Timestamp};
use navak_core::provider::ProviderId;
use navak_ipc::{AgentLimits, LimitWindowView, LimitsView};

use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

/// Requests of the limits are numbered from here: above the history
/// search's (which never reach this far), below the tool rules'.
pub const LIMITS_REQUESTS: u64 = crate::history_search::SEARCH_REQUESTS + (1 << 48);

/// Reads asked for by a change elsewhere come no more often than this, in
/// milliseconds.
pub const REREAD_EVERY: i64 = 60_000;

/// A value older than this, in milliseconds, is marked as old: agents send
/// limits only along with turns, so a quiet hour leaves the share behind.
pub const STALE_AFTER: i64 = 60 * 60_000;

/// How often the open disclosure redraws its "in N min" and ages.
pub const TICK: std::time::Duration = std::time::Duration::from_secs(60);

/// An answer of `limits.get` as the bridge hands it over. The protocol's
/// type has no `Eq` (shares are floats); the panel's answers need it, and a
/// share that is not a number is never compared for anything but drawing.
#[derive(Clone, Debug, PartialEq)]
pub struct Read(pub LimitsView);

impl Eq for Read {}

/// How a gauge, an account or a window reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tone {
    /// Below the warning threshold.
    Normal,
    /// Past the warning threshold.
    Warning,
    /// Past the pause threshold, or the agent refused work.
    Paused,
}

impl From<LimitState> for Tone {
    fn from(state: LimitState) -> Self {
        match state {
            LimitState::Normal => Self::Normal,
            LimitState::Warning => Self::Warning,
            LimitState::Paused => Self::Paused,
        }
    }
}

/// Why there is nothing (or nothing new) to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The engine is older than 1.26.
    Unsupported,
    /// The last read failed.
    Failed(ActionError),
}

/// What the disclosure shows as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// No answer came yet.
    Loading,
    /// The engine has no limits.
    Unsupported,
    /// The read failed and nothing was read before.
    Failed(ActionError),
    /// The engine answered and no agent reported anything yet.
    Empty,
    /// One or more accounts.
    Accounts,
}

/// The status bar's gauge of one agent.
#[derive(Clone, Debug, PartialEq)]
pub struct Gauge {
    /// The agent.
    pub agent: AgentKind,
    /// A named subscription profile from an engine before 1.32.
    pub profile: Option<String>,
    /// The share of the tightest current window, 0 to 100; none when no
    /// current window has a share.
    pub percent: Option<u8>,
    /// The account's state.
    pub tone: Tone,
    /// When the pause ends by itself (Unix ms), while paused.
    pub resume_at: Option<Timestamp>,
    /// The value is old or every window has reset since.
    pub stale: bool,
}

/// One window of an account, ready to be put in words.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowRow {
    /// Which window.
    pub window: LimitWindow,
    /// The share used, 0.0 to 1.0, when reported and a number.
    pub used: Option<f64>,
    /// What this window alone puts the account in.
    pub tone: Tone,
    /// When the window resets, Unix ms.
    pub resets_at: Option<Timestamp>,
    /// False once the window has reset: the share is the old window's.
    pub current: bool,
    /// How old the value is now, in ms.
    pub age: i64,
    /// Older than [`STALE_AFTER`].
    pub stale: bool,
}

/// One account in the disclosure.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountRow {
    /// The agent.
    pub agent: AgentKind,
    /// A named subscription profile from an engine before 1.32.
    pub profile: Option<String>,
    /// The account's state.
    pub tone: Tone,
    /// Queued messages of the agent wait now.
    pub queue_held: bool,
    /// When the pause ends by itself, Unix ms.
    pub resume_at: Option<Timestamp>,
    /// The agent refused work for a used-up limit.
    pub refused: bool,
    /// The windows, five-hour first, then the week, then the others by name.
    pub windows: Vec<WindowRow>,
    /// The age of the freshest window, in ms; none without windows.
    pub age: Option<i64>,
    /// Every value is old or describes a window that has reset.
    pub stale: bool,
}

/// What a queue held by a limit says about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitHold {
    /// The agent whose limit holds the queue.
    pub agent: AgentKind,
    /// When the hold ends by itself, Unix ms; none when only fresh data ends it.
    pub resume_at: Option<Timestamp>,
}

impl From<navak_ipc::LimitHold> for LimitHold {
    fn from(hold: navak_ipc::LimitHold) -> Self {
        Self {
            agent: hold.agent,
            resume_at: hold.resume_at,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Account {
    limits: AgentLimits,
    /// When the value reached the window, Unix ms.
    arrived: Timestamp,
}

impl Account {
    fn age_of(&self, window: &LimitWindowView, now: Timestamp) -> i64 {
        window
            .age_ms
            .max(0)
            .saturating_add(now.saturating_sub(self.arrived).max(0))
    }
}

/// The thresholds the engine works with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thresholds {
    /// Percent from which the user is warned.
    pub warn: u8,
    /// Percent from which queued messages wait.
    pub pause: u8,
    /// Whether the engine holds the queue at all.
    pub pause_queue: bool,
}

/// The window's knowledge of the limits. See the module documentation.
#[derive(Debug, Default)]
pub struct LimitsBoard {
    accounts: Vec<Account>,
    catalog: Option<Vec<providers::Provider>>,
    catalog_read: Option<RequestId>,
    catalog_failed: bool,
    thresholds: Option<Thresholds>,
    /// An answer of `limits.get` came on some connection.
    loaded: bool,
    problem: Option<Problem>,
    reading: Option<RequestId>,
    read_again: bool,
    last_read: Option<Timestamp>,
    next_request: u64,
    open: bool,
    /// Every `limits.changed` reaches the window (protocol 1.28).
    engine_events: bool,
}

impl LimitsBoard {
    /// Nothing known yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether an answer is the limits'.
    pub fn owns(request: RequestId) -> bool {
        (LIMITS_REQUESTS..crate::rules::RULES_REQUESTS).contains(&request.0)
    }

    // --- Reading -----------------------------------------------------------------

    /// The link is up: read now, whatever was read before.
    pub fn on_connected(&mut self, now: Timestamp) -> Option<PanelRequest> {
        self.catalog = None;
        self.catalog_read = None;
        self.catalog_failed = false;
        if self.problem == Some(Problem::Unsupported) {
            // Another engine may answer this connection.
            self.problem = None;
        }
        self.read(now)
    }

    /// Whether every `limits.changed` reaches the window
    /// (`engine.subscribe`, protocol 1.28): no read is then needed between
    /// connections.
    pub fn set_engine_events(&mut self, on: bool) {
        self.engine_events = on;
    }

    /// Something that may come with new values happened: read unless a read
    /// went less than [`REREAD_EVERY`] ago, or the engine's events keep the
    /// window current anyway.
    pub fn maybe_refresh(&mut self, now: Timestamp) -> Option<PanelRequest> {
        if self.engine_events || self.problem == Some(Problem::Unsupported) {
            return None;
        }
        if self
            .last_read
            .is_some_and(|at| now.saturating_sub(at) < REREAD_EVERY)
        {
            return None;
        }
        self.read(now)
    }

    /// Reads now; while a read is under way, once more after it.
    pub fn read(&mut self, now: Timestamp) -> Option<PanelRequest> {
        if self.reading.is_some() {
            self.read_again = true;
            return None;
        }
        self.last_read = Some(now);
        self.next_request += 1;
        let request = RequestId(LIMITS_REQUESTS + self.next_request);
        self.reading = Some(request);
        Some(PanelRequest {
            request,
            op: PanelOp::LimitsGet,
        })
    }

    /// The engine answered a read; a read asked for meanwhile goes now.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        now: Timestamp,
    ) -> Option<PanelRequest> {
        if self.catalog_read == Some(request) {
            self.take_catalog(outcome);
            return None;
        }
        if self.reading != Some(request) {
            return None;
        }
        self.reading = None;
        match outcome {
            Ok(PanelReply::Limits(read)) => self.take_view(read.0, now),
            Ok(PanelReply::LimitsUnsupported) => {
                self.accounts.clear();
                self.loaded = false;
                self.thresholds = None;
                self.problem = Some(Problem::Unsupported);
                self.read_again = false;
                return None;
            }
            Ok(_) => {}
            Err(error) => self.problem = Some(Problem::Failed(error)),
        }
        if std::mem::take(&mut self.read_again) {
            return self.read(now);
        }
        None
    }

    fn take_view(&mut self, view: LimitsView, now: Timestamp) {
        self.loaded = true;
        self.problem = None;
        self.thresholds = Some(Thresholds {
            warn: view.warn_percent,
            pause: view.pause_percent,
            pause_queue: view.pause_queue,
        });
        self.accounts = view
            .accounts
            .into_iter()
            .map(|limits| Account {
                limits,
                arrived: now,
            })
            .collect();
    }

    /// `limits.changed`: one account as it is now.
    pub fn on_changed(&mut self, limits: AgentLimits, now: Timestamp) {
        let account = Account {
            limits,
            arrived: now,
        };
        match self.accounts.iter_mut().find(|known| {
            known.limits.agent == account.limits.agent
                && known.limits.profile == account.limits.profile
                && providers::custom_id(&known.limits) == providers::custom_id(&account.limits)
        }) {
            Some(known) => *known = account,
            None => self.accounts.push(account),
        }
        if self.problem == Some(Problem::Unsupported) {
            self.problem = None;
        }
    }

    // --- The disclosure --------------------------------------------------------

    /// Whether the disclosure is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the disclosure and reads fresh values.
    pub fn open(&mut self, now: Timestamp) -> Vec<PanelRequest> {
        self.open = true;
        if self.problem == Some(Problem::Unsupported) {
            return Vec::new();
        }
        self.read(now)
            .into_iter()
            .chain(self.read_catalog())
            .collect()
    }

    /// Closes the disclosure.
    pub fn close(&mut self) {
        self.open = false;
        self.catalog_read = None;
    }

    // --- What is shown -----------------------------------------------------------

    /// The thresholds, once the engine named them.
    pub fn thresholds(&self) -> Option<Thresholds> {
        self.thresholds
    }

    /// Why nothing new is shown, if so.
    pub fn problem(&self) -> Option<Problem> {
        self.problem
    }

    /// What the disclosure shows as a whole.
    pub fn shown(&self) -> Shown {
        if self.has_disclosure_rows() {
            return Shown::Accounts;
        }
        match self.problem {
            Some(Problem::Unsupported) => Shown::Unsupported,
            Some(Problem::Failed(error)) => Shown::Failed(error),
            None if self.loaded => Shown::Empty,
            None => Shown::Loading,
        }
    }

    /// The agents that reported nothing yet, while others did or the engine
    /// answered.
    pub fn silent_agents(&self) -> Vec<AgentKind> {
        if !self.loaded && self.accounts.is_empty() {
            return Vec::new();
        }
        [AgentKind::Claude, AgentKind::Codex]
            .into_iter()
            .filter(|agent| {
                !self
                    .accounts
                    .iter()
                    .any(|a| a.limits.agent == *agent && a.limits.provider.is_none())
            })
            .collect()
    }

    /// The status bar's gauges: one per agent with data, Claude first.
    pub fn gauges(&self, now: Timestamp) -> Vec<Gauge> {
        let mut gauges: Vec<Gauge> = self
            .rows(now)
            .into_iter()
            .map(|row| Gauge {
                agent: row.agent,
                profile: row.profile,
                percent: tightest(&row.windows).and_then(|w| w.used).map(percent),
                tone: row.tone,
                resume_at: row.resume_at,
                stale: row.stale,
            })
            .collect();
        gauges.sort_by_key(|gauge| agent_order(gauge.agent));
        gauges
    }

    /// Subscription rows for the global status bar, Claude first.
    pub fn rows(&self, now: Timestamp) -> Vec<AccountRow> {
        let mut rows: Vec<AccountRow> = self
            .accounts
            .iter()
            .filter(|account| account.limits.provider.is_none())
            .map(|account| account_row(account, now))
            .collect();
        rows.sort_by_key(|row| agent_order(row.agent));
        rows
    }

    fn account_for(&self, agent: AgentKind, provider: Option<&ProviderId>) -> Option<&Account> {
        let mut accounts = self.accounts.iter().filter(|account| {
            account.limits.agent == agent && providers::custom_id(&account.limits) == provider
        });
        let account = accounts.next()?;
        // Older engines could return several profiles without identifying the
        // session's profile. A share or a hold must refer to a single account.
        accounts.next().is_none().then_some(account)
    }

    /// The limit windows of the account running the focused session, when reported.
    pub fn session_row(
        &self,
        agent: AgentKind,
        provider: Option<&ProviderId>,
        now: Timestamp,
    ) -> Option<AccountRow> {
        self.account_for(agent, provider)
            .filter(|a| {
                a.limits
                    .provider
                    .as_ref()
                    .is_none_or(|p| p.data.is_reported())
            })
            .map(|a| account_row(a, now))
    }

    /// What holds the queue of a session on the subscription, if its limit does.
    pub fn hold_for(&self, agent: AgentKind) -> Option<LimitHold> {
        let account = self.account_for(agent, None)?;
        account.limits.queue_held.then_some(LimitHold {
            agent,
            resume_at: account.limits.resume_at,
        })
    }

    /// Whether some account is paused: the disclosure then has a line to
    /// count down.
    pub fn any_paused(&self) -> bool {
        self.accounts
            .iter()
            .any(|account| account.limits.state == LimitState::Paused)
    }
}

fn agent_order(agent: AgentKind) -> u8 {
    match agent {
        AgentKind::Claude => 0,
        AgentKind::Codex => 1,
        AgentKind::Other(_) => 2,
    }
}

fn window_order(window: &LimitWindow) -> (u8, String) {
    match window {
        LimitWindow::FiveHour => (0, String::new()),
        LimitWindow::Week => (1, String::new()),
        LimitWindow::Other(name) => (2, name.clone()),
    }
}

fn named_profile(limits: &AgentLimits) -> Option<&str> {
    (!limits.profile.is_empty() && limits.profile != navak_ipc::LIMITS_PROFILE)
        .then_some(limits.profile.as_str())
}

/// A share that is a number, kept within 0 and 1: a newer engine or a
/// confused agent may send more than a whole window.
pub fn clean_share(used: Option<f64>) -> Option<f64> {
    used.filter(|share| share.is_finite())
        .map(|share| share.clamp(0.0, 1.0))
}

/// A share in whole percent.
pub fn percent(share: f64) -> u8 {
    // The share is clamped to 0..=1, so the cast never cuts.
    (clean_share(Some(share)).unwrap_or(0.0) * 100.0).round() as u8
}

/// The window closest to its limit among the current ones with a share; on
/// a tie, the one that resets later (it holds longer).
pub fn tightest(windows: &[WindowRow]) -> Option<&WindowRow> {
    windows
        .iter()
        .filter(|window| window.current && window.used.is_some())
        .max_by(|a, b| {
            let (ua, ub) = (a.used.unwrap_or(0.0), b.used.unwrap_or(0.0));
            ua.total_cmp(&ub).then_with(|| {
                a.resets_at
                    .unwrap_or(i64::MAX)
                    .cmp(&b.resets_at.unwrap_or(i64::MAX))
            })
        })
}

fn account_row(account: &Account, now: Timestamp) -> AccountRow {
    let limits = &account.limits;
    let mut windows: Vec<WindowRow> = limits
        .windows
        .iter()
        .map(|window| {
            let age = account.age_of(window, now);
            let resets_at = window.resets_at.map(|secs| secs.saturating_mul(1000));
            // The engine's `current` was true when it sent the value; the
            // window may have reset since.
            let current = window.current && resets_at.is_none_or(|at| at > now);
            WindowRow {
                window: window.window.clone(),
                used: clean_share(window.used),
                tone: if current {
                    Tone::from(window.state)
                } else {
                    Tone::Normal
                },
                resets_at,
                current,
                age,
                stale: age > STALE_AFTER,
            }
        })
        .collect();
    windows.sort_by_key(|window| window_order(&window.window));
    let age = windows.iter().map(|window| window.age).min();
    let stale = !windows.is_empty() && windows.iter().all(|window| window.stale || !window.current);
    AccountRow {
        agent: limits.agent,
        profile: named_profile(limits).map(str::to_owned),
        tone: if limits.queue_held {
            Tone::Paused
        } else {
            Tone::from(limits.state)
        },
        queue_held: limits.queue_held,
        resume_at: limits.resume_at,
        refused: limits.rejection.is_some(),
        windows,
        age,
        stale,
    }
}

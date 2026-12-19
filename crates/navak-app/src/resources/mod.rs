//! The resource panel without the interface: what each session, each MCP
//! server and the engine cost, as a tree "group → processes", sorted, with
//! totals, the change since the previous snapshot, and the actions "sleep"
//! and "kill" on a session.
//!
//! Like the MCP panel ([`crate::mcp_panel`]) the model makes no calls and
//! owns no timer: [`ResourcesPanel::tick`] says when `resources.snapshot` is
//! due. It is due only while the panel shows, and never sooner than
//! [`POLL_MS`] after the previous ask: a snapshot costs the engine about
//! 10 ms of one core. Closed, the panel lets the snapshot go.
//!
//! Killing is destructive: it takes two steps, [`ResourcesPanel::ask_kill`]
//! (the view asks to confirm) and [`ResourcesPanel::confirm_kill`]. The same
//! two steps end one process of a session's tree
//! ([`ResourcesPanel::ask_kill_process`], `resources.kill`).
//!
//! With an engine of protocol 1.40 the panel follows `resources.subscribe`
//! instead of polling: [`ResourcesPanel::subscribe`] when it shows,
//! [`ResourcesPanel::unsubscribe`] when it closes, and each
//! `resources.update` goes to [`ResourcesPanel::on_update`]. An older engine
//! refuses the subscription and the panel polls as before.

pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;

use std::collections::{HashMap, HashSet};

use navak_core::mcp::ServerName;
use navak_core::model::{
    KillOutcome, ProcessInfo, ResourceTotals, SessionId, SessionResources, Timestamp,
};
use navak_ipc::ResourceSnapshot;

use crate::engine::{
    ActionError, PanelOp, PanelReply, PanelRequest, RESOURCE_PANEL_REQUESTS, RequestId, TailRefusal,
};

/// Snapshots are asked for at most this often, and only while the panel
/// shows.
pub const POLL_MS: i64 = 2_000;

/// The interval the panel asks of `resources.subscribe`.
pub const SUBSCRIBE_MS: u32 = 2_000;

/// Requests of the client replies are numbered from here: a slice of the
/// resource panel's range, which counts up from its start.
pub const REPLIES_REQUESTS: u64 = RESOURCE_PANEL_REQUESTS + (1 << 55);

/// Requests of the git panel's `gh` calls are numbered from here.
pub const GH_REQUESTS: u64 = REPLIES_REQUESTS + (1 << 54);

/// Requests of the compatibility check are numbered from here, up to the
/// overview cards' range.
pub const COMPAT_REQUESTS: u64 = GH_REQUESTS + (1 << 53);

/// One process of a session's tree, as the panel showed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessTarget {
    /// The session whose tree holds it.
    pub session: SessionId,
    /// Its id.
    pub pid: u32,
    /// Its image name, as the system gave it.
    pub name: String,
    /// When it was created, as the snapshot showed it: the engine ends this process only,
    /// never a later one that reuses the pid.
    pub created_at: Option<u64>,
}

/// What came of ending one process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessOutcome {
    /// It ended.
    Ended,
    /// It had ended already, or is not in the session's tree (`not_found`).
    Gone,
    /// The id belongs to another process now, or the engine could not end
    /// it (`conflict`): the engine's words.
    Conflict(String),
    /// The engine does not end itself (`bad_request`).
    EngineItself,
    /// The engine is older than `resources.kill`.
    Unsupported,
    /// The call failed.
    Failed(ActionError),
}

/// How the panel gets its snapshots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Feed {
    /// By polling `resources.snapshot`.
    #[default]
    Off,
    /// `resources.subscribe` is under way.
    Asking(RequestId),
    /// The engine sends `resources.update`.
    On,
    /// The engine refused the subscription: polling, until the link is up
    /// again.
    Unsupported,
}

/// A snapshot older than this is called stale: the engine stopped answering
/// or the link is down.
pub const STALE_MS: i64 = 6_000;

/// The engine's memory budget at rest (`docs/ARCHITECTURE.md`, «Бюджеты»).
pub const ENGINE_BUDGET_BYTES: u64 = 40 * 1024 * 1024;

/// Whose processes a group holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Group {
    /// A session's agent and what it started.
    Session(SessionId),
    /// An MCP server of the gateway.
    Mcp(ServerName),
    /// The engine process.
    Engine,
}

/// One group of the snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Whose.
    pub group: Group,
    /// Its processes, root first, each with its depth under the root.
    pub processes: Vec<(ProcessInfo, u8)>,
    /// What they cost together.
    pub totals: ResourceTotals,
    /// Processor time the group used so far, in milliseconds: the session's
    /// job counts processes that have ended, too.
    pub cpu_time_ms: u64,
    /// Share of one core since the previous snapshot, in tenths of a
    /// percent; `None` for the first snapshot of the group.
    pub cpu_permille: Option<u32>,
    /// Memory change since the previous snapshot, in bytes.
    pub memory_delta: Option<i64>,
    /// Share of one core of each process since the previous snapshot, in
    /// tenths of a percent, in the order of `processes`; `None` for a
    /// process seen for the first time.
    pub process_permille: Vec<Option<u32>>,
}

impl Entry {
    /// The memory the group is judged by: the private working set when the
    /// engine reports it (what closing it gives back), else the working set.
    pub fn memory(&self) -> u64 {
        if self.totals.private_working_set_bytes > 0 {
            self.totals.private_working_set_bytes
        } else {
            self.totals.working_set_bytes
        }
    }
}

/// The memory a process is judged by, as [`Entry::memory`].
pub fn process_memory(process: &ProcessInfo) -> u64 {
    process
        .private_working_set_bytes
        .filter(|bytes| *bytes > 0)
        .unwrap_or(process.working_set_bytes)
}

/// How the groups are ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortKey {
    /// Most memory first.
    #[default]
    Memory,
    /// Most processor first.
    Cpu,
    /// Most processes first.
    Processes,
}

impl SortKey {
    /// The next order, round.
    pub fn next(self) -> Self {
        match self {
            Self::Memory => Self::Cpu,
            Self::Cpu => Self::Processes,
            Self::Processes => Self::Memory,
        }
    }
}

/// One line of the table: a group, or a process of an opened group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// The group at this index of [`ResourcesPanel::entries`].
    Group(usize),
    /// A process of an opened group.
    Process {
        /// The group's index.
        entry: usize,
        /// The process's index in the group.
        process: usize,
    },
}

/// An action on a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionAct {
    /// `sessions.sleep`.
    Sleep,
    /// `sessions.kill`.
    Kill,
}

/// What came of an action on a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActOutcome {
    /// Asleep now.
    Slept,
    /// What `sessions.kill` did.
    Killed(KillOutcome),
    /// The engine refused or failed it.
    Failed(SessionAct, ActionError),
}

/// How the panel's data stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    /// Nothing read yet.
    Loading,
    /// The newest snapshot is recent.
    Fresh,
    /// The newest snapshot is this many seconds old, or the last read
    /// failed with the error.
    Stale {
        /// Seconds since the newest snapshot came; `None` without one.
        age_secs: Option<i64>,
        /// Why the last read failed, if it did.
        error: Option<ActionError>,
    },
}

/// The panel. See the module documentation.
#[derive(Debug, Default)]
pub struct ResourcesPanel {
    visible: bool,
    entries: Vec<Entry>,
    lines: Vec<Line>,
    total: ResourceTotals,
    taken_at: Option<Timestamp>,
    took_us: Option<u64>,
    system_processes: Option<u32>,
    received_at: Option<i64>,
    asked_at: Option<i64>,
    reading: Option<RequestId>,
    error: Option<ActionError>,
    /// Processor time and memory of each group in the previous snapshot,
    /// with that snapshot's time.
    previous: HashMap<Group, (u64, u64)>,
    /// Processor time of each process in the previous snapshot, by its pid
    /// and creation time (a reused pid is another process).
    previous_processes: HashMap<(u32, Option<u64>), u64>,
    previous_at: Option<Timestamp>,
    sort: SortKey,
    expanded: HashSet<Group>,
    selected: Option<Group>,
    confirm: Option<SessionId>,
    running: HashMap<SessionId, (SessionAct, RequestId)>,
    outcomes: HashMap<SessionId, ActOutcome>,
    /// The session of the last action asked for.
    last_acted: Option<SessionId>,
    polls: u64,
    next_request: u64,
    /// The highlighted process of the highlighted group, by its id.
    selected_process: Option<u32>,
    /// The process whose end waits for confirmation.
    confirm_process: Option<ProcessTarget>,
    /// The process being ended.
    process_running: Option<(ProcessTarget, RequestId)>,
    /// What came of the last process ended.
    process_outcome: Option<(ProcessTarget, ProcessOutcome)>,
    /// How snapshots come.
    feed: Feed,
    /// A snapshot is due at once (after ending a process).
    refresh_due: bool,
}

impl ResourcesPanel {
    /// Nothing read, panel closed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a request is this panel's.
    pub fn owns(request: RequestId) -> bool {
        (RESOURCE_PANEL_REQUESTS..REPLIES_REQUESTS).contains(&request.0)
    }

    fn request(&mut self, op: PanelOp) -> PanelRequest {
        self.next_request += 1;
        PanelRequest {
            request: RequestId(RESOURCE_PANEL_REQUESTS + self.next_request),
            op,
        }
    }

    /// Whether the panel shows.
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// Snapshots asked for so far: the check counts them.
    pub fn polls(&self) -> u64 {
        self.polls
    }

    /// The groups, in the chosen order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The lines of the table: groups and the processes of opened ones.
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// Everything together: the engine's own total when it gives one.
    pub fn total(&self) -> ResourceTotals {
        self.total
    }

    /// How long the engine took for the snapshot, in microseconds.
    pub fn took_us(&self) -> Option<u64> {
        self.took_us
    }

    /// How many processes the system listed.
    pub fn system_processes(&self) -> Option<u32> {
        self.system_processes
    }

    /// The order.
    pub fn sort(&self) -> SortKey {
        self.sort
    }

    /// The highlighted group.
    pub fn selected(&self) -> Option<&Group> {
        self.selected.as_ref()
    }

    /// The highlighted process, when its line shows.
    pub fn selected_process(&self) -> Option<&ProcessInfo> {
        let pid = self.selected_process?;
        let group = self.selected.as_ref()?;
        if !self.expanded.contains(group) {
            return None;
        }
        self.entries
            .iter()
            .find(|entry| &entry.group == group)?
            .processes
            .iter()
            .map(|(info, _)| info)
            .find(|info| info.pid == pid)
    }

    /// The line of the highlight: the process's when one is highlighted,
    /// else the group's.
    pub fn selected_line(&self) -> Option<usize> {
        let group = self.selected.as_ref()?;
        let process = self.selected_process.and_then(|pid| {
            self.lines.iter().position(|line| match line {
                Line::Process { entry, process } => {
                    &self.entries[*entry].group == group
                        && self.entries[*entry].processes[*process].0.pid == pid
                }
                Line::Group(_) => false,
            })
        });
        process.or_else(|| {
            self.lines.iter().position(|line| match line {
                Line::Group(entry) => &self.entries[*entry].group == group,
                Line::Process { .. } => false,
            })
        })
    }

    /// The process whose end waits for confirmation.
    pub fn confirming_process(&self) -> Option<&ProcessTarget> {
        self.confirm_process.as_ref()
    }

    /// The process being ended.
    pub fn process_running(&self) -> Option<&ProcessTarget> {
        self.process_running.as_ref().map(|(target, _)| target)
    }

    /// What came of the last process ended.
    pub fn process_outcome(&self) -> Option<&(ProcessTarget, ProcessOutcome)> {
        self.process_outcome.as_ref()
    }

    /// How snapshots come.
    pub fn feed(&self) -> Feed {
        self.feed
    }

    /// Whether `group` shows its processes.
    pub fn is_expanded(&self, group: &Group) -> bool {
        self.expanded.contains(group)
    }

    /// The session whose kill waits for confirmation.
    pub fn confirming(&self) -> Option<&SessionId> {
        self.confirm.as_ref()
    }

    /// The action under way on `session`.
    pub fn running(&self, session: &SessionId) -> Option<SessionAct> {
        self.running.get(session).map(|(act, _)| *act)
    }

    /// What the last action on `session` came to.
    pub fn outcome(&self, session: &SessionId) -> Option<ActOutcome> {
        self.outcomes.get(session).copied()
    }

    /// The session of the last action and what it came to so far: the
    /// session's row may be gone by then (asleep, killed).
    pub fn last_action(&self) -> Option<(&SessionId, Option<ActOutcome>)> {
        let session = self.last_acted.as_ref()?;
        Some((session, self.outcomes.get(session).copied()))
    }

    /// The engine's group and whether it is over its budget.
    pub fn engine_over_budget(&self) -> Option<bool> {
        self.entries
            .iter()
            .find(|entry| entry.group == Group::Engine)
            .map(|entry| entry.memory() > ENGINE_BUDGET_BYTES)
    }

    /// How the data stands at `now`.
    pub fn freshness(&self, now: i64) -> Freshness {
        let Some(received) = self.received_at else {
            return match self.error {
                Some(error) => Freshness::Stale {
                    age_secs: None,
                    error: Some(error),
                },
                None => Freshness::Loading,
            };
        };
        let age = now - received;
        if self.error.is_some() || age > STALE_MS {
            Freshness::Stale {
                age_secs: Some(age / 1_000),
                error: self.error,
            }
        } else {
            Freshness::Fresh
        }
    }

    /// The panel shows resources now.
    pub fn show(&mut self, now: i64) -> Option<PanelRequest> {
        self.visible = true;
        self.tick(now)
    }

    /// The panel no longer shows them: nothing is asked any more and the
    /// snapshot is let go.
    pub fn hide(&mut self) {
        self.visible = false;
        self.entries = Vec::new();
        self.lines = Vec::new();
        self.previous = HashMap::new();
        self.previous_processes = HashMap::new();
        self.previous_at = None;
        self.received_at = None;
        self.error = None;
        self.confirm = None;
        self.confirm_process = None;
        self.selected_process = None;
        self.refresh_due = false;
        let last = self.last_acted.as_ref();
        self.outcomes.retain(|kept, _| Some(kept) == last);
    }

    /// Asks the engine to send snapshots while the panel shows; `None` when
    /// it is asked already, it refused before, or the panel is closed.
    pub fn subscribe(&mut self) -> Option<PanelRequest> {
        if !self.visible || self.feed != Feed::Off {
            return None;
        }
        let request = self.request(PanelOp::ResourcesSubscribe(SUBSCRIBE_MS));
        self.feed = Feed::Asking(request.request);
        Some(request)
    }

    /// Lets the engine stop sending snapshots; `None` when none were asked.
    pub fn unsubscribe(&mut self) -> Option<PanelRequest> {
        match self.feed {
            Feed::Asking(_) | Feed::On => {
                self.feed = Feed::Off;
                Some(self.request(PanelOp::ResourcesUnsubscribe))
            }
            Feed::Off | Feed::Unsupported => None,
        }
    }

    /// The link to the engine came up again: a subscription is gone with
    /// the old connection, and a newer engine may take one now.
    pub fn link_restored(&mut self) {
        self.feed = Feed::Off;
    }

    /// `resources.update` came at `now`.
    pub fn on_update(&mut self, snapshot: ResourceSnapshot, now: i64) {
        if !self.visible || matches!(self.feed, Feed::Off | Feed::Unsupported) {
            return;
        }
        self.error = None;
        self.apply(snapshot, now);
    }

    /// A moment passed at `now`: a snapshot, if one is due. With the
    /// engine sending them, only one asked for after ending a process.
    pub fn tick(&mut self, now: i64) -> Option<PanelRequest> {
        if !self.visible || self.reading.is_some() {
            return None;
        }
        let followed = matches!(self.feed, Feed::Asking(_) | Feed::On);
        if !self.refresh_due && (followed || self.asked_at.is_some_and(|at| now - at < POLL_MS)) {
            return None;
        }
        self.refresh_due = false;
        self.asked_at = Some(now);
        self.polls += 1;
        let request = self.request(PanelOp::Resources);
        self.reading = Some(request.request);
        Some(request)
    }

    /// Orders by the next key.
    pub fn cycle_sort(&mut self) {
        self.sort = self.sort.next();
        self.arrange();
    }

    /// Orders by `key`.
    pub fn set_sort(&mut self, key: SortKey) {
        self.sort = key;
        self.arrange();
    }

    /// Moves the highlight one line down or up: groups, and the processes
    /// of an opened group.
    pub fn step(&mut self, forward: bool) {
        if self.lines.is_empty() {
            self.selected = None;
            self.selected_process = None;
            return;
        }
        let current = self.selected_line();
        let last = self.lines.len() - 1;
        let at = match (current, forward) {
            (None, true) => 0,
            (None, false) => last,
            (Some(i), true) => (i + 1).min(last),
            (Some(i), false) => i.saturating_sub(1),
        };
        match self.lines[at] {
            Line::Group(entry) => {
                self.selected = Some(self.entries[entry].group.clone());
                self.selected_process = None;
            }
            Line::Process { entry, process } => {
                self.selected = Some(self.entries[entry].group.clone());
                self.selected_process = Some(self.entries[entry].processes[process].0.pid);
            }
        }
        self.drop_stale_confirm();
    }

    /// The confirmation names the session or the process it was asked
    /// for; with the highlight elsewhere it would confirm something not in
    /// view.
    fn drop_stale_confirm(&mut self) {
        if self
            .confirm
            .as_ref()
            .is_some_and(|session| self.selected != Some(Group::Session(session.clone())))
        {
            self.confirm = None;
        }
        if self.confirm_process.as_ref().is_some_and(|target| {
            self.selected != Some(Group::Session(target.session.clone()))
                || self.selected_process != Some(target.pid)
        }) {
            self.confirm_process = None;
        }
    }

    /// Highlights `group`.
    pub fn select(&mut self, group: &Group) {
        if self.entries.iter().any(|entry| &entry.group == group) {
            self.selected = Some(group.clone());
            self.selected_process = None;
            self.drop_stale_confirm();
        }
    }

    /// Highlights process `pid` of `group` (a click on its line).
    pub fn select_process(&mut self, group: &Group, pid: u32) {
        let present = self.entries.iter().any(|entry| {
            &entry.group == group && entry.processes.iter().any(|(info, _)| info.pid == pid)
        });
        if present {
            self.selected = Some(group.clone());
            self.selected_process = Some(pid);
            self.drop_stale_confirm();
        }
    }

    /// The highlighted process as a target to end: only a session's.
    fn process_target(&self) -> Option<ProcessTarget> {
        let Some(Group::Session(session)) = self.selected.as_ref() else {
            return None;
        };
        let info = self.selected_process()?;
        Some(ProcessTarget {
            session: session.clone(),
            pid: info.pid,
            name: info.name.clone(),
            created_at: info.created_at,
        })
    }

    /// Whether the highlighted process can be ended now.
    pub fn can_end_process(&self) -> bool {
        self.process_running.is_none() && self.process_target().is_some()
    }

    /// Asks to confirm ending the highlighted process; nothing goes out
    /// yet. Only a process of a session's tree: the engine ends no other.
    pub fn ask_kill_process(&mut self) -> bool {
        if self.process_running.is_some() {
            return false;
        }
        let Some(target) = self.process_target() else {
            return false;
        };
        self.confirm = None;
        self.confirm_process = Some(target);
        true
    }

    /// A press on the end button drawn for process `pid` of `session`.
    pub fn press_kill_process(&mut self, session: &SessionId, pid: u32) -> bool {
        self.select_process(&Group::Session(session.clone()), pid);
        if self.selected_process != Some(pid) {
            return false;
        }
        self.ask_kill_process()
    }

    /// A snapshot asked for at once, if one is due (after ending a
    /// process): the process should be gone from the tree.
    pub fn refresh(&mut self, now: i64) -> Option<PanelRequest> {
        if self.refresh_due {
            self.tick(now)
        } else {
            None
        }
    }

    /// Opens or closes the highlighted group; `Some(open)` sets it.
    pub fn toggle_expanded(&mut self, open: Option<bool>) {
        let Some(group) = self.selected.clone() else {
            return;
        };
        let now_open = self.expanded.contains(&group);
        let want = open.unwrap_or(!now_open);
        if want {
            self.expanded.insert(group);
        } else {
            self.expanded.remove(&group);
            self.selected_process = None;
            self.drop_stale_confirm();
        }
        self.relines();
    }

    /// Whether `act` can be asked for `session` now.
    pub fn can(&self, session: &SessionId) -> bool {
        !self.running.contains_key(session)
            && self
                .entries
                .iter()
                .any(|entry| entry.group == Group::Session(session.clone()))
    }

    /// Puts `session` to sleep the normal way.
    pub fn sleep(&mut self, session: &SessionId) -> Option<PanelRequest> {
        if !self.can(session) {
            return None;
        }
        Some(self.start(session, SessionAct::Sleep))
    }

    /// Asks to confirm killing `session`; nothing goes out yet.
    pub fn ask_kill(&mut self, session: &SessionId) -> bool {
        if !self.can(session) {
            return false;
        }
        self.confirm = Some(session.clone());
        true
    }

    /// A press on the sleep button drawn for `painted`.
    /// The press names its session itself: by the time it is handled a
    /// snapshot may have moved the highlight to another one.
    pub fn press_sleep(&mut self, painted: &SessionId) -> Option<PanelRequest> {
        self.sleep(painted)
    }

    /// A press on the kill button drawn for `painted`: asks to confirm.
    pub fn press_kill(&mut self, painted: &SessionId) -> bool {
        self.ask_kill(painted)
    }

    /// The kill was confirmed: of the process, when one waits, else of the
    /// session.
    pub fn confirm_kill(&mut self) -> Option<PanelRequest> {
        if let Some(target) = self.confirm_process.take() {
            if self.process_running.is_some() {
                return None;
            }
            let request = self.request(PanelOp::KillProcess {
                session: target.session.clone(),
                pid: target.pid,
                created_at: target.created_at,
            });
            self.process_outcome = None;
            self.process_running = Some((target, request.request));
            return Some(request);
        }
        let session = self.confirm.take()?;
        if !self.can(&session) {
            return None;
        }
        Some(self.start(&session, SessionAct::Kill))
    }

    /// The kill was not confirmed.
    pub fn cancel_kill(&mut self) {
        self.confirm = None;
        self.confirm_process = None;
    }

    fn start(&mut self, session: &SessionId, act: SessionAct) -> PanelRequest {
        let op = match act {
            SessionAct::Sleep => PanelOp::Sleep(session.clone()),
            SessionAct::Kill => PanelOp::Kill(session.clone()),
        };
        let request = self.request(op);
        self.running.insert(session.clone(), (act, request.request));
        self.outcomes.remove(session);
        self.last_acted = Some(session.clone());
        request
    }

    /// The engine answered one of this panel's requests at `now`.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        now: i64,
    ) {
        if self.reading == Some(request) {
            self.reading = None;
            match outcome {
                Ok(PanelReply::Resources(snapshot)) if self.visible => {
                    self.error = None;
                    self.apply(*snapshot, now);
                }
                Ok(_) => {}
                Err(error) => self.error = Some(error),
            }
            return;
        }
        if self.feed == Feed::Asking(request) {
            self.feed = match outcome {
                Ok(PanelReply::Done) => Feed::On,
                // Refused or lost: polling goes on as before.
                _ => Feed::Unsupported,
            };
            return;
        }
        if self
            .process_running
            .as_ref()
            .is_some_and(|(_, asked)| *asked == request)
        {
            let Some((target, _)) = self.process_running.take() else {
                return;
            };
            let result = match outcome {
                Ok(PanelReply::ProcessEnded) => ProcessOutcome::Ended,
                Ok(PanelReply::TailRefused { refusal, message }) => match refusal {
                    TailRefusal::NotFound => ProcessOutcome::Gone,
                    TailRefusal::Conflict => ProcessOutcome::Conflict(message),
                    TailRefusal::BadRequest => ProcessOutcome::EngineItself,
                    TailRefusal::Unsupported => ProcessOutcome::Unsupported,
                    TailRefusal::Unavailable => ProcessOutcome::Failed(ActionError::Unavailable),
                },
                Ok(_) => ProcessOutcome::Failed(ActionError::Failed),
                Err(error) => ProcessOutcome::Failed(error),
            };
            self.process_outcome = Some((target, result));
            self.refresh_due = true;
            return;
        }
        let Some(session) = self
            .running
            .iter()
            .find(|(_, (_, asked))| *asked == request)
            .map(|(session, _)| session.clone())
        else {
            return;
        };
        let Some((act, _)) = self.running.remove(&session) else {
            return;
        };
        let result = match outcome {
            Ok(PanelReply::Killed(killed)) => ActOutcome::Killed(killed),
            Ok(_) => ActOutcome::Slept,
            Err(error) => ActOutcome::Failed(act, error),
        };
        self.outcomes.insert(session, result);
    }

    fn apply(&mut self, snapshot: ResourceSnapshot, now: i64) {
        self.received_at = Some(now);
        self.took_us = snapshot.took_us;
        self.system_processes = snapshot.system_processes;
        let taken_at = snapshot.taken_at;
        let mut entries: Vec<Entry> =
            Vec::with_capacity(snapshot.sessions.len() + snapshot.mcp.len() + 1);
        for SessionResources {
            session_id,
            processes,
            job,
        } in snapshot.sessions
        {
            let job_cpu = job.map(|job| job.cpu_time_ms);
            entries.push(entry(Group::Session(session_id), processes, job_cpu));
        }
        for server in snapshot.mcp {
            entries.push(entry(Group::Mcp(server.server), server.processes, None));
        }
        entries.push(entry(Group::Engine, vec![snapshot.engine], None));
        let elapsed = match (taken_at, self.previous_at) {
            (Some(now_at), Some(then)) if now_at > then => Some(now_at - then),
            _ => None,
        };
        for entry in &mut entries {
            if let Some((cpu, memory)) = self.previous.get(&entry.group) {
                entry.memory_delta = Some(
                    i64::try_from(entry.memory()).unwrap_or(i64::MAX)
                        - i64::try_from(*memory).unwrap_or(i64::MAX),
                );
                if let Some(elapsed) = elapsed {
                    entry.cpu_permille = Some(share(entry.cpu_time_ms, *cpu, elapsed));
                }
            }
            entry.process_permille = entry
                .processes
                .iter()
                .map(|(info, _)| {
                    let then = self.previous_processes.get(&(info.pid, info.created_at))?;
                    Some(share(info.cpu_time_ms?, *then, elapsed?))
                })
                .collect();
        }
        self.previous_processes = entries
            .iter()
            .flat_map(|entry| entry.processes.iter())
            .filter_map(|(info, _)| Some(((info.pid, info.created_at), info.cpu_time_ms?)))
            .collect();
        self.total = snapshot.total.unwrap_or_else(|| {
            let mut total = ResourceTotals::default();
            for entry in &entries {
                total.add(&entry.totals);
            }
            total
        });
        self.previous = entries
            .iter()
            .map(|entry| (entry.group.clone(), (entry.cpu_time_ms, entry.memory())))
            .collect();
        self.previous_at = taken_at;
        self.taken_at = taken_at;
        self.entries = entries;
        // Groups that are gone: their state goes with them.
        let present: HashSet<Group> = self.entries.iter().map(|e| e.group.clone()).collect();
        self.expanded.retain(|group| present.contains(group));
        let last = self.last_acted.as_ref();
        self.outcomes.retain(|session, _| {
            Some(session) == last || present.contains(&Group::Session(session.clone()))
        });
        if self
            .confirm
            .as_ref()
            .is_some_and(|s| !present.contains(&Group::Session(s.clone())))
        {
            self.confirm = None;
        }
        // A process that is gone takes its highlight and confirmation along.
        let alive = |group: &Group, pid: u32| {
            self.entries.iter().any(|entry| {
                &entry.group == group && entry.processes.iter().any(|(info, _)| info.pid == pid)
            })
        };
        let keep_process = match (self.selected.as_ref(), self.selected_process) {
            (Some(group), Some(pid)) => alive(group, pid),
            _ => false,
        };
        let keep_confirm = self
            .confirm_process
            .as_ref()
            .is_some_and(|target| alive(&Group::Session(target.session.clone()), target.pid));
        if !keep_process {
            self.selected_process = None;
        }
        if !keep_confirm {
            self.confirm_process = None;
        }
        self.arrange();
        if self
            .selected
            .as_ref()
            .is_none_or(|group| !present.contains(group))
        {
            self.selected = self.entries.first().map(|entry| entry.group.clone());
        }
    }

    /// Sorts the groups by the key; the selection follows its group.
    fn arrange(&mut self) {
        let key = self.sort;
        self.entries.sort_by(|a, b| {
            let primary = match key {
                SortKey::Memory => b.memory().cmp(&a.memory()),
                SortKey::Cpu => b
                    .cpu_permille
                    .unwrap_or(0)
                    .cmp(&a.cpu_permille.unwrap_or(0))
                    .then(b.cpu_time_ms.cmp(&a.cpu_time_ms)),
                SortKey::Processes => b.totals.processes.cmp(&a.totals.processes),
            };
            primary.then_with(|| a.group.cmp(&b.group))
        });
        self.relines();
    }

    fn relines(&mut self) {
        let mut lines = Vec::with_capacity(self.entries.len());
        for (index, entry) in self.entries.iter().enumerate() {
            lines.push(Line::Group(index));
            if self.expanded.contains(&entry.group) {
                lines.extend((0..entry.processes.len()).map(|process| Line::Process {
                    entry: index,
                    process,
                }));
            }
        }
        self.lines = lines;
    }
}

/// A group from its processes, root first: depths follow the parent links.
fn entry(group: Group, processes: Vec<ProcessInfo>, job_cpu: Option<u64>) -> Entry {
    let totals = ResourceTotals::of(&processes);
    let mut depth: HashMap<u32, u8> = HashMap::with_capacity(processes.len());
    let processes: Vec<(ProcessInfo, u8)> = processes
        .into_iter()
        .map(|process| {
            let level = depth
                .get(&process.parent_pid)
                .map_or(0, |parent| parent.saturating_add(1));
            depth.insert(process.pid, level);
            (process, level)
        })
        .collect();
    Entry {
        group,
        processes,
        totals,
        cpu_time_ms: job_cpu
            .unwrap_or(totals.cpu_time_ms)
            .max(totals.cpu_time_ms),
        cpu_permille: None,
        memory_delta: None,
        process_permille: Vec::new(),
    }
}

/// Share of one core, in tenths of a percent, of `used_ms` processor time
/// against `then_ms` over `elapsed_ms` of wall time.
fn share(used_ms: u64, then_ms: u64, elapsed_ms: i64) -> u32 {
    let used = used_ms.saturating_sub(then_ms);
    let permille = used.saturating_mul(1_000) / u64::try_from(elapsed_ms).unwrap_or(1).max(1);
    u32::try_from(permille).unwrap_or(u32::MAX)
}

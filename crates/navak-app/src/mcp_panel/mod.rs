//! The MCP panel without the interface: the gateway's servers with their
//! state, queue and counters, the call journal of one opened server, the
//! actions on a server and the profiles.
//!
//! The model owns no timers and makes no calls itself: each method returns
//! the [`PanelRequest`]s the engine is to be asked, and the view passes them
//! to the bridge. Times come in as Unix milliseconds, so tests drive them.
//!
//! # What is read when
//!
//! - On every connection one `mcp.status`, panel open or not: the status bar
//!   shows "MCP 6/6" and keeps it with the `mcp.server.*` events. No timer
//!   reads anything while the panel is closed.
//! - While the panel shows MCP: `mcp.status` and `mcp.profiles` when it opens,
//!   again every [`REFRESH_MS`] (the counters `calls`/`errors` and the memory
//!   come with no event), after each action and when a server's back-off
//!   should be over. The journal of a server is read when it is opened.
//! - After a reconnection everything is read again: events of the outage
//!   are lost.
//!
//! An action on a server stays "under way" until the engine answers; a
//! restart may take up to 200 s and blocks nothing (the bridge runs panel
//! calls apart). A second action on the same server meanwhile is refused
//! here, so the engine never gets two at once from one window.

pub(crate) mod connectors;
pub mod edit;
pub mod form_view;
pub mod import;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;

use navak_core::mcp::{CallRecord, Policy, ServerName, ServerState, ServerStatus};
use navak_ipc::{CodexUnmanagedServers, Event, McpProfiles, McpStatus};

use crate::engine::{
    ActionError, MCP_PANEL_REQUESTS, PanelOp, PanelReply, PanelRequest, RequestId,
};

/// While the panel is open, `mcp.status` is read again this often.
pub const REFRESH_MS: i64 = 5_000;

/// Calls of a server's journal read at once.
pub const JOURNAL_LIMIT: u32 = 20;

/// What can be done to a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ServerAction {
    /// `mcp.restart`: stop, then start again.
    Restart,
    /// `mcp.stop`: the next call starts it again.
    Stop,
    /// `mcp.release`: the session holding an `exclusive` server lets go.
    Release,
}

/// An action under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Running {
    /// Which.
    pub action: ServerAction,
    /// Its request.
    pub request: RequestId,
    /// When it was asked for (Unix ms), to show how long it runs.
    pub since: i64,
}

/// What the last action on a server came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Done as asked.
    Done(ServerAction),
    /// `mcp.release` found the lease held by someone else already.
    NotHeld,
    /// The engine refused or failed it; the state is read again.
    Failed(ServerAction, ActionError),
}

/// One server as the panel shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerRow {
    /// What the engine last said, updated by events since.
    pub status: ServerStatus,
    /// The action under way, if any.
    pub running: Option<Running>,
    /// What the last action came to, until the next one.
    pub outcome: Option<Outcome>,
}

/// The call journal of the opened server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Journal {
    /// The server.
    pub server: Option<ServerName>,
    /// Its newest calls, newest first.
    pub calls: Vec<CallRecord>,
    /// The read under way.
    pub reading: Option<RequestId>,
    /// The last read failed.
    pub failed: bool,
}

/// How the server list stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListState {
    /// Not read on this connection yet.
    Unknown,
    /// Read; may be updated by events since.
    Ready,
    /// The read failed (an engine without a gateway, a refusal).
    Failed(ActionError),
}

/// The panel. See the module documentation.
#[derive(Debug)]
pub struct McpPanel {
    visible: bool,
    servers: Vec<ServerRow>,
    config_error: Option<String>,
    list: ListState,
    reading: Option<RequestId>,
    /// Read again once the read under way is answered.
    read_again: bool,
    /// When the list was last read (Unix ms).
    read_at: Option<i64>,
    profiles: Option<McpProfiles>,
    profiles_reading: Option<RequestId>,
    /// Codex sessions and the servers of Codex's own configuration in
    /// them, which Navak does not run (protocol 1.15).
    codex: Vec<CodexUnmanagedServers>,
    selected: Option<ServerName>,
    journal: Journal,
    next_request: u64,
    /// A stop or restart of a server with calls under way, waiting for the
    /// owner to confirm: it interrupts them.
    confirm: Option<(ServerName, ServerAction)>,
    /// Changing servers and profiles (protocol 1.37).
    editor: edit::Editor,
    /// The import from Claude Code (protocol 1.43).
    claude_import: import::ClaudeImport,
    connectors: connectors::Catalog,
}

impl Default for McpPanel {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a server counts as working in "MCP 6/6": one that waits for its
/// first call is fine, one that failed or waits after failing is not.
pub fn is_healthy(state: ServerState) -> bool {
    !matches!(state, ServerState::Failed | ServerState::Backoff)
}

impl McpPanel {
    /// Nothing read, panel closed.
    pub fn new() -> Self {
        Self {
            visible: false,
            servers: Vec::new(),
            config_error: None,
            list: ListState::Unknown,
            reading: None,
            read_again: false,
            read_at: None,
            profiles: None,
            profiles_reading: None,
            codex: Vec::new(),
            selected: None,
            journal: Journal::default(),
            next_request: 0,
            confirm: None,
            editor: edit::Editor::default(),
            claude_import: import::ClaudeImport::Idle,
            connectors: connectors::Catalog::default(),
        }
    }

    /// Whether a request is this panel's.
    pub fn owns(request: RequestId) -> bool {
        request.0 >= MCP_PANEL_REQUESTS && request.0 < crate::engine::ANSWER_REQUESTS
    }

    fn request(&mut self, op: PanelOp) -> PanelRequest {
        self.next_request += 1;
        PanelRequest {
            request: RequestId(MCP_PANEL_REQUESTS + self.next_request),
            op,
        }
    }

    /// The servers, ordered by name as the engine lists them.
    pub fn servers(&self) -> &[ServerRow] {
        &self.servers
    }

    /// Why `mcp.toml` is not used, as the engine words it.
    pub fn config_error(&self) -> Option<&str> {
        self.config_error.as_deref()
    }

    /// How the list stands.
    pub fn list_state(&self) -> ListState {
        self.list
    }

    /// Whether the panel shows.
    pub fn visible(&self) -> bool {
        self.visible
    }

    /// The profiles, once read.
    pub fn profiles(&self) -> Option<&McpProfiles> {
        self.profiles.as_ref()
    }

    /// Codex sessions with a live process and how many servers of Codex's
    /// own configuration each runs, by the last `mcp.status`; Navak does
    /// not manage those servers. Empty from an engine that does not say.
    pub fn codex_unmanaged(&self) -> &[CodexUnmanagedServers] {
        &self.codex
    }

    /// The highlighted server.
    pub fn selected(&self) -> Option<&ServerName> {
        self.selected.as_ref()
    }

    /// Index of the highlighted server.
    pub fn selected_index(&self) -> Option<usize> {
        let name = self.selected.as_ref()?;
        self.servers.iter().position(|row| &row.status.name == name)
    }

    /// The journal of the opened server.
    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// The opened server, whose journal shows.
    pub fn expanded(&self) -> Option<&ServerName> {
        self.journal.server.as_ref()
    }

    /// "MCP healthy/total" for the status bar; `None` before the first read
    /// or with no servers configured.
    pub fn summary(&self) -> Option<(usize, usize)> {
        if self.list != ListState::Ready || self.servers.is_empty() {
            return None;
        }
        let healthy = self
            .servers
            .iter()
            .filter(|row| is_healthy(row.status.state))
            .count();
        Some((healthy, self.servers.len()))
    }

    /// The row of `server`.
    pub fn row(&self, server: &ServerName) -> Option<&ServerRow> {
        self.servers.iter().find(|row| &row.status.name == server)
    }

    fn row_mut(&mut self, server: &ServerName) -> Option<&mut ServerRow> {
        self.servers
            .iter_mut()
            .find(|row| &row.status.name == server)
    }

    /// Asks for `mcp.status` unless one is under way, in which case it is
    /// read again after it.
    fn read_status(&mut self) -> Option<PanelRequest> {
        if self.reading.is_some() {
            self.read_again = true;
            return None;
        }
        let request = self.request(PanelOp::McpStatus);
        self.reading = Some(request.request);
        Some(request)
    }

    fn read_profiles(&mut self) -> Option<PanelRequest> {
        if self.profiles_reading.is_some() {
            return None;
        }
        let request = self.request(PanelOp::McpProfiles);
        self.profiles_reading = Some(request.request);
        Some(request)
    }

    /// A connection is up (the first one or again after a loss): what was
    /// known may be stale. Reads the list for the status bar; the profiles
    /// and the journal only while the panel shows.
    pub fn on_connected(&mut self) -> Vec<PanelRequest> {
        let mut asks: Vec<PanelRequest> = Vec::new();
        if self.visible && self.connectors.open {
            self.connectors = connectors::Catalog::default();
            asks.extend(self.open_connectors());
        }
        // An answer of the old connection is answered as cut by the bridge.
        asks.extend(self.read_status());
        if self.visible {
            asks.extend(self.read_profiles());
            asks.extend(self.read_journal());
            asks.extend(self.read_config());
        }
        asks
    }

    /// The panel shows MCP now, at `now`.
    pub fn show(&mut self, now: i64) -> Vec<PanelRequest> {
        self.visible = true;
        let mut asks: Vec<PanelRequest> = Vec::new();
        asks.extend(self.read_status());
        asks.extend(self.read_profiles());
        asks.extend(self.read_config());
        if self.journal.server.is_some() {
            asks.extend(self.read_journal());
        }
        self.read_at = self.read_at.or(Some(now));
        asks
    }

    /// The panel no longer shows MCP: the journal is let go.
    pub fn hide(&mut self) {
        self.close_connectors();
        self.visible = false;
        self.journal.calls = Vec::new();
        // An answer still on its way would fill the closed panel again; the
        // journal is read anew when the panel shows.
        self.journal.reading = None;
        self.confirm = None;
    }

    /// A second passed while the panel shows; asks for what is due.
    pub fn tick(&mut self, now: i64) -> Option<PanelRequest> {
        if !self.visible || self.reading.is_some() || self.list == ListState::Unknown {
            return None;
        }
        let due = self.read_at.is_none_or(|at| now - at >= REFRESH_MS)
            // A back-off that should be over: the server tries again.
            || self.servers.iter().any(|row| {
                row.status.state == ServerState::Backoff
                    && row
                        .status
                        .next_attempt_at
                        .is_some_and(|at| at <= now && self.read_at.is_none_or(|read| read < at))
            });
        if due { self.read_status() } else { None }
    }

    /// Seconds left until a server in back-off is tried again, at `now`.
    pub fn countdown(row: &ServerRow, now: i64) -> Option<i64> {
        if row.status.state != ServerState::Backoff {
            return None;
        }
        let at = row.status.next_attempt_at?;
        Some(((at - now).max(0) + 999) / 1_000)
    }

    /// Whether an engine event is for the panel.
    pub fn wants(event: &Event) -> bool {
        matches!(
            event,
            Event::McpServerState { .. }
                | Event::McpServerCatalog { .. }
                | Event::McpServerQueue { .. }
        ) || Self::edit_wants(event)
    }

    /// Any event [`Self::wants`]: the servers' and the editor's.
    pub fn on_any_event(&mut self, event: &Event) -> Vec<PanelRequest> {
        if Self::edit_wants(event) {
            return self.on_edit_event(event);
        }
        self.on_event(event).into_iter().collect()
    }

    /// An event [`Self::wants`]. A server the list does not know means the
    /// configuration changed: the list is read again.
    pub fn on_event(&mut self, event: &Event) -> Option<PanelRequest> {
        let server = match event {
            Event::McpServerState { server, .. }
            | Event::McpServerCatalog { server, .. }
            | Event::McpServerQueue { server, .. } => server,
            _ => return None,
        };
        let Some(row) = self.row_mut(server) else {
            return (self.list != ListState::Unknown)
                .then(|| self.read_status())
                .flatten();
        };
        let mut reread = false;
        match event {
            Event::McpServerState { state, .. } => {
                row.status.state = *state;
                if *state != ServerState::Backoff {
                    row.status.next_attempt_at = None;
                } else {
                    // The event does not say when the next attempt is.
                    reread = true;
                }
                if *state != ServerState::Running {
                    row.status.in_flight = 0;
                }
            }
            Event::McpServerCatalog { tool_count, .. } => row.status.tool_count = Some(*tool_count),
            Event::McpServerQueue { holder, queue, .. } => {
                row.status.lease_holder.clone_from(holder);
                row.status.queue.clone_from(queue);
                row.status.queued = u32::try_from(queue.len()).unwrap_or(u32::MAX);
            }
            _ => {}
        }
        (reread && self.visible)
            .then(|| self.read_status())
            .flatten()
    }

    /// Moves the highlight one server down or up.
    pub fn step(&mut self, forward: bool) {
        if self.servers.is_empty() {
            self.selected = None;
            return;
        }
        let last = self.servers.len() - 1;
        let index = match (self.selected_index(), forward) {
            (None, true) => 0,
            (None, false) => last,
            (Some(i), true) => (i + 1).min(last),
            (Some(i), false) => i.saturating_sub(1),
        };
        self.selected = Some(self.servers[index].status.name.clone());
        self.drop_stale_confirm();
    }

    /// A confirmation names the server it was asked for; with the highlight
    /// on another one it would confirm something not in view.
    fn drop_stale_confirm(&mut self) {
        if self
            .confirm
            .as_ref()
            .is_some_and(|(name, _)| self.selected.as_ref() != Some(name))
        {
            self.confirm = None;
        }
    }

    /// Highlights `server`.
    pub fn select(&mut self, server: &ServerName) {
        if self.row(server).is_some() {
            self.selected = Some(server.clone());
            self.drop_stale_confirm();
        }
    }

    /// Opens or closes the journal of the highlighted server.
    pub fn toggle_expanded(&mut self) -> Option<PanelRequest> {
        let selected = self.selected.clone()?;
        if self.journal.server.as_ref() == Some(&selected) {
            self.journal = Journal::default();
            return None;
        }
        self.journal = Journal {
            server: Some(selected),
            ..Journal::default()
        };
        self.read_journal()
    }

    fn read_journal(&mut self) -> Option<PanelRequest> {
        let server = self.journal.server.clone()?;
        if self.journal.reading.is_some() {
            return None;
        }
        let request = self.request(PanelOp::McpCalls {
            server,
            limit: JOURNAL_LIMIT,
        });
        self.journal.reading = Some(request.request);
        Some(request)
    }

    /// Whether `action` can be done to `server` now, and why not.
    pub fn can(&self, server: &ServerName, action: ServerAction) -> Result<(), Blocked> {
        let row = self.row(server).ok_or(Blocked::Unknown)?;
        if row.running.is_some() {
            return Err(Blocked::Busy);
        }
        match action {
            ServerAction::Restart => Ok(()),
            ServerAction::Stop if row.status.state == ServerState::Stopped => {
                Err(Blocked::AlreadyStopped)
            }
            ServerAction::Stop => Ok(()),
            ServerAction::Release if row.status.policy != Policy::Exclusive => {
                Err(Blocked::NotExclusive)
            }
            ServerAction::Release if row.status.lease_holder.is_none() => Err(Blocked::NotHeld),
            ServerAction::Release => Ok(()),
        }
    }

    /// Does `action` to `server` at `now`, if it can be done. A stop or a
    /// restart of a server with calls under way only asks to confirm
    /// ([`Self::confirming`]): it would interrupt them.
    pub fn act(
        &mut self,
        server: &ServerName,
        action: ServerAction,
        now: i64,
    ) -> Option<PanelRequest> {
        self.can(server, action).ok()?;
        let interrupts = matches!(action, ServerAction::Stop | ServerAction::Restart)
            && self.row(server)?.status.in_flight > 0;
        if interrupts {
            self.confirm = Some((server.clone(), action));
            return None;
        }
        self.start(server, action, now)
    }

    fn start(
        &mut self,
        server: &ServerName,
        action: ServerAction,
        now: i64,
    ) -> Option<PanelRequest> {
        self.can(server, action).ok()?;
        let holder = self.row(server)?.status.lease_holder.clone();
        let op = match action {
            ServerAction::Restart => PanelOp::McpRestart(server.clone()),
            ServerAction::Stop => PanelOp::McpStop(server.clone()),
            ServerAction::Release => PanelOp::McpRelease {
                server: server.clone(),
                client: holder?,
            },
        };
        let request = self.request(op);
        let row = self.row_mut(server)?;
        row.running = Some(Running {
            action,
            request: request.request,
            since: now,
        });
        row.outcome = None;
        Some(request)
    }

    /// A press on the button of `action` drawn for `painted`, at `now`.
    pub fn press(
        &mut self,
        painted: &ServerName,
        action: ServerAction,
        now: i64,
    ) -> Option<PanelRequest> {
        // The press names its server itself: by the time it is handled a
        // read may have moved the highlight to another one.
        self.act(painted, action, now)
    }

    /// The action waiting for its confirmation, and its server.
    pub fn confirming(&self) -> Option<(&ServerName, ServerAction)> {
        self.confirm
            .as_ref()
            .map(|(server, action)| (server, *action))
    }

    /// The waiting action was confirmed at `now`.
    pub fn confirm_act(&mut self, now: i64) -> Option<PanelRequest> {
        let (server, action) = self.confirm.take()?;
        self.start(&server, action, now)
    }

    /// The waiting action was not confirmed.
    pub fn cancel_act(&mut self) {
        self.confirm = None;
    }

    /// The engine answered one of this panel's requests at `now`. Returns
    /// what to ask next.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        now: i64,
    ) -> Vec<PanelRequest> {
        if self.accept_connector_reply(request, &outcome, now) {
            return Vec::new();
        }
        if let Some(asks) = self.on_edit_answer(request, &outcome) {
            return asks;
        }
        if let Some(asks) = self.on_import_answer(request, &outcome) {
            return asks;
        }
        let mut asks: Vec<PanelRequest> = Vec::new();
        if self.reading == Some(request) {
            self.reading = None;
            match outcome {
                Ok(PanelReply::McpStatus(status)) => self.apply_status(*status, now),
                Ok(_) => {}
                Err(error) => {
                    self.read_at = Some(now);
                    if self.list == ListState::Unknown || error != ActionError::Unknown {
                        self.list = ListState::Failed(error);
                    }
                }
            }
            if std::mem::take(&mut self.read_again) {
                asks.extend(self.read_status());
            }
            return asks;
        }
        if self.profiles_reading == Some(request) {
            self.profiles_reading = None;
            if let Ok(PanelReply::McpProfiles(profiles)) = outcome {
                self.profiles = Some(*profiles);
            }
            return asks;
        }
        if self.journal.reading == Some(request) {
            self.journal.reading = None;
            match outcome {
                Ok(PanelReply::McpCalls { server, calls })
                    if self.journal.server.as_ref() == Some(&server) =>
                {
                    self.journal.calls = calls;
                    self.journal.failed = false;
                }
                Ok(_) => {}
                Err(_) => self.journal.failed = true,
            }
            return asks;
        }
        let Some(row) = self.servers.iter_mut().find(|row| {
            row.running
                .is_some_and(|running| running.request == request)
        }) else {
            return asks;
        };
        let Some(running) = row.running.take() else {
            return asks;
        };
        row.outcome = Some(match outcome {
            Ok(PanelReply::Released(false)) => Outcome::NotHeld,
            Ok(_) => Outcome::Done(running.action),
            Err(error) => Outcome::Failed(running.action, error),
        });
        // Whatever came of it, the state, the counters and the journal
        // changed: read them.
        asks.extend(self.read_status());
        if self.visible {
            asks.extend(self.read_journal());
        }
        asks
    }

    fn apply_status(&mut self, status: McpStatus, now: i64) {
        self.read_at = Some(now);
        self.list = ListState::Ready;
        self.config_error = status.config_error;
        self.codex = status.codex_unmanaged;
        let old = std::mem::take(&mut self.servers);
        self.servers = status
            .servers
            .into_iter()
            .map(|status| {
                let kept = old.iter().find(|row| row.status.name == status.name);
                ServerRow {
                    running: kept.and_then(|row| row.running),
                    outcome: kept.and_then(|row| row.outcome),
                    status,
                }
            })
            .collect();
        // Actions on servers that are gone are not answered any more by
        // anything the panel shows; their answers find no row.
        if self
            .selected
            .as_ref()
            .is_some_and(|name| self.row(name).is_none())
        {
            self.selected = None;
        }
        if self.selected.is_none() {
            self.selected = self.servers.first().map(|row| row.status.name.clone());
        }
        if self
            .journal
            .server
            .as_ref()
            .is_some_and(|name| self.row(name).is_none())
        {
            self.journal = Journal::default();
        }
        if self
            .confirm
            .as_ref()
            .is_some_and(|(name, _)| self.row(name).is_none())
        {
            self.confirm = None;
        }
    }
}

/// Why an action cannot be done now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// The panel does not know the server.
    Unknown,
    /// Another action on it is under way.
    Busy,
    /// It is stopped already.
    AlreadyStopped,
    /// Only an `exclusive` server has a lease.
    NotExclusive,
    /// Nobody holds it.
    NotHeld,
}

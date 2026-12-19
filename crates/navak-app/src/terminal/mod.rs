//! The terminals of the session in front (protocol 1.19, `terminals.*`),
//! without GPUI. The view is [`crate::terminal_view`].
//!
//! The panel shows the terminals of one session as tabs; only the tab in
//! front is subscribed. Closing the panel or turning to another session
//! unsubscribes it: the shell lives on in the engine and its screen is
//! read again (`terminals.snapshot`) when shown. What the model keeps the
//! window from doing:
//!
//! - typing out of order: one `terminals.input` per terminal is under way,
//!   what is typed meanwhile waits and goes next, in order;
//! - flooding the engine with sizes: one `terminals.resize` is under way
//!   and the next goes no sooner than [`RESIZE_EVERY`] after it;
//! - drawing a screen with holes: an output after a gap (or `resync`) makes
//!   the screen wait for a snapshot ([`screen`]).

pub mod keys;
pub mod links;
pub mod screen;
pub mod select;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod text;

use std::time::{Duration, Instant};

use navak_core::model::SessionId;
use navak_ipc::{
    MAX_TERMINAL_COLUMNS, MAX_TERMINAL_INPUT_BYTES, MAX_TERMINAL_ROWS, OpenTerminal,
    ResizeTerminal, TerminalId, TerminalInfo, TerminalList, TerminalOutput, TerminalShell,
    TerminalSnapshot, TerminalSnapshotQuery,
};

use crate::engine::{
    ActionError, HANDOFF_REQUESTS, PanelOp, PanelReply, PanelRequest, RequestId, TERMINAL_REQUESTS,
    TerminalRefusal,
};
use keys::{PASTE_LIMIT, Paste};
use screen::{Applied, HISTORY_PAGE, Screen};
use select::{Point, Selection};

/// The least time between two `terminals.resize` of one terminal.
pub const RESIZE_EVERY: Duration = Duration::from_millis(100);

/// The size a terminal opens with before the panel was measured.
pub const DEFAULT_SIZE: (u16, u16) = (80, 24);

/// Typed text waiting for its turn at most; more is not sent.
pub const QUEUED_LIMIT: usize = 2 * PASTE_LIMIT;

/// Whether this connection gets a terminal's events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sub {
    No,
    Asking,
    Yes,
}

/// One terminal of the session.
#[derive(Debug)]
pub struct Tab {
    /// The engine's id.
    pub id: TerminalId,
    /// The shell it runs.
    pub shell: TerminalShell,
    /// Its screen, while it is in front.
    pub screen: Screen,
    /// The shell's exit code, once it exited.
    pub exit_code: Option<u32>,
    /// Lines scrolled back from the bottom.
    pub scroll_back: u64,
    /// The selection, if any.
    pub selection: Option<Selection>,
    /// Selecting from the keyboard.
    pub marking: bool,
    sub: Sub,
    sending: bool,
    queued: String,
    size_sent: (u16, u16),
    resizing: bool,
    last_resize: Option<Instant>,
    page_asked: Option<u64>,
}

impl Tab {
    fn new(info: &TerminalInfo, sub: Sub) -> Self {
        Self {
            id: info.id.clone(),
            shell: info.shell,
            screen: Screen::new(),
            exit_code: info.exit_code,
            scroll_back: 0,
            selection: None,
            marking: false,
            sub,
            sending: false,
            queued: String::new(),
            size_sent: (info.cols, info.rows),
            resizing: false,
            last_resize: None,
            page_asked: None,
        }
    }

    /// Whether this connection gets its events.
    pub fn subscribed(&self) -> bool {
        self.sub == Sub::Yes
    }

    /// Typed text not yet answered by the engine, in bytes.
    pub fn unsent(&self) -> usize {
        self.queued.len()
    }

    /// The lines shown: the last `rows` before [`Self::scroll_back`].
    pub fn visible(&self) -> std::ops::Range<u64> {
        let total = self.screen.total_lines();
        let end = total.saturating_sub(self.scroll_back);
        end.saturating_sub(u64::from(self.screen.rows()))..end
    }

    /// The buffer line of the cursor.
    pub fn cursor_line(&self) -> u64 {
        self.screen.history_len() + u64::from(self.screen.cursor().row)
    }
}

/// What the panel says went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The engine runs as many terminals as it allows.
    Limit,
    /// The list or a new terminal did not come.
    Failed(ActionError),
    /// The terminal is gone from the engine.
    Gone,
    /// A paste larger than the window sends.
    PasteTooLarge,
    /// Typing went faster than the engine took it; the rest was dropped.
    InputDropped,
}

/// A paste waiting for the user's yes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPaste {
    /// What would be sent.
    pub data: String,
    /// Lines in it.
    pub lines: usize,
}

/// What a paste did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pasted {
    /// Sent (or queued); calls for the engine.
    Sent(Vec<PanelRequest>),
    /// Waits for the confirmation.
    Confirm,
    /// Nothing to do, or refused (the notice says why).
    Nothing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    List(SessionId),
    Open(SessionId),
    Subscribe(TerminalId),
    Unsubscribe,
    Snapshot(TerminalId, Option<u64>),
    Input(TerminalId),
    Resize(TerminalId),
    Close,
}

/// The terminals. See the module documentation.
#[derive(Debug, Default)]
pub struct Terminals {
    open: bool,
    session: Option<SessionId>,
    tabs: Vec<Tab>,
    active: usize,
    listing: bool,
    listed: bool,
    shells: Vec<TerminalShell>,
    want_open: bool,
    opening: bool,
    asked: Vec<(RequestId, Asked)>,
    next_request: u64,
    notice: Option<Notice>,
    size: Option<(u16, u16)>,
    paste: Option<PendingPaste>,
    link: Option<String>,
}

/// `value` within the protocol's bounds.
fn clamp_size(cols: u16, rows: u16) -> (u16, u16) {
    (
        cols.clamp(1, MAX_TERMINAL_COLUMNS),
        rows.clamp(1, MAX_TERMINAL_ROWS),
    )
}

impl Terminals {
    /// A closed panel.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a request is the panel's.
    pub fn owns(request: RequestId) -> bool {
        (TERMINAL_REQUESTS..HANDOFF_REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(TERMINAL_REQUESTS + self.next_request);
        self.asked.push((request, asked));
        PanelRequest { request, op }
    }

    // --- Reading -------------------------------------------------------------------------

    /// Whether the panel shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The session whose terminals show.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// The tabs, oldest first.
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// The tab in front.
    pub fn active(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// The position of the tab in front.
    pub fn active_index(&self) -> usize {
        self.active
    }

    fn active_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active)
    }

    /// The list is being read, or a terminal opened.
    pub fn loading(&self) -> bool {
        self.listing || self.opening
    }

    /// The list was read for this session.
    pub fn listed(&self) -> bool {
        self.listed
    }

    /// The shells of this machine, once listed.
    pub fn shells(&self) -> &[TerminalShell] {
        &self.shells
    }

    /// What went wrong last.
    pub fn notice(&self) -> Option<Notice> {
        self.notice
    }

    /// Drops the notice.
    pub fn clear_notice(&mut self) {
        self.notice = None;
    }

    /// A paste waiting for confirmation.
    pub fn pending_paste(&self) -> Option<&PendingPaste> {
        self.paste.as_ref()
    }

    /// An address waiting for the user's yes before it opens.
    pub fn pending_link(&self) -> Option<&str> {
        self.link.as_deref()
    }

    /// Calls under way.
    pub fn in_flight(&self) -> usize {
        self.asked.len()
    }

    // --- Showing -------------------------------------------------------------------------

    fn list(&mut self) -> Vec<PanelRequest> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        if self.listing {
            return Vec::new();
        }
        self.listing = true;
        vec![self.ask(
            PanelOp::TerminalsList(Some(session.clone())),
            Asked::List(session),
        )]
    }

    /// Shows the panel; the session's terminals are listed, and one opens
    /// when it has none.
    pub fn show(&mut self) -> Vec<PanelRequest> {
        if self.open {
            return Vec::new();
        }
        self.open = true;
        self.want_open = true;
        self.notice = None;
        self.list()
    }

    fn unsubscribe_active(&mut self) -> Vec<PanelRequest> {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return Vec::new();
        };
        if tab.sub == Sub::No {
            return Vec::new();
        }
        tab.sub = Sub::No;
        tab.screen = Screen::new();
        tab.selection = None;
        tab.marking = false;
        tab.scroll_back = 0;
        tab.page_asked = None;
        let id = tab.id.clone();
        vec![self.ask(PanelOp::TerminalUnsubscribe(id), Asked::Unsubscribe)]
    }

    fn forget_tabs(&mut self) {
        self.tabs.clear();
        self.active = 0;
        self.listed = false;
        self.listing = false;
        self.opening = false;
        self.paste = None;
        self.link = None;
    }

    /// Closes the panel: the terminal in front is unsubscribed and lives
    /// on in the engine.
    pub fn hide(&mut self) -> Vec<PanelRequest> {
        if !self.open {
            return Vec::new();
        }
        let asks = self.unsubscribe_active();
        self.open = false;
        self.want_open = false;
        self.notice = None;
        self.forget_tabs();
        asks
    }

    /// The pane in front shows `session` now.
    pub fn follow(&mut self, session: Option<SessionId>) -> Vec<PanelRequest> {
        if self.session == session {
            return Vec::new();
        }
        let mut asks = if self.open {
            self.unsubscribe_active()
        } else {
            Vec::new()
        };
        self.forget_tabs();
        self.session = session;
        self.want_open = false;
        self.notice = None;
        if self.open {
            asks.extend(self.list());
        }
        asks
    }

    /// The link is up again: subscriptions ended with the old connection.
    pub fn on_connected(&mut self) -> Vec<PanelRequest> {
        self.forget_tabs();
        if self.open { self.list() } else { Vec::new() }
    }

    fn subscribe(&mut self, index: usize) -> Vec<PanelRequest> {
        let Some(tab) = self.tabs.get_mut(index) else {
            return Vec::new();
        };
        if tab.sub != Sub::No {
            return Vec::new();
        }
        tab.sub = Sub::Asking;
        tab.screen = Screen::new();
        let id = tab.id.clone();
        vec![self.ask(PanelOp::TerminalSubscribe(id.clone()), Asked::Subscribe(id))]
    }

    /// Opens a new terminal in the session's folder, with `shell` (or the
    /// engine's default).
    pub fn open_new(&mut self, shell: Option<TerminalShell>) -> Vec<PanelRequest> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        if !self.open || self.opening {
            return Vec::new();
        }
        self.opening = true;
        self.want_open = false;
        self.notice = None;
        let (cols, rows) = self.size.unwrap_or(DEFAULT_SIZE);
        let shell = shell.filter(|shell| *shell != TerminalShell::Other);
        vec![self.ask(
            PanelOp::TerminalOpen(OpenTerminal {
                session_id: session.clone(),
                cols,
                rows,
                shell,
            }),
            Asked::Open(session),
        )]
    }

    /// Brings tab `index` to the front.
    pub fn select(&mut self, index: usize) -> Vec<PanelRequest> {
        if index == self.active || index >= self.tabs.len() {
            return Vec::new();
        }
        let mut asks = self.unsubscribe_active();
        self.active = index;
        self.paste = None;
        asks.extend(self.subscribe(index));
        asks
    }

    /// The next tab (`forward`) or the previous one, round.
    pub fn cycle(&mut self, forward: bool) -> Vec<PanelRequest> {
        let len = self.tabs.len();
        if len < 2 {
            return Vec::new();
        }
        let next = if forward {
            (self.active + 1) % len
        } else {
            (self.active + len - 1) % len
        };
        self.select(next)
    }

    /// Closes the terminal in front: its shell and everything it started
    /// are killed.
    pub fn close_active(&mut self) -> Vec<PanelRequest> {
        if self.active >= self.tabs.len() {
            return Vec::new();
        }
        let tab = self.tabs.remove(self.active);
        self.paste = None;
        let mut asks = vec![self.ask(PanelOp::TerminalClose(tab.id), Asked::Close)];
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        asks.extend(self.subscribe(self.active));
        asks
    }

    /// The shell in front exited: it is closed and a new one of the same
    /// kind opens in its place.
    pub fn reopen(&mut self) -> Vec<PanelRequest> {
        let Some(tab) = self.active() else {
            return self.open_new(None);
        };
        if tab.exit_code.is_none() {
            return Vec::new();
        }
        let shell = tab.shell;
        if self.opening {
            return Vec::new();
        }
        let mut asks = self.close_active();
        asks.extend(self.open_new(Some(shell)));
        asks
    }

    // --- Engine --------------------------------------------------------------------------

    /// `terminal.output`.
    pub fn on_output(&mut self, output: TerminalOutput) -> Vec<PanelRequest> {
        if !self.open || self.session.as_ref() != Some(&output.session_id) {
            return Vec::new();
        }
        let Some(index) = self.tabs.iter().position(|tab| tab.id == output.id) else {
            return Vec::new();
        };
        let tab = &mut self.tabs[index];
        if tab.sub != Sub::Yes {
            return Vec::new();
        }
        let before = tab.screen.history_len();
        let applied = tab.screen.apply_output(output);
        let after = tab.screen.history_len();
        let grown = after.saturating_sub(before);
        if grown > 0 {
            if tab.scroll_back > 0 {
                tab.scroll_back = (tab.scroll_back + grown).min(after);
            }
            if let Some(selection) = &mut tab.selection {
                selection.shift(grown);
            }
        }
        if applied == Applied::NeedSnapshot && tab.screen.begin_snapshot() {
            let id = tab.id.clone();
            return vec![self.snapshot(id, None)];
        }
        Vec::new()
    }

    fn snapshot(&mut self, id: TerminalId, page: Option<u64>) -> PanelRequest {
        let query = TerminalSnapshotQuery {
            id: id.clone(),
            history_start: page,
            history_count: page.map(|_| HISTORY_PAGE),
            lines_start: None,
        };
        self.ask(PanelOp::TerminalSnapshot(query), Asked::Snapshot(id, page))
    }

    /// `terminal.exited`.
    pub fn on_exited(&mut self, id: &TerminalId, code: u32) {
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == *id) {
            tab.exit_code = Some(code);
            tab.queued.clear();
            tab.marking = false;
        }
    }

    fn tab_mut(&mut self, id: &TerminalId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == *id)
    }

    fn remove_tab(&mut self, id: &TerminalId) -> Vec<PanelRequest> {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == *id) else {
            return Vec::new();
        };
        self.tabs.remove(index);
        self.notice = Some(Notice::Gone);
        if index < self.active {
            self.active -= 1;
            return Vec::new();
        }
        if index == self.active {
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
            return self.subscribe(self.active);
        }
        Vec::new()
    }

    fn gone(outcome: &Result<PanelReply, ActionError>) -> bool {
        matches!(
            outcome,
            Err(ActionError::NotFound) | Ok(PanelReply::TerminalRefused(TerminalRefusal::Gone))
        )
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        now: Instant,
    ) -> Vec<PanelRequest> {
        let Some(at) = self.asked.iter().position(|(id, _)| *id == request) else {
            return Vec::new();
        };
        let (_, asked) = self.asked.remove(at);
        match asked {
            Asked::List(session) => {
                if self.session.as_ref() != Some(&session) || !self.open {
                    return Vec::new();
                }
                self.listing = false;
                match outcome {
                    Ok(PanelReply::Terminals(list)) => self.on_list(*list),
                    Err(error) => {
                        self.notice = Some(Notice::Failed(error));
                        Vec::new()
                    }
                    Ok(_) => {
                        self.notice = Some(Notice::Failed(ActionError::Failed));
                        Vec::new()
                    }
                }
            }
            Asked::Open(session) => self.on_opened(&session, outcome, now),
            Asked::Subscribe(id) => {
                let Some(tab) = self.tab_mut(&id) else {
                    return Vec::new();
                };
                if tab.sub != Sub::Asking {
                    return Vec::new();
                }
                match outcome {
                    ref failed if Self::gone(failed) => self.remove_tab(&id),
                    Ok(PanelReply::Done) => {
                        tab.sub = Sub::Yes;
                        tab.screen.begin_snapshot();
                        let mut asks = vec![self.snapshot(id, None)];
                        asks.extend(self.resize_active(now));
                        asks
                    }
                    _ => {
                        tab.sub = Sub::No;
                        Vec::new()
                    }
                }
            }
            Asked::Unsubscribe | Asked::Close => Vec::new(),
            Asked::Snapshot(id, page) => self.on_snapshot(&id, page, outcome),
            Asked::Input(id) => {
                let Some(tab) = self.tab_mut(&id) else {
                    return Vec::new();
                };
                tab.sending = false;
                match outcome {
                    Ok(PanelReply::Done) => self.send_next(&id),
                    _ => {
                        // The shell exited (`conflict`) or the link broke:
                        // what waited cannot go in order any more.
                        if !tab.queued.is_empty() {
                            tab.queued.clear();
                            self.notice = Some(Notice::InputDropped);
                        }
                        Vec::new()
                    }
                }
            }
            Asked::Resize(id) => {
                let gone = Self::gone(&outcome);
                let Some(tab) = self.tab_mut(&id) else {
                    return Vec::new();
                };
                tab.resizing = false;
                if outcome.is_err() {
                    // Sent again on the next size.
                    tab.size_sent = (0, 0);
                }
                if gone {
                    return self.remove_tab(&id);
                }
                self.resize_active(now)
            }
        }
    }

    fn on_list(&mut self, list: TerminalList) -> Vec<PanelRequest> {
        self.listed = true;
        self.shells = list.shells;
        let session = self.session.clone();
        self.tabs = list
            .terminals
            .iter()
            .filter(|info| Some(&info.session_id) == session.as_ref())
            .map(|info| Tab::new(info, Sub::No))
            .collect();
        if self.tabs.is_empty() {
            if self.want_open {
                return self.open_new(None);
            }
            return Vec::new();
        }
        self.want_open = false;
        self.active = self.tabs.len() - 1;
        self.subscribe(self.active)
    }

    fn on_opened(
        &mut self,
        session: &SessionId,
        outcome: Result<PanelReply, ActionError>,
        now: Instant,
    ) -> Vec<PanelRequest> {
        self.opening = false;
        let info = match outcome {
            Ok(PanelReply::Terminal(info)) => *info,
            Ok(PanelReply::TerminalRefused(TerminalRefusal::Limit)) => {
                self.notice = Some(Notice::Limit);
                return Vec::new();
            }
            Ok(_) => {
                self.notice = Some(Notice::Failed(ActionError::Failed));
                return Vec::new();
            }
            Err(error) => {
                self.notice = Some(Notice::Failed(error));
                return Vec::new();
            }
        };
        if !self.open || self.session.as_ref() != Some(session) {
            // Opened for a session no longer shown: it lives on, unwatched.
            return vec![self.ask(PanelOp::TerminalUnsubscribe(info.id), Asked::Unsubscribe)];
        }
        let mut asks = self.unsubscribe_active();
        self.tabs.push(Tab::new(&info, Sub::Yes));
        self.active = self.tabs.len() - 1;
        self.listed = true;
        asks.extend(self.resize_active(now));
        asks
    }

    fn on_snapshot(
        &mut self,
        id: &TerminalId,
        page: Option<u64>,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let gone = Self::gone(&outcome);
        let Some(tab) = self.tab_mut(id) else {
            return Vec::new();
        };
        if page.is_some() {
            tab.page_asked = None;
            if let Ok(PanelReply::TerminalSnapshot(snapshot)) = &outcome
                && tab.sub == Sub::Yes
            {
                tab.screen.take_history(snapshot);
                return self.history_pages();
            }
            return Vec::new();
        }
        if tab.sub != Sub::Yes {
            return Vec::new();
        }
        match outcome {
            Ok(PanelReply::TerminalSnapshot(snapshot)) => self.take_snapshot(id, &snapshot),
            _ if gone => self.remove_tab(id),
            _ => {
                tab.screen.snapshot_failed();
                Vec::new()
            }
        }
    }

    fn take_snapshot(&mut self, id: &TerminalId, snapshot: &TerminalSnapshot) -> Vec<PanelRequest> {
        let Some(tab) = self.tab_mut(id) else {
            return Vec::new();
        };
        if snapshot.exit_code.is_some() {
            tab.exit_code = snapshot.exit_code;
        }
        tab.scroll_back = tab.scroll_back.min(tab.screen.history_len());
        if tab.screen.apply_snapshot(snapshot) == Applied::NeedSnapshot
            && tab.screen.begin_snapshot()
        {
            let id = tab.id.clone();
            return vec![self.snapshot(id, None)];
        }
        Vec::new()
    }

    // --- Typing --------------------------------------------------------------------------

    fn send_next(&mut self, id: &TerminalId) -> Vec<PanelRequest> {
        let Some(tab) = self.tab_mut(id) else {
            return Vec::new();
        };
        if tab.sending || tab.queued.is_empty() {
            return Vec::new();
        }
        let mut end = tab.queued.len().min(MAX_TERMINAL_INPUT_BYTES);
        while !tab.queued.is_char_boundary(end) {
            end -= 1;
        }
        let data: String = tab.queued.drain(..end).collect();
        tab.sending = true;
        let id = tab.id.clone();
        vec![self.ask(
            PanelOp::TerminalInput {
                id: id.clone(),
                data,
            },
            Asked::Input(id),
        )]
    }

    /// Text and key sequences for the terminal in front. Nothing goes to a
    /// shell that exited.
    pub fn type_text(&mut self, data: &str) -> Vec<PanelRequest> {
        if data.is_empty() {
            return Vec::new();
        }
        let Some(tab) = self.active_mut() else {
            return Vec::new();
        };
        if tab.exit_code.is_some() || tab.sub != Sub::Yes {
            return Vec::new();
        }
        if tab.queued.len() + data.len() > QUEUED_LIMIT {
            self.notice = Some(Notice::InputDropped);
            return Vec::new();
        }
        tab.queued.push_str(data);
        // Typing brings the bottom back, as in every terminal.
        tab.scroll_back = 0;
        let id = tab.id.clone();
        self.send_next(&id)
    }

    /// Pastes `text`: at once, or after a confirmation when it is several
    /// lines for a shell without bracketed paste.
    pub fn paste(&mut self, text: &str) -> Pasted {
        let Some(tab) = self.active() else {
            return Pasted::Nothing;
        };
        if tab.exit_code.is_some() {
            return Pasted::Nothing;
        }
        match keys::paste(text, tab.screen.modes()) {
            Paste::Send(data) => Pasted::Sent(self.type_text(&data)),
            Paste::Confirm { data, lines } => {
                self.paste = Some(PendingPaste { data, lines });
                Pasted::Confirm
            }
            Paste::Empty => Pasted::Nothing,
            Paste::TooLarge => {
                self.notice = Some(Notice::PasteTooLarge);
                Pasted::Nothing
            }
        }
    }

    /// The user said yes to the paste.
    pub fn confirm_paste(&mut self) -> Vec<PanelRequest> {
        let Some(paste) = self.paste.take() else {
            return Vec::new();
        };
        self.type_text(&paste.data)
    }

    /// The user said no.
    pub fn cancel_paste(&mut self) {
        self.paste = None;
    }

    // --- Size ----------------------------------------------------------------------------

    /// The panel holds `cols` × `rows` cells now.
    pub fn set_size(&mut self, cols: u16, rows: u16, now: Instant) -> Vec<PanelRequest> {
        self.size = Some(clamp_size(cols, rows));
        self.resize_active(now)
    }

    /// The size the panel holds, once measured.
    pub fn size(&self) -> Option<(u16, u16)> {
        self.size
    }

    /// When a size waiting for its turn may go; `None` when none waits.
    pub fn resize_due(&self, now: Instant) -> Option<Duration> {
        let size = self.size?;
        let tab = self.active()?;
        if tab.sub != Sub::Yes || tab.exit_code.is_some() || tab.size_sent == size || tab.resizing {
            return None;
        }
        let since = tab
            .last_resize
            .map_or(RESIZE_EVERY, |at| now.saturating_duration_since(at));
        Some(RESIZE_EVERY.saturating_sub(since))
    }

    /// Sends the size waiting, when its turn has come.
    pub fn resize_active(&mut self, now: Instant) -> Vec<PanelRequest> {
        if self.resize_due(now) != Some(Duration::ZERO) {
            return Vec::new();
        }
        let Some((cols, rows)) = self.size else {
            return Vec::new();
        };
        let Some(tab) = self.active_mut() else {
            return Vec::new();
        };
        tab.resizing = true;
        tab.last_resize = Some(now);
        tab.size_sent = (cols, rows);
        let id = tab.id.clone();
        vec![self.ask(
            PanelOp::TerminalResize(ResizeTerminal {
                id: id.clone(),
                cols,
                rows,
            }),
            Asked::Resize(id),
        )]
    }

    // --- Scrollback ----------------------------------------------------------------------

    fn history_pages(&mut self) -> Vec<PanelRequest> {
        let Some(tab) = self.active_mut() else {
            return Vec::new();
        };
        if tab.page_asked.is_some() || tab.scroll_back == 0 || tab.sub != Sub::Yes {
            return Vec::new();
        }
        if tab.screen.history_stale() {
            tab.screen.forget_history();
        }
        let Some(page) = tab.screen.missing_pages(tab.visible()).first().copied() else {
            return Vec::new();
        };
        tab.page_asked = Some(page);
        let id = tab.id.clone();
        vec![self.snapshot(id, Some(page))]
    }

    /// Scrolls `lines` back (positive: up into the scrollback).
    pub fn scroll(&mut self, lines: i64) -> Vec<PanelRequest> {
        let Some(tab) = self.active_mut() else {
            return Vec::new();
        };
        let most = tab.screen.history_len() as i64;
        tab.scroll_back = (tab.scroll_back as i64 + lines).clamp(0, most) as u64;
        self.history_pages()
    }

    /// Scrolls a page of the screen's height (`up`: into the scrollback).
    pub fn page(&mut self, up: bool) -> Vec<PanelRequest> {
        let rows = self
            .active()
            .map_or(1, |tab| i64::from(tab.screen.rows()).max(2) - 1);
        self.scroll(if up { rows } else { -rows })
    }

    /// To the oldest line (`top`) or back to the bottom.
    pub fn edge(&mut self, top: bool) -> Vec<PanelRequest> {
        self.scroll(if top { i64::MAX / 2 } else { i64::MIN / 2 })
    }

    // --- Selection -----------------------------------------------------------------------

    /// A press at `at` starts a selection there.
    pub fn select_from(&mut self, at: Point) {
        if let Some(tab) = self.active_mut() {
            tab.selection = Some(Selection::at(at));
        }
    }

    /// The pointer moved to `at` with the button down.
    pub fn select_to(&mut self, at: Point) {
        if let Some(selection) = self.active_mut().and_then(|tab| tab.selection.as_mut()) {
            selection.head = at;
        }
    }

    /// The selected text, when something is selected.
    pub fn selected_text(&self) -> Option<String> {
        let tab = self.active()?;
        let selection = tab.selection.filter(|s| !s.is_empty())?;
        let text = select::text(&tab.screen, &selection);
        (!text.is_empty()).then_some(text)
    }

    /// Drops the selection and leaves keyboard selection.
    pub fn clear_selection(&mut self) {
        if let Some(tab) = self.active_mut() {
            tab.selection = None;
            tab.marking = false;
        }
    }

    /// Starts selecting from the keyboard, at the cursor.
    pub fn start_marking(&mut self) {
        let Some(tab) = self.active_mut() else {
            return;
        };
        let at = Point {
            line: tab.cursor_line(),
            col: tab.screen.cursor().col,
        };
        tab.selection = Some(Selection::at(at));
        tab.marking = true;
    }

    /// Whether the keyboard selects.
    pub fn marking(&self) -> bool {
        self.active().is_some_and(|tab| tab.marking)
    }

    /// Moves the head of the keyboard selection; the view follows it.
    pub fn mark_step(&mut self, dx: i32, dy: i64) -> Vec<PanelRequest> {
        let Some(tab) = self.active_mut() else {
            return Vec::new();
        };
        let cols = tab.screen.cols();
        let total = tab.screen.total_lines();
        let Some(selection) = tab.selection.as_mut() else {
            return Vec::new();
        };
        selection.step(dx, dy, cols, total);
        let head = selection.head.line;
        let visible = tab.visible();
        if head < visible.start {
            tab.scroll_back += visible.start - head;
        } else if head >= visible.end {
            tab.scroll_back = tab.scroll_back.saturating_sub(head + 1 - visible.end);
        }
        self.history_pages()
    }

    /// The head of the keyboard selection to the start or end of its line.
    pub fn mark_line_edge(&mut self, end: bool) {
        let Some(tab) = self.active_mut() else {
            return;
        };
        let cols = tab.screen.cols();
        if let Some(selection) = tab.selection.as_mut() {
            selection.head.col = if end { cols } else { 0 };
        }
    }

    // --- Links ---------------------------------------------------------------------------

    /// A `Ctrl`+click on `address`: it waits for the user's yes. An address
    /// that is not a plain web one is ignored.
    pub fn ask_link(&mut self, address: &str) -> bool {
        match links::safe(address) {
            Some(address) => {
                self.link = Some(address);
                true
            }
            None => false,
        }
    }

    /// The user said yes: the address to open.
    pub fn confirm_link(&mut self) -> Option<String> {
        self.link.take()
    }

    /// The user said no.
    pub fn cancel_link(&mut self) {
        self.link = None;
    }
}

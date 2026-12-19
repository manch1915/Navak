//! The overview to the right of the feed, without GPUI: two floating cards
//! in a wide window, a rail of icons with one figure each in a narrow one.
//!
//! The first card is about the open session: its project and folder, the
//! changes of its working tree by file, and what fills its context. The
//! second is about everything around it: what waits in the outbox, the MCP
//! servers and the subscription's limits. Each part only reads what other
//! models already hold (the outbox, the MCP list, the limits, the feed);
//! the diff is the one thing the cards ask the engine for themselves, two
//! `git.diff` calls (unstaged and staged) per session, read again when the
//! session's summary changes, no more often than [`REREAD_EVERY`].
//!
//! The view is [`view`]; this module decides what it shows.

pub mod context;
pub mod palette;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;

use navak_core::limits::LimitWindow;
use navak_core::mcp::ServerState;
use navak_core::model::SessionId;
use navak_core::outbox::OutboxEntry;
use navak_ipc::{DiffTarget, GitDiff, GitDiffQuery};

use crate::engine::{
    ActionError, MCP_PANEL_REQUESTS, PanelOp, PanelReply, PanelRequest, RESOURCE_PANEL_REQUESTS,
    RequestId,
};
use crate::limits::{AccountRow, Tone, WindowRow};
use crate::mcp_panel::{ServerRow, is_healthy};

/// Requests of the cards are numbered from here: the upper half of the
/// resource panel's range, which never reaches this far.
pub const CARDS_REQUESTS: u64 =
    RESOURCE_PANEL_REQUESTS + (MCP_PANEL_REQUESTS - RESOURCE_PANEL_REQUESTS) / 2;

/// Windows at least this wide show the cards; narrower ones the rail.
pub const CARDS_FROM_PX: f32 = 1280.;

/// The least time between two reads of the diff, in milliseconds: a busy
/// turn changes the summary many times a minute.
pub const REREAD_EVERY: i64 = 3_000;

/// Files the changes card lists before the rest fold into one line.
pub const FILES_SHOWN: usize = 4;

/// Outbox entries the card lists.
pub const OUTBOX_SHOWN: usize = 2;

/// Failed MCP servers the card names.
pub const FAILED_SHOWN: usize = 2;

/// How the overview is drawn for the window's width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Two cards.
    Cards,
    /// A rail of icons.
    Rail,
}

/// The placement for a window `width` logical pixels wide.
pub fn placement(width: f32) -> Placement {
    if width >= CARDS_FROM_PX {
        Placement::Cards
    } else {
        Placement::Rail
    }
}

// --- Changes ---------------------------------------------------------------------

/// One changed file with its line counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    /// Path from the top of the working tree.
    pub path: String,
    /// Lines added.
    pub added: u32,
    /// Lines removed.
    pub removed: u32,
}

/// The changes of a working tree: staged and unstaged together, by file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSummary {
    /// Changed files, most changed lines first.
    pub files: Vec<FileChange>,
    /// The diff was cut by the engine's size limit: counts are a floor.
    pub truncated: bool,
}

impl ChangeSummary {
    /// Joins the diffs read (unstaged first): a file changed in both counts
    /// both its staged and unstaged lines.
    pub fn of(diffs: &[&GitDiff]) -> Self {
        let mut files: Vec<FileChange> = Vec::new();
        let mut truncated = false;
        for diff in diffs {
            truncated |= diff.truncated;
            for file in &diff.files {
                truncated |= file.truncated;
                let (added, removed) = line_counts(file);
                match files.iter_mut().find(|known| known.path == file.path) {
                    Some(known) => {
                        known.added = known.added.saturating_add(added);
                        known.removed = known.removed.saturating_add(removed);
                    }
                    None => files.push(FileChange {
                        path: file.path.clone(),
                        added,
                        removed,
                    }),
                }
            }
        }
        // Stable: files with as many changed lines keep git's order.
        files.sort_by_key(|file| std::cmp::Reverse(file.added.saturating_add(file.removed)));
        Self { files, truncated }
    }

    /// Lines added and removed in all files.
    pub fn totals(&self) -> (u32, u32) {
        self.files.iter().fold((0, 0), |(a, r), file| {
            (a.saturating_add(file.added), r.saturating_add(file.removed))
        })
    }
}

fn line_counts(file: &navak_ipc::GitFileDiff) -> (u32, u32) {
    let mut added = 0u32;
    let mut removed = 0u32;
    for line in file.hunks.iter().flat_map(|hunk| &hunk.lines) {
        match line.as_bytes().first() {
            Some(b'+') => added = added.saturating_add(1),
            Some(b'-') => removed = removed.saturating_add(1),
            _ => {}
        }
    }
    (added, removed)
}

/// What the changes card knows of the session it follows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ChangesState {
    /// No session, or nothing read yet.
    #[default]
    Unknown,
    /// Read.
    Ready(ChangeSummary),
    /// The read failed (no git folder, an older engine).
    Failed(ActionError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Unstaged,
    Staged,
}

/// The cards' own reads: the diff of the session in front.
#[derive(Debug, Default)]
pub struct CardsModel {
    session: Option<SessionId>,
    next_request: u64,
    asked: Vec<(RequestId, Asked)>,
    unstaged: Option<GitDiff>,
    staged: Option<GitDiff>,
    state: ChangesState,
    last_read: Option<i64>,
    /// A change came while a read was under way or too soon after one.
    dirty: bool,
}

/// What a nudge asks of the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Nudge {
    /// Send these now.
    Read(Vec<PanelRequest>),
    /// Nudge again after this many milliseconds.
    Later(i64),
    /// Nothing to do.
    Nothing,
}

impl CardsModel {
    /// Nothing followed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether an answer is the cards'.
    pub fn owns(request: RequestId) -> bool {
        (CARDS_REQUESTS..super::preview::PREVIEW_REQUESTS).contains(&request.0)
    }

    /// The session followed.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// What the changes card shows.
    pub fn changes(&self) -> &ChangesState {
        &self.state
    }

    /// The pane in front shows `session` now: what was read of the last
    /// one goes, the new one is read at once.
    pub fn follow(&mut self, session: Option<SessionId>, now: i64) -> Vec<PanelRequest> {
        if self.session == session {
            return Vec::new();
        }
        self.session = session;
        self.asked.clear();
        self.unstaged = None;
        self.staged = None;
        self.state = ChangesState::Unknown;
        self.last_read = None;
        self.dirty = false;
        self.read(now)
    }

    /// The link to the engine is up again: read anew.
    pub fn on_connected(&mut self, now: i64) -> Vec<PanelRequest> {
        self.asked.clear();
        self.dirty = false;
        self.read(now)
    }

    /// Something about `session` changed (its summary): read again, unless
    /// a read is under way or one went less than [`REREAD_EVERY`] ago.
    pub fn nudge(&mut self, session: &SessionId, now: i64) -> Nudge {
        if self.session.as_ref() != Some(session) {
            return Nudge::Nothing;
        }
        if !self.asked.is_empty() {
            self.dirty = true;
            return Nudge::Nothing;
        }
        if let Some(last) = self.last_read {
            let wait = last.saturating_add(REREAD_EVERY).saturating_sub(now);
            if wait > 0 {
                let first = !self.dirty;
                self.dirty = true;
                return if first {
                    Nudge::Later(wait)
                } else {
                    Nudge::Nothing
                };
            }
        }
        Nudge::Read(self.read(now))
    }

    /// The delayed nudge came: reads if a change is still owed.
    pub fn catch_up(&mut self, now: i64) -> Vec<PanelRequest> {
        if !self.dirty || !self.asked.is_empty() {
            return Vec::new();
        }
        self.read(now)
    }

    fn read(&mut self, now: i64) -> Vec<PanelRequest> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        self.dirty = false;
        self.last_read = Some(now);
        [
            (DiffTarget::Unstaged, Asked::Unstaged),
            (DiffTarget::Staged, Asked::Staged),
        ]
        .into_iter()
        .map(|(target, asked)| {
            self.next_request += 1;
            let request = RequestId(CARDS_REQUESTS + self.next_request);
            self.asked.push((request, asked));
            PanelRequest {
                request,
                op: PanelOp::GitDiff(GitDiffQuery {
                    session_id: session.clone(),
                    target,
                    base: None,
                    untracked: None,
                }),
            }
        })
        .collect()
    }

    /// The engine answered. Returns a read owed meanwhile, if any.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        now: i64,
    ) -> Vec<PanelRequest> {
        let Some(at) = self.asked.iter().position(|(id, _)| *id == request) else {
            // About a session left since: of no use.
            return Vec::new();
        };
        let (_, asked) = self.asked.remove(at);
        match outcome {
            Ok(PanelReply::GitDiff(diff)) => match asked {
                Asked::Unstaged => self.unstaged = Some(*diff),
                Asked::Staged => self.staged = Some(*diff),
            },
            Ok(_) => self.state = ChangesState::Failed(ActionError::Unknown),
            Err(error) => {
                // A staged diff an engine cannot read leaves the unstaged
                // one standing; an unstaged one that fails says it.
                if asked == Asked::Unstaged {
                    self.unstaged = None;
                    self.state = ChangesState::Failed(error);
                }
            }
        }
        if self.asked.is_empty() {
            if let Some(unstaged) = &self.unstaged {
                let diffs: Vec<&GitDiff> = std::iter::once(unstaged).chain(&self.staged).collect();
                self.state = ChangesState::Ready(ChangeSummary::of(&diffs));
            }
            if self.dirty {
                return self.read(now);
            }
        }
        Vec::new()
    }
}

// --- MCP -------------------------------------------------------------------------

/// A server that does not work, for the card's red line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownServer {
    /// Its name.
    pub name: String,
    /// Failed for good (until restarted), not waiting to try again.
    pub failed: bool,
    /// What the engine said last, if anything.
    pub error: Option<String>,
}

/// The servers that do not work: failed first, then those waiting to
/// restart, each group by name.
pub fn down_servers(servers: &[ServerRow]) -> Vec<DownServer> {
    let mut down: Vec<DownServer> = servers
        .iter()
        .filter(|row| !is_healthy(row.status.state))
        .map(|row| DownServer {
            name: row.status.name.to_string(),
            failed: row.status.state == ServerState::Failed,
            error: row
                .status
                .last_error
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
        })
        .collect();
    down.sort_by(|a, b| b.failed.cmp(&a.failed).then_with(|| a.name.cmp(&b.name)));
    down
}

// --- Limits ----------------------------------------------------------------------

/// One limit line of the card.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitLine {
    /// Which window.
    pub window: LimitWindow,
    /// The row it came from.
    pub row: WindowRow,
}

/// The windows reported by the focused session's account.
pub fn limit_lines(account: Option<AccountRow>) -> Vec<LimitLine> {
    let Some(account) = account else {
        return Vec::new();
    };
    account
        .windows
        .into_iter()
        .map(|row| LimitLine {
            window: row.window.clone(),
            row,
        })
        .collect()
}

/// Whether a limit's bar and figure take the warning colour.
pub fn limit_warns(row: &WindowRow) -> bool {
    row.current && row.tone != Tone::Normal
}

// --- Outbox ----------------------------------------------------------------------

/// The entries the outbox card lists: the oldest waiting first, as they
/// were asked for.
pub fn outbox_shown(pending: &[OutboxEntry]) -> Vec<&OutboxEntry> {
    // `pending` is newest first.
    pending.iter().rev().take(OUTBOX_SHOWN).collect()
}

// --- The rail ----------------------------------------------------------------------

/// What a cell of the rail stands for; a press opens its panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RailItem {
    /// The changes of the session.
    Changes,
    /// Its context.
    Context,
    /// The outbox.
    Outbox,
    /// The MCP servers.
    Mcp,
    /// The subscription's limits.
    Limits,
}

/// The cells of the rail, in order; the line between the session's and the
/// rest falls after [`RailItem::Context`].
pub const RAIL: [RailItem; 5] = [
    RailItem::Changes,
    RailItem::Context,
    RailItem::Outbox,
    RailItem::Mcp,
    RailItem::Limits,
];

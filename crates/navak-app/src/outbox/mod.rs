//! The outbox (protocol 1.21, `outbox.*`), without GPUI: actions that leave
//! the machine on the owner's behalf wait here for the owner's decision.
//!
//! What the panel holds: the entries that wait (read whole, up to
//! [`navak_ipc::MAX_OUTBOX_LIMIT`] a page) above the journal of decided ones
//! (sent, rejected, failed, expired), read page by page. The card shows the
//! entry under the cursor whole, with its log (`outbox.get`). `outbox.added`
//! and `outbox.changed` keep both lists and the counter current without
//! polling.
//!
//! What keeps an action from going out by accident:
//!
//! - «Send» needs two fresh presses within [`ARM_TIMEOUT`]; a press within
//!   [`MIN_SHOWN`] of the card being drawn, or a key held down, is no press;
//! - any change of the card under the cursor (another entry, a new text, a
//!   new state) drops an armed send and starts [`MIN_SHOWN`] again;
//! - focus leaving the panel, the panel closing, or an edit beginning drops
//!   an armed send;
//! - every decision carries an operation id made once per decision: a
//!   decision whose answer never came is repeated with the same id, and the
//!   engine answers the repeat with the first decision (`already_done`).
//!
//! - a decision names the revision of the entry the card showed
//!   (`expected_revision`, protocol 1.22): an entry edited since is not
//!   decided, the engine answers `conflict`, and the card asks to look again.
//!   An engine of 1.21 gets the decision without it (see
//!   [`crate::engine::PanelOp::OutboxDecide`]).
//!
//! A failed entry can be carried out once more (`outbox.retry`, protocol
//! 1.28), only by the owner and never by default:
//!
//! - «Send again» has a key of its own (`R`), never `Enter`, and only a
//!   fresh press on a card drawn for [`MIN_SHOWN`] counts;
//! - an entry that may have left already (the command ran, may have run, or
//!   its outcome is unknown) first shows what that means, and only a second,
//!   separate action (`Shift+R` or its button) sends it with the owner's word
//!   (`may_have_left_ok`). The engine refusing a retry without that word
//!   (`confirmation_required`) opens the same step; nothing was changed;
//! - any change of the card drops that step, as it drops an armed send;
//! - a retry whose answer never came is repeated with the same operation
//!   id, and the engine runs nothing twice.
//!
//! With an engine of 1.28 the window receives the outbox events of every
//! session ([`Outbox::set_engine_events`]): the waiting entries are read on
//! connecting only. With an older engine events come only for the sessions
//! the window follows, so the waiting entries are read again whenever the
//! panel opens, and there is no retry.
//!
//! A held call of an MCP tool (protocol 1.29) reads as a letter or a
//! message ([`mcp`]): its text fields are edited in place, the rest as JSON
//! checked before it goes, and a masked secret is never changed here.
//!
//! An engine older than 1.21 has no outbox: the client refuses the call
//! without sending it, and the panel says why instead of asking again.

pub mod mcp;
pub mod outcome;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use navak_core::model::SessionId;
use navak_ipc::{
    ClientError, DecideOutbox, EditOutbox, ErrorCode, Event, MAX_OUTBOX_LIMIT,
    MAX_OUTBOX_TEXT_BYTES, OutboxDecision, OutboxEntry, OutboxLogRecord, OutboxQuery, OutboxState,
    RetryOutbox,
};

use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};
pub use crate::switches::ARM_TIMEOUT;

/// A press sooner than this after the card was drawn is ignored.
pub const MIN_SHOWN: Duration = Duration::from_millis(400);

/// Requests of the outbox are numbered from here: above every pane's ids
/// (they end at `1 << 52`) and below the terminal panel's.
pub const OUTBOX_REQUESTS: u64 = 1 << 52;

/// Journal entries read a page at a time.
pub const JOURNAL_PAGE: u32 = 50;

/// Why an `outbox.*` call was refused, by the codes of protocol 1.21.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutboxRefusal {
    /// The engine is older than 1.21: it has no outbox. Nothing was sent.
    Unsupported,
    /// No such entry (`not_found`).
    Gone,
    /// The entry is no longer where the call expected it: decided in
    /// another window, expired, or the same operation id with another
    /// decision (`conflict`).
    Conflict,
    /// The engine refused the parameters (`bad_request`).
    BadRequest,
    /// The text is larger than the engine keeps (`too_large`).
    TooLarge,
    /// A retry of an entry that may have left needs the owner's word that
    /// they know it (`confirmation_required`); nothing changed.
    ConfirmationRequired,
    /// The engine is older than 1.28: it cannot carry a failed entry out
    /// again. Nothing was sent.
    RetryUnsupported,
}

/// A refusal of an `outbox.*` call the panel tells apart, or `None`.
pub(crate) fn refusal(error: &ClientError) -> Option<OutboxRefusal> {
    match error {
        ClientError::UnsupportedVersion { .. } => Some(OutboxRefusal::Unsupported),
        ClientError::Rpc(refused) => match refused.code {
            ErrorCode::UnknownMethod => Some(OutboxRefusal::Unsupported),
            ErrorCode::NotFound => Some(OutboxRefusal::Gone),
            ErrorCode::Conflict => Some(OutboxRefusal::Conflict),
            ErrorCode::BadRequest => Some(OutboxRefusal::BadRequest),
            ErrorCode::TooLarge => Some(OutboxRefusal::TooLarge),
            ErrorCode::ConfirmationRequired => Some(OutboxRefusal::ConfirmationRequired),
            _ => None,
        },
        _ => None,
    }
}

/// What the panel says went wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The engine refused for a reason told apart.
    Refused(OutboxRefusal),
    /// The call did not go or failed otherwise.
    Failed(ActionError),
    /// A decision got no answer: it may have gone through. The next press
    /// repeats it with the same operation id.
    Unsure,
    /// The entry changed after the card showed it (`conflict` on a
    /// decision): nothing was decided; look at it again.
    Changed,
    /// An edit left the text empty.
    EmptyText,
    /// An edit made the text larger than the engine keeps.
    TextTooLarge,
    /// A retry got no answer: it may have gone through. The next press
    /// repeats it with the same operation id.
    RetryUnsure,
    /// A retry found the entry no longer failed (`conflict`): retried from
    /// another window, or moved on. Nothing was started by this press.
    RetryConflict,
    /// The engine had taken this very retry already (`already_done`):
    /// nothing was started a second time.
    AlreadyRetried,
    /// An edit of a call's arguments was not sent: not JSON, not an
    /// object, or a masked value changed. Nothing went to the engine.
    McpEdit(mcp::McpEditError),
    /// The engine refused an edit of a call's arguments (`bad_request`):
    /// a masked value changed in place, or not one JSON object.
    McpRefused,
    /// A mask changed what could be edited. Unaffected field drafts remain available.
    HiddenEdit,
}

/// One press of «Send again» as it goes to the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retry {
    /// Made once per retry; a repeat carries the same.
    pub operation_id: String,
    /// The owner said they know the action may have left already.
    pub may_have_left_ok: bool,
}

/// Whether a failed entry may have left before it failed, so that a retry
/// needs the owner's word first. A failure without a reason, or of a later
/// engine, counts as "may have left": in doubt, ask.
pub fn may_have_left(entry: &OutboxEntry) -> bool {
    entry.failure.is_none_or(|failure| failure.may_have_left())
}

/// One decision as it goes to the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    /// Approve or reject.
    pub decision: OutboxDecision,
    /// Made once per decision; a repeat carries the same.
    pub operation_id: String,
    /// The revision of the entry the card showed when the decision was made.
    pub expected_revision: u32,
}

/// The entry under the cursor, as the card draws it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    /// The entry as last heard of.
    pub entry: OutboxEntry,
    /// Its steps, oldest first, once read.
    pub log: Option<Vec<OutboxLogRecord>>,
    /// The version of what the card shows, counted on this side: it moves
    /// whenever anything the card shows changes (the text, the state, the
    /// entry itself). An armed send holds for one version only. The
    /// engine's own number of the text is [`OutboxEntry::revision`].
    pub version: u64,
    /// When the card first drew this version.
    pub shown_at: Option<Instant>,
    /// The first press of «Send» and the version it was pressed on.
    pub armed: Option<(Instant, u64)>,
    /// The text is being edited.
    pub editing: bool,
    /// The edit is of a call's text fields, one editor each, not of the
    /// whole text.
    pub fields: bool,
    /// `outbox.edit` went; no answer yet.
    pub saving: bool,
    /// The output of the command is unfolded. Kept while the entry moves
    /// on, so a result that comes in does not fold what the owner opened.
    pub output_open: bool,
    /// The step that asks whether the owner knows a failed entry may have
    /// left already is shown.
    pub confirm_retry: bool,
    /// When that step was first drawn.
    pub confirm_shown_at: Option<Instant>,
}

impl Card {
    fn new(entry: OutboxEntry, version: u64) -> Self {
        Self {
            entry,
            log: None,
            version,
            shown_at: None,
            armed: None,
            editing: false,
            fields: false,
            saving: false,
            output_open: false,
            confirm_retry: false,
            confirm_shown_at: None,
        }
    }

    /// Whether the card's entry still waits for a decision.
    pub fn waits(&self) -> bool {
        self.entry.state == OutboxState::Pending
    }

    /// These approvals seal the exact reviewed bytes or command.
    pub(super) fn editable(&self) -> bool {
        self.waits()
            && !matches!(
                self.entry.class.as_str(),
                navak_core::outbox::ARTIFACT_PUBLISH_CLASS
                    | "preview_launch"
                    | navak_core::outbox::PREVIEW_LOG_CLASS
            )
    }

    /// Whether the card's entry failed.
    pub fn failed(&self) -> bool {
        self.entry.state == OutboxState::Failed
    }

    fn drop_retry_step(&mut self) {
        self.confirm_retry = false;
        self.confirm_shown_at = None;
    }
}

/// What a press of «Send» did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Press {
    /// The decision went.
    Send(PanelRequest),
    /// First press: the second within [`ARM_TIMEOUT`] sends.
    Armed,
    /// Not a press (too soon, held, nothing to send).
    Ignored,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Pending { first: bool },
    Journal { first: bool },
    Get(String),
    Decide { id: String, decision: Decision },
    Edit(String),
    Retry { id: String, retry: Retry },
}

/// Where one state ranks: a later step never gives way to an earlier one.
fn rank(state: OutboxState) -> u8 {
    match state {
        OutboxState::Pending => 0,
        OutboxState::Approved => 1,
        OutboxState::Sending => 2,
        _ => 3,
    }
}

/// The panel. See the module documentation.
#[derive(Debug)]
pub struct Outbox {
    open: bool,
    unsupported: bool,
    pending: Vec<OutboxEntry>,
    pending_next: Option<i64>,
    pending_read: bool,
    journal: Vec<OutboxEntry>,
    journal_next: Option<i64>,
    journal_read: bool,
    cursor: usize,
    card: Option<Card>,
    problem: Option<Problem>,
    /// Decisions whose answer never came, by entry: a press repeats them.
    unsure: HashMap<String, Decision>,
    /// Retries whose answer never came, by entry: a press repeats them.
    unsure_retry: HashMap<String, Retry>,
    /// The engine sends the outbox events of every session (protocol 1.28)
    /// and can carry a failed entry out again.
    engine_events: bool,
    /// Entries heard of while a first page is being read: they are newer
    /// than the page and go over it.
    fresh: Vec<OutboxEntry>,
    asked: Vec<(RequestId, Asked)>,
    next_request: u64,
    op_prefix: String,
    next_op: u64,
    versions: u64,
}

impl Outbox {
    /// Nothing read yet. `op_prefix` starts every operation id: unique to
    /// this run of the window, so ids never repeat across restarts.
    pub fn new(op_prefix: impl Into<String>) -> Self {
        Self {
            open: false,
            unsupported: false,
            pending: Vec::new(),
            pending_next: None,
            pending_read: false,
            journal: Vec::new(),
            journal_next: None,
            journal_read: false,
            cursor: 0,
            card: None,
            problem: None,
            unsure: HashMap::new(),
            unsure_retry: HashMap::new(),
            engine_events: false,
            fresh: Vec::new(),
            asked: Vec::new(),
            next_request: 0,
            op_prefix: op_prefix.into(),
            next_op: 0,
            versions: 0,
        }
    }

    /// Whether a request is the outbox's.
    pub fn owns(request: RequestId) -> bool {
        (OUTBOX_REQUESTS..crate::schedule::SCHEDULE_REQUESTS).contains(&request.0)
    }

    /// Whether the window should hand `event` over.
    pub fn wants(event: &Event) -> bool {
        matches!(
            event,
            Event::OutboxAdded { .. } | Event::OutboxChanged { .. }
        )
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(OUTBOX_REQUESTS + self.next_request);
        self.asked.push((request, asked));
        PanelRequest { request, op }
    }

    fn waiting(&self, test: impl Fn(&Asked) -> bool) -> bool {
        self.asked.iter().any(|(_, asked)| test(asked))
    }

    fn operation_id(&mut self) -> String {
        self.next_op += 1;
        format!("{}.{}", self.op_prefix, self.next_op)
    }

    fn next_version(&mut self) -> u64 {
        self.versions += 1;
        self.versions
    }

    // --- Reading -------------------------------------------------------------------

    /// Whether the panel shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The engine is older than 1.21: there is no outbox.
    pub fn unsupported(&self) -> bool {
        self.unsupported
    }

    /// Entries that wait, newest first.
    pub fn pending(&self) -> &[OutboxEntry] {
        &self.pending
    }

    /// Decided entries read so far, newest first.
    pub fn journal(&self) -> &[OutboxEntry] {
        &self.journal
    }

    /// Whether the waiting entries have been read.
    pub fn pending_read(&self) -> bool {
        self.pending_read
    }

    /// Whether the first page of the journal has come.
    pub fn journal_read(&self) -> bool {
        self.journal_read
    }

    /// Entries that wait, and whether more wait than were read.
    pub fn waiting_count(&self) -> (usize, bool) {
        (self.pending.len(), self.pending_next.is_some())
    }

    /// Whether another page can be read.
    pub fn has_more(&self) -> bool {
        self.pending_next.is_some() || self.journal_next.is_some()
    }

    /// Rows of the list: the waiting entries, then the journal.
    pub fn rows(&self) -> usize {
        self.pending.len() + self.journal.len()
    }

    /// The entry of a row.
    pub fn row(&self, row: usize) -> Option<&OutboxEntry> {
        if row < self.pending.len() {
            self.pending.get(row)
        } else {
            self.journal.get(row - self.pending.len())
        }
    }

    /// The row under the cursor.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The card of the entry under the cursor.
    pub fn card(&self) -> Option<&Card> {
        self.card.as_ref()
    }

    /// What went wrong last.
    pub fn problem(&self) -> Option<Problem> {
        self.problem.clone()
    }

    /// The id the server gave what the card's call sent, as it came: what
    /// the copy key puts on the clipboard.
    pub fn card_sent_id(&self) -> Option<&str> {
        let card = self.card.as_ref()?;
        card.entry.mcp.as_ref()?;
        card.entry
            .result
            .as_ref()?
            .sent_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
    }

    /// Whether «Send» waits for its second press at `now`: the same test
    /// [`Outbox::press_send`] makes, so the view never shows an arming that
    /// the next press would not honour.
    pub fn armed(&self, now: Instant) -> bool {
        self.card.as_ref().is_some_and(|card| {
            card.armed.is_some_and(|(at, on)| {
                on == card.version && now.saturating_duration_since(at) < ARM_TIMEOUT
            })
        })
    }

    /// Whether a decision on `id` went and got no answer yet.
    pub fn deciding(&self, id: &str) -> bool {
        self.waiting(|asked| matches!(asked, Asked::Decide { id: of, .. } if of == id))
    }

    /// The decision on `id` that got no answer: the next press repeats it.
    pub fn unsure(&self, id: &str) -> Option<&Decision> {
        self.unsure.get(id)
    }

    /// The session the card's entry came from.
    pub fn card_session(&self) -> Option<SessionId> {
        self.card.as_ref().map(|card| card.entry.session_id.clone())
    }

    /// Whether the engine sends the events of every session and can carry a
    /// failed entry out again (protocol 1.28).
    pub fn engine_events(&self) -> bool {
        self.engine_events
    }

    /// Whether the card offers «Send again»: its entry failed, the engine
    /// can retry, and the text is not being edited.
    pub fn can_retry(&self) -> bool {
        self.engine_events
            && self
                .card
                .as_ref()
                .is_some_and(|card| card.failed() && !card.editing)
    }

    /// Whether a retry of `id` went and got no answer yet.
    pub fn retrying(&self, id: &str) -> bool {
        self.waiting(|asked| matches!(asked, Asked::Retry { id: of, .. } if of == id))
    }

    /// The retry of `id` that got no answer: the next press repeats it.
    pub fn unsure_retry(&self, id: &str) -> Option<&Retry> {
        self.unsure_retry.get(id)
    }

    /// Whether the card asks whether the owner knows the entry may have
    /// left already.
    pub fn confirming_retry(&self) -> bool {
        self.card.as_ref().is_some_and(|card| card.confirm_retry)
    }

    // --- From the window -----------------------------------------------------------

    /// Whether the engine sends the outbox events of every session
    /// (`engine.subscribe`, protocol 1.28). Without them the panel reads the
    /// waiting entries again each time it opens, and offers no retry.
    pub fn set_engine_events(&mut self, on: bool) {
        self.engine_events = on;
        if !on && let Some(card) = &mut self.card {
            card.drop_retry_step();
        }
    }

    /// The link to the engine is up: everything is read again. A decision
    /// that went before the link broke is unsure now.
    pub fn on_connected(&mut self) -> Vec<PanelRequest> {
        self.unsupported = false;
        for (_, asked) in std::mem::take(&mut self.asked) {
            match asked {
                Asked::Decide { id, decision } => {
                    self.unsure.insert(id, decision);
                }
                Asked::Retry { id, retry } => {
                    self.unsure_retry.insert(id, retry);
                }
                _ => {}
            }
        }
        if let Some(card) = &mut self.card {
            card.saving = false;
            card.drop_retry_step();
        }
        self.fresh.clear();
        // What was read stays shown until the first pages replace it.
        let mut asks = vec![self.read_pending(None)];
        if self.open {
            asks.push(self.read_journal(None));
            asks.extend(self.read_card());
        }
        asks
    }

    /// Shows the panel. The journal is read once. The waiting entries are
    /// read anew every time unless the engine sends the events of every
    /// session: an older one sends them only for sessions this window
    /// follows, so an entry of another session shows here first.
    pub fn open(&mut self) -> Vec<PanelRequest> {
        self.open = true;
        if self.unsupported {
            return Vec::new();
        }
        let mut asks = Vec::new();
        let current = self.engine_events && self.pending_read;
        if !current && !self.waiting(|a| matches!(a, Asked::Pending { first: true })) {
            asks.push(self.read_pending(None));
        }
        if !self.journal_read && !self.waiting(|a| matches!(a, Asked::Journal { first: true })) {
            asks.push(self.read_journal(None));
        }
        asks.extend(self.follow_cursor());
        asks
    }

    /// Hides the panel. An armed send is dropped, an edit is left.
    pub fn close(&mut self) {
        self.open = false;
        if let Some(card) = &mut self.card {
            card.armed = None;
            card.editing = false;
            card.shown_at = None;
            card.drop_retry_step();
        }
    }

    /// The close button in the header. With an edit open it acts as Esc:
    /// the edit is left and the panel stays, so a click on it never throws
    /// away typed text together with the panel. Returns whether the panel
    /// hides.
    pub fn close_pressed(&mut self) -> bool {
        if self.card.as_ref().is_some_and(|card| card.editing) {
            self.cancel_edit();
            return false;
        }
        true
    }

    /// Focus left the panel or the window went to the back: an armed send
    /// and the step before a retry are dropped.
    pub fn focus_left(&mut self) {
        if let Some(card) = &mut self.card {
            card.armed = None;
            card.drop_retry_step();
        }
    }

    fn read_pending(&mut self, before: Option<i64>) -> PanelRequest {
        let first = before.is_none();
        self.ask(
            PanelOp::OutboxList(OutboxQuery {
                state: Some(OutboxState::Pending),
                session_id: None,
                before,
                limit: Some(MAX_OUTBOX_LIMIT),
            }),
            Asked::Pending { first },
        )
    }

    fn read_journal(&mut self, before: Option<i64>) -> PanelRequest {
        let first = before.is_none();
        self.ask(
            PanelOp::OutboxList(OutboxQuery {
                state: None,
                session_id: None,
                before,
                limit: Some(JOURNAL_PAGE),
            }),
            Asked::Journal { first },
        )
    }

    fn read_card(&mut self) -> Option<PanelRequest> {
        // Always asked anew: an answer to an earlier read may predate the
        // step that calls for this one.
        let id = self.card.as_ref()?.entry.id.clone();
        Some(self.ask(PanelOp::OutboxGet(id.clone()), Asked::Get(id)))
    }

    /// The next page: waiting entries first, then the journal.
    pub fn more(&mut self) -> Option<PanelRequest> {
        if self.unsupported {
            return None;
        }
        if let Some(before) = self.pending_next {
            if self.waiting(|a| matches!(a, Asked::Pending { .. })) {
                return None;
            }
            return Some(self.read_pending(Some(before)));
        }
        let before = self.journal_next?;
        if self.waiting(|a| matches!(a, Asked::Journal { .. })) {
            return None;
        }
        Some(self.read_journal(Some(before)))
    }

    /// The card follows the cursor: a new entry gets a new card and its log
    /// is read; the same entry keeps its card.
    fn follow_cursor(&mut self) -> Option<PanelRequest> {
        let Some(entry) = self.row(self.cursor).cloned() else {
            self.card = None;
            return None;
        };
        if self
            .card
            .as_ref()
            .is_some_and(|card| card.entry.id == entry.id)
        {
            return None;
        }
        let version = self.next_version();
        self.card = Some(Card::new(entry, version));
        self.problem = None;
        self.read_card()
    }

    /// Moves the cursor a row; at the end of the list the next page is read.
    pub fn step_cursor(&mut self, down: bool) -> Vec<PanelRequest> {
        let rows = self.rows();
        if rows == 0 {
            self.cursor = 0;
            return Vec::new();
        }
        let mut asks = Vec::new();
        if down && self.cursor + 1 >= rows {
            asks.extend(self.more());
        }
        self.cursor = if down {
            (self.cursor + 1).min(rows - 1)
        } else {
            self.cursor.saturating_sub(1)
        };
        asks.extend(self.follow_cursor());
        asks
    }

    /// Puts the cursor on `row` (a click).
    pub fn select(&mut self, row: usize) -> Vec<PanelRequest> {
        if row >= self.rows() {
            return Vec::new();
        }
        self.cursor = row;
        self.follow_cursor().into_iter().collect()
    }

    /// The card drew its current version: presses count from now.
    pub fn shown(&mut self, now: Instant) {
        if let Some(card) = &mut self.card {
            if card.shown_at.is_none() {
                card.shown_at = Some(now);
            }
            if card.confirm_retry && card.confirm_shown_at.is_none() {
                card.confirm_shown_at = Some(now);
            }
        }
    }

    fn may_press(&self, held: bool, now: Instant) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        !held
            && card.waits()
            && !card.editing
            && !card.saving
            && !self.deciding(&card.entry.id)
            && card
                .shown_at
                .is_some_and(|at| now.saturating_duration_since(at) >= MIN_SHOWN)
    }

    fn decide(&mut self, decision: Decision) -> Option<PanelRequest> {
        let card = self.card.as_mut()?;
        card.armed = None;
        let id = card.entry.id.clone();
        self.problem = None;
        Some(self.ask(
            PanelOp::OutboxDecide(DecideOutbox {
                id: id.clone(),
                decision: decision.decision,
                operation_id: decision.operation_id.clone(),
                expected_revision: Some(decision.expected_revision),
            }),
            Asked::Decide { id, decision },
        ))
    }

    /// «Send». The first fresh press arms; the second within
    /// [`ARM_TIMEOUT`], on the same version of the card, approves. A held
    /// key, a press before the card was drawn or within [`MIN_SHOWN`] of
    /// it, is no press. After an approval that got no answer, a press
    /// repeats it with the same operation id.
    pub fn press_send(&mut self, held: bool, now: Instant) -> Press {
        if !self.may_press(held, now) {
            return Press::Ignored;
        }
        let Some(card) = self.card.as_mut() else {
            return Press::Ignored;
        };
        let repeat = self
            .unsure
            .get(&card.entry.id)
            .filter(|unsure| unsure.decision == OutboxDecision::Approve)
            .cloned();
        let decision = match repeat {
            Some(decision) => decision,
            None => {
                let confirms = card.armed.is_some_and(|(at, version)| {
                    version == card.version && now.saturating_duration_since(at) < ARM_TIMEOUT
                });
                if !confirms {
                    card.armed = Some((now, card.version));
                    return Press::Armed;
                }
                let expected_revision = card.entry.revision;
                Decision {
                    decision: OutboxDecision::Approve,
                    operation_id: self.operation_id(),
                    expected_revision,
                }
            }
        };
        match self.decide(decision) {
            Some(ask) => Press::Send(ask),
            None => Press::Ignored,
        }
    }

    /// «Reject»: one fresh press. After a rejection that got no answer, a
    /// press repeats it with the same operation id.
    pub fn reject(&mut self, held: bool, now: Instant) -> Option<PanelRequest> {
        if !self.may_press(held, now) {
            return None;
        }
        let (id, expected_revision) = {
            let card = self.card.as_ref()?;
            (card.entry.id.clone(), card.entry.revision)
        };
        let decision = match self
            .unsure
            .get(&id)
            .filter(|unsure| unsure.decision == OutboxDecision::Reject)
        {
            Some(decision) => decision.clone(),
            None => Decision {
                decision: OutboxDecision::Reject,
                operation_id: self.operation_id(),
                expected_revision,
            },
        };
        self.decide(decision)
    }

    fn may_retry(&self, held: bool, now: Instant) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        !held
            && self.can_retry()
            && !card.saving
            && !self.retrying(&card.entry.id)
            && card
                .shown_at
                .is_some_and(|at| now.saturating_duration_since(at) >= MIN_SHOWN)
    }

    fn send_retry(&mut self, retry: Retry) -> Option<PanelRequest> {
        let card = self.card.as_mut()?;
        card.drop_retry_step();
        let id = card.entry.id.clone();
        let revision = card.entry.revision;
        self.problem = None;
        Some(self.ask(
            PanelOp::OutboxRetry(RetryOutbox {
                id: id.clone(),
                operation_id: retry.operation_id.clone(),
                may_have_left_ok: retry.may_have_left_ok,
                // A retry after the target changed sends to the target the card shows:
                // it names the revision it was made on, as an approval does.
                expected_revision: Some(revision),
            }),
            Asked::Retry { id, retry },
        ))
    }

    /// «Send again» (`R`) on a failed entry. A retry that got no answer is
    /// repeated with the same operation id. An entry that may have left
    /// already is not sent: the card first asks whether the owner knows
    /// that ([`Self::confirm_retry`]). A held key, a press before the card
    /// was drawn or within [`MIN_SHOWN`] of it, is no press.
    pub fn press_retry(&mut self, held: bool, now: Instant) -> Option<PanelRequest> {
        if !self.may_retry(held, now) {
            return None;
        }
        let card = self.card.as_mut()?;
        if let Some(repeat) = self.unsure_retry.get(&card.entry.id).cloned() {
            return self.send_retry(repeat);
        }
        if may_have_left(&card.entry) {
            if !card.confirm_retry {
                card.confirm_retry = true;
                card.confirm_shown_at = None;
                card.armed = None;
            }
            return None;
        }
        let retry = Retry {
            operation_id: self.operation_id(),
            may_have_left_ok: false,
        };
        self.send_retry(retry)
    }

    /// «I know it may have gone: send again» (`Shift+R`): only while the
    /// card asks it, and only once that question has been drawn for
    /// [`MIN_SHOWN`]. Sends the retry with the owner's word.
    pub fn confirm_retry(&mut self, held: bool, now: Instant) -> Option<PanelRequest> {
        if !self.may_retry(held, now) {
            return None;
        }
        let card = self.card.as_ref()?;
        let asked_long_enough = card.confirm_retry
            && card
                .confirm_shown_at
                .is_some_and(|at| now.saturating_duration_since(at) >= MIN_SHOWN);
        if !asked_long_enough {
            return None;
        }
        let retry = Retry {
            operation_id: self.operation_id(),
            may_have_left_ok: true,
        };
        self.send_retry(retry)
    }

    /// Leaves the question before a retry; nothing is sent.
    pub fn cancel_retry(&mut self) {
        if let Some(card) = &mut self.card {
            card.drop_retry_step();
        }
    }

    /// «Edit»: only an entry that waits; an armed send is dropped. Returns
    /// the text to put in the editor.
    pub fn begin_edit(&mut self) -> Option<String> {
        let card = self.card.as_mut()?;
        if !card.editable() || card.saving {
            return None;
        }
        if card.entry.text == navak_core::outbox::HIDDEN_OUTBOX_JSON
            || (card.entry.mcp.is_none() && mcp::is_masked(&card.entry.text))
        {
            self.problem = Some(Problem::HiddenEdit);
            return None;
        }
        card.editing = true;
        card.fields = false;
        card.armed = None;
        Some(card.entry.text.clone())
    }

    /// «Edit» of a call of an MCP tool: its plain text fields, each in an
    /// editor of its own. `None` for a command, an entry that does not
    /// wait, or a call without such fields (it is edited as JSON).
    /// Returns each field's key and text as it is.
    pub fn begin_field_edit(&mut self) -> Option<Vec<(String, String)>> {
        let card = self.card.as_mut()?;
        if !card.editable() || card.saving || card.entry.mcp.is_none() {
            return None;
        }
        let values = mcp::editable_values(&card.entry.text);
        if values.is_empty() {
            return None;
        }
        card.editing = true;
        card.fields = true;
        card.armed = None;
        Some(values)
    }

    /// Folds or unfolds the output of the card's command. Only an entry
    /// with output to show unfolds; returns whether anything changed.
    pub fn toggle_output(&mut self) -> bool {
        let Some(card) = self.card.as_mut() else {
            return false;
        };
        if card.editing {
            return false;
        }
        let has_output = outcome::outcome(&card.entry).is_some_and(|o| o.has_output());
        if !has_output && !card.output_open {
            return false;
        }
        card.output_open = !card.output_open && has_output;
        true
    }

    /// Leaves the edit without saving.
    pub fn cancel_edit(&mut self) {
        if let Some(card) = &mut self.card {
            card.editing = false;
            card.fields = false;
            // Closing or hiding an editor cannot cancel an edit already at the engine.
            // Its reply releases the saving guard.
        }
    }

    /// Saves the edited text. The same text leaves the edit and sends
    /// nothing; an empty or too large one stays in the editor. The text of
    /// a call of an MCP tool must be one JSON object with every masked
    /// value as shown, or it stays in the editor with the reason.
    pub fn save_edit(&mut self, text: &str) -> Option<PanelRequest> {
        let card = self.card.as_ref()?;
        if !card.editing || card.fields || card.saving || !card.waits() {
            return None;
        }
        if card.entry.mcp.is_some()
            && !text.is_empty()
            && let Err(error) = mcp::check_json_edit(&card.entry.text, text)
        {
            self.problem = Some(Problem::McpEdit(error));
            return None;
        }
        self.send_edit(text)
    }

    /// Saves the edited text fields of a call (key, new text): the shown
    /// arguments with those strings put in place go to the engine whole.
    /// Unchanged fields leave the edit and send nothing.
    pub fn save_fields(&mut self, edits: &[(String, String)]) -> Option<PanelRequest> {
        let card = self.card.as_ref()?;
        if !card.editing || !card.fields || card.saving || !card.waits() {
            return None;
        }
        let text = match mcp::apply_field_edits(&card.entry.text, edits) {
            Ok(text) => text,
            Err(error) => {
                self.problem = Some(Problem::McpEdit(error));
                return None;
            }
        };
        let unchanged = mcp::editable_values(&card.entry.text)
            .iter()
            .all(|(key, was)| edits.iter().all(|(k, now)| k != key || now == was));
        if unchanged {
            if let Some(card) = &mut self.card {
                card.editing = false;
                card.fields = false;
            }
            return None;
        }
        self.send_edit(&text)
    }

    fn send_edit(&mut self, text: &str) -> Option<PanelRequest> {
        let card = self.card.as_mut()?;
        if text.is_empty() {
            self.problem = Some(Problem::EmptyText);
            return None;
        }
        if text.len() > MAX_OUTBOX_TEXT_BYTES {
            self.problem = Some(Problem::TextTooLarge);
            return None;
        }
        if text == card.entry.text {
            card.editing = false;
            card.fields = false;
            return None;
        }
        card.saving = true;
        card.armed = None;
        let id = card.entry.id.clone();
        self.problem = None;
        Some(self.ask(
            PanelOp::OutboxEdit(EditOutbox {
                id: id.clone(),
                text: text.to_owned(),
                // The old translation was of the old text: it goes.
                translation: None,
            }),
            Asked::Edit(id),
        ))
    }

    // --- Keeping the lists ------------------------------------------------------------

    /// Puts what the engine says of an entry into the lists and the card.
    fn absorb(&mut self, entry: OutboxEntry) {
        self.absorb_with(entry, false);
    }

    /// [`Self::absorb`] of what an event says. Events come in the order the
    /// engine took its steps, so a failed entry approved again by a retry
    /// (protocol 1.28) moves back past `failed`; a read answer saying so may
    /// predate the failure and does not.
    fn absorb_event(&mut self, entry: OutboxEntry) {
        self.absorb_with(entry, true);
    }

    fn absorb_with(&mut self, entry: OutboxEntry, from_event: bool) {
        let selected = self.row(self.cursor).map(|e| e.id.clone());
        let known = self
            .pending
            .iter()
            .chain(self.journal.iter())
            .find(|e| e.id == entry.id);
        let retried = |known: &OutboxEntry| {
            from_event
                && known.state == OutboxState::Failed
                && matches!(entry.state, OutboxState::Approved | OutboxState::Sending)
        };
        if let Some(known) = known
            && !retried(known)
            && (rank(known.state), known.revision) > (rank(entry.state), entry.revision)
        {
            // An older word on an entry that moved on since.
            return;
        }
        self.pending.retain(|e| e.id != entry.id);
        let was_in_journal = self.journal.iter().any(|e| e.id == entry.id);
        self.journal.retain(|e| e.id != entry.id);
        if entry.state == OutboxState::Pending {
            insert_newest_first(&mut self.pending, entry.clone());
        } else {
            self.unsure.remove(&entry.id);
            if entry.state != OutboxState::Failed {
                // The retry went through: a press would start a new one.
                self.unsure_retry.remove(&entry.id);
            }
            if self.journal_read || was_in_journal {
                insert_newest_first(&mut self.journal, entry.clone());
            }
        }
        if let Some(card) = &mut self.card
            && card.entry.id == entry.id
            && card.entry != entry
        {
            self.versions += 1;
            card.version = self.versions;
            card.armed = None;
            card.shown_at = None;
            card.drop_retry_step();
            if entry.state != OutboxState::Pending {
                card.editing = false;
                card.fields = false;
            }
            card.entry = entry;
        }
        self.relocate(selected);
    }

    /// Keeps the cursor on the entry it was on.
    fn relocate(&mut self, selected: Option<String>) {
        let rows = self.rows();
        if let Some(id) = selected
            && let Some(at) = (0..rows).find(|&row| self.row(row).is_some_and(|e| e.id == id))
        {
            self.cursor = at;
            return;
        }
        self.cursor = self.cursor.min(rows.saturating_sub(1));
    }

    fn reading_first_page(&self) -> bool {
        self.waiting(|a| {
            matches!(
                a,
                Asked::Pending { first: true } | Asked::Journal { first: true }
            )
        })
    }

    // --- From the engine -------------------------------------------------------------

    /// An `outbox.added` or `outbox.changed`; returns what to read next.
    pub fn on_event(&mut self, event: &Event) -> Vec<PanelRequest> {
        let (Event::OutboxAdded { entry } | Event::OutboxChanged { entry }) = event else {
            return Vec::new();
        };
        if self.unsupported {
            return Vec::new();
        }
        let entry = (**entry).clone();
        if self.reading_first_page() {
            self.fresh.push(entry.clone());
        }
        let on_card = self
            .card
            .as_ref()
            .is_some_and(|card| card.entry.id == entry.id);
        self.absorb_event(entry);
        let mut asks = Vec::new();
        if self.open && self.card.is_none() {
            asks.extend(self.follow_cursor());
        } else if self.open && on_card {
            // A new step in its log.
            asks.extend(self.read_card());
        }
        asks
    }

    /// The engine answered; returns what to read next.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let Some(at) = self.asked.iter().position(|(id, _)| *id == request) else {
            return Vec::new();
        };
        let (_, asked) = self.asked.remove(at);
        if let Ok(PanelReply::OutboxRefused(OutboxRefusal::Unsupported)) = outcome {
            self.unsupported = true;
            self.pending.clear();
            self.journal.clear();
            self.pending_next = None;
            self.journal_next = None;
            self.pending_read = true;
            self.journal_read = true;
            self.card = None;
            self.cursor = 0;
            self.asked.clear();
            self.problem = Some(Problem::Refused(OutboxRefusal::Unsupported));
            return Vec::new();
        }
        match asked {
            Asked::Pending { first } => self.listed(true, first, outcome),
            Asked::Journal { first } => self.listed(false, first, outcome),
            Asked::Get(id) => self.read(&id, outcome),
            Asked::Decide { id, decision } => self.decided(&id, decision, outcome),
            Asked::Edit(id) => self.edited(&id, outcome),
            Asked::Retry { id, retry } => self.retried(&id, retry, outcome),
        }
    }

    fn retried(
        &mut self,
        id: &str,
        retry: Retry,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let on_card = self.card.as_ref().is_some_and(|card| card.entry.id == id);
        match outcome {
            Ok(PanelReply::OutboxDecided(decided)) => {
                self.unsure_retry.remove(id);
                let already_done = decided.already_done;
                self.absorb(decided.entry);
                if on_card {
                    if already_done {
                        self.problem = Some(Problem::AlreadyRetried);
                    }
                    return self.read_card().into_iter().collect();
                }
            }
            Err(ActionError::Unknown) => {
                // It may have gone through: the next press repeats it with
                // the same id, and the engine starts nothing twice.
                self.unsure_retry.insert(id.to_owned(), retry);
                if on_card {
                    self.problem = Some(Problem::RetryUnsure);
                }
            }
            Ok(PanelReply::OutboxRefused(OutboxRefusal::ConfirmationRequired)) => {
                // Nothing changed: the engine wants the owner's word first.
                self.unsure_retry.remove(id);
                if on_card && let Some(card) = &mut self.card {
                    card.confirm_retry = true;
                    card.confirm_shown_at = None;
                }
            }
            Ok(PanelReply::OutboxRefused(OutboxRefusal::Conflict)) => {
                self.unsure_retry.remove(id);
                if on_card {
                    self.problem = Some(Problem::RetryConflict);
                    return self.read_card().into_iter().collect();
                }
            }
            Ok(PanelReply::OutboxRefused(OutboxRefusal::RetryUnsupported)) => {
                self.engine_events = false;
                if on_card {
                    self.problem = Some(Problem::Refused(OutboxRefusal::RetryUnsupported));
                }
            }
            other => {
                if on_card {
                    self.fail(other);
                }
            }
        }
        Vec::new()
    }

    fn fail(&mut self, outcome: Result<PanelReply, ActionError>) {
        self.problem = Some(match outcome {
            Ok(PanelReply::OutboxRefused(refusal)) => Problem::Refused(refusal),
            Err(error) => Problem::Failed(error),
            Ok(_) => Problem::Failed(ActionError::Failed),
        });
    }

    fn listed(
        &mut self,
        pending: bool,
        first: bool,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let Ok(PanelReply::OutboxPage(page)) = outcome else {
            if pending {
                self.pending_read = true;
            } else {
                self.journal_read = true;
            }
            self.fail(outcome);
            return Vec::new();
        };
        let selected = self.row(self.cursor).map(|e| e.id.clone());
        if pending {
            if first {
                self.pending.clear();
            }
            self.pending_next = page.next_before;
            self.pending_read = true;
        } else {
            if first {
                self.journal.clear();
            }
            self.journal_next = page.next_before;
            self.journal_read = true;
        }
        for entry in page.entries {
            self.absorb(entry);
        }
        if first {
            // Heard of while the page was read: newer than the page.
            let fresh = if self.reading_first_page() {
                self.fresh.clone()
            } else {
                std::mem::take(&mut self.fresh)
            };
            for entry in fresh {
                self.absorb_event(entry);
            }
        }
        self.relocate(selected);
        if self.open {
            self.follow_cursor().into_iter().collect()
        } else {
            Vec::new()
        }
    }

    fn read(&mut self, id: &str, outcome: Result<PanelReply, ActionError>) -> Vec<PanelRequest> {
        match outcome {
            Ok(PanelReply::OutboxDetail(detail)) => {
                let navak_ipc::OutboxDetail { entry, log } = *detail;
                self.absorb(entry);
                if let Some(card) = &mut self.card
                    && card.entry.id == id
                {
                    card.log = Some(log);
                }
            }
            other => {
                if self.card.as_ref().is_some_and(|card| card.entry.id == id) {
                    self.fail(other);
                }
            }
        }
        Vec::new()
    }

    fn decided(
        &mut self,
        id: &str,
        decision: Decision,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let on_card = self.card.as_ref().is_some_and(|card| card.entry.id == id);
        match outcome {
            Ok(PanelReply::OutboxDecided(decided)) => {
                self.unsure.remove(id);
                self.absorb(decided.entry);
                if on_card {
                    return self.read_card().into_iter().collect();
                }
            }
            Err(ActionError::Unknown) => {
                // It may have gone through: the next press repeats it with
                // the same id, and the engine finds the first.
                self.unsure.insert(id.to_owned(), decision);
                if on_card {
                    self.problem = Some(Problem::Unsure);
                }
            }
            Ok(PanelReply::OutboxRefused(OutboxRefusal::Conflict)) => {
                // Edited after it was shown, or decided elsewhere: nothing
                // was decided; the card is read again and looked at anew.
                self.unsure.remove(id);
                if on_card {
                    if let Some(card) = &mut self.card {
                        card.armed = None;
                        card.shown_at = None;
                    }
                    self.problem = Some(Problem::Changed);
                    return self.read_card().into_iter().collect();
                }
            }
            other => {
                if on_card {
                    self.fail(other);
                }
            }
        }
        Vec::new()
    }

    fn edited(&mut self, id: &str, outcome: Result<PanelReply, ActionError>) -> Vec<PanelRequest> {
        let on_card = self.card.as_ref().is_some_and(|card| card.entry.id == id);
        if on_card && let Some(card) = &mut self.card {
            card.saving = false;
        }
        match outcome {
            Ok(PanelReply::OutboxEdited(entry)) => {
                if on_card && let Some(card) = &mut self.card {
                    card.editing = false;
                    card.fields = false;
                }
                self.absorb(*entry);
                if on_card {
                    return self.read_card().into_iter().collect();
                }
            }
            Ok(PanelReply::OutboxRefused(OutboxRefusal::BadRequest))
                if on_card
                    && self
                        .card
                        .as_ref()
                        .is_some_and(|card| card.entry.mcp.is_some()) =>
            {
                // The editor stays open with what was typed: nothing changed.
                self.problem = Some(Problem::McpRefused);
            }
            Ok(PanelReply::OutboxRefused(OutboxRefusal::Conflict)) if on_card => {
                if let Some(card) = &mut self.card {
                    card.editing = false;
                    card.fields = false;
                }
                self.problem = Some(Problem::Refused(OutboxRefusal::Conflict));
                return self.read_card().into_iter().collect();
            }
            other => {
                if on_card {
                    self.fail(other);
                }
            }
        }
        Vec::new()
    }
}

fn insert_newest_first(list: &mut Vec<OutboxEntry>, entry: OutboxEntry) {
    let at = list
        .iter()
        .position(|e| e.created_at < entry.created_at)
        .unwrap_or(list.len());
    list.insert(at, entry);
}

/// Text as the card may draw it: line breaks and tabs stay; every other
/// control character, direction mark, zero-width or invisible format
/// character becomes a visible `<U+XXXX>`, so no part of what goes out can
/// hide or reorder itself.
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let hidden = match ch {
            '\n' | '\t' => false,
            '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}' => true,
            _ => ch.is_control(),
        };
        if hidden {
            out.push_str(&format!("<U+{:04X}>", ch as u32));
        } else {
            out.push(ch);
        }
    }
    out
}

//! The message queue of the open session, without its look: the cards over
//! the message field, what the user may do with each, and how answers and
//! events of the engine change them.
//!
//! The engine owns the queue. [`Board`] shows what the last read brought
//! and asks for another read on every `queue.changed`; it never changes a
//! card on its own, with two exceptions that stop a stale read from showing
//! the past: a card the user took back or removed stays hidden once the
//! engine confirmed it, and an edit the engine confirmed keeps its new text
//! in reads asked for before it.
//!
//! Text the user wrote never goes silently: a card taken back, an edit the
//! engine did not take, an editor closed under a card that left, all come
//! back into the editor or the message field ([`Returned`]).
//!
//! Only one read is under way at a time: events that come meanwhile ask for
//! one more read after it, so a burst of changes costs two reads, not one
//! each. Operations on a card mark it busy until their answer comes, so a
//! second press cannot send the same change twice.
//!
//! Nothing here knows GPUI; the view lives in [`crate::queue_view`].

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use navak_core::model::{
    Attachment, DeliveryMode, InterruptState, QueueItem, QueueItemId, QueueStatus, SessionId,
    SessionState,
};

use crate::composer::{AttachmentKind, Attachments};
use crate::engine::{ActionError, QueueOp, QueueReply, QueueRequest, QueueSnapshot, RequestId};

/// Request ids of the queue start here, apart from the panel's and the
/// message field's, so a log line says who asked.
pub const QUEUE_REQUESTS: u64 = 1 << 61;

/// Cards drawn at once; the rest are counted. The window stays the same
/// height whatever the queue holds, and drawing costs the same.
pub const VISIBLE_CARDS: usize = 4;

/// Where a message stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Waits for the turn to end.
    AfterTurn,
    /// Marked to go into the turn; waits for the engine to write it.
    Steer,
    /// Written into the running turn; the agent reads it after its current
    /// tool call. It can no longer be changed.
    Steered,
}

/// One message over the field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    /// The engine's id.
    pub id: QueueItemId,
    /// The whole text.
    pub text: String,
    /// Where it stands.
    pub stage: Stage,
    /// Files sent with it.
    pub attachments: usize,
    /// The files themselves, for a take-back.
    pub files: Vec<Attachment>,
}

impl Card {
    fn of(item: &QueueItem) -> Self {
        let stage = match (item.status, item.delivery) {
            (QueueStatus::Queued, DeliveryMode::AfterTurn) => Stage::AfterTurn,
            (QueueStatus::Queued, DeliveryMode::Steer) => Stage::Steer,
            _ => Stage::Steered,
        };
        Self {
            id: item.id,
            text: item.text.clone(),
            stage,
            attachments: item.attachments.len(),
            files: item.attachments.clone(),
        }
    }

    /// Whether it still waits in the queue (and so may be changed).
    pub fn is_waiting(&self) -> bool {
        self.stage != Stage::Steered
    }

    /// Whether it can go into the turn: the engine refuses a command.
    pub fn can_steer(&self) -> bool {
        self.stage == Stage::AfterTurn && !self.text.trim_start().starts_with('/')
    }
}

/// How far a stop the user asked for got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// Asked; the engine has not said it reached the agent.
    Asked,
    /// The agent got the request; the turn has not ended yet.
    Requested,
    /// The turn did not end within the engine's wait; it may still.
    TimedOut,
}

/// What a card operation was, for its notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpKind {
    /// New text.
    Edit,
    /// Another place.
    Move,
    /// Removed.
    Cancel,
    /// Taken back into the field.
    TakeBack,
    /// Into the turn.
    Steer,
    /// The queue goes on.
    Resume,
    /// The turn stops.
    Stop,
}

/// What the board says over the cards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The engine did not do it.
    Failed(OpKind, ActionError),
    /// A command cannot go into a turn; it waits for the turn's end.
    CannotSteerCommand,
    /// The queue could not be read; the cards may be out of date.
    ReadFailed(ActionError),
    /// An edit that could not be saved went into the message field.
    EditInField,
    /// So many files of a message taken back did not fit into the field.
    FilesLeft(usize),
}

/// Why a text goes back into the message field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The user took the message back and the engine removed it.
    TakenBack,
    /// The removal's answer was lost: the message may still wait.
    MaybeQueued,
    /// An edit could not be saved and the card is no longer there to edit.
    EditNotSaved,
}

/// A message on its way back into the field of its session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Returned {
    /// The session whose field gets it.
    pub session: SessionId,
    /// The text.
    pub text: String,
    /// Files that go with it, under their engine ids.
    pub files: Vec<Attachment>,
    /// Why it comes back.
    pub why: Why,
}

/// An operation on its way.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pending {
    kind: OpKind,
    card: Option<QueueItemId>,
    /// The text an edit sends.
    text: Option<String>,
}

/// The queue of the open session. See the module documentation.
#[derive(Debug, Default)]
pub struct Board {
    session: Option<SessionId>,
    cards: Vec<Card>,
    paused: bool,
    waiting_for_slot: bool,
    /// The engine holds the queue for the agent's subscription limit.
    limit_paused: bool,
    /// What the window knows about that limit from the limits panel: whose,
    /// and until when.
    limit_hold: Option<crate::limits::LimitHold>,
    /// What the engine itself says of the hold with the session's runtime
    /// (protocol 1.28): it comes before any `limits.get` and wins over it.
    runtime_hold: Option<crate::limits::LimitHold>,
    turn: bool,
    link_down: bool,
    stop: Option<Stop>,
    selected: Option<QueueItemId>,
    /// The read under way, and whether another must follow it.
    reading: Option<RequestId>,
    read_again: bool,
    /// Whether any read came for this session yet.
    loaded: bool,
    pending: HashMap<RequestId, Pending>,
    /// Cards the engine removed at the user's word; hidden until a read no
    /// longer has them.
    gone: HashSet<QueueItemId>,
    /// Texts the engine took for cards, with the edit's request: a read
    /// asked for before it may not have the text yet, one asked for after
    /// it runs after it on the bridge and knows better.
    edited: HashMap<QueueItemId, (String, RequestId)>,
    notice: Option<Notice>,
    next_request: u64,
    /// Take-backs and edits on their way, with what they carry; kept
    /// across sessions, so an answer that comes after a switch still
    /// finds its text.
    carried: HashMap<RequestId, Carried>,
    /// Messages for the field; kept across sessions until their field takes them.
    returned: Vec<Returned>,
    /// An edit to open again with its text: the engine did not take it.
    reopen: Option<(QueueItemId, String)>,
}

/// What a take-back or an edit on its way carries.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Carried {
    session: SessionId,
    kind: OpKind,
    card: QueueItemId,
    text: String,
    files: Vec<Attachment>,
}

impl Board {
    /// An empty board with no session.
    pub fn new() -> Self {
        Self {
            next_request: QUEUE_REQUESTS,
            ..Self::default()
        }
    }

    /// Moves the request ids up by `base`, before the first request: each
    /// pane of a split window draws from a range of its own.
    pub fn shift_requests(&mut self, base: u64) {
        self.next_request += base;
    }

    fn request(&mut self, op: QueueOp) -> Option<QueueRequest> {
        let session = self.session.clone()?;
        let request = RequestId(self.next_request);
        self.next_request += 1;
        Some(QueueRequest {
            request,
            session,
            op,
        })
    }

    fn read(&mut self) -> Option<QueueRequest> {
        if self.reading.is_some() {
            self.read_again = true;
            return None;
        }
        let request = self.request(QueueOp::Read)?;
        self.reading = Some(request.request);
        self.read_again = false;
        Some(request)
    }

    // --- From the window ---------------------------------------------------------

    /// Shows the queue of `session` (or none) from now on: what was shown
    /// goes, and a read starts. Answers for the session left are ignored.
    pub fn open(&mut self, session: Option<SessionId>) -> Option<QueueRequest> {
        if self.session == session {
            return None;
        }
        let next_request = self.next_request;
        let link_down = self.link_down;
        let carried = std::mem::take(&mut self.carried);
        let mut returned = std::mem::take(&mut self.returned);
        // An edit to open again cannot open in another session: its text
        // waits in the field of its own.
        if let (Some((_, text)), Some(left)) = (self.reopen.take(), self.session.clone()) {
            returned.push(Returned {
                session: left,
                text,
                files: Vec::new(),
                why: Why::EditNotSaved,
            });
        }
        *self = Self {
            session,
            next_request,
            link_down,
            carried,
            returned,
            ..Self::default()
        };
        self.read()
    }

    /// The session shown.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// The session's state as the panel has it: whether a turn runs.
    pub fn set_state(&mut self, state: SessionState) {
        let turn = matches!(state, SessionState::Active | SessionState::Waking);
        self.turn = turn;
        if !turn {
            self.stop = None;
        }
    }

    /// The link to the engine went down or came back. Coming back after a
    /// gap reads again: events may have been missed.
    pub fn set_link_down(&mut self, down: bool) -> Option<QueueRequest> {
        let was = std::mem::replace(&mut self.link_down, down);
        (was && !down).then(|| self.reread()).flatten()
    }

    /// Events may have been missed: read again.
    pub fn reread(&mut self) -> Option<QueueRequest> {
        self.read()
    }

    /// `queue.changed` of `session`.
    pub fn on_queue_changed(&mut self, session: &SessionId) -> Option<QueueRequest> {
        (self.session.as_ref() == Some(session))
            .then(|| self.read())
            .flatten()
    }

    /// `session.runtime` of `session`.
    pub fn on_runtime(&mut self, session: &SessionId, paused: bool, waiting_for_slot: bool) {
        if self.session.as_ref() == Some(session) {
            self.paused = paused;
            self.waiting_for_slot = waiting_for_slot;
        }
    }

    /// The `limit_paused` of a `session.runtime` of `session`: a hold of its
    /// own, apart from the pause a person or a failure set; with an engine
    /// of 1.28 also whose limit it is and until when (`limit_hold`).
    pub fn on_limit_runtime(
        &mut self,
        session: &SessionId,
        limit_paused: bool,
        hold: Option<crate::limits::LimitHold>,
    ) {
        if self.session.as_ref() == Some(session) {
            self.limit_paused = limit_paused;
            self.runtime_hold = hold.filter(|_| limit_paused);
        }
    }

    /// Whose limit would hold the shown session's queue, and until when.
    pub fn set_limit_hold(&mut self, hold: Option<crate::limits::LimitHold>) {
        self.limit_hold = hold;
    }

    /// `session.interrupt` of `session`.
    pub fn on_interrupt(&mut self, session: &SessionId, state: InterruptState) {
        if self.session.as_ref() != Some(session) {
            return;
        }
        self.stop = match state {
            InterruptState::Requested => Some(Stop::Requested),
            InterruptState::TimedOut => Some(Stop::TimedOut),
            InterruptState::Confirmed => None,
        };
    }

    /// The engine answered `request`.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<QueueReply, ActionError>,
    ) -> Option<QueueRequest> {
        if self.reading == Some(request) {
            self.reading = None;
            match outcome {
                Ok(QueueReply::Snapshot(snapshot)) => {
                    self.apply(request, snapshot);
                    if matches!(self.notice, Some(Notice::ReadFailed(_))) {
                        self.notice = None;
                    }
                }
                Ok(QueueReply::Done) => {}
                Err(error) => {
                    tracing::debug!(?error, "the queue was not read");
                    // Silence would leave cards that may be long gone, or
                    // none where messages wait.
                    self.notice = Some(Notice::ReadFailed(error));
                }
            }
            return std::mem::take(&mut self.read_again)
                .then(|| self.read())
                .flatten();
        }
        let carried = self.carried.remove(&request);
        if let Some(pending) = self.pending.remove(&request) {
            match &outcome {
                Ok(_) => {
                    self.notice = None;
                    match (pending.kind, pending.card) {
                        (OpKind::Cancel | OpKind::TakeBack, Some(card)) => {
                            self.gone.insert(card);
                            self.forget_card(card);
                        }
                        (OpKind::Edit, Some(card)) => {
                            if let Some(text) = &pending.text {
                                self.edited.insert(card, (text.clone(), request));
                                if let Some(shown) = self.cards.iter_mut().find(|c| c.id == card) {
                                    shown.text.clone_from(text);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Err(error) => {
                    if pending.kind == OpKind::Stop {
                        self.stop = None;
                    }
                    self.notice = Some(Notice::Failed(pending.kind, *error));
                }
            }
        }
        if let Some(carried) = carried {
            self.settle(carried, outcome.err());
        }
        None
    }

    /// Where the text of a finished take-back or edit goes: into the field
    /// once the engine removed the card (or may have), back into the editor
    /// when the card still waits, into the field when it does not.
    fn settle(&mut self, carried: Carried, error: Option<ActionError>) {
        let open = self.session.as_ref() == Some(&carried.session);
        let why = match (carried.kind, error) {
            (OpKind::TakeBack, None) => Why::TakenBack,
            (OpKind::TakeBack, Some(error)) if Self::may_have_happened(error) => Why::MaybeQueued,
            // Refused: the card is where it was, or with the agent.
            (OpKind::TakeBack, Some(_)) | (_, None) => return,
            (_, Some(ActionError::Busy | ActionError::NotFound)) => Why::EditNotSaved,
            (_, Some(_)) => {
                let waits = self
                    .card(carried.card)
                    .is_some_and(|card| card.is_waiting());
                if open && waits {
                    self.reopen = Some((carried.card, carried.text));
                    return;
                }
                if open {
                    self.notice = Some(Notice::EditInField);
                }
                Why::EditNotSaved
            }
        };
        self.returned.push(Returned {
            session: carried.session,
            text: carried.text,
            files: carried.files,
            why,
        });
    }

    fn apply(&mut self, read: RequestId, snapshot: QueueSnapshot) {
        self.loaded = true;
        self.paused = snapshot.paused;
        self.waiting_for_slot = snapshot.waiting_for_slot;
        self.limit_paused = snapshot.limit_paused;
        self.runtime_hold = snapshot
            .limit_hold
            .filter(|_| snapshot.limit_paused)
            .map(Into::into);
        let present: HashSet<QueueItemId> = snapshot.items.iter().map(|item| item.id).collect();
        self.gone.retain(|id| present.contains(id));
        let index_of_selected = self.selected_index();
        let mut steered = Vec::new();
        let mut waiting = Vec::new();
        for item in &snapshot.items {
            if self.gone.contains(&item.id) {
                continue;
            }
            let mut card = Card::of(item);
            if let Some((text, edit)) = self.edited.get(&card.id) {
                // A read asked for after the edit has it, or a newer text
                // from another window: that read wins.
                if *text == card.text || read.0 > edit.0 {
                    self.edited.remove(&card.id);
                } else {
                    card.text.clone_from(text);
                }
            }
            if card.stage == Stage::Steered {
                steered.push(card);
            } else {
                waiting.push(card);
            }
        }
        self.edited.retain(|id, _| present.contains(id));
        // In flight first: they reach the agent before anything waiting.
        steered.append(&mut waiting);
        self.cards = steered;
        self.keep_selection(index_of_selected);
    }

    /// After the selected card left, the one now in its place.
    fn keep_selection(&mut self, old_index: Option<usize>) {
        let Some(selected) = self.selected else {
            return;
        };
        if self.cards.iter().any(|card| card.id == selected) {
            return;
        }
        self.selected = old_index
            .map(|index| index.min(self.cards.len().saturating_sub(1)))
            .and_then(|index| self.cards.get(index))
            .map(|card| card.id);
    }

    fn forget_card(&mut self, card: QueueItemId) {
        let index = self.selected_index();
        if let Some(at) = self.cards.iter().position(|c| c.id == card) {
            self.cards.remove(at);
        }
        self.keep_selection(index);
    }

    // --- The user's actions ----------------------------------------------------------

    fn card(&self, id: QueueItemId) -> Option<&Card> {
        self.cards.iter().find(|card| card.id == id)
    }

    /// Whether an operation on `id` is under way.
    pub fn is_busy(&self, id: QueueItemId) -> bool {
        self.pending
            .values()
            .any(|pending| pending.card == Some(id))
    }

    fn act(
        &mut self,
        kind: OpKind,
        card: Option<QueueItemId>,
        text: Option<String>,
        op: QueueOp,
    ) -> Option<QueueRequest> {
        if self.link_down {
            self.notice = Some(Notice::Failed(kind, ActionError::Unavailable));
            return None;
        }
        let request = self.request(op)?;
        self.notice = None;
        self.pending
            .insert(request.request, Pending { kind, card, text });
        Some(request)
    }

    /// A waiting card that may be changed now.
    fn changeable(&self, id: QueueItemId) -> Option<&Card> {
        self.card(id)
            .filter(|card| card.is_waiting() && !self.is_busy(id))
    }

    /// "Steer": a waiting card goes into the running turn.
    pub fn steer(&mut self, id: QueueItemId) -> Option<QueueRequest> {
        let card = self.changeable(id)?;
        if card.stage != Stage::AfterTurn {
            return None;
        }
        if !card.can_steer() {
            self.notice = Some(Notice::CannotSteerCommand);
            return None;
        }
        self.act(OpKind::Steer, Some(id), None, QueueOp::Steer(id))
    }

    /// "Remove": a waiting card leaves the queue.
    pub fn cancel(&mut self, id: QueueItemId) -> Option<QueueRequest> {
        self.changeable(id)?;
        self.act(OpKind::Cancel, Some(id), None, QueueOp::Cancel(id))
    }

    /// New text for a waiting card. A blank or unchanged text changes
    /// nothing: removing is its own action.
    pub fn edit(&mut self, id: QueueItemId, text: &str) -> Option<QueueRequest> {
        let card = self.changeable(id)?;
        let text = text.trim();
        if text.is_empty() || text == card.text {
            return None;
        }
        let text = text.to_owned();
        let Some(request) = self.act(
            OpKind::Edit,
            Some(id),
            Some(text.clone()),
            QueueOp::Edit(id, text.clone()),
        ) else {
            // No link: the text goes back into the editor, not away.
            self.reopen = Some((id, text));
            return None;
        };
        if let Some(session) = self.session.clone() {
            self.carried.insert(
                request.request,
                Carried {
                    session,
                    kind: OpKind::Edit,
                    card: id,
                    text,
                    files: Vec::new(),
                },
            );
        }
        Some(request)
    }

    /// A waiting card `by` places up (negative) or down among the waiting
    /// ones. Nothing at either end.
    pub fn move_by(&mut self, id: QueueItemId, by: i64) -> Option<QueueRequest> {
        self.changeable(id)?;
        let waiting: Vec<QueueItemId> = self
            .cards
            .iter()
            .filter(|card| card.is_waiting())
            .map(|card| card.id)
            .collect();
        let at = waiting.iter().position(|card| *card == id)? as i64;
        let to = (at + by).clamp(0, waiting.len() as i64 - 1);
        if to == at {
            return None;
        }
        self.act(OpKind::Move, Some(id), None, QueueOp::Move(id, to))
    }

    /// The last waiting card back into the empty field (`Up`): returns the
    /// removal to ask for. Its text and files reach the field
    /// ([`Self::take_returned`]) only once the engine removed the card: a
    /// copy in the field before that could be sent while the agent takes
    /// the original, and go twice. An answer lost on the way gives a copy
    /// with a warning; one that comes after a switch of sessions waits for
    /// its session's field.
    pub fn take_back_last(&mut self) -> Option<QueueRequest> {
        let card = self.last_waiting()?;
        if self.is_busy(card.id) {
            return None;
        }
        let (id, text, files) = (card.id, card.text.clone(), card.files.clone());
        let session = self.session.clone()?;
        let request = self.act(OpKind::TakeBack, Some(id), None, QueueOp::Cancel(id))?;
        self.carried.insert(
            request.request,
            Carried {
                session,
                kind: OpKind::TakeBack,
                card: id,
                text,
                files,
            },
        );
        Some(request)
    }

    /// Whether a message waits to go back into `session`'s field.
    pub fn has_returned(&self, session: &SessionId) -> bool {
        self.returned.iter().any(|r| &r.session == session)
    }

    /// The next message for `session`'s field.
    pub fn take_returned(&mut self, session: &SessionId) -> Option<Returned> {
        let at = self.returned.iter().position(|r| &r.session == session)?;
        Some(self.returned.remove(at))
    }

    /// An edit to open again with the text that was not saved.
    pub fn take_reopen(&mut self) -> Option<(QueueItemId, String)> {
        self.reopen.take()
    }

    /// Whether an edit waits to be opened again.
    pub fn has_reopen(&self) -> bool {
        self.reopen.is_some()
    }

    /// Says `notice` over the cards.
    pub fn tell(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }

    /// The editor closed without saving: its card went, or the session
    /// changed. `typed` differs from `original` when the user changed it.
    pub fn edit_left(&mut self, original: &str, typed: &str) {
        let typed = typed.trim();
        let Some(session) = self.session.clone() else {
            return;
        };
        if typed.is_empty() || typed == original.trim() {
            return;
        }
        self.returned.push(Returned {
            session,
            text: typed.to_owned(),
            files: Vec::new(),
            why: Why::EditNotSaved,
        });
        self.notice = Some(Notice::EditInField);
    }

    /// The last card that still waits.
    pub fn last_waiting(&self) -> Option<&Card> {
        self.cards.iter().rev().find(|card| card.is_waiting())
    }

    /// "Continue": the paused queue goes on.
    pub fn resume(&mut self) -> Option<QueueRequest> {
        if !self.paused || self.pending.values().any(|p| p.kind == OpKind::Resume) {
            return None;
        }
        self.act(OpKind::Resume, None, None, QueueOp::Resume)
    }

    /// "Stop": the running turn ends; the queue pauses. Asking again while
    /// the first stop is under way changes nothing.
    pub fn stop(&mut self) -> Option<QueueRequest> {
        if !self.turn || self.stop.is_some() {
            return None;
        }
        let request = self.act(
            OpKind::Stop,
            None,
            None,
            QueueOp::Interrupt {
                resume_queue: false,
            },
        )?;
        self.stop = Some(Stop::Asked);
        Some(request)
    }

    /// Drops the notice.
    pub fn dismiss(&mut self) {
        self.notice = None;
    }

    // --- Selection --------------------------------------------------------------------

    /// The selected card's place.
    pub fn selected_index(&self) -> Option<usize> {
        let selected = self.selected?;
        self.cards.iter().position(|card| card.id == selected)
    }

    /// The selected card.
    pub fn selected(&self) -> Option<&Card> {
        self.card(self.selected?)
    }

    /// Selects the last card (entering the cards from the field below).
    pub fn select_last(&mut self) -> bool {
        self.selected = self.cards.last().map(|card| card.id);
        self.selected.is_some()
    }

    /// Selects the card `by` places away. `false` when that leaves the
    /// cards (past the last one: back to the field).
    pub fn select_by(&mut self, by: isize) -> bool {
        let Some(index) = self.selected_index() else {
            return self.select_last();
        };
        // Above the first card selection stays; below the last it leaves.
        let to = (index as isize + by).max(0);
        match usize::try_from(to).ok().and_then(|to| self.cards.get(to)) {
            Some(card) => {
                self.selected = Some(card.id);
                true
            }
            None => false,
        }
    }

    /// Selects `id`.
    pub fn select(&mut self, id: QueueItemId) {
        if self.card(id).is_some() {
            self.selected = Some(id);
        }
    }

    /// No card selected (focus left the cards).
    pub fn deselect(&mut self) {
        self.selected = None;
    }

    // --- What is shown -----------------------------------------------------------------

    /// Every card, in delivery order.
    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    /// The cards drawn: at most [`VISIBLE_CARDS`], the selected one among
    /// them, the newest at the bottom when nothing is selected.
    pub fn visible(&self) -> Range<usize> {
        let len = self.cards.len();
        if len <= VISIBLE_CARDS {
            return 0..len;
        }
        let anchor = self.selected_index().unwrap_or(len - 1);
        let start = anchor
            .saturating_sub(VISIBLE_CARDS - 1)
            .min(len - VISIBLE_CARDS);
        start..start + VISIBLE_CARDS
    }

    /// Whether the queue waits for "Continue".
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Whether the session waits for a free process slot.
    pub fn is_waiting_for_slot(&self) -> bool {
        self.waiting_for_slot
    }

    /// Whether a turn runs.
    pub fn has_turn(&self) -> bool {
        self.turn
    }

    /// How far a stop got.
    pub fn stop_state(&self) -> Option<Stop> {
        self.stop
    }

    /// What the board says.
    pub fn notice(&self) -> Option<Notice> {
        self.notice
    }

    /// Whether a read came for the session yet.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Whether the pause strip shows: a paused queue with something in it.
    pub fn shows_pause(&self) -> bool {
        self.paused && self.cards.iter().any(Card::is_waiting)
    }

    /// Whether the engine holds the queue for a subscription limit.
    pub fn is_limit_paused(&self) -> bool {
        self.limit_paused
    }

    /// The hold of a subscription limit, when messages wait for it; the
    /// agent is unknown only before the session list named it.
    pub fn shows_limit_hold(&self) -> bool {
        self.limit_paused && self.cards.iter().any(Card::is_waiting)
    }

    /// What the limits panel says would hold the queue.
    pub fn panel_hold(&self) -> Option<crate::limits::LimitHold> {
        self.limit_hold
    }

    /// Whose limit holds the queue, and until when, as far as the window
    /// knows: the engine's word with the runtime first (1.28), then what
    /// the limits panel read.
    pub fn limit_hold(&self) -> Option<crate::limits::LimitHold> {
        self.runtime_hold.or(self.limit_hold)
    }

    /// Whether anything is drawn over the field.
    pub fn shows_anything(&self) -> bool {
        self.session.is_some()
            && (!self.cards.is_empty()
                || self.turn
                || self.notice.is_some()
                || self.shows_pause()
                || self.shows_limit_hold())
    }

    /// Whether `Up` in a field holding `text_len` bytes and `attachments`
    /// files takes a card back: only an empty field does.
    pub fn can_take_back(text_len: usize, attachments: usize) -> bool {
        text_len == 0 && attachments == 0
    }

    /// Whether a change that failed with `error` may still have been made:
    /// the request went out and its answer was lost.
    pub fn may_have_happened(error: ActionError) -> bool {
        matches!(
            error,
            ActionError::Unavailable | ActionError::Unknown | ActionError::Lost
        )
    }

    /// Whether `request` is one of the board's.
    pub fn owns(request: RequestId) -> bool {
        (QUEUE_REQUESTS..crate::engine::MESSAGE_REQUESTS).contains(&request.0)
    }
}

/// Puts the files of a message taken back among `attachments`, ready under
/// their engine ids: the engine keeps a file after its message leaves the
/// queue, so it goes again without another upload. Returns how many did
/// not fit.
pub fn put_back_files(attachments: &mut Attachments, files: &[Attachment]) -> usize {
    let mut left = 0;
    for file in files {
        let kind = match file.kind {
            navak_core::model::AttachmentKind::Image => AttachmentKind::Image,
            navak_core::model::AttachmentKind::File => AttachmentKind::File,
        };
        let Ok(id) = attachments.add(file.name.clone(), file.bytes, kind) else {
            left += 1;
            continue;
        };
        if attachments.finish(id, Ok(file.id.clone())).is_err() {
            left += 1;
        }
    }
    left
}

/// What goes at the end of a field holding `existing` so that `back` starts
/// on a line of its own.
pub fn put_back_text(existing: &str, back: &str) -> String {
    if existing.is_empty() || existing.ends_with('\n') || back.is_empty() {
        back.to_owned()
    } else {
        format!("\n{back}")
    }
}

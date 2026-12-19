//! The message field across sessions.
//!
//! One field writes to whichever session is open; [`Desk`] keeps the field
//! of the open session ([`Composer`]), the parked drafts of the others and
//! the one message on its way. The message on its way is tracked here and
//! nowhere else, keyed by its request and its session, so:
//!
//! - an answer that comes after the user switched away (and maybe back)
//!   still empties the draft it belongs to, open or parked;
//! - while one message waits for its answer no other goes, from any
//!   session: an answer never meets a second message in its slot;
//! - a refusal is kept with the session it belongs to and shown when that
//!   session opens again.
//!
//! Every message gets an id of its own (a random UUID) that it keeps for
//! its repeats: an engine of protocol 1.12 queues one message per id. An
//! answer that was lost (the connection broke or the call timed out after
//! the message went out) is then no reason to ask the user: the same text
//! goes again under the same id by itself ([`Desk::retry`]), a few times
//! with growing pauses, and a repeat the engine already holds counts as
//! taken. A text changed since is another message with a new id.
//!
//! An older engine is told apart by the bridge, which then sends the old way
//! and reports a lost answer as [`ActionError::Unknown`]: the engine may
//! have queued it, the field says so, and the first press of the same text
//! only repeats that warning; the second one sends it again.
//!
//! Parked drafts live in memory until drafts are written to disk. Their
//! bytes are bounded ([`PARKED_BUDGET`]): beyond it the drafts left longest
//! ago go, and the session says so when it opens.
//!
//! The fields of all panes of a window park on one [`DraftShelf`]: a pane
//! opening a session gets the draft another pane left, after its send, its
//! emptying or its last edit, never an older copy read from disk.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use navak_core::model::{DeliveryMode, SessionId};

use super::attach::{AttachmentId, AttachmentKind, AttachmentStatus, Refusal};
use super::draft::SentMark;
use super::send::{self, Decision, Hold, Outgoing, Phase, Press};
use super::store::{SaveJob, Saved};
use super::{Composer, Draft};
use crate::engine::{
    ActionError, ActionRequest, MESSAGE_REQUESTS, Message, RequestId, SessionAction,
};

/// The most bytes of text parked drafts keep together.
pub const PARKED_BUDGET: usize = 32 * 1024 * 1024;

/// Repeats of a message whose answer was lost before the field gives up
/// and leaves the next one to `Enter`.
pub const MAX_RETRIES: u32 = 6;

/// The pause before the first repeat; each next one waits twice as long,
/// up to [`RETRY_CAP`]. An engine restart takes a few hundred milliseconds
/// and the bridge reconnects within a second.
pub const RETRY_BASE: Duration = Duration::from_millis(400);

/// How long after its first attempt a message whose answer was lost may go
/// again under its id without asking. The engine recognises an id for 24
/// hours (and among the session's last 256 messages); an hour stays far
/// inside both for one person's sessions.
pub const REPEAT_SAFE_FOR: Duration = Duration::from_secs(60 * 60);

/// The longest pause between repeats.
pub const RETRY_CAP: Duration = Duration::from_secs(4);

/// What the field says over itself, besides its placeholder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The engine did not take the last message.
    Refused(ActionError),
    /// The last message may or may not have reached the engine, and an
    /// engine without repeatable sends would queue a repeat again.
    Unknown,
    /// The answer to the last message was lost; the same message goes again
    /// by itself, under its id, so it is queued once.
    Retrying,
    /// The repeats ran out without an answer; `Enter` repeats once more,
    /// still under the same id.
    Lost,
    /// A press sent nothing, for this reason.
    Held(Hold),
    /// This session's draft did not fit in the window's memory and is gone.
    DraftLost,
    /// This session's draft is too large for the drafts file: it lives only
    /// until the window closes.
    DraftNotSaved,
    /// Files dropped or pasted at once did not all fit in the message.
    AttachmentsOmitted,
}

/// The message on its way.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pending {
    request: RequestId,
    session: SessionId,
    outgoing: Outgoing,
    delivery: DeliveryMode,
    client_id: String,
    /// Another attempt under an id whose earlier attempt may be queued.
    repeat: bool,
    /// When the first attempt under this id went.
    first_sent: Instant,
    /// Repeats sent by themselves under this id so far.
    attempts: u32,
}

/// A message whose last attempt may have reached the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Uncertain {
    outgoing: Outgoing,
    delivery: DeliveryMode,
    /// The id it went under, when the engine recognises repeats by it;
    /// `None` for an engine that would queue a repeat again.
    client_id: Option<String>,
    /// When the first attempt under the id went: the engine recognises an
    /// id only for so long ([`REPEAT_SAFE_FOR`]).
    first_sent: Instant,
    /// Repeats sent by themselves so far; kept through reconnects and
    /// switches, so one message gets [`MAX_RETRIES`] in all.
    attempts: u32,
}

/// What a session left behind when the user switched away.
#[derive(Clone, Debug, Default)]
struct Parked {
    draft: Draft,
    failure: Option<ActionError>,
    /// A message whose last attempt may have reached the engine.
    uncertain: Option<Uncertain>,
    /// When it was parked, for dropping the oldest first.
    at: u64,
}

/// Who an answer was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answered {
    /// Not a request of the field, or one already answered.
    NotMine,
    /// The open session; `cleared` when its field emptied.
    Open {
        /// Whether the field's text went.
        cleared: bool,
    },
    /// A session the user has left.
    Parked,
}

impl Answered {
    /// Whether the answer may have changed a draft, so the drafts file
    /// should be written again.
    pub fn touches_drafts(self) -> bool {
        // A parked draft taken by its answer must leave the file too, or it
        // comes back after a restart as a draft to send again.
        !matches!(self, Self::NotMine)
    }
}

/// The field across sessions. See the module documentation.
#[derive(Debug, Default)]
pub struct Desk {
    current: Option<SessionId>,
    composer: Composer,
    failure: Option<ActionError>,
    uncertain: Option<Uncertain>,
    /// The warning about `uncertain` was shown: the next press sends.
    confirmed: bool,
    /// Makes the ids of messages.
    ids: IdSource,
    /// The time, when a test sets it.
    now: Option<Instant>,
    held: Option<Hold>,
    draft_lost: bool,
    /// The parked drafts, shared with the window's other fields.
    shelf: DraftShelf,
    pending: Option<Pending>,
    next_request: u64,
    /// Sessions whose drafts changed here since the drafts file was last
    /// written: only these are written, so another window's drafts stay.
    touched: HashSet<SessionId>,
    /// Sessions whose drafts the file could not take on the last write.
    unsaved: HashSet<SessionId>,
    /// Files dropped or pasted at once did not all fit in the message.
    omitted: bool,
}

/// Random ids for messages, in the form of a version 4 UUID.
#[derive(Debug, Default)]
struct IdSource(fastrand::Rng);

impl IdSource {
    fn next(&mut self) -> String {
        let bits = self.0.u128(..);
        // Version 4, variant 1: the shape every UUID reader expects.
        let bits = (bits & !(0xf << 76) | (0x4 << 76)) & !(0x3 << 62) | (0x2 << 62);
        let hex = format!("{bits:032x}");
        format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )
    }
}

impl Desk {
    /// No session, nothing parked.
    pub fn new() -> Self {
        let mut desk = Self::default();
        desk.next_request = MESSAGE_REQUESTS;
        desk
    }

    /// Moves the request ids up by `base`, before the first request: each
    /// pane of a split window draws from a range of its own, so an answer
    /// finds the pane that asked.
    pub fn shift_requests(&mut self, base: u64) {
        self.next_request += base;
    }

    /// [`Self::new`] with ids drawn from `seed`, for tests that compare them.
    pub fn with_seed(seed: u64) -> Self {
        let mut desk = Self::new();
        desk.ids = IdSource(fastrand::Rng::with_seed(seed));
        desk
    }

    /// The field of the open session.
    pub fn composer(&self) -> &Composer {
        &self.composer
    }

    /// The field of the open session, to change.
    pub fn composer_mut(&mut self) -> &mut Composer {
        &mut self.composer
    }

    /// Sets the time the desk reads, for tests of how old a message is.
    #[cfg(test)]
    pub fn set_now(&mut self, now: Instant) {
        self.now = Some(now);
    }

    /// The open session.
    pub fn current(&self) -> Option<&SessionId> {
        self.current.as_ref()
    }

    /// Whether a message is on its way, from any session.
    pub fn is_sending(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether `session`'s message is on its way, from this field or
    /// another of the window.
    pub fn is_sending_from(&self, session: &SessionId) -> bool {
        self.shelf.0.borrow().sending.contains(session)
    }

    /// Bytes of text the parked drafts hold.
    pub fn parked_bytes(&self) -> usize {
        self.shelf.0.borrow().parked_bytes
    }

    /// The parked draft of `session`.
    pub fn parked_draft(&self, session: &SessionId) -> Option<Draft> {
        let shelf = self.shelf.0.borrow();
        shelf.parked.get(session).map(|parked| parked.draft.clone())
    }

    /// What the field says now, most important first.
    pub fn notice(&self) -> Option<Notice> {
        if self.held == Some(Hold::TooManyPicks) {
            return Some(Notice::Held(Hold::TooManyPicks));
        }
        if let Some(uncertain) = &self.uncertain
            && matches!(self.failure, Some(ActionError::Unknown | ActionError::Lost))
        {
            return Some(if !self.repeatable(uncertain) {
                Notice::Unknown
            } else if uncertain.outgoing.picks.is_empty() && uncertain.attempts < MAX_RETRIES {
                Notice::Retrying
            } else {
                Notice::Lost
            });
        }
        if let Some(error) = self.failure {
            return Some(Notice::Refused(error));
        }
        if self.draft_lost {
            return Some(Notice::DraftLost);
        }
        if self.omitted {
            return Some(Notice::AttachmentsOmitted);
        }
        if self
            .current
            .as_ref()
            .is_some_and(|id| self.unsaved.contains(id))
        {
            return Some(Notice::DraftNotSaved);
        }
        self.held.map(Notice::Held)
    }

    pub(crate) fn page_elements(&self) -> impl Iterator<Item = &navak_ipc::PreviewPickedElement> {
        send::selected_elements(self.composer.buffer().chips())
    }

    /// Whether another native gesture can add an element to the current draft.
    pub(crate) fn can_add_page_element(&mut self) -> bool {
        if self.page_elements().count() < navak_core::preview::MAX_PICKED_ELEMENTS {
            return true;
        }
        self.held = Some(Hold::TooManyPicks);
        false
    }

    /// The open session's draft changed: the next write of the drafts file
    /// takes it.
    pub fn touch_current(&mut self) {
        // Called on every keystroke: no copy of the id once it is in.
        if let Some(id) = &self.current
            && !self.touched.contains(id)
        {
            let id = id.clone();
            self.touch(&id);
        }
    }

    /// `session`'s draft changed: the next write of the drafts file takes
    /// it, and the file's copy is older than the window's from now on.
    fn touch(&mut self, session: &SessionId) {
        self.touched.insert(session.clone());
        let mut shelf = self.shelf.0.borrow_mut();
        if !shelf.changed.contains(session) {
            shelf.changed.insert(session.clone());
        }
    }

    /// The text of the field changed (`empty` when nothing is left). An
    /// emptied field has nothing to explain: its notice goes.
    pub fn edited(&mut self, empty: bool) {
        self.touch_current();
        self.held = None;
        self.draft_lost = false;
        self.omitted = false;
        if matches!(
            self.failure,
            Some(ActionError::PickExpired | ActionError::PickUnsupported)
        ) {
            self.failure = None;
        }
        if empty {
            self.failure = None;
            self.uncertain = None;
            self.confirmed = false;
        }
    }

    /// Opens `to`. The caller has brought the open field in step with its
    /// input first. Returns the draft to put into the input, or `None` when
    /// `to` is already open.
    pub fn switch(&mut self, to: Option<SessionId>) -> Option<Draft> {
        if self.current == to {
            return None;
        }
        // Answers another field took for the session left belong to the
        // draft it leaves.
        let _ = self.settle();
        if let Some(left) = self.current.take() {
            let draft = self.composer.draft();
            let keeps = !draft.is_empty() || self.failure.is_some() || self.uncertain.is_some();
            let mut shelf = self.shelf.0.borrow_mut();
            shelf.open.remove(&left);
            if keeps {
                let parked = Parked {
                    draft,
                    failure: self.failure,
                    uncertain: self.uncertain.take(),
                    at: 0,
                };
                shelf.park(left, parked);
            }
        }
        let (parked, draft_lost) = {
            let mut shelf = self.shelf.0.borrow_mut();
            match &to {
                Some(id) => {
                    shelf.open.insert(id.clone());
                    (shelf.remove(id), shelf.dropped.remove(id))
                }
                None => (None, false),
            }
        };
        if let (Some(id), Some(_)) = (&to, &parked) {
            // Another field may have left it: its write is this field's now.
            self.touched.insert(id.clone());
        }
        let parked = parked.unwrap_or_default();
        self.draft_lost = draft_lost;
        self.failure = parked.failure;
        self.uncertain = parked.uncertain;
        self.confirmed = false;
        self.held = None;
        self.omitted = false;
        self.current = to;
        let setting = self.composer.enter_during_turn();
        // Attachment ids go on from the field left: an upload answered after
        // the switch never meets a newer attachment under its id.
        let last_id = self.composer.attachments().last_id();
        self.composer = Composer::new();
        self.composer.set_enter_during_turn(setting);
        self.composer.attachments_mut().continue_after(last_id);
        self.composer.restore(parked.draft.clone());
        Some(parked.draft)
    }

    /// The session is gone: its parked draft and notices go too.
    pub fn forget(&mut self, session: &SessionId) {
        {
            let mut shelf = self.shelf.0.borrow_mut();
            shelf.remove(session);
            shelf.dropped.remove(session);
            shelf.late.remove(session);
        }
        self.unsaved.remove(session);
        self.touch(session);
    }

    /// A press of a send key in `phase`; with [`Decision::Send`] comes the
    /// request for the engine.
    pub fn submit(&mut self, phase: Phase, press: Press) -> (Decision, Option<ActionRequest>) {
        let decision = self.decide(phase, press);
        let Decision::Send { delivery, .. } = decision else {
            if let Decision::Hold(hold) = decision {
                self.held = Some(hold);
            }
            return (decision, None);
        };
        let (Some(session), Ok(outgoing)) = (self.current.clone(), self.composer.outgoing()) else {
            return (Decision::Hold(Hold::NoSession), None);
        };
        // The same message keeps its id, its delivery and its history while
        // the engine can still recognise it; anything else is a new message.
        let now = self.now();
        let same = self
            .uncertain
            .as_ref()
            .filter(|u| u.outgoing == outgoing && self.repeatable(u))
            .cloned();
        let (pending, decision) = match same {
            Some(u) => (
                Pending {
                    request: RequestId(0),
                    session,
                    outgoing,
                    delivery: u.delivery,
                    client_id: u.client_id.unwrap_or_default(),
                    repeat: true,
                    first_sent: u.first_sent,
                    attempts: u.attempts,
                },
                match decision {
                    Decision::Send { wakes, .. } => Decision::Send {
                        delivery: u.delivery,
                        wakes,
                    },
                    other => other,
                },
            ),
            None => (
                Pending {
                    request: RequestId(0),
                    session,
                    outgoing,
                    delivery,
                    client_id: self.ids.next(),
                    repeat: false,
                    first_sent: now,
                    attempts: 0,
                },
                decision,
            ),
        };
        let request = self.start(pending);
        self.held = None;
        self.failure = None;
        self.uncertain = None;
        self.confirmed = false;
        // The drafts file learns the message's id, for a restart before the
        // answer.
        self.touch_current();
        (decision, Some(request))
    }

    /// The time now, or the one a test set.
    fn now(&self) -> Instant {
        self.now.unwrap_or_else(Instant::now)
    }

    /// Whether `u` may go again under its id without asking: the engine
    /// recognises repeats and still remembers the id.
    fn repeatable(&self, u: &Uncertain) -> bool {
        u.client_id.is_some()
            && (!u.outgoing.picks.is_empty()
                || self.now().duration_since(u.first_sent) < REPEAT_SAFE_FOR)
    }

    /// Puts `pending` on its way and returns its request.
    fn start(&mut self, mut pending: Pending) -> ActionRequest {
        self.next_request += 1;
        pending.request = RequestId(self.next_request);
        let request = ActionRequest {
            request: pending.request,
            session: pending.session.clone(),
            action: SessionAction::Send(Message {
                text: pending.outgoing.text.clone(),
                delivery: pending.delivery,
                attachments: pending.outgoing.attachments.clone(),
                picks: pending.outgoing.picks.clone(),
                client_id: Some(pending.client_id.clone()),
                repeat: pending.repeat,
            }),
        };
        self.shelf
            .0
            .borrow_mut()
            .sending
            .insert(pending.session.clone());
        self.pending = Some(pending);
        request
    }

    /// When the open session's lost message should go again by itself, if
    /// it should: after a pause that doubles with every repeat.
    pub fn retry_after(&self) -> Option<Duration> {
        if self.failure != Some(ActionError::Lost) {
            return None;
        }
        let uncertain = self.uncertain.as_ref()?;
        if !uncertain.outgoing.picks.is_empty()
            || !self.repeatable(uncertain)
            || uncertain.attempts >= MAX_RETRIES
        {
            return None;
        }
        let pause = RETRY_BASE.saturating_mul(1 << uncertain.attempts.min(16));
        Some(pause.min(RETRY_CAP))
    }

    /// The open session's lost message again, under the same id, when it is
    /// still the text of the field, nothing else is on its way and `phase`
    /// can send. Counts as one of [`MAX_RETRIES`].
    pub fn retry(&mut self, phase: Phase) -> Option<ActionRequest> {
        self.retry_after()?;
        if self.pending.is_some() || matches!(phase, Phase::NoSession | Phase::Offline) {
            return None;
        }
        let session = self.current.clone()?;
        let uncertain = self.uncertain.clone()?;
        let client_id = uncertain.client_id.clone()?;
        let outgoing = self.composer.outgoing().ok()?;
        if uncertain.outgoing != outgoing {
            return None;
        }
        Some(self.start(Pending {
            request: RequestId(0),
            session,
            outgoing: uncertain.outgoing,
            delivery: uncertain.delivery,
            client_id,
            repeat: true,
            first_sent: uncertain.first_sent,
            attempts: uncertain.attempts + 1,
        }))
    }

    /// The link to the engine came back. The repeats left are not renewed:
    /// an engine that keeps dropping the link mid-answer gets
    /// [`MAX_RETRIES`] repeats of one message in all, then `Enter`.
    pub fn link_back(&mut self) {}

    fn decide(&mut self, phase: Phase, press: Press) -> Decision {
        let outgoing = self.composer.outgoing();
        // A message of the open session on its way from another pane holds
        // this one too: the same text must not go twice.
        let sending = self.pending.is_some()
            || self
                .current
                .as_ref()
                .is_some_and(|id| self.is_sending_from(id));
        let decision = send::decide(
            phase,
            press,
            self.composer.enter_during_turn(),
            sending,
            &outgoing,
        );
        // Only an engine without repeatable sends needs the second press: a
        // repeat under the same id is queued once.
        if let (Decision::Send { .. }, Ok(outgoing)) = (decision, &outgoing)
            && self
                .uncertain
                .as_ref()
                .is_some_and(|u| !self.repeatable(u) && u.outgoing.text == outgoing.text)
            && !self.confirmed
        {
            self.confirmed = true;
            return Decision::Hold(Hold::Unconfirmed);
        }
        decision
    }

    /// The engine answered `request`.
    pub fn answer(&mut self, request: RequestId, outcome: Result<(), ActionError>) -> Answered {
        let Some(pending) = self.pending.take_if(|pending| pending.request == request) else {
            return Answered::NotMine;
        };
        // A repeat says nothing new about the first attempt unless it got a
        // definite answer: no connection, a lost answer or an unexplained
        // `conflict` leave the message as unresolved as it was, under its id.
        let outcome = match outcome {
            Err(ActionError::Unavailable | ActionError::Busy | ActionError::Failed)
                if pending.repeat =>
            {
                Err(ActionError::Lost)
            }
            other => other,
        };
        let uncertain = |pending: &Pending, error: ActionError| {
            let client_id = match error {
                ActionError::Lost => Some(pending.client_id.clone()),
                // A native gesture may already be reserved before files or the store refuse
                // the send. Its unchanged draft can use that reservation only under this id.
                error
                    if !pending.outgoing.picks.is_empty()
                        && !matches!(error, ActionError::PickExpired | ActionError::IdTaken) =>
                {
                    Some(pending.client_id.clone())
                }
                // An engine that cannot recognise the id: asking first is all
                // that is left.
                ActionError::Unknown => None,
                _ => return None,
            };
            Some(Uncertain {
                outgoing: pending.outgoing.clone(),
                delivery: pending.delivery,
                client_id,
                first_sent: pending.first_sent,
                attempts: pending.attempts,
            })
        };
        // Whatever the answer, the draft's mark of a message on its way is
        // out of date on disk.
        self.touch(&pending.session);
        self.shelf.0.borrow_mut().sending.remove(&pending.session);
        if self.current.as_ref() == Some(&pending.session) {
            return match outcome {
                Ok(()) => {
                    let buffer = self.composer.buffer();
                    let cleared = pending
                        .outgoing
                        .matches_buffer(buffer.text(), buffer.chips());
                    if cleared {
                        // Only what went: a file added while it was on its
                        // way stays for the next message.
                        self.composer.buffer_mut().clear();
                        self.composer
                            .attachments_mut()
                            .remove_sent(&pending.outgoing.attachments);
                    }
                    Answered::Open { cleared }
                }
                Err(error) => {
                    self.failure = Some(error);
                    self.uncertain = uncertain(&pending, error);
                    Answered::Open { cleared: false }
                }
            };
        }
        let mut shelf = self.shelf.0.borrow_mut();
        // Open in another pane: that field takes the answer when it settles.
        if shelf.open.contains(&pending.session) {
            let late = shelf.late.entry(pending.session.clone()).or_default();
            match outcome {
                Ok(()) => {
                    late.taken = Some(pending.outgoing.clone());
                    late.failure = None;
                }
                Err(error) => late.failure = Some((error, uncertain(&pending, error))),
            }
            return Answered::Parked;
        }
        match outcome {
            Ok(()) => {
                let emptied = shelf
                    .parked
                    .get_mut(&pending.session)
                    .filter(|parked| {
                        pending
                            .outgoing
                            .matches_buffer(&parked.draft.text, &parked.draft.chips)
                    })
                    .map(|parked| {
                        let bytes = parked.draft.text.len();
                        let mut attachments = super::Attachments::default();
                        attachments.restore(std::mem::take(&mut parked.draft.attachments));
                        attachments.remove_sent(&pending.outgoing.attachments);
                        parked.draft = super::Draft {
                            attachments: attachments.items().to_vec(),
                            ..super::Draft::default()
                        };
                        (bytes, parked.draft.is_empty())
                    });
                if let Some((bytes, empty)) = emptied {
                    shelf.parked_bytes -= bytes;
                    if empty {
                        drop(shelf);
                        self.forget(&pending.session);
                    }
                }
            }
            Err(error) if !shelf.dropped.contains(&pending.session) => {
                shelf.clock += 1;
                let at = shelf.clock;
                let kept = uncertain(&pending, error);
                let parked = shelf.parked.entry(pending.session).or_default();
                parked.failure = Some(error);
                parked.at = at;
                parked.uncertain = kept;
            }
            Err(_) => {}
        }
        Answered::Parked
    }

    /// An upload of `session`'s attachment `id` ended. The attachment is
    /// found in the open field or in the session's parked draft; `false`
    /// when it is gone (removed, or the draft dropped).
    pub fn attachment_done(
        &mut self,
        session: &SessionId,
        id: super::AttachmentId,
        outcome: Result<String, super::attach::Refusal>,
    ) -> bool {
        if self.current.as_ref() == Some(session) {
            let done = self.composer.attachments_mut().finish(id, outcome).is_ok();
            if done {
                self.touch_current();
            }
            return done;
        }
        let mut shelf = self.shelf.0.borrow_mut();
        // Open in another pane: that field takes the answer when it settles.
        if shelf.open.contains(session) {
            let late = shelf.late.entry(session.clone()).or_default();
            late.uploads.push((id, outcome));
            return true;
        }
        let Some(parked) = shelf.parked.get_mut(session) else {
            return false;
        };
        let Some(item) = parked.draft.attachments.iter_mut().find(|a| a.id == id) else {
            return false;
        };
        if matches!(
            item.status,
            AttachmentStatus::Ready { .. } | AttachmentStatus::Refused(_)
        ) {
            return false;
        }
        item.status = match outcome {
            Ok(engine_id) => AttachmentStatus::Ready { engine_id },
            Err(why) => AttachmentStatus::Refused(why),
        };
        drop(shelf);
        self.touch(session);
        true
    }

    /// Every draft worth keeping on disk: the open field's and the parked
    /// ones, each at most `max_text` bytes of text (a longer one is left
    /// out, and the session says so on the next start by its absence).
    pub fn drafts(&self, max_text: usize) -> Vec<(SessionId, Draft)> {
        let open = self
            .current
            .clone()
            .map(|id| (id, self.composer.draft()))
            .into_iter();
        let shelf = self.shelf.0.borrow();
        let parked = shelf
            .parked
            .iter()
            .map(|(id, parked)| (id.clone(), parked.draft.clone()));
        open.chain(parked)
            .filter(|(_, draft)| !draft.is_empty() && draft.text.len() <= max_text)
            .collect()
    }

    /// Puts back drafts read from disk: each session not already open with
    /// text, nor parked, gets its draft parked. Returns the draft of the
    /// open session when its field was still empty, for the view to load.
    pub fn preload(&mut self, drafts: Vec<(SessionId, Draft)>) -> Option<Draft> {
        let mut for_open = None;
        for (id, draft) in drafts {
            // The window changed this draft since it started (sent, edited
            // or emptied in some pane): the file's copy is older. Each pane
            // reads the file once, some later than others.
            if self.shelf.0.borrow().changed.contains(&id) {
                continue;
            }
            let (failure, uncertain) = self.recovered(&draft);
            if self.current.as_ref() == Some(&id) {
                if self.composer.draft().is_empty() && for_open.is_none() {
                    self.composer.restore(draft.clone());
                    self.failure = failure;
                    self.uncertain = uncertain;
                    for_open = Some(draft);
                }
                continue;
            }
            let mut shelf = self.shelf.0.borrow_mut();
            if shelf.parked.contains_key(&id)
                || shelf.open.contains(&id)
                || shelf.sending.contains(&id)
            {
                continue;
            }
            shelf.park(
                id,
                Parked {
                    draft,
                    failure,
                    uncertain,
                    at: 0,
                },
            );
        }
        for_open
    }

    /// A draft read back that went as a message whose answer never came:
    /// its message may be queued already, so it goes again only under its
    /// id, and only on `Enter` ([`Notice::Lost`]); past the time the engine
    /// remembers the id, the field asks first ([`Notice::Unknown`]).
    fn recovered(&self, draft: &Draft) -> (Option<ActionError>, Option<Uncertain>) {
        let Some(mark) = &draft.sent else {
            return (None, None);
        };
        let mut field = Composer::new();
        field.restore(draft.clone());
        let Ok(outgoing) = field.outgoing() else {
            return (None, None);
        };
        let age = Duration::from_secs(unix_now().saturating_sub(mark.at));
        let first_sent = self.now().checked_sub(age);
        // Picked operations have a durable receipt for the life of the queue item.
        let client_id =
            (first_sent.is_some() || !outgoing.picks.is_empty()).then(|| mark.client_id.clone());
        let uncertain = Uncertain {
            outgoing,
            delivery: mark.delivery,
            client_id,
            first_sent: first_sent.unwrap_or_else(|| self.now()),
            attempts: MAX_RETRIES,
        };
        let failure = if uncertain.client_id.is_some() {
            ActionError::Lost
        } else {
            ActionError::Unknown
        };
        (Some(failure), Some(uncertain))
    }

    /// The mark of `session`'s message whose answer has not come, for the
    /// drafts file.
    fn mark_of(&self, session: &SessionId, draft: &Draft) -> Option<SentMark> {
        let matches_draft = |sent: &Outgoing| {
            sent.matches_buffer(&draft.text, &draft.chips)
                && draft
                    .attachments
                    .iter()
                    .map(|a| match &a.status {
                        AttachmentStatus::Ready { engine_id } => Some(engine_id),
                        _ => None,
                    })
                    .eq(sent.attachments.iter().map(Some))
        };
        let (client_id, delivery, first_sent) = match &self.pending {
            Some(p) if &p.session == session => {
                if !matches_draft(&p.outgoing) {
                    return None;
                }
                (p.client_id.clone(), p.delivery, p.first_sent)
            }
            _ => {
                let shelf = self.shelf.0.borrow();
                let uncertain = if self.current.as_ref() == Some(session) {
                    self.uncertain.as_ref()
                } else {
                    shelf.parked.get(session)?.uncertain.as_ref()
                }?;
                if !matches_draft(&uncertain.outgoing) {
                    return None;
                }
                (
                    uncertain.client_id.clone()?,
                    uncertain.delivery,
                    uncertain.first_sent,
                )
            }
        };
        let age = self.now().saturating_duration_since(first_sent).as_secs();
        Some(SentMark {
            client_id,
            delivery,
            at: unix_now().saturating_sub(age),
        })
    }

    /// Adds an attachment to the open field, on its way at once. `None` when
    /// the message is full; the field then says some files were left out.
    pub fn attach(&mut self, name: String, kind: AttachmentKind) -> Option<AttachmentId> {
        let attachments = self.composer.attachments_mut();
        let Ok(id) = attachments.add(name, 0, kind) else {
            self.omitted = true;
            return None;
        };
        let _ = attachments.start(id);
        self.touch_current();
        Some(id)
    }

    /// Whether some draft changed since the drafts file was last written.
    pub fn has_unsaved(&self) -> bool {
        !self.touched.is_empty()
    }

    /// What the next write of the drafts file puts in: the drafts this
    /// window changed, the open one and the most recently left first, so
    /// they are the last to be left out when the file is full.
    pub fn save_job(&mut self) -> SaveJob {
        let shelf = self.shelf.clone();
        let shelf = shelf.0.borrow();
        // A draft open in another pane is that field's to write: this one's
        // idea of it is older.
        let mut sessions: Vec<SessionId> = self
            .touched
            .drain()
            .filter(|id| self.current.as_ref() == Some(id) || !shelf.open.contains(id))
            .collect();
        let recency = |id: &SessionId| match shelf.parked.get(id) {
            _ if self.current.as_ref() == Some(id) => u64::MAX,
            Some(parked) => parked.at,
            None => 0,
        };
        sessions.sort_by_key(|id| std::cmp::Reverse(recency(id)));
        let changes = sessions
            .into_iter()
            .map(|id| {
                let draft = if self.current.as_ref() == Some(&id) {
                    Some(self.composer.draft())
                } else {
                    shelf.parked.get(&id).map(|parked| parked.draft.clone())
                };
                let draft = draft.filter(|draft| !draft.is_empty()).map(|mut draft| {
                    draft.sent = self.mark_of(&id, &draft);
                    draft
                });
                (id, draft)
            })
            .collect::<Vec<_>>();
        for (id, _) in &changes {
            self.unsaved.remove(id);
        }
        SaveJob { changes }
    }

    /// A write of the drafts file ended: the sessions it could not take say
    /// so when open.
    pub fn saved(&mut self, saved: &Saved) {
        self.unsaved.extend(saved.left_out.iter().cloned());
    }

    /// A write of the drafts file failed: its sessions wait for the next.
    pub fn save_failed(&mut self, job: &SaveJob) {
        self.touched
            .extend(job.changes.iter().map(|(id, _)| id.clone()));
    }

    /// The drafts this field shares with the other fields of its window.
    pub fn shelf(&self) -> DraftShelf {
        self.shelf.clone()
    }

    /// Shares `shelf` with the other fields of the window, before the
    /// first session opens.
    pub fn share(&mut self, shelf: DraftShelf) {
        self.shelf = shelf;
    }

    /// A field of another pane of `other`'s window.
    pub fn beside(other: &Desk) -> Desk {
        let mut desk = Desk::new();
        desk.share(other.shelf());
        desk
    }

    /// Takes the answers for the open session that came to another field
    /// of the window (the one that sent or uploaded): `None` when there
    /// were none.
    pub fn settle(&mut self) -> Option<Settled> {
        let id = self.current.clone()?;
        let late = self.shelf.0.borrow_mut().late.remove(&id)?;
        let mut settled = Settled::default();
        for (attachment, outcome) in late.uploads {
            let engine_id = outcome.as_ref().ok().cloned();
            let attachments = self.composer.attachments_mut();
            if attachments.finish(attachment, outcome).is_err() {
                settled.orphans.extend(engine_id);
            }
        }
        if let Some(sent) = late.taken
            && sent.matches_buffer(
                self.composer.buffer().text(),
                self.composer.buffer().chips(),
            )
        {
            self.composer.buffer_mut().clear();
            self.composer
                .attachments_mut()
                .remove_sent(&sent.attachments);
            settled.cleared = true;
            self.edited(true);
        }
        if let Some((error, uncertain)) = late.failure {
            self.failure = Some(error);
            self.uncertain = uncertain;
        }
        self.touch(&id);
        Some(settled)
    }
}

impl Drop for Desk {
    /// A pane closing leaves its open draft to the window's other fields,
    /// and no message of its own on its way.
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.shelf.0.borrow_mut().sending.remove(&pending.session);
        }
        let _ = self.switch(None);
    }
}

/// What [`Desk::settle`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settled {
    /// The field's text went with a message another field sent.
    pub cleared: bool,
    /// Engine ids of uploads whose attachment is gone: their copies go too.
    pub orphans: Vec<String>,
}

/// The drafts of one window, shared by the fields of all its panes: a
/// session is open in one field at most, and its draft is either there or
/// here, never copied. A pane opening a session gets what another pane
/// left, never an older copy of its own.
#[derive(Clone, Debug, Default)]
pub struct DraftShelf(Rc<RefCell<Shelf>>);

impl DraftShelf {
    /// A handle that does not keep the drafts alive.
    pub fn downgrade(&self) -> std::rc::Weak<RefCell<Shelf>> {
        Rc::downgrade(&self.0)
    }

    /// The shelf behind a handle from [`Self::downgrade`], while some field
    /// still holds it.
    pub fn upgrade(weak: &std::rc::Weak<RefCell<Shelf>>) -> Option<Self> {
        weak.upgrade().map(Self)
    }
}

/// See [`DraftShelf`].
#[derive(Debug, Default)]
pub struct Shelf {
    parked: HashMap<SessionId, Parked>,
    parked_bytes: usize,
    /// Sessions whose drafts were dropped for room.
    dropped: HashSet<SessionId>,
    clock: u64,
    /// Sessions open in some field of the window.
    open: HashSet<SessionId>,
    /// Sessions whose message is on its way, from whichever field.
    sending: HashSet<SessionId>,
    /// Sessions whose drafts the window changed since it started: the
    /// drafts file holds an older state of them.
    changed: HashSet<SessionId>,
    /// Answers that came to one field for a session open in another.
    late: HashMap<SessionId, Late>,
}

/// Answers for a session open in a field other than the one that asked.
#[derive(Debug, Default)]
struct Late {
    /// A message the engine took: its text and its attachments' ids.
    taken: Option<Outgoing>,
    /// A message not taken, or not known to be.
    failure: Option<(ActionError, Option<Uncertain>)>,
    /// Uploads answered.
    uploads: Vec<(AttachmentId, Result<String, Refusal>)>,
}

impl Shelf {
    /// Parks `draft` of `session`, then drops the oldest parked drafts
    /// until the rest fit the budget.
    fn park(&mut self, session: SessionId, mut parked: Parked) {
        self.clock += 1;
        parked.at = self.clock;
        self.parked_bytes += parked.draft.text.len();
        if let Some(old) = self.parked.insert(session, parked) {
            self.parked_bytes -= old.draft.text.len();
        }
        while self.parked_bytes > PARKED_BUDGET {
            let Some(oldest) = self
                .parked
                .iter()
                .min_by_key(|(_, parked)| parked.at)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            self.remove(&oldest);
            self.dropped.insert(oldest);
        }
    }

    /// Takes `session`'s parked draft off the shelf.
    fn remove(&mut self, session: &SessionId) -> Option<Parked> {
        let parked = self.parked.remove(session)?;
        self.parked_bytes -= parked.draft.text.len();
        Some(parked)
    }
}

/// Seconds since 1970 now.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

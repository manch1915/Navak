//! Requests of agents waiting for the user, without any interface: which
//! are open in which session, which one a session shows now ("1 of 3"), and
//! what became of an answer.
//!
//! The engine keeps the requests (`docs/ipc.md`, «Запросы агента»); this
//! model mirrors what the window has heard of them: a full list
//! (`requests.list`, [`Requests::replace`]), and the `request.opened` and
//! `request.closed` events of the sessions it follows. A session shows its
//! requests one at a time, oldest first.
//!
//! An answer is tied to one request of one session: [`Requests::begin`]
//! takes it only for the request the session shows now and only while that
//! request is open and not already being answered. So a press that lands
//! after its request closed is refused here and never goes out, and can
//! never fall on the request that took its place. While the engine has not
//! answered, the request is shown as being answered (an optimistic answer);
//! [`Requests::finish`] then either drops it, or rolls it back to open with
//! a notice when the engine refused the answer.
//!
//! An input the announcement left out (over 64 KiB) is read whole on demand
//! ([`input`]) and then lives in its request, as long as the request is open.

pub mod answer;
#[cfg(test)]
mod card_tests;
pub mod confirm;
pub mod display;
pub mod guard;
pub mod input;
#[cfg(test)]
mod input_tests;
pub mod keys;
#[cfg(test)]
mod remember_tests;
pub mod shown;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};

use navak_core::model::SessionId;
use navak_core::request::{PendingRequest, RequestClosed, RequestId};

use crate::engine::ActionError;

/// Request ids the window remembers as closed, so a late `request.opened`
/// or a stale list cannot bring one back.
const CLOSED_MEMORY: usize = 256;

/// One answer on its way to the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AnswerTicket(pub u64);

/// Where a request stands, as the window knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryState {
    /// Waiting for the user.
    Open,
    /// An answer went to the engine, which has not said what came of it.
    Answering(AnswerTicket),
    /// The answer's fate is unknown (the link broke while it was on its way):
    /// the request may be answered. It cannot be answered again until the
    /// engine's list says it is still open.
    Unsure,
}

/// An open request and where it stands.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// The request as the engine sent it.
    pub request: PendingRequest,
    /// Where it stands.
    pub state: EntryState,
}

/// Something a session's card says once, until the next answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The agent withdrew the request on its own.
    WithdrawnByAgent,
    /// The turn stopped, so the request closed unanswered.
    TurnStopped,
    /// The agent's process ended, so the request closed unanswered.
    ProcessEnded,
    /// Someone else (another window, the console client) answered first.
    AnsweredElsewhere,
    /// The engine refused the answer; the request is still open.
    Refused(ActionError),
    /// The answer may or may not have reached the engine.
    Unsure,
    /// The engine would not remember the answer (`bad_request`: an outward
    /// command, one Navak cannot read, or a rule that would cover more than
    /// was shown). Nothing reached the agent; the request is still open.
    RememberRefused,
}

/// Why an answer was not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// No such open request in that session.
    #[error("the request is not open in this session")]
    NotOpen,
    /// The session shows another request now; answers go to the one shown.
    #[error("the session shows another request")]
    NotCurrent,
    /// An answer to it is already on its way, or its fate is unknown.
    #[error("the request is already being answered")]
    Answering,
}

/// The requests the window knows of. See the module documentation.
#[derive(Debug, Default)]
pub struct Requests {
    /// Open requests in the order they were opened.
    open: Vec<Entry>,
    /// Recently closed ids, oldest first.
    closed: VecDeque<RequestId>,
    /// What each session's card says until the next answer.
    notices: HashMap<SessionId, Notice>,
    /// Reads of inputs the announcements left out ([`input`]).
    fetches: HashMap<RequestId, input::InputFetch>,
    /// Answers on their way that also keep a rule.
    remembering: HashSet<AnswerTicket>,
    next_ticket: u64,
}

impl Requests {
    /// No requests.
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes the engine's full list (`requests.list`, oldest first).
    ///
    /// Requests missing from it closed while the window did not hear. One
    /// whose answer is on its way keeps waiting for that answer; one whose
    /// answer was lost is open again, since the engine still waits for it.
    ///
    /// An input read with `requests.input` stays with its request: the list
    /// leaves it out again. A read that failed for want of a link is
    /// forgotten, so the card asks again on this connection.
    pub fn replace(&mut self, list: Vec<PendingRequest>) {
        let mut old: HashMap<RequestId, (EntryState, Option<serde_json::Value>)> = HashMap::new();
        for entry in self.open.drain(..) {
            let loaded = self.fetches.get(&entry.request.id) == Some(&input::InputFetch::Loaded);
            let input = loaded.then_some(entry.request.input);
            old.insert(entry.request.id, (entry.state, input));
        }
        self.fetches
            .retain(|_, fetch| *fetch != input::InputFetch::Failed(input::InputFailure::NoLink));
        for mut request in list {
            if self.closed.contains(&request.id) || self.position_of(&request.id).is_some() {
                continue;
            }
            if input::left_out(&request)
                && let Some((_, Some(kept))) = old.get_mut(&request.id)
            {
                request.input = std::mem::take(kept);
            }
            let state = match old.get(&request.id) {
                Some((EntryState::Answering(ticket), _)) => EntryState::Answering(*ticket),
                _ => EntryState::Open,
            };
            if state == EntryState::Open {
                self.clear_unsure(&request.session_id);
            }
            self.open.push(Entry { request, state });
        }
        self.drop_closed_fetches();
    }

    fn clear_unsure(&mut self, session: &SessionId) {
        if self.notices.get(session) == Some(&Notice::Unsure) {
            self.notices.remove(session);
        }
    }

    /// `request.opened`. A request seen already, or closed already, is
    /// ignored. Returns whether it was added.
    pub fn opened(&mut self, request: PendingRequest) -> bool {
        if self.closed.contains(&request.id) || self.position_of(&request.id).is_some() {
            return false;
        }
        // What became of the last request is old news over a new one; a
        // lost answer stays said until the engine's list settles it.
        if self.notices.get(&request.session_id) != Some(&Notice::Unsure) {
            self.notices.remove(&request.session_id);
        }
        self.open.push(Entry {
            request,
            state: EntryState::Open,
        });
        true
    }

    /// `request.closed`. Only a request of that session closes. Returns
    /// whether one did.
    pub fn closed(&mut self, session: &SessionId, id: &RequestId, reason: RequestClosed) -> bool {
        let Some(index) = self.position_of(id) else {
            self.remember_closed(id.clone());
            return false;
        };
        if &self.open[index].request.session_id != session {
            return false;
        }
        let entry = self.open.remove(index);
        self.remember_closed(entry.request.id.clone());
        self.drop_closed_fetches();
        let ours = matches!(entry.state, EntryState::Answering(_) | EntryState::Unsure);
        let notice = match reason {
            RequestClosed::Answered if ours => None,
            RequestClosed::Answered => Some(Notice::AnsweredElsewhere),
            RequestClosed::CancelledByAgent => Some(Notice::WithdrawnByAgent),
            RequestClosed::TurnStopped => Some(Notice::TurnStopped),
            RequestClosed::ProcessEnded | RequestClosed::Other => Some(Notice::ProcessEnded),
            RequestClosed::SessionDeleted => None,
        };
        match notice {
            Some(notice) => {
                self.notices.insert(session.clone(), notice);
            }
            None => self.clear_unsure(session),
        }
        true
    }

    /// The session is gone: its requests and notice too.
    pub fn forget_session(&mut self, session: &SessionId) {
        let (gone, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|entry| &entry.request.session_id == session);
        self.open = kept;
        for entry in gone {
            self.remember_closed(entry.request.id);
        }
        self.drop_closed_fetches();
        self.notices.remove(session);
    }

    /// The request `session` shows now: its oldest open one.
    pub fn current(&self, session: &SessionId) -> Option<&Entry> {
        self.open
            .iter()
            .find(|entry| &entry.request.session_id == session)
    }

    /// Where the shown request stands among the session's: `(1, 3)` for
    /// "1 of 3". Always 1 for the first, since the shown one is the oldest.
    pub fn position(&self, session: &SessionId) -> Option<(usize, usize)> {
        let total = self.count(session);
        (total > 0).then_some((1, total))
    }

    /// Open requests of `session`.
    pub fn count(&self, session: &SessionId) -> usize {
        self.open
            .iter()
            .filter(|entry| &entry.request.session_id == session)
            .count()
    }

    /// Open requests of every session.
    pub fn total(&self) -> usize {
        self.open.len()
    }

    /// Sessions with an open request, the longest waiting first.
    pub fn waiting_sessions(&self) -> Vec<SessionId> {
        let mut oldest: Vec<(i64, &SessionId)> = Vec::new();
        for entry in &self.open {
            let id = &entry.request.session_id;
            match oldest.iter_mut().find(|(_, seen)| *seen == id) {
                Some((at, _)) => *at = (*at).min(entry.request.opened_at),
                None => oldest.push((entry.request.opened_at, id)),
            }
        }
        oldest.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
        oldest.into_iter().map(|(_, id)| id.clone()).collect()
    }

    /// What the card of `session` says, if anything.
    pub fn notice(&self, session: &SessionId) -> Option<Notice> {
        self.notices.get(session).copied()
    }

    /// Clears the notice of `session`.
    pub fn clear_notice(&mut self, session: &SessionId) {
        self.notices.remove(session);
    }

    /// Takes an answer to `id` of `session`: only for the request the
    /// session shows now, and only while it is open. The request is then
    /// shown as being answered until [`Requests::finish`].
    ///
    /// # Errors
    /// [`Refusal`] says why; nothing changes then.
    pub fn begin(&mut self, session: &SessionId, id: &RequestId) -> Result<AnswerTicket, Refusal> {
        let Some(index) = self.position_of(id) else {
            return Err(Refusal::NotOpen);
        };
        if &self.open[index].request.session_id != session {
            return Err(Refusal::NotOpen);
        }
        if self.current(session).map(|entry| &entry.request.id) != Some(id) {
            return Err(Refusal::NotCurrent);
        }
        if self.open[index].state != EntryState::Open {
            return Err(Refusal::Answering);
        }
        self.next_ticket += 1;
        let ticket = AnswerTicket(self.next_ticket);
        self.open[index].state = EntryState::Answering(ticket);
        self.notices.remove(session);
        Ok(ticket)
    }

    /// The answer of `ticket` also keeps a tool rule: a refusal of it says
    /// that the engine would not remember the request.
    pub fn mark_remembering(&mut self, ticket: AnswerTicket) {
        self.remembering.insert(ticket);
    }

    /// What the engine said to the answer of `ticket`. Returns the session
    /// it was for, when the request was still known.
    ///
    /// Done: the request is closed. `conflict`: it closed before the answer
    /// came (someone else answered, or the agent withdrew it). Lost on the
    /// way: unknown until the engine's list says. Anything else: the engine
    /// did not take it, and the request is open again.
    pub fn finish(
        &mut self,
        ticket: AnswerTicket,
        outcome: Result<(), ActionError>,
    ) -> Option<SessionId> {
        let remembering = self.remembering.remove(&ticket);
        let index = self
            .open
            .iter()
            .position(|entry| entry.state == EntryState::Answering(ticket))?;
        let session = self.open[index].request.session_id.clone();
        match outcome {
            Ok(()) => {
                let entry = self.open.remove(index);
                self.remember_closed(entry.request.id);
            }
            Err(ActionError::Busy) => {
                let entry = self.open.remove(index);
                self.remember_closed(entry.request.id);
                self.notices
                    .insert(session.clone(), Notice::AnsweredElsewhere);
            }
            Err(ActionError::Unknown) => {
                self.open[index].state = EntryState::Unsure;
                self.notices.insert(session.clone(), Notice::Unsure);
            }
            Err(ActionError::Rejected) if remembering => {
                self.open[index].state = EntryState::Open;
                self.notices
                    .insert(session.clone(), Notice::RememberRefused);
            }
            Err(error) => {
                self.open[index].state = EntryState::Open;
                self.notices.insert(session.clone(), Notice::Refused(error));
            }
        }
        self.drop_closed_fetches();
        Some(session)
    }

    fn position_of(&self, id: &RequestId) -> Option<usize> {
        self.open.iter().position(|entry| &entry.request.id == id)
    }

    fn remember_closed(&mut self, id: RequestId) {
        if self.closed.contains(&id) {
            return;
        }
        if self.closed.len() == CLOSED_MEMORY {
            self.closed.pop_front();
        }
        self.closed.push_back(id);
    }
}

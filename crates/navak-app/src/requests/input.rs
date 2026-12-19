//! The whole input of a request whose announcement left it out.
//!
//! The engine sends a request's input with `request.opened` and
//! `requests.list` only up to 64 KiB; past that the input comes as `null`
//! with its size, and the card cannot show what the call would run with, so
//! it offers refusing only. From protocol 1.13 `requests.input` hands the
//! input out whole (up to 1 MiB). This part of the model tracks that read
//! for each open request: started, arrived, failed and why.
//!
//! A read is tied to one request by an [`InputTicket`]. Its answer is taken
//! only while that very read is still under way for a request that is still
//! open: an answer for a request that closed, or for a read the card gave up
//! (another session or request came on screen), lands nowhere. The input is
//! put into the request itself, so the card reads it the way it reads an
//! input that came with the announcement, and it goes when the request goes.

use navak_core::model::SessionId;
use navak_core::request::{PendingRequest, RequestId};
use serde_json::Value;

use super::Requests;
use crate::engine::ActionError;

/// One read of a request's input on its way to the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InputTicket(pub u64);

/// Where the read of a request's input stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFetch {
    /// Asked for; the engine has not answered.
    Loading(InputTicket),
    /// Arrived and put into the request.
    Loaded,
    /// The engine did not give it.
    Failed(InputFailure),
}

/// Why the input of a request could not be had: the card says it in words
/// and offers refusing only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFailure {
    /// Larger than the engine hands out (`too_large`).
    TooLarge,
    /// The engine is older than protocol 1.13 and has no `requests.input`.
    OldEngine,
    /// No working link to the engine; read again once a fresh list comes.
    NoLink,
    /// The request is not waiting any more (`not_found`); its
    /// `request.closed` is on its way.
    Closed,
    /// Anything else; details are in the log.
    Failed,
}

impl InputFailure {
    /// Classifies a failed read, as the bridge reported it.
    pub fn from_error(error: ActionError) -> Self {
        match error {
            ActionError::TooLarge => Self::TooLarge,
            ActionError::Rejected => Self::OldEngine,
            ActionError::NotFound => Self::Closed,
            ActionError::Unavailable | ActionError::Unknown | ActionError::Lost => Self::NoLink,
            ActionError::Busy
            | ActionError::Failed
            | ActionError::IdTaken
            | ActionError::PickUnsupported
            | ActionError::PickExpired => Self::Failed,
        }
    }
}

/// Whether the announcement of `request` left its input out.
pub fn left_out(request: &PendingRequest) -> bool {
    request.input.is_null() && request.input_bytes > 0
}

impl Requests {
    /// Where the read of `id`'s input stands; `None` when it was never
    /// asked for (or it came with the announcement).
    pub fn input_fetch(&self, id: &RequestId) -> Option<InputFetch> {
        self.fetches.get(id).copied()
    }

    /// Starts a read of the input of `id` in `session`: only for an open
    /// request whose input was left out and which is not read, being read
    /// or failed already.
    pub fn begin_input(&mut self, session: &SessionId, id: &RequestId) -> Option<InputTicket> {
        let entry = self
            .open
            .iter()
            .find(|entry| &entry.request.id == id && &entry.request.session_id == session)?;
        if !left_out(&entry.request) || self.fetches.contains_key(id) {
            return None;
        }
        self.next_ticket += 1;
        let ticket = InputTicket(self.next_ticket);
        self.fetches.insert(id.clone(), InputFetch::Loading(ticket));
        Some(ticket)
    }

    /// The input of the read `ticket` arrived for `id`. Taken only while
    /// that read is under way for that request and the request is open;
    /// returns whether it was.
    pub fn input_arrived(&mut self, ticket: InputTicket, id: &RequestId, input: Value) -> bool {
        if self.fetches.get(id) != Some(&InputFetch::Loading(ticket)) {
            return false;
        }
        let Some(entry) = self.open.iter_mut().find(|entry| &entry.request.id == id) else {
            self.fetches.remove(id);
            return false;
        };
        if input.is_null() {
            // A `null` input still shows nothing: nothing may be allowed.
            self.fetches
                .insert(id.clone(), InputFetch::Failed(InputFailure::Failed));
            return false;
        }
        entry.request.input = input;
        self.fetches.insert(id.clone(), InputFetch::Loaded);
        true
    }

    /// The read `ticket` failed with `error`. Returns the request it was
    /// for, when that read was still under way.
    pub fn input_failed(&mut self, ticket: InputTicket, error: ActionError) -> Option<RequestId> {
        let id = self.request_of(ticket)?;
        self.fetches.insert(
            id.clone(),
            InputFetch::Failed(InputFailure::from_error(error)),
        );
        Some(id)
    }

    /// The card gave the read `ticket` up: its answer is ignored, and the
    /// request is read anew when it comes on screen again.
    pub fn abandon_input(&mut self, ticket: InputTicket) {
        if let Some(id) = self.request_of(ticket) {
            self.fetches.remove(&id);
        }
    }

    fn request_of(&self, ticket: InputTicket) -> Option<RequestId> {
        self.fetches
            .iter()
            .find(|(_, fetch)| **fetch == InputFetch::Loading(ticket))
            .map(|(id, _)| id.clone())
    }

    /// Forgets reads of requests that are not open any more.
    pub(super) fn drop_closed_fetches(&mut self) {
        if self.fetches.is_empty() {
            return;
        }
        let open = &self.open;
        self.fetches
            .retain(|id, _| open.iter().any(|entry| &entry.request.id == id));
    }
}

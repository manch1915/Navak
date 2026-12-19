//! Uploads on their way to the engine: whose attachment each request is,
//! and the bytes they hold until the engine answers.

use std::collections::HashMap;

use navak_core::model::SessionId;

use super::attach::{AttachmentId, Refusal};
use super::desk::Desk;
use crate::engine::{ActionError, RequestId};

/// The most bytes uploads on their way may hold together: one file at the
/// engine's limit.
pub const MAX_HELD_BYTES: u64 = 32 * 1024 * 1024;

/// One upload on its way.
#[derive(Clone, Debug)]
struct Entry {
    session: SessionId,
    id: AttachmentId,
    bytes: u64,
}

/// What became of an answered upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finished {
    /// Not an upload on its way.
    NotMine,
    /// The attachment took the answer.
    Done,
    /// The attachment was taken off meanwhile: the engine's copy should go.
    Orphan {
        /// The session it was uploaded for.
        session: SessionId,
        /// The engine's id of the copy.
        engine_id: String,
    },
}

/// Uploads on their way. See the module documentation.
#[derive(Debug, Default)]
pub struct Uploads {
    book: HashMap<RequestId, Entry>,
    next: u64,
    held: u64,
}

/// How an attachment's failed upload reads as a refusal.
pub fn refusal_of(error: ActionError) -> Refusal {
    match error {
        ActionError::TooLarge => Refusal::TooLarge,
        ActionError::NotFound => Refusal::NotFound,
        ActionError::Rejected => Refusal::Unsupported,
        _ => Refusal::Failed,
    }
}

impl Uploads {
    /// No uploads; request ids start after `first`.
    pub fn new(first: u64) -> Self {
        Self {
            next: first,
            ..Self::default()
        }
    }

    /// Moves the request ids up by `base`, before the first upload (see
    /// [`super::desk::Desk::shift_requests`]).
    pub fn shift_requests(&mut self, base: u64) {
        self.next += base;
    }

    /// A fresh request id.
    pub fn next_request(&mut self) -> RequestId {
        self.next += 1;
        RequestId(self.next)
    }

    /// Bytes the uploads on their way hold.
    pub fn held(&self) -> u64 {
        self.held
    }

    /// An upload of `session`'s attachment `id` that holds `bytes` in memory
    /// until it is answered (nothing for a file the engine copies by path).
    ///
    /// # Errors
    /// [`Refusal::Busy`] when the uploads on their way already hold too much.
    pub fn begin(
        &mut self,
        session: SessionId,
        id: AttachmentId,
        bytes: u64,
    ) -> Result<RequestId, Refusal> {
        // The bridge keeps each upload's bytes until the engine answers, even
        // when its attachment is taken off meanwhile: they count until then.
        if bytes > 0 && self.held + bytes > MAX_HELD_BYTES {
            return Err(Refusal::Busy);
        }
        let request = self.next_request();
        self.held += bytes;
        self.book.insert(request, Entry { session, id, bytes });
        Ok(request)
    }

    /// The engine answered `request`: the attachment it belongs to takes the
    /// answer, wherever its session is now.
    pub fn finish(
        &mut self,
        request: RequestId,
        outcome: Result<String, ActionError>,
        desk: &mut Desk,
    ) -> Finished {
        let Some(entry) = self.book.remove(&request) else {
            return Finished::NotMine;
        };
        self.held = self.held.saturating_sub(entry.bytes);
        // The request knows its session: a refusal finds a parked draft as
        // surely as the open one.
        let outcome = outcome.map_err(refusal_of);
        if !desk.attachment_done(&entry.session, entry.id, outcome.clone())
            && let Ok(engine_id) = outcome
        {
            return Finished::Orphan {
                session: entry.session,
                engine_id,
            };
        }
        Finished::Done
    }
}

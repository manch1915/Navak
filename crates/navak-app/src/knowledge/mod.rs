//! What the agents know beyond a session: their skills, the owner's notes (the memory)
//! and the instruction files (`CLAUDE.md`, `AGENTS.md`). One card beside the feed shows
//! one of the three screens at a time.
//!
//! The models here hold no GPUI types and are tested without a window
//! ([`skills::SkillsModel`], [`memory::MemoryModel`], [`instructions::InstructionsModel`]);
//! [`view`] only moves text and keys between them and the widgets.

mod artifacts;
pub mod instructions;
pub mod memory;
mod publication;
pub mod skills;
pub mod strings;
pub mod view;

#[cfg(test)]
mod tests;

use navak_ipc::{ClientError, ErrorCode};

use crate::engine::{ActionError, RequestId};

/// Requests of the skills screen are numbered from here, at the top of the rules' range.
pub const SKILLS_REQUESTS: u64 = crate::providers::PROVIDERS_REQUESTS - 3 * (1 << 42);
/// Artifact requests share the interval between skills and notes.
pub const ARTIFACT_REQUESTS: u64 = SKILLS_REQUESTS + (1 << 41);
/// Requests of the memory screen.
pub const NOTES_REQUESTS: u64 = crate::providers::PROVIDERS_REQUESTS - 2 * (1 << 42);
/// Requests of the instruction files' editor.
pub const INSTRUCTIONS_REQUESTS: u64 = crate::providers::PROVIDERS_REQUESTS - (1 << 42);

/// Whether `request` is one of the three screens'.
pub fn owns(request: RequestId) -> bool {
    (SKILLS_REQUESTS..crate::providers::PROVIDERS_REQUESTS).contains(&request.0)
}

/// Longest engine message a screen shows.
const MESSAGE_CHARS: usize = 300;

/// Why the engine said no to a call of these screens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The engine is older than the method: nothing was sent.
    Unsupported,
    /// The file changed since it was read (`changed`, `conflict`).
    Changed,
    /// Off or not set up (`unavailable`), with the engine's words.
    Unavailable(String),
    /// Refused for another reason, with the engine's words.
    Other(String),
}

/// The refusals a screen tells apart; `None` leaves the error to the bridge.
pub(crate) fn refusal(error: &ClientError) -> Option<Refusal> {
    let words = |message: &str| -> String {
        crate::outbox::visible(message)
            .chars()
            .take(MESSAGE_CHARS)
            .collect()
    };
    match error {
        ClientError::UnsupportedVersion { .. } => Some(Refusal::Unsupported),
        ClientError::Rpc(refused) => Some(match refused.code {
            ErrorCode::UnknownMethod => Refusal::Unsupported,
            ErrorCode::Changed | ErrorCode::Conflict => Refusal::Changed,
            ErrorCode::Unavailable => Refusal::Unavailable(words(&refused.message)),
            _ => Refusal::Other(words(&refused.message)),
        }),
        _ => None,
    }
}

/// What went wrong with the last call of a screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The engine said no.
    Refused(Refusal),
    /// The call did not go through.
    Failed(ActionError),
}

/// Which screen the card shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// Versioned artifacts of the active session.
    Artifacts,
    /// Skills.
    Skills,
    /// Notes.
    Memory,
    /// `CLAUDE.md` and `AGENTS.md`.
    Instructions,
}

/// A counter that hands out the ids of one screen.
#[derive(Clone, Debug)]
pub(crate) struct Ids {
    base: u64,
    next: u64,
}

impl Ids {
    pub(crate) fn new(base: u64) -> Self {
        Self { base, next: 0 }
    }

    pub(crate) fn next(&mut self) -> RequestId {
        self.next += 1;
        RequestId(self.base + self.next)
    }
}

/// Moves `cursor` by `by` within `len` rows, staying at the ends.
pub(crate) fn step(cursor: usize, by: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    cursor.saturating_add_signed(by).min(len - 1)
}

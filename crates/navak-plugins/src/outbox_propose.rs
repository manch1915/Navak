//! Owner-reviewed proposals. An installed component can ask the engine to hold a
//! card during a command. The component never receives an execution capability.

use serde::{Deserialize, Serialize};

/// A requested operation. The engine derives the card and its destination from
/// the current installation, selected session and typed payload.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// Name of the engine's typed proposal route.
    pub kind: String,
    /// Short description supplied by the component.
    pub summary: String,
    /// Untrusted JSON arguments for the route.
    pub payload_json: String,
}

/// Rejected inputs never need an engine round-trip.
#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    /// Missing or invalid route or description.
    Denied,
    /// A field exceeds the transport budget.
    Limit,
}

impl Proposal {
    /// Checks the shared frame bounds and the two labels. Only the engine can
    /// validate the payload against an actual session and grant.
    ///
    /// # Errors
    /// Rejects oversized fields, empty values, and unsuitable labels.
    pub fn validate(&self) -> Result<(), InputError> {
        if self.kind.len() > 64 || self.summary.len() > 1024 || self.payload_json.len() > 64 * 1024
        {
            return Err(InputError::Limit);
        }
        if self.kind.is_empty()
            || !self
                .kind
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            || self.summary.trim().is_empty()
            || self.summary.chars().any(char::is_control)
            || self.payload_json.trim().is_empty()
        {
            return Err(InputError::Denied);
        }
        Ok(())
    }
}

/// Result of asking the engine to hold a card. A missing receipt is ambiguous.
#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProposalAnswer {
    /// A pending card exists in the Outbox.
    Held {
        /// Canonical ID of the pending card.
        id: String,
    },
    /// The caller, route, or current grant did not allow the proposal.
    Denied,
    /// The proposal exceeds the allowed size.
    Limit,
    /// The host could not confirm creation of the card.
    Unavailable,
}

/// The process that owns the Outbox is responsible for creating the pending card.
pub trait OutboxProposer: std::fmt::Debug + Send + Sync {
    /// Submit once. The child must never repeat an ambiguous request.
    fn propose(&self, request: &Proposal) -> ProposalAnswer;
}

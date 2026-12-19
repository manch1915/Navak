//! What a button may do, and what may never be done from Telegram.
//!
//! A stolen phone or Telegram session must not be able to do more than the owner allowed
//! for the chat. So the set of actions is closed: a permission request is answered only
//! "allow once" or "deny" (there is no "allow always" to press), and an outgoing item of
//! a high-risk class can be rejected or postponed from Telegram, never sent. The rule is
//! checked twice: when the buttons are built ([`outbox_choices`]) and again when a press
//! is resolved ([`ButtonAction::allowed_from_telegram`]), so a record forged in the store
//! does not get through either.

use serde::{Deserialize, Serialize};

/// The answers to a tool permission request that Telegram can give.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PermissionChoice {
    /// Allow this one call.
    AllowOnce,
    /// Refuse the call.
    Deny,
}

/// What can be done with an item in "Outgoing" from Telegram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OutboxChoice {
    /// Send the displayed revision when the engine verifies its destination.
    Send,
    /// Reject it.
    Reject,
    /// Leave it for the window.
    Postpone,
}

/// Risk of an outgoing item, decided by the engine's classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Risk {
    /// A message to the owner's own chat, a push to the owner's own unprotected branch.
    Low,
    /// Mail or messages to people, protected branches, money, deletion: sent only from
    /// the window.
    High,
}

/// The choices offered for an outgoing item of `risk`, in button order.
pub fn outbox_choices(risk: Risk) -> &'static [OutboxChoice] {
    match risk {
        Risk::Low => &[
            OutboxChoice::Send,
            OutboxChoice::Reject,
            OutboxChoice::Postpone,
        ],
        Risk::High => &[OutboxChoice::Reject, OutboxChoice::Postpone],
    }
}

/// The question or request a set of buttons belongs to; used to take the buttons away
/// when it is decided in the window.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PromptRef {
    /// In-memory transcript of this Telegram update.
    Voice(i64),
    /// A tool permission request or an agent question, by the engine's request id.
    Request(String),
    /// An item in "Outgoing", by the id and revision shown.
    Outbox(String, u32),
}

/// What the owner chose for the displayed voice transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoiceChoice {
    /// Submit the displayed transcript to the pinned session.
    Send,
    /// Replace the text by replying to the preview.
    Edit,
    /// Discard this draft.
    Cancel,
}

/// A decision the engine records. Sent to [`crate::EnginePort::decide`] before the press
/// is answered, so a crash after the answer cannot lose it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    /// Answer to a tool permission request.
    Permission {
        /// The engine's request id.
        request_id: String,
        /// The answer.
        choice: PermissionChoice,
    },
    /// One of the options an agent offered with its question.
    Answer {
        /// The engine's request id.
        request_id: String,
        /// Index of the option, as offered.
        option: u8,
    },
    /// A decision on an item in "Outgoing".
    Outbox {
        /// The item.
        outbox_id: String,
        /// The revision shown in this message.
        revision: u32,
        /// The decision.
        choice: OutboxChoice,
    },
}

/// What a button stands for. Stored by the caller under the button's random key; never
/// put into `callback_data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ButtonAction {
    /// An action on a live voice preview. Only ids are persisted.
    Voice {
        /// Update that supplied the voice note.
        voice_id: i64,
        /// Choice printed on the button.
        choice: VoiceChoice,
    },
    /// A decision for the engine.
    Decide {
        /// The decision.
        decision: Decision,
        /// For an outgoing item, its risk as classified when the button was issued.
        risk: Option<Risk>,
    },
    /// Makes a session the target of the owner's next texts.
    PickSession {
        /// The engine's session id.
        session_id: String,
    },
    /// Sends a message the owner forwarded to a session as it is.
    SendForwarded {
        /// Id of the forwarded message in the owner's chat.
        forward_id: i64,
        /// The engine's session id.
        session_id: String,
    },
}

impl ButtonAction {
    /// Allow only the choices displayed for this risk. The engine rechecks the destination.
    pub fn allowed_from_telegram(&self) -> bool {
        match self {
            Self::Decide {
                decision: Decision::Outbox { choice, .. },
                risk,
            } => outbox_choices(risk.unwrap_or(Risk::High)).contains(choice),
            _ => true,
        }
    }

    /// The prompt this button answers, if any.
    pub fn prompt(&self) -> Option<PromptRef> {
        match self {
            Self::Voice { voice_id, .. } => Some(PromptRef::Voice(*voice_id)),
            Self::Decide { decision, .. } => Some(decision.prompt()),
            _ => None,
        }
    }
}

impl Decision {
    /// The prompt the decision answers.
    pub fn prompt(&self) -> PromptRef {
        match self {
            Self::Permission { request_id, .. } | Self::Answer { request_id, .. } => {
                PromptRef::Request(request_id.clone())
            }
            Self::Outbox {
                outbox_id,
                revision,
                ..
            } => PromptRef::Outbox(outbox_id.clone(), *revision),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(risk: Option<Risk>) -> ButtonAction {
        ButtonAction::Decide {
            decision: Decision::Outbox {
                outbox_id: "seven".into(),
                revision: 0,
                choice: OutboxChoice::Send,
            },
            risk,
        }
    }

    #[test]
    fn high_risk_items_cannot_be_sent_from_telegram() {
        assert!(!outbox_choices(Risk::High).contains(&OutboxChoice::Send));
        assert!(outbox_choices(Risk::Low).contains(&OutboxChoice::Send));
        assert!(send(Some(Risk::Low)).allowed_from_telegram());
        assert!(!send(Some(Risk::High)).allowed_from_telegram());
        assert!(!send(None).allowed_from_telegram());
        let reject = ButtonAction::Decide {
            decision: Decision::Outbox {
                outbox_id: "seven".into(),
                revision: 0,
                choice: OutboxChoice::Reject,
            },
            risk: Some(Risk::High),
        };
        assert!(reject.allowed_from_telegram());
    }

    #[test]
    fn actions_round_trip_through_json_for_the_store() {
        let action = ButtonAction::Decide {
            decision: Decision::Permission {
                request_id: "r1".into(),
                choice: PermissionChoice::AllowOnce,
            },
            risk: None,
        };
        let json = serde_json::to_string(&action).unwrap();
        assert_eq!(serde_json::from_str::<ButtonAction>(&json).unwrap(), action);
        assert_eq!(action.prompt(), Some(PromptRef::Request("r1".into())));
    }
}

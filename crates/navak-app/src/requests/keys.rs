//! The keys of a request card as data: which key does what, and where it
//! works. The card reads this table, and the command palette and
//! `docs/KEYS.md` will too, so one edit here changes them all.
//!
//! The choice is the owner's open question (research
//! `2026-12-03-questions-palette-panels.md`, fork 2: "`Enter` on the card
//! when it has focus" against "`Alt+Y`/`Alt+N` from anywhere"). Until it is
//! decided the table holds the research's default: the card never takes
//! focus by itself, and its keys work only while focus is inside it. Focus
//! gets there by [`TO_CARD`] from anywhere in the window, by a click, or by
//! `Tab`. So `Enter` typed into the message field can never answer a card.

/// What a key does on a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CardAction {
    /// Allow this call (a question card confirms its answers instead).
    AllowOnce,
    /// Allow it for this session, when the agent offered a rule.
    AllowSession,
    /// Allow it and remember it as the agent's first suggestion says.
    AllowAlways,
    /// Refuse, with the text written in the card's reason field.
    Deny,
    /// Put focus into the reason field, to write why before refusing.
    WriteReason,
    /// Refuse and stop the turn.
    Cancel,
    /// Leave the card without answering; focus goes back to the field.
    Leave,
    /// Allow, and keep a Navak rule allowing calls like it in this session.
    RememberAllowSession,
    /// Allow, and keep a Navak rule allowing calls like it in this project.
    RememberAllowProject,
    /// Refuse, and keep a Navak rule refusing calls like it in this session.
    RememberDenySession,
    /// Refuse, and keep a Navak rule refusing calls like it in this project.
    RememberDenyProject,
}

impl CardAction {
    /// What a "remember" action keeps; `None` for the others.
    pub fn remember(self) -> Option<crate::requests::answer::RememberChoice> {
        use crate::requests::answer::RememberChoice;
        let (allow, session) = match self {
            Self::RememberAllowSession => (true, true),
            Self::RememberAllowProject => (true, false),
            Self::RememberDenySession => (false, true),
            Self::RememberDenyProject => (false, false),
            _ => return None,
        };
        Some(RememberChoice { allow, session })
    }
}

/// Where a key works.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Focus is on the card itself or one of its buttons.
    Card,
    /// Focus is in the card's reason field.
    ReasonField,
}

/// One row of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEntry {
    /// Keystrokes as GPUI writes them (`ctrl-enter`).
    pub keys: &'static str,
    /// What they do.
    pub action: CardAction,
    /// Where they work.
    pub scope: Scope,
}

/// The key context of a request card.
pub const CARD_CONTEXT: &str = "RequestCard";

/// From anywhere in the window: focus to the card of the open session.
pub const TO_CARD: &str = "f7";

/// Every key of a card.
pub const KEYS: &[KeyEntry] = &[
    KeyEntry {
        keys: "enter",
        action: CardAction::AllowOnce,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "y",
        action: CardAction::AllowOnce,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "s",
        action: CardAction::AllowSession,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "a",
        action: CardAction::AllowAlways,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "n",
        action: CardAction::Deny,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "m",
        action: CardAction::WriteReason,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "x",
        action: CardAction::Cancel,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "escape",
        action: CardAction::Leave,
        scope: Scope::Card,
    },
    // Remembering is never under `Enter` and never the default: a letter of
    // its own, with `Shift` for the project.
    KeyEntry {
        keys: "r",
        action: CardAction::RememberAllowSession,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "shift-r",
        action: CardAction::RememberAllowProject,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "d",
        action: CardAction::RememberDenySession,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "shift-d",
        action: CardAction::RememberDenyProject,
        scope: Scope::Card,
    },
    // Writing a reason means refusing: `Enter` there refuses, never allows.
    KeyEntry {
        keys: "enter",
        action: CardAction::Deny,
        scope: Scope::ReasonField,
    },
    KeyEntry {
        keys: "escape",
        action: CardAction::Leave,
        scope: Scope::ReasonField,
    },
    // The three answers on the card's face, by their place: refuse, allow
    // once (the default, also `Enter`), allow for this session. Digits
    // only while focus is on the card, as every key here.
    KeyEntry {
        keys: "1",
        action: CardAction::Deny,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "2",
        action: CardAction::AllowOnce,
        scope: Scope::Card,
    },
    KeyEntry {
        keys: "3",
        action: CardAction::AllowSession,
        scope: Scope::Card,
    },
];

/// The digit of one of the three answers on the card's face, for the cap on
/// its button.
pub fn digit_for(action: CardAction) -> Option<&'static str> {
    KEYS.iter()
        .find(|entry| {
            entry.action == action
                && entry.scope == Scope::Card
                && entry.keys.len() == 1
                && entry.keys.bytes().all(|b| b.is_ascii_digit())
        })
        .map(|entry| entry.keys)
}

/// What `keys` do on the card with focus at `focus`, or nothing when focus
/// is not on the card at all (`None`: the message field, the feed, the
/// list). The card answers only from its own focus: `Enter` typed anywhere
/// else never reaches a request.
pub fn card_key(keys: &str, focus: Option<Focus>) -> Option<CardAction> {
    key_action(keys, focus?)
}

/// The action of `keys` in `scope`, if the card has one.
pub fn action_for(keys: &str, scope: Scope) -> Option<CardAction> {
    KEYS.iter()
        .find(|entry| entry.keys == keys && entry.scope == scope)
        .map(|entry| entry.action)
}

/// Where focus is inside the card, for [`key_action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// The card itself.
    Card,
    /// The button of this action.
    Button(CardAction),
    /// The reason field.
    ReasonField,
}

/// Keys that press whatever button has focus, as on any button.
const BUTTON_KEYS: [&str; 2] = ["enter", "space"];

/// What `keys` do with focus at `focus`. `Enter` and `Space` on a focused
/// button press that button, never the card's own `Enter`: focus on "Deny"
/// must never allow. Letters keep their meaning anywhere on the card.
pub fn key_action(keys: &str, focus: Focus) -> Option<CardAction> {
    match focus {
        Focus::Button(action) if BUTTON_KEYS.contains(&keys) => Some(action),
        Focus::Card | Focus::Button(_) => action_for(keys, Scope::Card),
        Focus::ReasonField => action_for(keys, Scope::ReasonField),
    }
}

/// The keys of `action` on the card, the first if several, for the hint
/// next to its button.
pub fn keys_for(action: CardAction) -> Option<&'static str> {
    KEYS.iter()
        .find(|entry| entry.action == action && entry.scope == Scope::Card)
        .map(|entry| entry.keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_answers_only_from_the_cards_own_focus() {
        // Focus outside the card (the message field, the feed): no key of
        // the table answers, `Enter` and the digits least of all.
        for entry in KEYS {
            assert_eq!(card_key(entry.keys, None), None, "{}", entry.keys);
        }
        for keys in ["enter", "space", "1", "2", "3", "y"] {
            assert_eq!(card_key(keys, None), None, "{keys} outside the card");
        }
        // On the card: `Enter` and `2` allow once, the default.
        assert_eq!(
            card_key("enter", Some(Focus::Card)),
            Some(CardAction::AllowOnce)
        );
        assert_eq!(
            card_key("2", Some(Focus::Card)),
            Some(CardAction::AllowOnce)
        );
        assert_eq!(card_key("1", Some(Focus::Card)), Some(CardAction::Deny));
        assert_eq!(
            card_key("3", Some(Focus::Card)),
            Some(CardAction::AllowSession)
        );
        // In the reason field digits are text and `Enter` refuses.
        assert_eq!(card_key("2", Some(Focus::ReasonField)), None);
        assert_eq!(
            card_key("enter", Some(Focus::ReasonField)),
            Some(CardAction::Deny)
        );
        // On a focused «Deny», `Enter` refuses.
        assert_eq!(
            card_key("enter", Some(Focus::Button(CardAction::Deny))),
            Some(CardAction::Deny)
        );
    }

    #[test]
    fn the_three_answers_carry_their_digits() {
        assert_eq!(digit_for(CardAction::Deny), Some("1"));
        assert_eq!(digit_for(CardAction::AllowOnce), Some("2"));
        assert_eq!(digit_for(CardAction::AllowSession), Some("3"));
        assert_eq!(digit_for(CardAction::Cancel), None);
        // `Enter` stays the first key of «allow once».
        assert_eq!(keys_for(CardAction::AllowOnce), Some("enter"));
    }
}

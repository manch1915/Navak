//! A lasting answer from the keyboard takes two presses.
//!
//! "Always allow" and the "remember" answers write a rule that outlives the
//! request. One letter typed by a hand that meant the message field must not
//! write one, so on the keyboard such an answer needs the same keys again
//! within [`CONFIRM_WINDOW`]: the first press only marks the button and says
//! what the second would keep. Any other key, focus leaving the card, or
//! another request on it drops the mark. One-off answers (refuse, allow
//! once, allow for this session) stay one press. A click is not typing and
//! needs no second one.

use std::time::{Duration, Instant};

use super::keys::CardAction;

/// How long the first press of a lasting answer waits for the second.
pub const CONFIRM_WINDOW: Duration = Duration::from_secs(3);

/// What a press of a card action comes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// Run it.
    Go,
    /// A lasting answer's first press: marked, waiting for the second.
    Armed,
}

impl CardAction {
    /// Whether the answer writes a rule that outlives the request.
    pub fn is_lasting(self) -> bool {
        matches!(
            self,
            Self::AllowAlways
                | Self::RememberAllowSession
                | Self::RememberAllowProject
                | Self::RememberDenySession
                | Self::RememberDenyProject
        )
    }
}

/// The lasting answer waiting for its second press, if any.
#[derive(Clone, Debug, Default)]
pub struct Confirm {
    armed: Option<(CardAction, String, Instant)>,
}

impl Confirm {
    /// Nothing marked.
    pub fn new() -> Self {
        Self::default()
    }

    /// `keys` pressed for `action` at `now`.
    pub fn press(&mut self, action: CardAction, keys: &str, now: Instant) -> Press {
        if !action.is_lasting() {
            self.armed = None;
            return Press::Go;
        }
        let second = self.armed.as_ref().is_some_and(|(armed, armed_keys, at)| {
            *armed == action
                && armed_keys == keys
                && now.saturating_duration_since(*at) <= CONFIRM_WINDOW
        });
        if second {
            self.armed = None;
            Press::Go
        } else {
            self.armed = Some((action, keys.to_owned(), now));
            Press::Armed
        }
    }

    /// Drops the mark: focus left the card, another request came, a key
    /// that is no answer was pressed.
    pub fn reset(&mut self) {
        self.armed = None;
    }

    /// The marked answer at `now`, while its second press may still come.
    pub fn armed(&self, now: Instant) -> Option<CardAction> {
        self.armed
            .as_ref()
            .filter(|(_, _, at)| now.saturating_duration_since(*at) <= CONFIRM_WINDOW)
            .map(|(action, _, _)| *action)
    }

    /// When the mark runs out, while one is set.
    pub fn expires_at(&self) -> Option<Instant> {
        self.armed.as_ref().map(|(_, _, at)| *at + CONFIRM_WINDOW)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lasting_answer_runs_on_the_second_press_of_the_same_keys() {
        let start = Instant::now();
        let mut confirm = Confirm::new();
        assert_eq!(
            confirm.press(CardAction::AllowAlways, "a", start),
            Press::Armed
        );
        assert_eq!(
            confirm.armed(start + Duration::from_secs(1)),
            Some(CardAction::AllowAlways)
        );
        assert_eq!(
            confirm.press(CardAction::AllowAlways, "a", start + Duration::from_secs(1)),
            Press::Go
        );
        // Spent: a third press starts over.
        assert_eq!(
            confirm.press(CardAction::AllowAlways, "a", start + Duration::from_secs(1)),
            Press::Armed
        );
    }

    #[test]
    fn the_mark_runs_out_and_other_keys_drop_it() {
        let start = Instant::now();
        let mut confirm = Confirm::new();
        confirm.press(CardAction::RememberAllowProject, "shift-r", start);
        // Too late: the second press only marks again.
        let late = start + CONFIRM_WINDOW + Duration::from_millis(1);
        assert_eq!(confirm.armed(late), None);
        assert_eq!(
            confirm.press(CardAction::RememberAllowProject, "shift-r", late),
            Press::Armed
        );
        // Another lasting answer does not complete this one.
        assert_eq!(
            confirm.press(CardAction::RememberAllowSession, "r", late),
            Press::Armed
        );
        assert_eq!(
            confirm.press(CardAction::RememberAllowProject, "shift-r", late),
            Press::Armed
        );
        // A one-off answer runs at once and drops the mark.
        assert_eq!(confirm.press(CardAction::Deny, "1", late), Press::Go);
        assert_eq!(confirm.armed(late), None);
        // `Enter` on a focused «always» button after an `a`: other keys.
        confirm.press(CardAction::AllowAlways, "a", late);
        assert_eq!(
            confirm.press(CardAction::AllowAlways, "enter", late),
            Press::Armed
        );
        confirm.reset();
        assert_eq!(confirm.armed(late), None);
    }

    #[test]
    fn only_rules_that_outlive_the_request_are_lasting() {
        for action in [
            CardAction::AllowAlways,
            CardAction::RememberAllowSession,
            CardAction::RememberAllowProject,
            CardAction::RememberDenySession,
            CardAction::RememberDenyProject,
        ] {
            assert!(action.is_lasting(), "{action:?}");
        }
        for action in [
            CardAction::AllowOnce,
            CardAction::AllowSession,
            CardAction::Deny,
            CardAction::Cancel,
            CardAction::WriteReason,
            CardAction::Leave,
        ] {
            assert!(!action.is_lasting(), "{action:?}");
        }
    }
}

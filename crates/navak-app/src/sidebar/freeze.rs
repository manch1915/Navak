//! When the session list may reorder itself.
//!
//! Rows never slide away from under the pointer or the keyboard: while the
//! pointer is over the panel, or focus is in it and the window is in front,
//! the order is frozen ([`SessionList::set_frozen`]). A row being renamed
//! holds the order too, in front or not: its field must not slide away
//! while the user types into it. Releasing waits a
//! moment, so a pointer that grazes the edge of the panel does not make the
//! list jump twice. Pure logic: the view turns [`FreezeStep`]s into timers.
//!
//! [`SessionList::set_frozen`]: crate::sessions::SessionList::set_frozen

use std::time::Duration;

/// How long the order stays frozen after the pointer left and focus went.
/// Long enough to cross the panel's edge by accident and come back, short
/// enough that the list is current by the time the eye returns to it.
pub const RELEASE_DELAY: Duration = Duration::from_millis(1500);

/// Identifies one scheduled release; a newer freeze or release makes older
/// ones void, so a timer that fires late changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseToken(u64);

/// What the view has to do after an input changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreezeStep {
    /// Freeze the order now; any scheduled release is void.
    Freeze,
    /// Call [`FreezeGate::release`] with `token` after `delay`.
    ReleaseAfter {
        /// The release to confirm.
        token: ReleaseToken,
        /// How long to wait.
        delay: Duration,
    },
    /// Nothing changes.
    Nothing,
}

/// The freeze state of one panel.
#[derive(Debug, Default)]
pub struct FreezeGate {
    hovered: bool,
    focused: bool,
    window_active: bool,
    editing: bool,
    frozen: bool,
    /// The release waiting for its timer, if any.
    pending: Option<ReleaseToken>,
    issued: u64,
}

impl FreezeGate {
    /// A gate for a window that is in front or not.
    pub fn new(window_active: bool) -> Self {
        Self {
            window_active,
            ..Self::default()
        }
    }

    /// Whether the order is frozen now.
    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    /// The pointer entered or left the panel.
    pub fn set_hovered(&mut self, hovered: bool) -> FreezeStep {
        self.hovered = hovered;
        self.step()
    }

    /// Focus entered or left the panel.
    pub fn set_focused(&mut self, focused: bool) -> FreezeStep {
        self.focused = focused;
        self.step()
    }

    /// The window came to the front or went behind another one. Focus in a
    /// window nobody looks at holds nothing.
    pub fn set_window_active(&mut self, active: bool) -> FreezeStep {
        self.window_active = active;
        self.step()
    }

    /// A row's title field opened or closed.
    pub fn set_editing(&mut self, editing: bool) -> FreezeStep {
        self.editing = editing;
        self.step()
    }

    /// A release timer fired. Returns whether to unfreeze now; `false` when
    /// the panel was entered again meanwhile.
    pub fn release(&mut self, token: ReleaseToken) -> bool {
        if self.pending != Some(token) {
            return false;
        }
        self.pending = None;
        self.frozen = false;
        true
    }

    /// The user asked for the current order (Esc): unfreeze at once, even
    /// under the pointer, until the pointer or focus enters again. Returns
    /// whether the order was frozen.
    pub fn release_now(&mut self) -> bool {
        if self.editing {
            return false;
        }
        self.pending = None;
        std::mem::take(&mut self.frozen)
    }

    fn holds(&self) -> bool {
        self.editing || self.hovered || (self.focused && self.window_active)
    }

    fn step(&mut self) -> FreezeStep {
        if self.holds() {
            self.pending = None;
            if self.frozen {
                return FreezeStep::Nothing;
            }
            self.frozen = true;
            return FreezeStep::Freeze;
        }
        if !self.frozen || self.pending.is_some() {
            return FreezeStep::Nothing;
        }
        self.issued += 1;
        let token = ReleaseToken(self.issued);
        self.pending = Some(token);
        FreezeStep::ReleaseAfter {
            token,
            delay: RELEASE_DELAY,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release_token(step: FreezeStep) -> ReleaseToken {
        match step {
            FreezeStep::ReleaseAfter { token, delay } => {
                assert_eq!(delay, RELEASE_DELAY);
                token
            }
            other => panic!("expected a scheduled release, got {other:?}"),
        }
    }

    #[test]
    fn the_pointer_freezes_at_once_and_releases_after_the_delay() {
        let mut gate = FreezeGate::new(true);
        assert_eq!(gate.set_hovered(true), FreezeStep::Freeze);
        assert!(gate.is_frozen());
        let token = release_token(gate.set_hovered(false));
        assert!(gate.is_frozen(), "still frozen until the timer fires");
        assert!(gate.release(token));
        assert!(!gate.is_frozen());
    }

    #[test]
    fn coming_back_before_the_timer_keeps_the_order_frozen() {
        let mut gate = FreezeGate::new(true);
        gate.set_hovered(true);
        let token = release_token(gate.set_hovered(false));
        assert_eq!(gate.set_hovered(true), FreezeStep::Nothing);
        assert!(!gate.release(token), "a stale timer changes nothing");
        assert!(gate.is_frozen());
        // Leaving again schedules a fresh release; the old token stays void.
        let fresh = release_token(gate.set_hovered(false));
        assert_ne!(fresh, token);
        assert!(!gate.release(token));
        assert!(gate.release(fresh));
    }

    #[test]
    fn focus_holds_the_order_only_while_the_window_is_in_front() {
        let mut gate = FreezeGate::new(true);
        assert_eq!(gate.set_focused(true), FreezeStep::Freeze);
        let token = release_token(gate.set_window_active(false));
        assert!(gate.release(token));
        // Focus is still in the panel, but the window is behind: no freeze.
        assert!(!gate.is_frozen());
        assert_eq!(gate.set_window_active(true), FreezeStep::Freeze);
    }

    #[test]
    fn the_pointer_holds_even_an_inactive_window() {
        let mut gate = FreezeGate::new(false);
        assert_eq!(gate.set_focused(true), FreezeStep::Nothing);
        assert_eq!(gate.set_hovered(true), FreezeStep::Freeze);
    }

    #[test]
    fn leaving_one_hold_while_the_other_remains_keeps_the_freeze() {
        let mut gate = FreezeGate::new(true);
        gate.set_hovered(true);
        gate.set_focused(true);
        assert_eq!(gate.set_hovered(false), FreezeStep::Nothing);
        assert!(gate.is_frozen());
        release_token(gate.set_focused(false));
    }

    #[test]
    fn renaming_holds_the_order_even_behind_another_window() {
        let mut gate = FreezeGate::new(true);
        assert_eq!(gate.set_editing(true), FreezeStep::Freeze);
        assert_eq!(gate.set_window_active(false), FreezeStep::Nothing);
        assert!(
            !gate.release_now(),
            "Esc of the list does not move the field"
        );
        assert!(gate.is_frozen());
        let token = release_token(gate.set_editing(false));
        assert!(gate.release(token));
    }

    #[test]
    fn escape_releases_at_once_and_entering_freezes_again() {
        let mut gate = FreezeGate::new(true);
        gate.set_hovered(true);
        assert!(gate.release_now());
        assert!(!gate.is_frozen());
        assert!(!gate.release_now(), "nothing left to release");
        assert_eq!(gate.set_focused(true), FreezeStep::Freeze);
    }
}

//! Sticking to the bottom of the feed and keeping the reading position, as
//! an explicit state machine of pure functions.
//!
//! What users of similar clients complain about decides the rules
//! (`docs/research/2026-12-03-chat-feed.md`, section 3):
//! - the feed must not pull the view down while the user reads above
//!   (claude-code #99736): new entries only raise a counter on the
//!   «to latest» button;
//! - nothing above the view may move what the user reads: a page of
//!   history added on top, a card collapsing, a block growing above
//!   (codex #55025, claude-code #108707): the view goes back to the anchor,
//!   which is an entry and an offset inside it, never a pixel offset of the
//!   whole list;
//! - opening a session shows its end, whatever pages load later
//!   (codex #35431);
//! - only the user's own scrolling lets go of the bottom: a scroll the view
//!   makes itself (restoring the anchor, jumping to the end) never counts
//!   as the user's.

use super::entry::EntryId;

/// What the user reads: an entry and how far its top is above the top of
/// the view, in logical pixels.
///
/// The offset is inside one entry, so it stays right when entries above are
/// added or change height. When the entry itself disappears (a reload
/// renamed an entry without an id), `fallback` names the nearest entry below
/// with an id of its own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    /// The entry at the top of the view.
    pub entry: EntryId,
    /// Pixels of that entry scrolled above the view's top.
    pub offset: f32,
    /// Where to go when `entry` is gone, at offset zero.
    pub fallback: Option<EntryId>,
}

/// Where the view stands.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Follow {
    /// At the bottom, following new entries.
    #[default]
    Following,
    /// The user scrolled away from the bottom and reads.
    Reading {
        /// What the user reads.
        anchor: Anchor,
        /// Entries added below since the user left the bottom.
        unseen: usize,
    },
    /// On the way to the bottom after «to latest»: until the view reports it
    /// arrived, scrolling the view makes itself is not the user leaving.
    Jumping,
}

/// What happened, as the view reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FollowInput {
    /// A session was opened: show its end.
    Opened,
    /// The user scrolled: wheel, keys, scrollbar or touch. `anchor` is what
    /// is now at the top of the view.
    UserScrolled {
        /// The view reached the bottom.
        at_end: bool,
        /// The entry at the top of the view.
        anchor: Anchor,
    },
    /// The view scrolled by itself (restoring an anchor, jumping).
    Scrolled {
        /// The view is at the bottom now.
        at_end: bool,
    },
    /// The user asked for the latest entry (button, `End`, command).
    JumpToLatest,
    /// Entries were added below.
    Appended {
        /// How many.
        count: usize,
    },
    /// The last entry grew (a streaming block).
    TailGrew,
    /// A page of history was added on top.
    Prepended,
    /// An entry above the view changed height (collapsed, expanded, grew).
    ResizedAbove,
}

/// What the view must do with its scroll position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scroll {
    /// Leave it.
    Stay,
    /// Go to the bottom.
    ToEnd,
    /// Put the anchor's entry back at its offset.
    ToAnchor(Anchor),
}

/// The answer to one input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FollowOutput {
    /// What to do with the scroll position.
    pub scroll: Scroll,
    /// Show the «to latest» button, with the number of unseen entries.
    pub jump_button: Option<usize>,
}

impl Follow {
    /// The «to latest» button for this state.
    pub fn jump_button(&self) -> Option<usize> {
        match self {
            Self::Reading { unseen, .. } => Some(*unseen),
            Self::Following | Self::Jumping => None,
        }
    }
}

/// The next state and what to do, for one input.
pub fn transition(state: Follow, input: FollowInput) -> (Follow, FollowOutput) {
    use FollowInput as In;
    let (next, scroll) = match (state, input) {
        (_, In::Opened | In::JumpToLatest) => (
            if matches!(input, In::Opened) {
                Follow::Following
            } else {
                Follow::Jumping
            },
            Scroll::ToEnd,
        ),
        (_, In::UserScrolled { at_end: true, .. }) => (Follow::Following, Scroll::Stay),
        (Follow::Reading { unseen, .. }, In::UserScrolled { anchor, .. }) => {
            (Follow::Reading { anchor, unseen }, Scroll::Stay)
        }
        (_, In::UserScrolled { anchor, .. }) => {
            (Follow::Reading { anchor, unseen: 0 }, Scroll::Stay)
        }
        (Follow::Jumping, In::Scrolled { at_end: true }) => (Follow::Following, Scroll::Stay),
        (state, In::Scrolled { .. }) => (state, Scroll::Stay),
        (Follow::Reading { anchor, unseen }, In::Appended { count }) => (
            Follow::Reading {
                anchor,
                unseen: unseen.saturating_add(count),
            },
            Scroll::Stay,
        ),
        (state @ Follow::Reading { .. }, In::TailGrew) => (state, Scroll::Stay),
        (state @ Follow::Reading { anchor, .. }, In::Prepended | In::ResizedAbove) => {
            (state, Scroll::ToAnchor(anchor))
        }
        (state, In::Appended { .. } | In::TailGrew | In::Prepended | In::ResizedAbove) => {
            (state, Scroll::ToEnd)
        }
    };
    let output = FollowOutput {
        scroll,
        jump_button: next.jump_button(),
    };
    (next, output)
}

/// Runs inputs one after another; the scroll of the last input that moves
/// the view wins, because the view applies one scroll per frame.
pub fn run(state: Follow, inputs: impl IntoIterator<Item = FollowInput>) -> (Follow, FollowOutput) {
    let mut state = state;
    let mut scroll = Scroll::Stay;
    for input in inputs {
        let (next, out) = transition(state, input);
        state = next;
        if out.scroll != Scroll::Stay {
            scroll = out.scroll;
        }
    }
    let output = FollowOutput {
        scroll,
        jump_button: state.jump_button(),
    };
    (state, output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anchor(entry: u32, offset: f32) -> Anchor {
        Anchor {
            entry: EntryId(entry),
            offset,
            fallback: None,
        }
    }

    fn reading(entry: u32) -> FollowInput {
        FollowInput::UserScrolled {
            at_end: false,
            anchor: anchor(entry, 12.0),
        }
    }

    /// claude-code #99736: the feed pulled the view down while the user read.
    #[test]
    fn new_entries_while_reading_above_never_move_the_view() {
        let (state, _) = transition(Follow::Following, reading(40));
        let (state, out) = run(
            state,
            [
                FollowInput::TailGrew,
                FollowInput::Appended { count: 2 },
                FollowInput::TailGrew,
                FollowInput::Appended { count: 1 },
            ],
        );
        assert_eq!(out.scroll, Scroll::Stay);
        assert_eq!(out.jump_button, Some(3));
        assert!(matches!(state, Follow::Reading { unseen: 3, .. }));
    }

    /// codex #55025: the view jumped when a block above collapsed at the end
    /// of a turn.
    #[test]
    fn a_change_above_while_reading_returns_to_the_anchor() {
        let (state, _) = transition(Follow::Following, reading(40));
        let (_, out) = transition(state, FollowInput::ResizedAbove);
        assert_eq!(out.scroll, Scroll::ToAnchor(anchor(40, 12.0)));
    }

    /// Loading history on top while reading keeps the same entry in view.
    #[test]
    fn a_page_on_top_while_reading_returns_to_the_anchor() {
        let (state, _) = transition(Follow::Following, reading(7));
        let (state, out) = transition(state, FollowInput::Prepended);
        assert_eq!(out.scroll, Scroll::ToAnchor(anchor(7, 12.0)));
        assert!(matches!(state, Follow::Reading { .. }));
    }

    /// codex #35431: after history loads, an opened session still shows its
    /// latest entry, not an old one.
    #[test]
    fn opening_then_loading_history_stays_at_the_end() {
        let (state, out) = transition(
            Follow::Reading {
                anchor: anchor(3, 0.0),
                unseen: 5,
            },
            FollowInput::Opened,
        );
        assert_eq!(out.scroll, Scroll::ToEnd);
        let (state, out) = transition(state, FollowInput::Prepended);
        assert_eq!(state, Follow::Following);
        assert_eq!(out.scroll, Scroll::ToEnd);
        assert_eq!(out.jump_button, None);
    }

    #[test]
    fn following_keeps_up_with_everything_below() {
        for input in [
            FollowInput::Appended { count: 1 },
            FollowInput::TailGrew,
            FollowInput::ResizedAbove,
        ] {
            let (state, out) = transition(Follow::Following, input);
            assert_eq!(
                (state, out.scroll),
                (Follow::Following, Scroll::ToEnd),
                "{input:?}"
            );
        }
    }

    #[test]
    fn the_views_own_scroll_never_lets_go_of_the_bottom() {
        let (state, out) = transition(Follow::Following, FollowInput::Scrolled { at_end: false });
        assert_eq!((state, out.scroll), (Follow::Following, Scroll::Stay));
        // Restoring an anchor does not move it either.
        let (state, _) = transition(Follow::Following, reading(9));
        let (state, _) = transition(state, FollowInput::Scrolled { at_end: false });
        assert!(matches!(state, Follow::Reading { anchor: a, .. } if a == anchor(9, 12.0)));
    }

    #[test]
    fn jump_to_latest_follows_again_once_the_view_arrives() {
        let (state, _) = transition(Follow::Following, reading(2));
        let (state, out) = transition(state, FollowInput::JumpToLatest);
        assert_eq!(
            (state, out.scroll, out.jump_button),
            (Follow::Jumping, Scroll::ToEnd, None)
        );
        // The way down passes through positions above the end: still jumping.
        let (state, _) = transition(state, FollowInput::Scrolled { at_end: false });
        assert_eq!(state, Follow::Jumping);
        // New entries on the way keep it going.
        let (state, out) = transition(state, FollowInput::Appended { count: 1 });
        assert_eq!((state, out.scroll), (Follow::Jumping, Scroll::ToEnd));
        let (state, _) = transition(state, FollowInput::Scrolled { at_end: true });
        assert_eq!(state, Follow::Following);
    }

    #[test]
    fn the_user_can_take_over_during_a_jump() {
        let (state, _) = transition(Follow::Jumping, reading(5));
        assert!(matches!(state, Follow::Reading { unseen: 0, .. }));
    }

    #[test]
    fn scrolling_to_the_bottom_by_hand_follows_again() {
        let (state, _) = transition(Follow::Following, reading(5));
        let (state, _) = transition(state, FollowInput::Appended { count: 4 });
        let (state, out) = transition(
            state,
            FollowInput::UserScrolled {
                at_end: true,
                anchor: anchor(9, 0.0),
            },
        );
        assert_eq!((state, out.jump_button), (Follow::Following, None));
    }

    #[test]
    fn reading_further_keeps_the_unseen_count() {
        let (state, _) = transition(Follow::Following, reading(5));
        let (state, _) = transition(state, FollowInput::Appended { count: 2 });
        let (state, out) = transition(state, reading(6));
        assert_eq!(out.jump_button, Some(2));
        assert!(matches!(state, Follow::Reading { anchor: a, .. } if a.entry == EntryId(6)));
    }
}

//! Keeping the follow automaton ([`Follow`]) in step with GPUI's list.
//!
//! The list itself follows its tail while it is at the bottom and stops on
//! the wheel, a drag of the scroll bar or a key; it starts again when the
//! view comes back to the bottom. Each frame the view reads that state and
//! the row at the top of the view, and this turns them into the automaton's
//! inputs. Only the list's own state counts as the user's doing: the view's
//! scrolls (back to an anchor, to the end) are told as such.

use crate::feed::{Anchor, Feed, Follow, FollowInput};

/// The reading position for the list's top row `item_ix`, `offset` pixels
/// of it above the view. The index is the list's, which still has the rows
/// of the last frame when the model changed since (a page on top, a
/// reload), so it is read against those rows ([`Feed::shown_anchor_at`]).
pub fn top_anchor(feed: &Feed, item_ix: usize, offset: f32) -> Option<Anchor> {
    feed.shown_anchor_at(item_ix, offset)
}

/// The inputs for what the list did since the last frame: `following`
/// whether it follows its tail now, `top` the row at the top of the view.
pub fn inputs(follow: Follow, following: bool, top: Option<Anchor>) -> Vec<FollowInput> {
    match (follow, top) {
        (Follow::Jumping, _) if following => vec![FollowInput::Scrolled { at_end: true }],
        (Follow::Reading { .. }, Some(anchor)) if following => vec![FollowInput::UserScrolled {
            at_end: true,
            anchor,
        }],
        (Follow::Following, Some(anchor)) if !following => vec![FollowInput::UserScrolled {
            at_end: false,
            anchor,
        }],
        (Follow::Reading { anchor: held, .. }, Some(anchor)) if held != anchor => {
            vec![FollowInput::UserScrolled {
                at_end: false,
                anchor,
            }]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::tests::{answer, live, opened, text_delta, user};
    use crate::feed::{EntryId, Scroll, run, transition};

    fn top(entry: u32, offset: f32) -> Option<Anchor> {
        Some(Anchor {
            entry: EntryId(entry),
            offset,
            fallback: None,
        })
    }

    /// The «to latest» button: appears when the user scrolls away, counts
    /// what comes below, takes the view back and goes once it is there.
    #[test]
    fn the_to_latest_button_counts_and_brings_the_view_back() {
        let mut follow = Follow::Following;
        // The wheel: the list stops following.
        let (next, out) = run(follow, inputs(follow, false, top(3, 10.)));
        follow = next;
        assert_eq!(out.jump_button, Some(0));
        assert_eq!(out.scroll, Scroll::Stay);
        // Two rows come below; the view stays.
        let (next, out) = run(follow, [FollowInput::Appended { count: 2 }]);
        follow = next;
        assert_eq!((out.jump_button, out.scroll), (Some(2), Scroll::Stay));
        // The button.
        let (next, out) = transition(follow, FollowInput::JumpToLatest);
        follow = next;
        assert_eq!((out.jump_button, out.scroll), (None, Scroll::ToEnd));
        // On the way down the list does not follow yet: nothing changes.
        assert!(inputs(follow, false, top(5, 0.)).is_empty());
        // It arrived and follows: following again.
        let (next, _) = run(follow, inputs(follow, true, top(9, 0.)));
        assert_eq!(next, Follow::Following);
    }

    #[test]
    fn scrolling_back_to_the_bottom_by_hand_follows_again() {
        let reading = Follow::Reading {
            anchor: Anchor {
                entry: EntryId(3),
                offset: 0.,
                fallback: None,
            },
            unseen: 4,
        };
        let (next, out) = run(reading, inputs(reading, true, top(9, 0.)));
        assert_eq!((next, out.jump_button), (Follow::Following, None));
        // Reading further moves the anchor and keeps the count.
        let (next, out) = run(reading, inputs(reading, false, top(4, 7.)));
        assert!(
            matches!(next, Follow::Reading { anchor, unseen: 4 } if anchor.entry == EntryId(4))
        );
        assert_eq!(out.scroll, Scroll::Stay);
    }

    /// A page of history on top while reading: the same row stays at the
    /// top, wherever it moved in the list.
    #[test]
    fn a_page_on_top_keeps_the_row_being_read() {
        use crate::feed::tests::page;
        let mut feed = crate::feed::Feed::new();
        feed.open(page(
            vec![user("u2", "two"), answer("a2", "second")],
            Some("b1"),
            Some(0),
        ));
        let _ = feed.take_changes();
        let anchor = feed.anchor_at(1, 12.).unwrap_or(Anchor {
            entry: EntryId(u32::MAX),
            offset: 0.,
            fallback: None,
        });
        let follow = Follow::Reading { anchor, unseen: 0 };
        assert!(feed.begin_older().is_some());
        feed.prepend(page(
            vec![user("u1", "one"), answer("a1", "first")],
            None,
            None,
        ));
        let changes = feed.take_changes();
        let first = feed.locate(&anchor).map(|(index, _)| index);
        let (_, out) = run(follow, changes.follow_inputs(feed.len(), first));
        assert_eq!(out.scroll, Scroll::ToAnchor(anchor));
        assert_eq!(
            feed.locate(&anchor),
            Some((3, 12.)),
            "two rows above it now"
        );
    }

    /// A page arrives on top before the frame that applies it: the list
    /// still has the old rows, so its top index names a row of the old
    /// list, not of the model.
    #[test]
    fn the_top_row_is_read_against_the_rows_the_list_has() {
        use crate::feed::tests::page;
        let mut feed = crate::feed::Feed::new();
        feed.open(page(
            vec![user("u2", "two"), answer("a2", "second")],
            Some("b1"),
            Some(0),
        ));
        let _ = feed.take_changes();
        let reading = feed.id_at(1);
        assert!(feed.begin_older().is_some());
        feed.prepend(page(
            vec![user("u1", "one"), answer("a1", "first")],
            None,
            None,
        ));
        // The list's top row is still 1 (`a2`), 12 px of it above the view.
        let anchor = top_anchor(&feed, 1, 12.);
        assert_eq!(anchor.map(|a| a.entry), reading, "the same row");
        assert_eq!(anchor.map(|a| a.offset), Some(12.));
    }

    #[test]
    fn a_stream_at_the_bottom_keeps_following() {
        let mut feed = opened(vec![user("u1", "go")]);
        let _ = feed.take_changes();
        live(&mut feed, [text_delta("a")]);
        let changes = feed.take_changes();
        let (next, out) = run(Follow::Following, changes.follow_inputs(feed.len(), None));
        assert_eq!((next, out.scroll), (Follow::Following, Scroll::ToEnd));
        live(&mut feed, [text_delta("b")]);
        let changes = feed.take_changes();
        let (_, out) = run(next, changes.follow_inputs(feed.len(), None));
        assert_eq!(out.scroll, Scroll::ToEnd, "the tail grew");
    }
}

//! How the feed's selection follows the keyboard, the mouse and reloads,
//! apart from the view so it can be checked without a window.

use super::copy::{END, FeedPoint, FeedSelection};
use super::session::Reloaded;
use crate::feed::{EntryId, Feed};

/// `Shift+Up` / `Shift+Down`: the selection grown by a row, and the row the
/// keyboard cursor goes to. A selection made by the mouse or a `Shift`
/// click grows from its own end, whatever row the cursor was on; without
/// one, the selection starts at the cursor, or at `top`, the first row in
/// view.
pub fn extend(
    feed: &Feed,
    selection: Option<FeedSelection>,
    cursor: Option<EntryId>,
    top: usize,
    down: bool,
) -> Option<(FeedSelection, EntryId)> {
    let last = feed.len().checked_sub(1)?;
    let step = |row: usize| {
        if down {
            (row + 1).min(last)
        } else {
            row.saturating_sub(1)
        }
    };
    if let Some(FeedSelection::Range { anchor, head }) = selection
        && let (Some(a), Some(h)) = (
            feed.index_of(anchor.point().entry),
            feed.index_of(head.point().entry),
        )
    {
        let next = step(h);
        let head = feed.id_at(next)?;
        // On the same side of the anchor the anchor keeps its character;
        // crossing over it, whole rows, as a selection of rows is.
        let grown = if (next >= a) == (h >= a) {
            FeedSelection::between(
                feed,
                anchor.point(),
                FeedPoint {
                    entry: head,
                    offset: if next >= a { END } else { 0 },
                },
            )
        } else {
            FeedSelection::rows(feed, anchor.point().entry, head)
        };
        return Some((grown?, head));
    }
    let top = top.min(last);
    let anchor = selection
        .and_then(|selection| selection.anchor())
        .or(cursor)
        .or_else(|| feed.id_at(top))?;
    let next = match cursor.and_then(|id| feed.index_of(id)) {
        Some(row) => step(row),
        None => top,
    };
    let head = feed.id_at(next)?;
    Some((FeedSelection::rows(feed, anchor, head)?, head))
}

/// Frames a released drag keeps reading the window's own selection: the
/// paint after the last move may come after the release.
const SETTLE_FRAMES: u8 = 2;

/// A mouse drag across rows, while the button is down and for a moment
/// after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Drag {
    anchor: EntryId,
    /// Where the drag started inside the anchor's text, once the window's
    /// selection said it: kept when the anchor's text state is dropped
    /// after it scrolled away.
    anchor_offset: Option<usize>,
    head: Option<EntryId>,
    released: bool,
    settle_frames: u8,
}

impl Drag {
    /// The button went down on row `anchor`.
    pub fn new(anchor: EntryId) -> Self {
        Self {
            anchor,
            anchor_offset: None,
            head: None,
            released: false,
            settle_frames: SETTLE_FRAMES,
        }
    }

    /// The row the drag started in.
    pub fn anchor(&self) -> EntryId {
        self.anchor
    }

    /// The pointer is over row `entry`.
    pub fn over(&mut self, entry: EntryId) {
        self.head = Some(entry);
    }

    /// The button went up.
    pub fn release(&mut self) {
        self.released = true;
    }

    /// Whether the button went up.
    pub fn released(&self) -> bool {
        self.released
    }

    /// Whether the drag is over: the button went up and the ends settled.
    pub fn finished(&self) -> bool {
        self.released && self.settle_frames == 0
    }

    /// The selection across rows; `native` gives where the window's own
    /// selection starts (`true`) or ends inside a row, where it knows.
    /// `None` inside the anchor's own row, where the window's selection
    /// works alone.
    pub fn selection(
        &mut self,
        feed: &Feed,
        native: impl Fn(EntryId, bool) -> Option<usize>,
    ) -> Option<FeedSelection> {
        let (anchor, entry) = (self.anchor, self.head?);
        if anchor == entry {
            return None;
        }
        let (a, h) = (feed.index_of(anchor)?, feed.index_of(entry)?);
        let downwards = a <= h;
        // Going down the anchor's point starts the window's selection in
        // its row, going up it ends it; the head's the other way round.
        if let Some(offset) = native(anchor, downwards) {
            self.anchor_offset = Some(offset);
        }
        let anchor_offset = self
            .anchor_offset
            .unwrap_or(if downwards { 0 } else { END });
        let head_offset = native(entry, !downwards).unwrap_or(if downwards { END } else { 0 });
        FeedSelection::between(
            feed,
            FeedPoint {
                entry: anchor,
                offset: anchor_offset,
            },
            FeedPoint {
                entry,
                offset: head_offset,
            },
        )
    }

    /// Once a frame: the selection again from what the window's own
    /// selection says after the last paint. A move reads it before the
    /// paint that follows it, so the end a move took can be a frame old;
    /// after the release this runs for [`SETTLE_FRAMES`] frames more.
    pub fn settle(
        &mut self,
        feed: &Feed,
        native: impl Fn(EntryId, bool) -> Option<usize>,
    ) -> Option<FeedSelection> {
        if self.released {
            self.settle_frames = self.settle_frames.saturating_sub(1);
        }
        self.selection(feed, native)
    }
}

/// The selection after the rows changed and, maybe, a reload. A reload
/// that joined nothing replaced every row: the rows selected are gone, and
/// an end moved to whatever row now has its place would select text the
/// user never chose, so the selection goes ("everything" too).
pub fn follow(selection: &mut Option<FeedSelection>, feed: &Feed, reloaded: Option<Reloaded>) {
    if reloaded == Some(Reloaded::Replaced) {
        *selection = None;
    } else if let Some(selection) = selection {
        selection.refresh(feed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::tests::{answer, opened, user};
    use crate::feed_view::copy::selected_text;
    use crate::i18n::{FeedStrings, Language};

    fn s() -> &'static FeedStrings {
        &Language::English.strings().feed
    }

    /// Eight rows: a question and an answer, four times.
    fn sample() -> Feed {
        opened(vec![
            user("u0", "q0"),
            answer("a0", "zero answer"),
            user("u1", "q1"),
            answer("a1", "one answer"),
            user("u2", "q2"),
            answer("a2", "two answer"),
            user("u3", "q3"),
            answer("a3", "three answer"),
        ])
    }

    fn id(feed: &Feed, row: usize) -> EntryId {
        feed.id_at(row)
            .unwrap_or_else(|| panic!("row {row} exists"))
    }

    fn rows_of(feed: &Feed, selection: &FeedSelection) -> Option<(usize, usize)> {
        let FeedSelection::Range { anchor, head } = selection else {
            return None;
        };
        Some((
            feed.index_of(anchor.point().entry)?,
            feed.index_of(head.point().entry)?,
        ))
    }

    #[test]
    fn shift_down_after_a_mouse_selection_grows_it_from_its_end() {
        let feed = sample();
        // The mouse selected rows 2 to 5; the keyboard cursor stayed on 0.
        let mouse = FeedSelection::between(
            &feed,
            FeedPoint {
                entry: id(&feed, 2),
                offset: 1,
            },
            FeedPoint {
                entry: id(&feed, 5),
                offset: 3,
            },
        );
        let grown = extend(&feed, mouse, Some(id(&feed, 0)), 0, true);
        let Some((selection, cursor)) = grown else {
            panic!("a selection");
        };
        assert_eq!(
            rows_of(&feed, &selection),
            Some((2, 6)),
            "Shift+Down grew from the old keyboard cursor, not from the selection's end"
        );
        assert_eq!(cursor, id(&feed, 6), "the cursor goes with the head");
        // Its start stays where the mouse put it.
        assert!(selected_text(&feed, &selection, s()).starts_with("1\n\n"));
        // Without a cursor at all, from the first row in view: the same.
        let grown = extend(&feed, mouse, None, 7, true).map(|(s, _)| rows_of(&feed, &s));
        assert_eq!(grown, Some(Some((2, 6))));
    }

    #[test]
    fn shift_up_after_a_reverse_mouse_selection_grows_it_upwards() {
        let feed = sample();
        // Dragged from row 5 up to row 3.
        let mouse = FeedSelection::rows(&feed, id(&feed, 5), id(&feed, 3));
        let grown = extend(&feed, mouse, Some(id(&feed, 7)), 0, false);
        let grown = grown.map(|(selection, cursor)| (rows_of(&feed, &selection), cursor));
        assert_eq!(
            grown,
            Some((Some((5, 2)), id(&feed, 2))),
            "Shift+Up grew from the old keyboard cursor"
        );
    }

    #[test]
    fn shift_down_after_a_shift_click_grows_from_the_clicked_row() {
        let feed = sample();
        let clicked = FeedSelection::rows(&feed, id(&feed, 1), id(&feed, 4));
        let grown = extend(&feed, clicked, Some(id(&feed, 1)), 0, true);
        assert_eq!(
            grown.map(|(selection, _)| rows_of(&feed, &selection)),
            Some(Some((1, 5)))
        );
    }

    #[test]
    fn without_a_selection_the_keyboard_starts_at_the_cursor() {
        let feed = sample();
        let grown = extend(&feed, None, Some(id(&feed, 3)), 0, true);
        assert_eq!(
            grown.map(|(selection, cursor)| (rows_of(&feed, &selection), cursor)),
            Some((Some((3, 4)), id(&feed, 4)))
        );
    }

    /// What the window's own selection says, row by row: `(start, end)`
    /// offsets in characters, `None` for a row it says nothing about.
    fn native(
        known: &[(EntryId, Option<usize>, Option<usize>)],
    ) -> impl Fn(EntryId, bool) -> Option<usize> + '_ {
        move |entry, start| {
            known
                .iter()
                .find(|(row, _, _)| *row == entry)
                .and_then(|(_, from, to)| if start { *from } else { *to })
        }
    }

    #[test]
    fn a_drag_released_before_the_answer_caught_up_ends_at_the_pointer() {
        let feed = sample();
        let (from, to) = (id(&feed, 1), id(&feed, 3));
        let mut drag = Drag::new(from);
        // One move into the middle of "one answer": its own selection is
        // not painted yet, so the end falls back to the whole answer.
        drag.over(to);
        let first = drag.selection(&feed, native(&[(from, Some(5), None)]));
        let first = first.map(|selection| selected_text(&feed, &selection, s()));
        assert_eq!(first.as_deref(), Some("answer\n\nq1\n\none answer"));
        drag.release();
        // The next paint knows the end: "one".
        let painted = [(from, Some(5), None), (to, None, Some(3))];
        let settled = drag.settle(&feed, native(&painted));
        let copied = settled.map(|selection| selected_text(&feed, &selection, s()));
        assert_eq!(
            copied.as_deref(),
            Some("answer\n\nq1\n\none"),
            "the copy went past the point the mouse was released at"
        );
        assert!(!drag.finished(), "it settles over one more frame");
        assert_eq!(drag.settle(&feed, native(&painted)), settled);
        assert!(drag.finished());
    }

    #[test]
    fn a_drag_keeps_its_start_when_the_answer_it_began_in_scrolls_away() {
        let feed = sample();
        let (from, to) = (id(&feed, 1), id(&feed, 5));
        let mut drag = Drag::new(from);
        drag.over(id(&feed, 2));
        let start = [(from, Some(5), None)];
        assert!(drag.selection(&feed, native(&start)).is_some());
        // Scrolled on: the first answer's text state is gone.
        drag.over(to);
        let later = drag.selection(&feed, native(&[]));
        let copied = later.map(|selection| selected_text(&feed, &selection, s()));
        assert!(
            copied
                .as_deref()
                .is_some_and(|text| text.starts_with("answer\n\n")),
            "the start fell back to the start of its row: {copied:?}"
        );
    }

    #[test]
    fn a_drag_upwards_takes_the_ends_the_other_way_round() {
        let feed = sample();
        let (from, to) = (id(&feed, 3), id(&feed, 1));
        let mut drag = Drag::new(from);
        drag.over(to);
        let known = [(to, Some(5), None), (from, None, Some(3))];
        let selection = drag.selection(&feed, native(&known));
        let copied = selection.map(|selection| selected_text(&feed, &selection, s()));
        assert_eq!(copied.as_deref(), Some("answer\n\nq1\n\none"));
        // Back inside its own row: the window's selection works alone.
        drag.over(from);
        assert_eq!(drag.selection(&feed, native(&known)), None);
    }
}

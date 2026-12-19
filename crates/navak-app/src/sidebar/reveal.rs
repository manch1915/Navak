//! Where to scroll so a row is in view, from the panel's own row heights.
//!
//! GPUI's `ListState::scroll_to_reveal_item` sums the heights it has
//! measured; a row never drawn counts as zero, and the list's first layout
//! (or any width change) drops every height hint. So "the last of 5 000
//! rows" lands a screen below the rows drawn so far, not at the end. The
//! panel knows every row's height in advance (a heading, or a session row,
//! each with its gap), so it computes the position itself and sets it as
//! "row N, so many pixels into it", which the list takes as is.

/// A scroll position: the row at the top of the viewport and how far into
/// it the viewport starts, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    /// The row at the top.
    pub row: usize,
    /// Pixels of that row above the viewport.
    pub offset: f32,
}

/// The position that puts the bottom of row `index` at the bottom of a
/// viewport `viewport` pixels tall; the top of the list when the rows up to
/// `index` are shorter than the viewport. `height` gives each row's height.
pub fn bottom_aligned(index: usize, viewport: f32, height: impl Fn(usize) -> f32) -> Placement {
    let mut row = index;
    let mut room = viewport - height(index);
    while room > 0. {
        if row == 0 {
            return Placement { row: 0, offset: 0. };
        }
        row -= 1;
        room -= height(row);
    }
    Placement { row, offset: -room }
}

/// The position for row `index` near the top: the row above it starts the
/// viewport, so the sticky heading covers that row and not this one.
pub fn top_aligned(index: usize) -> Placement {
    Placement {
        row: index.saturating_sub(1),
        offset: 0.,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Five groups of 1 000: a 28 px heading, then 46 px session rows.
    fn height(row: usize) -> f32 {
        if row.is_multiple_of(1001) { 28. } else { 46. }
    }

    /// The pixels from the top of the list to the top of `row`.
    fn top_of(row: usize) -> f32 {
        (0..row).map(height).sum()
    }

    #[test]
    fn the_last_of_5000_rows_ends_at_the_bottom_of_the_viewport() {
        let last = 5004;
        let viewport = 660.;
        let place = bottom_aligned(last, viewport, height);
        let top = top_of(place.row) + place.offset;
        let bottom_of_last = top_of(last) + height(last);
        assert!(
            (bottom_of_last - (top + viewport)).abs() < 0.01,
            "{place:?}"
        );
        assert!(place.offset >= 0. && place.offset < height(place.row));
        // About fourteen rows above the last one are in view, not thousands.
        assert!((4990..last).contains(&place.row), "{place:?}");
    }

    #[test]
    fn rows_near_the_top_keep_the_list_at_its_start() {
        assert_eq!(
            bottom_aligned(3, 660., height),
            Placement { row: 0, offset: 0. }
        );
        assert_eq!(
            bottom_aligned(0, 660., height),
            Placement { row: 0, offset: 0. }
        );
    }

    #[test]
    fn a_row_exactly_filling_the_viewport_starts_it() {
        let place = bottom_aligned(10, 46., |_| 46.);
        assert_eq!(
            place,
            Placement {
                row: 10,
                offset: 0.
            }
        );
    }

    #[test]
    fn moving_up_shows_the_row_above_under_the_sticky_heading() {
        assert_eq!(
            top_aligned(40),
            Placement {
                row: 39,
                offset: 0.
            }
        );
        assert_eq!(top_aligned(0), Placement { row: 0, offset: 0. });
    }
}

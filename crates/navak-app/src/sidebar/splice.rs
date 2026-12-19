//! Turns a [`ListDiff`] into calls on the virtual list.
//!
//! The virtual list keeps a measured height per row and the scroll position
//! as "row N, so many pixels into it". Applying only the changed ranges keeps
//! both for every other row, so the panel neither jumps nor flickers when one
//! session changes group among thousands.

use std::ops::Range;

use crate::sessions::ListDiff;

/// Something that holds one measured slot per row, like `gpui::ListState`.
pub trait RowSlots {
    /// Replace the slots `old` with `count` fresh, unmeasured ones.
    fn splice(&self, old: Range<usize>, count: usize);
}

impl RowSlots for gpui_kit::ListState {
    fn splice(&self, old: Range<usize>, count: usize) {
        gpui_kit::ListState::splice(self, old, count);
    }
}

/// Applies the splices of `diff` in its order (from the end of the list to
/// its start, so every range is still an index range of the list before).
/// Rows that only changed data need no call: the list draws its visible rows
/// afresh every frame and their heights do not depend on the data.
pub fn apply(slots: &impl RowSlots, diff: &ListDiff) {
    for splice in &diff.splices {
        slots.splice(splice.old.clone(), splice.new.len());
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::sessions::diff;

    /// Slots that remember which old row they measured; fresh ones are `None`.
    struct Measured(RefCell<Vec<Option<u32>>>);

    impl RowSlots for Measured {
        fn splice(&self, old: Range<usize>, count: usize) {
            self.0
                .borrow_mut()
                .splice(old, std::iter::repeat_n(None, count));
        }
    }

    /// Applies the diff of `old` → `new` to measured slots and checks every
    /// slot that kept its measurement holds the same row; returns how many
    /// kept it.
    fn kept(old: &[u32], new: &[u32]) -> usize {
        let changes = diff(old, new, 100, |row| *row as usize, |_, _| false);
        let slots = Measured(RefCell::new(old.iter().copied().map(Some).collect()));
        apply(&slots, &changes);
        let slots = slots.0.into_inner();
        assert_eq!(slots.len(), new.len(), "{old:?} -> {new:?}");
        for (slot, row) in slots.iter().zip(new) {
            if let Some(measured) = slot {
                assert_eq!(measured, row, "a kept slot moved: {old:?} -> {new:?}");
            }
        }
        slots.iter().filter(|slot| slot.is_some()).count()
    }

    #[test]
    fn kept_rows_keep_their_measurement_in_place() {
        assert_eq!(kept(&[1, 2, 3, 4, 5], &[1, 2, 3, 4, 5]), 5);
        assert_eq!(kept(&[1, 2, 3, 4, 5], &[1, 2, 9, 3, 4, 5]), 5);
        assert_eq!(kept(&[1, 2, 3, 4, 5], &[1, 3, 4, 5]), 4);
        // One row moving across the list costs that row only.
        assert_eq!(kept(&[1, 2, 3, 4, 5], &[5, 1, 2, 3, 4]), 4);
        assert_eq!(kept(&[1, 2, 3, 4, 5], &[2, 3, 4, 5, 1]), 4);
        assert_eq!(kept(&[1, 2, 3, 4, 5], &[]), 0);
        assert_eq!(kept(&[], &[1, 2, 3]), 0);
        assert_eq!(kept(&[1, 2, 3, 4, 5, 6], &[6, 2, 3, 7, 4, 1]), 3);
    }

    #[test]
    fn only_data_changes_need_no_splice() {
        let changes = diff(&[1, 2, 3], &[1, 2, 3], 10, |row| *row, |_, new| *new == 2);
        assert!(changes.splices.is_empty());
        assert_eq!(changes.updated, [1]);
        let slots = Measured(RefCell::new(vec![Some(1), Some(2), Some(3)]));
        apply(&slots, &changes);
        assert_eq!(slots.0.into_inner(), [Some(1), Some(2), Some(3)]);
    }
}

//! The difference between two row lists, in the form a virtual list applies.
//!
//! A virtual list keeps a measured height per row; replacing everything
//! throws those away and makes the sticky header flicker. So the difference
//! keeps every row it can: the common head and tail, and in between the
//! longest run of rows that kept their relative order. Only the rest is
//! replaced, so one row moving from the bottom to the top is two one-row
//! splices, not a splice of everything in between.

use std::ops::Range;

/// Replace the rows `old` of the list with the rows `new` of the new list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Splice {
    /// Rows to remove, as indices of the list before this splice.
    pub old: Range<usize>,
    /// Rows to insert in their place, as indices of the new list.
    pub new: Range<usize>,
}

/// How to turn the old row list into the new one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListDiff {
    /// Splices to apply one after another, in this order. They run from the
    /// end of the list to its start, so each `old` range is also an index
    /// range of the original list.
    pub splices: Vec<Splice>,
    /// Rows that stayed but whose data changed, as ascending indices of the
    /// new list: repaint them in place.
    pub updated: Vec<usize>,
}

impl ListDiff {
    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        self.splices.is_empty() && self.updated.is_empty()
    }

    /// Applies the splices to a copy of the old list, taking inserted rows
    /// from `new`, then refreshes the updated rows. Gives `new` back when the
    /// diff was made from these lists.
    pub fn apply<T: Clone>(&self, list: &mut Vec<T>, new: &[T]) {
        for splice in &self.splices {
            let inserted = new.get(splice.new.clone()).unwrap_or_default();
            list.splice(splice.old.clone(), inserted.iter().cloned());
        }
        for &index in &self.updated {
            if let (Some(slot), Some(row)) = (list.get_mut(index), new.get(index)) {
                *slot = row.clone();
            }
        }
    }
}

/// Compares two lists whose rows carry unique identities.
///
/// `id` names a row with a small number below `ids`, unique within each
/// list; rows with the same number in both lists are the same row. A dense
/// number instead of a hashed key keeps a diff of 5 000 rows to a table
/// lookup per row. `changed` says whether such a row needs repainting.
pub fn diff<T, I, C>(old: &[T], new: &[T], ids: usize, id: I, changed: C) -> ListDiff
where
    I: Fn(&T) -> usize,
    C: Fn(&T, &T) -> bool,
{
    let shortest = old.len().min(new.len());
    let mut head = 0;
    while head < shortest && id(&old[head]) == id(&new[head]) {
        head += 1;
    }
    let mut tail = 0;
    while tail < shortest - head && id(&old[old.len() - 1 - tail]) == id(&new[new.len() - 1 - tail])
    {
        tail += 1;
    }
    let old_middle = head..old.len() - tail;
    let new_middle = head..new.len() - tail;

    let anchors = if old_middle.is_empty() || new_middle.is_empty() {
        Vec::new()
    } else {
        let mut position = vec![usize::MAX; ids];
        for i in old_middle.clone() {
            if let Some(slot) = position.get_mut(id(&old[i])) {
                *slot = i;
            }
        }
        let pairs: Vec<(usize, usize)> = new_middle
            .clone()
            .filter_map(|j| {
                let i = position.get(id(&new[j])).copied()?;
                (i != usize::MAX).then_some((i, j))
            })
            .collect();
        longest_increasing(&pairs)
    };

    let mut splices = Vec::new();
    let (mut from_old, mut from_new) = (old_middle.start, new_middle.start);
    for &(at_old, at_new) in anchors
        .iter()
        .chain(std::iter::once(&(old_middle.end, new_middle.end)))
    {
        if from_old < at_old || from_new < at_new {
            splices.push(Splice {
                old: from_old..at_old,
                new: from_new..at_new,
            });
        }
        from_old = at_old + 1;
        from_new = at_new + 1;
    }
    splices.reverse();

    let mut updated = Vec::new();
    let kept = (0..head)
        .map(|i| (i, i))
        .chain(anchors.iter().copied())
        .chain(
            (0..tail)
                .rev()
                .map(|k| (old.len() - 1 - k, new.len() - 1 - k)),
        );
    for (i, j) in kept {
        if changed(&old[i], &new[j]) {
            updated.push(j);
        }
    }
    ListDiff { splices, updated }
}

/// The longest subsequence of `pairs` (already ascending in `.1`) that is
/// also ascending in `.0`: the rows that can stay where they are.
fn longest_increasing(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    // Patience sorting: `tails[n]` ends the best run of length n + 1 found so
    // far; `previous` links each pair to the run it extended.
    let mut tails: Vec<usize> = Vec::new();
    let mut previous: Vec<Option<usize>> = vec![None; pairs.len()];
    for (index, &(old, _)) in pairs.iter().enumerate() {
        let length = tails.partition_point(|&tail| pairs[tail].0 < old);
        if length > 0 {
            previous[index] = Some(tails[length - 1]);
        }
        if length == tails.len() {
            tails.push(index);
        } else {
            tails[length] = index;
        }
    }
    let mut run = Vec::with_capacity(tails.len());
    let mut cursor = tails.last().copied();
    while let Some(index) = cursor {
        run.push(pairs[index]);
        cursor = previous[index];
    }
    run.reverse();
    run
}

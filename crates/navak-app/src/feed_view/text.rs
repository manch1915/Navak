//! Markdown state for the rows near the screen, fed once per frame.
//!
//! A text row keeps its parsed markdown (a `TextViewState` in the window)
//! only while it is near the view ([`crate::feed::Feed::residency`]); the
//! rest of the feed is plain strings in the model. Streamed pieces are not
//! handed over as they arrive: the model only grows its text and marks the
//! row, and once per frame [`TextSlots::sync`] gives each changed row one
//! operation. A growing answer gets the new tail ([`TextOp::Push`]), which
//! the markdown state parses in the background and, by itself, re-parses
//! only from its last block; anything else replaces the text.
//!
//! Generic over the handle, so the rules are tested without a window.

use std::collections::HashMap;
use std::ops::Range;

use crate::feed::{EntryId, EntryView, Feed};

/// What to do with a row's markdown state this frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextOp {
    /// Append this tail.
    Push(String),
    /// Replace the whole text.
    Replace(String),
}

/// The text of a row that keeps markdown state: answers and reasoning.
pub fn row_text<'a>(view: &EntryView<'a>) -> Option<&'a str> {
    match view {
        EntryView::AgentText { text, .. } | EntryView::Thinking { text, .. } => Some(text),
        _ => None,
    }
}

/// The operation that brings a state holding `held` bytes of an older
/// version up to `text`.
///
/// A row only ever grows while it streams, and its finished message
/// carries the same text, so "longer, and the old end is a character
/// boundary" means "the old text plus a tail" in practice; the state itself
/// re-checks a replacement against its text and turns a true extension into
/// an append.
pub fn plan(held: &str, text: &str) -> Option<TextOp> {
    if held == text {
        return None;
    }
    if text.len() > held.len() && text.is_char_boundary(held.len()) && text.starts_with(held) {
        return Some(TextOp::Push(text[held.len()..].to_owned()));
    }
    Some(TextOp::Replace(text.to_owned()))
}

struct Slot<T> {
    handle: T,
    /// What the state holds: only for comparing, never drawn from.
    held: String,
}

/// Markdown handles of the rows near the view, by row id.
pub struct TextSlots<T> {
    slots: HashMap<EntryId, Slot<T>>,
    /// Operations handed out, for measurements and tests.
    ops: u64,
}

impl<T> Default for TextSlots<T> {
    fn default() -> Self {
        Self {
            slots: HashMap::new(),
            ops: 0,
        }
    }
}

impl<T> TextSlots<T> {
    /// Text supplied to the markdown handle, checked by the feed benchmark.
    pub(super) fn held_text(&self, id: EntryId) -> Option<&str> {
        self.slots.get(&id).map(|slot| slot.held.as_str())
    }

    /// The handle of row `id`, if it has one.
    pub fn get(&self, id: EntryId) -> Option<&T> {
        self.slots.get(&id).map(|slot| &slot.handle)
    }

    /// The handle of row `id`, made by `make` from its text on first use.
    pub fn get_or_make(&mut self, id: EntryId, text: &str, make: impl FnOnce(&str) -> T) -> &T {
        &self
            .slots
            .entry(id)
            .or_insert_with(|| Slot {
                handle: make(text),
                held: text.to_owned(),
            })
            .handle
    }

    /// How many rows hold markdown state.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether no row holds markdown state.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Operations handed out so far.
    pub fn ops(&self) -> u64 {
        self.ops
    }

    /// Brings the states of the `updated` rows up to the model, one
    /// operation per row at most, whatever number of pieces came since the
    /// last frame. `shown` gives the text a row shows (masked), `None` to
    /// leave the row as it is.
    pub fn sync<'f>(
        &mut self,
        feed: &'f Feed,
        updated: &[usize],
        shown: impl Fn(usize) -> Option<&'f str>,
        mut apply: impl FnMut(&mut T, TextOp),
    ) {
        for &index in updated {
            let Some(id) = feed.id_at(index) else {
                continue;
            };
            let Some(slot) = self.slots.get_mut(&id) else {
                continue;
            };
            let Some(text) = shown(index) else {
                continue;
            };
            if let Some(op) = plan(&slot.held, text) {
                slot.held.clear();
                slot.held.push_str(text);
                self.ops += 1;
                apply(&mut slot.handle, op);
            }
        }
    }

    /// Drops the states of rows outside `keep` (and of rows gone).
    pub fn retain(&mut self, feed: &Feed, keep: Range<usize>) {
        self.slots
            .retain(|&id, _| feed.index_of(id).is_some_and(|index| keep.contains(&index)));
    }

    /// Drops every state: another session.
    pub fn clear(&mut self) {
        self.slots.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::tests::{answer, live, opened, text_delta, user};

    fn shown(feed: &Feed, index: usize) -> Option<&str> {
        feed.entry(index).as_ref().and_then(row_text)
    }

    #[test]
    fn a_growing_text_gets_its_tail_and_anything_else_is_replaced() {
        assert_eq!(plan("ab", "ab"), None);
        assert_eq!(plan("ab", "abc"), Some(TextOp::Push("c".to_owned())));
        assert_eq!(plan("ab", "xbc"), Some(TextOp::Replace("xbc".to_owned())));
        assert_eq!(plan("abc", "ab"), Some(TextOp::Replace("ab".to_owned())));
        // Never splits a character.
        assert_eq!(plan("ж", "жж"), Some(TextOp::Push("ж".to_owned())));
    }

    /// Fifty pieces between two frames: one row repainted, one append.
    #[test]
    fn many_pieces_before_a_frame_cost_one_operation() {
        let mut feed = opened(vec![user("u1", "go")]);
        let _ = feed.take_changes();
        live(&mut feed, [text_delta("Hel")]);
        let changes = feed.take_changes();
        let mut slots: TextSlots<Vec<TextOp>> = TextSlots::default();
        let row = changes.diff.splices[0].new.start;
        let id = feed.id_at(row).unwrap_or(EntryId(0));
        slots.get_or_make(id, "Hel", |_| Vec::new());
        // The frame passes; fifty pieces come before the next one.
        live(&mut feed, (0..50).map(|n| text_delta(&format!(" {n}"))));
        let changes = feed.take_changes();
        assert_eq!(changes.diff.updated, vec![row], "one row repainted");
        slots.sync(
            &feed,
            &changes.diff.updated,
            |i| shown(&feed, i),
            |ops, op| ops.push(op),
        );
        assert_eq!(slots.ops(), 1);
        let expected: String = (0..50).map(|n| format!(" {n}")).collect();
        assert_eq!(slots.get(id), Some(&vec![TextOp::Push(expected)]));
    }

    #[test]
    fn the_finished_message_with_the_same_text_costs_nothing() {
        let mut feed = opened(vec![user("u1", "go")]);
        live(&mut feed, [text_delta("Done")]);
        let _ = feed.take_changes();
        let row = feed.len() - 1;
        let id = feed.id_at(row).unwrap_or(EntryId(0));
        let mut slots: TextSlots<u32> = TextSlots::default();
        slots.get_or_make(id, "Done", |_| 0);
        live(&mut feed, [answer("a1", "Done")]);
        let changes = feed.take_changes();
        slots.sync(
            &feed,
            &changes.diff.updated,
            |i| shown(&feed, i),
            |count, _| *count += 1,
        );
        assert_eq!(feed.id_at(row), Some(id), "the message took the row over");
        assert_eq!(slots.ops(), 0);
    }

    #[test]
    fn rows_far_from_the_view_lose_their_state() {
        let feed = opened(vec![answer("a1", "one"), answer("a2", "two")]);
        let mut slots: TextSlots<()> = TextSlots::default();
        for index in 0..2 {
            if let Some(id) = feed.id_at(index) {
                slots.get_or_make(id, "", |_| ());
            }
        }
        slots.retain(&feed, 1..2);
        assert_eq!(slots.len(), 1);
        assert!(feed.id_at(1).is_some_and(|id| slots.get(id).is_some()));
    }
}

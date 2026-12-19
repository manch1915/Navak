//! Where the keyboard cursor of the feed goes on a jump: to the previous or
//! next message of the user, to the previous or next step of a turn (a tool
//! card), to the start of the turn.
//!
//! Read from the model alone, so it is the same whether the rows are drawn
//! or not. A jump walks rows from the cursor until it finds its target: a
//! key press costs the distance jumped, never a frame.

use crate::feed::{EntryView, Feed};

/// A jump of the keyboard cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jump {
    /// The nearest message of the user above.
    PreviousMessage,
    /// The nearest message of the user below.
    NextMessage,
    /// The nearest tool card above.
    PreviousStep,
    /// The nearest tool card below.
    NextStep,
    /// The first row of the cursor's turn; from there, of the turn before.
    TurnStart,
}

fn is_message(feed: &Feed, index: usize) -> bool {
    matches!(feed.entry(index), Some(EntryView::User { .. }))
}

/// A tool card the reader can see: one hidden in a folded run is passed
/// over (its run's first row stands for it).
fn is_step(feed: &Feed, index: usize) -> bool {
    matches!(feed.entry(index), Some(EntryView::Tool(_))) && feed.is_shown(index)
}

/// The row `jump` leads to from row `from`, or `None` when there is none
/// that way (the cursor then stays).
pub fn target(feed: &Feed, from: usize, jump: Jump) -> Option<usize> {
    let len = feed.len();
    if from >= len {
        return None;
    }
    match jump {
        Jump::PreviousMessage => (0..from).rev().find(|&i| is_message(feed, i)),
        Jump::NextMessage => (from + 1..len).find(|&i| is_message(feed, i)),
        Jump::PreviousStep => (0..from).rev().find(|&i| is_step(feed, i)),
        Jump::NextStep => (from + 1..len).find(|&i| is_step(feed, i)),
        Jump::TurnStart => {
            let start = turn_start(feed, from)?;
            if start < from {
                return Some(start);
            }
            // Already on the first row: the turn before, so a second press
            // keeps going up.
            from.checked_sub(1)
                .and_then(|above| turn_start(feed, above))
        }
    }
}

fn turn_start(feed: &Feed, index: usize) -> Option<usize> {
    let turn = feed.node(index)?.turn;
    feed.index_of(turn)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::feed::tests::{answer, call, opened, page, result, turn_end, user};

    /// Two turns: 0 user, 1 answer, 2 card, 3 card, 4 end; 5 user, 6 card,
    /// 7 answer, 8 end.
    fn two_turns() -> Feed {
        opened(vec![
            user("u1", "first"),
            answer("a1", "looking"),
            call("c1", "t1", "Bash", json!({ "command": "ls" })),
            result("t1", "a\nb", false),
            call("c2", "t2", "Read", json!({ "file_path": "/x.rs" })),
            result("t2", "1\tfn x() {}", false),
            turn_end(Some("e1")),
            user("u2", "second"),
            call("c3", "t3", "Bash", json!({ "command": "cargo test" })),
            result("t3", "ok", false),
            answer("a2", "done"),
            turn_end(Some("e2")),
        ])
    }

    fn kinds(feed: &Feed) -> String {
        (0..feed.len())
            .map(|i| match feed.entry(i) {
                Some(EntryView::User { .. }) => 'U',
                Some(EntryView::AgentText { .. }) => 'A',
                Some(EntryView::Tool(_)) => 'T',
                Some(EntryView::TurnEnd(_)) => 'E',
                _ => '?',
            })
            .collect()
    }

    #[test]
    fn the_layout_of_the_sample_is_as_the_tests_expect() {
        assert_eq!(kinds(&two_turns()), "UATTEUTAE");
    }

    #[test]
    fn messages_are_reached_both_ways_and_the_ends_stay_put() {
        let feed = two_turns();
        assert_eq!(target(&feed, 7, Jump::PreviousMessage), Some(5));
        assert_eq!(target(&feed, 5, Jump::PreviousMessage), Some(0));
        assert_eq!(target(&feed, 0, Jump::PreviousMessage), None);
        assert_eq!(target(&feed, 0, Jump::NextMessage), Some(5));
        assert_eq!(target(&feed, 5, Jump::NextMessage), None);
    }

    #[test]
    fn steps_are_the_tool_cards_only() {
        let mut feed = two_turns();
        // Rows 2 and 3 are one run: open, both are steps.
        feed.toggle_run(2);
        assert_eq!(target(&feed, 0, Jump::NextStep), Some(2));
        assert_eq!(target(&feed, 2, Jump::NextStep), Some(3));
        assert_eq!(target(&feed, 3, Jump::NextStep), Some(6));
        assert_eq!(target(&feed, 6, Jump::NextStep), None);
        assert_eq!(target(&feed, 8, Jump::PreviousStep), Some(6));
        assert_eq!(target(&feed, 6, Jump::PreviousStep), Some(3));
    }

    #[test]
    fn a_folded_run_is_one_step_at_its_first_row() {
        let feed = two_turns();
        assert_eq!(target(&feed, 0, Jump::NextStep), Some(2));
        assert_eq!(
            target(&feed, 2, Jump::NextStep),
            Some(6),
            "row 3 is folded away"
        );
        assert_eq!(target(&feed, 6, Jump::PreviousStep), Some(2));
    }

    #[test]
    fn the_turn_start_is_its_first_row_then_the_turn_before() {
        let feed = two_turns();
        assert_eq!(target(&feed, 7, Jump::TurnStart), Some(5));
        assert_eq!(target(&feed, 5, Jump::TurnStart), Some(0));
        assert_eq!(target(&feed, 3, Jump::TurnStart), Some(0));
        assert_eq!(target(&feed, 0, Jump::TurnStart), None);
    }

    #[test]
    fn a_page_on_top_shifts_the_targets_with_the_rows() {
        let mut feed = Feed::new();
        feed.open(page(
            vec![
                user("u2", "second"),
                call("c3", "t3", "Bash", json!({ "command": "x" })),
            ],
            Some("older"),
            Some(0),
        ));
        assert_eq!(target(&feed, 1, Jump::PreviousMessage), Some(0));
        feed.prepend(page(
            vec![
                user("u1", "first"),
                answer("a1", "hi"),
                turn_end(Some("e1")),
            ],
            None,
            None,
        ));
        assert_eq!(kinds(&feed), "UAEUT");
        assert_eq!(target(&feed, 4, Jump::PreviousMessage), Some(3));
        assert_eq!(target(&feed, 3, Jump::PreviousMessage), Some(0));
    }

    #[test]
    fn a_row_past_the_end_goes_nowhere() {
        let feed = two_turns();
        assert_eq!(target(&feed, 99, Jump::NextStep), None);
        assert_eq!(target(&Feed::new(), 0, Jump::TurnStart), None);
    }
}

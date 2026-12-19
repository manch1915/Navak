#![allow(clippy::expect_used, reason = "a test fails by panicking")]

use navak_core::model::{
    Attachment, DeliveryMode, InterruptState, QueueItem, QueueItemId, QueueStatus, SessionId,
    SessionState,
};

use super::*;
use crate::engine::{ActionError, QueueOp, QueueReply, QueueSnapshot};

fn session(name: &str) -> SessionId {
    SessionId(name.to_owned())
}

fn queued(id: i64, text: &str) -> QueueItem {
    QueueItem {
        id: QueueItemId(id),
        session_id: session("a"),
        position: id,
        text: text.to_owned(),
        status: QueueStatus::Queued,
        created_at: 0,
        attachments: Vec::new(),
        delivery: DeliveryMode::AfterTurn,
        delivered_at: None,
        taken_at: None,
    }
}

fn steered(id: i64, text: &str) -> QueueItem {
    QueueItem {
        status: QueueStatus::Sending,
        delivery: DeliveryMode::Steer,
        delivered_at: Some(1),
        ..queued(id, text)
    }
}

fn snapshot(items: Vec<QueueItem>, paused: bool) -> Result<QueueReply, ActionError> {
    Ok(QueueReply::Snapshot(QueueSnapshot {
        items,
        paused,
        waiting_for_slot: false,
        limit_paused: false,
        limit_hold: None,
    }))
}

/// A board on session `a` with `items` read.
fn board_with(items: Vec<QueueItem>) -> Board {
    let mut board = Board::new();
    let read = board.open(Some(session("a"))).expect("opening reads");
    assert_eq!(read.op, QueueOp::Read);
    assert_eq!(board.on_answer(read.request, snapshot(items, false)), None);
    board
}

fn ids(board: &Board) -> Vec<i64> {
    board.cards().iter().map(|card| card.id.0).collect()
}

const DONE: Result<QueueReply, ActionError> = Ok(QueueReply::Done);

#[test]
fn opening_a_session_reads_its_queue_and_shows_steered_ones_first() {
    let board = board_with(vec![queued(2, "b"), queued(3, "c"), steered(1, "a")]);
    assert_eq!(ids(&board), [1, 2, 3]);
    assert_eq!(board.cards()[0].stage, Stage::Steered);
    assert!(board.is_loaded());
}

#[test]
fn events_during_a_read_cost_one_more_read_not_one_each() {
    let mut board = Board::new();
    let first = board.open(Some(session("a"))).expect("a read");
    for _ in 0..5 {
        assert_eq!(board.on_queue_changed(&session("a")), None);
    }
    let again = board
        .on_answer(first.request, snapshot(vec![queued(1, "x")], false))
        .expect("one more read");
    assert_eq!(again.op, QueueOp::Read);
    assert_eq!(
        board.on_answer(again.request, snapshot(vec![], false)),
        None
    );
    assert!(board.cards().is_empty());
}

#[test]
fn another_sessions_events_and_answers_of_a_session_left_change_nothing() {
    let mut board = Board::new();
    let first = board.open(Some(session("a"))).expect("a read");
    assert_eq!(board.on_queue_changed(&session("b")), None);
    board.on_runtime(&session("b"), true, false);
    let second = board.open(Some(session("b"))).expect("a read of b");
    assert_eq!(
        board.on_answer(first.request, snapshot(vec![queued(1, "x")], true)),
        None
    );
    assert!(board.cards().is_empty() && !board.is_paused() && !board.is_loaded());
    board.on_answer(second.request, snapshot(vec![queued(4, "y")], false));
    assert_eq!(ids(&board), [4]);
}

#[test]
fn a_removed_card_stays_hidden_when_a_stale_read_still_has_it() {
    let mut board = board_with(vec![queued(1, "a"), queued(2, "b")]);
    // A read starts before the removal is answered: its answer is older.
    let stale = board.reread().expect("a read");
    let cancel = board.cancel(QueueItemId(2)).expect("a removal");
    assert_eq!(cancel.op, QueueOp::Cancel(QueueItemId(2)));
    assert!(board.is_busy(QueueItemId(2)));
    assert_eq!(board.cancel(QueueItemId(2)), None, "no second removal");
    board.on_answer(cancel.request, DONE);
    assert_eq!(ids(&board), [1]);
    // The late `queue.changed` read comes with the card still in it.
    board.on_answer(
        stale.request,
        snapshot(vec![queued(1, "a"), queued(2, "b")], false),
    );
    assert_eq!(ids(&board), [1], "the stale read does not bring it back");
}

#[test]
fn an_edit_keeps_its_text_until_a_read_agrees() {
    let mut board = board_with(vec![queued(1, "old")]);
    assert_eq!(board.edit(QueueItemId(1), "  old "), None, "unchanged");
    assert_eq!(board.edit(QueueItemId(1), "   "), None, "blank");
    let stale = board.reread().expect("a read");
    let edit = board.edit(QueueItemId(1), " new ").expect("an edit");
    assert_eq!(edit.op, QueueOp::Edit(QueueItemId(1), "new".to_owned()));
    board.on_answer(edit.request, DONE);
    assert_eq!(board.cards()[0].text, "new");
    board.on_answer(stale.request, snapshot(vec![queued(1, "old")], false));
    assert_eq!(board.cards()[0].text, "new");
    let fresh = board.on_queue_changed(&session("a")).expect("a read");
    board.on_answer(fresh.request, snapshot(vec![queued(1, "new")], false));
    assert_eq!(board.cards()[0].text, "new");
}

#[test]
fn a_refused_change_says_why_and_leaves_the_card() {
    let mut board = board_with(vec![queued(1, "a")]);
    let steer = board.steer(QueueItemId(1)).expect("a steer");
    board.on_answer(steer.request, Err(ActionError::Busy));
    assert_eq!(
        board.notice(),
        Some(Notice::Failed(OpKind::Steer, ActionError::Busy))
    );
    assert_eq!(ids(&board), [1]);
    assert!(!board.is_busy(QueueItemId(1)));
}

#[test]
fn moving_stays_among_the_waiting_cards() {
    let mut board = board_with(vec![
        steered(9, "s"),
        queued(1, "a"),
        queued(2, "b"),
        queued(3, "c"),
    ]);
    assert_eq!(board.move_by(QueueItemId(1), -1), None, "first waiting one");
    assert_eq!(board.move_by(QueueItemId(3), 1), None, "last one");
    assert_eq!(
        board.move_by(QueueItemId(9), 1),
        None,
        "steered: no longer queued"
    );
    let up = board.move_by(QueueItemId(3), -1).expect("a move");
    assert_eq!(up.op, QueueOp::Move(QueueItemId(3), 1));
}

#[test]
fn a_command_does_not_go_into_a_turn() {
    let mut board = board_with(vec![queued(1, "  /compact")]);
    assert_eq!(board.steer(QueueItemId(1)), None);
    assert_eq!(board.notice(), Some(Notice::CannotSteerCommand));
}

#[test]
fn taking_back_gives_the_field_the_last_waiting_text_and_hides_the_card_once_removed() {
    let mut board = board_with(vec![steered(9, "s"), queued(1, "a"), queued(2, "b")]);
    let request = board.take_back_last().expect("a take-back");
    assert_eq!(request.op, QueueOp::Cancel(QueueItemId(2)));
    assert_eq!(board.take_back_last(), None, "the same card is under way");
    board.on_answer(request.request, DONE);
    assert_eq!(ids(&board), [9, 1]);
    let back = board.take_returned(&session("a")).expect("the text");
    assert_eq!(back.text, "b");
    let request = board.take_back_last().expect("the next one");
    // Taken by the agent meanwhile: the removal fails, the card stays.
    board.on_answer(request.request, Err(ActionError::Busy));
    assert_eq!(ids(&board), [9, 1]);
    assert_eq!(
        board.notice(),
        Some(Notice::Failed(OpKind::TakeBack, ActionError::Busy))
    );
}

fn file(id: &str) -> Attachment {
    Attachment {
        id: id.to_owned(),
        name: format!("{id}.txt"),
        kind: navak_core::model::AttachmentKind::File,
        media_type: "text/plain".to_owned(),
        bytes: 3,
        width: None,
        height: None,
        pending: false,
    }
}

fn with_files(item: QueueItem, files: &[&str]) -> QueueItem {
    QueueItem {
        attachments: files.iter().map(|id| file(id)).collect(),
        ..item
    }
}

#[test]
fn a_card_taken_back_brings_its_files_into_the_field() {
    let mut board = board_with(vec![with_files(queued(1, "a"), &["A"])]);
    let cancel = board.take_back_last().expect("a take-back");
    assert_eq!(cancel.op, QueueOp::Cancel(QueueItemId(1)));
    board.on_answer(cancel.request, DONE);
    let back = board
        .take_returned(&session("a"))
        .expect("the message comes back");
    assert_eq!((back.text.as_str(), back.why), ("a", Why::TakenBack));
    assert_eq!(back.files, vec![file("A")], "the file goes back with it");
    // In the field the file is ready under the engine's id: it goes again
    // with the text as it went before.
    let mut field = Attachments::default();
    assert_eq!(put_back_files(&mut field, &back.files), 0);
    assert_eq!(field.ready_ids(), Some(vec!["A".to_owned()]));
}

#[test]
fn up_takes_a_card_back_only_into_a_field_without_text_or_files() {
    assert!(Board::can_take_back(0, 0));
    assert!(
        !Board::can_take_back(0, 1),
        "a file already in the field would go with the text in place of the card's own"
    );
    assert!(!Board::can_take_back(3, 0));
}

#[test]
fn files_that_do_not_fit_are_counted_and_the_text_starts_its_own_line() {
    let mut field = Attachments::default();
    for n in 0..crate::composer::attach::MAX_ATTACHMENTS - 1 {
        field
            .add(format!("{n}"), 1, AttachmentKind::File)
            .expect("room");
    }
    assert_eq!(put_back_files(&mut field, &[file("A"), file("B")]), 1);
    assert_eq!(put_back_text("", "a"), "a");
    assert_eq!(put_back_text("typed", "a"), "\na");
    assert_eq!(put_back_text("typed\n", "a"), "a");
}

#[test]
fn a_card_taken_back_reaches_the_field_only_after_the_engine_removed_it() {
    let mut board = board_with(vec![queued(1, "a")]);
    let cancel = board.take_back_last().expect("a take-back");
    assert_eq!(
        board.take_returned(&session("a")),
        None,
        "nothing can be sent before the removal is confirmed"
    );
    // The agent took the message first: the removal fails and no copy
    // goes into the field, so it cannot be delivered twice.
    board.on_answer(cancel.request, Err(ActionError::Busy));
    assert_eq!(board.take_returned(&session("a")), None);
    assert_eq!(
        board.notice(),
        Some(Notice::Failed(OpKind::TakeBack, ActionError::Busy))
    );
}

#[test]
fn a_take_back_whose_answer_was_lost_gives_a_copy_and_says_so() {
    let mut board = board_with(vec![queued(1, "a")]);
    let cancel = board.take_back_last().expect("a take-back");
    board.on_answer(cancel.request, Err(ActionError::Unavailable));
    let back = board.take_returned(&session("a")).expect("a copy");
    assert_eq!((back.text.as_str(), back.why), ("a", Why::MaybeQueued));
    assert_eq!(ids(&board), [1], "the card stays until a read says");
}

#[test]
fn a_take_back_answered_after_a_switch_reaches_its_sessions_field() {
    let mut board = board_with(vec![queued(1, "a")]);
    let cancel = board.take_back_last().expect("a take-back");
    let _ = board.open(Some(session("b")));
    board.on_answer(cancel.request, DONE);
    assert_eq!(board.take_returned(&session("b")), None);
    let _ = board.open(Some(session("a")));
    assert!(board.has_returned(&session("a")));
    assert_eq!(
        board.take_returned(&session("a")).map(|back| back.text),
        Some("a".to_owned())
    );
}

#[test]
fn a_newer_read_wins_over_an_edit_confirmed_before_it() {
    let mut board = board_with(vec![queued(1, "old")]);
    let edit = board.edit(QueueItemId(1), "from A").expect("an edit");
    board.on_answer(edit.request, DONE);
    // Another window edits the card again before this one reads.
    let read = board.on_queue_changed(&session("a")).expect("a read");
    board.on_answer(read.request, snapshot(vec![queued(1, "from B")], false));
    assert_eq!(board.cards()[0].text, "from B");
    let cancel = board.take_back_last().expect("a take-back");
    board.on_answer(cancel.request, DONE);
    assert_eq!(
        board.take_returned(&session("a")).map(|back| back.text),
        Some("from B".to_owned())
    );
}

#[test]
fn an_edit_the_engine_did_not_take_opens_again_with_the_new_text() {
    let mut board = board_with(vec![queued(1, "old")]);
    let edit = board.edit(QueueItemId(1), "new text").expect("an edit");
    board.on_answer(edit.request, Err(ActionError::Unavailable));
    assert!(board.has_reopen());
    assert_eq!(
        board.take_reopen(),
        Some((QueueItemId(1), "new text".to_owned()))
    );
}

#[test]
fn an_edit_saved_without_a_link_opens_again_and_one_answered_after_a_switch_goes_to_its_field() {
    let mut board = board_with(vec![queued(1, "old")]);
    let _ = board.set_link_down(true);
    assert_eq!(board.edit(QueueItemId(1), "offline"), None);
    assert_eq!(
        board.take_reopen(),
        Some((QueueItemId(1), "offline".to_owned()))
    );
    let _ = board.set_link_down(false);
    let edit = board.edit(QueueItemId(1), "new text").expect("an edit");
    let _ = board.open(Some(session("b")));
    board.on_answer(edit.request, Err(ActionError::Unavailable));
    assert!(!board.has_reopen(), "no editor in another session");
    let _ = board.open(Some(session("a")));
    assert_eq!(
        board.take_returned(&session("a")).map(|back| back.text),
        Some("new text".to_owned())
    );
}

#[test]
fn an_edit_of_a_card_that_left_meanwhile_goes_into_the_field() {
    let mut board = board_with(vec![queued(1, "old")]);
    let edit = board.edit(QueueItemId(1), "new text").expect("an edit");
    board.on_answer(edit.request, Err(ActionError::Busy));
    let back = board
        .take_returned(&session("a"))
        .expect("the text is kept");
    assert_eq!(
        (back.text.as_str(), back.why),
        ("new text", Why::EditNotSaved)
    );
    assert_eq!(
        board.notice(),
        Some(Notice::Failed(OpKind::Edit, ActionError::Busy))
    );
}

#[test]
fn an_editor_closed_by_a_read_without_its_card_keeps_the_typed_text() {
    let mut board = board_with(vec![queued(1, "old")]);
    let read = board.reread().expect("a read");
    board.on_answer(read.request, snapshot(vec![], false));
    // The view's editor held "typed" when the card went.
    board.edit_left("old", "typed");
    let back = board.take_returned(&session("a")).expect("kept");
    assert_eq!(back.text, "typed");
    assert_eq!(board.notice(), Some(Notice::EditInField));
    // Closed unchanged or emptied, it leaves nothing behind.
    board.edit_left("old", " old ");
    board.edit_left("old", "  ");
    assert_eq!(board.take_returned(&session("a")), None);
}

#[test]
fn a_queue_that_could_not_be_read_says_so() {
    let mut board = board_with(vec![queued(1, "a")]);
    let read = board.reread().expect("a read");
    board.on_answer(read.request, Err(ActionError::TooLarge));
    assert_eq!(
        board.notice(),
        Some(Notice::ReadFailed(ActionError::TooLarge))
    );
    assert_eq!(ids(&board), [1], "the cards stay as last read");
    let read = board.reread().expect("a read");
    board.on_answer(read.request, snapshot(vec![queued(1, "a")], false));
    assert_eq!(board.notice(), None, "a read that came through drops it");
}

#[test]
fn nothing_to_take_back_when_only_steered_cards_are_left() {
    let mut board = board_with(vec![steered(9, "s")]);
    assert_eq!(board.take_back_last(), None);
}

#[test]
fn a_stop_is_asked_once_and_follows_the_engines_states() {
    let mut board = board_with(vec![queued(1, "a")]);
    assert_eq!(board.stop(), None, "no turn runs");
    board.set_state(SessionState::Active);
    let stop = board.stop().expect("a stop");
    assert_eq!(
        stop.op,
        QueueOp::Interrupt {
            resume_queue: false
        }
    );
    assert_eq!(board.stop_state(), Some(Stop::Asked));
    assert_eq!(board.stop(), None, "a second Esc sends nothing");
    board.on_answer(stop.request, DONE);
    board.on_interrupt(&session("a"), InterruptState::Requested);
    assert_eq!(board.stop_state(), Some(Stop::Requested));
    board.on_interrupt(&session("a"), InterruptState::TimedOut);
    assert_eq!(board.stop_state(), Some(Stop::TimedOut));
    board.on_interrupt(&session("a"), InterruptState::Confirmed);
    board.set_state(SessionState::Idle);
    assert_eq!(board.stop_state(), None);
    assert!(!board.has_turn());
}

#[test]
fn a_refused_stop_can_be_asked_again() {
    let mut board = board_with(vec![]);
    board.set_state(SessionState::Active);
    let stop = board.stop().expect("a stop");
    board.on_answer(stop.request, Err(ActionError::Unavailable));
    assert_eq!(board.stop_state(), None);
    assert!(board.stop().is_some());
}

#[test]
fn the_pause_shows_with_waiting_cards_and_continue_is_asked_once() {
    let mut board = board_with(vec![queued(1, "a")]);
    assert_eq!(board.resume(), None, "not paused");
    board.on_runtime(&session("a"), true, false);
    assert!(board.shows_pause());
    let resume = board.resume().expect("a resume");
    assert_eq!(resume.op, QueueOp::Resume);
    assert_eq!(board.resume(), None, "already asked");
    board.on_answer(resume.request, DONE);
    board.on_runtime(&session("a"), false, false);
    assert!(!board.shows_pause());
    // A paused queue with nothing waiting has nothing to continue.
    let mut empty = board_with(vec![steered(9, "s")]);
    empty.on_runtime(&session("a"), true, false);
    assert!(!empty.shows_pause());
}

#[test]
fn without_a_link_nothing_is_asked_and_the_notice_says_so() {
    let mut board = board_with(vec![queued(1, "a")]);
    assert_eq!(board.set_link_down(true), None);
    assert_eq!(board.cancel(QueueItemId(1)), None);
    assert_eq!(
        board.notice(),
        Some(Notice::Failed(OpKind::Cancel, ActionError::Unavailable))
    );
    let read = board.set_link_down(false).expect("coming back reads");
    assert_eq!(read.op, QueueOp::Read);
}

#[test]
fn selection_moves_over_the_cards_and_leaves_past_the_last() {
    let mut board = board_with(vec![queued(1, "a"), queued(2, "b"), queued(3, "c")]);
    assert!(board.select_last());
    assert_eq!(board.selected().map(|c| c.id.0), Some(3));
    assert!(board.select_by(-1));
    assert!(board.select_by(-1));
    assert!(board.select_by(-1), "stays on the first");
    assert_eq!(board.selected_index(), Some(0));
    board.select(QueueItemId(3));
    assert!(!board.select_by(1), "past the last: back to the field");
}

#[test]
fn when_the_selected_card_leaves_its_neighbour_takes_the_selection() {
    let mut board = board_with(vec![queued(1, "a"), queued(2, "b"), queued(3, "c")]);
    board.select(QueueItemId(3));
    let cancel = board.cancel(QueueItemId(3)).expect("a removal");
    board.on_answer(cancel.request, DONE);
    assert_eq!(board.selected().map(|c| c.id.0), Some(2));
    board.select(QueueItemId(1));
    let read = board.reread().expect("a read");
    board.on_answer(read.request, snapshot(vec![queued(2, "b")], false));
    assert_eq!(board.selected().map(|c| c.id.0), Some(2));
}

#[test]
fn only_a_few_cards_are_drawn_and_the_selected_one_is_among_them() {
    let items = (1..=50).map(|id| queued(id, "m")).collect();
    let mut board = board_with(items);
    assert_eq!(board.visible(), 46..50, "the newest at the bottom");
    board.select(QueueItemId(1));
    assert_eq!(board.visible(), 0..4);
    board.select(QueueItemId(20));
    assert!(board.visible().contains(&19));
    assert_eq!(board.visible().len(), VISIBLE_CARDS);
}

#[test]
fn request_ids_are_the_boards_own() {
    let mut board = Board::new();
    let read = board.open(Some(session("a"))).expect("a read");
    assert!(Board::owns(read.request));
    assert!(!Board::owns(crate::engine::RequestId(5)));
    assert!(!Board::owns(crate::engine::RequestId(
        crate::engine::MESSAGE_REQUESTS
    )));
}

#[test]
fn a_limit_hold_shows_apart_from_a_pause_and_resume_does_not_lift_it() {
    let mut board = board_with(vec![queued(1, "a")]);
    board.on_limit_runtime(&session("b"), true, None);
    assert!(!board.shows_limit_hold(), "another session's hold");
    board.on_limit_runtime(&session("a"), true, None);
    assert!(board.shows_limit_hold());
    assert!(!board.shows_pause(), "not a pause a person set");
    assert_eq!(board.resume(), None, "Continue does not lift a limit");
    assert!(board.shows_anything());
    let hold = crate::limits::LimitHold {
        agent: navak_core::model::AgentKind::Claude,
        resume_at: Some(5),
    };
    board.set_limit_hold(Some(hold));
    assert_eq!(board.limit_hold(), Some(hold));
    board.on_limit_runtime(&session("a"), false, None);
    assert!(!board.shows_limit_hold());
    // Nothing waiting: nothing to explain.
    let mut empty = board_with(vec![steered(9, "s")]);
    empty.on_limit_runtime(&session("a"), true, None);
    assert!(!empty.shows_limit_hold());
}

#[test]
fn a_read_brings_the_limit_hold() {
    let mut board = Board::new();
    let read = board.open(Some(session("a"))).expect("opening reads");
    board.on_answer(
        read.request,
        Ok(QueueReply::Snapshot(QueueSnapshot {
            items: vec![queued(1, "a")],
            paused: false,
            waiting_for_slot: false,
            limit_paused: true,
            limit_hold: None,
        })),
    );
    assert!(board.is_limit_paused() && board.shows_limit_hold());
}

#[test]
fn the_engines_hold_names_agent_and_time_before_the_limits_are_read() {
    let codex_until_nine = crate::limits::LimitHold {
        agent: navak_core::model::AgentKind::Codex,
        resume_at: Some(9_000),
    };
    let mut board = Board::new();
    let read = board.open(Some(session("a"))).expect("opening reads");
    board.on_answer(
        read.request,
        Ok(QueueReply::Snapshot(QueueSnapshot {
            items: vec![queued(1, "a")],
            paused: false,
            waiting_for_slot: false,
            limit_paused: true,
            limit_hold: Some(navak_ipc::LimitHold {
                agent: navak_core::model::AgentKind::Codex,
                resume_at: Some(9_000),
            }),
        })),
    );
    // Nothing from `limits.get` yet: the read alone names whose and when.
    assert_eq!(board.panel_hold(), None);
    assert_eq!(board.limit_hold(), Some(codex_until_nine));

    // The event of the runtime wins over what the limits panel read.
    board.set_limit_hold(Some(crate::limits::LimitHold {
        agent: navak_core::model::AgentKind::Codex,
        resume_at: None,
    }));
    let later = crate::limits::LimitHold {
        agent: navak_core::model::AgentKind::Codex,
        resume_at: Some(12_000),
    };
    board.on_limit_runtime(&session("a"), true, Some(later));
    assert_eq!(board.limit_hold(), Some(later));

    // The hold lifted: the engine's word goes with it.
    board.on_limit_runtime(&session("a"), false, Some(later));
    assert!(!board.shows_limit_hold());
    assert_eq!(board.limit_hold(), board.panel_hold());
}

#[test]
fn an_old_engines_runtime_falls_back_to_the_limits_panel() {
    let mut board = board_with(vec![queued(1, "a")]);
    let read_by_panel = crate::limits::LimitHold {
        agent: navak_core::model::AgentKind::Claude,
        resume_at: Some(5),
    };
    board.set_limit_hold(Some(read_by_panel));
    // An engine before 1.28 sends the flag without whose and when.
    board.on_limit_runtime(&session("a"), true, None);
    assert!(board.shows_limit_hold());
    assert_eq!(board.limit_hold(), Some(read_by_panel));
}

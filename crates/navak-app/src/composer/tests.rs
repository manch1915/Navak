use navak_core::model::{DeliveryMode, SessionId, SessionState};

use super::attach::{MAX_ATTACHMENTS, Refusal, TransitionError};
use super::buffer::{next_boundary, previous_boundary};
use super::keys::{BoundBy, KEYS, action_for, keys_for};
use super::send::{decide, outgoing};
use super::trigger::{in_code, query_at};
use super::*;
use crate::engine::ActionError;

fn buffer(text: &str) -> Buffer {
    let mut buffer = Buffer::new();
    buffer.set(text.to_owned(), text.len(), text.len(), Vec::new());
    buffer
}

/// The caret at the `|` of `marked`, which is taken out.
fn at(marked: &str) -> (String, usize) {
    let caret = marked.find('|').unwrap_or(marked.len());
    (marked.replacen('|', "", 1), caret)
}

fn query(marked: &str) -> Option<Query> {
    let (text, caret) = at(marked);
    query_at(&text, caret, &[])
}

// --- Characters and the caret ----------------------------------------------------

#[test]
fn backspace_takes_whole_characters_in_cyrillic_and_emoji() {
    let mut b = buffer("Привет 👋🏽");
    b.backspace();
    assert_eq!(b.text(), "Привет ", "the wave goes with its skin tone");
    b.backspace();
    b.backspace();
    assert_eq!(b.text(), "Приве");
}

#[test]
fn joined_emoji_flags_and_accents_are_one_character_each() {
    let family = "👨\u{200d}👩\u{200d}👧";
    let flag = "🇦🇲";
    let accented = "e\u{301}";
    let keycap = "1\u{fe0f}\u{20e3}";
    for cluster in [family, flag, accented, keycap, "й", "ё"] {
        let text = format!("a{cluster}b");
        assert_eq!(next_boundary(&text, 1), 1 + cluster.len(), "{cluster:?}");
        assert_eq!(
            previous_boundary(&text, 1 + cluster.len()),
            1,
            "{cluster:?}"
        );
        let mut b = buffer(&text);
        b.set_selection(1 + cluster.len(), 1 + cluster.len());
        b.backspace();
        assert_eq!(b.text(), "ab", "{cluster:?}");
    }
    // Two flags in a row stay two.
    let flags = "🇦🇲🇷🇺";
    assert_eq!(next_boundary(flags, 0), "🇦🇲".len());
}

#[test]
fn the_caret_never_rests_inside_a_character() {
    let mut b = buffer("ae\u{301}z");
    // Between `e` and its accent.
    b.set_selection(2, 2);
    assert_eq!(b.caret(), 1);
    // Inside the bytes of a Cyrillic letter.
    let mut b = buffer("жук");
    b.set_selection(1, 1);
    assert_eq!(b.caret(), 0);
    // Past the end.
    b.set_selection(100, 100);
    assert_eq!(b.caret(), "жук".len());
}

#[test]
fn arrows_step_over_characters_and_collapse_a_selection() {
    let mut b = buffer("я👍🏻ь");
    b.set_selection(0, 0);
    b.move_right(false);
    assert_eq!(b.caret(), "я".len());
    b.move_right(false);
    assert_eq!(b.caret(), "я👍🏻".len());
    b.move_left(true);
    assert_eq!(b.selection(), "я".len().."я👍🏻".len());
    b.move_left(false);
    assert_eq!((b.caret(), b.selection().len()), ("я".len(), 0));
}

#[test]
fn crlf_is_one_step() {
    let mut b = buffer("a\r\nb");
    b.set_selection(3, 3);
    b.backspace();
    assert_eq!(b.text(), "ab");
}

#[test]
fn a_long_line_without_breaks_still_finds_boundaries() {
    let text = "ж".repeat(10_000) + "👋🏽";
    assert_eq!(previous_boundary(&text, text.len()), "ж".len() * 10_000);
    assert_eq!(next_boundary(&text, 0), "ж".len());
}

// --- Chips ---------------------------------------------------------------------------

#[test]
fn a_chip_is_one_unit_for_the_caret_and_deletion() {
    let mut b = buffer("Глянь ");
    b.insert_chip(ChipKind::Path("src/main.rs".to_owned()));
    b.insert(" и скажи");
    assert_eq!(b.text(), "Глянь @src/main.rs и скажи");
    let chip = b.chips()[0].clone();
    assert_eq!(&b.text()[chip.range.clone()], "@src/main.rs");

    // The caret put inside snaps to an edge.
    b.set_selection(chip.range.start + 2, chip.range.start + 2);
    assert_eq!(b.caret(), chip.range.start);
    b.set_selection(chip.range.end - 1, chip.range.end - 1);
    assert_eq!(b.caret(), chip.range.end);

    // Right over it is one step; backspace after it takes it whole.
    b.set_selection(chip.range.start, chip.range.start);
    b.move_right(false);
    assert_eq!(b.caret(), chip.range.end);
    b.backspace();
    assert_eq!(b.text(), "Глянь  и скажи");
    assert!(b.chips().is_empty());
}

#[test]
fn edits_before_a_chip_move_it_and_a_selection_into_it_takes_it_whole() {
    let mut b = buffer("");
    b.insert_chip(ChipKind::Command("review".to_owned()));
    b.insert(" это");
    b.set_selection(0, 0);
    b.insert("ну ");
    let chip = b.chips()[0].clone();
    assert_eq!(&b.text()[chip.range.clone()], "/review");
    // A selection dragged into the chip ends on its nearer edge.
    b.set_selection(2, chip.range.start + 3);
    assert_eq!(b.selection(), 2..chip.range.start);
    // An edit whose range reaches into the chip takes it whole.
    b.replace(2..chip.range.start + 3, "");
    assert_eq!(b.text(), "н это");
    assert!(b.chips().is_empty());
    // Typing right at its edge leaves it alone.
    let mut b = buffer("");
    b.insert_chip(ChipKind::Command("review".to_owned()));
    b.set_selection(0, 0);
    b.insert("ну ");
    assert_eq!(b.chips().len(), 1);
}

#[test]
fn a_path_with_spaces_goes_in_quotes() {
    assert_eq!(
        ChipKind::Path(r"docs\Мои заметки\план.md".to_owned()).wire(),
        r#"@"docs\Мои заметки\план.md""#
    );
    assert_eq!(ChipKind::Path("a/b.rs".to_owned()).wire(), "@a/b.rs");
    assert_eq!(
        ChipKind::Path("docs/Мои заметки/".to_owned()).label(),
        "Мои заметки"
    );
    assert_eq!(
        ChipKind::Command("deep-research".to_owned()).wire(),
        "/deep-research"
    );
}

#[test]
fn chips_that_do_not_fit_the_text_are_dropped() {
    let mut b = Buffer::new();
    let chip = |range| Chip {
        range,
        kind: ChipKind::Path("x".to_owned()),
    };
    b.set(
        "жук @x".to_owned(),
        0,
        0,
        vec![
            chip(1..3),
            chip(8..20),
            chip(7..7),
            chip("жук ".len().."жук @x".len()),
        ],
    );
    assert_eq!(b.chips().len(), 1, "inside a letter, past the end, empty");
}

// --- Open queries --------------------------------------------------------------------

#[test]
fn slash_opens_only_at_the_start_of_the_message() {
    let q = query("/rev|").map(|q| (q.kind, q.text, q.range));
    assert_eq!(q, Some((TriggerKind::Command, "rev".to_owned(), 0..4)));
    assert_eq!(query("  /|").map(|q| q.range), Some(2..3));
    assert_eq!(
        query("/plugin:skill|").map(|q| q.text),
        Some("plugin:skill".to_owned())
    );
    assert_eq!(query("/review this|"), None, "a space ends the name");
    assert_eq!(query("см. /review|"), None, "not the start of the message");
    assert_eq!(query("/usr/bin|"), None, "a path, not a command");
    assert_eq!(query("\\/review|"), None, "escaped");
}

#[test]
fn at_opens_after_whitespace_brackets_and_at_line_starts() {
    for marked in ["@ma|", "посмотри @ma|", "(@ma|", "строка\n@ma|", "«@ma|"] {
        let q = query(marked);
        assert_eq!(
            q.as_ref().map(|q| (q.kind, q.text.as_str())),
            Some((TriggerKind::Mention, "ma")),
            "{marked}"
        );
    }
    let (text, caret) = at("посмотри @ma|");
    assert_eq!(
        query_at(&text, caret, &[]).map(|q| q.range),
        Some("посмотри ".len()..caret)
    );
}

#[test]
fn at_inside_a_word_or_an_address_opens_nothing() {
    for marked in [
        "mail@example|",
        "почта@сайт|",
        "x@|",
        "напиши на sailor@mail.test|",
        "\\@main|",
        "@ma rest|",
    ] {
        assert_eq!(query(marked), None, "{marked}");
    }
}

#[test]
fn a_query_takes_cyrillic_and_emoji() {
    assert_eq!(query("@файл|").map(|q| q.text), Some("файл".to_owned()));
    assert_eq!(
        query("@заметки/🚀|").map(|q| q.text),
        Some("заметки/🚀".to_owned())
    );
}

#[test]
fn a_quoted_path_holds_spaces_until_its_closing_quote() {
    let q = query("открой @\"Мои документы/пла|");
    assert_eq!(
        q.map(|q| (q.text, q.quoted)),
        Some(("Мои документы/пла".to_owned(), true))
    );
    assert_eq!(query("@\"Мои документы\" и |"), None, "closed");
    assert_eq!(query("@\"Мои документы\"|"), None, "closed at the caret");
}

#[test]
fn nothing_opens_inside_code() {
    assert_eq!(query("смотри `@ma|"), None);
    assert_eq!(
        query("``x ` @ma|"),
        None,
        "a double run closes on a double run"
    );
    assert!(query("`code` @ma|").is_some(), "after the span closed");
    assert_eq!(query("```\nlet x = @ma|"), None, "in a fenced block");
    assert_eq!(query("```rust\n/|"), None);
    assert!(
        query("```\ncode\n```\n@ma|").is_some(),
        "after the fence closed"
    );
    assert_eq!(query("```@ma|"), None, "on the fence line");
    assert!(in_code("a\n```\nb", 6));
    assert!(!in_code("\\`@x", 4), "an escaped backtick opens nothing");
}

#[test]
fn the_nearest_open_at_wins_and_a_chip_closes_the_way_back() {
    assert_eq!(query("@a @b|").map(|q| q.text), Some("b".to_owned()));
    // A chip right before the caret: no query reaches over it.
    let mut b = buffer("");
    b.insert_chip(ChipKind::Path("my file.md".to_owned()));
    assert_eq!(query_at(b.text(), b.caret(), b.chips()), None);
    // A chip that is a command: `/` at the start is the chip, not a query.
    let mut b = buffer("");
    b.insert_chip(ChipKind::Command("review".to_owned()));
    assert_eq!(query_at(b.text(), b.caret(), b.chips()), None);
}

#[test]
fn a_caret_off_a_character_boundary_opens_nothing() {
    assert_eq!(query_at("@ж", 2, &[]), None);
    assert_eq!(query_at("@", 5, &[]), None);
}

// --- Attachments ---------------------------------------------------------------------

#[test]
fn an_attachment_goes_waiting_uploading_ready() {
    let mut list = Attachments::default();
    let id = list
        .add("снимок.png", 1000, AttachmentKind::Image)
        .unwrap_or(AttachmentId(0));
    assert_eq!(list.ready_ids(), None, "not ready yet");
    assert!(list.start(id).is_ok());
    assert!(list.progress(id, 400).is_ok());
    assert!(list.progress(id, 100).is_ok(), "never goes back");
    assert!(list.progress(id, 5000).is_ok(), "never past the size");
    assert_eq!(
        list.get(id).map(|item| item.status.clone()),
        Ok(AttachmentStatus::Uploading { sent: 1000 })
    );
    assert!(list.ready(id, "0f0f").is_ok());
    assert_eq!(list.ready_ids(), Some(vec!["0f0f".to_owned()]));
}

#[test]
fn moves_an_attachment_state_does_not_allow_are_refused() {
    let mut list = Attachments::default();
    let id = list
        .add("a.txt", 1, AttachmentKind::File)
        .unwrap_or(AttachmentId(0));
    assert!(matches!(
        list.ready(id, "x"),
        Err(TransitionError::Invalid {
            step: "be ready",
            from: "waiting",
            ..
        })
    ));
    assert!(list.refuse(id, Refusal::TooLarge).is_ok());
    assert!(list.any_refused());
    assert!(
        list.start(id).is_err(),
        "a refused one restarts through retry"
    );
    assert!(list.retry(id).is_ok());
    assert!(list.start(id).is_ok());
    assert!(list.ready(id, "e1").is_ok());
    assert!(
        list.refuse(id, Refusal::Failed).is_err(),
        "ready stays ready"
    );
    assert_eq!(
        list.start(AttachmentId(99)),
        Err(TransitionError::Unknown(AttachmentId(99)))
    );
    assert!(list.remove(id).is_ok());
    assert!(list.is_empty());
}

#[test]
fn a_message_holds_at_most_twenty_attachments() {
    let mut list = Attachments::default();
    for n in 0..MAX_ATTACHMENTS {
        assert!(
            list.add(format!("{n}.png"), 1, AttachmentKind::Image)
                .is_ok()
        );
    }
    assert_eq!(
        list.add("one more", 1, AttachmentKind::File),
        Err(TransitionError::Full)
    );
}

// --- What Enter does ---------------------------------------------------------------------

fn ready(text: &str) -> Result<Outgoing, Hold> {
    outgoing(&buffer(text), &Attachments::default())
}

fn send(delivery: DeliveryMode, wakes: bool) -> Decision {
    Decision::Send { delivery, wakes }
}

#[test]
fn enter_sends_by_the_state_of_the_session() {
    use EnterDuringTurn::Queue;
    let text = ready("Проверь тесты");
    let cases = [
        (
            Phase::Idle,
            Press::Enter,
            send(DeliveryMode::AfterTurn, false),
        ),
        (
            Phase::Idle,
            Press::CtrlEnter,
            send(DeliveryMode::AfterTurn, false),
        ),
        (
            Phase::Turn,
            Press::Enter,
            send(DeliveryMode::AfterTurn, false),
        ),
        (
            Phase::Turn,
            Press::CtrlEnter,
            send(DeliveryMode::Steer, false),
        ),
        (
            Phase::Asleep,
            Press::Enter,
            send(DeliveryMode::AfterTurn, true),
        ),
        (
            Phase::Failed,
            Press::Enter,
            send(DeliveryMode::AfterTurn, true),
        ),
        (
            Phase::NoSession,
            Press::Enter,
            Decision::Hold(Hold::NoSession),
        ),
        (Phase::Offline, Press::Enter, Decision::Hold(Hold::Offline)),
    ];
    for (phase, press, expected) in cases {
        assert_eq!(
            decide(phase, press, Queue, false, &text),
            expected,
            "{phase:?} {press:?}"
        );
    }
}

#[test]
fn the_setting_swaps_what_enter_and_ctrl_enter_do_during_a_turn() {
    let text = ready("стоп, не трогай этот файл");
    let steer = EnterDuringTurn::Steer;
    assert_eq!(
        decide(Phase::Turn, Press::Enter, steer, false, &text),
        send(DeliveryMode::Steer, false)
    );
    assert_eq!(
        decide(Phase::Turn, Press::CtrlEnter, steer, false, &text),
        send(DeliveryMode::AfterTurn, false)
    );
}

#[test]
fn a_command_is_never_steered() {
    let text = ready("/compact");
    assert_eq!(
        decide(
            Phase::Turn,
            Press::CtrlEnter,
            EnterDuringTurn::Queue,
            false,
            &text
        ),
        send(DeliveryMode::AfterTurn, false)
    );
}

#[test]
fn empty_input_sends_nothing_whatever_the_state() {
    for phase in [Phase::Idle, Phase::Turn, Phase::Asleep] {
        for text in ["", "   \n\t "] {
            assert_eq!(
                decide(
                    phase,
                    Press::Enter,
                    EnterDuringTurn::Queue,
                    false,
                    &ready(text)
                ),
                Decision::Hold(Hold::Empty),
                "{phase:?} {text:?}"
            );
        }
    }
}

#[test]
fn attachments_on_their_way_or_refused_hold_the_message() {
    let mut list = Attachments::default();
    let id = list
        .add("a.png", 3, AttachmentKind::Image)
        .unwrap_or(AttachmentId(0));
    assert_eq!(outgoing(&buffer("x"), &list), Err(Hold::AttachmentsPending));
    assert!(list.refuse(id, Refusal::Unsupported).is_ok());
    assert_eq!(outgoing(&buffer("x"), &list), Err(Hold::AttachmentRefused));
    assert!(list.retry(id).is_ok() && list.start(id).is_ok() && list.ready(id, "img").is_ok());
    assert_eq!(
        outgoing(&buffer("  "), &list),
        Ok(Outgoing {
            text: String::new(),
            attachments: vec!["img".to_owned()],
            picks: Vec::new(),
        }),
        "a picture alone is a message"
    );
}

#[test]
fn the_text_goes_trimmed_with_chips_as_written() {
    let mut b = buffer("\n  Глянь ");
    b.insert_chip(ChipKind::Path("Мои заметки/план.md".to_owned()));
    b.insert("  \n");
    assert_eq!(
        outgoing(&b, &Attachments::default()).map(|o| o.text),
        Ok("Глянь @\"Мои заметки/план.md\"".to_owned())
    );
}

// --- The message on its way ---------------------------------------------------------------

fn typed(text: &str) -> Composer {
    let mut composer = Composer::new();
    composer.buffer_mut().insert(text);
    composer
}

fn session(id: &str) -> SessionId {
    SessionId(id.to_owned())
}

/// A desk with `id` open and `text` typed into it.
fn desk_with(id: &str, text: &str) -> Desk {
    let mut desk = Desk::new();
    let _ = desk.switch(Some(session(id)));
    desk.composer_mut().buffer_mut().insert(text);
    desk
}

fn sent_request(desk: &mut Desk, phase: Phase) -> crate::engine::RequestId {
    let (decision, request) = desk.submit(phase, Press::Enter);
    assert!(matches!(decision, Decision::Send { .. }), "{decision:?}");
    request
        .map(|request| request.request)
        .unwrap_or(crate::engine::RequestId(0))
}

#[test]
fn a_refused_send_keeps_the_text_and_says_why() {
    let mut desk = desk_with("a", "Важный текст, который нельзя потерять");
    let first = sent_request(&mut desk, Phase::Idle);
    assert!(desk.is_sending());
    // A second press while the first is unanswered sends nothing.
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Hold(Hold::Sending)
    );
    desk.answer(first, Err(ActionError::Unavailable));
    assert_eq!(
        desk.composer().buffer().text(),
        "Важный текст, который нельзя потерять"
    );
    assert_eq!(
        desk.notice(),
        Some(Notice::Refused(ActionError::Unavailable))
    );
    assert!(!desk.is_sending());
    // The next attempt forgets the reason and can go.
    let second = sent_request(&mut desk, Phase::Idle);
    assert_eq!(desk.notice(), None);
    assert_eq!(
        desk.answer(second, Ok(())),
        Answered::Open { cleared: true }
    );
    assert!(desk.composer().buffer().text().is_empty());
}

#[test]
fn a_taken_message_leaves_text_typed_after_it() {
    let mut desk = desk_with("a", "первое");
    let request = sent_request(&mut desk, Phase::Turn);
    desk.composer_mut().buffer_mut().insert(" и второе");
    assert_eq!(
        desk.answer(request, Ok(())),
        Answered::Open { cleared: false }
    );
    assert_eq!(desk.composer().buffer().text(), "первое и второе");
}

#[test]
fn an_answer_with_nothing_on_its_way_changes_nothing() {
    let mut desk = desk_with("a", "текст");
    assert_eq!(
        desk.answer(
            crate::engine::RequestId(crate::engine::MESSAGE_REQUESTS + 7),
            Ok(())
        ),
        Answered::NotMine
    );
    assert_eq!(desk.composer().buffer().text(), "текст");
}

#[test]
fn an_answer_after_leaving_and_coming_back_still_empties_the_field() {
    let mut desk = desk_with("a", "в очередь");
    let request = sent_request(&mut desk, Phase::Idle);
    let _ = desk.switch(Some(session("b")));
    let _ = desk.switch(Some(session("a")));
    desk.answer(request, Ok(()));
    assert_eq!(
        desk.composer().buffer().text(),
        "",
        "the taken message came back after a switch away and back"
    );
}

#[test]
fn an_answer_for_a_session_left_empties_its_parked_draft() {
    let mut desk = desk_with("a", "в очередь");
    let request = sent_request(&mut desk, Phase::Idle);
    let _ = desk.switch(Some(session("b")));
    assert_eq!(desk.answer(request, Ok(())), Answered::Parked);
    assert!(desk.parked_draft(&session("a")).is_none());
    let draft = desk.switch(Some(session("a")));
    assert_eq!(draft.map(|d| d.text), Some(String::new()));
}

#[test]
fn a_second_session_cannot_send_while_the_first_is_unanswered() {
    let mut desk = desk_with("a", "первая сессия");
    let request = sent_request(&mut desk, Phase::Idle);
    let _ = desk.switch(Some(session("b")));
    desk.composer_mut().buffer_mut().insert("вторая сессия");
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Hold(Hold::Sending),
        "a send of another session replaced the unanswered one"
    );
    desk.answer(request, Ok(()));
    assert_eq!(desk.composer().buffer().text(), "вторая сессия");
    assert!(
        desk.parked_draft(&session("a")).is_none(),
        "A's draft went with its answer"
    );
}

#[test]
fn a_refusal_of_a_session_left_is_shown_on_coming_back() {
    let mut desk = desk_with("a", "сессия А");
    let request = sent_request(&mut desk, Phase::Idle);
    let _ = desk.switch(Some(session("b")));
    desk.answer(request, Err(ActionError::NotFound));
    assert_eq!(desk.notice(), None, "A's refusal is not shown in B");
    let _ = desk.switch(Some(session("a")));
    assert_eq!(
        desk.notice(),
        Some(Notice::Refused(ActionError::NotFound)),
        "A's refusal was dropped while A was not open"
    );
    assert_eq!(desk.composer().buffer().text(), "сессия А");
}

#[test]
fn erasing_the_text_takes_the_refusal_notice_away() {
    let mut desk = desk_with("a", "не дошло");
    let request = sent_request(&mut desk, Phase::Idle);
    desk.answer(request, Err(ActionError::Unavailable));
    desk.composer_mut().buffer_mut().clear();
    desk.edited(true);
    assert_eq!(
        desk.notice(),
        None,
        "the notice outlived the text it was about"
    );
}

#[test]
fn a_lost_answer_is_not_a_refusal_and_a_repeat_needs_a_second_press() {
    let mut desk = desk_with("a", "может, уже дошло");
    let request = sent_request(&mut desk, Phase::Idle);
    desk.answer(request, Err(ActionError::Unknown));
    assert_eq!(desk.notice(), Some(Notice::Unknown));
    assert_eq!(desk.composer().buffer().text(), "может, уже дошло");
    // The first press of the same text only warns.
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Hold(Hold::Unconfirmed),
        "the same text went again with no warning that it may already be queued"
    );
    // The second sends.
    let (decision, again) = desk.submit(Phase::Idle, Press::Enter);
    assert!(matches!(decision, Decision::Send { .. }) && again.is_some());
}

#[test]
fn a_changed_text_after_a_lost_answer_goes_at_once() {
    let mut desk = desk_with("a", "первое");
    let request = sent_request(&mut desk, Phase::Idle);
    desk.answer(request, Err(ActionError::Unknown));
    desk.composer_mut().buffer_mut().insert(" и другое");
    desk.edited(false);
    assert!(matches!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Send { .. }
    ));
}

#[test]
fn parked_drafts_stay_within_their_budget_and_say_when_dropped() {
    let mut desk = Desk::new();
    let big = "ж".repeat(super::desk::PARKED_BUDGET / 2 / 2 + 1);
    for id in ["a", "b", "c"] {
        let _ = desk.switch(Some(session(id)));
        desk.composer_mut().buffer_mut().insert(&big);
    }
    let _ = desk.switch(Some(session("d")));
    assert!(
        desk.parked_bytes() <= super::desk::PARKED_BUDGET,
        "parked drafts hold {} bytes",
        desk.parked_bytes()
    );
    assert!(
        desk.parked_draft(&session("a")).is_none(),
        "the oldest went first"
    );
    assert!(desk.parked_draft(&session("c")).is_some());
    let _ = desk.switch(Some(session("a")));
    assert_eq!(desk.notice(), Some(Notice::DraftLost));
    desk.forget(&session("c"));
    assert!(desk.parked_draft(&session("c")).is_none());
}

#[test]
fn a_message_too_long_for_the_engine_is_held_in_the_field() {
    use super::send::{MESSAGE_LIMIT_BYTES, encoded_len};
    assert_eq!(encoded_len("a\"b\n\u{1}ж"), 1 + 2 + 1 + 2 + 6 + 2);
    // Under the limit as text, over it once quotes are escaped.
    let mut desk = desk_with("a", &"\"".repeat(MESSAGE_LIMIT_BYTES / 2 + 1));
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Hold(Hold::TooLong)
    );
    assert!(!desk.is_sending());
    assert_eq!(desk.notice(), Some(Notice::Held(Hold::TooLong)));
}

// --- Drafts ------------------------------------------------------------------------------

#[test]
fn a_draft_comes_back_as_it_was() {
    let mut composer = typed("Глянь ");
    composer
        .buffer_mut()
        .insert_chip(ChipKind::Path("docs/План работ.md".to_owned()));
    composer.buffer_mut().insert(" 👋🏽");
    composer.buffer_mut().set_selection(0, "Глянь".len());
    let list = composer.attachments_mut();
    let a = list
        .add("снимок.png", 10, AttachmentKind::Image)
        .unwrap_or(AttachmentId(0));
    let b = list
        .add("лог.txt", 20, AttachmentKind::File)
        .unwrap_or(AttachmentId(0));
    let c = list
        .add("big.bin", 30, AttachmentKind::File)
        .unwrap_or(AttachmentId(0));
    assert!(list.start(a).is_ok() && list.ready(a, "e-1").is_ok());
    assert!(list.start(b).is_ok());
    assert!(list.refuse(c, Refusal::TooLarge).is_ok());

    let json = composer.draft().to_json();
    let text = serde_json::to_string(&json).unwrap_or_default();
    let read: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let draft = Draft::from_json(&read);
    assert!(draft.is_ok(), "{draft:?}");
    let mut restored = Composer::new();
    restored.restore(draft.unwrap_or_default());
    assert_eq!(restored.buffer(), composer.buffer());
    let statuses: Vec<_> = restored
        .attachments()
        .items()
        .iter()
        .map(|item| item.status.clone())
        .collect();
    assert_eq!(
        statuses,
        [
            AttachmentStatus::Ready {
                engine_id: "e-1".to_owned()
            },
            AttachmentStatus::Waiting,
            AttachmentStatus::Refused(Refusal::TooLarge),
        ],
        "an upload under way comes back waiting"
    );
    // New attachments do not reuse restored ids.
    let next = restored
        .attachments_mut()
        .add("new", 1, AttachmentKind::File)
        .unwrap_or(AttachmentId(0));
    assert!(next.0 > c.0);
}

#[test]
fn page_element_metadata_round_trips_and_older_drafts_keep_all_text() {
    let element = serde_json::from_value(serde_json::json!({
        "tag": "button", "selector": ":root > :nth-child(4)"
    }))
    .unwrap();
    let mut composer = typed("é ");
    composer
        .buffer_mut()
        .insert_chip(ChipKind::Path("a".into()));
    composer.buffer_mut().insert(" ");
    composer
        .buffer_mut()
        .insert_chip(ChipKind::PageElement(element));
    composer.buffer_mut().insert(" ");
    composer
        .buffer_mut()
        .insert_chip(ChipKind::Command("check".into()));
    let draft = composer.draft();
    let json = draft.to_json();
    assert_eq!(Draft::from_json(&json).unwrap(), draft);
    assert_eq!(json["chips"].as_array().unwrap().len(), 2);
    assert_eq!(json["page_elements"].as_array().unwrap().len(), 1);

    let mut legacy = json.clone();
    legacy.as_object_mut().unwrap().remove("page_elements");
    let plain = Draft::from_json(&legacy).unwrap();
    assert_eq!(plain.text, "é @a [<button> :root > :nth-child(4)] /check");
    assert_eq!(
        plain.chips,
        vec![draft.chips[0].clone(), draft.chips[2].clone()]
    );
    for (key, wrong) in [
        ("start", serde_json::json!(1)),
        ("end", serde_json::json!(u64::MAX)),
        (
            "element",
            serde_json::json!({"tag":"button", "selector":":root"}),
        ),
        (
            "element",
            serde_json::json!({"tag":"button", "selector":"#private"}),
        ),
    ] {
        let mut damaged = json.clone();
        damaged["page_elements"][0][key] = wrong;
        assert_eq!(Draft::from_json(&damaged).unwrap(), plain);
    }

    composer.restore(Draft::from_json(&json).unwrap());
    let caret = draft.chips[1].range.start;
    composer.buffer_mut().set_selection(caret, caret);
    composer.buffer_mut().delete();
    assert_eq!(composer.buffer().text(), "é @a  /check");
    assert_eq!(composer.buffer().chips().len(), 2);
}

#[test]
fn structural_excerpt_is_persisted_with_the_exact_text_the_owner_reviewed() {
    let mut composer = typed("Example ");
    let element = serde_json::from_value(serde_json::json!({
        "tag":"main","selector":":root","inner":"<section>…"
    }))
    .unwrap();
    composer
        .buffer_mut()
        .insert_chip(ChipKind::PageElement(element));
    let draft = composer.draft();
    let mut json = draft.to_json();
    assert_eq!(draft.text, "Example [:root · <main><section>…]");
    assert_eq!(Draft::from_json(&json).unwrap(), draft);
    // A different snapshot for this same selector cannot become the persisted chip.
    json["page_elements"][0]["element"]["inner"] = serde_json::json!("");
    let loaded = Draft::from_json(&json).unwrap();
    assert!(loaded.chips.is_empty());
    assert_eq!(loaded.text, draft.text);
}

#[test]
fn a_draft_of_another_version_or_shape_is_not_read() {
    let mut json = Composer::new().draft().to_json();
    json["version"] = serde_json::json!(2);
    assert_eq!(Draft::from_json(&json), Err(DraftError::Version(2)));
    assert!(Draft::from_json(&serde_json::json!({"version": 1})).is_err());
    assert!(Draft::from_json(&serde_json::json!("text")).is_err());
}

#[test]
fn a_draft_with_positions_off_its_text_is_put_right() {
    let mut composer = Composer::new();
    composer.restore(Draft {
        text: "жук".to_owned(),
        anchor: 1,
        head: 99,
        chips: vec![Chip {
            range: 2..40,
            kind: ChipKind::Path("x".to_owned()),
        }],
        attachments: Vec::new(),
        sent: None,
    });
    assert_eq!(
        (composer.buffer().anchor(), composer.buffer().caret()),
        (0, "жук".len())
    );
    assert!(composer.buffer().chips().is_empty());
}

// --- Keys ----------------------------------------------------------------------------------

#[test]
fn every_key_is_listed_once_and_the_send_keys_differ() {
    for (i, entry) in KEYS.iter().enumerate() {
        assert!(
            KEYS[i + 1..].iter().all(|other| other.keys != entry.keys),
            "{} listed twice",
            entry.keys
        );
    }
    assert_eq!(action_for("enter"), Some(KeyAction::Send));
    assert_eq!(action_for("shift-enter"), Some(KeyAction::NewLine));
    assert_eq!(action_for("ctrl-enter"), Some(KeyAction::Steer));
    assert_eq!(keys_for(KeyAction::LeaveToFeed), Some("escape"));
    assert_eq!(keys_for(KeyAction::NextRegion), Some("f6"));
    // Copy and select-all belong to the text field: nothing of ours binds
    // them in the field.
    for action in [KeyAction::Copy, KeyAction::SelectAll] {
        let entry = KEYS.iter().find(|entry| entry.action == action);
        assert_eq!(entry.map(|entry| entry.bound_by), Some(BoundBy::Library));
    }
}

#[test]
fn session_states_map_to_phases() {
    assert_eq!(Phase::of(SessionState::Asleep), Phase::Asleep);
    assert_eq!(Phase::of(SessionState::Waking), Phase::Turn);
    assert_eq!(Phase::of(SessionState::Active), Phase::Turn);
    assert_eq!(Phase::of(SessionState::Idle), Phase::Idle);
    assert_eq!(Phase::of(SessionState::Failed), Phase::Failed);
}

// --- The edges of the text -------------------------------------------------------------

#[test]
fn a_long_run_of_flags_is_never_split() {
    let flags = "🇦🇲".repeat(33);
    assert_eq!(
        super::buffer::cluster_floor(&flags, 260),
        256,
        "a position between the halves of the last flag counted as a boundary"
    );
    let mut b = buffer(&flags);
    b.set_selection(260, 260);
    b.insert("x");
    assert_eq!(
        b.text(),
        format!("{}x🇦🇲", "🇦🇲".repeat(32)),
        "inserting split a flag"
    );
}

#[test]
fn decomposed_hangul_is_one_character() {
    // 한 as three jamo: L, V, T.
    let text = "a\u{1112}\u{1161}\u{11ab}b";
    assert_eq!(
        next_boundary(text, 1),
        1 + "\u{1112}\u{1161}\u{11ab}".len(),
        "a syllable of jamo split into letters"
    );
}

#[test]
fn an_at_inside_an_open_quoted_path_belongs_to_the_path() {
    let q = query("@\"team @notes|");
    assert_eq!(
        q.map(|q| (q.range.start, q.text, q.quoted)),
        Some((0, "team @notes".to_owned(), true)),
        "the inner @ took over the quoted path"
    );
    let q = query("открой @\"a`b|");
    assert_eq!(
        q.map(|q| q.text),
        Some("a`b".to_owned()),
        "a backtick in a quoted file name closed the menu"
    );
}

#[test]
fn a_shorter_fence_inside_a_longer_one_closes_nothing() {
    assert_eq!(
        query("````\n```\n@example|"),
        None,
        "a three-backtick line closed a four-backtick block"
    );
    assert!(
        query("````\n```\n````\n@example|").is_some(),
        "the matching fence closes the block"
    );
}

/// The id a request carries, for a message.
fn client_id(request: &Option<crate::engine::ActionRequest>) -> String {
    match request.as_ref().map(|request| &request.action) {
        Some(crate::engine::SessionAction::Send(message)) => {
            message.client_id.clone().unwrap_or_default()
        }
        other => panic!("not a message: {other:?}"),
    }
}

#[test]
fn every_message_gets_an_id_of_its_own_in_the_shape_of_a_uuid() {
    let mut desk = Desk::with_seed(7);
    let _ = desk.switch(Some(session("a")));
    desk.composer_mut().buffer_mut().insert("первое");
    let (_, first) = desk.submit(Phase::Idle, Press::Enter);
    let first_id = client_id(&first);
    let request = first
        .map(|r| r.request)
        .unwrap_or(crate::engine::RequestId(0));
    desk.answer(request, Ok(()));
    desk.composer_mut().buffer_mut().insert("первое");
    let (_, second) = desk.submit(Phase::Idle, Press::Enter);
    let second_id = client_id(&second);
    assert_ne!(
        first_id, second_id,
        "the same text sent twice by the user is two messages"
    );
    for id in [&first_id, &second_id] {
        let parts: Vec<usize> = id.split('-').map(str::len).collect();
        assert_eq!(parts, [8, 4, 4, 4, 12], "{id}");
        assert_eq!(id.as_bytes()[14], b'4', "version 4: {id}");
        assert!(
            matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "variant: {id}"
        );
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'));
    }
}

#[test]
fn a_lost_answer_repeats_by_itself_under_the_same_id() {
    let mut desk = desk_with("a", "дойдёт один раз");
    let (_, first) = desk.submit(Phase::Idle, Press::Enter);
    let id = client_id(&first);
    let request = first
        .map(|r| r.request)
        .unwrap_or(crate::engine::RequestId(0));
    desk.answer(request, Err(ActionError::Lost));
    assert_eq!(desk.notice(), Some(Notice::Retrying));
    assert_eq!(desk.retry_after(), Some(super::desk::RETRY_BASE));
    assert_eq!(desk.retry(Phase::Offline), None, "no repeat without a link");
    let mut pauses = Vec::new();
    for attempt in 0..super::desk::MAX_RETRIES {
        pauses.push(desk.retry_after());
        let again = desk.retry(Phase::Idle);
        assert_eq!(client_id(&again), id, "repeat {attempt} took another id");
        assert!(desk.is_sending());
        let request = again
            .map(|r| r.request)
            .unwrap_or(crate::engine::RequestId(0));
        // A repeat that found no connection is as uncertain as the first.
        desk.answer(request, Err(ActionError::Unavailable));
        assert_eq!(desk.composer().buffer().text(), "дойдёт один раз");
    }
    assert!(
        pauses.windows(2).all(|w| w[0] <= w[1]),
        "the pauses grow: {pauses:?}"
    );
    assert_eq!(desk.retry_after(), None, "the repeats ran out");
    assert_eq!(desk.notice(), Some(Notice::Lost));
    // Enter repeats once more, at once and under the same id.
    let (decision, manual) = desk.submit(Phase::Idle, Press::Enter);
    assert!(matches!(decision, Decision::Send { .. }), "{decision:?}");
    assert_eq!(client_id(&manual), id);
    let request = manual
        .map(|r| r.request)
        .unwrap_or(crate::engine::RequestId(0));
    // The engine recognised the repeat: taken.
    assert_eq!(
        desk.answer(request, Ok(())),
        Answered::Open { cleared: true }
    );
    assert_eq!(desk.notice(), None);
}

#[test]
fn a_changed_text_after_a_lost_answer_is_a_new_message_with_a_new_id() {
    let mut desk = desk_with("a", "первое");
    let (_, first) = desk.submit(Phase::Idle, Press::Enter);
    let id = client_id(&first);
    let request = first
        .map(|r| r.request)
        .unwrap_or(crate::engine::RequestId(0));
    desk.answer(request, Err(ActionError::Lost));
    desk.composer_mut().buffer_mut().insert(" и другое");
    desk.edited(false);
    assert_eq!(
        desk.retry(Phase::Idle),
        None,
        "a text the user changed is not repeated"
    );
    let (decision, changed) = desk.submit(Phase::Idle, Press::Enter);
    assert!(matches!(decision, Decision::Send { .. }));
    assert_ne!(client_id(&changed), id);
}

#[test]
fn typed_page_references_are_plain_and_only_native_chips_repeat_under_the_same_id() {
    let mut desk = desk_with("a", "[<button> :root]");
    let (_, plain) = desk.submit(Phase::Idle, Press::Enter);
    assert_eq!(plain.as_ref().unwrap().action.method(), "sessions.send");
    assert!(message_of(&plain).picks.is_empty());
    desk.answer(request_id(&plain), Ok(()));

    let main: navak_ipc::PreviewPickedElement =
        serde_json::from_value(serde_json::json!({"tag":"main","selector":":root"})).unwrap();
    let button: navak_ipc::PreviewPickedElement = serde_json::from_value(
        serde_json::json!({"tag":"button","selector":":root > :nth-child(2)"}),
    )
    .unwrap();
    for element in [&main, &button] {
        desk.composer_mut()
            .buffer_mut()
            .insert_chip(ChipKind::PageElement(element.clone()));
    }
    let (_, first) = desk.submit(Phase::Idle, Press::Enter);
    assert_eq!(
        first.as_ref().unwrap().action.method(),
        "sessions.send_picked"
    );
    let sent = message_of(&first);
    assert_eq!(sent.picks, [main, button]);
    desk.answer(request_id(&first), Err(ActionError::Lost));
    assert_eq!(desk.retry_after(), None);
    let (_, retry) = desk.submit(Phase::Idle, Press::CtrlEnter);
    let repeated = message_of(&retry);
    assert!(repeated.repeat);
    assert_eq!(repeated.client_id, sent.client_id);
    assert_eq!(repeated.picks, sent.picks);
    desk.answer(request_id(&retry), Err(ActionError::PickExpired));
    assert_eq!(
        desk.notice(),
        Some(Notice::Refused(ActionError::PickExpired))
    );
    assert_eq!(desk.composer().outgoing().unwrap().picks, sent.picks);
}

#[test]
fn definite_precommit_failure_keeps_the_picked_operation_and_original_delivery() {
    let mut desk = desk_with("a", "look");
    let now = std::time::Instant::now();
    desk.set_now(now);
    desk.composer_mut()
        .set_enter_during_turn(EnterDuringTurn::Steer);
    let element =
        serde_json::from_value(serde_json::json!({"tag":"main","selector":":root"})).unwrap();
    desk.composer_mut()
        .buffer_mut()
        .insert_chip(ChipKind::PageElement(element));
    let (_, attempt) = desk.submit(Phase::Turn, Press::Enter);
    let first = message_of(&attempt);
    assert_eq!(first.delivery, DeliveryMode::Steer);
    desk.answer(request_id(&attempt), Err(ActionError::Failed));
    assert_eq!(desk.notice(), Some(Notice::Refused(ActionError::Failed)));
    assert!(desk.retry_after().is_none());
    desk.set_now(now + super::desk::REPEAT_SAFE_FOR + std::time::Duration::from_secs(1));

    let (_, retry) = desk.submit(Phase::Idle, Press::Enter);
    let repeated = message_of(&retry);
    assert!(repeated.repeat);
    assert_eq!(repeated.client_id, first.client_id);
    assert_eq!(repeated.delivery, first.delivery);
    assert_eq!(repeated.picks, first.picks);

    desk.answer(request_id(&retry), Err(ActionError::PickExpired));
    desk.composer_mut().buffer_mut().select_all();
    desk.composer_mut().buffer_mut().insert("an edited draft");
    desk.edited(false);
    let (_, changed) = desk.submit(Phase::Idle, Press::Enter);
    let fresh = message_of(&changed);
    assert_ne!(fresh.client_id, first.client_id);
    assert!(fresh.picks.is_empty());
    assert!(!fresh.repeat);
}

#[test]
fn a_native_pick_stays_a_token_at_the_end_of_a_long_reopened_draft() {
    let mut composer = typed(&"a".repeat(super::draft::TOKEN_SCAN_BYTES / 2));
    let pick =
        serde_json::from_value(serde_json::json!({"tag":"main","selector":":root"})).unwrap();
    composer
        .buffer_mut()
        .insert_chip(ChipKind::PageElement(pick));
    let draft = composer.draft();
    assert_eq!(draft.token_chips(), [&draft.chips[0]]);
}

#[test]
fn the_ninth_element_preserves_the_draft_and_requests_no_send() {
    let mut desk = desk_with("a", "look");
    let pick: navak_ipc::PreviewPickedElement =
        serde_json::from_value(serde_json::json!({"tag":"main","selector":":root"})).unwrap();
    for _ in 0..navak_core::preview::MAX_PICKED_ELEMENTS {
        assert!(desk.can_add_page_element());
        desk.composer_mut()
            .buffer_mut()
            .insert_chip(ChipKind::PageElement(pick.clone()));
    }
    assert!(!desk.can_add_page_element());
    assert_eq!(desk.notice(), Some(Notice::Held(Hold::TooManyPicks)));
    // Older drafts could already contain more than the new selection limit.
    desk.composer_mut()
        .buffer_mut()
        .insert_chip(ChipKind::PageElement(pick));
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter),
        (Decision::Hold(Hold::TooManyPicks), None)
    );
    assert_eq!(desk.composer().buffer().chips().len(), 9);
}

#[test]
fn an_engine_without_repeatable_sends_keeps_the_second_press() {
    let mut desk = desk_with("a", "старый движок");
    let request = sent_request(&mut desk, Phase::Idle);
    // The bridge sent it the old way: a lost answer is `Unknown`.
    desk.answer(request, Err(ActionError::Unknown));
    assert_eq!(desk.retry_after(), None);
    assert_eq!(
        desk.retry(Phase::Idle),
        None,
        "an old engine would queue it twice"
    );
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Hold(Hold::Unconfirmed)
    );
}

#[test]
fn an_id_the_engine_holds_for_another_message_is_not_used_again() {
    let mut desk = desk_with("a", "текст");
    let (_, first) = desk.submit(Phase::Idle, Press::Enter);
    let id = client_id(&first);
    let request = first
        .map(|r| r.request)
        .unwrap_or(crate::engine::RequestId(0));
    desk.answer(request, Err(ActionError::IdTaken));
    assert_eq!(desk.notice(), Some(Notice::Refused(ActionError::IdTaken)));
    let (_, again) = desk.submit(Phase::Idle, Press::Enter);
    assert_ne!(client_id(&again), id);
}

#[test]
fn a_lost_message_of_a_session_left_repeats_when_it_opens_again() {
    let mut desk = desk_with("a", "в пути");
    let (_, first) = desk.submit(Phase::Idle, Press::Enter);
    let id = client_id(&first);
    let _ = desk.switch(Some(session("b")));
    let request = first
        .map(|r| r.request)
        .unwrap_or(crate::engine::RequestId(0));
    assert_eq!(
        desk.answer(request, Err(ActionError::Lost)),
        Answered::Parked
    );
    assert_eq!(
        desk.retry(Phase::Idle),
        None,
        "session b has nothing to repeat"
    );
    let _ = desk.switch(Some(session("a")));
    assert_eq!(desk.notice(), Some(Notice::Retrying));
    assert_eq!(client_id(&desk.retry(Phase::Idle)), id);
}

/// The message of a request.
fn message_of(request: &Option<crate::engine::ActionRequest>) -> crate::engine::Message {
    match request.as_ref().map(|request| &request.action) {
        Some(crate::engine::SessionAction::Send(message)) => message.clone(),
        other => panic!("not a message: {other:?}"),
    }
}

fn request_id(request: &Option<crate::engine::ActionRequest>) -> crate::engine::RequestId {
    request
        .as_ref()
        .map_or(crate::engine::RequestId(0), |r| r.request)
}

/// A message sent from `desk` whose answer was lost.
fn lost(desk: &mut Desk) -> String {
    let (_, first) = desk.submit(Phase::Idle, Press::Enter);
    desk.answer(request_id(&first), Err(ActionError::Lost));
    client_id(&first)
}

#[test]
fn every_attempt_under_an_unresolved_id_says_it_is_a_repeat() {
    let mut desk = desk_with("a", "повтор");
    let (_, first) = desk.submit(Phase::Idle, Press::Enter);
    assert!(
        !message_of(&first).repeat,
        "the first attempt may go the old way"
    );
    desk.answer(request_id(&first), Err(ActionError::Lost));
    let automatic = desk.retry(Phase::Idle);
    assert!(
        message_of(&automatic).repeat,
        "a repeat that may fall back to a send without its id can queue the message twice"
    );
    desk.answer(request_id(&automatic), Err(ActionError::Lost));
    let (_, manual) = desk.submit(Phase::Idle, Press::Enter);
    assert!(
        message_of(&manual).repeat,
        "a manual repeat that may fall back to a send without its id can queue the message twice"
    );
}

#[test]
fn a_repeat_an_old_engine_cannot_recognise_asks_before_sending_again() {
    let mut desk = desk_with("a", "старый движок после обрыва");
    lost(&mut desk);
    let again = desk.retry(Phase::Idle);
    // The bridge refused to send it without its id.
    desk.answer(request_id(&again), Err(ActionError::Unknown));
    assert_eq!(desk.notice(), Some(Notice::Unknown));
    assert_eq!(desk.retry(Phase::Idle), None);
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Hold(Hold::Unconfirmed)
    );
}

#[test]
fn a_manual_repeat_that_finds_no_connection_keeps_the_first_id() {
    let mut desk = desk_with("a", "без связи");
    let id = lost(&mut desk);
    let (_, manual) = desk.submit(Phase::Idle, Press::Enter);
    assert_eq!(client_id(&manual), id);
    desk.answer(request_id(&manual), Err(ActionError::Unavailable));
    let (_, next) = desk.submit(Phase::Idle, Press::Enter);
    assert_eq!(
        client_id(&next),
        id,
        "a repeat with no connection forgot the id the first attempt may be queued under"
    );
}

#[test]
fn an_unresolved_message_older_than_the_engine_remembers_is_not_repeated_silently() {
    let start = std::time::Instant::now();
    let mut desk = desk_with("a", "давно");
    desk.set_now(start);
    let id = lost(&mut desk);
    desk.set_now(start + super::desk::REPEAT_SAFE_FOR + std::time::Duration::from_secs(1));
    assert_eq!(desk.retry_after(), None, "an expired id repeated by itself");
    assert_eq!(desk.retry(Phase::Idle), None);
    assert_eq!(desk.notice(), Some(Notice::Unknown));
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Hold(Hold::Unconfirmed),
        "Enter repeated an expired id without asking"
    );
    let (_, confirmed) = desk.submit(Phase::Idle, Press::Enter);
    assert_ne!(client_id(&confirmed), id);
}

#[test]
fn the_repeats_of_one_message_stay_bounded_across_reconnects_and_switches() {
    let mut desk = desk_with("a", "ограничено");
    lost(&mut desk);
    let mut automatic = 0;
    for round in 0..40 {
        if let Some(again) = desk.retry(Phase::Idle) {
            automatic += 1;
            desk.answer(again.request, Err(ActionError::Lost));
        }
        if round % 2 == 0 {
            desk.link_back();
        } else {
            let _ = desk.switch(Some(session("b")));
            let _ = desk.switch(Some(session("a")));
        }
    }
    assert_eq!(
        automatic,
        super::desk::MAX_RETRIES,
        "reconnects and switches gave the message more repeats"
    );
}

#[test]
fn a_repeat_keeps_the_delivery_of_the_first_attempt() {
    let mut desk = desk_with("a", "после хода");
    let (_, first) = desk.submit(Phase::Turn, Press::Enter);
    assert_eq!(message_of(&first).delivery, DeliveryMode::AfterTurn);
    desk.answer(request_id(&first), Err(ActionError::Lost));
    let (decision, manual) = desk.submit(Phase::Turn, Press::CtrlEnter);
    assert_eq!(client_id(&manual), client_id(&first));
    assert_eq!(
        message_of(&manual).delivery,
        DeliveryMode::AfterTurn,
        "the same id went with another delivery"
    );
    assert!(matches!(
        decision,
        Decision::Send {
            delivery: DeliveryMode::AfterTurn,
            ..
        }
    ));
}

#[test]
fn a_conflict_on_a_repeat_keeps_the_id_of_the_unresolved_message() {
    let mut desk = desk_with("a", "конфликт");
    let id = lost(&mut desk);
    let (_, manual) = desk.submit(Phase::Idle, Press::Enter);
    // The engine's `conflict` without a recognisable reason.
    desk.answer(request_id(&manual), Err(ActionError::Busy));
    let (_, next) = desk.submit(Phase::Idle, Press::Enter);
    assert_eq!(
        client_id(&next),
        id,
        "an unexplained conflict dropped the id the first attempt may be queued under"
    );
}

#[test]
fn an_upload_finishing_after_a_switch_lands_in_the_parked_draft_and_the_message_carries_it() {
    let mut desk = desk_with("a", "с файлом");
    let id = desk
        .composer_mut()
        .attachments_mut()
        .add("note.txt", 4, AttachmentKind::File)
        .expect("added");
    desk.composer_mut()
        .attachments_mut()
        .start(id)
        .expect("started");
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Hold(Hold::AttachmentsPending)
    );
    let _ = desk.switch(Some(session("b")));
    assert!(desk.attachment_done(&session("a"), id, Ok("att-1".to_owned())));
    let _ = desk.switch(Some(session("a")));
    let (_, request) = desk.submit(Phase::Idle, Press::Enter);
    assert_eq!(message_of(&request).attachments, ["att-1"]);
}

#[test]
fn a_refused_upload_holds_the_message_until_it_is_removed() {
    let mut desk = desk_with("a", "текст");
    let id = desk
        .composer_mut()
        .attachments_mut()
        .add("big.bin", 0, AttachmentKind::File)
        .expect("added");
    assert!(desk.attachment_done(&session("a"), id, Err(Refusal::TooLarge)));
    assert_eq!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Hold(Hold::AttachmentRefused)
    );
    desk.composer_mut()
        .attachments_mut()
        .remove(id)
        .expect("removed");
    assert!(matches!(
        desk.submit(Phase::Idle, Press::Enter).0,
        Decision::Send { .. }
    ));
    assert!(
        !desk.attachment_done(&session("a"), id, Ok("late".to_owned())),
        "a late answer for a removed attachment finds nothing"
    );
}

#[test]
fn drafts_read_back_go_to_their_sessions_and_never_over_typed_text() {
    let mut desk = desk_with("a", "уже набрано");
    let read = vec![
        (
            session("a"),
            Draft {
                text: "старое".to_owned(),
                ..Draft::default()
            },
        ),
        (
            session("b"),
            Draft {
                text: "черновик b".to_owned(),
                ..Draft::default()
            },
        ),
    ];
    assert_eq!(
        desk.preload(read),
        None,
        "the open field had text: it stays"
    );
    assert_eq!(desk.composer().buffer().text(), "уже набрано");
    assert_eq!(
        desk.parked_draft(&session("b")).map(|d| d.text).as_deref(),
        Some("черновик b")
    );
    let saved = desk.drafts(1024);
    assert_eq!(saved.len(), 2, "{saved:?}");

    let mut fresh = Desk::new();
    let _ = fresh.switch(Some(session("a")));
    let back = fresh.preload(vec![(
        session("a"),
        Draft {
            text: "вернулся".to_owned(),
            ..Draft::default()
        },
    )]);
    assert_eq!(back.map(|d| d.text), Some("вернулся".to_owned()));
    assert_eq!(fresh.composer().buffer().text(), "вернулся");
}

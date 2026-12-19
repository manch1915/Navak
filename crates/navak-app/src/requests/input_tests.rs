//! A request whose input the announcement left out: refusing only until the
//! whole input is read, allowing by the usual rules after; a read that
//! failed says why; a read that answers late lands nowhere.

use std::time::Instant;

use navak_core::model::SessionId;
use navak_core::request::{PendingRequest, RequestClosed, RequestId, RequestKind};
use serde_json::{Value, json};

use super::Requests;
use super::answer::{Incomplete, PermissionChoice, blocked, permission_answer, subject};
use super::guard::{ACTIVATION_DELAY, Guard};
use super::input::{InputFailure, InputFetch};
use super::shown::{ShownLine, input_lines};
use crate::engine::ActionError;

const LINES: usize = 4_000;

fn sid(id: &str) -> SessionId {
    SessionId(id.to_owned())
}

fn rid(id: &str) -> RequestId {
    RequestId(id.to_owned())
}

/// A file write of about 200 KiB, as the agent would run it.
fn big_input() -> Value {
    let content: Vec<String> = (0..LINES)
        .map(|n| format!("line {n:05}: the quick brown fox jumps over the lazy dog"))
        .collect();
    json!({"file_path": "C:\\work\\big.txt", "content": content.join("\n")})
}

/// The request as announced: input `null`, its size only.
fn announced(id: &str, session: &str) -> PendingRequest {
    PendingRequest {
        id: rid(id),
        session_id: sid(session),
        kind: RequestKind::Permission,
        tool_name: "Write".to_owned(),
        display_name: None,
        description: None,
        tool_use_id: None,
        input: Value::Null,
        input_bytes: serde_json::to_vec(&big_input()).map_or(0, |b| b.len() as u64),
        suggestions: Vec::new(),
        allowed_decisions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        opened_at: 1,
    }
}

fn current(requests: &Requests, session: &str) -> PendingRequest {
    requests
        .current(&sid(session))
        .map(|entry| entry.request.clone())
        .expect("a request is shown")
}

fn may(request: &PendingRequest, choice: &PermissionChoice) -> bool {
    permission_answer(request, choice, blocked(&subject(request))).is_some()
}

#[test]
fn a_left_out_input_can_be_allowed_only_once_it_arrived_whole() {
    let mut requests = Requests::new();
    requests.opened(announced("w", "a"));
    let shown = current(&requests, "a");
    assert!(
        shown.input_bytes > 64 * 1024,
        "past what the announcement carries"
    );
    assert_eq!(blocked(&subject(&shown)), Some(Incomplete::LeftOut));
    assert!(!may(&shown, &PermissionChoice::AllowOnce));
    assert!(may(&shown, &PermissionChoice::Deny(String::new())));
    assert!(may(&shown, &PermissionChoice::Cancel));

    let ticket = requests.begin_input(&sid("a"), &rid("w")).expect("read");
    assert_eq!(requests.begin_input(&sid("a"), &rid("w")), None, "one read");
    assert_eq!(
        requests.input_fetch(&rid("w")),
        Some(InputFetch::Loading(ticket))
    );
    // Still loading: refusing only.
    assert!(!may(&current(&requests, "a"), &PermissionChoice::AllowOnce));

    assert!(requests.input_arrived(ticket, &rid("w"), big_input()));
    assert_eq!(requests.input_fetch(&rid("w")), Some(InputFetch::Loaded));
    let shown = current(&requests, "a");
    let what = subject(&shown);
    assert_eq!(blocked(&what), None);
    assert!(may(&shown, &PermissionChoice::AllowOnce));

    // Every line of the input is in the viewer, none cut short.
    let lines = input_lines(&what, None);
    let texts: Vec<&str> = lines.lines.iter().filter_map(ShownLine::text).collect();
    for n in 0..LINES {
        let want = format!("line {n:05}: the quick brown fox jumps over the lazy dog");
        assert!(
            texts.iter().any(|text| text.starts_with(&want)),
            "line {n} is missing"
        );
    }
    assert!(lines.text_lines > LINES);
}

#[test]
fn a_failed_read_leaves_refusing_only_and_says_why() {
    for (error, want) in [
        (ActionError::TooLarge, InputFailure::TooLarge),
        (ActionError::Rejected, InputFailure::OldEngine),
        (ActionError::Unavailable, InputFailure::NoLink),
        (ActionError::NotFound, InputFailure::Closed),
        (ActionError::Failed, InputFailure::Failed),
    ] {
        let mut requests = Requests::new();
        requests.opened(announced("w", "a"));
        let ticket = requests.begin_input(&sid("a"), &rid("w")).expect("read");
        assert_eq!(requests.input_failed(ticket, error), Some(rid("w")));
        assert_eq!(
            requests.input_fetch(&rid("w")),
            Some(InputFetch::Failed(want))
        );
        let shown = current(&requests, "a");
        assert!(!may(&shown, &PermissionChoice::AllowOnce), "{want:?}");
        assert!(may(&shown, &PermissionChoice::Deny(String::new())));
        assert_eq!(
            requests.begin_input(&sid("a"), &rid("w")),
            None,
            "{want:?}: not asked again on its own"
        );
        // A late answer of the failed read does not bring the input.
        assert!(!requests.input_arrived(ticket, &rid("w"), big_input()));
        assert!(current(&requests, "a").input.is_null());
    }
}

#[test]
fn a_read_without_a_link_is_asked_again_with_the_fresh_list() {
    let mut requests = Requests::new();
    requests.opened(announced("w", "a"));
    requests.opened(announced("x", "b"));
    let lost = requests.begin_input(&sid("a"), &rid("w")).expect("read");
    let large = requests.begin_input(&sid("b"), &rid("x")).expect("read");
    requests.input_failed(lost, ActionError::Unavailable);
    requests.input_failed(large, ActionError::TooLarge);
    requests.replace(vec![announced("w", "a"), announced("x", "b")]);
    assert_eq!(requests.input_fetch(&rid("w")), None);
    assert!(requests.begin_input(&sid("a"), &rid("w")).is_some());
    assert_eq!(
        requests.input_fetch(&rid("x")),
        Some(InputFetch::Failed(InputFailure::TooLarge)),
        "too large stays too large"
    );
}

#[test]
fn a_read_input_survives_a_fresh_list_that_leaves_it_out_again() {
    let mut requests = Requests::new();
    requests.opened(announced("w", "a"));
    let ticket = requests.begin_input(&sid("a"), &rid("w")).expect("read");
    assert!(requests.input_arrived(ticket, &rid("w"), big_input()));
    requests.replace(vec![announced("w", "a")]);
    assert_eq!(current(&requests, "a").input, big_input());
    assert_eq!(requests.input_fetch(&rid("w")), Some(InputFetch::Loaded));
}

#[test]
fn an_input_that_comes_after_its_request_closed_lands_nowhere() {
    let mut requests = Requests::new();
    requests.opened(announced("w", "a"));
    let ticket = requests.begin_input(&sid("a"), &rid("w")).expect("read");
    assert!(requests.closed(&sid("a"), &rid("w"), RequestClosed::CancelledByAgent));
    assert_eq!(requests.input_fetch(&rid("w")), None, "nothing kept");
    // The next request of the session takes its place on the card.
    requests.opened(announced("w2", "a"));
    assert!(!requests.input_arrived(ticket, &rid("w"), big_input()));
    assert!(!requests.input_arrived(ticket, &rid("w2"), big_input()));
    assert!(current(&requests, "a").input.is_null());
    assert_eq!(requests.input_fetch(&rid("w2")), None);

    // An input loaded and then closed goes with its request.
    let ticket = requests.begin_input(&sid("a"), &rid("w2")).expect("read");
    assert!(requests.input_arrived(ticket, &rid("w2"), big_input()));
    requests.forget_session(&sid("a"));
    assert_eq!(requests.input_fetch(&rid("w2")), None);
    assert_eq!(requests.total(), 0);
}

#[test]
fn an_input_read_the_card_gave_up_lands_nowhere() {
    // The user switched to another session while the read was under way:
    // the card gave it up, so its answer is not taken, here or anywhere.
    let mut requests = Requests::new();
    requests.opened(announced("w", "a"));
    requests.opened(announced("x", "b"));
    let given_up = requests.begin_input(&sid("a"), &rid("w")).expect("read");
    requests.abandon_input(given_up);
    let other = requests.begin_input(&sid("b"), &rid("x")).expect("read");
    assert!(!requests.input_arrived(given_up, &rid("w"), big_input()));
    assert!(
        !requests.input_arrived(given_up, &rid("x"), big_input()),
        "a ticket of one request never fills another"
    );
    assert!(current(&requests, "a").input.is_null());
    assert!(current(&requests, "b").input.is_null());
    assert_eq!(
        requests.input_fetch(&rid("x")),
        Some(InputFetch::Loading(other))
    );
    assert_eq!(requests.input_failed(given_up, ActionError::Failed), None);

    // Back on the first session: read anew, and that read is taken.
    let again = requests
        .begin_input(&sid("a"), &rid("w"))
        .expect("read anew");
    assert_ne!(again, given_up);
    assert!(requests.input_arrived(again, &rid("w"), big_input()));
    assert!(!current(&requests, "a").input.is_null());
}

#[test]
fn a_request_whose_input_came_with_it_is_not_read_again() {
    let mut requests = Requests::new();
    let mut small = announced("s", "a");
    small.input = json!({"file_path": "a.txt", "content": "x"});
    small.input_bytes = 40;
    requests.opened(small);
    assert_eq!(requests.begin_input(&sid("a"), &rid("s")), None);
    assert_eq!(
        requests.begin_input(&sid("b"), &rid("s")),
        None,
        "only in its own session"
    );
}

#[test]
fn a_null_input_from_the_engine_is_no_input() {
    let mut requests = Requests::new();
    requests.opened(announced("w", "a"));
    let ticket = requests.begin_input(&sid("a"), &rid("w")).expect("read");
    assert!(!requests.input_arrived(ticket, &rid("w"), Value::Null));
    assert_eq!(
        requests.input_fetch(&rid("w")),
        Some(InputFetch::Failed(InputFailure::Failed))
    );
    assert!(!may(&current(&requests, "a"), &PermissionChoice::AllowOnce));
}

#[test]
fn a_card_whose_input_arrives_holds_presses_back_again() {
    let start = Instant::now();
    let mut guard = Guard::new();
    let id = rid("w");
    guard.show(Some(&id), start);
    let later = start + ACTIVATION_DELAY * 3;
    assert!(guard.allows(&id, later, false));
    guard.press(later);
    let generation = guard.generation();
    guard.content_changed(later);
    assert!(
        !guard.allows(&id, later, false),
        "the allow buttons just appeared"
    );
    assert!(
        !guard.click(&id, later),
        "a press from before does not click"
    );
    assert_ne!(guard.generation(), generation);
    assert!(guard.allows(&id, later + ACTIVATION_DELAY, false));
}

use std::time::{Duration, Instant};

use navak_core::model::SessionId;
use navak_core::request::{
    PendingRequest, QuestionAnswer, RequestClosed, RequestDecision, RequestId, RequestKind,
};
use serde_json::json;

use super::answer::{
    Destination, PermissionChoice, Picked, blocked, question_answer, questions, remember_options,
    session_rule, subject,
};
use super::guard::{ACTIVATION_DELAY, Guard};
use super::keys::{CardAction, KEYS, Scope, action_for, keys_for};
use super::{EntryState, Notice, Refusal, Requests};
use crate::engine::ActionError;

fn sid(id: &str) -> SessionId {
    SessionId(id.to_owned())
}

fn rid(id: &str) -> RequestId {
    RequestId(id.to_owned())
}

fn request(id: &str, session: &str, opened_at: i64) -> PendingRequest {
    PendingRequest {
        id: rid(id),
        session_id: sid(session),
        kind: RequestKind::Permission,
        tool_name: "Bash".to_owned(),
        display_name: Some("Bash".to_owned()),
        description: None,
        tool_use_id: None,
        input: json!({"command": "touch a.txt && rm -rf build"}),
        input_bytes: 40,
        suggestions: Vec::new(),
        allowed_decisions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        opened_at,
    }
}

/// The answer as a card that shows the whole input gives it.
fn permission_answer(
    request: &PendingRequest,
    choice: &PermissionChoice,
) -> Option<navak_core::request::RequestAnswer> {
    super::answer::permission_answer(request, choice, blocked(&subject(request)))
}

fn shown(requests: &Requests, session: &str) -> Option<String> {
    requests
        .current(&sid(session))
        .map(|entry| entry.request.id.0.clone())
}

#[test]
fn a_session_shows_its_oldest_request_first_and_counts_the_rest() {
    let mut requests = Requests::new();
    assert!(requests.opened(request("r1", "a", 1)));
    assert!(requests.opened(request("r2", "b", 2)));
    assert!(requests.opened(request("r3", "a", 3)));
    assert_eq!(shown(&requests, "a").as_deref(), Some("r1"));
    assert_eq!(requests.position(&sid("a")), Some((1, 2)));
    assert_eq!(requests.position(&sid("b")), Some((1, 1)));
    assert_eq!(requests.position(&sid("c")), None);
    assert_eq!(requests.total(), 3);
    let ticket = requests.begin(&sid("a"), &rid("r1")).expect("current");
    assert_eq!(requests.finish(ticket, Ok(())), Some(sid("a")));
    assert_eq!(shown(&requests, "a").as_deref(), Some("r3"));
    assert_eq!(requests.position(&sid("a")), Some((1, 1)));
}

#[test]
fn an_answer_goes_only_to_the_request_shown_and_only_once() {
    let mut requests = Requests::new();
    requests.opened(request("r1", "a", 1));
    requests.opened(request("r2", "a", 2));
    assert_eq!(
        requests.begin(&sid("a"), &rid("r2")),
        Err(Refusal::NotCurrent),
        "the second request is not on screen yet"
    );
    assert_eq!(
        requests.begin(&sid("b"), &rid("r1")),
        Err(Refusal::NotOpen),
        "an answer is tied to the request's own session"
    );
    let ticket = requests.begin(&sid("a"), &rid("r1")).expect("current");
    assert_eq!(
        requests.begin(&sid("a"), &rid("r1")),
        Err(Refusal::Answering),
        "a second press while the first answer is on its way"
    );
    assert_eq!(
        requests.current(&sid("a")).map(|entry| entry.state),
        Some(EntryState::Answering(ticket))
    );
}

#[test]
fn a_late_answer_to_a_closed_request_never_lands_on_the_next_one() {
    let mut requests = Requests::new();
    requests.opened(request("r1", "a", 1));
    requests.opened(request("r2", "a", 2));
    // The agent withdrew r1 while the user looked at it.
    assert!(requests.closed(&sid("a"), &rid("r1"), RequestClosed::CancelledByAgent));
    assert_eq!(requests.notice(&sid("a")), Some(Notice::WithdrawnByAgent));
    // The press meant for r1 arrives now.
    assert_eq!(requests.begin(&sid("a"), &rid("r1")), Err(Refusal::NotOpen));
    assert_eq!(
        requests.current(&sid("a")).map(|entry| entry.state),
        Some(EntryState::Open),
        "r2 is untouched"
    );
    // A late `opened` of r1 (or a stale list) does not bring it back.
    assert!(!requests.opened(request("r1", "a", 1)));
    requests.replace(vec![request("r1", "a", 1), request("r2", "a", 2)]);
    assert_eq!(requests.count(&sid("a")), 1);
}

#[test]
fn an_answer_the_engine_refused_rolls_back_and_says_why() {
    let mut requests = Requests::new();
    requests.opened(request("r1", "a", 1));
    let ticket = requests.begin(&sid("a"), &rid("r1")).expect("current");
    requests.finish(ticket, Err(ActionError::Rejected));
    assert_eq!(
        requests.current(&sid("a")).map(|entry| entry.state),
        Some(EntryState::Open)
    );
    assert_eq!(
        requests.notice(&sid("a")),
        Some(Notice::Refused(ActionError::Rejected))
    );
    // It can be answered again; the notice goes with the new answer.
    let again = requests.begin(&sid("a"), &rid("r1")).expect("open again");
    assert_ne!(again, ticket);
    assert_eq!(requests.notice(&sid("a")), None);
    // An outcome of the old ticket finds nothing.
    assert_eq!(requests.finish(ticket, Ok(())), None);
    assert_eq!(requests.count(&sid("a")), 1);
}

#[test]
fn a_conflict_means_the_request_closed_before_the_answer() {
    let mut requests = Requests::new();
    requests.opened(request("r1", "a", 1));
    let ticket = requests.begin(&sid("a"), &rid("r1")).expect("current");
    requests.finish(ticket, Err(ActionError::Busy));
    assert_eq!(requests.count(&sid("a")), 0);
    assert_eq!(requests.notice(&sid("a")), Some(Notice::AnsweredElsewhere));
}

#[test]
fn a_lost_answer_stays_unsure_until_the_engines_list_says() {
    let mut requests = Requests::new();
    requests.opened(request("r1", "a", 1));
    let ticket = requests.begin(&sid("a"), &rid("r1")).expect("current");
    requests.finish(ticket, Err(ActionError::Unknown));
    assert_eq!(
        requests.current(&sid("a")).map(|entry| entry.state),
        Some(EntryState::Unsure)
    );
    assert_eq!(
        requests.begin(&sid("a"), &rid("r1")),
        Err(Refusal::Answering),
        "it may have been answered: no second answer on a guess"
    );
    // After reconnecting, the engine still lists it: the answer was lost.
    requests.replace(vec![request("r1", "a", 1)]);
    assert_eq!(
        requests.current(&sid("a")).map(|entry| entry.state),
        Some(EntryState::Open)
    );
    assert_eq!(requests.notice(&sid("a")), None);
    // Or it does not: it was answered.
    let ticket = requests.begin(&sid("a"), &rid("r1")).expect("open again");
    requests.finish(ticket, Err(ActionError::Unknown));
    requests.replace(Vec::new());
    assert_eq!(requests.count(&sid("a")), 0);
}

#[test]
fn a_list_keeps_an_answer_on_its_way() {
    let mut requests = Requests::new();
    requests.opened(request("r1", "a", 1));
    let ticket = requests.begin(&sid("a"), &rid("r1")).expect("current");
    requests.replace(vec![request("r1", "a", 1), request("r2", "b", 2)]);
    assert_eq!(
        requests.current(&sid("a")).map(|entry| entry.state),
        Some(EntryState::Answering(ticket))
    );
    assert_eq!(requests.finish(ticket, Ok(())), Some(sid("a")));
    assert_eq!(requests.total(), 1);
}

#[test]
fn a_close_names_its_reason_and_only_closes_in_its_own_session() {
    let mut requests = Requests::new();
    requests.opened(request("r1", "a", 1));
    assert!(!requests.closed(&sid("b"), &rid("r1"), RequestClosed::TurnStopped));
    assert_eq!(requests.count(&sid("a")), 1);
    for (reason, notice) in [
        (RequestClosed::TurnStopped, Some(Notice::TurnStopped)),
        (RequestClosed::ProcessEnded, Some(Notice::ProcessEnded)),
        (RequestClosed::Answered, Some(Notice::AnsweredElsewhere)),
        (RequestClosed::SessionDeleted, None),
    ] {
        let mut requests = Requests::new();
        requests.opened(request("r1", "a", 1));
        assert!(requests.closed(&sid("a"), &rid("r1"), reason));
        assert_eq!(requests.notice(&sid("a")), notice, "{reason:?}");
    }
    // Our own answer closing it says nothing.
    let mut requests = Requests::new();
    requests.opened(request("r1", "a", 1));
    let ticket = requests.begin(&sid("a"), &rid("r1")).expect("current");
    assert!(requests.closed(&sid("a"), &rid("r1"), RequestClosed::Answered));
    assert_eq!(requests.notice(&sid("a")), None);
    assert_eq!(requests.finish(ticket, Ok(())), None, "already closed");
}

#[test]
fn a_new_request_clears_the_last_ones_notice_but_not_a_lost_answer() {
    let mut requests = Requests::new();
    requests.opened(request("r1", "a", 1));
    requests.closed(&sid("a"), &rid("r1"), RequestClosed::CancelledByAgent);
    assert_eq!(requests.notice(&sid("a")), Some(Notice::WithdrawnByAgent));
    requests.opened(request("r2", "a", 2));
    assert_eq!(requests.notice(&sid("a")), None);
    let ticket = requests.begin(&sid("a"), &rid("r2")).expect("current");
    requests.finish(ticket, Err(ActionError::Unknown));
    requests.opened(request("r3", "a", 3));
    assert_eq!(requests.notice(&sid("a")), Some(Notice::Unsure));
}

#[test]
fn waiting_sessions_come_longest_waiting_first() {
    let mut requests = Requests::new();
    requests.opened(request("r1", "late", 30));
    requests.opened(request("r2", "early", 10));
    requests.opened(request("r3", "late", 5));
    requests.opened(request("r4", "mid", 20));
    assert_eq!(
        requests.waiting_sessions(),
        vec![sid("late"), sid("early"), sid("mid")]
    );
    requests.forget_session(&sid("late"));
    assert_eq!(requests.waiting_sessions(), vec![sid("early"), sid("mid")]);
    assert!(!requests.opened(request("r1", "late", 30)));
}

fn with_suggestions(suggestions: Vec<serde_json::Value>) -> PendingRequest {
    let mut request = request("r", "a", 1);
    request.suggestions = suggestions
        .into_iter()
        .map(navak_core::request::Suggestion::raw)
        .collect();
    request
}

#[test]
fn for_the_session_shows_exactly_the_one_rule_the_agent_offered() {
    // The live form from Claude Code 2.1.302 (`docs/protocol-claude.md` 4.11).
    let live = with_suggestions(vec![
        json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"touch a.txt && rm -rf build"}],"behavior":"allow","destination":"localSettings"}),
        json!({"type":"addDirectories","directories":["C:\\tmp"],"destination":"session"}),
        json!({"type":"setMode","mode":"acceptEdits","destination":"session"}),
    ]);
    assert_eq!(
        session_rule(&live),
        Some(vec!["Bash(touch a.txt && rm -rf build)".to_owned()])
    );
    assert_eq!(
        remember_options(&live),
        vec![super::answer::Remember {
            index: 0,
            rules: vec!["Bash(touch a.txt && rm -rf build)".to_owned()],
            destination: Destination::Local,
        }]
    );
    let session = permission_answer(&live, &PermissionChoice::AllowSession).expect("offered");
    assert_eq!(session.decision, RequestDecision::AllowSession);
    assert_eq!(session.suggestion, None);
    let always = permission_answer(&live, &PermissionChoice::AllowAlways(0)).expect("offered");
    assert_eq!(always.decision, RequestDecision::AllowOnce);
    assert_eq!(always.suggestion, Some(0));
    assert_eq!(
        permission_answer(&live, &PermissionChoice::AllowAlways(1)),
        None,
        "adding folders is not a rule for this call"
    );

    // Only a mode change or folders: nothing to remember.
    let mode_only = with_suggestions(vec![
        json!({"type":"setMode","mode":"acceptEdits","destination":"session"}),
    ]);
    assert_eq!(session_rule(&mode_only), None);
    assert_eq!(
        permission_answer(&mode_only, &PermissionChoice::AllowSession),
        None
    );
    assert!(remember_options(&mode_only).is_empty());

    // Two rules: the engine would refuse, so it is not offered.
    let two = with_suggestions(vec![
        json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"behavior":"allow","destination":"localSettings"}),
        json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"npm run:*"}],"behavior":"allow","destination":"userSettings"}),
    ]);
    assert_eq!(session_rule(&two), None);
    assert_eq!(remember_options(&two).len(), 2);

    // A rule for another tool, or one for the whole tool, is not this call's.
    let other = with_suggestions(vec![
        json!({"type":"addRules","rules":[{"toolName":"Write","ruleContent":"src/**"}],"behavior":"allow","destination":"localSettings"}),
        json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"  "}],"behavior":"allow","destination":"localSettings"}),
        json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"curl:*"}],"behavior":"deny","destination":"localSettings"}),
    ]);
    assert_eq!(session_rule(&other), None);
    assert!(remember_options(&other).is_empty());
}

#[test]
fn a_refusal_carries_the_reason_only_when_written() {
    let request = request("r", "a", 1);
    let deny = permission_answer(
        &request,
        &PermissionChoice::Deny("  Не здесь.  ".to_owned()),
    )
    .expect("always offered");
    assert_eq!(deny.decision, RequestDecision::Deny);
    assert_eq!(deny.message.as_deref(), Some("Не здесь."));
    let bare = permission_answer(&request, &PermissionChoice::Deny("   ".to_owned()))
        .expect("always offered");
    assert_eq!(bare.message, None);
    let cancel = permission_answer(&request, &PermissionChoice::Cancel).expect("always offered");
    assert_eq!(cancel.decision, RequestDecision::Cancel);
    let once = permission_answer(&request, &PermissionChoice::AllowOnce).expect("always offered");
    assert_eq!(once.decision, RequestDecision::AllowOnce);
    assert_eq!(once.updated_input, None, "the call runs as asked");
}

#[test]
fn the_subject_is_whole_however_long() {
    let mut long = request("r", "a", 1);
    let command = format!("echo {} && rm -rf /", "x".repeat(5000));
    long.input = json!({"command": &command, "description": "d"});
    assert_eq!(subject(&long).command.as_deref(), Some(command.as_str()));

    let mut edit = request("r", "a", 1);
    edit.tool_name = "Edit".to_owned();
    edit.input =
        json!({"file_path": "C:\\Users\\me\\.ssh\\config", "old_string": "a", "new_string": "b"});
    assert_eq!(
        subject(&edit).path.as_deref(),
        Some("C:\\Users\\me\\.ssh\\config")
    );

    let mut blocked = request("r", "a", 1);
    blocked.input = json!({"x": 1});
    blocked.blocked_path = Some("D:\\outside".to_owned());
    assert_eq!(subject(&blocked).path.as_deref(), Some("D:\\outside"));

    let mut left_out = request("r", "a", 1);
    left_out.input = serde_json::Value::Null;
    left_out.input_bytes = 100_000;
    assert_eq!(
        subject(&left_out).incomplete,
        Some(super::answer::Incomplete::LeftOut)
    );

    let mut other = request("r", "a", 1);
    other.input = json!({"server": "github", "args": [1, 2]});
    assert_eq!(
        subject(&other).rest,
        vec![
            ("server".to_owned(), "github".to_owned()),
            ("args".to_owned(), "[1,2]".to_owned())
        ]
    );
}

fn question_request() -> PendingRequest {
    let mut request = request("q", "a", 1);
    request.kind = RequestKind::Question;
    request.tool_name = "AskUserQuestion".to_owned();
    request.input = json!({"questions": [
        {"question": "Какую базу берём?", "header": "База", "multiSelect": false,
         "options": [{"label": "Postgres", "description": "надёжно"}, {"label": "SQLite"}]},
        {"question": "Что проверить?", "header": "Проверки", "multiSelect": true,
         "options": [{"label": "Тесты"}, {"label": "Линтер"}, {"label": "Тесты"}]},
        {"question": "Какую базу берём?", "options": [{"label": "x"}]},
        {"header": "без текста", "options": []}
    ]});
    request
}

#[test]
fn questions_are_read_in_order_without_repeats() {
    let read = questions(&question_request());
    assert_eq!(read.len(), 2);
    assert_eq!(read[0].text, "Какую базу берём?");
    assert_eq!(read[0].header.as_deref(), Some("База"));
    assert!(!read[0].multiple);
    assert_eq!(read[0].options[0].description.as_deref(), Some("надёжно"));
    assert!(read[1].multiple);
    assert_eq!(read[1].options.len(), 2, "a repeated label is one option");
}

#[test]
fn answers_take_the_form_the_engine_expects() {
    let read = questions(&question_request());
    let single_and_many = question_answer(
        &read,
        &[
            Picked {
                options: vec![1],
                other: None,
            },
            Picked {
                options: vec![0, 1],
                other: Some("  ".to_owned()),
            },
        ],
    )
    .expect("answered");
    assert_eq!(single_and_many.decision, RequestDecision::AllowOnce);
    let answers = single_and_many.answers.expect("answers");
    assert_eq!(
        answers.get("Какую базу берём?"),
        Some(&QuestionAnswer::One("SQLite".to_owned()))
    );
    assert_eq!(
        answers.get("Что проверить?"),
        Some(&QuestionAnswer::Many(vec![
            "Тесты".to_owned(),
            "Линтер".to_owned()
        ]))
    );

    // Free text on a single choice replaces the option; on a multiple one
    // it joins them.
    let other = question_answer(
        &read,
        &[
            Picked {
                options: vec![0],
                other: Some("Своя: ClickHouse".to_owned()),
            },
            Picked {
                options: Vec::new(),
                other: Some("Ничего, всё проверено".to_owned()),
            },
        ],
    )
    .and_then(|answer| answer.answers)
    .expect("answered");
    assert_eq!(
        other.get("Какую базу берём?"),
        Some(&QuestionAnswer::One("Своя: ClickHouse".to_owned()))
    );
    assert_eq!(
        other.get("Что проверить?"),
        Some(&QuestionAnswer::Many(vec![
            "Ничего, всё проверено".to_owned()
        ]))
    );

    // A question left without an answer: nothing goes.
    assert_eq!(
        question_answer(
            &read,
            &[
                Picked {
                    options: vec![0],
                    other: None
                },
                Picked::default()
            ]
        ),
        None
    );
    assert_eq!(question_answer(&read, &[Picked::default()]), None);
}

#[test]
fn a_new_card_ignores_presses_until_the_delay_and_held_keys_always() {
    let start = Instant::now();
    let mut guard = Guard::new();
    let r1 = rid("r1");
    assert!(!guard.allows(&r1, start, false), "nothing shown");
    guard.show(Some(&r1), start);
    assert!(
        !guard.allows(&r1, start, false),
        "the press that came with the card"
    );
    assert!(!guard.allows(&r1, start + ACTIVATION_DELAY / 2, false));
    assert!(guard.allows(&r1, start + ACTIVATION_DELAY, false));
    assert!(
        !guard.allows(&r1, start + Duration::from_secs(5), true),
        "a held key repeats, it does not decide"
    );
    assert!(
        !guard.allows(&rid("r0"), start + Duration::from_secs(5), false),
        "a press for another request"
    );
    // A redraw of the same request does not restart the clock.
    guard.show(Some(&r1), start + Duration::from_secs(1));
    assert!(guard.allows(&r1, start + Duration::from_secs(1), false));
    // The next request starts its own.
    let r2 = rid("r2");
    let next = start + Duration::from_secs(2);
    guard.show(Some(&r2), next);
    assert!(!guard.allows(&r2, next + Duration::from_millis(10), false));
    assert_eq!(guard.ready_at(), Some(next + ACTIVATION_DELAY));
    // Back from another session: the card is new to the eye again.
    guard.reshow(next + Duration::from_secs(3));
    assert!(!guard.allows(&r2, next + Duration::from_secs(3), false));
    guard.show(None, next);
    assert_eq!(guard.ready_at(), None);
}

#[test]
fn the_key_table_has_no_conflicts_and_enter_in_the_reason_never_allows() {
    for (index, entry) in KEYS.iter().enumerate() {
        assert!(
            gpui_kit::Keystroke::parse(entry.keys).is_ok(),
            "{}",
            entry.keys
        );
        for other in &KEYS[index + 1..] {
            assert!(
                !(entry.keys == other.keys && entry.scope == other.scope),
                "{} is bound twice in {:?}",
                entry.keys,
                entry.scope
            );
        }
    }
    assert_eq!(
        action_for("enter", Scope::ReasonField),
        Some(CardAction::Deny)
    );
    assert!(
        KEYS.iter()
            .filter(|entry| entry.scope == Scope::ReasonField)
            .all(|entry| !matches!(
                entry.action,
                CardAction::AllowOnce | CardAction::AllowSession | CardAction::AllowAlways
            ))
    );
    assert_eq!(keys_for(CardAction::AllowOnce), Some("enter"));
    assert_eq!(action_for("q", Scope::Card), None);
    assert!(gpui_kit::Keystroke::parse(super::keys::TO_CARD).is_ok());
}

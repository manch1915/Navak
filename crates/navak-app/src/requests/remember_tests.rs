//! "Remember" on a request card: what it offers, what it promises in words,
//! that it is never the default or under `Enter`, and that a refusal of the
//! engine is said as such while the request stays open.

use navak_core::model::SessionId;
use navak_core::request::{PendingRequest, RequestDecision, RequestId, RequestKind};
use serde_json::{Value, json};

use super::answer::{
    Incomplete, Reach, RememberChoice, blocked, remember_answer, remember_reach, subject,
};
use super::keys::{CardAction, Focus, KEYS, Scope, key_action};
use super::{EntryState, Notice, Requests};
use crate::engine::ActionError;

fn request(tool: &str, kind: RequestKind, input: Value) -> PendingRequest {
    PendingRequest {
        id: RequestId("r1".to_owned()),
        session_id: SessionId("s".to_owned()),
        kind,
        tool_name: tool.to_owned(),
        display_name: None,
        description: None,
        tool_use_id: None,
        input_bytes: serde_json::to_vec(&input).map_or(0, |b| b.len() as u64),
        input,
        suggestions: Vec::new(),
        allowed_decisions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        opened_at: 1,
    }
}

fn reach(request: &PendingRequest) -> Option<Reach> {
    remember_reach(request, &subject(request))
}

const ALLOW_SESSION: RememberChoice = RememberChoice {
    allow: true,
    session: true,
};
const DENY_PROJECT: RememberChoice = RememberChoice {
    allow: false,
    session: false,
};

#[test]
fn a_command_a_file_and_an_mcp_tool_can_be_remembered_by_name() {
    let command = request(
        "Bash",
        RequestKind::Permission,
        json!({"command": "cargo build --release"}),
    );
    assert_eq!(reach(&command), Some(Reach::Command));
    let file = request(
        "Write",
        RequestKind::Permission,
        json!({"file_path": r"C:\work\a.rs", "content": "x"}),
    );
    assert_eq!(reach(&file), Some(Reach::File(r"C:\work\a.rs".to_owned())));
    let mcp = request(
        "mcp__telegram__get_chats",
        RequestKind::Permission,
        json!({"limit": 5}),
    );
    assert_eq!(
        reach(&mcp),
        Some(Reach::Mcp("telegram/get_chats".to_owned()))
    );
}

#[test]
fn a_whole_tool_a_question_and_a_plan_are_never_offered_to_remember() {
    // Nothing narrower than the tool itself to name: the engine would make
    // a rule for every call of it, wider than what the owner saw.
    let search = request("WebSearch", RequestKind::Permission, json!({"query": "x"}));
    assert_eq!(reach(&search), None);
    let question = request(
        "AskUserQuestion",
        RequestKind::Question,
        json!({"questions": []}),
    );
    assert_eq!(reach(&question), None);
    let plan = request("ExitPlanMode", RequestKind::Plan, json!({"plan": "do it"}));
    assert_eq!(reach(&plan), None);
}

#[test]
fn allowing_with_remember_needs_the_whole_input_on_the_card() {
    let mut left_out = request("Bash", RequestKind::Permission, json!({"command": "ls"}));
    left_out.input = Value::Null;
    left_out.input_bytes = 100_000;
    let what = subject(&left_out);
    assert_eq!(blocked(&what), Some(Incomplete::LeftOut));
    assert_eq!(
        remember_answer(&left_out, &what, ALLOW_SESSION, "", blocked(&what)),
        None,
        "an allow the owner could not read must not become a standing rule"
    );
}

#[test]
fn a_remembered_refusal_carries_the_reason_written_on_the_card() {
    let command = request(
        "Bash",
        RequestKind::Permission,
        json!({"command": "rm -rf build"}),
    );
    let what = subject(&command);
    let answer = remember_answer(&command, &what, DENY_PROJECT, "  not here  ", None);
    let answer = answer.expect("a refusal of a command can be remembered");
    assert_eq!(answer.decision, RequestDecision::Deny);
    assert_eq!(answer.message.as_deref(), Some("not here"));
    let allow = remember_answer(&command, &what, ALLOW_SESSION, "ignored", None)
        .expect("an allow of a shown command can be remembered");
    assert_eq!(allow.decision, RequestDecision::AllowOnce);
    assert_eq!(allow.message, None);
}

#[test]
fn the_scopes_are_the_protocol_s() {
    assert_eq!(ALLOW_SESSION.scope(), navak_ipc::RememberScope::Session);
    assert_eq!(DENY_PROJECT.scope(), navak_ipc::RememberScope::Project);
}

#[test]
fn remember_is_never_under_enter_space_or_a_focused_default() {
    for entry in KEYS {
        if entry.action.remember().is_some() {
            assert!(
                !matches!(entry.keys, "enter" | "space" | "y"),
                "{} must not remember",
                entry.keys
            );
        }
    }
    for keys in ["enter", "space", "y"] {
        let action = key_action(keys, Focus::Card);
        assert!(
            action.is_none_or(|action| action.remember().is_none()),
            "{keys} on the card"
        );
    }
    // Focus on "Deny" never turns into a remembered allow.
    assert_eq!(
        key_action("enter", Focus::Button(CardAction::Deny)),
        Some(CardAction::Deny)
    );
}

#[test]
fn each_remember_key_says_what_it_keeps() {
    let find = |keys: &str| {
        KEYS.iter()
            .find(|entry| entry.keys == keys && entry.scope == Scope::Card)
            .map(|entry| entry.action)
    };
    assert_eq!(find("r"), Some(CardAction::RememberAllowSession));
    assert_eq!(find("shift-r"), Some(CardAction::RememberAllowProject));
    assert_eq!(find("d"), Some(CardAction::RememberDenySession));
    assert_eq!(find("shift-d"), Some(CardAction::RememberDenyProject));
    assert_eq!(
        CardAction::RememberDenyProject.remember(),
        Some(DENY_PROJECT)
    );
    assert_eq!(CardAction::AllowOnce.remember(), None);
}

#[test]
fn a_refused_remember_says_so_and_leaves_the_request_open() {
    let mut requests = Requests::new();
    let session = SessionId("s".to_owned());
    let id = RequestId("r1".to_owned());
    assert!(requests.opened(request(
        "Bash",
        RequestKind::Permission,
        json!({"command": "git push"}),
    )));
    let ticket = requests.begin(&session, &id).expect("the shown request");
    requests.mark_remembering(ticket);
    requests.finish(ticket, Err(ActionError::Rejected));
    assert_eq!(requests.notice(&session), Some(Notice::RememberRefused));
    let entry = requests.current(&session).expect("still open");
    assert_eq!(entry.state, EntryState::Open);
}

#[test]
fn a_plain_refused_answer_keeps_its_own_notice() {
    let mut requests = Requests::new();
    let session = SessionId("s".to_owned());
    let id = RequestId("r1".to_owned());
    assert!(requests.opened(request(
        "Bash",
        RequestKind::Permission,
        json!({"command": "ls"}),
    )));
    let ticket = requests.begin(&session, &id).expect("the shown request");
    requests.finish(ticket, Err(ActionError::Rejected));
    assert_eq!(
        requests.notice(&session),
        Some(Notice::Refused(ActionError::Rejected))
    );
}

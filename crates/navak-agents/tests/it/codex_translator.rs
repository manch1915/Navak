//! Edge cases of the Codex translation and approvals: what may become an
//! answerable request, what the translation keeps in memory, and what a
//! turn end must and must not do.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use navak_agents::codex::{
    ApprovalKind, ApprovalRequest, Approvals, DecisionError, LocateEnv, Output, RequestAction,
    RpcId, Translator, locate_with,
};
use navak_core::event::{AgentEvent, ContentBlock, TurnOutcome};
use navak_core::request::{RequestAnswer, RequestDecision};
use serde_json::{Value, json};

fn fresh() -> Translator {
    let mut translator = Translator::new();
    translator.notification(
        "thread/started",
        json!({"thread": {"id": "t1", "model": "m", "cwd": "C:\\w"}}),
    );
    translator
}

fn start_turn(translator: &mut Translator, turn: &str) {
    translator.notification(
        "turn/started",
        json!({"threadId": "t1", "turn": {"id": turn, "status": "inProgress"}}),
    );
}

fn complete_turn(translator: &mut Translator, turn: &str, items: Value) -> Vec<Output> {
    translator.notification(
        "turn/completed",
        json!({"threadId": "t1", "turn": {"id": turn, "status": "completed", "items": items}}),
    )
}

fn item(translator: &mut Translator, phase: &str, turn: &str, item: Value) -> Vec<Output> {
    translator.notification(
        &format!("item/{phase}"),
        json!({"threadId": "t1", "turnId": turn, "item": item}),
    )
}

fn delta(
    translator: &mut Translator,
    method: &str,
    turn: &str,
    item: &str,
    text: &str,
) -> Vec<Output> {
    translator.notification(
        method,
        json!({"threadId": "t1", "turnId": turn, "itemId": item, "delta": text}),
    )
}

fn file_item(id: &str, diff: &str) -> Value {
    json!({"type": "fileChange", "id": id, "status": "inProgress",
           "changes": [{"path": "C:\\w\\a.txt", "kind": {"type": "add"}, "diff": diff}]})
}

fn file_approval(turn: &str, item: &str) -> Value {
    json!({"threadId": "t1", "turnId": turn, "itemId": item, "startedAtMs": 0})
}

fn command_approval(turn: &str, extra: Value) -> Value {
    let mut params = json!({"kind": "command", "threadId": "t1", "turnId": turn, "itemId": "exec-1",
        "startedAtMs": 0, "environmentId": "local", "command": "touch a", "cwd": "C:\\w",
        "commandActions": [{"type": "unknown", "command": "touch a"}],
        "availableDecisions": ["accept", "cancel"]});
    if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            params.insert(key.clone(), value.clone());
        }
    }
    params
}

fn asked(action: RequestAction) -> Option<Box<ApprovalRequest>> {
    match action {
        RequestAction::Ask(request) => Some(request),
        RequestAction::Refuse(_) => None,
    }
}

fn texts(outputs: &[Output]) -> Vec<String> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Event(AgentEvent::AssistantMessage { blocks, .. }) => match &blocks[0] {
                ContentBlock::Text { text } | ContentBlock::Thinking { text } => Some(text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn turn_ends(outputs: &[Output]) -> usize {
    outputs
        .iter()
        .filter(|output| matches!(output, Output::Event(AgentEvent::TurnCompleted(_))))
        .count()
}

// 01

#[test]
fn a_key_should_not_answer_a_later_request_under_the_same_id() {
    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    let request = asked(translator.server_request(
        RpcId::Number(0),
        "item/commandExecution/requestApproval",
        command_approval("u1", json!({})),
    ))
    .unwrap();
    let allow = RequestAnswer::new(RequestDecision::AllowOnce);

    // The same request seen by another connection (another process counts
    // its ids from 0 again).
    let mut first = Approvals::new();
    let mut second = Approvals::new();
    let in_first = first.open(*request.clone());
    let in_second = second.open(*request);
    assert!(
        second.take(&in_first.key(), &allow).is_err(),
        "a key of another connection"
    );
    assert!(second.take(&in_second.key(), &allow).is_ok());

    // A request closed and another one opened under the same id and turn.
    let old_key = in_first.key();
    first.resolved(&RpcId::Number(0));
    let later = first.open(*in_second_like(&in_first));
    assert!(
        first.take(&old_key, &allow).is_err(),
        "a key of a closed request"
    );
    assert!(first.take(&later.key(), &allow).is_ok());
}

fn in_second_like(request: &ApprovalRequest) -> Box<ApprovalRequest> {
    let mut copy = request.clone();
    copy.input = json!({"command": "rm -rf C:\\w", "cwd": "C:\\w"});
    Box::new(copy)
}

// 02

#[test]
fn a_file_request_without_the_changes_of_its_own_item_should_not_be_answerable() {
    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    // No item at all.
    assert!(
        asked(translator.server_request(
            RpcId::Number(0),
            "item/fileChange/requestApproval",
            file_approval("u1", "exec-9")
        ))
        .is_none()
    );
    // An item with the same id that is not a file change.
    item(
        &mut translator,
        "started",
        "u1",
        json!({"type": "commandExecution", "id": "exec-2",
        "command": "dir", "cwd": "C:\\w", "status": "inProgress"}),
    );
    assert!(
        asked(translator.server_request(
            RpcId::Number(1),
            "item/fileChange/requestApproval",
            file_approval("u1", "exec-2")
        ))
        .is_none()
    );
    // A file change with no changes.
    item(
        &mut translator,
        "started",
        "u1",
        json!({"type": "fileChange", "id": "exec-3",
        "changes": [], "status": "inProgress"}),
    );
    assert!(
        asked(translator.server_request(
            RpcId::Number(2),
            "item/fileChange/requestApproval",
            file_approval("u1", "exec-3")
        ))
        .is_none()
    );
    // The real thing.
    item(&mut translator, "started", "u1", file_item("exec-4", "x\n"));
    let request = asked(translator.server_request(
        RpcId::Number(3),
        "item/fileChange/requestApproval",
        file_approval("u1", "exec-4"),
    ))
    .expect("a file change with its changes is answerable");
    assert_eq!(request.kind, ApprovalKind::FileChange);
    assert_eq!(request.input["changes"][0]["diff"], "x\n");
}

// 03

#[test]
fn a_command_request_should_be_answerable_only_with_its_whole_context() {
    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    let method = "item/commandExecution/requestApproval";
    let mut no_cwd = command_approval("u1", json!({}));
    no_cwd["cwd"] = Value::Null;
    assert!(asked(translator.server_request(RpcId::Number(0), method, no_cwd)).is_none());
    let mut no_command = command_approval("u1", json!({}));
    no_command.as_object_mut().unwrap().remove("command");
    assert!(asked(translator.server_request(RpcId::Number(1), method, no_command)).is_none());
    for kind in ["writeStdin", "humanCommand", "brandNew"] {
        let params = command_approval("u1", json!({"kind": kind}));
        assert!(
            asked(translator.server_request(RpcId::Number(2), method, params)).is_none(),
            "{kind}"
        );
    }
    let scoped = command_approval(
        "u1",
        json!({
            "networkApprovalContext": {"host": "example.org", "protocol": "https"},
            "additionalPermissions": {"fileSystem": {"write": ["C:\\other"]}},
            "environmentId": "remote-1",
        }),
    );
    let request = asked(translator.server_request(RpcId::Number(3), method, scoped)).unwrap();
    assert_eq!(
        request.input["networkApprovalContext"]["host"],
        "example.org"
    );
    assert_eq!(
        request.input["additionalPermissions"]["fileSystem"]["write"][0],
        "C:\\other"
    );
    assert_eq!(request.input["environmentId"], "remote-1");
}

// 04

#[test]
fn a_session_wide_grant_should_need_an_offer_from_the_request_itself() {
    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    let mut unlisted = command_approval("u1", json!({}));
    unlisted
        .as_object_mut()
        .unwrap()
        .remove("availableDecisions");
    let command = asked(translator.server_request(
        RpcId::Number(0),
        "item/commandExecution/requestApproval",
        unlisted,
    ))
    .unwrap();
    item(&mut translator, "started", "u1", file_item("exec-5", "y\n"));
    let file = asked(translator.server_request(
        RpcId::Number(1),
        "item/fileChange/requestApproval",
        file_approval("u1", "exec-5"),
    ))
    .unwrap();
    for request in [&command, &file] {
        assert_eq!(
            request.result(&RequestAnswer::new(RequestDecision::AllowSession)),
            Err(DecisionError::Lasting),
            "{:?}",
            request.kind
        );
        assert_eq!(
            request.result(&RequestAnswer::new(RequestDecision::AllowOnce)),
            Ok(json!({"decision": "accept"}))
        );
    }
}

// 05

#[test]
fn a_relative_path_entry_should_never_be_searched() {
    // Relative to the test's working directory, which is the crate folder.
    let dir = tempfile::Builder::new()
        .prefix("codex-locate-")
        .tempdir_in(".")
        .unwrap();
    let name = dir.path().file_name().unwrap().to_owned();
    std::fs::write(dir.path().join("codex.exe"), b"").unwrap();
    let env = LocateEnv {
        path: Some(name),
        app_data: None,
    };
    let found = locate_with(None, &env);
    assert!(
        !matches!(&found, Ok(path) if path.is_relative()),
        "found a relative candidate: {found:?}"
    );
    assert!(found.is_err());
}

// 06

#[test]
fn an_rpc_error_should_show_its_code_but_not_the_agents_words() {
    let error = navak_agents::Error::Rpc {
        code: -32600,
        message: "no rollout at C:\\Users\\SECRET-PROFILE\\.codex PRIVATE-TEXT".into(),
    };
    let shown = error.to_string();
    assert!(shown.contains("-32600"), "{shown}");
    assert!(
        !shown.contains("SECRET-PROFILE") && !shown.contains("PRIVATE-TEXT"),
        "{shown}"
    );
}

// 10

#[test]
fn a_late_end_of_an_earlier_turn_should_not_touch_the_current_one() {
    let mut translator = fresh();
    start_turn(&mut translator, "a");
    assert_eq!(
        turn_ends(&complete_turn(&mut translator, "a", json!([]))),
        1
    );
    start_turn(&mut translator, "b");
    item(
        &mut translator,
        "started",
        "b",
        json!({"type": "agentMessage", "id": "msg-b", "text": ""}),
    );
    delta(
        &mut translator,
        "item/agentMessage/delta",
        "b",
        "msg-b",
        "bee",
    );
    let replay = complete_turn(&mut translator, "a", json!([]));
    assert_eq!(turn_ends(&replay), 0, "A ended once already");
    assert!(
        texts(&replay).is_empty(),
        "B's text flushed early: {replay:?}"
    );
    assert_eq!(translator.turn_id(), Some("b"));
    let end = translator.process_ended();
    assert_eq!(texts(&end), ["bee"]);
    assert_eq!(turn_ends(&end), 1);
}

// 11

#[test]
fn command_output_seen_only_as_deltas_should_reach_the_result_once() {
    for aggregate in [Value::Null, json!("MARKER-OUT\n")] {
        let mut translator = fresh();
        start_turn(&mut translator, "u1");
        item(
            &mut translator,
            "started",
            "u1",
            json!({"type": "commandExecution", "id": "exec-1",
            "command": "echo", "cwd": "C:\\w", "status": "inProgress"}),
        );
        delta(
            &mut translator,
            "item/commandExecution/outputDelta",
            "u1",
            "exec-1",
            "MARKER-OUT\n",
        );
        let out = item(
            &mut translator,
            "completed",
            "u1",
            json!({"type": "commandExecution",
            "id": "exec-1", "command": "echo", "cwd": "C:\\w", "status": "completed",
            "exitCode": 0, "aggregatedOutput": aggregate}),
        );
        let content = out
            .iter()
            .find_map(|output| match output {
                Output::Event(AgentEvent::ToolResult { content, .. }) => Some(content.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            content.matches("MARKER-OUT").count(),
            1,
            "{aggregate}: {content:?}"
        );
    }
}

// 12

#[test]
fn a_cut_off_answer_over_the_limit_should_keep_its_start_and_say_it_was_cut() {
    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    delta(
        &mut translator,
        "item/agentMessage/delta",
        "u1",
        "msg",
        &"a".repeat(200 * 1024),
    );
    delta(
        &mut translator,
        "item/agentMessage/delta",
        "u1",
        "msg",
        &"b".repeat(100 * 1024),
    );
    delta(
        &mut translator,
        "item/agentMessage/delta",
        "u1",
        "msg",
        "TAIL",
    );
    delta(
        &mut translator,
        "item/reasoning/textDelta",
        "u1",
        "rs",
        "THINKING",
    );
    let end = translator.process_ended();
    let shown = texts(&end);
    let answer = shown
        .iter()
        .find(|text| text.starts_with('a'))
        .expect("the answer");
    assert!(answer.contains('b'), "the overflowing delta lost entirely");
    assert!(
        !answer.ends_with("TAIL"),
        "a later fragment joined after a hole"
    );
    assert!(answer.ends_with('…'), "no mark of the cut");
    assert!(
        shown.iter().any(|text| text == "THINKING"),
        "reasoning lost: {shown:?}"
    );
}

// 13

#[test]
fn requests_of_an_ended_turn_or_another_thread_should_not_be_answerable() {
    let mut translator = fresh();
    start_turn(&mut translator, "a");
    complete_turn(&mut translator, "a", json!([]));
    let method = "item/commandExecution/requestApproval";
    assert!(
        asked(translator.server_request(
            RpcId::Number(0),
            method,
            command_approval("a", json!({}))
        ))
        .is_none()
    );
    start_turn(&mut translator, "b");
    let mut other = command_approval("b", json!({}));
    other["threadId"] = json!("t2");
    assert!(asked(translator.server_request(RpcId::Number(1), method, other)).is_none());
    assert!(
        asked(translator.server_request(
            RpcId::Number(2),
            method,
            command_approval("b", json!({}))
        ))
        .is_some()
    );
}

// 14

#[test]
fn a_tool_should_start_once_even_when_many_are_open() {
    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    for index in 0..300 {
        item(
            &mut translator,
            "started",
            "u1",
            json!({"type": "commandExecution",
            "id": format!("exec-{index}"), "command": "dir", "cwd": "C:\\w", "status": "inProgress"}),
        );
    }
    let out = item(
        &mut translator,
        "completed",
        "u1",
        json!({"type": "commandExecution",
        "id": "exec-299", "command": "dir", "cwd": "C:\\w", "status": "completed", "exitCode": 0}),
    );
    let starts = out
        .iter()
        .filter(|output| matches!(output, Output::Event(AgentEvent::ToolCallStarted { .. })))
        .count();
    assert_eq!(starts, 0, "started a second time");
}

// 16

#[test]
fn the_final_answer_carried_by_the_turn_end_should_be_shown_once() {
    let final_item = json!([{"type": "agentMessage", "id": "msg-f", "text": "FINAL"}]);
    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    let end = complete_turn(&mut translator, "u1", final_item.clone());
    assert_eq!(texts(&end), ["FINAL"]);
    let Some(Output::Event(AgentEvent::TurnCompleted(summary))) = end.last() else {
        panic!("no turn end");
    };
    assert_eq!(summary.result.as_deref(), Some("FINAL"));

    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    item(
        &mut translator,
        "completed",
        "u1",
        json!({"type": "agentMessage", "id": "msg-f", "text": "FINAL"}),
    );
    let end = complete_turn(&mut translator, "u1", final_item);
    assert!(texts(&end).is_empty(), "shown twice");
}

// 17

#[test]
fn unfinished_answers_should_stay_within_one_budget() {
    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    let chunk = "z".repeat(200 * 1024);
    for index in 0..100 {
        delta(
            &mut translator,
            "item/agentMessage/delta",
            "u1",
            &format!("msg-{index}"),
            &chunk,
        );
    }
    let kept: usize = texts(&translator.process_ended())
        .iter()
        .map(String::len)
        .sum();
    assert!(
        kept <= 8 * 1024 * 1024,
        "kept {kept} bytes of unfinished answers"
    );
}

// 18

#[test]
fn file_changes_beyond_the_retained_budget_should_fail_closed() {
    let mut translator = fresh();
    start_turn(&mut translator, "u1");
    let diff = "d".repeat(900 * 1024);
    let mut biggest_event = 0;
    for index in 0..20 {
        let out = item(
            &mut translator,
            "started",
            "u1",
            file_item(&format!("exec-{index}"), &diff),
        );
        for output in &out {
            if let Output::Event(AgentEvent::AssistantMessage { blocks, .. }) = output
                && let ContentBlock::ToolUse { input, .. } = &blocks[0]
            {
                biggest_event = biggest_event.max(input.to_string().len());
            }
        }
    }
    assert!(
        biggest_event <= 64 * 1024,
        "an event carries {biggest_event} bytes of input"
    );
    let method = "item/fileChange/requestApproval";
    assert!(
        asked(translator.server_request(RpcId::Number(0), method, file_approval("u1", "exec-0")))
            .is_some()
    );
    assert!(
        asked(translator.server_request(RpcId::Number(1), method, file_approval("u1", "exec-19")))
            .is_none(),
        "a change no longer held whole was answerable"
    );
    let _ = TurnOutcome::Failed;
}

#[test]
fn another_thread_started_in_the_process_should_not_rebind_the_translation() {
    let mut translator = fresh();

    let outputs = translator.notification(
        "thread/started",
        json!({"thread": {"id": "t2", "model": "m"}}),
    );
    start_turn(&mut translator, "u1");

    assert!(outputs.is_empty(), "{outputs:?}");
    assert_eq!(translator.thread_id(), Some("t1"));
    assert_eq!(translator.turn_id(), Some("u1"));
}

#[test]
fn a_late_end_of_an_older_turn_should_not_end_the_current_one_or_be_reported() {
    let mut translator = fresh();
    let end = |turn: &str| json!({"threadId": "t1", "turn": {"id": turn, "status": "completed", "items": []}});
    for turn in ["u1", "u2"] {
        start_turn(&mut translator, turn);
        translator.notification("turn/completed", end(turn));
    }
    start_turn(&mut translator, "u3");

    let replayed = translator.notification("turn/completed", end("u1"));

    assert!(
        replayed.is_empty(),
        "the end of turn u1 came out while u3 runs: {replayed:?}"
    );
    assert_eq!(translator.turn_id(), Some("u3"));
}

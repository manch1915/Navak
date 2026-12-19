//! Behaviour of the Codex translation on real, sanitized `codex app-server`
//! recordings (`tests/fixtures/codex/`, made by `record.py` with Codex
//! 0.173.0). `<name>.jsonl` is what the server wrote, `<name>.stdin.jsonl`
//! what the client sent.

use std::path::PathBuf;

use navak_agents::codex::{
    ApprovalKind, ApprovalRequest, Incoming, Output, RequestAction, RpcId, Translator, classify,
};
use navak_core::event::{AgentEvent, ContentBlock, TurnOutcome, TurnSummary};
use navak_core::limits::{LimitWindow, LimitsUpdate};
use navak_core::request::{RequestAnswer, RequestDecision};
use serde_json::Value;

const FIXTURES: [&str; 10] = [
    "cmd_accept",
    "cmd_decline",
    "cmd_cancel",
    "edit_accept",
    "interrupt",
    "steer",
    "image",
    "fork",
    "turn_error",
    "resume_unknown",
];

fn lines(name: &str) -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/codex")
        .join(format!("{name}.jsonl"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Everything the server wrote, sorted.
#[derive(Default)]
struct Replay {
    outputs: Vec<Output>,
    responses: Vec<(RpcId, Value)>,
    errors: Vec<(Option<RpcId>, i64, String)>,
}

fn replay(name: &str) -> Replay {
    let mut translator = Translator::new();
    let mut replay = Replay::default();
    for (index, line) in lines(name).iter().enumerate() {
        let incoming =
            classify(line).unwrap_or_else(|err| panic!("{name}.jsonl:{}: {err}", index + 1));
        match incoming {
            Incoming::Response { id, result } => replay.responses.push((id, result)),
            Incoming::Error { id, error } => replay.errors.push((id, error.code, error.message)),
            Incoming::Notification { method, params } => {
                replay
                    .outputs
                    .extend(translator.notification(&method, params));
            }
            Incoming::Request { id, method, params } => {
                match translator.server_request(id.clone(), &method, params) {
                    RequestAction::Ask(request) => replay.outputs.push(Output::Request(request)),
                    RequestAction::Refuse(_) => {
                        replay.outputs.push(Output::RequestRefused { id, method })
                    }
                }
            }
        }
    }
    replay
}

fn events(outputs: &[Output]) -> Vec<&AgentEvent> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Event(event) => Some(event),
            _ => None,
        })
        .collect()
}

fn turn_end(outputs: &[Output]) -> &TurnSummary {
    let ends: Vec<&TurnSummary> = events(outputs)
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::TurnCompleted(summary) => Some(summary),
            _ => None,
        })
        .collect();
    assert_eq!(ends.len(), 1, "one turn end");
    ends[0]
}

fn requests(outputs: &[Output]) -> Vec<&ApprovalRequest> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Request(request) => Some(request.as_ref()),
            _ => None,
        })
        .collect()
}

/// The `result` lines the client sent, by id.
fn sent_results(name: &str) -> Vec<(RpcId, Value)> {
    lines(&format!("{name}.stdin"))
        .iter()
        .filter_map(|line| {
            let value: Value = serde_json::from_str(line).ok()?;
            let id = serde_json::from_value(value.get("id")?.clone()).ok()?;
            Some((id, value.get("result")?.clone()))
        })
        .collect()
}

#[test]
fn every_fixture_line_should_be_a_json_rpc_message_and_no_method_unknown() {
    for name in FIXTURES {
        let replay = replay(name);
        let unknown: Vec<&AgentEvent> = events(&replay.outputs)
            .into_iter()
            .filter(|event| matches!(event, AgentEvent::Unknown { .. }))
            .collect();
        assert!(unknown.is_empty(), "{name}: {unknown:?}");
        assert!(
            !replay
                .outputs
                .iter()
                .any(|output| matches!(output, Output::RequestRefused { .. })),
            "{name}: a real request was refused"
        );
    }
}

#[test]
fn a_thread_start_should_report_the_session() {
    let replay = replay("cmd_accept");
    let AgentEvent::SessionStarted(info) = events(&replay.outputs)[0] else {
        panic!("the first event is not the session");
    };
    assert_eq!(info.session_id, "b0000000-0000-4000-8000-5df057659eba");
    assert_eq!(info.model, "gpt-6-luna");
    assert_eq!(info.cli_version, "0.173.0");
    assert!(info.cwd.ends_with("\\ws"));
}

#[test]
fn an_accepted_command_should_show_the_call_the_request_and_a_clean_result() {
    let replay = replay("cmd_accept");
    let all = events(&replay.outputs);
    let started = all
        .iter()
        .position(|event| matches!(event, AgentEvent::ToolCallStarted { name, .. } if name == "commandExecution"))
        .expect("tool call");
    let AgentEvent::ToolCallStarted { id, .. } = all[started] else {
        unreachable!()
    };
    assert!(matches!(
        all[started + 1],
        AgentEvent::AssistantMessage { blocks, .. }
            if matches!(&blocks[0], ContentBlock::ToolUse { input, .. }
                if input["command"].as_str().is_some_and(|c| c.contains("Set-Content")))
    ));
    let asked = requests(&replay.outputs);
    assert_eq!(asked.len(), 1);
    let request = asked[0];
    assert_eq!(request.kind, ApprovalKind::Command);
    assert_eq!(
        &request.item_id, id,
        "the request names the item of the call"
    );
    assert_eq!(request.id, RpcId::Number(0));
    assert_eq!(request.command_kind.as_deref(), Some("command"));
    assert!(request.reason.is_some());
    // Codex proposed an execpolicy amendment; Codex would keep it beyond this call, so it
    // is not offered.
    assert!(request.suggestions.is_empty(), "{:?}", request.suggestions);
    assert!(matches!(
        all.iter().find(|event| matches!(event, AgentEvent::ToolResult { .. })),
        Some(AgentEvent::ToolResult { is_error: false, tool_use_id, .. }) if tool_use_id == id
    ));
    let end = turn_end(&replay.outputs);
    assert_eq!(end.outcome, TurnOutcome::Completed);
    assert_eq!(end.result.as_deref(), Some("done"));
    assert_eq!(
        end.id.as_deref(),
        Some("b0000000-0000-4000-8000-b432e621c628")
    );
    assert_eq!(end.total_cost_usd, None, "Codex reports no cost");
}

#[test]
fn a_declined_command_should_fail_its_call_and_let_the_agent_answer() {
    let replay = replay("cmd_decline");
    assert!(events(&replay.outputs).iter().any(|event| matches!(
        event,
        AgentEvent::ToolResult { is_error: true, content, .. } if content == "declined"
    )));
    let end = turn_end(&replay.outputs);
    assert_eq!(end.outcome, TurnOutcome::Completed);
    assert!(
        end.result
            .as_deref()
            .is_some_and(|text| text.contains("rejected"))
    );
}

#[test]
fn a_cancelled_command_should_end_the_turn_interrupted() {
    let replay = replay("cmd_cancel");
    let end = turn_end(&replay.outputs);
    assert_eq!(end.outcome, TurnOutcome::Interrupted);
    assert_eq!(end.terminal_reason.as_deref(), Some("interrupted"));
}

#[test]
fn the_recorded_answers_should_be_what_navak_builds_for_the_three_decisions() {
    for (name, decision) in [
        ("cmd_accept", RequestDecision::AllowOnce),
        ("cmd_decline", RequestDecision::Deny),
        ("cmd_cancel", RequestDecision::Cancel),
        ("edit_accept", RequestDecision::AllowOnce),
    ] {
        let replay = replay(name);
        let request = requests(&replay.outputs)[0];
        let built = request
            .result(&RequestAnswer::new(decision))
            .unwrap_or_else(|err| panic!("{name}: {err}"));
        let sent = sent_results(name);
        assert_eq!(sent, [(request.id.clone(), built)], "{name}");
    }
}

#[test]
fn a_file_change_request_should_carry_the_changes_of_its_item() {
    let replay = replay("edit_accept");
    let request = requests(&replay.outputs)[0];
    assert_eq!(request.kind, ApprovalKind::FileChange);
    assert_eq!(request.tool_name(), "fileChange");
    let changes = request.input["changes"].as_array().expect("changes");
    assert_eq!(changes.len(), 1);
    assert!(
        changes[0]["path"]
            .as_str()
            .is_some_and(|path| path.ends_with("notes.txt"))
    );
    assert_eq!(changes[0]["diff"], "navak-edit\n");
    assert!(request.suggestions.is_empty());
    assert!(events(&replay.outputs).iter().any(|event| matches!(
        event,
        AgentEvent::ToolResult { is_error: false, content, .. } if content.starts_with("add ") && content.ends_with("notes.txt")
    )));
    assert_eq!(turn_end(&replay.outputs).outcome, TurnOutcome::Completed);
}

#[test]
fn an_interrupted_answer_should_end_interrupted_and_keep_what_was_written() {
    let replay = replay("interrupt");
    assert_eq!(
        replay
            .responses
            .iter()
            .filter(|(_, result)| result == &serde_json::json!({}))
            .count(),
        1
    );
    let all = events(&replay.outputs);
    assert!(
        all.iter()
            .any(|event| matches!(event, AgentEvent::TextDelta { text, .. } if text == "one"))
    );
    assert!(all.iter().any(|event| matches!(
        event,
        AgentEvent::AssistantMessage { blocks, .. } if blocks == &[ContentBlock::Text { text: "one".into() }]
    )));
    let end = turn_end(&replay.outputs);
    assert_eq!(end.outcome, TurnOutcome::Interrupted);
    assert_eq!(end.result, None, "no answer completed");
}

#[test]
fn a_steered_turn_should_show_both_messages_and_end_with_the_steered_answer() {
    let replay = replay("steer");
    let users: Vec<&str> = events(&replay.outputs)
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::UserMessage { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 2);
    assert!(users[1].contains("steered"));
    // `turn/steer` answers with the turn it joined.
    assert!(
        replay
            .responses
            .iter()
            .any(|(_, result)| result.get("turnId").is_some())
    );
    let end = turn_end(&replay.outputs);
    assert_eq!(end.outcome, TurnOutcome::Completed);
    assert_eq!(end.result.as_deref(), Some("steered"));
    // The answer cut off by the steer never completes; it is kept as written.
    let answers = events(&replay.outputs)
        .into_iter()
        .filter(|event| matches!(event, AgentEvent::AssistantMessage { blocks, .. } if matches!(blocks[0], ContentBlock::Text { .. })))
        .count();
    assert_eq!(answers, 2);
}

#[test]
fn a_picture_turn_should_show_the_text_of_the_message_and_the_answer() {
    let replay = replay("image");
    assert!(events(&replay.outputs).iter().any(|event| matches!(
        event,
        AgentEvent::UserMessage { text, .. } if text.starts_with("What colour")
    )));
    assert_eq!(turn_end(&replay.outputs).result.as_deref(), Some("Red"));
}

#[test]
fn a_failed_turn_should_carry_the_error_label_and_message() {
    let replay = replay("turn_error");
    let end = turn_end(&replay.outputs);
    assert_eq!(end.outcome, TurnOutcome::Failed);
    assert_eq!(end.terminal_reason.as_deref(), Some("modelNotFound"));
    assert!(
        end.result
            .as_deref()
            .is_some_and(|text| text.contains("not supported"))
    );
}

#[test]
fn resuming_or_forking_a_thread_without_a_rollout_should_fail_with_an_rpc_error() {
    for name in ["resume_unknown", "fork"] {
        let replay = replay(name);
        assert_eq!(replay.errors.len(), 1, "{name}");
        let (id, code, message) = &replay.errors[0];
        assert!(id.is_some(), "{name}");
        assert_eq!(*code, -32600, "{name}");
        assert!(
            message.starts_with("no rollout found for thread id"),
            "{name}: {message}"
        );
    }
}

fn turn_ends(outputs: &[Output]) -> Vec<&TurnSummary> {
    events(outputs)
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::TurnCompleted(summary) => Some(summary),
            _ => None,
        })
        .collect()
}

#[test]
fn a_turn_should_carry_the_tokens_of_all_its_model_requests() {
    // Two model requests: 21398 and 21426 tokens; the thread's total after
    // them, 42824, of which 28160 input from the cache.
    let replay = replay("cmd_accept");

    let ends = turn_ends(&replay.outputs);
    let usage = ends[0].usage.expect("usage of the turn");

    assert_eq!(
        (
            usage.input_tokens,
            usage.cache_read_input_tokens,
            usage.cache_creation_input_tokens,
            usage.output_tokens
        ),
        (42739 - 28160, 28160, 0, 85)
    );
    assert_eq!(ends[0].total_cost_usd, None);
}

#[test]
fn a_turn_that_called_no_model_should_carry_no_tokens() {
    let replay = replay("turn_error");

    assert_eq!(turn_ends(&replay.outputs)[0].usage, None);
}

#[test]
fn rate_limit_windows_should_be_reported_once_until_they_change() {
    let replay = replay("cmd_accept");

    let shown: Vec<_> = events(&replay.outputs)
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::RateLimit(limit) => Some((
                limit.window.clone(),
                limit.status.clone(),
                limit.utilization,
                limit.resets_at,
            )),
            _ => None,
        })
        .collect();

    assert_eq!(
        shown,
        [
            (
                "five_hour".to_owned(),
                "allowed".to_owned(),
                Some(0.25),
                Some(1_700_018_000)
            ),
            (
                "seven_day".to_owned(),
                "allowed".to_owned(),
                Some(0.5),
                Some(1_700_604_800)
            ),
        ]
    );
}

fn limits_updates(outputs: &[Output]) -> Vec<&LimitsUpdate> {
    events(outputs)
        .into_iter()
        .filter_map(|event| match event {
            AgentEvent::LimitsUpdated(update) => Some(update),
            _ => None,
        })
        .collect()
}

#[test]
fn a_rate_limit_notification_should_also_give_both_windows_in_the_shared_shape() {
    let replay = replay("cmd_accept");
    let updates = limits_updates(&replay.outputs);
    let first = updates.first().map(|update| {
        update
            .windows
            .iter()
            .map(|limit| (limit.window.clone(), limit.used, limit.resets_at))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        first,
        Some(vec![
            (LimitWindow::FiveHour, Some(0.25), Some(1_700_018_000)),
            (LimitWindow::Week, Some(0.5), Some(1_700_604_800)),
        ])
    );
}

#[test]
fn a_turn_refused_over_the_usage_limit_should_report_a_refusal_before_its_end() {
    let mut translator = Translator::new();
    translator.turn_acknowledged("turn-1");
    let outputs = translator.notification(
        "turn/completed",
        serde_json::json!({"threadId":"thread-1","turn":{"id":"turn-1","items":[],
            "status":"failed","error":{"message":"You have hit your usage limit.",
            "codexErrorInfo":"usageLimitExceeded"},"durationMs":10}}),
    );
    let kinds: Vec<&str> = events(&outputs)
        .into_iter()
        .map(|event| match event {
            AgentEvent::LimitsUpdated(update) if update.rejection.is_some() => "refusal",
            AgentEvent::TurnCompleted(_) => "end",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["refusal", "end"]);
}

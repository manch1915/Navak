//! Behaviour of the `claude` parser on real, sanitized CLI recordings.
//!
//! The fixtures come from `tests/fixtures/claude/raw/` (not committed) via
//! `tests/fixtures/claude/sanitize.py`. They were recorded with CLI 2.1.302.

use std::collections::BTreeSet;
use std::path::PathBuf;

use navak_agents::claude::{Delivery, Output, parse_line, parse_output_line};
use navak_core::event::{AgentEvent, SessionInfo, TurnOutcome, TurnSummary};

const FIXTURES: [&str; 15] = [
    "basic",
    "tool",
    "interrupt",
    "resume",
    "fork",
    "effort",
    "plan",
    "replay_idle",
    "replay_text",
    "replay_tool",
    "replay_interrupt",
    "replay_cancel",
    "tasks_todo",
    "tasks_todowrite",
    "prompt_suggestion",
];

fn fixture_text(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude")
        .join(format!("{name}.jsonl"));
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()))
}

fn events(name: &str) -> Vec<AgentEvent> {
    fixture_text(name)
        .lines()
        .enumerate()
        .flat_map(|(index, line)| {
            parse_line(line).unwrap_or_else(|err| panic!("{name}.jsonl:{}: {err}", index + 1))
        })
        .collect()
}

fn turns(events: &[AgentEvent]) -> Vec<&TurnSummary> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TurnCompleted(summary) => Some(summary),
            _ => None,
        })
        .collect()
}

fn sessions(events: &[AgentEvent]) -> Vec<&SessionInfo> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::SessionStarted(info) => Some(info.as_ref()),
            _ => None,
        })
        .collect()
}

fn first_session_id(name: &str) -> String {
    sessions(&events(name))
        .first()
        .map(|info| info.session_id.clone())
        .unwrap_or_default()
}

/// Events of the first turn, up to (not including) its `TurnCompleted`.
fn first_turn(events: &[AgentEvent]) -> &[AgentEvent] {
    let end = events
        .iter()
        .position(|event| matches!(event, AgentEvent::TurnCompleted(_)))
        .unwrap_or(events.len());
    &events[..end]
}

#[test]
fn every_fixture_line_parses_without_error() {
    for name in FIXTURES {
        for (index, line) in fixture_text(name).lines().enumerate() {
            assert!(
                parse_line(line).is_ok(),
                "{name}.jsonl:{} failed to parse",
                index + 1
            );
        }
    }
}

#[test]
fn unknown_wire_kinds_across_fixtures_are_the_expected_ones() {
    let unknown: BTreeSet<String> = FIXTURES
        .iter()
        .flat_map(|name| events(name))
        .filter_map(|event| match event {
            AgentEvent::Unknown { wire_type } => Some(wire_type),
            _ => None,
        })
        .collect();
    let expected: BTreeSet<String> = [
        "control_response",
        "system/task_notification",
        "system/task_started",
        "user",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(unknown, expected);
}

#[test]
fn basic_has_two_completed_turns_answering_alpha() {
    let events = events("basic");
    let turns = turns(&events);
    assert_eq!(turns.len(), 2);
    assert!(
        turns
            .iter()
            .all(|turn| turn.outcome == TurnOutcome::Completed
                && turn.result.as_deref() == Some("alpha"))
    );
}

#[test]
fn basic_text_deltas_concatenate_to_the_result_text() {
    let events = events("basic");
    let turn = first_turn(&events);
    let streamed: String = turn
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TextDelta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(streamed, "alpha");
}

#[test]
fn basic_announces_a_session_at_the_start_of_every_turn() {
    let events = events("basic");
    let sessions = sessions(&events);
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].session_id, sessions[1].session_id);
}

#[test]
fn session_info_carries_model_version_cwd_and_tools() {
    let events = events("basic");
    let info = sessions(&events)[0];
    assert!(
        info.model.starts_with("claude-")
            && info.cli_version == "2.1.302"
            && info.cwd.ends_with("navak-probe-cwd")
            && info.tools.iter().any(|tool| tool == "Bash")
    );
}

#[test]
fn basic_reports_requesting_status() {
    let events = events("basic");
    assert!(events.contains(&AgentEvent::Status {
        status: "requesting".into()
    }));
}

#[test]
fn tool_call_streams_bash_arguments_then_its_result() {
    let events = events("tool");
    let start = events
        .iter()
        .position(
            |event| matches!(event, AgentEvent::ToolCallStarted { name, .. } if name == "Bash"),
        )
        .unwrap_or_else(|| panic!("no Bash ToolCallStarted"));
    let AgentEvent::ToolCallStarted { id, .. } = &events[start] else {
        unreachable!()
    };
    let arguments: String = events[start..]
        .iter()
        .map_while(|event| match event {
            AgentEvent::ToolInputDelta { partial_json, .. } => Some(partial_json.as_str()),
            AgentEvent::ToolCallStarted { .. } => Some(""),
            _ => None,
        })
        .collect();
    let arguments: serde_json::Value = serde_json::from_str(&arguments).unwrap();
    assert!(
        arguments["command"]
            .as_str()
            .is_some_and(|command| command.contains("echo navak-probe-123"))
    );

    let result = events[start..].iter().find_map(|event| match event {
        AgentEvent::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        } if tool_use_id == id => Some((content.as_str(), *is_error)),
        _ => None,
    });
    assert!(matches!(result, Some((content, false)) if content.contains("navak-probe-123")));
}

#[test]
fn tool_use_appears_finalized_in_the_assistant_message() {
    use navak_core::event::ContentBlock;
    let events = events("tool");
    let finalized = events.iter().any(|event| match event {
        AgentEvent::AssistantMessage {
            blocks,
            parent_tool_use_id: None,
            ..
        } => blocks.iter().any(|block| {
            matches!(block,
                ContentBlock::ToolUse { name, input, .. }
                    if name == "Bash" && input["command"] == "echo navak-probe-123")
        }),
        _ => false,
    });
    assert!(finalized);
}

#[test]
fn interrupt_yields_one_interrupted_then_one_completed_turn() {
    let events = events("interrupt");
    let outcomes: Vec<TurnOutcome> = turns(&events).iter().map(|turn| turn.outcome).collect();
    assert_eq!(
        outcomes,
        vec![TurnOutcome::Interrupted, TurnOutcome::Completed]
    );
}

#[test]
fn interrupted_tool_call_gets_an_error_result() {
    let events = events("interrupt");
    let turn = first_turn(&events);
    assert!(
        turn.iter()
            .any(|event| matches!(event, AgentEvent::ToolResult { is_error: true, .. }))
    );
}

#[test]
fn resume_keeps_the_session_id_of_basic() {
    assert_eq!(first_session_id("resume"), first_session_id("basic"));
}

#[test]
fn fork_gets_a_new_session_id() {
    assert_ne!(first_session_id("fork"), first_session_id("basic"));
}

#[test]
fn plan_reports_plan_permission_mode() {
    let events = events("plan");
    assert!(
        sessions(&events)
            .iter()
            .all(|info| info.permission_mode == "plan")
    );
}

#[test]
fn effort_run_completes_both_turns() {
    let events = events("effort");
    let turns = turns(&events);
    assert!(
        turns.len() == 2
            && turns
                .iter()
                .all(|turn| turn.outcome == TurnOutcome::Completed)
    );
}

#[test]
fn rate_limit_event_reports_the_seven_day_window() {
    let events = events("basic");
    let limit = events.iter().find_map(|event| match event {
        AgentEvent::RateLimit(limit) => Some(limit),
        _ => None,
    });
    assert!(limit.is_some_and(|limit| limit.window == "seven_day"
        && limit.status == "allowed"
        && limit.utilization.is_some_and(|u| (0.0..=1.0).contains(&u))
        && limit.resets_at.is_some()));
}

#[test]
fn rate_limit_event_also_reports_the_week_in_the_shared_shape() {
    let events = events("basic");
    let week = events.iter().find_map(|event| match event {
        AgentEvent::LimitsUpdated(update) => update
            .windows
            .iter()
            .find(|limit| limit.window == navak_core::limits::LimitWindow::Week),
        _ => None,
    });
    assert!(
        week.is_some_and(|limit| limit.agent == navak_core::model::AgentKind::Claude
            && limit.used.is_some_and(|used| (0.0..=1.0).contains(&used))
            && limit.resets_at.is_some()
            && limit.received_at > 0)
    );
}

#[test]
fn turn_summary_carries_session_duration_and_cost() {
    let events = events("basic");
    let turn = turns(&events)[0];
    assert!(
        turn.session_id == Some(first_session_id("basic"))
            && turn.duration_ms > 0
            && turn.total_cost_usd.is_some()
            && turn.terminal_reason.as_deref() == Some("completed")
    );
}

// ----- acknowledgments (`--replay-user-messages` and `command_lifecycle`) -----
//
// The `replay_*` recordings tag user lines with fixed uuids: `1111…` is sent
// while the final text streams, `2222…` while a tool runs, `3333…` just before
// an interrupt, `4444…`/`5555…` while idle, `6666…` is interrupted itself.

/// A compact trace: `turn` for a turn start, `end:<outcome>` for its end and
/// `<first uuid digit>:<delivery>` for an acknowledgment of a fixed uuid.
fn trace(name: &str) -> Vec<String> {
    fixture_text(name)
        .lines()
        .flat_map(|line| parse_output_line(line).unwrap_or_default())
        .filter_map(|output| match output {
            Output::Event(AgentEvent::SessionStarted(_)) => Some("turn".to_owned()),
            Output::Event(AgentEvent::TurnCompleted(summary)) => {
                Some(format!("end:{:?}", summary.outcome))
            }
            Output::Ack(ack)
                if ack.uuid.starts_with(|c: char| c.is_ascii_digit())
                    && ack.uuid[..8]
                        .chars()
                        .all(|c| c == ack.uuid.as_bytes()[0] as char) =>
            {
                Some(format!("{}:{:?}", &ack.uuid[..1], ack.delivery))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn idle_lines_are_started_before_their_turn_and_completed_after_it() {
    assert_eq!(
        trace("replay_idle"),
        [
            "4:Queued",
            "4:Started",
            "turn",
            "4:Started",
            "end:Completed",
            "4:Completed",
            "5:Queued",
            "5:Started",
            "turn",
            "5:Started",
            "end:Completed",
            "5:Completed",
        ]
    );
}

#[test]
fn a_line_sent_while_the_final_text_streams_gets_its_own_turn() {
    assert_eq!(
        trace("replay_text"),
        [
            "turn",
            "1:Queued",
            "end:Completed",
            "1:Started",
            "turn",
            "1:Started",
            "end:Completed",
            "1:Completed",
        ]
    );
}

#[test]
fn a_line_sent_while_a_tool_runs_is_folded_into_the_running_turn() {
    assert_eq!(
        trace("replay_tool"),
        [
            "turn",
            "2:Queued",
            "2:Started",
            "2:Started",
            "2:Completed",
            "end:Completed"
        ]
    );
}

#[test]
fn a_queued_line_survives_an_interrupt_and_runs_next() {
    assert_eq!(
        trace("replay_interrupt"),
        [
            "turn",
            "3:Queued",
            "end:Interrupted",
            "3:Started",
            "turn",
            "3:Started",
            "end:Completed",
            "3:Completed",
            "turn",
            "end:Completed",
        ]
    );
}

#[test]
fn an_interrupted_line_is_cancelled_after_its_turn_ends() {
    assert_eq!(
        trace("replay_cancel"),
        [
            "6:Queued",
            "6:Started",
            "turn",
            "6:Started",
            "end:Interrupted",
            "6:Cancelled",
            "7:Queued",
            "7:Started",
            "turn",
            "7:Started",
            "end:Completed",
            "7:Completed",
        ]
    );
}

#[test]
fn replay_echoes_and_lifecycle_lines_are_not_unknown_events() {
    let unknown = events("replay_cancel")
        .into_iter()
        .filter(|event| {
            matches!(event, AgentEvent::Unknown { wire_type } if wire_type == "command_lifecycle")
        })
        .count();
    let deliveries = fixture_text("replay_cancel")
        .lines()
        .flat_map(|line| parse_output_line(line).unwrap_or_default())
        .filter(|output| matches!(output, Output::Ack(ack) if ack.delivery == Delivery::Cancelled))
        .count();
    assert_eq!((unknown, deliveries), (0, 1));
}

// ----- what a feed needs (protocol 1.5) -----
//
// Asserted on the JSON form, so the same tests also ran (and failed) against
// the parser before user messages and tokens existed.

fn kinds(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| {
            serde_json::to_value(event)
                .ok()
                .and_then(|value| value["kind"].as_str().map(str::to_owned))
                .unwrap_or_default()
        })
        .collect()
}

#[test]
fn replayed_lines_should_become_user_messages_with_their_uuid() {
    let events = events("replay_idle");
    let messages: Vec<serde_json::Value> = events
        .iter()
        .map(|event| serde_json::to_value(event).unwrap())
        .filter(|value| value["kind"] == "user_message")
        .collect();
    assert!(
        !messages.is_empty(),
        "no user message among {:?}",
        kinds(&events)
    );
    assert!(messages.iter().any(|m| {
        m["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("44444444"))
    }));
}

#[test]
fn turn_summary_should_carry_the_tokens_the_cli_reported() {
    let events = events("basic");
    let turn = serde_json::to_value(turns(&events)[0]).unwrap();
    assert_eq!(turn["usage"]["input_tokens"], 2);
    assert_eq!(turn["usage"]["output_tokens"], 5);
    assert_eq!(turn["usage"]["cache_creation_input_tokens"], 23152);
    assert_eq!(turn["num_turns"], 1);
}

#[test]
fn messages_should_carry_record_ids_and_request_tokens() {
    let events = events("tool");
    let messages: Vec<serde_json::Value> = events
        .iter()
        .map(|event| serde_json::to_value(event).unwrap())
        .filter(|value| value["kind"] == "assistant_message")
        .collect();
    assert!(!messages.is_empty());
    assert!(messages.iter().all(|m| m["id"].is_string()));
    assert!(
        messages
            .iter()
            .all(|m| m["usage"]["output_tokens"].as_u64().is_some())
    );
}

#[test]
fn init_should_carry_the_recorded_commands_skills_and_terminal_only_commands() {
    let recorded = events("basic");
    let info = sessions(&recorded)[0];

    assert_eq!(
        (
            info.slash_commands.as_deref().unwrap_or_default(),
            info.skills.as_deref().unwrap_or_default(),
            info.terminal_slash_commands.as_deref().unwrap_or_default()
        ),
        (
            &["sample-search".to_owned(), "sample-design".to_owned()][..],
            &["sample-search".to_owned(), "sample-design".to_owned()][..],
            &["doctor".to_owned(), "color".to_owned()][..]
        )
    );
}

#[test]
fn an_init_with_odd_command_entries_should_keep_the_names_and_still_parse() {
    let line = r#"{"type":"system","subtype":"init","session_id":"s","slash_commands":["ok",{"name":"obj"},7,""],"skills":"not a list?"}"#;

    let parsed = parse_line(line);

    // A wrong type of a whole list is a malformed line; odd entries inside a
    // list are skipped.
    assert!(parsed.is_err());
    let line = r#"{"type":"system","subtype":"init","session_id":"s","slash_commands":["ok",{"name":"obj"},7,""]}"#;
    let events = parse_line(line).unwrap();
    let [AgentEvent::SessionStarted(info)] = events.as_slice() else {
        panic!("expected one SessionStarted, got {events:?}");
    };
    assert_eq!(info.slash_commands.as_deref(), Some(&["ok".to_owned()][..]));
}

/// Every committed recording: the fixtures here and the transcript ones.
fn committed_recordings() -> Vec<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude");
    let mut found = Vec::new();
    for dir in [root.clone(), root.join("transcript")] {
        let entries =
            std::fs::read_dir(&dir).unwrap_or_else(|err| panic!("{}: {err}", dir.display()));
        for entry in entries {
            let path = entry
                .unwrap_or_else(|err| panic!("{}: {err}", dir.display()))
                .path();
            if path.extension().is_some_and(|ext| ext == "jsonl") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// The text of each streamed content block, its deltas joined: a stream
/// may cut a path anywhere, the user name included.
/// What tells one streamed content block from another: session, parent
/// tool call, message number, block index and the delta's text field.
type StreamKey = (String, String, usize, String, &'static str);

fn joined_deltas(text: &str) -> Vec<String> {
    let mut streams: Vec<(StreamKey, String)> = Vec::new();
    let mut message = 0;
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value["type"] != "stream_event" {
            continue;
        }
        let event = &value["event"];
        if event["type"] == "message_start" {
            message += 1;
        }
        if event["type"] != "content_block_delta" {
            continue;
        }
        let delta = &event["delta"];
        let field = match delta["type"].as_str() {
            Some("input_json_delta") => "partial_json",
            Some("text_delta") => "text",
            Some("thinking_delta") => "thinking",
            _ => continue,
        };
        let Some(piece) = delta[field].as_str() else {
            continue;
        };
        let key = (
            value["session_id"].to_string(),
            value["parent_tool_use_id"].to_string(),
            message,
            event["index"].to_string(),
            field,
        );
        match streams.iter_mut().find(|(k, _)| *k == key) {
            Some((_, joined)) => joined.push_str(piece),
            None => streams.push((key, piece.to_owned())),
        }
    }
    streams.into_iter().map(|(_, joined)| joined).collect()
}

/// Account names found after `Users\`, `Users/` or `Users-` (a project
/// slug), other than the placeholder `user`.
fn profile_names(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut names = Vec::new();
    let mut from = 0;
    while let Some(at) = lower[from..].find("users") {
        let start = from + at + "users".len();
        from = start;
        let rest = &text[start..];
        let separators = rest.chars().take_while(|c| matches!(c, '\\' | '/')).count();
        let (body, slug) = if separators > 0 {
            (&rest[separators..], false)
        } else if let Some(body) = rest.strip_prefix('-') {
            (body, true)
        } else {
            continue;
        };
        let name: String = body
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '.' || *c == '_' || (*c == '-' && !slug))
            .collect();
        if !name.is_empty() && !name.eq_ignore_ascii_case("user") {
            names.push(name);
        }
    }
    names
}

#[test]
fn recordings_should_hold_no_profile_path_or_account_name_even_across_deltas() {
    let account = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
        .to_lowercase();
    let mut leaks = Vec::new();
    for path in committed_recordings() {
        let text = std::fs::read_to_string(&path).unwrap();
        let file = path.file_name().unwrap().to_string_lossy().into_owned();
        let mut texts = vec![("line".to_owned(), text.clone())];
        texts.extend(
            joined_deltas(&text)
                .into_iter()
                .map(|joined| ("joined stream".to_owned(), joined)),
        );
        for (kind, text) in texts {
            // Names are not printed: the point is to keep them out of view.
            let names = profile_names(&text).len();
            if names > 0 {
                leaks.push(format!("{file}: {names} profile path(s) in a {kind}"));
            }
            if account.len() >= 3 && account != "user" && text.to_lowercase().contains(&account) {
                leaks.push(format!("{file}: the account name in a {kind}"));
            }
        }
    }

    assert!(
        leaks.is_empty(),
        "recordings leak where they were made: {leaks:#?}"
    );
}

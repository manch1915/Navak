//! The ACP translation on real, sanitized `opencode acp` recordings
//! (`tests/fixtures/acp/`, made by `record.py` with OpenCode 1.19.6).
//! `<name>.jsonl` is what the agent wrote, `<name>.stdin.jsonl` what the
//! client sent. The replay plays the reader's part: it sorts each line, ends
//! the turn on the answer to `session/prompt` and opens the session on the
//! answer to `session/new`, `session/load` or `session/resume`.

use std::collections::HashMap;
use std::path::PathBuf;

use navak_agents::acp::{
    Category, ContextUsage, OptionKind, Output, PermissionRequest, RpcId, SessionConfig, Translator,
};
use navak_agents::codex::{Incoming, classify};
use navak_core::event::{
    AgentEvent, ContentBlock, McpServerState, SessionInfo, TokenUsage, ToolKind, TurnOutcome,
    TurnSummary,
};
use navak_core::request::{RequestAnswer, RequestDecision, SuggestionScope};
use serde_json::{Value, json};

const FIXTURES: [&str; 12] = [
    "text",
    "perm_allow_once",
    "perm_allow_always",
    "perm_reject_once",
    "perm_cancelled",
    "cancel",
    "load_first",
    "load",
    "resume",
    "image",
    "config",
    "mcp",
];

fn read(file: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/acp")
        .join(file);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{file}: {err}")))
        .collect()
}

/// Everything the agent wrote, sorted, and what the client sent.
#[derive(Default)]
struct Replay {
    outputs: Vec<Output>,
    permissions: Vec<PermissionRequest>,
    errors: Vec<(RpcId, i64, String)>,
    results: HashMap<String, Vec<Value>>,
    sent: Vec<Value>,
}

impl Replay {
    fn events(&self) -> Vec<&AgentEvent> {
        self.outputs
            .iter()
            .filter_map(|output| match output {
                Output::Event(event) => Some(event),
                _ => None,
            })
            .collect()
    }

    fn summaries(&self) -> Vec<&TurnSummary> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted(summary) => Some(summary),
                _ => None,
            })
            .collect()
    }

    fn text(&self) -> String {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::TextDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn sent(&self, method: &str) -> Vec<&Value> {
        self.sent
            .iter()
            .filter(|message| message["method"] == method)
            .collect()
    }

    /// The client's answer to the agent's request `id`.
    fn answer_to(&self, id: &RpcId) -> Option<&Value> {
        let id = serde_json::to_value(id).ok()?;
        self.sent
            .iter()
            .find(|message| message.get("method").is_none() && message["id"] == id)
            .map(|message| &message["result"])
    }
}

fn replay(name: &str) -> Replay {
    let mut replay = Replay {
        sent: read(&format!("{name}.stdin.jsonl")),
        ..Replay::default()
    };
    let methods: HashMap<String, (String, Value)> = replay
        .sent
        .iter()
        .filter_map(|message| {
            let id = message.get("id")?;
            let method = message["method"].as_str()?;
            Some((
                id.to_string(),
                (method.to_owned(), message["params"].clone()),
            ))
        })
        .collect();
    let prompts: Vec<i64> = replay
        .sent
        .iter()
        .filter(|message| message["method"] == "session/prompt")
        .filter_map(|message| message["id"].as_i64())
        .collect();
    let mut translator = Translator::new();
    for (index, message) in read(&format!("{name}.jsonl")).into_iter().enumerate() {
        let line = message.to_string();
        let answered = message
            .get("method")
            .is_none()
            .then(|| message["id"].as_i64())
            .flatten();
        let incoming =
            classify(&line).unwrap_or_else(|err| panic!("{name}.jsonl:{}: {err}", index + 1));
        match incoming {
            Incoming::Notification { method, params } => {
                assert_eq!(method, "session/update", "{name}.jsonl:{}", index + 1);
                replay.outputs.extend(translator.session_update(&params));
            }
            Incoming::Request { id, method, params } => {
                assert_eq!(method, "session/request_permission");
                let request = PermissionRequest::from_params(id, &params)
                    .unwrap_or_else(|| panic!("{name}.jsonl:{}: unreadable request", index + 1));
                replay.permissions.push(request.clone());
                replay.outputs.push(Output::Permission(Box::new(request)));
            }
            Incoming::Error { id, error } => {
                let id = id.unwrap_or_else(|| panic!("{name}: an error without an id"));
                if methods
                    .get(&serde_json::to_string(&id).unwrap_or_default())
                    .map(|m| m.0.as_str())
                    == Some("session/prompt")
                {
                    replay.outputs.extend(translator.turn_ended(Err(&error)));
                }
                replay.errors.push((id, error.code, error.message));
            }
            Incoming::Response { id, result } => {
                let key = serde_json::to_string(&id).unwrap_or_default();
                let (method, params) = methods
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| panic!("{name}: an answer to no request {key}"));
                match method.as_str() {
                    "session/new" | "session/load" | "session/resume" => {
                        if method == "session/load" {
                            replay.outputs.extend(translator.replay_ended());
                        }
                        let session = params["sessionId"]
                            .as_str()
                            .or_else(|| result["sessionId"].as_str())
                            .unwrap_or_default()
                            .to_owned();
                        let base = SessionInfo {
                            mcp_servers: params["mcpServers"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|server| McpServerState {
                                    name: server["name"].as_str().unwrap_or("").to_owned(),
                                    status: "requested".to_owned(),
                                })
                                .collect(),
                            ..SessionInfo::default()
                        };
                        replay
                            .outputs
                            .extend(translator.session_opened(&session, &result, base));
                    }
                    "session/set_config_option" => {
                        replay.outputs.extend(translator.config_changed(&result));
                    }
                    "session/prompt" => replay.outputs.extend(translator.turn_ended(Ok(&result))),
                    _ => {}
                }
                replay.results.entry(method).or_default().push(result);
            }
        }
        // The recorder sends each request as soon as the answer to the one
        // before it came: a prompt with id N went out after answer N - 1.
        if answered.is_some_and(|answered| prompts.contains(&(answered + 1))) {
            translator.turn_began();
        }
    }
    replay
}

fn initialize(replay: &Replay) -> navak_agents::acp::AgentCapabilities {
    navak_agents::acp::AgentCapabilities::from_result(&replay.results["initialize"][0])
}

#[test]
fn every_recording_should_translate_without_an_unknown_message() {
    for name in FIXTURES {
        let replay = replay(name);
        let unknown: Vec<_> = replay
            .events()
            .into_iter()
            .filter(|event| matches!(event, AgentEvent::Unknown { .. }))
            .collect();
        assert!(unknown.is_empty(), "{name}: {unknown:?}");
        assert!(
            replay
                .outputs
                .iter()
                .any(|output| matches!(output, Output::Event(AgentEvent::SessionStarted(_)))),
            "{name}: no session"
        );
    }
}

#[test]
fn opencode_should_say_what_it_can_do() {
    let caps = initialize(&replay("text"));
    assert_eq!(caps.protocol_version, 1);
    assert_eq!(caps.name.as_deref(), Some("OpenCode"));
    assert_eq!(caps.version.as_deref(), Some("1.19.6"));
    assert!(caps.load_session && caps.resume_session && caps.list_sessions && caps.close_session);
    assert!(caps.image && caps.embedded_context && !caps.audio);
    assert!(caps.mcp_http && caps.mcp_sse);
    assert_eq!(caps.auth_methods, ["opencode-login"]);
}

#[test]
fn a_text_turn_should_end_completed_with_its_tokens_and_cost() {
    let replay = replay("text");
    assert_eq!(replay.text(), "hello from acp");
    let summaries = replay.summaries();
    assert_eq!(summaries.len(), 1);
    let summary = summaries[0];
    assert_eq!(summary.outcome, TurnOutcome::Completed);
    assert_eq!(summary.result.as_deref(), Some("hello from acp"));
    assert_eq!(summary.terminal_reason.as_deref(), Some("end_turn"));
    assert_eq!(summary.total_cost_usd, Some(0.0));
    assert_eq!(
        summary.usage,
        Some(TokenUsage {
            input_tokens: 6238,
            output_tokens: 6,
            cache_read_input_tokens: 1792,
            cache_creation_input_tokens: 0,
        })
    );
    let usage: Vec<&ContextUsage> = replay
        .outputs
        .iter()
        .filter_map(|output| match output {
            Output::Usage(usage) => Some(usage),
            _ => None,
        })
        .collect();
    assert_eq!(usage.len(), 1);
    assert_eq!((usage[0].used, usage[0].size), (8030, 200_000));
    // `used` is the whole context: input plus cached input.
    assert_eq!(usage[0].used, 6238 + 1792);
    assert!(replay.events().iter().any(|event| matches!(
        event,
        AgentEvent::AssistantMessage { blocks, .. }
            if blocks == &[ContentBlock::Text { text: "hello from acp".to_owned() }]
    )));
}

#[test]
fn the_model_should_be_set_through_a_config_option() {
    let replay = replay("text");
    let configs: Vec<&SessionConfig> = replay
        .outputs
        .iter()
        .filter_map(|output| match output {
            Output::Config(config) => Some(config),
            _ => None,
        })
        .collect();
    let first = configs[0];
    let model = first.model().unwrap_or_else(|| panic!("no model option"));
    assert_eq!(model.current(), Some("opencode/big-pickle"));
    assert!(model.offers("opencode/deepseek-v4.1-flash-free"));
    assert_eq!(first.mode().and_then(|mode| mode.current()), Some("build"));
    // The effort option appears only once a model is chosen.
    assert!(first.by_category(&Category::ThoughtLevel).is_none());
    let last = configs[configs.len() - 1];
    assert_eq!(
        last.model().and_then(|model| model.current()),
        Some("opencode/deepseek-v4.1-flash-free")
    );
    assert_eq!(
        last.by_category(&Category::ThoughtLevel)
            .and_then(|effort| effort.current()),
        Some("low")
    );
    let Some(AgentEvent::SessionStarted(info)) = replay
        .events()
        .into_iter()
        .find(|event| matches!(event, AgentEvent::SessionStarted(_)))
    else {
        panic!("no session");
    };
    assert_eq!(info.model, "opencode/big-pickle");
    assert_eq!(info.permission_mode, "build");
}

#[test]
fn a_mode_and_an_unknown_model_should_be_answered_as_recorded() {
    let replay = replay("config");
    let answers = &replay.results["session/set_config_option"];
    let mode = SessionConfig::from_value(&answers[1]).unwrap_or_default();
    assert_eq!(mode.mode().and_then(|mode| mode.current()), Some("plan"));
    assert_eq!(replay.errors.len(), 1);
    assert_eq!(replay.errors[0].1, -32602);
    assert!(replay.errors[0].2.contains("model not found"));
}

fn shell_call(replay: &Replay) {
    let events = replay.events();
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallStarted { name, tool_kind: Some(ToolKind::Shell), .. } if name == "bash"
    )));
    let tool_use = events.iter().find_map(|event| match event {
        AgentEvent::AssistantMessage { blocks, .. } => {
            blocks.iter().find_map(|block| match block {
                ContentBlock::ToolUse { canonical, .. } => canonical.clone(),
                _ => None,
            })
        }
        _ => None,
    });
    assert_eq!(
        tool_use.and_then(|input| input.command),
        Some("echo navak-acp".to_owned())
    );
}

fn permission_answer(name: &str, decision: RequestDecision) -> (Replay, PermissionRequest) {
    let replay = replay(name);
    assert_eq!(replay.permissions.len(), 1, "{name}");
    let request = replay.permissions[0].clone();
    let recorded = replay
        .answer_to(&request.id)
        .unwrap_or_else(|| panic!("{name}: no answer"))
        .clone();
    assert_eq!(
        request.result(&RequestAnswer::new(decision)),
        Ok(recorded),
        "{name}"
    );
    (replay, request)
}

#[test]
fn a_permission_request_should_name_the_call_and_offer_three_options() {
    let (replay, request) = permission_answer("perm_allow_once", RequestDecision::AllowOnce);
    assert_eq!(request.id, RpcId::Number(0));
    assert_eq!(request.title.as_deref(), Some("echo navak-acp"));
    assert_eq!(request.tool_kind, ToolKind::Shell);
    assert_eq!(request.input, json!({ "command": "echo navak-acp" }));
    assert_eq!(
        request
            .options
            .iter()
            .map(|option| option.kind.clone())
            .collect::<Vec<_>>(),
        [
            OptionKind::AllowOnce,
            OptionKind::AllowAlways,
            OptionKind::RejectOnce
        ]
    );
    assert_eq!(
        request.allowed_decisions(),
        [
            RequestDecision::AllowOnce,
            RequestDecision::AllowSession,
            RequestDecision::Deny,
            RequestDecision::Cancel
        ]
    );
    let suggestions = request.suggestions();
    assert_eq!(suggestions.len(), 1);
    assert_eq!(suggestions[0].scope, SuggestionScope::Agent);
    // The request is about the call the feed already shows.
    assert!(replay.events().iter().any(|event| matches!(
        event,
        AgentEvent::ToolCallStarted { id, .. } if *id == request.tool_call_id
    )));
    shell_call(&replay);
    assert!(replay.events().iter().any(|event| matches!(
        event,
        AgentEvent::ToolResult { content, is_error: false, tool_kind: Some(ToolKind::Shell), .. }
            if content == "navak-acp\r\n"
    )));
    assert_eq!(replay.summaries()[0].outcome, TurnOutcome::Completed);
}

#[test]
fn allow_session_should_choose_always_and_opencode_should_not_ask_again() {
    let (replay, _) = permission_answer("perm_allow_always", RequestDecision::AllowSession);
    // Two turns, the same command, one question.
    assert_eq!(replay.sent("session/prompt").len(), 2);
    assert_eq!(replay.summaries().len(), 2);
    let results = replay
        .events()
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                AgentEvent::ToolResult {
                    is_error: false,
                    ..
                }
            )
        })
        .count();
    assert_eq!(results, 2);
}

#[test]
fn deny_should_choose_reject_and_the_call_should_fail() {
    let (replay, _) = permission_answer("perm_reject_once", RequestDecision::Deny);
    shell_call(&replay);
    assert!(replay.events().iter().any(|event| matches!(
        event,
        AgentEvent::ToolResult { is_error: true, content, .. } if content.contains("rejected")
    )));
    // The model goes on after a refusal: the turn ends normally.
    assert_eq!(replay.summaries()[0].outcome, TurnOutcome::Completed);
}

#[test]
fn cancel_should_answer_cancelled_and_end_the_turn_interrupted() {
    let (replay, _) = permission_answer("perm_cancelled", RequestDecision::Cancel);
    // `session/cancel` went out before the answer.
    let order: Vec<&str> = replay
        .sent
        .iter()
        .skip(4)
        .map(|message| message["method"].as_str().unwrap_or("answer"))
        .collect();
    assert_eq!(order, ["session/cancel", "answer"]);
    assert!(replay.events().iter().any(|event| matches!(
        event,
        AgentEvent::ToolResult { is_error: true, content, .. } if content == "Tool execution aborted"
    )));
    let summary = replay.summaries()[0];
    assert_eq!(summary.outcome, TurnOutcome::Interrupted);
    assert_eq!(summary.terminal_reason.as_deref(), Some("cancelled"));
}

#[test]
fn a_cancelled_turn_should_end_interrupted_with_zero_tokens() {
    let replay = replay("cancel");
    // The model was still reasoning when the cancel went out.
    assert!(
        replay
            .events()
            .iter()
            .any(|event| matches!(event, AgentEvent::ThinkingDelta { .. }))
    );
    assert!(replay.text().is_empty());
    assert!(replay.events().iter().any(|event| matches!(
        event,
        AgentEvent::AssistantMessage { blocks, .. }
            if matches!(blocks.first(), Some(ContentBlock::Thinking { .. }))
    )));
    let summary = replay.summaries()[0];
    assert_eq!(summary.outcome, TurnOutcome::Interrupted);
    // OpenCode 1.19.6 reports nothing of a cancelled turn's tokens.
    assert_eq!(summary.usage, Some(TokenUsage::default()));
}

#[test]
fn a_loaded_session_should_replay_its_history_before_the_answer() {
    let replay = replay("load");
    let events = replay.events();
    let user = events
        .iter()
        .position(|event| matches!(event, AgentEvent::UserMessage { text, .. } if text.starts_with("Remember the word kiwi")))
        .unwrap_or_else(|| panic!("no replayed user message"));
    let answer = events
        .iter()
        .position(|event| {
            matches!(
                event,
                AgentEvent::AssistantMessage { blocks, .. }
                    if blocks == &[ContentBlock::Text { text: "OK".to_owned() }]
            )
        })
        .unwrap_or_else(|| panic!("no replayed answer"));
    let started = events
        .iter()
        .position(|event| matches!(event, AgentEvent::SessionStarted(_)))
        .unwrap_or_else(|| panic!("no session"));
    assert!(user < answer && answer < started);
    assert_eq!(replay.summaries()[0].result.as_deref(), Some("kiwi"));
    // `session/list` found the saved session with its title.
    let list = &replay.results["session/list"][0]["sessions"][0];
    assert_eq!(list["title"], "Remembering word kiwi");
}

#[test]
fn a_resumed_session_should_remember_without_a_replay() {
    let replay = replay("resume");
    assert!(
        !replay
            .events()
            .iter()
            .any(|event| matches!(event, AgentEvent::UserMessage { .. }))
    );
    assert_eq!(replay.summaries()[0].result.as_deref(), Some("kiwi"));
    // Loading a session that does not exist: a generic internal error.
    assert_eq!(replay.errors.len(), 1);
    assert_eq!(replay.errors[0].1, -32603);
}

#[test]
fn a_picture_should_go_as_base64_and_reasoning_should_count_as_output() {
    let replay = replay("image");
    let prompt = replay.sent("session/prompt")[0];
    let image = &prompt["params"]["prompt"][1];
    assert_eq!(image["type"], "image");
    assert_eq!(image["mimeType"], "image/png");
    assert!(
        image["data"]
            .as_str()
            .is_some_and(|data| data.starts_with("iVBORw0KGgo"))
    );
    assert!(
        replay
            .events()
            .iter()
            .any(|event| matches!(event, AgentEvent::ThinkingDelta { .. }))
    );
    let summary = replay.summaries()[0];
    assert_eq!(summary.result.as_deref(), Some("Red"));
    assert_eq!(summary.usage.map(|usage| usage.output_tokens), Some(3 + 26));
}

#[test]
fn an_mcp_server_should_get_its_token_in_a_header_and_its_tool_should_be_an_mcp_call() {
    let replay = replay("mcp");
    let new = replay.sent("session/new")[0];
    let server = &new["params"]["mcpServers"][0];
    assert_eq!(server["type"], "http");
    assert_eq!(
        server["headers"],
        json!([{ "name": "Authorization", "value": "Bearer <KEY>" }])
    );
    let started = replay.events().into_iter().find_map(|event| match event {
        AgentEvent::ToolCallStarted {
            name,
            tool_kind,
            canonical,
            ..
        } => Some((name.clone(), *tool_kind, canonical.clone())),
        _ => None,
    });
    let Some((name, kind, canonical)) = started else {
        panic!("no tool call");
    };
    assert_eq!(name, "navak_ping");
    assert_eq!(kind, Some(ToolKind::Mcp));
    let canonical = canonical.unwrap_or_default();
    assert_eq!(canonical.server.as_deref(), Some("navak"));
    assert_eq!(canonical.tool.as_deref(), Some("ping"));
    assert!(replay.events().iter().any(|event| matches!(
        event,
        AgentEvent::ToolResult { content, tool_kind: Some(ToolKind::Mcp), .. } if content == "pong-7731"
    )));
}

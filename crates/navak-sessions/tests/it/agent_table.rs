//! The table "what is tied to Claude" (research of 2026-12-03, section B),
//! one test per row: each row's concept reaches the rest of Navak in the same
//! agent-neutral form from Claude Code and from Codex. Read from the real
//! recordings in `navak-agents/tests/fixtures`.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use navak_agents::claude::answer::{Asked, response};
use navak_agents::codex::{self, Incoming, RequestAction, Translator, classify};
use navak_agents::{Error as AgentError, claude};
use navak_core::event::{AgentEvent, ContentBlock, ToolKind, TurnSummary};
use navak_core::model::ModeInfo;
use navak_core::request::{RequestAnswer, RequestDecision, SuggestionScope};
use navak_sessions::{AgentOptions, ClaudeOptions, CodexOptions, SpawnOptions};
use serde_json::Value;

fn fixture(agent: &str, name: &str) -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../navak-agents/tests/fixtures")
        .join(agent)
        .join(format!("{name}.jsonl"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .lines()
        .map(str::to_owned)
        .collect()
}

fn claude_outputs(name: &str) -> Vec<claude::Output> {
    fixture("claude", name)
        .iter()
        .flat_map(|line| claude::parse_output_line(line).unwrap_or_default())
        .collect()
}

fn codex_outputs(name: &str) -> Vec<codex::Output> {
    let mut translator = Translator::new();
    let mut outputs = Vec::new();
    for line in fixture("codex", name) {
        match classify(&line).unwrap() {
            Incoming::Notification { method, params } => {
                outputs.extend(translator.notification(&method, params));
            }
            Incoming::Request { id, method, params } => {
                if let RequestAction::Ask(request) = translator.server_request(id, &method, params)
                {
                    outputs.push(codex::Output::Request(request));
                }
            }
            _ => {}
        }
    }
    outputs
}

fn claude_events(name: &str) -> Vec<AgentEvent> {
    claude_outputs(name)
        .into_iter()
        .filter_map(|output| match output {
            claude::Output::Event(event) => Some(event),
            _ => None,
        })
        .collect()
}

fn codex_events(name: &str) -> Vec<AgentEvent> {
    codex_outputs(name)
        .into_iter()
        .filter_map(|output| match output {
            codex::Output::Event(event) => Some(event),
            _ => None,
        })
        .collect()
}

fn last_turn(events: &[AgentEvent]) -> TurnSummary {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            AgentEvent::TurnCompleted(summary) => Some(summary.clone()),
            _ => None,
        })
        .expect("a turn ends in the recording")
}

fn options(agent: AgentOptions, mode: Option<&str>) -> SpawnOptions {
    SpawnOptions {
        cwd: PathBuf::from(r"C:\work"),
        model: Some("m".to_owned()),
        effort: None,
        permission_mode: mode.map(str::to_owned),
        resume: Some("conversation-1".to_owned()),
        agent,
        session: None,
    }
}

fn claude_options(mode: Option<&str>) -> SpawnOptions {
    options(
        AgentOptions::Claude(ClaudeOptions {
            executable: PathBuf::from(r"C:\bin\claude.exe"),
            ..ClaudeOptions::default()
        }),
        mode,
    )
}

fn codex_options(mode: Option<&str>) -> SpawnOptions {
    options(AgentOptions::Codex(CodexOptions::default()), mode)
}

fn default_mode(modes: &[ModeInfo]) -> &str {
    let defaults: Vec<_> = modes.iter().filter(|m| m.default).collect();
    assert_eq!(defaults.len(), 1, "{modes:?}");
    &defaults[0].name
}

/// Row "Session": the agent's own conversation id is what resumes it.
#[test]
fn the_conversation_to_resume_should_reach_both_agents() {
    let args = claude_options(None).claude_cli().unwrap().args().unwrap();
    let codex = codex_options(None).codex_launch().unwrap();

    let resumed = args
        .windows(2)
        .any(|pair| pair[0] == "--resume" && pair[1] == "conversation-1");
    assert!(resumed, "{args:?}");
    assert_eq!(codex.resume.as_deref(), Some("conversation-1"));
}

/// Row "Process": the permission mode is a string of the agent's
/// `modes.list`; every listed one starts, an unknown one is refused, and
/// none is the listed default.
#[test]
fn every_listed_mode_should_start_and_an_unknown_one_should_be_refused() {
    for mode in claude::modes::modes() {
        let cli = claude_options(Some(&mode.name)).claude_cli().unwrap();
        assert_eq!(cli.permission_mode.as_cli_str(), mode.name);
    }
    for mode in codex::mode::modes() {
        let launch = codex_options(Some(&mode.name)).codex_launch().unwrap();
        assert_eq!(launch.preset.as_str(), mode.name);
    }
    let claude_default = claude_options(None).claude_cli().unwrap().permission_mode;
    let codex_default = codex_options(None).codex_launch().unwrap().preset;
    assert_eq!(
        claude_default.as_cli_str(),
        default_mode(&claude::modes::modes())
    );
    assert_eq!(codex_default.as_str(), default_mode(&codex::mode::modes()));

    // Each agent's widest mode means nothing to the other: refused, never
    // taken as some mode of its own.
    for (unknown, refused) in [
        (
            "full-access",
            claude_options(Some("full-access")).claude_cli().err(),
        ),
        (
            "bypassPermissions",
            codex_options(Some("bypassPermissions"))
                .codex_launch()
                .err(),
        ),
        ("", claude_options(Some("")).claude_cli().err()),
    ] {
        assert!(
            matches!(&refused, Some(AgentError::UnknownMode(name)) if name == unknown),
            "{unknown:?}: {refused:?}"
        );
    }
    // Options of one agent never start the other.
    assert!(matches!(
        claude_options(None).codex_launch(),
        Err(AgentError::Unsupported(_))
    ));
    assert!(matches!(
        codex_options(None).claude_cli(),
        Err(AgentError::Unsupported(_))
    ));
}

/// Row "Turn" and "Turn summary": the cost and the session are optional,
/// the turn's own id is there when the agent has one.
#[test]
fn a_turn_should_end_in_the_same_summary_with_what_each_agent_gives() {
    let claude = last_turn(&claude_events("basic"));
    let codex = last_turn(&codex_events("cmd_accept"));

    assert!(claude.session_id.is_some() && claude.total_cost_usd.is_some());
    assert_eq!(claude.turn_id, None, "Claude Code numbers no turns");
    assert!(codex.session_id.is_some() && codex.turn_id.is_some());
    assert_eq!(codex.total_cost_usd, None, "Codex gives no price");
    assert_eq!(codex.turn_id, codex.id);
}

/// Row "Tool": a command is a shell call whatever its name.
#[test]
fn a_command_should_be_a_shell_call_for_both_agents() {
    let shell = |events: &[AgentEvent]| {
        events.iter().any(|event| match event {
            AgentEvent::ToolCallStarted { tool_kind, .. } => *tool_kind == Some(ToolKind::Shell),
            AgentEvent::AssistantMessage { blocks, .. } => blocks.iter().any(|block| {
                matches!(
                    block,
                    ContentBlock::ToolUse {
                        tool_kind: Some(ToolKind::Shell),
                        ..
                    }
                )
            }),
            _ => false,
        })
    };

    assert!(shell(&claude_events("perm_bash_allow")));
    assert!(shell(&codex_events("cmd_accept")));
}

/// Row "Permission": both agents' requests list the decisions they take
/// and label their suggestions; every listed decision builds an answer.
#[test]
fn a_request_should_list_its_decisions_and_label_its_suggestions_for_both_agents() {
    let claude = claude_outputs("perm_bash_session")
        .into_iter()
        .find_map(|output| match output {
            claude::Output::Request(request) => Some(*request),
            _ => None,
        })
        .expect("Claude Code asks in the recording");
    let codex = codex_outputs("cmd_accept")
        .into_iter()
        .find_map(|output| match output {
            codex::Output::Request(request) => Some(*request),
            _ => None,
        })
        .expect("Codex asks in the recording");

    assert!(
        claude
            .allowed_decisions
            .contains(&RequestDecision::AllowSession)
    );
    for decision in &claude.allowed_decisions {
        let asked = Asked {
            tool_name: &claude.tool_name,
            input: &claude.input,
            suggestions: &claude.permission_suggestions,
        };
        response(asked, &RequestAnswer::new(*decision))
            .unwrap_or_else(|err| panic!("{decision:?}: {err}"));
    }
    for decision in codex.allowed_decisions() {
        codex
            .result(&RequestAnswer::new(decision))
            .unwrap_or_else(|err| panic!("{decision:?}: {err}"));
    }
    for refusal in RequestDecision::REFUSALS {
        assert!(claude.allowed_decisions.contains(&refusal));
        assert!(codex.allowed_decisions().contains(&refusal));
    }
    assert_eq!(
        claude.suggestions.len(),
        claude.permission_suggestions.len()
    );
    assert!(claude.suggestions.iter().all(|s| !s.label.is_empty()));
    let codex_suggestions: Vec<_> = codex
        .suggestions
        .iter()
        .map(codex::approval::describe_suggestion)
        .collect();
    assert!(
        codex_suggestions
            .iter()
            .all(|s| !s.label.is_empty() && s.scope == SuggestionScope::Agent)
    );
    let raws: Vec<&Value> = codex_suggestions.iter().map(|s| &s.raw).collect();
    assert_eq!(raws, codex.suggestions.iter().collect::<Vec<_>>());
}

//! Requests of the CLI for the user (`can_use_tool` over `--permission-prompt-tool
//! stdio`) on real recordings, and the answers Navak builds for them.
//!
//! Recorded with CLI 2.1.302 and haiku by `raw/permission_probe.py` (not
//! committed), sanitized with `sanitize.py`. Each `perm_<name>.jsonl` holds
//! what the CLI printed, `perm_<name>.stdin.jsonl` what was written to it.

#![allow(
    clippy::unwrap_used,
    reason = "the helpers read fixtures and fail the test by panicking"
)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use navak_agents::claude::answer::{Asked, response};
use navak_agents::claude::{Output, ToolRequest, parse_output_line};
use navak_core::event::{AgentEvent, TurnOutcome};
use navak_core::request::{QuestionAnswer, RequestAnswer, RequestDecision};
use serde_json::{Value, json};

fn lines(name: &str) -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude")
        .join(format!("{name}.jsonl"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .lines()
        .map(str::to_owned)
        .collect()
}

fn outputs(name: &str) -> Vec<Output> {
    lines(name)
        .iter()
        .enumerate()
        .flat_map(|(index, line)| {
            parse_output_line(line).unwrap_or_else(|err| panic!("{name}:{}: {err}", index + 1))
        })
        .collect()
}

fn requests(name: &str) -> Vec<ToolRequest> {
    outputs(name)
        .into_iter()
        .filter_map(|output| match output {
            Output::Request(request) => Some(*request),
            _ => None,
        })
        .collect()
}

/// The answers written to the CLI, by request id.
fn written(name: &str) -> BTreeMap<String, Value> {
    lines(&format!("{name}.stdin"))
        .iter()
        .filter_map(|line| {
            let value: Value = serde_json::from_str(line).unwrap();
            (value["type"] == "control_response").then(|| {
                (
                    value["response"]["request_id"].as_str().unwrap().to_owned(),
                    value["response"]["response"].clone(),
                )
            })
        })
        .collect()
}

fn outcomes(name: &str) -> Vec<TurnOutcome> {
    outputs(name)
        .into_iter()
        .filter_map(|output| match output {
            Output::Event(AgentEvent::TurnCompleted(summary)) => Some(summary.outcome),
            _ => None,
        })
        .collect()
}

fn built(request: &ToolRequest, answer: &RequestAnswer) -> Value {
    response(
        Asked {
            tool_name: &request.tool_name,
            input: &request.input,
            suggestions: &request.permission_suggestions,
        },
        answer,
    )
    .unwrap()
}

#[test]
fn a_command_outside_the_allowed_ones_should_be_asked_about_with_its_suggestions() {
    let asked = requests("perm_bash_allow");

    assert_eq!(asked.len(), 1);
    let request = &asked[0];
    assert_eq!(request.tool_name, "Bash");
    assert_eq!(
        request.input["command"],
        "touch probe-file.txt && echo navak-probe-1"
    );
    assert!(
        request
            .tool_use_id
            .as_deref()
            .unwrap()
            .starts_with("toolu_")
    );
    assert!(
        request
            .blocked_path
            .as_deref()
            .unwrap()
            .ends_with("probe-file.txt")
    );
    let kinds: Vec<_> = request
        .permission_suggestions
        .iter()
        .map(|s| {
            (
                s["type"].as_str().unwrap(),
                s["destination"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("addRules", "localSettings"),
            ("addDirectories", "session"),
            ("setMode", "session")
        ]
    );
    assert!(!request.requires_user_interaction);
}

#[test]
fn the_answers_navak_builds_should_match_the_ones_the_cli_took() {
    let allow = requests("perm_bash_allow").remove(0);
    let deny = requests("perm_bash_deny").remove(0);
    let changed = requests("perm_bash_changed").remove(0);
    let mut refusal = RequestAnswer::new(RequestDecision::Deny);
    refusal.message = Some("The user does not allow this command.".to_owned());
    let mut edited = RequestAnswer::new(RequestDecision::AllowOnce);
    edited.updated_input = Some(json!({
        "command": "touch changed-file.txt && echo navak-changed",
        "description": changed.input["description"],
    }));

    assert_eq!(
        built(&allow, &RequestAnswer::new(RequestDecision::AllowOnce)),
        written("perm_bash_allow")[&allow.request_id]
    );
    assert_eq!(
        built(&deny, &refusal),
        written("perm_bash_deny")[&deny.request_id]
    );
    assert_eq!(
        built(&changed, &edited),
        written("perm_bash_changed")[&changed.request_id]
    );
}

#[test]
fn an_allowed_command_should_run_and_a_refused_one_should_not() {
    let ran = |name: &str| {
        outputs(name).into_iter().any(|output| {
            matches!(output, Output::Event(AgentEvent::ToolResult { ref content, .. })
                if content.contains("navak-"))
        })
    };

    assert!(ran("perm_bash_allow"));
    assert!(!ran("perm_bash_deny"));
    assert!(ran("perm_bash_changed"));
    assert_eq!(outcomes("perm_bash_deny"), [TurnOutcome::Completed]);
}

#[test]
fn a_rule_remembered_for_the_session_should_spare_the_second_request() {
    assert_eq!(requests("perm_bash_session").len(), 1);
    assert_eq!(outcomes("perm_bash_session").len(), 2);
}

#[test]
fn an_edit_should_be_asked_about_with_only_a_mode_suggestion() {
    let request = requests("perm_edit").remove(0);

    assert_eq!(request.tool_name, "Edit");
    assert_eq!(request.input["new_string"], "colour: blue");
    assert_eq!(
        request.permission_suggestions,
        [json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"})]
    );
}

#[test]
fn a_question_should_carry_its_options_and_take_answers_by_question() {
    let one = requests("perm_ask").remove(0);
    let many = requests("perm_ask_multi").remove(0);
    let mut single = RequestAnswer::new(RequestDecision::AllowOnce);
    single.answers = Some(BTreeMap::from([(
        "Which colour do you prefer?".to_owned(),
        QuestionAnswer::One("Blue".to_owned()),
    )]));

    assert_eq!(one.tool_name, "AskUserQuestion");
    assert!(one.requires_user_interaction);
    assert!(one.permission_suggestions.is_empty());
    assert_eq!(one.input["questions"][0]["header"], "Colour");
    assert_eq!(built(&one, &single), written("perm_ask")[&one.request_id]);
    let questions = many.input["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0]["multiSelect"], true);
    let took = &written("perm_ask_multi")[&many.request_id]["updatedInput"]["answers"];
    assert_eq!(took["Which fruits do you like?"], json!(["Apple", "Pear"]));
}

#[test]
fn leaving_plan_mode_should_be_asked_about_with_the_plan() {
    let asked = requests("perm_exit_plan");

    assert_eq!(asked[0].tool_name, "ExitPlanMode");
    assert!(asked[0].requires_user_interaction);
    assert!(
        asked[0].input["plan"]
            .as_str()
            .unwrap()
            .contains("hello.txt")
    );
    // Once approved, the plan is carried out and its write is asked about too.
    assert_eq!(asked[1].tool_name, "Write");
}

#[test]
fn stopping_the_turn_should_withdraw_the_open_request() {
    let all = outputs("perm_cancel");
    let asked = requests("perm_cancel").remove(0);
    let withdrawn: Vec<_> = all
        .iter()
        .filter_map(|output| match output {
            Output::RequestCancelled(id) => Some(id.clone()),
            _ => None,
        })
        .collect();

    assert_eq!(withdrawn, [asked.request_id]);
    assert_eq!(
        outcomes("perm_cancel"),
        [TurnOutcome::Interrupted, TurnOutcome::Completed]
    );
}

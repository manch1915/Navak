//! Tests of the tool rules panel without a window: the card's fields read
//! from and written to the rule file, the engine's refusals put next to
//! their field, the list and its states, the delete's second press, and the
//! check of a command.

use std::time::{Duration, Instant};

use navak_core::model::AgentKind;
use navak_ipc::{RuleInfo, RuleList, RuleOrigin, RuleOutcome, RuleTestResult};
use serde_json::json;

use super::form::{
    Choice, Field, FieldProblem, PatternKind, RuleAction, RuleForm, ScopeKind, TargetKind,
};
use super::{
    Notice, Problem, RULES_REQUESTS, RulesPanel, RulesRefusal, Screen, TestField, TestProblem,
    TestState,
};
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest};

const OWNER_RULE: &str = r#"version = 1

[[rule]]
id = "no-force-push"
action = "deny"
tool = "Bash"
command = "git push --force"
scope = { project = "C:/work/site" }
expires = 2026-12-31T00:00:00+04:00
note = "force push only by hand"
match = ["git push --force origin main"]
not_match = ["git push origin main"]
"#;

fn owner(id: &str, text: &str) -> RuleInfo {
    RuleInfo {
        id: Some(id.to_owned()),
        action: Some("deny".to_owned()),
        origin: RuleOrigin::Owner,
        scope: Some("project:C:/work/site".to_owned()),
        text: text.to_owned(),
        problem: None,
    }
}

fn builtin(id: &str) -> RuleInfo {
    RuleInfo {
        id: Some(id.to_owned()),
        action: Some("ask".to_owned()),
        origin: RuleOrigin::Builtin,
        scope: Some("all".to_owned()),
        text: String::new(),
        problem: None,
    }
}

fn list(rules: Vec<RuleInfo>) -> PanelReply {
    PanelReply::RulesList(Box::new(RuleList {
        rules,
        file_problem: None,
    }))
}

/// A panel that has read `rules`.
fn panel_with(rules: Vec<RuleInfo>) -> RulesPanel {
    let mut panel = RulesPanel::new();
    let read = panel.on_connected().expect("a list read");
    assert_eq!(read.op, PanelOp::RulesList);
    assert!(panel.on_answer(read.request, Ok(list(rules))).is_empty());
    panel
}

fn text_of(request: &PanelRequest) -> &str {
    match &request.op {
        PanelOp::RulesSave(text) => text,
        other => panic!("not a save: {other:?}"),
    }
}

// --- The card ----------------------------------------------------------------------

#[test]
fn a_rule_of_the_file_reads_into_the_card_whole() {
    let form = RuleForm::from_text(Some("no-force-push"), OWNER_RULE);
    assert!(!form.partial);
    assert_eq!(form.editing.as_deref(), Some("no-force-push"));
    assert_eq!(form.action, RuleAction::Deny);
    assert_eq!(form.target_kind, TargetKind::Tool);
    assert_eq!(form.target, "Bash");
    assert_eq!(form.pattern_kind, PatternKind::Command);
    assert_eq!(form.pattern, "git push --force");
    assert_eq!(form.scope_kind, ScopeKind::Project);
    assert_eq!(form.scope_value, "C:/work/site");
    assert_eq!(form.note, "force push only by hand");
    assert_eq!(form.matches, "git push --force origin main");
    assert_eq!(form.not_matches, "git push origin main");
    assert_eq!(form.kept_fields(), vec!["expires".to_owned()]);
}

#[test]
fn saving_an_unchanged_rule_writes_the_same_rule_and_keeps_what_the_card_does_not_edit() {
    let mut form = RuleForm::from_text(Some("no-force-push"), OWNER_RULE);
    let text = form.to_text().expect("a whole rule");
    let again = RuleForm::from_text(Some("no-force-push"), &text);
    assert_eq!(again.action, form.action);
    assert_eq!(again.pattern, form.pattern);
    assert_eq!(again.scope_value, form.scope_value);
    assert_eq!(again.matches, form.matches);
    assert_eq!(again.not_matches, form.not_matches);
    assert!(text.contains("version = 1"), "{text}");
    assert!(text.contains("[[rule]]"), "{text}");
    assert!(
        text.contains("expires = 2026-12-31T00:00:00+04:00"),
        "the deadline is kept: {text}"
    );
}

#[test]
fn the_examples_on_both_sides_are_required() {
    let mut form = RuleForm::new();
    form.set(Field::Id, "ask-npm");
    form.set(Field::Pattern, "npm publish");
    form.set(Field::Match, "npm publish --tag next");
    // Before a save is tried an empty field is not yet a problem.
    assert_eq!(form.problem(Field::NotMatch), None);
    let problems = form.to_text().expect_err("no counter-example");
    assert_eq!(problems, vec![(Field::NotMatch, FieldProblem::Empty)]);
    form.set(Field::NotMatch, "npm test");
    assert!(form.to_text().is_ok());
}

#[test]
fn an_id_the_engine_would_refuse_is_said_before_it_goes() {
    let mut form = RuleForm::new();
    form.set(Field::Id, "No Spaces");
    assert_eq!(form.problem(Field::Id), Some(FieldProblem::BadId));
    form.set(Field::Id, &"a".repeat(65));
    assert_eq!(form.problem(Field::Id), Some(FieldProblem::BadId));
    form.set(Field::Id, "ok_id-2");
    assert_eq!(form.problem(Field::Id), None);
}

#[test]
fn an_mcp_rule_takes_server_slash_tool_examples() {
    let mut form = RuleForm::new();
    form.set(Field::Id, "ask-telegram");
    form.cycle(Choice::Target);
    assert_eq!(form.target_kind, TargetKind::Mcp);
    form.cycle(Choice::Pattern);
    form.cycle(Choice::Pattern);
    assert_eq!(form.pattern_kind, PatternKind::None);
    form.set(Field::Target, "telegram");
    assert_eq!(
        form.problem(Field::Target),
        Some(FieldProblem::NotServerTool)
    );
    form.set(Field::Target, "telegram/send_*");
    form.set(Field::Match, "telegram/send_message");
    form.set(
        Field::NotMatch,
        "telegram/get_chats\n{ server = \"gmail\", tool = \"send\" }",
    );
    let text = form.to_text().expect("a whole rule");
    assert!(text.contains("mcp = \"telegram/send_*\""), "{text}");
    let back = RuleForm::from_text(Some("ask-telegram"), &text);
    assert_eq!(back.matches, "telegram/send_message");
    assert_eq!(back.not_matches, "telegram/get_chats\ngmail/send");
}

#[test]
fn a_broken_example_line_is_named_by_its_number() {
    let mut form = RuleForm::new();
    form.set(Field::Match, "git push\n{ command = ");
    assert_eq!(
        form.problem(Field::Match),
        Some(FieldProblem::BadExample(2))
    );
}

#[test]
fn a_refused_example_shows_next_to_its_list() {
    let mut form = RuleForm::new();
    form.engine_refused("rule `no-match-here`: example 0 in `not_match` gives the wrong result");
    assert!(matches!(
        form.shown_problem(Field::NotMatch),
        Some(FieldProblem::Engine(_))
    ));
    assert_eq!(form.general_refusal(), None);
    form.engine_refused("rule `x`: example 1 in `match` gives the wrong result");
    assert!(matches!(
        form.shown_problem(Field::Match),
        Some(FieldProblem::Engine(_))
    ));
    // Typing in the field clears the engine's word about it.
    form.set(Field::Match, "git push");
    assert_eq!(form.shown_problem(Field::Match), None);
    form.engine_refused("the tool rule file does not follow the format: unknown field");
    assert!(form.general_refusal().is_some());
}

#[test]
fn a_rule_that_cannot_be_read_opens_with_its_id_and_says_so() {
    let form = RuleForm::from_text(Some("broken"), "version = 1\n[[rule]\n");
    assert!(form.partial);
    assert_eq!(form.id, "broken");
    assert!(form.id_locked());
}

#[test]
fn the_id_of_a_saved_rule_is_not_changed_from_the_card() {
    let mut form = RuleForm::from_text(Some("no-force-push"), OWNER_RULE);
    form.set(Field::Id, "other");
    assert_eq!(form.id, "no-force-push");
}

// --- The list ----------------------------------------------------------------------

#[test]
fn a_list_says_the_engine_keeps_rules_and_shows_built_in_first() {
    let panel = panel_with(vec![
        builtin("outward-ask"),
        owner("no-force-push", OWNER_RULE),
    ]);
    assert_eq!(panel.supported(), Some(true));
    assert_eq!(panel.rules().len(), 2);
    assert_eq!(panel.owner_rules(), 1);
    assert!(!panel.rules()[0].editable());
    assert!(panel.rules()[1].editable());
}

#[test]
fn an_engine_older_than_1_27_is_said_and_nothing_can_be_changed() {
    let mut panel = RulesPanel::new();
    let read = panel.on_connected().expect("a list read");
    panel.on_answer(
        read.request,
        Ok(PanelReply::RulesRefused(RulesRefusal::Unsupported)),
    );
    assert_eq!(panel.supported(), Some(false));
    assert_eq!(panel.problem(), Some(&Problem::Unsupported));
    assert!(!panel.begin_new());
    assert_eq!(panel.run_test("en"), None);
    // Another engine may answer the next connection.
    assert!(panel.on_connected().is_some());
    assert_eq!(panel.problem(), None);
}

#[test]
fn a_broken_file_is_said_and_holds_back_every_change() {
    let mut panel = RulesPanel::new();
    let read = panel.on_connected().expect("a list read");
    panel.on_answer(
        read.request,
        Ok(PanelReply::RulesList(Box::new(RuleList {
            rules: vec![builtin("outward-ask")],
            file_problem: Some("not TOML".to_owned()),
        }))),
    );
    assert_eq!(panel.file_problem(), Some("not TOML"));
    assert!(!panel.begin_new(), "the engine would answer conflict");
}

#[test]
fn a_conflict_on_save_says_the_file_must_be_fixed_by_hand() {
    let mut panel = panel_with(vec![owner("no-force-push", OWNER_RULE)]);
    assert!(panel.begin_edit());
    let save = panel.save().expect("a whole rule");
    let asks = panel.on_answer(
        save.request,
        Ok(PanelReply::RulesRefused(RulesRefusal::FileBroken)),
    );
    assert_eq!(panel.problem(), Some(&Problem::FileBroken));
    assert!(
        asks.iter().any(|ask| ask.op == PanelOp::RulesList),
        "the list is read again for the file's problem"
    );
}

#[test]
fn rules_changed_reads_the_list_again_once_at_a_time() {
    let mut panel = panel_with(vec![]);
    let event = navak_ipc::Event::RulesChanged {
        ids: vec!["x".to_owned()],
    };
    let first = panel.on_event(&event).expect("read again");
    assert_eq!(panel.on_event(&event), None, "one read at a time");
    let again = panel.on_answer(first.request, Ok(list(vec![builtin("outward-ask")])));
    assert_eq!(again.len(), 1, "the change that came meanwhile is read too");
    assert_eq!(panel.rules().len(), 1);
}

#[test]
fn opening_reads_the_list_again_only_without_the_engines_events() {
    // An older engine sends `rules.changed` only with a feed open.
    let mut old = panel_with(vec![]);
    assert_eq!(old.open().map(|ask| ask.op), Some(PanelOp::RulesList));

    // A 1.28 engine sends every change: the list read on connecting holds.
    let mut panel = RulesPanel::new();
    panel.set_engine_events(true);
    let read = panel.on_connected().expect("a list read on connecting");
    panel.on_answer(read.request, Ok(list(vec![])));
    assert_eq!(panel.open(), None);
    let event = navak_ipc::Event::RulesChanged {
        ids: vec!["remembered".to_owned()],
    };
    let again = panel.on_event(&event).expect("a change is read");
    panel.on_answer(again.request, Ok(list(vec![builtin("outward-ask")])));
    assert_eq!(panel.rules().len(), 1);
}

#[test]
fn answers_are_routed_by_their_range() {
    assert!(RulesPanel::owns(crate::engine::RequestId(
        RULES_REQUESTS + 1
    )));
    assert!(!RulesPanel::owns(crate::engine::RequestId(
        crate::limits::LIMITS_REQUESTS + 1
    )));
    assert!(!crate::limits::LimitsBoard::owns(crate::engine::RequestId(
        RULES_REQUESTS + 1
    )));
    assert!(!RulesPanel::owns(crate::engine::RequestId(
        crate::engine::TERMINAL_REQUESTS
    )));
}

// --- Save and delete -----------------------------------------------------------------

#[test]
fn a_saved_rule_closes_the_card_and_reads_the_list() {
    let mut panel = panel_with(vec![]);
    assert!(panel.begin_new());
    assert_eq!(panel.screen(), Screen::Form);
    panel.set_field(Field::Id, "ask-npm");
    panel.set_field(Field::Pattern, "npm publish");
    panel.set_field(Field::Match, "npm publish");
    panel.set_field(Field::NotMatch, "npm test");
    let save = panel.save().expect("a whole rule");
    assert!(text_of(&save).contains("id = \"ask-npm\""));
    assert!(panel.saving());
    let asks = panel.on_answer(
        save.request,
        Ok(PanelReply::RulesSaved(vec!["ask-npm".to_owned()])),
    );
    assert_eq!(panel.screen(), Screen::List);
    assert_eq!(
        panel.notice(),
        Some(&Notice::Saved(vec!["ask-npm".to_owned()]))
    );
    assert!(asks.iter().any(|ask| ask.op == PanelOp::RulesList));
}

#[test]
fn a_rule_the_engine_refuses_stays_on_the_card_with_the_reason_by_its_field() {
    let mut panel = panel_with(vec![]);
    assert!(panel.begin_new());
    panel.set_field(Field::Id, "ask-npm");
    panel.set_field(Field::Pattern, "npm publish");
    panel.set_field(Field::Match, "npm test");
    panel.set_field(Field::NotMatch, "npm publish");
    let save = panel.save().expect("a whole rule");
    panel.on_answer(
        save.request,
        Ok(PanelReply::RulesRefused(RulesRefusal::Refused(
            "rule `ask-npm`: example 0 in `match` gives the wrong result".to_owned(),
        ))),
    );
    assert_eq!(panel.screen(), Screen::Form);
    let form = panel.form().expect("still open");
    assert!(matches!(
        form.shown_problem(Field::Match),
        Some(FieldProblem::Engine(_))
    ));
}

#[test]
fn delete_takes_a_second_press_and_never_a_held_key() {
    let mut panel = panel_with(vec![
        builtin("outward-ask"),
        owner("no-force-push", OWNER_RULE),
    ]);
    let now = Instant::now();
    // A built-in rule is never deleted.
    assert_eq!(panel.press_delete(false, now), None);
    assert!(!panel.delete_armed(now));
    panel.step_cursor(true);
    assert_eq!(panel.press_delete(false, now), None);
    assert!(panel.delete_armed(now));
    assert_eq!(panel.press_delete(true, now), None, "a held key's repeat");
    let delete = panel
        .press_delete(false, now + Duration::from_millis(200))
        .expect("the second press deletes");
    assert_eq!(delete.op, PanelOp::RulesDelete("no-force-push".to_owned()));
}

#[test]
fn an_armed_delete_runs_out_and_moving_drops_it() {
    let mut panel = panel_with(vec![owner("a", OWNER_RULE), owner("b", OWNER_RULE)]);
    let now = Instant::now();
    assert_eq!(panel.press_delete(false, now), None);
    assert_eq!(
        panel.press_delete(false, now + super::ARM_TIMEOUT + Duration::from_millis(1)),
        None,
        "too late: this press arms again"
    );
    panel.step_cursor(true);
    assert!(!panel.delete_armed(now));
}

#[test]
fn a_rule_deleted_elsewhere_is_said_and_the_list_read_again() {
    let mut panel = panel_with(vec![owner("no-force-push", OWNER_RULE)]);
    let now = Instant::now();
    panel.press_delete(false, now);
    let delete = panel.press_delete(false, now).expect("deletes");
    let asks = panel.on_answer(
        delete.request,
        Ok(PanelReply::RulesRefused(RulesRefusal::Gone)),
    );
    assert_eq!(panel.notice(), Some(&Notice::Gone));
    assert!(asks.iter().any(|ask| ask.op == PanelOp::RulesList));
}

#[test]
fn a_built_in_rule_has_no_card() {
    let mut panel = panel_with(vec![builtin("outward-ask")]);
    assert!(!panel.begin_edit());
    assert_eq!(panel.screen(), Screen::List);
}

// --- The check ---------------------------------------------------------------------

fn test_op(request: &PanelRequest) -> &super::TestCall {
    match &request.op {
        PanelOp::RulesTest(call) => call,
        other => panic!("not a check: {other:?}"),
    }
}

#[test]
fn a_command_is_checked_as_the_agent_would_send_it() {
    let mut panel = panel_with(vec![]);
    panel.set_test_field(TestField::Text, "git push origin main");
    panel.set_test_field(TestField::Project, "C:/work/site");
    let ask = panel.run_test("ru").expect("a check");
    let call = test_op(&ask);
    assert_eq!(call.agent, AgentKind::Claude);
    assert_eq!(call.tool, "Bash");
    assert_eq!(call.input, json!({"command": "git push origin main"}));
    assert_eq!(call.project.as_deref(), Some("C:/work/site"));
    assert_eq!(call.lang, "ru");
    assert_eq!(*panel.test_state(), TestState::Asking);
    panel.on_answer(
        ask.request,
        Ok(PanelReply::RulesTested(Box::new(RuleTestResult {
            outcome: RuleOutcome::Outbox,
            rule_id: Some("outward-ask".to_owned()),
            class: Some("git_push".to_owned()),
            explanation: "waits".to_owned(),
        }))),
    );
    assert!(
        matches!(panel.test_state(), TestState::Answered(result) if result.outcome == RuleOutcome::Outbox)
    );
}

#[test]
fn a_path_tool_and_a_json_input_are_read_as_such() {
    let mut panel = panel_with(vec![]);
    panel.switch_test_agent();
    panel.set_test_field(TestField::Tool, "Write");
    panel.set_test_field(TestField::Text, r"C:\work\a.rs");
    let ask = panel.run_test("en").expect("a check");
    let call = test_op(&ask);
    assert_eq!(call.agent, AgentKind::Codex);
    assert_eq!(call.input, json!({"file_path": r"C:\work\a.rs"}));
    panel.on_answer(ask.request, Err(ActionError::Unavailable));
    panel.set_test_field(TestField::Tool, "mcp__gmail__send");
    panel.set_test_field(TestField::Text, r#"{"to": "a@b.c"}"#);
    let ask = panel.run_test("en").expect("a check");
    assert_eq!(test_op(&ask).input, json!({"to": "a@b.c"}));
}

#[test]
fn fields_that_make_no_call_are_said_and_nothing_goes() {
    let mut panel = panel_with(vec![]);
    assert_eq!(panel.run_test("en"), None);
    assert_eq!(*panel.test_state(), TestState::Invalid(TestProblem::NoText));
    panel.set_test_field(TestField::Text, "{not json");
    assert_eq!(panel.run_test("en"), None);
    assert_eq!(
        *panel.test_state(),
        TestState::Invalid(TestProblem::BadJson)
    );
    panel.set_test_field(TestField::Tool, " ");
    assert_eq!(panel.run_test("en"), None);
    assert_eq!(*panel.test_state(), TestState::Invalid(TestProblem::NoTool));
}

#[test]
fn a_changed_rule_drops_what_the_check_said() {
    let mut panel = panel_with(vec![]);
    panel.set_test_field(TestField::Text, "ls");
    let ask = panel.run_test("en").expect("a check");
    panel.on_answer(
        ask.request,
        Ok(PanelReply::RulesTested(Box::new(RuleTestResult {
            outcome: RuleOutcome::Show,
            rule_id: None,
            class: None,
            explanation: String::new(),
        }))),
    );
    panel.on_event(&navak_ipc::Event::RulesChanged { ids: Vec::new() });
    assert_eq!(*panel.test_state(), TestState::Idle);
}

// --- Words -------------------------------------------------------------------------

#[test]
fn a_rule_reads_in_words_with_its_scope() {
    let s = &super::strings::RULES_EN;
    let panel = panel_with(vec![
        builtin("outward-ask"),
        owner("no-force-push", OWNER_RULE),
    ]);
    let rows = panel.rules();
    assert_eq!(
        super::words::catches(s, &rows[0]),
        "Built-in rule outward-ask"
    );
    assert_eq!(
        super::words::catches(s, &rows[1]),
        "Bash commands starting with “git push --force”"
    );
    assert_eq!(
        super::words::scope_text(s, Some("project:C:/work/site")),
        "in project C:/work/site"
    );
    assert_eq!(
        super::words::scope_text(s, Some("agent:codex")),
        "Codex only"
    );
    assert_eq!(super::words::action_text(s, None), "Does not act");
}

#[test]
fn both_languages_fill_every_placeholder_they_name() {
    for s in [&super::strings::RULES_EN, &super::strings::RULES_RU] {
        assert!(s.file_broken.contains("{why}") && s.file_broken.contains("{path}"));
        assert!(s.file_locked.contains("{path}"));
        assert!(s.decided_by.contains("{id}"));
        assert!(s.catches_command.contains("{pattern}"));
    }
    assert_eq!(super::strings::RULES_EN.lang, "en");
    assert_eq!(super::strings::RULES_RU.lang, "ru");
}

#[test]
fn an_asked_rule_waits_in_amber_and_a_refused_or_broken_one_is_red() {
    use super::view::{ActionTone, action_tone};
    assert_eq!(action_tone(Some("allow")), ActionTone::Runs);
    assert_eq!(action_tone(Some("ask")), ActionTone::Waits);
    assert_eq!(action_tone(Some("deny")), ActionTone::Refused);
    assert_eq!(action_tone(None), ActionTone::Refused);
    assert_eq!(action_tone(Some("something new")), ActionTone::Refused);
}

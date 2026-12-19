//! The rules in words: what a rule does, what it catches, where it applies,
//! what the check found, and why something failed. Every text from the
//! engine or the rule file passes through [`crate::outbox::visible`].

use navak_ipc::{RuleOrigin, RuleOutcome, RuleTestResult};

use super::call::TestProblem;
use super::form::{FieldProblem, PatternKind, RuleAction, RuleForm, TargetKind};
use super::strings::RulesStrings;
use super::{Notice, Problem, RuleRow};
use crate::engine::ActionError;
use crate::i18n::Strings;
use crate::outbox::visible;

/// Text on one line: line breaks read as spaces.
fn line(text: &str) -> String {
    visible(text).replace(['\n', '\r', '\t'], " ")
}

/// The action of a rule as the engine sent it; a broken rule has none.
pub fn action_text(s: &RulesStrings, action: Option<&str>) -> &'static str {
    match action.and_then(RuleAction::of) {
        Some(RuleAction::Allow) => s.action_allow,
        Some(RuleAction::Ask) => s.action_ask,
        Some(RuleAction::Deny) => s.action_deny,
        None => s.action_broken,
    }
}

/// Where a rule comes from.
pub fn origin_text(s: &RulesStrings, origin: RuleOrigin) -> &'static str {
    match origin {
        RuleOrigin::Builtin => s.origin_builtin,
        RuleOrigin::Owner | RuleOrigin::Other => s.origin_owner,
        RuleOrigin::Remembered => s.origin_remembered,
    }
}

/// An agent's name as rules scope it.
fn agent_name(s: &RulesStrings, name: &str) -> String {
    match name {
        "claude" => s.agent_claude.to_owned(),
        "codex" => s.agent_codex.to_owned(),
        other => line(other),
    }
}

/// Where a rule applies, from the engine's `scope` (`all`, `agent:<name>`,
/// `project:<path>`, `session:<id>`); none for a broken rule.
pub fn scope_text(s: &RulesStrings, scope: Option<&str>) -> String {
    let Some(scope) = scope else {
        return String::new();
    };
    if scope == "all" {
        return s.scope_all.to_owned();
    }
    match scope.split_once(':') {
        Some(("agent", name)) => s.scope_agent.replace("{agent}", &agent_name(s, name)),
        Some(("project", path)) => s.scope_project.replace("{path}", &line(path)),
        Some(("session", id)) => s.scope_session.replace("{id}", &line(id)),
        _ => s.scope_other.replace("{scope}", &line(scope)),
    }
}

/// What a rule catches, in words, from its fields.
pub fn catches_form(s: &RulesStrings, form: &RuleForm) -> String {
    let target = line(form.target.trim());
    let pattern = line(form.pattern.trim());
    match form.target_kind {
        TargetKind::Mcp => s.catches_mcp.replace("{target}", &target),
        TargetKind::Class => s.catches_class.replace("{class}", &target),
        TargetKind::Tool => {
            let text = match form.pattern_kind {
                PatternKind::None => s.catches_tool,
                PatternKind::Command if form.exact => s.catches_command_exact,
                PatternKind::Command => s.catches_command,
                PatternKind::Path => s.catches_path,
                PatternKind::Args => s.catches_args,
            };
            text.replace("{tool}", &target)
                .replace("{pattern}", &pattern)
        }
    }
}

/// What a row catches: the built-in rule's id, or the rule's fields.
pub fn catches(s: &RulesStrings, row: &RuleRow) -> String {
    match (&row.form, row.info.origin) {
        (_, RuleOrigin::Builtin) => s
            .catches_builtin
            .replace("{id}", &line(row.info.id.as_deref().unwrap_or("?"))),
        (Some(form), _) if !form.partial && !form.target.trim().is_empty() => catches_form(s, form),
        _ => s.catches_unknown.to_owned(),
    }
}

/// The note of a row, when it has one.
pub fn note(s: &RulesStrings, row: &RuleRow) -> Option<String> {
    let form = row.form.as_ref()?;
    let note = form.note.trim();
    (!note.is_empty()).then(|| s.note.replace("{note}", &visible(note)))
}

/// Why a row does not act, when it does not.
pub fn problem(s: &RulesStrings, row: &RuleRow) -> Option<String> {
    row.info
        .problem
        .as_deref()
        .map(|why| s.problem.replace("{why}", &line(why)))
}

/// What an action error means.
pub fn reason(strings: &Strings, error: ActionError) -> &'static str {
    match error {
        ActionError::Busy => strings.reason_busy,
        ActionError::NotFound => strings.reason_not_found,
        ActionError::Rejected => strings.reason_rejected,
        ActionError::Unavailable | ActionError::Unknown => strings.reason_unavailable,
        ActionError::Failed
        | ActionError::TooLarge
        | ActionError::Lost
        | ActionError::IdTaken
        | ActionError::PickUnsupported
        | ActionError::PickExpired => strings.reason_failed,
    }
}

/// The problem over the panel, with the file's place when it is the file.
pub fn problem_text(strings: &Strings, problem: &Problem, path: &str) -> String {
    let s = &strings.rules;
    match problem {
        Problem::Unsupported => s.unsupported.to_owned(),
        Problem::FileBroken => s.file_locked.replace("{path}", path),
        Problem::Failed(error) => s.failed.replace("{reason}", reason(strings, *error)),
        Problem::Refused(why) => s.refused.replace("{why}", &line(why)),
    }
}

/// The broken file, in words.
pub fn file_broken_text(s: &RulesStrings, why: &str, path: &str) -> String {
    s.file_broken
        .replace("{why}", &line(why))
        .replace("{path}", path)
}

/// A notice in words.
pub fn notice_text(s: &RulesStrings, notice: &Notice) -> String {
    match notice {
        Notice::Saved(ids) => s.saved.replace(
            "{ids}",
            &ids.iter().map(|id| line(id)).collect::<Vec<_>>().join(", "),
        ),
        Notice::Deleted(id) => s.deleted.replace("{id}", &line(id)),
        Notice::Gone => s.gone.to_owned(),
    }
}

/// A field's problem in words.
pub fn field_problem_text(s: &RulesStrings, problem: &FieldProblem) -> String {
    match problem {
        FieldProblem::Empty => s.p_empty.to_owned(),
        FieldProblem::BadId => s.p_bad_id.to_owned(),
        FieldProblem::TooLong(max) => s.p_too_long.replace("{max}", &max.to_string()),
        FieldProblem::NotServerTool => s.p_server_tool.to_owned(),
        FieldProblem::BadExample(at) => s.p_bad_example.replace("{line}", &at.to_string()),
        FieldProblem::Engine(why) => s.p_engine.replace("{why}", &line(why)),
    }
}

/// The check's problem in words.
pub fn test_problem_text(s: &RulesStrings, problem: TestProblem) -> &'static str {
    match problem {
        TestProblem::NoTool => s.t_no_tool,
        TestProblem::NoText => s.t_no_text,
        TestProblem::BadJson => s.t_bad_json,
    }
}

/// What the check found: the outcome in words.
pub fn outcome_text(s: &RulesStrings, outcome: RuleOutcome) -> &'static str {
    match outcome {
        RuleOutcome::Allow => s.outcome_allow,
        RuleOutcome::Ask => s.outcome_ask,
        RuleOutcome::Show => s.outcome_show,
        RuleOutcome::Outbox => s.outcome_outbox,
        RuleOutcome::Deny => s.outcome_deny,
        RuleOutcome::Other => s.outcome_other,
    }
}

/// Which rule decided, and the command's class when the engine gave one.
pub fn decided_text(s: &RulesStrings, result: &RuleTestResult) -> String {
    let mut text = match &result.rule_id {
        Some(id) => s.decided_by.replace("{id}", &line(id)),
        None => s.decided_by_none.to_owned(),
    };
    if let Some(class) = &result.class {
        text.push_str(" · ");
        text.push_str(&s.class.replace("{class}", &line(class)));
    }
    text
}

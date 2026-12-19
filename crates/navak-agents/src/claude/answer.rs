//! The `response` of a `control_response` that answers a `can_use_tool`
//! request, built from Navak's agent-neutral [`RequestAnswer`].
//!
//! Shapes as CLI 2.1.302 took them (fixtures `perm_*.stdin.jsonl`):
//! `{"behavior":"allow","updatedInput":{…},"updatedPermissions":[…]?}` and
//! `{"behavior":"deny","message":"…","interrupt":true?}`. `updatedInput` is
//! always sent: older CLIs refused an allow without it.

use navak_core::request::{
    QuestionAnswer, RequestAnswer, RequestDecision, Suggestion, SuggestionScope,
};
use serde_json::{Map, Value, json};

/// Message the agent reads when the user refused without saying why.
const DENIED: &str = "The user did not allow this.";

/// Message the agent reads when the user stopped the turn at the request.
const STOPPED: &str = "The user stopped the turn instead of answering.";

/// Why an answer cannot be sent as given.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnswerError {
    /// `updated_input` is not a JSON object.
    #[error("the changed tool input must be a JSON object")]
    InputNotObject,
    /// `suggestion` names no suggestion of the request.
    #[error("the request offers no suggestion number {0}")]
    NoSuchSuggestion(usize),
    /// `allow_session` needs exactly one narrow rule for this tool among the
    /// agent's suggestions, and there is none (or more than one).
    #[error(
        "the agent offers no single rule for this call to allow for the session; allow it once"
    )]
    NoSessionRule,
    /// The chosen suggestion is not an allow rule for the requested tool
    /// (it would change the mode, add folders, or allow another tool).
    #[error(
        "suggestion number {0} is not a rule for this tool; change the mode with sessions.configure"
    )]
    NotARuleForThisTool(usize),
    /// `allow_session` and a chosen suggestion together.
    #[error("choose one way to remember the answer: allow_session or a suggestion")]
    OneGrantOnly,
    /// A remembered answer with an edited input: the rule would allow the
    /// call as asked, not as edited.
    #[error("an edited call can only be allowed once")]
    GrantWithEditedInput,
    /// An answer names a question the request does not ask.
    #[error("the request asks no question {0:?}")]
    UnknownQuestion(String),
    /// Several choices for a question that takes one.
    #[error("question {0:?} takes one answer")]
    OneChoiceOnly(String),
    /// Allowing a question without answering it.
    #[error("answer the questions (answers or response), or deny")]
    NoAnswers,
    /// The input of this request cannot be replaced (questions, plans).
    #[error("the input of this request cannot be changed")]
    InputNotEditable,
    /// `answers` or `response` for a request that is not a question.
    #[error("answers are only for questions")]
    NotAQuestion,
    /// A field is larger than an answer may carry.
    #[error("{0} is too large")]
    TooLarge(&'static str),
}

/// Largest text (`message`, `response`, one answer) an answer carries.
pub const MAX_ANSWER_TEXT_BYTES: usize = 16 * 1024;

/// Largest edited tool input, in bytes of JSON.
pub const MAX_EDITED_INPUT_BYTES: usize = 1024 * 1024;

/// What the answer needs to know about the request.
#[derive(Debug, Clone, Copy)]
pub struct Asked<'a> {
    /// The tool, as the CLI named it.
    pub tool_name: &'a str,
    /// The input the CLI asked about.
    pub input: &'a Value,
    /// The CLI's `permission_suggestions`.
    pub suggestions: &'a [Value],
}

/// The `response` object for `answer` to the request `asked`.
///
/// The answer is checked against the request first, and nothing is built
/// for one that does not fit:
/// - `allow_session` remembers exactly one rule: the CLI's own `addRules`
///   suggestion for this tool with a concrete `ruleContent`, moved to the
///   `session` destination. Without exactly one such suggestion it is
///   refused; nothing is ever allowed for a whole tool or by changing the
///   mode (that is `sessions.configure`, which keeps the mode rules of 1.7).
/// - A chosen `suggestion` must be such a rule too, goes back as it came
///   (it may name a settings file), and cannot be combined with
///   `allow_session` or with an edited input: a remembered rule would cover
///   the call as asked, not as edited.
/// - Questions take `answers` by question text (one label for a
///   single-choice question; free text counts as a label) or a `response`;
///   their input cannot be replaced. Other requests take no answers.
/// - `cancel` refuses with `interrupt`, which stops the turn.
///
/// # Errors
/// See [`AnswerError`].
pub fn response(asked: Asked<'_>, answer: &RequestAnswer) -> Result<Value, AnswerError> {
    check_sizes(answer)?;
    let question = asked.tool_name == QUESTION_TOOL;
    match answer.decision {
        RequestDecision::AllowOnce | RequestDecision::AllowSession => {
            let mut input = match &answer.updated_input {
                Some(_) if question || asked.tool_name == PLAN_TOOL => {
                    return Err(AnswerError::InputNotEditable);
                }
                Some(Value::Object(map)) => map.clone(),
                Some(_) => return Err(AnswerError::InputNotObject),
                None => match asked.input {
                    Value::Object(map) => map.clone(),
                    _ => Map::new(),
                },
            };
            if question {
                check_answers(asked.input, answer)?;
            } else if answer.answers.is_some() || answer.response.is_some() {
                return Err(AnswerError::NotAQuestion);
            }
            if let Some(answers) = &answer.answers {
                input.insert("answers".to_owned(), json!(answers));
            }
            if let Some(text) = &answer.response {
                input.insert("response".to_owned(), json!(text));
            }
            let grant = grant(asked, answer)?;
            let mut body = json!({"behavior": "allow", "updatedInput": Value::Object(input)});
            if let Some(rule) = grant {
                body["updatedPermissions"] = json!([rule]);
            }
            Ok(body)
        }
        RequestDecision::Deny => Ok(json!({
            "behavior": "deny",
            "message": answer.message.as_deref().unwrap_or(DENIED),
        })),
        RequestDecision::Cancel => Ok(json!({
            "behavior": "deny",
            "message": answer.message.as_deref().unwrap_or(STOPPED),
            "interrupt": true,
        })),
    }
}

/// The CLI's tool for questions with options.
const QUESTION_TOOL: &str = "AskUserQuestion";

/// The CLI's tool for leaving plan mode.
const PLAN_TOOL: &str = "ExitPlanMode";

fn check_sizes(answer: &RequestAnswer) -> Result<(), AnswerError> {
    let long = |text: &Option<String>| {
        text.as_ref()
            .is_some_and(|t| t.len() > MAX_ANSWER_TEXT_BYTES)
    };
    if long(&answer.message) {
        return Err(AnswerError::TooLarge("message"));
    }
    if long(&answer.response) {
        return Err(AnswerError::TooLarge("response"));
    }
    if let Some(answers) = &answer.answers {
        let labels = answers.iter().flat_map(|(question, answer)| {
            let labels: Vec<&String> = match answer {
                QuestionAnswer::One(label) => vec![label],
                QuestionAnswer::Many(labels) => labels.iter().collect(),
            };
            std::iter::once(question).chain(labels)
        });
        let total: usize = labels.map(String::len).sum();
        if total > MAX_ANSWER_TEXT_BYTES * 4 {
            return Err(AnswerError::TooLarge("answers"));
        }
    }
    if let Some(input) = &answer.updated_input
        && serde_json::to_vec(input).map_or(usize::MAX, |b| b.len()) > MAX_EDITED_INPUT_BYTES
    {
        return Err(AnswerError::TooLarge("updated_input"));
    }
    Ok(())
}

/// Answers must name questions the request asks, one label for a
/// single-choice question, and something must be answered.
fn check_answers(input: &Value, answer: &RequestAnswer) -> Result<(), AnswerError> {
    let answered = answer.answers.as_ref().is_some_and(|a| !a.is_empty());
    if !answered && answer.response.as_deref().is_none_or(str::is_empty) {
        return Err(AnswerError::NoAnswers);
    }
    let questions = input
        .get("questions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for (text, given) in answer.answers.iter().flatten() {
        let Some(asked) = questions
            .iter()
            .find(|q| q.get("question").and_then(Value::as_str) == Some(text.as_str()))
        else {
            return Err(AnswerError::UnknownQuestion(text.clone()));
        };
        let many = asked.get("multiSelect").and_then(Value::as_bool) == Some(true);
        match given {
            QuestionAnswer::Many(labels) if !many && labels.len() != 1 => {
                return Err(AnswerError::OneChoiceOnly(text.clone()));
            }
            QuestionAnswer::Many(labels) if labels.is_empty() => {
                return Err(AnswerError::NoAnswers);
            }
            _ => {}
        }
    }
    Ok(())
}

/// The decisions [`response`] can build for the request `asked`: a refusal
/// and a one-time allow always, `allow_session` only when the CLI offers
/// exactly one narrow rule for the tool (what [`response`] then remembers).
pub fn allowed_decisions(asked: Asked<'_>) -> Vec<RequestDecision> {
    let mut allowed = vec![RequestDecision::AllowOnce];
    let mut rules = asked
        .suggestions
        .iter()
        .filter(|s| is_rule_for(s, asked.tool_name));
    if let (Some(_), None) = (rules.next(), rules.next()) {
        allowed.push(RequestDecision::AllowSession);
    }
    allowed.extend(RequestDecision::REFUSALS);
    allowed
}

/// One of the CLI's `permission_suggestions` with a label and a scope.
pub fn describe_suggestion(raw: &Value) -> Suggestion {
    let text = |key: &str| raw.get(key).and_then(Value::as_str);
    let scope = match text("destination") {
        Some("session") => SuggestionScope::Session,
        Some("localSettings") => SuggestionScope::Local,
        Some("projectSettings") => SuggestionScope::Project,
        Some("userSettings") => SuggestionScope::User,
        _ => SuggestionScope::Other,
    };
    let label = match text("type") {
        Some(kind @ ("addRules" | "replaceRules" | "removeRules")) => {
            let rules: Vec<String> = raw
                .get("rules")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .map(|rule| {
                    let tool = rule.get("toolName").and_then(Value::as_str).unwrap_or("?");
                    match rule.get("ruleContent").and_then(Value::as_str) {
                        Some(content) => format!("{tool}({content})"),
                        None => tool.to_owned(),
                    }
                })
                .collect();
            let verb = match (kind, text("behavior")) {
                ("removeRules", _) => "Forget",
                (_, Some("deny")) => "Deny",
                (_, Some("ask")) => "Always ask for",
                _ => "Allow",
            };
            format!("{verb} {}", rules.join(", "))
        }
        Some("setMode") => format!("Switch to mode {}", text("mode").unwrap_or("?")),
        Some("addDirectories") => {
            let dirs: Vec<&str> = raw
                .get("directories")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            format!("Allow folders {}", dirs.join(", "))
        }
        Some(other) => other.to_owned(),
        None => String::new(),
    };
    Suggestion {
        label: crate::clip_label(&label),
        scope,
        raw: raw.clone(),
    }
}

/// Whether `suggestion` is an allow rule for `tool` and nothing else: every
/// rule names the tool and a concrete content.
fn is_rule_for(suggestion: &Value, tool: &str) -> bool {
    let rules = suggestion.get("rules").and_then(Value::as_array);
    suggestion.get("type").and_then(Value::as_str) == Some("addRules")
        && suggestion.get("behavior").and_then(Value::as_str) == Some("allow")
        && rules.is_some_and(|rules| {
            !rules.is_empty()
                && rules.iter().all(|rule| {
                    rule.get("toolName").and_then(Value::as_str) == Some(tool)
                        && rule
                            .get("ruleContent")
                            .and_then(Value::as_str)
                            .is_some_and(|content| !content.trim().is_empty())
                })
        })
}

/// The one permission update the answer asks for, if any.
fn grant(asked: Asked<'_>, answer: &RequestAnswer) -> Result<Option<Value>, AnswerError> {
    let session = answer.decision == RequestDecision::AllowSession;
    if (session || answer.suggestion.is_some()) && answer.updated_input.is_some() {
        return Err(AnswerError::GrantWithEditedInput);
    }
    match (session, answer.suggestion) {
        (true, Some(_)) => Err(AnswerError::OneGrantOnly),
        (true, None) => {
            let mut offered = asked
                .suggestions
                .iter()
                .filter(|s| is_rule_for(s, asked.tool_name));
            match (offered.next(), offered.next()) {
                (Some(rule), None) => {
                    let mut rule = rule.clone();
                    rule["destination"] = json!("session");
                    Ok(Some(rule))
                }
                _ => Err(AnswerError::NoSessionRule),
            }
        }
        (false, Some(index)) => {
            let chosen = asked
                .suggestions
                .get(index)
                .ok_or(AnswerError::NoSuchSuggestion(index))?;
            if !is_rule_for(chosen, asked.tool_name) {
                return Err(AnswerError::NotARuleForThisTool(index));
            }
            Ok(Some(chosen.clone()))
        }
        (false, None) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn bash() -> (Value, Vec<Value>) {
        // The request of fixture `perm_bash_allow.jsonl`, paths shortened.
        let input = json!({"command": "touch probe-file.txt && echo navak-probe-1",
                           "description": "Create probe file and echo marker"});
        let suggestions = vec![
            json!({"type": "addRules", "rules": [{"toolName": "Bash",
                   "ruleContent": "touch probe-file.txt && echo navak-probe-1"}],
                   "behavior": "allow", "destination": "localSettings"}),
            json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"}),
        ];
        (input, suggestions)
    }

    fn asked<'a>(tool: &'a str, input: &'a Value, suggestions: &'a [Value]) -> Asked<'a> {
        Asked {
            tool_name: tool,
            input,
            suggestions,
        }
    }

    #[test]
    fn allowing_once_should_send_the_input_as_it_came() {
        let (input, suggestions) = bash();
        let answer = RequestAnswer::new(RequestDecision::AllowOnce);

        let body = response(asked("Bash", &input, &suggestions), &answer).unwrap();

        assert_eq!(body, json!({"behavior": "allow", "updatedInput": input}));
    }

    #[test]
    fn allowing_a_changed_command_should_send_the_change() {
        let (input, suggestions) = bash();
        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.updated_input = Some(json!({"command": "echo other"}));

        let body = response(asked("Bash", &input, &suggestions), &answer).unwrap();
        let refused = {
            answer.updated_input = Some(json!("echo other"));
            response(asked("Bash", &input, &suggestions), &answer)
        };

        assert_eq!(body["updatedInput"], json!({"command": "echo other"}));
        assert_eq!(refused, Err(AnswerError::InputNotObject));
    }

    #[test]
    fn allowing_for_the_session_should_remember_the_offered_rule_for_the_session_only() {
        let (input, suggestions) = bash();
        let answer = RequestAnswer::new(RequestDecision::AllowSession);

        let body = response(asked("Bash", &input, &suggestions), &answer).unwrap();

        assert_eq!(
            body["updatedPermissions"],
            json!([{"type": "addRules", "rules": [{"toolName": "Bash",
                    "ruleContent": "touch probe-file.txt && echo navak-probe-1"}],
                    "behavior": "allow", "destination": "session"}])
        );
    }

    #[test]
    fn allowing_for_the_session_without_a_narrow_rule_on_offer_should_be_refused() {
        let input = json!({"file_path": "notes.txt"});
        let mode_only =
            vec![json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"})];
        let two = vec![
            json!({"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "a"}],
                   "behavior": "allow", "destination": "localSettings"}),
            json!({"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "b"}],
                   "behavior": "allow", "destination": "localSettings"}),
        ];
        let other_tool = vec![json!({"type": "addRules",
            "rules": [{"toolName": "Write", "ruleContent": "x"}], "behavior": "allow",
            "destination": "localSettings"})];
        let answer = RequestAnswer::new(RequestDecision::AllowSession);

        for (tool, offered) in [("Edit", &mode_only), ("Bash", &two), ("Bash", &other_tool)] {
            let sent = response(asked(tool, &input, offered), &answer);
            assert_eq!(sent, Err(AnswerError::NoSessionRule), "{tool} {offered:?}");
        }
    }

    #[test]
    fn a_chosen_suggestion_that_is_not_a_rule_for_this_tool_should_be_refused() {
        let (input, suggestions) = bash();
        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.suggestion = Some(1);

        let mode = response(asked("Bash", &input, &suggestions), &answer);
        answer.decision = RequestDecision::AllowSession;
        answer.suggestion = Some(0);
        let both = response(asked("Bash", &input, &suggestions), &answer);
        answer.decision = RequestDecision::AllowOnce;
        answer.updated_input = Some(json!({"command": "rm -rf /"}));
        let edited = response(asked("Bash", &input, &suggestions), &answer);

        assert_eq!(mode, Err(AnswerError::NotARuleForThisTool(1)));
        assert_eq!(both, Err(AnswerError::OneGrantOnly));
        assert_eq!(edited, Err(AnswerError::GrantWithEditedInput));
    }

    fn question() -> Value {
        json!({"questions": [
            {"question": "Colour?", "header": "Colour", "multiSelect": false,
             "options": [{"label": "Red"}, {"label": "Blue"}]}]})
    }

    #[test]
    fn answers_that_do_not_fit_the_question_should_be_refused() {
        let input = question();
        let with = |answers: Vec<(&str, QuestionAnswer)>| {
            let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
            answer.answers = Some(
                answers
                    .into_iter()
                    .map(|(q, a)| (q.to_owned(), a))
                    .collect(),
            );
            response(asked("AskUserQuestion", &input, &[]), &answer)
        };

        let unknown = with(vec![("Color?", QuestionAnswer::One("Red".to_owned()))]);
        let many = with(vec![(
            "Colour?",
            QuestionAnswer::Many(vec!["Red".to_owned(), "Blue".to_owned()]),
        )]);
        let none = response(
            asked("AskUserQuestion", &input, &[]),
            &RequestAnswer::new(RequestDecision::AllowOnce),
        );
        let mut replaced = RequestAnswer::new(RequestDecision::AllowOnce);
        replaced.updated_input = Some(json!({"questions": []}));
        replaced.answers = Some(BTreeMap::from([(
            "Colour?".to_owned(),
            QuestionAnswer::One("Red".to_owned()),
        )]));
        let replaced = response(asked("AskUserQuestion", &input, &[]), &replaced);
        let free = with(vec![("Colour?", QuestionAnswer::One("Зелёный".to_owned()))]);

        assert_eq!(
            unknown,
            Err(AnswerError::UnknownQuestion("Color?".to_owned()))
        );
        assert_eq!(many, Err(AnswerError::OneChoiceOnly("Colour?".to_owned())));
        assert_eq!(none, Err(AnswerError::NoAnswers));
        assert_eq!(replaced, Err(AnswerError::InputNotEditable));
        assert!(free.is_ok(), "free text is an answer: {free:?}");
    }

    #[test]
    fn answers_to_something_that_is_not_a_question_should_be_refused() {
        let (input, suggestions) = bash();
        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.response = Some("yes".to_owned());

        let sent = response(asked("Bash", &input, &suggestions), &answer);

        assert_eq!(sent, Err(AnswerError::NotAQuestion));
    }

    #[test]
    fn an_oversized_answer_should_be_refused_before_it_is_built() {
        let (input, suggestions) = bash();
        let mut answer = RequestAnswer::new(RequestDecision::Deny);
        answer.message = Some("x".repeat(MAX_ANSWER_TEXT_BYTES + 1));

        let sent = response(asked("Bash", &input, &suggestions), &answer);

        assert_eq!(sent, Err(AnswerError::TooLarge("message")));
    }

    #[test]
    fn a_chosen_suggestion_should_go_back_as_it_came() {
        let (input, suggestions) = bash();
        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.suggestion = Some(0);

        let body = response(asked("Bash", &input, &suggestions), &answer).unwrap();
        answer.suggestion = Some(7);
        let missing = response(asked("Bash", &input, &suggestions), &answer);

        assert_eq!(body["updatedPermissions"], json!([suggestions[0]]));
        assert_eq!(missing, Err(AnswerError::NoSuchSuggestion(7)));
    }

    #[test]
    fn refusing_should_send_the_reason_and_stopping_should_interrupt() {
        let (input, suggestions) = bash();
        let mut deny = RequestAnswer::new(RequestDecision::Deny);
        deny.message = Some("Not in this folder.".to_owned());
        let cancel = RequestAnswer::new(RequestDecision::Cancel);

        let denied = response(asked("Bash", &input, &suggestions), &deny).unwrap();
        let stopped = response(asked("Bash", &input, &suggestions), &cancel).unwrap();

        assert_eq!(
            denied,
            json!({"behavior": "deny", "message": "Not in this folder."})
        );
        assert_eq!(stopped["interrupt"], json!(true));
        assert_eq!(stopped["behavior"], json!("deny"));
    }

    #[test]
    fn answers_to_questions_should_be_added_to_the_input() {
        let input = json!({"questions": [
            {"question": "Which fruits do you like?", "header": "Fruits", "multiSelect": true,
             "options": [{"label": "Apple"}, {"label": "Pear"}, {"label": "Plum"}]},
            {"question": "Favourite colour?", "header": "Colour", "multiSelect": false,
             "options": [{"label": "Red"}, {"label": "Blue"}]}]});
        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.answers = Some(BTreeMap::from([
            (
                "Which fruits do you like?".to_owned(),
                QuestionAnswer::Many(vec!["Apple".to_owned(), "Pear".to_owned()]),
            ),
            (
                "Favourite colour?".to_owned(),
                QuestionAnswer::One("Зелёный".to_owned()),
            ),
        ]));
        answer.response = Some("Either is fine.".to_owned());

        let body = response(asked("AskUserQuestion", &input, &[]), &answer).unwrap();

        assert_eq!(body["updatedInput"]["questions"], input["questions"]);
        assert_eq!(
            body["updatedInput"]["answers"],
            json!({"Which fruits do you like?": ["Apple", "Pear"], "Favourite colour?": "Зелёный"})
        );
        assert_eq!(body["updatedInput"]["response"], json!("Either is fine."));
    }

    #[test]
    fn every_allowed_decision_should_build_an_answer_and_no_other_allow_should() {
        let (input, suggestions) = bash();
        let two_rules = [suggestions[0].clone(), suggestions[0].clone()];
        let cases: [(&[Value], &[RequestDecision]); 3] = [
            (
                &suggestions,
                &[
                    RequestDecision::AllowOnce,
                    RequestDecision::AllowSession,
                    RequestDecision::Deny,
                    RequestDecision::Cancel,
                ],
            ),
            (
                &[],
                &[
                    RequestDecision::AllowOnce,
                    RequestDecision::Deny,
                    RequestDecision::Cancel,
                ],
            ),
            (
                &two_rules,
                &[
                    RequestDecision::AllowOnce,
                    RequestDecision::Deny,
                    RequestDecision::Cancel,
                ],
            ),
        ];
        for (offered, expected) in cases {
            let request = asked("Bash", &input, offered);
            assert_eq!(allowed_decisions(request), expected);
            let session = response(request, &RequestAnswer::new(RequestDecision::AllowSession));
            assert_eq!(
                session.is_ok(),
                expected.contains(&RequestDecision::AllowSession)
            );
        }
    }

    #[test]
    fn suggestions_should_be_labelled_with_their_rules_and_scoped_by_destination() {
        let (_, suggestions) = bash();

        let described: Vec<_> = suggestions.iter().map(describe_suggestion).collect();

        assert_eq!(
            described
                .iter()
                .map(|s| (s.label.as_str(), s.scope))
                .collect::<Vec<_>>(),
            [
                (
                    "Allow Bash(touch probe-file.txt && echo navak-probe-1)",
                    SuggestionScope::Local
                ),
                ("Switch to mode acceptEdits", SuggestionScope::Session),
            ]
        );
        assert_eq!(described[0].raw, suggestions[0]);
    }

    #[test]
    fn a_long_label_should_be_cut_on_a_character_boundary() {
        let content = "ё".repeat(400);
        let raw = json!({"type": "addRules", "behavior": "allow", "destination": "session",
                         "rules": [{"toolName": "Bash", "ruleContent": content}]});

        let label = describe_suggestion(&raw).label;

        assert!(label.len() <= navak_core::request::MAX_SUGGESTION_LABEL_BYTES);
        assert!(label.ends_with('…'));
    }
}

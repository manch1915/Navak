//! What a request asks, read from its JSON, and the answers the card can
//! give, built in the engine's agent-neutral form ([`RequestAnswer`]).
//!
//! Remembering an answer is offered only the way the agent proposed it:
//! "for this session" shows exactly the one rule the engine would send
//! (`docs/ipc.md`: the single `addRules` allow suggestion for this tool with
//! a concrete `ruleContent`), and "always" shows each such suggestion with
//! where the agent would write it. Nothing is made up here; with no such
//! suggestion the choice is not offered. A suggestion is offered only when
//! the card can show all of it: a place it cannot name, or a field it does
//! not show, would go out unseen, so such a suggestion is not offered.
//!
//! Allowing is offered only when the card shows the whole input the agent
//! would run ([`blocked`]); refusing always is. Every text the card shows
//! passes through [`crate::requests::display::visible`].

use std::collections::BTreeMap;

use navak_core::request::{
    PendingRequest, QuestionAnswer, RequestAnswer, RequestDecision, RequestKind,
};
use serde_json::Value;

use super::display::{Lines, visible};

/// How the user answers a permission (or plan) request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionChoice {
    /// Allow this call.
    AllowOnce,
    /// Allow this call and the agent's one rule for it until the session's
    /// process ends.
    AllowSession,
    /// Allow this call and remember it the way suggestion `n` says.
    AllowAlways(usize),
    /// Refuse; the agent reads the text (none: the engine's own sentence).
    Deny(String),
    /// Refuse and stop the turn.
    Cancel,
}

impl PermissionChoice {
    /// Whether the choice lets the call run.
    pub fn allows(&self) -> bool {
        matches!(
            self,
            Self::AllowOnce | Self::AllowSession | Self::AllowAlways(_)
        )
    }
}

/// The answer for `choice`, or `None` when the request does not offer it
/// (a session or remembered rule the agent did not suggest), or when it
/// allows and the card cannot show the whole input (`blocked`, from
/// [`blocked`]): refusing is the only answer then.
pub fn permission_answer(
    request: &PendingRequest,
    choice: &PermissionChoice,
    blocked: Option<Incomplete>,
) -> Option<RequestAnswer> {
    if blocked.is_some() && choice.allows() {
        return None;
    }
    match choice {
        PermissionChoice::AllowOnce => Some(RequestAnswer::new(RequestDecision::AllowOnce)),
        PermissionChoice::AllowSession => {
            session_rule(request)?;
            Some(RequestAnswer::new(RequestDecision::AllowSession))
        }
        PermissionChoice::AllowAlways(index) => {
            remember_options(request)
                .iter()
                .find(|option| option.index == *index)?;
            let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
            answer.suggestion = Some(*index);
            Some(answer)
        }
        PermissionChoice::Deny(text) => {
            let mut answer = RequestAnswer::new(RequestDecision::Deny);
            let text = text.trim();
            if !text.is_empty() {
                answer.message = Some(text.to_owned());
            }
            Some(answer)
        }
        PermissionChoice::Cancel => Some(RequestAnswer::new(RequestDecision::Cancel)),
    }
}

/// Fields of a suggestion the card shows; one with others is not offered.
const SUGGESTION_FIELDS: [&str; 4] = ["type", "behavior", "rules", "destination"];
/// Fields of one rule the card shows.
const RULE_FIELDS: [&str; 2] = ["toolName", "ruleContent"];

/// Whether `value` is an object with no field outside `fields`.
fn only_fields(value: &Value, fields: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.keys().all(|key| fields.contains(&key.as_str())))
}

/// Whether `suggestion` is an allow rule for `tool` and nothing else, as
/// the engine checks it, with no field the card does not show: the engine
/// passes a suggestion on as it came, so all of it must be on the card.
fn is_rule_for(suggestion: &Value, tool: &str) -> bool {
    let rules = suggestion.get("rules").and_then(Value::as_array);
    only_fields(suggestion, &SUGGESTION_FIELDS)
        && suggestion.get("type").and_then(Value::as_str) == Some("addRules")
        && suggestion.get("behavior").and_then(Value::as_str) == Some("allow")
        && rules.is_some_and(|rules| {
            !rules.is_empty()
                && rules.iter().all(|rule| {
                    only_fields(rule, &RULE_FIELDS)
                        && rule.get("toolName").and_then(Value::as_str) == Some(tool)
                        && rule
                            .get("ruleContent")
                            .and_then(Value::as_str)
                            .is_some_and(|content| !content.trim().is_empty())
                })
        })
}

/// The rules of a suggestion as the agent writes them: `Bash(npm test:*)`,
/// one line each whatever they hold.
fn rules_of(suggestion: &Value) -> Vec<String> {
    suggestion
        .get("rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|rule| {
            let tool = rule.get("toolName").and_then(Value::as_str)?;
            let content = rule.get("ruleContent").and_then(Value::as_str)?;
            Some(visible(&format!("{tool}({content})"), Lines::Escape))
        })
        .collect()
}

/// The rules "for this session" would add: those of the only allow rule
/// the agent suggested for this tool. `None` when there is no such
/// suggestion or more than one, as the engine refuses then.
pub fn session_rule(request: &PendingRequest) -> Option<Vec<String>> {
    if !matches!(request.kind, RequestKind::Permission) {
        return None;
    }
    let mut offered = request
        .suggestions
        .iter()
        .filter(|suggestion| is_rule_for(&suggestion.raw, &request.tool_name));
    match (offered.next(), offered.next()) {
        (Some(rule), None) => Some(rules_of(&rule.raw)),
        _ => None,
    }
}

/// Where a remembered rule goes, as the agent named it. Only places the
/// card can name are offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    /// This project, only on this machine (`localSettings`).
    Local,
    /// This project, shared (`projectSettings`).
    Project,
    /// Every project of the user (`userSettings`).
    User,
}

/// One way to remember an allowed call that the agent offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remember {
    /// Its number among the request's suggestions.
    pub index: usize,
    /// Its rules, as the agent writes them.
    pub rules: Vec<String>,
    /// Where it would be written.
    pub destination: Destination,
}

/// The suggestions "always allow" can use: allow rules for this tool that
/// go to a settings file the card can name (one going to the session is
/// "for this session"; one going elsewhere, or nowhere named, is not
/// offered: the user would agree to a place they cannot see).
pub fn remember_options(request: &PendingRequest) -> Vec<Remember> {
    if !matches!(request.kind, RequestKind::Permission) {
        return Vec::new();
    }
    request
        .suggestions
        .iter()
        .enumerate()
        .filter(|(_, suggestion)| is_rule_for(&suggestion.raw, &request.tool_name))
        .filter_map(|(index, suggestion)| {
            let destination = match suggestion.raw.get("destination").and_then(Value::as_str) {
                Some("localSettings") => Destination::Local,
                Some("projectSettings") => Destination::Project,
                Some("userSettings") => Destination::User,
                _ => return None,
            };
            Some(Remember {
                index,
                rules: rules_of(&suggestion.raw),
                destination,
            })
        })
        .collect()
}

/// What "remember" on a card would keep a tool rule of Navak's for: the
/// narrowest rule the engine makes from the request (`docs/ipc.md`,
/// «Правила по инструментам»). The card says it in words before the press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The program of this command and at most two words of its subcommand.
    Command,
    /// This one file.
    File(String),
    /// This one MCP tool, `server/tool`.
    Mcp(String),
}

/// Where a remembered rule acts, and whether it allows or refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RememberChoice {
    /// Allow calls like this one (else refuse them).
    pub allow: bool,
    /// This session only (else the session's project folder).
    pub session: bool,
}

impl RememberChoice {
    /// The scope as the protocol names it.
    pub fn scope(self) -> navak_ipc::RememberScope {
        if self.session {
            navak_ipc::RememberScope::Session
        } else {
            navak_ipc::RememberScope::Project
        }
    }
}

/// What a remembered rule for `request` would cover, or `None` when no
/// narrow rule can: not a permission to run a tool, a plan, a call with no
/// command, file or MCP tool to name (a whole tool is never remembered).
/// The engine refuses the rest itself (an outward command, one it cannot
/// read); the card then says so and the request stays open.
pub fn remember_reach(request: &PendingRequest, what: &Subject) -> Option<Reach> {
    if request.kind != RequestKind::Permission || what.plan.is_some() {
        return None;
    }
    if let Some(rest) = request.tool_name.strip_prefix("mcp__")
        && let Some((server, tool)) = rest.split_once("__")
        && !server.is_empty()
        && !tool.is_empty()
    {
        return Some(Reach::Mcp(visible(
            &format!("{server}/{tool}"),
            Lines::Escape,
        )));
    }
    if what.command.is_some() {
        return Some(Reach::Command);
    }
    what.path.clone().map(Reach::File)
}

/// The answer for "remember" with `choice`, or `None` when the card does not
/// offer it: no narrow rule covers the request ([`remember_reach`]), or it
/// allows and the card cannot show the whole input. A refusal carries the
/// reason written on the card, as plain "deny" does.
pub fn remember_answer(
    request: &PendingRequest,
    what: &Subject,
    choice: RememberChoice,
    reason: &str,
    blocked: Option<Incomplete>,
) -> Option<RequestAnswer> {
    remember_reach(request, what)?;
    if choice.allow {
        if blocked.is_some() {
            return None;
        }
        return Some(RequestAnswer::new(RequestDecision::AllowOnce));
    }
    let mut answer = RequestAnswer::new(RequestDecision::Deny);
    let reason = reason.trim();
    if !reason.is_empty() {
        answer.message = Some(reason.to_owned());
    }
    Some(answer)
}

/// Why the card cannot show the whole input of a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Incomplete {
    /// The engine kept the input (too large to send with the request): the
    /// card knows its size only, until `requests.input` brings it
    /// ([`super::input`]).
    LeftOut,
    /// The input is past [`DISPLAY_LIMIT_BYTES`].
    TooLong,
}

/// What a permission request is about, for the card: every field of the
/// input, each whole, through [`visible`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Subject {
    /// A shell command.
    pub command: Option<String>,
    /// A file or folder.
    pub path: Option<String>,
    /// A web address.
    pub url: Option<String>,
    /// A search pattern.
    pub pattern: Option<String>,
    /// A plan to approve.
    pub plan: Option<String>,
    /// Every other field of the input, by name, in order: text as it is,
    /// anything else as compact JSON. An input that is not an object is one
    /// entry with an empty name.
    pub rest: Vec<(String, String)>,
    /// The input is an edit whose old and new text the card shows as its
    /// diff, or as both sides while the diff is not ready.
    pub edit: bool,
    /// Why the card cannot show the whole input, if it cannot.
    pub incomplete: Option<Incomplete>,
}

/// The largest input, in bytes of JSON, the card shows; past it allowing is
/// not offered. The engine sends an input with its request up to
/// [`navak_core::request::MAX_REQUEST_INPUT_BYTES`] (64 KiB), and hands a
/// larger one out by `requests.input` up to
/// [`navak_core::request::MAX_REQUEST_FULL_INPUT_BYTES`], which this
/// matches; it bounds an engine that would send more.
/// A mebibyte is about 20,000 lines: far past what a person reads before
/// allowing, while the viewer's lines for it (text plus a few dozen bytes a
/// line) stay a few MiB of the window's 150 MB.
pub const DISPLAY_LIMIT_BYTES: usize = 1 << 20;

/// The first of `keys` that holds non-empty text, and its key.
fn text_of<'a>(input: &'a Value, keys: &[&'static str]) -> Option<(&'static str, &'a str)> {
    keys.iter().find_map(|key| {
        input
            .get(*key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(|text| (*key, text))
    })
}

/// The fields of an edit its diff shows whole, read the way the diff reads
/// them (`crate::feed_view::row::edit_pairs`). Anything else, such as
/// `replace_all`, stays among the fields the card lists.
fn edit_fields(input: &Value) -> &'static [&'static str] {
    let pair = |value: &Value| {
        value.get("old_string").and_then(Value::as_str).is_some()
            && value.get("new_string").and_then(Value::as_str).is_some()
    };
    match input.get("edits").and_then(Value::as_array) {
        Some(edits)
            if !edits.is_empty()
                && edits
                    .iter()
                    .all(|edit| pair(edit) && only_fields(edit, &["old_string", "new_string"])) =>
        {
            &["edits"]
        }
        Some(_) => &[],
        None if pair(input) => &["old_string", "new_string"],
        None => &[],
    }
}

/// What `request` is about.
pub fn subject(request: &PendingRequest) -> Subject {
    let input = &request.input;
    let mut used: Vec<&str> = Vec::new();
    let mut take = |keys: &[&'static str], lines: Lines| {
        text_of(input, keys).map(|(key, text)| {
            used.push(key);
            visible(text, lines)
        })
    };
    let command = take(&["command", "cmd"], Lines::Keep);
    let path = take(&["file_path", "notebook_path", "path"], Lines::Escape);
    let url = take(&["url"], Lines::Escape);
    let pattern = take(&["pattern", "query"], Lines::Escape);
    let plan = take(&["plan"], Lines::Keep);
    let edit_keys = edit_fields(input);
    used.extend_from_slice(edit_keys);
    let mut subject = Subject {
        command,
        path: path.or_else(|| {
            request
                .blocked_path
                .as_deref()
                .map(|path| visible(path, Lines::Escape))
        }),
        url,
        pattern,
        plan,
        rest: Vec::new(),
        edit: !edit_keys.is_empty(),
        incomplete: None,
    };
    // The size the engine gave, or the real one if larger: neither is
    // taken on trust alone.
    let bytes = serde_json::to_vec(input)
        .map_or(usize::MAX, |b| b.len())
        .max(usize::try_from(request.input_bytes).unwrap_or(usize::MAX));
    if input.is_null() && request.input_bytes > 0 {
        subject.incomplete = Some(Incomplete::LeftOut);
    } else if bytes > DISPLAY_LIMIT_BYTES {
        subject.incomplete = Some(Incomplete::TooLong);
        return subject;
    }
    let fields: Vec<(String, &Value)> = match input {
        Value::Null => Vec::new(),
        Value::Object(map) => map
            .iter()
            .filter(|(key, _)| !used.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value))
            .collect(),
        other => vec![(String::new(), other)],
    };
    for (key, value) in fields {
        let text = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        subject
            .rest
            .push((visible(&key, Lines::Escape), visible(&text, Lines::Keep)));
    }
    subject
}

/// Why the card cannot show the whole input it is about (`what`, from
/// [`subject`]), if it cannot: the engine kept the input, or it is past
/// [`DISPLAY_LIMIT_BYTES`]. Anything else the card shows whole, in a viewer
/// that scrolls ([`super::shown`]).
pub fn blocked(what: &Subject) -> Option<Incomplete> {
    what.incomplete
}

/// One option of a question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionOption {
    /// What is sent back when chosen.
    pub label: String,
    /// What it means, when the agent says.
    pub description: Option<String>,
}

/// One question of an `AskUserQuestion` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    /// The question; answers are keyed by it.
    pub text: String,
    /// A short heading, when the agent gives one.
    pub header: Option<String>,
    /// The options.
    pub options: Vec<QuestionOption>,
    /// Several options may be chosen.
    pub multiple: bool,
}

/// The questions of a question request, in order. Questions without text
/// or repeated texts are left out: an answer is keyed by the text.
pub fn questions(request: &PendingRequest) -> Vec<Question> {
    let mut seen = Vec::new();
    request
        .input
        .get("questions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|question| {
            let text = question.get("question").and_then(Value::as_str)?.to_owned();
            if text.is_empty() || seen.contains(&text) {
                return None;
            }
            seen.push(text.clone());
            let mut labels = Vec::new();
            let options = question
                .get("options")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|option| {
                    let label = option.get("label").and_then(Value::as_str)?.to_owned();
                    if label.is_empty() || labels.contains(&label) {
                        return None;
                    }
                    labels.push(label.clone());
                    Some(QuestionOption {
                        label,
                        description: option
                            .get("description")
                            .and_then(Value::as_str)
                            .filter(|d| !d.is_empty())
                            .map(str::to_owned),
                    })
                })
                .collect();
            Some(Question {
                text,
                header: question
                    .get("header")
                    .and_then(Value::as_str)
                    .filter(|h| !h.is_empty())
                    .map(str::to_owned),
                options,
                multiple: question.get("multiSelect").and_then(Value::as_bool) == Some(true),
            })
        })
        .collect()
}

/// What the user picked for one question: options by number and their own
/// text ("Other").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picked {
    /// Numbers of chosen options.
    pub options: Vec<usize>,
    /// Free text, when written.
    pub other: Option<String>,
}

/// The answer to `questions` from what was picked, one entry per question
/// in order. A single-choice question takes the free text over an option
/// (the field says "instead"); a multiple-choice one takes both. `None`
/// when a question is left without an answer.
pub fn question_answer(questions: &[Question], picked: &[Picked]) -> Option<RequestAnswer> {
    let mut answers = BTreeMap::new();
    for (index, question) in questions.iter().enumerate() {
        let picked = picked.get(index)?;
        let other = picked
            .other
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let mut labels: Vec<String> = picked
            .options
            .iter()
            .filter_map(|n| question.options.get(*n))
            .map(|option| option.label.clone())
            .collect();
        let answer = if question.multiple {
            labels.extend(other);
            if labels.is_empty() {
                return None;
            }
            QuestionAnswer::Many(labels)
        } else {
            match other {
                Some(text) => QuestionAnswer::One(text),
                None => QuestionAnswer::One(labels.into_iter().next()?),
            }
        };
        answers.insert(question.text.clone(), answer);
    }
    if answers.is_empty() {
        return None;
    }
    let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
    answer.answers = Some(answers);
    Some(answer)
}

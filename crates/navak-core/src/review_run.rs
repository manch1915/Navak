//! The review of a diff by two agents: what a run, a finding and a verdict are, and the
//! strict reading of what an agent answered.
//!
//! Agent A looks for findings in the diff; agent B (the other agent) gives a verdict on
//! each and adds what A missed; A then gives a verdict on what B added. Each finding has
//! one verdict, from the agent that did not report it. The engine, not a model, puts the
//! two together: a finding the other agent calls `VALID` is confirmed; one it calls
//! `INVALID` is disputed and one it calls `UNCLEAR` (or that got no verdict) is left
//! open; every finding but a confirmed one needs checking by a person.
//!
//! An agent answers with one JSON object ([`findings_schema`], [`verdicts_schema`]):
//! the whole answer, or one fenced ```` ```json ```` block in it. Anything else is
//! refused as a whole; an item that does not fit the schema is dropped and counted, and
//! so is a finding on a file outside the diff and one past the limit.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::{AgentKind, SessionId, Timestamp};
use crate::provider::ProviderId;

fn is_false(value: &bool) -> bool {
    !*value
}

/// Most findings kept from one agent's answer; the rest are counted, not kept.
pub const MAX_FINDINGS_PER_AGENT: usize = 30;
/// Longest `scenario`, `reproduce` or `evidence` kept, in bytes; a longer one is cut.
pub const MAX_FINDING_TEXT_BYTES: usize = 4 * 1024;
/// Longest path of a finding, in bytes.
pub const MAX_FINDING_PATH_BYTES: usize = 1024;

/// Which changes a review looks at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDiff {
    /// Changes not staged yet (the index against the working tree).
    #[default]
    Unstaged,
    /// Staged changes (`HEAD` against the index).
    Staged,
    /// The working tree against a base revision: the one given, or the base commit of
    /// the session's worktree.
    Base,
}

/// Which of the two agents of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSide {
    /// The agent that looks for findings first.
    A,
    /// The agent that gives verdicts on A's findings and adds its own.
    B,
}

/// How bad a finding is, by the agent that reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Loses or exposes data, or breaks the build or the main path.
    Critical,
    /// Wrong behaviour users will meet.
    High,
    /// Wrong in some cases.
    Medium,
    /// Minor.
    Low,
}

impl Severity {
    fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "critical" => Some(Self::Critical),
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            _ => None,
        }
    }
}

/// A verdict on a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Verdict {
    /// The finding holds.
    #[serde(rename = "VALID")]
    Valid,
    /// The finding does not hold; the evidence says why.
    #[serde(rename = "INVALID")]
    Invalid,
    /// Cannot tell from the code.
    #[serde(rename = "UNCLEAR")]
    Unclear,
}

impl Verdict {
    fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_uppercase().as_str() {
            "VALID" => Some(Self::Valid),
            "INVALID" => Some(Self::Invalid),
            "UNCLEAR" => Some(Self::Unclear),
            _ => None,
        }
    }
}

/// Where a finding stands after both rounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    /// The other agent says `VALID`.
    Confirmed,
    /// The other agent says `INVALID`: the agents disagree.
    Disputed,
    /// The other agent says `UNCLEAR`.
    Unclear,
    /// No verdict: the other agent failed or left it out.
    Unchecked,
    /// A status this build does not know.
    #[serde(other)]
    Other,
}

impl FindingStatus {
    /// The status a verdict gives.
    pub fn of(verdict: Option<Verdict>) -> Self {
        match verdict {
            Some(Verdict::Valid) => Self::Confirmed,
            Some(Verdict::Invalid) => Self::Disputed,
            Some(Verdict::Unclear) => Self::Unclear,
            None => Self::Unchecked,
        }
    }

    /// Whether a person has to check the finding: anything but a confirmation.
    pub fn needs_check(self) -> bool {
        self != Self::Confirmed
    }
}

/// One finding with its verdict: a row of the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    /// Id within the run: `A1`, `A2`… for agent A's, `B1`… for agent B's.
    pub id: String,
    /// Which agent reported it.
    pub side: ReviewSide,
    /// Path of the file from the top of the working tree, `/`-separated; one of the
    /// diff's files.
    pub file: String,
    /// Line number, from 1, in the file as it is now.
    pub line: u32,
    /// How bad it is.
    pub severity: Severity,
    /// What goes wrong, and when.
    pub scenario: String,
    /// How to see it happen.
    pub reproduce: String,
    /// The other agent's verdict; absent while it is not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// What the verdict rests on: a `file:line`, a command and its result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// Where the finding stands.
    pub status: FindingStatus,
    /// A person has to check it: disputed, unclear or unchecked.
    pub needs_check: bool,
}

/// What a run is doing or how it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    /// The agents are at work.
    Running,
    /// Both rounds ran.
    Done,
    /// One agent failed; the report holds what the other gave ([`ReviewRun::notes`]).
    Partial,
    /// Both agents failed, or the diff could not be read; no findings.
    Failed,
    /// Stopped with `reviews.cancel`, or by the engine stopping.
    Cancelled,
    /// A state this build does not know.
    #[serde(other)]
    Other,
}

impl ReviewState {
    /// Whether the run is over.
    pub fn is_finished(self) -> bool {
        self != Self::Running
    }
}

/// Which step of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStage {
    /// Round 1: agent A looks for findings.
    Find,
    /// Round 2: agent B gives verdicts and adds findings.
    Verify,
    /// Round 2, second half: agent A gives verdicts on B's findings.
    VerifyAdded,
    /// Over.
    Done,
    /// A stage this build does not know.
    #[serde(other)]
    Other,
}

impl ReviewStage {
    /// The word the stage is stored and shown under.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Find => "find",
            Self::Verify => "verify",
            Self::VerifyAdded => "verify_added",
            Self::Done => "done",
            Self::Other => "other",
        }
    }
}

/// What went wrong or was left out in a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    /// The agent could not be started or its process failed.
    AgentFailed,
    /// The agent did not answer in time; its process was killed.
    TimedOut,
    /// The agent's answer was longer than the limit.
    TooLarge,
    /// The answer was not one JSON object of the asked shape.
    Unparsable,
    /// Findings on files outside the diff, dropped.
    OutsideDiff,
    /// Items that did not fit the schema, dropped.
    Malformed,
    /// Findings past [`MAX_FINDINGS_PER_AGENT`], dropped.
    OverLimit,
    /// Verdicts on findings the agent was not shown, or a second verdict on one,
    /// dropped.
    UnknownFinding,
    /// `INVALID` without evidence, kept as `UNCLEAR`.
    InvalidWithoutEvidence,
    /// Requests of the agent for a permission, refused.
    RequestsRefused,
    /// The provider did not return a completed text review for the selected model.
    ProviderIncompatible,
    /// A kind this build does not know.
    #[serde(other)]
    Other,
}

/// One note of a run: which agent, at which stage, what, how many times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewNote {
    /// The agent.
    pub side: ReviewSide,
    /// The stage.
    pub stage: ReviewStage,
    /// What.
    pub kind: NoteKind,
    /// How many items; 1 for a failure.
    pub count: u32,
}

/// The provider and model one side of a review runs on. Added in protocol 1.33.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReviewerPick {
    /// The provider; a built-in one carries its agent's name.
    pub provider: ProviderId,
    /// The model; absent: the provider's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// The provider and model of both sides of a review. Added in protocol 1.33.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReviewProviders {
    /// The side that looks for findings first.
    pub a: ReviewerPick,
    /// The side that gives verdicts.
    pub b: ReviewerPick,
    /// Both sides run on the same provider (another model of it, or the same model in
    /// a new context), because no second provider was connected or allowed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub single_provider: bool,
}

/// A run, without its findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRun {
    /// The run's id.
    pub id: String,
    /// The session whose folder was reviewed.
    pub session_id: SessionId,
    /// Which changes.
    pub target: ReviewDiff,
    /// The base revision, for [`ReviewDiff::Base`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The agent that looks for findings first.
    pub agent_a: AgentKind,
    /// The agent that gives verdicts on them.
    pub agent_b: AgentKind,
    /// The provider and model of each side; on the wire `providers`. Absent (runs of
    /// engines before protocol 1.33): the built-in providers of `agent_a` and `agent_b`
    /// with their default models.
    #[serde(rename = "providers", default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ReviewProviders>,
    /// What the run is doing or how it ended.
    pub state: ReviewState,
    /// The step it is at, or [`ReviewStage::Done`].
    pub stage: ReviewStage,
    /// Files in the diff.
    pub files: u32,
    /// Size of the diff, in characters.
    pub diff_chars: u64,
    /// Findings kept.
    #[serde(default)]
    pub findings: u32,
    /// Findings the other agent confirmed.
    #[serde(default)]
    pub confirmed: u32,
    /// Findings a person has to check.
    #[serde(default)]
    pub needs_check: u32,
    /// What went wrong or was left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<ReviewNote>,
    /// When it started (Unix ms).
    pub created_at: Timestamp,
    /// When it ended (Unix ms); absent while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
}

/// A run with its findings: the report "finding → verdict → evidence".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewReport {
    /// The run.
    pub run: ReviewRun,
    /// Its findings: agent A's in order, then agent B's.
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
}

/// A finding as read from an agent's answer, before it gets its id and verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFinding {
    /// Path, one of the diff's files.
    pub file: String,
    /// Line, from 1.
    pub line: u32,
    /// Severity.
    pub severity: Severity,
    /// What goes wrong.
    pub scenario: String,
    /// How to see it.
    pub reproduce: String,
}

/// A verdict as read from an agent's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVerdict {
    /// The finding it is about; one the agent was shown.
    pub finding_id: String,
    /// The verdict; `INVALID` without evidence reads as `UNCLEAR`.
    pub verdict: Verdict,
    /// What it rests on; may be empty for `VALID` and `UNCLEAR`.
    pub evidence: String,
}

/// What an answer gave, and what of it was dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedAnswer {
    /// Findings, at most [`MAX_FINDINGS_PER_AGENT`].
    pub findings: Vec<NewFinding>,
    /// Verdicts, one per finding at most.
    pub verdicts: Vec<NewVerdict>,
    /// What was dropped or changed, by kind, with counts.
    pub notes: Vec<(NoteKind, u32)>,
}

impl ParsedAnswer {
    fn note(&mut self, kind: NoteKind) {
        match self.notes.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, count)) => *count = count.saturating_add(1),
            None => self.notes.push((kind, 1)),
        }
    }
}

/// Why an answer was refused as a whole.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// No JSON object: broken JSON, prose around a bare object, or several blocks.
    #[error("the answer is not one JSON object")]
    NotJson,
    /// A JSON object without the asked arrays.
    #[error("the answer does not have the asked shape")]
    WrongShape,
}

/// The schema of a finding, for an agent that holds its answer to one.
fn finding_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["id", "file", "line", "severity", "scenario", "reproduce"],
        "properties": {
            "id": {"type": "string"},
            "file": {"type": "string"},
            "line": {"type": "integer"},
            "severity": {"type": "string", "enum": ["critical", "high", "medium", "low"]},
            "scenario": {"type": "string"},
            "reproduce": {"type": "string"}
        }
    })
}

/// The schema of round 1's answer: `{"findings": [...]}`.
pub fn findings_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["findings"],
        "properties": {
            "findings": {"type": "array", "items": finding_schema()}
        }
    })
}

/// The schema of a verdict round's answer: `{"verdicts": [...]}`, and with
/// `with_findings` also `"findings"` (round 2 adds what round 1 missed).
pub fn verdicts_schema(with_findings: bool) -> Value {
    let verdict = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["finding_id", "verdict", "evidence"],
        "properties": {
            "finding_id": {"type": "string"},
            "verdict": {"type": "string", "enum": ["VALID", "INVALID", "UNCLEAR"]},
            "evidence": {"type": "string"}
        }
    });
    if with_findings {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["verdicts", "findings"],
            "properties": {
                "verdicts": {"type": "array", "items": verdict},
                "findings": {"type": "array", "items": finding_schema()}
            }
        })
    } else {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["verdicts"],
            "properties": {"verdicts": {"type": "array", "items": verdict}}
        })
    }
}

/// The one JSON object of an answer: the whole text, or the only fenced block.
fn extract_object(text: &str) -> Result<serde_json::Map<String, Value>, ParseError> {
    let trimmed = text.trim();
    let body = if trimmed.starts_with('{') {
        trimmed
    } else {
        let mut blocks = fenced_blocks(trimmed);
        match (blocks.next(), blocks.next()) {
            (Some(block), None) => block,
            _ => return Err(ParseError::NotJson),
        }
    };
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(ParseError::WrongShape),
        Err(_) => Err(ParseError::NotJson),
    }
}

/// The contents of fenced code blocks marked `json` (or unmarked).
fn fenced_blocks(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        loop {
            let start = rest.find("```")?;
            let after = rest.get(start + 3..)?;
            let line_end = after.find('\n')?;
            let label = after.get(..line_end)?.trim();
            let body_start = line_end + 1;
            let body = after.get(body_start..)?;
            let end = body.find("```")?;
            rest = body.get(end + 3..)?;
            if label.is_empty() || label.eq_ignore_ascii_case("json") {
                return body.get(..end).map(str::trim);
            }
        }
    })
}

/// `text` cut to at most `max` bytes on a character boundary, with `…` when cut.
pub fn cut_text(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", text.get(..end).unwrap_or_default())
}

/// The path of the diff `path` names, if any: as written, with `\` as `/`, without a
/// leading `./`, `a/` or `b/`, and, when nothing matches exactly, ignoring case.
fn diff_path(path: &str, files: &HashSet<String>) -> Option<String> {
    let path = path.trim().replace('\\', "/");
    if path.is_empty() || path.len() > MAX_FINDING_PATH_BYTES || path.chars().any(char::is_control)
    {
        return None;
    }
    let mut candidates = vec![path.clone()];
    for prefix in ["./", "a/", "b/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            candidates.push(rest.to_owned());
        }
    }
    if let Some(found) = candidates.iter().find(|c| files.contains(*c)) {
        return Some(found.clone());
    }
    // Windows paths compare without case, in any script.
    candidates.iter().find_map(|c| {
        let c = c.to_lowercase();
        files.iter().find(|file| file.to_lowercase() == c).cloned()
    })
}

/// Why one finding item was dropped.
enum Dropped {
    Malformed,
    OutsideDiff,
}

fn read_finding(
    item: &Value,
    files: &HashSet<String>,
    mask: &dyn Fn(&str) -> String,
) -> Result<NewFinding, Dropped> {
    let object = item.as_object().ok_or(Dropped::Malformed)?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
    };
    // The agent's own id is checked for presence only: ids within a run are the engine's.
    text("id").ok_or(Dropped::Malformed)?;
    let line = object
        .get("line")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n >= 1)
        .ok_or(Dropped::Malformed)?;
    let severity = text("severity")
        .and_then(Severity::parse)
        .ok_or(Dropped::Malformed)?;
    let scenario = text("scenario").ok_or(Dropped::Malformed)?;
    let reproduce = text("reproduce").ok_or(Dropped::Malformed)?;
    let file = text("file").ok_or(Dropped::Malformed)?;
    let file = diff_path(file, files).ok_or(Dropped::OutsideDiff)?;
    Ok(NewFinding {
        file: mask(&file),
        line,
        severity,
        scenario: cut_text(&mask(scenario), MAX_FINDING_TEXT_BYTES),
        reproduce: cut_text(&mask(reproduce), MAX_FINDING_TEXT_BYTES),
    })
}

fn read_findings(
    array: &[Value],
    files: &HashSet<String>,
    parsed: &mut ParsedAnswer,
    mask: &dyn Fn(&str) -> String,
) {
    for item in array {
        match read_finding(item, files, mask) {
            Ok(_) if parsed.findings.len() >= MAX_FINDINGS_PER_AGENT => {
                parsed.note(NoteKind::OverLimit);
            }
            Ok(finding) => parsed.findings.push(finding),
            Err(Dropped::Malformed) => parsed.note(NoteKind::Malformed),
            Err(Dropped::OutsideDiff) => parsed.note(NoteKind::OutsideDiff),
        }
    }
}

/// Reads round 1's answer: findings on the files of the diff (`files`).
///
/// # Errors
/// [`ParseError`] when the answer is not one JSON object with a `findings` array.
pub fn parse_findings(text: &str, files: &HashSet<String>) -> Result<ParsedAnswer, ParseError> {
    parse_findings_masked(text, files, &str::to_owned)
}

/// Reads findings and masks decoded strings before a length limit can split a secret.
///
/// # Errors
/// Returns the same errors as [`parse_findings`].
pub fn parse_findings_masked(
    text: &str,
    files: &HashSet<String>,
    mask: &dyn Fn(&str) -> String,
) -> Result<ParsedAnswer, ParseError> {
    let object = extract_object(text)?;
    let array = object
        .get("findings")
        .and_then(Value::as_array)
        .ok_or(ParseError::WrongShape)?;
    let mut parsed = ParsedAnswer::default();
    read_findings(array, files, &mut parsed, mask);
    Ok(parsed)
}

/// Reads a verdict round's answer: one verdict per finding of `shown` (the ids the agent
/// was given), and with `with_findings` the findings it adds.
///
/// # Errors
/// [`ParseError`] when the answer is not one JSON object with a `verdicts` array (and,
/// with `with_findings`, a `findings` array).
pub fn parse_verdicts(
    text: &str,
    shown: &[String],
    with_findings: bool,
    files: &HashSet<String>,
) -> Result<ParsedAnswer, ParseError> {
    parse_verdicts_masked(text, shown, with_findings, files, &str::to_owned)
}

/// Reads verdicts and masks decoded evidence and findings before truncating their text.
///
/// # Errors
/// Returns the same errors as [`parse_verdicts`].
pub fn parse_verdicts_masked(
    text: &str,
    shown: &[String],
    with_findings: bool,
    files: &HashSet<String>,
    mask: &dyn Fn(&str) -> String,
) -> Result<ParsedAnswer, ParseError> {
    let object = extract_object(text)?;
    let verdicts = object
        .get("verdicts")
        .and_then(Value::as_array)
        .ok_or(ParseError::WrongShape)?;
    let mut parsed = ParsedAnswer::default();
    if with_findings {
        let added = object
            .get("findings")
            .and_then(Value::as_array)
            .ok_or(ParseError::WrongShape)?;
        read_findings(added, files, &mut parsed, mask);
    }
    for item in verdicts {
        let Some(object) = item.as_object() else {
            parsed.note(NoteKind::Malformed);
            continue;
        };
        let id = object
            .get("finding_id")
            .and_then(Value::as_str)
            .map(str::trim);
        let verdict = object
            .get("verdict")
            .and_then(Value::as_str)
            .and_then(Verdict::parse);
        let evidence = match object.get("evidence") {
            None | Some(Value::Null) => Some(""),
            Some(value) => value.as_str(),
        };
        let (Some(id), Some(verdict), Some(evidence)) = (id, verdict, evidence) else {
            parsed.note(NoteKind::Malformed);
            continue;
        };
        let known = shown.iter().find(|s| s.eq_ignore_ascii_case(id));
        let Some(known) = known else {
            parsed.note(NoteKind::UnknownFinding);
            continue;
        };
        if parsed.verdicts.iter().any(|v| &v.finding_id == known) {
            parsed.note(NoteKind::UnknownFinding);
            continue;
        }
        let evidence = cut_text(&mask(evidence), MAX_FINDING_TEXT_BYTES);
        let verdict = if verdict == Verdict::Invalid && evidence.is_empty() {
            parsed.note(NoteKind::InvalidWithoutEvidence);
            Verdict::Unclear
        } else {
            verdict
        };
        parsed.verdicts.push(NewVerdict {
            finding_id: known.clone(),
            verdict,
            evidence,
        });
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> HashSet<String> {
        ["src/lib.rs", "Папка/файл.rs"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn finding(file: &str, line: u64) -> Value {
        json!({"id": "f1", "file": file, "line": line, "severity": "high",
               "scenario": "an empty list panics", "reproduce": "call total(&[])"})
    }

    #[test]
    fn a_plain_object_and_one_fenced_block_should_read() {
        let body = json!({"findings": [finding("src/lib.rs", 3)]}).to_string();
        let fenced = format!("Here is what I found:\n```json\n{body}\n```\nThat's all.");

        for text in [body.clone(), format!("  {body}\n"), fenced] {
            let parsed = parse_findings(&text, &files()).unwrap();
            assert_eq!(parsed.findings.len(), 1, "{text}");
            assert_eq!(parsed.findings[0].file, "src/lib.rs");
            assert_eq!(parsed.findings[0].severity, Severity::High);
            assert!(parsed.notes.is_empty());
        }
    }

    #[test]
    fn broken_json_or_prose_around_a_bare_object_should_be_refused() {
        let body = json!({"findings": []}).to_string();
        for text in [
            "{\"findings\": [".to_owned(),
            format!("I found nothing: {body}"),
            format!("```json\n{body}\n```\n```json\n{body}\n```"),
            String::new(),
            "no JSON here".to_owned(),
        ] {
            assert_eq!(
                parse_findings(&text, &files()),
                Err(ParseError::NotJson),
                "{text}"
            );
        }
        assert_eq!(
            parse_findings("[1,2]", &files()),
            Err(ParseError::NotJson),
            "an array is not the asked object"
        );
        assert_eq!(
            parse_findings("{\"items\": []}", &files()),
            Err(ParseError::WrongShape)
        );
    }

    #[test]
    fn findings_outside_the_diff_or_off_the_schema_should_be_dropped_and_counted() {
        let mut bad_severity = finding("src/lib.rs", 1);
        bad_severity["severity"] = json!("catastrophic");
        let mut no_reproduce = finding("src/lib.rs", 1);
        no_reproduce["reproduce"] = json!("  ");
        let text = json!({"findings": [
            finding("src/lib.rs", 1),
            finding(r".\src\lib.rs", 2),
            finding("b/папка/файл.rs", 4),
            finding("src/other.rs", 1),
            finding("../../etc/passwd", 1),
            finding("src/lib.rs", 0),
            bad_severity,
            no_reproduce,
            "not an object",
        ]})
        .to_string();

        let parsed = parse_findings(&text, &files()).unwrap();

        let kept: Vec<(&str, u32)> = parsed
            .findings
            .iter()
            .map(|f| (f.file.as_str(), f.line))
            .collect();
        assert_eq!(
            kept,
            [("src/lib.rs", 1), ("src/lib.rs", 2), ("Папка/файл.rs", 4)]
        );
        let mut notes = parsed.notes.clone();
        notes.sort_by_key(|(k, _)| format!("{k:?}"));
        assert_eq!(
            notes,
            [(NoteKind::Malformed, 4), (NoteKind::OutsideDiff, 2)]
        );
    }

    #[test]
    fn findings_past_the_limit_should_be_counted_not_kept() {
        let many: Vec<Value> = (1..=MAX_FINDINGS_PER_AGENT as u64 + 5)
            .map(|n| finding("src/lib.rs", n))
            .collect();

        let parsed = parse_findings(&json!({ "findings": many }).to_string(), &files()).unwrap();

        assert_eq!(parsed.findings.len(), MAX_FINDINGS_PER_AGENT);
        assert_eq!(parsed.notes, [(NoteKind::OverLimit, 5)]);
    }

    #[test]
    fn long_texts_should_be_cut_on_a_character_boundary() {
        let mut long = finding("src/lib.rs", 1);
        long["scenario"] = json!("я".repeat(MAX_FINDING_TEXT_BYTES));

        let parsed = parse_findings(&json!({ "findings": [long] }).to_string(), &files()).unwrap();

        let scenario = &parsed.findings[0].scenario;
        assert!(scenario.len() <= MAX_FINDING_TEXT_BYTES);
        assert!(scenario.ends_with('…'));
    }

    #[test]
    fn invalid_without_evidence_should_read_as_unclear() {
        let shown = vec!["A1".to_owned(), "A2".to_owned(), "A3".to_owned()];
        let text = json!({"verdicts": [
            {"finding_id": "A1", "verdict": "INVALID", "evidence": "  "},
            {"finding_id": "a2", "verdict": "valid", "evidence": "src/lib.rs:3 divides by len"},
            {"finding_id": "A3", "verdict": "INVALID", "evidence": "src/lib.rs:1 checks for empty"},
            {"finding_id": "A9", "verdict": "VALID", "evidence": "x"},
            {"finding_id": "A2", "verdict": "INVALID", "evidence": "second word"},
            {"finding_id": "A1", "verdict": "MAYBE", "evidence": "x"},
        ]})
        .to_string();

        let parsed = parse_verdicts(&text, &shown, false, &files()).unwrap();

        let verdicts: Vec<(&str, Verdict)> = parsed
            .verdicts
            .iter()
            .map(|v| (v.finding_id.as_str(), v.verdict))
            .collect();
        assert_eq!(
            verdicts,
            [
                ("A1", Verdict::Unclear),
                ("A2", Verdict::Valid),
                ("A3", Verdict::Invalid)
            ]
        );
        let mut notes = parsed.notes.clone();
        notes.sort_by_key(|(k, _)| format!("{k:?}"));
        assert_eq!(
            notes,
            [
                (NoteKind::InvalidWithoutEvidence, 1),
                (NoteKind::Malformed, 1),
                (NoteKind::UnknownFinding, 2)
            ]
        );
    }

    #[test]
    fn round_2_should_need_both_arrays_and_read_the_added_findings() {
        let shown = vec!["A1".to_owned()];
        let both = json!({"verdicts": [{"finding_id": "A1", "verdict": "VALID", "evidence": "ok"}],
                          "findings": [finding("src/lib.rs", 7)]})
        .to_string();
        let only_verdicts =
            json!({"verdicts": [{"finding_id": "A1", "verdict": "VALID", "evidence": ""}]})
                .to_string();

        let parsed = parse_verdicts(&both, &shown, true, &files()).unwrap();

        assert_eq!((parsed.verdicts.len(), parsed.findings.len()), (1, 1));
        assert_eq!(
            parse_verdicts(&only_verdicts, &shown, true, &files()),
            Err(ParseError::WrongShape)
        );
        assert!(parse_verdicts(&only_verdicts, &shown, false, &files()).is_ok());
    }

    #[test]
    fn the_status_should_follow_the_verdict_and_only_a_confirmation_needs_no_check() {
        let table = [
            (Some(Verdict::Valid), FindingStatus::Confirmed, false),
            (Some(Verdict::Invalid), FindingStatus::Disputed, true),
            (Some(Verdict::Unclear), FindingStatus::Unclear, true),
            (None, FindingStatus::Unchecked, true),
        ];
        for (verdict, status, check) in table {
            assert_eq!(FindingStatus::of(verdict), status);
            assert_eq!(status.needs_check(), check);
        }
    }

    #[test]
    fn the_schemas_should_name_every_field_as_required() {
        let schema = verdicts_schema(true);
        assert_eq!(schema["required"], json!(["verdicts", "findings"]));
        assert_eq!(
            schema["properties"]["findings"]["items"]["required"],
            json!(["id", "file", "line", "severity", "scenario", "reproduce"])
        );
        assert_eq!(findings_schema()["additionalProperties"], json!(false));
    }

    #[test]
    fn the_wire_words_should_be_stable() {
        assert_eq!(
            serde_json::to_value(Verdict::Invalid).unwrap(),
            json!("INVALID")
        );
        assert_eq!(
            serde_json::to_value(ReviewStage::VerifyAdded).unwrap(),
            json!("verify_added")
        );
        assert_eq!(
            serde_json::from_value::<ReviewState>(json!("later")).unwrap(),
            ReviewState::Other
        );
    }
}

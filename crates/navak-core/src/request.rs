//! Requests an agent puts to the user in the middle of a turn: permission to
//! run a tool, questions with options, approval of a plan. Added in protocol 1.8.
//!
//! The names are the agent-neutral ones Navak uses for every agent: Claude
//! Code's `can_use_tool` and Codex's approval requests both map onto them, so a
//! client shows one kind of card whatever the agent.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{SessionId, Timestamp};

/// Largest tool input, in bytes of JSON, a [`PendingRequest`] carries. A
/// bigger one (a whole file to write) is left out of the request and only its
/// size is given; the engine still answers with the full input.
pub const MAX_REQUEST_INPUT_BYTES: usize = 64 * 1024;

/// Largest tool input, in bytes of JSON, `requests.input` sends (protocol
/// 1.13). The same bound as an edited input in [`RequestAnswer::updated_input`]:
/// what a client can be shown whole, it can also send back whole. A bigger
/// input can only be refused from a client that wants to show what it allows.
pub const MAX_REQUEST_FULL_INPUT_BYTES: usize = 1024 * 1024;

/// Largest text field of a [`PendingRequest`] (display name, description,
/// tool call id, blocked path, reason), in bytes; a longer one is cut and
/// ends with `…`.
pub const MAX_REQUEST_TEXT_BYTES: usize = 2 * 1024;

/// Largest set of suggestions a [`PendingRequest`] carries, in bytes of
/// JSON. A larger set is dropped: the request then offers none, so it can be
/// allowed once or refused but not remembered.
pub const MAX_REQUEST_SUGGESTIONS_BYTES: usize = 16 * 1024;

/// Requests one session may keep open at once; the agent's next one is
/// refused with a message it reads.
pub const MAX_OPEN_REQUESTS_PER_SESSION: usize = 16;

/// Requests the engine keeps open at once over all sessions. With the bounds
/// above, the list of them all fits one frame of the protocol.
pub const MAX_OPEN_REQUESTS: usize = 64;

/// Identifier of a request, minted by the engine and unique within it. The
/// agent's own id stays inside the engine: it may repeat across processes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestId(pub String);

impl RequestId {
    /// The id as a string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the agent wants from the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    /// Permission to run a tool (a command, an edit, a fetch).
    Permission,
    /// Questions with options (`AskUserQuestion`); answered with
    /// [`RequestAnswer::answers`].
    Question,
    /// Approval of a plan before the agent leaves plan mode (`ExitPlanMode`).
    Plan,
    /// A kind this build does not know.
    #[serde(other)]
    Other,
}

/// A request waiting for the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(into = "PendingRequestWire", from = "PendingRequestWire")]
pub struct PendingRequest {
    /// The request.
    pub id: RequestId,
    /// The session whose turn waits.
    pub session_id: SessionId,
    /// What is asked.
    pub kind: RequestKind,
    /// The tool the agent wants to use, as the agent names it.
    pub tool_name: String,
    /// A name for the tool to show, when the agent gives one.
    pub display_name: Option<String>,
    /// What the call does, in the agent's words.
    pub description: Option<String>,
    /// The tool call this request is about, as in the feed's tool events.
    pub tool_use_id: Option<String>,
    /// The tool's input; `null` when larger than [`MAX_REQUEST_INPUT_BYTES`]
    /// (then `requests.input` sends it, up to
    /// [`MAX_REQUEST_FULL_INPUT_BYTES`]).
    pub input: Value,
    /// Size of the input in bytes of JSON.
    pub input_bytes: u64,
    /// Ways to remember the answer the agent offers (Claude Code's
    /// `permission_suggestions`, Codex's policy amendments), each with a
    /// label and a scope; the chosen one goes back to the agent as it came
    /// (see [`RequestAnswer::suggestion`]). Empty when their raw forms
    /// together are larger than [`MAX_REQUEST_SUGGESTIONS_BYTES`]. An
    /// engine older than protocol 1.16 sends the raw forms alone, which
    /// read as suggestions without a label (see []).
    pub suggestions: Vec<Suggestion>,
    /// The decisions this request takes; the engine refuses any other one
    /// before anything reaches the agent. A refusal ([`RequestDecision::Deny`],
    /// [`RequestDecision::Cancel`]) is always among them. Empty only from an
    /// engine older than protocol 1.16, which did not say. Added in protocol
    /// 1.16.
    pub allowed_decisions: Vec<RequestDecision>,
    /// The path that made the agent ask, when there is one.
    pub blocked_path: Option<String>,
    /// Why the agent asks, in its words.
    pub decision_reason: Option<String>,
    /// When the engine received it (Unix ms).
    pub opened_at: Timestamp,
}

/// The user's decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestDecision {
    /// Allow this call (for a question: answer it; for a plan: approve it).
    AllowOnce,
    /// Allow this call and others like it until the session's process ends.
    AllowSession,
    /// Refuse; the agent sees [`RequestAnswer::message`] and goes on.
    Deny,
    /// Refuse and stop the turn.
    Cancel,
}

impl RequestDecision {
    /// The two decisions every request takes: neither lets anything run.
    pub const REFUSALS: [Self; 2] = [Self::Deny, Self::Cancel];

    /// The name on the wire, e.g. `allow_session`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::AllowSession => "allow_session",
            Self::Deny => "deny",
            Self::Cancel => "cancel",
        }
    }
}

/// Bytes a [`Suggestion::label`] keeps at most.
pub const MAX_SUGGESTION_LABEL_BYTES: usize = 256;

/// For how long, and where, a remembered answer holds. Added in protocol 1.16.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionScope {
    /// Until the session's process ends.
    Session,
    /// This project, on this machine only (Claude Code's local settings).
    Local,
    /// This project, for everyone who shares its settings.
    Project,
    /// Every project of the user.
    User,
    /// Where the agent keeps it is the agent's choice (Codex's policy
    /// amendments): it may outlive the session.
    Agent,
    /// A scope this build does not know; a client shows it like
    /// [`SuggestionScope::Agent`].
    #[default]
    #[serde(other)]
    Other,
}

/// One way to remember an answer that the agent offers. Added in protocol
/// 1.16; before that a request carried only the raw forms.
///
/// On the wire a request keeps `suggestions` as the raw forms, as every
/// engine sent them, and adds `suggestion_labels` (label and scope, in the
/// same order), so a client older than 1.16 reads the request unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Suggestion {
    /// What remembering it does, in English, at most
    /// [`MAX_SUGGESTION_LABEL_BYTES`]; empty when the engine could not say
    /// (an older engine). A client with its own wording builds it from `raw`.
    pub label: String,
    /// How far it reaches.
    pub scope: SuggestionScope,
    /// The agent's own form, sent back to it as it came when chosen.
    pub raw: Value,
}

impl Suggestion {
    /// A suggestion with nothing known about it but its raw form.
    pub fn raw(raw: Value) -> Self {
        Self {
            label: String::new(),
            scope: SuggestionScope::Other,
            raw,
        }
    }
}

/// The label and scope of one suggestion on the wire
/// (`PendingRequest.suggestion_labels`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SuggestionLabel {
    #[serde(default)]
    label: String,
    #[serde(default)]
    scope: SuggestionScope,
}

/// [`PendingRequest`] as it travels: the suggestions split into the raw
/// forms every engine sent and their labels.
#[derive(Serialize, Deserialize)]
struct PendingRequestWire {
    id: RequestId,
    session_id: SessionId,
    kind: RequestKind,
    tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_use_id: Option<String>,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    input_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    suggestions: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    suggestion_labels: Vec<SuggestionLabel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allowed_decisions: Vec<RequestDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    blocked_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decision_reason: Option<String>,
    opened_at: Timestamp,
}

impl From<PendingRequest> for PendingRequestWire {
    fn from(request: PendingRequest) -> Self {
        // Labels only when there is something to say: a request of an
        // older adapter reads byte for byte as before.
        let labelled = request
            .suggestions
            .iter()
            .any(|s| !s.label.is_empty() || s.scope != SuggestionScope::Other);
        let (suggestions, labels): (Vec<_>, Vec<_>) = request
            .suggestions
            .into_iter()
            .map(|s| {
                (
                    s.raw,
                    SuggestionLabel {
                        label: s.label,
                        scope: s.scope,
                    },
                )
            })
            .unzip();
        Self {
            id: request.id,
            session_id: request.session_id,
            kind: request.kind,
            tool_name: request.tool_name,
            display_name: request.display_name,
            description: request.description,
            tool_use_id: request.tool_use_id,
            input: request.input,
            input_bytes: request.input_bytes,
            suggestions,
            suggestion_labels: if labelled { labels } else { Vec::new() },
            allowed_decisions: request.allowed_decisions,
            blocked_path: request.blocked_path,
            decision_reason: request.decision_reason,
            opened_at: request.opened_at,
        }
    }
}

impl From<PendingRequestWire> for PendingRequest {
    fn from(wire: PendingRequestWire) -> Self {
        let mut labels = wire.suggestion_labels.into_iter();
        let suggestions = wire
            .suggestions
            .into_iter()
            .map(|raw| match labels.next() {
                Some(SuggestionLabel { label, scope }) => Suggestion { label, scope, raw },
                None => Suggestion::raw(raw),
            })
            .collect();
        Self {
            id: wire.id,
            session_id: wire.session_id,
            kind: wire.kind,
            tool_name: wire.tool_name,
            display_name: wire.display_name,
            description: wire.description,
            tool_use_id: wire.tool_use_id,
            input: wire.input,
            input_bytes: wire.input_bytes,
            suggestions,
            allowed_decisions: wire.allowed_decisions,
            blocked_path: wire.blocked_path,
            decision_reason: wire.decision_reason,
            opened_at: wire.opened_at,
        }
    }
}

/// One answer to one question: a label, or several for a multiple choice.
/// Free text goes in as a label of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum QuestionAnswer {
    /// One option, or free text.
    One(String),
    /// Several options.
    Many(Vec<String>),
}

/// The user's answer to a request (`requests.answer`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestAnswer {
    /// Allow, refuse or stop.
    pub decision: RequestDecision,
    /// The tool input to run instead of the one asked for (an edited
    /// command); allowed decisions only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_input: Option<Value>,
    /// Index into [`PendingRequest::suggestions`]: remember the answer that
    /// way (for example "always allow this command in this folder").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<usize>,
    /// Why the call is refused; the agent reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Answers to a [`RequestKind::Question`], by question text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answers: Option<BTreeMap<String, QuestionAnswer>>,
    /// A free reply to the questions as a whole instead of per question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
}

impl RequestAnswer {
    /// A bare decision.
    pub fn new(decision: RequestDecision) -> Self {
        Self {
            decision,
            updated_input: None,
            suggestion: None,
            message: None,
            answers: None,
            response: None,
        }
    }
}

/// Why a request stopped waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestClosed {
    /// The user answered it.
    Answered,
    /// The agent withdrew it on its own.
    CancelledByAgent,
    /// The turn was stopped.
    TurnStopped,
    /// The agent's process ended (asleep, failed, engine stopping).
    ProcessEnded,
    /// The session was deleted.
    SessionDeleted,
    /// A reason this build does not know.
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn request(suggestions: Vec<Suggestion>) -> PendingRequest {
        PendingRequest {
            id: RequestId("r".to_owned()),
            session_id: SessionId("s".to_owned()),
            kind: RequestKind::Permission,
            tool_name: "Bash".to_owned(),
            display_name: None,
            description: None,
            tool_use_id: None,
            input: json!({"command": "ls"}),
            input_bytes: 16,
            suggestions,
            allowed_decisions: vec![RequestDecision::AllowOnce, RequestDecision::Deny],
            blocked_path: None,
            decision_reason: None,
            opened_at: 1,
        }
    }

    fn rule() -> Value {
        json!({"type": "addRules", "behavior": "allow", "destination": "localSettings",
               "rules": [{"toolName": "Bash", "ruleContent": "ls"}]})
    }

    fn labelled() -> PendingRequest {
        request(vec![Suggestion {
            label: "Allow Bash(ls)".to_owned(),
            scope: SuggestionScope::Local,
            raw: rule(),
        }])
    }

    #[test]
    fn suggestions_should_keep_their_raw_forms_and_add_labels_beside_them() {
        let wire = serde_json::to_value(labelled()).unwrap();
        let back: PendingRequest = serde_json::from_value(wire.clone()).unwrap();

        assert_eq!(wire["suggestions"], json!([rule()]));
        assert_eq!(
            wire["suggestion_labels"],
            json!([{"label": "Allow Bash(ls)", "scope": "local"}])
        );
        assert_eq!(wire["allowed_decisions"], json!(["allow_once", "deny"]));
        assert_eq!(back, labelled());
    }

    #[test]
    fn a_request_of_a_1_15_engine_should_read_as_unlabelled_suggestions_without_decisions() {
        let old = json!({"id": "r", "session_id": "s", "kind": "permission",
            "tool_name": "Bash", "input": {}, "input_bytes": 2,
            "suggestions": [rule()], "opened_at": 1});

        let read: PendingRequest = serde_json::from_value(old).unwrap();

        assert_eq!(read.suggestions, [Suggestion::raw(rule())]);
        assert!(read.allowed_decisions.is_empty());
    }

    #[test]
    fn a_1_15_client_should_read_the_suggestions_as_before() {
        // The 1.15 shape, copied: raw values.
        #[derive(Deserialize)]
        struct RequestV115 {
            suggestions: Vec<Value>,
        }

        let read: RequestV115 =
            serde_json::from_value(serde_json::to_value(labelled()).unwrap()).unwrap();

        assert_eq!(read.suggestions, [rule()]);
    }

    #[test]
    fn an_unknown_scope_should_read_as_other() {
        let scope: SuggestionScope = serde_json::from_value(json!("galaxy")).unwrap();

        assert_eq!(scope, SuggestionScope::Other);
    }
}

//! `session/request_permission`: the agent asks before a tool call and waits.
//!
//! The agent lists the options it offers, each with a kind (`allow_once`,
//! `allow_always`, `reject_once`, `reject_always`). Navak's decisions map to
//! them so:
//! - `allow_once` → the `allow_once` option;
//! - `allow_session` → the `allow_always` option. How far "always" reaches
//!   is the agent's choice (OpenCode keeps it for the session), so the
//!   pending request marks it with [`SuggestionScope::Agent`];
//! - `deny` → `reject_once`, else `reject_always`, else the `cancelled`
//!   outcome (a refusal is always possible);
//! - `cancel` → the `cancelled` outcome; the turn is stopped with
//!   `session/cancel` as well.
//!
//! ACP has no place for a refusal's text or an edited input: a message is
//! dropped (the agent only learns it was refused) and an edited input is
//! refused before anything is sent.

use navak_core::event::{ToolKind, clip};
use navak_core::model::{SessionId, Timestamp};
use navak_core::request::{
    MAX_REQUEST_INPUT_BYTES, PendingRequest, RequestAnswer, RequestDecision, RequestId,
    RequestKind, Suggestion, SuggestionScope,
};
use serde_json::{Value, json};

use super::parse::{canonical_input, tool_kind};
use crate::codex::rpc::RpcId;

/// Options kept per request at most.
const MAX_OPTIONS: usize = 16;
/// Bytes of an option id or name kept at most.
const MAX_OPTION_TEXT_BYTES: usize = 256;
/// Bytes of a title kept at most.
const MAX_TITLE_BYTES: usize = 2048;

/// What an option does, from its `kind`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptionKind {
    /// Allow this call.
    AllowOnce,
    /// Allow this call and others like it; the agent decides how far.
    AllowAlways,
    /// Refuse this call.
    RejectOnce,
    /// Refuse this call and others like it.
    RejectAlways,
    /// A kind this build does not know; never chosen.
    Other(String),
}

impl OptionKind {
    fn from_wire(word: &str) -> Self {
        match word {
            "allow_once" => Self::AllowOnce,
            "allow_always" => Self::AllowAlways,
            "reject_once" => Self::RejectOnce,
            "reject_always" => Self::RejectAlways,
            other => Self::Other(clip(other, MAX_OPTION_TEXT_BYTES)),
        }
    }
}

/// One way to answer that the agent offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    /// What the answer names.
    pub id: String,
    /// What to show.
    pub name: String,
    /// What it does.
    pub kind: OptionKind,
}

/// One permission request, as the agent sent it.
#[derive(Debug, Clone, PartialEq)]
pub struct PermissionRequest {
    /// The agent's RPC id to answer under.
    pub id: RpcId,
    /// The agent's session.
    pub session_id: String,
    /// The tool call the request is about: the same id as its tool events.
    pub tool_call_id: String,
    /// What the call does, in the agent's words (OpenCode: the command).
    pub title: Option<String>,
    /// What sort of tool it is.
    pub tool_kind: ToolKind,
    /// Whether the agent named the call's `kind` (else [`Self::tool_kind`] is a
    /// guess from its title).
    pub kind_given: bool,
    /// The call's input as the agent sent it (`rawInput`); `null` when
    /// absent or larger than [`MAX_REQUEST_INPUT_BYTES`].
    pub input: Value,
    /// Size of the input in bytes of JSON.
    pub input_bytes: u64,
    /// The options offered, in the agent's order.
    pub options: Vec<PermissionOption>,
}

/// Why an answer cannot be sent for a request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecisionError {
    /// The request offers no option for this decision.
    #[error("this request does not offer {0}")]
    NotOffered(&'static str),
    /// `suggestion` names no suggestion of the request.
    #[error("the request offers no suggestion number {0}")]
    NoSuchSuggestion(usize),
    /// The chosen suggestion does not go with the decision.
    #[error("suggestion number {0} does not go with this decision")]
    SuggestionMismatch(usize),
    /// ACP takes no edited input.
    #[error("the input of this request cannot be changed")]
    InputNotEditable,
    /// `answers` or `response` for a request that is not a question.
    #[error("answers are only for questions")]
    NotAQuestion,
}

/// Why an answer was not sent at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnswerRefused {
    /// No open request has this id: it was answered, the turn was
    /// cancelled, the process ended, or it never existed.
    #[error("no open request {0}")]
    NotOpen(RpcId),
    /// The answer does not fit the request.
    #[error(transparent)]
    Decision(#[from] DecisionError),
}

impl PermissionRequest {
    /// Reads the `params` of `session/request_permission`; `None` when it
    /// names no tool call or offers no option.
    pub fn from_params(id: RpcId, params: &Value) -> Option<Self> {
        let call = &params["toolCall"];
        let tool_call_id = call["toolCallId"].as_str()?.to_owned();
        let options: Vec<PermissionOption> = params["options"]
            .as_array()?
            .iter()
            .filter_map(|option| {
                Some(PermissionOption {
                    id: option["optionId"].as_str()?.to_owned(),
                    name: clip(option["name"].as_str().unwrap_or(""), MAX_OPTION_TEXT_BYTES),
                    kind: OptionKind::from_wire(option["kind"].as_str()?),
                })
            })
            .take(MAX_OPTIONS)
            .collect();
        if options.is_empty() {
            return None;
        }
        let raw = call.get("rawInput").cloned().unwrap_or(Value::Null);
        let input_bytes = if raw.is_null() {
            0
        } else {
            raw.to_string().len()
        };
        Some(Self {
            id,
            session_id: params["sessionId"].as_str().unwrap_or("").to_owned(),
            tool_call_id,
            title: call["title"]
                .as_str()
                .map(|title| clip(title, MAX_TITLE_BYTES)),
            tool_kind: tool_kind(call["kind"].as_str(), call["title"].as_str()),
            kind_given: call["kind"].is_string(),
            input: if input_bytes > MAX_REQUEST_INPUT_BYTES {
                Value::Null
            } else {
                raw
            },
            input_bytes: input_bytes as u64,
            options,
        })
    }

    fn option(&self, kind: &OptionKind) -> Option<&PermissionOption> {
        self.options.iter().find(|option| &option.kind == kind)
    }

    /// The options that remember the answer (`*_always`), in order: what a
    /// pending request lists as suggestions.
    fn lasting(&self) -> impl Iterator<Item = &PermissionOption> {
        self.options.iter().filter(|option| {
            matches!(
                option.kind,
                OptionKind::AllowAlways | OptionKind::RejectAlways
            )
        })
    }

    /// The decisions [`Self::result`] can send: a refusal always, the
    /// allowing ones only as offered.
    pub fn allowed_decisions(&self) -> Vec<RequestDecision> {
        let mut allowed = Vec::new();
        if self.option(&OptionKind::AllowOnce).is_some() {
            allowed.push(RequestDecision::AllowOnce);
        }
        if self.option(&OptionKind::AllowAlways).is_some() {
            allowed.push(RequestDecision::AllowSession);
        }
        allowed.extend(RequestDecision::REFUSALS);
        allowed
    }

    /// The ways to remember the answer the request offers, with the scope
    /// [`SuggestionScope::Agent`]: ACP leaves it to the agent.
    pub fn suggestions(&self) -> Vec<Suggestion> {
        self.lasting()
            .map(|option| Suggestion {
                label: crate::clip_label(&option.name),
                scope: SuggestionScope::Agent,
                raw: json!({ "optionId": option.id, "kind": kind_word(&option.kind) }),
            })
            .collect()
    }

    /// The `result` that answers this request with `answer`.
    ///
    /// # Errors
    /// [`DecisionError`] when the answer does not fit the request.
    pub fn result(&self, answer: &RequestAnswer) -> Result<Value, DecisionError> {
        if answer.answers.is_some() || answer.response.is_some() {
            return Err(DecisionError::NotAQuestion);
        }
        if answer.updated_input.is_some() {
            return Err(DecisionError::InputNotEditable);
        }
        if let Some(index) = answer.suggestion {
            let option = self
                .lasting()
                .nth(index)
                .ok_or(DecisionError::NoSuchSuggestion(index))?;
            let fits = match answer.decision {
                RequestDecision::AllowOnce | RequestDecision::AllowSession => {
                    option.kind == OptionKind::AllowAlways
                }
                RequestDecision::Deny => option.kind == OptionKind::RejectAlways,
                RequestDecision::Cancel => false,
            };
            if !fits {
                return Err(DecisionError::SuggestionMismatch(index));
            }
            return Ok(selected(&option.id));
        }
        let option = match answer.decision {
            RequestDecision::AllowOnce => Some(
                self.option(&OptionKind::AllowOnce)
                    .ok_or(DecisionError::NotOffered("allow_once"))?,
            ),
            RequestDecision::AllowSession => Some(
                self.option(&OptionKind::AllowAlways)
                    .ok_or(DecisionError::NotOffered("allow_session"))?,
            ),
            RequestDecision::Deny => self
                .option(&OptionKind::RejectOnce)
                .or_else(|| self.option(&OptionKind::RejectAlways)),
            RequestDecision::Cancel => None,
        };
        Ok(option.map_or_else(cancelled, |option| selected(&option.id)))
    }

    /// The `result` that answers this request with `answer` for this call only:
    /// an allowing answer picks the `allow_once` option, a refusal `reject_once`
    /// (`cancelled` when the agent offers none), and nothing the agent would
    /// remember ("always") is ever sent. Navak's outbox cannot see what an
    /// agent's own lasting permission lets through later.
    ///
    /// # Errors
    /// [`DecisionError`] when the answer does not fit the request.
    pub fn result_once(&self, answer: &RequestAnswer) -> Result<Value, DecisionError> {
        if answer.answers.is_some() || answer.response.is_some() {
            return Err(DecisionError::NotAQuestion);
        }
        if answer.updated_input.is_some() {
            return Err(DecisionError::InputNotEditable);
        }
        let option = match answer.decision {
            RequestDecision::AllowOnce | RequestDecision::AllowSession => Some(
                self.option(&OptionKind::AllowOnce)
                    .ok_or(DecisionError::NotOffered("allow_once"))?,
            ),
            RequestDecision::Deny => self.option(&OptionKind::RejectOnce),
            RequestDecision::Cancel => None,
        };
        Ok(option.map_or_else(cancelled, |option| selected(&option.id)))
    }

    /// The request as Navak shows it.
    pub fn pending(
        &self,
        id: RequestId,
        session_id: SessionId,
        opened_at: Timestamp,
    ) -> PendingRequest {
        let title = self.title.clone();
        PendingRequest {
            id,
            session_id,
            kind: RequestKind::Permission,
            tool_name: title.clone().unwrap_or_else(|| "tool".to_owned()),
            display_name: title.clone(),
            description: title,
            tool_use_id: Some(self.tool_call_id.clone()),
            input: self.input.clone(),
            input_bytes: self.input_bytes,
            suggestions: self.suggestions(),
            allowed_decisions: self.allowed_decisions(),
            blocked_path: None,
            decision_reason: None,
            opened_at,
        }
    }

    /// The canonical input of the call, as the feed shows it.
    pub fn canonical(&self) -> Option<Box<navak_core::event::ToolInput>> {
        canonical_input(self.tool_kind, &self.input, &Value::Null)
    }
}

fn kind_word(kind: &OptionKind) -> &str {
    match kind {
        OptionKind::AllowOnce => "allow_once",
        OptionKind::AllowAlways => "allow_always",
        OptionKind::RejectOnce => "reject_once",
        OptionKind::RejectAlways => "reject_always",
        OptionKind::Other(word) => word,
    }
}

/// The answer that picks option `id`.
pub fn selected(id: &str) -> Value {
    json!({ "outcome": { "outcome": "selected", "optionId": id } })
}

/// The answer to a request of a cancelled turn.
pub fn cancelled() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opencode_request() -> PermissionRequest {
        PermissionRequest::from_params(
            RpcId::Number(0),
            &json!({
                "sessionId": "ses_1",
                "toolCall": { "toolCallId": "call_1", "title": "echo hi", "kind": "execute",
                              "status": "pending", "rawInput": { "command": "echo hi" } },
                "options": [
                    { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
                    { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
                    { "optionId": "reject", "kind": "reject_once", "name": "Reject" }
                ]
            }),
        )
        .unwrap_or_else(|| panic!("readable request"))
    }

    #[test]
    fn decisions_should_map_to_the_offered_options() {
        let request = opencode_request();
        let pick = |decision| request.result(&RequestAnswer::new(decision));
        assert_eq!(pick(RequestDecision::AllowOnce), Ok(selected("once")));
        assert_eq!(pick(RequestDecision::AllowSession), Ok(selected("always")));
        assert_eq!(pick(RequestDecision::Deny), Ok(selected("reject")));
        assert_eq!(pick(RequestDecision::Cancel), Ok(cancelled()));
        assert_eq!(request.allowed_decisions().len(), 4);
    }

    #[test]
    fn always_allow_should_be_a_suggestion_whose_scope_the_agent_decides() {
        let request = opencode_request();
        let suggestions = request.suggestions();
        assert_eq!(suggestions.len(), 1);
        assert_eq!(suggestions[0].scope, SuggestionScope::Agent);
        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.suggestion = Some(0);
        assert_eq!(request.result(&answer), Ok(selected("always")));
        answer.decision = RequestDecision::Deny;
        assert_eq!(
            request.result(&answer),
            Err(DecisionError::SuggestionMismatch(0))
        );
    }

    #[test]
    fn a_refusal_without_a_reject_option_should_cancel() {
        let mut request = opencode_request();
        request
            .options
            .retain(|option| option.kind == OptionKind::AllowOnce);
        assert_eq!(
            request.result(&RequestAnswer::new(RequestDecision::Deny)),
            Ok(cancelled())
        );
        assert_eq!(
            request.result(&RequestAnswer::new(RequestDecision::AllowSession)),
            Err(DecisionError::NotOffered("allow_session"))
        );
        assert_eq!(
            request.allowed_decisions(),
            [
                RequestDecision::AllowOnce,
                RequestDecision::Deny,
                RequestDecision::Cancel
            ]
        );
    }

    #[test]
    fn an_edited_input_should_be_refused() {
        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.updated_input = Some(json!({ "command": "rm -rf /" }));
        assert_eq!(
            opencode_request().result(&answer),
            Err(DecisionError::InputNotEditable)
        );
    }
}

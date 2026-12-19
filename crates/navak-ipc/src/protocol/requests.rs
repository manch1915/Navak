//! Requests of agents for the user: listing, reading in full and answering
//! them. Added in protocol 1.8 (`requests.input` in 1.13); the types
//! themselves live in [`navak_core::request`].

use navak_core::model::SessionId;
use navak_core::request::{RequestAnswer, RequestId};
use serde::{Deserialize, Serialize};

use super::rules::RememberScope;

/// Parameters of `requests.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestsQuery {
    /// Only the requests of this session; all of them when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

/// Parameters of `requests.input` (protocol 1.13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestInputQuery {
    /// The request.
    pub request_id: RequestId,
}

/// Result of `requests.input`: the whole tool input of a waiting request,
/// as the agent sent it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestInput {
    /// The request.
    pub request_id: RequestId,
    /// The tool's input, whole.
    pub input: serde_json::Value,
    /// Size of the input in bytes of JSON, as in the announcement.
    pub input_bytes: u64,
}

/// Parameters of `requests.answer`: the request and the answer's fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnswerRequest {
    /// The request.
    pub request_id: RequestId,
    /// The answer.
    #[serde(flatten)]
    pub answer: RequestAnswer,
    /// Also keep a tool rule of Navak's for calls like this one: the narrowest rule that
    /// covers the request, allowing (for an allow) or denying (for a refusal), in this
    /// scope. A request that no narrow rule can cover is refused and stays open. Added in
    /// protocol 1.27.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember: Option<RememberScope>,
}

//! Maps one visible owner choice to the session manager's normal request answer.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use super::BotStore;
use navak_core::request::{
    PendingRequest, QuestionAnswer, RequestAnswer, RequestDecision, RequestId, RequestKind,
};
use navak_sessions::SessionManager;
use navak_telegram::{
    Decided, Decision, EngineError, Notification, PermissionChoice, StatePort, TextFilter, Via,
    excerpt,
};
use serde::Deserialize;
use serde_json::Value;

pub(super) trait Requests: Sync {
    fn open(&self, id: &RequestId) -> Option<(PendingRequest, Arc<Value>)>;
    fn answer(
        &self,
        id: &RequestId,
        answer: RequestAnswer,
    ) -> impl Future<Output = navak_sessions::Result<()>> + Send;
}
impl Requests for SessionManager {
    fn open(&self, id: &RequestId) -> Option<(PendingRequest, Arc<Value>)> {
        self.open_request(id)
    }
    async fn answer(&self, id: &RequestId, answer: RequestAnswer) -> navak_sessions::Result<()> {
        self.answer_request(id, answer).await
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Form {
    questions: [Question; 1],
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Question {
    question: String,
    header: Option<String>,
    #[serde(default)]
    multi_select: bool,
    options: Vec<Choice>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    label: String,
    description: Option<String>,
}

fn fully_shown(filter: &dyn TextFilter, s: &str, words: usize, chars: usize) -> bool {
    !s.trim().is_empty()
        && s.chars()
            .all(|c| c.is_alphanumeric() || c.is_ascii_punctuation() || " «»—–’".contains(c))
        && excerpt(filter, s, words, chars) == s
}

impl Question {
    fn heading(&self) -> String {
        match self.header.as_deref().filter(|h| !h.is_empty()) {
            Some(header) => format!("{header} — {}", self.question),
            None => self.question.clone(),
        }
    }
    fn from_request(request: &PendingRequest, filter: &dyn TextFilter) -> Option<Self> {
        if request.kind != RequestKind::Question
            || request.tool_name != "AskUserQuestion"
            || !request
                .allowed_decisions
                .contains(&RequestDecision::AllowOnce)
        {
            return None;
        }
        let Form { questions: [q] } = serde_json::from_value(request.input.clone()).ok()?;
        if q.multi_select
            || q.question.trim().is_empty()
            || !(1..=navak_telegram::MAX_OPTIONS).contains(&q.options.len())
            || !fully_shown(
                filter,
                &q.heading(),
                navak_telegram::SUMMARY_WORDS,
                navak_telegram::SUMMARY_CHARS,
            )
        {
            return None;
        }
        let mut labels = HashSet::new();
        for option in &q.options {
            if !fully_shown(filter, &option.label, 4, 30)
                || !labels.insert(option.label.to_lowercase())
            {
                return None;
            }
            if let Some(detail) = option.description.as_deref().filter(|s| !s.is_empty())
                && !fully_shown(
                    filter,
                    detail,
                    navak_telegram::SUMMARY_WORDS,
                    navak_telegram::SUMMARY_CHARS,
                )
            {
                return None;
            }
        }
        Some(q)
    }
}

/// Only a complete, short argument object can be approved in a summary. Shell programs,
/// multiline text, masked values and clipped inputs are reviewed in the window.
fn permission_args(request: &PendingRequest, filter: &dyn TextFilter) -> Option<String> {
    let args = request.input.as_object()?;
    if !fully_shown(filter, &request.tool_name, 1, navak_telegram::NAME_CHARS) {
        return None;
    }
    if [
        "bash",
        "powershell",
        "shell",
        "commandexecution",
        "exec_command",
        navak_sessions::ACP_EXECUTE_TOOL,
        navak_sessions::ACP_UNCLEAR_TOOL,
        navak_sessions::ACP_UNREADABLE_TOOL,
    ]
    .contains(&request.tool_name.to_ascii_lowercase().as_str())
        || args.iter().any(|(key, value)| {
            !key.chars().all(|c| c.is_alphanumeric() || c == '_')
                || matches!(
                    key.to_ascii_lowercase().as_str(),
                    "command" | "cmd" | "script" | "code" | "expression"
                )
                || !(value.is_null()
                    || value.is_boolean()
                    || value.is_number()
                    || value.as_str().is_some_and(|s| {
                        s.chars().all(|c| c.is_alphanumeric() || "_.-".contains(c))
                    }))
        })
    {
        return None;
    }
    let json = request.input.to_string();
    fully_shown(
        filter,
        &json,
        navak_telegram::PREVIEW_WORDS,
        navak_telegram::NAME_CHARS,
    )
    .then_some(json)
}

pub(super) fn notice(request: PendingRequest, filter: &dyn TextFilter) -> Option<Notification> {
    let session = String::new();
    match request.kind {
        RequestKind::Question => {
            let q = Question::from_request(&request, filter);
            let question = q.as_ref().map(Question::heading).unwrap_or_else(|| {
                let text = request
                    .input
                    .pointer("/questions/0/question")
                    .or_else(|| request.input.get("question"))
                    .and_then(Value::as_str)
                    .or(request.description.as_deref())
                    .unwrap_or("");
                excerpt(
                    filter,
                    text,
                    navak_telegram::SUMMARY_WORDS,
                    navak_telegram::SUMMARY_CHARS,
                )
            });
            let (options, descriptions) = q
                .into_iter()
                .flat_map(|q| q.options)
                .map(|o| (o.label, o.description.unwrap_or_default()))
                .unzip();
            Some(Notification::AgentQuestion {
                session_id: request.session_id.0,
                session,
                request_id: request.id.0,
                question,
                options,
                descriptions,
            })
        }
        RequestKind::Permission => {
            let args = permission_args(&request, filter);
            let mut choices = Vec::new();
            if args.is_some()
                && request
                    .allowed_decisions
                    .contains(&RequestDecision::AllowOnce)
            {
                choices.push(PermissionChoice::AllowOnce);
            }
            if request.allowed_decisions.contains(&RequestDecision::Deny) {
                choices.push(PermissionChoice::Deny);
            }
            Some(Notification::PermissionRequest {
                session_id: request.session_id.0,
                session,
                request_id: request.id.0,
                tool: excerpt(filter, &request.tool_name, 1, navak_telegram::NAME_CHARS),
                preview: args.unwrap_or_default(),
                choices,
            })
        }
        _ => None,
    }
}

pub(super) async fn decide(
    manager: &impl Requests,
    state: &BotStore,
    filter: &dyn TextFilter,
    decision: &Decision,
    via: Via,
) -> Result<Decided, EngineError> {
    let id = match decision {
        Decision::Permission { request_id, .. } | Decision::Answer { request_id, .. } => {
            RequestId(request_id.clone())
        }
        Decision::Outbox { .. } => return Ok(Decided::Refused),
    };
    let linked = state
        .load_owner()
        .map_err(|_| EngineError::new("cannot verify Telegram link"))?;
    if !linked.is_some_and(|owner| {
        owner.user_id == via.telegram_user_id && owner.chat_id == via.telegram_user_id
    }) {
        return Ok(Decided::Refused);
    }
    let Some((request, full)) = manager.open(&id) else {
        return Ok(Decided::Closed);
    };
    let answer = match decision {
        Decision::Permission { choice, .. } if request.kind == RequestKind::Permission => {
            let decision = match choice {
                PermissionChoice::Deny => RequestDecision::Deny,
                PermissionChoice::AllowOnce
                    if request.input == *full && permission_args(&request, filter).is_some() =>
                {
                    RequestDecision::AllowOnce
                }
                _ => return Ok(Decided::Refused),
            };
            if !request.allowed_decisions.contains(&decision) {
                return Ok(Decided::Refused);
            }
            RequestAnswer::new(decision)
        }
        Decision::Answer { option, .. } if request.input == *full => {
            let Some(q) = Question::from_request(&request, filter) else {
                return Ok(Decided::Refused);
            };
            let Some(choice) = q.options.get(usize::from(*option)) else {
                return Ok(Decided::Refused);
            };
            let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
            answer.answers = Some([(q.question, QuestionAnswer::One(choice.label.clone()))].into());
            answer
        }
        _ => return Ok(Decided::Refused),
    };
    match manager.answer(&id, answer).await {
        Ok(()) => Ok(Decided::Applied),
        Err(navak_sessions::Error::RequestNotOpen(_)) => Ok(Decided::Closed),
        Err(navak_sessions::Error::BadRequest(_)) => Ok(Decided::Refused),
        Err(_) => Err(EngineError::new("cannot answer session request")),
    }
}

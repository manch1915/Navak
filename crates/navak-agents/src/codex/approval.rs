//! Approval requests of `codex app-server` and the answers Navak sends.
//!
//! Codex asks before a command or a file change it may not do on its own
//! with a server request (`item/commandExecution/requestApproval`,
//! `item/fileChange/requestApproval`) and waits for an answer under the
//! request's RPC id. Observed on 0.173.0 (`tests/fixtures/codex/cmd_*.jsonl`,
//! `edit_accept.jsonl`):
//! - the answer is `{"decision": …}`; Navak's four decisions map to
//!   `accept`, `acceptForSession`, `decline` and `cancel`;
//! - `decline` lets the agent go on (the item ends `declined`), `cancel`
//!   ends the turn `interrupted`;
//! - a command request lists `availableDecisions`; `decline` and
//!   `acceptForSession` were missing from it, yet `decline` was taken;
//! - `serverRequest/resolved` follows every answer.
//!
//! Safety rules, kept here so no caller can get around them:
//! - an answer goes out only for a request that is open, under its own id
//!   and turn ([`Approvals::take`]); nothing answers "allow" on its own;
//! - a request kind this build does not know is refused at once
//!   ([`refusal`]), never allowed;
//! - a refusal is always possible; an allowing decision only when the
//!   request offers it, and only for this one call: `acceptForSession` and
//!   the amendments Codex keeps in its own policy (a command prefix, a host
//!   it may reach) are never sent, so every later call is asked again and
//!   checked by the outbox (the same rule as for ACP agents);
//! - every opened request gets a serial number no other request of this
//!   process ever gets, and an answer must name it: an answer meant for one
//!   request can never reach a later one under the same RPC id (Codex counts
//!   its ids from 0 in every process).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use navak_core::request::{RequestAnswer, RequestDecision, Suggestion, SuggestionScope};
use serde_json::{Value, json};

use super::rpc::{Reply, RpcId};

/// Method of a command approval request.
pub const COMMAND_APPROVAL: &str = "item/commandExecution/requestApproval";
/// Method of a file change approval request.
pub const FILE_CHANGE_APPROVAL: &str = "item/fileChange/requestApproval";

/// What an approval request is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalKind {
    /// Running a command (`commandExecution` item).
    Command,
    /// Changing files (`fileChange` item).
    FileChange,
    /// List the current session's tabs on paired browser ports.
    BrowserTabs,
    /// Open one blank background tab on a selected paired browser port.
    BrowserOpen,
    /// Read the dimensions of the session preview.
    PreviewLayout,
    /// Read a selection the owner already delivered to this session.
    PreviewPicked,
    /// Manage a reviewed local development server.
    PreviewDevserver,
    /// Set one of the session preview device sizes.
    PreviewViewport,
}

impl ApprovalKind {
    pub(super) fn is_native_tab(self) -> bool {
        matches!(self, Self::BrowserTabs | Self::BrowserOpen)
    }

    /// True for a one-time browser request tied to an engine-issued local server.
    pub fn is_local_preview(self) -> bool {
        matches!(
            self,
            Self::BrowserTabs
                | Self::BrowserOpen
                | Self::PreviewLayout
                | Self::PreviewViewport
                | Self::PreviewPicked
                | Self::PreviewDevserver
        )
    }
}

/// The identity of an open request: an answer must name all three.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ApprovalKey {
    /// The server's RPC id of the request.
    pub id: RpcId,
    /// The turn the request belongs to.
    pub turn_id: String,
    /// The serial number [`Approvals::open`] gave the request.
    pub serial: u64,
}

/// Serial numbers of opened requests, unique within the process.
static NEXT_SERIAL: AtomicU64 = AtomicU64::new(1);

/// One approval request, as Codex sent it.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    /// The server's RPC id to answer under.
    pub id: RpcId,
    /// What is asked.
    pub kind: ApprovalKind,
    /// The thread of the turn.
    pub thread_id: String,
    /// The turn that waits.
    pub turn_id: String,
    /// The item (command or change) the request is about; the same id as
    /// the tool events of that item.
    pub item_id: String,
    /// For commands: `command`, `humanCommand` or `writeStdin`.
    pub command_kind: Option<String>,
    /// For commands: the callback id when one item asks more than once.
    pub approval_id: Option<String>,
    /// What would run or change: `{"command","cwd","commandActions"}` for a
    /// command, `{"changes":[…]}` (from the item) for a file change.
    pub input: Value,
    /// Why the agent asks, in its words.
    pub reason: Option<String>,
    /// For file changes: the folder the agent wants to write under.
    pub grant_root: Option<String>,
    /// Ways to remember the answer, as Codex offered them; sent back as
    /// they are when chosen ([`RequestAnswer::suggestion`]).
    pub suggestions: Vec<Value>,
    /// The decisions Codex lists for the request, when it lists them.
    pub available: Option<Vec<Value>>,
    /// Given by [`Approvals::open`]; `0` until the request is opened.
    pub serial: u64,
}

/// Why an answer cannot be sent for a request.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecisionError {
    /// The request offers no such decision.
    #[error("this request does not offer {0}")]
    NotOffered(&'static str),
    /// `suggestion` names no suggestion of the request.
    #[error("the request offers no suggestion number {0}")]
    NoSuchSuggestion(usize),
    /// `allow_session` and a chosen suggestion together.
    #[error("choose one way to remember the answer: allow_session or a suggestion")]
    OneGrantOnly,
    /// The chosen suggestion does not go with the decision (an allow rule
    /// with a refusal, or the other way round).
    #[error("suggestion number {0} does not go with this decision")]
    SuggestionMismatch(usize),
    /// Codex runs what it asked about; it takes no edited input.
    #[error("the input of this request cannot be changed")]
    InputNotEditable,
    /// The answer would allow more than this one call: Codex would keep it for the
    /// session or in its own policy, and later calls would run without being asked.
    #[error("Navak allows a call of Codex only once")]
    Lasting,
    /// `answers` or `response` for a request that is not a question.
    #[error("answers are only for questions")]
    NotAQuestion,
}

/// Why an answer was not sent at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AnswerRefused {
    /// No open request has this id and turn: it was answered, withdrawn,
    /// its turn ended, or it never existed.
    #[error("no open request {0} in this turn")]
    NotOpen(RpcId),
    /// The answer does not fit the request.
    #[error(transparent)]
    Decision(#[from] DecisionError),
}

impl ApprovalRequest {
    pub(super) fn is_preview(&self) -> bool {
        self.kind.is_local_preview()
    }

    /// The key an answer to this request must carry.
    pub fn key(&self) -> ApprovalKey {
        ApprovalKey {
            id: self.id.clone(),
            turn_id: self.turn_id.clone(),
            serial: self.serial,
        }
    }

    /// The tool name to show: the item type the request is about.
    pub fn tool_name(&self) -> &'static str {
        match self.kind {
            ApprovalKind::Command => "commandExecution",
            ApprovalKind::FileChange => "fileChange",
            ApprovalKind::BrowserTabs => "browser_tabs",
            ApprovalKind::BrowserOpen => "browser_open",
            ApprovalKind::PreviewLayout => "browser_layout",
            ApprovalKind::PreviewPicked => "browser_picked",
            ApprovalKind::PreviewDevserver => "devserver",
            ApprovalKind::PreviewViewport => "browser_viewport",
        }
    }

    /// The `result` object that answers this request with `answer`.
    ///
    /// `answer.message` has nowhere to go: Codex takes no text with a
    /// refusal, so the agent only learns that it was refused.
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
            let suggestion = self
                .suggestions
                .get(index)
                .ok_or(DecisionError::NoSuchSuggestion(index))?;
            if answer.decision == RequestDecision::AllowSession {
                return Err(DecisionError::OneGrantOnly);
            }
            let refuses = refusing_amendment(suggestion);
            if !refuses && answer.decision == RequestDecision::AllowOnce {
                // An amendment that allows is kept by Codex beyond this call.
                return Err(DecisionError::Lasting);
            }
            let fits = match answer.decision {
                RequestDecision::AllowOnce => !refuses,
                RequestDecision::Deny => refuses,
                RequestDecision::AllowSession | RequestDecision::Cancel => false,
            };
            if !fits {
                return Err(DecisionError::SuggestionMismatch(index));
            }
            return Ok(json!({ "decision": suggestion }));
        }
        let word = match answer.decision {
            RequestDecision::AllowOnce => {
                self.check_offered("accept")?;
                "accept"
            }
            // Allowed for the rest of the session, later calls would not be asked.
            RequestDecision::AllowSession => return Err(DecisionError::Lasting),
            // A refusal is always possible: it never lets anything run.
            RequestDecision::Deny => "decline",
            RequestDecision::Cancel => "cancel",
        };
        if self.kind.is_local_preview() {
            return Ok(json!({"action":word,"content":null,"_meta":null}));
        }
        Ok(json!({ "decision": word }))
    }

    /// The decisions [`Self::result`] can send for this request: a refusal
    /// always, a one-time approval only as the request offers it; never one
    /// for the session.
    pub fn allowed_decisions(&self) -> Vec<RequestDecision> {
        let mut allowed = Vec::new();
        if self.check_offered("accept").is_ok() {
            allowed.push(RequestDecision::AllowOnce);
        }
        allowed.extend(RequestDecision::REFUSALS);
        allowed
    }

    fn check_offered(&self, word: &'static str) -> Result<(), DecisionError> {
        let offered = match &self.available {
            Some(list) => list.iter().any(|entry| entry.as_str() == Some(word)),
            // Without a list only a one-time approval: what the schema can
            // decode is not what this request offered.
            None => word == "accept",
        };
        if offered {
            Ok(())
        } else {
            Err(DecisionError::NotOffered(word))
        }
    }
}

/// Whether an amendment Codex would keep only refuses (a host it may not
/// reach): such a rule never lets anything run.
fn refusing_amendment(suggestion: &Value) -> bool {
    suggestion
        .pointer("/applyNetworkPolicyAmendment/network_policy_amendment/action")
        .and_then(Value::as_str)
        == Some("deny")
}

/// The ways to remember the answer that a command request offers: the
/// object entries of `availableDecisions` when present, otherwise built
/// from the proposed amendments the way the schema defines them; only those
/// that refuse. An amendment that allows (a command prefix, a host) would be
/// kept by Codex beyond this call and is never offered.
pub(crate) fn command_suggestions(
    available: Option<&[Value]>,
    execpolicy: Option<&[String]>,
    network: Option<&[Value]>,
) -> Vec<Value> {
    let mut all = offered_amendments(available, execpolicy, network);
    all.retain(refusing_amendment);
    all
}

fn offered_amendments(
    available: Option<&[Value]>,
    execpolicy: Option<&[String]>,
    network: Option<&[Value]>,
) -> Vec<Value> {
    if let Some(list) = available {
        return list
            .iter()
            .filter(|entry| entry.is_object())
            .cloned()
            .collect();
    }
    let mut suggestions = Vec::new();
    if let Some(command) = execpolicy.filter(|command| !command.is_empty()) {
        suggestions.push(json!({
            "acceptWithExecpolicyAmendment": { "execpolicy_amendment": command }
        }));
    }
    for amendment in network.unwrap_or_default() {
        suggestions.push(json!({
            "applyNetworkPolicyAmendment": { "network_policy_amendment": amendment }
        }));
    }
    suggestions
}

/// One of the ways to remember a command answer, with a label and a scope.
/// Codex keeps an amendment in its own policy, beyond the session.
pub fn describe_suggestion(raw: &Value) -> Suggestion {
    let label = if let Some(command) = raw
        .pointer("/acceptWithExecpolicyAmendment/execpolicy_amendment")
        .and_then(Value::as_array)
    {
        let words: Vec<&str> = command.iter().filter_map(Value::as_str).collect();
        format!("Allow commands that start with `{}`", words.join(" "))
    } else if let Some(amendment) =
        raw.pointer("/applyNetworkPolicyAmendment/network_policy_amendment")
    {
        let host = amendment.get("host").and_then(Value::as_str).unwrap_or("?");
        match amendment.get("action").and_then(Value::as_str) {
            Some("deny") => format!("Deny network access to {host}"),
            _ => format!("Allow network access to {host}"),
        }
    } else {
        raw.as_object()
            .and_then(|object| object.keys().next().cloned())
            .unwrap_or_default()
    };
    Suggestion {
        label: crate::clip_label(&label),
        scope: SuggestionScope::Agent,
        raw: raw.clone(),
    }
}

/// How Navak answers a server request it does not show to the user: always
/// a refusal, in the shape the request expects where that is known, and a
/// JSON-RPC error otherwise. Nothing here allows anything.
pub fn refusal(method: &str) -> Reply {
    match method {
        // Grants nothing beyond what the turn already has.
        "item/permissions/requestApproval" => {
            Reply::Result(json!({ "permissions": {}, "scope": "turn" }))
        }
        // The older names of the two approval requests.
        "execCommandApproval" | "applyPatchApproval" => Reply::Result(json!({
            "decision": { "denied": { "rejection": "This client does not support this request." } }
        })),
        "mcpServer/elicitation/request" => {
            Reply::Result(json!({ "action": "decline", "content": null, "_meta": null }))
        }
        "item/tool/call" => Reply::Result(json!({ "contentItems": [], "success": false })),
        _ => Reply::Error {
            code: -32601,
            message: "not supported by this client".to_owned(),
        },
    }
}

pub(super) fn decline_request(method: &str) -> Reply {
    if method == "mcpServer/elicitation/request" {
        refusal(method)
    } else {
        decline()
    }
}

/// The refusal of an approval request Navak cannot show (too many open,
/// nobody listening, a line too long to read).
pub fn decline() -> Reply {
    Reply::Result(json!({ "decision": "decline" }))
}

/// Approval requests waiting for the user, by RPC id.
///
/// Bounded by the caller ([`Approvals::len`]); every way a request stops
/// waiting goes through here, so none is left behind.
#[derive(Debug, Default)]
pub struct Approvals {
    open: BTreeMap<RpcId, ApprovalRequest>,
}

impl Approvals {
    /// No request is open.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many requests are open.
    pub fn len(&self) -> usize {
        self.open.len()
    }

    /// Whether no request is open.
    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// Records a new request under a fresh serial number and returns it as
    /// recorded; answer it with its [`ApprovalRequest::key`]. A request
    /// still open under the same id is dropped (take it first with
    /// [`Self::resolved`] to report it closed).
    pub fn open(&mut self, mut request: ApprovalRequest) -> ApprovalRequest {
        request.serial = NEXT_SERIAL.fetch_add(1, Ordering::Relaxed);
        self.open.insert(request.id.clone(), request.clone());
        request
    }

    /// Puts back a request taken for an answer that was never written,
    /// under its old serial number, so the same key answers it again.
    pub fn reopen(&mut self, request: ApprovalRequest) {
        self.open.insert(request.id.clone(), request);
    }

    /// The open request under `id`, whatever its key.
    pub fn peek(&self, id: &RpcId) -> Option<&ApprovalRequest> {
        self.open.get(id)
    }

    /// Whether a request is open under `id`.
    pub fn contains(&self, id: &RpcId) -> bool {
        self.open.contains_key(id)
    }

    /// The open request `key` names, when its turn and serial match.
    pub fn get(&self, key: &ApprovalKey) -> Option<&ApprovalRequest> {
        self.open
            .get(&key.id)
            .filter(|request| request.turn_id == key.turn_id && request.serial == key.serial)
    }

    /// Checks `answer` against the open request `key` names and, when it
    /// fits, closes the request and returns it with its `result`.
    ///
    /// # Errors
    /// [`AnswerRefused::NotOpen`] when no open request has that id in that
    /// turn; [`AnswerRefused::Decision`] when the answer does not fit (the
    /// request then stays open).
    pub fn take(
        &mut self,
        key: &ApprovalKey,
        answer: &RequestAnswer,
    ) -> Result<(ApprovalRequest, Value), AnswerRefused> {
        let request = self
            .get(key)
            .ok_or_else(|| AnswerRefused::NotOpen(key.id.clone()))?;
        let result = request.result(answer)?;
        let request = self
            .open
            .remove(&key.id)
            .ok_or_else(|| AnswerRefused::NotOpen(key.id.clone()))?;
        Ok((request, result))
    }

    /// The server no longer waits for `id` (`serverRequest/resolved`);
    /// returns the request when it was still open.
    pub fn resolved(&mut self, id: &RpcId) -> Option<ApprovalRequest> {
        self.open.remove(id)
    }

    pub(super) fn withdraw_preview_item(
        &mut self,
        thread: &str,
        turn: &str,
        item: &str,
    ) -> Vec<ApprovalRequest> {
        self.open
            .extract_if(.., |_, request| {
                request.thread_id == thread
                    && request.turn_id == turn
                    && request.item_id == item
                    && request.kind.is_local_preview()
            })
            .map(|(_, request)| request)
            .collect()
    }

    /// The turn `turn_id` ended: every request of it closes.
    pub fn turn_ended(&mut self, turn_id: &str) -> Vec<ApprovalRequest> {
        let (ended, kept): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|(_, request)| request.turn_id == turn_id);
        self.open = kept;
        ended.into_values().collect()
    }

    /// The process ended: every request closes.
    pub fn clear(&mut self) -> Vec<ApprovalRequest> {
        std::mem::take(&mut self.open).into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(available: Option<Vec<Value>>) -> ApprovalRequest {
        ApprovalRequest {
            id: RpcId::Number(0),
            kind: ApprovalKind::Command,
            thread_id: "t".into(),
            turn_id: "turn-1".into(),
            item_id: "exec-1".into(),
            command_kind: Some("command".into()),
            approval_id: None,
            input: json!({"command": "touch x"}),
            reason: None,
            grant_root: None,
            suggestions: command_suggestions(available.as_deref(), Some(&["touch".into()]), None),
            available,
            serial: 0,
        }
    }

    fn file_change() -> ApprovalRequest {
        ApprovalRequest {
            kind: ApprovalKind::FileChange,
            command_kind: None,
            suggestions: Vec::new(),
            available: None,
            ..command(None)
        }
    }

    fn decide(
        request: &ApprovalRequest,
        decision: RequestDecision,
    ) -> Result<Value, DecisionError> {
        request.result(&RequestAnswer::new(decision))
    }

    #[test]
    fn the_decisions_should_map_to_the_codex_words() {
        let table = [
            (RequestDecision::AllowOnce, "accept"),
            (RequestDecision::Deny, "decline"),
            (RequestDecision::Cancel, "cancel"),
        ];
        let offered = json!(["accept", "acceptForSession", "decline", "cancel"]);
        let listed = command(serde_json::from_value(offered).ok());
        let mut file_listed = file_change();
        file_listed.available = listed.available.clone();
        for request in [listed, file_listed] {
            for (decision, word) in table {
                assert_eq!(
                    decide(&request, decision),
                    Ok(json!({"decision": word})),
                    "{decision:?} for {:?}",
                    request.kind
                );
            }
        }
    }

    #[test]
    fn a_decision_missing_from_the_offered_list_should_not_be_sent_unless_it_refuses() {
        let request = command(Some(vec![json!("accept"), json!("cancel")]));
        assert_eq!(
            decide(&request, RequestDecision::AllowSession),
            Err(DecisionError::Lasting)
        );
        // Codex 0.173.0 took `decline` although its list lacked it.
        assert_eq!(
            decide(&request, RequestDecision::Deny),
            Ok(json!({"decision": "decline"}))
        );
        let only_cancel = command(Some(vec![json!("cancel")]));
        assert_eq!(
            decide(&only_cancel, RequestDecision::AllowOnce),
            Err(DecisionError::NotOffered("accept"))
        );
    }

    #[test]
    fn without_a_list_only_a_one_time_approval_should_be_offered() {
        for request in [command(None), file_change()] {
            assert_eq!(
                decide(&request, RequestDecision::AllowSession),
                Err(DecisionError::Lasting)
            );
            assert!(decide(&request, RequestDecision::AllowOnce).is_ok());
        }
    }

    #[test]
    fn a_command_for_a_terminal_should_take_no_session_wide_approval() {
        let mut request = command(None);
        request.command_kind = Some("writeStdin".into());
        assert_eq!(
            decide(&request, RequestDecision::AllowSession),
            Err(DecisionError::Lasting)
        );
        request.command_kind = Some("humanCommand".into());
        assert_eq!(
            decide(&request, RequestDecision::AllowSession),
            Err(DecisionError::Lasting)
        );
        assert!(decide(&request, RequestDecision::AllowOnce).is_ok());
    }

    #[test]
    fn a_chosen_suggestion_should_go_back_as_it_came() {
        let amendment = json!({"applyNetworkPolicyAmendment": {"network_policy_amendment": {"host": "example.org", "action": "deny"}}});
        let request = command(Some(vec![
            json!("accept"),
            amendment.clone(),
            json!("cancel"),
        ]));
        assert_eq!(request.suggestions, std::slice::from_ref(&amendment));
        let mut answer = RequestAnswer::new(RequestDecision::Deny);
        answer.suggestion = Some(0);
        assert_eq!(request.result(&answer), Ok(json!({"decision": amendment})));
        answer.suggestion = Some(1);
        assert_eq!(
            request.result(&answer),
            Err(DecisionError::NoSuchSuggestion(1))
        );
        answer.suggestion = Some(0);
        answer.decision = RequestDecision::AllowSession;
        assert_eq!(request.result(&answer), Err(DecisionError::OneGrantOnly));
        answer.decision = RequestDecision::AllowOnce;
        assert_eq!(
            request.result(&answer),
            Err(DecisionError::SuggestionMismatch(0))
        );
    }

    #[test]
    fn an_approval_codex_would_keep_should_never_be_offered_or_sent() {
        let prefix = json!({"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["python"]}});
        let host = json!({"applyNetworkPolicyAmendment": {"network_policy_amendment": {"host": "example.org", "action": "allow"}}});
        let mut request = command(Some(vec![
            json!("accept"),
            json!("acceptForSession"),
            prefix.clone(),
            host.clone(),
        ]));
        assert!(
            request.suggestions.is_empty(),
            "lasting amendments offered: {:?}",
            request.suggestions
        );
        assert!(
            !request
                .allowed_decisions()
                .contains(&RequestDecision::AllowSession)
        );
        assert_eq!(
            decide(&request, RequestDecision::AllowSession),
            Err(DecisionError::Lasting)
        );
        // Even a suggestion that reached the request some other way is not sent.
        request.suggestions = vec![prefix, host];
        for index in 0..2 {
            let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
            answer.suggestion = Some(index);
            assert_eq!(request.result(&answer), Err(DecisionError::Lasting));
        }
    }

    #[test]
    fn without_a_list_suggestions_should_be_built_from_the_proposed_amendments() {
        let network = [json!({"host": "example.org", "action": "deny"})];
        let built = command_suggestions(None, Some(&["git".into(), "pull".into()]), Some(&network));
        assert_eq!(
            built,
            [json!({"applyNetworkPolicyAmendment": {"network_policy_amendment": network[0]}})]
        );
        let mut request = command(None);
        request.suggestions = built;
        let mut answer = RequestAnswer::new(RequestDecision::Deny);
        answer.suggestion = Some(0);
        assert!(
            request.result(&answer).is_ok(),
            "a deny rule goes with a refusal"
        );
        answer.decision = RequestDecision::AllowOnce;
        assert_eq!(
            request.result(&answer),
            Err(DecisionError::SuggestionMismatch(0))
        );
    }

    #[test]
    fn allowed_decisions_should_be_exactly_those_result_sends() {
        let all = [
            RequestDecision::AllowOnce,
            RequestDecision::AllowSession,
            RequestDecision::Deny,
            RequestDecision::Cancel,
        ];
        let requests = [
            command(None),
            command(Some(vec![json!("accept"), json!("cancel")])),
            command(Some(vec![json!("cancel")])),
            command(serde_json::from_value(json!(["accept", "acceptForSession"])).ok()),
            file_change(),
        ];
        for request in requests {
            let allowed = request.allowed_decisions();
            for decision in all {
                assert_eq!(
                    allowed.contains(&decision),
                    decide(&request, decision).is_ok(),
                    "{decision:?} for {:?}",
                    request.available
                );
            }
        }
    }

    #[test]
    fn amendments_should_be_labelled_and_left_to_codex_to_keep() {
        let network = json!({"host": "example.org", "action": "deny"});
        let built =
            offered_amendments(None, Some(&["git".into(), "pull".into()]), Some(&[network]));

        let described: Vec<_> = built.iter().map(describe_suggestion).collect();

        assert_eq!(
            described
                .iter()
                .map(|s| (s.label.as_str(), s.scope))
                .collect::<Vec<_>>(),
            [
                (
                    "Allow commands that start with `git pull`",
                    SuggestionScope::Agent
                ),
                ("Deny network access to example.org", SuggestionScope::Agent),
            ]
        );
        assert_eq!(described[1].raw, built[1]);
    }

    #[test]
    fn edited_input_and_question_answers_should_be_refused() {
        let request = command(None);
        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.updated_input = Some(json!({"command": "rm -rf /"}));
        assert_eq!(
            request.result(&answer),
            Err(DecisionError::InputNotEditable)
        );
        let mut answer = RequestAnswer::new(RequestDecision::AllowOnce);
        answer.response = Some("yes".into());
        assert_eq!(request.result(&answer), Err(DecisionError::NotAQuestion));
    }

    #[test]
    fn unknown_server_requests_should_be_refused_never_allowed() {
        for method in [
            "item/tool/requestUserInput",
            "account/chatgptAuthTokens/refresh",
            "attestation/generate",
            "brand/new/request",
        ] {
            assert!(
                matches!(refusal(method), Reply::Error { code: -32601, .. }),
                "{method}"
            );
        }
        assert_eq!(
            refusal("item/permissions/requestApproval"),
            Reply::Result(json!({"permissions": {}, "scope": "turn"}))
        );
        let Reply::Result(legacy) = refusal("execCommandApproval") else {
            panic!("legacy approvals get a decision");
        };
        assert!(legacy.pointer("/decision/denied").is_some());
        assert_eq!(
            refusal("mcpServer/elicitation/request"),
            Reply::Result(json!({"action": "decline", "content": null, "_meta": null}))
        );
    }

    #[test]
    fn an_answer_should_reach_only_an_open_request_of_its_own_turn() {
        let mut approvals = Approvals::new();
        let key = approvals.open(command(None)).key();
        let allow = RequestAnswer::new(RequestDecision::AllowOnce);
        let other_turn = ApprovalKey {
            turn_id: "turn-2".into(),
            ..key.clone()
        };
        assert_eq!(
            approvals.take(&other_turn, &allow),
            Err(AnswerRefused::NotOpen(RpcId::Number(0)))
        );
        let other_id = ApprovalKey {
            id: RpcId::Number(1),
            ..key.clone()
        };
        assert!(approvals.take(&other_id, &allow).is_err());
        let unopened = command(None).key();
        assert!(
            approvals.take(&unopened, &allow).is_err(),
            "a key without a serial"
        );
        // A misfit answer leaves the request open.
        let mut misfit = RequestAnswer::new(RequestDecision::AllowOnce);
        misfit.suggestion = Some(9);
        assert!(matches!(
            approvals.take(&key, &misfit),
            Err(AnswerRefused::Decision(_))
        ));
        assert_eq!(approvals.len(), 1);
        let (_, result) = approvals.take(&key, &allow).unwrap();
        assert_eq!(result, json!({"decision": "accept"}));
        // Answered once; a second answer finds nothing.
        assert_eq!(
            approvals.take(&key, &allow),
            Err(AnswerRefused::NotOpen(RpcId::Number(0)))
        );
    }

    #[test]
    fn every_way_out_should_close_the_requests_it_concerns() {
        let mut approvals = Approvals::new();
        let mut second = command(None);
        second.id = RpcId::Number(1);
        let mut other_turn = command(None);
        other_turn.id = RpcId::Number(2);
        other_turn.turn_id = "turn-2".into();
        approvals.open(command(None));
        approvals.open(second);
        approvals.open(other_turn);
        assert!(approvals.resolved(&RpcId::Number(1)).is_some());
        assert!(approvals.resolved(&RpcId::Number(1)).is_none());
        let ended = approvals.turn_ended("turn-1");
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].id, RpcId::Number(0));
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals.clear().len(), 1);
        assert!(approvals.is_empty());
    }
}

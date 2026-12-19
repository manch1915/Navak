//! Requests of the agent for the user, inside the session's actor: opened
//! when the agent asks, closed when the user answers, the agent withdraws,
//! the turn stops or the process ends. Each close is announced once.

use std::sync::Arc;

use navak_agents::claude::ToolRequest;
use navak_core::model::AttentionReason;
use navak_core::request::{
    MAX_REQUEST_INPUT_BYTES, MAX_REQUEST_SUGGESTIONS_BYTES, MAX_REQUEST_TEXT_BYTES, PendingRequest,
    RequestAnswer, RequestClosed, RequestDecision, RequestId, RequestKind,
};
use tokio::time::Instant;

use super::{Actor, now_ms};
use crate::agent::{AgentError, AnsweredRequest};
use crate::error::{Error, Result};
use crate::event::ManagerEvent;
use crate::gate::{GATE_TIMED_OUT, GateRequest, GateVerdict};
use crate::manager::{AnswerRoute, NotKept};

/// A request waiting for the user, with what answering it needs.
#[derive(Debug, Clone)]
pub(super) struct OpenRequest {
    pub(super) pending: PendingRequest,
    pub(super) asked: AnsweredRequest,
}

/// What a tool name asks of the user.
fn kind_of(tool_name: &str) -> RequestKind {
    match tool_name {
        "AskUserQuestion" => RequestKind::Question,
        "ExitPlanMode" => RequestKind::Plan,
        _ => RequestKind::Permission,
    }
}

/// The reason a session waiting on `requests` wants attention.
fn attention_for(requests: &[OpenRequest]) -> Option<AttentionReason> {
    let first = requests.first()?;
    Some(match first.pending.kind {
        RequestKind::Question => AttentionReason::Question,
        _ => AttentionReason::Permission,
    })
}

/// What the agent reads when no connected client can see its request.
const NO_ANSWERER: &str = "Navak could not show this request: the connected Navak client is too old to answer it. Update the client (a newer Navak window or `navak answer`), or change the session's permission mode.";

/// What the agent reads when its request could not be read.
const MALFORMED: &str = "Navak could not read this request, so it could not be shown to the user. Try the call again or another way.";

/// What the agent reads when it asks more than Navak keeps open.
const TOO_MANY: &str = "Navak already holds as many open requests as it can show; this one was not shown to the user. Wait for the user to answer the open ones, then try again.";

/// What the agent reads when its input does not fit beside those held.
fn input_too_large(bytes: u64, held: u64, max: u64) -> String {
    let kib = |n: u64| n.div_ceil(1024);
    if held == 0 {
        format!(
            "Navak could not show this request: its input is {} KiB, more than the {} KiB Navak holds for open requests. Make the change in smaller steps (for example, write the file in parts or edit it instead of rewriting it).",
            kib(bytes),
            kib(max)
        )
    } else {
        format!(
            "Navak could not show this request: its input is {} KiB, and the open requests already hold {} KiB of the {} KiB Navak keeps for them. Wait for the user to answer the open ones, or make the change in smaller steps.",
            kib(bytes),
            kib(held),
            kib(max)
        )
    }
}

/// Longest tool name taken as one: answering needs the name whole.
const MAX_TOOL_NAME_BYTES: usize = 256;

/// `text` cut to at most `max` bytes on a character boundary, marked with
/// `…` when cut.
fn clip(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut end = max.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = text;
    cut.truncate(end);
    cut.push('…');
    cut
}

/// What the agent reads when it asks while its turn is being stopped.
const STOPPING: &str = "The user stopped this turn.";

impl Actor {
    /// Refuses a request no client will see, so the agent does not wait for
    /// it. A failure is only logged: the turn then ends with the process.
    pub(super) async fn refuse_unseen(&self, asked: AnsweredRequest, why: &str) {
        let Some(live) = &self.live else {
            return;
        };
        let mut answer = RequestAnswer::new(RequestDecision::Deny);
        answer.message = Some(why.to_owned());
        let deadline = Instant::now() + self.shared.config.write_timeout;
        if let Err(err) = live.process.answer(asked, answer, deadline).await {
            tracing::warn!(session = %self.id, %err, "could not refuse a request nobody can see");
        }
    }

    /// Allows a request at once by a rule, without showing it. A failure is only
    /// logged: the turn then ends with the process.
    pub(super) async fn allow_unseen(&self, asked: AnsweredRequest) {
        let Some(live) = &self.live else {
            return;
        };
        let answer = RequestAnswer::new(RequestDecision::AllowOnce);
        let deadline = Instant::now() + self.shared.config.write_timeout;
        match live.process.answer(asked, answer, deadline).await {
            Ok(()) => {
                tracing::info!(session = %self.id, "a request of the agent was allowed by a rule");
            }
            Err(err) => {
                tracing::warn!(session = %self.id, %err, "could not allow a request by a rule");
            }
        }
    }

    /// A request the agent waits on but nobody could be shown: refused at
    /// once, so the turn goes on instead of waiting for nothing.
    pub(super) async fn refuse_malformed(&self, id: String) {
        tracing::warn!(session = %self.id, "refusing a request of the agent that cannot be shown");
        let asked = AnsweredRequest {
            id,
            tool_name: String::new(),
            input: Arc::new(serde_json::Value::Null),
            suggestions: Vec::new(),
        };
        self.refuse_unseen(asked, MALFORMED).await;
    }

    /// The request as announced, and as kept for the answer.
    fn open_request_from(&self, request: ToolRequest) -> OpenRequest {
        let bytes = serde_json::to_vec(&request.input).map_or(0, |b| b.len());
        // A large input (a whole file to write) stays in the engine: the
        // announcement says how big it is, `requests.input` sends it to a
        // client that asks, and the answer still sends it all.
        let shown = if bytes > MAX_REQUEST_INPUT_BYTES {
            serde_json::Value::Null
        } else {
            request.input.clone()
        };
        let reason = request.decision_reason.map(|value| match value {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        });
        let text = |field: Option<String>| field.map(|t| clip(t, MAX_REQUEST_TEXT_BYTES));
        // Suggestions are shown and passed back whole or not at all: a cut
        // rule would remember something the user never saw.
        let suggestions_bytes =
            serde_json::to_vec(&request.permission_suggestions).map_or(usize::MAX, |b| b.len());
        let (suggestions, described) = if suggestions_bytes > MAX_REQUEST_SUGGESTIONS_BYTES {
            (Vec::new(), Vec::new())
        } else {
            (request.permission_suggestions, request.suggestions)
        };
        // Without a list from the adapter, only a refusal can be sent.
        let allowed_decisions = if request.allowed_decisions.is_empty() {
            RequestDecision::REFUSALS.to_vec()
        } else {
            request.allowed_decisions
        };
        let pending = PendingRequest {
            // The engine's own id: the agent's may repeat across processes and
            // sessions, and stays private to this actor.
            id: RequestId(uuid::Uuid::new_v4().to_string()),
            session_id: self.id.clone(),
            kind: kind_of(&request.tool_name),
            tool_name: request.tool_name.clone(),
            display_name: text(request.display_name),
            description: text(request.description),
            tool_use_id: text(request.tool_use_id),
            input: shown,
            input_bytes: u64::try_from(bytes).unwrap_or(u64::MAX),
            suggestions: described,
            allowed_decisions,
            blocked_path: text(request.blocked_path),
            decision_reason: text(reason),
            opened_at: now_ms(),
        };
        let asked = AnsweredRequest {
            id: request.request_id,
            tool_name: request.tool_name,
            input: Arc::new(request.input),
            suggestions,
        };
        OpenRequest { pending, asked }
    }

    /// The agent asks something: keep it, announce it, mark the session.
    pub(super) async fn open_request(&mut self, request: ToolRequest) {
        if self
            .requests
            .iter()
            .any(|r| r.asked.id == request.request_id)
        {
            return;
        }
        if request.tool_name.len() > MAX_TOOL_NAME_BYTES {
            self.refuse_malformed(request.request_id).await;
            return;
        }
        let mut open = self.open_request_from(request);
        let verdict = match self.gate(&open).await {
            // An ACP agent's own lasting permission runs later calls past the outbox: its
            // requests are allowed once at most, whatever the gate would show.
            GateVerdict::Show if !self.agent.is_builtin() => GateVerdict::AskEveryTime,
            verdict => verdict,
        };
        match verdict {
            GateVerdict::Show => {}
            GateVerdict::AskEveryTime => {
                // Allowed once at most: nothing offered to remember the answer reaches
                // the agent, so the next call like it is asked again.
                open.pending
                    .allowed_decisions
                    .retain(|d| *d != RequestDecision::AllowSession);
                open.pending.suggestions.clear();
                open.asked.suggestions.clear();
            }
            GateVerdict::Refuse(why) => {
                tracing::info!(session = %self.id, "a request of the agent was refused before it was shown");
                self.refuse_unseen(open.asked, &why).await;
                return;
            }
            // Only a permission the agent lets be allowed once: a question or a plan is
            // the owner's to answer whatever a rule says.
            GateVerdict::Allow
                if open.pending.kind == RequestKind::Permission
                    && open
                        .pending
                        .allowed_decisions
                        .contains(&RequestDecision::AllowOnce) =>
            {
                self.allow_unseen(open.asked).await;
                return;
            }
            GateVerdict::Allow => {
                open.pending
                    .allowed_decisions
                    .retain(|d| *d != RequestDecision::AllowSession);
                open.pending.suggestions.clear();
                open.asked.suggestions.clear();
            }
        }
        if self.interrupt_until.is_some() && self.interrupt_turn == self.turn {
            // The turn is being stopped; nobody should answer for it.
            self.refuse_unseen(open.asked, STOPPING).await;
            return;
        }
        if self.shared.answer_route() == AnswerRoute::OnlyOlderClients {
            // Nobody connected could ever see it: the agent hears why at once
            // instead of holding the turn.
            self.refuse_unseen(open.asked, NO_ANSWERER).await;
            return;
        }
        if self.requests.len() >= self.shared.config.request_limits.per_session {
            tracing::warn!(session = %self.id, "too many open requests; refusing one more");
            self.refuse_unseen(open.asked, TOO_MANY).await;
            return;
        }
        match self
            .shared
            .remember_request(&open.pending, &open.asked.input, self.agent)
        {
            Ok(()) => {}
            Err(NotKept::TooMany) => {
                tracing::warn!(session = %self.id, "too many open requests; refusing one more");
                self.refuse_unseen(open.asked, TOO_MANY).await;
                return;
            }
            Err(NotKept::InputTooLarge { held, max }) => {
                tracing::warn!(
                    session = %self.id,
                    bytes = open.pending.input_bytes,
                    held,
                    max,
                    "the inputs of open requests would outgrow their budget; refusing one more"
                );
                let why = input_too_large(open.pending.input_bytes, held, max);
                self.refuse_unseen(open.asked, &why).await;
                return;
            }
        }
        // Names only: the input may hold anything the agent was about to do.
        tracing::debug!(session = %self.id, kind = ?open.pending.kind, "the agent asks the user");
        let before = attention_for(&self.requests);
        let after = attention_for(std::slice::from_ref(&open)).filter(|_| before.is_none());
        // Stored before it is announced, like every other change; kept in
        // this actor's list only once announced, so a close is never
        // announced for a request nobody saw open.
        if let Some(reason) = after {
            self.mark_waiting(Some(reason)).await;
        }
        self.emit(ManagerEvent::RequestOpened(Box::new(open.pending.clone())));
        self.requests.push(open);
    }

    /// The gate's verdict on `open`; [`GateVerdict::Show`] without a gate. A gate that
    /// does not answer within the write timeout refuses.
    async fn gate(&self, open: &OpenRequest) -> GateVerdict {
        let Some(gate) = self.shared.request_gate() else {
            return GateVerdict::Show;
        };
        let request = GateRequest {
            session_id: self.id.clone(),
            agent: self.agent,
            agent_request_id: open.asked.id.clone(),
            tool_name: open.asked.tool_name.clone(),
            tool_use_id: open.pending.tool_use_id.clone(),
            input: Arc::clone(&open.asked.input),
            suggestions: Arc::new(open.asked.suggestions.clone()),
            edited: false,
        };
        match tokio::time::timeout(self.shared.config.write_timeout, gate.check(request)).await {
            Ok(verdict) => verdict,
            Err(_) => {
                tracing::warn!(session = %self.id, "the request check did not answer in time; refusing");
                GateVerdict::Refuse(GATE_TIMED_OUT.to_owned())
            }
        }
    }

    /// Takes one request off the list, announcing why.
    pub(super) async fn close_request(&mut self, id: &str, reason: RequestClosed) {
        let Some(index) = self.requests.iter().position(|r| r.asked.id == id) else {
            return;
        };
        let before = attention_for(&self.requests);
        let closed = self.requests.remove(index);
        self.forget_request(closed, reason);
        let after = attention_for(&self.requests);
        if before != after {
            self.mark_waiting(after).await;
        }
        if self.requests.is_empty() {
            self.steer_waiting().await;
        }
    }

    /// Closes every open request at once without touching the store; the
    /// caller clears the attention mark when it can wait for the store.
    /// Returns whether there were any.
    pub(super) fn drop_requests(&mut self, reason: RequestClosed) -> bool {
        let closed = std::mem::take(&mut self.requests);
        let any = !closed.is_empty();
        for request in closed {
            self.forget_request(request, reason);
        }
        any
    }

    /// Closes every open request, clearing the attention mark.
    pub(super) async fn close_requests(&mut self, reason: RequestClosed) {
        if self.drop_requests(reason) {
            self.mark_waiting(None).await;
        }
    }

    fn forget_request(&self, request: OpenRequest, reason: RequestClosed) {
        self.shared.forget_request(&request.pending.id);
        tracing::debug!(session = %self.id, ?reason, "a request of the agent closed");
        self.emit(ManagerEvent::RequestClosed {
            session_id: self.id.clone(),
            request_id: request.pending.id,
            reason,
        });
    }

    /// Stores why the session waits for the user (or that it no longer
    /// does), then announces the row.
    pub(super) async fn mark_waiting(&self, reason: Option<AttentionReason>) {
        let id = self.id.clone();
        let at = now_ms();
        let updated = self
            .db(move |db| {
                if db.set_waiting_for_user(&id, reason.as_ref(), at)? {
                    db.session(&id).map(Some)
                } else {
                    Ok(None)
                }
            })
            .await;
        match updated {
            Ok(Some(session)) => self.emit(ManagerEvent::SessionUpdated(session)),
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(session = %self.id, %err, "could not mark the session as waiting")
            }
        }
    }

    /// The user answers request `id`. Only one answer counts: a second one,
    /// or one for a request that closed meanwhile, is refused.
    pub(super) async fn handle_answer(
        &mut self,
        id: RequestId,
        answer: RequestAnswer,
        phone: Option<Box<(navak_store::PhoneReject, navak_store::PhoneDecision)>>,
    ) -> Result<()> {
        let Some(open) = self.requests.iter().find(|r| r.pending.id == id) else {
            return Err(Error::RequestNotOpen(id));
        };
        // Only a decision the request offers reaches the agent; the request
        // stays open for another answer.
        if !open.pending.allowed_decisions.contains(&answer.decision) {
            return Err(Error::BadRequest(format!(
                "this request does not offer {}",
                answer.decision.as_str()
            )));
        }
        // Only a way to remember the answer that was shown: the agent's own list may
        // hold more than the request offers (see `GateVerdict::AskEveryTime`).
        if let Some(index) = answer.suggestion
            && index >= open.pending.suggestions.len()
        {
            return Err(Error::BadRequest(format!(
                "this request offers no suggestion number {index}"
            )));
        }
        let asked = open.asked.clone();
        let asked_id = asked.id.clone();
        let tool_use_id = open.pending.tool_use_id.clone();
        let mut answer = answer;
        // A command a person wrote into the request runs in place of the agent's, past
        // the agent's own hook: it is checked like the agent's would be. One that goes
        // outward goes to the outbox, and the agent is refused with the gate's words.
        if matches!(
            answer.decision,
            RequestDecision::AllowOnce | RequestDecision::AllowSession
        ) && let Some(edited) = answer.updated_input.clone()
            && let Some(gate) = self.shared.request_gate()
        {
            let request = GateRequest {
                session_id: self.id.clone(),
                agent: self.agent,
                agent_request_id: asked.id.clone(),
                tool_name: asked.tool_name.clone(),
                tool_use_id,
                input: Arc::new(edited),
                suggestions: Arc::new(Vec::new()),
                edited: true,
            };
            let verdict =
                match tokio::time::timeout(self.shared.config.write_timeout, gate.check(request))
                    .await
                {
                    Ok(verdict) => verdict,
                    Err(_) => GateVerdict::Refuse(GATE_TIMED_OUT.to_owned()),
                };
            if let GateVerdict::Refuse(why) = verdict {
                tracing::info!(session = %self.id, "an edited command was refused before it ran");
                let mut refusal = RequestAnswer::new(RequestDecision::Deny);
                refusal.message = Some(why);
                answer = refusal;
            }
        }
        let Some(live) = &self.live else {
            return Err(Error::RequestNotOpen(id));
        };
        let stop = answer.decision == RequestDecision::Cancel;
        let deadline = Instant::now() + self.shared.config.write_timeout;
        if let Some(proof) = phone {
            // This actor serializes local and phone answers. A successful commit is the
            // decision, irrespective of whether the process subsequently acknowledges it.
            let (proof, decision) = *proof;
            // Pin the reviewed paths until the transport has acknowledged or timed out.
            let _held = self
                .shared
                .store
                .call(move |db| db.decide_phone_permission(proof, decision))
                .await?;
            let deadline = Instant::now() + self.shared.config.write_timeout;
            let delivered = matches!(
                tokio::time::timeout_at(deadline, live.process.answer(asked, answer, deadline))
                    .await,
                Ok(Ok(()))
            );
            self.close_request(&asked_id, RequestClosed::Answered).await;
            if delivered {
                self.shared
                    .store
                    .call(move |db| db.phone_decision_delivered(id.as_str()))
                    .await
                    .map_err(|_| Error::PhoneDeliveryUnconfirmed)?;
                return Ok(());
            }
            return Err(Error::PhoneDeliveryUnconfirmed);
        }
        let written = live.process.answer(asked, answer, deadline).await;
        match written {
            Ok(()) => {
                if stop {
                    // Like a stop: the turn ends and the queue holds.
                    self.set_paused(true);
                }
                self.close_request(&asked_id, RequestClosed::Answered).await;
                Ok(())
            }
            Err(AgentError::Answer(problem)) => Err(Error::BadRequest(problem.to_string())),
            // Nothing was written: the request is still open, or Codex
            // already closed it.
            Err(AgentError::CodexAnswer(problem)) => Err(Error::BadRequest(problem.to_string())),
            Err(AgentError::Stdin(err)) if err.kind() == std::io::ErrorKind::TimedOut => {
                tracing::warn!(session = %self.id, "the agent stopped reading its input");
                self.fail().await;
                Err(Error::AgentWrite(AgentError::Stdin(err)))
            }
            Err(err) => {
                // Codex may already have received this answer. An ACP cancel can
                // also time out after queuing it, while notifying the manager.
                // Retire the card before another queued caller claims the decision.
                if matches!(err, AgentError::WriteUncertain)
                    || (stop && matches!(err, AgentError::ControlTimeout))
                {
                    if stop {
                        self.set_paused(true);
                    }
                    self.close_request(&asked_id, RequestClosed::Answered).await;
                }
                Err(Error::AgentWrite(err))
            }
        }
    }
}

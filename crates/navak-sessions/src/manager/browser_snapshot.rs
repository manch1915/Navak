//! A one-time owner decision belongs to the pending HTTP call which requested it.
use super::*;
use crate::gate::{GateRequest, GateVerdict};
use navak_core::request::{RequestClosed, RequestDecision, RequestKind};

/// The exact caller must still validate its document before an owner approval completes.
#[derive(Debug)]
pub struct BrowserSnapshotDecision(oneshot::Sender<()>);
impl BrowserSnapshotDecision {
    /// Consumable once. A departed owner or obsolete call cannot start the read.
    pub fn confirm(self) -> bool {
        self.0.send(()).is_ok()
    }
}

struct Waiting<'a> {
    shared: &'a Shared,
    session: SessionId,
    id: RequestId,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let removed = self.shared.open_requests().remove(&self.id);
        if removed.is_some() {
            self.shared.emit(ManagerEvent::RequestClosed {
                session_id: self.session.clone(),
                request_id: self.id.clone(),
                reason: RequestClosed::CancelledByAgent,
            });
        }
    }
}

impl SessionManager {
    /// Ask the owner to read one document for a call already waiting in the local
    /// browser service. Dropping this future withdraws the card and its only answer.
    pub async fn confirm_browser_snapshot(
        &self,
        session: &SessionId,
        options: navak_core::mcp::BrowserSnapshotArgs,
    ) -> Option<BrowserSnapshotDecision> {
        let row = self.session(session).await.ok()?;
        if row.archived
            || row.class != navak_core::model::SessionClass::Interactive
            || !row.state.has_process()
            || self.shared.answer_route() == AnswerRoute::OnlyOlderClients
        {
            return None;
        }
        let lease = self.preview_lease(session)?;
        let id = RequestId(uuid::Uuid::new_v4().to_string());
        if options.depth.is_some_and(|n| n > 64) {
            return None;
        }
        let input = Arc::new(serde_json::to_value(options).ok()?);
        if let Some(gate) = self.shared.request_gate() {
            for tool in [
                "browser_snapshot",
                "mcp__browser__browser_snapshot",
                "mcp__navak_browser__browser_snapshot",
            ] {
                let request = GateRequest {
                    session_id: session.clone(),
                    agent: row.agent,
                    agent_request_id: id.0.clone(),
                    tool_name: tool.to_owned(),
                    tool_use_id: None,
                    input: input.clone(),
                    suggestions: Arc::new(Vec::new()),
                    edited: false,
                };
                let checked =
                    tokio::time::timeout(self.shared.config.write_timeout, gate.check(request))
                        .await;
                if !matches!(
                    checked,
                    Ok(GateVerdict::Show | GateVerdict::Allow | GateVerdict::AskEveryTime)
                ) {
                    return None;
                }
            }
        }
        let (tx, rx) = oneshot::channel();
        let pending = PendingRequest {
            id:id.clone(),session_id:session.clone(),kind:RequestKind::Permission,
            tool_name:"browser_snapshot".to_owned(),display_name:None,
            description:Some("Share the accessibility text of this private local preview document with this session once.".to_owned()),
            tool_use_id:None,input:(*input).clone(),input_bytes:input.to_string().len() as u64,
            suggestions:Vec::new(),allowed_decisions:vec![RequestDecision::AllowOnce,RequestDecision::Deny,RequestDecision::Cancel],
            blocked_path:None,decision_reason:None,opened_at:crate::actor::now_ms(),
        };
        if !lease.is_current()
            || self
                .shared
                .remember_with_snapshot(&pending, &input, row.agent, Some(tx))
                .is_err()
        {
            return None;
        }
        let _pending = Waiting {
            shared: &self.shared,
            session: session.clone(),
            id,
        };
        tokio::select! {
            biased;
            ()=lease.revoked()=>None,
            answer=tokio::time::timeout(std::time::Duration::from_secs(90),rx)=>answer.ok()?.ok()?,
        }
    }

    /// A content-read call can never be answered with a remembered decision.
    pub fn is_browser_snapshot_request(&self, id: &RequestId) -> bool {
        self.shared
            .open_requests()
            .get(id)
            .is_some_and(|r| r.snapshot.is_some())
    }

    pub(super) async fn answer_browser_snapshot(
        &self,
        id: &RequestId,
        answer: &RequestAnswer,
    ) -> Option<Result<()>> {
        let held = {
            let mut requests = self.shared.open_requests();
            requests.get(id)?.snapshot.as_ref()?;
            if !matches!(
                answer.decision,
                RequestDecision::AllowOnce | RequestDecision::Deny | RequestDecision::Cancel
            ) || *answer != RequestAnswer::new(answer.decision)
            {
                return Some(Err(Error::BadRequest(
                    "this document read requires an unchanged one-time decision".into(),
                )));
            }
            requests.remove(id)?
        };
        let mut closing = Answered {
            shared: &self.shared,
            session: held.pending.session_id,
            id: id.clone(),
            reason: RequestClosed::CancelledByAgent,
        };
        let (confirm, receipt) = oneshot::channel();
        let allowed = answer.decision == RequestDecision::AllowOnce;
        let result = held
            .snapshot?
            .send(allowed.then_some(BrowserSnapshotDecision(confirm)));
        if result.is_err()
            || allowed
                && !matches!(
                    tokio::time::timeout(std::time::Duration::from_secs(18), receipt).await,
                    Ok(Ok(()))
                )
        {
            return Some(Err(Error::RequestNotOpen(id.clone())));
        }
        closing.reason = RequestClosed::Answered;
        Some(Ok(()))
    }
}

struct Answered<'a> {
    shared: &'a Shared,
    session: SessionId,
    id: RequestId,
    reason: RequestClosed,
}
impl Drop for Answered<'_> {
    fn drop(&mut self) {
        self.shared.emit(ManagerEvent::RequestClosed {
            session_id: self.session.clone(),
            request_id: self.id.clone(),
            reason: self.reason,
        });
    }
}

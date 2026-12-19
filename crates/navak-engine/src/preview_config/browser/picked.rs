//! In-memory provenance for an explicit desktop send. A pick can outlive the preview
//! panel, but never the desktop connection or the session generation that witnessed it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};

use navak_core::model::SessionId;
use navak_core::preview::MAX_PICKED_ELEMENTS;
use navak_ipc::{ConnectionContext, ConnectionId, PreviewPickedElement, RpcError};
use navak_sessions::{PickedSend, PreviewSessionLease};
use tokio_util::task::AbortOnDropHandle;

use super::{BrowserViews, Key, Outcome, State, View, stale};

const MAX_DRAFTS: usize = 4;
const MAX_RESERVED_SENDS: usize = 4;

pub(super) enum NativePick<'a> {
    Started(&'a [PreviewPickedElement]),
    Picked(&'a PreviewPickedElement),
}

/// Grant exactly the snapshot the desktop receives for this native gesture.
pub(super) fn accept_reply(
    req: &navak_ipc::PreviewPickRequest,
    reply: navak_ipc::PreviewPickReply,
    minor: u32,
    record: impl FnOnce(NativePick<'_>) -> Outcome,
) -> Result<navak_ipc::PreviewPickReply, RpcError> {
    use navak_ipc::PreviewPickReply;
    if !reply.answers(req) {
        return Err(stale());
    }
    let reply = reply.for_peer(minor);
    match (&reply, &req.retained) {
        (PreviewPickReply::Pending { .. }, Some(retained)) => {
            record(NativePick::Started(retained))?
        }
        (PreviewPickReply::Picked { element, .. }, _) => record(NativePick::Picked(element))?,
        _ => {}
    }
    Ok(reply)
}

fn expired() -> RpcError {
    RpcError::conflict("preview selection expired. Remove or pick the element again")
}

#[derive(Default, Debug)]
struct Selections {
    mask_generation: u64,
    available: VecDeque<PreviewPickedElement>,
    reserved: VecDeque<(String, Vec<PreviewPickedElement>)>,
}

impl Selections {
    fn follow_masks(&mut self, generation: u64) -> Outcome {
        if generation < self.mask_generation {
            return Err(expired());
        }
        if generation != self.mask_generation {
            self.available.retain(|pick| !pick.has_named_selector());
            for (_, picks) in &mut self.reserved {
                if picks.iter().any(PreviewPickedElement::has_named_selector) {
                    // Keep the operation ID spent without retaining the expired names.
                    picks.clear();
                }
            }
            self.mask_generation = generation;
        }
        Ok(())
    }

    fn retain_draft(&mut self, draft: &[PreviewPickedElement]) {
        // Intersect occurrences. A draft can request a missing or duplicate chip,
        // but only a previously witnessed, unspent gesture can survive.
        let mut wanted: Vec<_> = draft.iter().collect();
        self.available.retain(|owned| {
            let Some(i) = wanted.iter().position(|&pick| pick == owned) else {
                return false;
            };
            wanted.swap_remove(i);
            true
        });
    }

    fn record(&mut self, element: PreviewPickedElement) {
        if self.available.len() == MAX_PICKED_ELEMENTS {
            self.available.pop_front();
        }
        self.available.push_back(element);
    }

    fn reserve(&mut self, operation_id: &str, picks: &[PreviewPickedElement]) -> Outcome {
        if let Some((_, original)) = self.reserved.iter().find(|(id, _)| id == operation_id) {
            return if !original.is_empty() && original == picks {
                Ok(())
            } else {
                Err(expired())
            };
        }

        // Match every occurrence before spending any. Two identical chips require two gestures.
        let mut matched = Vec::with_capacity(picks.len());
        for pick in picks {
            let position = self
                .available
                .iter()
                .enumerate()
                .find_map(|(i, element)| (element == pick && !matched.contains(&i)).then_some(i))
                .ok_or_else(expired)?;
            matched.push(position);
        }
        matched.sort_unstable();
        for i in matched.into_iter().rev() {
            self.available.remove(i);
        }
        if self.reserved.len() == MAX_RESERVED_SENDS {
            self.reserved.pop_front();
        }
        self.reserved
            .push_back((operation_id.to_owned(), picks.to_vec()));
        Ok(())
    }
}

#[derive(Debug)]
struct Draft {
    peer: ConnectionId,
    session: SessionId,
    lease: PreviewSessionLease,
    selections: Selections,
    _cleanup: AbortOnDropHandle<()>,
}

impl Draft {
    fn new(view: &View, state: Weak<Mutex<State>>) -> Self {
        let lease = view.session.lease.clone();
        let cleanup = tokio::spawn(async move {
            lease.revoked().await;
            if let Some(state) = state.upgrade() {
                state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .picks
                    .prune();
            }
        });
        Self {
            peer: view.key.0,
            session: view.session.id.clone(),
            lease: view.session.lease.clone(),
            selections: Selections::default(),
            _cleanup: AbortOnDropHandle::new(cleanup),
        }
    }

    fn belongs_to(&self, peer: ConnectionId, session: &SessionId) -> bool {
        self.peer == peer && self.session == *session
    }
}

/// Global bound: four desktop/session pairs, each with eight unspent gestures and
/// four retryable sends of at most eight elements. Dropping a draft stops its watcher.
#[derive(Debug, Default)]
pub(super) struct OwnerPicks(VecDeque<Draft>);

impl OwnerPicks {
    pub(super) fn forget(&mut self, peer: ConnectionId) {
        self.0.retain(|draft| draft.peer != peer);
    }

    fn prune(&mut self) {
        self.0.retain(|draft| draft.lease.is_current());
    }

    fn with_current(
        &mut self,
        peer: ConnectionId,
        session: &SessionId,
        apply: impl FnOnce(&mut Selections) -> Option<Outcome>,
    ) -> Result<PreviewSessionLease, RpcError> {
        let draft = self
            .0
            .iter_mut()
            .find(|d| d.belongs_to(peer, session))
            .ok_or_else(expired)?;
        draft
            .lease
            .if_current(|| apply(&mut draft.selections))
            .flatten()
            .ok_or_else(expired)??;
        Ok(draft.lease.clone())
    }

    fn record(
        &mut self,
        pending: Option<Draft>,
        peer: ConnectionId,
        session: &SessionId,
        element: &PreviewPickedElement,
        generation: u64,
    ) -> Outcome {
        if let Some(draft) = pending {
            if self.0.len() == MAX_DRAFTS {
                self.0.pop_front();
            }
            self.0.push_back(draft);
        }
        let draft = self
            .0
            .iter_mut()
            .find(|d| d.belongs_to(peer, session))
            .ok_or_else(stale)?;
        draft.selections.follow_masks(generation)?;
        draft.selections.record(element.clone());
        Ok(())
    }
}

impl BrowserViews {
    pub(super) fn update_native_picks(
        &self,
        ctx: &ConnectionContext,
        key: Key,
        change: NativePick<'_>,
        generation: u64,
    ) -> Outcome {
        let pid = ctx.desktop_pid().ok_or_else(stale)?;
        let mut state = self.state();
        if !state.ready || !state.is_current(key) || ctx.id() != key.0 {
            return Err(stale());
        }
        let view = state.current.clone().ok_or_else(stale)?;
        state.picks.prune();
        let pending = (matches!(change, NativePick::Picked(_))
            && !state
                .picks
                .0
                .iter()
                .any(|d| d.belongs_to(key.0, &view.session.id)))
        .then(|| Draft::new(&view, Arc::downgrade(&self.state)));
        view.session
            .lease
            .if_current(|| {
                ctx.if_registered_desktop(pid, || match change {
                    NativePick::Started(retained) => {
                        if let Some(draft) = state
                            .picks
                            .0
                            .iter_mut()
                            .find(|d| d.belongs_to(key.0, &view.session.id))
                        {
                            draft.selections.retain_draft(retained);
                        }
                        Ok(())
                    }
                    NativePick::Picked(element) => {
                        state
                            .picks
                            .record(pending, key.0, &view.session.id, element, generation)
                    }
                })
            })
            .flatten()
            .ok_or_else(stale)?
    }

    /// Reserve the supplied occurrences for an explicit owner send. On a retry, the caller
    /// first checks for an already persisted identical operation in this session. A temporary
    /// store failure can repeat this reservation with the same operation ID. Expired drafts
    /// stay editable: the owner can remove or pick stale chips again before sending.
    pub(crate) fn verify_send_picks(
        &self,
        ctx: &ConnectionContext,
        session: &SessionId,
        operation_id: &str,
        picks: &[PreviewPickedElement],
        masking: &crate::secrets::Masking,
    ) -> Result<PickedSend, RpcError> {
        let pid = ctx
            .desktop_pid()
            .filter(|_| ctx.role().is_owner() && !ctx.is_closed())
            .ok_or_else(|| navak_ipc::roles::forbidden("sessions.send_picked"))?;
        if picks.is_empty()
            || picks.len() > MAX_PICKED_ELEMENTS
            || !crate::handler::is_client_message_id(operation_id)
        {
            return Err(RpcError::bad_request(
                "invalid selected elements or client message id",
            ));
        }
        let generation = masking.known().generation();
        let lease = {
            let mut state = self.state();
            if state.stopped {
                return Err(expired());
            }
            state.picks.with_current(ctx.id(), session, |selections| {
                ctx.if_registered_desktop(pid, || {
                    selections.follow_masks(generation)?;
                    selections.reserve(operation_id, picks)
                })
            })?
        };
        let desktop = ctx.clone();
        let named = picks.iter().any(PreviewPickedElement::has_named_selector);
        let masking = masking.clone();
        Ok(PickedSend::new(
            session.clone(),
            operation_id.to_owned(),
            picks.to_vec(),
            lease,
            move |write| {
                let write = if named {
                    write.with_pick_revision(&masking.pick_revision(generation))?
                } else {
                    write
                };
                desktop
                    .if_registered_desktop(pid, || {
                        if named {
                            masking
                                .known()
                                .at_generation(generation, |_| write.commit())
                                .ok_or(navak_store::Error::PickedSendExpired)?
                        } else {
                            write.commit()
                        }
                    })
                    .ok_or(navak_store::Error::PickedSendExpired)?
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fixture, view};
    use super::*;

    fn element(tag: &str) -> PreviewPickedElement {
        serde_json::from_value(serde_json::json!({"tag":tag, "selector":":root"})).unwrap()
    }

    #[test]
    fn an_old_desktop_can_only_reserve_its_displayed_selection_including_on_retry() {
        use navak_ipc::PreviewPickReply;
        let mut grants = Selections::default();
        let req = serde_json::from_value(
            serde_json::json!({"view_id":1,"tab":2,"ticket":3,"action":"read"}),
        )
        .unwrap();
        let snapshot = serde_json::json!({"tag":"main","selector":":root","inner":"<p>…"});
        let reply = serde_json::from_value(
            serde_json::json!({"state":"picked","tab":2,"ticket":3,"element":snapshot}),
        )
        .unwrap();
        let PreviewPickReply::Picked {
            element: legacy, ..
        } = accept_reply(&req, reply, 61, |pick| {
            let NativePick::Picked(pick) = pick else {
                panic!("expected a native selection")
            };
            grants.record(pick.clone());
            Ok(())
        })
        .unwrap()
        else {
            panic!("expected the desktop selection")
        };
        assert!(legacy.inner().is_none());
        let rich: PreviewPickedElement = serde_json::from_value(snapshot).unwrap();
        assert!(grants.reserve("send", std::slice::from_ref(&rich)).is_err());
        grants
            .reserve("send", std::slice::from_ref(&legacy))
            .unwrap();
        assert!(grants.reserve("send", &[rich]).is_err());
        grants.reserve("send", &[legacy]).unwrap();
    }

    #[test]
    fn new_masks_expire_unspent_and_reserved_names_even_after_a_temporary_mask_retires() {
        let known = navak_redact::SharedKnown::new();
        let mut selections = Selections::default();
        let named: PreviewPickedElement = serde_json::from_value(serde_json::json!({
            "tag":"main","selector":":root","details":{
                "selector":r"#fixture\3a name","html":"<main></main>","html_truncated":false,"computed":null
            }
        })).unwrap();
        let structural = element("main");
        selections.follow_masks(known.generation()).unwrap();
        selections.record(named.clone());
        selections.record(named.clone());
        selections.record(structural.clone());
        selections
            .reserve("pending", std::slice::from_ref(&named))
            .unwrap();
        let temporary = known.scope("fixture:name").unwrap();
        drop(temporary);
        selections.follow_masks(known.generation()).unwrap();
        assert!(
            selections
                .reserve("pending", std::slice::from_ref(&named))
                .is_err()
        );
        assert!(
            selections
                .reserve("new", std::slice::from_ref(&named))
                .is_err()
        );
        assert!(
            selections
                .reserve("pending", std::slice::from_ref(&structural))
                .is_err()
        );
        selections.reserve("legacy", &[structural]).unwrap();
        selections.record(named.clone());
        selections.reserve("fresh", &[named]).unwrap();
    }

    #[test]
    fn a_new_document_at_the_same_selector_cannot_replace_the_delivered_gesture() {
        let mut picks = Selections::default();
        let picked = |inner: &str| -> PreviewPickedElement {
            serde_json::from_value(serde_json::json!({
                "tag":"section","selector":":root","inner":inner
            }))
            .unwrap()
        };
        let a = picked("<span>…");
        picks.record(a.clone());
        assert!(picks.reserve("other", &[picked("")]).is_err());
        picks.reserve("selected", &[a]).unwrap();
    }

    #[test]
    fn replacing_the_second_of_eight_chips_keeps_the_first_gesture() {
        let mut picks = Selections::default();
        let mut draft: Vec<_> = ["a", "nav", "p", "main", "span", "button", "ul", "li"]
            .map(element)
            .into();
        for chip in &draft {
            picks.record(chip.clone());
        }
        let removed = draft.remove(1);
        picks.retain_draft(&draft);
        let replacement = element("article");
        picks.record(replacement.clone());
        draft.push(replacement);
        assert_eq!(picks.available.len(), MAX_PICKED_ELEMENTS);
        picks.reserve("visible", &draft).unwrap();
        assert!(picks.reserve("removed", &[removed]).is_err());
    }

    #[test]
    fn reconciliation_only_keeps_existing_occurrences_and_leaves_send_retries_alone() {
        let mut picks = Selections::default();
        let a = element("a");
        let b = element("button");
        let missing = element("main");
        for chip in [&a, &a, &a, &b] {
            picks.record(chip.clone());
        }
        picks.reserve("sent", std::slice::from_ref(&b)).unwrap();
        picks.retain_draft(&[a.clone(), a.clone(), b.clone(), missing.clone()]);
        assert!(picks.reserve("forged", &[missing]).is_err());
        assert!(picks.reserve("spent", std::slice::from_ref(&b)).is_err());
        assert!(
            picks
                .reserve("extra", &[a.clone(), a.clone(), a.clone()])
                .is_err()
        );
        picks.reserve("sent", &[b]).unwrap();
        let pair = [a.clone(), a.clone()];
        picks.reserve("remaining", &pair).unwrap();
        picks.record(a);
        picks.retain_draft(&pair);
        assert!(picks.reserve("duplicate", &pair).is_err());
    }

    #[test]
    fn two_occurrences_cost_two_clicks_and_a_storage_retry_reuses_its_reservation() {
        let mut picks = Selections::default();
        let a = element("button");
        let b = element("nav");
        picks.record(a.clone());
        let both = [a.clone(), a.clone()];
        assert!(picks.reserve("first", &both).is_err());
        picks.record(a);
        picks.record(b.clone());
        picks.reserve("first", &both).unwrap();
        picks.reserve("first", &both).unwrap();
        assert!(picks.reserve("first", std::slice::from_ref(&b)).is_err());
        assert!(picks.reserve("other", &both).is_err());
        picks.reserve("other", &[b]).unwrap();
    }

    #[tokio::test]
    async fn a_closed_panel_keeps_its_pick_only_for_its_live_session_and_connection() {
        use navak_core::model::{AgentKind, NewSession, SessionClass};
        let (store, manager) = fixture().await;
        let id = store
            .call(|db| {
                Ok(db
                    .create_session(&NewSession {
                        agent: AgentKind::Codex,
                        cwd: "/fixture".into(),
                        title: None,
                        class: SessionClass::Interactive,
                        model: None,
                        effort: None,
                        permission_mode: None,
                        mcp_profile: None,
                        provider: None,
                    })?
                    .id)
            })
            .await
            .unwrap();
        let views = BrowserViews::new(Default::default());
        let mut active = view(&manager, 1, 1);
        Arc::get_mut(&mut active).unwrap().session =
            super::super::ViewSession::new(&manager, id).unwrap();
        let id = &active.session.id;
        let peer = active.key.0;
        let pick = element("main");
        {
            let mut state = views.state();
            state.reserve(active.clone()).unwrap();
            state.ready = true;
            let draft = Draft::new(&active, Arc::downgrade(&views.state));
            state.picks.record(Some(draft), peer, id, &pick, 0).unwrap();
            state.close(active.key);
            for (wrong_peer, wrong_id) in [
                (ConnectionId(2), id.clone()),
                (peer, SessionId("other".into())),
            ] {
                assert!(
                    state
                        .picks
                        .with_current(wrong_peer, &wrong_id, |_| panic!("wrong draft"))
                        .is_err()
                );
            }
            state
                .picks
                .with_current(peer, id, |s| {
                    Some(s.reserve("op", std::slice::from_ref(&pick)))
                })
                .unwrap();
            assert!(state.picks.with_current(peer, id, |_| None).is_err());
        }

        manager.delete(id).await.unwrap();
        let _reopened = super::super::ViewSession::new(&manager, id.clone()).unwrap();
        assert!(
            views
                .state()
                .picks
                .with_current(peer, id, |_| panic!("retired draft"))
                .is_err()
        );
    }
}

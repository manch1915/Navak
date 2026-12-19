//! Owner-scoped live subscriptions. A new link starts at the current event cursors.

use super::Filter;
use crate::secrets::Masking;
use navak_core::event::{AgentEvent, ToolKind, TurnOutcome};
use navak_core::model::{SessionId, SessionState};
use navak_core::outbox::{OutboxState, OutboxStep};
use navak_ipc::Event;
use navak_sessions::ManagerEvent;
use navak_store::Store;
use navak_telegram::{AccessStatus, Notification, Owner, Risk, ServiceHandle, TextFilter};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::task::JoinHandle;

#[derive(Clone, Default)]
pub(crate) struct Notices {
    link: Arc<Mutex<Option<Link>>>,
    pub(super) outbox: Option<crate::outbox::Outbox>,
    pub(super) branches: super::Branches,
}
struct Link {
    events: broadcast::Sender<ItemEvent>,
    listener: JoinHandle<()>,
}

#[derive(Clone)]
enum ItemEvent {
    Added,
    Changed(String, u32),
}

impl Notices {
    pub(crate) fn with_branches(mut self, branches: super::Branches) -> Self {
        self.branches = branches;
        self
    }
    pub(crate) fn with_outbox(mut self, outbox: crate::outbox::Outbox) -> Self {
        self.outbox = Some(outbox);
        self
    }

    /// Called after commit. Changes also carry a revision for invalidating unlogged repins.
    pub(crate) fn outbox_event(&self, event: &Event) {
        let event = match event {
            Event::OutboxAdded { .. } => ItemEvent::Added,
            Event::OutboxChanged { entry } => ItemEvent::Changed(entry.id.clone(), entry.revision),
            _ => return,
        };
        if let Some(link) = self.link.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            let _ = link.events.send(event);
        }
    }

    pub(super) fn attach(
        &self,
        handle: &ServiceHandle,
        subscribe: impl FnOnce() -> broadcast::Receiver<ManagerEvent>,
        store: &Store,
        masking: &Masking,
    ) {
        let sessions = subscribe();
        let mut link = self.link.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(previous) = link.take() {
            previous.listener.abort();
        }
        if let AccessStatus::Linked(owner) = handle.status() {
            // Publication takes this same lock after the write commits. Everything after
            // the snapshot therefore has both a journal record and a wake for this link.
            let start = store.call_blocking(|db| db.outbox_log_cursor());
            let (events, rx) = broadcast::channel(64);
            let handle = handle.clone();
            let store = store.clone();
            let filter = Filter(masking.clone());
            let branches = self.branches.clone();
            *link = Some(Link {
                events,
                listener: tokio::spawn(async move {
                    let sessions = follow_sessions(owner, &handle, &store, &filter, sessions);
                    let Ok(start) = start else {
                        tracing::warn!("telegram: could not start outbox subscription");
                        return sessions.await;
                    };
                    tokio::select! {
                        () = sessions => {}
                        () = follow_outbox(owner, &handle, &store, &filter, rx, start, &branches) => {}
                    }
                }),
            });
        }
    }

    pub(super) fn detach(&self) {
        if let Some(link) = self.link.lock().unwrap_or_else(|p| p.into_inner()).take() {
            link.listener.abort();
        }
    }
}

async fn follow_sessions(
    owner: Owner,
    handle: &ServiceHandle,
    store: &Store,
    filter: &Filter,
    mut sessions: broadcast::Receiver<ManagerEvent>,
) {
    loop {
        let next = match sessions.recv().await {
            Ok(ManagerEvent::RequestClosed {
                request_id, reason, ..
            }) => {
                if reason == navak_core::request::RequestClosed::Answered {
                    handle.session_request_answered(request_id.0).await;
                } else {
                    handle.close_session_requests(Some(request_id.0)).await;
                }
                continue;
            }
            Ok(event) => session_notice(event, filter),
            Err(RecvError::Lagged(count)) => {
                tracing::warn!(count, "telegram: missed session notifications");
                handle.close_session_requests(None).await;
                continue;
            }
            Err(RecvError::Closed) => break,
        };
        if let Some(mut notice) = next {
            let id = SessionId(notice.session_id().to_owned());
            let Ok(title) = store
                .call(move |db| db.session(&id).map(|row| row.title))
                .await
            else {
                continue;
            };
            // Mask the entire title before short_name derives its last path component.
            let title = filter.0.mask(&title);
            match &mut notice {
                Notification::TurnStatus { session, .. }
                | Notification::TurnFinished { session, .. }
                | Notification::SessionError { session, .. }
                | Notification::AgentQuestion { session, .. }
                | Notification::PermissionRequest { session, .. }
                | Notification::NewOutbox { session, .. }
                | Notification::OwnerBranchPush { session, .. } => *session = title,
            }
            if !handle.notify_owner_wait(owner, notice).await {
                break;
            }
        }
    }
}

struct OutboxFeed<'a> {
    owner: Owner,
    handle: &'a ServiceHandle,
    store: &'a Store,
    filter: &'a Filter,
    branches: &'a super::Branches,
    linked_after: i64,
    cursor: i64,
    // Only outstanding keyboards for this link. A repin may advance a revision
    // without appending a journal step, so those need checking after a lost wake.
    shown: HashMap<String, u32>,
}

async fn follow_outbox(
    owner: Owner,
    handle: &ServiceHandle,
    store: &Store,
    filter: &Filter,
    mut events: broadcast::Receiver<ItemEvent>,
    start: i64,
    branches: &super::Branches,
) {
    let mut feed = OutboxFeed {
        owner,
        handle,
        store,
        filter,
        branches,
        linked_after: start,
        cursor: start,
        shown: HashMap::new(),
    };
    loop {
        let event = events.recv().await;
        if matches!(event, Err(RecvError::Closed)) {
            return;
        }
        loop {
            if !matches!(handle.status(), AccessStatus::Linked(current) if current == owner) {
                return;
            }
            match feed.catch_up(&event).await {
                Ok(true) => break,
                Ok(false) | Err(navak_store::Error::Closed) => return,
                Err(error) => {
                    tracing::warn!(%error, "telegram: could not read outbox journal");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        }
    }
}

impl OutboxFeed<'_> {
    async fn retire(&mut self, id: &str) {
        if let Some(revision) = self.shown.remove(id) {
            self.handle
                .close_outbox_prompts(Some((id.to_owned(), revision)))
                .await;
        }
    }

    async fn catch_up(
        &mut self,
        event: &Result<ItemEvent, RecvError>,
    ) -> navak_store::Result<bool> {
        match event {
            Ok(ItemEvent::Changed(id, revision))
                if self.shown.get(id).is_some_and(|old| old < revision) =>
            {
                self.retire(id).await;
            }
            Err(RecvError::Lagged(_)) => {
                let mut stale = Vec::new();
                for (id, shown) in &self.shown {
                    let key = id.clone();
                    let current = self
                        .store
                        .call(move |db| db.pending_outbox_notice_version(&key))
                        .await?;
                    if current.is_none_or(|(_, revision)| revision != *shown) {
                        stale.push(id.clone());
                    }
                }
                for id in stale {
                    self.retire(&id).await;
                }
            }
            _ => {}
        }
        let through = self.store.call(|db| db.outbox_log_cursor()).await?;
        let start = self.linked_after;
        while self.cursor < through {
            let after = self.cursor;
            let page = self
                .store
                .call(move |db| db.outbox_notice_steps(start, after, through))
                .await?;
            if page.is_empty() {
                self.cursor = through;
                break;
            }
            for (sequence, id, step) in page {
                self.retire(&id).await;
                if matches!(step, OutboxStep::Create | OutboxStep::Edit) {
                    let Some(slot) = self.handle.reserve_notice(self.owner).await else {
                        return Ok(false);
                    };
                    if let Some((revision, notice)) = outbox_notice(
                        self.store,
                        self.owner,
                        id.clone(),
                        sequence,
                        self.filter,
                        self.branches,
                    )
                    .await?
                    {
                        if !slot.send(notice) {
                            return Ok(false);
                        }
                        self.shown.insert(id, revision);
                    }
                }
                self.cursor = sequence;
            }
        }
        Ok(true)
    }
}

fn excerpt(filter: &dyn TextFilter, text: &str) -> String {
    navak_telegram::excerpt(
        filter,
        text,
        navak_telegram::SUMMARY_WORDS,
        navak_telegram::SUMMARY_CHARS,
    )
}

fn session_notice(event: ManagerEvent, filter: &Filter) -> Option<Notification> {
    let session = String::new();
    Some(match event {
        ManagerEvent::Agent {
            session_id,
            event: AgentEvent::TurnCompleted(summary),
        } if summary.outcome != TurnOutcome::Interrupted => Notification::TurnFinished {
            session_id: session_id.0,
            session,
            ok: summary.outcome == TurnOutcome::Completed,
            reply: summary
                .result
                .as_deref()
                .or(summary.terminal_reason.as_deref())
                .map(|s| excerpt(filter, s)),
        },
        ManagerEvent::StateChanged {
            session_id,
            state: SessionState::Failed,
            last_error,
        } => Notification::SessionError {
            session_id: session_id.0,
            session,
            error: last_error
                .as_deref()
                .map(|s| excerpt(filter, s))
                .unwrap_or_default(),
        },
        ManagerEvent::RequestOpened(request) => return super::requests::notice(*request, filter),
        ManagerEvent::Agent {
            session_id,
            event: AgentEvent::Status { status },
        } if matches!(status.as_str(), "requesting" | "thinking" | "compacting") => {
            Notification::TurnStatus {
                session_id: session_id.0,
                session,
                status,
            }
        }
        ManagerEvent::Agent {
            session_id,
            event:
                AgentEvent::ToolCallStarted {
                    tool_kind: Some(kind),
                    parent_tool_use_id: None,
                    ..
                },
        } => {
            let status = match kind {
                ToolKind::Read => "Read",
                ToolKind::Edit => "Edit",
                ToolKind::Shell => "Shell",
                ToolKind::Search => "Search",
                ToolKind::Mcp => "MCP",
                ToolKind::Plan => "Plan",
                ToolKind::Web => "Web",
                ToolKind::Other => "Tool",
            };
            Notification::TurnStatus {
                session_id: session_id.0,
                session,
                status: status.into(),
            }
        }
        _ => return None,
    })
}

async fn outbox_notice(
    store: &Store,
    owner: Owner,
    id: String,
    sequence: i64,
    filter: &Filter,
    branches: &super::Branches,
) -> navak_store::Result<Option<(u32, Notification)>> {
    let snapshot = store
        .call(move |db| {
            let entry = db.outbox_entry(&id)?;
            if navak_store::is_preview_permission(&entry.class)
                || entry.state != OutboxState::Pending
                || db.pending_outbox_notice_version(&id)? != Some((sequence, entry.revision))
            {
                return Ok(None);
            }
            // A held command or MCP arguments can fit inside a short excerpt. Their class
            // and recipient suffice; only the replies subsystem enqueues reply: message keys.
            let is_reply = entry.class == crate::replies::REPLY_CLASS
                && entry.idempotency_key.starts_with("reply:")
                && entry.mcp.is_none()
                && db.outbox_shell(&id)?.is_none();
            let title = match db.session(&entry.session_id) {
                Ok(session) => session.title,
                Err(navak_store::Error::SessionNotFound(_)) => return Ok(None),
                Err(error) => return Err(error),
            };
            let risk = if db.telegram_owner_reply(owner.user_id, &id, entry.revision)? {
                Risk::Low
            } else {
                Risk::High
            };
            let push = if entry.class == navak_outbox::Class::GitPush.name() && entry.mcp.is_none()
            {
                db.outbox_push_pin(&id)?
                    .zip(db.telegram_owner_link(owner.user_id)?)
            } else {
                None
            };
            Ok(Some((
                entry.id,
                entry.revision,
                risk,
                entry.session_id,
                title,
                entry.class,
                entry.recipient,
                is_reply.then_some(entry.text),
                push,
            )))
        })
        .await?;
    let Some((outbox_id, revision, risk, session_id, title, class, recipient, text, push)) =
        snapshot
    else {
        return Ok(None);
    };
    if let Some((pin, link)) = push
        && let Some(target) = branches
            .for_card(store, link, &outbox_id, revision, pin)
            .await?
    {
        return Ok(Some((
            revision,
            Notification::OwnerBranchPush {
                outbox_id,
                revision,
                session_id: session_id.0,
                session: filter.0.mask(&title),
                repository: target.repository,
                branch: target.branch,
                commit: target.commit,
            },
        )));
    }
    Ok(Some((
        revision,
        Notification::NewOutbox {
            outbox_id,
            revision,
            risk,
            session_id: session_id.0,
            session: filter.0.mask(&title),
            class: excerpt(filter, &class),
            recipient: excerpt(filter, &recipient),
            text: text
                .as_deref()
                .map(|s| excerpt(filter, s))
                .unwrap_or_default(),
        },
    )))
}

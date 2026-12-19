//! The message queue of the stand-in engine (`--queue 1`): messages sent
//! while a turn runs wait in a queue the window can read, edit, reorder,
//! cancel and steer; `sessions.interrupt` stops the turn and pauses the
//! queue, `queue.resume` goes on. A turn never ends by itself: the check
//! decides when it stops. Each change prints a `QUEUE op=` line (ids and
//! counts, never the text) and returns the events the real engine would
//! publish, which the caller publishes.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use navak_core::model::{
    DeliveryMode, InterruptState, QueueItem, QueueItemId, QueueStatus, SessionId,
};
use navak_ipc::{ErrorCode, Event, RpcError, SessionRuntime};

/// Messages `--queue-seed` puts behind the running turn.
pub(crate) const SEED_TEXTS: [&str; 4] = [
    "После тестов обнови CHANGELOG одной строкой",
    "И открой черновик PR в ветку main",
    "Потом проверь, что сборка под Windows проходит без предупреждений",
    "Напиши итог в docs/STATUS.md",
];

/// What a change did besides its answer.
#[derive(Debug, Default)]
pub(crate) struct Effects {
    /// Events to publish, in order.
    pub(crate) events: Vec<Event>,
    /// The session's turn started (`true`) or ended.
    pub(crate) turn: Option<(SessionId, bool)>,
    /// Messages the agent took, for the feed.
    pub(crate) echo: Vec<(SessionId, String)>,
}

#[derive(Debug, Default)]
struct SessionQueue {
    items: Vec<QueueItem>,
    paused: bool,
    turn: bool,
}

/// Every session's queue.
#[derive(Debug, Default)]
pub(crate) struct Queues {
    inner: Mutex<(HashMap<SessionId, SessionQueue>, i64)>,
}

fn conflict(what: &str) -> RpcError {
    RpcError::new(ErrorCode::Conflict, what.to_owned())
}

fn now() -> i64 {
    super::now_ms()
}

impl SessionQueue {
    fn queued_ids(&self) -> Vec<QueueItemId> {
        let mut queued: Vec<&QueueItem> = self
            .items
            .iter()
            .filter(|item| item.status == QueueStatus::Queued)
            .collect();
        queued.sort_by_key(|item| (item.position, item.id.0));
        queued.iter().map(|item| item.id).collect()
    }

    fn write_positions(&mut self, order: &[QueueItemId]) {
        for (position, id) in order.iter().enumerate() {
            if let Some(item) = self.items.iter_mut().find(|item| item.id == *id) {
                item.position = position as i64;
            }
        }
    }

    /// Starts the next waiting message as a turn, if any and not paused.
    fn deliver_next(&mut self, session: &SessionId, effects: &mut Effects) {
        if self.turn || self.paused {
            return;
        }
        let Some(next) = self.queued_ids().first().copied() else {
            return;
        };
        if let Some(item) = self.items.iter_mut().find(|item| item.id == next) {
            item.status = QueueStatus::Sending;
            item.delivered_at = Some(now());
            item.taken_at = Some(now());
            effects.echo.push((session.clone(), item.text.clone()));
            println!("QUEUE op=deliver item={} session={}", item.id.0, session.0);
        }
        self.turn = true;
        effects.turn = Some((session.clone(), true));
    }

    fn runtime(&self, session: &SessionId) -> Event {
        Event::SessionRuntime {
            session_id: session.clone(),
            queue_paused: self.paused,
            waiting_for_slot: false,
            limit_paused: false,
            outbox_unguarded: false,
            limit_hold: None,
        }
    }
}

impl Queues {
    fn with<T>(&self, f: impl FnOnce(&mut HashMap<SessionId, SessionQueue>, &mut i64) -> T) -> T {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let (map, next) = &mut *inner;
        f(map, next)
    }

    /// `sessions.send`.
    pub(crate) fn send(
        &self,
        session: &SessionId,
        text: String,
        delivery: DeliveryMode,
    ) -> Result<(QueueItem, Effects), RpcError> {
        if delivery.is_steer() && text.trim_start().starts_with('/') {
            return Err(RpcError::bad_request("a command cannot be steered"));
        }
        self.with(|map, next| {
            *next += 1;
            let queue = map.entry(session.clone()).or_default();
            let mut effects = Effects::default();
            let steer_now = queue.turn && delivery.is_steer();
            let item = QueueItem {
                id: QueueItemId(*next),
                session_id: session.clone(),
                position: queue.queued_ids().len() as i64,
                text,
                status: if steer_now {
                    QueueStatus::Sending
                } else {
                    QueueStatus::Queued
                },
                created_at: now(),
                attachments: Vec::new(),
                delivery,
                delivered_at: steer_now.then(now),
                taken_at: None,
            };
            queue.items.push(item.clone());
            println!(
                "QUEUE op=send item={} delivery={delivery:?} turn={}",
                item.id.0, queue.turn
            );
            // A send lifts the pause, as the engine's does.
            if std::mem::take(&mut queue.paused) {
                effects.events.push(queue.runtime(session));
            }
            queue.deliver_next(session, &mut effects);
            effects.events.push(Event::QueueChanged {
                transition: None,
                session_id: session.clone(),
            });
            let answer = queue
                .items
                .iter()
                .find(|i| i.id == item.id)
                .cloned()
                .unwrap_or(item);
            Ok((answer, effects))
        })
    }

    /// A turn running in `session` with `texts` waiting behind it, as if
    /// they were sent during the turn (`--queue-seed`, for pictures).
    pub(crate) fn seed(&self, session: &SessionId, texts: &[&str]) {
        self.with(|map, next| {
            let queue = map.entry(session.clone()).or_default();
            queue.turn = true;
            for text in texts {
                *next += 1;
                let position = queue.queued_ids().len() as i64;
                queue.items.push(QueueItem {
                    id: QueueItemId(*next),
                    session_id: session.clone(),
                    position,
                    text: (*text).to_owned(),
                    status: QueueStatus::Queued,
                    created_at: now(),
                    attachments: Vec::new(),
                    delivery: DeliveryMode::AfterTurn,
                    delivered_at: None,
                    taken_at: None,
                });
            }
            println!("QUEUE op=seed session={} items={}", session.0, texts.len());
        });
    }

    /// `queue.list` and `sessions.runtime`.
    pub(crate) fn list(&self, session: &SessionId) -> (Vec<QueueItem>, SessionRuntime) {
        self.with(|map, _| {
            let queue = map.entry(session.clone()).or_default();
            let mut items = queue.items.clone();
            items
                .sort_by_key(|item| (item.status == QueueStatus::Queued, item.position, item.id.0));
            let runtime = SessionRuntime {
                session_id: session.clone(),
                queue_paused: queue.paused,
                waiting_for_slot: false,
                outbox_unguarded: false,
                limit_paused: false,
                limit_hold: None,
            };
            (items, runtime)
        })
    }

    /// Runs `change` on a waiting item; anything else is `conflict`.
    fn on_item(
        &self,
        id: QueueItemId,
        op: &str,
        change: impl FnOnce(&mut SessionQueue, &SessionId, &mut Effects) -> Result<(), RpcError>,
    ) -> Result<(QueueItem, Effects), RpcError> {
        self.with(|map, _| {
            let (session, queue) = map
                .iter_mut()
                .find(|(_, queue)| queue.items.iter().any(|item| item.id == id))
                .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("no item {}", id.0)))?;
            let waiting = queue
                .items
                .iter()
                .any(|item| item.id == id && item.status == QueueStatus::Queued);
            if !waiting {
                println!("QUEUE op={op} item={} refused=conflict", id.0);
                return Err(conflict("the message is no longer waiting"));
            }
            let mut effects = Effects::default();
            change(queue, session, &mut effects)?;
            effects.events.push(Event::QueueChanged {
                transition: None,
                session_id: session.clone(),
            });
            let item = queue
                .items
                .iter()
                .find(|item| item.id == id)
                .cloned()
                .ok_or_else(|| conflict("gone"))?;
            println!(
                "QUEUE op={op} item={} status={:?} delivery={:?} position={} chars={}",
                id.0,
                item.status,
                item.delivery,
                item.position,
                item.text.chars().count()
            );
            Ok((item, effects))
        })
    }

    /// `queue.edit`.
    pub(crate) fn edit(
        &self,
        id: QueueItemId,
        text: String,
    ) -> Result<(QueueItem, Effects), RpcError> {
        self.on_item(id, "edit", |queue, _, _| {
            if let Some(item) = queue.items.iter_mut().find(|item| item.id == id) {
                item.text = text;
            }
            Ok(())
        })
    }

    /// `queue.move`.
    pub(crate) fn move_to(
        &self,
        id: QueueItemId,
        position: i64,
    ) -> Result<(QueueItem, Effects), RpcError> {
        self.on_item(id, "move", |queue, _, _| {
            let mut order = queue.queued_ids();
            order.retain(|other| *other != id);
            let at = usize::try_from(position.max(0))
                .unwrap_or(0)
                .min(order.len());
            order.insert(at, id);
            queue.write_positions(&order);
            Ok(())
        })
    }

    /// `queue.cancel`.
    pub(crate) fn cancel(&self, id: QueueItemId) -> Result<(QueueItem, Effects), RpcError> {
        self.on_item(id, "cancel", |queue, _, _| {
            if let Some(item) = queue.items.iter_mut().find(|item| item.id == id) {
                item.status = QueueStatus::Cancelled;
            }
            let order = queue.queued_ids();
            queue.write_positions(&order);
            Ok(())
        })
    }

    /// `queue.steer`.
    pub(crate) fn steer(&self, id: QueueItemId) -> Result<(QueueItem, Effects), RpcError> {
        self.on_item(id, "steer", |queue, session, effects| {
            let item = queue
                .items
                .iter_mut()
                .find(|item| item.id == id)
                .ok_or_else(|| conflict("gone"))?;
            if item.text.trim_start().starts_with('/') {
                return Err(RpcError::bad_request("a command cannot be steered"));
            }
            item.delivery = DeliveryMode::Steer;
            if queue.turn {
                item.status = QueueStatus::Sending;
                item.delivered_at = Some(now());
                let order = queue.queued_ids();
                queue.write_positions(&order);
            } else {
                let mut order = queue.queued_ids();
                order.retain(|other| *other != id);
                order.insert(0, id);
                queue.write_positions(&order);
                if std::mem::take(&mut queue.paused) {
                    effects.events.push(queue.runtime(session));
                }
                queue.deliver_next(session, effects);
            }
            Ok(())
        })
    }

    /// `queue.resume`.
    pub(crate) fn resume(&self, session: &SessionId) -> Effects {
        self.with(|map, _| {
            let queue = map.entry(session.clone()).or_default();
            let mut effects = Effects::default();
            queue.paused = false;
            println!("QUEUE op=resume session={}", session.0);
            effects.events.push(queue.runtime(session));
            queue.deliver_next(session, &mut effects);
            effects.events.push(Event::QueueChanged {
                transition: None,
                session_id: session.clone(),
            });
            effects
        })
    }

    /// `sessions.interrupt`: the turn and what was written into it stop.
    pub(crate) fn interrupt(&self, session: &SessionId, resume_queue: bool) -> Effects {
        self.with(|map, _| {
            let queue = map.entry(session.clone()).or_default();
            let mut effects = Effects::default();
            if !queue.turn {
                println!("QUEUE op=interrupt session={} turn=false", session.0);
                return effects;
            }
            let mut stopped = 0;
            for item in &mut queue.items {
                if item.status == QueueStatus::Sending {
                    item.status = QueueStatus::Interrupted;
                    stopped += 1;
                }
            }
            queue.turn = false;
            queue.paused = !resume_queue;
            println!(
                "QUEUE op=interrupt session={} stopped={stopped} paused={}",
                session.0, queue.paused
            );
            effects.turn = Some((session.clone(), false));
            for state in [InterruptState::Requested, InterruptState::Confirmed] {
                effects.events.push(Event::SessionInterrupt {
                    session_id: session.clone(),
                    state,
                });
            }
            effects.events.push(queue.runtime(session));
            queue.deliver_next(session, &mut effects);
            effects.events.push(Event::QueueChanged {
                transition: None,
                session_id: session.clone(),
            });
            effects
        })
    }
}

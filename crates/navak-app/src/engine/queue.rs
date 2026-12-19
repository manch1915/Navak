//! The message queue of the session the window shows: reading it and the
//! changes the user asks for. Plain data and the calls; the bridge runs them
//! in [`super::link`] in the order they came, like the panel's actions.
//!
//! A change answers with nothing: the engine follows it with
//! `queue.changed`, and the window reads the queue again. So the window
//! never draws a guess of what the engine did.

use navak_core::model::{QueueItem, QueueItemId, QueueStatus, SessionId};
use navak_ipc::{Client, ClientError, SessionRuntime};

use super::actions::{ActionError, RequestId};

/// What to do with the queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueOp {
    /// `queue.list` and `sessions.runtime`: the cards and the pause.
    Read,
    /// `queue.edit`: new text for a waiting message.
    Edit(QueueItemId, String),
    /// `queue.move`: a waiting message to this place among the waiting ones.
    Move(QueueItemId, i64),
    /// `queue.cancel`: a waiting message leaves the queue.
    Cancel(QueueItemId),
    /// `queue.steer`: a waiting message goes into the running turn.
    Steer(QueueItemId),
    /// `queue.resume`: the paused queue goes on.
    Resume,
    /// `sessions.interrupt`: stop the running turn; the queue pauses unless
    /// `resume_queue`.
    Interrupt {
        /// Whether the queue goes on after the stopped turn.
        resume_queue: bool,
    },
}

impl QueueOp {
    /// The engine method the operation calls first.
    pub fn method(&self) -> &'static str {
        match self {
            Self::Read => "queue.list",
            Self::Edit(..) => "queue.edit",
            Self::Move(..) => "queue.move",
            Self::Cancel(_) => "queue.cancel",
            Self::Steer(_) => "queue.steer",
            Self::Resume => "queue.resume",
            Self::Interrupt { .. } => "sessions.interrupt",
        }
    }
}

/// One operation for the bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueRequest {
    /// Matches the answer to the request.
    pub request: RequestId,
    /// The session whose queue it is.
    pub session: SessionId,
    /// What to do.
    pub op: QueueOp,
}

/// What a read brought.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueSnapshot {
    /// Messages still to be delivered, or delivered into a turn and not yet
    /// taken by the agent, in the engine's order. Finished ones are left
    /// out on the bridge, so the window keeps none of a long history.
    pub items: Vec<QueueItem>,
    /// Whether the queue waits for `queue.resume` (or the next send).
    pub paused: bool,
    /// Whether the session waits for a free process slot.
    pub waiting_for_slot: bool,
    /// Whether the queue waits for the agent's subscription limit (1.26).
    pub limit_paused: bool,
    /// While `limit_paused`: whose limit and until when (1.28); none from an
    /// older engine.
    pub limit_hold: Option<navak_ipc::LimitHold>,
}

/// The answer to a [`QueueRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueReply {
    /// A read.
    Snapshot(QueueSnapshot),
    /// A change the engine made.
    Done,
}

/// Whether the window shows `item` at all.
pub(crate) fn is_open(item: &QueueItem) -> bool {
    match item.status {
        QueueStatus::Queued => true,
        // Written into the running turn and not yet read by the agent.
        QueueStatus::Sending => item.delivery.is_steer() && item.taken_at.is_none(),
        QueueStatus::Done | QueueStatus::Interrupted | QueueStatus::Cancelled => false,
    }
}

/// Runs one operation on `client`.
pub(super) async fn perform(
    client: &Client,
    request: &QueueRequest,
) -> Result<QueueReply, ClientError> {
    let session = request.session.clone();
    match &request.op {
        QueueOp::Read => {
            let items = read_open(client, &session).await?;
            let runtime = client
                .session_runtime(session)
                .await
                .unwrap_or_else(|error| {
                    // An engine before 1.2 has no runtime: no pause to show.
                    tracing::debug!(%error, "no session runtime");
                    SessionRuntime {
                        session_id: request.session.clone(),
                        queue_paused: false,
                        waiting_for_slot: false,
                        outbox_unguarded: false,
                        limit_paused: false,
                        limit_hold: None,
                    }
                });
            Ok(QueueReply::Snapshot(QueueSnapshot {
                items: items.into_iter().filter(is_open).collect(),
                paused: runtime.queue_paused,
                waiting_for_slot: runtime.waiting_for_slot,
                limit_paused: runtime.limit_paused,
                limit_hold: runtime.limit_hold,
            }))
        }
        QueueOp::Edit(item, text) => client.edit_queued(*item, text.clone()).await.map(done),
        QueueOp::Move(item, position) => client.move_queued(*item, *position).await.map(done),
        QueueOp::Cancel(item) => client.cancel_queued(*item).await.map(done),
        QueueOp::Steer(item) => client.steer_queued(*item).await.map(done),
        QueueOp::Resume => client.resume_queue(session).await.map(done),
        QueueOp::Interrupt { resume_queue } => client
            .interrupt_with(session, *resume_queue)
            .await
            .map(done),
    }
}

/// The open items of the queue: only those from an engine 1.13 on
/// (`open_only`), which then reads no history at all; the whole list from
/// an older one, which the caller filters. The client refuses `open_only`
/// to an older engine before anything is sent, so falling back costs one
/// call, not a broken connection.
async fn read_open(client: &Client, session: &SessionId) -> Result<Vec<QueueItem>, ClientError> {
    match client.queue_open(session.clone()).await {
        Err(ClientError::UnsupportedVersion { .. }) => {
            tracing::debug!("the engine has no open-only queue read; reading the whole queue");
            client.queue(session.clone()).await
        }
        other => other,
    }
}

fn done<T>(_: T) -> QueueReply {
    QueueReply::Done
}

/// Classifies a failed operation; the error itself is logged by the caller.
/// A change whose answer was lost may have been made, which the next read
/// shows, so it needs no class of its own.
pub(crate) fn classify(error: &ClientError) -> ActionError {
    match error {
        ClientError::Frame(_) => ActionError::TooLarge,
        ClientError::UnsupportedVersion { .. } => ActionError::Rejected,
        other => ActionError::from_error(other),
    }
}

#[cfg(test)]
mod tests {
    use navak_core::model::DeliveryMode;

    use super::*;

    fn item(status: QueueStatus, delivery: DeliveryMode, taken: bool) -> QueueItem {
        QueueItem {
            id: QueueItemId(1),
            session_id: SessionId("s".to_owned()),
            position: 0,
            text: "t".to_owned(),
            status,
            created_at: 0,
            attachments: Vec::new(),
            delivery,
            delivered_at: None,
            taken_at: taken.then_some(5),
        }
    }

    #[test]
    fn the_window_keeps_waiting_and_steered_but_not_taken_messages_only() {
        use DeliveryMode::{AfterTurn, Steer};
        use QueueStatus::*;
        let open = [
            item(Queued, AfterTurn, false),
            item(Queued, Steer, false),
            item(Sending, Steer, false),
        ];
        let closed = [
            item(Sending, AfterTurn, false),
            item(Sending, Steer, true),
            item(Done, Steer, false),
            item(Interrupted, AfterTurn, false),
            item(Cancelled, AfterTurn, false),
        ];
        assert!(open.iter().all(is_open));
        assert!(!closed.iter().any(is_open));
    }

    #[test]
    fn every_operation_names_its_method() {
        let id = QueueItemId(3);
        let methods = [
            QueueOp::Read,
            QueueOp::Edit(id, String::new()),
            QueueOp::Move(id, 0),
            QueueOp::Cancel(id),
            QueueOp::Steer(id),
            QueueOp::Resume,
            QueueOp::Interrupt {
                resume_queue: false,
            },
        ]
        .map(|op| op.method());
        assert_eq!(
            methods,
            [
                "queue.list",
                "queue.edit",
                "queue.move",
                "queue.cancel",
                "queue.steer",
                "queue.resume",
                "sessions.interrupt"
            ]
        );
    }
}

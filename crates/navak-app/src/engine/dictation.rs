//! Microphone controls belong to the connection on which the user acts.
//! Releasing the button and pressing Esc must work while a model loads,
//! while recognition runs and while every ordinary panel call is occupied.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use navak_ipc::{Client, DictationReply, DictationRequest};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::{ActionError, PanelReply, RequestId, SendError, Update};

type Control = (RequestId, DictationRequest);

/// Opaque permission to submit input on one specific established connection.
#[derive(Debug, Default)]
pub struct DictationConnection(Weak<Endpoint>);

#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum Input {
    #[default]
    Disabled,
    Manual,
    Scripted,
}

impl Input {
    pub(super) fn allows(self, version: &str) -> bool {
        matches!(self, Self::Manual)
            || matches!(self, Self::Scripted) && version == super::STAND_IN_ENGINE
    }
}

#[derive(Debug)]
struct Endpoint {
    start: mpsc::Sender<Control>,
    finish: mpsc::Sender<Control>,
    cancel: mpsc::Sender<Control>,
    released: Arc<AtomicU64>,
}

/// Dropping this connection expires its senders and aborts its outstanding
/// calls. No queue carries a microphone operation over a reconnect.
pub(super) struct Connection {
    _endpoint: Arc<Endpoint>,
    _workers: JoinSet<()>,
}

impl Connection {
    pub(super) fn bind(
        client: &Arc<Client>,
        updates: &mpsc::Sender<Update>,
    ) -> (Self, DictationConnection) {
        let mut workers = JoinSet::new();
        let released = Arc::new(AtomicU64::new(0));
        let mut channel = || {
            let (send, receive) = mpsc::channel(1);
            workers.spawn(serve(
                receive,
                client.clone(),
                updates.clone(),
                released.clone(),
            ));
            send
        };
        let endpoint = Arc::new(Endpoint {
            start: channel(),
            finish: channel(),
            cancel: channel(),
            released,
        });
        let input = DictationConnection(Arc::downgrade(&endpoint));
        (
            Self {
                _endpoint: endpoint,
                _workers: workers,
            },
            input,
        )
    }
}

impl DictationConnection {
    pub(super) fn send(&self, id: RequestId, control: DictationRequest) -> Result<(), SendError> {
        let endpoint = self.0.upgrade().ok_or(SendError::Stopped)?;
        let send = match control {
            DictationRequest::Start { .. } => &endpoint.start,
            DictationRequest::Finish { take } => {
                endpoint.released.fetch_max(take.get(), Ordering::AcqRel);
                &endpoint.finish
            }
            DictationRequest::Cancel { take } => {
                endpoint.released.fetch_max(take.get(), Ordering::AcqRel);
                &endpoint.cancel
            }
        };
        send.try_send((id, control)).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => SendError::Full,
            mpsc::error::TrySendError::Closed(_) => SendError::Stopped,
        })
    }
}

async fn serve(
    mut receive: mpsc::Receiver<Control>,
    client: Arc<Client>,
    updates: mpsc::Sender<Update>,
    released: Arc<AtomicU64>,
) {
    while let Some((request, control)) = receive.recv().await {
        let outcome = if matches!(control, DictationRequest::Start { take, .. } if take.get() <= released.load(Ordering::Acquire))
        {
            Ok(DictationReply::Cancelled)
        } else {
            client
                .dictate(control)
                .await
                .map_err(|_| ActionError::Unavailable)
        };
        if updates
            .send(Update::Panel {
                request,
                outcome: outcome.map(PanelReply::Dictation),
            })
            .await
            .is_err()
        {
            break;
        }
    }
}

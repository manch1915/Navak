//! Single-attempt delivery of an approved message to the bot's private owner.

use std::fmt;
use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{
    ApiError, BotApi, ChatKind, FilteredText, MAX_TEXT_UNITS, Owner, SharedAccess, StatePort,
    TextFilter, utf16_len,
};

const MAX_QUEUE_WAIT: Duration = Duration::from_secs(5);

/// Runs the callback synchronously under the engine's current Outgoing policy for
/// this approved action. Withholding the callback refuses the request.
pub type OwnerSendPermit = Arc<dyn Fn(&mut dyn FnMut()) + Send + Sync>;

/// Outcome of a failed explicitly approved owner delivery. Neither case is retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OwnerSendError {
    /// The attempt never started or Telegram refused it.
    #[error("Telegram owner message was not sent")]
    NotSent,
    /// The request may have taken effect but no matching message receipt arrived.
    #[error("Telegram owner message delivery is unknown")]
    Unknown,
}

struct Target {
    api: BotApi,
    bot: Option<i64>,
    access: SharedAccess,
    state: Arc<dyn StatePort>,
    filter: Arc<dyn TextFilter>,
}

#[derive(Clone)]
pub(crate) struct OwnerSender {
    target: Arc<Target>,
    tx: mpsc::Sender<OwnerRequest>,
}

impl OwnerSender {
    pub(super) fn channel(
        api: BotApi,
        bot: Option<i64>,
        access: SharedAccess,
        state: Arc<dyn StatePort>,
        filter: Arc<dyn TextFilter>,
    ) -> (Self, mpsc::Receiver<OwnerRequest>) {
        let (tx, rx) = mpsc::channel(1);
        let target = Arc::new(Target {
            api,
            bot,
            access,
            state,
            filter,
        });
        (Self { target, tx }, rx)
    }

    pub(super) async fn send(
        &self,
        bot: i64,
        user: i64,
        link_id: &str,
        text: &str,
        epoch: u64,
        permit: OwnerSendPermit,
    ) -> Result<i64, OwnerSendError> {
        if bot <= 0
            || self.target.bot != Some(bot)
            || user <= 0
            || user == bot
            || link_id.is_empty()
            || text.trim().is_empty()
            || utf16_len(text) > MAX_TEXT_UNITS
        {
            return Err(OwnerSendError::NotSent);
        }
        let owner = Owner {
            user_id: user,
            chat_id: user,
        };
        if self
            .target
            .access
            .try_lock()
            .ok()
            .and_then(|guard| guard.owner())
            != Some(owner)
        {
            return Err(OwnerSendError::NotSent);
        }
        let filtered = FilteredText::from_filter(self.target.filter.as_ref(), text);
        if filtered.as_str() != text {
            return Err(OwnerSendError::NotSent);
        }
        let deadline = Instant::now() + MAX_QUEUE_WAIT;
        let (begin, mut started) = oneshot::channel();
        let (reply, receipt) = oneshot::channel();
        self.tx
            .try_send(OwnerRequest {
                target: self.target.clone(),
                bot,
                owner,
                epoch,
                link_id: link_id.into(),
                text: filtered,
                deadline,
                begin,
                reply,
                permit,
            })
            .map_err(|_| OwnerSendError::NotSent)?;

        match tokio::time::timeout_at(deadline, &mut started).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(OwnerSendError::NotSent),
            Err(_) => {
                // Closing the handshake prevents a late start. If dispatch already won,
                // the bounded HTTP request owns the outcome, including a lost receipt.
                started.close();
                started.try_recv().map_err(|_| OwnerSendError::NotSent)?;
            }
        }
        receipt.await.unwrap_or(Err(OwnerSendError::Unknown))
    }
}

pub(crate) struct OwnerRequest {
    target: Arc<Target>,
    bot: i64,
    owner: Owner,
    epoch: u64,
    link_id: String,
    text: FilteredText,
    pub(super) deadline: Instant,
    begin: oneshot::Sender<()>,
    reply: oneshot::Sender<Result<i64, OwnerSendError>>,
    permit: OwnerSendPermit,
}

impl fmt::Debug for OwnerRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnerRequest").finish_non_exhaustive()
    }
}

impl OwnerRequest {
    pub(super) fn chat(&self) -> i64 {
        self.owner.chat_id
    }

    /// Returns the flood-control pause only for a request handed to HTTP.
    pub(super) async fn dispatch(
        self,
        link: &watch::Receiver<u64>,
        cancel: &CancellationToken,
    ) -> Option<Duration> {
        let Self {
            target,
            bot,
            owner,
            epoch,
            link_id,
            text,
            deadline,
            begin,
            reply,
            permit,
        } = self;
        let mut request =
            std::pin::pin!(target.api.send_message(owner.chat_id, &text, None, false));
        let mut admission = Some(begin);
        let response = poll_fn(|cx| {
            if let Some(begin) = admission.take() {
                let mut begin = Some(begin);
                let mut result = Poll::Ready(None);
                permit(&mut || {
                    let Some(begin) = begin.take() else { return };
                    let Ok(access) = target.access.try_lock() else {
                        return;
                    };
                    let current_epoch = link.borrow();
                    if access.owner() == Some(owner)
                        && *current_epoch == epoch
                        && !begin.is_closed()
                        && target.filter.filter(text.as_str()) == text.as_str()
                        && target
                            .state
                            .owner_link_matches(bot, owner.user_id, &link_id)
                            == Ok(true)
                        && !cancel.is_cancelled()
                        && Instant::now() < deadline
                        && begin.send(()).is_ok()
                    {
                        // Keep the link and policy guards through the first HTTP poll.
                        result = request.as_mut().poll(cx).map(Some);
                    }
                });
                return result;
            }
            request.as_mut().poll(cx).map(Some)
        })
        .await?;

        let mut pause = Duration::ZERO;
        let outcome = match response {
            Ok(message)
                if message.message_id > 0
                    && message.chat.id == owner.chat_id
                    && message.chat.kind == ChatKind::Private
                    && !message.chat.is_direct_messages
                    && message.text.as_deref() == Some(text.as_str()) =>
            {
                Ok(message.message_id)
            }
            Err(ApiError::RetryAfter(wait)) => {
                pause = wait;
                Err(OwnerSendError::NotSent)
            }
            Err(
                ApiError::Connect(_)
                | ApiError::Unauthorized
                | ApiError::Conflict
                | ApiError::Api {
                    code: 400 | 403 | 404,
                    ..
                },
            ) => Err(OwnerSendError::NotSent),
            _ => Err(OwnerSendError::Unknown),
        };
        let _ = reply.send(outcome);
        Some(pause)
    }
}

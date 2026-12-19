use super::*;
use navak_plugins::storage::InstalledStorage;
use navak_plugins::{StorageAnswer, StorageCall, StorageError};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::OwnedSemaphorePermit;

/// Dropping the request also invalidates any callback still waiting for SQLite.
struct Live(Arc<AtomicBool>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) struct StorageChannel {
    _live: Live,
    backend: Arc<InstalledStorage>,
    service: Plugins,
    id: String,
    review: String,
    pin: Arc<OwnedSemaphorePermit>,
}

impl StorageChannel {
    pub(super) async fn open(
        service: &Plugins,
        id: &str,
        revision: String,
        review: &str,
        pin: Arc<OwnedSemaphorePermit>,
    ) -> Result<Self, RpcError> {
        let live = Live(Arc::new(AtomicBool::new(true)));
        let active = Arc::clone(&live.0);
        let opener = service.clone();
        let selected = id.to_owned();
        let opening = Arc::clone(&pin);
        let backend = tokio::task::spawn_blocking(move || {
            let _pin = opening;
            opener.installed_storage(&selected, &revision, move || active.load(Ordering::Acquire))
        })
        .await
        .map_err(|_| unavailable())?
        .map_err(|error| match error {
            StorageError::Denied => stale(),
            _ => unavailable(),
        })?;
        Ok(Self {
            backend: Arc::new(backend),
            service: service.clone(),
            id: id.to_owned(),
            review: review.to_owned(),
            pin,
            _live: live,
        })
    }

    async fn answer(&self, call: StorageCall) -> Result<StorageAnswer, RpcError> {
        self.service.panel_grant(&self.id, &self.review).await?;
        if !call.fits_entry() {
            return Ok(StorageAnswer::Error {
                error: StorageError::Limit,
            });
        }
        let storage = Arc::clone(&self.backend);
        let pin = Arc::clone(&self.pin);
        let answer = tokio::task::spawn_blocking(move || {
            let _pin = pin;
            let result = match call {
                StorageCall::Get { key } => {
                    storage.get(key).map(|value| StorageAnswer::Value { value })
                }
                StorageCall::Set { key, value } => {
                    storage.set(key, value).map(|()| StorageAnswer::Stored)
                }
            };
            result.unwrap_or_else(|error| StorageAnswer::Error { error })
        })
        .await
        .map_err(|_| unavailable())?;
        self.service.panel_grant(&self.id, &self.review).await?;
        Ok(answer)
    }
}

pub(super) async fn receive(
    input: &mut tokio::process::ChildStdin,
    output: &mut tokio::process::ChildStdout,
    storage: Option<&StorageChannel>,
    feed: Option<&SessionChannel>,
    http: Option<&http::HttpCall>,
) -> Result<Reply, HostError> {
    loop {
        match guest_reply(output).await? {
            Reply::OutboxPropose { request } => {
                let answer = match feed {
                    Some(channel) => channel.propose(&request).await,
                    None => navak_plugins::outbox_propose::ProposalAnswer::Denied,
                };
                let bytes = serde_json::to_vec(&answer).map_err(io::Error::from)?;
                write_frame(input, &bytes, 128).await?;
            }
            Reply::HttpFetch { url } => match http {
                Some(call) => call.reply(&url, input, output).await?,
                None => {
                    http::send_answer(input, &navak_plugins::http_fetch::FetchAnswer::Denied)
                        .await?
                }
            },
            Reply::SendToSession { session, text } => {
                let answer = match feed {
                    Some(channel) => channel.enqueue(&session, &text).await,
                    None => navak_plugins::session_send::SendAnswer::Denied,
                };
                let bytes = serde_json::to_vec(&answer).map_err(io::Error::from)?;
                write_frame(input, &bytes, 128).await?;
            }
            Reply::ReadSession { session } => match feed {
                Some(channel) => channel.reply(&session, input, output).await?,
                None => {
                    session_feed::send_answer(
                        input,
                        &navak_plugins::session_feed::FeedAnswer::Denied,
                    )
                    .await?
                }
            },
            Reply::Storage { call } => {
                let channel = storage.ok_or_else(invalid)?;
                let answer = channel.answer(call).await?;
                let bytes = serde_json::to_vec(&answer).map_err(io::Error::from)?;
                write_frame(input, &bytes, navak_plugins::STORAGE_FRAME_BYTES).await?;
            }
            reply => {
                #[cfg(test)]
                super::installed_http::observe_guest_reply(&reply);
                return Ok(reply);
            }
        }
    }
}

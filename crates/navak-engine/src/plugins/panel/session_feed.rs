//! A read is released by a single byte after the trusted child drains its private pipe.
use super::*;
use navak_core::model::SessionId;
use navak_plugins::session_feed::{FEED_FRAME_BYTES, FeedAnswer};
use std::fs::File;
use std::io::Write as _;
use std::os::windows::io::AsHandle as _;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;
use tokio::sync::OwnedSemaphorePermit;

pub(super) struct SessionChannel {
    pub(super) service: Plugins,
    pub(super) package: String,
    pub(super) review: String,
    pub(super) session: SessionId,
    pub(super) write_call: Option<Arc<super::session_send::WriteCall>>,
    pub(super) pin: Arc<OwnedSemaphorePermit>,
    pub(super) deadline: Instant,
    pub(super) owner: navak_ipc::ConnectionContext,
}

pub(super) async fn send_answer(
    input: &mut (impl AsyncWrite + Unpin),
    answer: &FeedAnswer,
) -> Result<(), HostError> {
    let bytes = serde_json::to_vec(answer).map_err(io::Error::from)?;
    write_frame(input, &bytes, FEED_FRAME_BYTES).await?;
    Ok(())
}

// Dropping a disconnected or timed-out call invalidates publication already queued at SQLite.
pub(super) struct CancelPublication(pub(super) Arc<Mutex<bool>>);
impl Drop for CancelPublication {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = false;
    }
}

fn allow_buffered_page(
    known: &navak_redact::SharedKnown,
    generation: u64,
    active: &Mutex<bool>,
    deadline: Instant,
    publish: impl FnOnce() -> io::Result<bool>,
) -> io::Result<bool> {
    known
        .at_generation(generation, |_| {
            let live = active.lock().unwrap_or_else(PoisonError::into_inner);
            if !*live || Instant::now() >= deadline {
                return Ok(false);
            }
            publish()
        })
        .unwrap_or(Ok(false))
}

pub(super) fn hold_publisher(
    config: &Path,
    grant: &PluginRecord,
) -> Option<(navak_files::PinnedLocalFile, File)> {
    let mut pin = Root::pin_local_file(config, &RelPath::parse("plugins.toml").ok()?).ok()?;
    pin.check_plain().ok()?;
    let guard = navak_win::file_links::hold_read_only(pin.file()).ok()?;
    let mut bytes = Vec::new();
    (&guard).take(128 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 128 * 1024 || !grant.trusted_by(&parse_trust(&bytes).ok()?) {
        return None;
    }
    pin.check_plain().ok()?;
    Some((pin, guard))
}

impl SessionChannel {
    pub(super) async fn reply(
        &self,
        requested: &str,
        input: &mut tokio::process::ChildStdin,
        output: &mut tokio::process::ChildStdout,
    ) -> Result<(), HostError> {
        if requested != self.session.as_str() {
            return send_answer(input, &FeedAnswer::Denied).await;
        }
        let (expected, grant) = self
            .service
            .panel_grant(&self.package, &self.review)
            .await?;
        if !grant.granted.read_session {
            return send_answer(input, &FeedAnswer::Denied).await;
        }
        let Some(source) = self.service.feed.clone() else {
            return send_answer(input, &FeedAnswer::Unavailable).await;
        };
        let session = self.session.clone();
        let store = self.service.store.clone();
        let pin = Arc::clone(&self.pin);
        let prepared = tokio::task::spawn_blocking(move || {
            let _pin = pin;
            source.plugin_feed(&store, &session)
        })
        .await
        .map_err(|_| unavailable())?;
        let crate::devices::reads::PluginFeedPage {
            owner,
            generation,
            json,
            mut origin,
        } = match prepared {
            Ok(page) => page,
            Err(denial) => return send_answer(input, &denial).await,
        };
        self.service
            .panel_grant(&self.package, &self.review)
            .await?;
        let known = self.service.masking.known().clone();
        if known.generation() != generation {
            return send_answer(input, &FeedAnswer::Denied).await;
        }
        // The guest cannot see the trusted host's buffer. Wait for it to consume both
        // the page and the length of the one-byte decision before acquiring any locks.
        send_answer(input, &FeedAnswer::Page { json }).await?;
        input.write_u32_le(1).await?;
        input.flush().await?;
        if !matches!(guest_reply(output).await?, Reply::FeedBuffered) {
            return Err(invalid().into());
        }
        let mut destination = File::from(input.as_handle().try_clone_to_owned()?);
        let publication = CancelPublication(Arc::new(Mutex::new(true)));
        let active = Arc::clone(&publication.0);
        let config = self.service.config.clone();
        let package = self.package.clone();
        let deadline = self.deadline;
        let caller = self.owner.clone();
        let pin = Arc::clone(&self.pin);
        let sent = self
            .service
            .store
            .call(move |db| {
                let _pin = pin;
                let sent = db.publish_plugin_feed(&package, &expected, &owner, || {
                    let Some(_publisher) = hold_publisher(&config, &grant) else {
                        return Ok(false);
                    };
                    origin
                        .while_current(&owner.project, || {
                            allow_buffered_page(&known, generation, &active, deadline, || {
                                // Take the registration last. FeedBuffered guarantees room for this byte.
                                caller
                                    .if_registered_owner(|| {
                                        if Instant::now() >= deadline {
                                            return Ok(false);
                                        }
                                        destination.write_all(b"1")?;
                                        Ok(true)
                                    })
                                    .unwrap_or(Ok(false))
                            })
                        })
                        .unwrap_or(Ok(false))
                })?;
                Ok(sent.unwrap_or(Ok::<bool, io::Error>(false)))
            })
            .await
            .map_err(|_| unavailable())??;
        if !sent {
            input.write_all(b"0").await?;
            input.flush().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffered_page_gets_one_final_byte_only_with_the_current_mask_and_invocation() {
        let known = navak_redact::SharedKnown::new();
        let first = known.generation();
        let active = Arc::new(Mutex::new(true));
        let mut pipe = Vec::new();
        let live_until = Instant::now() + Duration::from_secs(10);
        let check = |pipe: &mut Vec<u8>, revision, deadline| {
            allow_buffered_page(&known, revision, &active, deadline, || {
                pipe.push(b'1');
                Ok(true)
            })
        };
        known.add(["synthetic private marker"]);
        assert!(!check(&mut pipe, first, live_until).unwrap());
        assert!(pipe.is_empty());
        let current = known.generation();
        assert!(check(&mut pipe, current, live_until).unwrap());
        assert_eq!(pipe.as_slice(), b"1");
        assert!(!check(&mut pipe, current, Instant::now()).unwrap());
        drop(CancelPublication(active.clone()));
        assert!(!check(&mut pipe, current, live_until).unwrap());
        assert_eq!(pipe.as_slice(), b"1");
    }
}

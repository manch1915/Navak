//! Manual WebDAV publication. Only a claimed, desktop-approved card can reach the transport.
mod destination;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::read_request as read_test_webdav_request;

use std::sync::Arc;
use std::time::Duration;

use navak_artifacts::{PublishRequest, PublishTarget};
use navak_core::model::SessionId;
use navak_core::outbox::{NewOutboxEntry, OutboxEntry, OutboxFailure, TextSource, is_outbox_key};
use navak_ipc::{PublicationHeld, RpcError};
use navak_store::{ARTIFACT_PUBLISH_CLASS, ArtifactPublication, Store};
use reqwest::Url;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::{Artifacts, store_error};
use crate::outbox::Outbox;
use destination::Destination;

#[derive(Clone)]
pub(crate) struct Publications {
    artifacts: Artifacts,
    store: Store,
    outbox: Outbox,
    prefix: Arc<str>,
    serial: Arc<Mutex<()>>,
}

impl std::fmt::Debug for Publications {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Publications")
    }
}

struct Prepared {
    target: ArtifactPublication,
    review: String,
    bytes: Vec<u8>,
    redactor: Arc<navak_redact::Redactor>,
}

impl Publications {
    pub(crate) fn new(
        artifacts: Artifacts,
        store: Store,
        outbox: Outbox,
        prefix: Option<&str>,
    ) -> Self {
        Self {
            artifacts,
            store,
            outbox,
            prefix: Arc::from(prefix.unwrap_or("Navak/")),
            serial: Arc::default(),
        }
    }

    pub(crate) async fn hold(
        &self,
        session: SessionId,
        id: String,
        version: u32,
        operation: String,
    ) -> Result<PublicationHeld, RpcError> {
        if version == 0 || !is_outbox_key(&operation) {
            return Err(RpcError::bad_request(
                "invalid publication operation or version",
            ));
        }
        let mut digest = Sha256::new();
        digest.update(session.as_str().as_bytes());
        digest.update([0]);
        digest.update(operation.as_bytes());
        self.hold_checked(
            session,
            id,
            version,
            format!("artifact-publish:{:x}", digest.finalize()),
            |db, card, publication| db.enqueue_artifact_publication(card, publication),
        )
        .await
    }

    /// Build the review from the owner's destination and the selected version.
    /// The caller supplies the final conditional SQLite insertion, while the
    /// normal Outbox path announces a newly committed pending card.
    pub(crate) async fn hold_checked(
        &self,
        session: SessionId,
        id: String,
        version: u32,
        key: String,
        insert: impl FnOnce(
            &mut navak_store::Db,
            &NewOutboxEntry,
            &ArtifactPublication,
        ) -> navak_store::Result<(OutboxEntry, bool)>
        + Send
        + 'static,
    ) -> Result<PublicationHeld, RpcError> {
        let _guard = self.serial.lock().await;
        let owner = session.clone();
        if self
            .store
            .call(move |db| Ok(db.session(&owner)?.archived))
            .await
            .map_err(|err| {
                RpcError::new(
                    crate::handler::store_error(err).code,
                    "publication session unavailable",
                )
            })?
        {
            return Err(RpcError::conflict("archived session"));
        }
        let destination = self.active().await?;
        let _credential = self.credential(&destination).await?;
        let prepared = self.prepare(&destination, &session, id, version).await?;
        self.outbox
            .hold_card(
                NewOutboxEntry {
                    session_id: session,
                    class: ARTIFACT_PUBLISH_CLASS.to_owned(),
                    recipient: prepared.target.url.clone(),
                    text: prepared.review,
                    source: TextSource::AgentFile,
                    translation: None,
                    idempotency_key: key,
                    cwd: None,
                    created_at: 0,
                },
                move |db, card| insert(db, card, &prepared.target),
            )
            .await
    }

    async fn prepare(
        &self,
        dest: &Destination,
        session: &SessionId,
        id: String,
        version: u32,
    ) -> Result<Prepared, RpcError> {
        let dest = dest.clone();
        let session = session.clone();
        self.artifacts
            .with_store(move |store, masking| {
                let meta = store.get(&id).map_err(store_error)?;
                if meta.session_id.as_deref() != Some(session.as_str()) {
                    return Err(RpcError::not_found("artifact not found in this session"));
                }
                let (_, text) = store.read(&meta.id, Some(version)).map_err(store_error)?;
                let redactor = masking
                    .redactor()
                    .ok_or_else(|| RpcError::internal("publication masking unavailable"))?;
                let body = redactor.redact(&text).text.into_bytes();
                if body.len() > navak_artifacts::Limits::default().max_version_bytes {
                    return Err(RpcError::bad_request("publication exceeds size limit"));
                }
                let leaf = format!("{}-v{version}.{}", meta.id, meta.kind.source_extension());
                let url = destination::file_url(&dest.url, &leaf, &redactor)?;
                let public_url = destination::file_url(
                    dest.public_url.as_deref().unwrap_or(&dest.url),
                    &leaf,
                    &redactor,
                )?;
                let request = PublishRequest::new(
                    &meta.id,
                    version,
                    &redactor.redact(&meta.title).text,
                    meta.kind,
                    &body,
                    PublishTarget::WebdavPut { url: url.clone() },
                    &str::to_owned,
                )
                .map_err(store_error)?;
                let review = navak_artifacts::PublicationReview {
                    publication: request,
                    public_url: public_url.clone(),
                };
                let review = serde_json::to_string_pretty(&review)
                    .map_err(|_| RpcError::internal("publication review unavailable"))?;
                Ok(Prepared {
                    target: ArtifactPublication {
                        artifact_id: meta.id,
                        version,
                        size: body.len() as u64,
                        sha256: Sha256::digest(&body).into(),
                        url,
                        public_url,
                        credential_version: dest.generation,
                    },
                    bytes: body,
                    review,
                    redactor,
                })
            })
            .await
    }

    async fn claimed(&self, entry: &OutboxEntry) -> Result<ArtifactPublication, OutboxFailure> {
        let id = entry.id.clone();
        let session = entry.session_id.clone();
        self.store
            .call(move |db| {
                let actual = db.outbox_entry(&id)?;
                if actual.session_id != session || db.session(&session)?.archived {
                    return Ok(None);
                }
                db.artifact_publication(&id)
            })
            .await
            .map_err(|_| OutboxFailure::ServerUnavailable)?
            .ok_or(OutboxFailure::TargetChanged)
    }

    // The outbox sender owns the single successful claim. Keep configuration changes serialized
    // through this one attempt, including receipt of the status (bounded by the client timeout).
    pub(crate) async fn send_entry(&self, entry: &OutboxEntry) -> Result<String, OutboxFailure> {
        let _guard = self.serial.lock().await;
        let approved = self.claimed(entry).await?;
        let dest = self
            .active()
            .await
            .map_err(|_| OutboxFailure::TargetChanged)?;
        let credential = self
            .credential(&dest)
            .await
            .map_err(|_| OutboxFailure::TargetChanged)?;
        let prepared = self
            .prepare(
                &dest,
                &entry.session_id,
                approved.artifact_id.clone(),
                approved.version,
            )
            .await
            .map_err(|_| OutboxFailure::TargetChanged)?;
        if prepared.target != approved || self.claimed(entry).await? != approved {
            return Err(OutboxFailure::TargetChanged);
        }

        let url = Url::parse(&approved.url).map_err(|_| OutboxFailure::TargetChanged)?;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(20));
        if url.scheme() == "http" && url.host_str() == Some("localhost") {
            builder = builder.resolve("localhost", ([127, 0, 0, 1], 0).into());
        }
        let client = builder
            .build()
            .map_err(|_| OutboxFailure::ServerUnavailable)?;
        let current = self
            .credential(&dest)
            .await
            .map_err(|_| OutboxFailure::TargetChanged)?;
        // Other cards and a credential lookup can hold this operation for seconds.
        // Reload the owner's rules after these waits, at admission to the transport.
        if self.outbox.denied_by_rule(entry).await.is_some() {
            return Err(OutboxFailure::DeniedByRule);
        }
        if current.expose() != credential.expose()
            || self
                .artifacts
                .masking
                .redactor()
                .is_none_or(|r| !Arc::ptr_eq(&r, &prepared.redactor))
        {
            return Err(OutboxFailure::TargetChanged);
        }
        let response = client
            .put(url)
            .bearer_auth(current.expose_str().ok_or(OutboxFailure::TargetChanged)?)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(prepared.bytes)
            .send()
            .await
            .map_err(|_| OutboxFailure::OutcomeUnknown)?;
        if matches!(response.status().as_u16(), 200 | 201 | 204) {
            Ok(approved.public_url)
        } else if response.status().is_server_error()
            || response.status().is_success()
            || response.status().as_u16() == 408
        {
            Err(OutboxFailure::OutcomeUnknown)
        } else {
            Err(OutboxFailure::SendFailed)
        }
    }
}

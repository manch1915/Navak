//! A paired phone may submit ordinary text to a currently visible conversation.

use super::Devices;
use super::reads::{
    ReadConnection, ReadError, canonical_session_id, hold_visible_folder, params, visible_session,
};
use navak_remote::{Forbidden, Scope, TokenHash};
use navak_store::PhoneSend;
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    id: String,
    text: String,
    client_message_id: String,
}

impl Devices {
    pub(crate) fn with_phone_sender(mut self, manager: navak_sessions::SessionManager) -> Self {
        self.sender = Some(manager);
        self
    }

    pub(crate) async fn send_text(
        &self,
        token: String,
        body: hyper::body::Bytes,
        connection: Arc<ReadConnection>,
    ) -> Result<Uuid, ReadError> {
        let devices = self.clone();
        let (proof, text, token) = tokio::task::spawn_blocking(move || {
            let caller = devices.authenticate_device(&token)?;
            devices
                .gate
                .authorize_phone_send(&caller, std::str::from_utf8(&body).ok())
                .map_err(|error| match error {
                    Forbidden::RateLimited { retry_at } => ReadError::RateLimited(retry_at),
                    Forbidden::NoLongerAuthorized => ReadError::Unauthorized,
                    Forbidden::Params { .. } => ReadError::Invalid,
                    _ => ReadError::Forbidden,
                })?;
            devices.register_response(&token, &caller, Some(Scope::Send), &connection)?;
            let submission: Submission = params(&body)?;
            let id = canonical_session_id(submission.id)?;
            let operation =
                Uuid::parse_str(&submission.client_message_id).map_err(|_| ReadError::Invalid)?;
            if operation.to_string() != submission.client_message_id {
                return Err(ReadError::Invalid);
            }
            let session = visible_session(&devices.store, &id)?;
            let proof = PhoneSend {
                device: caller.device,
                token_hash: TokenHash::of(&token),
                idle_limit: devices.gate.idle_limit(),
                operation,
                session,
                hold_project: |path| {
                    let held =
                        hold_visible_folder(&navak_sessions::folders::FolderCache::system(), path)?;
                    Some(Box::new(held))
                },
            };
            Ok((proof, submission.text, token))
        })
        .await
        .map_err(|_| ReadError::Unavailable)??;
        let caller = proof.device.clone();
        let operation = proof.operation;
        let manager = self.sender.as_ref().ok_or(ReadError::Unavailable)?;
        manager
            .send_phone_text(proof, &text)
            .await
            .map_err(send_error)?;
        let devices = self.clone();
        tokio::task::spawn_blocking(move || {
            let current = devices.authenticate_device(&token)?;
            if current.device != caller
                || !current.scopes.contains(Scope::Read)
                || !current.scopes.contains(Scope::Send)
            {
                return Err(ReadError::Forbidden);
            }
            Ok(operation)
        })
        .await
        .map_err(|_| ReadError::Unavailable)?
    }
}

fn send_error(err: navak_sessions::Error) -> ReadError {
    use navak_sessions::Error as Session;
    use navak_store::Error as Store;
    match err {
        Session::BadRequest(_) => ReadError::Invalid,
        Session::Deleted(_) | Session::Store(Store::SessionNotFound(_)) => ReadError::Missing,
        Session::Store(Store::ClientMessageIdReused(_) | Store::PhoneTargetChanged) => {
            ReadError::Stale
        }
        Session::Store(Store::PhoneUnauthorized) => ReadError::Unauthorized,
        Session::Store(Store::PhoneForbidden) => ReadError::Forbidden,
        Session::Store(Store::PhoneChatUnsupported) => ReadError::ChatUnsupported,
        _ => ReadError::Unavailable,
    }
}

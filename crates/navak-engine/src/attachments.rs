//! `attachments.put` and `attachments.delete`, and the age sweep of the
//! attachment store.
//!
//! Nothing about an attachment's content or the user's paths goes to the
//! log: failures are logged by kind only.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use navak_core::model::Attachment;
use navak_ipc::{AttachmentRef, ErrorCode, MAX_ATTACHMENT_PIECE_BYTES, PutAttachment, RpcError};
use navak_sessions::{AttachmentError, AttachmentStore, Piece, SessionManager};

use crate::handler::sessions_error;

/// How often old attachments are swept, besides once at start.
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// The protocol code for an attachment failure.
pub(crate) fn error_code(err: &AttachmentError) -> ErrorCode {
    match err {
        AttachmentError::NotFound(_) => ErrorCode::NotFound,
        AttachmentError::TooLarge(_) => ErrorCode::TooLarge,
        AttachmentError::BadRequest(_) => ErrorCode::BadRequest,
        AttachmentError::Conflict(_) => ErrorCode::Conflict,
        AttachmentError::Io(_) => ErrorCode::Internal,
    }
}

fn rpc(err: AttachmentError) -> RpcError {
    RpcError::new(error_code(&err), err.to_string())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AttachmentError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| RpcError::internal(format!("attachment task failed: {err}")))?
        .map_err(rpc)
}

/// Largest base64 text of one piece: four symbols per three bytes, plus
/// padding and the line breaks some encoders insert.
fn max_piece_text() -> usize {
    MAX_ATTACHMENT_PIECE_BYTES.div_ceil(3) * 4 + MAX_ATTACHMENT_PIECE_BYTES / 38
}

/// Answers `attachments.put`.
pub(crate) async fn put(
    manager: &SessionManager,
    put: PutAttachment,
) -> Result<Attachment, RpcError> {
    let store = manager.attachment_store().map_err(sessions_error)?;
    // An unknown session is `not_found`, not a directory made for nothing.
    manager
        .session(&put.session_id)
        .await
        .map_err(sessions_error)?;
    match (put.path, put.data) {
        (Some(path), None) => {
            if !Path::new(&path).is_absolute() {
                return Err(RpcError::bad_request("path must be absolute"));
            }
            let session = put.session_id;
            let name = put.name;
            blocking(move || store.put_path(&session, Path::new(&path), name.as_deref())).await
        }
        (None, Some(data)) => {
            if data.len() > max_piece_text() {
                return Err(RpcError::new(
                    ErrorCode::TooLarge,
                    format!(
                        "a piece may carry at most {MAX_ATTACHMENT_PIECE_BYTES} bytes; send the file in pieces"
                    ),
                ));
            }
            let bytes = navak_agents::base64::decode(&data)
                .map_err(|err| RpcError::bad_request(format!("data: {err}")))?;
            drop(data);
            if bytes.len() > MAX_ATTACHMENT_PIECE_BYTES {
                return Err(RpcError::new(
                    ErrorCode::TooLarge,
                    format!("a piece may carry at most {MAX_ATTACHMENT_PIECE_BYTES} bytes"),
                ));
            }
            let session = put.session_id;
            let (name, upload, offset, last) = (put.name, put.upload, put.offset, put.last);
            blocking(move || {
                store.put_piece(
                    &session,
                    Piece {
                        upload: upload.as_deref(),
                        name: name.as_deref(),
                        offset,
                        data: &bytes,
                        last,
                    },
                )
            })
            .await
        }
        _ => Err(RpcError::bad_request("give either path or data")),
    }
}

/// Answers `attachments.delete`.
pub(crate) async fn delete(manager: &SessionManager, r: AttachmentRef) -> Result<bool, RpcError> {
    let store = manager.attachment_store().map_err(sessions_error)?;
    blocking(move || store.remove(&r.session_id, &r.id)).await
}

/// Deletes old attachments now and every [`SWEEP_EVERY`], until aborted.
pub(crate) async fn sweep_forever(store: Arc<AttachmentStore>) {
    loop {
        let swept = Arc::clone(&store);
        match tokio::task::spawn_blocking(move || swept.sweep(SystemTime::now())).await {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "old attachments deleted"),
            Err(err) => tracing::warn!(%err, "the attachment sweep failed"),
        }
        tokio::time::sleep(SWEEP_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_attachment_failure_should_map_to_its_protocol_code() {
        let codes = [
            error_code(&AttachmentError::NotFound("a".into())),
            error_code(&AttachmentError::TooLarge("a".into())),
            error_code(&AttachmentError::BadRequest("a".into())),
            error_code(&AttachmentError::Conflict("a".into())),
            error_code(&AttachmentError::Io(std::io::Error::other("disk"))),
        ];

        assert_eq!(
            codes,
            [
                ErrorCode::NotFound,
                ErrorCode::TooLarge,
                ErrorCode::BadRequest,
                ErrorCode::Conflict,
                ErrorCode::Internal
            ]
        );
    }

    #[test]
    fn a_full_piece_in_base64_should_fit_a_frame() {
        // The JSON around the data is far below the difference.
        assert!(max_piece_text() + 64 * 1024 < navak_ipc::DEFAULT_MAX_FRAME_BYTES);
    }
}

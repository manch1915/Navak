//! `sessions.transcript`, `sessions.tool_output` and `sessions.image`: a
//! session's feed read from the agent's own history (through
//! [`navak_sessions::AgentHistory`]); a tool's whole output and pictures from
//! Claude Code's transcript file.
//!
//! `sessions.image` with `as_file` answers with a path instead of bytes: an
//! attached picture is the attachment's own file, any other is decoded once
//! into the engine's picture cache ([`navak_sessions::FeedImageCache`]).
//!
//! Nothing is copied into Navak's database: the transcript is the record,
//! read in bounded pages from its end (see
//! [`navak_agents::claude::transcript`]). A sleeping session is read without
//! starting its process. The newest page also gets the finished items the
//! engine still holds in memory and the file does not show yet, so a page
//! plus `events.resume` after its `live` position leaves no gap
//! ([`navak_ipc::merge_live_tail`]).

use std::path::{Path, PathBuf};

use navak_agents::claude::transcript;
use navak_core::event::shorten;
use navak_core::model::SessionId;
use navak_ipc::{
    ConnectionContext, DEFAULT_MAX_FRAME_BYTES, ErrorCode, ImageData, ImageFile, ImageQuery,
    MAX_IMAGE_BYTES, MAX_TOOL_OUTPUT_BYTES, MAX_TRANSCRIPT_LIMIT, Reply, RpcError, ToolOutput,
    ToolOutputQuery, TranscriptPage, TranscriptQuery, merge_live_tail,
};
use navak_sessions::{CachedImage, ClaudeHistory, FeedImageError, HistoryError, SessionManager};

use crate::handler::sessions_error;

/// Room left in a frame for the envelope around a tool's output.
const ENVELOPE_BYTES: usize = 64 * 1024;

/// Where the engine looks for agents' transcripts.
#[derive(Debug, Clone)]
pub(crate) struct Feed {
    manager: SessionManager,
    projects_dir: Option<PathBuf>,
}

impl Feed {
    pub(crate) fn new(manager: SessionManager, projects_dir: Option<PathBuf>) -> Self {
        Self {
            manager,
            projects_dir,
        }
    }

    /// The transcript file of `id`, `None` while the agent has not reported
    /// its session id or written the file.
    pub(crate) async fn file_of(&self, id: &SessionId) -> Result<Option<PathBuf>, RpcError> {
        let session = self.manager.session(id).await.map_err(sessions_error)?;
        let reader = ClaudeHistory::new(self.projects_dir.clone());
        blocking(move || Ok(reader.file_of(&session))).await
    }

    /// `sessions.transcript`: a page read through the session's agent's
    /// [`navak_sessions::AgentHistory`], whatever the agent; the cursor is
    /// the reader's own.
    pub(crate) async fn transcript(
        &self,
        query: TranscriptQuery,
        ctx: &ConnectionContext,
    ) -> Result<TranscriptPage, RpcError> {
        let limit = query.limit.clamp(1, MAX_TRANSCRIPT_LIMIT) as usize;
        // Taken before the history is read: see `navak_ipc::feed::newest_page`.
        let tail = query.before.is_none().then(|| ctx.live_tail(&query.id));
        let page = self
            .manager
            .history_page(&query.id, query.before.clone(), limit)
            .await
            .map_err(|err| match err {
                navak_sessions::Error::Transcript(err) => history_error(err),
                other => sessions_error(other),
            })?;
        let (items, next_cursor) = match page {
            Some(page) => (page.items, page.before),
            None => (Vec::new(), None),
        };
        Ok(match tail {
            Some(tail) => TranscriptPage {
                items: merge_live_tail(items, &tail),
                next_cursor,
                live: Some(tail.position),
            },
            None => TranscriptPage {
                items,
                next_cursor,
                live: None,
            },
        })
    }

    pub(crate) async fn tool_output(&self, query: ToolOutputQuery) -> Result<ToolOutput, RpcError> {
        let path = self
            .file_of(&query.id)
            .await?
            .ok_or_else(|| RpcError::not_found("the session has no transcript yet"))?;
        let id = query.tool_use_id.clone();
        let found = blocking(move || {
            transcript::find_tool_output(&path, &id)
                .map_err(|err| RpcError::internal(format!("cannot read the transcript: {err}")))
        })
        .await?
        .ok_or_else(|| {
            RpcError::not_found(format!(
                "no output of tool call {} in the transcript",
                query.tool_use_id
            ))
        })?;
        let (content, truncated) = fit_output(found.content);
        Ok(ToolOutput {
            tool_use_id: query.tool_use_id,
            content,
            is_error: found.is_error,
            truncated,
        })
    }

    /// `sessions.image`: the bytes, or with `as_file` the file.
    pub(crate) async fn image(&self, query: ImageQuery) -> Result<Reply, RpcError> {
        if query.as_file {
            self.image_file(query).await.map(Reply::ImageFile)
        } else {
            self.image_data(query).await.map(Reply::Image)
        }
    }

    async fn image_file(&self, query: ImageQuery) -> Result<ImageFile, RpcError> {
        let ImageQuery { id, image_id, .. } = query;
        self.manager.session(&id).await.map_err(sessions_error)?;
        // An attached picture already lies in a file; then the transcript is
        // not read at all.
        if let Some((uuid, index)) = user_picture(&image_id)
            && let Ok(store) = self.manager.attachment_store()
        {
            let (session, uuid) = (id.clone(), uuid.to_owned());
            let attached = blocking(move || {
                store.sent_picture(&session, &uuid, index).map_err(|err| {
                    RpcError::internal(format!("cannot read the attachments: {err}"))
                })
            })
            .await?;
            if let Some(stored) = attached {
                return answer_file(
                    image_id,
                    stored.info.media_type,
                    &stored.path,
                    stored.info.bytes,
                );
            }
        }
        let cache = self.manager.feed_images().ok_or_else(|| {
            RpcError::new(
                ErrorCode::Unavailable,
                "this engine does not serve pictures as files",
            )
        })?;
        if let Some(hit) = cache.get(&id, &image_id) {
            return answer_cached(image_id, hit);
        }
        let path = self
            .file_of(&id)
            .await?
            .ok_or_else(|| RpcError::not_found("the session has no transcript yet"))?;
        let wanted = image_id.clone();
        let cached = blocking(move || {
            let _one_at_a_time = cache.work();
            if let Some(hit) = cache.get(&id, &wanted) {
                return Ok(hit);
            }
            let found = transcript::find_image(&path, &wanted)
                .map_err(|err| RpcError::internal(format!("cannot read the transcript: {err}")))?
                .ok_or_else(|| {
                    RpcError::not_found(format!("no embedded picture {wanted} in the transcript"))
                })?;
            let mut base64 = found.base64;
            cache
                .insert(&id, &wanted, &found.media_type, &mut base64)
                .map_err(cache_error)
        })
        .await?;
        answer_cached(image_id, cached)
    }

    async fn image_data(&self, query: ImageQuery) -> Result<ImageData, RpcError> {
        let path = self
            .file_of(&query.id)
            .await?
            .ok_or_else(|| RpcError::not_found("the session has no transcript yet"))?;
        let id = query.image_id.clone();
        let found = blocking(move || {
            transcript::find_image(&path, &id)
                .map_err(|err| RpcError::internal(format!("cannot read the transcript: {err}")))
        })
        .await?
        .ok_or_else(|| {
            RpcError::not_found(format!(
                "no embedded picture {} in the transcript",
                query.image_id
            ))
        })?;
        // Base64 may be wrapped; the line breaks would be escaped in the
        // answer and make it larger than the picture says.
        let mut data = found.base64;
        data.retain(|c| !c.is_ascii_whitespace());
        let bytes = navak_agents::image::decoded_len(&data);
        if bytes > MAX_IMAGE_BYTES || data.len() + ENVELOPE_BYTES > DEFAULT_MAX_FRAME_BYTES {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                format!(
                    "the picture is {bytes} bytes; one answer carries at most {MAX_IMAGE_BYTES}"
                ),
            ));
        }
        Ok(ImageData {
            image_id: query.image_id,
            media_type: found.media_type,
            data,
        })
    }
}

/// The message uuid and index of a user message's picture, `u:<uuid>:<n>`.
fn user_picture(image_id: &str) -> Option<(&str, usize)> {
    let rest = image_id.strip_prefix("u:")?;
    let (uuid, index) = rest.rsplit_once(':')?;
    Some((uuid, index.parse().ok()?))
}

fn answer_cached(image_id: String, cached: CachedImage) -> Result<ImageFile, RpcError> {
    answer_file(image_id, cached.media_type, &cached.path, cached.bytes)
}

fn answer_file(
    image_id: String,
    media_type: String,
    path: &Path,
    bytes: u64,
) -> Result<ImageFile, RpcError> {
    // A client resolves a relative path against its own directory, not ours.
    if !path.is_absolute() {
        return Err(RpcError::internal("the picture's path is not absolute"));
    }
    let path = path
        .to_str()
        .ok_or_else(|| RpcError::internal("the picture's path is not valid Unicode"))?
        .to_owned();
    Ok(ImageFile {
        image_id,
        media_type,
        path,
        bytes,
    })
}

fn cache_error(err: FeedImageError) -> RpcError {
    let code = match &err {
        FeedImageError::TooLarge { .. } => ErrorCode::TooLarge,
        FeedImageError::NoSession => ErrorCode::NotFound,
        FeedImageError::BadData | FeedImageError::Redirected | FeedImageError::Io(_) => {
            ErrorCode::Internal
        }
    };
    RpcError::new(code, err.to_string())
}

/// The protocol's error for a page that could not be read.
fn history_error(err: HistoryError) -> RpcError {
    let code = match &err {
        HistoryError::BadCursor(_) => ErrorCode::BadRequest,
        HistoryError::Stale(_) => ErrorCode::Conflict,
        HistoryError::Unavailable(_) => ErrorCode::Unavailable,
        HistoryError::Read(_) => ErrorCode::Internal,
    };
    RpcError::new(code, err.to_string())
}

/// A tool's output cut so the answer fits one frame. The preview limit is
/// in bytes of text, but the frame holds the escaped JSON, which for
/// backslashes, quotes or control characters is up to six times longer; the
/// cut is halved until the escaped text fits.
fn fit_output(full: String) -> (String, Option<navak_core::event::Truncation>) {
    let room = DEFAULT_MAX_FRAME_BYTES - ENVELOPE_BYTES;
    let (mut head, mut tail) = (MAX_TOOL_OUTPUT_BYTES / 4 * 3, MAX_TOOL_OUTPUT_BYTES / 4);
    loop {
        let (content, truncated) = shorten(full.clone(), head, tail);
        let escaped = serde_json::to_string(&content).map_or(usize::MAX, |s| s.len());
        if escaped <= room || head + tail < 1024 {
            // Below 1 KiB the text always fits: one byte escapes to at
            // most six.
            return (content, truncated);
        }
        head /= 2;
        tail /= 2;
    }
}

/// File reading stays off the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| RpcError::internal(format!("transcript reader failed: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_errors_should_keep_the_codes_clients_act_on() {
        let codes: Vec<ErrorCode> = [
            HistoryError::BadCursor("x".to_owned()),
            HistoryError::Stale("reload"),
            HistoryError::Unavailable("codex".to_owned()),
            HistoryError::Read("disk".to_owned()),
        ]
        .into_iter()
        .map(|err| history_error(err).code)
        .collect();

        assert_eq!(
            codes,
            [
                ErrorCode::BadRequest,
                ErrorCode::Conflict,
                ErrorCode::Unavailable,
                ErrorCode::Internal
            ]
        );
    }
}

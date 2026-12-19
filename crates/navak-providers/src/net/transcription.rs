//! A voice message sent to the speech endpoint chosen by its owner.

use reqwest::multipart::{Form, Part};
use serde::Deserialize;

use super::{BoundKey, Compat, Endpoint, NetClient, authorize, valid_model_id};

const MAX_AUDIO: usize = 20 * 1024 * 1024;
const MAX_RESPONSE: usize = 64 * 1024;

/// Speech recognition errors contain neither audio, credentials nor server-supplied text.
#[derive(Debug, thiserror::Error)]
pub enum TranscriptionError {
    /// Origin, protocol, key or model cannot be used for this request.
    #[error("invalid speech provider or credential")]
    Route,
    /// The audio is missing, too large, or not an Ogg file.
    #[error("unsupported voice message")]
    Audio,
    /// The server did not answer, refused the request or returned an invalid transcript.
    #[error("the speech provider could not transcribe this message")]
    Response,
}

impl NetClient {
    /// Transcribes one in-memory Telegram voice message with an origin-bound provider key.
    ///
    /// # Errors
    /// Returns a fixed error class on invalid input or an unsuccessful provider response.
    pub async fn transcribe_ogg(
        &self,
        endpoint: &Endpoint,
        key: &BoundKey,
        model: &str,
        audio: Vec<u8>,
    ) -> Result<String, TranscriptionError> {
        let base = endpoint.base_url();
        if endpoint.compat() != Compat::OpenAiResponses
            || !(base.is_https() || base.is_loopback())
            || key.origin() != endpoint.origin()
            || !valid_model_id(model)
        {
            return Err(TranscriptionError::Route);
        }
        if !audio.starts_with(b"OggS") || audio.len() > MAX_AUDIO {
            return Err(TranscriptionError::Audio);
        }
        let file = Part::bytes(audio)
            .file_name("voice.ogg")
            .mime_str("audio/ogg")
            .map_err(|_| TranscriptionError::Audio)?;
        let form = Form::new()
            .text("model", model.to_owned())
            .text("response_format", "json")
            .part("file", file);
        let url = base
            .join("/audio/transcriptions")
            .map_err(|_| TranscriptionError::Route)?;
        let request = self
            .client_for(base)
            .post(url)
            .timeout(std::time::Duration::from_secs(90))
            .multipart(form);
        let mut response = authorize(request, endpoint, key.secret())
            .ok_or(TranscriptionError::Route)?
            .send()
            .await
            .map_err(|_| TranscriptionError::Response)?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            return Err(TranscriptionError::Response);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| TranscriptionError::Response)?
        {
            if chunk.len() > MAX_RESPONSE - body.len() {
                return Err(TranscriptionError::Response);
            }
            body.extend_from_slice(&chunk);
        }
        #[derive(Deserialize)]
        struct Transcript {
            text: String,
        }
        let transcript: Transcript =
            serde_json::from_slice(&body).map_err(|_| TranscriptionError::Response)?;
        if transcript.text.trim().is_empty() {
            return Err(TranscriptionError::Response);
        }
        Ok(transcript.text)
    }
}

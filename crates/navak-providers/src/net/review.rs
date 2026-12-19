//! A single diff-only review sent to the confirmed Responses endpoint.

use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use reqwest::{
    RequestBuilder, StatusCode,
    header::{CONTENT_LENGTH, CONTENT_TYPE},
};
use serde_json::{Value, json};

use super::{BoundKey, Compat, Endpoint, NetClient, authorize, valid_model_id};

/// Largest JSON envelope accepted, including reasoning and usage metadata.
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// A single use, origin-bound POST. The request contains a credential.
pub struct ResponsesReview {
    request: RequestBuilder,
    model: String,
}

/// Fixed error classes. The prompt, credential and provider's answer stay private.
#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    /// The chosen route or its credential cannot be used.
    #[error("invalid review provider or credential")]
    Route,
    /// The request exceeded the review's deadline.
    #[error("the review request timed out")]
    TimedOut,
    /// The response exceeded its size limit.
    #[error("the review response is too large")]
    TooLarge,
    /// The endpoint refused the model or the response format, or answered differently.
    #[error("the provider did not return a completed text review for the chosen model")]
    Incompatible,
    /// The endpoint could not be reached or returned an unsuccessful status.
    #[error("the review request failed")]
    Request,
}

impl NetClient {
    /// Binds a review request to its exact endpoint, credential and selected model.
    ///
    /// # Errors
    /// Returns [`ReviewError::Route`] if these cannot be used together.
    pub fn prepare_review(
        &self,
        endpoint: &Endpoint,
        key: &BoundKey,
        model: &str,
    ) -> Result<ResponsesReview, ReviewError> {
        if endpoint.compat() != Compat::OpenAiResponses
            || key.origin() != endpoint.origin()
            || !valid_model_id(model)
        {
            return Err(ReviewError::Route);
        }
        let url = endpoint.check_url().map_err(|_| ReviewError::Route)?;
        let request = self.client_for(endpoint.base_url()).post(url);
        let request = authorize(request, endpoint, key.secret()).ok_or(ReviewError::Route)?;
        Ok(ResponsesReview {
            request,
            model: model.to_owned(),
        })
    }
}

impl ResponsesReview {
    /// Sends only the supplied masked prompt and schema. The provider has no tools or
    /// conversation history. Dropping this future cancels the local request.
    /// `submitted` releases the launch lock when the transport takes the entire
    /// prompt for upload, so a slow provider cannot hold configuration changes
    /// while it generates the answer.
    ///
    /// # Errors
    /// Returns a fixed failure class; error bodies and URLs never reach the caller.
    pub async fn send(
        self,
        prompt: String,
        schema: Value,
        timeout: Duration,
        max_answer_bytes: usize,
        submitted: impl FnOnce() + Send + Sync + 'static,
    ) -> Result<String, ReviewError> {
        let body = json!({
            "model": self.model, "input": prompt, "store": false, "stream": false,
            "tools": [], "tool_choice": "none",
            "text": {"format": {"type": "json_schema", "name": "review", "strict": true, "schema": schema}},
        });
        let bytes = Bytes::from(body.to_string());
        let length = bytes.len();
        let mut submitted = Some(submitted);
        // One data frame. A failed or cancelled connect also drops the captured lock.
        let upload = Full::new(bytes).map_frame(move |frame| {
            if let Some(release) = submitted.take() {
                release();
            }
            frame
        });
        let mut response = self
            .request
            .timeout(timeout)
            .header(CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, length)
            .body(reqwest::Body::wrap(upload))
            .send()
            .await
            .map_err(request_error)?;
        if !response.status().is_success() {
            return Err(match response.status() {
                StatusCode::BAD_REQUEST
                | StatusCode::NOT_FOUND
                | StatusCode::UNPROCESSABLE_ENTITY => ReviewError::Incompatible,
                _ => ReviewError::Request,
            });
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
        {
            return Err(ReviewError::TooLarge);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(request_error)? {
            if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
                return Err(ReviewError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        let value = serde_json::from_slice(&bytes).map_err(|_| ReviewError::Incompatible)?;
        final_text(&value, &self.model, max_answer_bytes)
    }
}

fn request_error(err: reqwest::Error) -> ReviewError {
    if err.is_timeout() {
        ReviewError::TimedOut
    } else {
        ReviewError::Request
    }
}

fn final_text(response: &Value, model: &str, max_bytes: usize) -> Result<String, ReviewError> {
    if response["object"] != "response"
        || response["status"] != "completed"
        || response["model"] != model
    {
        return Err(ReviewError::Incompatible);
    }
    let items = response["output"]
        .as_array()
        .ok_or(ReviewError::Incompatible)?;
    let mut answer = None;
    for item in items {
        match item["type"].as_str() {
            Some("reasoning") => continue,
            Some("message") if item["role"] == "assistant" && item["status"] == "completed" => {}
            _ => return Err(ReviewError::Incompatible),
        }
        if item["phase"] == "commentary" {
            continue;
        }
        if answer.is_some() || !(item["phase"].is_null() || item["phase"] == "final_answer") {
            return Err(ReviewError::Incompatible);
        }
        let mut text = String::new();
        for part in item["content"]
            .as_array()
            .ok_or(ReviewError::Incompatible)?
        {
            if part["type"] != "output_text" {
                return Err(ReviewError::Incompatible);
            }
            let part = part["text"].as_str().ok_or(ReviewError::Incompatible)?;
            if part.len() > max_bytes - text.len() {
                return Err(ReviewError::TooLarge);
            }
            text.push_str(part);
        }
        if text.trim().is_empty() {
            return Err(ReviewError::Incompatible);
        }
        answer = Some(text);
    }
    answer.ok_or(ReviewError::Incompatible)
}

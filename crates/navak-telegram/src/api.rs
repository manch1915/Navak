//! The Bot API client: JSON bodies over HTTPS POST, one method per call Navak makes.

use std::fmt;
use std::sync::Once;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::error::ApiError;
use crate::filter::{FilteredKeyboard, FilteredText};
use crate::split::{MAX_TEXT_UNITS, utf16_len};
use crate::token::{BotToken, scrub};
use crate::types::{BotCommand, Envelope, File, Message, Update, User};

/// The public Bot API server.
pub const DEFAULT_BASE_URL: &str = "https://api.telegram.org";

/// Largest file the Bot API lets a bot download (20 MB).
pub const MAX_DOWNLOAD_BYTES: u64 = 20 * 1024 * 1024;

/// Longest error description kept from a reply, in characters.
const MAX_DESCRIPTION_CHARS: usize = 200;

/// Longest `retry_after` honoured; a larger value is treated as this.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);

/// Client settings.
#[derive(Debug, Clone)]
pub struct ApiConfig {
    /// Server address without a trailing slash; [`DEFAULT_BASE_URL`] outside tests.
    pub base_url: String,
    /// Refuse plain HTTP (on outside tests).
    pub require_https: bool,
    /// Timeout of every call except `getUpdates`, which uses the poll timeout plus slack.
    pub request_timeout: Duration,
    /// Largest JSON reply read.
    pub max_reply_bytes: u64,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            require_https: true,
            request_timeout: Duration::from_secs(30),
            max_reply_bytes: 8 * 1024 * 1024,
        }
    }
}

/// A Bot API client for one bot.
///
/// Every message is sent as plain text (no `parse_mode`, so nothing in it is markup and
/// nothing needs escaping), with `protect_content` and without link previews.
/// [`Debug`](fmt::Debug) shows the server address, never the token.
#[derive(Clone)]
pub struct BotApi {
    client: reqwest::Client,
    base: String,
    token: BotToken,
    config: ApiConfig,
}

impl fmt::Debug for BotApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotApi")
            .field("base", &self.base)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl BotApi {
    /// A client with the default HTTP settings ([`BotApi::client_builder`]).
    ///
    /// # Errors
    /// [`ApiError::Url`] for an unusable base address, [`ApiError::Client`] when the HTTP
    /// client cannot be built.
    pub fn new(token: BotToken, config: ApiConfig) -> Result<Self, ApiError> {
        Self::with_client_builder(Self::client_builder(), token, config)
    }

    /// A client around a builder configured elsewhere (a proxy, or no proxy in tests).
    /// The HTTPS rule and the no-redirect policy are applied here in any case: a redirect
    /// would repeat the token-bearing request to another address.
    ///
    /// # Errors
    /// As [`BotApi::new`].
    pub fn with_client_builder(
        builder: reqwest::ClientBuilder,
        token: BotToken,
        config: ApiConfig,
    ) -> Result<Self, ApiError> {
        ensure_crypto_provider();
        let base = config.base_url.trim_end_matches('/').to_owned();
        let parsed = reqwest::Url::parse(&base).map_err(|e| ApiError::Url(e.to_string()))?;
        match parsed.scheme() {
            "https" => {}
            "http" if !config.require_https => {}
            other => return Err(ApiError::Url(format!("scheme {other} is not allowed"))),
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(ApiError::Url("the base address has a query".into()));
        }
        let client = builder
            .https_only(config.require_https)
            .redirect(reqwest::redirect::Policy::none())
            // A non-idempotent send is one HTTP attempt. The dispatcher owns retries.
            .retry(reqwest::retry::never())
            .build()
            .map_err(|e| ApiError::Client(scrub(&token, &e.without_url().to_string())))?;
        Ok(Self {
            client,
            base,
            token,
            config,
        })
    }

    /// The HTTP settings [`BotApi::new`] uses: rustls with `ring`, a connect timeout and
    /// no client-wide read timeout (each call sets its own).
    pub fn client_builder() -> reqwest::ClientBuilder {
        ensure_crypto_provider();
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .user_agent(concat!("Navak/", env!("CARGO_PKG_VERSION")))
    }

    /// The settings in use.
    pub fn config(&self) -> &ApiConfig {
        &self.config
    }

    /// `getMe`: the bot's own account.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn get_me(&self) -> Result<User, ApiError> {
        self.call("getMe", &json!({}), self.config.request_timeout)
            .await
    }

    /// `getUpdates` with long polling. The HTTP timeout is `timeout_secs + slack`, so a
    /// connection that silently died (sleep, network change) is dropped by the client.
    ///
    /// # Errors
    /// Any [`ApiError`]; [`ApiError::Conflict`] when another client polls with the token.
    pub async fn get_updates(
        &self,
        offset: Option<i64>,
        limit: u8,
        timeout_secs: u32,
        allowed_updates: &[&str],
        slack: Duration,
    ) -> Result<Vec<Update>, ApiError> {
        let mut body = json!({
            "limit": limit.clamp(1, 100),
            "timeout": timeout_secs,
            "allowed_updates": allowed_updates,
        });
        if let Some(offset) = offset {
            body["offset"] = json!(offset);
        }
        let http_timeout = Duration::from_secs(u64::from(timeout_secs)) + slack;
        self.call("getUpdates", &body, http_timeout).await
    }

    /// `sendMessage` as plain text, protected from forwarding, without link previews.
    /// Text and labels must have passed a [`TextFilter`](crate::TextFilter); a raw `&str` is
    /// refused at compile time:
    ///
    /// ```compile_fail
    /// # async fn f(api: &navak_telegram::BotApi) {
    /// let _ = api.send_message(1, "raw text", None, false).await;
    /// # }
    /// ```
    ///
    /// # Errors
    /// [`ApiError::EmptyText`] for a blank text; [`ApiError::Api`] with code 400 for a text
    /// over [`MAX_TEXT_UNITS`]; any other [`ApiError`].
    pub async fn send_message(
        &self,
        chat_id: i64,
        text: &FilteredText,
        keyboard: Option<&FilteredKeyboard>,
        silent: bool,
    ) -> Result<Message, ApiError> {
        let text = text.as_str();
        check_text(text)?;
        let mut body = json!({
            "chat_id": chat_id,
            "text": text,
            "protect_content": true,
            "disable_notification": silent,
            "link_preview_options": { "is_disabled": true },
        });
        if let Some(keyboard) = keyboard {
            body["reply_markup"] = json!(keyboard.as_keyboard());
        }
        self.call("sendMessage", &body, self.config.request_timeout)
            .await
    }

    /// `editMessageText` as plain text. `keyboard: None` removes the buttons. An edit that
    /// changes nothing counts as success.
    ///
    /// ```compile_fail
    /// # async fn f(api: &navak_telegram::BotApi) {
    /// let _ = api.edit_message_text(1, 2, "raw text", None).await;
    /// # }
    /// ```
    ///
    /// # Errors
    /// As [`BotApi::send_message`].
    pub async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &FilteredText,
        keyboard: Option<&FilteredKeyboard>,
    ) -> Result<(), ApiError> {
        let text = text.as_str();
        check_text(text)?;
        let empty = FilteredKeyboard::empty();
        let body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": text,
            "link_preview_options": { "is_disabled": true },
            "reply_markup": keyboard.unwrap_or(&empty).as_keyboard(),
        });
        self.call_ignoring_unmodified("editMessageText", &body)
            .await
    }

    /// `editMessageReplyMarkup`: replaces the buttons; `None` removes them.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn edit_message_reply_markup(
        &self,
        chat_id: i64,
        message_id: i64,
        keyboard: Option<&FilteredKeyboard>,
    ) -> Result<(), ApiError> {
        let empty = FilteredKeyboard::empty();
        let body = json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "reply_markup": keyboard.unwrap_or(&empty).as_keyboard(),
        });
        self.call_ignoring_unmodified("editMessageReplyMarkup", &body)
            .await
    }

    /// `answerCallbackQuery`: stops the client's progress indicator, with an optional
    /// short notice (cut to 200 characters).
    ///
    /// ```compile_fail
    /// # async fn f(api: &navak_telegram::BotApi) {
    /// let _ = api.answer_callback_query("q", Some("raw text")).await;
    /// # }
    /// ```
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn answer_callback_query(
        &self,
        query_id: &str,
        text: Option<&FilteredText>,
    ) -> Result<(), ApiError> {
        let mut body = json!({ "callback_query_id": query_id });
        if let Some(text) = text
            .map(FilteredText::as_str)
            .filter(|t| !t.trim().is_empty())
        {
            body["text"] = json!(text.chars().take(200).collect::<String>());
        }
        self.call::<bool>("answerCallbackQuery", &body, self.config.request_timeout)
            .await
            .map(drop)
    }

    /// `deleteMessage`.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<(), ApiError> {
        let body = json!({ "chat_id": chat_id, "message_id": message_id });
        self.call::<bool>("deleteMessage", &body, self.config.request_timeout)
            .await
            .map(drop)
    }

    /// `setMyCommands` for the default scope.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn set_my_commands(&self, commands: &[BotCommand]) -> Result<(), ApiError> {
        let body = json!({ "commands": commands });
        self.call::<bool>("setMyCommands", &body, self.config.request_timeout)
            .await
            .map(drop)
    }

    /// `setMySettings` (Bot API 10.5): forbids adding the bot to groups and keeps privacy
    /// mode on. Other settings stay as they are.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn forbid_groups(&self) -> Result<(), ApiError> {
        let body = json!({ "can_join_groups": false, "can_read_all_group_messages": false });
        self.call::<bool>("setMySettings", &body, self.config.request_timeout)
            .await
            .map(drop)
    }

    /// `leaveChat`: leaves a group, supergroup or channel the bot was added to.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn leave_chat(&self, chat_id: i64) -> Result<(), ApiError> {
        let body = json!({ "chat_id": chat_id });
        self.call::<bool>("leaveChat", &body, self.config.request_timeout)
            .await
            .map(drop)
    }

    /// `getFile`: the download path of a file.
    ///
    /// # Errors
    /// Any [`ApiError`].
    pub async fn get_file(&self, file_id: &str) -> Result<File, ApiError> {
        let body = json!({ "file_id": file_id });
        self.call("getFile", &body, self.config.request_timeout)
            .await
    }

    /// Downloads a file found by [`BotApi::get_file`], reading at most `max_bytes` (and
    /// never more than [`MAX_DOWNLOAD_BYTES`]). The size Telegram announced and the
    /// `Content-Length` are checked before reading, the bytes while reading.
    ///
    /// # Errors
    /// [`ApiError::BadFilePath`] for a missing or unusual path, [`ApiError::FileTooLarge`],
    /// or any transport [`ApiError`].
    pub async fn download_file(&self, file: &File, max_bytes: u64) -> Result<Vec<u8>, ApiError> {
        let limit = max_bytes.min(MAX_DOWNLOAD_BYTES);
        if let Some(size) = file.file_size
            && size > limit
        {
            return Err(ApiError::FileTooLarge { size, limit });
        }
        let path = file.file_path.as_deref().ok_or(ApiError::BadFilePath)?;
        if !is_plain_relative_path(path) {
            return Err(ApiError::BadFilePath);
        }
        let url = format!("{}/file/bot{}/{path}", self.base, self.token.expose());
        let response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| self.transport(e))?;
        let status = response.status();
        if !status.is_success() {
            return Err(ApiError::Api {
                code: status.as_u16(),
                description: status
                    .canonical_reason()
                    .unwrap_or("download failed")
                    .to_owned(),
            });
        }
        self.read_capped(response, limit, |size| ApiError::FileTooLarge {
            size,
            limit,
        })
        .await
    }

    /// One call: POST JSON, read the capped reply, unwrap the envelope.
    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        body: &impl Serialize,
        timeout: Duration,
    ) -> Result<T, ApiError> {
        tracing::trace!(method, "bot api call");
        let bytes = serde_json::to_vec(body).map_err(|e| ApiError::Decode(e.to_string()))?;
        let url = format!("{}/bot{}/{method}", self.base, self.token.expose());
        let response = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(bytes)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| self.transport(e))?;
        let status = response.status();
        let limit = self.config.max_reply_bytes;
        let raw = self
            .read_capped(response, limit, |_| ApiError::TooLarge(limit))
            .await?;
        let envelope: Envelope<T> = match serde_json::from_slice(&raw) {
            Ok(envelope) => envelope,
            Err(e) if status.is_success() || method == "sendMessage" => {
                return Err(ApiError::Decode(self.clean(&e.to_string())));
            }
            // A proxy or server error page that is not JSON: report the status only.
            Err(_) => return Err(self.status_error(status, None, None)),
        };
        // A proxy can replace the HTTP response after a message has already reached
        // Telegram. Only a matching Bot API refusal proves it is safe to try again.
        if method == "sendMessage"
            && (!status.is_success() || !envelope.ok)
            && (envelope.ok
                || status.is_success()
                || envelope.result.is_some()
                || envelope.error_code != Some(status.as_u16())
                || envelope.description.as_deref().is_none_or(str::is_empty))
        {
            return Err(ApiError::Decode("unconfirmed send response".into()));
        }
        if envelope.ok {
            if !status.is_success() {
                return Err(self.status_error(status, None, None));
            }
            return envelope
                .result
                .ok_or_else(|| ApiError::Decode("reply without a result".into()));
        }
        let retry = envelope.parameters.and_then(|p| p.retry_after);
        let code = envelope
            .error_code
            .map_or(status, |c| StatusCode::from_u16(c).unwrap_or(status));
        Err(self.status_error(code, envelope.description.as_deref(), retry))
    }

    async fn call_ignoring_unmodified(
        &self,
        method: &str,
        body: &serde_json::Value,
    ) -> Result<(), ApiError> {
        match self
            .call::<serde_json::Value>(method, body, self.config.request_timeout)
            .await
        {
            Ok(_) => Ok(()),
            Err(ApiError::Api {
                code: 400,
                description,
            }) if description.contains("message is not modified") => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn read_capped(
        &self,
        mut response: reqwest::Response,
        limit: u64,
        too_large: impl Fn(u64) -> ApiError,
    ) -> Result<Vec<u8>, ApiError> {
        let announced = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        if let Some(len) = announced
            && len > limit
        {
            return Err(too_large(len));
        }
        let mut out = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| self.transport(e))? {
            let next = out.len() as u64 + chunk.len() as u64;
            if next > limit {
                return Err(too_large(next));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    fn status_error(
        &self,
        status: StatusCode,
        description: Option<&str>,
        retry_after: Option<u64>,
    ) -> ApiError {
        match status.as_u16() {
            429 => {
                let secs = retry_after.unwrap_or(1).max(1);
                ApiError::RetryAfter(Duration::from_secs(secs).min(MAX_RETRY_AFTER))
            }
            409 => ApiError::Conflict,
            401 => ApiError::Unauthorized,
            code => ApiError::Api {
                code,
                description: self.clean(
                    description
                        .or(status.canonical_reason())
                        .unwrap_or("request failed"),
                ),
            },
        }
    }

    fn transport(&self, e: reqwest::Error) -> ApiError {
        // A connection that was never set up carried no request, so repeating it cannot
        // duplicate anything. Checked before the timeout, which a connect timeout also sets.
        if e.is_connect() {
            return ApiError::Connect(self.clean(&e.without_url().to_string()));
        }
        if e.is_timeout() {
            return ApiError::Timeout;
        }
        ApiError::Network(self.clean(&e.without_url().to_string()))
    }

    /// Scrubbed of the token and shortened.
    fn clean(&self, text: &str) -> String {
        scrub(&self.token, text)
            .chars()
            .take(MAX_DESCRIPTION_CHARS)
            .collect()
    }
}

fn check_text(text: &str) -> Result<(), ApiError> {
    if text.trim().is_empty() {
        return Err(ApiError::EmptyText);
    }
    if utf16_len(text) > MAX_TEXT_UNITS {
        return Err(ApiError::Api {
            code: 400,
            description: "message is too long".into(),
        });
    }
    Ok(())
}

/// `voice/file_0.oga`, not `/x`, `../x`, `a/../b` or anything with a query.
fn is_plain_relative_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.'))
}

/// rustls needs a process-wide crypto provider; `ring` builds with the MSVC toolchain
/// alone. A provider installed earlier by someone else stays.
fn ensure_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_paths_must_be_plain_and_relative() {
        assert!(is_plain_relative_path("voice/file_12.oga"));
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a//b",
            "a?b=1",
            "a\\b",
            "a b",
        ] {
            assert!(!is_plain_relative_path(bad), "{bad}");
        }
    }

    #[test]
    fn plain_http_is_refused_unless_allowed() {
        let token = BotToken::new("1:abcdefghijklmnopqrstuvwxyz").unwrap();
        let config = ApiConfig {
            base_url: "http://127.0.0.1:1".into(),
            ..ApiConfig::default()
        };
        assert!(matches!(
            BotApi::new(token.clone(), config.clone()),
            Err(ApiError::Url(_))
        ));
        let config = ApiConfig {
            require_https: false,
            ..config
        };
        assert!(BotApi::new(token, config).is_ok());
    }
}

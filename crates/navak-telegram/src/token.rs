//! The bot token, kept out of every printed form.

use std::fmt;

/// Shortest secret part accepted after the colon. Real tokens carry 35 characters; the
/// bound only rejects text that is clearly something else.
const MIN_SECRET_LEN: usize = 20;

/// A malformed token. The value itself is never part of the message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    /// Not `<digits>:<letters, digits, '_' or '-'>`.
    #[error("the bot token has the wrong format")]
    Malformed,
}

/// A Telegram bot token (`123456:ABC-...`).
///
/// There is no [`Display`](fmt::Display), and [`Debug`] prints a placeholder: the value
/// can only reach a request URL inside this crate.
#[derive(Clone, PartialEq, Eq)]
pub struct BotToken(String);

impl BotToken {
    /// Checks the shape of `value` and wraps it. Surrounding whitespace is dropped.
    ///
    /// # Errors
    /// [`TokenError::Malformed`] when the value is not `<digits>:<secret>`.
    pub fn new(value: impl Into<String>) -> Result<Self, TokenError> {
        let value: String = value.into();
        let trimmed = value.trim();
        let (id, secret) = trimmed.split_once(':').ok_or(TokenError::Malformed)?;
        let id_ok = !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit());
        let secret_ok = secret.len() >= MIN_SECRET_LEN
            && secret
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !(id_ok && secret_ok) {
            return Err(TokenError::Malformed);
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// The bot's numeric id, the public part before the colon.
    pub fn bot_id(&self) -> Option<i64> {
        self.0.split_once(':').and_then(|(id, _)| id.parse().ok())
    }

    /// The raw value, for building request URLs and for scrubbing text.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for BotToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BotToken(‹hidden›)")
    }
}

/// `text` with every occurrence of the token, and of its secret part alone, replaced.
pub(crate) fn scrub(token: &BotToken, text: &str) -> String {
    let full = token.expose();
    let mut out = text.replace(full, "‹token›");
    if let Some((_, secret)) = full.split_once(':')
        && !secret.is_empty()
    {
        out = out.replace(secret, "‹token›");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALUE: &str = "123456789:AAH-secret_part_0123456789abcdefXYZ";

    #[test]
    fn accepts_the_usual_shape() {
        let token = BotToken::new(format!("  {VALUE}\n")).unwrap();
        assert_eq!(token.bot_id(), Some(123_456_789));
    }

    #[test]
    fn rejects_other_shapes_without_echoing_them() {
        for bad in [
            "",
            "abc",
            "12:short",
            "x1:AAH-secret_part_0123456789",
            "1:has space in it 0123456789",
        ] {
            let err = BotToken::new(bad).unwrap_err();
            assert!(!err.to_string().contains("short"));
        }
    }

    #[test]
    fn debug_hides_the_value() {
        let token = BotToken::new(VALUE).unwrap();
        let printed = format!("{token:?} {:#?}", token);
        assert!(!printed.contains("secret_part"));
        assert!(!printed.contains("123456789"));
    }

    #[test]
    fn scrub_removes_full_and_secret_part() {
        let token = BotToken::new(VALUE).unwrap();
        let text = format!("GET /bot{VALUE}/getMe and AAH-secret_part_0123456789abcdefXYZ alone");
        let clean = scrub(&token, &text);
        assert!(!clean.contains("secret_part"));
    }
}

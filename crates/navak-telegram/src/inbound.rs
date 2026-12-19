//! Turning raw updates into what the engine acts on.
//!
//! Only the owner's private chat gets through: `chat.type == "private"`,
//! `from.id == chat.id`, both equal to the linked owner, the sender not a bot and the
//! message not sent through a bot, a business connection or a guest query. Everything else
//! becomes an [`IgnoreReason`], which carries no text, name or file id, and nobody is
//! answered.

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::access::{Access, CODE_LEN, Candidate, PairingEvent};
use crate::buttons::ButtonKey;
use crate::types::{ChatKind, Message, Update};

/// Metadata of a voice note; the audio is fetched only on request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceMeta {
    /// Id for [`crate::BotApi::get_file`].
    pub file_id: String,
    /// Length in seconds, as the sender's client reported it.
    pub duration: u32,
    /// MIME type, as the sender's client reported it.
    pub mime_type: Option<String>,
    /// Size in bytes.
    pub file_size: Option<u64>,
}

/// Something the owner sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Inbound {
    /// `/name args` (a `@botname` suffix is dropped). `name` is lower-case ASCII.
    Command {
        /// Message id.
        message_id: i64,
        /// Server time, Unix seconds.
        date: i64,
        /// Command name without `/`.
        name: String,
        /// The rest of the text, trimmed.
        args: String,
    },
    /// Plain text for a session.
    Text {
        /// Message id.
        message_id: i64,
        /// Server time, Unix seconds.
        date: i64,
        /// The text.
        text: String,
        /// The bot message this replies to, if any.
        reply_to: Option<i64>,
    },
    /// A message the owner forwarded: someone else wrote it. Never a command; it reaches a
    /// session only through an explicit "send as is".
    Forwarded {
        /// Message id.
        message_id: i64,
        /// Server time, Unix seconds.
        date: i64,
        /// The forwarded text, if it had any.
        text: Option<String>,
    },
    /// A voice note; only metadata, nothing is downloaded or transcribed here.
    Voice {
        /// Message id.
        message_id: i64,
        /// Server time, Unix seconds.
        date: i64,
        /// The file.
        voice: VoiceMeta,
    },
    /// A press of one of the bot's buttons. Resolve `key` with [`crate::Buttons::resolve`]
    /// and always answer `query_id`.
    Button {
        /// Id for `answerCallbackQuery`.
        query_id: String,
        /// The message holding the button.
        message_id: i64,
        /// The pressed key.
        key: ButtonKey,
    },
}

/// Why an update was dropped. Holds no content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IgnoreReason {
    /// From an account other than the owner.
    Stranger,
    /// From a group, supergroup, channel or another chat that is not private.
    NotPrivate,
    /// Sent by a bot, through a bot, on behalf of a chat, or via a business or guest path.
    Indirect,
    /// No account is linked and no code is out.
    NotLinked,
    /// A kind of update or message Navak does not act on.
    Unsupported,
    /// A button press with data Navak never issued.
    Malformed,
}

/// What an update was classified as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Accepted {
    /// From the owner.
    Owner(Inbound),
    /// A pairing attempt in a private chat while a code is out.
    Pairing(PairingEvent),
    /// The bot was added to a group or channel: leave it (`leaveChat`).
    Leave {
        /// The chat to leave.
        chat_id: i64,
    },
    /// Dropped without an answer.
    Ignored(IgnoreReason),
    /// From the owner, but older than the allowed age (see
    /// [`crate::PollConfig::max_message_age`]): not to be acted on as if it were new. Button
    /// presses never come here; their keys are one-time and expire on their own.
    Stale(Inbound),
}

impl Inbound {
    /// Server time of the message, for everything but button presses.
    pub fn date(&self) -> Option<i64> {
        match self {
            Self::Command { date, .. }
            | Self::Text { date, .. }
            | Self::Forwarded { date, .. }
            | Self::Voice { date, .. } => Some(*date),
            Self::Button { .. } => None,
        }
    }
}

/// Turns an owner's message older than `max_age` (Telegram's `date` against `now_unix`)
/// into [`Accepted::Stale`]. A date in the future (clock skew) counts as fresh.
pub fn mark_stale(accepted: Accepted, now_unix: i64, max_age: std::time::Duration) -> Accepted {
    let max_age = i64::try_from(max_age.as_secs()).unwrap_or(i64::MAX);
    match accepted {
        Accepted::Owner(inbound)
            if inbound
                .date()
                .is_some_and(|date| now_unix.saturating_sub(date) > max_age) =>
        {
            Accepted::Stale(inbound)
        }
        other => other,
    }
}

/// Classifies one update against the pairing state. A pairing attempt changes `access`
/// (the code is used up or a wrong try is counted).
pub fn classify(update: &Update, access: &mut Access, now: Instant) -> Accepted {
    if let Some(message) = &update.message {
        return classify_message(message, access, now);
    }
    if let Some(query) = &update.callback_query {
        let Some(owner) = access.owner() else {
            return Accepted::Ignored(IgnoreReason::NotLinked);
        };
        let Some(message) = &query.message else {
            return Accepted::Ignored(IgnoreReason::Unsupported);
        };
        if message.chat.kind != ChatKind::Private {
            return Accepted::Ignored(IgnoreReason::NotPrivate);
        }
        if query.from.is_bot {
            return Accepted::Ignored(IgnoreReason::Indirect);
        }
        if query.from.id != owner.user_id || message.chat.id != owner.chat_id {
            return Accepted::Ignored(IgnoreReason::Stranger);
        }
        let Some(key) = query.data.as_deref().and_then(ButtonKey::parse) else {
            return Accepted::Ignored(IgnoreReason::Malformed);
        };
        return Accepted::Owner(Inbound::Button {
            query_id: query.id.clone(),
            message_id: message.message_id,
            key,
        });
    }
    if let Some(member) = &update.my_chat_member {
        return match member.chat.kind {
            ChatKind::Private => Accepted::Ignored(IgnoreReason::Unsupported),
            _ => Accepted::Leave {
                chat_id: member.chat.id,
            },
        };
    }
    if update.channel_post.is_some() {
        return Accepted::Ignored(IgnoreReason::NotPrivate);
    }
    Accepted::Ignored(IgnoreReason::Unsupported)
}

fn classify_message(message: &Message, access: &mut Access, now: Instant) -> Accepted {
    if message.chat.kind != ChatKind::Private || message.chat.is_direct_messages {
        return Accepted::Ignored(IgnoreReason::NotPrivate);
    }
    let Some(from) = &message.from else {
        return Accepted::Ignored(IgnoreReason::Indirect);
    };
    if from.is_bot
        || message.sender_chat.is_some()
        || message.via_bot.is_some()
        || message.guest_query_id.is_some()
        || message.business_connection_id.is_some()
        || message.is_automatic_forward
    {
        return Accepted::Ignored(IgnoreReason::Indirect);
    }
    if from.id != message.chat.id {
        return Accepted::Ignored(IgnoreReason::Stranger);
    }
    let forwarded = message.forward_origin.is_some();
    let Some(owner) = access.owner() else {
        if forwarded || !access.code_pending(now) {
            return Accepted::Ignored(IgnoreReason::NotLinked);
        }
        let Some(attempt) = message.text.as_deref().and_then(pairing_attempt) else {
            return Accepted::Ignored(IgnoreReason::NotLinked);
        };
        let candidate = Candidate {
            user_id: from.id,
            chat_id: message.chat.id,
            first_name: from.first_name.clone(),
            username: from.username.clone(),
        };
        return match access.try_code(candidate, attempt, now) {
            Some(event) => Accepted::Pairing(event),
            None => Accepted::Ignored(IgnoreReason::NotLinked),
        };
    };
    if from.id != owner.user_id || message.chat.id != owner.chat_id {
        return Accepted::Ignored(IgnoreReason::Stranger);
    }
    let (message_id, date) = (message.message_id, message.date);
    if forwarded {
        return Accepted::Owner(Inbound::Forwarded {
            message_id,
            date,
            text: message.text.clone(),
        });
    }
    if let Some(voice) = &message.voice {
        return Accepted::Owner(Inbound::Voice {
            message_id,
            date,
            voice: VoiceMeta {
                file_id: voice.file_id.clone(),
                duration: voice.duration,
                mime_type: voice.mime_type.clone(),
                file_size: voice.file_size,
            },
        });
    }
    let Some(text) = &message.text else {
        return Accepted::Ignored(IgnoreReason::Unsupported);
    };
    if let Some((name, args)) = parse_command(text) {
        return Accepted::Owner(Inbound::Command {
            message_id,
            date,
            name,
            args,
        });
    }
    if message.external_reply.is_some()
        || message
            .reply_to_message
            .as_ref()
            .and_then(|r| r.chat.as_ref())
            .is_some_and(|chat| chat.id != owner.chat_id)
    {
        return Accepted::Ignored(IgnoreReason::Unsupported);
    }
    Accepted::Owner(Inbound::Text {
        message_id,
        date,
        text: text.clone(),
        reply_to: message.reply_to_message.as_ref().map(|r| r.message_id),
    })
}

/// `/start CODE` or a bare word of the code's length; anything else is not counted as an attempt,
/// so ordinary chatter from a stranger cannot burn the owner's code.
fn pairing_attempt(text: &str) -> Option<&str> {
    let text = text.trim();
    let (candidate, lengths) = match text.strip_prefix("/start") {
        Some(rest) => {
            let rest = rest.strip_prefix('@').map_or(rest, |r| {
                r.split_once(char::is_whitespace).map_or("", |(_, a)| a)
            });
            (rest.trim(), 4..=16)
        }
        None => (text, CODE_LEN..=CODE_LEN),
    };
    let shaped =
        lengths.contains(&candidate.len()) && candidate.bytes().all(|b| b.is_ascii_alphanumeric());
    shaped.then_some(candidate)
}

/// `/name[@bot] args` with a valid command name.
fn parse_command(text: &str) -> Option<(String, String)> {
    let rest = text.strip_prefix('/')?;
    let (head, args) = rest
        .split_once(char::is_whitespace)
        .map_or((rest, ""), |(h, a)| (h, a));
    let name = head.split_once('@').map_or(head, |(n, _)| n);
    let valid = (1..=32).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    valid.then(|| (name.to_ascii_lowercase(), args.trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_parsed() {
        assert_eq!(
            parse_command("/Sessions@navak_bot  all "),
            Some(("sessions".into(), "all".into()))
        );
        assert_eq!(parse_command("/s"), Some(("s".into(), String::new())));
        assert_eq!(parse_command("/"), None);
        assert_eq!(parse_command("/ä"), None);
        assert_eq!(parse_command("hello"), None);
    }

    #[test]
    fn pairing_attempts_are_recognised() {
        assert_eq!(pairing_attempt("/start ABCD2345"), Some("ABCD2345"));
        assert_eq!(
            pairing_attempt("/start@navak_bot ABCD2345"),
            Some("ABCD2345")
        );
        assert_eq!(pairing_attempt(" abcd2345 "), Some("abcd2345"));
        assert_eq!(pairing_attempt("/start"), None);
        assert_eq!(pairing_attempt("hi"), None);
        assert_eq!(pairing_attempt("hello"), None);
        assert_eq!(pairing_attempt("hello there"), None);
    }
}

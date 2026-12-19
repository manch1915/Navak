//! The Bot API objects Navak reads and writes (Bot API 10.5). Fields Navak does not use are
//! skipped when reading.

use std::fmt;

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};

/// An incoming update. At most one of the optional fields is present; an update of a kind
/// not listed here has none of them.
#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    /// Sequential id; the next `getUpdates` asks for `offset = update_id + 1`.
    pub update_id: i64,
    /// A new message.
    #[serde(default)]
    pub message: Option<Message>,
    /// An edited message (not acted on).
    #[serde(default)]
    pub edited_message: Option<IgnoredAny>,
    /// A channel post (not acted on).
    #[serde(default)]
    pub channel_post: Option<IgnoredAny>,
    /// A press of an inline button.
    #[serde(default)]
    pub callback_query: Option<CallbackQuery>,
    /// The bot's own membership changed in a chat.
    #[serde(default)]
    pub my_chat_member: Option<ChatMemberUpdated>,
}

/// A Telegram user or bot.
#[derive(Clone, Deserialize, PartialEq, Eq)]
pub struct User {
    /// Unique id.
    pub id: i64,
    /// Whether this is a bot.
    #[serde(default)]
    pub is_bot: bool,
    /// First name.
    #[serde(default)]
    pub first_name: String,
    /// Last name.
    #[serde(default)]
    pub last_name: Option<String>,
    /// `@username` without the `@`.
    #[serde(default)]
    pub username: Option<String>,
}

impl fmt::Debug for User {
    // Names are left out: a stranger's name must not reach a log through a debug print.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("User")
            .field("id", &self.id)
            .field("is_bot", &self.is_bot)
            .finish_non_exhaustive()
    }
}

/// Kind of a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatKind {
    /// A one-to-one chat with the bot.
    Private,
    /// A basic group.
    Group,
    /// A supergroup.
    Supergroup,
    /// A channel.
    Channel,
    /// A kind added to the Bot API later.
    #[serde(other)]
    Other,
}

/// A chat.
#[derive(Clone, Deserialize, PartialEq, Eq)]
pub struct Chat {
    /// Unique id; in a private chat equal to the user's id.
    pub id: i64,
    /// Kind of chat.
    #[serde(rename = "type")]
    pub kind: ChatKind,
    /// First name of the other party in a private chat.
    #[serde(default)]
    pub first_name: Option<String>,
    /// Username, when there is one.
    #[serde(default)]
    pub username: Option<String>,
    /// Whether this is the direct messages chat of a channel.
    #[serde(default)]
    pub is_direct_messages: bool,
}

impl fmt::Debug for Chat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chat")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// The message a reply points to; only its id is read.
#[derive(Debug, Clone, Deserialize)]
pub struct ReplyRef {
    /// Id of the replied-to message.
    pub message_id: i64,
    /// Private chat containing the original message, when included.
    #[serde(default)]
    pub chat: Option<Chat>,
}

/// A message.
#[derive(Clone, Deserialize)]
pub struct Message {
    /// Id inside the chat.
    pub message_id: i64,
    /// Sender; empty for channel posts.
    #[serde(default)]
    pub from: Option<User>,
    /// Set when the message was sent on behalf of a chat.
    #[serde(default)]
    pub sender_chat: Option<Chat>,
    /// Server time of sending, Unix seconds.
    #[serde(default)]
    pub date: i64,
    /// The chat.
    pub chat: Chat,
    /// Set for forwarded messages: someone else wrote the text.
    #[serde(default)]
    pub forward_origin: Option<IgnoredAny>,
    /// Set for channel posts forwarded into a discussion group.
    #[serde(default)]
    pub is_automatic_forward: bool,
    /// Bot through which the message was sent (inline mode).
    #[serde(default)]
    pub via_bot: Option<User>,
    /// Set for guest-bot messages from chats the bot is not in.
    #[serde(default)]
    pub guest_query_id: Option<String>,
    /// Set for messages of a connected business account.
    #[serde(default)]
    pub business_connection_id: Option<String>,
    /// The message this one replies to.
    #[serde(default)]
    pub reply_to_message: Option<Box<ReplyRef>>,
    /// Reply whose target is external to this chat or topic.
    #[serde(default)]
    pub external_reply: Option<IgnoredAny>,
    /// Text of a text message.
    #[serde(default)]
    pub text: Option<String>,
    /// A voice note.
    #[serde(default)]
    pub voice: Option<Voice>,
}

impl fmt::Debug for Message {
    // The text is left out: it may come from a stranger and must not be logged.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("message_id", &self.message_id)
            .field("chat", &self.chat)
            .field("from", &self.from)
            .field("text_len", &self.text.as_ref().map(String::len))
            .field("voice", &self.voice.is_some())
            .finish_non_exhaustive()
    }
}

/// A voice note (OGG/Opus).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Voice {
    /// Id for `getFile`.
    pub file_id: String,
    /// Stable id of the file.
    #[serde(default)]
    pub file_unique_id: String,
    /// Length in seconds, as the sender's client reported it.
    #[serde(default)]
    pub duration: u32,
    /// MIME type, as the sender's client reported it.
    #[serde(default)]
    pub mime_type: Option<String>,
    /// Size in bytes.
    #[serde(default)]
    pub file_size: Option<u64>,
}

/// The message a pressed button belongs to. An inaccessible message has `date == 0`.
#[derive(Debug, Clone, Deserialize)]
pub struct CallbackMessage {
    /// Id inside the chat.
    pub message_id: i64,
    /// The chat.
    pub chat: Chat,
    /// Send time, or 0 for an inaccessible message.
    #[serde(default)]
    pub date: i64,
}

/// A press of an inline button.
#[derive(Debug, Clone, Deserialize)]
pub struct CallbackQuery {
    /// Id for `answerCallbackQuery`.
    pub id: String,
    /// Who pressed.
    pub from: User,
    /// The message with the button.
    #[serde(default)]
    pub message: Option<CallbackMessage>,
    /// Set instead of `message` in some callback modes.
    #[serde(default)]
    pub inline_message_id: Option<String>,
    /// The button's `callback_data`. Untrusted: the server does not promise it matches a
    /// button of the message.
    #[serde(default)]
    pub data: Option<String>,
}

/// The bot's membership changed in a chat.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatMemberUpdated {
    /// The chat.
    pub chat: Chat,
    /// Who made the change.
    pub from: User,
    /// When, Unix seconds.
    #[serde(default)]
    pub date: i64,
}

/// A file ready to be downloaded.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct File {
    /// Id of the file.
    pub file_id: String,
    /// Stable id of the file.
    #[serde(default)]
    pub file_unique_id: String,
    /// Size in bytes.
    #[serde(default)]
    pub file_size: Option<u64>,
    /// Path for the download link; valid for at least an hour.
    #[serde(default)]
    pub file_path: Option<String>,
}

/// An inline keyboard made of callback buttons only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct InlineKeyboard {
    /// Button rows.
    #[serde(rename = "inline_keyboard")]
    pub rows: Vec<Vec<InlineButton>>,
}

impl InlineKeyboard {
    /// A keyboard with one row.
    pub fn row(buttons: Vec<InlineButton>) -> Self {
        Self {
            rows: vec![buttons],
        }
    }

    /// No buttons; sending it removes a message's keyboard.
    pub fn empty() -> Self {
        Self::default()
    }
}

/// A button that sends `callback_data` back to the bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InlineButton {
    /// Label.
    pub text: String,
    /// 1–64 bytes; Navak puts only a [`crate::ButtonKey`] here.
    pub callback_data: String,
}

/// A command in the bot's menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotCommand {
    /// 1–32 characters: lowercase English letters, digits and underscores.
    pub command: String,
    /// 1–256 characters.
    pub description: String,
}

impl BotCommand {
    /// A command, if both parts fit the Bot API rules.
    pub fn new(command: &str, description: &str) -> Option<Self> {
        let command_ok = (1..=32).contains(&command.len())
            && command
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        let len = description.chars().count();
        if !command_ok || !(1..=256).contains(&len) {
            return None;
        }
        Some(Self {
            command: command.to_owned(),
            description: description.to_owned(),
        })
    }
}

/// The envelope of every Bot API reply.
#[derive(Debug, Deserialize)]
pub(crate) struct Envelope<T> {
    pub ok: bool,
    #[serde(default = "none")]
    pub result: Option<T>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub error_code: Option<u16>,
    #[serde(default)]
    pub parameters: Option<ResponseParameters>,
}

fn none<T>() -> Option<T> {
    None
}

/// Hints in an error reply.
#[derive(Debug, Deserialize)]
pub(crate) struct ResponseParameters {
    #[serde(default)]
    pub retry_after: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_update_with_unknown_fields_and_kinds() {
        let json = r#"{"update_id":7,"message":{"message_id":1,"date":5,"chat":{"id":10,"type":"private","first_name":"A"},
            "from":{"id":10,"is_bot":false,"first_name":"A"},"text":"hi","brand_new_field":{"x":1}}}"#;
        let update: Update = serde_json::from_str(json).unwrap();
        assert_eq!(update.message.unwrap().text.as_deref(), Some("hi"));

        let odd: Update = serde_json::from_str(r#"{"update_id":8,"poll":{"id":"1"}}"#).unwrap();
        assert!(odd.message.is_none() && odd.callback_query.is_none());

        let chat: Chat = serde_json::from_str(r#"{"id":1,"type":"monoforum"}"#).unwrap();
        assert_eq!(chat.kind, ChatKind::Other);
    }

    #[test]
    fn debug_of_a_message_leaves_out_text_and_names() {
        let json = r#"{"message_id":1,"date":5,"chat":{"id":10,"type":"private","first_name":"Secretname"},
            "from":{"id":10,"is_bot":false,"first_name":"Secretname"},"text":"private words"}"#;
        let message: Message = serde_json::from_str(json).unwrap();
        let printed = format!("{message:?}");
        assert!(!printed.contains("private words"));
        assert!(!printed.contains("Secretname"));
    }

    #[test]
    fn keyboard_serialises_as_inline_keyboard() {
        let keyboard = InlineKeyboard::row(vec![InlineButton {
            text: "Yes".into(),
            callback_data: "k".into(),
        }]);
        assert_eq!(
            serde_json::to_string(&keyboard).unwrap(),
            r#"{"inline_keyboard":[[{"text":"Yes","callback_data":"k"}]]}"#
        );
    }

    #[test]
    fn bot_command_rules() {
        assert!(BotCommand::new("sessions", "List sessions").is_some());
        assert!(BotCommand::new("Sessions", "x").is_none());
        assert!(BotCommand::new("", "x").is_none());
        assert!(BotCommand::new("a", "").is_none());
    }
}

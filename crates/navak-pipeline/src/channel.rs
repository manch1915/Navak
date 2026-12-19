//! Reading a channel after a send, to see that the message is there exactly once.

use crate::UnixSeconds;
use crate::text::Sensitive;

/// What the engine asks the channel: our messages to this recipient (in this thread, if
/// any) between `since` and `until`, found by the sent id or, when the channel cannot
/// search by id, by the text.
#[derive(Debug, Clone, Copy)]
pub struct LookupQuery<'a> {
    /// The channel name (`gmail`, `telegram`).
    pub channel: &'a str,
    /// The recipient from the reply, never from an agent's later answer.
    pub recipient: &'a Sensitive,
    /// The thread the reply belongs to.
    pub thread: Option<&'a str>,
    /// The id the send returned (a Message-ID, a message id).
    pub sent_id: Option<&'a str>,
    /// The text that was sent.
    pub text: &'a Sensitive,
    /// Start of the search window.
    pub since: UnixSeconds,
    /// End of the search window.
    pub until: UnixSeconds,
}

/// A message the channel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundMessage {
    /// Its id in the channel, when the channel gives one.
    pub message_id: Option<String>,
}

/// Why a channel could not be read. The engine never sends again because of it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChannelError {
    /// No answer.
    #[error("the channel did not answer")]
    Unavailable,
    /// The channel refused the lookup; the reason is the channel's own short text.
    #[error("the channel refused the lookup: {0}")]
    Refused(String),
}

/// A read-only view of a channel. The engine implements it over the channel's read tool on
/// the MCP gateway (search in Sent by Message-ID for mail, chat history for Telegram).
pub trait DeliveryChannel {
    /// Every message matching the query. Returning all of them, not the first, is the
    /// point: two copies are how a double send shows up.
    fn find_sent(&self, query: &LookupQuery<'_>) -> Result<Vec<FoundMessage>, ChannelError>;
}

/// A channel in memory for tests: a list of messages and a switch that makes it fail.
pub mod fake {
    use std::cell::Cell;

    use super::{ChannelError, DeliveryChannel, FoundMessage, LookupQuery};
    use crate::UnixSeconds;

    /// A message the fake channel holds.
    #[derive(Debug, Clone)]
    pub struct FakeMessage {
        /// Recipient.
        pub recipient: String,
        /// Thread, if any.
        pub thread: Option<String>,
        /// Id, if the channel gives one.
        pub id: Option<String>,
        /// Text.
        pub text: String,
        /// When it was sent.
        pub at: UnixSeconds,
    }

    /// The fake channel.
    #[derive(Debug, Default)]
    pub struct FakeChannel {
        /// What the channel shows.
        pub messages: Vec<FakeMessage>,
        /// When set, every lookup fails with this error.
        pub failure: Option<ChannelError>,
        lookups: Cell<usize>,
    }

    impl FakeChannel {
        /// An empty channel.
        pub fn new() -> Self {
            Self::default()
        }

        /// Adds a message.
        pub fn push(
            &mut self,
            recipient: &str,
            thread: Option<&str>,
            id: Option<&str>,
            text: &str,
            at: UnixSeconds,
        ) {
            self.messages.push(FakeMessage {
                recipient: recipient.to_owned(),
                thread: thread.map(str::to_owned),
                id: id.map(str::to_owned),
                text: text.to_owned(),
                at,
            });
        }

        /// How many lookups were made.
        pub fn lookups(&self) -> usize {
            self.lookups.get()
        }
    }

    impl DeliveryChannel for FakeChannel {
        fn find_sent(&self, query: &LookupQuery<'_>) -> Result<Vec<FoundMessage>, ChannelError> {
            self.lookups.set(self.lookups.get() + 1);
            if let Some(failure) = &self.failure {
                return Err(failure.clone());
            }
            Ok(self
                .messages
                .iter()
                .filter(|m| {
                    m.recipient
                        .eq_ignore_ascii_case(query.recipient.expose().trim())
                        && (query.thread.is_none() || m.thread.as_deref() == query.thread)
                        && (query.since..=query.until).contains(&m.at)
                        && ((query.sent_id.is_some() && m.id.as_deref() == query.sent_id)
                            || m.text == query.text.expose())
                })
                .map(|m| FoundMessage {
                    message_id: m.id.clone(),
                })
                .collect())
        }
    }
}

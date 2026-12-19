//! What the service needs from the engine, as traits the engine implements.
//!
//! The crate keeps no files and no tables. The token comes from the Windows credential
//! store through [`TokenSource`]; the linked account and the messages that carry buttons
//! are kept through [`StatePort`]; processed updates through [`crate::UpdateStore`];
//! button records through [`crate::ButtonStore`]; and everything that acts on sessions and
//! "Outgoing" goes through [`EnginePort`]. `WIRING.md` in the crate root describes the
//! engine side.

use std::future::Future;

use crate::access::Owner;
use crate::actions::Decision;
use crate::store::StoreError;
use crate::token::BotToken;

/// Where the bot token is read from. In the engine: Windows Credential Manager, never a
/// file, a log or a command line.
pub trait TokenSource: Send + Sync {
    /// The stored token, or `None` when the owner has not set one (the service then does
    /// not start).
    ///
    /// # Errors
    /// [`StoreError`] when the credential store cannot be read. The message must not
    /// carry the value.
    fn load_token(&self) -> Result<Option<BotToken>, StoreError>;
}

/// Durable state of the bot besides updates and buttons.
///
/// Only ids are stored: the owner's `user_id` and `chat_id`, and `(chat_id, message_id)` of
/// messages that carry buttons, so the buttons can be taken away after a restart.
pub trait StatePort: Send + Sync {
    /// Checks the currently verified bot, private owner (both ids equal `user`) and
    /// durable pairing id in one store read. Unlinking or replacing the credential
    /// must invalidate the id even when the same account pairs again. The service
    /// calls this at HTTP handoff, after queueing and flood-control delays.
    fn owner_link_matches(
        &self,
        _bot: i64,
        _user: i64,
        _link_id: &str,
    ) -> Result<bool, StoreError> {
        Ok(false)
    }

    /// Current session selected by this private owner, for forwarding prompts.
    fn selected_session(&self, owner: Owner) -> Result<Option<String>, StoreError>;

    /// Persists a session selection before acknowledging the press.
    fn select_session(&self, owner: Owner, session: Option<&str>) -> Result<(), StoreError>;

    /// Marks the edit prompt before the owner is invited to type. The update store
    /// consumes its input as a receipt only. Passing None clears this particular prompt.
    fn voice_edit_prompt(
        &self,
        owner: Owner,
        message: i64,
        remaining: Option<std::time::Duration>,
    ) -> Result<bool, StoreError>;

    /// Destination pinned when the text was accepted. Unknown replies have no destination.
    fn text_target(
        &self,
        owner: Owner,
        update_id: i64,
        reply_to: Option<i64>,
    ) -> Result<Option<String>, StoreError>;

    /// Associates a sent bot message with its session for this private owner.
    fn remember_message(&self, owner: Owner, message: i64, session: &str)
    -> Result<(), StoreError>;

    /// The linked account, if any.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    fn load_owner(&self) -> Result<Option<Owner>, StoreError>;

    /// Links `owner`, replacing any earlier one.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be written; the account is then not linked.
    fn save_owner(&self, owner: Owner) -> Result<(), StoreError>;

    /// Unlinks.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be written. The service has already stopped
    /// listening to the account by then.
    fn clear_owner(&self) -> Result<(), StoreError>;

    /// Records a keyboard. Its generation is present while active and absent when retired.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be written.
    fn remember_prompt(
        &self,
        generation: Option<u64>,
        chat_id: i64,
        message_id: i64,
    ) -> Result<(), StoreError>;

    /// Forgets a message recorded by [`StatePort::remember_prompt`].
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be written.
    fn forget_prompt(&self, chat_id: i64, message_id: i64) -> Result<(), StoreError>;

    /// Lists up to `limit` retired or earlier-run keyboards in (chat, message) order, after the cursor.
    /// They remain until an acknowledged cleanup calls [`StatePort::forget_prompt`].
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read.
    fn earlier_prompts(
        &self,
        generation: u64,
        after: Option<(i64, i64)>,
        limit: u32,
    ) -> Result<Vec<(i64, i64)>, StoreError>;
}

/// Who acted from Telegram, for the "Outgoing" journal ("via Telegram", sender id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Via {
    /// `from.id` of the linked owner who pressed or wrote.
    pub telegram_user_id: i64,
    /// Stable id of the update. Use it to deduplicate an engine mutation on replay.
    pub update_id: i64,
}

/// A session as the bot lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    /// The engine's id.
    pub id: String,
    /// Display name; shortened and stripped of any path before it is shown.
    pub name: String,
    /// Whether a turn is running.
    pub busy: bool,
}

/// What the engine did with a [`Decision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decided {
    /// Recorded and applied now.
    Applied,
    /// Decided before (in the window or by an earlier press): nothing changed.
    AlreadyDecided,
    /// No longer open; the engine cannot confirm that an answer was applied.
    Closed,
    /// The engine refused it (unknown request, class not allowed from Telegram).
    Refused,
}

/// What became of a text sent to a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivered {
    /// The session took it.
    Accepted,
    /// No such session (closed or never existed).
    NoSuchSession,
}

/// A failure inside the engine. The message must carry no user text or secrets.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("engine: {0}")]
pub struct EngineError(String);

/// Optional recognition of a bounded Telegram Ogg voice note. The future must cancel
/// its work when dropped. Errors must contain no audio, transcripts, URLs or credentials.
pub trait VoiceRecognizer: Send + Sync {
    /// Checks the current route, credential and whether consent predates the voice's
    /// Telegram timestamp. A voice recorded during the second of consent is ambiguous.
    fn available(
        &self,
        message_date: i64,
    ) -> std::pin::Pin<Box<dyn Future<Output = bool> + Send + '_>>;
    /// Recognizes this one clip using the owner's configured service.
    fn transcribe(
        &self,
        audio: Vec<u8>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, EngineError>> + Send + '_>>;
}

impl EngineError {
    /// An error with a short description.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// The engine's actions the bot may call. Every call is made on behalf of the linked
/// owner only; the service checks the sender before it calls anything.
pub trait EnginePort: Send + Sync {
    /// Records `decision` atomically (for "Outgoing", a state change from "pending"
    /// only, so a second press changes nothing) and returns what happened. The engine
    /// checks again that the decision is one Telegram may make.
    fn decide(
        &self,
        decision: &Decision,
        via: Via,
    ) -> impl Future<Output = Result<Decided, EngineError>> + Send;

    /// The sessions the owner can write to.
    fn sessions(&self) -> impl Future<Output = Result<Vec<SessionInfo>, EngineError>> + Send;

    /// Hands the owner's `text` to session `session_id` as a new message. The engine
    /// must deduplicate `via.update_id` atomically with durable message acceptance.
    fn send_to_session(
        &self,
        session_id: &str,
        text: &str,
        via: Via,
    ) -> impl Future<Output = Result<Delivered, EngineError>> + Send;
}

//! Remote control over a Telegram bot: a thin Bot API client and the pieces the engine
//! needs around it.
//!
//! The crate does no storage and spawns no tasks by itself. The engine owns the token
//! (Windows credential store), the database and the tasks; this crate gives it:
//!
//! - [`BotApi`]: the dozen Bot API methods Navak uses, JSON over HTTPS with `reqwest` and
//!   `rustls` (`ring`). The token never appears in errors, [`Debug`](std::fmt::Debug)
//!   output or logs: URLs are dropped from transport errors and every message is scrubbed.
//! - [`Poller`]: long polling with a request timeout above the poll timeout, growing
//!   pauses on network trouble, `retry_after` on `429`, a stop on `409` (someone else is
//!   polling with the token) and on `401`, and cancellation. Offsets and duplicate
//!   protection go through [`UpdateStore`], implemented by the caller.
//! - [`Access`]: pairing with a one-time code shown in the window and the owner filter.
//!   Only a private chat with `from.id == chat.id == owner` is let through; everything
//!   else becomes an [`IgnoreReason`] without content.
//! - [`Buttons`]: inline buttons whose `callback_data` is a random one-time key with a
//!   lifetime and the engine run number; the action lives in the caller's [`ButtonStore`].
//! - [`Dispatcher`]: the send queue. One message a second per chat, long texts split at
//!   line ends, status edits coalesced, plain text only, and every outgoing text passed
//!   through a [`TextFilter`] (secrets and paths masked) before it leaves.
//!
//! - [`Service`]: all of the above as one engine service. [`Bot::connect`] reads the
//!   token through [`TokenSource`] and refuses to start without one; [`Service::run`]
//!   polls, answers the owner and sends [`Notification`]s rendered as short summaries
//!   ([`Notifier`]); the window drives pairing through [`ServiceHandle`]. Storage and
//!   engine calls go through [`StatePort`], [`UpdateStore`], [`ButtonStore`] and
//!   [`EnginePort`]; `WIRING.md` describes the engine side.
//!
//! Events for the engine are plain enums: [`Inbound`] for what the owner sent and
//! [`Outgoing`] for what to send.

#![warn(missing_docs)]

mod access;
mod actions;
mod api;
mod buttons;
mod error;
mod filter;
mod inbound;
mod notify;
mod owner_delivery;
mod poll;
mod ports;
mod send;
mod service;
mod split;
mod store;
mod token;
mod types;

pub use access::{
    Access, AccessError, AccessStatus, CODE_ALPHABET, CODE_LEN, CODE_TTL, Candidate,
    MAX_WRONG_CODES, Owner, PairingCode, PairingEvent, SharedAccess,
};
pub use actions::{
    ButtonAction, Decision, OutboxChoice, PermissionChoice, PromptRef, Risk, VoiceChoice,
    outbox_choices,
};
pub use api::{ApiConfig, BotApi, DEFAULT_BASE_URL, MAX_DOWNLOAD_BYTES};
pub use buttons::{
    BUTTON_TTL, ButtonError, ButtonKey, ButtonRecord, ButtonStore, Buttons, Claim,
    MemoryButtonStore,
};
pub use error::ApiError;
pub use filter::{
    FilteredKeyboard, FilteredText, PlainFilter, RedactFilter, TextFilter, mask_paths,
};
pub use inbound::{Accepted, IgnoreReason, Inbound, VoiceMeta, classify, mark_stale};
pub use notify::{
    BotLang, MAX_OPTIONS, NAME_CHARS, Notification, Notifier, PREVIEW_WORDS, PlannedButton,
    Rendered, SUMMARY_CHARS, SUMMARY_WORDS, Texts, excerpt, short_name,
};
pub use owner_delivery::{OwnerSendError, OwnerSendPermit};
pub use poll::{PollConfig, PollControl, PollEvent, Poller, StopReason, UpdateSource, WallClock};
pub use ports::{
    Decided, Delivered, EngineError, EnginePort, SessionInfo, StatePort, TokenSource, Via,
    VoiceRecognizer,
};
pub use send::{
    ANSWER_TTL, CHAT_INTERVAL, Dispatcher, DropReason, MessageApi, Outgoing, QueueLimits,
    RETRY_ATTEMPTS, SendOutcome,
};
pub use service::{
    Bot, LinkError, NoticePermit, Service, ServiceConfig, ServiceEvent, ServiceHandle, StartError,
};
pub use split::{MAX_TEXT_UNITS, split_text, truncate_text, utf16_len};
pub use store::{Commit, MemoryUpdateStore, PendingAction, StoreError, UpdateStore};
pub use token::{BotToken, TokenError};
pub use types::{
    BotCommand, CallbackMessage, CallbackQuery, Chat, ChatKind, ChatMemberUpdated, File,
    InlineButton, InlineKeyboard, Message, ReplyRef, Update, User, Voice,
};

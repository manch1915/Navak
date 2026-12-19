//! The pipeline of a reply to a client, as data and rules, with no engine, window or I/O.
//!
//! A reply goes through fixed steps: the agent lists the facts with their sources, proofreads
//! the text and gives a Russian translation; the owner checks the facts and approves this very
//! text; the engine sends it once and then reads the channel to see that it left once.
//!
//! - [`template`]: the steps as data (`pipelines/reply.toml`, built in; the owner may load
//!   their own file of the same shape), parsed and checked so that no file can let the agent
//!   approve or turn off the send check.
//! - [`run`]: one reply going through the steps ([`ReplyRun`]). Approval is bound to the
//!   [`Digest`] of the text the owner saw; any edit drops it. Sending without approval,
//!   sending twice and sending the same text to the same recipient again within the
//!   duplicate window are refused.
//! - [`ledger`]: the idempotency key (channel + recipient + text) and the record of what was
//!   sent when ([`SendLedger`], with an in-memory [`MemoryLedger`]).
//! - [`channel`]: how the engine reads a channel after a send ([`DeliveryChannel`]) and a fake
//!   channel for tests.
//! - [`tool`]: the built-in MCP tool `navak/propose_reply` (name, description and input
//!   schema) and the check of its input.
//!
//! The text of a reply, its translation, the recipient and the claims are [`Sensitive`]:
//! their `Debug` shows only a length, and no error or journal entry carries them.

#![warn(missing_docs)]

pub mod channel;
mod error;
pub mod ledger;
pub mod run;
pub mod template;
mod text;
pub mod tool;

pub use channel::{ChannelError, DeliveryChannel, FoundMessage, LookupQuery};
pub use error::{InputError, RunError, TemplateError};
pub use ledger::{Duplicate, IdempotencyKey, MemoryLedger, SendLedger};
pub use run::{
    Delivery, DeliveryProblem, Draft, Fact, JournalEntry, JournalEvent, Missing, Proofread,
    ReplyRun, SavedRun, SendOutcome, SendTicket, Stage, UnknownReason,
};
pub use template::{Actor, PipelineTemplate, Step, StepId};
pub use text::{Digest, Sensitive};

/// Seconds since the Unix epoch. The caller passes the clock in, so every rule is testable.
pub type UnixSeconds = u64;

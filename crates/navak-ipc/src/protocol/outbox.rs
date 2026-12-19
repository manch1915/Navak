//! The outbox: actions that leave the machine on the owner's behalf wait for a person's
//! decision. `outbox.*`, added in protocol 1.21.
//!
//! Only the engine creates entries; a client lists them (`outbox.list`), reads one with
//! its log (`outbox.get`), approves or rejects one (`outbox.decide`) and changes the text
//! of one that still waits (`outbox.edit`). `outbox.added` and `outbox.changed` follow
//! every entry like the other events of its session.
//!
//! Since protocol 1.31 an approved entry is read again against the owner's tool rules when
//! it is approved, sent and retried (`denied_by_rule`), and a held push shows where it goes
//! as its recipient and runs only while it still goes there (`target_changed`).

use navak_core::model::SessionId;
pub use navak_core::outbox::{
    MAX_OUTBOX_KEY_BYTES, MAX_OUTBOX_OUTPUT_TAIL_BYTES, MAX_OUTBOX_RECIPIENT_BYTES,
    MAX_OUTBOX_SENT_ID_BYTES, MAX_OUTBOX_TEXT_BYTES, OutboxActor, OutboxCheck, OutboxEntry,
    OutboxFailure, OutboxLogRecord, OutboxMcp, OutboxResult, OutboxState, OutboxStep, TextSource,
};
use serde::{Deserialize, Serialize};

/// Entries `outbox.list` returns when the client names no limit.
pub const DEFAULT_OUTBOX_LIMIT: u32 = 50;
/// Most entries `outbox.list` returns.
pub const MAX_OUTBOX_LIMIT: u32 = 200;

/// Receipt for an immutable pending action created from a desktop panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldCard {
    /// Stable outbox identifier.
    pub id: String,
    /// Revision shown to the owner.
    pub revision: u32,
}

/// Parameters of `outbox.list`; every filter is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxQuery {
    /// Only entries in this state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<OutboxState>,
    /// Only entries of this session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The next page: [`OutboxPage::next_before`] of the previous one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<i64>,
    /// Most entries, newest first; [`DEFAULT_OUTBOX_LIMIT`] when absent, at most
    /// [`MAX_OUTBOX_LIMIT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Result of `outbox.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxPage {
    /// Entries, newest first.
    pub entries: Vec<OutboxEntry>,
    /// Where the next page starts; absent on the last page. A page also ends early when
    /// its texts reach about 4 MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before: Option<i64>,
}

/// Names an entry: parameters of `outbox.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxRef {
    /// The entry.
    pub id: String,
}

/// Result of `outbox.get`: the entry and every step it took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxDetail {
    /// The entry.
    pub entry: OutboxEntry,
    /// Its steps, oldest first.
    pub log: Vec<OutboxLogRecord>,
}

/// A person's decision on an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxDecision {
    /// Let it go out.
    Approve,
    /// Do not let it go out.
    Reject,
}

/// Parameters of `outbox.decide`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecideOutbox {
    /// The entry.
    pub id: String,
    /// The decision.
    pub decision: OutboxDecision,
    /// The client's id of this decision, made once per press: the same id sent again
    /// returns the entry with `already_done` instead of failing. 1 to 128 bytes of
    /// letters, digits, `-`, `_`, `.` and `:`.
    pub operation_id: String,
    /// The [`OutboxEntry::revision`] the person decided on: an entry edited since is
    /// refused with `conflict`, so a decision never applies to a text nobody saw. Added in
    /// protocol 1.22. Since protocol 1.31 an approval without it is refused with
    /// `bad_request`; a rejection may still leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u32>,
}

/// Parameters of `outbox.retry` (protocol 1.28): carry out a failed entry once more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryOutbox {
    /// The entry; it must be `failed`.
    pub id: String,
    /// The client's id of this press, as with `outbox.decide`: the same id again returns
    /// the entry with `already_done` and carries nothing out a second time.
    pub operation_id: String,
    /// The person knows the action may have left already ([`OutboxFailure::may_have_left`]:
    /// the command ran, may have run, or its outcome is unknown). Without it such an entry
    /// is refused with `confirmation_required`, and nothing changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_have_left_ok: bool,
    /// The revision of the entry the person saw when pressing retry. Required for an entry
    /// that failed as `target_changed` (the entry now shows another target, and a retry is
    /// a new approval of it), refused with `bad_request` without it and with `conflict` when
    /// it is not the entry's revision now. Added in protocol 1.31.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u32>,
}

/// Result of `outbox.decide` and `outbox.retry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxDecided {
    /// The entry after the decision.
    pub entry: OutboxEntry,
    /// The same operation id was decided before; nothing changed now.
    #[serde(default)]
    pub already_done: bool,
}

/// Parameters of `outbox.edit`: the new text of an entry that still waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditOutbox {
    /// The entry.
    pub id: String,
    /// The new text, whole; not empty, at most [`MAX_OUTBOX_TEXT_BYTES`]. For a call of an
    /// MCP tool ([`OutboxEntry::mcp`], protocol 1.29): its arguments as a JSON object, in the
    /// shape shown; a masked secret is left as shown (it is sent as it was) or replaced
    /// whole, never changed in place (`bad_request`).
    pub text: String,
    /// A translation of the new text; absent drops the old translation, which belonged
    /// to the old text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<String>,
}

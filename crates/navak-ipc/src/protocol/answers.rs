//! Replies to clients (`replies.*`) and ending one process of a session
//! (`resources.kill`). Added in protocol 1.38.
//!
//! A reply goes through fixed steps: the facts with their sources, the proofreading, the
//! text with its Russian translation, the owner's check of the facts and the owner's
//! approval of this very text. An approved reply is put in the outbox and leaves only
//! when the owner approves that outbox entry too; the engine then sends it once and reads
//! the channel to see that it left once.

use std::fmt;

use navak_core::model::{SessionId, Timestamp};
use serde::{Deserialize, Serialize};

/// Parameters of `resources.kill`: one process of a session's tree, named the way
/// `resources.snapshot` showed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillProcess {
    /// The session whose tree holds the process.
    pub session_id: SessionId,
    /// The process.
    pub pid: u32,
    /// When the process was created, as `FILETIME` ticks (100 ns since 1601). Absent: the
    /// creation time the engine read for this pid in the last `resources.snapshot` it
    /// served. A process created at another time only reuses the pid and is not ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<u64>,
}

/// A claim of a reply and where it comes from.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyFact {
    /// The claim as it stands in the reply.
    pub claim: String,
    /// A file path, a mail id or a page address.
    pub source: String,
}

/// A reply as it is proposed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyDraft {
    /// The channel name (`gmail`, `telegram`).
    pub channel: String,
    /// Who gets it.
    pub recipient: String,
    /// The thread or message it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// The language code of `text`.
    pub language: String,
    /// The text, in the recipient's language.
    pub text: String,
    /// The Russian translation for the owner; not needed when `language` is `ru`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation_ru: Option<String>,
    /// The claims with their sources.
    #[serde(default)]
    pub facts: Vec<ReplyFact>,
    /// What the proofreading changed or doubted; absent: not proofread yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proofread_notes: Option<String>,
}

/// Parameters of `replies.start`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartReply {
    /// The session the reply belongs to.
    pub session_id: SessionId,
    /// The draft.
    pub draft: ReplyDraft,
}

/// Parameters of `replies.get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyRef {
    /// The reply.
    pub reply_id: String,
}

/// Parameters of `replies.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListReplies {
    /// Only this session's replies; absent: every session's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

/// One step a person takes on a reply.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ReplyAction {
    /// The owner went through the facts.
    CheckFacts,
    /// The current text is proofread, with what was changed or doubted.
    Proofread {
        /// The notes.
        notes: String,
    },
    /// A new text and translation. Drops the approval, the check of the facts and the
    /// proofreading: they were given to the old text.
    Edit {
        /// The new text.
        text: String,
        /// The new translation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        translation_ru: Option<String>,
    },
    /// The owner approves the text shown, named by its `digest`; the reply goes to the
    /// outbox, where it waits for the owner's approval of the send.
    Approve {
        /// [`ReplyView::digest`] of the text shown.
        digest: String,
    },
}

/// Parameters of `replies.advance`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvanceReply {
    /// The reply.
    pub reply_id: String,
    /// The step.
    #[serde(flatten)]
    pub action: ReplyAction,
}

/// One step of a reply and whether it is done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyStep {
    /// `facts_listed`, `proofread`, `translated`, `owner_checked_facts`, `approved`,
    /// `sent` or `verified`.
    pub id: String,
    /// The step is required by the owner's pipeline.
    pub required: bool,
    /// The step is done.
    pub done: bool,
}

/// A reply and where it stands: the answer of every `replies.*` method and the data of
/// `reply.changed`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyView {
    /// Its id.
    pub id: String,
    /// The session it belongs to.
    pub session_id: SessionId,
    /// `draft`, `approved`, `sending`, `sent`, `outcome_unknown`, `verified`,
    /// `delivery_failed` or `verify_unknown`.
    pub stage: String,
    /// For `delivery_failed` and `verify_unknown`: why (`not_found`,
    /// `possible_duplicate`, `id_mismatch`, `channel_unavailable`, `no_sent_id`,
    /// `channel_gave_no_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// 1 when proposed, one more on every edit.
    pub revision: u32,
    /// The digest the owner's approval must name (channel, recipient, thread, text).
    pub digest: String,
    /// The channel name.
    pub channel: String,
    /// Who gets it.
    pub recipient: String,
    /// The thread it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// The language code of the text.
    pub language: String,
    /// The text.
    pub text: String,
    /// The Russian translation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation_ru: Option<String>,
    /// The claims with their sources.
    #[serde(default)]
    pub facts: Vec<ReplyFact>,
    /// The proofreading notes; absent: not proofread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proofread_notes: Option<String>,
    /// Every step in order.
    #[serde(default)]
    pub steps: Vec<ReplyStep>,
    /// The outbox entry the approved text waits in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbox_id: Option<String>,
    /// The id the channel gave the sent message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_id: Option<String>,
    /// When it was proposed (Unix ms).
    pub created_at: Timestamp,
    /// When it last changed (Unix ms).
    pub updated_at: Timestamp,
}

// The content of a reply is the owner's data: `Debug` shows sizes, never the text.
impl fmt::Debug for ReplyFact {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyFact")
            .field("claim_bytes", &self.claim.len())
            .field("source_bytes", &self.source.len())
            .finish()
    }
}

impl fmt::Debug for ReplyDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyDraft")
            .field("channel", &self.channel)
            .field("language", &self.language)
            .field("text_bytes", &self.text.len())
            .field("facts", &self.facts.len())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for StartReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StartReply")
            .field("session_id", &self.session_id)
            .field("draft", &self.draft)
            .finish()
    }
}

impl fmt::Debug for ReplyAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CheckFacts => "CheckFacts",
            Self::Proofread { .. } => "Proofread",
            Self::Edit { .. } => "Edit",
            Self::Approve { .. } => "Approve",
        })
    }
}

impl fmt::Debug for AdvanceReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdvanceReply")
            .field("reply_id", &self.reply_id)
            .field("action", &self.action)
            .finish()
    }
}

impl fmt::Debug for ReplyView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyView")
            .field("id", &self.id)
            .field("session_id", &self.session_id)
            .field("stage", &self.stage)
            .field("problem", &self.problem)
            .field("revision", &self.revision)
            .field("channel", &self.channel)
            .field("text_bytes", &self.text.len())
            .field("outbox_id", &self.outbox_id)
            .finish_non_exhaustive()
    }
}

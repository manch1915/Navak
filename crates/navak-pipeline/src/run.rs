//! One reply going through the steps, and the rules of every transition.
//!
//! ```text
//! Draft ──approve──▶ Approved ──begin_send──▶ Sending ──mark_sent──▶ Sent ──verify──▶ Verified
//!   ▲                   │                        │                     │              DeliveryFailed
//!   └──────edit─────────┘                        ├─not sent─▶ Approved └──────────▶ VerifyUnknown
//!                                                └─unknown──▶ OutcomeUnknown
//! ```
//!
//! Approval holds the [`Digest`] of the text the owner saw; sending checks it against the
//! current text, and any edit drops it. The send reserves the [`IdempotencyKey`] in the
//! [`SendLedger`] first, so the same text to the same recipient within the window is refused
//! even from another reply.

use std::fmt;

use crate::UnixSeconds;
use crate::channel::{ChannelError, DeliveryChannel, LookupQuery};
use crate::error::RunError;
use crate::ledger::{IdempotencyKey, SendLedger};
use crate::template::{Actor, PipelineTemplate, StepId};
use crate::text::{Digest, Sensitive};

/// The language code for which no translation is needed.
pub const OWNER_LANGUAGE: &str = "ru";

/// A claim of the reply and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fact {
    /// The claim as it stands in the reply.
    pub claim: Sensitive,
    /// A file path, a mail id or a page address.
    pub source: String,
}

/// The agent's proofreading of the text.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Proofread {
    /// What was changed or doubted.
    pub notes: Sensitive,
}

/// A reply as the agent proposes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// The channel name (`gmail`, `telegram`).
    pub channel: String,
    /// Who gets it.
    pub recipient: Sensitive,
    /// The thread or message it answers.
    pub thread: Option<String>,
    /// The language code of `text`.
    pub language: String,
    /// The text, in the recipient's language.
    pub text: Sensitive,
    /// The Russian translation for the owner.
    pub translation_ru: Option<Sensitive>,
    /// The claims with their sources.
    pub facts: Vec<Fact>,
    /// The proofreading, if done.
    pub proofread: Option<Proofread>,
}

/// Something a draft or an edit lacks, named so the agent knows what to add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// No channel.
    Channel,
    /// No recipient.
    Recipient,
    /// No language code.
    Language,
    /// The text is empty.
    Text,
    /// No claims listed while the pipeline requires them.
    Facts,
    /// Claim number `n` (from 0) has no text.
    FactClaim(usize),
    /// Claim number `n` (from 0) has no source.
    FactSource(usize),
    /// Not proofread while the pipeline requires it.
    Proofread,
    /// No Russian translation of a text in another language.
    Translation,
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Channel => f.write_str("channel"),
            Self::Recipient => f.write_str("recipient"),
            Self::Language => f.write_str("language"),
            Self::Text => f.write_str("text"),
            Self::Facts => f.write_str("facts (every claim with its source)"),
            Self::FactClaim(i) => write!(f, "facts[{i}].claim"),
            Self::FactSource(i) => write!(f, "facts[{i}].source"),
            Self::Proofread => f.write_str("proofread (done, with notes)"),
            Self::Translation => f.write_str("translation_ru"),
        }
    }
}

/// Where a reply is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Being prepared; not approved.
    Draft,
    /// The owner approved the current text.
    Approved,
    /// The send is under way.
    Sending,
    /// The send returned; not checked yet.
    Sent,
    /// Whether the send left is unknown. Never sent again on its own.
    OutcomeUnknown,
    /// The channel shows the message exactly once, with our id.
    Verified,
    /// The channel shows something other than one copy.
    DeliveryFailed(DeliveryProblem),
    /// The check could not decide; may be run again, never a resend.
    VerifyUnknown(UnknownReason),
}

/// How a send ended, as the engine saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    /// The tool surely did not send (refused before acting).
    NotSent,
    /// No clear answer: a timeout, a crash mid-call.
    Unknown,
}

/// What the check of the channel found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Exactly one copy, with our id.
    Verified,
    /// Not one copy.
    Failed(DeliveryProblem),
    /// Could not tell.
    Unknown(UnknownReason),
}

/// Why the check failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryProblem {
    /// Nothing found.
    NotFound,
    /// More than one copy: a possible double send; the owner is told.
    PossibleDuplicate {
        /// How many copies the channel shows.
        copies: usize,
    },
    /// One message found, but with another id than the send returned.
    IdMismatch,
}

/// Why the check could not decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnknownReason {
    /// The channel did not answer or refused.
    ChannelUnavailable,
    /// The send returned no id, so one copy found by text cannot be tied to this send.
    NoSentId,
    /// The channel found one copy but gave no id to compare.
    ChannelGaveNoId,
}

/// What the engine needs to make the one send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendTicket {
    /// The reserved key.
    pub key: IdempotencyKey,
    /// The revision being sent, as shown to the owner.
    pub revision: u32,
    /// The digest of the text being sent.
    pub digest: Digest,
}

/// A line of the reply's journal. Steps, revisions and short digests only, no content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    /// When.
    pub at: UnixSeconds,
    /// What happened.
    pub event: JournalEvent,
}

/// What happened to a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalEvent {
    /// Proposed by the agent.
    Proposed {
        /// Digest of the text.
        digest: Digest,
    },
    /// The agent marked the text proofread.
    Proofread,
    /// The owner marked the facts checked.
    FactsChecked,
    /// The text or translation changed; approval and checks were dropped.
    Edited {
        /// The new revision.
        revision: u32,
        /// Digest of the new text.
        digest: Digest,
    },
    /// The owner approved a revision.
    Approved {
        /// The revision.
        revision: u32,
        /// Digest of the approved text.
        digest: Digest,
    },
    /// Refused as a repeat within the window.
    DuplicateRefused,
    /// The send started.
    SendStarted,
    /// The send returned.
    Sent {
        /// Whether it gave an id.
        with_id: bool,
    },
    /// The send ended without leaving or with an unknown outcome.
    SendFailed(SendOutcome),
    /// The channel was checked.
    Checked(Delivery),
}

impl fmt::Display for JournalEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ", self.at)?;
        match &self.event {
            JournalEvent::Proposed { digest } => write!(f, "proposed text {digest}"),
            JournalEvent::Proofread => f.write_str("proofread"),
            JournalEvent::FactsChecked => f.write_str("facts checked by the owner"),
            JournalEvent::Edited { revision, digest } => {
                write!(f, "edited to revision {revision}, text {digest}")
            }
            JournalEvent::Approved { revision, digest } => {
                write!(f, "approved revision {revision}, text {digest}")
            }
            JournalEvent::DuplicateRefused => f.write_str("refused: already sent"),
            JournalEvent::SendStarted => f.write_str("sending"),
            JournalEvent::Sent { with_id } => write!(f, "sent (id returned: {with_id})"),
            JournalEvent::SendFailed(outcome) => write!(f, "send failed: {outcome:?}"),
            JournalEvent::Checked(delivery) => write!(f, "checked: {delivery:?}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Approval {
    digest: Digest,
    revision: u32,
}

/// One reply and its steps.
///
/// `Debug` is safe to log: every piece of content is [`Sensitive`].
#[derive(Debug, Clone)]
pub struct ReplyRun {
    template: PipelineTemplate,
    channel: String,
    recipient: Sensitive,
    thread: Option<String>,
    language: String,
    text: Sensitive,
    translation_ru: Option<Sensitive>,
    facts: Vec<Fact>,
    proofread: Option<Proofread>,
    owner_checked_facts: bool,
    revision: u32,
    approval: Option<Approval>,
    stage: Stage,
    sending_key: Option<IdempotencyKey>,
    sent_transitions: u32,
    sent_id: Option<String>,
    sent_at: Option<UnixSeconds>,
    journal: Vec<JournalEntry>,
}

impl ReplyRun {
    /// Starts a reply from the agent's draft. A draft that lacks what the pipeline requires
    /// is refused with the full list of what to add, and nothing is created.
    pub fn propose(
        template: &PipelineTemplate,
        draft: Draft,
        now: UnixSeconds,
    ) -> Result<Self, RunError> {
        let mut missing = Vec::new();
        if draft.channel.trim().is_empty() {
            missing.push(Missing::Channel);
        }
        if draft.recipient.is_blank() {
            missing.push(Missing::Recipient);
        }
        if draft.language.trim().is_empty() {
            missing.push(Missing::Language);
        }
        if draft.text.is_blank() {
            missing.push(Missing::Text);
        }
        for (i, fact) in draft.facts.iter().enumerate() {
            if fact.claim.is_blank() {
                missing.push(Missing::FactClaim(i));
            }
            if fact.source.trim().is_empty() {
                missing.push(Missing::FactSource(i));
            }
        }
        if template.requires(StepId::FactsListed) && draft.facts.is_empty() {
            missing.push(Missing::Facts);
        }
        if template.requires(StepId::Proofread) && draft.proofread.is_none() {
            missing.push(Missing::Proofread);
        }
        if template.requires(StepId::Translated)
            && !translation_ok(&draft.language, draft.translation_ru.as_ref())
        {
            missing.push(Missing::Translation);
        }
        if !missing.is_empty() {
            return Err(RunError::Incomplete(missing));
        }
        let mut run = Self {
            template: template.clone(),
            channel: draft.channel.trim().to_owned(),
            recipient: draft.recipient,
            thread: draft
                .thread
                .map(|t| t.trim().to_owned())
                .filter(|t| !t.is_empty()),
            language: draft.language.trim().to_lowercase(),
            text: draft.text,
            translation_ru: draft.translation_ru,
            facts: draft.facts,
            proofread: draft.proofread,
            owner_checked_facts: false,
            revision: 1,
            approval: None,
            stage: Stage::Draft,
            sending_key: None,
            sent_transitions: 0,
            sent_id: None,
            sent_at: None,
            journal: Vec::new(),
        };
        let digest = run.digest();
        run.log(now, JournalEvent::Proposed { digest });
        Ok(run)
    }

    /// The digest the owner's approval must name: channel, recipient, thread and text.
    pub fn digest(&self) -> Digest {
        Digest::of_parts(&[
            &self.channel,
            self.recipient.expose().trim(),
            self.thread.as_deref().unwrap_or(""),
            self.text.expose(),
        ])
    }

    /// The idempotency key of the current text.
    pub fn idempotency_key(&self) -> IdempotencyKey {
        IdempotencyKey::new(&self.channel, self.recipient.expose(), self.text.expose())
    }

    /// Whether a step is done.
    pub fn is_done(&self, step: StepId) -> bool {
        match step {
            StepId::FactsListed => !self.facts.is_empty(),
            StepId::Proofread => self.proofread.is_some(),
            StepId::Translated => translation_ok(&self.language, self.translation_ru.as_ref()),
            StepId::OwnerCheckedFacts => self.owner_checked_facts,
            StepId::Approved => self.approval.is_some(),
            StepId::Sent => self.sent_transitions > 0,
            StepId::Verified => self.stage == Stage::Verified,
        }
    }

    /// Required steps before approval that are not done, in order.
    pub fn missing_before_approval(&self) -> Vec<StepId> {
        StepId::ALL
            .into_iter()
            .filter(|s| *s < StepId::Approved)
            .filter(|s| self.template.requires(*s) && !self.is_done(*s))
            .collect()
    }

    /// The agent (or the owner) marks the current text proofread, after an edit dropped it.
    pub fn mark_proofread(&mut self, notes: Sensitive, now: UnixSeconds) -> Result<(), RunError> {
        self.require_stage(StepId::Proofread, &[Stage::Draft])?;
        self.proofread = Some(Proofread { notes });
        self.log(now, JournalEvent::Proofread);
        Ok(())
    }

    /// The owner marks the facts checked.
    pub fn owner_check_facts(&mut self, actor: Actor, now: UnixSeconds) -> Result<(), RunError> {
        if actor != Actor::Owner {
            return Err(RunError::NotOwner(StepId::OwnerCheckedFacts));
        }
        self.require_stage(StepId::OwnerCheckedFacts, &[Stage::Draft])?;
        self.owner_checked_facts = true;
        self.log(now, JournalEvent::FactsChecked);
        Ok(())
    }

    /// Changes the text and the translation. Drops the approval, the owner's check of the
    /// facts and the proofreading: they were given to the old text. Not possible once the
    /// send started.
    pub fn edit(
        &mut self,
        text: Sensitive,
        translation_ru: Option<Sensitive>,
        now: UnixSeconds,
    ) -> Result<(), RunError> {
        self.require_stage(StepId::Approved, &[Stage::Draft, Stage::Approved])?;
        let mut missing = Vec::new();
        if text.is_blank() {
            missing.push(Missing::Text);
        }
        if self.template.requires(StepId::Translated)
            && !translation_ok(&self.language, translation_ru.as_ref())
        {
            missing.push(Missing::Translation);
        }
        if !missing.is_empty() {
            return Err(RunError::Incomplete(missing));
        }
        self.text = text;
        self.translation_ru = translation_ru;
        self.approval = None;
        self.owner_checked_facts = false;
        self.proofread = None;
        self.stage = Stage::Draft;
        self.revision += 1;
        let (revision, digest) = (self.revision, self.digest());
        self.log(now, JournalEvent::Edited { revision, digest });
        Ok(())
    }

    /// The owner approves the text they were shown, named by its digest.
    pub fn approve(
        &mut self,
        actor: Actor,
        shown: Digest,
        now: UnixSeconds,
    ) -> Result<(), RunError> {
        if actor != Actor::Owner {
            return Err(RunError::NotOwner(StepId::Approved));
        }
        self.require_stage(StepId::Approved, &[Stage::Draft])?;
        let missing = self.missing_before_approval();
        if !missing.is_empty() {
            return Err(RunError::StepsMissing(missing));
        }
        let current = self.digest();
        if shown != current {
            return Err(RunError::StaleText {
                approved: shown,
                current,
            });
        }
        self.approval = Some(Approval {
            digest: current,
            revision: self.revision,
        });
        self.stage = Stage::Approved;
        let revision = self.revision;
        self.log(
            now,
            JournalEvent::Approved {
                revision,
                digest: current,
            },
        );
        Ok(())
    }

    /// Starts the one send: checks the approval against the current text and reserves the
    /// idempotency key. The engine sends `text()` only after this returns `Ok`.
    pub fn begin_send(
        &mut self,
        ledger: &mut dyn SendLedger,
        now: UnixSeconds,
    ) -> Result<SendTicket, RunError> {
        match self.stage {
            Stage::Approved => {}
            Stage::Draft => return Err(RunError::NotApproved),
            stage => {
                return Err(RunError::WrongStage {
                    step: StepId::Sent,
                    stage,
                });
            }
        }
        let digest = self.digest();
        let approval = self.approval.ok_or(RunError::NotApproved)?;
        if approval.digest != digest || approval.revision != self.revision {
            return Err(RunError::NotApproved);
        }
        let key = self.idempotency_key();
        let window = self.template.duplicate_window_secs();
        if let Err(dup) = ledger.reserve(&key, now, window) {
            self.log(now, JournalEvent::DuplicateRefused);
            return Err(RunError::Duplicate {
                first_at: dup.first_at,
                until: dup.first_at.saturating_add(window),
            });
        }
        self.sending_key = Some(key);
        self.stage = Stage::Sending;
        self.log(now, JournalEvent::SendStarted);
        Ok(SendTicket {
            key,
            revision: self.revision,
            digest,
        })
    }

    /// The send returned. Takes the reply from `Sending` to `Sent` once; a second call is
    /// refused, so the count of sends can never pass one.
    pub fn mark_sent(&mut self, sent_id: Option<String>, now: UnixSeconds) -> Result<(), RunError> {
        self.require_stage(StepId::Sent, &[Stage::Sending])?;
        self.sent_transitions += 1;
        self.sent_id = sent_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        self.sent_at = Some(now);
        self.stage = Stage::Sent;
        let with_id = self.sent_id.is_some();
        self.log(now, JournalEvent::Sent { with_id });
        Ok(())
    }

    /// The send did not end well. A send that surely did not leave frees the key and goes
    /// back to `Approved`; an unknown outcome keeps the key and waits for the owner.
    pub fn mark_send_failed(
        &mut self,
        outcome: SendOutcome,
        ledger: &mut dyn SendLedger,
        now: UnixSeconds,
    ) -> Result<(), RunError> {
        self.require_stage(StepId::Sent, &[Stage::Sending])?;
        match outcome {
            SendOutcome::NotSent => {
                if let Some(key) = self.sending_key.take() {
                    ledger.release(&key);
                }
                self.stage = Stage::Approved;
            }
            SendOutcome::Unknown => self.stage = Stage::OutcomeUnknown,
        }
        self.log(now, JournalEvent::SendFailed(outcome));
        Ok(())
    }

    /// Reads the channel and decides whether the reply left exactly once. Never sends.
    pub fn verify(
        &mut self,
        channel: &dyn DeliveryChannel,
        now: UnixSeconds,
    ) -> Result<Delivery, RunError> {
        if !matches!(self.stage, Stage::Sent | Stage::VerifyUnknown(_)) {
            return Err(RunError::WrongStage {
                step: StepId::Verified,
                stage: self.stage,
            });
        }
        let since = self.sent_at.unwrap_or(now);
        let query = LookupQuery {
            channel: &self.channel,
            recipient: &self.recipient,
            thread: self.thread.as_deref(),
            sent_id: self.sent_id.as_deref(),
            text: &self.text,
            since,
            until: since.saturating_add(self.template.verify_window_secs()),
        };
        let delivery = match channel.find_sent(&query) {
            Err(ChannelError::Unavailable | ChannelError::Refused(_)) => {
                Delivery::Unknown(UnknownReason::ChannelUnavailable)
            }
            Ok(found) => match found.as_slice() {
                [] => Delivery::Failed(DeliveryProblem::NotFound),
                [one] => match (self.sent_id.as_deref(), one.message_id.as_deref()) {
                    (None, _) => Delivery::Unknown(UnknownReason::NoSentId),
                    (Some(_), None) => Delivery::Unknown(UnknownReason::ChannelGaveNoId),
                    (Some(ours), Some(theirs)) if ours == theirs => Delivery::Verified,
                    (Some(_), Some(_)) => Delivery::Failed(DeliveryProblem::IdMismatch),
                },
                many => Delivery::Failed(DeliveryProblem::PossibleDuplicate { copies: many.len() }),
            },
        };
        self.stage = match delivery {
            Delivery::Verified => Stage::Verified,
            Delivery::Failed(problem) => Stage::DeliveryFailed(problem),
            Delivery::Unknown(reason) => Stage::VerifyUnknown(reason),
        };
        self.log(now, JournalEvent::Checked(delivery));
        Ok(delivery)
    }

    /// "Left once": exactly one move to `Sent`, an id from the send, and a check of the
    /// channel that found exactly one copy with that id.
    pub fn sent_once(&self) -> bool {
        self.sent_transitions == 1 && self.sent_id.is_some() && self.stage == Stage::Verified
    }

    /// Where the reply is.
    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// The revision: 1 when proposed, one more on every edit.
    pub fn revision(&self) -> u32 {
        self.revision
    }

    /// The channel name.
    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// The recipient.
    pub fn recipient(&self) -> &Sensitive {
        &self.recipient
    }

    /// The thread.
    pub fn thread(&self) -> Option<&str> {
        self.thread.as_deref()
    }

    /// The language code of the text.
    pub fn language(&self) -> &str {
        &self.language
    }

    /// The text to send.
    pub fn text(&self) -> &Sensitive {
        &self.text
    }

    /// The Russian translation.
    pub fn translation_ru(&self) -> Option<&Sensitive> {
        self.translation_ru.as_ref()
    }

    /// The claims with sources.
    pub fn facts(&self) -> &[Fact] {
        &self.facts
    }

    /// The proofreading.
    pub fn proofread(&self) -> Option<&Proofread> {
        self.proofread.as_ref()
    }

    /// The id the send returned.
    pub fn sent_id(&self) -> Option<&str> {
        self.sent_id.as_deref()
    }

    /// The journal, oldest first.
    pub fn journal(&self) -> &[JournalEntry] {
        &self.journal
    }

    /// The run as the engine stores it. The journal is not part of it.
    pub fn to_saved(&self) -> SavedRun {
        SavedRun {
            channel: self.channel.clone(),
            recipient: self.recipient.clone(),
            thread: self.thread.clone(),
            language: self.language.clone(),
            text: self.text.clone(),
            translation_ru: self.translation_ru.clone(),
            facts: self.facts.clone(),
            proofread: self.proofread.clone(),
            owner_checked_facts: self.owner_checked_facts,
            revision: self.revision,
            approved_digest: self.approval.map(|a| a.digest.to_hex()),
            approved_revision: self.approval.map(|a| a.revision),
            stage: self.stage,
            sending: self.sending_key.is_some(),
            sent_transitions: self.sent_transitions,
            sent_id: self.sent_id.clone(),
            sent_at: self.sent_at,
        }
    }

    /// A run back from its stored form, under `template`. A stored approval whose digest
    /// does not read is dropped (the owner approves again), never assumed.
    pub fn restore(template: &PipelineTemplate, saved: SavedRun) -> Self {
        let approval = match (
            saved.approved_digest.as_deref().and_then(Digest::from_hex),
            saved.approved_revision,
        ) {
            (Some(digest), Some(revision)) => Some(Approval { digest, revision }),
            _ => None,
        };
        let stage = match (saved.stage, approval) {
            (Stage::Approved, None) => Stage::Draft,
            (stage, _) => stage,
        };
        let mut run = Self {
            template: template.clone(),
            channel: saved.channel,
            recipient: saved.recipient,
            thread: saved.thread,
            language: saved.language,
            text: saved.text,
            translation_ru: saved.translation_ru,
            facts: saved.facts,
            proofread: saved.proofread,
            owner_checked_facts: saved.owner_checked_facts,
            revision: saved.revision,
            approval,
            stage,
            sending_key: None,
            sent_transitions: saved.sent_transitions,
            sent_id: saved.sent_id,
            sent_at: saved.sent_at,
            journal: Vec::new(),
        };
        if saved.sending {
            run.sending_key = Some(run.idempotency_key());
        }
        run
    }

    fn require_stage(&self, step: StepId, allowed: &[Stage]) -> Result<(), RunError> {
        if allowed.contains(&self.stage) {
            Ok(())
        } else {
            Err(RunError::WrongStage {
                step,
                stage: self.stage,
            })
        }
    }

    fn log(&mut self, at: UnixSeconds, event: JournalEvent) {
        self.journal.push(JournalEntry { at, event });
    }
}

/// A [`ReplyRun`] as stored: every field but the template and the journal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedRun {
    /// The channel name.
    pub channel: String,
    /// Who gets it.
    pub recipient: Sensitive,
    /// The thread it answers.
    #[serde(default)]
    pub thread: Option<String>,
    /// The language code of the text.
    pub language: String,
    /// The text.
    pub text: Sensitive,
    /// The Russian translation.
    #[serde(default)]
    pub translation_ru: Option<Sensitive>,
    /// The claims with their sources.
    #[serde(default)]
    pub facts: Vec<Fact>,
    /// The proofreading.
    #[serde(default)]
    pub proofread: Option<Proofread>,
    /// The owner went through the facts.
    #[serde(default)]
    pub owner_checked_facts: bool,
    /// The revision.
    pub revision: u32,
    /// The digest the owner approved, in hex.
    #[serde(default)]
    pub approved_digest: Option<String>,
    /// The revision the owner approved.
    #[serde(default)]
    pub approved_revision: Option<u32>,
    /// Where the reply is.
    pub stage: Stage,
    /// The idempotency key is reserved for a send under way.
    #[serde(default)]
    pub sending: bool,
    /// How many times it went to `Sent`.
    #[serde(default)]
    pub sent_transitions: u32,
    /// The id the send returned.
    #[serde(default)]
    pub sent_id: Option<String>,
    /// When it was sent.
    #[serde(default)]
    pub sent_at: Option<UnixSeconds>,
}

fn translation_ok(language: &str, translation: Option<&Sensitive>) -> bool {
    language.trim().eq_ignore_ascii_case(OWNER_LANGUAGE)
        || translation.is_some_and(|t| !t.is_blank())
}

//! The send queue.
//!
//! Telegram allows about one message a second in a chat and answers `429` with
//! `retry_after` beyond that. The queue keeps the pace per chat, sends in the order
//! answers to button presses → new messages → deletions → edits, and coalesces edits of
//! the same status message: only the newest text of a status line matters. New messages
//! keep their own tags and order within the chat.
//!
//! Every text, and every button label, passes the [`TextFilter`] before it is queued.
//! Texts go out as plain text: with no `parse_mode` nothing in an agent's output can turn
//! into a link or markup, and nothing has to be escaped (a wrong escape would make
//! Telegram refuse the whole message).
//!
//! # Limits
//!
//! The queue holds at most [`QueueLimits`] units and bytes, in total and per chat. While
//! the whole queue is full, [`Dispatcher::run`] stops reading its input, so the sender's
//! bounded channel pushes back. A new message that fits the limits on its own can also
//! wait in one receive slot, limited to one message within the same unit and byte limits.
//! Its parts can still go before deletions and edits. While it waits, the dispatcher
//! reads no further input. Oversized messages and lower-priority work that
//! cannot be queued are reported with [`DropReason::QueueFull`].
//!
//! # Flood control
//!
//! `429` on a chat message holds that chat for `retry_after`; other chats go on. `429` on an
//! answer to a button press holds all answers for `retry_after` (the limit is the bot's,
//! not a chat's). An answer still waiting [`ANSWER_TTL`] after it was queued is dropped
//! with [`DropReason::Expired`]: Telegram no longer accepts it and the owner's client has
//! long stopped waiting.
//!
//! # Retries
//!
//! A failed request is repeated at most [`RETRY_ATTEMPTS`] times in all, after 1 s and then
//! 2 s, only when the repeat cannot duplicate anything:
//!
//! - no connection was set up ([`ApiError::Connect`]) or the server answered `5xx`: any
//!   request, a new message included;
//! - a timeout or a connection broken after it was set up ([`ApiError::Timeout`],
//!   [`ApiError::Network`]): only edits, button removals, deletions and answers, which
//!   change nothing when applied twice. A new message is not repeated: it may already be in
//!   the chat. The outcome says so with `maybe_sent`.
//!
//! When a message fails, [`SendOutcome::Failed`] lists the ids of the parts that went out
//! and the texts of those that did not, so the caller can send the rest without repeating
//! the first part.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::api::BotApi;
use crate::buttons::ButtonKey;
use crate::error::ApiError;
use crate::filter::{FilteredKeyboard, FilteredText, TextFilter};
use crate::owner_delivery::OwnerRequest;
use crate::split::{MAX_TEXT_UNITS, split_text, truncate_text};
use crate::types::InlineKeyboard;

/// Least time between two messages in one chat.
pub const CHAT_INTERVAL: Duration = Duration::from_secs(1);

/// How long an answer to a button press may wait before it is dropped.
pub const ANSWER_TTL: Duration = Duration::from_secs(10);

/// Most attempts for one request, the first included.
pub const RETRY_ATTEMPTS: u32 = 3;

/// Pause before the first repeat; it doubles for each further one.
const RETRY_FIRST: Duration = Duration::from_secs(1);

/// How much the queue may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueLimits {
    /// Units (message parts, edits, deletions) waiting for one chat.
    pub per_chat_units: usize,
    /// Units waiting in all.
    pub total_units: usize,
    /// Bytes of text and keyboard data waiting in all.
    pub total_bytes: usize,
}

impl Default for QueueLimits {
    fn default() -> Self {
        Self {
            per_chat_units: 64,
            total_units: 256,
            total_bytes: 1024 * 1024,
        }
    }
}

/// Something to send. `tag` is the caller's id, echoed in the [`SendOutcome`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outgoing {
    /// A new message; split into several if longer than the limit, with the buttons on
    /// the last part.
    Send {
        /// Caller's id.
        tag: u64,
        /// Target chat.
        chat_id: i64,
        /// Text.
        text: String,
        /// Buttons.
        keyboard: Option<InlineKeyboard>,
        /// Without sound.
        silent: bool,
    },
    /// New text for a status message. A newer edit of the same message replaces a
    /// pending one; an overlong text is cut.
    EditStatus {
        /// Caller's id.
        tag: u64,
        /// Chat of the message.
        chat_id: i64,
        /// The message.
        message_id: i64,
        /// New text.
        text: String,
        /// New buttons; `None` removes them.
        keyboard: Option<InlineKeyboard>,
    },
    /// Removes a message's buttons (decided elsewhere, or expired).
    ClearButtons {
        /// Caller's id.
        tag: u64,
        /// Chat of the message.
        chat_id: i64,
        /// The message.
        message_id: i64,
    },
    /// Deletes a message.
    Delete {
        /// Caller's id.
        tag: u64,
        /// Chat of the message.
        chat_id: i64,
        /// The message.
        message_id: i64,
    },
    /// Answers a button press, outside the chat pace.
    Answer {
        /// Caller's id.
        tag: u64,
        /// The press.
        query_id: String,
        /// Short notice, or none.
        text: Option<String>,
    },
}

impl Outgoing {
    pub(crate) fn tag(&self) -> u64 {
        match self {
            Self::Send { tag, .. }
            | Self::EditStatus { tag, .. }
            | Self::ClearButtons { tag, .. }
            | Self::Delete { tag, .. }
            | Self::Answer { tag, .. } => *tag,
        }
    }
}

/// Shared only between a branch card's queue entry and its pending prompt. A successful
/// send receipt may activate its key only after the queue preserved the complete card.
#[derive(Debug, Clone)]
pub(crate) struct BranchButton {
    pub(crate) key: ButtonKey,
    label: String,
    visible: Arc<AtomicBool>,
}

impl BranchButton {
    pub(crate) fn new(key: ButtonKey, label: String) -> Self {
        Self {
            key,
            label,
            visible: Arc::default(),
        }
    }

    pub(crate) fn visible(&self) -> bool {
        self.visible.load(Ordering::Acquire)
    }
}

pub(crate) struct Queued {
    pub(crate) item: Outgoing,
    pub(crate) branch_button: Option<BranchButton>,
}

impl From<Outgoing> for Queued {
    fn from(item: Outgoing) -> Self {
        Self {
            item,
            branch_button: None,
        }
    }
}

/// Why delivery stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// The queue for its chat, or the whole queue, was full.
    QueueFull,
    /// An answer waited longer than [`ANSWER_TTL`].
    Expired,
    /// The owner's link was revoked. No further parts are sent.
    Unlinked,
}

/// What became of an [`Outgoing`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    /// A message went out, in this many parts.
    Sent {
        /// Caller's id.
        tag: u64,
        /// Ids of the parts, in order; the last one holds the buttons.
        message_ids: Vec<i64>,
    },
    /// An edit, deletion or answer was done.
    Done {
        /// Caller's id.
        tag: u64,
    },
    /// A newer edit of the same message replaced this one before it was sent.
    Superseded {
        /// Caller's id.
        tag: u64,
    },
    /// Delivery stopped for the stated reason.
    Dropped {
        /// Caller's id.
        tag: u64,
        /// Why.
        reason: DropReason,
    },
    /// Failed after the allowed repeats.
    Failed {
        /// Caller's id.
        tag: u64,
        /// Ids of the parts that went out before the failure.
        message_ids: Vec<i64>,
        /// The error, free of the token.
        error: String,
        /// Filtered texts of the parts not confirmed sent, in order; the first is the one
        /// that failed. Empty for anything but a new message.
        unsent: Vec<String>,
        /// Whether the first of `unsent` may have reached the chat anyway (a timeout or a
        /// broken connection after the request left).
        maybe_sent: bool,
    },
}

/// One request waiting in the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    SendPart {
        chat_id: i64,
        text: FilteredText,
        keyboard: Option<FilteredKeyboard>,
        silent: bool,
        last: bool,
    },
    Edit {
        chat_id: i64,
        message_id: i64,
        text: FilteredText,
        keyboard: Option<FilteredKeyboard>,
    },
    ClearButtons {
        chat_id: i64,
        message_id: i64,
    },
    Delete {
        chat_id: i64,
        message_id: i64,
    },
    Answer {
        query_id: String,
        text: Option<FilteredText>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Job {
    tag: u64,
    kind: Kind,
    /// Attempts made so far.
    attempts: u32,
    /// Not before this time (a repeat after an error).
    not_before: Option<Instant>,
    /// Dropped when still waiting at this time (answers).
    deadline: Option<Instant>,
}

impl Job {
    fn chat(&self) -> Option<i64> {
        match &self.kind {
            Kind::SendPart { chat_id, .. }
            | Kind::Edit { chat_id, .. }
            | Kind::ClearButtons { chat_id, .. }
            | Kind::Delete { chat_id, .. } => Some(*chat_id),
            Kind::Answer { .. } => None,
        }
    }

    fn bytes(&self) -> usize {
        match &self.kind {
            Kind::SendPart { text, keyboard, .. } | Kind::Edit { text, keyboard, .. } => {
                text.as_str().len() + keyboard_bytes(keyboard.as_ref())
            }
            Kind::Answer { text, .. } => text.as_ref().map_or(0, |t| t.as_str().len()),
            Kind::ClearButtons { .. } | Kind::Delete { .. } => 0,
        }
    }

    /// Applying it twice changes nothing.
    fn idempotent(&self) -> bool {
        !matches!(self.kind, Kind::SendPart { .. })
    }
}

fn keyboard_bytes(keyboard: Option<&FilteredKeyboard>) -> usize {
    let Some(keyboard) = keyboard else { return 0 };
    keyboard
        .as_keyboard()
        .rows
        .iter()
        .map(|row| {
            std::mem::size_of_val(row)
                + row
                    .iter()
                    .map(|button| {
                        std::mem::size_of_val(button)
                            + button.text.len()
                            + button.callback_data.len()
                    })
                    .sum::<usize>()
        })
        .sum()
}

/// The pure queue: ordering, pacing, limits, splitting and coalescing, with time passed in.
#[derive(Debug)]
struct SendQueue {
    answers: VecDeque<Job>,
    sends: VecDeque<Job>,
    waiting: Option<WaitingSend>,
    deletes: VecDeque<Job>,
    edits: VecDeque<Job>,
    next_allowed: HashMap<i64, Instant>,
    answers_paused_until: Option<Instant>,
    interval: Duration,
    limits: QueueLimits,
    sent_parts: HashMap<u64, Vec<i64>>,
}

#[derive(Debug)]
struct WaitingSend {
    tag: u64,
    chat: i64,
    parts: VecDeque<Job>,
}

impl SendQueue {
    fn new(interval: Duration, limits: QueueLimits) -> Self {
        Self {
            answers: VecDeque::new(),
            sends: VecDeque::new(),
            waiting: None,
            deletes: VecDeque::new(),
            edits: VecDeque::new(),
            next_allowed: HashMap::new(),
            answers_paused_until: None,
            interval,
            limits,
            sent_parts: HashMap::new(),
        }
    }

    fn jobs(&self) -> impl Iterator<Item = &Job> {
        self.answers
            .iter()
            .chain(&self.sends)
            .chain(&self.deletes)
            .chain(&self.edits)
    }

    fn is_empty(&self) -> bool {
        self.jobs().next().is_none()
    }

    fn units(&self) -> usize {
        self.answers.len() + self.sends.len() + self.deletes.len() + self.edits.len()
    }

    fn bytes(&self) -> usize {
        self.jobs().map(Job::bytes).sum()
    }

    fn chat_units(&self, chat: i64) -> usize {
        self.jobs().filter(|j| j.chat() == Some(chat)).count()
    }

    /// Whether the queue as a whole is full; the dispatcher then stops reading input.
    fn is_full(&self) -> bool {
        self.waiting.is_some()
            || (!self.is_empty()
                && (self.units() >= self.limits.total_units
                    || self.bytes() >= self.limits.total_bytes))
    }

    /// Whether `jobs` fit next to what is queued.
    fn fits(&self, chat: Option<i64>, count: usize, bytes: usize) -> bool {
        let chat_ok = chat.is_none_or(|c| self.chat_units(c) + count <= self.limits.per_chat_units);
        chat_ok
            && self.units() + count <= self.limits.total_units
            && self.bytes() + bytes <= self.limits.total_bytes
    }

    fn job(tag: u64, kind: Kind) -> Job {
        Job {
            tag,
            kind,
            attempts: 0,
            not_before: None,
            deadline: None,
        }
    }

    /// Filters and queues `item`. Returns outcomes known at once: an edit it supersedes,
    /// an empty message, or an item that does not fit.
    fn push(
        &mut self,
        item: impl Into<Queued>,
        filter: &dyn TextFilter,
        now: Instant,
    ) -> Vec<SendOutcome> {
        let full = |tag| {
            vec![SendOutcome::Dropped {
                tag,
                reason: DropReason::QueueFull,
            }]
        };
        let empty = |tag| {
            vec![SendOutcome::Failed {
                tag,
                message_ids: Vec::new(),
                error: ApiError::EmptyText.to_string(),
                unsent: Vec::new(),
                maybe_sent: false,
            }]
        };
        let Queued {
            item,
            branch_button,
        } = item.into();
        match item {
            Outgoing::Send {
                tag,
                chat_id,
                text,
                keyboard,
                silent,
            } => {
                let parts = split_text(&filter.filter(&text), MAX_TEXT_UNITS);
                if parts.is_empty() {
                    return empty(tag);
                }
                let mut keyboard = keyboard.map(|k| FilteredKeyboard::from_filter(filter, k));
                if let (Some(approval), Some(keys)) = (branch_button, &mut keyboard) {
                    let intact = matches!(parts.as_slice(), [part] if part == &text);
                    let visible = keys.guard_button(
                        &approval.key.to_callback_data(),
                        &approval.label,
                        intact,
                    );
                    approval.visible.store(visible, Ordering::Release);
                    if keys.as_keyboard().rows.is_empty() {
                        keyboard = None;
                    }
                }
                let bytes = parts.iter().map(String::len).sum::<usize>()
                    + keyboard_bytes(keyboard.as_ref());
                let count = parts.len();
                if self.waiting.is_some()
                    || count > self.limits.per_chat_units
                    || count > self.limits.total_units
                    || bytes > self.limits.total_bytes
                {
                    return full(tag);
                }
                let mut jobs = VecDeque::with_capacity(count);
                for (i, text) in parts.into_iter().enumerate() {
                    let last = i + 1 == count;
                    let kind = Kind::SendPart {
                        chat_id,
                        text: FilteredText::from_filtered(text),
                        keyboard: if last { keyboard.take() } else { None },
                        silent,
                        last,
                    };
                    jobs.push_back(Self::job(tag, kind));
                }
                if self.fits(Some(chat_id), count, bytes) {
                    self.sends.extend(jobs);
                } else {
                    self.waiting = Some(WaitingSend {
                        tag,
                        chat: chat_id,
                        parts: jobs,
                    });
                }
                Vec::new()
            }
            Outgoing::EditStatus {
                tag,
                chat_id,
                message_id,
                text,
                keyboard,
            } => {
                let text = truncate_text(filter.filter(&text).trim(), MAX_TEXT_UNITS);
                if text.is_empty() {
                    return empty(tag);
                }
                let job = Self::job(
                    tag,
                    Kind::Edit {
                        chat_id,
                        message_id,
                        text: FilteredText::from_filtered(text),
                        keyboard: keyboard.map(|k| FilteredKeyboard::from_filter(filter, k)),
                    },
                );
                let pending = self.edits.iter().position(|j| {
                    matches!(&j.kind, Kind::Edit { chat_id: c, message_id: m, .. } if *c == chat_id && *m == message_id)
                });
                match pending {
                    Some(i) => {
                        let old_bytes = self.edits[i].bytes();
                        if self.bytes() - old_bytes + job.bytes() > self.limits.total_bytes {
                            return full(tag);
                        }
                        let old = std::mem::replace(&mut self.edits[i], job);
                        vec![SendOutcome::Superseded { tag: old.tag }]
                    }
                    None => {
                        if !self.fits(Some(chat_id), 1, job.bytes()) {
                            return full(tag);
                        }
                        self.edits.push_back(job);
                        Vec::new()
                    }
                }
            }
            Outgoing::ClearButtons {
                tag,
                chat_id,
                message_id,
            } => {
                if !self.fits(Some(chat_id), 1, 0) {
                    return full(tag);
                }
                self.edits.push_back(Self::job(
                    tag,
                    Kind::ClearButtons {
                        chat_id,
                        message_id,
                    },
                ));
                Vec::new()
            }
            Outgoing::Delete {
                tag,
                chat_id,
                message_id,
            } => {
                if !self.fits(Some(chat_id), 1, 0) {
                    return full(tag);
                }
                self.deletes.push_back(Self::job(
                    tag,
                    Kind::Delete {
                        chat_id,
                        message_id,
                    },
                ));
                Vec::new()
            }
            Outgoing::Answer {
                tag,
                query_id,
                text,
            } => {
                let text = text.map(|t| FilteredText::from_filter(filter, &t));
                let mut job = Self::job(tag, Kind::Answer { query_id, text });
                if !self.fits(None, 1, job.bytes()) {
                    return full(tag);
                }
                job.deadline = Some(now + ANSWER_TTL);
                self.answers.push_back(job);
                Vec::new()
            }
        }
    }

    fn admit_waiting(&mut self) {
        if self.waiting.as_ref().is_some_and(|w| {
            self.fits(
                Some(w.chat),
                w.parts.len(),
                w.parts.iter().map(Job::bytes).sum(),
            )
        }) && let Some(waiting) = self.waiting.take()
        {
            self.sends.extend(waiting.parts);
        }
    }

    fn waiting_at_front(&self) -> bool {
        self.waiting
            .as_ref()
            .is_some_and(|w| !self.sends.iter().any(|j| j.chat() == Some(w.chat)))
    }

    /// Removes answers past their deadline and reports them.
    fn take_expired(&mut self, now: Instant) -> Vec<SendOutcome> {
        let mut out = Vec::new();
        self.answers.retain(|j| {
            let expired = j.deadline.is_some_and(|d| d <= now);
            if expired {
                out.push(SendOutcome::Dropped {
                    tag: j.tag,
                    reason: DropReason::Expired,
                });
            }
            !expired
        });
        out
    }

    fn revoke_link(&mut self, interrupted: Option<u64>) -> Vec<SendOutcome> {
        let mut tags: HashSet<_> = interrupted.into_iter().collect();
        for lane in [
            &mut self.answers,
            &mut self.sends,
            &mut self.deletes,
            &mut self.edits,
        ] {
            lane.retain(|job| {
                if matches!(job.kind, Kind::ClearButtons { .. }) {
                    return true;
                }
                tags.insert(job.tag);
                false
            });
        }
        if let Some(waiting) = self.waiting.take()
            && !waiting.parts.is_empty()
        {
            tags.insert(waiting.tag);
        }
        self.sent_parts.clear();
        tags.into_iter()
            .map(|tag| SendOutcome::Dropped {
                tag,
                reason: DropReason::Unlinked,
            })
            .collect()
    }

    /// The next job that may go at `now`, by priority. Within a lane, a later job never
    /// overtakes an earlier one of the same chat.
    fn pop_ready(&mut self, now: Instant) -> Option<Job> {
        self.admit_waiting();
        let answers_open = self.answers_paused_until.is_none_or(|t| t <= now);
        if answers_open
            && let Some(i) = self
                .answers
                .iter()
                .position(|j| j.not_before.is_none_or(|t| t <= now))
        {
            return self.answers.remove(i);
        }
        // If deletes or edits occupy the space a new message needs, its admission
        // slot can send directly. Earlier sends for that chat still go first.
        let waiting_at_front = self.waiting_at_front();
        let waiting = self
            .waiting
            .as_mut()
            .filter(|_| waiting_at_front)
            .map(|w| &mut w.parts);
        let next_allowed = &self.next_allowed;
        for lane in [
            Some(&mut self.sends),
            waiting,
            Some(&mut self.deletes),
            Some(&mut self.edits),
        ]
        .into_iter()
        .flatten()
        {
            let mut blocked: Vec<i64> = Vec::new();
            let mut pick = None;
            for (i, job) in lane.iter().enumerate() {
                let Some(chat) = job.chat() else {
                    continue;
                };
                if blocked.contains(&chat) {
                    continue;
                }
                let chat_ready = next_allowed.get(&chat).is_none_or(|t| *t <= now);
                let job_ready = job.not_before.is_none_or(|t| t <= now);
                if chat_ready && job_ready {
                    pick = Some(i);
                    break;
                }
                blocked.push(chat);
            }
            if let Some(i) = pick {
                return lane.remove(i);
            }
        }
        None
    }

    /// When something next needs attention (a job may go, or an answer runs out).
    fn next_due(&self, now: Instant) -> Option<Instant> {
        let answers_open = self.answers_paused_until.unwrap_or(now).max(now);
        let answers = self.answers.iter().flat_map(|j| {
            let ready = j.not_before.unwrap_or(now).max(answers_open);
            [Some(ready), j.deadline].into_iter().flatten()
        });
        let chats = self
            .sends
            .iter()
            .chain(
                self.waiting
                    .as_ref()
                    .filter(|_| self.waiting_at_front())
                    .and_then(|w| w.parts.front()),
            )
            .chain(&self.deletes)
            .chain(&self.edits)
            .filter_map(|j| {
                let chat = j.chat()?;
                let chat_at = self.next_allowed.get(&chat).copied().unwrap_or(now);
                Some(chat_at.max(j.not_before.unwrap_or(now)).max(now))
            });
        answers.chain(chats).min()
    }

    fn mark_sent(&mut self, chat: i64, now: Instant) {
        self.next_allowed.insert(chat, now + self.interval);
    }

    /// `429`: holds the chat (or all answers) until `until` and puts the job back first.
    fn throttle(&mut self, job: Job, until: Instant) {
        match job.chat() {
            Some(chat) => {
                self.next_allowed.insert(chat, until);
            }
            None => self.answers_paused_until = Some(until),
        }
        self.lane(&job).push_front(job);
    }

    /// Puts a job back first in its lane, to be tried again at `at`.
    fn retry_at(&mut self, mut job: Job, at: Instant) {
        job.not_before = Some(at);
        self.lane(&job).push_front(job);
    }

    fn lane(&mut self, job: &Job) -> &mut VecDeque<Job> {
        match &job.kind {
            Kind::Answer { .. } => &mut self.answers,
            Kind::SendPart { .. } => self.send_lane(job.tag),
            Kind::Delete { .. } => &mut self.deletes,
            Kind::Edit { .. } | Kind::ClearButtons { .. } => &mut self.edits,
        }
    }

    fn send_lane(&mut self, tag: u64) -> &mut VecDeque<Job> {
        if let Some(waiting) = self.waiting.as_mut().filter(|w| w.tag == tag) {
            &mut waiting.parts
        } else {
            &mut self.sends
        }
    }

    /// Records a sent part; returns the outcome once the last part is out.
    fn part_sent(&mut self, tag: u64, message_id: i64, last: bool) -> Option<SendOutcome> {
        let ids = self.sent_parts.entry(tag).or_default();
        ids.push(message_id);
        if last {
            let message_ids = self.sent_parts.remove(&tag).unwrap_or_default();
            return Some(SendOutcome::Sent { tag, message_ids });
        }
        None
    }

    /// Drops the remaining parts of a failed job's message and returns the failure.
    fn fail(&mut self, job: Job, error: &ApiError) -> SendOutcome {
        let tag = job.tag;
        let mut unsent = Vec::new();
        let mut maybe_sent = false;
        if let Kind::SendPart { text, .. } = job.kind {
            unsent.push(text.as_str().to_owned());
            maybe_sent = !error.surely_not_applied();
            self.send_lane(tag).retain(|j| {
                if j.tag != tag {
                    return true;
                }
                if let Kind::SendPart { text, .. } = &j.kind {
                    unsent.push(text.as_str().to_owned());
                }
                false
            });
        }
        SendOutcome::Failed {
            tag,
            message_ids: self.sent_parts.remove(&tag).unwrap_or_default(),
            error: error.to_string(),
            unsent,
            maybe_sent,
        }
    }
}

/// The calls the dispatcher makes: [`BotApi`] in the product, a stand-in in tests. Texts
/// and keyboards arrive filtered.
pub trait MessageApi: Send + Sync {
    /// `sendMessage`; returns the new message id.
    fn send(
        &self,
        chat_id: i64,
        text: &FilteredText,
        keyboard: Option<&FilteredKeyboard>,
        silent: bool,
    ) -> impl Future<Output = Result<i64, ApiError>> + Send;
    /// `editMessageText`.
    fn edit(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &FilteredText,
        keyboard: Option<&FilteredKeyboard>,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
    /// `editMessageReplyMarkup` with no buttons.
    fn clear_buttons(
        &self,
        chat_id: i64,
        message_id: i64,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
    /// `deleteMessage`.
    fn delete(
        &self,
        chat_id: i64,
        message_id: i64,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
    /// `answerCallbackQuery`.
    fn answer(
        &self,
        query_id: &str,
        text: Option<&FilteredText>,
    ) -> impl Future<Output = Result<(), ApiError>> + Send;
}

impl MessageApi for BotApi {
    async fn send(
        &self,
        chat_id: i64,
        text: &FilteredText,
        keyboard: Option<&FilteredKeyboard>,
        silent: bool,
    ) -> Result<i64, ApiError> {
        self.send_message(chat_id, text, keyboard, silent)
            .await
            .map(|m| m.message_id)
    }

    fn edit(
        &self,
        chat_id: i64,
        message_id: i64,
        text: &FilteredText,
        keyboard: Option<&FilteredKeyboard>,
    ) -> impl Future<Output = Result<(), ApiError>> + Send {
        self.edit_message_text(chat_id, message_id, text, keyboard)
    }

    fn clear_buttons(
        &self,
        chat_id: i64,
        message_id: i64,
    ) -> impl Future<Output = Result<(), ApiError>> + Send {
        self.edit_message_reply_markup(chat_id, message_id, None)
    }

    fn delete(
        &self,
        chat_id: i64,
        message_id: i64,
    ) -> impl Future<Output = Result<(), ApiError>> + Send {
        self.delete_message(chat_id, message_id)
    }

    fn answer(
        &self,
        query_id: &str,
        text: Option<&FilteredText>,
    ) -> impl Future<Output = Result<(), ApiError>> + Send {
        self.answer_callback_query(query_id, text)
    }
}

/// Runs the queue against the API until cancelled or the input closes and drains.
#[derive(Debug)]
pub struct Dispatcher<A, F> {
    api: A,
    filter: F,
    queue: SendQueue,
    owner_requests: Option<mpsc::Receiver<OwnerRequest>>,
}

impl<A: MessageApi, F: TextFilter> Dispatcher<A, F> {
    /// A dispatcher with the usual pace ([`CHAT_INTERVAL`]) and limits. The filter is
    /// required: there is no way to send text that skipped it.
    pub fn new(api: A, filter: F) -> Self {
        Self::with_settings(api, filter, CHAT_INTERVAL, QueueLimits::default())
    }

    /// A dispatcher with another pace and limits (tests).
    pub fn with_settings(api: A, filter: F, interval: Duration, limits: QueueLimits) -> Self {
        Self {
            api,
            filter,
            queue: SendQueue::new(interval, limits),
            owner_requests: None,
        }
    }

    pub(crate) fn with_owner_requests(mut self, requests: mpsc::Receiver<OwnerRequest>) -> Self {
        self.owner_requests = Some(requests);
        self
    }

    /// Sends what arrives on `input`, reporting on `outcomes`. Ends when `cancel` fires,
    /// or when `input` is closed and everything queued is sent. While the queue is full,
    /// `input` is not read.
    pub async fn run(
        self,
        input: mpsc::Receiver<Outgoing>,
        outcomes: mpsc::Sender<SendOutcome>,
        cancel: CancellationToken,
    ) {
        let (_sender, epoch) = watch::channel(0);
        self.run_for_link(input, outcomes, cancel, epoch, |item| (0, item.into()))
            .await;
    }

    pub(crate) async fn run_for_link<T>(
        mut self,
        mut input: mpsc::Receiver<T>,
        outcomes: mpsc::Sender<SendOutcome>,
        cancel: CancellationToken,
        mut link: watch::Receiver<u64>,
        unpack: impl Fn(T) -> (u64, Queued),
    ) {
        let mut epoch = *link.borrow_and_update();
        let mut interrupted = None;
        let mut received: Option<(u64, Queued)> = None;
        let mut input_open = true;
        let mut approved: Option<OwnerRequest> = None;
        loop {
            let current = *link.borrow_and_update();
            if current != epoch {
                epoch = current;
                for outcome in self.queue.revoke_link(interrupted.take()) {
                    if outcomes.send(outcome).await.is_err() {
                        return;
                    }
                }
            }
            let now = Instant::now();
            if let Some((issued, item)) = received.take() {
                let immediate =
                    if issued == epoch || matches!(item.item, Outgoing::ClearButtons { .. }) {
                        self.queue.push(item, &self.filter, now)
                    } else {
                        vec![SendOutcome::Dropped {
                            tag: item.item.tag(),
                            reason: DropReason::Unlinked,
                        }]
                    };
                for outcome in immediate {
                    if outcomes.send(outcome).await.is_err() {
                        return;
                    }
                }
            }
            for outcome in self.queue.take_expired(now) {
                if outcomes.send(outcome).await.is_err() {
                    return;
                }
            }
            let mut approved_due = None;
            if let Some(request) = approved.take()
                && now < request.deadline
            {
                let chat = request.chat();
                let allowed = self.queue.next_allowed.get(&chat).copied().unwrap_or(now);
                if now >= allowed {
                    let pause = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return,
                        result = request.dispatch(&link, &cancel) => result,
                    };
                    if let Some(pause) = pause {
                        let next = Instant::now() + pause.max(self.queue.interval);
                        self.queue.next_allowed.insert(chat, next);
                    }
                } else if allowed < request.deadline {
                    approved_due = Some(allowed);
                    approved = Some(request);
                }
            }
            if let Some(job) = self.queue.pop_ready(now) {
                let tag = job.tag;
                let required = (!matches!(job.kind, Kind::ClearButtons { .. })).then_some(epoch);
                let outcome = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    outcome = begin_request(self.execute(job, now), &link, required) => outcome,
                };
                let Some(outcome) = outcome else {
                    interrupted = Some(tag);
                    continue;
                };
                if let Some(outcome) = outcome
                    && outcomes.send(outcome).await.is_err()
                {
                    return;
                }
                continue;
            }
            if !input_open && self.queue.is_empty() {
                return;
            }
            let due = self
                .queue
                .next_due(now)
                .into_iter()
                .chain(approved_due)
                .min();
            let accept = input_open && !self.queue.is_full();
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                Ok(()) = link.changed() => {}
                owner = async {
                    match &mut self.owner_requests {
                        Some(requests) => requests.recv().await,
                        None => std::future::pending().await,
                    }
                }, if approved.is_none() => match owner {
                    Some(request) => approved = Some(request),
                    None => self.owner_requests = None,
                },
                item = input.recv(), if accept => match item {
                    Some(item) => received = Some(unpack(item)),
                    None => input_open = false,
                },
                () = sleep_until(due) => {}
            }
        }
    }

    async fn execute(&mut self, mut job: Job, now: Instant) -> Option<SendOutcome> {
        if let Some(chat) = job.chat() {
            self.queue.mark_sent(chat, now);
        }
        job.attempts += 1;
        let tag = job.tag;
        let result = match &job.kind {
            Kind::SendPart {
                chat_id,
                text,
                keyboard,
                silent,
                last,
            } => match self
                .api
                .send(*chat_id, text, keyboard.as_ref(), *silent)
                .await
            {
                Ok(id) => return self.queue.part_sent(tag, id, *last),
                Err(e) => Err(e),
            },
            Kind::Edit {
                chat_id,
                message_id,
                text,
                keyboard,
            } => {
                self.api
                    .edit(*chat_id, *message_id, text, keyboard.as_ref())
                    .await
            }
            Kind::ClearButtons {
                chat_id,
                message_id,
            } => match self.api.clear_buttons(*chat_id, *message_id).await {
                Err(ApiError::Api {
                    code: 400,
                    description,
                }) if matches!(
                    description.as_str(),
                    "Bad Request: message to edit not found"
                        | "Bad Request: message can't be edited"
                        | "Bad Request: chat not found"
                ) =>
                {
                    Ok(())
                }
                Err(ApiError::Api {
                    code: 403,
                    description,
                }) if description == "Forbidden: user is deactivated" => Ok(()),
                result => result,
            },
            Kind::Delete {
                chat_id,
                message_id,
            } => self.api.delete(*chat_id, *message_id).await,
            Kind::Answer { query_id, text } => self.api.answer(query_id, text.as_ref()).await,
        };
        let error = match result {
            Ok(()) => return Some(SendOutcome::Done { tag }),
            Err(e) => e,
        };
        if let ApiError::RetryAfter(wait) = error {
            tracing::info!(wait_secs = wait.as_secs(), "telegram send throttled");
            // A flood-control refusal is not an attempt.
            job.attempts -= 1;
            self.queue.throttle(job, Instant::now() + wait);
            return None;
        }
        let repeatable = error.surely_not_applied() || (job.idempotent() && error.is_transient());
        if repeatable && job.attempts < RETRY_ATTEMPTS {
            let pause = RETRY_FIRST.saturating_mul(1u32 << (job.attempts - 1).min(8));
            tracing::info!(attempt = job.attempts, %error, "telegram send repeated");
            self.queue.retry_at(job, Instant::now() + pause);
            return None;
        }
        tracing::warn!(%error, "telegram send failed");
        Some(self.queue.fail(job, &error))
    }
}

// The first poll hands an attempt to the HTTP client while the epoch is protected
// from unlink. Once handed off, keep its receipt (especially a prompt's message id).
// A retry or another part needs a fresh admission.
async fn begin_request<F: Future>(
    request: F,
    link: &watch::Receiver<u64>,
    required: Option<u64>,
) -> Option<F::Output> {
    let mut request = std::pin::pin!(request);
    let mut started = false;
    poll_fn(|cx| {
        if started {
            return request.as_mut().poll(cx).map(Some);
        }
        let epoch = link.borrow();
        if required.is_some_and(|r| r != *epoch) {
            return Poll::Ready(None);
        }
        started = true;
        request.as_mut().poll(cx).map(Some)
    })
    .await
}

async fn sleep_until(due: Option<Instant>) {
    match due {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::PlainFilter;
    use crate::types::InlineButton;

    fn queue() -> SendQueue {
        SendQueue::new(CHAT_INTERVAL, QueueLimits::default())
    }

    fn send(tag: u64, chat_id: i64, text: &str) -> Outgoing {
        Outgoing::Send {
            tag,
            chat_id,
            text: text.into(),
            keyboard: None,
            silent: false,
        }
    }

    fn edit(tag: u64, message_id: i64, text: &str) -> Outgoing {
        Outgoing::EditStatus {
            tag,
            chat_id: 1,
            message_id,
            text: text.into(),
            keyboard: None,
        }
    }

    #[test]
    fn one_message_a_second_per_chat() {
        let mut q = queue();
        let t0 = Instant::now();
        q.push(send(1, 1, "a"), &PlainFilter, t0);
        q.push(send(2, 1, "b"), &PlainFilter, t0);
        q.push(send(3, 2, "c"), &PlainFilter, t0);
        let first = q.pop_ready(t0).unwrap();
        assert_eq!(first.tag, 1);
        q.mark_sent(1, t0);
        // Chat 1 waits; chat 2 may go.
        let second = q.pop_ready(t0).unwrap();
        assert_eq!(second.tag, 3);
        q.mark_sent(2, t0);
        assert_eq!(q.pop_ready(t0), None);
        assert_eq!(q.next_due(t0), Some(t0 + CHAT_INTERVAL));
        assert_eq!(q.pop_ready(t0 + CHAT_INTERVAL).unwrap().tag, 2);
    }

    #[test]
    fn sends_go_before_deletes_and_edits() {
        let mut q = queue();
        let t0 = Instant::now();
        q.push(edit(1, 5, "status"), &PlainFilter, t0);
        q.push(
            Outgoing::Delete {
                tag: 2,
                chat_id: 1,
                message_id: 6,
            },
            &PlainFilter,
            t0,
        );
        q.push(send(3, 1, "news"), &PlainFilter, t0);
        let order: Vec<u64> = std::iter::from_fn(|| q.pop_ready(t0))
            .map(|j| j.tag)
            .collect();
        assert_eq!(order, vec![3, 2, 1]);
    }

    #[test]
    fn newer_status_edit_replaces_pending_one_but_sends_are_kept() {
        let mut q = queue();
        let t0 = Instant::now();
        assert!(q.push(edit(1, 5, "step 1"), &PlainFilter, t0).is_empty());
        assert_eq!(
            q.push(edit(2, 5, "step 2"), &PlainFilter, t0),
            vec![SendOutcome::Superseded { tag: 1 }]
        );
        assert!(q.push(edit(3, 6, "other"), &PlainFilter, t0).is_empty());
        q.push(send(4, 1, "one"), &PlainFilter, t0);
        q.push(send(5, 1, "one"), &PlainFilter, t0);
        let mut tags = Vec::new();
        let mut now = t0;
        while !q.is_empty() {
            if let Some(job) = q.pop_ready(now) {
                tags.push(job.tag);
                q.mark_sent(1, now);
            }
            now += CHAT_INTERVAL;
        }
        assert_eq!(tags, vec![4, 5, 2, 3]);
    }

    #[test]
    fn long_text_is_split_with_buttons_on_the_last_part() {
        let mut q = queue();
        let keyboard = InlineKeyboard::row(vec![InlineButton {
            text: "Ok".into(),
            callback_data: "k".into(),
        }]);
        let line = "x".repeat(100);
        let text = [line.as_str(); 100].join("\n");
        let mut now = Instant::now();
        q.push(
            Outgoing::Send {
                tag: 1,
                chat_id: 1,
                text,
                keyboard: Some(keyboard),
                silent: false,
            },
            &PlainFilter,
            now,
        );
        let mut parts = Vec::new();
        while let Some(job) = q.pop_ready(now) {
            q.mark_sent(1, now);
            parts.push(job);
            now += CHAT_INTERVAL;
        }
        assert_eq!(parts.len(), 3);
        for (i, part) in parts.iter().enumerate() {
            let Kind::SendPart {
                text,
                keyboard: kb,
                last,
                ..
            } = &part.kind
            else {
                panic!("not a part");
            };
            assert!(crate::split::utf16_len(text.as_str()) <= MAX_TEXT_UNITS);
            assert_eq!(*last, i == 2);
            assert_eq!(kb.is_some(), i == 2);
        }
    }

    #[test]
    fn every_text_passes_the_filter() {
        struct Mask;
        impl TextFilter for Mask {
            fn filter(&self, text: &str) -> String {
                text.replace("secret", "‹masked›")
            }
        }
        let mut q = queue();
        let t0 = Instant::now();
        q.push(
            Outgoing::Send {
                tag: 1,
                chat_id: 1,
                text: "a secret".into(),
                keyboard: Some(InlineKeyboard::row(vec![InlineButton {
                    text: "secret label".into(),
                    callback_data: "k".into(),
                }])),
                silent: false,
            },
            &Mask,
            t0,
        );
        q.push(edit(2, 5, "secret status"), &Mask, t0);
        q.push(
            Outgoing::Answer {
                tag: 3,
                query_id: "q".into(),
                text: Some("secret".into()),
            },
            &Mask,
            t0,
        );
        let later = t0 + Duration::from_secs(1);
        let jobs: Vec<Job> = std::iter::from_fn(|| q.pop_ready(later)).collect();
        assert_eq!(jobs.len(), 3);
        assert!(!format!("{jobs:?}").contains("secret"));
    }

    #[test]
    fn empty_message_fails_at_once() {
        let mut q = queue();
        let out = q.push(send(1, 1, " \n "), &PlainFilter, Instant::now());
        assert!(matches!(
            out.as_slice(),
            [SendOutcome::Failed { tag: 1, .. }]
        ));
        assert!(q.is_empty());
    }

    #[test]
    fn full_queues_refuse_excess_edits_and_oversized_messages() {
        let limits = QueueLimits {
            per_chat_units: 3,
            total_units: 5,
            total_bytes: 1024,
        };
        let mut q = SendQueue::new(CHAT_INTERVAL, limits);
        let t0 = Instant::now();
        let mut dropped = Vec::new();
        for id in 0..10u32 {
            for outcome in q.push(
                edit(u64::from(id), i64::from(id), "hello"),
                &PlainFilter,
                t0,
            ) {
                dropped.push(outcome);
            }
        }
        assert_eq!(q.units(), 3);
        assert_eq!(dropped.len(), 7);
        assert!(dropped.iter().all(|o| matches!(
            o,
            SendOutcome::Dropped {
                reason: DropReason::QueueFull,
                ..
            }
        )));
        // Another chat still has room, up to the total.
        for tag in 10..14 {
            q.push(send(tag, 2, "hello"), &PlainFilter, t0);
        }
        assert_eq!(q.units(), 5);
        assert!(q.is_full());
        // Bytes count too.
        let mut small = SendQueue::new(
            CHAT_INTERVAL,
            QueueLimits {
                per_chat_units: 100,
                total_units: 100,
                total_bytes: 8,
            },
        );
        assert!(
            small
                .push(send(1, 1, "12345678"), &PlainFilter, t0)
                .is_empty()
        );
        assert_eq!(
            small.push(send(2, 1, "123456789"), &PlainFilter, t0),
            vec![SendOutcome::Dropped {
                tag: 2,
                reason: DropReason::QueueFull
            }]
        );
    }

    #[test]
    fn a_throttled_answer_waits_for_retry_after_without_holding_chats() {
        let mut q = queue();
        let t0 = Instant::now();
        q.push(
            Outgoing::Answer {
                tag: 1,
                query_id: "q".into(),
                text: None,
            },
            &PlainFilter,
            t0,
        );
        q.push(send(2, 1, "hi"), &PlainFilter, t0);
        let answer = q.pop_ready(t0).unwrap();
        q.throttle(answer, t0 + Duration::from_secs(5));
        // The answer is held; the chat message may go.
        let next = q.pop_ready(t0).unwrap();
        assert_eq!(next.tag, 2);
        assert_eq!(q.pop_ready(t0 + Duration::from_secs(4)), None);
        assert_eq!(q.next_due(t0), Some(t0 + Duration::from_secs(5)));
        assert_eq!(q.pop_ready(t0 + Duration::from_secs(5)).unwrap().tag, 1);
    }
}

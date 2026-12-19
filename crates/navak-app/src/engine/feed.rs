//! Reading one session's feed through the bridge (`docs/ipc.md`, «Лента
//! сессии», «Правило клиента»).
//!
//! The window shows up to [`FEED_SLOTS`] feeds side by side, one per slot,
//! and names every opening with a [`FeedTicket`] that carries its slot. The
//! bridge keeps the jobs of each slot's current ticket only: opening another
//! session in a slot (or closing it) drops the queued jobs of the slot's
//! previous one and abandons its call that is under way, so a slow page of
//! the old session never lands in the new one. What comes back carries its
//! ticket, and the window throws away anything with an older one. Slots
//! never retire each other's tickets.
//!
//! The bridge does no joining of its own: it reads pages, resumes the event
//! stream and forwards what arrives in order; [`crate::feed::Feed`] in the
//! window applies the rules. A job that fails because the connection broke
//! stays queued and runs again on the next connection; one the engine
//! refused is reported once.

use navak_core::model::SessionId;
use navak_ipc::{
    Client, ClientError, ErrorCode, ImageData, ImageFile, Resumed, StreamPosition, ToolOutput,
    TranscriptPage,
};

use super::drain::Drain;

/// Items asked for per transcript page: the protocol's default. A page of
/// 200 items of up to 16 KiB is far below the 4 MiB page limit and is read
/// in a few milliseconds.
pub const PAGE_LIMIT: u32 = 200;

/// Pages a reload reads at most while looking for an item the window
/// already shows. Two thousand items cover a long absence; past them the
/// window gets the newest pages without a joint to its history.
pub(crate) const CATCH_UP_PAGES: usize = 10;

/// Feeds the window may show at once, each in a slot of its own.
pub const FEED_SLOTS: u8 = 4;

/// Where the slot sits in a ticket's number: the low bits count openings.
const SLOT_SHIFT: u32 = 56;

/// Names one opening of a feed; a newer ticket of the same slot retires
/// every older one of that slot. The slot is in the high byte, so a plain
/// `FeedTicket(n)` is an opening of slot 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct FeedTicket(pub u64);

impl FeedTicket {
    /// The ticket before the first opening of `slot`.
    pub fn first_of(slot: u8) -> Self {
        Self(u64::from(slot) << SLOT_SHIFT)
    }

    /// The slot the opening belongs to.
    pub fn slot(self) -> u8 {
        (self.0 >> SLOT_SHIFT) as u8
    }

    /// The next opening of the same slot.
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }

    /// Whether this ticket retires `other`: a newer opening of its slot.
    pub fn supersedes(self, other: Self) -> bool {
        self.slot() == other.slot() && self > other
    }
}

/// What the window wants read for the feed it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedJob {
    /// Read the newest page and start the live stream after it: on opening,
    /// and again after a gap.
    Open {
        /// The session.
        session: SessionId,
        /// Keys of items the window shows already (a reload): older pages
        /// are read too, up to [`CATCH_UP_PAGES`], until one of them is
        /// among the items, so the window can join the page to them.
        known: Vec<String>,
    },
    /// Continue the live stream after `after` (a new connection).
    Resume {
        /// The session.
        session: SessionId,
        /// The last event the window applied.
        after: Option<StreamPosition>,
    },
    /// Read the page before `before`.
    Older {
        /// The session.
        session: SessionId,
        /// The cursor of the oldest page shown.
        before: String,
    },
    /// Read the whole output of one tool call.
    ToolOutput {
        /// The session.
        session: SessionId,
        /// The call.
        tool_use_id: String,
    },
    /// Read the bytes of one picture.
    Image {
        /// The session.
        session: SessionId,
        /// The picture.
        image_id: String,
    },
}

impl FeedJob {
    /// The session the job reads.
    pub fn session(&self) -> &SessionId {
        match self {
            Self::Open { session, .. }
            | Self::Resume { session, .. }
            | Self::Older { session, .. }
            | Self::ToolOutput { session, .. }
            | Self::Image { session, .. } => session,
        }
    }

    fn method(&self) -> &'static str {
        match self {
            Self::Open { .. } => "sessions.transcript",
            Self::Resume { .. } => "events.resume",
            Self::Older { .. } => "sessions.transcript(before)",
            Self::ToolOutput { .. } => "sessions.tool_output",
            Self::Image { .. } => "sessions.image",
        }
    }
}

/// Why a feed job did not give what was asked, in terms the window acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedError {
    /// The cursor no longer fits the transcript (`conflict`): read the feed
    /// again from the newest page.
    Stale,
    /// The session is gone (`not_found`).
    NotFound,
    /// The engine does not offer the feed (an engine older than 1.5) or
    /// refused the request.
    Unsupported,
    /// Anything else; details are in the log.
    Failed,
}

impl FeedError {
    /// Classifies a refusal; the engine's text goes to the log only.
    pub fn from_error(error: &ClientError) -> Self {
        match error {
            ClientError::Rpc(refused) => match refused.code {
                ErrorCode::Conflict => Self::Stale,
                ErrorCode::NotFound => Self::NotFound,
                ErrorCode::BadRequest | ErrorCode::UnknownMethod => Self::Unsupported,
                _ => Self::Failed,
            },
            _ => Self::Failed,
        }
    }
}

/// What a feed job brought, in the order it happened.
#[derive(Debug)]
pub enum FeedUpdate {
    /// The newest page: show it (again, after a gap).
    Newest(TranscriptPage),
    /// The answer of `events.resume`; the events it replayed came before
    /// it as ordinary engine events.
    Resumed(Resumed),
    /// An older page, for the top.
    Older(TranscriptPage),
    /// The whole output of a tool call.
    ToolOutput(ToolOutput),
    /// A picture, or why there is none.
    Image {
        /// The picture.
        image_id: String,
        /// Where it lies or its bytes, or why the engine did not give it.
        result: Result<ImagePayload, ImageRefusal>,
    },
    /// A job failed; which one says `job`.
    Failed {
        /// The job's kind: [`FeedJob::Open`] and friends, without data.
        job: FeedJobKind,
        /// Why.
        error: FeedError,
    },
}

/// A [`FeedJob`] without its data, for reporting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedJobKind {
    /// [`FeedJob::Open`].
    Open,
    /// [`FeedJob::Resume`].
    Resume,
    /// [`FeedJob::Older`].
    Older,
    /// [`FeedJob::ToolOutput`].
    ToolOutput,
    /// [`FeedJob::Image`].
    Image,
}

impl From<&FeedJob> for FeedJobKind {
    fn from(job: &FeedJob) -> Self {
        match job {
            FeedJob::Open { .. } => Self::Open,
            FeedJob::Resume { .. } => Self::Resume,
            FeedJob::Older { .. } => Self::Older,
            FeedJob::ToolOutput { .. } => Self::ToolOutput,
            FeedJob::Image { .. } => Self::Image,
        }
    }
}

/// How the engine gave a picture.
#[derive(Debug)]
pub enum ImagePayload {
    /// A file on the engine's disk (protocol 1.10): the window reads it
    /// itself, as it decodes.
    File(ImageFile),
    /// The bytes in base64: an engine older than 1.10, or one whose
    /// picture cache is off.
    Bytes(ImageData),
}

/// Why the engine gave no bytes for a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageRefusal {
    /// Larger than `sessions.image` sends (`too_large`).
    TooLarge,
    /// The engine does not have it (`not_found`).
    NotFound,
    /// Any other refusal, an old engine among them.
    Other,
}

impl ImageRefusal {
    fn from_error(error: &ClientError) -> Self {
        match error {
            ClientError::Rpc(refused) => match refused.code {
                ErrorCode::TooLarge => Self::TooLarge,
                ErrorCode::NotFound => Self::NotFound,
                _ => Self::Other,
            },
            _ => Self::Other,
        }
    }
}

/// The jobs of one slot: those of its newest ticket only.
#[derive(Debug, Default)]
struct Slot {
    ticket: FeedTicket,
    /// The session the slot shows; `None` once closed.
    session: Option<SessionId>,
    jobs: std::collections::VecDeque<FeedJob>,
}

/// The feed jobs the bridge holds: per slot, those of its newest ticket.
#[derive(Debug, Default)]
pub(crate) struct FeedQueue {
    /// The slots the window named so far.
    slots: std::collections::BTreeMap<u8, Slot>,
    /// Sessions the connection may be subscribed to for the feeds: one is
    /// added before its subscription is asked for and removed only once
    /// the engine answered its unsubscription, so a call abandoned halfway
    /// never loses track of one.
    pub(crate) subscribed: Vec<SessionId>,
    /// A slot was closed or moved to another session: subscriptions no
    /// slot wants any more are to end.
    pub(crate) unsubscribe: bool,
    /// The slot after the one whose job ran last: slots take turns, so a
    /// long reload in one never holds the others back.
    turn: u8,
}

impl FeedQueue {
    /// Whether `ticket` is its slot's current one.
    pub(crate) fn is_current(&self, ticket: FeedTicket) -> bool {
        self.slots
            .get(&ticket.slot())
            .is_some_and(|slot| slot.ticket == ticket)
    }

    /// Takes a job of `ticket`. A newer ticket drops every queued job of
    /// the older ones of its slot; a job of an older ticket is dropped
    /// itself.
    pub(crate) fn push(&mut self, ticket: FeedTicket, job: FeedJob) {
        let slot = self.slots.entry(ticket.slot()).or_default();
        if slot.ticket.supersedes(ticket) {
            return;
        }
        if slot.ticket != ticket {
            slot.ticket = ticket;
            slot.jobs.clear();
        }
        if slot.session.as_ref() != Some(job.session()) {
            // The slot's previous session may have no feed left.
            self.unsubscribe |= slot.session.is_some();
            slot.session = Some(job.session().clone());
        }
        slot.jobs.push_back(job);
    }

    /// The window closed the slot's feed: nothing more to read there.
    pub(crate) fn close(&mut self, ticket: FeedTicket) {
        let slot = self.slots.entry(ticket.slot()).or_default();
        if slot.ticket.supersedes(ticket) {
            return;
        }
        slot.ticket = ticket;
        slot.jobs.clear();
        slot.session = None;
        self.unsubscribe = true;
    }

    /// Whether anything waits to run: a job, or the end of a subscription.
    pub(crate) fn has_work(&self) -> bool {
        self.unsubscribe || self.slots.values().any(|slot| !slot.jobs.is_empty())
    }

    /// The next job with its ticket, the slots taking turns.
    pub(crate) fn pop(&mut self) -> Option<(FeedTicket, FeedJob)> {
        let index = self
            .slots
            .range(self.turn..)
            .chain(self.slots.range(..self.turn))
            .find(|(_, slot)| !slot.jobs.is_empty())
            .map(|(index, _)| *index)?;
        self.turn = index.wrapping_add(1);
        let slot = self.slots.get_mut(&index)?;
        slot.jobs.pop_front().map(|job| (slot.ticket, job))
    }

    /// Puts a job back in front: its connection broke before it finished.
    /// A job of a retired ticket is not put back.
    pub(crate) fn retry(&mut self, ticket: FeedTicket, job: FeedJob) {
        if let Some(slot) = self.slots.get_mut(&ticket.slot())
            && slot.ticket == ticket
        {
            slot.jobs.push_front(job);
        }
    }

    /// The sessions some slot shows: their live events must go on.
    pub(crate) fn wanted(&self) -> Vec<SessionId> {
        self.slots
            .values()
            .filter_map(|slot| slot.session.clone())
            .collect()
    }

    /// The connection is new: nothing is subscribed on it.
    pub(crate) fn connection_lost(&mut self) {
        self.subscribed.clear();
        self.unsubscribe = false;
    }
}

/// What running one job gave, in the order the window must see it: `lead`,
/// then the events the job's calls held in the [`Drain`] (the replay of
/// `events.resume` among them), then `update`.
#[derive(Default)]
pub(crate) struct JobOutcome {
    /// The newest page of an opening: before the replayed events.
    pub(crate) lead: Option<FeedUpdate>,
    /// What to tell the window last.
    pub(crate) update: Option<FeedUpdate>,
}

/// Runs one job on `client`. An error the engine answered with becomes
/// [`FeedUpdate::Failed`]; any other error is returned, and the job should
/// run again on the next connection.
pub(crate) async fn run(
    client: &Client,
    drain: &mut Drain,
    subscribed: &mut Vec<SessionId>,
    wanted: &[SessionId],
    job: &FeedJob,
) -> Result<JobOutcome, ClientError> {
    let session = job.session().clone();
    // Live events go on only for the sessions some slot shows.
    let mut keep = wanted.to_vec();
    if !keep.contains(&session) {
        keep.push(session.clone());
    }
    end_subscriptions(client, drain, subscribed, &keep).await?;
    let result = attempt(client, drain, subscribed, &session, job).await;
    match result {
        Ok(outcome) => Ok(outcome),
        Err(error @ ClientError::Rpc(_)) => {
            tracing::warn!(
                method = job.method(),
                session = %session.0,
                %error,
                "the engine refused a feed request"
            );
            Ok(JobOutcome {
                update: Some(FeedUpdate::Failed {
                    job: FeedJobKind::from(job),
                    error: FeedError::from_error(&error),
                }),
                ..JobOutcome::default()
            })
        }
        Err(error) => Err(error),
    }
}

/// Ends the feeds' subscriptions but those of `keep`. Each is forgotten
/// only once the engine answered, so an abandoned call leaves it to the
/// next one.
pub(crate) async fn end_subscriptions(
    client: &Client,
    drain: &mut Drain,
    subscribed: &mut Vec<SessionId>,
    keep: &[SessionId],
) -> Result<(), ClientError> {
    while let Some(previous) = subscribed
        .iter()
        .find(|session| !keep.contains(session))
        .cloned()
    {
        if let Err(error) = drain
            .during(client.unsubscribe(Some(previous.clone())))
            .await
        {
            refused_or(error)?;
        }
        subscribed.retain(|session| session != &previous);
    }
    Ok(())
}

async fn attempt(
    client: &Client,
    drain: &mut Drain,
    subscribed: &mut Vec<SessionId>,
    session: &SessionId,
    job: &FeedJob,
) -> Result<JobOutcome, ClientError> {
    match job {
        FeedJob::Open { known, .. } => {
            let page = newest_pages(client, drain, session, known).await?;
            let after = page.live.clone();
            let resumed = resume(client, drain, subscribed, session, after).await?;
            Ok(JobOutcome {
                lead: Some(FeedUpdate::Newest(page)),
                update: Some(FeedUpdate::Resumed(resumed)),
            })
        }
        FeedJob::Resume { after, .. } => {
            let resumed = resume(client, drain, subscribed, session, after.clone()).await?;
            Ok(JobOutcome {
                lead: None,
                update: Some(FeedUpdate::Resumed(resumed)),
            })
        }
        FeedJob::Older { before, .. } => {
            let page = drain
                .during(client.transcript(session.clone(), Some(before.clone()), PAGE_LIMIT))
                .await?;
            Ok(JobOutcome {
                update: Some(FeedUpdate::Older(page)),
                ..JobOutcome::default()
            })
        }
        FeedJob::ToolOutput { tool_use_id, .. } => {
            let output = drain
                .during(client.tool_output(session.clone(), tool_use_id.clone()))
                .await?;
            Ok(JobOutcome {
                update: Some(FeedUpdate::ToolOutput(output)),
                ..JobOutcome::default()
            })
        }
        FeedJob::Image { image_id, .. } => {
            let result = match image(client, drain, session, image_id).await {
                Ok(data) => Ok(data),
                // A refusal is the picture's state; a broken connection
                // runs the job again.
                Err(error @ ClientError::Rpc(_)) => {
                    tracing::debug!(%error, "the engine gave no picture");
                    Err(ImageRefusal::from_error(&error))
                }
                Err(error) => return Err(error),
            };
            Ok(JobOutcome {
                update: Some(FeedUpdate::Image {
                    image_id: image_id.clone(),
                    result,
                }),
                ..JobOutcome::default()
            })
        }
    }
}

/// A picture as a file, or as bytes from an engine that cannot give files
/// (older than 1.10: refused before anything is sent; its cache off:
/// `unavailable`).
async fn image(
    client: &Client,
    drain: &mut Drain,
    session: &SessionId,
    image_id: &str,
) -> Result<ImagePayload, ClientError> {
    match drain
        .during(client.image_file(session.clone(), image_id.to_owned()))
        .await
    {
        Ok(file) => return Ok(ImagePayload::File(file)),
        Err(ClientError::UnsupportedVersion { .. }) => {}
        Err(ClientError::Rpc(refused)) if refused.code == ErrorCode::Unavailable => {}
        Err(error) => return Err(error),
    }
    drain
        .during(client.image(session.clone(), image_id.to_owned()))
        .await
        .map(ImagePayload::Bytes)
}

/// The newest page; with `known` keys, joined with older pages until one of
/// them is among the items (or the start, or [`CATCH_UP_PAGES`]). The
/// joined page keeps the newest page's `live` and the oldest one's cursor.
async fn newest_pages(
    client: &Client,
    drain: &mut Drain,
    session: &SessionId,
    known: &[String],
) -> Result<TranscriptPage, ClientError> {
    let mut page = drain
        .during(client.transcript(session.clone(), None, PAGE_LIMIT))
        .await?;
    let reaches = |page: &TranscriptPage| {
        page.items.iter().any(|item| {
            item.event
                .item_key()
                .is_some_and(|key| known.contains(&key))
        })
    };
    let mut read = 1;
    while !known.is_empty() && read < CATCH_UP_PAGES && !reaches(&page) {
        let Some(before) = page.next_cursor.clone() else {
            break;
        };
        let older = match drain
            .during(client.transcript(session.clone(), Some(before), PAGE_LIMIT))
            .await
        {
            Ok(older) => older,
            // The file changed under the cursor: what was read is still
            // the newest, only without a joint.
            Err(ClientError::Rpc(refused)) => {
                tracing::debug!(%refused, "stopped reading back for a reload");
                break;
            }
            Err(error) => return Err(error),
        };
        let mut items = older.items;
        items.append(&mut page.items);
        page.items = items;
        page.next_cursor = older.next_cursor;
        read += 1;
    }
    Ok(page)
}

/// `events.resume` for `session`, its replay held in `drain` in order (the
/// engine writes it before the answer). Held as it arrives, so a job
/// abandoned halfway loses none of it. The session counts as subscribed
/// before the call: the engine may subscribe the connection although the
/// answer never comes.
async fn resume(
    client: &Client,
    drain: &mut Drain,
    subscribed: &mut Vec<SessionId>,
    session: &SessionId,
    after: Option<StreamPosition>,
) -> Result<Resumed, ClientError> {
    if !subscribed.contains(session) {
        subscribed.push(session.clone());
    }
    drain
        .during(client.resume_events(session.clone(), after))
        .await
}

/// An engine refusal is not a broken connection: unsubscribing from a
/// session that is gone is fine.
fn refused_or(error: ClientError) -> Result<(), ClientError> {
    match error {
        ClientError::Rpc(refused) => {
            tracing::debug!(%refused, "the engine refused to unsubscribe");
            Ok(())
        }
        other => Err(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(name: &str) -> FeedJob {
        FeedJob::Open {
            session: SessionId(name.to_owned()),
            known: Vec::new(),
        }
    }

    #[test]
    fn a_newer_ticket_drops_the_jobs_of_the_older_one() {
        let mut queue = FeedQueue::default();
        queue.push(FeedTicket(1), open("a"));
        queue.push(
            FeedTicket(1),
            FeedJob::Older {
                session: SessionId("a".to_owned()),
                before: "b1".to_owned(),
            },
        );
        queue.push(FeedTicket(2), open("b"));
        assert_eq!(queue.pop(), Some((FeedTicket(2), open("b"))));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn a_late_job_of_a_retired_ticket_is_ignored() {
        let mut queue = FeedQueue::default();
        queue.push(FeedTicket(3), open("b"));
        queue.push(FeedTicket(2), open("a"));
        queue.retry(FeedTicket(2), open("a"));
        assert_eq!(queue.pop(), Some((FeedTicket(3), open("b"))));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn closing_the_feed_drops_its_jobs() {
        let mut queue = FeedQueue::default();
        queue.push(FeedTicket(1), open("a"));
        queue.close(FeedTicket(2));
        assert_eq!(queue.pop(), None);
        queue.retry(FeedTicket(1), open("a"));
        assert_eq!(queue.pop(), None);
    }

    #[test]
    fn a_broken_job_runs_again_first() {
        let mut queue = FeedQueue::default();
        queue.push(FeedTicket(1), open("a"));
        queue.push(
            FeedTicket(1),
            FeedJob::ToolOutput {
                session: SessionId("a".to_owned()),
                tool_use_id: "t".to_owned(),
            },
        );
        let (ticket, job) = queue.pop().unwrap_or((FeedTicket(0), open("x")));
        queue.retry(ticket, job);
        assert_eq!(queue.pop(), Some((FeedTicket(1), open("a"))));
    }

    #[test]
    fn slots_keep_their_own_tickets() {
        let mut queue = FeedQueue::default();
        let a = FeedTicket::first_of(0).next();
        let b = FeedTicket::first_of(1).next();
        queue.push(a, open("a"));
        // A ticket of slot 1 is "greater" but retires nothing of slot 0.
        queue.push(b, open("b"));
        assert!(queue.is_current(a) && queue.is_current(b));
        assert_eq!(queue.pop(), Some((a, open("a"))));
        assert_eq!(queue.pop(), Some((b, open("b"))));
        let id = |name: &str| SessionId(name.to_owned());
        assert_eq!(queue.wanted(), vec![id("a"), id("b")]);
        // Closing slot 1 leaves slot 0 alone.
        queue.close(b.next());
        assert!(queue.is_current(a));
        assert_eq!(queue.wanted(), vec![id("a")]);
        assert!(queue.has_work(), "the closed slot's subscription is to end");
    }

    #[test]
    fn slots_take_turns() {
        let mut queue = FeedQueue::default();
        let a = FeedTicket::first_of(0).next();
        let b = FeedTicket::first_of(2).next();
        for _ in 0..2 {
            queue.push(a, open("a"));
            queue.push(b, open("b"));
        }
        let order: Vec<u8> = std::iter::from_fn(|| queue.pop())
            .map(|(ticket, _)| ticket.slot())
            .collect();
        assert_eq!(order, vec![0, 2, 0, 2]);
    }

    #[test]
    fn a_ticket_knows_its_slot() {
        let ticket = FeedTicket::first_of(3).next().next();
        assert_eq!(ticket.slot(), 3);
        assert_eq!(FeedTicket(7).slot(), 0);
        assert!(ticket.supersedes(FeedTicket::first_of(3)));
        assert!(!ticket.supersedes(FeedTicket::first_of(2).next()));
    }

    #[test]
    fn picture_refusals_say_why() {
        use navak_ipc::RpcError;
        let refused = |code| ClientError::Rpc(RpcError::new(code, "raw"));
        assert_eq!(
            ImageRefusal::from_error(&refused(ErrorCode::TooLarge)),
            ImageRefusal::TooLarge
        );
        assert_eq!(
            ImageRefusal::from_error(&refused(ErrorCode::NotFound)),
            ImageRefusal::NotFound
        );
        assert_eq!(
            ImageRefusal::from_error(&refused(ErrorCode::UnknownMethod)),
            ImageRefusal::Other
        );
    }

    #[test]
    fn engine_refusals_map_to_what_the_window_does() {
        use navak_ipc::RpcError;
        let refused = |code| ClientError::Rpc(RpcError::new(code, "raw"));
        assert_eq!(
            FeedError::from_error(&refused(ErrorCode::Conflict)),
            FeedError::Stale
        );
        assert_eq!(
            FeedError::from_error(&refused(ErrorCode::UnknownMethod)),
            FeedError::Unsupported
        );
        assert_eq!(
            FeedError::from_error(&ClientError::Disconnected),
            FeedError::Failed
        );
    }
}

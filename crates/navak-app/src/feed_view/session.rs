//! What the feed view does with the bridge, without any drawing.
//!
//! [`FeedSession`] holds the [`Feed`] of the session on screen and follows
//! the client rule of `docs/ipc.md` («Правило клиента»): open with the
//! newest page and the live stream after it, read the newest page again on
//! a `gap` or a skipped number, resume after the last applied event on a new
//! connection, older pages on demand. Every opening gets a new
//! [`FeedTicket`]; whatever arrives with an older one is dropped, so a page
//! of the previous session never lands in the new one. Each call answers
//! with the commands for the bridge; the view sends them.
//!
//! Reading again after a gap keeps what the user reads. The request names
//! the newest items shown, the bridge reads back until it meets one of
//! them, and [`Feed::reopen`] joins the result to the rows above it: the
//! history and the row being read stay. While it runs no older page is
//! asked for (its cursor may belong to the rows about to be replaced) and
//! an older page that comes after it is dropped. If it fails the rows stay
//! with [`Phase::Behind`] and a retry; if nothing could be joined the
//! feed is the newest pages and the view says so ([`Reloaded::Replaced`]).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use navak_core::event::{AgentEvent, Truncation};
use navak_core::model::{SessionId, Timestamp};
use navak_ipc::ToolOutput;

use crate::engine::{Command, FeedError, FeedJob, FeedJobKind, FeedTicket, FeedUpdate};
use crate::feed::Feed;

/// Bytes of whole tool outputs kept at most, text and line index (the newest asked for, and the
/// one on screen, always stay). One answer may be 4 MiB (`docs/ipc.md`,
/// «Пределы»); past this, the oldest is dropped and read again if wanted.
pub const OUTPUT_CACHE_BYTES: usize = 8 << 20;

/// Item keys a reload names for the bridge to read back to.
const KNOWN_KEYS: usize = 32;

/// Where the feed on screen stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No session is selected.
    NoSession,
    /// The first page is being read.
    Loading,
    /// The feed is shown.
    Ready,
    /// The feed is shown but may miss events: reading it again after a gap
    /// failed. A retry reads it again and keeps the rows meanwhile.
    Behind(FeedError),
    /// The first page could not be read.
    Failed(FeedError),
}

impl Phase {
    /// Whether rows are shown and follow the live stream.
    pub fn shows_rows(self) -> bool {
        matches!(self, Self::Ready | Self::Behind(_))
    }
}

/// How a reload after a gap went, for the view's reading position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reloaded {
    /// The new rows joined the ones shown: the reading position holds.
    Joined,
    /// Nothing could be joined: the feed is the newest pages only.
    Replaced,
}

/// Why the feed is read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reload {
    /// After a gap: join the new pages to the rows shown.
    Join,
    /// The transcript file changed: the rows shown no longer match it.
    Fresh,
}

/// Lines between two entries of [`FullText`]'s index. An entry for every
/// line would cost eight bytes a line: 4 MiB of blank lines would hold
/// 32 MiB of index. One for every sixteenth costs a quarter of a byte a
/// line, and finding a line walks at most fifteen others.
const INDEX_STEP: usize = 16;

/// The whole output of a tool call, with where every sixteenth line starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FullText {
    output: ToolOutput,
    /// Byte offset of line `k * INDEX_STEP`, for every `k`.
    marks: Vec<u32>,
    lines: usize,
    longest: usize,
}

impl FullText {
    /// Indexes the lines of `output`.
    pub fn new(output: ToolOutput) -> Self {
        let text = &output.content;
        let mut marks = Vec::new();
        let (mut lines, mut longest, mut longest_len) = (0, 0, 0);
        let mut start = 0;
        while start < text.len() {
            let end = text[start..]
                .find('\n')
                .map_or(text.len(), |at| start + at + 1);
            if lines % INDEX_STEP == 0 {
                marks.push(u32::try_from(start).unwrap_or(u32::MAX));
            }
            let len = trim_break(&text[start..end]).len();
            if len > longest_len {
                (longest, longest_len) = (lines, len);
            }
            lines += 1;
            start = end;
        }
        marks.shrink_to_fit();
        Self {
            output,
            marks,
            lines,
            longest,
        }
    }

    /// The index of the longest line, by bytes.
    pub fn longest_line(&self) -> usize {
        self.longest
    }

    /// The answer.
    pub fn output(&self) -> &ToolOutput {
        &self.output
    }

    /// Number of lines, as [`str::lines`] counts them.
    pub fn line_count(&self) -> usize {
        self.lines
    }

    /// Line `index` without its line break.
    pub fn line(&self, index: usize) -> &str {
        let text = &self.output.content;
        let Some(&mark) = self.marks.get(index / INDEX_STEP) else {
            return "";
        };
        let mut start = mark as usize;
        for _ in 0..index % INDEX_STEP {
            match text.get(start..).and_then(|rest| rest.find('\n')) {
                Some(at) => start += at + 1,
                None => return "",
            }
        }
        let rest = text.get(start..).unwrap_or_default();
        let end = rest.find('\n').map_or(rest.len(), |at| at + 1);
        trim_break(&rest[..end])
    }

    /// Bytes it holds: the text and its index.
    pub fn bytes(&self) -> usize {
        self.output.content.len() + self.marks.capacity() * std::mem::size_of::<u32>()
    }
}

fn trim_break(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// Where each line of `text` starts, as [`str::lines`] splits it.
pub fn line_starts(text: &str) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut starts = vec![0];
    starts.extend(
        text.match_indices('\n')
            .map(|(at, _)| at + 1)
            .filter(|&at| at < text.len()),
    );
    starts
}

/// Line `index` of `text` whose lines start at `starts`.
pub fn line_at<'a>(text: &'a str, starts: &[usize], index: usize) -> &'a str {
    let Some(&start) = starts.get(index) else {
        return "";
    };
    let end = starts.get(index + 1).copied().unwrap_or(text.len());
    let line = text.get(start..end).unwrap_or_default();
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// The whole output of a tool call, as far as it was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FullOutput {
    /// Asked, not here yet.
    Loading,
    /// Here.
    Ready(Arc<FullText>),
    /// The engine could not give it.
    Failed,
}

/// The feed of the session on screen and its dealings with the bridge.
#[derive(Default)]
pub struct FeedSession {
    session: Option<SessionId>,
    ticket: FeedTicket,
    feed: Feed,
    phase: Option<Phase>,
    /// The newest page was asked for again and has not come yet.
    reloading: Option<Reload>,
    /// The newest page came again: the view keeps its place, or says why
    /// it could not.
    reloaded: Option<Reloaded>,
    /// The feed was just opened: the view goes to its end.
    opened: bool,
    /// The link to the engine is down.
    link_down: bool,
    outputs: HashMap<String, FullOutput>,
    /// Whole outputs held, oldest first, and their bytes.
    held: VecDeque<String>,
    held_bytes: usize,
    /// The tool call whose whole output is open.
    viewing: Option<String>,
}

impl FeedSession {
    /// No session yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The session shown, if any.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// The current ticket.
    pub fn ticket(&self) -> FeedTicket {
        self.ticket
    }

    /// Starts counting openings after `ticket`: a feed shown in a slot
    /// takes up the slot's numbering where its last feed left it, so a late
    /// answer to that one is never taken for its own.
    pub fn continue_after(&mut self, ticket: FeedTicket) {
        if self.session.is_none() {
            self.ticket = ticket;
        }
    }

    /// Bytes of the whole tool outputs held: for measurements.
    pub fn output_bytes(&self) -> usize {
        self.held_bytes
    }

    /// The feed.
    pub fn feed(&self) -> &Feed {
        &self.feed
    }

    /// The feed, to expand rows and take changes.
    pub fn feed_mut(&mut self) -> &mut Feed {
        &mut self.feed
    }

    /// Where the feed stands.
    pub fn phase(&self) -> Phase {
        self.phase.unwrap_or(Phase::NoSession)
    }

    /// Whether the link to the engine is down.
    pub fn link_down(&self) -> bool {
        self.link_down
    }

    /// Whether an older page is being read.
    pub fn loading_older(&self) -> bool {
        self.feed.is_loading_older()
    }

    /// Whether shown rows are being read again after a gap.
    pub fn catching_up(&self) -> bool {
        self.reloading.is_some() && self.phase().shows_rows()
    }

    /// The whole output of a call, if it was asked for.
    pub fn output(&self, tool_use_id: &str) -> Option<&FullOutput> {
        self.outputs.get(tool_use_id)
    }

    /// The whole output of a call while its card shows it ("Show all"),
    /// with how the engine cut it: what a selection over the card copies,
    /// as the card draws it.
    pub fn shown_output(&self, tool_use_id: &str) -> Option<(&str, Option<Truncation>)> {
        if self.viewing.as_deref() != Some(tool_use_id) {
            return None;
        }
        self.whole_output(tool_use_id)
    }

    /// The whole output of a call once it is here, with how the engine
    /// cut it: what copying the call's block takes.
    pub fn whole_output(&self, tool_use_id: &str) -> Option<(&str, Option<Truncation>)> {
        match self.outputs.get(tool_use_id)? {
            FullOutput::Ready(text) => {
                let output = text.output();
                Some((output.content.as_str(), output.truncated))
            }
            _ => None,
        }
    }

    /// The call whose whole output is open.
    pub fn viewing(&self) -> Option<&str> {
        self.viewing.as_deref()
    }

    /// Takes the "just opened" mark: the view goes to the end once.
    pub fn take_opened(&mut self) -> bool {
        std::mem::take(&mut self.opened)
    }

    /// Takes the "read again" mark: the view returns to its anchor, or
    /// tells the reader it could not.
    pub fn take_reloaded(&mut self) -> Option<Reloaded> {
        self.reloaded.take()
    }

    /// Shows `session` (or nothing). A different session starts a new
    /// ticket: the bridge drops the old one's jobs and abandons its call.
    /// The same session again changes nothing.
    pub fn select(&mut self, session: Option<SessionId>) -> Vec<Command> {
        if session == self.session {
            return Vec::new();
        }
        self.ticket = self.ticket.next();
        self.feed = Feed::new();
        self.outputs.clear();
        self.held.clear();
        self.held_bytes = 0;
        self.viewing = None;
        self.reloading = None;
        self.reloaded = None;
        self.opened = false;
        self.session = session.clone();
        match session {
            Some(session) => {
                self.phase = Some(Phase::Loading);
                vec![Command::Feed {
                    ticket: self.ticket,
                    job: FeedJob::Open {
                        session,
                        known: Vec::new(),
                    },
                }]
            }
            None => {
                self.phase = Some(Phase::NoSession);
                vec![Command::CloseFeed(self.ticket)]
            }
        }
    }

    /// Reads the feed again: the retry button, on a failed first page or
    /// on a feed that is behind. Rows shown stay meanwhile.
    pub fn retry(&mut self) -> Vec<Command> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        if matches!(self.phase(), Phase::Failed(_)) {
            self.phase = Some(Phase::Loading);
        }
        self.reload(session, Reload::Join)
    }

    /// Lets the history go: the feed is read again from its newest page,
    /// which replaces the rows (ids of rows seen before are kept, so a
    /// place among them is found again once their page is read back).
    /// Nothing while the feed shows no rows or a reload is on its way.
    pub fn let_history_go(&mut self) -> Vec<Command> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        if !self.phase().shows_rows() || self.reloading.is_some() || self.feed.is_empty() {
            return Vec::new();
        }
        self.reload(session, Reload::Fresh)
    }

    /// Whether a reload of the newest page is on its way.
    pub fn is_reloading(&self) -> bool {
        self.reloading.is_some()
    }

    fn reload(&mut self, session: SessionId, why: Reload) -> Vec<Command> {
        if let Some(current) = self.reloading {
            // A stale cursor says the file changed: the page on its way
            // (asked after the older page, and the bridge runs jobs in
            // order, so read from the changed file) must replace the rows
            // rather than keep the old history and its cursor above it.
            if why == Reload::Fresh && current == Reload::Join {
                self.reloading = Some(Reload::Fresh);
            }
            return Vec::new();
        }
        self.reloading = Some(why);
        let known = match why {
            Reload::Join => self.feed.newest_keys(KNOWN_KEYS),
            Reload::Fresh => Vec::new(),
        };
        vec![Command::Feed {
            ticket: self.ticket,
            job: FeedJob::Open { session, known },
        }]
    }

    /// Something a feed job brought.
    pub fn on_update(&mut self, ticket: FeedTicket, update: FeedUpdate) -> Vec<Command> {
        if ticket != self.ticket {
            return Vec::new();
        }
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        match update {
            FeedUpdate::Newest(page) => {
                let again = self.phase().shows_rows() && !self.feed.is_empty();
                let why = self.reloading.take();
                if again {
                    let joined = match why {
                        Some(Reload::Fresh) => {
                            self.feed.open(page);
                            false
                        }
                        Some(Reload::Join) | None => self.feed.reopen(page),
                    };
                    self.reloaded = Some(if joined {
                        Reloaded::Joined
                    } else {
                        Reloaded::Replaced
                    });
                } else {
                    self.feed.open(page);
                    self.opened = true;
                }
                self.phase = Some(Phase::Ready);
                Vec::new()
            }
            FeedUpdate::Resumed(resumed) => {
                if self.feed.resumed(&resumed) {
                    Vec::new()
                } else {
                    self.reload(session, Reload::Join)
                }
            }
            FeedUpdate::Older(page) => {
                // Asked for before a reload replaced the rows it belonged
                // to: its cursor is not this feed's.
                if self.feed.is_loading_older() {
                    self.feed.prepend(page);
                }
                Vec::new()
            }
            FeedUpdate::ToolOutput(output) => {
                self.output_came(output);
                Vec::new()
            }
            FeedUpdate::Failed { job, error } => match job {
                FeedJobKind::Open => {
                    self.reloading = None;
                    self.phase = Some(if self.feed.is_empty() {
                        Phase::Failed(error)
                    } else {
                        Phase::Behind(error)
                    });
                    Vec::new()
                }
                // A cursor that no longer fits: the file changed.
                FeedJobKind::Older if error == FeedError::Stale => {
                    self.feed.older_failed();
                    self.reload(session, Reload::Fresh)
                }
                FeedJobKind::Older => {
                    self.feed.older_failed();
                    Vec::new()
                }
                FeedJobKind::Resume => self.reload(session, Reload::Join),
                FeedJobKind::ToolOutput => {
                    for output in self.outputs.values_mut() {
                        if *output == FullOutput::Loading {
                            *output = FullOutput::Failed;
                        }
                    }
                    Vec::new()
                }
                // Pictures answer with their own update; the view takes it
                // before the model.
                FeedJobKind::Image => Vec::new(),
            },
            FeedUpdate::Image { .. } => Vec::new(),
        }
    }

    /// Keeps a whole output that was asked for, within
    /// [`OUTPUT_CACHE_BYTES`]: the oldest others go first.
    fn output_came(&mut self, output: ToolOutput) {
        let id = output.tool_use_id.clone();
        if self.outputs.get(&id) != Some(&FullOutput::Loading) {
            return;
        }
        let text = FullText::new(output);
        self.held_bytes += text.bytes();
        self.held.push_back(id.clone());
        self.outputs
            .insert(id.clone(), FullOutput::Ready(Arc::new(text)));
        while self.held_bytes > OUTPUT_CACHE_BYTES {
            let Some(at) = self
                .held
                .iter()
                .position(|old| *old != id && self.viewing.as_ref() != Some(old))
            else {
                break;
            };
            if let Some(old) = self.held.remove(at) {
                self.forget_output(&old);
            }
        }
    }

    fn forget_output(&mut self, id: &str) {
        if let Some(FullOutput::Ready(text)) = self.outputs.remove(id) {
            self.held_bytes = self.held_bytes.saturating_sub(text.bytes());
        }
        self.held.retain(|old| old != id);
    }

    /// A live event of `session_id`. Events of other sessions, and events
    /// before the first page, are dropped.
    pub fn on_event(
        &mut self,
        session_id: &SessionId,
        seq: Option<u64>,
        at: Option<Timestamp>,
        event: AgentEvent,
    ) -> Vec<Command> {
        if self.session.as_ref() != Some(session_id) || !self.phase().shows_rows() {
            return Vec::new();
        }
        self.feed.apply(seq, at, event);
        if self.feed.needs_reload() {
            return self.reload(session_id.clone(), Reload::Join);
        }
        Vec::new()
    }

    /// The link state changed.
    pub fn set_link_down(&mut self, down: bool) {
        self.link_down = down;
    }

    /// A new connection after a lost one: continue the stream after the
    /// last applied event, or read the feed again if it is behind. A feed
    /// still waiting for a page needs nothing: the bridge runs that job
    /// again by itself.
    pub fn on_reconnected(&mut self) -> Vec<Command> {
        self.link_down = false;
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        if self.reloading.is_some() {
            return Vec::new();
        }
        match self.phase() {
            Phase::Behind(_) => self.reload(session, Reload::Join),
            Phase::Ready => vec![Command::Feed {
                ticket: self.ticket,
                job: FeedJob::Resume {
                    session,
                    after: self.feed.position().cloned(),
                },
            }],
            Phase::NoSession | Phase::Loading | Phase::Failed(_) => Vec::new(),
        }
    }

    /// Asks for the older page when the view nears the top. Not while the
    /// feed is read again: the cursor may belong to rows about to go.
    pub fn load_older(&mut self) -> Vec<Command> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        if !self.phase().shows_rows() || self.reloading.is_some() {
            return Vec::new();
        }
        match self.feed.begin_older() {
            Some(before) => vec![Command::Feed {
                ticket: self.ticket,
                job: FeedJob::Older { session, before },
            }],
            None => Vec::new(),
        }
    }

    /// Asks for the whole output of a call, once while it is held.
    pub fn ask_output(&mut self, tool_use_id: &str) -> Vec<Command> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        if matches!(
            self.outputs.get(tool_use_id),
            Some(FullOutput::Loading | FullOutput::Ready(_))
        ) {
            return Vec::new();
        }
        self.outputs
            .insert(tool_use_id.to_owned(), FullOutput::Loading);
        vec![Command::Feed {
            ticket: self.ticket,
            job: FeedJob::ToolOutput {
                session,
                tool_use_id: tool_use_id.to_owned(),
            },
        }]
    }

    /// Asks for the bytes of picture `image_id` of the session shown.
    pub fn ask_image(&self, image_id: &str) -> Vec<Command> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        vec![Command::Feed {
            ticket: self.ticket,
            job: FeedJob::Image {
                session,
                image_id: image_id.to_owned(),
            },
        }]
    }

    /// Opens the whole output of a call: read from the engine when the
    /// preview was `cut`, otherwise the preview holds it all.
    pub fn show_output(&mut self, tool_use_id: &str, cut: bool) -> Vec<Command> {
        self.viewing = Some(tool_use_id.to_owned());
        if cut {
            self.ask_output(tool_use_id)
        } else {
            Vec::new()
        }
    }

    /// Closes the whole output and lets its text go.
    pub fn hide_output(&mut self) {
        if let Some(id) = self.viewing.take() {
            self.forget_output(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use navak_ipc::{Resumed, StreamPosition, TranscriptPage};

    use super::*;
    use crate::feed::tests::{answer, call, page, position, text_delta, turn_end, user};
    use crate::feed_view::copy::{
        self, COPY_LIMIT_BYTES, FeedSelection, selected_text, selection_copy,
    };
    use crate::feed_view::select;

    fn id(name: &str) -> SessionId {
        SessionId(name.to_owned())
    }

    fn resumed(seq: u64, gap: bool) -> FeedUpdate {
        FeedUpdate::Resumed(Resumed {
            position: StreamPosition {
                epoch: "e".to_owned(),
                seq,
            },
            replayed: 0,
            gap,
        })
    }

    fn turn(n: usize) -> Vec<AgentEvent> {
        vec![
            user(&format!("u{n}"), "go"),
            answer(&format!("a{n}"), "done"),
            turn_end(Some(&format!("t{n}"))),
        ]
    }

    fn opened_with(events: Vec<AgentEvent>, live: u64) -> FeedSession {
        let mut session = FeedSession::new();
        session.select(Some(id("a")));
        let ticket = session.ticket();
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(events, Some("b1"), Some(live))),
        );
        session.on_update(ticket, resumed(live, false));
        session
    }

    #[test]
    fn switching_sessions_retires_the_old_ticket() {
        let mut session = FeedSession::new();
        let first = session.select(Some(id("a")));
        let old = session.ticket();
        let second = session.select(Some(id("b")));
        let new = session.ticket();
        assert!(new > old);
        assert!(
            matches!(&first[..], [Command::Feed { job: FeedJob::Open { session, .. }, .. }] if session.0 == "a")
        );
        assert!(
            matches!(&second[..], [Command::Feed { ticket, job: FeedJob::Open { session, .. } }] if *ticket == new && session.0 == "b")
        );
        // The slow page of the first session arrives late and is dropped.
        session.on_update(old, FeedUpdate::Newest(page(turn(0), None, Some(3))));
        assert_eq!(session.phase(), Phase::Loading);
        assert!(session.feed().is_empty());
        // Its live events too.
        session.on_event(&id("a"), Some(4), None, text_delta("late"));
        assert!(session.feed().is_empty());
        // Selecting nothing closes the feed with a newer ticket still.
        let closed = session.select(None);
        assert!(matches!(&closed[..], [Command::CloseFeed(ticket)] if *ticket > new));
    }

    #[test]
    fn a_skipped_number_reads_the_newest_page_again_without_duplicates() {
        let mut session = opened_with(turn(0), 3);
        let ticket = session.ticket();
        assert_eq!(session.feed().len(), 3);
        assert!(session.take_opened());
        // Event 4 arrives, then 6: number 5 was lost.
        assert!(
            session
                .on_event(&id("a"), Some(4), None, user("u1", "next"))
                .is_empty()
        );
        let reload = session.on_event(&id("a"), Some(6), None, answer("a1", "partial"));
        assert!(matches!(
            &reload[..],
            [Command::Feed {
                job: FeedJob::Open { .. },
                ..
            }]
        ));
        // Further events do not ask again while the page is on its way.
        assert!(
            session
                .on_event(&id("a"), Some(7), None, text_delta("x"))
                .is_empty()
        );
        let before: Vec<_> = (0..session.feed().len())
            .filter_map(|i| session.feed().id_at(i))
            .collect();
        // The newest page has everything, the old items included.
        let mut all = turn(0);
        all.extend(turn(1));
        session.on_update(ticket, FeedUpdate::Newest(page(all, Some("b1"), Some(9))));
        session.on_update(ticket, resumed(9, false));
        assert_eq!(session.feed().len(), 6, "no row twice");
        assert_eq!(
            session.take_reloaded(),
            Some(Reloaded::Joined),
            "the view keeps its place"
        );
        assert_eq!(
            session.feed().id_at(0),
            before.first().copied(),
            "rows seen before keep their ids"
        );
        // A late duplicate of what the page already covers is stale.
        session.on_event(&id("a"), Some(8), None, answer("a1", "done"));
        assert_eq!(session.feed().len(), 6);
    }

    #[test]
    fn a_gap_on_resume_reads_the_newest_page_again() {
        let mut session = FeedSession::new();
        session.select(Some(id("a")));
        let ticket = session.ticket();
        session.on_update(ticket, FeedUpdate::Newest(page(turn(0), None, Some(3))));
        let commands = session.on_update(ticket, resumed(10, true));
        assert!(matches!(
            &commands[..],
            [Command::Feed {
                job: FeedJob::Open { .. },
                ..
            }]
        ));
    }

    #[test]
    fn a_new_connection_resumes_after_the_last_applied_event() {
        let mut session = opened_with(turn(0), 3);
        session.on_event(&id("a"), Some(4), None, text_delta("x"));
        session.set_link_down(true);
        let commands = session.on_reconnected();
        assert!(!session.link_down());
        assert!(matches!(
            &commands[..],
            [Command::Feed {
                job: FeedJob::Resume {
                    after: Some(StreamPosition { seq: 4, .. }),
                    ..
                },
                ..
            }]
        ));
    }

    #[test]
    fn older_pages_are_asked_for_once_and_a_stale_cursor_reloads() {
        let mut session = opened_with(turn(1), 3);
        let ticket = session.ticket();
        let first = session.load_older();
        assert!(
            matches!(&first[..], [Command::Feed { job: FeedJob::Older { before, .. }, .. }] if before == "b1")
        );
        assert!(session.load_older().is_empty(), "one page at a time");
        session.on_update(
            ticket,
            FeedUpdate::Failed {
                job: FeedJobKind::Older,
                error: FeedError::Failed,
            },
        );
        assert_eq!(
            session.load_older().len(),
            1,
            "may ask again after a failure"
        );
        let reload = session.on_update(
            ticket,
            FeedUpdate::Failed {
                job: FeedJobKind::Older,
                error: FeedError::Stale,
            },
        );
        assert!(matches!(
            &reload[..],
            [Command::Feed {
                job: FeedJob::Open { known, .. },
                ..
            }] if known.is_empty()
        ));
        assert!(
            session.load_older().is_empty(),
            "not with the cursor of rows about to be replaced"
        );
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(turn(1), Some("b1"), Some(3))),
        );
        assert_eq!(session.load_older().len(), 1, "the new cursor");
        session.on_update(ticket, FeedUpdate::Older(page(turn(0), None, None)));
        assert_eq!(session.feed().len(), 6);
        assert!(session.load_older().is_empty(), "the start is reached");
    }

    #[test]
    fn a_stale_cursor_during_a_gap_reload_leaves_no_old_rows_or_cursor() {
        let mut session = opened_with(turn(0), 3);
        let ticket = session.ticket();
        let older = session.load_older();
        assert!(
            matches!(&older[..], [Command::Feed { job: FeedJob::Older { before, .. }, .. }] if before == "b1")
        );
        // A number is skipped while the older page is on its way.
        session.on_event(&id("a"), Some(4), None, user("u1", "next"));
        let join = session.on_event(&id("a"), Some(6), None, answer("a1", "partial"));
        assert!(matches!(
            &join[..],
            [Command::Feed { job: FeedJob::Open { known, .. }, .. }] if !known.is_empty()
        ));
        // The older page finds the file changed under its cursor.
        session.on_update(
            ticket,
            FeedUpdate::Failed {
                job: FeedJobKind::Older,
                error: FeedError::Stale,
            },
        );
        // The reload answers with the new file, which still has `a0`.
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(
                vec![answer("a0", "done"), turn_end(Some("t9"))],
                Some("c2"),
                Some(9),
            )),
        );
        let rows: Vec<String> = (0..session.feed().len())
            .filter_map(|i| session.feed().id_at(i))
            .filter_map(|id| session.feed().key(id).map(|key| format!("{key:?}")))
            .collect();
        assert_eq!(rows.len(), 2, "only the new file's rows: {rows:?}");
        let next = session.load_older();
        assert!(
            matches!(&next[..], [Command::Feed { job: FeedJob::Older { before, .. }, .. }] if before == "c2"),
            "the next page uses the new cursor: {next:?}"
        );
    }

    #[test]
    fn a_failed_first_page_shows_the_error_and_retry_reads_again() {
        let mut session = FeedSession::new();
        session.select(Some(id("a")));
        let ticket = session.ticket();
        session.on_update(
            ticket,
            FeedUpdate::Failed {
                job: FeedJobKind::Open,
                error: FeedError::NotFound,
            },
        );
        assert_eq!(session.phase(), Phase::Failed(FeedError::NotFound));
        let again = session.retry();
        assert_eq!(session.phase(), Phase::Loading);
        assert!(matches!(
            &again[..],
            [Command::Feed {
                job: FeedJob::Open { .. },
                ..
            }]
        ));
    }

    #[test]
    fn a_whole_output_is_asked_for_once() {
        let mut session = opened_with(turn(0), 3);
        assert_eq!(session.ask_output("t1").len(), 1);
        assert!(session.ask_output("t1").is_empty());
        assert_eq!(session.output("t1"), Some(&FullOutput::Loading));
    }

    fn users(range: std::ops::Range<usize>) -> Vec<AgentEvent> {
        range.map(|n| user(&format!("u{n}"), "x")).collect()
    }

    /// `u400..u600` with the cursor before `u400`, live up to 3.
    fn reading_history() -> FeedSession {
        let mut session = FeedSession::new();
        session.select(Some(id("a")));
        let ticket = session.ticket();
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(users(400..600), Some("before-400"), Some(3))),
        );
        session.on_update(ticket, resumed(3, false));
        session
    }

    fn row_of(session: &FeedSession, key: &str) -> Option<usize> {
        (0..session.feed().len()).find(|&i| {
            session
                .feed()
                .id_at(i)
                .and_then(|id| session.feed().key(id))
                .is_some_and(|k| format!("{k:?}").contains(&format!("\"{key}\"")))
        })
    }

    #[test]
    fn history_is_not_asked_for_while_the_feed_is_read_again_and_a_late_page_is_dropped() {
        let mut session = reading_history();
        let ticket = session.ticket();
        // Event 5 after 3: a gap, so the newest page is read again.
        let reload = session.on_event(&id("a"), Some(5), None, user("u600", "x"));
        assert!(matches!(
            &reload[..],
            [Command::Feed {
                job: FeedJob::Open { .. },
                ..
            }]
        ));
        let older = session.load_older();
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(users(650..850), Some("before-650"), Some(6))),
        );
        if !older.is_empty() {
            // The page asked for with the old cursor comes after the reload.
            session.on_update(
                ticket,
                FeedUpdate::Older(page(users(200..400), Some("before-200"), None)),
            );
        }
        assert!(older.is_empty(), "no history while the feed is read again");
        assert_eq!(session.feed().older_cursor(), Some("before-650"));
        assert_eq!(row_of(&session, "u200"), None, "no stale page spliced in");
    }

    #[test]
    fn a_failed_recovery_keeps_the_rows_and_shows_the_feed_as_behind_with_a_retry() {
        let mut session = reading_history();
        let ticket = session.ticket();
        let reload = session.on_update(ticket, resumed(10, true));
        assert_eq!(reload.len(), 1);
        session.on_update(
            ticket,
            FeedUpdate::Failed {
                job: FeedJobKind::Open,
                error: FeedError::Failed,
            },
        );
        assert_eq!(session.feed().len(), 200, "the rows stay readable");
        assert_ne!(
            session.phase(),
            Phase::Ready,
            "a feed known to miss events is not shown as current"
        );
        let again = session.retry();
        assert!(matches!(
            &again[..],
            [Command::Feed {
                job: FeedJob::Open { .. },
                ..
            }]
        ));
        assert_eq!(session.feed().len(), 200, "retrying keeps the rows");
    }

    #[test]
    fn a_reload_after_a_gap_keeps_the_history_being_read() {
        let mut session = reading_history();
        let ticket = session.ticket();
        assert_eq!(session.load_older().len(), 1);
        session.on_update(
            ticket,
            FeedUpdate::Older(page(users(200..400), Some("before-200"), None)),
        );
        let read = row_of(&session, "u250").unwrap_or(usize::MAX);
        let anchor = session.feed().anchor_at(read, 17.);
        let reload = session.on_update(ticket, resumed(10, true));
        assert_eq!(reload.len(), 1);
        // Twenty items came meanwhile; the newest page overlaps the feed.
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(users(420..620), Some("before-420"), Some(30))),
        );
        let found = anchor.and_then(|anchor| session.feed().locate(&anchor));
        assert_eq!(found, Some((read, 17.)), "the row read stays where it was");
        assert_eq!(row_of(&session, "u619"), Some(419));
        assert_eq!(session.feed().older_cursor(), Some("before-200"));
    }

    #[test]
    fn whole_outputs_stay_within_a_byte_budget_and_an_evicted_one_can_be_asked_again() {
        const BUDGET: usize = 8 << 20;
        let mut session = opened_with(turn(0), 3);
        let ticket = session.ticket();
        let ids: Vec<String> = (0..40).map(|n| format!("t{n}")).collect();
        for tool in &ids {
            assert_eq!(session.ask_output(tool).len(), 1);
            session.on_update(
                ticket,
                FeedUpdate::ToolOutput(ToolOutput {
                    tool_use_id: tool.clone(),
                    content: "x".repeat(1 << 20),
                    is_error: false,
                    truncated: None,
                }),
            );
        }
        let held: usize = ids
            .iter()
            .filter_map(|tool| match session.output(tool) {
                Some(FullOutput::Ready(text)) => Some(text.output().content.len()),
                _ => None,
            })
            .sum();
        assert!(held <= BUDGET, "{held} bytes held");
        assert!(
            matches!(session.output("t39"), Some(FullOutput::Ready(_))),
            "the newest stays"
        );
        assert_eq!(session.ask_output("t0").len(), 1, "evicted, so asked again");
    }

    #[test]
    fn the_line_index_of_whole_outputs_counts_towards_the_byte_budget() {
        let mut session = opened_with(turn(0), 3);
        let ticket = session.ticket();
        // Two outputs of blank lines near the wire limit: 8 MiB of text,
        // and an index entry for every line on top of it.
        for tool in ["a", "b"] {
            session.ask_output(tool);
            session.on_update(
                ticket,
                FeedUpdate::ToolOutput(ToolOutput {
                    tool_use_id: tool.to_owned(),
                    content: "\n".repeat(4 << 20),
                    is_error: false,
                    truncated: None,
                }),
            );
        }
        assert!(
            !matches!(session.output("a"), Some(FullOutput::Ready(_))),
            "text and index of both do not fit 8 MiB"
        );
        assert!(matches!(session.output("b"), Some(FullOutput::Ready(_))));
    }

    #[test]
    fn a_reload_names_the_newest_items_shown() {
        let mut session = reading_history();
        let reload = session.on_update(session.ticket(), resumed(10, true));
        let known = match &reload[..] {
            [
                Command::Feed {
                    job: FeedJob::Open { known, .. },
                    ..
                },
            ] => known.clone(),
            _ => Vec::new(),
        };
        assert_eq!(known.len(), KNOWN_KEYS);
        assert_eq!(known.first().map(String::as_str), Some("m:u599"));
    }

    #[test]
    fn a_reload_that_meets_nothing_shown_replaces_the_feed_and_says_so() {
        let mut session = reading_history();
        let ticket = session.ticket();
        session.on_update(ticket, resumed(10, true));
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(users(5000..5200), Some("before-5000"), Some(40))),
        );
        assert_eq!(session.take_reloaded(), Some(Reloaded::Replaced));
        assert_eq!(session.feed().len(), 200);
        assert_eq!(session.feed().older_cursor(), Some("before-5000"));
        assert_eq!(session.phase(), Phase::Ready);
    }

    #[test]
    fn a_feed_behind_reads_again_on_a_new_connection() {
        let mut session = reading_history();
        let ticket = session.ticket();
        session.on_update(ticket, resumed(10, true));
        session.on_update(
            ticket,
            FeedUpdate::Failed {
                job: FeedJobKind::Open,
                error: FeedError::Failed,
            },
        );
        let again = session.on_reconnected();
        assert!(matches!(
            &again[..],
            [Command::Feed {
                job: FeedJob::Open { .. },
                ..
            }]
        ));
        assert!(session.catching_up());
    }

    #[test]
    fn an_output_the_engine_did_not_cut_opens_without_a_request() {
        let mut session = opened_with(turn(0), 3);
        assert!(session.show_output("t1", false).is_empty());
        assert_eq!(session.viewing(), Some("t1"));
        session.hide_output();
        assert_eq!(session.viewing(), None);
        assert_eq!(
            session.show_output("t2", true).len(),
            1,
            "a cut one is read"
        );
    }

    #[test]
    fn whole_output_lines_split_as_lines_does() {
        for text in ["", "one", "a\r\nb\n\nc\n", "x\n\n", "\n"] {
            let full = FullText::new(ToolOutput {
                tool_use_id: "t".to_owned(),
                content: text.to_owned(),
                is_error: false,
                truncated: None,
            });
            let ours: Vec<&str> = (0..full.line_count()).map(|i| full.line(i)).collect();
            let std: Vec<&str> = text.lines().collect();
            assert_eq!(ours, std, "{text:?}");
        }
        // Past the sparse index's step, with lines of every length.
        let text: String = (0..100)
            .map(|n| format!("{}{n}\r\n", "ж".repeat(n % 7)))
            .collect();
        let full = FullText::new(ToolOutput {
            tool_use_id: "t".to_owned(),
            content: text.clone(),
            is_error: false,
            truncated: None,
        });
        let ours: Vec<&str> = (0..full.line_count()).map(|i| full.line(i)).collect();
        assert_eq!(ours, text.lines().collect::<Vec<_>>());
        assert_eq!(full.line(100), "");
    }

    fn s() -> &'static crate::i18n::FeedStrings {
        &crate::i18n::Language::English.strings().feed
    }

    fn said(range: std::ops::Range<usize>) -> Vec<AgentEvent> {
        range
            .map(|n| user(&format!("u{n}"), &format!("message {n}")))
            .collect()
    }

    fn text_of(session: &FeedSession, selection: &FeedSelection) -> String {
        selected_text(session.feed(), selection, s())
    }

    fn rows_between(session: &FeedSession, from: &str, to: &str) -> FeedSelection {
        let at = |key| {
            row_of(session, key)
                .and_then(|row| session.feed().id_at(row))
                .unwrap_or_else(|| panic!("row {key}"))
        };
        FeedSelection::rows(session.feed(), at(from), at(to))
            .unwrap_or_else(|| panic!("rows {from}..{to}"))
    }

    #[test]
    fn a_reload_that_replaces_the_feed_drops_the_selection() {
        let mut session = FeedSession::new();
        session.select(Some(id("a")));
        let ticket = session.ticket();
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(said(400..600), Some("before-400"), Some(3))),
        );
        session.on_update(ticket, resumed(3, false));
        let mut selection = Some(rows_between(&session, "u410", "u412"));
        let before = selection.map(|s| text_of(&session, &s));
        assert_eq!(
            before.as_deref(),
            Some("message 410\n\nmessage 411\n\nmessage 412")
        );
        session.on_update(ticket, resumed(10, true));
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(said(5000..5200), Some("before-5000"), Some(40))),
        );
        let reloaded = session.take_reloaded();
        assert_eq!(reloaded, Some(Reloaded::Replaced));
        select::follow(&mut selection, session.feed(), reloaded);
        let after = selection.map(|s| text_of(&session, &s));
        assert_eq!(
            after, None,
            "the selection moved onto rows the user never selected"
        );
    }

    #[test]
    fn a_reload_that_joins_the_feed_keeps_the_selection_on_its_rows() {
        let mut session = FeedSession::new();
        session.select(Some(id("a")));
        let ticket = session.ticket();
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(said(400..600), Some("before-400"), Some(3))),
        );
        session.on_update(ticket, resumed(3, false));
        let mut selection = Some(rows_between(&session, "u450", "u452"));
        let before = selection.map(|s| text_of(&session, &s));
        session.on_update(ticket, resumed(10, true));
        session.on_update(
            ticket,
            FeedUpdate::Newest(page(said(420..620), Some("before-420"), Some(30))),
        );
        let reloaded = session.take_reloaded();
        assert_eq!(reloaded, Some(Reloaded::Joined));
        select::follow(&mut selection, session.feed(), reloaded);
        assert_eq!(selection.map(|s| text_of(&session, &s)), before);
    }

    #[test]
    fn a_selection_over_a_card_copies_the_whole_output_the_card_shows() {
        let mut session = opened_with(
            vec![
                user("u1", "go"),
                call("c1", "t1", "Bash", serde_json::json!({ "command": "make" })),
                AgentEvent::ToolResult {
                    tool_kind: None,
                    tool_use_id: "t1".to_owned(),
                    content: "first\n…\nlast".to_owned(),
                    is_error: false,
                    parent_tool_use_id: None,
                    id: Some("r1".to_owned()),
                    truncated: Some(Truncation {
                        total_bytes: 90_000,
                        head_bytes: 6,
                    }),
                    images: Vec::new(),
                    tasks: None,
                },
                answer("a1", "done"),
            ],
            3,
        );
        let ticket = session.ticket();
        assert_eq!(session.show_output("t1", true).len(), 1);
        session.on_update(
            ticket,
            FeedUpdate::ToolOutput(ToolOutput {
                tool_use_id: "t1".to_owned(),
                content: "first\nonly in the whole output\nlast\n".to_owned(),
                is_error: false,
                truncated: None,
            }),
        );
        session.feed_mut().toggle(1);
        let copy_all = |session: &FeedSession| {
            selection_copy(
                session.feed(),
                &FeedSelection::All,
                |tool| session.shown_output(tool),
                s(),
                COPY_LIMIT_BYTES,
                &crate::secrets::Masker::off(),
            )
        };
        let copied = copy_all(&session);
        assert!(
            copied.text.contains("only in the whole output"),
            "the selection left out a line the card shows: {:?}",
            copied.text
        );
        assert!(copied.text.ends_with("last\n\ndone"), "{:?}", copied.text);
        // The single-block copy takes the same output.
        assert_eq!(
            copy::block_text(
                session.feed(),
                1,
                session.whole_output("t1"),
                s(),
                &crate::secrets::Masker::off(),
            )
            .map(|block| block.text),
            Some("first\nonly in the whole output\nlast".to_owned())
        );
        // "Show less": the card shows the preview again, and so does the copy.
        session.hide_output();
        assert!(copy_all(&session).text.contains("first\n…\nlast"));
    }

    #[test]
    fn unused_helpers_stay_linked() {
        // `position` builds the same positions the pages carry.
        let page: TranscriptPage = page(Vec::new(), None, Some(2));
        assert_eq!(page.live, Some(position(2)));
    }
}

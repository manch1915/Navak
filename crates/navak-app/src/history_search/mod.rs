//! Search of the history of sessions (protocol 1.25, `search.*`), without
//! GPUI: the query and its filters, the pages of hits, the state of the
//! index, and the way from a hit to a session of Navak.
//!
//! A query goes [`DEBOUNCE`] after the last edit of its text; a change of a
//! filter sends it at once. Every query is a new generation: an answer to an
//! older one is dropped, so a slow answer never covers a newer list. While a
//! query is under way the hits of the previous one stay where they are and
//! only a quiet mark says the search runs. Pages come [`PAGE`] hits at a
//! time as the cursor or the list nears the end.
//!
//! A hit of an engine of 1.28 names the session of Navak that holds it
//! (`session_id`), and opening it goes there at once. A hit without one asks
//! the bridge to find the session by the agent's id of the conversation
//! ([`PanelOp::SearchFindSession`], the `agent_session_id` filter of 1.28);
//! when none is found, or the engine is older, the window opens the latest
//! session of the hit's project instead. The place inside the session is not reached: the
//! protocol gives a byte offset in the agent's file, which the feed cannot
//! scroll to (`docs/DEBT.md`).

pub mod highlight;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;
pub mod words;

use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use navak_core::model::{AgentKind, SessionId, Timestamp};
use navak_ipc::{ClientError, ErrorCode, SearchHit, SearchQuery, SearchResults, SearchStatus};

use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

/// Requests of the history search are numbered from here: above the
/// scheduled tasks' (which never reach this far), below the terminal
/// panel's.
pub const SEARCH_REQUESTS: u64 = crate::schedule::SCHEDULE_REQUESTS + (1 << 49);

/// Pause after the last keystroke before the query goes.
pub const DEBOUNCE: Duration = Duration::from_millis(250);

/// Hits asked for at a time.
pub const PAGE: u32 = 50;

/// Most hits the list keeps; further pages are not asked for.
pub const MAX_HITS: usize = 1000;

/// The next page is asked for when the cursor or the drawn rows come this
/// close to the end.
pub const MORE_AHEAD: usize = 10;

/// Rows `PgUp` and `PgDn` move the cursor by.
pub const PAGE_STEP: usize = 10;

/// Tools offered by the tool filter before any hit named one.
pub const KNOWN_TOOLS: [&str; 7] = ["Bash", "Edit", "Write", "Read", "Grep", "WebFetch", "shell"];

/// How far back the search looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Period {
    /// The whole history.
    #[default]
    All,
    /// Since the local midnight.
    Today,
    /// The last seven days.
    Week,
    /// The last thirty days.
    Month,
}

impl Period {
    /// The next period in the order the filter key goes through them.
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Today,
            Self::Today => Self::Week,
            Self::Week => Self::Month,
            Self::Month => Self::All,
        }
    }

    /// The first moment the period takes in, in milliseconds; `None` for the
    /// whole history.
    pub fn from(self, now: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
        const DAY: i64 = 24 * 60 * 60 * 1000;
        match self {
            Self::All => None,
            Self::Today => Some(local_midnight(now, tz).unwrap_or(now - DAY)),
            Self::Week => Some(now - 7 * DAY),
            Self::Month => Some(now - 30 * DAY),
        }
    }
}

fn local_midnight(now: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
    let at = jiff::Timestamp::from_millisecond(now).ok()?;
    let midnight = tz
        .to_datetime(at)
        .date()
        .to_datetime(jiff::civil::Time::midnight());
    let start = tz.to_timestamp(midnight).ok()?;
    Some(start.as_millisecond())
}

/// The filters of the query. All of them must match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    /// Only this agent.
    pub agent: Option<AgentKind>,
    /// Only this project folder.
    pub project: Option<String>,
    /// Only calls and outputs of this tool.
    pub tool: Option<String>,
    /// Only this period.
    pub period: Period,
}

impl Filters {
    /// No filter is set.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// An answer of `search.query` as the bridge hands it over. The protocol's
/// type has no `Eq` (it may one day carry a score); the panel's answers need
/// it, and every field it holds today compares exactly.
#[derive(Clone, Debug, PartialEq)]
pub struct Found(pub SearchResults);

impl Eq for Found {}

/// Why a `search.*` call was refused, as the panel tells it apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchRefusal {
    /// The engine is older than 1.25; nothing was sent.
    Unsupported,
    /// `[search] enabled = false` in the engine's settings (`unavailable`).
    Off,
}

/// A refusal of a `search.*` call the panel tells apart, or `None`.
pub(crate) fn refusal(error: &ClientError) -> Option<SearchRefusal> {
    match error {
        ClientError::UnsupportedVersion { .. } => Some(SearchRefusal::Unsupported),
        ClientError::Rpc(refused) => match refused.code {
            ErrorCode::UnknownMethod => Some(SearchRefusal::Unsupported),
            ErrorCode::Unavailable => Some(SearchRefusal::Off),
            _ => None,
        },
        _ => None,
    }
}

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The engine refused for a reason told apart.
    Refused(SearchRefusal),
    /// The query did not go or failed otherwise.
    Failed(ActionError),
}

/// A line about something that happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The index is being built anew.
    RebuildStarted,
    /// The hit's conversation is not among Navak's sessions: the latest
    /// session of its project opened instead.
    OpenedNearest,
    /// Neither the conversation nor its project is in the session list.
    NotInList,
}

/// What the panel shows in place of the list, or the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// The engine has no search.
    Unsupported,
    /// The search is off in the settings.
    Off,
    /// No query yet: what to type.
    Hint,
    /// The first answer to the query has not come.
    Searching,
    /// The query failed.
    Failed(ActionError),
    /// Nothing matches.
    Empty,
    /// The hits.
    Hits,
}

/// Where opening a hit leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Open {
    /// The session the hit is in.
    Session {
        /// The session.
        id: SessionId,
        /// Its project folder, to fall back on when the list hides it.
        project: String,
    },
    /// The latest session of this project folder: the conversation itself
    /// is not among Navak's sessions.
    Project(String),
}

/// What an answer asks of the view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answered {
    /// Calls to send.
    pub asks: Vec<PanelRequest>,
    /// A session to open.
    pub open: Option<Open>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    Query { generation: u64, offset: usize },
    Status,
    Rebuild,
    Find { seq: u64, project: String },
}

/// The search. See the module documentation.
#[derive(Debug, Default)]
pub struct HistorySearch {
    open: bool,
    text: String,
    filters: Filters,
    due: Option<Instant>,
    generation: u64,
    sent: Option<SearchQuery>,
    waiting: bool,
    more_in_flight: bool,
    shown_generation: Option<u64>,
    hits: Vec<SearchHit>,
    total: u64,
    indexing: bool,
    cursor: usize,
    status: Option<SearchStatus>,
    problem: Option<Problem>,
    notice: Option<Notice>,
    confirm_rebuild: bool,
    seen_tools: Vec<String>,
    find_seq: u64,
    asked: Vec<(RequestId, Asked)>,
    next_request: u64,
}

impl HistorySearch {
    /// Closed, nothing asked.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a request is the search's.
    pub fn owns(request: RequestId) -> bool {
        (SEARCH_REQUESTS..crate::limits::LIMITS_REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(SEARCH_REQUESTS + self.next_request);
        self.asked.push((request, asked));
        PanelRequest { request, op }
    }

    fn ask_status(&mut self) -> Option<PanelRequest> {
        let asking = self.asked.iter().any(|(_, a)| *a == Asked::Status);
        (!asking).then(|| self.ask(PanelOp::SearchStatus, Asked::Status))
    }

    // --- Reading -----------------------------------------------------------------

    /// Whether the panel shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The query's text as typed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The filters.
    pub fn filters(&self) -> &Filters {
        &self.filters
    }

    /// The hits read so far, best first.
    pub fn hits(&self) -> &[SearchHit] {
        &self.hits
    }

    /// Hits over the whole index.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// The row under the cursor.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The hit under the cursor.
    pub fn current(&self) -> Option<&SearchHit> {
        self.hits.get(self.cursor)
    }

    /// The last `search.status` answer.
    pub fn status(&self) -> Option<&SearchStatus> {
        self.status.as_ref()
    }

    /// What went wrong, if anything.
    pub fn problem(&self) -> Option<Problem> {
        self.problem
    }

    /// The last notice.
    pub fn notice(&self) -> Option<Notice> {
        self.notice
    }

    /// The rebuild waits for its confirmation.
    pub fn confirming_rebuild(&self) -> bool {
        self.confirm_rebuild
    }

    /// When the typed query goes, if it waits.
    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    /// A query is typed or under way and its answer has not replaced the
    /// list yet: the quiet mark of progress shows.
    pub fn busy(&self) -> bool {
        self.due.is_some() || self.waiting || self.more_in_flight
    }

    /// The index is still being built: by the status, or by the last answer.
    pub fn building(&self) -> bool {
        self.indexing || self.status.as_ref().is_some_and(|s| s.indexing || !s.open)
    }

    /// Nothing to search for: no text and no filter.
    pub fn idle(&self) -> bool {
        self.text.trim().is_empty() && self.filters.is_default()
    }

    /// More hits exist than were read, and more may be asked for.
    pub fn has_more(&self) -> bool {
        (self.hits.len() as u64) < self.total && self.hits.len() < MAX_HITS
    }

    /// What the panel shows.
    pub fn shown(&self) -> Shown {
        match self.problem {
            Some(Problem::Refused(SearchRefusal::Unsupported)) => return Shown::Unsupported,
            Some(Problem::Refused(SearchRefusal::Off)) => return Shown::Off,
            _ => {}
        }
        if self.status.as_ref().is_some_and(|s| !s.enabled) {
            return Shown::Off;
        }
        if self.idle() {
            return Shown::Hint;
        }
        if let Some(Problem::Failed(error)) = self.problem {
            return Shown::Failed(error);
        }
        if self.shown_generation.is_none() {
            return Shown::Searching;
        }
        if self.hits.is_empty() {
            return if self.busy() {
                Shown::Searching
            } else {
                Shown::Empty
            };
        }
        Shown::Hits
    }

    /// The tools the tool filter goes through: the usual ones, then those
    /// the hits named.
    pub fn tools(&self) -> Vec<String> {
        let mut tools: Vec<String> = KNOWN_TOOLS.iter().map(|t| (*t).to_owned()).collect();
        for tool in &self.seen_tools {
            if !tools.contains(tool) {
                tools.push(tool.clone());
            }
        }
        tools
    }

    // --- Showing -----------------------------------------------------------------

    /// Shows the panel; reads the state of the index.
    pub fn open(&mut self) -> Vec<PanelRequest> {
        self.open = true;
        self.notice = None;
        self.ask_status().into_iter().collect()
    }

    /// Hides the panel; the query and its hits stay for the next time.
    pub fn close(&mut self) {
        self.open = false;
        self.confirm_rebuild = false;
    }

    /// The link is up again: an engine of another version may answer now.
    pub fn on_connected(&mut self, now: Timestamp, tz: &TimeZone) -> Vec<PanelRequest> {
        if matches!(
            self.problem,
            Some(Problem::Refused(SearchRefusal::Unsupported))
        ) {
            self.problem = None;
        }
        if !self.open {
            return Vec::new();
        }
        let mut asks: Vec<PanelRequest> = self.ask_status().into_iter().collect();
        if !self.idle() {
            asks.extend(self.issue(now, tz));
        }
        asks
    }

    // --- The query ---------------------------------------------------------------

    /// The text changed at `at`; the query goes once typing stops.
    pub fn set_text(&mut self, text: &str, at: Instant) {
        if text == self.text {
            return;
        }
        text.clone_into(&mut self.text);
        self.notice = None;
        if self.idle() {
            self.reset();
        } else {
            self.due = Some(at + DEBOUNCE);
        }
    }

    /// Forgets the query and its hits: nothing to search for.
    fn reset(&mut self) {
        self.generation += 1;
        self.due = None;
        self.sent = None;
        self.waiting = false;
        self.more_in_flight = false;
        self.shown_generation = None;
        self.hits.clear();
        self.total = 0;
        self.cursor = 0;
        if matches!(self.problem, Some(Problem::Failed(_))) {
            self.problem = None;
        }
    }

    /// The typed query, once its pause is over.
    pub fn tick(&mut self, now: Instant, clock: Timestamp, tz: &TimeZone) -> Option<PanelRequest> {
        match self.due {
            Some(due) if due <= now => self.issue(clock, tz),
            _ => None,
        }
    }

    /// Sends the query now, as a new generation.
    pub fn issue(&mut self, clock: Timestamp, tz: &TimeZone) -> Option<PanelRequest> {
        if self.idle() {
            self.reset();
            return None;
        }
        self.generation += 1;
        self.due = None;
        self.waiting = true;
        self.more_in_flight = false;
        if matches!(self.problem, Some(Problem::Failed(_))) {
            self.problem = None;
        }
        let query = SearchQuery {
            text: self.text.trim().to_owned(),
            project: self.filters.project.clone(),
            agent: self.filters.agent,
            tool: self.filters.tool.clone(),
            from: self.filters.period.from(clock, tz),
            to: None,
            offset: None,
            limit: Some(PAGE),
        };
        self.sent = Some(query.clone());
        let generation = self.generation;
        Some(self.ask(
            PanelOp::SearchQuery(Box::new(query)),
            Asked::Query {
                generation,
                offset: 0,
            },
        ))
    }

    /// The next page of the shown query, when there is one and none is
    /// under way.
    pub fn more(&mut self) -> Option<PanelRequest> {
        if self.shown_generation != Some(self.generation)
            || self.waiting
            || self.more_in_flight
            || !self.has_more()
        {
            return None;
        }
        let mut query = self.sent.clone()?;
        let offset = self.hits.len();
        query.offset = Some(u32::try_from(offset).unwrap_or(u32::MAX));
        self.more_in_flight = true;
        let generation = self.generation;
        Some(self.ask(
            PanelOp::SearchQuery(Box::new(query)),
            Asked::Query { generation, offset },
        ))
    }

    /// The list drew rows up to `end`: the next page when that is near the
    /// end.
    pub fn drawn_to(&mut self, end: usize) -> Option<PanelRequest> {
        (end + MORE_AHEAD >= self.hits.len())
            .then(|| self.more())
            .flatten()
    }

    // --- Filters -----------------------------------------------------------------

    /// Any agent, then Claude Code, then Codex.
    pub fn cycle_agent(&mut self, clock: Timestamp, tz: &TimeZone) -> Option<PanelRequest> {
        self.filters.agent = match self.filters.agent {
            None => Some(AgentKind::Claude),
            Some(AgentKind::Claude) => Some(AgentKind::Codex),
            Some(AgentKind::Codex | AgentKind::Other(_)) => None,
        };
        self.issue(clock, tz)
    }

    /// The whole history, today, seven days, thirty days.
    pub fn cycle_period(&mut self, clock: Timestamp, tz: &TimeZone) -> Option<PanelRequest> {
        self.filters.period = self.filters.period.next();
        self.issue(clock, tz)
    }

    /// Any project, then each of `folders` in turn.
    pub fn cycle_project(
        &mut self,
        folders: &[String],
        clock: Timestamp,
        tz: &TimeZone,
    ) -> Option<PanelRequest> {
        self.filters.project = next_choice(self.filters.project.as_deref(), folders);
        self.issue(clock, tz)
    }

    /// Any tool, then each of [`Self::tools`] in turn.
    pub fn cycle_tool(&mut self, clock: Timestamp, tz: &TimeZone) -> Option<PanelRequest> {
        let tools = self.tools();
        self.filters.tool = next_choice(self.filters.tool.as_deref(), &tools);
        self.issue(clock, tz)
    }

    /// Sets a filter as a whole, as a click on a choice does.
    pub fn set_filters(
        &mut self,
        filters: Filters,
        clock: Timestamp,
        tz: &TimeZone,
    ) -> Option<PanelRequest> {
        if filters == self.filters {
            return None;
        }
        self.filters = filters;
        self.issue(clock, tz)
    }

    // --- The cursor --------------------------------------------------------------

    /// Moves the cursor a row; near the end asks for the next page.
    pub fn step(&mut self, down: bool) -> Option<PanelRequest> {
        self.move_by(down, 1)
    }

    /// Moves the cursor a page.
    pub fn page(&mut self, down: bool) -> Option<PanelRequest> {
        self.move_by(down, PAGE_STEP)
    }

    fn move_by(&mut self, down: bool, rows: usize) -> Option<PanelRequest> {
        let last = self.hits.len().checked_sub(1)?;
        self.cursor = if down {
            (self.cursor + rows).min(last)
        } else {
            self.cursor.saturating_sub(rows)
        };
        self.drawn_to(self.cursor)
    }

    /// Puts the cursor on `row`.
    pub fn select(&mut self, row: usize) {
        if row < self.hits.len() {
            self.cursor = row;
        }
    }

    /// Opens the hit under the cursor: at once by the session the engine
    /// named with it (`session_id`, protocol 1.28), otherwise by asking
    /// which session of Navak holds its conversation.
    pub fn open_current(&mut self) -> Answered {
        let mut answered = Answered::default();
        let Some(hit) = self.hits.get(self.cursor) else {
            return answered;
        };
        let project = hit.project.clone();
        // A lookup still under way must not open anything after this.
        self.find_seq += 1;
        self.notice = None;
        if let Some(id) = hit.session_id.clone() {
            answered.open = Some(Open::Session { id, project });
            return answered;
        }
        let op = PanelOp::SearchFindSession {
            agent: hit.agent,
            agent_session_id: hit.agent_session_id.clone(),
        };
        let seq = self.find_seq;
        answered
            .asks
            .push(self.ask(op, Asked::Find { seq, project }));
        answered
    }

    /// The window could not show the session or its project.
    pub fn not_in_list(&mut self) {
        self.notice = Some(Notice::NotInList);
    }

    // --- The index ---------------------------------------------------------------

    /// The palette's "rebuild the index": the panel asks first.
    pub fn ask_rebuild(&mut self) -> Vec<PanelRequest> {
        let asks = if self.open { Vec::new() } else { self.open() };
        self.confirm_rebuild = true;
        asks
    }

    /// The rebuild was confirmed.
    pub fn confirm_rebuild(&mut self) -> Option<PanelRequest> {
        if !std::mem::take(&mut self.confirm_rebuild) {
            return None;
        }
        let asking = self.asked.iter().any(|(_, a)| *a == Asked::Rebuild);
        (!asking).then(|| self.ask(PanelOp::SearchRebuild, Asked::Rebuild))
    }

    /// The rebuild was not confirmed.
    pub fn cancel_rebuild(&mut self) {
        self.confirm_rebuild = false;
    }

    // --- Answers -----------------------------------------------------------------

    /// The engine answered a request of the search; an answer nobody waits
    /// for any more is dropped.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Answered {
        let Some(at) = self.asked.iter().position(|(id, _)| *id == request) else {
            return Answered::default();
        };
        let (_, asked) = self.asked.remove(at);
        let mut answered = Answered::default();
        match asked {
            Asked::Query { generation, offset } => {
                if generation != self.generation {
                    return answered;
                }
                self.on_page(offset, outcome, &mut answered);
            }
            Asked::Status | Asked::Rebuild => match outcome {
                Ok(PanelReply::SearchStatus(status)) => {
                    if status.enabled
                        && matches!(self.problem, Some(Problem::Refused(SearchRefusal::Off)))
                    {
                        self.problem = None;
                    }
                    self.status = Some(*status);
                    if asked == Asked::Rebuild {
                        self.notice = Some(Notice::RebuildStarted);
                    }
                }
                Ok(PanelReply::SearchRefused(refusal)) => {
                    self.problem = Some(Problem::Refused(refusal));
                }
                Ok(_) => {}
                Err(error) => {
                    if asked == Asked::Rebuild {
                        self.problem = Some(Problem::Failed(error));
                    }
                }
            },
            Asked::Find { seq, project } => {
                if seq != self.find_seq {
                    return answered;
                }
                answered.open = match outcome {
                    Ok(PanelReply::SearchSession(Some(id))) => Some(Open::Session { id, project }),
                    Ok(PanelReply::SearchSession(None)) | Err(_) if !project.is_empty() => {
                        self.notice = Some(Notice::OpenedNearest);
                        Some(Open::Project(project))
                    }
                    _ => {
                        self.notice = Some(Notice::NotInList);
                        None
                    }
                };
            }
        }
        answered
    }

    fn on_page(
        &mut self,
        offset: usize,
        outcome: Result<PanelReply, ActionError>,
        answered: &mut Answered,
    ) {
        if offset == 0 {
            self.waiting = false;
        } else {
            self.more_in_flight = false;
        }
        match outcome {
            Ok(PanelReply::SearchResults(results)) => {
                let Found(SearchResults {
                    total,
                    hits,
                    indexing,
                }) = *results;
                if offset == 0 {
                    self.hits = hits;
                    self.cursor = 0;
                    self.shown_generation = Some(self.generation);
                } else if offset == self.hits.len() {
                    self.hits.extend(hits);
                } else {
                    return;
                }
                self.hits.truncate(MAX_HITS);
                self.total = total;
                self.problem = None;
                self.learn_tools();
                if indexing && !self.indexing {
                    answered.asks.extend(self.ask_status());
                }
                self.indexing = indexing;
            }
            Ok(PanelReply::SearchRefused(refusal)) => {
                self.problem = Some(Problem::Refused(refusal));
                if refusal == SearchRefusal::Off {
                    answered.asks.extend(self.ask_status());
                }
            }
            Ok(_) => {}
            Err(error) => self.problem = Some(Problem::Failed(error)),
        }
    }

    fn learn_tools(&mut self) {
        for hit in &self.hits {
            if let Some(tool) = &hit.tool
                && !tool.is_empty()
                && !self.seen_tools.contains(tool)
                && !KNOWN_TOOLS.contains(&tool.as_str())
            {
                self.seen_tools.push(tool.clone());
            }
        }
    }
}

/// The choice after `current` in `none, choices…, none`.
fn next_choice(current: Option<&str>, choices: &[String]) -> Option<String> {
    match current {
        None => choices.first().cloned(),
        Some(now) => {
            let at = choices.iter().position(|c| c == now)?;
            choices.get(at + 1).cloned()
        }
    }
}

/// Whether two project folders are the same place: the history names a
/// folder as the agent wrote it, Navak as it stored it.
pub fn same_folder(a: &str, b: &str) -> bool {
    fn norm(path: &str) -> String {
        path.trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_lowercase()
    }
    !a.is_empty() && norm(a) == norm(b)
}

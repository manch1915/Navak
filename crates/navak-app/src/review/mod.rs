//! The check of a session's changes by two agents (protocol 1.20,
//! `reviews.*`), without GPUI.
//!
//! The steps: the command asks the engine what a run would take
//! (`reviews.estimate`; nothing runs); the estimate shows with its size,
//! turns and rough tokens; the start button arms on its first press and
//! starts on a second fresh press within [`ARM_TIMEOUT`]
//! (`reviews.start`). Without that second press no `reviews.start` goes.
//! While the run goes, `review.progress` says which step and which agent
//! works, and «Cancel» stops it (`reviews.cancel`). When it ends
//! (`review.done`) the report is read (`reviews.get`): the findings with
//! their verdicts and evidence. The session's earlier runs come from
//! `reviews.list` and open the same way.
//!
//! What keeps a run from starting by accident:
//!
//! - a press within [`MIN_SHOWN`] of the estimate appearing, or a key held
//!   down, is not a press;
//! - focus leaving the card, or the window going to the back, drops an
//!   armed start;
//! - a start whose answer never came may be repeated: the engine answers a
//!   repeat of the same estimate with the same run (`already_started`).
//!
//! An engine older than 1.20 has no reviews: the client refuses the call
//! without sending it, and the card says why the check is unavailable.

pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;

use std::sync::Arc;
use std::time::{Duration, Instant};

use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{
    Event, ReviewDiff, ReviewEstimate, ReviewEstimateQuery, ReviewFinding, ReviewPicks,
    ReviewReport, ReviewRun, ReviewSide, ReviewStage, ReviewState, ReviewerPick, ReviewsQuery,
};

use crate::engine::{
    ActionError, CHANGES_REQUESTS, NEW_SESSION_REQUESTS, PanelOp, PanelReply, PanelRequest,
    RequestId, ReviewRefusal,
};
pub use crate::switches::ARM_TIMEOUT;

/// A press sooner than this after the estimate showed is ignored.
pub const MIN_SHOWN: Duration = Duration::from_millis(400);

/// Requests of the check are numbered from here: the upper half of the
/// changes panel's range, so the panel's answers reach it.
pub const REVIEW_REQUESTS: u64 = CHANGES_REQUESTS + (NEW_SESSION_REQUESTS - CHANGES_REQUESTS) / 2;

/// Earlier runs read at once (the engine keeps 20 a session).
pub const HISTORY_LIMIT: u32 = 20;

/// Where the check is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The list of the session's runs, or nothing yet.
    History,
    /// The engine reads the diff for an estimate.
    Estimating,
    /// The estimate shows; the start needs two presses.
    Estimate(Box<Shown>),
    /// `reviews.start` went; no answer yet.
    Starting(Box<Shown>),
    /// A run goes or ended; its report shows once read.
    Run(Box<Watched>),
}

/// The estimate on the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    /// What the engine said.
    pub estimate: ReviewEstimate,
    /// When the card first drew it.
    pub shown_at: Option<Instant>,
    /// The first press of the start, waiting for the second.
    pub armed: Option<Instant>,
    /// A start went and no answer came: the next press repeats it.
    pub unsure: bool,
}

/// A run on the card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watched {
    /// The run as last heard of.
    pub run: ReviewRun,
    /// Its findings, once read.
    pub findings: Option<Vec<ReviewFinding>>,
    /// `reviews.cancel` went and no answer came yet.
    pub cancelling: bool,
}

impl Watched {
    /// The agent at work now, for a running run: A finds and checks what B
    /// added, B checks A's findings.
    pub fn working(&self) -> Option<AgentKind> {
        if self.run.state != ReviewState::Running {
            return None;
        }
        match self.run.stage {
            ReviewStage::Find | ReviewStage::VerifyAdded => Some(self.run.agent_a),
            ReviewStage::Verify => Some(self.run.agent_b),
            ReviewStage::Done | ReviewStage::Other => None,
        }
    }

    /// The round of a running run, from 1 to 3.
    pub fn round(&self) -> u8 {
        match self.run.stage {
            ReviewStage::Find => 1,
            ReviewStage::Verify => 2,
            _ => 3,
        }
    }
}

/// What the card says went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// An estimate did not honor the explicit provider or model.
    ChoiceChanged,
    /// The engine refused for a reason told apart.
    Refused(ReviewRefusal),
    /// The call did not go or failed otherwise.
    Failed(ActionError),
    /// No session in front.
    NoSession,
}

/// What a press of the start did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Press {
    /// The start went.
    Send(PanelRequest),
    /// First press: the second within [`ARM_TIMEOUT`] starts.
    Armed,
    /// Not a press (too soon, held, nothing to start).
    Ignored,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    List,
    Providers,
    Models(AgentKind),
    Estimate,
    Start,
    Get,
    Cancel,
}

/// The check. See the module documentation.
#[derive(Debug)]
pub struct Review {
    open: bool,
    session: Option<SessionId>,
    target: ReviewDiff,
    step: Step,
    history: Vec<ReviewRun>,
    history_read: bool,
    choices: Option<Arc<Vec<(String, ReviewerPick)>>>,
    picks: Option<ReviewPicks>,
    cursor: usize,
    problem: Option<Problem>,
    unsupported: bool,
    asked: Vec<(RequestId, Asked, SessionId)>,
    next_request: u64,
}

impl Default for Review {
    fn default() -> Self {
        Self::new()
    }
}

fn model_choices<'a>(
    name: &'a str,
    provider: &'a navak_core::provider::ProviderId,
    models: Vec<navak_core::model::ModelInfo>,
) -> impl Iterator<Item = (String, ReviewerPick)> + 'a {
    models.into_iter().map(move |model| {
        let label = format!(
            "{name} · {}",
            model.display_name.as_deref().unwrap_or(&model.value)
        );
        (
            label,
            ReviewerPick {
                provider: provider.clone(),
                model: Some(model.value),
            },
        )
    })
}

impl Review {
    /// Nothing shows.
    pub fn new() -> Self {
        Self {
            open: false,
            session: None,
            target: ReviewDiff::Unstaged,
            step: Step::History,
            history: Vec::new(),
            history_read: false,
            choices: None,
            picks: None,
            cursor: 0,
            problem: None,
            unsupported: false,
            asked: Vec::new(),
            next_request: 0,
        }
    }

    /// Whether a request is the check's.
    pub fn owns(request: RequestId) -> bool {
        (REVIEW_REQUESTS..NEW_SESSION_REQUESTS).contains(&request.0)
    }

    /// Whether the window should hand `event` over.
    pub fn wants(event: &Event) -> bool {
        matches!(
            event,
            Event::ReviewProgress(_)
                | Event::ReviewDone { .. }
                | Event::ProvidersChanged { .. }
                | Event::ProvidersRemoved { .. }
        )
    }

    fn ask(&mut self, op: PanelOp, asked: Asked, session: SessionId) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(REVIEW_REQUESTS + self.next_request);
        self.asked.push((request, asked, session));
        PanelRequest { request, op }
    }

    fn take(&mut self, request: RequestId) -> Option<(Asked, SessionId)> {
        let at = self.asked.iter().position(|(id, ..)| *id == request)?;
        let (_, asked, session) = self.asked.remove(at);
        Some((asked, session))
    }

    fn waiting(&self, kind: Asked) -> bool {
        self.asked.iter().any(|(_, asked, _)| *asked == kind)
    }

    // --- Reading -------------------------------------------------------------------

    /// Whether the card shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Where the check is.
    pub fn step(&self) -> &Step {
        &self.step
    }

    /// The session's runs, newest first.
    pub fn history(&self) -> &[ReviewRun] {
        &self.history
    }

    /// Whether the list of runs has come.
    pub fn history_read(&self) -> bool {
        self.history_read
    }

    /// The row under the cursor: a run of the list or a finding of the
    /// report.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// What went wrong last.
    pub fn problem(&self) -> Option<Problem> {
        self.problem
    }

    /// The engine is older than 1.20: the check is unavailable.
    pub fn unsupported(&self) -> bool {
        self.unsupported
    }

    /// The session in front.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// Which diff the check reads.
    pub fn target(&self) -> ReviewDiff {
        self.target
    }

    /// Whether the start waits for its second press.
    pub fn armed(&self) -> bool {
        matches!(&self.step, Step::Estimate(shown) if shown.armed.is_some())
    }

    /// The rows the cursor moves over now.
    pub fn rows(&self) -> usize {
        match &self.step {
            Step::History => self.history.len(),
            Step::Run(watched) => watched.findings.as_ref().map_or(0, Vec::len),
            _ => 0,
        }
    }

    /// The finding under the cursor of a report.
    pub fn selected_finding(&self) -> Option<&ReviewFinding> {
        match &self.step {
            Step::Run(watched) => watched.findings.as_ref()?.get(self.cursor),
            _ => None,
        }
    }

    // --- From the window -----------------------------------------------------------

    /// The link to the engine is up: a newer engine may have come.
    pub fn on_connected(&mut self) -> Vec<PanelRequest> {
        self.unsupported = false;
        self.choices = None;
        self.asked.clear();
        if self.open && matches!(self.step, Step::History) {
            return self.read_history().into_iter().collect();
        }
        if let Step::Run(watched) = &self.step
            && let Some(session) = self.session.clone()
        {
            let id = watched.run.id.clone();
            return vec![self.ask(PanelOp::ReviewGet(id), Asked::Get, session)];
        }
        Vec::new()
    }

    /// The pane in front shows `session` now; the card goes back to the
    /// list of that session's runs. A run of the session left keeps going.
    pub fn follow(&mut self, session: Option<SessionId>) -> Vec<PanelRequest> {
        if session == self.session {
            return Vec::new();
        }
        self.session = session;
        self.step = Step::History;
        self.history.clear();
        self.choices = None;
        self.picks = None;
        self.history_read = false;
        self.cursor = 0;
        self.problem = None;
        self.asked.clear();
        if self.open {
            self.read_history().into_iter().collect()
        } else {
            Vec::new()
        }
    }

    /// The diff the changes panel shows: the working tree or the index.
    pub fn set_target(&mut self, target: ReviewDiff) {
        self.target = target;
    }

    /// Shows the card with the session's runs.
    pub fn open(&mut self) -> Vec<PanelRequest> {
        self.open = true;
        if matches!(self.step, Step::History) {
            return self.read_history().into_iter().collect();
        }
        Vec::new()
    }

    /// Hides the card. A run keeps going; an armed start is dropped.
    pub fn close(&mut self) {
        self.open = false;
        self.focus_left();
    }

    /// Focus left the card or the window went to the back.
    pub fn focus_left(&mut self) {
        if let Step::Estimate(shown) = &mut self.step {
            shown.armed = None;
        }
    }

    fn read_history(&mut self) -> Option<PanelRequest> {
        if self.unsupported || self.waiting(Asked::List) {
            return None;
        }
        let session = self.session.clone()?;
        Some(self.ask(
            PanelOp::ReviewList(ReviewsQuery {
                session_id: Some(session.clone()),
                limit: Some(HISTORY_LIMIT),
            }),
            Asked::List,
            session,
        ))
    }

    /// The command «Check with two agents»: the estimate is asked for; over
    /// a shown estimate it is a press of the start.
    pub fn command(&mut self, held: bool, now: Instant) -> Vec<PanelRequest> {
        self.open = true;
        if matches!(self.step, Step::Estimate(_)) {
            return match self.press_start(held, now) {
                Press::Send(ask) => vec![ask],
                Press::Armed | Press::Ignored => Vec::new(),
            };
        }
        if held {
            return Vec::new();
        }
        self.estimate().into_iter().collect()
    }

    /// Asks the engine what a check of the session's diff would take.
    pub fn estimate(&mut self) -> Option<PanelRequest> {
        self.open = true;
        if self.unsupported {
            self.problem = Some(Problem::Refused(ReviewRefusal::Unsupported));
            return None;
        }
        if matches!(self.step, Step::Estimating | Step::Starting(_))
            || matches!(&self.step, Step::Run(watched) if watched.run.state == ReviewState::Running)
        {
            return None;
        }
        let Some(session) = self.session.clone() else {
            self.problem = Some(Problem::NoSession);
            return None;
        };
        self.problem = None;
        self.step = Step::Estimating;
        self.cursor = 0;
        Some(self.ask(
            PanelOp::ReviewEstimate(ReviewEstimateQuery {
                provider: self.picks.clone(),
                session_id: session.clone(),
                target: Some(self.target),
                base: None,
                agent_a: None,
                agent_b: None,
                timeout_seconds: None,
            }),
            Asked::Estimate,
            session,
        ))
    }

    /// The card drew the estimate: presses count from now.
    pub fn shown(&mut self, now: Instant) {
        if let Step::Estimate(shown) = &mut self.step
            && shown.shown_at.is_none()
        {
            shown.shown_at = Some(now);
        }
    }

    /// The start button. The first fresh press arms; the second within
    /// [`ARM_TIMEOUT`] sends `reviews.start`. A held key, a press before
    /// the estimate was drawn or within [`MIN_SHOWN`] of it, is no press.
    /// After a start that got no answer, a press repeats it at once: the
    /// engine returns the same run for the same estimate.
    pub fn press_start(&mut self, held: bool, now: Instant) -> Press {
        let Some(session) = self.session.clone() else {
            return Press::Ignored;
        };
        let Step::Estimate(shown) = &mut self.step else {
            return Press::Ignored;
        };
        if held {
            return Press::Ignored;
        }
        let Some(shown_at) = shown.shown_at else {
            return Press::Ignored;
        };
        if now.saturating_duration_since(shown_at) < MIN_SHOWN {
            return Press::Ignored;
        }
        if !shown.unsure {
            let confirms = shown
                .armed
                .is_some_and(|at| now.saturating_duration_since(at) < ARM_TIMEOUT);
            if !confirms {
                shown.armed = Some(now);
                return Press::Armed;
            }
        }
        shown.armed = None;
        let estimate_id = shown.estimate.estimate_id.clone();
        let Step::Estimate(shown) = std::mem::replace(&mut self.step, Step::History) else {
            return Press::Ignored;
        };
        self.step = Step::Starting(shown);
        self.problem = None;
        Press::Send(self.ask(PanelOp::ReviewStart(estimate_id), Asked::Start, session))
    }

    /// «Cancel»: stops the run on the card.
    pub fn cancel(&mut self) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        let Step::Run(watched) = &mut self.step else {
            return None;
        };
        if watched.run.state != ReviewState::Running || watched.cancelling {
            return None;
        }
        watched.cancelling = true;
        let id = watched.run.id.clone();
        Some(self.ask(PanelOp::ReviewCancel(id), Asked::Cancel, session))
    }

    /// `Esc`: from an estimate or a report back to the list; from the
    /// list the card closes. Returns whether the card still shows.
    pub fn back(&mut self) -> (bool, Vec<PanelRequest>) {
        match &self.step {
            Step::History => {
                self.close();
                (false, Vec::new())
            }
            Step::Estimating | Step::Starting(_) => (true, Vec::new()),
            Step::Estimate(_) | Step::Run(_) => {
                self.step = Step::History;
                self.cursor = 0;
                self.problem = None;
                (true, self.read_history().into_iter().collect())
            }
        }
    }

    /// Moves the cursor a row.
    pub fn step_cursor(&mut self, down: bool) {
        let rows = self.rows();
        if rows == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = if down {
            (self.cursor + 1).min(rows - 1)
        } else {
            self.cursor.saturating_sub(1)
        };
    }

    /// Puts the cursor on `row` (a click).
    pub fn select(&mut self, row: usize) {
        if row < self.rows() {
            self.cursor = row;
        }
    }

    /// Opens the run of the list at `row`: its report is read.
    pub fn open_run(&mut self, row: usize) -> Option<PanelRequest> {
        if !matches!(self.step, Step::History) {
            return None;
        }
        let run = self.history.get(row)?.clone();
        let session = self.session.clone()?;
        let id = run.id.clone();
        self.step = Step::Run(Box::new(Watched {
            run,
            findings: None,
            cancelling: false,
        }));
        self.cursor = 0;
        self.problem = None;
        Some(self.ask(PanelOp::ReviewGet(id), Asked::Get, session))
    }

    /// `Enter`: on the list opens the run under the cursor; on an estimate
    /// presses the start.
    pub fn enter(&mut self, held: bool, now: Instant) -> Vec<PanelRequest> {
        match &self.step {
            Step::History if !held => self.open_run(self.cursor).into_iter().collect(),
            Step::Estimate(_) => match self.press_start(held, now) {
                Press::Send(ask) => vec![ask],
                Press::Armed | Press::Ignored => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    // --- From the engine -------------------------------------------------------------

    /// Updates a run or refreshes an open account picker.
    pub fn on_event(&mut self, event: &Event) -> Vec<PanelRequest> {
        let Some(session) = self.session.clone() else {
            return Vec::new();
        };
        match event {
            Event::ProvidersChanged { .. } | Event::ProvidersRemoved { .. }
                if self.choices.is_some() || self.waiting(Asked::Providers) =>
            {
                self.choices = None;
                self.asked
                    .retain(|(_, kind, _)| !matches!(kind, Asked::Providers | Asked::Models(_)));
                self.read_choices().into_iter().collect()
            }
            Event::ReviewProgress(progress) if progress.session_id == session => {
                if let Step::Run(watched) = &mut self.step
                    && watched.run.id == progress.run_id
                    && watched.run.state == ReviewState::Running
                {
                    watched.run.stage = progress.stage;
                    watched.run.findings = progress.findings;
                }
                if let Some(run) = self.history.iter_mut().find(|r| r.id == progress.run_id) {
                    run.stage = progress.stage;
                    run.findings = progress.findings;
                }
                Vec::new()
            }
            Event::ReviewDone { run } if run.session_id == session => {
                let mut asks = Vec::new();
                if let Some(listed) = self.history.iter_mut().find(|r| r.id == run.id) {
                    *listed = (**run).clone();
                } else if self.history_read {
                    self.history.insert(0, (**run).clone());
                }
                if let Step::Run(watched) = &mut self.step
                    && watched.run.id == run.id
                {
                    watched.run = (**run).clone();
                    watched.cancelling = false;
                    let id = run.id.clone();
                    asks.push(self.ask(PanelOp::ReviewGet(id), Asked::Get, session));
                }
                asks
            }
            _ => Vec::new(),
        }
    }

    /// The engine answered; returns what to read next.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let Some((asked, session)) = self.take(request) else {
            return Vec::new();
        };
        if self.session.as_ref() != Some(&session) {
            return Vec::new();
        }
        if let Ok(PanelReply::ReviewRefused(ReviewRefusal::Unsupported)) = outcome {
            self.unsupported = true;
            self.history.clear();
            self.history_read = true;
            self.step = Step::History;
            self.problem = Some(Problem::Refused(ReviewRefusal::Unsupported));
            return Vec::new();
        }
        match asked {
            Asked::List => self.listed(outcome),
            Asked::Providers => {
                let Ok(PanelReply::Providers(list)) = outcome else {
                    self.fail(outcome);
                    return Vec::new();
                };
                let mut choices = Vec::new();
                let mut requests = Vec::new();
                for info in list.providers {
                    if info.state.status != navak_core::provider::ProviderStatus::Connected {
                        continue;
                    }
                    let builtin = info.id.builtin_agent();
                    if builtin.is_none()
                        && !(info.id.is_custom()
                            && info.compat.is_some_and(|api| api.runtime() == info.runtime))
                    {
                        continue;
                    }
                    choices.push((
                        info.name.clone(),
                        ReviewerPick {
                            provider: info.id.clone(),
                            model: None,
                        },
                    ));
                    if let Some(agent) = builtin {
                        requests.push(self.ask(
                            PanelOp::Models(agent),
                            Asked::Models(agent),
                            session.clone(),
                        ));
                    } else {
                        choices.extend(model_choices(&info.name, &info.id, info.models));
                    }
                }
                self.choices = Some(Arc::new(choices));
                return requests;
            }
            Asked::Models(agent) => {
                if let (Some(choices), Ok(PanelReply::Models(list))) = (&mut self.choices, outcome)
                    && list.agent == agent
                    && list.source == navak_ipc::ModelsSource::Cli
                {
                    let provider = navak_core::provider::ProviderId::builtin(agent);
                    if let Some(name) = choices
                        .iter()
                        .find(|(_, pick)| pick.provider == provider)
                        .map(|(name, _)| name.clone())
                    {
                        Arc::make_mut(choices).extend(model_choices(&name, &provider, list.models));
                    }
                }
            }
            Asked::Estimate => self.estimated(outcome),
            Asked::Start => return self.started(outcome),
            Asked::Get => self.reported(outcome),
            Asked::Cancel => self.cancelled(outcome),
        }
        Vec::new()
    }

    fn fail(&mut self, outcome: Result<PanelReply, ActionError>) {
        self.problem = Some(match outcome {
            Ok(PanelReply::ReviewRefused(refusal)) => Problem::Refused(refusal),
            Err(error) => Problem::Failed(error),
            Ok(_) => Problem::Failed(ActionError::Failed),
        });
    }

    fn read_choices(&mut self) -> Option<PanelRequest> {
        let Step::Estimate(shown) = &mut self.step else {
            return None;
        };
        if shown.unsure || shown.estimate.provider.is_none() {
            return None;
        }
        shown.armed = None;
        if self.waiting(Asked::Providers) {
            return None;
        }
        let session = self.session.clone()?;
        Some(self.ask(PanelOp::ProvidersList, Asked::Providers, session))
    }

    fn choose_reviewer(
        &mut self,
        estimate: &str,
        side: ReviewSide,
        pick: ReviewerPick,
    ) -> Option<PanelRequest> {
        let Step::Estimate(shown) = &self.step else {
            return None;
        };
        if shown.unsure
            || shown.estimate.estimate_id != estimate
            || !self
                .choices
                .as_ref()?
                .iter()
                .any(|(_, offered)| *offered == pick)
        {
            return None;
        }
        let current = shown.estimate.provider.as_ref()?;
        let mut picks = ReviewPicks {
            a: Some(current.a.clone()),
            b: Some(current.b.clone()),
        };
        match side {
            ReviewSide::A => picks.a = Some(pick),
            ReviewSide::B => picks.b = Some(pick),
        }
        self.picks = Some(picks);
        self.estimate()
    }

    fn listed(&mut self, outcome: Result<PanelReply, ActionError>) {
        match outcome {
            Ok(PanelReply::ReviewList(list)) => {
                self.history = list.runs;
                self.history_read = true;
                if matches!(self.step, Step::History) {
                    self.cursor = self.cursor.min(self.history.len().saturating_sub(1));
                }
            }
            other => {
                self.history_read = true;
                if matches!(self.step, Step::History) {
                    self.fail(other);
                }
            }
        }
    }

    fn estimated(&mut self, outcome: Result<PanelReply, ActionError>) {
        if !matches!(self.step, Step::Estimating) {
            return;
        }
        match outcome {
            Ok(PanelReply::ReviewEstimate(estimate)) => {
                if let Some(picks) = &self.picks {
                    let matches = |pick: &Option<ReviewerPick>, resolved: &ReviewerPick| {
                        pick.as_ref().is_none_or(|requested| {
                            requested.provider == resolved.provider
                                && requested
                                    .model
                                    .as_ref()
                                    .is_none_or(|model| Some(model) == resolved.model.as_ref())
                        })
                    };
                    if !estimate.provider.as_ref().is_some_and(|resolved| {
                        matches(&picks.a, &resolved.a) && matches(&picks.b, &resolved.b)
                    }) {
                        self.step = Step::History;
                        self.picks = None;
                        self.problem = Some(Problem::ChoiceChanged);
                        return;
                    }
                }
                self.step = Step::Estimate(Box::new(Shown {
                    estimate: *estimate,
                    shown_at: None,
                    armed: None,
                    unsure: false,
                }));
            }
            other => {
                self.step = Step::History;
                self.fail(other);
            }
        }
    }

    fn started(&mut self, outcome: Result<PanelReply, ActionError>) -> Vec<PanelRequest> {
        let Step::Starting(shown) = std::mem::replace(&mut self.step, Step::History) else {
            return Vec::new();
        };
        match outcome {
            Ok(PanelReply::ReviewStarted(started)) => {
                let run = started.run;
                if let Some(listed) = self.history.iter_mut().find(|r| r.id == run.id) {
                    *listed = run.clone();
                } else {
                    self.history.insert(0, run.clone());
                }
                let finished = run.state.is_finished();
                let id = run.id.clone();
                self.step = Step::Run(Box::new(Watched {
                    run,
                    findings: None,
                    cancelling: false,
                }));
                self.cursor = 0;
                // A repeat may find the run over already: read its report.
                if finished && let Some(session) = self.session.clone() {
                    return vec![self.ask(PanelOp::ReviewGet(id), Asked::Get, session)];
                }
            }
            Err(ActionError::Unknown) => {
                let mut shown = shown;
                shown.unsure = true;
                shown.armed = None;
                self.step = Step::Estimate(shown);
                self.problem = Some(Problem::Failed(ActionError::Unknown));
            }
            other => {
                // The estimate expired or the diff changed: a new estimate
                // is needed, so the card goes back to the list.
                self.fail(other);
            }
        }
        Vec::new()
    }

    fn reported(&mut self, outcome: Result<PanelReply, ActionError>) {
        let Step::Run(watched) = &mut self.step else {
            return;
        };
        match outcome {
            Ok(PanelReply::ReviewReport(report)) if report.run.id == watched.run.id => {
                let ReviewReport { run, findings } = *report;
                if let Some(listed) = self.history.iter_mut().find(|r| r.id == run.id) {
                    *listed = run.clone();
                }
                watched.run = run;
                watched.findings = Some(findings);
                self.cursor = self.cursor.min(self.rows().saturating_sub(1));
            }
            Ok(PanelReply::ReviewReport(_)) => {}
            other => self.fail(other),
        }
    }

    fn cancelled(&mut self, outcome: Result<PanelReply, ActionError>) {
        let Step::Run(watched) = &mut self.step else {
            return;
        };
        watched.cancelling = false;
        match outcome {
            Ok(PanelReply::ReviewRun(run)) if run.id == watched.run.id => {
                // The findings come with `review.done`; the state shows now.
                watched.run = *run;
            }
            Ok(PanelReply::ReviewRun(_)) => {}
            other => self.fail(other),
        }
    }
}

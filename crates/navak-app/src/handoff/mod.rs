//! Handing the session in front over to another agent (protocol 1.18,
//! `sessions.handoff`), without GPUI; and the sessions' lineage, the
//! «handed over from …» of a session's header.
//!
//! The steps: the palette lists the agents (one whose CLI the engine did
//! not find is shown with the reason and cannot be chosen); choosing one
//! asks the engine for the summary (`mode: preview`, nothing is created);
//! the dialog shows it in a field the user may edit; «Hand over» sends
//! exactly the text in the field (`mode: create`) under an operation id
//! made once per dialog.
//!
//! What keeps a second session from appearing:
//!
//! - one create at a time: a press while one is under way does nothing;
//! - an answer that never came (the engine slow, the link broken) leaves
//!   the dialog «unsure»: the repeat sends the same text under the same
//!   operation id, which the engine answers with the session it made the
//!   first time (`already_done`), never a second one;
//! - a press within [`MIN_SHOWN`] of the summary appearing, or a key held
//!   down, is not a confirmation: a `Ctrl+Enter` held in the message field
//!   must not hand the session over the moment the dialog opens.

pub mod probe;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use navak_core::model::{AgentKind, SessionId};
use navak_core::provider::{ProviderId, ProviderStatus};
use navak_ipc::{AgentInfo, HandoffPreview, MAX_HANDOFF_TEXT_BYTES, ProviderInfo};

use crate::engine::{
    ActionError, FILES_REQUESTS, HANDOFF_REQUESTS, PanelOp, PanelReply, PanelRequest, RequestId,
};
use crate::new_session::{Availability, KNOWN_AGENTS, Missing, availability_of_cli};

/// A confirmation sooner than this after the summary showed is ignored.
pub const MIN_SHOWN: Duration = Duration::from_millis(400);

/// Requests of the lineage are numbered from here, above the dialog's.
pub const LINEAGE_REQUESTS: u64 = HANDOFF_REQUESTS + (FILES_REQUESTS - HANDOFF_REQUESTS) / 2;

/// Where the handoff is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Nothing under way.
    Closed,
    /// The palette lists the agents.
    Agent {
        /// The session to hand over.
        session: SessionId,
    },
    /// The engine builds the summary (or failed to).
    Summary {
        /// The session to hand over.
        session: SessionId,
        /// The agent chosen.
        to: AgentKind,
    },
    /// The summary shows; the user may edit and confirm it.
    Preview(Box<Shown>),
}

/// The summary in the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    /// The session to hand over.
    pub session: SessionId,
    /// The agent chosen.
    pub to: AgentKind,
    /// What the engine built.
    pub preview: HandoffPreview,
    /// This dialog's operation id.
    pub operation: String,
    /// When the dialog first drew the summary.
    pub shown_at: Option<Instant>,
    /// The text of the create under way or unanswered.
    pub sent: Option<String>,
    /// The create got no answer: the repeat sends [`Self::sent`] again.
    pub unsure: bool,
    /// The engine found values that look like secrets in [`Self::checked`].
    pub secret_like: bool,
    /// The text [`Self::secret_like`] answers for: the summary at first,
    /// then each edit the engine checked (`handoff_preview_text`).
    pub checked: String,
    /// The text whose check is under way.
    pub checking: Option<String>,
    /// «Hand over» was pressed for this text before its check came: it
    /// goes as soon as the check finds nothing.
    pub send_after_check: Option<String>,
    /// «Hand over» was pressed once over the warning: the next press of
    /// the same text sends.
    pub warned: Option<String>,
}

impl Shown {
    /// Whether the field's `text` needs the warning: the engine found
    /// values like secrets in it.
    pub fn warns(&self, text: &str) -> bool {
        self.secret_like && self.checked == text
    }

    /// Whether `text` was checked by the engine.
    pub fn is_checked(&self, text: &str) -> bool {
        self.checked == text
    }
}

/// Why the dialog says something went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The summary did not come.
    Preview(ActionError),
    /// The engine did not hand over.
    Create(ActionError),
    /// An earlier create of this dialog went through with another text.
    Conflict,
    /// Nothing to send.
    Empty,
    /// Longer than the engine takes.
    TooLong,
}

/// What a press of «Hand over» did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Press {
    /// The create went.
    Send(PanelRequest),
    /// Not a confirmation (too soon, held, under way, nothing shown).
    Ignored,
    /// Refused before sending; the problem says why.
    Refused,
    /// The text changed since the engine looked at it: this check goes
    /// first, and the create follows when it finds nothing.
    Check(PanelRequest),
    /// A check of this text is under way; the create follows it.
    Checking,
    /// The text holds values like secrets: the warning shows and the next
    /// press of the same text sends.
    Warned,
}

/// What came of an answer, for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answered {
    /// Nothing to do.
    Nothing,
    /// The agents' availability changed.
    Agents,
    /// The summary came or failed: the dialog draws again.
    Dialog,
    /// A check found nothing in the text pressed for: the create goes.
    Send(PanelRequest),
    /// The new session exists: the window opens it.
    Done {
        /// The new session.
        session: SessionId,
        /// The one it took over from.
        from: SessionId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Agents,
    Providers,
    Preview,
    Create,
    Check,
}

/// The handoff. See the module documentation.
#[derive(Debug)]
pub struct Handoff {
    step: Step,
    agents: Vec<(AgentKind, Availability)>,
    providers: Option<Vec<ProviderInfo>>,
    destination: Option<ProviderId>,
    asked: Vec<(RequestId, Asked)>,
    next_request: u64,
    problem: Option<Problem>,
    to_open: Option<SessionId>,
    seed: u64,
    operations: u64,
}

impl Default for Handoff {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `operation` is one the engine takes: 1–64 letters, digits, `-`
/// and `_`.
pub fn valid_operation(operation: &str) -> bool {
    (1..=64).contains(&operation.len())
        && operation
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

impl Handoff {
    /// Nothing under way.
    pub fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seed = (nanos as u64) ^ (u64::from(std::process::id()) << 32);
        Self {
            step: Step::Closed,
            agents: KNOWN_AGENTS
                .iter()
                .map(|agent| (*agent, Availability::Checking))
                .collect(),
            asked: Vec::new(),
            providers: None,
            destination: None,
            next_request: 0,
            problem: None,
            to_open: None,
            seed,
            operations: 0,
        }
    }

    /// Whether a request is the dialog's.
    pub fn owns(request: RequestId) -> bool {
        (HANDOFF_REQUESTS..LINEAGE_REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(HANDOFF_REQUESTS + self.next_request);
        self.asked.push((request, asked));
        PanelRequest { request, op }
    }

    fn new_operation(&mut self) -> String {
        self.operations += 1;
        format!("navak-{:016x}-{}", self.seed, self.operations)
    }

    /// Where the handoff is.
    pub fn step(&self) -> &Step {
        &self.step
    }

    /// The agents and whether each can take a session.
    pub fn agents(&self) -> &[(AgentKind, Availability)] {
        &self.agents
    }

    /// What went wrong last.
    pub fn problem(&self) -> Option<Problem> {
        self.problem
    }

    /// The palette lists the agents for a handoff.
    pub fn picking(&self) -> bool {
        matches!(self.step, Step::Agent { .. })
    }

    /// The dialog shows (the summary, or waiting for it).
    pub fn dialog_open(&self) -> bool {
        matches!(self.step, Step::Summary { .. } | Step::Preview(_))
    }

    /// The summary shown, if any.
    pub fn shown(&self) -> Option<&Shown> {
        match &self.step {
            Step::Preview(shown) => Some(shown),
            _ => None,
        }
    }

    /// A create is under way and not yet answered.
    pub fn sending(&self) -> bool {
        self.asked.iter().any(|(_, asked)| *asked == Asked::Create)
    }

    /// The session created, until the window opened it.
    pub fn to_open(&self) -> Option<&SessionId> {
        self.to_open.as_ref()
    }

    /// The window opened the new session.
    pub fn opened(&mut self) {
        self.to_open = None;
    }

    /// Starts a handoff of `session`: the agents are read.
    pub fn start(&mut self, session: SessionId) -> Vec<PanelRequest> {
        if self.sending() {
            // A create under way finishes first.
            return Vec::new();
        }
        self.step = Step::Agent { session };
        self.problem = None;
        self.providers = None;
        self.destination = None;
        self.asked.clear();
        vec![
            self.ask(PanelOp::Agents, Asked::Agents),
            self.ask(PanelOp::ProvidersList, Asked::Providers),
        ]
    }

    /// The palette closed without a choice, or another list took it.
    pub fn cancel_picking(&mut self) {
        if self.picking() {
            self.step = Step::Closed;
        }
    }

    /// The palette chose `agent`: the summary is asked for.
    ///
    /// # Errors
    /// The agent cannot take a session, and why.
    pub fn choose(&mut self, agent: AgentKind) -> Result<Option<PanelRequest>, Missing> {
        let Step::Agent { session } = &self.step else {
            return Ok(None);
        };
        let session = session.clone();
        if let Some(providers) = &self.providers {
            if let Some(at) = providers
                .iter()
                .position(|p| p.id.builtin_agent() == Some(agent))
            {
                return self.choose_provider(at);
            }
            if agent.is_builtin() {
                return Err(Missing::NotRun);
            }
        }
        if self.asked.iter().any(|(_, ask)| *ask == Asked::Providers) {
            return Err(Missing::NotRun);
        }
        if let Some((_, Availability::Missing(missing))) =
            self.agents.iter().find(|(known, _)| *known == agent)
        {
            return Err(*missing);
        }
        if !self.agents.iter().any(|(known, _)| *known == agent) {
            return Err(Missing::NotRun);
        }
        // A registered ACP agent has its own account, like a built-in CLI.
        self.destination = self.providers.as_ref().map(|_| ProviderId::builtin(agent));
        Ok(Some(self.ask_summary(session, agent)))
    }

    fn choose_provider(&mut self, index: usize) -> Result<Option<PanelRequest>, Missing> {
        let Step::Agent { session } = &self.step else {
            return Ok(None);
        };
        let info = self
            .providers
            .as_ref()
            .and_then(|list| list.get(index))
            .ok_or(Missing::NotRun)?;
        if info.state.status != ProviderStatus::Connected {
            return Err(Missing::NotRun);
        }
        self.destination = Some(info.id.clone());
        Ok(Some(self.ask_summary(session.clone(), info.runtime)))
    }

    fn ask_summary(&mut self, session: SessionId, to: AgentKind) -> PanelRequest {
        self.problem = None;
        self.step = Step::Summary {
            session: session.clone(),
            to,
        };
        self.ask(
            PanelOp::HandoffPreview {
                session,
                to,
                provider: self.destination.clone(),
            },
            Asked::Preview,
        )
    }

    /// Asks for the summary again after it failed.
    pub fn retry_summary(&mut self) -> Option<PanelRequest> {
        let Step::Summary { session, to } = &self.step else {
            return None;
        };
        if self.asked.iter().any(|(_, asked)| *asked == Asked::Preview) {
            return None;
        }
        let (session, to) = (session.clone(), *to);
        Some(self.ask_summary(session, to))
    }

    /// The dialog drew the summary at `now`; the first time counts.
    pub fn mark_shown(&mut self, now: Instant) {
        if let Step::Preview(shown) = &mut self.step
            && shown.shown_at.is_none()
        {
            shown.shown_at = Some(now);
        }
    }

    /// «Hand over» with `text` (the field's) at `now`; `held` says the key
    /// repeats.
    pub fn confirm(&mut self, text: &str, now: Instant, held: bool) -> Press {
        let sending = self.sending();
        let Step::Preview(shown) = &mut self.step else {
            return Press::Ignored;
        };
        let fresh = shown
            .shown_at
            .is_none_or(|at| now.saturating_duration_since(at) < MIN_SHOWN);
        if held || fresh || sending {
            return Press::Ignored;
        }
        let text = if shown.unsure {
            // The same text again: the engine recognises the operation.
            shown.sent.clone().unwrap_or_default()
        } else {
            text.to_owned()
        };
        if text.trim().is_empty() {
            self.problem = Some(Problem::Empty);
            return Press::Refused;
        }
        if text.len() > MAX_HANDOFF_TEXT_BYTES {
            self.problem = Some(Problem::TooLong);
            return Press::Refused;
        }
        if !shown.unsure {
            // A repeat after a lost answer carries what the user confirmed
            // already; anything else is looked at for secrets first.
            if !shown.is_checked(&text) {
                shown.send_after_check = Some(text.clone());
                shown.warned = None;
                if shown.checking.as_deref() == Some(text.as_str()) {
                    return Press::Checking;
                }
                return Press::Check(self.ask_check(text));
            }
            if shown.secret_like && shown.warned.as_deref() != Some(text.as_str()) {
                shown.warned = Some(text);
                return Press::Warned;
            }
        }
        self.create(text)
    }

    /// The create of `text`.
    fn create(&mut self, text: String) -> Press {
        let Step::Preview(shown) = &mut self.step else {
            return Press::Ignored;
        };
        shown.send_after_check = None;
        shown.sent = Some(text.clone());
        let op = PanelOp::HandoffCreate {
            session: shown.session.clone(),
            to: shown.to,
            provider: self.destination.clone(),
            text,
            operation: shown.operation.clone(),
        };
        self.problem = None;
        Press::Send(self.ask(op, Asked::Create))
    }

    fn ask_check(&mut self, text: String) -> PanelRequest {
        let (session, to) = match &mut self.step {
            Step::Preview(shown) => {
                shown.checking = Some(text.clone());
                (shown.session.clone(), shown.to)
            }
            // Only called with the summary shown.
            _ => (SessionId(String::new()), AgentKind::Claude),
        };
        self.ask(
            PanelOp::HandoffCheck {
                session,
                to,
                provider: self.destination.clone(),
                text,
            },
            Asked::Check,
        )
    }

    /// The field holds `text` now (after the user paused typing): the
    /// engine checks it for values like secrets, one check at a time.
    pub fn text_changed(&mut self, text: &str) -> Option<PanelRequest> {
        let Step::Preview(shown) = &mut self.step else {
            return None;
        };
        if shown.unsure || shown.is_checked(text) || shown.checking.is_some() {
            return None;
        }
        if text.trim().is_empty() || text.len() > MAX_HANDOFF_TEXT_BYTES {
            return None;
        }
        Some(self.ask_check(text.to_owned()))
    }

    /// The dialog closes; a create under way still opens its session when
    /// it is answered.
    pub fn cancel(&mut self) {
        self.step = Step::Closed;
        self.problem = None;
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Answered {
        let Some(at) = self.asked.iter().position(|(id, _)| *id == request) else {
            return Answered::Nothing;
        };
        let (_, asked) = self.asked.remove(at);
        match asked {
            Asked::Providers => {
                self.providers = match outcome {
                    Ok(PanelReply::Providers(list)) => Some(list.providers),
                    // These engines only know the agent of the destination.
                    Ok(PanelReply::ProvidersRefused(
                        crate::providers::ProviderRefusal::Unsupported,
                    )) => None,
                    _ => Some(Vec::new()),
                };
                Answered::Agents
            }
            Asked::Agents => {
                let Ok(PanelReply::Agents(list)) = outcome else {
                    // An engine that does not list agents: offer the known
                    // ones and let the engine refuse.
                    for row in &mut self.agents {
                        row.1 = Availability::Ready;
                    }
                    return Answered::Agents;
                };
                self.set_agents(&list);
                Answered::Agents
            }
            Asked::Preview => {
                let Step::Summary { session, to } = &self.step else {
                    return Answered::Nothing;
                };
                match outcome {
                    Ok(PanelReply::HandoffPreview(preview))
                        if preview.from == *session
                            && preview.to_agent == *to
                            && self.destination.as_ref().is_none_or(|chosen| {
                                preview
                                    .provider
                                    .as_ref()
                                    .unwrap_or(&ProviderId::builtin(*to))
                                    == chosen
                            }) =>
                    {
                        if self.destination.is_none() {
                            self.destination = preview.provider.clone();
                        }
                        let (session, to) = (session.clone(), *to);
                        let operation = self.new_operation();
                        let secret_like = preview.secret_like;
                        let checked = preview.text.clone();
                        self.step = Step::Preview(Box::new(Shown {
                            session,
                            to,
                            preview: *preview,
                            operation,
                            shown_at: None,
                            sent: None,
                            unsure: false,
                            secret_like,
                            checked,
                            checking: None,
                            send_after_check: None,
                            warned: None,
                        }));
                    }
                    Ok(_) => self.problem = Some(Problem::Preview(ActionError::Failed)),
                    Err(error) => self.problem = Some(Problem::Preview(error)),
                }
                Answered::Dialog
            }
            Asked::Check => {
                let Step::Preview(shown) = &mut self.step else {
                    return Answered::Nothing;
                };
                let Some(text) = shown.checking.take() else {
                    return Answered::Nothing;
                };
                match outcome {
                    Ok(PanelReply::HandoffPreview(preview))
                        if preview.from == shown.session
                            && preview.to_agent == shown.to
                            && preview.provider == shown.preview.provider =>
                    {
                        shown.secret_like = preview.secret_like;
                        shown.checked = text.clone();
                    }
                    // No answer: the press that waited for it stays a press
                    // to repeat; the text is not taken as clean.
                    _ => {
                        shown.send_after_check = None;
                        return Answered::Dialog;
                    }
                }
                if shown.send_after_check.as_deref() == Some(text.as_str()) {
                    if shown.secret_like {
                        shown.send_after_check = None;
                        shown.warned = Some(text);
                        return Answered::Dialog;
                    }
                    if let Press::Send(ask) = self.create(text) {
                        return Answered::Send(ask);
                    }
                }
                Answered::Dialog
            }
            Asked::Create => match outcome {
                Ok(PanelReply::HandedOff(done)) => {
                    let from = match &self.step {
                        Step::Preview(shown) => shown.session.clone(),
                        _ => done
                            .session
                            .handoff_from
                            .clone()
                            .unwrap_or_else(|| done.session.id.clone()),
                    };
                    let from = done.session.handoff_from.clone().unwrap_or(from);
                    let session = done.session.id.clone();
                    self.to_open = Some(session.clone());
                    self.step = Step::Closed;
                    self.problem = None;
                    Answered::Done { session, from }
                }
                Ok(PanelReply::HandoffConflict) => {
                    self.problem = Some(Problem::Conflict);
                    if let Step::Preview(shown) = &mut self.step {
                        shown.unsure = false;
                    }
                    Answered::Dialog
                }
                Ok(_) => {
                    self.refused(ActionError::Failed);
                    Answered::Dialog
                }
                Err(ActionError::Unknown) => {
                    self.problem = Some(Problem::Create(ActionError::Unknown));
                    if let Step::Preview(shown) = &mut self.step {
                        shown.unsure = true;
                    }
                    Answered::Dialog
                }
                Err(error) => {
                    self.refused(error);
                    Answered::Dialog
                }
            },
        }
    }

    /// A create the engine refused: nothing was made, so the next try may
    /// carry another text, under a new operation.
    fn refused(&mut self, error: ActionError) {
        self.problem = Some(Problem::Create(error));
        let unsure = matches!(&self.step, Step::Preview(shown) if shown.unsure);
        if unsure {
            // A repeat of an unanswered create was refused: the first may
            // still have gone through. Keep repeating the same.
            return;
        }
        let operation = self.new_operation();
        if let Step::Preview(shown) = &mut self.step {
            shown.sent = None;
            shown.operation = operation;
        }
    }

    fn set_agents(&mut self, list: &[AgentInfo]) {
        if list.is_empty() {
            for row in &mut self.agents {
                row.1 = Availability::Ready;
            }
            return;
        }
        self.agents = list
            .iter()
            .map(|info| {
                (
                    info.agent,
                    availability_of_cli(info).unwrap_or(Availability::Ready),
                )
            })
            .collect();
    }
}

/// Which session each session was handed over from, read once per session
/// with `sessions.get` and learnt from handoffs made here.
#[derive(Debug, Default)]
pub struct Lineage {
    known: HashMap<SessionId, Option<SessionId>>,
    asked: Vec<(RequestId, SessionId)>,
    next_request: u64,
}

impl Lineage {
    /// Whether a request is the lineage's.
    pub fn owns(request: RequestId) -> bool {
        (LINEAGE_REQUESTS..FILES_REQUESTS).contains(&request.0)
    }

    /// The session `session` was handed over from, once known.
    pub fn from_of(&self, session: &SessionId) -> Option<&SessionId> {
        self.known.get(session)?.as_ref()
    }

    /// A handoff made here: no need to ask.
    pub fn record(&mut self, session: SessionId, from: SessionId) {
        self.known.insert(session, Some(from));
    }

    /// Asks for `session`'s record once.
    pub fn want(&mut self, session: &SessionId) -> Option<PanelRequest> {
        if self.known.contains_key(session) || self.asked.iter().any(|(_, s)| s == session) {
            return None;
        }
        self.next_request += 1;
        let request = RequestId(LINEAGE_REQUESTS + self.next_request);
        self.asked.push((request, session.clone()));
        Some(PanelRequest {
            request,
            op: PanelOp::SessionGet(session.clone()),
        })
    }

    /// The engine answered; returns the session learnt about when it was
    /// handed over from another.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Option<SessionId> {
        let at = self.asked.iter().position(|(id, _)| *id == request)?;
        let (_, session) = self.asked.remove(at);
        match outcome {
            Ok(PanelReply::Session(record)) if record.id == session => {
                let from = record.handoff_from.clone();
                let learnt = from.is_some();
                self.known.insert(session.clone(), from);
                learnt.then_some(session)
            }
            // A failure is asked again the next time it shows.
            _ => None,
        }
    }
}

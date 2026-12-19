//! Replies to clients, without the interface (PLAN 6.8, protocol 1.38): the
//! list of replies, a reply's steps (facts with sources, proofreading, the
//! text with its Russian translation, the owner's check of the facts, the
//! owner's approval) and the owner's own steps on it.
//!
//! The model makes no calls: each method hands back the [`PanelRequest`] to
//! send (`replies.list|get|start|advance`), numbered in [`REPLIES_REQUESTS`].
//! `reply.changed` goes to [`Replies::on_changed`].
//!
//! Approving a reply sends nothing. The engine puts the approved text in
//! the outbox, and only the owner's approval of that entry sends it: the
//! view points to the entry and has no "send" of its own.

pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;

use std::collections::HashMap;

use navak_core::model::SessionId;
use navak_ipc::{ReplyAction, ReplyDraft, ReplyFact, ReplyView};

use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId, TailRefusal};
use crate::resources::{GH_REQUESTS, REPLIES_REQUESTS};

/// A step the owner takes on a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerStep {
    /// The facts were gone through.
    CheckFacts,
    /// The text was proofread, with notes.
    Proofread,
    /// A new text and translation.
    Edit,
    /// The text shown is approved: it goes to the outbox.
    Approve,
}

/// What the line under the reply says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The engine is older than protocol 1.38.
    Unsupported,
    /// The text changed since it was shown (`conflict` on approve): it was
    /// read again; look before approving.
    Changed,
    /// The engine refused: its words.
    Refused(String),
    /// A line of the facts has no source: its number, from 1.
    FactWithoutSource(usize),
    /// A field the draft needs is empty.
    Missing,
    /// The call failed.
    Failed(ActionError),
}

/// The form open over the reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// A new reply of the session.
    New(SessionId),
    /// A new text of the reply.
    Edit(String),
}

/// The fields of a new reply as the owner typed them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DraftFields {
    /// The channel (`gmail`, `telegram`).
    pub channel: String,
    /// Who gets it.
    pub recipient: String,
    /// The language code of the text.
    pub language: String,
    /// The text.
    pub text: String,
    /// The Russian translation.
    pub translation: String,
    /// The facts, one per line: `claim | source`.
    pub facts: String,
    /// What the proofreading changed or doubted.
    pub notes: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    List,
    Get,
    Start,
    Advance(OwnerStep),
}

/// The model. See the module documentation.
#[derive(Debug, Default)]
pub struct Replies {
    open: bool,
    /// Only this session's replies; `None`: every session's.
    scope: Option<SessionId>,
    /// The session in front of the window.
    front: Option<SessionId>,
    list: Vec<ReplyView>,
    loaded: bool,
    selected: Option<String>,
    pending: HashMap<RequestId, Asked>,
    problem: Option<Problem>,
    form: Option<Form>,
    next_request: u64,
}

/// The facts of a draft from lines `claim | source` (or `claim — source`);
/// empty lines are skipped. `Err` names the first line without a source,
/// counted from 1.
pub fn parse_facts(text: &str) -> Result<Vec<ReplyFact>, usize> {
    let mut facts = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let split = line
            .rsplit_once(" | ")
            .or_else(|| line.rsplit_once('|'))
            .or_else(|| line.rsplit_once(" — "));
        let Some((claim, source)) = split else {
            return Err(index + 1);
        };
        let (claim, source) = (claim.trim(), source.trim());
        if claim.is_empty() || source.is_empty() {
            return Err(index + 1);
        }
        facts.push(ReplyFact {
            claim: claim.to_owned(),
            source: source.to_owned(),
        });
    }
    Ok(facts)
}

/// Whether step `id` of `reply` is done.
pub fn step_done(reply: &ReplyView, id: &str) -> bool {
    reply.steps.iter().any(|step| step.id == id && step.done)
}

impl Replies {
    /// Closed, nothing read.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether an answer is this model's.
    pub fn owns(request: RequestId) -> bool {
        (REPLIES_REQUESTS..GH_REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(REPLIES_REQUESTS + self.next_request);
        self.pending.insert(request, asked);
        PanelRequest { request, op }
    }

    // --- Reading -------------------------------------------------------------

    /// Whether the view shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The session whose replies show; `None`: every session's.
    pub fn scope(&self) -> Option<&SessionId> {
        self.scope.as_ref()
    }

    /// The session in front of the window.
    pub fn front(&self) -> Option<&SessionId> {
        self.front.as_ref()
    }

    /// The replies, newest first.
    pub fn list(&self) -> &[ReplyView] {
        &self.list
    }

    /// Whether the list was read.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// The highlighted reply.
    pub fn selected(&self) -> Option<&ReplyView> {
        let id = self.selected.as_ref()?;
        self.list.iter().find(|reply| &reply.id == id)
    }

    /// The line under the reply.
    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    /// The open form.
    pub fn form(&self) -> Option<&Form> {
        self.form.as_ref()
    }

    /// The owner's step under way.
    pub fn busy(&self) -> Option<OwnerStep> {
        self.pending.values().find_map(|asked| match asked {
            Asked::Advance(step) => Some(*step),
            _ => None,
        })
    }

    /// Whether a new reply is being started.
    pub fn starting(&self) -> bool {
        self.pending.values().any(|asked| *asked == Asked::Start)
    }

    /// Whether `step` can be taken on the highlighted reply now.
    pub fn can(&self, step: OwnerStep) -> bool {
        let Some(reply) = self.selected() else {
            return false;
        };
        if self.busy().is_some() || self.form.is_some() {
            return false;
        }
        let draft = reply.stage == "draft";
        match step {
            OwnerStep::CheckFacts => draft && !step_done(reply, "owner_checked_facts"),
            OwnerStep::Proofread => draft && !step_done(reply, "proofread"),
            OwnerStep::Approve => draft,
            OwnerStep::Edit => matches!(reply.stage.as_str(), "draft" | "approved"),
        }
    }

    // --- Showing ---------------------------------------------------------------

    /// The session in front is `session` now.
    pub fn follow(&mut self, session: Option<SessionId>) {
        self.front = session;
    }

    /// Shows the replies of `scope` (every session's for `None`) and reads
    /// them.
    pub fn open(&mut self, scope: Option<SessionId>) -> PanelRequest {
        if self.scope != scope {
            self.list.clear();
            self.loaded = false;
            self.selected = None;
        }
        self.open = true;
        self.scope = scope.clone();
        self.problem = None;
        self.ask(PanelOp::RepliesList(scope), Asked::List)
    }

    /// Hides the view; an open form is dropped.
    pub fn close(&mut self) {
        self.open = false;
        self.form = None;
    }

    /// Moves the highlight one reply down or up.
    pub fn step(&mut self, forward: bool) {
        if self.list.is_empty() || self.form.is_some() {
            return;
        }
        let at = self
            .selected
            .as_ref()
            .and_then(|id| self.list.iter().position(|reply| &reply.id == id));
        let last = self.list.len() - 1;
        let next = match (at, forward) {
            (None, _) => 0,
            (Some(i), true) => (i + 1).min(last),
            (Some(i), false) => i.saturating_sub(1),
        };
        self.selected = Some(self.list[next].id.clone());
        self.problem = None;
    }

    /// Highlights reply `id` (a click).
    pub fn select(&mut self, id: &str) {
        if self.form.is_none() && self.list.iter().any(|reply| reply.id == id) {
            self.selected = Some(id.to_owned());
            self.problem = None;
        }
    }

    // --- The owner's steps -------------------------------------------------------

    fn advance(&mut self, step: OwnerStep, action: ReplyAction) -> Option<PanelRequest> {
        if !self.can(step) {
            return None;
        }
        let reply = self.selected()?.id.clone();
        self.problem = None;
        Some(self.ask(
            PanelOp::RepliesAdvance {
                reply,
                action: Box::new(action),
            },
            Asked::Advance(step),
        ))
    }

    /// "The facts are checked".
    pub fn check_facts(&mut self) -> Option<PanelRequest> {
        self.advance(OwnerStep::CheckFacts, ReplyAction::CheckFacts)
    }

    /// "Proofread", with what was changed or doubted.
    pub fn proofread(&mut self, notes: &str) -> Option<PanelRequest> {
        self.advance(
            OwnerStep::Proofread,
            ReplyAction::Proofread {
                notes: notes.trim().to_owned(),
            },
        )
    }

    /// Approves the text shown, named by its digest.
    pub fn approve(&mut self) -> Option<PanelRequest> {
        let digest = self.selected()?.digest.clone();
        self.advance(OwnerStep::Approve, ReplyAction::Approve { digest })
    }

    /// Opens the form of a new reply of the session in front.
    pub fn start_new(&mut self) -> bool {
        let Some(session) = self.scope.clone().or_else(|| self.front.clone()) else {
            return false;
        };
        self.form = Some(Form::New(session));
        self.problem = None;
        true
    }

    /// Opens the form of a new text of the highlighted reply.
    pub fn start_edit(&mut self) -> bool {
        if !self.can(OwnerStep::Edit) {
            return false;
        }
        let Some(id) = self.selected().map(|reply| reply.id.clone()) else {
            return false;
        };
        self.form = Some(Form::Edit(id));
        self.problem = None;
        true
    }

    /// Closes the form without a call.
    pub fn cancel_form(&mut self) {
        self.form = None;
    }

    /// Sends the form: a new reply, or the new text of one.
    pub fn submit(&mut self, fields: &DraftFields) -> Option<PanelRequest> {
        match self.form.clone()? {
            Form::New(session) => {
                let facts = match parse_facts(&fields.facts) {
                    Ok(facts) => facts,
                    Err(line) => {
                        self.problem = Some(Problem::FactWithoutSource(line));
                        return None;
                    }
                };
                let required = [
                    &fields.channel,
                    &fields.recipient,
                    &fields.language,
                    &fields.text,
                ];
                if required.iter().any(|field| field.trim().is_empty()) {
                    self.problem = Some(Problem::Missing);
                    return None;
                }
                let translation = fields.translation.trim();
                let notes = fields.notes.trim();
                let draft = ReplyDraft {
                    channel: fields.channel.trim().to_owned(),
                    recipient: fields.recipient.trim().to_owned(),
                    thread: None,
                    language: fields.language.trim().to_owned(),
                    text: fields.text.clone(),
                    translation_ru: (!translation.is_empty()).then(|| translation.to_owned()),
                    facts,
                    proofread_notes: (!notes.is_empty()).then(|| notes.to_owned()),
                };
                self.problem = None;
                Some(self.ask(
                    PanelOp::RepliesStart {
                        session,
                        draft: Box::new(draft),
                    },
                    Asked::Start,
                ))
            }
            Form::Edit(reply) => {
                if fields.text.trim().is_empty() {
                    self.problem = Some(Problem::Missing);
                    return None;
                }
                let translation = fields.translation.trim();
                let action = ReplyAction::Edit {
                    text: fields.text.clone(),
                    translation_ru: (!translation.is_empty()).then(|| translation.to_owned()),
                };
                self.problem = None;
                Some(self.ask(
                    PanelOp::RepliesAdvance {
                        reply,
                        action: Box::new(action),
                    },
                    Asked::Advance(OwnerStep::Edit),
                ))
            }
        }
    }

    // --- From the engine ---------------------------------------------------------

    /// Puts `view` in the list in place of its older self, newest first.
    fn take(&mut self, view: ReplyView) {
        if self
            .scope
            .as_ref()
            .is_some_and(|scope| scope != &view.session_id)
        {
            return;
        }
        match self.list.iter_mut().find(|reply| reply.id == view.id) {
            Some(shown) => {
                if view.updated_at >= shown.updated_at {
                    *shown = view;
                }
            }
            None => {
                self.list.push(view);
                self.list
                    .sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
            }
        }
    }

    /// `reply.changed`.
    pub fn on_changed(&mut self, view: ReplyView) {
        self.take(view);
    }

    /// The engine answered.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Option<PanelRequest> {
        let asked = self.pending.remove(&request)?;
        match outcome {
            Ok(PanelReply::Replies(list)) => {
                let keep = self.selected.clone();
                self.list.clear();
                for view in list {
                    self.take(view);
                }
                self.loaded = true;
                self.selected = keep
                    .filter(|id| self.list.iter().any(|reply| &reply.id == id))
                    .or_else(|| self.list.first().map(|reply| reply.id.clone()));
                None
            }
            Ok(PanelReply::Reply(view)) => {
                let id = view.id.clone();
                self.take(*view);
                if matches!(asked, Asked::Start | Asked::Advance(OwnerStep::Edit)) {
                    self.form = None;
                }
                if asked == Asked::Start {
                    self.selected = Some(id);
                }
                None
            }
            Ok(PanelReply::TailRefused { refusal, message }) => {
                match (refusal, &asked) {
                    (TailRefusal::Unsupported, _) => {
                        self.loaded = true;
                        self.problem = Some(Problem::Unsupported);
                    }
                    (TailRefusal::Conflict, Asked::Advance(OwnerStep::Approve)) => {
                        // The text changed under the owner's eyes: read it
                        // again, and approve only what is shown then.
                        self.problem = Some(Problem::Changed);
                        let reply = self.selected()?.id.clone();
                        return Some(self.ask(PanelOp::RepliesGet(reply), Asked::Get));
                    }
                    _ => self.problem = Some(Problem::Refused(message)),
                }
                None
            }
            Ok(_) => {
                self.problem = Some(Problem::Failed(ActionError::Failed));
                None
            }
            Err(error) => {
                if asked == Asked::List {
                    self.loaded = true;
                }
                self.problem = Some(Problem::Failed(error));
                None
            }
        }
    }
}

//! The editor of the instruction files without a window: `CLAUDE.md` or `AGENTS.md`, of
//! the session's project or the agent's global one; the draft, what was saved, and the
//! fingerprint a save must match. Unsaved text is never dropped by a switch: the first
//! press only warns, the second discards.

use navak_core::model::SessionId;
use navak_ipc::{InstructionsFile, InstructionsPlace, ReadInstructions, WriteInstructions};

use super::{INSTRUCTIONS_REQUESTS, Ids, Problem, Refusal};
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

/// Which of the two places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The session's project folder.
    Project,
    /// The agent's global folder.
    Global,
}

/// What a request in flight was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Read,
    Write,
}

/// What the editor tells the owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// Saved; the previous text is in this copy, when there was one.
    Saved(Option<String>),
    /// The switch would drop unsaved text: press again to discard it.
    Unsaved,
    /// No session in front: only the global files.
    NoSession,
}

/// The editor. See the module documentation.
#[derive(Clone, Debug)]
pub struct InstructionsModel {
    ids: Ids,
    asked: Vec<(RequestId, Asked)>,
    session: Option<SessionId>,
    file: InstructionsFile,
    place: Place,
    loaded: bool,
    path: String,
    exists: bool,
    base: String,
    saved_text: String,
    draft: String,
    problem: Option<Problem>,
    notice: Option<Notice>,
    /// The draft to put into the field once: set by a read.
    fresh: Option<String>,
}

impl Default for InstructionsModel {
    fn default() -> Self {
        Self::new()
    }
}

impl InstructionsModel {
    /// Nothing read yet.
    pub fn new() -> Self {
        Self {
            ids: Ids::new(INSTRUCTIONS_REQUESTS),
            asked: Vec::new(),
            session: None,
            file: InstructionsFile::ClaudeMd,
            place: Place::Project,
            loaded: false,
            path: String::new(),
            exists: false,
            base: String::new(),
            saved_text: String::new(),
            draft: String::new(),
            problem: None,
            notice: None,
            fresh: None,
        }
    }

    fn ask(&mut self, op: PanelOp, what: Asked) -> PanelRequest {
        let request = self.ids.next();
        self.asked.push((request, what));
        PanelRequest { request, op }
    }

    fn where_(&self) -> Option<InstructionsPlace> {
        match self.place {
            Place::Global => Some(InstructionsPlace::Global),
            Place::Project => self
                .session
                .clone()
                .map(|session_id| InstructionsPlace::Project { session_id }),
        }
    }

    /// Opens for the session in front; with unsaved text of the same session the draft
    /// stays as it is.
    pub fn open(&mut self, session: Option<SessionId>) -> Vec<PanelRequest> {
        if self.dirty() && session == self.session {
            return Vec::new();
        }
        self.session = session;
        if self.session.is_none() {
            self.place = Place::Global;
        }
        self.read().into_iter().collect()
    }

    fn read(&mut self) -> Option<PanelRequest> {
        self.problem = None;
        self.loaded = false;
        self.notice = self.session.is_none().then_some(Notice::NoSession);
        let place = self.where_()?;
        let read = ReadInstructions {
            file: self.file,
            place,
        };
        Some(self.ask(PanelOp::InstructionsRead(read), Asked::Read))
    }

    /// Reads the file again, dropping the draft.
    pub fn reload(&mut self) -> Option<PanelRequest> {
        if self.busy() {
            return None;
        }
        self.read()
    }

    /// The file shown.
    pub fn file(&self) -> InstructionsFile {
        self.file
    }

    /// The place shown.
    pub fn place(&self) -> Place {
        self.place
    }

    /// Whether the session's project can be shown.
    pub fn has_session(&self) -> bool {
        self.session.is_some()
    }

    /// Whether the file was read.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// The file's full path, once read.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether the file exists on disk.
    pub fn exists(&self) -> bool {
        self.exists
    }

    /// The text being edited.
    pub fn draft(&self) -> &str {
        &self.draft
    }

    /// Whether the draft differs from what is on disk.
    pub fn dirty(&self) -> bool {
        self.loaded && self.draft != self.saved_text
    }

    /// Whether a call is on its way.
    pub fn busy(&self) -> bool {
        !self.asked.is_empty()
    }

    /// The last problem.
    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    /// What to tell the owner.
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// The text the field must take now, once.
    pub fn take_fresh(&mut self) -> Option<String> {
        self.fresh.take()
    }

    /// The field changed.
    pub fn set_draft(&mut self, text: &str) {
        if self.draft != text {
            self.draft = text.to_owned();
            if matches!(self.notice, Some(Notice::Saved(_))) {
                self.notice = None;
            }
        }
    }

    /// A switch with unsaved text warns once; a second one goes ahead.
    fn may_leave(&mut self) -> bool {
        if self.dirty() && self.notice != Some(Notice::Unsaved) {
            self.notice = Some(Notice::Unsaved);
            return false;
        }
        true
    }

    /// The other file: `CLAUDE.md` or `AGENTS.md`.
    pub fn switch_file(&mut self) -> Option<PanelRequest> {
        if self.busy() || !self.may_leave() {
            return None;
        }
        self.file = match self.file {
            InstructionsFile::ClaudeMd => InstructionsFile::AgentsMd,
            InstructionsFile::AgentsMd => InstructionsFile::ClaudeMd,
        };
        self.read()
    }

    /// The other place: the project or the global folder.
    pub fn switch_place(&mut self) -> Option<PanelRequest> {
        if self.busy() || !self.may_leave() {
            return None;
        }
        self.place = match self.place {
            Place::Project => Place::Global,
            Place::Global if self.session.is_some() => Place::Project,
            Place::Global => {
                self.notice = Some(Notice::NoSession);
                return None;
            }
        };
        self.read()
    }

    /// Saves the draft when it changed (or creates a missing file).
    pub fn save(&mut self) -> Option<PanelRequest> {
        if !self.loaded || self.busy() || (self.exists && !self.dirty()) {
            return None;
        }
        let write = WriteInstructions {
            file: self.file,
            place: self.where_()?,
            text: self.draft.clone(),
            base: self.base.clone(),
        };
        Some(self.ask(PanelOp::InstructionsWrite(Box::new(write)), Asked::Write))
    }

    /// The engine answered.
    pub fn on_answer(&mut self, request: RequestId, outcome: Result<PanelReply, ActionError>) {
        let Some(at) = self.asked.iter().position(|(id, _)| *id == request) else {
            return;
        };
        let (_, what) = self.asked.remove(at);
        match outcome {
            Ok(PanelReply::Instructions(view)) if what == Asked::Read => {
                self.loaded = true;
                self.path = view.path;
                self.exists = view.exists;
                self.base = view.fingerprint;
                self.saved_text = view.text.clone();
                self.draft = view.text.clone();
                self.fresh = Some(view.text);
                if self.notice == Some(Notice::Unsaved) {
                    self.notice = None;
                }
            }
            Ok(PanelReply::InstructionsWritten(written)) => {
                self.exists = true;
                self.path = written.path;
                self.base = written.fingerprint;
                self.saved_text = self.draft.clone();
                self.notice = Some(Notice::Saved(written.backup));
            }
            Ok(PanelReply::KnowledgeRefused(refusal)) => {
                self.problem = Some(Problem::Refused(refusal));
            }
            Ok(_) => self.problem = Some(Problem::Refused(Refusal::Other(String::new()))),
            Err(error) => self.problem = Some(Problem::Failed(error)),
        }
    }
}

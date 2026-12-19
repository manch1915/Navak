//! The memory screen without a window: the notes of the notes folder (newest first),
//! search by words, one note read in full, and a quick note from the session in front.

use navak_core::model::SessionId;
use navak_ipc::{CaptureNote, ListNotes, NoteView, SearchNotes};

use super::{Ids, NOTES_REQUESTS, Problem, step};
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

/// What a request in flight was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    List,
    Search,
    Read,
    Capture,
}

/// One row of the list: a note or a hit of the search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Path from the notes folder.
    pub path: String,
    /// The title.
    pub title: String,
    /// The folder, or the line around the match for a hit.
    pub detail: String,
}

/// What the screen shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    /// The list (or the hits of a search).
    List,
    /// One note.
    Note,
    /// The quick note's field.
    Capture,
}

/// The memory screen. See the module documentation.
#[derive(Clone, Debug)]
pub struct MemoryModel {
    ids: Ids,
    asked: Vec<(RequestId, Asked)>,
    session: Option<SessionId>,
    face: Face,
    query: String,
    searched: Option<String>,
    rows: Option<Vec<Row>>,
    total: u32,
    cursor: usize,
    note: Option<NoteView>,
    root: Option<String>,
    problem: Option<Problem>,
    saved: Option<String>,
}

impl Default for MemoryModel {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryModel {
    /// Nothing read yet.
    pub fn new() -> Self {
        Self {
            ids: Ids::new(NOTES_REQUESTS),
            asked: Vec::new(),
            session: None,
            face: Face::List,
            query: String::new(),
            searched: None,
            rows: None,
            total: 0,
            cursor: 0,
            note: None,
            root: None,
            problem: None,
            saved: None,
        }
    }

    fn ask(&mut self, op: PanelOp, what: Asked) -> PanelRequest {
        let request = self.ids.next();
        self.asked.push((request, what));
        PanelRequest { request, op }
    }

    /// Opens on the list; `session` is the one a quick note comes from.
    pub fn open(&mut self, session: Option<SessionId>) -> Vec<PanelRequest> {
        self.session = session;
        self.face = Face::List;
        self.saved = None;
        self.problem = None;
        vec![self.reload()]
    }

    fn reload(&mut self) -> PanelRequest {
        match self.searched.clone() {
            Some(query) => self.ask(
                PanelOp::NotesSearch(SearchNotes { query, limit: None }),
                Asked::Search,
            ),
            None => self.ask(PanelOp::NotesList(ListNotes::default()), Asked::List),
        }
    }

    /// The face shown.
    pub fn face(&self) -> Face {
        self.face
    }

    /// Whether a call is on its way.
    pub fn busy(&self) -> bool {
        !self.asked.is_empty()
    }

    /// The last problem.
    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    /// The path of the note saved last.
    pub fn saved(&self) -> Option<&str> {
        self.saved.as_deref()
    }

    /// The notes folder, once listed.
    pub fn root(&self) -> Option<&str> {
        self.root.as_deref()
    }

    /// The session a quick note comes from.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// The rows, once read.
    pub fn rows(&self) -> Option<&[Row]> {
        self.rows.as_deref()
    }

    /// Notes in the folder (for the list; hits for a search).
    pub fn total(&self) -> u32 {
        self.total
    }

    /// The words searched for, when the list shows hits.
    pub fn searched(&self) -> Option<&str> {
        self.searched.as_deref()
    }

    /// The highlighted row.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The note read.
    pub fn note(&self) -> Option<&NoteView> {
        self.note.as_ref()
    }

    /// The search field's text.
    pub fn set_query(&mut self, text: &str) {
        self.query = text.trim().to_owned();
    }

    /// Moves the highlight.
    pub fn move_by(&mut self, by: isize) {
        let len = self.rows.as_ref().map_or(0, Vec::len);
        self.cursor = step(self.cursor, by, len);
    }

    /// Puts the highlight on `at`.
    pub fn select(&mut self, at: usize) {
        self.cursor = at;
    }

    /// `Enter`: a new query searches (an empty one lists again); the same query opens
    /// the highlighted note.
    pub fn enter(&mut self) -> Option<PanelRequest> {
        if self.face != Face::List || self.busy() {
            return None;
        }
        let wanted = (!self.query.is_empty()).then(|| self.query.clone());
        if wanted != self.searched {
            self.searched = wanted;
            self.rows = None;
            self.cursor = 0;
            self.problem = None;
            return Some(self.reload());
        }
        let path = self.rows.as_ref()?.get(self.cursor)?.path.clone();
        self.problem = None;
        Some(self.ask(PanelOp::NotesRead(path), Asked::Read))
    }

    /// `Esc`: from a note or the quick note back to the list; `false` on the list.
    pub fn back(&mut self) -> bool {
        if self.face == Face::List {
            return false;
        }
        self.face = Face::List;
        self.note = None;
        true
    }

    /// Opens the quick note's field.
    pub fn start_capture(&mut self) {
        self.face = Face::Capture;
        self.saved = None;
        self.problem = None;
    }

    /// Saves `text` as a new note of the session in front; the first line is its title.
    pub fn capture(&mut self, text: &str) -> Option<PanelRequest> {
        let text = text.trim();
        if self.face != Face::Capture || text.is_empty() || self.busy() {
            return None;
        }
        let capture = CaptureNote {
            text: text.to_owned(),
            session_id: self.session.clone(),
            ..CaptureNote::default()
        };
        Some(self.ask(PanelOp::NotesCapture(Box::new(capture)), Asked::Capture))
    }

    /// The engine answered; returns the calls that follow.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let Some(at) = self.asked.iter().position(|(id, _)| *id == request) else {
            return Vec::new();
        };
        let (_, what) = self.asked.remove(at);
        let reply = match outcome {
            Ok(PanelReply::KnowledgeRefused(refusal)) => {
                self.problem = Some(Problem::Refused(refusal));
                return Vec::new();
            }
            Ok(reply) => reply,
            Err(error) => {
                self.problem = Some(Problem::Failed(error));
                return Vec::new();
            }
        };
        self.problem = None;
        match reply {
            PanelReply::Notes(list) if what == Asked::List => {
                self.root = Some(list.root);
                self.total = list.total;
                self.rows = Some(
                    list.notes
                        .into_iter()
                        .map(|note| {
                            let detail = note
                                .path
                                .rsplit_once('/')
                                .map(|(folder, _)| folder.to_owned())
                                .unwrap_or_default();
                            Row {
                                path: note.path,
                                title: note.title,
                                detail,
                            }
                        })
                        .collect(),
                );
                self.cursor = 0;
            }
            PanelReply::NoteHits(hits) if what == Asked::Search => {
                self.total = u32::try_from(hits.hits.len()).unwrap_or(u32::MAX);
                self.rows = Some(
                    hits.hits
                        .into_iter()
                        .map(|hit| Row {
                            path: hit.path,
                            title: hit.title,
                            detail: hit.snippet,
                        })
                        .collect(),
                );
                self.cursor = 0;
            }
            PanelReply::Note(note) => {
                self.note = Some(*note);
                self.face = Face::Note;
            }
            PanelReply::NoteCaptured(captured) => {
                self.saved = Some(captured.path);
                self.face = Face::List;
                return vec![self.reload()];
            }
            _ => {}
        }
        Vec::new()
    }
}

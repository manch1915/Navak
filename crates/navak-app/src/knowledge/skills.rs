//! The skills screen without a window: the installed skills of both agents (global and
//! of the session's project) with their switch, and the public catalog: search, the
//! content of a skill shown in full, then install.

use navak_core::model::AgentKind;
use navak_ipc::{
    InstallSkill, PreviewSkill, SetSkillState, SkillCatalogEntry, SkillInfo, SkillPreview,
    SkillScope, SkillSource,
};

use super::{Ids, Problem, Refusal, SKILLS_REQUESTS, step};
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

/// The two faces of the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    /// The skills both agents load.
    Installed,
    /// The public catalog.
    Catalog,
}

/// What a request in flight was for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    List,
    Switch,
    Search,
    Preview,
    Install,
}

/// An install in preparation: the preview and where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// What the engine downloaded and checked.
    pub preview: SkillPreview,
    /// The agent whose folder gets it.
    pub agent: AgentKind,
    /// The personal folder or the project's.
    pub scope: SkillScope,
    /// The owner read the findings and installs anyway.
    pub accepted: bool,
}

impl Pending {
    /// Whether the install may be sent now.
    pub fn ready(&self, cwd: Option<&str>) -> bool {
        (self.accepted || !self.preview.needs_risk_consent)
            && (self.scope == SkillScope::User || cwd.is_some())
    }
}

/// What the screen says once a change went through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Done {
    /// A skill was switched.
    Switched,
    /// A skill was installed into this folder.
    Installed(String),
}

/// The skills screen. See the module documentation.
#[derive(Clone, Debug)]
pub struct SkillsModel {
    ids: Ids,
    asked: Vec<(RequestId, Asked)>,
    cwd: Option<String>,
    face: Face,
    skills: Option<Vec<SkillInfo>>,
    problems: Vec<String>,
    filter: String,
    cursor: usize,
    query: String,
    entries: Option<Vec<SkillCatalogEntry>>,
    entry_cursor: usize,
    pending: Option<Pending>,
    problem: Option<Problem>,
    done: Option<Done>,
}

impl Default for SkillsModel {
    fn default() -> Self {
        Self::new()
    }
}

impl SkillsModel {
    /// Nothing read yet.
    pub fn new() -> Self {
        Self {
            ids: Ids::new(SKILLS_REQUESTS),
            asked: Vec::new(),
            cwd: None,
            face: Face::Installed,
            skills: None,
            problems: Vec::new(),
            filter: String::new(),
            cursor: 0,
            query: String::new(),
            entries: None,
            entry_cursor: 0,
            pending: None,
            problem: None,
            done: None,
        }
    }

    fn ask(&mut self, op: PanelOp, what: Asked) -> PanelRequest {
        let request = self.ids.next();
        self.asked.push((request, what));
        PanelRequest { request, op }
    }

    /// Opens on the installed skills of `cwd` (the session's folder) and reads them.
    pub fn open(&mut self, cwd: Option<String>) -> Vec<PanelRequest> {
        self.cwd = cwd;
        self.face = Face::Installed;
        self.done = None;
        self.problem = None;
        vec![self.list()]
    }

    fn list(&mut self) -> PanelRequest {
        self.ask(PanelOp::SkillsList(self.cwd.clone()), Asked::List)
    }

    /// The session's folder, when one is known.
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// The face shown.
    pub fn face(&self) -> Face {
        self.face
    }

    /// Switches between the installed skills and the catalog.
    pub fn switch_face(&mut self) {
        self.face = match self.face {
            Face::Installed => Face::Catalog,
            Face::Catalog => Face::Installed,
        };
        self.pending = None;
        self.done = None;
    }

    /// Whether a call is on its way.
    pub fn busy(&self) -> bool {
        !self.asked.is_empty()
    }

    /// The last problem.
    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    /// What went through last.
    pub fn done(&self) -> Option<&Done> {
        self.done.as_ref()
    }

    /// Folders the engine could not read.
    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Whether the list was read.
    pub fn loaded(&self) -> bool {
        self.skills.is_some()
    }

    // --- Installed ---------------------------------------------------------------

    /// The text of the field: the filter of the installed skills, or the catalog query.
    pub fn set_text(&mut self, text: &str) {
        match self.face {
            Face::Installed => {
                self.filter = text.trim().to_lowercase();
                self.cursor = 0;
            }
            Face::Catalog => self.query = text.trim().to_owned(),
        }
    }

    /// The installed skills that match the filter.
    pub fn rows(&self) -> Vec<&SkillInfo> {
        let Some(skills) = &self.skills else {
            return Vec::new();
        };
        skills
            .iter()
            .filter(|skill| {
                self.filter.is_empty()
                    || skill.name.to_lowercase().contains(&self.filter)
                    || skill.description.to_lowercase().contains(&self.filter)
            })
            .collect()
    }

    /// The highlighted row of the face shown.
    pub fn cursor(&self) -> usize {
        match self.face {
            Face::Installed => self.cursor,
            Face::Catalog => self.entry_cursor,
        }
    }

    /// Moves the highlight of the face shown.
    pub fn move_by(&mut self, by: isize) {
        match self.face {
            Face::Installed => self.cursor = step(self.cursor, by, self.rows().len()),
            Face::Catalog => {
                let len = self.entries.as_ref().map_or(0, Vec::len);
                self.entry_cursor = step(self.entry_cursor, by, len);
            }
        }
    }

    /// Puts the highlight on `at`.
    pub fn select(&mut self, at: usize) {
        match self.face {
            Face::Installed => self.cursor = at,
            Face::Catalog => self.entry_cursor = at,
        }
    }

    /// Whether a skill counts as on.
    pub fn is_on(skill: &SkillInfo) -> bool {
        skill.state != "off"
    }

    /// Switches the highlighted skill on or off through its agent's settings; a project
    /// skill is switched in the project's settings.
    pub fn toggle(&mut self) -> Option<PanelRequest> {
        let skill = (*self.rows().get(self.cursor)?).clone();
        if !skill.toggleable || self.busy() {
            return None;
        }
        let project = skill.source == SkillSource::Project && self.cwd.is_some();
        let set = SetSkillState {
            agent: skill.agent,
            name: skill.name.clone(),
            state: if Self::is_on(&skill) { "off" } else { "on" }.to_owned(),
            scope: Some(if project {
                SkillScope::Project
            } else {
                SkillScope::User
            }),
            cwd: self.cwd.clone(),
            skill_md: (skill.agent == AgentKind::Codex).then(|| skill.skill_md.clone()),
        };
        self.done = None;
        Some(self.ask(PanelOp::SkillsSetState(Box::new(set)), Asked::Switch))
    }

    // --- Catalog -----------------------------------------------------------------

    /// The catalog's results, once searched.
    pub fn entries(&self) -> Option<&[SkillCatalogEntry]> {
        self.entries.as_deref()
    }

    /// The catalog query.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The install in preparation.
    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    /// `Enter` in the catalog: searches when the query is new or nothing was found,
    /// otherwise downloads the highlighted skill to show it.
    pub fn enter(&mut self) -> Option<PanelRequest> {
        if self.busy() || self.face != Face::Catalog || self.pending.is_some() {
            return None;
        }
        match &self.entries {
            Some(entries) if !entries.is_empty() => {
                let entry = entries.get(self.entry_cursor)?.clone();
                let preview = PreviewSkill {
                    repo: entry.repo,
                    skill: Some(entry.skill),
                    path: None,
                    commit: None,
                    cwd: self.cwd.clone(),
                };
                self.problem = None;
                Some(self.ask(PanelOp::SkillsPreview(Box::new(preview)), Asked::Preview))
            }
            _ => self.search(),
        }
    }

    /// Searches the catalog for the query.
    pub fn search(&mut self) -> Option<PanelRequest> {
        if self.query.is_empty() || self.busy() {
            return None;
        }
        self.entries = None;
        self.entry_cursor = 0;
        self.pending = None;
        self.problem = None;
        self.done = None;
        Some(self.ask(PanelOp::SkillsSearch(self.query.clone()), Asked::Search))
    }

    /// Leaves the preview without installing.
    pub fn drop_preview(&mut self) -> bool {
        self.pending.take().is_some()
    }

    /// The other agent's folder.
    pub fn cycle_agent(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.agent = match pending.agent {
                AgentKind::Claude => AgentKind::Codex,
                _ => AgentKind::Claude,
            };
        }
    }

    /// The personal folder or the project's.
    pub fn cycle_scope(&mut self) {
        let has_cwd = self.cwd.is_some();
        if let Some(pending) = &mut self.pending {
            pending.scope = match pending.scope {
                SkillScope::User if has_cwd => SkillScope::Project,
                _ => SkillScope::User,
            };
        }
    }

    /// The owner read the findings: installing is allowed.
    pub fn accept_risks(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.accepted = !pending.accepted;
        }
    }

    /// Installs the previewed skill. A skill of the same name is replaced (the engine
    /// keeps the old folder in a backup); the preview lists it first.
    pub fn install(&mut self) -> Option<PanelRequest> {
        let pending = self.pending.as_ref()?;
        if self.busy() || !pending.ready(self.cwd.as_deref()) {
            return None;
        }
        let install = InstallSkill {
            preview_id: pending.preview.preview_id.clone(),
            hash: pending.preview.hash.clone(),
            agent: pending.agent,
            scope: pending.scope,
            cwd: (pending.scope == SkillScope::Project)
                .then(|| self.cwd.clone())
                .flatten(),
            overwrite: !pending.preview.replaces.is_empty(),
            accept_risks: pending.accepted,
        };
        Some(self.ask(PanelOp::SkillsInstall(Box::new(install)), Asked::Install))
    }

    // --- Answers -----------------------------------------------------------------

    /// The engine answered; returns the calls that follow (a fresh list after a change).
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
                if what == Asked::List {
                    self.skills.get_or_insert_with(Vec::new);
                }
                return Vec::new();
            }
            Ok(reply) => reply,
            Err(error) => {
                self.problem = Some(Problem::Failed(error));
                if what == Asked::List {
                    self.skills.get_or_insert_with(Vec::new);
                }
                return Vec::new();
            }
        };
        self.problem = None;
        match reply {
            PanelReply::Skills(list) => {
                self.problems = list.problems;
                self.skills = Some(list.skills);
                self.cursor = self.cursor.min(self.rows().len().saturating_sub(1));
                Vec::new()
            }
            PanelReply::Done if what == Asked::Switch => {
                self.done = Some(Done::Switched);
                vec![self.list()]
            }
            PanelReply::SkillCatalog(catalog) => {
                self.entries = Some(catalog.entries);
                self.entry_cursor = 0;
                Vec::new()
            }
            PanelReply::SkillPreview(preview) => {
                self.pending = Some(Pending {
                    preview: *preview,
                    agent: AgentKind::Claude,
                    scope: SkillScope::User,
                    accepted: false,
                });
                Vec::new()
            }
            PanelReply::SkillInstalled(installed) => {
                self.pending = None;
                self.done = Some(Done::Installed(installed.dir));
                vec![self.list()]
            }
            _ => {
                self.problem = Some(Problem::Refused(Refusal::Other(String::new())));
                Vec::new()
            }
        }
    }
}

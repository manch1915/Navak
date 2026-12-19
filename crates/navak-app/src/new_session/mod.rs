//! A new session from the window, without the interface: the agent, then
//! the project folder, then `sessions.create`.
//!
//! The command palette shows each step as a list of its own (the agents,
//! then the folders), so every step is a field and a list driven from the
//! keyboard. This model holds what each list offers and what the engine
//! answered; the window moves text between it and the palette.
//!
//! - The agents are those of `agents.list`. Each is asked for its models
//!   (`models.list`) as the list opens. Since protocol 1.15 `agents.list`
//!   says whether the engine found each agent's CLI (`cli_found`,
//!   `cli_problem`), and that decides; an older engine does not, and then
//!   the window reads the note of the model list (an empty built-in list
//!   with a note means the CLI was not found or did not start). An agent
//!   that cannot start stays in the list, greyed with the reason, and
//!   choosing it does nothing.
//! - The folders are the projects the engine knows, the one of the session
//!   in front first. A folder the engine has never seen cannot be typed in
//!   yet (`docs/DEBT.md`).
//! - A folder that is a git repository is offered twice: the session works
//!   in the folder itself, or in a worktree of its own (`sessions.create`
//!   with `worktree`, protocol 1.17) on a new branch. Whether a folder is a
//!   repository is read off the interface thread ([`repository_folder`]).
//! - The engine's answer to `sessions.create` is the new row; the window
//!   opens it as soon as its list shows it.
//! - One creation at a time: while it is under way, starting again or
//!   choosing a folder sends nothing.
//! - No answer at all (the link broke, the time ran out) does not mean no
//!   session: the window first looks in its list for a session of that
//!   agent and folder that was not there when the call went
//!   ([`NewSession::reconcile`]), and offers the folders again only once
//!   the list is current and lacks it (`docs/DEBT.md`).

pub mod provider_pick;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;

use navak_core::model::{AgentKind, NewSession as NewSessionCall, SessionClass, SessionId};
use navak_ipc::{AgentInfo, CliProblem, ModelList, ModelsSource, ProviderList};

use provider_pick::ProviderOption;

use crate::engine::{
    ActionError, NEW_SESSION_REQUESTS, PanelOp, PanelReply, PanelRequest, RequestId,
};

/// How long the «add anyway» row of an ACP agent waits after the check's answer
/// shows before it takes a press: a key still held from the check adds nothing.
pub const ACP_ADD_SETTLE: std::time::Duration = std::time::Duration::from_millis(600);

/// The agents the window offers when the engine did not list its own.
pub const KNOWN_AGENTS: [AgentKind; 2] = [AgentKind::Claude, AgentKind::Codex];

/// Words of the engine's note on a model list when it did not find the
/// agent's CLI (`navak-engine`, `models.rs`). Read only from an engine
/// older than protocol 1.15, which has no field for it.
const NOT_FOUND: &str = "was not found";
/// The note's words when the CLI was found but did not start.
const NOT_STARTED: &str = "did not start";

/// Why an agent cannot start a session here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// The engine did not find the agent's CLI on this computer.
    NotFound,
    /// The CLI was found but did not start.
    NotStarted,
    /// The path to the CLI set in the engine's settings leads to no file.
    PathMissing,
    /// The engine does not run sessions of this agent.
    NotRun,
    /// The agent's CLI is there but not signed in (`providers.list`): sign in on the
    /// Providers screen first.
    SignedOut,
}

/// Whether an agent can start a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    /// The engine is being asked.
    Checking,
    /// It can.
    Ready,
    /// It cannot, and why.
    Missing(Missing),
}

/// One row of the agent list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentRow {
    /// The agent.
    pub agent: AgentKind,
    /// Whether it can start a session.
    pub availability: Availability,
}

/// One row of the folder list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    /// The absolute path the session works in.
    pub path: String,
    /// The project's name.
    pub name: String,
}

/// What the feed shows about the session's agent, from its switches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AgentNotes {
    /// A session in a dangerous mode (Codex's full access, Claude Code's
    /// `bypassPermissions`): marked in the header.
    pub full_access: bool,
    /// A Codex session whose mode is not read yet, or could not be: the
    /// header says so, since it may be full access.
    pub access_unknown: bool,
    /// A Codex session that failed because its sandbox is not set up: the
    /// feed says how to set it up.
    pub sandbox_not_ready: bool,
    /// The sandbox notice concerns the isolated profile of a custom Responses provider.
    pub responses_sandbox_not_ready: bool,
}

/// Where the user is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// No new session under way.
    Closed,
    /// Choosing the agent.
    Agent,
    /// Typing the command of another agent (ACP), checking and adding it.
    AddAgent,
    /// Choosing the provider and model for this agent: offered only when a
    /// custom provider can run it.
    Provider(AgentKind),
    /// Choosing the folder for this agent.
    Folder(AgentKind),
    /// The engine is creating the session.
    Creating {
        /// The agent.
        agent: AgentKind,
        /// The folder.
        folder: String,
    },
    /// No answer came to the creation: the list is checked for it.
    Verifying {
        /// The agent.
        agent: AgentKind,
        /// The folder.
        folder: String,
    },
}

/// What came of an answer, for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answered {
    /// Not ours, or stale: nothing to do.
    Nothing,
    /// An agent's availability changed: the agent list is drawn again.
    Agents,
    /// The session is there: the window opens it.
    Created(SessionId),
    /// The engine did not create it; the folder list says why.
    Failed(ActionError),
    /// No answer came: the list is checked first.
    Verify,
    /// The check or the addition of another agent answered (or failed):
    /// the command's row is drawn again.
    AcpChecked,
    /// Another agent was added and chosen: on to the folders.
    AcpAdded(AgentKind),
}

/// Where the command of another agent (ACP) is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AcpState {
    /// Being typed.
    #[default]
    Typing,
    /// Asked to the engine.
    Checking,
    /// Checked: the command, and what the agent said.
    Checked(String, Box<navak_ipc::AcpChecked>),
    /// The check or the addition failed.
    Failed,
}

/// A session of the window's list, for [`NewSession::reconcile`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// The session.
    pub id: SessionId,
    /// Its agent.
    pub agent: AgentKind,
    /// Its project folder, once the engine named it.
    pub folder: Option<String>,
}

/// What [`NewSession::choose_agent`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentChoice {
    /// On to the folders.
    Folders,
    /// On to the providers: a custom provider can run this agent.
    Providers,
    /// The agent cannot start a session: the agent list stays.
    Refused(Missing),
    /// A creation is under way: nothing changes.
    Busy,
}

/// The new session under way. See the module documentation.
#[derive(Debug)]
pub struct NewSession {
    step: Step,
    agents: Vec<AgentRow>,
    folders: Vec<Folder>,
    /// Requests whose answers are still wanted.
    asked: Vec<(RequestId, Asked)>,
    /// The last creation failed: why.
    error: Option<ActionError>,
    /// Created, not yet in the window's list.
    to_open: Option<SessionId>,
    /// The sessions the window listed when the last creation went.
    known: Vec<SessionId>,
    /// A creation that got no answer and has not been found in the list:
    /// its agent and folder.
    unsure: Option<(AgentKind, String)>,
    /// Agents whose availability `agents.list` stated (protocol 1.15): the
    /// note of their model list no longer counts.
    by_cli: Vec<AgentKind>,
    /// Folders found to be git repositories.
    repos: Vec<String>,
    /// The engine's providers; `None` until read, or when it has none.
    providers: Option<Box<ProviderList>>,
    /// The provider rows offered for the agent chosen.
    provider_options: Vec<ProviderOption>,
    /// The provider row chosen; the own sign-in when `None`.
    provider_chosen: Option<ProviderOption>,
    /// The command of another agent being added.
    acp: AcpState,
    /// The command last sent for a check.
    acp_command: String,
    /// When the check's answer was shown.
    acp_checked_at: Option<std::time::Instant>,
    /// The names of the added agents (ACP), from `agents.list`.
    names: Vec<(AgentKind, String)>,
    next_request: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Agents,
    Models(AgentKind),
    Providers,
    Create,
    AcpCheck,
    AcpAdd,
}

impl Default for NewSession {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether an agent can start a session, by what `agents.list` says of its
/// CLI; `None` from an engine older than protocol 1.15, which does not say.
pub fn availability_of_cli(info: &AgentInfo) -> Option<Availability> {
    match info.cli_found? {
        true => Some(Availability::Ready),
        false => Some(Availability::Missing(match info.cli_problem {
            Some(CliProblem::ConfiguredPathMissing) => Missing::PathMissing,
            // A reason this build does not know: still not there.
            Some(CliProblem::NotFound | CliProblem::Other) | None => Missing::NotFound,
        })),
    }
}

/// Whether an agent with this model list can start a session; read only
/// when `agents.list` did not say (an engine older than protocol 1.15).
pub fn availability_of(list: &ModelList) -> Availability {
    if list.source == ModelsSource::BuiltIn
        && let Some(note) = &list.note
    {
        if note.contains(NOT_FOUND) {
            return Availability::Missing(Missing::NotFound);
        }
        if note.contains(NOT_STARTED) {
            return Availability::Missing(Missing::NotStarted);
        }
    }
    Availability::Ready
}

impl NewSession {
    /// Nothing under way.
    pub fn new() -> Self {
        Self {
            step: Step::Closed,
            agents: Vec::new(),
            folders: Vec::new(),
            asked: Vec::new(),
            error: None,
            to_open: None,
            known: Vec::new(),
            unsure: None,
            by_cli: Vec::new(),
            repos: Vec::new(),
            providers: None,
            provider_options: Vec::new(),
            provider_chosen: None,
            acp: AcpState::Typing,
            acp_command: String::new(),
            acp_checked_at: None,
            names: Vec::new(),
            next_request: 0,
        }
    }

    /// The name of an added agent, as the engine listed it.
    pub fn name_of(&self, agent: AgentKind) -> Option<&str> {
        self.names
            .iter()
            .find(|(known, _)| *known == agent)
            .map(|(_, name)| name.as_str())
    }

    /// Where the command of another agent is.
    pub fn acp(&self) -> &AcpState {
        &self.acp
    }

    /// The agent list's row "other agent (ACP)" was chosen: the palette
    /// asks for its command. `false` when the agents are not being chosen.
    pub fn other_agent(&mut self) -> bool {
        if self.busy() || !matches!(self.step, Step::Agent | Step::AddAgent) {
            return false;
        }
        self.step = Step::AddAgent;
        self.acp = AcpState::Typing;
        true
    }

    /// The command row was chosen with `command` typed: it is checked (again).
    /// It never adds the agent: that is [`Self::acp_add`], a row of its own.
    /// Nothing for an empty command, or while the engine is asked.
    pub fn acp_submit(&mut self, command: &str) -> Option<PanelRequest> {
        let command = command.trim();
        if self.step != Step::AddAgent || command.is_empty() || self.acp == AcpState::Checking {
            return None;
        }
        self.acp = AcpState::Checking;
        command.clone_into(&mut self.acp_command);
        Some(self.ask(PanelOp::AcpCheck(command.to_owned()), Asked::AcpCheck))
    }

    /// The «add anyway» row was chosen at `now` with `command` typed: the checked
    /// agent is added, the owner's word given for an agent that may run commands
    /// unchecked. Only for the command checked as it is, and not within
    /// [`ACP_ADD_SETTLE`] of the check's answer: a held or repeated key that lands
    /// on the row as it appears adds nothing.
    pub fn acp_add(&mut self, command: &str, now: std::time::Instant) -> Option<PanelRequest> {
        let command = command.trim();
        let AcpState::Checked(done, _) = &self.acp else {
            return None;
        };
        let settled = self
            .acp_checked_at
            .is_some_and(|at| now.saturating_duration_since(at) >= ACP_ADD_SETTLE);
        if self.step != Step::AddAgent || done != command || !settled {
            return None;
        }
        self.acp = AcpState::Checking;
        Some(self.ask(PanelOp::AcpAdd(command.to_owned()), Asked::AcpAdd))
    }

    /// Records when the check's answer was shown, for [`Self::acp_add`].
    pub fn acp_shown(&mut self, at: std::time::Instant) {
        if matches!(self.acp, AcpState::Checked(..)) {
            self.acp_checked_at = Some(at);
        }
    }

    /// Whether a creation got no answer and is not found in the list yet.
    pub fn unsure(&self) -> bool {
        self.unsure.is_some()
    }

    /// Whether a creation is under way or its outcome is being checked.
    pub fn busy(&self) -> bool {
        matches!(self.step, Step::Creating { .. } | Step::Verifying { .. })
            || self.asked.iter().any(|(_, asked)| *asked == Asked::Create)
    }

    /// Whether `request` is one of ours.
    pub fn owns(request: RequestId) -> bool {
        (NEW_SESSION_REQUESTS..crate::engine::RESOURCE_PANEL_REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(NEW_SESSION_REQUESTS + self.next_request);
        self.asked.push((request, asked));
        PanelRequest { request, op }
    }

    /// Where the user is.
    pub fn step(&self) -> &Step {
        &self.step
    }

    /// The agent list.
    pub fn agents(&self) -> &[AgentRow] {
        &self.agents
    }

    /// The folder list.
    pub fn folders(&self) -> &[Folder] {
        &self.folders
    }

    /// Why the last creation failed, while choosing a folder again.
    pub fn error(&self) -> Option<ActionError> {
        self.error
    }

    /// Starts over at the agents with these folders (path, name), `front`
    /// (the folder of the session in front) first. Returns what to ask the
    /// engine: its agents and each agent's models. Nothing while a creation
    /// is under way: the step stays where it is.
    pub fn start(
        &mut self,
        folders: impl IntoIterator<Item = (String, String)>,
        front: Option<&str>,
    ) -> Vec<PanelRequest> {
        if self.busy() {
            return Vec::new();
        }
        self.step = Step::Agent;
        self.error = None;
        self.acp = AcpState::Typing;
        // Answers of an earlier start are of no use now.
        self.asked.retain(|(_, asked)| *asked == Asked::Create);
        let mut list: Vec<Folder> = Vec::new();
        for (path, name) in folders {
            if !path.is_empty() && !list.iter().any(|folder| folder.path == path) {
                list.push(Folder { path, name });
            }
        }
        if let Some(front) = front
            && let Some(at) = list.iter().position(|folder| folder.path == front)
        {
            let folder = list.remove(at);
            list.insert(0, folder);
        }
        self.folders = list;
        self.by_cli.clear();
        self.repos.clear();
        self.providers = None;
        self.provider_options.clear();
        self.provider_chosen = None;
        self.agents = KNOWN_AGENTS
            .iter()
            .map(|&agent| AgentRow {
                agent,
                availability: Availability::Checking,
            })
            .collect();
        let mut asks = vec![self.ask(PanelOp::Agents, Asked::Agents)];
        for agent in KNOWN_AGENTS {
            asks.push(self.ask(PanelOp::Models(agent), Asked::Models(agent)));
        }
        asks.push(self.ask(PanelOp::ProvidersList, Asked::Providers));
        asks
    }

    /// Asks the engine again which agents can start a session, without
    /// starting a new session: the window's empty state shows the answer.
    /// Nothing while a new session is under way, whose lists ask
    /// themselves.
    ///
    /// Only the engine's agent list is asked for, never a model list: the
    /// engine reads that from a process of the agent's CLI, and this check
    /// runs by itself when the window opens, so it must not start an agent
    /// the user did not ask for.
    pub fn check_agents(&mut self) -> Vec<PanelRequest> {
        if self.busy() || self.step != Step::Closed {
            return Vec::new();
        }
        self.asked
            .retain(|(_, asked)| !matches!(asked, Asked::Agents | Asked::Models(_)));
        self.by_cli.clear();
        self.agents = KNOWN_AGENTS
            .iter()
            .map(|&agent| AgentRow {
                agent,
                availability: Availability::Checking,
            })
            .collect();
        vec![self.ask(PanelOp::Agents, Asked::Agents)]
    }

    /// Whether every agent's answer says it cannot start a session: none
    /// is still being asked about and none is ready.
    pub fn no_agent_can_start(&self) -> bool {
        !self.agents.is_empty()
            && self
                .agents
                .iter()
                .all(|row| matches!(row.availability, Availability::Missing(_)))
    }

    /// The palette closed without a choice: the new session is dropped.
    /// A creation already sent still opens its session when it comes.
    pub fn cancel(&mut self) {
        if !self.busy() {
            self.step = Step::Closed;
        }
    }

    /// Back from the folders or the providers to the agents.
    pub fn back(&mut self) {
        if matches!(
            self.step,
            Step::Folder(_) | Step::Provider(_) | Step::AddAgent
        ) {
            self.step = Step::Agent;
            self.error = None;
            self.provider_chosen = None;
        }
    }

    /// The provider rows offered for the agent chosen, the default first.
    pub fn provider_options(&self) -> &[ProviderOption] {
        &self.provider_options
    }

    /// The provider row chosen for the session; `None`: the own sign-in.
    pub fn provider_chosen(&self) -> Option<&ProviderOption> {
        self.provider_chosen.as_ref()
    }

    /// The user chose the provider row at `index` of
    /// [`Self::provider_options`]: on to the folders. `false` when there is
    /// no such row or the providers are not being chosen.
    pub fn choose_provider(&mut self, index: usize) -> bool {
        let Step::Provider(agent) = self.step else {
            return false;
        };
        let Some(option) = self.provider_options.get(index).cloned() else {
            return false;
        };
        self.provider_chosen = option.provider.is_some().then_some(option);
        self.step = Step::Folder(agent);
        true
    }

    /// The user chose `agent`. One the engine is still asked about goes on
    /// to the folders: asking Claude Code may take seconds, and a CLI that
    /// is missing after all says so at the session's first message.
    pub fn choose_agent(&mut self, agent: AgentKind) -> AgentChoice {
        if self.busy() {
            return AgentChoice::Busy;
        }
        let availability = self
            .agents
            .iter()
            .find(|row| row.agent == agent)
            .map_or(Availability::Missing(Missing::NotRun), |row| {
                row.availability
            });
        match availability {
            Availability::Ready | Availability::Checking => {
                self.provider_chosen = None;
                self.provider_options = provider_pick::options(self.providers.as_deref(), agent);
                if provider_pick::has_choice(&self.provider_options) {
                    self.step = Step::Provider(agent);
                    AgentChoice::Providers
                } else {
                    self.step = Step::Folder(agent);
                    AgentChoice::Folders
                }
            }
            Availability::Missing(missing) => AgentChoice::Refused(missing),
        }
    }

    /// The folders of the list that are git repositories; whether that
    /// changed what the list shows.
    pub fn set_repos(&mut self, repos: Vec<String>) -> bool {
        let repos: Vec<String> = repos
            .into_iter()
            .filter(|repo| self.folders.iter().any(|folder| folder.path == *repo))
            .collect();
        if repos == self.repos {
            return false;
        }
        self.repos = repos;
        true
    }

    /// Whether `folder` is a git repository, as far as was found.
    pub fn is_repo(&self, folder: &str) -> bool {
        self.repos.iter().any(|repo| repo == folder)
    }

    /// The user chose `folder` for the agent chosen before; `known` are the
    /// sessions the window lists now. Returns the call to send; nothing
    /// while another creation is under way.
    pub fn choose_folder(
        &mut self,
        folder: &str,
        known: impl IntoIterator<Item = SessionId>,
    ) -> Option<PanelRequest> {
        self.choose(folder, false, known)
    }

    /// The user chose a worktree of its own for the repository at
    /// `folder`; otherwise as [`Self::choose_folder`]. Nothing for a folder
    /// not found to be a repository.
    pub fn choose_worktree_folder(
        &mut self,
        folder: &str,
        known: impl IntoIterator<Item = SessionId>,
    ) -> Option<PanelRequest> {
        if !self.is_repo(folder) {
            return None;
        }
        self.choose(folder, true, known)
    }

    fn choose(
        &mut self,
        folder: &str,
        worktree: bool,
        known: impl IntoIterator<Item = SessionId>,
    ) -> Option<PanelRequest> {
        let Step::Folder(agent) = self.step else {
            return None;
        };
        if folder.is_empty() || self.busy() {
            return None;
        }
        self.known = known.into_iter().collect();
        self.unsure = None;
        self.step = Step::Creating {
            agent,
            folder: folder.to_owned(),
        };
        self.error = None;
        let chosen = self.provider_chosen.as_ref();
        let call = NewSessionCall {
            provider: chosen.and_then(|option| option.provider.clone()),
            agent,
            cwd: folder.to_owned(),
            title: None,
            class: SessionClass::Interactive,
            model: chosen.and_then(|option| option.model.clone()),
            effort: None,
            // The agent's own default: `auto` for Codex, `default` for
            // Claude Code. The switches change it once the session shows.
            permission_mode: None,
            mcp_profile: None,
        };
        let op = if worktree {
            PanelOp::CreateInWorktree(Box::new(call), Box::default())
        } else {
            PanelOp::Create(Box::new(call))
        };
        Some(self.ask(op, Asked::Create))
    }

    /// The engine answered `request`.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Answered {
        let Some(at) = self.asked.iter().position(|(r, _)| *r == request) else {
            return Answered::Nothing;
        };
        let (_, asked) = self.asked.remove(at);
        match (asked, outcome) {
            (Asked::Agents, Ok(PanelReply::Agents(listed))) => self.listed(&listed),
            // `agents.list` already said whether the CLI is there.
            (Asked::Models(agent), _) if self.by_cli.contains(&agent) => Answered::Nothing,
            (Asked::Models(agent), Ok(PanelReply::Models(list))) => {
                self.set(agent, availability_of(&list))
            }
            // The engine could not say: the session's first message will.
            (Asked::Models(agent), _) => self.set(agent, Availability::Ready),
            (Asked::Agents, _) => Answered::Nothing,
            (Asked::Providers, Ok(PanelReply::Providers(list))) => {
                self.providers = Some(list);
                let mut changed = false;
                for at in 0..self.agents.len() {
                    let row = self.agents[at];
                    let gated = self.gate(row.agent, row.availability);
                    if gated != row.availability {
                        self.agents[at].availability = gated;
                        changed = true;
                    }
                }
                if changed {
                    Answered::Agents
                } else {
                    Answered::Nothing
                }
            }
            // Not read (an engine without providers, a failure): the own
            // sign-in alone is offered.
            (Asked::Providers, _) => Answered::Nothing,
            (Asked::AcpCheck, Ok(PanelReply::AcpChecked(checked))) => {
                self.acp = AcpState::Checked(std::mem::take(&mut self.acp_command), checked);
                self.acp_checked_at = None;
                Answered::AcpChecked
            }
            (Asked::AcpAdd, Ok(PanelReply::AgentAdded(info))) => {
                let agent = info.agent;
                if let Some(name) = info.name.clone() {
                    self.names.retain(|(known, _)| *known != agent);
                    self.names.push((agent, name));
                }
                match self.agents.iter_mut().find(|row| row.agent == agent) {
                    Some(row) => row.availability = Availability::Ready,
                    None => self.agents.push(AgentRow {
                        agent,
                        availability: Availability::Ready,
                    }),
                }
                self.acp = AcpState::Typing;
                self.step = Step::Agent;
                match self.choose_agent(agent) {
                    AgentChoice::Folders | AgentChoice::Providers => Answered::AcpAdded(agent),
                    _ => Answered::Agents,
                }
            }
            (Asked::AcpCheck | Asked::AcpAdd, _) => {
                self.acp = AcpState::Failed;
                Answered::AcpChecked
            }
            (Asked::Create, Ok(PanelReply::Created(session))) => {
                if matches!(self.step, Step::Creating { .. }) {
                    self.step = Step::Closed;
                }
                self.known.clear();
                self.to_open = Some(session.id.clone());
                Answered::Created(session.id)
            }
            // The engine may have created it: the list is checked first.
            (Asked::Create, Err(ActionError::Unknown)) => {
                if let Step::Creating { agent, folder } = &self.step {
                    let (agent, folder) = (*agent, folder.clone());
                    self.unsure = Some((agent, folder.clone()));
                    self.step = Step::Verifying { agent, folder };
                }
                Answered::Verify
            }
            (Asked::Create, outcome) => {
                let error = outcome.err().unwrap_or(ActionError::Failed);
                if let Step::Creating { agent, .. } = self.step {
                    self.step = Step::Folder(agent);
                }
                self.known.clear();
                self.error = Some(error);
                Answered::Failed(error)
            }
        }
    }

    /// Agents the engine does not list cannot start a session; for the
    /// others the engine may say whether their CLI is there.
    fn listed(&mut self, listed: &[AgentInfo]) -> Answered {
        let mut changed = false;
        // Agents the user added (ACP): listed after the built-in ones, by name.
        for info in listed.iter().filter(|info| !info.agent.is_builtin()) {
            if let Some(name) = &info.name
                && self.name_of(info.agent) != Some(name.as_str())
            {
                self.names.retain(|(known, _)| *known != info.agent);
                self.names.push((info.agent, name.clone()));
                changed = true;
            }
            if !self.agents.iter().any(|row| row.agent == info.agent) {
                self.agents.push(AgentRow {
                    agent: info.agent,
                    availability: Availability::Checking,
                });
                changed = true;
            }
        }
        for row in &mut self.agents {
            let stated = match listed.iter().find(|info| info.agent == row.agent) {
                None => Some(Availability::Missing(Missing::NotRun)),
                Some(info) => {
                    let stated = availability_of_cli(info);
                    if stated.is_some() && !self.by_cli.contains(&row.agent) {
                        self.by_cli.push(row.agent);
                    }
                    // An engine that does not say, and no model list on its
                    // way to say it instead (the check asks for none): the
                    // session's first message will.
                    let models_asked = self
                        .asked
                        .iter()
                        .any(|(_, asked)| *asked == Asked::Models(row.agent));
                    stated.or(
                        (row.availability == Availability::Checking && !models_asked)
                            .then_some(Availability::Ready),
                    )
                }
            };
            if let Some(availability) = stated
                && row.availability != availability
            {
                row.availability = availability;
                changed = true;
            }
        }
        for at in 0..self.agents.len() {
            let row = self.agents[at];
            let gated = self.gate(row.agent, row.availability);
            if gated != row.availability {
                self.agents[at].availability = gated;
                changed = true;
            }
        }
        if changed {
            Answered::Agents
        } else {
            Answered::Nothing
        }
    }

    /// A CLI needs its own sign-in only when no connected provider can run it.
    fn gate(&self, agent: AgentKind, availability: Availability) -> Availability {
        let signed_out = self.providers.as_deref().is_some_and(|list| {
            provider_pick::own_signed_out(list, agent)
                && !list
                    .providers
                    .iter()
                    .any(|info| provider_pick::offered(info, agent))
        });
        match availability {
            Availability::Ready | Availability::Checking if signed_out => {
                Availability::Missing(Missing::SignedOut)
            }
            other => other,
        }
    }

    fn set(&mut self, agent: AgentKind, availability: Availability) -> Answered {
        let availability = self.gate(agent, availability);
        let Some(row) = self.agents.iter_mut().find(|row| row.agent == agent) else {
            return Answered::Nothing;
        };
        // An agent the engine does not run stays so, whatever its CLI says.
        if row.availability == Availability::Missing(Missing::NotRun)
            || row.availability == availability
        {
            return Answered::Nothing;
        }
        row.availability = availability;
        Answered::Agents
    }

    /// Looks for a creation that got no answer in the window's list:
    /// `listed` is every session the list holds, `current` says the list is
    /// read in full over a working link. A session of the same agent and
    /// folder that was not listed when the call went is the one created; a
    /// current list without it offers the folders again, saying so. Until
    /// another folder is chosen, the session still opens if it comes.
    pub fn reconcile(
        &mut self,
        listed: impl IntoIterator<Item = Listed>,
        current: bool,
    ) -> Answered {
        let Some((agent, folder)) = &self.unsure else {
            return Answered::Nothing;
        };
        let found = listed.into_iter().find(|session| {
            session.agent == *agent
                && !self.known.contains(&session.id)
                && session
                    .folder
                    .as_deref()
                    .is_none_or(|listed| same_folder(listed, folder))
        });
        if let Some(session) = found {
            self.unsure = None;
            self.known.clear();
            if matches!(self.step, Step::Verifying { .. } | Step::Folder(_)) {
                self.step = Step::Closed;
                self.error = None;
            }
            self.to_open = Some(session.id.clone());
            return Answered::Created(session.id);
        }
        match &self.step {
            Step::Verifying { agent, .. } if current => {
                self.step = Step::Folder(*agent);
                self.error = Some(ActionError::Unknown);
                Answered::Failed(ActionError::Unknown)
            }
            _ => Answered::Nothing,
        }
    }

    /// The session created and not yet opened.
    pub fn to_open(&self) -> Option<&SessionId> {
        self.to_open.as_ref()
    }

    /// The window opened it.
    pub fn opened(&mut self) {
        self.to_open = None;
    }
}

/// Most folders [`repository_folder`] climbs looking for `.git`.
const MAX_CLIMB: usize = 64;

/// Whether `folder` is inside a git working tree: it or a folder above it
/// holds `.git` (a folder, or a file in a worktree). Touches the disk:
/// call it off the interface thread.
pub fn repository_folder(folder: &std::path::Path) -> bool {
    folder
        .ancestors()
        .take(MAX_CLIMB)
        .any(|dir| dir.join(".git").exists())
}

/// Whether two folder paths name the same folder: Windows paths compare
/// without case and without a trailing separator.
fn same_folder(a: &str, b: &str) -> bool {
    let trim = |path: &str| path.trim_end_matches(['\\', '/']).to_owned();
    trim(a).eq_ignore_ascii_case(&trim(b))
}

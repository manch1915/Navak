//! A new session in the window: the command, the palette's two lists and
//! the engine's answers, over the model of [`super::NewSession`].
//!
//! `Ctrl+N` (or the palette's command, or the tray's «new session») opens
//! the palette with the agents; choosing one opens it again with the
//! folders; choosing a folder sends `sessions.create`, and the window opens
//! the new session as soon as its list shows it. Everything goes from the
//! keyboard: the palette's field filters each list, `↑↓` and `Enter`
//! choose, `Esc` drops the new session.

use gpui_kit::{AppContext as _, Context, KeyBinding, SharedString, Window};
use navak_core::model::AgentKind;

use super::{AcpState, AgentChoice, Answered, Availability, Missing, NewSession, Step};
use crate::commands::model::{Choice, Corpus, Entry};
use crate::engine::{ActionError, PanelReply, PanelRequest, RequestId};
use crate::i18n::Strings;
use crate::sidebar::WINDOW_CONTEXT;
use crate::switches_view::{agent_name, reason};
use crate::window::MainWindow;

gpui_kit::actions!(
    new_session,
    [
        /// Starts a new session: the agent, then the project folder.
        StartNewSession,
    ]
);

/// The key of a new session.
pub const NEW_SESSION_KEYS: &str = "ctrl-n";

/// The palette's tag while it lists the agents.
pub const AGENTS_PICKER: &str = "new-session-agents";
/// The palette's tag while it lists the providers.
pub const PROVIDERS_PICKER: &str = "new-session-providers";
/// The palette's tag while it lists the folders.
pub const FOLDERS_PICKER: &str = "new-session-folders";
/// The palette's tag while a creation is under way: no rows, only words.
pub const CREATING_PICKER: &str = "new-session-creating";
/// The palette's tag while the command of another agent (ACP) is typed.
pub const ACP_PICKER: &str = "new-session-acp";

/// The key of a new session, anywhere in the window.
pub fn bindings() -> Vec<KeyBinding> {
    vec![KeyBinding::new(
        NEW_SESSION_KEYS,
        StartNewSession,
        Some(WINDOW_CONTEXT),
    )]
}

/// Why an agent cannot start a session, in words.
pub fn missing_text(strings: &Strings, missing: Missing) -> &'static str {
    let s = &strings.agents;
    match missing {
        Missing::NotFound => s.not_found,
        Missing::NotStarted => s.not_started,
        Missing::PathMissing => s.path_missing,
        Missing::NotRun => s.not_run,
        Missing::SignedOut => s.signed_out,
    }
}

/// The agent list: every agent, those that cannot start a session inert
/// with the reason.
pub fn agent_corpus(strings: &Strings, model: &NewSession) -> Corpus {
    let s = &strings.agents;
    let mut entries: Vec<Entry> = model
        .agents()
        .iter()
        .map(|row| {
            let (detail, inert) = match row.availability {
                Availability::Checking => (s.checking, false),
                Availability::Ready if !row.agent.is_builtin() => (s.acp_added_detail, false),
                Availability::Ready => (s.ready, false),
                Availability::Missing(missing) => (missing_text(strings, missing), true),
            };
            Entry {
                choice: Choice::Agent(row.agent),
                title: model
                    .name_of(row.agent)
                    .unwrap_or_else(|| agent_name(&strings.switches, row.agent))
                    .to_owned(),
                detail: detail.to_owned(),
                words: match row.agent {
                    AgentKind::Claude => s.words_claude,
                    AgentKind::Codex => s.words_codex,
                    AgentKind::Other(id) => id.as_str(),
                }
                .to_owned(),
                group: None,
                inert,
            }
        })
        .collect();
    entries.push(Entry {
        choice: Choice::AcpCommand,
        title: s.acp_row.to_owned(),
        detail: s.acp_row_detail.to_owned(),
        words: "acp opencode gemini".to_owned(),
        group: None,
        inert: false,
    });
    Corpus { entries }
}

/// The command row of another agent (ACP), and once checked the «add» row below it
/// with what the agent said it can do. Enter on the command only checks it again;
/// adding takes moving to the «add» row.
pub fn acp_corpus(strings: &Strings, model: &NewSession) -> Corpus {
    let s = &strings.agents;
    let row = |choice: Choice, title: String, detail: String| Entry {
        choice,
        title,
        detail,
        words: String::new(),
        group: None,
        inert: false,
    };
    let (title, detail) = match model.acp() {
        AcpState::Typing | AcpState::Checked(..) => {
            (s.acp_check.to_owned(), s.acp_check_detail.to_owned())
        }
        AcpState::Checking => (s.acp_checking.to_owned(), String::new()),
        AcpState::Failed => (s.acp_check.to_owned(), s.acp_failed.to_owned()),
    };
    let mut entries = vec![row(Choice::AcpCommand, title, detail)];
    if let AcpState::Checked(_, checked) = model.acp() {
        let name = match (&checked.name, &checked.version) {
            (Some(name), Some(version)) => format!("{name} {version}"),
            (Some(name), None) => name.clone(),
            _ => checked.id.as_str().to_owned(),
        };
        let hints = [
            if checked.images {
                s.acp_images
            } else {
                s.acp_no_images
            },
            if checked.resume {
                s.acp_resume
            } else {
                s.acp_no_resume
            },
        ]
        .join(", ");
        // Said on the row itself, in plain words: choosing it accepts this.
        let (title, detail) = if checked.runs_unasked {
            (
                s.acp_add_unguarded.replace("{agent}", &name),
                format!("{}. {hints}", s.acp_unguarded),
            )
        } else {
            (s.acp_add.replace("{agent}", &name), hints)
        };
        entries.push(row(Choice::AcpAdd, title, detail));
    }
    Corpus { entries }
}
/// The provider list: the own sign-in and each model of a connected custom
/// provider, the default first. Only names show: never an address or a key.
pub fn provider_corpus(strings: &Strings, model: &NewSession) -> Corpus {
    let s = &strings.agents;
    let entries = model
        .provider_options()
        .iter()
        .enumerate()
        .map(|(index, option)| {
            let title = match (&option.provider, &option.model_name) {
                (None, _) => s.own_sign_in.to_owned(),
                (Some(_), Some(model)) => format!("{} · {model}", option.name),
                (Some(_), None) => option.name.clone(),
            };
            let detail = if option.provider.is_some() {
                s.custom_provider_detail
            } else {
                s.own_sign_in_detail
            };
            let detail = if option.default {
                format!("{detail}, {}", s.default_mark)
            } else {
                detail.to_owned()
            };
            Entry {
                choice: Choice::Provider(index),
                title,
                detail,
                words: s.words_provider.to_owned(),
                group: None,
                inert: false,
            }
        })
        .collect();
    Corpus { entries }
}

/// The folder list: the project's name, its path beside it; a repository
/// a second time, for a session in a worktree of its own.
pub fn folder_corpus(strings: &Strings, model: &NewSession) -> Corpus {
    let s = &strings.changes;
    let mut entries = Vec::new();
    for folder in model.folders() {
        entries.push(Entry {
            choice: Choice::Folder(folder.path.clone()),
            title: folder.name.clone(),
            detail: folder.path.clone(),
            words: folder.path.clone(),
            group: None,
            inert: false,
        });
        if model.is_repo(&folder.path) {
            entries.push(Entry {
                choice: Choice::WorktreeFolder(folder.path.clone()),
                title: s.worktree_row.replace("{name}", &folder.name),
                detail: s.worktree_detail.replace("{path}", &folder.path),
                words: format!("{} {}", folder.path, s.worktree_words),
                group: None,
                inert: false,
            });
        }
    }
    Corpus { entries }
}

/// The folder list's field: which agent, or why the last try failed.
pub fn folder_prompt(strings: &Strings, agent: AgentKind, error: Option<ActionError>) -> String {
    match error {
        Some(ActionError::Unknown) => strings.agents.create_unknown.to_owned(),
        Some(error) => strings
            .agents
            .create_failed
            .replace("{reason}", reason(&strings.switches, error)),
        None => strings
            .agents
            .choose_folder
            .replace("{agent}", agent_name(&strings.switches, agent)),
    }
}

/// The user's home folder and its name.
fn home_folder() -> Option<(String, String)> {
    let path = std::env::var("USERPROFILE")
        .ok()
        .filter(|p| !p.is_empty())?;
    let name = std::path::Path::new(&path)
        .file_name()
        .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned());
    Some((path, name))
}

impl MainWindow {
    /// The new session under way, for probes.
    pub fn new_session(&self) -> &NewSession {
        &self.new_session
    }

    /// `Ctrl+N`: the agents of a new session, in the palette.
    pub(crate) fn start_new_session(
        &mut self,
        _: &StartNewSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The palette's agent list is a new session's from now on.
        self.handoff_cancel_picking(cx);
        if self.new_session.busy() {
            self.show_busy(window, cx);
            return;
        }
        let sidebar = self.sidebar().read(cx);
        let mut folders = sidebar.project_folders();
        // A first session has no project yet: the home folder is always
        // there to start from.
        if let Some(home) = home_folder() {
            folders.push(home);
        }
        let front = self
            .front()
            .composer
            .read(cx)
            .session()
            .and_then(|id| sidebar.folder_of(id))
            .map(str::to_owned);
        let asks = self.new_session.start(folders, front.as_deref());
        for ask in asks {
            self.send_new_session(ask, window, cx);
        }
        self.find_repos(window, cx);
        self.show_agents(window, cx);
    }

    /// Looks off the interface thread which folders are git repositories;
    /// the folder list offers a worktree for those.
    fn find_repos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folders: Vec<String> = self
            .new_session
            .folders()
            .iter()
            .map(|folder| folder.path.clone())
            .collect();
        let found = cx.background_spawn(async move {
            folders
                .into_iter()
                .filter(|folder| super::repository_folder(std::path::Path::new(folder)))
                .collect::<Vec<String>>()
        });
        let this = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let repos = found.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.new_session.set_repos(repos)
                        && this.palette().read(cx).picker() == Some(FOLDERS_PICKER)
                    {
                        this.show_folders(window, cx);
                    }
                });
            })
            .detach();
    }

    fn show_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let corpus = agent_corpus(self.strings(), &self.new_session);
        let prompt = SharedString::from(self.strings().agents.choose_agent);
        let palette = self.palette().clone();
        palette.update(cx, |palette, cx| {
            palette.open_picker(corpus, AGENTS_PICKER, prompt, window, cx);
        });
    }

    /// The palette says a creation is under way, or being looked for.
    fn show_busy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = match self.new_session.step() {
            Step::Verifying { .. } => self.strings().agents.verifying.to_owned(),
            Step::Creating { agent, .. } => self
                .strings()
                .agents
                .creating
                .replace("{agent}", agent_name(&self.strings().switches, *agent)),
            _ => return,
        };
        let palette = self.palette().clone();
        palette.update(cx, |palette, cx| {
            let empty = Corpus {
                entries: Vec::new(),
            };
            palette.open_picker(empty, CREATING_PICKER, prompt.into(), window, cx);
        });
    }

    fn show_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Step::Folder(agent) = *self.new_session.step() else {
            return;
        };
        let corpus = folder_corpus(self.strings(), &self.new_session);
        let prompt = folder_prompt(self.strings(), agent, self.new_session.error());
        let palette = self.palette().clone();
        palette.update(cx, |palette, cx| {
            palette.open_picker(corpus, FOLDERS_PICKER, prompt.into(), window, cx);
        });
    }

    /// The palette's agent list chose `agent`.
    pub(crate) fn new_session_agent(
        &mut self,
        agent: AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.new_session.choose_agent(agent) {
            AgentChoice::Folders => self.show_folders(window, cx),
            AgentChoice::Providers => self.show_providers(window, cx),
            // The palette keeps an inert row open; a refusal that comes
            // after the row was drawn shows the list again.
            AgentChoice::Refused(_) => self.show_agents(window, cx),
            AgentChoice::Busy => self.show_busy(window, cx),
        }
    }

    fn show_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Step::Provider(agent) = *self.new_session.step() else {
            return;
        };
        let corpus = provider_corpus(self.strings(), &self.new_session);
        let prompt = self
            .strings()
            .agents
            .choose_provider
            .replace("{agent}", agent_name(&self.strings().switches, agent));
        let palette = self.palette().clone();
        palette.update(cx, |palette, cx| {
            palette.open_picker(corpus, PROVIDERS_PICKER, prompt.into(), window, cx);
        });
    }

    /// The palette chose the row of another agent (ACP): from the agent
    /// list, the command is asked for; from the command row, the command
    /// typed is checked (again).
    pub(crate) fn new_session_acp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let command = self.palette().read(cx).query(cx).to_string();
        match self.new_session.step() {
            Step::Agent => {
                if self.new_session.other_agent() {
                    self.show_acp(String::new(), window, cx);
                }
            }
            Step::AddAgent => {
                if let Some(call) = self.new_session.acp_submit(&command) {
                    self.send_new_session(call, window, cx);
                }
                self.show_acp(command, window, cx);
            }
            _ => {}
        }
    }

    /// The palette chose the «add» row of a checked ACP agent: the owner's own move to a
    /// row of its own, never a second Enter on the command.
    pub(crate) fn new_session_acp_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let command = self.palette().read(cx).query(cx).to_string();
        if let Some(call) = self
            .new_session
            .acp_add(&command, std::time::Instant::now())
        {
            self.send_new_session(call, window, cx);
        }
        self.show_acp(command, window, cx);
    }

    /// The command row of another agent, the command typed so far kept.
    fn show_acp(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let corpus = acp_corpus(self.strings(), &self.new_session);
        let prompt = SharedString::from(self.strings().agents.acp_prompt);
        let palette = self.palette().clone();
        palette.update(cx, |palette, cx| {
            palette.open_picker(corpus, ACP_PICKER, prompt, window, cx);
            if !command.is_empty() {
                palette.set_query(&command, window, cx);
            }
        });
    }

    /// The palette's provider list chose the row at `index`.
    pub(crate) fn new_session_provider(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.new_session.choose_provider(index) {
            self.show_folders(window, cx);
        }
    }

    /// The palette's folder list chose `folder`.
    pub(crate) fn new_session_folder(
        &mut self,
        folder: &str,
        worktree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let known = self
            .sidebar()
            .read(cx)
            .listed()
            .into_iter()
            .map(|session| session.id);
        let call = if worktree {
            self.new_session.choose_worktree_folder(folder, known)
        } else {
            self.new_session.choose_folder(folder, known)
        };
        if let Some(call) = call {
            self.send_new_session(call, window, cx);
        }
    }

    /// Passes a call to the bridge; one that cannot go is answered
    /// "unavailable" at once, as the bridge would answer it.
    pub(crate) fn send_new_session(
        &mut self,
        request: PanelRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = request.request;
        if !self.send_command(crate::engine::Command::Panel(request)) {
            // Deferred: the window may be in the middle of the palette's
            // own update.
            let this = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.new_session_answered(id, Err(ActionError::Unavailable), window, cx);
                });
            });
        }
    }

    /// The engine answered a call of a new session.
    pub(crate) fn new_session_answered(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.new_session.on_answer(request, outcome) {
            Answered::Nothing => {}
            Answered::Agents => {
                if self.palette().read(cx).picker() == Some(AGENTS_PICKER) {
                    let corpus = agent_corpus(self.strings(), &self.new_session);
                    let palette = self.palette().clone();
                    palette.update(cx, |palette, cx| palette.refresh(corpus, window, cx));
                }
                // The window's empty state lists the agents too.
                cx.notify();
            }
            Answered::Created(_) => {
                self.refresh_worktrees(cx);
                self.open_created(window, cx);
            }
            // The list may already show it; else the palette says it is
            // looked for, until the list is current.
            Answered::Verify => {
                self.open_created(window, cx);
                if matches!(self.new_session.step(), Step::Verifying { .. }) {
                    self.show_busy(window, cx);
                }
            }
            Answered::Failed(error) => {
                tracing::warn!(?error, "the engine did not create the session");
                self.show_folders(window, cx);
            }
            Answered::AcpChecked => {
                self.new_session.acp_shown(std::time::Instant::now());
                if self.palette().read(cx).picker() == Some(ACP_PICKER) {
                    let corpus = acp_corpus(self.strings(), &self.new_session);
                    let palette = self.palette().clone();
                    palette.update(cx, |palette, cx| palette.refresh(corpus, window, cx));
                }
            }
            Answered::AcpAdded(_) => match self.new_session.step() {
                Step::Provider(_) => self.show_providers(window, cx),
                _ => self.show_folders(window, cx),
            },
        }
    }

    /// Looks for a creation that got no answer in the list.
    fn reconcile_created(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Called on every list event: the list is copied only when needed.
        if !self.new_session.unsure() {
            return;
        }
        let sidebar = self.sidebar().read(cx);
        let current = self.link_connected() && sidebar.is_current();
        let listed = sidebar.listed();
        match self.new_session.reconcile(listed, current) {
            Answered::Created(_) => {
                let palette = self.palette().clone();
                let ours = matches!(
                    palette.read(cx).picker(),
                    Some(FOLDERS_PICKER | CREATING_PICKER)
                );
                if ours {
                    palette.update(cx, |palette, cx| palette.close(window, cx));
                }
            }
            Answered::Failed(error) => {
                tracing::warn!(?error, "the new session is not in the list");
                self.show_folders(window, cx);
            }
            Answered::Nothing
            | Answered::Agents
            | Answered::Verify
            | Answered::AcpChecked
            | Answered::AcpAdded(_) => {}
        }
    }

    /// Opens the session just created once the list shows it; a creation
    /// that got no answer is looked for in the list first.
    pub(crate) fn open_created(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reconcile_created(window, cx);
        let Some(id) = self.new_session.to_open().cloned() else {
            return;
        };
        let sidebar = self.sidebar().clone();
        let opened = sidebar.update(cx, |sidebar, cx| sidebar.pick_id(id.as_str(), window, cx));
        if opened {
            self.new_session.opened();
            // The first message goes into the new session.
            let composer = self.front().composer.clone();
            composer.update(cx, |composer, cx| {
                composer.take_focus(window, cx);
            });
        }
    }
}

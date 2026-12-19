//! The switches under the message field, without the interface: agent,
//! model with effort, permission mode and MCP profile of the open session.
//!
//! The model holds what the engine says the session runs with, what each
//! switch offers, the one change on its way and what came of the last one.
//! It never draws a guess: the shown value is the engine's until the
//! engine answers a change (the pending value is marked as such), so a
//! failed change keeps the previous value and says why next to the switch.
//!
//! Rules (`docs/ipc.md`, «Настройки сессии»; `PLAN.md`, M4):
//!
//! - the agent is chosen only before the session's first message; after it
//!   the switch is a label. The engine has no way to change the agent of a
//!   session yet, so before the first message the other agents are shown
//!   greyed with the reason;
//! - a change goes to the engine (`sessions.configure`), which answers per
//!   setting: taken now, from the next start, maybe (no answer in time) or
//!   not supported. Everything but "now" is said in words next to the
//!   switch; the MCP profile always takes effect when the session wakes;
//! - a model change in a session that has messages costs a full re-read of
//!   the conversation without the prompt cache: the model menu says so;
//! - rows the agent cannot take are greyed with the reason: every setting
//!   of an agent whose sessions Navak does not run, and any value the
//!   engine answered "not supported" for in this session;
//! - a permission mode the engine reports without the user choosing it
//!   here (the agent left `auto` after a model change, another window) is
//!   said next to the mode switch;
//! - the mode switch shows the mode the live process runs with, when the
//!   engine says (protocol 1.14, `live_settings`); a stored mode that waits
//!   for the next start, or a change the process did not confirm, is shown
//!   beside it. Unconfirmed, the looser of the two shows: never a stricter
//!   mode than may be in force;
//! - `bypassPermissions` lets the agent run anything without asking: it
//!   takes a second press of the same row.
//!
//! Since protocol 1.15 the engine lists each agent's modes (`modes.list`:
//! name, description, danger), and the mode menu, the order of modes and
//! which of them takes a second press come from that list: every mode of
//! danger `dangerous`, or of a danger this build does not know, takes two
//! presses and marks the feed's header, whatever the agent
//! ([`Switches::dangerous`]). An older engine has no list; the modes built in
//! below are used then.
//!
//! Codex sessions (`docs/protocol-codex.md`, «Сессия Codex в менеджере
//! сессий») have their own modes, the engine's three presets `read-only`,
//! `auto` (the default) and `full-access`; the modes of Claude Code are not
//! offered to them, nor theirs to Claude Code. `full-access` takes a second
//! press like `bypassPermissions`, and [`Switches::full_access`] tells the
//! feed's header to mark it while it is stored or may be in force. Codex
//! sessions load the user's own MCP servers, so their MCP switch is not
//! shown ([`Switches::shown`]). A Codex session that failed because Codex's
//! Windows sandbox is not set up says so ([`Switches::sandbox_not_ready`]).

pub mod keys;
#[cfg(test)]
mod tests;

use navak_core::model::{
    AgentKind, FailureCode, ModeDanger, ModeInfo, ModelInfo, Session, SessionId, SessionSettings,
    SessionState,
};
use navak_core::provider::{ProviderId, ProviderStatus};
use navak_ipc::{
    AgentInfo, Configured, LiveSettings, McpProfiles, ModeList, ModelList, ProviderInfo,
};

use navak_core::model::SettingApplied;
use std::time::Instant;

use crate::engine::{ActionError, RequestId, SwitchOp, SwitchReply, SwitchRequest};

/// The four switches, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Switch {
    /// The agent CLI.
    Agent,
    /// The model and its effort level.
    Model,
    /// The permission mode.
    Mode,
    /// The MCP profile.
    Mcp,
}

impl Switch {
    /// All of them, in the order shown.
    pub const ALL: [Self; 4] = [Self::Agent, Self::Model, Self::Mode, Self::Mcp];

    /// Those a session of `agent` shows: Codex loads the user's own MCP
    /// servers, so it has no profile switch.
    pub fn shown_for(agent: AgentKind) -> &'static [Self] {
        match agent {
            AgentKind::Claude => &Self::ALL,
            AgentKind::Codex => &[Self::Agent, Self::Model, Self::Mode],
            // Navak knows no models or modes of an ACP agent.
            AgentKind::Other(_) => &[Self::Agent],
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Agent => 0,
            Self::Model => 1,
            Self::Mode => 2,
            Self::Mcp => 3,
        }
    }
}

/// One setting a change names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    /// The model.
    Model,
    /// The effort level.
    Effort,
    /// The permission mode.
    Mode,
    /// The MCP profile.
    Mcp,
}

impl Field {
    /// The switch that shows it.
    pub fn switch(self) -> Switch {
        match self {
            Self::Model | Self::Effort => Switch::Model,
            Self::Mode => Switch::Mode,
            Self::Mcp => Switch::Mcp,
        }
    }

    fn settings(self, value: String) -> SessionSettings {
        let mut settings = SessionSettings::default();
        match self {
            Self::Model => settings.model = Some(value),
            Self::Effort => settings.effort = Some(value),
            Self::Mode => settings.permission_mode = Some(value),
            Self::Mcp => settings.mcp_profile = Some(value),
        }
        settings
    }

    fn applied(self, applied: &navak_core::model::SettingsApplied) -> Option<SettingApplied> {
        match self {
            Self::Model => applied.model,
            Self::Effort => applied.effort,
            Self::Mode => applied.permission_mode,
            Self::Mcp => applied.mcp_profile,
        }
    }
}

/// Permission modes of Claude Code, from the strictest
/// (`docs/ipc.md`, «Настройки сессии»).
pub const MODES: [&str; 5] = [
    "plan",
    "default",
    "acceptEdits",
    "auto",
    "bypassPermissions",
];

/// The mode that takes a second press.
pub const DANGEROUS_MODE: &str = "bypassPermissions";

/// How long a dangerous row stays armed after its first press: a second
/// press later than this arms it again instead of confirming.
pub const ARM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The mode a session runs in when none was chosen.
pub const DEFAULT_MODE: &str = "default";

/// The engine's presets of Codex, from the strictest
/// (`docs/protocol-codex.md`, «Сессия Codex в менеджере сессий»).
pub const CODEX_MODES: [&str; 3] = ["read-only", "auto", "full-access"];

/// The Codex preset that takes a second press: no sandbox, no questions.
pub const CODEX_DANGEROUS_MODE: &str = "full-access";

/// The Codex preset of a session that names none.
pub const CODEX_DEFAULT_MODE: &str = "auto";

/// The permission modes of `agent`, from the strictest.
pub fn modes(agent: AgentKind) -> &'static [&'static str] {
    match agent {
        AgentKind::Claude => &MODES,
        AgentKind::Codex => &CODEX_MODES,
        AgentKind::Other(_) => &[],
    }
}

/// The mode of `agent` that takes a second press.
pub fn dangerous_mode(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => DANGEROUS_MODE,
        AgentKind::Codex => CODEX_DANGEROUS_MODE,
        AgentKind::Other(_) => "",
    }
}

/// The mode a session of `agent` runs in when none was chosen.
pub fn default_mode(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => DEFAULT_MODE,
        AgentKind::Codex => CODEX_DEFAULT_MODE,
        AgentKind::Other(_) => "",
    }
}

/// How the engine's own failure of a Codex session whose Windows sandbox is
/// not set up begins (`navak_agents::Error::SandboxNotReady`, the whole
/// `last_error` of a start that failed). Read only from an engine older
/// than protocol 1.15, whose row has no `failure` code: the same words
/// inside another failure (a quoted reason, a path) are not it. The hint it
/// shows names a fixed command and runs nothing, so a wrong match costs a
/// wrong hint only.
const SANDBOX_NOT_READY: &str = "Codex's Windows sandbox is not set up (";

/// Whether `last_error` of a Codex session is the engine's failure for its
/// sandbox not being set up.
pub fn is_sandbox_not_ready(last_error: &str) -> bool {
    last_error.starts_with(SANDBOX_NOT_READY)
}

/// What is said next to a switch about the last change or event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    /// The process started before the engine could move the session.
    ProviderLive,
    /// Stored; the session's next process starts with it.
    NextStart,
    /// The live process did not answer in time: it may be in effect now;
    /// it surely is from the next start.
    Unknown,
    /// The agent cannot take it; nothing changed.
    Unsupported,
    /// The MCP profile takes effect when the session next wakes.
    OnWake,
    /// The change did not happen; the previous value stays.
    Failed(ActionError),
    /// The engine reports this permission mode without a change from here
    /// (the agent left a mode the new model does not take, another window).
    ModeChanged(String),
}

/// Why a row cannot be chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// A live process keeps its current account until it sleeps.
    ProviderLive,
    /// This account cannot currently run a session.
    ProviderUnavailable,
    /// The thread lives in another Codex profile. Handoff opens a new thread there.
    ProviderNeedsHandoff,
    /// The session has messages: its agent stays.
    AgentLocked,
    /// Navak does not run sessions of this agent yet.
    AgentNotRunnable,
    /// The engine cannot move a session to another agent yet.
    AgentChangeUnsupported,
    /// The session's agent cannot take this setting.
    AgentCannot,
    /// The engine answered "not supported" for this value in this session.
    Refused,
}

/// Group headings in a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heading {
    /// Compatible accounts of the session's CLI.
    Providers,
    /// The models.
    Models,
    /// The effort levels of the model.
    Effort,
}

/// What a row stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// Preview this account's models without changing the session.
    Provider {
        /// Stable account identifier used by the engine.
        id: ProviderId,
        /// The name entered by the owner.
        name: String,
    },
    /// A heading, never chosen.
    Heading(Heading),
    /// An agent.
    Agent(AgentKind),
    /// A model: its value and the name to show.
    Model {
        /// What goes to the engine.
        value: String,
        /// Name to show; the value when the agent gave none.
        name: String,
    },
    /// An effort level.
    Effort(String),
    /// A permission mode.
    Mode(String),
    /// An MCP profile and how many servers it holds.
    Profile {
        /// Its name.
        name: String,
        /// Its servers.
        servers: usize,
    },
}

/// One row of a menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// What it stands for.
    pub kind: RowKind,
    /// The session runs with it now.
    pub current: bool,
    /// Why it cannot be chosen, if it cannot.
    pub blocked: Option<Blocked>,
}

impl Row {
    fn pickable(&self) -> bool {
        self.blocked.is_none() && !matches!(self.kind, RowKind::Heading(_))
    }
}

/// What the menu says instead of, or above, its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuStatus {
    /// Rows are shown.
    Ready,
    /// The list is on its way.
    Loading,
    /// The list could not be read.
    Failed,
}

/// An open menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Menu {
    switch: Switch,
    rows: Vec<Row>,
    selected: Option<usize>,
    /// The dangerous row was pressed once, and when.
    armed: Option<(usize, Instant)>,
    status: MenuStatus,
    /// A model change here re-reads the whole conversation.
    cost_warning: bool,
    /// Opened for the effort: the highlight goes to the effort levels,
    /// also once a list still on its way arrives.
    at_effort: bool,
}

impl Menu {
    /// Whose menu it is.
    pub fn switch(&self) -> Switch {
        self.switch
    }

    /// Its rows, headings included.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The highlighted row.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// The row waiting for its second press.
    pub fn armed(&self) -> Option<usize> {
        self.armed.map(|(index, _)| index)
    }

    /// Whether the rows are there.
    pub fn status(&self) -> MenuStatus {
        self.status
    }

    /// Whether the menu warns that a model change costs a re-read.
    pub fn cost_warning(&self) -> bool {
        self.cost_warning
    }

    fn step(&mut self, forward: bool) {
        let count = self.rows.len();
        if count == 0 {
            return;
        }
        let start = self.selected.unwrap_or(if forward { count - 1 } else { 0 });
        for offset in 1..=count {
            let index = if forward {
                (start + offset) % count
            } else {
                (start + count - offset % count) % count
            };
            if self.rows[index].pickable() {
                self.selected = Some(index);
                self.armed = None;
                return;
            }
        }
    }
}

/// The models of the session's agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Models {
    #[default]
    NotAsked,
    Loading(RequestId),
    Ready(ModelList),
    Failed,
}

/// The change on its way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// Its request.
    pub request: RequestId,
    /// The setting.
    pub field: Field,
    /// The value asked for.
    pub value: String,
}

/// What a switch shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    /// The value (raw: a model's name, a mode's id, an agent).
    pub value: LabelValue,
    /// The effort level, for the model switch.
    pub effort: Option<String>,
    /// A change is on its way; `value` is the engine's until it answers.
    pub pending: bool,
    /// What is said next to it.
    pub note: Option<Note>,
    /// The switch shows a value but opens no menu.
    pub locked: bool,
    /// For the permission mode: the shown mode is the live process's, and
    /// the stored one differs from it or may.
    pub mode_gap: Option<ModeGap>,
    /// For the permission mode: the agent runs in a mode where the outbox
    /// cannot hold its commands (`outbox_unguarded`, protocol 1.23).
    pub unguarded: bool,
}

/// The permission mode in force differs from the stored one, or may: both
/// are shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeGap {
    /// The stored mode; the session's next process starts with it.
    pub stored: String,
    /// The process did not confirm the change: the shown mode is the
    /// looser of the two that may be in force.
    pub unsure: bool,
}

/// The value of a switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LabelValue {
    /// An agent.
    Agent(AgentKind),
    /// A model name, or `None` for the agent's default.
    Model(Option<String>),
    /// A permission mode.
    Mode(String),
    /// An MCP profile, or `None` while the engine has not said which.
    Profile(Option<String>),
}

/// The switches of the open session. See the module documentation.
#[derive(Debug, Default)]
pub struct Switches {
    session: Option<SessionId>,
    agent: Option<AgentKind>,
    /// The session's custom provider, as its row says; `None` on the
    /// agent's own sign-in.
    provider: Option<navak_core::provider::ProviderId>,
    providers: Option<Vec<ProviderInfo>>,
    /// Only set while browsing models of another account.
    browsing: Option<ProviderId>,
    moving: bool,
    /// The session's settings as the engine last reported them.
    stored: SessionSettings,
    /// What its live process runs with; `None` without a process or from an
    /// engine older than 1.14.
    live: Option<LiveSettings>,
    /// Whether the engine's row has been read.
    loaded: bool,
    /// The session's state in the row last seen: a new process after one
    /// without takes every change that waited for the next start.
    state: Option<SessionState>,
    /// The session has had a message.
    started: bool,
    /// Codex has saved a thread in this account's configuration folder.
    has_codex_thread: bool,
    /// Why the session last failed, as the engine's row says.
    last_error: Option<String>,
    /// The code of `last_error` (protocol 1.15); `None` from an older
    /// engine, or when the failure has no code.
    failure: Option<FailureCode>,
    agents: Vec<AgentInfo>,
    /// The agent runs unguarded by the outbox, as `sessions.runtime` last
    /// said; `false` until it says.
    outbox_unguarded: bool,
    /// A `sessions.runtime` read on its way.
    runtime: Option<RequestId>,
    /// The permission modes of each agent, as the engine lists them
    /// (protocol 1.15); empty from an older engine.
    mode_lists: Vec<ModeList>,
    default_profile: Option<String>,
    profiles: Vec<(String, usize)>,
    models: Models,
    read: Option<RequestId>,
    pending: Option<Pending>,
    notes: [Option<Note>; 4],
    /// Values the engine answered "not supported" for.
    refused: Vec<(Field, String)>,
    menu: Option<Menu>,
    next_request: u64,
    /// Notes of sessions shown before that say a change waits for the
    /// next start: the engine's row tells only the stored value, so
    /// coming back must not show it as in effect.
    carried: Vec<(SessionId, [Option<Note>; 4])>,
    /// The carried notes of this session, put back once its row is read.
    restore: Option<[Option<Note>; 4]>,
}

/// Sessions whose waiting notes are carried at most.
const CARRIED_SESSIONS: usize = 32;

impl Note {
    /// Whether the note says a change may not be in effect yet.
    fn waits_for_start(&self) -> bool {
        matches!(self, Self::NextStart | Self::Unknown | Self::OnWake)
    }
}

/// The short words of a session's custom provider for the switches' row:
/// its id without the custom prefix. Never an address or a key; `None` on
/// the agent's own sign-in, which needs no mark.
pub fn provider_label(provider: Option<&navak_core::provider::ProviderId>) -> Option<String> {
    let id = provider.filter(|id| id.is_custom())?;
    let text = id.as_str();
    Some(
        text.strip_prefix(navak_core::provider::CUSTOM_PREFIX)
            .filter(|rest| !rest.is_empty())
            .unwrap_or(text)
            .to_owned(),
    )
}

/// Whether a session has had a message: its agent reported its own id (it
/// ran a turn), it found a transcript, or messages wait in its queue.
pub fn has_started(session: &Session) -> bool {
    session.agent_session_id.is_some() || session.transcript_path.is_some() || session.queued > 0
}

/// The settings of a session row.
pub fn settings_of(session: &Session) -> SessionSettings {
    SessionSettings {
        model: session.model.clone(),
        effort: session.effort.clone(),
        permission_mode: session.permission_mode.clone(),
        mcp_profile: session.mcp_profile.clone(),
    }
}

impl Switches {
    /// No session.
    pub fn new() -> Self {
        Self::default()
    }

    fn request(&mut self) -> RequestId {
        self.next_request += 1;
        RequestId(self.next_request)
    }

    /// Moves the request ids up by `base`, before the first request: each
    /// pane of a split window draws from a range of its own.
    pub fn shift_requests(&mut self, base: u64) {
        self.next_request += base;
    }

    fn ask(&mut self, op: SwitchOp) -> Option<SwitchRequest> {
        let session = self.session.clone()?;
        Some(SwitchRequest {
            request: self.request(),
            session,
            op,
        })
    }

    /// The session the switches are for.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// The open menu.
    pub fn menu(&self) -> Option<&Menu> {
        self.menu.as_ref()
    }

    /// The change on its way.
    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    /// The session's settings as the engine reports them.
    pub fn stored(&self) -> &SessionSettings {
        &self.stored
    }

    /// Whether the session has had a message.
    pub fn started(&self) -> bool {
        self.started
    }

    /// Whether the engine's row of the session has been read.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// Another session is shown (or none): everything of the last one goes,
    /// and its row is read. `agent` is the list's, shown until the row comes.
    pub fn set_session(
        &mut self,
        session: Option<SessionId>,
        agent: Option<AgentKind>,
    ) -> Option<SwitchRequest> {
        if session == self.session {
            return None;
        }
        let next_request = self.next_request;
        let mut carried = std::mem::take(&mut self.carried);
        if let Some(left) = self.session.take() {
            carried.retain(|(id, _)| id != &left);
            let mut waiting =
                std::mem::take(&mut self.notes).map(|note| note.filter(Note::waits_for_start));
            // Left before its read came: the notes carried in still wait.
            if let Some(restore) = self.restore.take() {
                for (slot, kept) in waiting.iter_mut().zip(restore) {
                    if slot.is_none() {
                        *slot = kept;
                    }
                }
            }
            if waiting.iter().any(Option::is_some) {
                carried.push((left, waiting));
                if carried.len() > CARRIED_SESSIONS {
                    carried.remove(0);
                }
            }
        }
        let restore = session.as_ref().and_then(|id| {
            let at = carried.iter().position(|(kept, _)| kept == id)?;
            Some(carried.remove(at).1)
        });
        *self = Self {
            session,
            agent,
            next_request,
            carried,
            restore,
            ..Self::default()
        };
        let read = self.ask(SwitchOp::Read)?;
        self.read = Some(read.request);
        Some(read)
    }

    /// The short words of the session's custom provider; `None` on the
    /// agent's own sign-in ([`provider_label`]).
    pub fn provider_label(&self) -> Option<String> {
        let id = self.provider.as_ref().filter(|id| id.is_custom())?;
        self.account(id)
            .map(|info| info.name.clone())
            .or_else(|| provider_label(Some(id)))
    }

    fn account(&self, id: &ProviderId) -> Option<&ProviderInfo> {
        self.providers.as_ref()?.iter().find(|p| &p.id == id)
    }

    fn current_account(&self) -> ProviderId {
        self.provider
            .clone()
            .unwrap_or_else(|| ProviderId::builtin(self.agent()))
    }

    /// The candidate account whose models the owner is previewing.
    pub fn browsing_name(&self) -> Option<&str> {
        self.account(self.browsing.as_ref()?)
            .map(|p| p.name.as_str())
    }

    /// Updates account labels and invalidates a model pick if its account changed.
    pub fn on_provider_event(&mut self, event: &navak_ipc::Event) {
        let target = self
            .browsing
            .clone()
            .unwrap_or_else(|| self.current_account());
        let Some(accounts) = self.providers.as_mut() else {
            return;
        };
        let changed = match event {
            navak_ipc::Event::ProvidersChanged { provider } => {
                let previous = accounts.iter().position(|p| p.id == provider.id);
                if let Some(index) = previous {
                    if accounts[index] == **provider {
                        return;
                    }
                    accounts[index] = (**provider).clone();
                } else {
                    accounts.push((**provider).clone());
                }
                &provider.id
            }
            navak_ipc::Event::ProvidersRemoved { id } => {
                accounts.retain(|p| &p.id != id);
                id
            }
            _ => return,
        };
        if changed == &target {
            if self
                .menu
                .as_ref()
                .is_some_and(|m| m.switch == Switch::Model)
            {
                self.close();
            }
            self.models = Models::NotAsked;
        }
        self.refresh_menu();
    }

    fn move_blocked(&self, target: &ProviderId) -> Option<Blocked> {
        if self.state.is_none_or(SessionState::has_process) || self.live.is_some() {
            return Some(Blocked::ProviderLive);
        }
        if self.account(target).is_none_or(|p| {
            p.runtime != self.agent() || p.state.status != ProviderStatus::Connected
        }) {
            return Some(Blocked::ProviderUnavailable);
        }
        if self.has_codex_thread && self.current_account().is_custom() != target.is_custom() {
            return Some(Blocked::ProviderNeedsHandoff);
        }
        None
    }

    fn ask_models(&mut self) -> Option<SwitchRequest> {
        if !self.loaded || !matches!(self.models, Models::NotAsked | Models::Failed) {
            return None;
        }
        let op = if self.providers.is_some() || self.provider.is_some() {
            SwitchOp::AccountModels(
                self.agent(),
                self.browsing
                    .clone()
                    .unwrap_or_else(|| self.current_account()),
            )
        } else {
            SwitchOp::Models(self.agent())
        };
        let ask = self.ask(op)?;
        self.models = Models::Loading(ask.request);
        Some(ask)
    }

    /// Whether the session's agent runs where the outbox cannot hold its
    /// commands.
    pub fn outbox_unguarded(&self) -> bool {
        self.outbox_unguarded
    }

    /// The `outbox_unguarded` of a `session.runtime` event of `session`.
    /// Only an engine of 1.28 sends the field (`engine_events`); an older
    /// one leaves it out, which would read as "guarded", so its events are
    /// not taken and `sessions.runtime` stays the only source. Returns
    /// whether the mark changed.
    pub fn on_runtime(
        &mut self,
        session: &SessionId,
        outbox_unguarded: bool,
        engine_events: bool,
    ) -> bool {
        if !engine_events || self.session.as_ref() != Some(session) {
            return false;
        }
        std::mem::replace(&mut self.outbox_unguarded, outbox_unguarded) != outbox_unguarded
    }

    /// Asks `sessions.runtime` again, unless a read that asks it too is on
    /// its way.
    fn read_runtime(&mut self) -> Option<SwitchRequest> {
        if self.read.is_some() || self.runtime.is_some() {
            return None;
        }
        let ask = self.ask(SwitchOp::Runtime)?;
        self.runtime = Some(ask.request);
        Some(ask)
    }

    /// Reads the row again (after a reconnection, when events may have been
    /// missed).
    pub fn reread(&mut self) -> Option<SwitchRequest> {
        let read = self.ask(SwitchOp::Read)?;
        self.close();
        self.models = Models::NotAsked;
        self.providers = None;
        self.pending.take_if(|p| p.field == Field::Model);
        self.moving = false;
        self.loaded = false;
        self.read = Some(read.request);
        Some(read)
    }

    /// The field sent a message into `session`: its agent stays from now.
    pub fn message_sent(&mut self, session: &SessionId) {
        if self.session.as_ref() != Some(session) {
            return;
        }
        self.started = true;
        if self
            .menu
            .as_ref()
            .is_some_and(|m| m.switch == Switch::Agent)
        {
            self.menu = None;
        }
    }

    /// The engine reports the session's row anew (`session.updated`).
    pub fn on_session_updated(&mut self, session: &Session, live: Option<&LiveSettings>) {
        if self.session.as_ref() != Some(&session.id) {
            return;
        }
        let settings = settings_of(session);
        let mode_was = self.mode().to_owned();
        let mode_now = settings
            .permission_mode
            .unwrap_or_else(|| self.default_mode_of(session.agent).to_owned());
        let ours = self
            .pending
            .as_ref()
            .is_some_and(|p| p.field == Field::Mode && p.value == mode_now);
        if self.loaded && mode_now != mode_was && !ours {
            self.notes[Switch::Mode.index()] = Some(Note::ModeChanged(mode_now));
        }
        self.new_state(session.state);
        self.live = live.cloned();
        self.take_row(session);
    }

    /// The engine reports the session's new state (`session.state`); the
    /// row itself is not sent again for a change of state. A failure is
    /// read again: why it failed is in the row only.
    pub fn on_state(&mut self, session: &SessionId, state: SessionState) -> Option<SwitchRequest> {
        if self.session.as_ref() != Some(session) || !self.loaded {
            return None;
        }
        // A new process may run in another mode than the last one: whether
        // the outbox guards it is asked again.
        let woke = self.state.is_some_and(|was| !was.has_process()) && state.has_process();
        self.new_state(state);
        let failed = state == SessionState::Failed && self.state != Some(state);
        self.state = Some(state);
        if !state.has_process() {
            self.live = None;
        }
        self.refresh_menu();
        if failed && self.read.is_none() {
            return self.reread();
        }
        if woke {
            return self.read_runtime();
        }
        None
    }

    /// Woken (or started again after a failure): the new process was started
    /// with the stored settings, so no change waits for a start any more.
    fn new_state(&mut self, state: SessionState) {
        if self.state.is_some_and(|was| !was.has_process()) && state.has_process() {
            for note in &mut self.notes {
                if note.as_ref().is_some_and(Note::waits_for_start) {
                    *note = None;
                }
            }
        }
    }

    fn take_row(&mut self, session: &Session) {
        if self.loaded && (self.provider != session.provider || self.agent != Some(session.agent)) {
            self.close();
            self.models = Models::NotAsked;
            self.refused.clear();
            self.pending = None;
            self.moving = false;
            self.notes[Switch::Model.index()] = None;
        }
        self.stored = settings_of(session);
        self.state = Some(session.state);
        self.agent = Some(session.agent);
        self.provider.clone_from(&session.provider);
        self.has_codex_thread =
            session.agent == AgentKind::Codex && session.agent_session_id.is_some();
        self.last_error.clone_from(&session.last_error);
        self.failure = session.failure;
        self.started |= has_started(session);
        self.loaded = true;
        self.refresh_menu();
    }

    /// The engine answered an operation. Returns a follow-up to send, if any.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<SwitchReply, ActionError>,
    ) -> Option<SwitchRequest> {
        if self.read == Some(request) {
            self.read = None;
            match outcome {
                Ok(SwitchReply::Read(snapshot)) => {
                    let snapshot = *snapshot;
                    self.agents = snapshot.agents;
                    self.providers = snapshot.providers;
                    self.outbox_unguarded = snapshot.outbox_unguarded;
                    self.mode_lists = snapshot.modes;
                    self.live = snapshot.live_settings;
                    if let Some(profiles) = snapshot.profiles {
                        self.set_profiles(profiles);
                    }
                    self.take_row(&snapshot.session);
                    if let Some(notes) = self.restore.take() {
                        // A live process may have started again since, with
                        // the change or without it: only "maybe" is true.
                        let live = snapshot.session.state.has_process();
                        for (slot, note) in self.notes.iter_mut().zip(notes) {
                            if slot.is_none()
                                && let Some(note) = note
                            {
                                *slot = Some(if live { Note::Unknown } else { note });
                            }
                        }
                        self.refresh_menu();
                    }
                    if self
                        .menu
                        .as_ref()
                        .is_some_and(|m| m.switch == Switch::Model)
                    {
                        return self.ask_models();
                    }
                }
                Ok(_) => {}
                Err(error) => tracing::debug!(?error, "the switches could not read the session"),
            }
            return None;
        }
        if self.runtime == Some(request) {
            self.runtime = None;
            match outcome {
                Ok(SwitchReply::Runtime { outbox_unguarded }) => {
                    self.outbox_unguarded = outbox_unguarded;
                }
                Ok(_) => {}
                Err(error) => tracing::debug!(?error, "the switches could not read the runtime"),
            }
            return None;
        }
        if matches!(self.models, Models::Loading(asked) if asked == request) {
            let target = self
                .browsing
                .clone()
                .unwrap_or_else(|| self.current_account());
            self.models = match outcome {
                Ok(SwitchReply::Models(mut list))
                    if list.agent == self.agent()
                        && list
                            .provider
                            .as_ref()
                            .map_or(!target.is_custom(), |id| id == &target) =>
                {
                    if target.is_custom()
                        && let Some(default) =
                            self.account(&target).and_then(|p| p.default_model.as_ref())
                        && !list.models.iter().any(|m| &m.value == default)
                    {
                        list.models.insert(
                            0,
                            ModelInfo {
                                value: default.clone(),
                                ..Default::default()
                            },
                        );
                    }
                    Models::Ready(*list)
                }
                _ => Models::Failed,
            };
            self.refresh_menu();
            if self.browsing.is_some()
                && let Some(menu) = self.menu.as_mut()
            {
                menu.selected = menu
                    .rows
                    .iter()
                    .position(|row| matches!(row.kind, RowKind::Model { .. }) && row.pickable())
                    .or(menu.selected);
                menu.armed = None;
            }
            return None;
        }
        let pending = self.pending.take_if(|p| p.request == request)?;
        let moving = std::mem::take(&mut self.moving);
        let index = pending.field.switch().index();
        let mut mode_changed = false;
        match outcome {
            Ok(SwitchReply::Configured(configured)) => {
                let Configured { session, applied } = *configured;
                let applied = pending.field.applied(&applied);
                if pending.field == Field::Mode
                    && applied == Some(SettingApplied::Now)
                    && let Some(live) = &mut self.live
                {
                    live.settings.permission_mode = Some(pending.value.clone());
                    live.unconfirmed
                        .retain(|name| *name != navak_ipc::SettingName::PermissionMode);
                }
                self.notes[index] = match applied {
                    Some(SettingApplied::Now) | None => None,
                    Some(SettingApplied::NextStart) if pending.field == Field::Mcp => {
                        Some(Note::OnWake)
                    }
                    Some(SettingApplied::NextStart) => Some(Note::NextStart),
                    Some(SettingApplied::Unknown) => Some(Note::Unknown),
                    Some(SettingApplied::Unsupported) => {
                        self.refused.push((pending.field, pending.value.clone()));
                        Some(Note::Unsupported)
                    }
                };
                if pending.field == Field::Mode {
                    // The engine may have let the agent go on unguarded.
                    mode_changed = true;
                }
                if self.session.as_ref() == Some(&session.id) {
                    // A model change can move the agent out of a mode the
                    // new model does not take.
                    let mode_was = self.mode().to_owned();
                    self.take_row(&session);
                    if pending.field != Field::Mode && self.mode() != mode_was {
                        self.notes[Switch::Mode.index()] =
                            Some(Note::ModeChanged(self.mode().to_owned()));
                    }
                }
            }
            Ok(SwitchReply::Moved(session))
                if moving && self.session.as_ref() == Some(&session.id) =>
            {
                self.live = None;
                self.take_row(&session);
            }
            Err(ActionError::Busy) if moving => self.notes[index] = Some(Note::ProviderLive),
            Ok(_) => {}
            Err(error) => self.notes[index] = Some(Note::Failed(error)),
        }
        self.refresh_menu();
        if mode_changed {
            self.read_runtime()
        } else {
            None
        }
    }

    /// Opens the menu of `switch` (closing any other). Returns a read of the
    /// models when the model menu opens the first time.
    pub fn open(&mut self, switch: Switch) -> Option<SwitchRequest> {
        self.session.as_ref()?;
        self.close();
        if switch == Switch::Agent && self.label(Switch::Agent).locked {
            return None;
        }
        if !self.shown().contains(&switch) {
            return None;
        }
        let ask = if switch == Switch::Model {
            self.ask_models()
        } else {
            None
        };
        let mut menu = self.build(switch);
        menu.selected = menu
            .rows
            .iter()
            .position(|row| row.current && row.pickable())
            .or_else(|| menu.rows.iter().position(Row::pickable));
        self.menu = Some(menu);
        ask
    }

    /// Opens the model menu at the effort level.
    pub fn open_effort(&mut self) -> Option<SwitchRequest> {
        let ask = self.open(Switch::Model);
        if let Some(menu) = &mut self.menu {
            menu.at_effort = true;
            if let Some(index) = effort_row(&menu.rows) {
                menu.selected = Some(index);
            } else if menu.status == MenuStatus::Loading {
                menu.selected = None;
            }
        }
        ask
    }

    /// Closes the open menu.
    pub fn close(&mut self) {
        self.menu = None;
        if self.browsing.take().is_some() {
            self.models = Models::NotAsked;
        }
    }

    /// Moves the highlight to the next (`true`) or previous choosable row.
    pub fn step(&mut self, forward: bool) {
        if let Some(menu) = &mut self.menu {
            menu.step(forward);
        }
    }

    /// Highlights `row` (a pointer over it).
    pub fn select_row(&mut self, row: usize) {
        if let Some(menu) = &mut self.menu
            && menu.rows.get(row).is_some_and(Row::pickable)
        {
            if menu.selected != Some(row) {
                menu.armed = None;
            }
            menu.selected = Some(row);
        }
    }

    /// Focus left the open menu: a dangerous row armed before takes two
    /// fresh presses once focus is back.
    pub fn focus_left(&mut self) {
        if let Some(menu) = &mut self.menu {
            menu.armed = None;
        }
    }

    /// Chooses the highlighted row. Returns the change to send; the menu
    /// closes once a change goes. The current value changes nothing; a
    /// dangerous row is only armed by its first press; nothing goes while
    /// another change is on its way.
    pub fn pick(&mut self) -> Option<SwitchRequest> {
        self.pick_from(false)
    }

    /// [`Self::pick`] from a key; `held` says the key is a repeat of one
    /// still down.
    pub fn pick_from(&mut self, held: bool) -> Option<SwitchRequest> {
        self.pick_at(held, Instant::now())
    }

    /// [`Self::pick_from`] at `now`: a dangerous row armed longer than
    /// [`ARM_TIMEOUT`] ago is armed again, not confirmed.
    pub fn pick_at(&mut self, held: bool, now: Instant) -> Option<SwitchRequest> {
        let open = self.menu.as_ref()?;
        let index = open.selected?;
        let row = open.rows.get(index)?.clone();
        if !row.pickable() {
            return None;
        }
        if let RowKind::Provider { id, .. } = &row.kind {
            let target = (id != &self.current_account()).then(|| id.clone());
            if self.browsing == target && !matches!(self.models, Models::Failed) {
                return None;
            }
            self.browsing = target;
            self.models = Models::NotAsked;
            let request = self.ask_models();
            self.refresh_menu();
            return request;
        }
        if row.current {
            self.close();
            return None;
        }
        let target = self
            .browsing
            .clone()
            .filter(|_| matches!(row.kind, RowKind::Model { .. }));
        if target
            .as_ref()
            .is_some_and(|id| self.move_blocked(id).is_some())
        {
            self.refresh_menu();
            return None;
        }
        let dangerous =
            target.is_some() || matches!(&row.kind, RowKind::Mode(mode) if self.dangerous(mode));
        let menu = self.menu.as_mut()?;
        if dangerous {
            let confirms = menu.armed.is_some_and(|(armed, at)| {
                armed == index && now.saturating_duration_since(at) < ARM_TIMEOUT
            });
            if !confirms {
                menu.armed = Some((index, now));
                return None;
            }
            if held {
                return None;
            }
        }
        let (field, value) = match row.kind {
            RowKind::Model { value, .. } => (Field::Model, value),
            RowKind::Effort(level) => (Field::Effort, level),
            RowKind::Mode(mode) => (Field::Mode, mode),
            RowKind::Profile { name, .. } => (Field::Mcp, name),
            RowKind::Provider { .. } | RowKind::Agent(_) | RowKind::Heading(_) => return None,
        };
        if self.pending.is_some() {
            self.notes[field.switch().index()] = Some(Note::Failed(ActionError::Busy));
            return None;
        }
        self.moving = target.is_some();
        let op = match target {
            Some(provider) => SwitchOp::Move {
                provider,
                model: value.clone(),
            },
            None => SwitchOp::Configure(field.settings(value.clone())),
        };
        let request = self.ask(op)?;
        self.notes[field.switch().index()] = None;
        self.pending = Some(Pending {
            request: request.request,
            field,
            value,
        });
        self.close();
        Some(request)
    }

    /// The permission mode the engine reports.
    pub fn mode(&self) -> &str {
        self.stored
            .permission_mode
            .as_deref()
            .unwrap_or_else(|| self.default_mode_of(self.agent()))
    }

    /// The engine's modes of `agent` (protocol 1.15), strictest first;
    /// `None` from an older engine.
    pub fn mode_infos(&self, agent: AgentKind) -> Option<&[ModeInfo]> {
        self.mode_lists
            .iter()
            .find(|list| list.agent == agent && !list.modes.is_empty())
            .map(|list| list.modes.as_slice())
    }

    /// What the engine says a mode of the session's agent does, when it
    /// lists the mode.
    pub fn mode_info(&self, mode: &str) -> Option<&ModeInfo> {
        self.mode_infos(self.agent())?
            .iter()
            .find(|info| info.name == mode)
    }

    /// The names of the modes of `agent`, strictest first: the engine's,
    /// else the ones built in.
    fn mode_names(&self, agent: AgentKind) -> Vec<&str> {
        match self.mode_infos(agent) {
            Some(infos) => infos.iter().map(|info| info.name.as_str()).collect(),
            None => modes(agent).to_vec(),
        }
    }

    /// The mode a session of `agent` runs in when none was chosen.
    fn default_mode_of(&self, agent: AgentKind) -> &str {
        self.mode_infos(agent)
            .and_then(|infos| infos.iter().find(|info| info.default))
            .map_or_else(|| default_mode(agent), |info| info.name.as_str())
    }

    /// Whether `mode` of the session's agent lets it do anything without
    /// asking, so it takes a second press and marks the header: by its
    /// danger in the engine's list (one this build does not know counts as
    /// dangerous), else the built-in dangerous mode of the agent.
    pub fn dangerous(&self, mode: &str) -> bool {
        let agent = self.agent();
        match self.mode_infos(agent) {
            Some(infos) => infos.iter().any(|info| {
                info.name == mode
                    && matches!(info.danger, ModeDanger::Dangerous | ModeDanger::Unknown)
            }),
            None => mode == dangerous_mode(agent),
        }
    }

    /// The session's agent; Claude Code until the list or the row says.
    pub fn agent(&self) -> AgentKind {
        self.agent.unwrap_or(AgentKind::Claude)
    }

    /// The switches the session shows, left to right.
    pub fn shown(&self) -> &'static [Switch] {
        Switch::shown_for(self.agent())
    }

    /// A session of any agent in a dangerous mode ([`Self::dangerous`]):
    /// Codex's `full-access`, Claude Code's `bypassPermissions`, stored or
    /// possibly in force in the live process.
    pub fn full_access(&self) -> bool {
        if !self.loaded {
            return false;
        }
        let (shown, _) = self.effective_mode();
        self.dangerous(self.mode()) || self.dangerous(&shown)
    }

    /// A Codex session whose settings are not read yet, or could not be
    /// read: it may run in full access, so the header says the mode is
    /// unknown rather than showing nothing.
    pub fn access_unknown(&self) -> bool {
        self.session.is_some() && self.agent() == AgentKind::Codex && !self.loaded
    }

    /// What the feed shows about the agent.
    pub fn notes(&self) -> crate::new_session::AgentNotes {
        let sandbox_not_ready = self.sandbox_not_ready();
        crate::new_session::AgentNotes {
            full_access: self.full_access(),
            access_unknown: self.access_unknown(),
            sandbox_not_ready,
            responses_sandbox_not_ready: sandbox_not_ready
                && self.provider.as_ref().is_some_and(|id| id.is_custom()),
        }
    }

    /// A Codex session failed because Codex's Windows sandbox is not set
    /// up: the feed says how to set it up.
    /// By the row's `failure` code (protocol 1.15); an older engine gives
    /// none, and then by the words of `last_error`.
    pub fn sandbox_not_ready(&self) -> bool {
        let said = match self.failure {
            Some(code) => code == FailureCode::CodexSandboxNotReady,
            None => self.last_error.as_deref().is_some_and(is_sandbox_not_ready),
        };
        self.agent() == AgentKind::Codex && self.state == Some(SessionState::Failed) && said
    }

    /// The permission mode shown as in force, and how it differs from the
    /// stored one: the live process's when the engine says, else the
    /// stored one. Unconfirmed, the looser of the two that may be in force.
    fn effective_mode(&self) -> (String, Option<ModeGap>) {
        let stored = self.mode().to_owned();
        let Some(live) = &self.live else {
            return (stored, None);
        };
        let agent = self.agent();
        let running = live
            .settings
            .permission_mode
            .clone()
            .unwrap_or_else(|| self.default_mode_of(agent).to_owned());
        let unsure = live
            .unconfirmed
            .contains(&navak_ipc::SettingName::PermissionMode);
        let shown = if unsure {
            looser(&self.mode_names(agent), running, &stored)
        } else {
            running
        };
        let gap = (unsure || shown != stored).then_some(ModeGap { stored, unsure });
        (shown, gap)
    }

    /// What `switch` shows.
    pub fn label(&self, switch: Switch) -> Label {
        let pending = self
            .pending
            .as_ref()
            .is_some_and(|p| p.field.switch() == switch);
        let mut note = self.notes[switch.index()].clone();
        let mut mode_gap = None;
        let (value, effort, locked) = match switch {
            Switch::Agent => (
                LabelValue::Agent(self.agent.unwrap_or(AgentKind::Claude)),
                None,
                self.started || !self.loaded,
            ),
            Switch::Model => (
                LabelValue::Model(self.model_name()),
                self.stored.effort.clone(),
                false,
            ),
            Switch::Mode => {
                let (shown, gap) = self.effective_mode();
                if gap.is_some() {
                    // The gap says it with both modes named.
                    note = note.filter(|note| !note.waits_for_start());
                }
                mode_gap = gap;
                (LabelValue::Mode(shown), None, false)
            }
            Switch::Mcp => (
                LabelValue::Profile(
                    self.stored
                        .mcp_profile
                        .clone()
                        .or_else(|| self.default_profile.clone()),
                ),
                None,
                false,
            ),
        };
        Label {
            value,
            effort,
            pending,
            note,
            locked,
            mode_gap,
            unguarded: switch == Switch::Mode && self.outbox_unguarded,
        }
    }

    /// The display name of the stored model, when the list knows it.
    fn model_name(&self) -> Option<String> {
        let value = self.stored.model.as_ref()?;
        let name = self
            .model_list()
            .filter(|_| self.browsing.is_none())
            .and_then(|list| list.iter().find(|m| &m.value == value))
            .and_then(|m| m.display_name.clone());
        Some(name.unwrap_or_else(|| value.clone()))
    }

    fn model_list(&self) -> Option<&[ModelInfo]> {
        match &self.models {
            Models::Ready(list) => Some(&list.models),
            _ => None,
        }
    }

    fn set_profiles(&mut self, profiles: McpProfiles) {
        self.default_profile = Some(profiles.default_profile);
        self.profiles = profiles
            .profiles
            .into_iter()
            .map(|profile| (profile.name, profile.servers.len()))
            .collect();
    }

    /// Whether the engine runs sessions of `agent`: it lists the agents it
    /// knows (`agents.list`). Their capabilities say what more it can do
    /// with a session (pictures, steering), not whether it runs one: the
    /// engine runs Codex sessions while those are still all off. An engine
    /// that listed nothing is not taken to run none.
    fn runnable(&self, agent: AgentKind) -> bool {
        self.agents.is_empty() || self.agents.iter().any(|info| info.agent == agent)
    }

    fn blocked(&self, field: Field, value: &str) -> Option<Blocked> {
        if let Some(agent) = self.agent
            && !self.runnable(agent)
        {
            return Some(Blocked::AgentCannot);
        }
        self.refused
            .iter()
            .any(|(f, v)| *f == field && v == value)
            .then_some(Blocked::Refused)
    }

    fn build(&self, switch: Switch) -> Menu {
        let mut status = MenuStatus::Ready;
        let mut cost_warning = false;
        let rows = match switch {
            Switch::Agent => {
                let mut kinds: Vec<AgentKind> = self.agents.iter().map(|info| info.agent).collect();
                if kinds.is_empty() {
                    kinds = vec![AgentKind::Claude, AgentKind::Codex];
                }
                let current = self.agent.unwrap_or(AgentKind::Claude);
                kinds
                    .into_iter()
                    .map(|kind| Row {
                        kind: RowKind::Agent(kind),
                        current: kind == current,
                        blocked: if self.started {
                            Some(Blocked::AgentLocked)
                        } else if kind == current {
                            None
                        } else if !self.runnable(kind) {
                            Some(Blocked::AgentNotRunnable)
                        } else {
                            Some(Blocked::AgentChangeUnsupported)
                        },
                    })
                    .collect()
            }
            Switch::Model => {
                cost_warning = self.started;
                let mut rows = self.account_rows();
                rows.extend(match &self.models {
                    Models::NotAsked | Models::Loading(_) => {
                        status = MenuStatus::Loading;
                        Vec::new()
                    }
                    Models::Failed => {
                        status = MenuStatus::Failed;
                        Vec::new()
                    }
                    Models::Ready(list) => self.model_rows(&list.models),
                });
                rows
            }
            Switch::Mode => self
                .mode_names(self.agent())
                .into_iter()
                .map(|mode| Row {
                    kind: RowKind::Mode(mode.to_owned()),
                    current: mode == self.mode(),
                    blocked: self.blocked(Field::Mode, mode),
                })
                .collect(),
            Switch::Mcp => {
                let current = self
                    .stored
                    .mcp_profile
                    .as_ref()
                    .or(self.default_profile.as_ref());
                if self.profiles.is_empty() {
                    status = if self.loaded {
                        MenuStatus::Failed
                    } else {
                        MenuStatus::Loading
                    };
                }
                self.profiles
                    .iter()
                    .map(|(name, servers)| Row {
                        kind: RowKind::Profile {
                            name: name.clone(),
                            servers: *servers,
                        },
                        current: Some(name) == current,
                        blocked: self.blocked(Field::Mcp, name),
                    })
                    .collect()
            }
        };
        Menu {
            switch,
            rows,
            selected: None,
            armed: None,
            status,
            cost_warning,
            at_effort: false,
        }
    }

    fn model_rows(&self, models: &[ModelInfo]) -> Vec<Row> {
        let stored = self.stored.model.as_deref();
        // No model chosen: the agent's own default, which the list may name.
        let is_current = |value: &str| {
            self.browsing.is_none() && stored.map_or(value == "default", |s| s == value)
        };
        let mut rows = vec![Row {
            kind: RowKind::Heading(Heading::Models),
            current: false,
            blocked: None,
        }];
        rows.extend(models.iter().map(|model| {
            Row {
                kind: RowKind::Model {
                    value: model.value.clone(),
                    name: model
                        .display_name
                        .clone()
                        .unwrap_or_else(|| model.value.clone()),
                },
                current: is_current(&model.value),
                blocked: match &self.browsing {
                    Some(id) => self.move_blocked(id),
                    None => self.blocked(Field::Model, &model.value),
                },
            }
        }));
        let levels = models
            .iter()
            .find(|model| is_current(&model.value))
            .map(|model| model.effort_levels.clone())
            .unwrap_or_default();
        if !levels.is_empty() {
            rows.push(Row {
                kind: RowKind::Heading(Heading::Effort),
                current: false,
                blocked: None,
            });
            rows.extend(levels.into_iter().map(|level| Row {
                current: self.stored.effort.as_deref() == Some(level.as_str()),
                blocked: self.blocked(Field::Effort, &level),
                kind: RowKind::Effort(level),
            }));
        }
        rows
    }

    fn account_rows(&self) -> Vec<Row> {
        let current = self.current_account();
        let Some(catalog) = &self.providers else {
            return Vec::new();
        };
        let mut choices: Vec<Row> = catalog
            .iter()
            .filter(|p| {
                p.runtime == self.agent()
                    && (p.id.builtin_agent().is_some()
                        || p.compat.is_some_and(|compat| compat.runtime() == p.runtime))
            })
            .map(|p| Row {
                kind: RowKind::Provider {
                    id: p.id.clone(),
                    name: p.name.clone(),
                },
                current: p.id == current,
                blocked: if p.id == current {
                    None
                } else {
                    self.move_blocked(&p.id)
                },
            })
            .collect();
        if !choices.iter().any(|p| !p.current) {
            return Vec::new();
        }
        choices.insert(
            0,
            Row {
                kind: RowKind::Heading(Heading::Providers),
                current: false,
                blocked: None,
            },
        );
        choices
    }

    /// Rebuilds the open menu after its data changed, keeping the
    /// highlighted row when it is still there.
    fn refresh_menu(&mut self) {
        let Some(open) = &self.menu else {
            return;
        };
        if open.switch == Switch::Agent && self.started {
            self.menu = None;
            return;
        }
        let kept = open.selected.and_then(|i| open.rows.get(i)).cloned();
        let armed = open.armed;
        let at_effort = open.at_effort;
        let mut menu = self.build(open.switch);
        menu.at_effort = at_effort;
        // Rows that arrive for a menu opened at the effort start there.
        let effort = (at_effort && kept.is_none())
            .then(|| effort_row(&menu.rows))
            .flatten();
        let kept = kept
            .and_then(|kept| menu.rows.iter().position(|row| row.kind == kept.kind))
            .filter(|&i| menu.rows[i].pickable());
        menu.selected = effort
            .or(kept)
            .or_else(|| {
                menu.rows
                    .iter()
                    .position(|row| row.current && row.pickable())
            })
            .or_else(|| menu.rows.iter().position(Row::pickable));
        menu.armed = armed.filter(|&(a, _)| Some(a) == menu.selected);
        self.menu = Some(menu);
    }
}

/// The looser of two permission modes, by `order` (strictest first); a mode
/// not in it counts as the loosest, so it is never hidden behind a known
/// one.
fn looser(order: &[&str], a: String, b: &str) -> String {
    let rank = |mode: &str| order.iter().position(|m| *m == mode).unwrap_or(order.len());
    if rank(b) > rank(&a) { b.to_owned() } else { a }
}

/// The current effort level's row, else the first choosable level.
fn effort_row(rows: &[Row]) -> Option<usize> {
    let level = |row: &Row| matches!(row.kind, RowKind::Effort(_)) && row.pickable();
    rows.iter()
        .position(|row| level(row) && row.current)
        .or_else(|| rows.iter().position(level))
}

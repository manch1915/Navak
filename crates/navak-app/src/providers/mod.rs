//! The model providers as the settings screen shows them (protocol 1.33,
//! `providers.*`), without GPUI: the list with each provider's state, the
//! default for new sessions, a check of one provider, and the form that adds
//! or changes a custom provider, with its checks of the input.
//!
//! The form's text lives in the window's fields; the model takes a
//! [`Draft`] when the user saves or checks, and never keeps the key: it goes
//! into the request and nowhere else. A [`Draft`]'s `Debug` hides the key.
//!
//! A new account selects its wire API. Editing an existing account keeps its runtime.

pub mod sign_in;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod view;

use std::collections::HashMap;
use std::fmt;

use navak_core::model::AgentKind;
use navak_core::provider::{
    AuthHeader, CheckOutcome, Compat, ModelSource, ProviderId, ProviderKind, ProviderModel,
    ProviderOptions, ProviderProblem, ProviderSpec, ProviderStatus,
};
use navak_ipc::protocol::mcp::SecretValue;
use navak_ipc::protocol::providers::{
    AddressRefusal, MAX_PROVIDER_MODELS, MAX_PROVIDER_NAME_CHARS, refuse_secret_in_address,
};
use navak_ipc::{
    AgentInfo, ClientError, ErrorCode, ProviderCheck, ProviderDeletion, ProviderInfo, ProviderList,
    ProviderTarget, SaveProvider,
};

use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

/// Requests of the providers are numbered from here: at the top of the tool
/// rules' range, which never counts this far, below the terminal panel's.
pub const PROVIDERS_REQUESTS: u64 = crate::engine::TERMINAL_REQUESTS - (1 << 44);

/// Longest refusal of the engine the form keeps, in characters.
const REFUSAL_CHARS: usize = 300;

/// Why a `providers.*` call was refused, in terms the screen tells apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderRefusal {
    /// The engine is older than 1.33: it has no providers.
    Unsupported,
    /// The provider changed elsewhere since the form opened (`conflict`).
    Changed,
    /// No such provider (`not_found`): deleted elsewhere.
    Gone,
    /// The engine refused the request (`bad_request`), in its own words.
    Refused(String),
    /// The call failed.
    Failed(ActionError),
}

/// A refusal of a `providers.*` call the screen tells apart, or `None`.
pub(crate) fn refusal(error: &ClientError) -> Option<ProviderRefusal> {
    match error {
        ClientError::UnsupportedVersion { .. } => Some(ProviderRefusal::Unsupported),
        ClientError::Rpc(refused) => match refused.code {
            ErrorCode::UnknownMethod => Some(ProviderRefusal::Unsupported),
            ErrorCode::Conflict => Some(ProviderRefusal::Changed),
            ErrorCode::NotFound => Some(ProviderRefusal::Gone),
            ErrorCode::BadRequest => Some(ProviderRefusal::Refused(
                crate::outbox::visible(&refused.message)
                    .chars()
                    .take(REFUSAL_CHARS)
                    .collect(),
            )),
            _ => None,
        },
        _ => None,
    }
}

/// How a provider's state reads: the colour of its mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Works.
    Good,
    /// Needs the user (sign in, install, wait for the limit).
    Attention,
    /// Fails.
    Bad,
    /// Not known yet.
    Quiet,
}

/// The tone of a provider state.
pub fn tone(status: ProviderStatus) -> Tone {
    match status {
        ProviderStatus::Connected => Tone::Good,
        ProviderStatus::SignedOut | ProviderStatus::LimitReached => Tone::Attention,
        ProviderStatus::Unavailable => Tone::Bad,
        // An agent that is not installed is simply not connected: nothing is wrong.
        ProviderStatus::NotInstalled | ProviderStatus::Unknown => Tone::Quiet,
    }
}

/// The tone of a check's outcome.
pub fn check_tone(outcome: CheckOutcome) -> Tone {
    match outcome {
        CheckOutcome::Ok => Tone::Good,
        CheckOutcome::RateLimited | CheckOutcome::InsufficientFunds => Tone::Attention,
        _ => Tone::Bad,
    }
}

/// What the list knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Load {
    /// Not read yet.
    Idle,
    /// Being read; the last list stays on screen meanwhile.
    Loading,
    /// Read.
    Loaded,
    /// The engine is older than 1.33.
    Unsupported,
    /// The last read failed.
    Failed(ActionError),
}

/// A check of one provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    /// Under way.
    Running,
    /// The provider answered (or did not) so.
    Done(ProviderCheck),
    /// The engine refused the check.
    Refused(ProviderRefusal),
    /// The call failed.
    Failed(ActionError),
}

/// A field of the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    /// Name to show.
    Name,
    /// The API address.
    Url,
    /// The key.
    Key,
    /// The models, one per line or comma separated; the first is the default.
    Models,
}

impl Field {
    /// The fields in the order of the form.
    pub const ALL: [Self; 4] = [Self::Name, Self::Url, Self::Key, Self::Models];

    /// The next field, round.
    pub fn next(self) -> Self {
        match self {
            Self::Name => Self::Url,
            Self::Url => Self::Key,
            Self::Key => Self::Models,
            Self::Models => Self::Name,
        }
    }

    /// The previous field, round.
    pub fn previous(self) -> Self {
        match self {
            Self::Name => Self::Models,
            Self::Url => Self::Name,
            Self::Key => Self::Url,
            Self::Models => Self::Key,
        }
    }
}

/// What is wrong with a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The name is empty.
    NameEmpty,
    /// The name is longer than [`MAX_PROVIDER_NAME_CHARS`].
    NameTooLong,
    /// The address is empty.
    UrlEmpty,
    /// The address is neither `https://` nor `http://`.
    UrlScheme,
    /// A plain `http://` address to another computer: the engine runs a
    /// provider over plain http only on this one.
    UrlInsecure,
    /// The address carries a key (user info, a query or a fragment).
    UrlSecret(AddressRefusal),
    /// A new provider needs a key.
    KeyRequired,
    /// No model.
    ModelsEmpty,
    /// More than [`MAX_PROVIDER_MODELS`] models.
    ModelsTooMany,
}

impl Problem {
    /// The field the problem is in.
    pub fn field(self) -> Field {
        match self {
            Self::NameEmpty | Self::NameTooLong => Field::Name,
            Self::UrlEmpty | Self::UrlScheme | Self::UrlInsecure | Self::UrlSecret(_) => Field::Url,
            Self::KeyRequired => Field::Key,
            Self::ModelsEmpty | Self::ModelsTooMany => Field::Models,
        }
    }
}

/// The form's text when the user saves or checks. `Debug` hides the key.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Draft {
    /// Name to show.
    pub name: String,
    /// The API address.
    pub url: String,
    /// The key as typed; empty keeps the stored one.
    pub key: String,
    /// The models as typed.
    pub models: String,
}

impl fmt::Debug for Draft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Draft")
            .field("name", &self.name)
            .field("url", &navak_core::provider::UrlForDebug(&self.url))
            .field(
                "key",
                &if self.key.is_empty() {
                    ""
                } else {
                    "<redacted>"
                },
            )
            .field("models", &self.models)
            .finish()
    }
}

/// The models typed in a field: split at commas, semicolons and line ends,
/// trimmed, repeats dropped, in the order typed.
pub fn parse_models(text: &str) -> Vec<String> {
    let mut models: Vec<String> = Vec::new();
    for model in text.split([',', ';', '\n', '\r']).map(str::trim) {
        if !model.is_empty() && !models.iter().any(|seen| seen == model) {
            models.push(model.to_owned());
        }
    }
    models
}

/// The provider a form changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editing {
    /// Its description as stored, for the settings the form does not show.
    pub spec: Box<ProviderSpec>,
    /// Whether a key is stored.
    pub has_key: bool,
}

/// The form that adds or changes a custom provider.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Form {
    /// The API selected for a new account, when changed from the default.
    selected_api: Option<Compat>,
    /// The provider changed; `None` adds one.
    pub editing: Option<Editing>,
    /// What is wrong with the input, after a save or a check was asked for.
    pub problems: Vec<Problem>,
    /// The save under way.
    pub saving: Option<RequestId>,
    /// The check under way and the last check of the draft.
    pub check: Option<(Option<RequestId>, Check)>,
    /// The engine refused the last save.
    pub refusal: Option<ProviderRefusal>,
}

impl Form {
    /// The API the form saves or checks. Editing preserves the stored API.
    pub fn compat(&self) -> Compat {
        self.editing
            .as_ref()
            .map(|editing| editing.spec.compat)
            .or(self.selected_api)
            .unwrap_or(Compat::Anthropic)
    }

    /// The text the fields start with: the stored provider's, never a key.
    pub fn initial(&self) -> Draft {
        let Some(editing) = &self.editing else {
            return Draft::default();
        };
        let spec = &editing.spec;
        let mut models: Vec<&str> = vec![spec.main_model.as_str()];
        models.extend(
            spec.models
                .iter()
                .map(|model| model.id.as_str())
                .filter(|id| *id != spec.main_model),
        );
        Draft {
            name: spec.name.clone(),
            url: spec.base_url.clone(),
            key: String::new(),
            models: models.join(", "),
        }
    }

    /// The first problem of `field`.
    pub fn problem(&self, field: Field) -> Option<Problem> {
        self.problems
            .iter()
            .copied()
            .find(|problem| problem.field() == field)
    }

    /// Checks `draft` and makes the request that saves it.
    ///
    /// # Errors
    /// Every problem found, in the order of the fields.
    pub fn request(&self, draft: &Draft) -> Result<SaveProvider, Vec<Problem>> {
        let mut problems = Vec::new();
        let name = draft.name.trim();
        if name.is_empty() {
            problems.push(Problem::NameEmpty);
        } else if name.chars().count() > MAX_PROVIDER_NAME_CHARS {
            problems.push(Problem::NameTooLong);
        }
        let url = draft.url.trim();
        if url.is_empty() {
            problems.push(Problem::UrlEmpty);
        } else if let Err(refusal) = refuse_secret_in_address(url) {
            problems.push(Problem::UrlSecret(refusal));
        } else {
            let lower = url.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("http://") {
                if !is_this_computer(rest) {
                    problems.push(Problem::UrlInsecure);
                }
            } else if !lower.starts_with("https://") {
                problems.push(Problem::UrlScheme);
            }
        }
        let key = draft.key.trim();
        let has_key = self.editing.as_ref().is_some_and(|editing| editing.has_key);
        if key.is_empty() && !has_key {
            problems.push(Problem::KeyRequired);
        }
        let models = parse_models(&draft.models);
        if models.is_empty() {
            problems.push(Problem::ModelsEmpty);
        } else if models.len() > MAX_PROVIDER_MODELS {
            problems.push(Problem::ModelsTooMany);
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        let spec = self.editing.as_ref().map(|editing| &editing.spec);
        let known = |id: &str| {
            spec.and_then(|spec| spec.models.iter().find(|model| model.id == id))
                .cloned()
        };
        let main_model = models.first().cloned().unwrap_or_default();
        let keep = |model: &Option<String>| {
            model
                .as_ref()
                .filter(|model| models.iter().any(|id| id == *model))
                .cloned()
        };
        Ok(SaveProvider {
            id: spec.map(|spec| spec.id.clone()),
            expected_revision: spec.map(|spec| spec.revision),
            name: name.to_owned(),
            compat: self.compat(),
            base_url: url.to_owned(),
            auth: spec.map_or(AuthHeader::Bearer, |spec| spec.auth),
            fast_model: spec.and_then(|spec| keep(&spec.fast_model)),
            subagent_model: spec.and_then(|spec| keep(&spec.subagent_model)),
            models: models
                .iter()
                .map(|id| {
                    known(id).unwrap_or_else(|| ProviderModel {
                        id: id.clone(),
                        display_name: None,
                        context_window: None,
                        effort_levels: Vec::new(),
                        images: None,
                        source: ModelSource::Manual,
                    })
                })
                .collect(),
            main_model,
            models_url: spec.and_then(|spec| spec.models_url.clone()),
            options: spec.map_or(ProviderOptions::default(), |spec| spec.options),
            reviewer: spec.is_some_and(|spec| spec.reviewer),
            key: (!key.is_empty()).then(|| SecretValue::new(key)),
        })
    }
}

/// A deletion waiting for the user's word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deleting {
    /// The provider.
    pub id: ProviderId,
    /// What uses it, once the engine counted.
    pub counts: Option<ProviderDeletion>,
    /// The call under way.
    pub request: Option<RequestId>,
    /// The engine refused or the call failed.
    pub failed: Option<ProviderRefusal>,
}

/// Something the keyboard reaches, in drawing order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opt {
    /// Reads the list again (after a failed read).
    Retry,
    /// Checks a provider.
    Check(ProviderId),
    /// Opens the agent CLI's own sign-in in a console (a built-in provider).
    SignIn(AgentKind),
    /// Makes a provider the default for new sessions.
    MakeDefault(ProviderId),
    /// Opens the form on a custom provider.
    Edit(ProviderId),
    /// Asks to delete a custom provider.
    Delete(ProviderId),
    /// Deletes it.
    ConfirmDelete(ProviderId),
    /// Keeps it.
    KeepIt(ProviderId),
    /// Looks up an added agent (ACP) again: reads `agents.list`.
    CheckAgent(AgentKind),
    /// Asks to remove an added agent (the owner only).
    RemoveAgent(AgentKind),
    /// Removes it.
    ConfirmRemoveAgent(AgentKind),
    /// Keeps it.
    KeepAgent(AgentKind),
    /// Opens an empty form.
    Add,
    /// A field of the form.
    Field(Field),
    /// Selects the wire API of a new account.
    Api(Compat),
    /// Saves the form.
    Save,
    /// Checks the draft.
    CheckDraft,
    /// Closes the form.
    Cancel,
}

/// What the window does after a user's action.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// Nothing more.
    None,
    /// A call for the engine.
    Call(PanelRequest),
    /// The form opened: fill the fields with the draft and focus the first.
    FormOpened(Draft),
    /// Put the keyboard in a field.
    Focus(Field),
    /// The form closed: empty the fields.
    FormClosed,
    /// Open the agent CLI's own sign-in in a console; report how it went with
    /// [`ProvidersBoard::sign_in_opened`].
    SignIn(AgentKind),
}

/// How the last sign-in console went, for the note under its provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInNote {
    /// The console opened: the user finishes there, then checks.
    Opened(AgentKind),
    /// It did not open: the user runs the command himself.
    Failed(AgentKind),
    /// A test run opens no console.
    Skipped(AgentKind),
}

impl SignInNote {
    /// The agent the note is about.
    pub fn agent(self) -> AgentKind {
        match self {
            Self::Opened(agent) | Self::Failed(agent) | Self::Skipped(agent) => agent,
        }
    }
}

/// A removal of an added agent waiting for the owner's word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removing {
    /// The agent.
    pub agent: AgentKind,
    /// The call under way.
    pub request: Option<RequestId>,
    /// The engine refused or the call failed.
    pub failed: Option<ProviderRefusal>,
}

/// What an added agent's row says of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    /// Its program is there and it may start.
    Ready,
    /// Its program was not found at the last look.
    NotFound,
    /// It was kept without the owner's word to run unchecked: it never starts.
    NotAllowed,
    /// The engine did not say (older than protocol 1.15).
    Unknown,
}

/// The state of an added agent, from the engine's last look (`agents.list`).
pub fn agent_state(info: &AgentInfo) -> AgentState {
    if info.unguarded == Some(false) {
        return AgentState::NotAllowed;
    }
    match info.cli_found {
        Some(true) => AgentState::Ready,
        Some(false) => AgentState::NotFound,
        None => AgentState::Unknown,
    }
}

/// What an answer of the engine leads to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Answered {
    /// Calls to make now.
    pub calls: Vec<PanelRequest>,
    /// The form closed (saved): the window empties its fields.
    pub form_closed: bool,
}

/// The providers screen. See the module documentation.
#[derive(Clone, Debug)]
pub struct ProvidersBoard {
    load: Load,
    reading: Option<RequestId>,
    read_again: bool,
    providers: Vec<ProviderInfo>,
    default: Option<ProviderId>,
    checks: HashMap<ProviderId, (Option<RequestId>, Check)>,
    defaulting: Option<(RequestId, ProviderId)>,
    deleting: Option<Deleting>,
    form: Option<Form>,
    /// Saves still under way after their form closed: their answers read
    /// the list again, whatever they say.
    closed_saves: Vec<RequestId>,
    /// The engine refused a change of the list (the default).
    notice: Option<ProviderRefusal>,
    /// The agents the user added (ACP), from `agents.list`.
    agents: Vec<AgentInfo>,
    /// The read of `agents.list` under way.
    agents_reading: Option<RequestId>,
    /// The added agent whose check is that read.
    agent_checking: Option<AgentKind>,
    /// The removal of an added agent waiting for the owner's word.
    removing: Option<Removing>,
    /// How the last sign-in console went.
    sign_in: Option<SignInNote>,
    next_request: u64,
}

impl Default for ProvidersBoard {
    fn default() -> Self {
        Self::new()
    }
}

impl ProvidersBoard {
    /// Nothing read.
    pub fn new() -> Self {
        Self {
            load: Load::Idle,
            reading: None,
            read_again: false,
            providers: Vec::new(),
            default: None,
            checks: HashMap::new(),
            defaulting: None,
            deleting: None,
            form: None,
            closed_saves: Vec::new(),
            notice: None,
            agents: Vec::new(),
            agents_reading: None,
            agent_checking: None,
            removing: None,
            sign_in: None,
            next_request: 0,
        }
    }

    /// The agents the user added (ACP), in the order added.
    pub fn agents(&self) -> &[AgentInfo] {
        &self.agents
    }

    /// Whether the check of added agent `agent` is under way.
    pub fn agent_checking(&self, agent: AgentKind) -> bool {
        self.agent_checking == Some(agent) && self.agents_reading.is_some()
    }

    /// The removal waiting for the owner's word.
    pub fn removing(&self) -> Option<&Removing> {
        self.removing.as_ref()
    }

    /// How the last sign-in console went.
    pub fn sign_in_note(&self) -> Option<SignInNote> {
        self.sign_in
    }

    /// Whether the user may remove added agent `info`: only the owner, to whom alone
    /// the engine shows the command that starts it.
    pub fn may_remove(info: &AgentInfo) -> bool {
        info.command.is_some()
    }

    /// The agent CLI whose own sign-in `info` offers: a built-in provider whose CLI is
    /// on this computer.
    pub fn sign_in_agent(info: &ProviderInfo) -> Option<AgentKind> {
        let agent = info.id.builtin_agent()?;
        (info.kind == ProviderKind::Builtin
            && info.state.status != ProviderStatus::NotInstalled
            && sign_in::login_command(agent).is_some())
        .then_some(agent)
    }

    /// The window tried to open the sign-in console of `agent`.
    pub fn sign_in_opened(&mut self, agent: AgentKind, outcome: Result<(), sign_in::SignInError>) {
        self.sign_in = Some(match outcome {
            Ok(()) => SignInNote::Opened(agent),
            Err(sign_in::SignInError::TestRun) => SignInNote::Skipped(agent),
            Err(_) => SignInNote::Failed(agent),
        });
    }

    /// One line of what the screen shows, for scenario checks: each provider's id and
    /// state, the added agents and the keyboard's options.
    pub fn summary(&self) -> String {
        let word = |value: ProviderStatus| {
            serde_json::to_value(value)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default()
        };
        let providers: Vec<String> = self
            .providers
            .iter()
            .map(|info| format!("{}:{}", info.id, word(info.state.status)))
            .collect();
        let agents: Vec<String> = self
            .agents
            .iter()
            .map(|info| {
                format!(
                    "{}:{:?}{}",
                    info.agent,
                    agent_state(info),
                    if info.unguarded == Some(true) {
                        ":unguarded"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        format!(
            "providers={} agents={} options={}",
            providers.join(","),
            agents.join(","),
            self.options().len()
        )
    }

    /// Reads the providers and the added agents.
    pub fn read_all(&mut self) -> Vec<PanelRequest> {
        let mut asks: Vec<PanelRequest> = self.read().into_iter().collect();
        asks.extend(self.read_agents());
        asks
    }

    /// Reads `agents.list`; nothing while a read is under way.
    pub fn read_agents(&mut self) -> Option<PanelRequest> {
        if self.agents_reading.is_some() || self.load == Load::Unsupported {
            return None;
        }
        let ask = self.ask(PanelOp::Agents);
        self.agents_reading = Some(ask.request);
        Some(ask)
    }

    /// Whether `request` is one of the providers'.
    pub fn owns(request: RequestId) -> bool {
        (PROVIDERS_REQUESTS..crate::engine::TERMINAL_REQUESTS).contains(&request.0)
    }

    /// Whether `event` concerns the providers.
    pub fn wants(event: &navak_ipc::Event) -> bool {
        matches!(
            event,
            navak_ipc::Event::ProvidersChanged { .. } | navak_ipc::Event::ProvidersRemoved { .. }
        )
    }

    /// An event of the engine: a provider changed elsewhere (the command
    /// line, a check in the background). A list already read is read again;
    /// one never shown is read when it is.
    pub fn on_event(&mut self, event: &navak_ipc::Event) -> Option<PanelRequest> {
        if !Self::wants(event) || matches!(self.load, Load::Idle | Load::Unsupported) {
            return None;
        }
        self.read()
    }

    fn ask(&mut self, op: PanelOp) -> PanelRequest {
        self.next_request += 1;
        PanelRequest {
            request: RequestId(PROVIDERS_REQUESTS + self.next_request),
            op,
        }
    }

    // --- What is shown ------------------------------------------------------------

    /// What the list knows.
    pub fn load(&self) -> &Load {
        &self.load
    }

    /// Every provider, the built-in ones first.
    pub fn providers(&self) -> &[ProviderInfo] {
        &self.providers
    }

    /// The provider new sessions get.
    pub fn default_provider(&self) -> Option<&ProviderId> {
        self.default.as_ref()
    }

    /// The last check of a provider.
    pub fn check(&self, id: &ProviderId) -> Option<&Check> {
        self.checks.get(id).map(|(_, check)| check)
    }

    /// Whether the default is being changed to `id`.
    pub fn defaulting(&self, id: &ProviderId) -> bool {
        self.defaulting.as_ref().is_some_and(|(_, at)| at == id)
    }

    /// The deletion waiting for the user's word.
    pub fn deleting(&self) -> Option<&Deleting> {
        self.deleting.as_ref()
    }

    /// The open form.
    pub fn form(&self) -> Option<&Form> {
        self.form.as_ref()
    }

    /// The refusal of the last change of the list.
    pub fn notice(&self) -> Option<&ProviderRefusal> {
        self.notice.as_ref()
    }

    /// Whether a provider is a custom one (it can be edited and deleted).
    pub fn is_custom(info: &ProviderInfo) -> bool {
        info.kind == ProviderKind::Custom || info.id.is_custom()
    }

    /// What the keyboard reaches, in drawing order.
    pub fn options(&self) -> Vec<Opt> {
        if let Some(form) = &self.form {
            let mut options: Vec<Opt> = Field::ALL.into_iter().map(Opt::Field).collect();
            if form.editing.is_none() {
                options.extend([
                    Opt::Api(Compat::Anthropic),
                    Opt::Api(Compat::OpenAiResponses),
                ]);
            }
            options.extend([Opt::Save, Opt::CheckDraft, Opt::Cancel]);
            return options;
        }
        let mut options = Vec::new();
        if matches!(self.load, Load::Failed(_)) {
            options.push(Opt::Retry);
        }
        if self.load == Load::Unsupported {
            return options;
        }
        for info in &self.providers {
            let id = info.id.clone();
            if let Some(deleting) = &self.deleting
                && deleting.id == id
            {
                options.push(Opt::ConfirmDelete(id.clone()));
                options.push(Opt::KeepIt(id));
                continue;
            }
            options.push(Opt::Check(id.clone()));
            if let Some(agent) = Self::sign_in_agent(info) {
                options.push(Opt::SignIn(agent));
            }
            // A provider whose CLI is not on this computer cannot run new sessions.
            if self.default.as_ref() != Some(&id)
                && info.state.status != ProviderStatus::NotInstalled
            {
                options.push(Opt::MakeDefault(id.clone()));
            }
            if Self::is_custom(info) {
                options.push(Opt::Edit(id.clone()));
                options.push(Opt::Delete(id));
            }
        }
        for info in &self.agents {
            let agent = info.agent;
            if self.removing.as_ref().is_some_and(|r| r.agent == agent) {
                options.push(Opt::ConfirmRemoveAgent(agent));
                options.push(Opt::KeepAgent(agent));
                continue;
            }
            options.push(Opt::CheckAgent(agent));
            if Self::may_remove(info) {
                options.push(Opt::RemoveAgent(agent));
            }
        }
        options.push(Opt::Add);
        options
    }

    /// Where option `opt` stands in [`Self::options`].
    pub fn index_of(&self, opt: &Opt) -> Option<usize> {
        self.options().iter().position(|at| at == opt)
    }

    // --- Reading ------------------------------------------------------------------

    /// Reads the list; while a read is under way, once more after it.
    pub fn read(&mut self) -> Option<PanelRequest> {
        if self.reading.is_some() {
            self.read_again = true;
            return None;
        }
        if self.load != Load::Loaded {
            self.load = Load::Loading;
        }
        let ask = self.ask(PanelOp::ProvidersList);
        self.reading = Some(ask.request);
        Some(ask)
    }

    fn take_list(&mut self, list: ProviderList) {
        self.load = Load::Loaded;
        self.default = Some(list.default);
        self.providers = list.providers;
        let ids: Vec<ProviderId> = self.providers.iter().map(|p| p.id.clone()).collect();
        self.checks.retain(|id, _| ids.contains(id));
        if let Some(deleting) = &self.deleting
            && !ids.contains(&deleting.id)
        {
            self.deleting = None;
        }
    }

    // --- The user's actions -------------------------------------------------------

    /// `Enter` or a click on `opt`.
    pub fn activate(&mut self, opt: &Opt) -> Effect {
        match opt {
            Opt::Retry => self.read().map_or(Effect::None, Effect::Call),
            Opt::Check(id) => {
                if matches!(self.checks.get(id), Some((Some(_), _))) {
                    return Effect::None;
                }
                let ask = self.ask(PanelOp::ProvidersTest(Box::new(ProviderTarget {
                    id: Some(id.clone()),
                    draft: None,
                })));
                self.checks
                    .insert(id.clone(), (Some(ask.request), Check::Running));
                Effect::Call(ask)
            }
            Opt::MakeDefault(id) => {
                if self.defaulting.is_some() {
                    return Effect::None;
                }
                self.notice = None;
                let ask = self.ask(PanelOp::ProvidersSetDefault(id.clone()));
                self.defaulting = Some((ask.request, id.clone()));
                Effect::Call(ask)
            }
            Opt::Edit(id) => {
                let Some(info) = self.providers.iter().find(|info| &info.id == id) else {
                    return Effect::None;
                };
                let Some(spec) = info.spec.clone() else {
                    return Effect::None;
                };
                self.open_form(Some(Editing {
                    spec,
                    has_key: info.has_key,
                }))
            }
            Opt::Delete(id) => {
                let ask = self.ask(PanelOp::ProvidersDelete {
                    id: id.clone(),
                    confirm: false,
                });
                self.deleting = Some(Deleting {
                    id: id.clone(),
                    counts: None,
                    request: Some(ask.request),
                    failed: None,
                });
                Effect::Call(ask)
            }
            Opt::ConfirmDelete(id) => {
                let Some(deleting) = self.deleting.as_mut().filter(|d| &d.id == id) else {
                    return Effect::None;
                };
                if deleting.request.is_some() {
                    return Effect::None;
                }
                deleting.failed = None;
                self.next_request += 1;
                let request = RequestId(PROVIDERS_REQUESTS + self.next_request);
                deleting.request = Some(request);
                Effect::Call(PanelRequest {
                    request,
                    op: PanelOp::ProvidersDelete {
                        id: id.clone(),
                        confirm: true,
                    },
                })
            }
            Opt::KeepIt(_) => {
                self.deleting = None;
                Effect::None
            }
            Opt::SignIn(agent) => {
                self.sign_in = None;
                Effect::SignIn(*agent)
            }
            Opt::CheckAgent(agent) => {
                self.agent_checking = Some(*agent);
                self.read_agents().map_or(Effect::None, Effect::Call)
            }
            Opt::RemoveAgent(agent) => {
                self.removing = Some(Removing {
                    agent: *agent,
                    request: None,
                    failed: None,
                });
                Effect::None
            }
            Opt::ConfirmRemoveAgent(agent) => {
                if !self
                    .removing
                    .as_ref()
                    .is_some_and(|r| r.agent == *agent && r.request.is_none())
                {
                    return Effect::None;
                }
                let ask = self.ask(PanelOp::AcpRemove(*agent));
                if let Some(removing) = self.removing.as_mut() {
                    removing.failed = None;
                    removing.request = Some(ask.request);
                }
                Effect::Call(ask)
            }
            Opt::KeepAgent(_) => {
                self.removing = None;
                Effect::None
            }
            Opt::Add => self.open_form(None),
            Opt::Field(field) => Effect::Focus(*field),
            Opt::Api(compat) => {
                if let Some(form) = &mut self.form
                    && form.editing.is_none()
                    && form.saving.is_none()
                    && form.compat() != *compat
                {
                    form.selected_api = Some(*compat);
                    form.check = None;
                    form.refusal = None;
                }
                Effect::None
            }
            Opt::Save | Opt::CheckDraft | Opt::Cancel => {
                // These need the fields' text: see [`Self::save`],
                // [`Self::check_draft`] and [`Self::close_form`].
                Effect::None
            }
        }
    }

    fn open_form(&mut self, editing: Option<Editing>) -> Effect {
        self.deleting = None;
        let form = Form {
            editing,
            ..Form::default()
        };
        let draft = form.initial();
        self.form = Some(form);
        Effect::FormOpened(draft)
    }

    /// Closes the form without saving.
    pub fn close_form(&mut self) -> Effect {
        if let Some(form) = self.form.take() {
            self.closed_saves.extend(form.saving);
            Effect::FormClosed
        } else {
            Effect::None
        }
    }

    /// Saves the form's `draft`; a draft with problems marks them and goes to
    /// the first field that has one.
    pub fn save(&mut self, draft: &Draft) -> Effect {
        let Some(form) = self.form.as_mut() else {
            return Effect::None;
        };
        if form.saving.is_some() {
            return Effect::None;
        }
        form.refusal = None;
        match form.request(draft) {
            Err(problems) => {
                let first = problems.first().map(|problem| problem.field());
                form.problems = problems;
                first.map_or(Effect::None, Effect::Focus)
            }
            Ok(save) => {
                form.problems.clear();
                self.next_request += 1;
                let request = RequestId(PROVIDERS_REQUESTS + self.next_request);
                if let Some(form) = self.form.as_mut() {
                    form.saving = Some(request);
                }
                Effect::Call(PanelRequest {
                    request,
                    op: PanelOp::ProvidersSave(Box::new(save)),
                })
            }
        }
    }

    /// Checks the form's `draft` without saving it. A stored provider whose
    /// key was not typed again is checked as stored.
    pub fn check_draft(&mut self, draft: &Draft) -> Effect {
        let Some(form) = self.form.as_mut() else {
            return Effect::None;
        };
        if matches!(form.check, Some((Some(_), _))) {
            return Effect::None;
        }
        let save = match form.request(draft) {
            Err(problems) => {
                let first = problems.first().map(|problem| problem.field());
                form.problems = problems;
                return first.map_or(Effect::None, Effect::Focus);
            }
            Ok(save) => save,
        };
        form.problems.clear();
        let unchanged = form
            .editing
            .as_ref()
            .is_some_and(|editing| save.key.is_none() && same_as_stored(&save, &editing.spec));
        let target = if unchanged {
            ProviderTarget {
                id: save.id,
                draft: None,
            }
        } else {
            ProviderTarget {
                id: None,
                draft: Some(Box::new(save)),
            }
        };
        self.next_request += 1;
        let request = RequestId(PROVIDERS_REQUESTS + self.next_request);
        if let Some(form) = self.form.as_mut() {
            form.check = Some((Some(request), Check::Running));
        }
        Effect::Call(PanelRequest {
            request,
            op: PanelOp::ProvidersTest(Box::new(target)),
        })
    }

    // --- The engine's answers -----------------------------------------------------

    /// The engine answered `request`.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Answered {
        let mut answered = Answered::default();
        if self.agents_reading == Some(request) {
            self.agents_reading = None;
            self.agent_checking = None;
            // A failed read keeps the last list: the providers above still show.
            if let Ok(PanelReply::Agents(listed)) = outcome {
                self.agents = listed
                    .into_iter()
                    .filter(|info| !info.agent.is_builtin())
                    .collect();
                if let Some(removing) = &self.removing
                    && !self.agents.iter().any(|info| info.agent == removing.agent)
                {
                    self.removing = None;
                }
            }
            return answered;
        }
        if let Some(removing) = self
            .removing
            .as_mut()
            .filter(|removing| removing.request == Some(request))
        {
            removing.request = None;
            match outcome {
                Ok(PanelReply::AgentRemoved(_)) => {
                    self.removing = None;
                    answered.calls.extend(self.read_agents());
                }
                Ok(PanelReply::ProvidersRefused(refusal)) => removing.failed = Some(refusal),
                Ok(_) => removing.failed = Some(ProviderRefusal::Failed(ActionError::Failed)),
                Err(error) => removing.failed = Some(ProviderRefusal::Failed(error)),
            }
            return answered;
        }
        if self.reading == Some(request) {
            self.reading = None;
            match outcome {
                Ok(PanelReply::Providers(list)) => self.take_list(*list),
                Ok(PanelReply::ProvidersRefused(ProviderRefusal::Unsupported)) => {
                    self.load = Load::Unsupported;
                    self.read_again = false;
                }
                Ok(_) => self.load = Load::Failed(ActionError::Failed),
                Err(error) => self.load = Load::Failed(error),
            }
            if std::mem::take(&mut self.read_again) {
                answered.calls.extend(self.read());
            }
            return answered;
        }
        if let Some((at, _)) = &self.defaulting
            && *at == request
        {
            self.defaulting = None;
            match outcome {
                Ok(PanelReply::Done) => {}
                Ok(PanelReply::ProvidersRefused(refusal)) => self.notice = Some(refusal),
                Ok(_) => {}
                Err(error) => {
                    self.notice = Some(ProviderRefusal::Failed(error));
                }
            }
            answered.calls.extend(self.read());
            return answered;
        }
        if let Some((id, _)) = self
            .checks
            .iter()
            .find(|(_, (at, _))| *at == Some(request))
            .map(|(id, entry)| (id.clone(), entry.clone()))
        {
            let check = match outcome {
                Ok(PanelReply::ProviderCheck(check)) => Check::Done(*check),
                Ok(PanelReply::ProvidersRefused(refusal)) => Check::Refused(refusal),
                Ok(_) => Check::Failed(ActionError::Failed),
                Err(error) => Check::Failed(error),
            };
            self.checks.insert(id, (None, check));
            // A check may change what the engine knows of the provider.
            answered.calls.extend(self.read());
            return answered;
        }
        if let Some(deleting) = self
            .deleting
            .as_mut()
            .filter(|deleting| deleting.request == Some(request))
        {
            deleting.request = None;
            match outcome {
                Ok(PanelReply::ProviderDeletion(result)) if result.deleted => {
                    self.deleting = None;
                    answered.calls.extend(self.read());
                }
                Ok(PanelReply::ProviderDeletion(result)) => deleting.counts = Some(result),
                Ok(PanelReply::ProvidersRefused(ProviderRefusal::Gone)) => {
                    self.deleting = None;
                    answered.calls.extend(self.read());
                }
                Ok(PanelReply::ProvidersRefused(refusal)) => deleting.failed = Some(refusal),
                Ok(_) => deleting.failed = Some(ProviderRefusal::Failed(ActionError::Failed)),
                Err(error) => deleting.failed = Some(ProviderRefusal::Failed(error)),
            }
            return answered;
        }
        if let Some(at) = self.closed_saves.iter().position(|at| *at == request) {
            self.closed_saves.swap_remove(at);
            answered.calls.extend(self.read());
            return answered;
        }
        let Some(form) = self.form.as_mut() else {
            return answered;
        };
        if form.saving == Some(request) {
            form.saving = None;
            match outcome {
                Ok(PanelReply::ProviderSaved(_)) => {
                    self.form = None;
                    answered.form_closed = true;
                    answered.calls.extend(self.read());
                }
                Ok(PanelReply::ProvidersRefused(refusal)) => form.refusal = Some(refusal),
                Ok(_) => form.refusal = Some(ProviderRefusal::Failed(ActionError::Failed)),
                Err(error) => form.refusal = Some(ProviderRefusal::Failed(error)),
            }
            return answered;
        }
        if matches!(&form.check, Some((Some(at), _)) if *at == request) {
            let check = match outcome {
                Ok(PanelReply::ProviderCheck(check)) => Check::Done(*check),
                Ok(PanelReply::ProvidersRefused(refusal)) => Check::Refused(refusal),
                Ok(_) => Check::Failed(ActionError::Failed),
                Err(error) => Check::Failed(error),
            };
            form.check = Some((None, check));
        }
        answered
    }

    /// Opens the form filled with made-up text, for pictures of the screen.
    pub fn open_sample_form(&mut self) -> Effect {
        self.open_form(None)
    }
}

/// Whether the host of an address (the text after `http://`, lower case) is
/// this computer as the engine reads it: `localhost`, `127.0.0.0/8` or `::1`.
pub(crate) fn is_this_computer(rest: &str) -> bool {
    let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split_once(']').map_or("", |(ip, _)| ip),
        None => host.split_once(':').map_or(host, |(name, _)| name),
    };
    if host == "localhost" {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Whether a request changes nothing the engine would send to the provider.
fn same_as_stored(save: &SaveProvider, spec: &ProviderSpec) -> bool {
    let mut typed: Vec<&str> = save.models.iter().map(|m| m.id.as_str()).collect();
    let mut stored: Vec<&str> = spec.models.iter().map(|m| m.id.as_str()).collect();
    typed.sort_unstable();
    stored.sort_unstable();
    save.base_url == spec.base_url && save.main_model == spec.main_model && typed == stored
}

/// The agent that runs a provider's sessions, by name.
pub fn runtime_is_claude(info: &ProviderInfo) -> bool {
    info.runtime == AgentKind::Claude
}

/// The problem a provider's state names, if any.
pub fn problem(info: &ProviderInfo) -> Option<ProviderProblem> {
    info.state.problem
}

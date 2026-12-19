//! Model providers: where a session's model comes from and who pays for it.
//!
//! A provider is not an agent. The agent is the CLI that drives a session
//! ([`AgentKind`]); the provider is the service behind it. The two built-in
//! providers carry the agents' own names (`claude`, `codex`) and use the
//! user's own sign-in. A custom provider (`p-…`) is an API the user added; it
//! runs through the agent its wire API fits ([`Compat::runtime`]).
//!
//! No type here holds a provider key. Whether a key is stored is a flag, and
//! the key itself lives only in the Windows credential store under
//! [`key_target`]. The `Debug` output of every type that holds an API address
//! shows its scheme and host only.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::model::{AgentKind, Timestamp};

/// Longest provider id, in bytes.
pub const MAX_PROVIDER_ID_LEN: usize = 32;

/// Longest custom provider model identifier, in bytes.
pub const MAX_MODEL_ID: usize = 128;

/// Custom model IDs use `[A-Za-z0-9._:/@+-]`, up to [`MAX_MODEL_ID`] bytes,
/// and cannot start with a dash that a CLI would read as an option.
pub fn valid_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_MODEL_ID
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b))
}

/// Prefix of every custom provider's id, so it never meets the id of an
/// agent added later.
pub const CUSTOM_PREFIX: &str = "p-";

/// Prefix of the credential store entry of a provider's key; the entry is
/// `Navak/provider/<id>/key`.
pub const KEY_TARGET_PREFIX: &str = "Navak/provider/";

/// The credential store entry that holds the key of provider `id`, under the
/// default prefix. Tests use their own prefix through the engine.
///
/// # Examples
/// ```
/// use navak_core::provider::{ProviderId, key_target};
///
/// let id = ProviderId::parse("p-deepseek").unwrap();
/// assert_eq!(key_target(&id), "Navak/provider/p-deepseek/key");
/// ```
pub fn key_target(id: &ProviderId) -> String {
    format!("{KEY_TARGET_PREFIX}{}/key", id.as_str())
}

/// Identifier of a provider: `^[a-z][a-z0-9-]{0,31}$`.
///
/// The built-in ones are the agents' names (`claude`, `codex`); a custom one
/// starts with [`CUSTOM_PREFIX`]. The engine makes the id of a custom
/// provider from its name; a client never picks it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProviderId(String);

/// Why a text is not a provider id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "a provider id is 1 to 32 characters: a lower-case Latin letter, then letters, digits and `-`"
)]
pub struct ProviderIdError;

impl ProviderId {
    /// Checks and wraps `text`.
    ///
    /// # Errors
    /// [`ProviderIdError`] when `text` does not match `^[a-z][a-z0-9-]{0,31}$`.
    pub fn parse(text: &str) -> Result<Self, ProviderIdError> {
        let mut chars = text.chars();
        let first_ok = chars.next().is_some_and(|c| c.is_ascii_lowercase());
        let rest_ok = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if first_ok && rest_ok && text.len() <= MAX_PROVIDER_ID_LEN {
            Ok(Self(text.to_owned()))
        } else {
            Err(ProviderIdError)
        }
    }

    /// The built-in provider of `agent`, which carries the agent's name.
    pub fn builtin(agent: AgentKind) -> Self {
        Self(agent.as_str().to_owned())
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The agent whose built-in provider this is; `None` for any other id.
    pub fn builtin_agent(&self) -> Option<AgentKind> {
        match self.0.as_str() {
            "claude" => Some(AgentKind::Claude),
            "codex" => Some(AgentKind::Codex),
            _ => None,
        }
    }

    /// Whether this is the id of a custom provider ([`CUSTOM_PREFIX`]).
    pub fn is_custom(&self) -> bool {
        self.0.starts_with(CUSTOM_PREFIX) && self.0.len() > CUSTOM_PREFIX.len()
    }

    /// The kind of provider the id names.
    pub fn kind(&self) -> ProviderKind {
        if self.builtin_agent().is_some() {
            ProviderKind::Builtin
        } else {
            ProviderKind::Custom
        }
    }
}

impl TryFrom<String> for ProviderId {
    type Error = ProviderIdError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl From<ProviderId> for String {
    fn from(id: ProviderId) -> Self {
        id.0
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Built in (the user's own sign-in of an agent) or added by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// `claude` or `codex`, through the CLI's own sign-in.
    Builtin,
    /// An API the user added, with its own key.
    Custom,
    /// A kind a newer engine names and this build does not know.
    #[serde(other)]
    Unknown,
}

/// Which wire API a custom provider speaks; it decides the agent that runs
/// its sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Compat {
    /// Anthropic Messages (`POST /v1/messages`), through Claude Code.
    #[serde(rename = "anthropic")]
    Anthropic,
    /// OpenAI Responses (`POST /responses`), through Codex.
    #[serde(rename = "openai_responses")]
    OpenAiResponses,
}

impl Compat {
    /// The agent that runs sessions of a provider with this API.
    pub fn runtime(self) -> AgentKind {
        match self {
            Self::Anthropic => AgentKind::Claude,
            Self::OpenAiResponses => AgentKind::Codex,
        }
    }
}

/// How the key is sent to an Anthropic-compatible API.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthHeader {
    /// `Authorization: Bearer <key>` (`ANTHROPIC_AUTH_TOKEN`).
    #[default]
    Bearer,
    /// `x-api-key: <key>` (`ANTHROPIC_API_KEY`).
    XApiKey,
}

impl AuthHeader {
    /// Whether this is the default, [`AuthHeader::Bearer`].
    pub fn is_default(&self) -> bool {
        *self == Self::Bearer
    }
}

/// Where the description of a model came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    /// Typed in by the user.
    #[default]
    Manual,
    /// Read from the provider's model list.
    Api,
}

/// One model of a custom provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModel {
    /// The id the API takes.
    pub id: String,
    /// Name to show; the id when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Context window in tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// Effort levels the model takes; empty: the effort switch is hidden.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<String>,
    /// Whether the model reads pictures, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<bool>,
    /// Typed in or read from the API.
    #[serde(default)]
    pub source: ModelSource,
}

/// Switches of a custom provider; all off by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderOptions {
    /// Run Claude Code with its short system prompt
    /// (`CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT=1`).
    pub simple_system_prompt: bool,
    /// Keep Claude Code from sending experimental beta headers
    /// (`CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1`).
    pub disable_experimental_betas: bool,
    /// Allow `http` to an address in the local network; loopback needs no
    /// flag.
    pub allow_insecure_http: bool,
}

impl ProviderOptions {
    /// Whether every switch is off.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The description of a custom provider, as the engine stores it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSpec {
    /// Its id, `p-…`.
    pub id: ProviderId,
    /// Name to show.
    pub name: String,
    /// Wire API; decides the agent ([`ProviderSpec::runtime`]).
    pub compat: Compat,
    /// API address, normalized: without user info, query and fragment.
    pub base_url: String,
    /// How the key is sent (Anthropic only).
    #[serde(default, skip_serializing_if = "AuthHeader::is_default")]
    pub auth: AuthHeader,
    /// The models offered.
    #[serde(default)]
    pub models: Vec<ProviderModel>,
    /// The model a new session gets.
    pub main_model: String,
    /// Where Claude Code's small model and background requests go.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_model: Option<String>,
    /// The model of subagents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_model: Option<String>,
    /// The provider's own model list address, when it is not `<base_url>/models`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_url: Option<String>,
    /// Switches.
    #[serde(default, skip_serializing_if = "ProviderOptions::is_default")]
    pub options: ProviderOptions,
    /// May be picked as the second reviewer without being asked.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reviewer: bool,
    /// Grows with every change; a change names the revision it was made on.
    pub revision: u64,
    /// When the provider was added.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

impl ProviderSpec {
    /// Whether a session may select this model from the provider's configuration.
    pub fn offers(&self, model: &str) -> bool {
        self.main_model == model
            || self.models.iter().any(|offered| offered.id == model)
            || self.fast_model.as_deref() == Some(model)
            || self.subagent_model.as_deref() == Some(model)
    }

    /// The agent that runs its sessions.
    pub fn runtime(&self) -> AgentKind {
        self.compat.runtime()
    }
}

impl fmt::Debug for ProviderSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderSpec")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("compat", &self.compat)
            .field("base_url", &UrlForDebug(&self.base_url))
            .field("auth", &self.auth)
            .field("models", &self.models)
            .field("main_model", &self.main_model)
            .field("fast_model", &self.fast_model)
            .field("subagent_model", &self.subagent_model)
            .field("models_url", &self.models_url.as_deref().map(UrlForDebug))
            .field("options", &self.options)
            .field("reviewer", &self.reviewer)
            .field("revision", &self.revision)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// An address shown in `Debug` output by its scheme and host only: a path or
/// query may hold what should not reach a log.
#[derive(Clone, Copy)]
pub struct UrlForDebug<'a>(pub &'a str);

impl fmt::Debug for UrlForDebug<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&url_scheme_and_host(self.0))
    }
}

/// `scheme://host[:port]` of `url`, without user info, path, query and
/// fragment; `<address>` when no such part can be told.
///
/// # Examples
/// ```
/// use navak_core::provider::url_scheme_and_host;
///
/// assert_eq!(url_scheme_and_host("https://u:p@api.x.test:8443/v1?k=1"), "https://api.x.test:8443");
/// assert_eq!(url_scheme_and_host("not a url"), "<address>");
/// ```
pub fn url_scheme_and_host(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return "<address>".to_owned();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let scheme_ok = !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_ok || host.is_empty() {
        return "<address>".to_owned();
    }
    format!("{scheme}://{host}")
}

/// Whether a provider can take a session now, in a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    /// Ready.
    Connected,
    /// The agent's CLI is not on this machine.
    NotInstalled,
    /// Not signed in, or no key (or a key for another address).
    SignedOut,
    /// A limit is used up; `resume_at` says until when, when known.
    LimitReached,
    /// The last check or turn failed: the address, the key or the server.
    Unavailable,
    /// A status a newer engine names and this build does not know.
    #[serde(other)]
    Unknown,
}

/// What is wrong with a provider, beside its status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProblem {
    /// The agent's CLI was not found in the usual places.
    CliNotFound,
    /// The configured path of the agent's CLI does not exist.
    CliPathMissing,
    /// The agent's CLI is not signed in.
    NotSignedIn,
    /// No key is stored.
    KeyMissing,
    /// The stored key was entered for another address.
    KeyAddressMismatch,
    /// The address did not answer.
    Unreachable,
    /// The key was not taken (401, 403).
    BadKey,
    /// The account has no money left (402, or the provider's own words).
    InsufficientFunds,
    /// The model is not there.
    ModelNotFound,
    /// Too many requests (429).
    RateLimited,
    /// The server failed (5xx).
    ServerError,
    /// The secure connection failed.
    Tls,
    /// The address answered, but not as the API of its kind.
    NotAnApi,
    /// Something else, or a problem this build does not know.
    #[serde(other)]
    Other,
}

/// What the engine knows about whether a provider can take a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderState {
    /// In a word.
    pub status: ProviderStatus,
    /// Why, when something is wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<ProviderProblem>,
    /// When the state was last worked out by a check (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<Timestamp>,
    /// When a used-up limit ends (Unix ms); known only for subscriptions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_at: Option<Timestamp>,
}

impl ProviderState {
    /// Ready, without a check behind it.
    pub fn connected() -> Self {
        Self {
            status: ProviderStatus::Connected,
            problem: None,
            checked_at: None,
            resume_at: None,
        }
    }

    /// `status` because of `problem`.
    pub fn with_problem(status: ProviderStatus, problem: ProviderProblem) -> Self {
        Self {
            status,
            problem: Some(problem),
            checked_at: None,
            resume_at: None,
        }
    }
}

/// How a connection check of a provider ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    /// The provider answered the request.
    Ok,
    /// The address did not answer.
    Unreachable,
    /// The secure connection failed.
    Tls,
    /// The key was not taken (401, 403).
    BadKey,
    /// The account has no money left.
    InsufficientFunds,
    /// The model is not there.
    ModelNotFound,
    /// Too many requests (429).
    RateLimited,
    /// The server failed (5xx).
    ServerError,
    /// The address answered, but not as the API of its kind.
    NotAnApi,
    /// Something else, or an outcome this build does not know.
    #[serde(other)]
    Other,
}

impl CheckOutcome {
    /// The problem a provider has after a check that ended so; `None` for
    /// [`CheckOutcome::Ok`].
    pub fn problem(self) -> Option<ProviderProblem> {
        Some(match self {
            Self::Ok => return None,
            Self::Unreachable => ProviderProblem::Unreachable,
            Self::Tls => ProviderProblem::Tls,
            Self::BadKey => ProviderProblem::BadKey,
            Self::InsufficientFunds => ProviderProblem::InsufficientFunds,
            Self::ModelNotFound => ProviderProblem::ModelNotFound,
            Self::RateLimited => ProviderProblem::RateLimited,
            Self::ServerError => ProviderProblem::ServerError,
            Self::NotAnApi => ProviderProblem::NotAnApi,
            Self::Other => ProviderProblem::Other,
        })
    }
}

/// Whether limits of a provider are known at all.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitsData {
    /// The provider reports its limits (a subscription).
    #[default]
    Reported,
    /// The provider says nothing about limits; tokens of a turn are in its
    /// summary.
    None,
    /// A value a newer engine names and this build does not know.
    #[serde(other)]
    Unknown,
}

impl LimitsData {
    /// Whether this is [`LimitsData::Reported`], the value older engines meant.
    pub fn is_reported(&self) -> bool {
        *self == Self::Reported
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_ids_should_follow_the_pattern() {
        let good = ["claude", "codex", "p-deepseek", "p-a1-b2", "a"];
        let bad = [
            "",
            "P-x",
            "1p",
            "-p",
            "p_x",
            "p.x",
            "p x",
            "пров",
            "p-abcdefghijklmnopqrstuvwxyz01234",
        ];

        assert!(good.iter().all(|id| ProviderId::parse(id).is_ok()));
        let accepted: Vec<_> = bad
            .iter()
            .filter(|id| ProviderId::parse(id).is_ok())
            .collect();
        assert!(accepted.is_empty(), "{accepted:?}");
        assert!(ProviderId::parse(&"p".repeat(32)).is_ok());
    }

    #[test]
    fn a_provider_id_should_be_a_plain_string_on_the_wire_and_refuse_a_bad_one() {
        let id = ProviderId::parse("p-deepseek").unwrap();

        assert_eq!(serde_json::to_string(&id).unwrap(), "\"p-deepseek\"");
        assert_eq!(
            serde_json::from_str::<ProviderId>("\"p-deepseek\"").unwrap(),
            id
        );
        assert!(serde_json::from_str::<ProviderId>("\"P-Deepseek\"").is_err());
    }

    #[test]
    fn builtin_ids_should_carry_the_agents_names() {
        for agent in [AgentKind::Claude, AgentKind::Codex] {
            let id = ProviderId::builtin(agent);
            assert_eq!(
                (id.builtin_agent(), id.kind(), id.is_custom()),
                (Some(agent), ProviderKind::Builtin, false)
            );
        }
        let custom = ProviderId::parse("p-x").unwrap();
        assert_eq!(
            (custom.builtin_agent(), custom.kind(), custom.is_custom()),
            (None, ProviderKind::Custom, true)
        );
    }

    #[test]
    fn the_runtime_should_follow_the_wire_api() {
        assert_eq!(
            (
                Compat::Anthropic.runtime(),
                Compat::OpenAiResponses.runtime()
            ),
            (AgentKind::Claude, AgentKind::Codex)
        );
        assert_eq!(
            serde_json::to_value(Compat::OpenAiResponses).unwrap(),
            serde_json::json!("openai_responses")
        );
    }

    #[test]
    fn unknown_words_from_a_newer_engine_should_read() {
        let status: ProviderStatus = serde_json::from_str("\"paused\"").unwrap();
        let problem: ProviderProblem = serde_json::from_str("\"quota\"").unwrap();
        let outcome: CheckOutcome = serde_json::from_str("\"blocked\"").unwrap();
        let kind: ProviderKind = serde_json::from_str("\"acp\"").unwrap();
        let data: LimitsData = serde_json::from_str("\"partial\"").unwrap();

        assert_eq!(
            (status, problem, outcome, kind, data),
            (
                ProviderStatus::Unknown,
                ProviderProblem::Other,
                CheckOutcome::Other,
                ProviderKind::Unknown,
                LimitsData::Unknown
            )
        );
    }

    #[test]
    fn every_failed_check_should_name_a_problem() {
        let outcomes = [
            ("unreachable", CheckOutcome::Unreachable),
            ("tls", CheckOutcome::Tls),
            ("bad_key", CheckOutcome::BadKey),
            ("insufficient_funds", CheckOutcome::InsufficientFunds),
            ("model_not_found", CheckOutcome::ModelNotFound),
            ("rate_limited", CheckOutcome::RateLimited),
            ("server_error", CheckOutcome::ServerError),
            ("not_an_api", CheckOutcome::NotAnApi),
            ("other", CheckOutcome::Other),
        ];

        for (word, outcome) in outcomes {
            assert_eq!(serde_json::to_value(outcome).unwrap(), word);
            let problem = outcome.problem().unwrap();
            assert_eq!(serde_json::to_value(problem).unwrap(), word);
        }
        assert_eq!(CheckOutcome::Ok.problem(), None);
    }

    fn spec() -> ProviderSpec {
        ProviderSpec {
            id: ProviderId::parse("p-deepseek").unwrap(),
            name: "DeepSeek".to_owned(),
            compat: Compat::Anthropic,
            base_url: "https://api.deepseek.test/anthropic/secret-path".to_owned(),
            auth: AuthHeader::Bearer,
            models: vec![ProviderModel {
                id: "deepseek-flash".to_owned(),
                display_name: None,
                context_window: Some(128_000),
                effort_levels: Vec::new(),
                images: None,
                source: ModelSource::Api,
            }],
            main_model: "deepseek-flash".to_owned(),
            fast_model: None,
            subagent_model: None,
            models_url: Some("https://api.deepseek.test/v1/models?tenant=7".to_owned()),
            options: ProviderOptions::default(),
            reviewer: false,
            revision: 1,
            created_at: 10,
            updated_at: 10,
        }
    }

    #[test]
    fn a_spec_should_round_trip_and_leave_defaults_out() {
        let spec = spec();

        let value = serde_json::to_value(&spec).unwrap();

        assert_eq!(
            serde_json::from_value::<ProviderSpec>(value.clone()).unwrap(),
            spec
        );
        for absent in ["auth", "options", "reviewer", "fast_model"] {
            assert!(value.get(absent).is_none(), "{absent}");
        }
        assert_eq!(spec.runtime(), AgentKind::Claude);
    }

    #[test]
    fn debug_should_show_only_the_scheme_and_host_of_addresses() {
        let text = format!("{:?}", spec());

        assert!(text.contains("https://api.deepseek.test"), "{text}");
        assert!(!text.contains("secret-path"), "{text}");
        assert!(!text.contains("tenant"), "{text}");
    }

    #[test]
    fn url_scheme_and_host_should_drop_user_info_path_query_and_fragment() {
        let cases = [
            ("https://api.x.test/v1", "https://api.x.test"),
            ("http://127.0.0.1:8080", "http://127.0.0.1:8080"),
            ("https://sk-123@api.x.test/v1", "https://api.x.test"),
            ("https://api.x.test?key=sk-1", "https://api.x.test"),
            ("https://api.x.test#k", "https://api.x.test"),
            ("https://", "<address>"),
            ("sk-123", "<address>"),
        ];

        for (url, shown) in cases {
            assert_eq!(url_scheme_and_host(url), shown, "{url}");
        }
    }
}

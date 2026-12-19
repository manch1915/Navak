//! Model providers: `providers.*` and `sessions.set_provider`. Added in protocol 1.33.
//!
//! A provider is where a session's model comes from: the built-in `claude` and `codex`
//! (the agents' own sign-in) or a custom API the user added (`p-…`), which runs through
//! the agent its wire API fits. No message carries a stored key back: a client learns
//! only whether one is stored (`has_key`). A key travels once, from the client to the
//! engine, in `providers.set_key` or `providers.save`, as a [`SecretValue`] whose `Debug`
//! output hides it.
//!
//! Addresses are refused on the wire when they carry user info, a query or a fragment:
//! that is where a key would hide, and an address is shown and logged.

use std::fmt;

use navak_core::model::{AgentCapabilities, AgentKind, ModelInfo, SessionId, Timestamp};
use navak_core::provider::{
    AuthHeader, CheckOutcome, Compat, LimitsData, ProviderId, ProviderKind, ProviderModel,
    ProviderOptions, ProviderSpec, ProviderState, UrlForDebug,
};
use serde::{Deserialize, Serialize};

use super::mcp::SecretValue;

/// Longest provider name, in characters.
pub const MAX_PROVIDER_NAME_CHARS: usize = 100;

/// Most models one provider description holds.
pub const MAX_PROVIDER_MODELS: usize = 500;

/// One provider as a client sees it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    /// Its id: `claude`, `codex` or `p-…`.
    pub id: ProviderId,
    /// Name to show.
    pub name: String,
    /// Built in or added by the user.
    pub kind: ProviderKind,
    /// The agent that runs its sessions.
    pub runtime: AgentKind,
    /// The wire API of a custom provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<Compat>,
    /// The API address of a custom provider, normalized (no user info, query or
    /// fragment).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Whether a key is stored for a custom provider. The key itself never leaves the
    /// engine.
    #[serde(default)]
    pub has_key: bool,
    /// Opaque version of the origin-bound credential shown for an explicit account choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_version: Option<String>,
    /// The credential store entry that holds the key of a custom provider, so the user
    /// can find it in Windows; absent for a built-in provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_target: Option<String>,
    /// The models offered, in the provider's order.
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    /// The model a new session gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Whether it can take a session now.
    pub state: ProviderState,
    /// What Navak can do with its sessions; a custom provider cannot switch the model
    /// of a live session.
    #[serde(default)]
    pub capabilities: AgentCapabilities,
    /// Whether it reports limits at all.
    #[serde(default)]
    pub limits: LimitsData,
    /// May be picked as the second reviewer without being asked.
    #[serde(default)]
    pub reviewer: bool,
    /// Grows with every change of a custom provider; `0` for a built-in one.
    #[serde(default)]
    pub revision: u64,
    /// The whole description of a custom provider, for its edit form; never a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<Box<ProviderSpec>>,
}

impl fmt::Debug for ProviderInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderInfo")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("runtime", &self.runtime)
            .field("compat", &self.compat)
            .field("base_url", &self.base_url.as_deref().map(UrlForDebug))
            .field("has_key", &self.has_key)
            .field("models", &self.models.len())
            .field("default_model", &self.default_model)
            .field("state", &self.state)
            .field("limits", &self.limits)
            .field("reviewer", &self.reviewer)
            .field("revision", &self.revision)
            .field("spec", &self.spec)
            .finish_non_exhaustive()
    }
}

/// Result of `providers.list` and `providers.refresh`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderList {
    /// Every provider: the built-in ones first, then the custom ones by id.
    pub providers: Vec<ProviderInfo>,
    /// The provider new sessions get.
    pub default: ProviderId,
}

/// Parameters of `providers.refresh`; all optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshProviders {
    /// Only this provider; every one when absent. The sign-in of a built-in provider is
    /// checked at most once in five minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ProviderId>,
}

/// Parameters of methods that name one provider: `providers.clear_key`,
/// `providers.set_default`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRef {
    /// The provider.
    pub id: ProviderId,
}

/// A custom provider as a client describes it: parameters of `providers.save`, and the
/// draft of `providers.test` and `providers.models`.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct SaveProvider {
    /// The provider to change; absent to add one (the engine makes its id from `name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ProviderId>,
    /// The revision the change was made on, as `ProviderInfo::revision` showed it; a
    /// change of a provider that changed since is refused with `conflict`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    /// Name to show, 1 to [`MAX_PROVIDER_NAME_CHARS`] characters.
    pub name: String,
    /// The wire API.
    pub compat: Compat,
    /// The API address: `https`, or `http` to a loopback address (or to the local
    /// network with `options.allow_insecure_http`). No user info, query or fragment.
    pub base_url: String,
    /// How the key is sent (Anthropic only).
    #[serde(default, skip_serializing_if = "AuthHeader::is_default")]
    pub auth: AuthHeader,
    /// The models, at most [`MAX_PROVIDER_MODELS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ProviderModel>,
    /// The model a new session gets; one of `models`.
    pub main_model: String,
    /// Where Claude Code's small model and background requests go.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_model: Option<String>,
    /// The model of subagents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_model: Option<String>,
    /// The provider's own model list address, under the same rules as `base_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_url: Option<String>,
    /// Switches.
    #[serde(default, skip_serializing_if = "ProviderOptions::is_default")]
    pub options: ProviderOptions,
    /// May be picked as the second reviewer without being asked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reviewer: bool,
    /// The key, stored in the Windows credential store bound to the address's origin.
    /// Required when the origin of `base_url` changes: a key is never sent to an
    /// address it was not entered for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<SecretValue>,
}

impl fmt::Debug for SaveProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveProvider")
            .field("id", &self.id)
            .field("expected_revision", &self.expected_revision)
            .field("name", &self.name)
            .field("compat", &self.compat)
            .field("base_url", &UrlForDebug(&self.base_url))
            .field("auth", &self.auth)
            .field("models", &self.models.len())
            .field("main_model", &self.main_model)
            .field("fast_model", &self.fast_model)
            .field("subagent_model", &self.subagent_model)
            .field("models_url", &self.models_url.as_deref().map(UrlForDebug))
            .field("options", &self.options)
            .field("reviewer", &self.reviewer)
            .field("key", &self.key)
            .finish()
    }
}

/// Why an address in a request was refused before anything else looked at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AddressRefusal {
    /// It names user info (`user:key@host`), where a key would hide.
    #[error("an API address may not carry a user name or key before the host")]
    UserInfo,
    /// It has a query (`?…`), where a key would hide.
    #[error("an API address may not carry a query; the key goes in its own field")]
    Query,
    /// It has a fragment (`#…`).
    #[error("an API address may not carry a fragment")]
    Fragment,
}

/// Refuses an address that carries user info, a query or a fragment. The message never
/// quotes the address. The full rules (scheme, host, loopback) are the engine's.
///
/// # Errors
/// [`AddressRefusal`] naming what was found.
///
/// # Examples
/// ```
/// use navak_ipc::protocol::providers::{AddressRefusal, refuse_secret_in_address};
///
/// assert!(refuse_secret_in_address("https://api.x.test/v1").is_ok());
/// assert_eq!(
///     refuse_secret_in_address("https://sk-1@api.x.test"),
///     Err(AddressRefusal::UserInfo)
/// );
/// ```
pub fn refuse_secret_in_address(url: &str) -> Result<(), AddressRefusal> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(AddressRefusal::UserInfo);
    }
    if url.contains('#') {
        return Err(AddressRefusal::Fragment);
    }
    if url.contains('?') {
        return Err(AddressRefusal::Query);
    }
    Ok(())
}

/// The wire form of [`SaveProvider`], checked on the way in.
#[derive(Deserialize)]
struct SaveProviderWire {
    #[serde(default)]
    id: Option<ProviderId>,
    #[serde(default)]
    expected_revision: Option<u64>,
    name: String,
    compat: Compat,
    base_url: String,
    #[serde(default)]
    auth: AuthHeader,
    #[serde(default)]
    models: Vec<ProviderModel>,
    main_model: String,
    #[serde(default)]
    fast_model: Option<String>,
    #[serde(default)]
    subagent_model: Option<String>,
    #[serde(default)]
    models_url: Option<String>,
    #[serde(default)]
    options: ProviderOptions,
    #[serde(default)]
    reviewer: bool,
    #[serde(default)]
    key: Option<SecretValue>,
}

impl<'de> Deserialize<'de> for SaveProvider {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = SaveProviderWire::deserialize(deserializer)?;
        refuse_secret_in_address(&wire.base_url)
            .map_err(|err| serde::de::Error::custom(format!("base_url: {err}")))?;
        if let Some(url) = &wire.models_url {
            refuse_secret_in_address(url)
                .map_err(|err| serde::de::Error::custom(format!("models_url: {err}")))?;
        }
        Ok(Self {
            id: wire.id,
            expected_revision: wire.expected_revision,
            name: wire.name,
            compat: wire.compat,
            base_url: wire.base_url,
            auth: wire.auth,
            models: wire.models,
            main_model: wire.main_model,
            fast_model: wire.fast_model,
            subagent_model: wire.subagent_model,
            models_url: wire.models_url,
            options: wire.options,
            reviewer: wire.reviewer,
            key: wire.key,
        })
    }
}

/// Result of `providers.save`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSaved {
    /// The provider as stored.
    pub provider: ProviderInfo,
    /// Sessions of the provider with a live process: they keep the old key and address
    /// until they sleep. A client offers to put them to sleep.
    #[serde(default)]
    pub live_sessions: u32,
}

/// Parameters of `providers.set_key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetProviderKey {
    /// The custom provider.
    pub id: ProviderId,
    /// The key; bound to the origin of the provider's address as stored now.
    pub key: SecretValue,
}

/// Parameters of `providers.delete`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteProvider {
    /// The custom provider.
    pub id: ProviderId,
    /// Delete it; without it the engine only counts what it would touch.
    #[serde(default)]
    pub confirm: bool,
}

/// Result of `providers.delete`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderDeletion {
    /// Sessions that name the provider; they do not start until moved to another one.
    pub sessions: u32,
    /// Scheduled tasks that name it; they are skipped until changed.
    pub tasks: u32,
    /// Whether it was deleted (with `confirm`).
    pub deleted: bool,
}

/// Parameters of `providers.test` and `providers.models`: a stored provider or a draft
/// not saved yet. Exactly one of the two.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderTarget {
    /// A stored provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ProviderId>,
    /// A draft, with the key to try in `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<Box<SaveProvider>>,
}

/// Result of `providers.test`. The response body is neither returned nor logged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCheck {
    /// How it ended.
    pub outcome: CheckOutcome,
    /// The HTTP status the provider answered with, when it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    /// The model the request named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How long the request took, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
}

/// Result of `providers.models`: the provider's own model list, read and not stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModels {
    /// The models the API listed.
    pub models: Vec<ProviderModel>,
    /// When the list was read (Unix ms).
    pub fetched_at: Timestamp,
}

/// Parameters of `sessions.set_provider`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetSessionProvider {
    /// The session; it must have no process.
    pub id: SessionId,
    /// The provider to move to; its runtime must be the session's agent.
    pub provider: ProviderId,
    /// The model on the new provider; its default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The user confirmed that the conversation goes to another company; refused with
    /// `bad_request` without it.
    #[serde(default)]
    pub confirm: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> serde_json::Value {
        serde_json::json!({"name":"DeepSeek","compat":"anthropic",
            "base_url":"https://api.deepseek.test/anthropic","main_model":"deepseek-flash"})
    }

    #[test]
    fn a_draft_should_read_with_defaults() {
        let save: SaveProvider = serde_json::from_value(draft()).unwrap();

        assert_eq!(
            (save.auth, save.options, save.reviewer, save.key.is_none()),
            (AuthHeader::Bearer, ProviderOptions::default(), false, true)
        );
        assert_eq!(serde_json::to_value(&save).unwrap(), draft());
    }

    #[test]
    fn an_address_that_carries_a_key_should_be_refused_without_quoting_it() {
        let cases = [
            ("base_url", "https://sk-live-123@api.x.test/v1"),
            ("base_url", "https://u:sk-live-123@api.x.test"),
            ("base_url", "https://api.x.test/v1?key=sk-live-123"),
            ("base_url", "https://api.x.test/v1#sk-live-123"),
            (
                "models_url",
                "https://api.x.test/models?api_key=sk-live-123",
            ),
        ];

        for (field, url) in cases {
            let mut value = draft();
            value[field] = serde_json::json!(url);
            let err = serde_json::from_value::<SaveProvider>(value)
                .unwrap_err()
                .to_string();
            assert!(err.contains(field), "{err}");
            assert!(!err.contains("sk-live-123"), "{err}");
        }
    }

    #[test]
    fn debug_should_hide_the_key_and_the_address_path() {
        let mut value = draft();
        value["key"] = serde_json::json!("sk-live-123");
        value["base_url"] = serde_json::json!("https://api.x.test/tenant-42/anthropic");
        let save: SaveProvider = serde_json::from_value(value).unwrap();

        let text = format!("{save:?}");

        assert!(!text.contains("sk-live-123"), "{text}");
        assert!(!text.contains("tenant-42"), "{text}");
        assert!(text.contains("https://api.x.test"), "{text}");
    }
}

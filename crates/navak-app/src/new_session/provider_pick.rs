//! Which provider and model a new session runs on, without the interface.
//!
//! The agent's own account is offered unless it is explicitly signed out.
//! Connected custom providers of the selected runtime offer one row per
//! model. Until the list arrives, only the agent's own account is available.
//!
//! The row chosen by default comes first: the engine's default provider
//! with its default model when that provider is offered, otherwise the own
//! sign-in.

use navak_core::model::AgentKind;
use navak_core::provider::{ProviderId, ProviderKind, ProviderStatus};
use navak_ipc::{ProviderInfo, ProviderList};

/// One row of the provider list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderOption {
    /// The custom provider; `None` for the agent's own sign-in.
    pub provider: Option<ProviderId>,
    /// The provider's name to show; empty for the own sign-in.
    pub name: String,
    /// The model to pass to `sessions.create`; `None`: the provider's own
    /// default.
    pub model: Option<String>,
    /// The model's name to show.
    pub model_name: Option<String>,
    /// The engine's default for new sessions.
    pub default: bool,
}

impl ProviderOption {
    /// The agent's own sign-in.
    pub fn own_sign_in(default: bool) -> Self {
        Self {
            provider: None,
            name: String::new(),
            model: None,
            model_name: None,
            default,
        }
    }
}

/// Whether `info` may run a new session of `agent`.
pub(super) fn offered(info: &ProviderInfo, agent: AgentKind) -> bool {
    matches!(agent, AgentKind::Claude | AgentKind::Codex)
        && info.kind == ProviderKind::Custom
        && info.id.is_custom()
        && info.runtime == agent
        && info.state.status == ProviderStatus::Connected
}

pub(super) fn own_signed_out(list: &ProviderList, agent: AgentKind) -> bool {
    list.providers.iter().any(|info| {
        info.id.builtin_agent() == Some(agent) && info.state.status == ProviderStatus::SignedOut
    })
}

/// The rows of a custom provider: one per model, its default model first;
/// one row on the provider's default when it lists no model.
fn rows_of(info: &ProviderInfo, default: bool) -> Vec<ProviderOption> {
    let row = |model: Option<String>, model_name: Option<String>| ProviderOption {
        provider: Some(info.id.clone()),
        name: info.name.clone(),
        model,
        model_name,
        default,
    };
    if info.models.is_empty() {
        return vec![row(info.default_model.clone(), info.default_model.clone())];
    }
    let mut rows: Vec<ProviderOption> = info
        .models
        .iter()
        .map(|model| {
            let shown = model
                .display_name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| model.value.clone());
            row(Some(model.value.clone()), Some(shown))
        })
        .collect();
    if let Some(at) = info
        .default_model
        .as_deref()
        .and_then(|wanted| rows.iter().position(|r| r.model.as_deref() == Some(wanted)))
    {
        let first = rows.remove(at);
        rows.insert(0, first);
    }
    rows
}

/// The rows offered for a new session of `agent`, the default first.
/// `list` is the engine's answer to `providers.list`; `None` when it is not
/// read: only the own sign-in then.
pub fn options(list: Option<&ProviderList>, agent: AgentKind) -> Vec<ProviderOption> {
    let Some(list) = list else {
        return vec![ProviderOption::own_sign_in(true)];
    };
    let custom_default = list.default.is_custom()
        && list
            .providers
            .iter()
            .any(|info| info.id == list.default && offered(info, agent));
    let mut rows = Vec::new();
    if !own_signed_out(list, agent) {
        rows.push(ProviderOption::own_sign_in(!custom_default));
    }
    for info in list.providers.iter().filter(|info| offered(info, agent)) {
        let is_default = custom_default && info.id == list.default;
        let provider_rows = rows_of(info, is_default);
        if is_default {
            // The default provider's rows go first, its default model on top.
            for (at, row) in provider_rows.into_iter().enumerate() {
                rows.insert(at, row);
            }
        } else {
            rows.extend(provider_rows);
        }
    }
    rows
}

/// Whether the user has a choice to make: more than the own sign-in.
pub fn has_choice(options: &[ProviderOption]) -> bool {
    options.iter().any(|option| option.provider.is_some())
}

#[cfg(test)]
mod tests {
    use navak_core::model::{AgentCapabilities, ModelInfo};
    use navak_core::provider::{LimitsData, ProviderState};

    use super::*;

    fn id(text: &str) -> ProviderId {
        ProviderId::parse(text).expect("a provider id")
    }

    fn model(value: &str) -> ModelInfo {
        ModelInfo {
            value: value.to_owned(),
            display_name: Some(format!("{value} shown")),
            resolved_model: None,
            description: None,
            effort_levels: Vec::new(),
        }
    }

    fn info(
        text: &str,
        kind: ProviderKind,
        runtime: AgentKind,
        status: ProviderStatus,
    ) -> ProviderInfo {
        ProviderInfo {
            id: id(text),
            name: format!("{text} name"),
            kind,
            runtime,
            compat: None,
            base_url: Some("https://relay.example.test/v1".to_owned()),
            has_key: true,
            key_version: (kind == ProviderKind::Custom).then(|| "0000000000000001".to_owned()),
            key_target: None,
            models: vec![model("small"), model("large")],
            default_model: Some("large".to_owned()),
            state: ProviderState {
                status,
                problem: None,
                checked_at: None,
                resume_at: None,
            },
            capabilities: AgentCapabilities::default(),
            limits: LimitsData::default(),
            reviewer: false,
            revision: 1,
            spec: None,
        }
    }

    fn custom(text: &str, status: ProviderStatus) -> ProviderInfo {
        info(text, ProviderKind::Custom, AgentKind::Claude, status)
    }

    fn list(default: &str, custom: Vec<ProviderInfo>) -> ProviderList {
        let mut providers = vec![
            info(
                "claude",
                ProviderKind::Builtin,
                AgentKind::Claude,
                ProviderStatus::Connected,
            ),
            info(
                "codex",
                ProviderKind::Builtin,
                AgentKind::Codex,
                ProviderStatus::Connected,
            ),
        ];
        providers.extend(custom);
        ProviderList {
            providers,
            default: id(default),
        }
    }

    fn shown(rows: &[ProviderOption]) -> Vec<(Option<&str>, Option<&str>, bool)> {
        rows.iter()
            .map(|row| {
                (
                    row.provider.as_ref().map(ProviderId::as_str),
                    row.model.as_deref(),
                    row.default,
                )
            })
            .collect()
    }

    #[test]
    fn an_unread_list_offers_the_own_sign_in_alone() {
        let rows = options(None, AgentKind::Claude);
        assert_eq!(shown(&rows), vec![(None, None, true)]);
        assert!(!has_choice(&rows));
    }

    #[test]
    fn two_providers_offer_each_model_and_the_own_sign_in_stays_default() {
        let list = list(
            "claude",
            vec![
                custom("p-one", ProviderStatus::Connected),
                custom("p-two", ProviderStatus::Connected),
            ],
        );
        let rows = options(Some(&list), AgentKind::Claude);
        assert_eq!(
            shown(&rows),
            vec![
                (None, None, true),
                (Some("p-one"), Some("large"), false),
                (Some("p-one"), Some("small"), false),
                (Some("p-two"), Some("large"), false),
                (Some("p-two"), Some("small"), false),
            ]
        );
        assert!(has_choice(&rows));
        assert_eq!(rows[1].model_name.as_deref(), Some("large shown"));
    }

    #[test]
    fn a_custom_default_comes_first_with_its_default_model() {
        let list = list(
            "p-two",
            vec![
                custom("p-one", ProviderStatus::Connected),
                custom("p-two", ProviderStatus::Connected),
            ],
        );
        let rows = options(Some(&list), AgentKind::Claude);
        assert_eq!(
            rows[0].provider.as_ref().map(ProviderId::as_str),
            Some("p-two")
        );
        assert_eq!(rows[0].model.as_deref(), Some("large"));
        assert!(rows[0].default);
        assert_eq!(rows[2].provider, None);
        assert!(!rows[2].default);
    }

    #[test]
    fn one_provider_without_models_is_one_row_on_its_default() {
        let mut one = custom("p-one", ProviderStatus::Connected);
        one.models.clear();
        let list = list("claude", vec![one]);
        let rows = options(Some(&list), AgentKind::Claude);
        assert_eq!(
            shown(&rows),
            vec![(None, None, true), (Some("p-one"), Some("large"), false)]
        );
    }

    #[test]
    fn an_unavailable_default_falls_back_to_the_own_sign_in() {
        let list = list(
            "p-one",
            vec![
                custom("p-one", ProviderStatus::SignedOut),
                custom("p-two", ProviderStatus::Unavailable),
            ],
        );
        let rows = options(Some(&list), AgentKind::Claude);
        assert_eq!(shown(&rows), vec![(None, None, true)]);
        assert!(!has_choice(&rows));
    }

    #[test]
    fn codex_offers_models_from_connected_codex_accounts() {
        let codex_runtime = info(
            "p-codex",
            ProviderKind::Custom,
            AgentKind::Codex,
            ProviderStatus::Connected,
        );
        let list = list(
            "claude",
            vec![custom("p-one", ProviderStatus::Connected), codex_runtime],
        );
        let rows = options(Some(&list), AgentKind::Codex);
        assert_eq!(
            shown(&rows),
            vec![
                (None, None, true),
                (Some("p-codex"), Some("large"), false),
                (Some("p-codex"), Some("small"), false),
            ]
        );
    }

    #[test]
    fn a_signed_out_codex_only_offers_its_connected_custom_account() {
        let mut list = list(
            "codex",
            vec![info(
                "p-api",
                ProviderKind::Custom,
                AgentKind::Codex,
                ProviderStatus::Connected,
            )],
        );
        for info in &mut list.providers {
            if info.id == ProviderId::builtin(AgentKind::Codex) {
                info.state.status = ProviderStatus::SignedOut;
            }
        }
        assert_eq!(
            shown(&options(Some(&list), AgentKind::Codex)),
            vec![
                (Some("p-api"), Some("large"), false),
                (Some("p-api"), Some("small"), false),
            ]
        );
    }

    #[test]
    fn rows_never_carry_the_address() {
        let list = list("claude", vec![custom("p-one", ProviderStatus::Connected)]);
        let rows = options(Some(&list), AgentKind::Claude);
        assert!(!format!("{rows:?}").contains("relay.example.test"));
    }
}

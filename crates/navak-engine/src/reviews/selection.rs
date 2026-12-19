//! Resolve both reviewers before the user confirms the cost of the run.

use crate::providers::launch::ReviewBinding;
use navak_core::model::{AgentKind, ModelInfo};
use navak_core::provider::{ProviderId, ProviderStatus};
use navak_ipc::{
    ErrorCode, ProviderInfo, ReviewEstimateQuery, ReviewProviders, ReviewerPick, RpcError,
};

#[derive(Debug, Clone)]
pub(super) struct Reviewer {
    pub(super) agent: AgentKind,
    pub(super) provider: ProviderId,
    pub(super) model: Option<String>,
    pub(super) binding: Option<ReviewBinding>,
}

impl Reviewer {
    fn pick(&self) -> ReviewerPick {
        ReviewerPick {
            provider: self.provider.clone(),
            model: self.model.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Reviewers {
    pub(super) a: Reviewer,
    pub(super) b: Reviewer,
}

impl Reviewers {
    pub(super) fn providers(&self) -> ReviewProviders {
        ReviewProviders {
            a: self.a.pick(),
            b: self.b.pick(),
            single_provider: self.a.provider == self.b.provider,
        }
    }

    pub(super) fn need_models(&self) -> bool {
        self.a.provider == self.b.provider && (self.a.model.is_none() || self.b.model.is_none())
    }

    /// On a single provider, prefer distinct models. Different aliases of the
    /// same resolved model still count as one. With a single model the second
    /// pass runs in a fresh context and the estimate still names its provider.
    pub(super) fn choose_models(&mut self, models: &[ModelInfo]) {
        fn identity(model: &ModelInfo) -> &str {
            model.resolved_model.as_deref().unwrap_or(&model.value)
        }
        let choose = |other: Option<&str>| {
            let other = other.map(|name| {
                models
                    .iter()
                    .find(|model| model.value == name)
                    .map_or(name, identity)
            });
            models
                .iter()
                .find(|model| {
                    navak_providers::valid_model_id(&model.value)
                        && (model.value != "default" || model.resolved_model.is_some())
                        && other != Some(identity(model))
                })
                .map(|model| model.value.clone())
        };
        if self.a.model.is_none() {
            self.a.model = choose(self.b.model.as_deref()).or_else(|| self.b.model.clone());
        }
        if self.b.model.is_none() {
            self.b.model = choose(self.a.model.as_deref()).or_else(|| self.a.model.clone());
        }
    }
}

fn unsupported(id: &ProviderId) -> RpcError {
    RpcError::new(
        ErrorCode::Unavailable,
        format!("provider `{id}` does not support a changes review in this engine"),
    )
}

pub(super) fn check_connected(
    provider: &ProviderId,
    status: ProviderStatus,
) -> Result<(), RpcError> {
    let reason = match status {
        ProviderStatus::Connected => return Ok(()),
        ProviderStatus::NotInstalled => "its CLI is not installed or was not found",
        ProviderStatus::SignedOut => "it is signed out",
        ProviderStatus::LimitReached => "its usage limit was reached",
        ProviderStatus::Unavailable | ProviderStatus::Unknown => "it is unavailable",
    };
    Err(RpcError::new(
        ErrorCode::Unavailable,
        format!("cannot review with {provider}: {reason}"),
    ))
}

/// Resolves both sides against the same catalog, before the owner sees the estimate.
pub(super) fn select(
    session: &ProviderId,
    session_model: Option<&str>,
    query: &ReviewEstimateQuery,
    catalog: &[ProviderInfo],
) -> Result<Reviewers, RpcError> {
    let picks = query.provider.as_ref();
    let pick_a = picks.and_then(|p| p.a.as_ref());
    let pick_b = picks.and_then(|p| p.b.as_ref());
    let requested = |pick: Option<&ReviewerPick>, legacy: Option<AgentKind>| {
        pick.cloned().or_else(|| {
            legacy.map(|agent| ReviewerPick {
                provider: ProviderId::builtin(agent),
                model: None,
            })
        })
    };
    let find = |id: &ProviderId| {
        catalog
            .iter()
            .find(|p| &p.id == id)
            .ok_or_else(|| unsupported(id))
    };
    let ready = |p: &ProviderInfo| {
        p.state.status == ProviderStatus::Connected
            && (p.id.builtin_agent().is_some()
                || p.spec.as_ref().is_some_and(|s| s.runtime() == p.runtime))
    };
    let automatic = |p: &ProviderInfo| ready(p) && (p.id.builtin_agent().is_some() || p.reviewer);
    let resolve = |info: &ProviderInfo, model: Option<String>| -> Result<Reviewer, RpcError> {
        check_connected(&info.id, info.state.status)?;
        if !ready(info) {
            return Err(unsupported(&info.id));
        }
        if model.as_deref().is_some_and(|m| {
            !navak_providers::valid_model_id(m)
                || info
                    .spec
                    .as_ref()
                    .is_some_and(|spec| !crate::providers::ops::offers(spec, m))
        }) {
            return Err(RpcError::bad_request("invalid or unavailable review model"));
        }
        Ok(Reviewer {
            agent: info.runtime,
            provider: info.id.clone(),
            model,
            binding: None,
        })
    };
    let a = if let Some(pick) = requested(pick_a, query.agent_a) {
        resolve(find(&pick.provider)?, pick.model)?
    } else {
        let preferred = find(session)?;
        if !ready(preferred) && session.builtin_agent().is_some() {
            let fallback = catalog.iter().find(|p| automatic(p)).unwrap_or(preferred);
            resolve(fallback, None)?
        } else {
            resolve(preferred, session_model.map(str::to_owned))?
        }
    };
    let other = catalog
        .iter()
        .filter(|p| p.id != a.provider && automatic(p) && (!a.provider.is_custom() || p.reviewer))
        .min_by_key(|p| !p.reviewer);
    let b = if let Some(pick) = requested(pick_b, query.agent_b) {
        if pick.provider == a.provider
            && pick_a.is_none()
            && pick_b.is_none()
            && (query.agent_a.is_some() || other.is_some())
        {
            return Err(RpcError::bad_request("agent_b must differ from agent_a"));
        }
        resolve(find(&pick.provider)?, pick.model)?
    } else {
        resolve(other.unwrap_or(find(&a.provider)?), None)?
    };
    Ok(Reviewers { a, b })
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::model::SessionId;
    use navak_ipc::ReviewPicks;

    fn query() -> ReviewEstimateQuery {
        ReviewEstimateQuery {
            session_id: SessionId("session".to_owned()),
            target: None,
            base: None,
            agent_a: None,
            agent_b: None,
            timeout_seconds: None,
            provider: None,
        }
    }

    fn choose(
        session: &ProviderId,
        model: Option<&str>,
        query: &ReviewEstimateQuery,
        status: impl Fn(AgentKind) -> ProviderStatus,
    ) -> Result<Reviewers, RpcError> {
        let catalog: Vec<ProviderInfo> = [AgentKind::Claude, AgentKind::Codex].into_iter().map(|agent| serde_json::from_value(serde_json::json!({
            "id": agent.as_str(), "name": agent.as_str(), "kind": "builtin", "runtime": agent, "state":{"status":status(agent)}, "reviewer":agent == AgentKind::Codex
        })).unwrap()).collect();
        select(session, model, query, &catalog)
    }

    fn pick(provider: &str, model: Option<&str>) -> ReviewerPick {
        ReviewerPick {
            provider: ProviderId::parse(provider).unwrap(),
            model: model.map(str::to_owned),
        }
    }

    fn model(value: &str, resolved: Option<&str>) -> ModelInfo {
        ModelInfo {
            value: value.to_owned(),
            resolved_model: resolved.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn two_connected_providers_should_review_on_separate_accounts() {
        let starting = ProviderId::builtin(AgentKind::Codex);
        let chosen = choose(&starting, Some("model-a"), &query(), |_| {
            ProviderStatus::Connected
        })
        .unwrap();
        assert_eq!(
            chosen.providers(),
            ReviewProviders {
                a: pick("codex", Some("model-a")),
                b: pick("claude", None),
                single_provider: false
            }
        );
        assert!(!chosen.need_models());
    }

    #[test]
    fn one_connected_provider_should_switch_models_and_report_the_shared_account() {
        let starting = ProviderId::builtin(AgentKind::Claude);
        for connected in [AgentKind::Claude, AgentKind::Codex] {
            let mut chosen = choose(&starting, None, &query(), |agent| {
                if agent == connected {
                    ProviderStatus::Connected
                } else {
                    ProviderStatus::NotInstalled
                }
            })
            .unwrap();
            assert!(chosen.need_models());
            chosen.choose_models(&[
                model("default", Some("model-a")),
                model("alias", Some("model-a")),
                model("model-b", None),
            ]);
            assert_eq!(
                chosen.providers(),
                ReviewProviders {
                    a: pick(connected.as_str(), Some("default")),
                    b: pick(connected.as_str(), Some("model-b")),
                    single_provider: true,
                }
            );
        }
    }

    #[test]
    fn single_model_should_be_identified_on_both_passes() {
        let mut chosen = choose(
            &ProviderId::builtin(AgentKind::Claude),
            None,
            &query(),
            |agent| {
                if agent == AgentKind::Claude {
                    ProviderStatus::Connected
                } else {
                    ProviderStatus::SignedOut
                }
            },
        )
        .unwrap();
        chosen.choose_models(&[model("only", None)]);
        let providers = chosen.providers();
        assert!(providers.single_provider);
        assert_eq!(providers.a, pick("claude", Some("only")));
        assert_eq!(providers.b, providers.a);
    }

    #[test]
    fn unavailable_explicit_choice_on_either_side_should_never_switch_accounts() {
        let starting = ProviderId::builtin(AgentKind::Claude);
        for side_a in [true, false] {
            let selected = pick("codex", None);
            let mut q = query();
            q.provider = Some(ReviewPicks {
                a: side_a.then_some(selected.clone()),
                b: (!side_a).then_some(selected),
            });
            for unavailable in [
                ProviderStatus::NotInstalled,
                ProviderStatus::SignedOut,
                ProviderStatus::LimitReached,
            ] {
                let err = choose(&starting, None, &q, |agent| {
                    if agent == AgentKind::Codex {
                        unavailable
                    } else {
                        ProviderStatus::Connected
                    }
                })
                .unwrap_err();
                assert_eq!(err.code, ErrorCode::Unavailable);
                assert!(err.message.contains("codex"));
            }
        }
    }

    #[test]
    fn a_custom_session_or_explicit_custom_pick_should_never_use_a_builtin_sign_in() {
        let starting = ProviderId::parse("p-remote").unwrap();
        let err = choose(&starting, None, &query(), |_| ProviderStatus::Connected).unwrap_err();
        assert_eq!(err.code, ErrorCode::Unavailable);

        let mut q = query();
        q.agent_b = Some(AgentKind::Codex);
        q.provider = Some(ReviewPicks {
            a: None,
            b: Some(pick("p-remote", Some("model"))),
        });
        let err = choose(&ProviderId::builtin(AgentKind::Claude), None, &q, |_| {
            ProviderStatus::Connected
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unavailable);
        assert!(err.message.contains("p-remote"));
    }

    #[test]
    fn explicit_picks_should_take_precedence_and_keep_the_chosen_models() {
        let mut q = query();
        q.agent_a = Some(AgentKind::Claude);
        q.provider = Some(ReviewPicks {
            a: Some(pick("codex", Some("one"))),
            b: Some(pick("codex", Some("two"))),
        });
        let chosen = choose(&ProviderId::builtin(AgentKind::Claude), None, &q, |_| {
            ProviderStatus::Connected
        })
        .unwrap();
        assert!(!chosen.need_models());
        assert_eq!(
            chosen.providers(),
            ReviewProviders {
                a: pick("codex", Some("one")),
                b: pick("codex", Some("two")),
                single_provider: true
            }
        );
    }
}

//! The disclosure joins the local provider catalog and limit reports by account.

use navak_core::model::{AgentKind, Timestamp};
use navak_core::provider::{ProviderId, ProviderKind, ProviderStatus};
use navak_ipc::AgentLimits;

use super::{AccountRow, LimitsBoard, account_row, agent_order, strings::LimitsStrings, words};
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};

#[derive(Debug)]
pub(super) struct Provider {
    id: ProviderId,
    name: String,
    agent: AgentKind,
    show_empty: bool,
}

pub(super) fn custom_id(limits: &AgentLimits) -> Option<&ProviderId> {
    limits.provider.as_ref().map(|p| &p.provider)
}

impl Provider {
    fn matches(&self, limits: &AgentLimits) -> bool {
        match custom_id(limits) {
            Some(id) => self.id == *id,
            None => self.id.as_str() == limits.agent.as_str(),
        }
    }
}

pub(super) struct ProviderRow {
    pub name: String,
    pub agent: AgentKind,
    pub custom: bool,
    pub limits: Option<AccountRow>,
}

impl LimitsBoard {
    pub(super) fn has_disclosure_rows(&self) -> bool {
        let Some(catalog) = &self.catalog else {
            return !self.accounts.is_empty();
        };
        self.accounts.iter().any(|a| a.limits.provider.is_none())
            || catalog.iter().any(|p| {
                (self.loaded && p.show_empty) || self.accounts.iter().any(|a| p.matches(&a.limits))
            })
    }

    pub(super) fn read_catalog(&mut self) -> Option<PanelRequest> {
        if !self.open {
            return None;
        }
        self.next_request += 1;
        let request = RequestId(super::LIMITS_REQUESTS + self.next_request);
        self.catalog_read = Some(request);
        Some(PanelRequest {
            request,
            op: PanelOp::ProvidersList,
        })
    }

    pub(super) fn take_catalog(&mut self, reply: Result<PanelReply, ActionError>) {
        self.catalog_read = None;
        self.catalog_failed = false;
        match reply {
            Ok(PanelReply::Providers(list)) => {
                self.catalog = Some(
                    list.providers
                        .into_iter()
                        .map(|p| Provider {
                            show_empty: p.kind != ProviderKind::Builtin
                                || matches!(
                                    p.state.status,
                                    ProviderStatus::Connected | ProviderStatus::LimitReached
                                ),
                            id: p.id,
                            name: p.name,
                            agent: p.runtime,
                        })
                        .collect(),
                );
            }
            Ok(PanelReply::ProvidersRefused(crate::providers::ProviderRefusal::Unsupported)) => {
                self.catalog = None;
            }
            _ => self.catalog_failed = true,
        }
    }

    pub(super) fn provider_rows(&self, s: &LimitsStrings, now: Timestamp) -> Vec<ProviderRow> {
        let mut rows = Vec::new();
        for account in &self.accounts {
            let limits = &account.limits;
            let custom = custom_id(limits);
            let listed = self
                .catalog
                .as_deref()
                .unwrap_or_default()
                .iter()
                .find(|p| p.matches(limits));
            if custom.is_some() && self.catalog.is_some() && listed.is_none() {
                // Its last report may outlive a deleted provider.
                continue;
            }
            let mut name = listed
                .map(|p| p.name.as_str())
                .unwrap_or_else(|| {
                    custom.map_or_else(|| words::agent(s, limits.agent), ProviderId::as_str)
                })
                .to_owned();
            if let Some(profile) = super::named_profile(limits) {
                name.push_str(" · ");
                name.push_str(profile);
            }
            let reported = limits
                .provider
                .as_ref()
                .is_none_or(|p| p.data.is_reported())
                && (!limits.windows.is_empty()
                    || limits.queue_held
                    || limits.rejection.is_some()
                    || limits.state != navak_core::limits::LimitState::Normal);
            rows.push(ProviderRow {
                name,
                agent: limits.agent,
                custom: custom.is_some(),
                limits: reported.then(|| account_row(account, now)),
            });
        }
        if let Some(catalog) = &self.catalog {
            for provider in catalog.iter().filter(|p| p.show_empty) {
                if !self.accounts.iter().any(|a| provider.matches(&a.limits)) {
                    rows.push(ProviderRow {
                        name: provider.name.clone(),
                        agent: provider.agent,
                        custom: provider.id.is_custom(),
                        limits: None,
                    });
                }
            }
        } else {
            for agent in self.silent_agents() {
                rows.push(ProviderRow {
                    name: words::agent(s, agent).to_owned(),
                    agent,
                    custom: false,
                    limits: None,
                });
            }
        }
        rows.sort_by_key(|row| (row.custom, agent_order(row.agent)));
        rows
    }
}

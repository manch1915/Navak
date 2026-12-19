//! Changing MCP servers and profiles while sessions run: the `mcp.server.*`,
//! `mcp.profile.*` and `mcp.session.profile` methods, and how each running
//! session gets the change.
//!
//! Each agent process is given one gateway address per server of its profile
//! when it starts (Claude Code in its `--mcp-config` file, Codex as `-c`
//! overrides); the gateway behind those addresses follows edits at once (see
//! `navak_mcp::Gateway::reload`). What the agent itself sees:
//!
//! - **Claude Code** re-reads a server's lists when the gateway sends
//!   `notifications/tools/list_changed`: a server whose definition changed, or
//!   that left or rejoined its profile, is live. A server whose address it was
//!   never given cannot reach it while it runs: its process is replaced before
//!   the next turn (`SessionManager::replace_for_mcp`).
//! - **Codex** refreshes tool lists on that notification only behind an
//!   unreleased feature flag (`mcp_tool_list_changed`, off by default), so any
//!   change of its servers replaces its process before the next turn.
//!
//! A replaced process resumes the same conversation; the running turn
//! finishes first and the queue waits for the new process. Servers a session
//! lost refuse its calls at once, before any replacement.

use std::collections::BTreeMap;

use navak_core::model::{AgentKind, SessionId, SessionSettings};
use navak_ipc::{
    ErrorCode, Event, McpApply, McpConfigApplied, McpProfileRemove, McpProfileSet,
    McpReloadSummary, McpServerRemove, McpServerSave, McpSessionApplied, McpSessionProfile,
    RpcError,
};
use navak_mcp::{ClientChange, ConfigEdit};
use navak_store::SessionFilter;

use crate::handler::{EngineHandler, sessions_error};
use crate::mcp::{Applied, EditOptions};

/// Sessions read per page when looking for users of a profile.
const PAGE: u32 = 500;
/// Most session names an error lists.
const NAMED: usize = 5;

impl EngineHandler {
    /// `mcp.server.add` and `mcp.server.update`.
    pub(crate) async fn mcp_save_server(
        &self,
        save: McpServerSave,
        create: bool,
    ) -> Result<McpConfigApplied, RpcError> {
        let McpServerSave {
            spec,
            secrets,
            base,
            keep_rules,
            keep_secrets,
        } = save;
        let options = EditOptions {
            base,
            secrets,
            keep_rules,
            keep_secrets,
            rules_naming: self.rules_naming(&spec.name),
        };
        let edit = if create {
            ConfigEdit::AddServer(spec)
        } else {
            ConfigEdit::UpdateServer(spec)
        };
        let applied = self.mcp.edit(edit, options).await?;
        Ok(self.announce_mcp(applied, Vec::new()).await)
    }

    /// `mcp.server.remove`.
    pub(crate) async fn mcp_remove_server(
        &self,
        remove: McpServerRemove,
    ) -> Result<McpConfigApplied, RpcError> {
        let applied = self
            .mcp
            .edit(
                ConfigEdit::RemoveServer(remove.server),
                EditOptions {
                    base: remove.base,
                    ..EditOptions::default()
                },
            )
            .await?;
        Ok(self.announce_mcp(applied, Vec::new()).await)
    }

    /// `mcp.profile.set`.
    pub(crate) async fn mcp_set_profile(
        &self,
        set: McpProfileSet,
    ) -> Result<McpConfigApplied, RpcError> {
        let applied = self
            .mcp
            .edit(
                ConfigEdit::SetProfile(set.profile),
                EditOptions {
                    base: set.base,
                    ..EditOptions::default()
                },
            )
            .await?;
        Ok(self.announce_mcp(applied, Vec::new()).await)
    }

    /// `mcp.profile.remove`: refused for the default profile and for a
    /// profile any session, running or not, archived or not, is on, or is
    /// being created on or moved to. A session whose profile is gone could not
    /// start again with its servers.
    pub(crate) async fn mcp_remove_profile(
        &self,
        remove: McpProfileRemove,
    ) -> Result<McpConfigApplied, RpcError> {
        // Held while the users are counted and the file is written: a session
        // takes the same lock to check a profile before it is stored with it
        // (`Mcp::use_profile`).
        let guard = self.mcp.edits().await;
        if remove.name == self.mcp.default_profile() {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!(
                    "{:?} is the profile of new sessions (`[mcp] default_profile` in config.toml); \
                     choose another default first",
                    remove.name
                ),
            ));
        }
        if self.mcp.profile_in_use(&remove.name) {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!(
                    "a session is being created on or moved to profile {:?} right now; try again \
                     once it is done",
                    remove.name
                ),
            ));
        }
        let users = self.sessions_on_profile(&remove.name).await?;
        if !users.is_empty() {
            let named: Vec<&str> = users.iter().take(NAMED).map(String::as_str).collect();
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!(
                    "{} session(s) use profile {:?} ({}{}); move them to another profile first \
                     (`mcp.session.profile`)",
                    users.len(),
                    remove.name,
                    named.join(", "),
                    if users.len() > NAMED { ", ..." } else { "" }
                ),
            ));
        }
        let fingerprint = self
            .mcp
            .stage_edit(
                &guard,
                ConfigEdit::RemoveProfile(remove.name),
                EditOptions {
                    base: remove.base,
                    ..EditOptions::default()
                },
            )
            .await?;
        drop(guard);
        let applied = self.mcp.apply(fingerprint).await?;
        Ok(self.announce_mcp(applied, Vec::new()).await)
    }

    /// `mcp.session.profile`: stores the session's profile and moves its
    /// running process, if any, to it.
    pub(crate) async fn mcp_session_profile(
        &self,
        params: McpSessionProfile,
    ) -> Result<McpSessionApplied, RpcError> {
        // The profile cannot be removed from its check until the session is stored with it.
        let profile = self.mcp.use_profile(&params.profile).await?;
        self.manager
            .configure(
                &params.session_id,
                SessionSettings {
                    mcp_profile: Some(params.profile.clone()),
                    ..SessionSettings::default()
                },
            )
            .await
            .map_err(sessions_error)?;
        let generation = profile.generation();
        drop(profile);
        self.session_profile_live(&params.session_id, &params.profile, generation)
            .await
    }

    /// Moves the running process of a session whose stored profile just
    /// changed to that profile, once the gateway has the configuration the
    /// profile was checked in (`generation`). An asleep session gets it at its
    /// next start. Runs without the edits lock.
    pub(crate) async fn session_profile_live(
        &self,
        session: &SessionId,
        profile: &str,
        generation: u64,
    ) -> Result<McpSessionApplied, RpcError> {
        self.mcp.applied_through(generation).await;
        let changes = self
            .mcp
            .set_session_profile(session.as_str(), profile)
            .await?;
        let mut applied = self.apply_to_sessions(changes).await;
        Ok(applied.pop().unwrap_or_else(|| McpSessionApplied {
            session_id: session.clone(),
            profile: profile.to_owned(),
            added: Vec::new(),
            removed: Vec::new(),
            changed: Vec::new(),
            apply: McpApply::NextStart,
        }))
    }

    /// Takes the sessions along with an applied change of `mcp.toml` and
    /// announces it (`mcp.config.changed`) before the caller answers.
    pub(crate) async fn announce_mcp(
        &self,
        applied: Applied,
        held: Vec<navak_ipc::McpHeldServer>,
    ) -> McpConfigApplied {
        let Applied {
            fingerprint,
            report,
        } = applied;
        let sessions = self.apply_to_sessions(report.clients.clone()).await;
        let done = McpConfigApplied {
            fingerprint: fingerprint.to_string(),
            reload: summary_of(&report, held, &fingerprint),
            sessions,
        };
        self.mcp
            .publish(&Event::McpConfigChanged(Box::new(done.clone())));
        done
    }

    /// What each running session does with a change of its servers: nothing
    /// more where its agent follows the gateway's notifications, a new
    /// process before the next turn where it cannot (see the module
    /// documentation). Announces each session's view.
    async fn apply_to_sessions(&self, changes: Vec<ClientChange>) -> Vec<McpSessionApplied> {
        // One entry per session, even if it held more than one credential.
        let mut merged: BTreeMap<String, (ClientChange, Vec<ClientChange>)> = BTreeMap::new();
        for change in changes {
            match merged.get_mut(&change.client) {
                Some((known, all)) => {
                    known.added.extend(change.added.iter().cloned());
                    known.removed.extend(change.removed.iter().cloned());
                    known.changed.extend(change.changed.iter().cloned());
                    all.push(change);
                }
                None => {
                    merged.insert(change.client.clone(), (change.clone(), vec![change]));
                }
            }
        }
        let mut applied = Vec::new();
        for (client, (change, all)) in merged {
            let id = SessionId(client);
            let codex = matches!(
                self.manager.session(&id).await,
                Ok(session) if session.agent == AgentKind::Codex
            );
            let restart = all.iter().any(|one| {
                needs_new_process(one, codex, self.mcp.is_latest(&one.client, one.grant))
            });
            let apply = if restart {
                match self.manager.replace_for_mcp(&id).await {
                    Ok(true) => McpApply::NextTurn,
                    Ok(false) => McpApply::NextStart,
                    Err(err) => {
                        tracing::warn!(session = %id, error = %err, "could not schedule a new process for changed MCP servers");
                        McpApply::NextStart
                    }
                }
            } else {
                McpApply::Live
            };
            let view = self.mcp.update_view(&change, apply == McpApply::NextTurn);
            self.mcp.publish(&Event::McpSessionView(view));
            tracing::info!(
                session = %id,
                profile = %change.profile,
                added = change.added.len(),
                removed = change.removed.len(),
                changed = change.changed.len(),
                ?apply,
                "MCP servers of a running session changed"
            );
            applied.push(McpSessionApplied {
                session_id: id,
                profile: change.profile,
                added: change.added,
                removed: change.removed,
                changed: change.changed,
                apply,
            });
        }
        applied
    }

    /// Ids of the owner's tool rules that allow `server` by name. Tool rules
    /// allow MCP servers by name, not by program: a change that gives the name
    /// another program would carry them over unnoticed (see `Mcp::edit_locked`
    /// and `Mcp::reload`).
    pub(crate) fn rules_naming(&self, server: &navak_core::mcp::ServerName) -> Vec<String> {
        rules_naming(&self.tool_rules, server)
    }

    /// Ids of every session, archived or not, stored with `profile`.
    async fn sessions_on_profile(&self, profile: &str) -> Result<Vec<String>, RpcError> {
        let mut users = Vec::new();
        let mut offset = 0;
        loop {
            let page = self
                .manager
                .sessions(SessionFilter {
                    limit: PAGE,
                    offset,
                    ..SessionFilter::default()
                })
                .await
                .map_err(sessions_error)?;
            let count = u32::try_from(page.len()).unwrap_or(u32::MAX);
            users.extend(
                page.into_iter()
                    .filter(|session| session.mcp_profile.as_deref() == Some(profile))
                    .map(|session| session.id.0),
            );
            if count < PAGE {
                return Ok(users);
            }
            offset = offset.saturating_add(PAGE);
        }
    }
}

/// Ids of the owner's tool rules in `tool_rules` that allow `server` by
/// name; built-in rules and a bare `*` do not count.
pub(crate) fn rules_naming(
    tool_rules: &crate::tool_rules::ToolRules,
    server: &navak_core::mcp::ServerName,
) -> Vec<String> {
    tool_rules
        .policy()
        .rules()
        .iter()
        .filter(|rule| rule.source != navak_outbox::Source::Builtin)
        .filter(|rule| rule.allows_mcp_server_by_name(server.as_str()))
        .map(|rule| rule.id.clone())
        .collect()
}

/// Whether the agent of a running session needs a new process to see a
/// change of its servers: a server whose address it was never given, or, for
/// Codex, any change. Not when a newer process of the session already started
/// (`latest` false): it got its servers from the new configuration.
pub(crate) fn needs_new_process(change: &ClientChange, codex: bool, latest: bool) -> bool {
    let view_changed =
        !(change.added.is_empty() && change.removed.is_empty() && change.changed.is_empty());
    latest && (!change.needs_restart.is_empty() || (codex && view_changed))
}

/// The protocol's summary of a gateway reload.
pub(crate) fn summary_of(
    report: &navak_mcp::ReloadReport,
    held: Vec<navak_ipc::McpHeldServer>,
    fingerprint: &navak_mcp::ConfigFingerprint,
) -> McpReloadSummary {
    McpReloadSummary {
        added: report.added.clone(),
        removed: report.removed.clone(),
        changed: report.changed.clone(),
        unchanged: report.unchanged.clone(),
        held,
        fingerprint: Some(fingerprint.to_string()),
    }
}

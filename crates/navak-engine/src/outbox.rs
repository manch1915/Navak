//! The outbox in the engine: the `outbox.*` methods, the events, and the API the
//! engine's own parts use to put an action in the outbox and to send an approved one.
//!
//! Only the engine creates entries ([`Outbox::enqueue`]); the protocol can list, read,
//! decide and edit them, never create one. The state machine and its table live in
//! `navak_core::outbox`, the atomic steps in `navak_store`: this module adds the clock,
//! the expiry of entries that waited too long, and the events, published before the
//! answer to the call that caused them.
//!
//! The text and the recipient of an entry never reach the log: only ids, classes and
//! counts do.

use std::ffi::OsString;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use navak_core::model::Timestamp;
use navak_core::outbox::{
    NewOutboxEntry, OUTBOX_PENDING_TTL_MS, OutboxActor, OutboxEntry, OutboxFailure, OutboxLimit,
    OutboxMcpCall, OutboxResult, OutboxShell, OutboxState, OutboxStep, is_outbox_key,
};
use navak_ipc::{
    DEFAULT_OUTBOX_LIMIT, DecideOutbox, EditOutbox, ErrorCode, Event, MAX_OUTBOX_LIMIT,
    OutboxDecided, OutboxDecision, OutboxDetail, OutboxPage, OutboxQuery, RetryOutbox, RpcError,
};
use navak_store::{McpDedupe, OutboxChange, OutboxFilter, Store};
use tokio::sync::mpsc;

use crate::handler::store_error;
use crate::secrets::Masking;
use crate::tool_rules::ToolRules;

type Publish = Arc<dyn Fn(&Event) + Send + Sync>;

/// The outbox for the engine. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Outbox {
    store: Store,
    publish: Publish,
    /// Where the ids of newly approved entries go: the sender (`outbox_exec`). Unset
    /// until the sender starts; an approval before that is picked up by its start.
    approved: Arc<OnceLock<mpsc::UnboundedSender<String>>>,
    /// The engine's masking: what a person typed into the arguments of an MCP call is
    /// masked before it is shown (refused when the rules did not load), and the sender
    /// masks the output it keeps with the same known values.
    masking: Masking,
    /// The owner's tool rules, read again before an entry is approved, sent or retried.
    /// Unset (tests without rules): nothing is denied at that point.
    tool_rules: Arc<OnceLock<ToolRules>>,
    /// Variables added to the environment of the git commands that pin a held push, and the
    /// folder their git folders are made in; the sender's own (`SendSettings::env`,
    /// `SendSettings::work_dir`), so both read the repository the same way.
    git_env: Arc<OnceLock<GitSetup>>,
}

/// The environment and the work folder of the git commands that pin a held push.
type GitSetup = (Vec<(OsString, OsString)>, std::path::PathBuf);

impl std::fmt::Debug for Outbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Outbox").finish_non_exhaustive()
    }
}

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn changed(entry: &OutboxEntry) -> Event {
    Event::OutboxChanged {
        entry: Box::new(entry.clone()),
    }
}

impl Outbox {
    /// An outbox with a set of known values of its own (tests).
    #[cfg(test)]
    pub(crate) fn with_publish(store: Store, publish: Publish) -> Self {
        Self::new(store, publish, Masking::detached())
    }

    pub(crate) fn new(store: Store, publish: Publish, masking: Masking) -> Self {
        Self {
            store,
            publish,
            approved: Arc::new(OnceLock::new()),
            masking,
            tool_rules: Arc::new(OnceLock::new()),
            git_env: Arc::new(OnceLock::new()),
        }
    }

    /// The engine's masking.
    pub(crate) fn masking(&self) -> &Masking {
        &self.masking
    }

    /// Commit the pinned card and announce its first creation, even if the caller disconnects.
    pub(crate) async fn hold_preview(
        &self,
        new: NewOutboxEntry,
        target: navak_store::PreviewTarget,
    ) -> Result<navak_ipc::PreviewReviewReply, RpcError> {
        self.hold_card(new, move |db, card| db.enqueue_preview_card(card, &target))
            .await
    }

    pub(crate) async fn hold_card(
        &self,
        mut new: NewOutboxEntry,
        insert: impl FnOnce(
            &mut navak_store::Db,
            &NewOutboxEntry,
        ) -> navak_store::Result<(OutboxEntry, bool)>
        + Send
        + 'static,
    ) -> Result<navak_ipc::protocol::outbox::HeldCard, RpcError> {
        new.created_at = now_ms();
        let outbox = self.clone();
        tokio::spawn(async move {
            let (entry, created) = outbox
                .store
                .call(move |db| insert(db, &new))
                .await
                .map_err(|err| {
                    let code = if matches!(
                        err,
                        navak_store::Error::PreviewCardMismatch
                            | navak_store::Error::ArtifactPublicationMismatch
                            | navak_store::Error::PluginSendDenied
                    ) {
                        ErrorCode::Conflict
                    } else {
                        store_error(err).code
                    };
                    RpcError::new(code, "could not hold the selected action")
                })?;
            let reply = navak_ipc::protocol::outbox::HeldCard {
                id: entry.id.clone(),
                revision: entry.revision,
            };
            if created {
                outbox.emit(Event::OutboxAdded {
                    entry: Box::new(entry),
                });
            }
            Ok(reply)
        })
        .await
        .map_err(|_| RpcError::internal("outbox worker failed"))?
    }

    /// The owner's tool rules every entry is checked against again before it is approved,
    /// sent or retried. Only the first call counts.
    pub(crate) fn set_tool_rules(&self, rules: ToolRules) {
        let _ = self.tool_rules.set(rules);
    }

    /// Variables added to the environment of git when a held push is pinned, and the folder
    /// the engine makes its git folders in. Only the first call counts.
    pub(crate) fn set_git_env(&self, env: Vec<(OsString, OsString)>, work_dir: std::path::PathBuf) {
        let _ = self.git_env.set((env, work_dir));
    }

    /// Sends the id of every entry approved from now on to `sender`. Only the first call
    /// counts.
    pub(crate) fn on_approved(&self, sender: mpsc::UnboundedSender<String>) {
        let _ = self.approved.set(sender);
    }

    /// The ids of the entries approved and not yet being sent, oldest first.
    pub(crate) async fn approved_ids(&self) -> Result<Vec<String>, RpcError> {
        self.store
            .call(|db| db.outbox_ids_to_send())
            .await
            .map_err(store_error)
    }

    /// The shell a command entry was written for.
    pub(crate) async fn shell_of(&self, id: String) -> Result<Option<OutboxShell>, RpcError> {
        self.store
            .call(move |db| db.outbox_shell(&id))
            .await
            .map_err(store_error)
    }

    /// At engine start, before any client: durable reply receipts finish their sends,
    /// other in-flight entries fail as interrupted and old pending entries expire.
    pub(crate) async fn recover(&self) {
        let at = now_ms();
        let result = self
            .store
            .call(move |db| {
                let interrupted = db.recover_outbox(at)?;
                let expired = db.expire_outbox(at.saturating_sub(OUTBOX_PENDING_TTL_MS), at)?;
                Ok((interrupted, expired))
            })
            .await;
        match result {
            Ok((interrupted, expired)) => {
                for entry in &interrupted {
                    tracing::warn!(
                        entry = %entry.id,
                        class = %entry.class,
                        "outbox: the previous engine stopped while sending; marked failed, check by hand"
                    );
                }
                if !expired.is_empty() {
                    tracing::info!(count = expired.len(), "outbox: waiting entries expired");
                }
            }
            Err(err) => tracing::error!(error = %err, "outbox: recovery at start failed"),
        }
    }

    /// Puts a call of an MCP tool held at the gateway in the outbox, unless the same call
    /// of the same session is there already ([`McpDedupe`]): then that entry comes back with
    /// `false`, in whatever state it is, and nothing is published.
    pub(crate) async fn enqueue_mcp(
        &self,
        new: NewOutboxEntry,
        call: OutboxMcpCall,
        dedupe: McpDedupe,
    ) -> Result<(OutboxEntry, bool), RpcError> {
        let (entry, created) = self
            .store
            .call(move |db| db.enqueue_mcp_outbox(&new, &call, &dedupe))
            .await
            .map_err(store_error)?;
        if created {
            tracing::info!(entry = %entry.id, class = %entry.class, "outbox: a call of an MCP tool waits for a decision");
            self.emit(Event::OutboxAdded {
                entry: Box::new(entry.clone()),
            });
        }
        Ok((entry, created))
    }

    /// The MCP call an entry holds, as it is sent; none for an entry that is not one.
    pub(crate) async fn mcp_call_of(&self, id: String) -> Result<Option<OutboxMcpCall>, RpcError> {
        self.store
            .call(move |db| db.outbox_mcp_call(&id))
            .await
            .map_err(store_error)
    }

    /// Puts an action in the outbox. The same idempotency key again returns the first
    /// entry and `false`, and publishes nothing.
    #[cfg(test)]
    pub(crate) async fn enqueue(
        &self,
        new: NewOutboxEntry,
    ) -> Result<(OutboxEntry, bool), RpcError> {
        self.enqueue_with(new, None).await
    }

    pub(crate) async fn enqueue_reply(
        &self,
        new: NewOutboxEntry,
        reply: navak_store::StoredReply,
        previous: String,
        pin: Option<(u32, String)>,
    ) -> Result<String, RpcError> {
        let held = self
            .store
            .call(move |db| {
                db.hold_reply(
                    &new,
                    &reply,
                    &previous,
                    pin.as_ref().map(|(r, p)| (*r, p.as_str())),
                )
            })
            .await
            .map_err(store_error)?;
        let (entry, created) = held.ok_or_else(|| {
            RpcError::new(
                ErrorCode::Conflict,
                "the reply or its route changed during approval",
            )
        })?;
        if created {
            self.emit(Event::OutboxAdded {
                entry: Box::new(entry.clone()),
            });
        }
        Ok(entry.id)
    }

    /// Puts a command line written for `shell` in the outbox; the shell stays with the
    /// entry, and only an entry that names its shell is ever run.
    ///
    /// A push is pinned first: where it goes (the addresses, the commits and where they land,
    /// the repository) is read now, shown as its recipient and kept with it; the sender runs
    /// it only while the repository still says the same. A push Navak will not send shows
    /// why as its recipient.
    pub(crate) async fn enqueue_command(
        &self,
        mut new: NewOutboxEntry,
        shell: navak_outbox::Shell,
    ) -> Result<(OutboxEntry, bool), RpcError> {
        let pin = if new.class == navak_outbox::Class::GitPush.name() {
            let (text, recipient) =
                pin_and_recipient(self.read_pin(&new.text, shell, new.cwd.clone()).await);
            new.recipient = recipient;
            Some(text)
        } else {
            None
        };
        // Any other command: the files it sends, as they are now.
        let payload = match &pin {
            Some(_) => None,
            None => self.read_payload(&new.text, shell, new.cwd.clone()).await,
        };
        if let Some((_, note)) = &payload {
            new.recipient = with_note(&new.recipient, note);
        }
        let shell = match shell {
            navak_outbox::Shell::Posix => OutboxShell::Posix,
            navak_outbox::Shell::Cmd => OutboxShell::Cmd,
            navak_outbox::Shell::PowerShell => OutboxShell::PowerShell,
        };
        let Some(text) = pin else {
            let Some((payload, _)) = payload else {
                return self.enqueue_with(new, Some(shell)).await;
            };
            let (entry, created) = self
                .store
                .call(move |db| {
                    let (entry, created) = db.enqueue_outbox_with_shell(&new, Some(shell))?;
                    if !created {
                        return Ok((entry, false));
                    }
                    let entry =
                        db.pin_outbox_payload(&entry.id, &payload, &new.recipient, false)?;
                    Ok((entry, true))
                })
                .await
                .map_err(store_error)?;
            if created {
                tracing::info!(entry = %entry.id, class = %entry.class, "outbox: action waits for a decision");
                self.emit(Event::OutboxAdded {
                    entry: Box::new(entry.clone()),
                });
            }
            return Ok((entry, created));
        };
        let (entry, created) = self
            .store
            .call(move |db| {
                let (entry, created) = db.enqueue_outbox_with_shell(&new, Some(shell))?;
                if !created {
                    return Ok((entry, false));
                }
                let entry =
                    db.pin_outbox_push_revision(&entry.id, entry.revision, &text, &new.recipient)?;
                Ok((entry, true))
            })
            .await
            .map_err(store_error)?;
        if created {
            tracing::info!(entry = %entry.id, class = %entry.class, "outbox: action waits for a decision");
            self.emit(Event::OutboxAdded {
                entry: Box::new(entry.clone()),
            });
        }
        Ok((entry, created))
    }

    /// Where the push `text` goes, read in `cwd`; why Navak will not send it otherwise.
    async fn read_pin(
        &self,
        text: &str,
        shell: navak_outbox::Shell,
        cwd: Option<String>,
    ) -> Result<crate::outbox_exec::PushPin, String> {
        let Some(cwd) = cwd else {
            return Err("The push names no folder to run in.".to_owned());
        };
        let text = text.to_owned();
        let (env, work_dir) = self
            .git_env
            .get()
            .cloned()
            .unwrap_or_else(|| (Vec::new(), std::env::temp_dir()));
        tokio::task::spawn_blocking(move || {
            crate::outbox_exec::pin_command(
                &text,
                shell,
                std::path::Path::new(&cwd),
                &env,
                &work_dir,
            )
        })
        .await
        .unwrap_or_else(|_| Err("Navak could not read where this push goes.".to_owned()))
    }

    /// The files `text` sends, read in `cwd`, pinned (`outbox_exec::payload`), with what the
    /// card adds to its recipient; none for a command that sends no file Navak knows of.
    async fn read_payload(
        &self,
        text: &str,
        shell: navak_outbox::Shell,
        cwd: Option<String>,
    ) -> Option<(String, String)> {
        let rules = self
            .tool_rules
            .get()
            .and_then(ToolRules::commands)
            .or_else(builtin_commands)?;
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || {
            let payload = crate::outbox_exec::payload::of(&rules.classify(&text, shell));
            if payload.is_empty() {
                return None;
            }
            // Without a folder the files cannot be found: each counts as missing, and the
            // sender, which needs the folder too, never runs it.
            let cwd = cwd.map(std::path::PathBuf::from).unwrap_or_default();
            let pin = crate::outbox_exec::payload::pin(&payload, &cwd);
            let note = crate::outbox_exec::payload::describe(&pin);
            Some((pin, note))
        })
        .await
        .ok()
        .flatten()
    }

    /// The files a held command sends, as recorded; none when nothing was.
    pub(crate) async fn payload_pin_of(&self, id: String) -> Result<Option<String>, RpcError> {
        self.store
            .call(move |db| db.outbox_payload_pin(&id))
            .await
            .map_err(store_error)
    }

    /// Records the files a command sends as they are now, read by the sender because they
    /// changed since the hold; the entry's revision goes up, as for a push read anew.
    pub(crate) async fn repin_payload(
        &self,
        id: String,
        pin: String,
    ) -> Result<OutboxEntry, RpcError> {
        let note = crate::outbox_exec::payload::describe(&pin);
        let entry = self
            .store
            .call(move |db| {
                let entry = db.outbox_entry(&id)?;
                let recipient = with_note(&entry.recipient, &note);
                db.pin_outbox_payload(&id, &pin, &recipient, true)
            })
            .await
            .map_err(store_error)?;
        self.emit(changed(&entry));
        Ok(entry)
    }

    /// Where a held push goes, as recorded; none when nothing was.
    pub(crate) async fn push_pin_of(&self, id: String) -> Result<Option<String>, RpcError> {
        self.store
            .call(move |db| db.outbox_push_pin(&id))
            .await
            .map_err(store_error)
    }

    pub(crate) async fn telegram_push_dispatch(
        &self,
        id: String,
        revision: u32,
    ) -> Result<navak_store::TelegramPushDispatch, RpcError> {
        self.store
            .call(move |db| db.telegram_push_dispatch(&id, revision))
            .await
            .map_err(store_error)
    }

    /// Run the suspended Git process only while the recorded approval and the owner's current
    /// command rule both permit it. Keep the rules read lock until the process resumes.
    pub(crate) fn start_telegram_push(
        &self,
        grant: &navak_store::TelegramBranchGrant,
        verdict: &navak_outbox::Verdict,
        start: impl FnOnce() -> std::io::Result<bool> + Send + 'static,
    ) -> std::io::Result<bool> {
        let Some(rules) = self.tool_rules.get().cloned() else {
            return Ok(false);
        };
        let grant = grant.clone();
        let verdict = verdict.clone();
        self.store
            .call_blocking(move |db| {
                if !matches!(db.telegram_push_dispatch(&grant.entry_id, grant.revision)?,
                navak_store::TelegramPushDispatch::Granted(ref current) if current == &grant)
                {
                    return Ok(Ok(false));
                }
                let entry = db.outbox_entry(&grant.entry_id)?;
                let session = db.session(&entry.session_id)?;
                let mut outcome = Ok(false);
                rules.with_policy(|policy| {
                    let decision = policy.decide(&navak_outbox::Request {
                        context: navak_outbox::Context {
                            agent: session.agent.as_str(),
                            project: Some(&session.cwd),
                            session: Some(session.id.as_str()),
                            now: now_ms() / 1000,
                        },
                        subject: navak_outbox::Subject::Command {
                            tool: "bash",
                            verdict: &verdict,
                        },
                    });
                    if decision.action != navak_outbox::Action::Deny {
                        outcome = start();
                    }
                });
                Ok(outcome)
            })
            .unwrap_or(Ok(false))
    }

    /// Records a target of a push read anew (the repository changed since the card was
    /// shown) and shows it on the entry; the entry's revision goes up, so an approval made on
    /// the card as it was does not apply to it.
    pub(crate) async fn repin_push(
        &self,
        id: String,
        pin: &crate::outbox_exec::PushPin,
    ) -> Result<OutboxEntry, RpcError> {
        let (text, recipient) = pin_and_recipient(Ok(pin.clone()));
        let entry = self
            .store
            .call(move |db| db.repin_outbox_push(&id, &text, &recipient))
            .await
            .map_err(store_error)?;
        self.emit(changed(&entry));
        Ok(entry)
    }

    /// Why a rule of the owner's denies `entry` now, in the owner's words; none when no
    /// rule does (or no rules are set). The command is read again with its shell, a call of
    /// an MCP tool with the arguments it would send.
    pub(crate) async fn denied_by_rule(&self, entry: &OutboxEntry) -> Option<String> {
        let rules = self.tool_rules.get()?.clone();
        let id = entry.id.clone();
        let session_id = entry.session_id.clone();
        let looked_up = self
            .store
            .call(move |db| {
                let shell = db.outbox_shell(&id)?;
                let call = db.outbox_mcp_call(&id)?;
                let session = db.session(&session_id).ok();
                Ok((shell, call, session))
            })
            .await;
        let (shell, call, session) = match looked_up {
            Ok(found) => found,
            Err(err) => {
                // Unreadable: the sender's own checks refuse what cannot be read.
                tracing::warn!(entry = %entry.id, error = %err, "outbox: the entry could not be read for the owner's rules");
                if entry.class == navak_store::ARTIFACT_PUBLISH_CLASS {
                    return Some("Publication rules could not be checked".to_owned());
                }
                return None;
            }
        };
        let policy = rules.policy();
        let context = navak_outbox::Context {
            agent: session.as_ref().map_or("", |s| s.agent.as_str()),
            project: session
                .as_ref()
                .map(|s| s.cwd.as_str())
                .or(entry.cwd.as_deref()),
            session: Some(entry.session_id.0.as_str()),
            now: now_ms() / 1000,
        };
        let decision = if entry.class == navak_store::ARTIFACT_PUBLISH_CLASS {
            let arguments = serde_json::json!({ "url": entry.recipient });
            policy.decide(&navak_outbox::Request {
                context,
                subject: navak_outbox::Subject::Tool {
                    tool: navak_artifacts::PUBLISH_ACTION,
                    arguments: arguments.as_object(),
                    class: Some(&navak_outbox::Class::Publish),
                },
            })
        } else if let Some(call) = call {
            let mcp = rules.mcp()?;
            let arguments = match serde_json::from_str::<serde_json::Value>(&call.arguments) {
                Ok(serde_json::Value::Object(map)) => Some(map),
                _ => None,
            };
            let mcp_call = navak_outbox::McpCall {
                server: &call.server,
                tool: &call.tool,
                arguments: arguments.as_ref(),
                hints: navak_outbox::ToolHints::default(),
            };
            let verdict = mcp.classify(&mcp_call);
            policy.decide(&navak_outbox::Request {
                context,
                subject: navak_outbox::Subject::Mcp {
                    call: mcp_call,
                    class: verdict.class(),
                },
            })
        } else {
            let shell = match shell? {
                OutboxShell::Posix => navak_outbox::Shell::Posix,
                OutboxShell::Cmd => navak_outbox::Shell::Cmd,
                OutboxShell::PowerShell => navak_outbox::Shell::PowerShell,
                OutboxShell::Other => return None,
            };
            let verdict = rules.commands()?.classify(&entry.text, shell);
            policy.decide(&navak_outbox::Request {
                context,
                subject: navak_outbox::Subject::Command {
                    tool: "bash",
                    verdict: &verdict,
                },
            })
        };
        if decision.action != navak_outbox::Action::Deny {
            return None;
        }
        tracing::info!(
            entry = %entry.id,
            rule = %decision.rule.as_ref().map_or("", |r| r.id.as_str()),
            "outbox: a rule of the owner's denies the entry"
        );
        Some(decision.explain(owner_lang()))
    }

    /// Fails an approved entry a rule denies, before anything of it runs: `sending`, then
    /// `failed` as `denied_by_rule` with the rule's words. Another sender that took the entry
    /// first checks the rules itself.
    async fn fail_denied(&self, entry: OutboxEntry, why: String) -> OutboxEntry {
        let id = entry.id.clone();
        let started_at = now_ms();
        let taken = match self.begin_sending(id.clone()).await {
            Ok(taken) => taken,
            Err(_) => return entry,
        };
        let result = OutboxResult {
            revision: taken.revision,
            started_at,
            duration_ms: 0,
            exit_code: None,
            output_tail: why,
            output_cut: false,
            check: navak_core::outbox::OutboxCheck::NotChecked,
            sent_id: None,
        };
        self.finish_sending(id, Err(OutboxFailure::DeniedByRule), Some(result))
            .await
            .unwrap_or(taken)
    }

    async fn enqueue_with(
        &self,
        new: NewOutboxEntry,
        shell: Option<OutboxShell>,
    ) -> Result<(OutboxEntry, bool), RpcError> {
        let (entry, created) = self
            .store
            .call(move |db| db.enqueue_outbox_with_shell(&new, shell))
            .await
            .map_err(store_error)?;
        if created {
            tracing::info!(entry = %entry.id, class = %entry.class, "outbox: action waits for a decision");
            self.emit(Event::OutboxAdded {
                entry: Box::new(entry.clone()),
            });
        }
        Ok((entry, created))
    }

    /// Marks an approved entry as being sent, right before sending it. Of two callers
    /// only one gets the entry; the other gets `conflict`.
    pub(crate) async fn begin_sending(&self, id: String) -> Result<OutboxEntry, RpcError> {
        self.engine_step(id, OutboxStep::Send, None, None).await
    }

    /// Records how a send ended: sent, or failed for `failure`, with what came of it.
    pub(crate) async fn finish_sending(
        &self,
        id: String,
        outcome: Result<(), OutboxFailure>,
        result: Option<OutboxResult>,
    ) -> Result<OutboxEntry, RpcError> {
        match outcome {
            Ok(()) => self.engine_step(id, OutboxStep::Sent, None, result).await,
            Err(failure) => {
                self.engine_step(id, OutboxStep::Fail, Some(failure), result)
                    .await
            }
        }
    }

    async fn engine_step(
        &self,
        id: String,
        step: OutboxStep,
        failure: Option<OutboxFailure>,
        result: Option<OutboxResult>,
    ) -> Result<OutboxEntry, RpcError> {
        let change = OutboxChange {
            id,
            step,
            actor: OutboxActor::Engine,
            at: now_ms(),
            operation_id: None,
            failure,
            expected_revision: None,
            result,
        };
        let stepped = self
            .store
            .call(move |db| db.outbox_step(&change))
            .await
            .map_err(store_error)?;
        self.emit(changed(&stepped.entry));
        Ok(stepped.entry)
    }

    pub(crate) async fn publish_receipt(&self, id: String) -> Result<(), RpcError> {
        let entry = self
            .store
            .call(move |db| db.outbox_entry(&id))
            .await
            .map_err(store_error)?;
        self.emit(changed(&entry));
        Ok(())
    }

    /// `outbox.list`.
    pub(crate) async fn list(&self, query: OutboxQuery) -> Result<OutboxPage, RpcError> {
        let limit = query
            .limit
            .unwrap_or(DEFAULT_OUTBOX_LIMIT)
            .clamp(1, MAX_OUTBOX_LIMIT);
        let filter = OutboxFilter {
            state: query.state,
            session_id: query.session_id,
            before: query.before,
            limit: limit as usize,
        };
        let rows = self
            .store
            .call(move |db| db.outbox_entries(&filter))
            .await
            .map_err(store_error)?;
        Ok(OutboxPage {
            entries: rows.entries.into_iter().map(|e| self.shown(e)).collect(),
            next_before: rows.next_before,
        })
    }

    /// `outbox.get`.
    pub(crate) async fn get(&self, id: String) -> Result<OutboxDetail, RpcError> {
        let mut detail = self
            .store
            .call(move |db| {
                let entry = db.outbox_entry(&id)?;
                let log = db.outbox_log(&id)?;
                Ok(OutboxDetail { entry, log })
            })
            .await
            .map_err(store_error)?;
        let known = self.masking.known().current();
        for step in &mut detail.log {
            step.mask_actor_id(|text| {
                let masked = known.redact(text, navak_redact::Lang::En);
                (!masked.is_clean()).then_some(masked.text)
            });
        }
        Ok(OutboxDetail {
            entry: self.shown(detail.entry),
            log: detail.log,
        })
    }

    /// `entry` as a client may see it: the values the engine knows to be secret masked in
    /// its text, recipient and translation. The store keeps the command as the agent wrote
    /// it, because that text is what the sender runs once a person approves it.
    ///
    /// An MCP call keeps the displayed arguments that edits are matched against
    /// (`mcp_outbox::merge_edit`). Its edited destination follows those arguments.
    pub(crate) fn shown(&self, mut entry: OutboxEntry) -> OutboxEntry {
        let known = self.masking.known().current();
        if !known.is_empty()
            && let Some(receipt) = &mut entry.result
        {
            receipt.mask_for_display(|value| {
                let redacted = known.redact(value, navak_redact::Lang::En);
                (!redacted.is_clean()).then_some(redacted.text)
            });
        }
        if entry.mcp.is_some() && entry.edited {
            // Older edits updated the displayed arguments and the pending call, but
            // retained the previous recipient. Project those rows from the same JSON.
            entry.recipient =
                crate::mcp_outbox::edited_recipient(&entry.text, &|s| self.masking.mask(s))
                    .unwrap_or_default();
        }
        entry.mask_card_fields(|text| {
            let masked = known.redact(text, navak_redact::Lang::En);
            (!masked.is_clean()).then_some(masked.text)
        });
        entry
    }

    pub(crate) fn phone_rejected(&self, entry: OutboxEntry) {
        self.emit(changed(&entry));
    }

    /// Notifies local clients after a linked account decided an entry.
    pub(crate) async fn remote_decided(&self, entry: OutboxEntry) {
        self.emit(changed(&entry));
        self.hand_to_sender(entry).await;
    }

    /// Publishes `event` with the entry it carries as clients may see it ([`Self::shown`]).
    fn emit(&self, event: Event) {
        let event = match event {
            Event::OutboxAdded { entry } => Event::OutboxAdded {
                entry: Box::new(self.shown(*entry)),
            },
            Event::OutboxChanged { entry } => Event::OutboxChanged {
                entry: Box::new(self.shown(*entry)),
            },
            other => other,
        };
        (self.publish)(&event);
    }

    /// Route a desktop preview through its own grant transaction before any generic decision
    /// can expire or dispatch the card. The caller obtains desktop identity from the pipe.
    pub(crate) async fn decide_from_peer(
        &self,
        req: DecideOutbox,
        desktop: bool,
    ) -> Result<OutboxDecided, RpcError> {
        if req.decision != OutboxDecision::Approve {
            return self.decide(req).await;
        }
        self.check_publication_peer(&req.id, desktop).await?;
        let id = req.id.clone();
        let Some((session, cwd, target)) = self
            .store
            .call(move |db| db.preview_review_target(&id))
            .await
            .map_err(store_error)?
        else {
            return self.decide(req).await;
        };
        if !desktop {
            return Err(navak_ipc::roles::forbidden("outbox.decide"));
        }
        let revision = req.expected_revision.ok_or_else(|| {
            RpcError::bad_request("a preview approval requires the card revision")
        })?;
        if !is_outbox_key(&req.operation_id) {
            return Err(RpcError::bad_request("invalid preview operation id"));
        }
        let masking = self.masking.clone();
        let text = tokio::task::spawn_blocking(move || {
            crate::preview_config::review::review_text(&cwd, &target, &masking)
        })
        .await
        .map_err(|_| RpcError::internal("preview review worker failed"))??;
        // Finish publication after commit even if the caller disconnects while SQLite is busy.
        let outbox = self.clone();
        tokio::spawn(async move {
            let stepped = outbox
                .store
                .call(move |db| {
                    db.approve_preview_card_from_desktop(
                        &session,
                        (&req.id, revision),
                        &target,
                        &text,
                        &req.operation_id,
                        now_ms(),
                    )
                })
                .await
                .map_err(store_error)?
                .ok_or_else(|| RpcError::conflict("preview review changed or expired"))?;
            if !stepped.already_done {
                outbox.emit(changed(&stepped.entry));
            }
            Ok(OutboxDecided {
                entry: outbox.shown(stepped.entry),
                already_done: stepped.already_done,
            })
        })
        .await
        .map_err(|_| RpcError::internal("preview approval worker failed"))?
    }

    /// `outbox.decide`. An entry that waited longer than the limit expires first and is
    /// then refused like any entry that no longer waits.
    pub(crate) async fn decide(&self, decide: DecideOutbox) -> Result<OutboxDecided, RpcError> {
        if !is_outbox_key(&decide.operation_id) {
            return Err(RpcError::bad_request(OutboxLimit::BadKey.to_string()));
        }
        if decide.decision == OutboxDecision::Approve && decide.expected_revision.is_none() {
            // An approval must name the text it was made on (protocol 1.31).
            return Err(RpcError::bad_request(
                "an approval must name the revision it was made on (expected_revision)",
            ));
        }
        let at = now_ms();
        let change = OutboxChange {
            id: decide.id,
            step: match decide.decision {
                OutboxDecision::Approve => OutboxStep::Approve,
                OutboxDecision::Reject => OutboxStep::Reject,
            },
            actor: OutboxActor::Owner,
            at,
            operation_id: Some(decide.operation_id),
            failure: None,
            expected_revision: decide.expected_revision,
            result: None,
        };
        let (expired, stepped) = self
            .store
            .call(move |db| {
                let expired = db.expire_outbox(at.saturating_sub(OUTBOX_PENDING_TTL_MS), at)?;
                Ok((expired, db.outbox_step(&change)))
            })
            .await
            .map_err(store_error)?;
        for entry in &expired {
            self.emit(changed(entry));
        }
        let stepped = stepped.map_err(store_error)?;
        let mut entry = stepped.entry;
        if !stepped.already_done {
            tracing::info!(
                entry = %entry.id,
                state = entry.state.as_str(),
                "outbox: decided"
            );
            self.emit(changed(&entry));
            entry = self.hand_to_sender(entry).await;
        }
        Ok(OutboxDecided {
            entry: self.shown(entry),
            already_done: stepped.already_done,
        })
    }

    /// An entry just approved (or retried) goes to the sender, unless a rule of the owner's
    /// denies it now: then it fails at once and nothing of it runs.
    async fn hand_to_sender(&self, entry: OutboxEntry) -> OutboxEntry {
        if entry.state != OutboxState::Approved || navak_store::is_preview_permission(&entry.class)
        {
            return entry;
        }
        if let Some(why) = self.denied_by_rule(&entry).await {
            return self.fail_denied(entry, why).await;
        }
        if let Some(sender) = self.approved.get() {
            // The sender gone (the engine stopping) leaves the entry approved; the next
            // engine sends it at its start.
            let _ = sender.send(entry.id.clone());
        }
        entry
    }

    /// `outbox.retry`: a person asks to carry out a failed entry once more. The entry goes
    /// back to `approved` and to the sender, which takes the same path as the first time:
    /// `begin_sending` lets one caller through, and the folder, the shell and the class are
    /// checked again before anything runs. A press repeated with its operation id changes
    /// nothing and sends nothing; a second press while the first retry is under way finds
    /// the entry no longer failed (`conflict`). A sent entry is never retried. An entry
    /// whose action may have left already needs `may_have_left_ok`
    /// (`confirmation_required` otherwise, nothing changes).
    pub(crate) async fn retry_from_peer(
        &self,
        req: RetryOutbox,
        desktop: bool,
    ) -> Result<OutboxDecided, RpcError> {
        self.check_publication_peer(&req.id, desktop).await?;
        self.retry(req).await
    }

    async fn check_publication_peer(&self, id: &str, desktop: bool) -> Result<(), RpcError> {
        if !desktop {
            let id = id.to_owned();
            let publication = self
                .store
                .call(move |db| {
                    Ok(db.outbox_entry(&id)?.class == navak_store::ARTIFACT_PUBLISH_CLASS)
                })
                .await
                .map_err(store_error)?;
            if publication {
                return Err(RpcError::new(
                    ErrorCode::Other(navak_ipc::roles::FORBIDDEN_CODE.to_owned()),
                    "artifact publication requires the desktop window",
                ));
            }
        }
        Ok(())
    }

    pub(crate) async fn retry(&self, retry: RetryOutbox) -> Result<OutboxDecided, RpcError> {
        if !is_outbox_key(&retry.operation_id) {
            return Err(RpcError::bad_request(OutboxLimit::BadKey.to_string()));
        }
        let change = OutboxChange {
            id: retry.id,
            step: OutboxStep::Retry,
            actor: OutboxActor::Owner,
            at: now_ms(),
            operation_id: Some(retry.operation_id),
            failure: None,
            expected_revision: retry.expected_revision,
            result: None,
        };
        let may_have_left_ok = retry.may_have_left_ok;
        let stepped = self
            .store
            .call(move |db| db.retry_outbox(&change, may_have_left_ok))
            .await
            .map_err(store_error)?;
        let mut entry = stepped.entry;
        if !stepped.already_done {
            tracing::info!(
                entry = %entry.id,
                class = %entry.class,
                "outbox: retried by the owner"
            );
            self.emit(changed(&entry));
            entry = self.hand_to_sender(entry).await;
        }
        Ok(OutboxDecided {
            entry: self.shown(entry),
            already_done: stepped.already_done,
        })
    }

    /// Whether the entry was ever retried: its log has a person's `retry`. The sender then
    /// checks the remote before pushing again.
    pub(crate) async fn was_retried(&self, id: String) -> Result<bool, RpcError> {
        self.store
            .call(move |db| db.outbox_log(&id))
            .await
            .map(|log| log.iter().any(|record| record.step == OutboxStep::Retry))
            .map_err(store_error)
    }

    /// `outbox.edit`.
    ///
    /// For a call of an MCP tool the text is its arguments as a JSON object, as shown: a
    /// value left as shown keeps what it stood for (a masked secret stays the secret), a
    /// changed one is sent as typed and shown masked. A masked secret changed in place
    /// cannot be told from what it was, so such an edit is refused. The view and the
    /// arguments sent change together; a translation is not kept.
    pub(crate) async fn edit(&self, edit: EditOutbox) -> Result<OutboxEntry, RpcError> {
        let at = now_ms();
        let masking = self.masking.clone();
        // An edited push goes where its new text says: pinned before the edit is written, and
        // written with it in one store call, so no approval can fall between the new text and
        // the target the card shows for it.
        let id = edit.id.clone();
        let (held, shell) = self
            .store
            .call(move |db| Ok((db.outbox_entry(&id)?, db.outbox_shell(&id)?)))
            .await
            .map_err(store_error)?;
        // A command is shown with the values the engine knows masked; one sent back with
        // such a label in it would run the label instead of the value. A held MCP call is
        // not checked here: `mcp_outbox::merge_edit` keeps the secret behind a label left
        // as shown and refuses a changed string that still carries one.
        if held.mcp.is_none()
            && [navak_redact::Lang::En, navak_redact::Lang::Ru]
                .iter()
                .any(|lang| edit.text.contains(&lang.label(navak_redact::KNOWN_SECRET)))
        {
            return Err(RpcError::bad_request(
                "the text holds a masked secret, which cannot be sent as shown; reject the \
                 entry and ask the agent again instead",
            ));
        }
        let shell = match shell {
            Some(OutboxShell::Posix) => Some(navak_outbox::Shell::Posix),
            Some(OutboxShell::Cmd) => Some(navak_outbox::Shell::Cmd),
            Some(OutboxShell::PowerShell) => Some(navak_outbox::Shell::PowerShell),
            Some(OutboxShell::Other) | None => None,
        };
        let repin = match shell {
            Some(shell)
                if held.class == navak_outbox::Class::GitPush.name() && held.mcp.is_none() =>
            {
                Some(pin_and_recipient(
                    self.read_pin(&edit.text, shell, held.cwd.clone()).await,
                ))
            }
            _ => None,
        };
        // Any other command: the files its new text sends, as they are now.
        let payload = match shell {
            Some(shell) if repin.is_none() && held.mcp.is_none() => {
                self.read_payload(&edit.text, shell, held.cwd.clone()).await
            }
            _ => None,
        };
        let entry = self
            .store
            .call(move |db| {
                let Some(call) = db.outbox_mcp_call(&edit.id)? else {
                    let entry =
                        db.edit_outbox(&edit.id, &edit.text, edit.translation.as_deref(), at)?;
                    if let Some((pin, note)) = payload {
                        let recipient = with_note(&entry.recipient, &note);
                        return db.pin_outbox_payload(&edit.id, &pin, &recipient, false);
                    }
                    return match repin {
                        Some((pin, recipient)) => {
                            db.pin_outbox_push_revision(&entry.id, entry.revision, &pin, &recipient)
                        }
                        None => Ok(entry),
                    };
                };
                let Some(redactor) = masking.redactor() else {
                    // A changed value could not be shown masked.
                    return Err(navak_store::Error::OutboxInvalid(OutboxLimit::BadArguments));
                };
                let entry = db.outbox_entry(&edit.id)?;
                let mask = |text: &str| redactor.redact(text).text;
                let known = masking.known().current();
                let known_mask = |text: &str| {
                    let masked = known.redact(text, navak_redact::Lang::En);
                    (!masked.is_clean()).then_some(masked.text)
                };
                let (sent, shown) = crate::mcp_outbox::merge_edit(
                    &edit.text,
                    &entry.text,
                    &call.arguments,
                    &mask,
                    &known_mask,
                )
                .map_err(|()| navak_store::Error::OutboxInvalid(OutboxLimit::BadArguments))?;
                let recipient = crate::mcp_outbox::edited_recipient(&shown, &mask)
                    .ok_or(navak_store::Error::OutboxInvalid(OutboxLimit::BadArguments))?;
                db.edit_mcp_outbox(&edit.id, &shown, &sent, &recipient, at)
            })
            .await
            .map_err(store_error)?;
        self.emit(changed(&entry));
        Ok(self.shown(entry))
    }
}

/// The language of the words shown to the owner in an entry's result.
fn owner_lang() -> navak_outbox::Lang {
    if sys_locale::get_locale().is_some_and(|l| l.starts_with("ru")) {
        navak_outbox::Lang::Ru
    } else {
        navak_outbox::Lang::En
    }
}

/// What is kept with a held push and what its card shows: the pin and where it goes, or
/// nothing and why Navak will not send it.
fn pin_and_recipient(pin: Result<crate::outbox_exec::PushPin, String>) -> (String, String) {
    match pin {
        Ok(pin) => (pin.to_text(), pin.describe()),
        Err(why) => (
            String::new(),
            clip(
                format!("{}: {why}", crate::outbox_exec::UNPINNED),
                navak_core::outbox::MAX_OUTBOX_RECIPIENT_BYTES,
            ),
        ),
    }
}

/// The recipient a card shows: the words the class rests on, then what it says about the
/// files the command sends (replacing what it said before), cut to the limit.
fn with_note(recipient: &str, note: &str) -> String {
    let base = recipient.split(" · ").next().unwrap_or_default();
    let joined = match (base.is_empty(), note.is_empty()) {
        (_, true) => base.to_owned(),
        (true, false) => note.to_owned(),
        (false, false) => format!("{base} · {note}"),
    };
    clip(joined, navak_core::outbox::MAX_OUTBOX_RECIPIENT_BYTES)
}

/// The built-in command rules, read once: an outbox without the owner's rules (tests) still
/// finds the files a held command sends.
fn builtin_commands() -> Option<Arc<navak_outbox::RuleSet>> {
    static RULES: OnceLock<Option<Arc<navak_outbox::RuleSet>>> = OnceLock::new();
    RULES
        .get_or_init(|| navak_outbox::RuleSet::builtin().ok().map(Arc::new))
        .clone()
}

/// `text` cut to `max` bytes, never inside a known value (the engine's cut guard): a
/// piece of one would be found by nothing that masks the card later.
fn clip(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    navak_core::event::clip(&text, max)
}

/// The protocol code of a refused entry or text.
pub(crate) fn limit_code(limit: OutboxLimit) -> ErrorCode {
    match limit {
        OutboxLimit::TextTooLarge | OutboxLimit::RecipientTooLarge => ErrorCode::TooLarge,
        OutboxLimit::EmptyText
        | OutboxLimit::BadClass
        | OutboxLimit::BadKey
        | OutboxLimit::BadCwd
        | OutboxLimit::BadArguments => ErrorCode::BadRequest,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use navak_core::model::{AgentKind, NewSession, SessionClass, SessionId};
    use navak_core::outbox::{OutboxState, TextSource};
    use navak_store::Db;

    use super::*;

    struct Fixture {
        outbox: Outbox,
        store: Store,
        events: Arc<Mutex<Vec<Event>>>,
        session: SessionId,
    }

    async fn fixture() -> Fixture {
        fixture_at(r"C:\p").await
    }

    async fn fixture_at(cwd: &str) -> Fixture {
        let cwd = cwd.to_owned();
        let store = Store::spawn(Db::open_in_memory().unwrap()).unwrap();
        let session = store
            .call(move |db| {
                db.create_session(&NewSession {
                    provider: None,
                    agent: AgentKind::Claude,
                    cwd,
                    title: Some("t".to_owned()),
                    class: SessionClass::Interactive,
                    model: None,
                    effort: None,
                    permission_mode: None,
                    mcp_profile: None,
                })
            })
            .await
            .unwrap()
            .id;
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let outbox = Outbox::with_publish(
            store.clone(),
            Arc::new(move |event: &Event| sink.lock().unwrap().push(event.clone())),
        );
        Fixture {
            outbox,
            store,
            events,
            session,
        }
    }

    #[tokio::test]
    async fn an_edited_mcp_recipient_uses_only_shown_fields_when_rules_are_unavailable() {
        let f = fixture().await;
        let known = "fixture-private-address";
        let shown = r#"{"to":"team@example.test","cc":"fixture-private-address"}"#;
        let raw = r#"{"to":"raw-only@example.test","cc":"undisclosed-argument"}"#;
        let mut new = f.new_entry("mcp:fixture:1");
        new.class = "message".into();
        new.recipient = "old@example.test".into();
        new.text = "{}".into();
        let id = f
            .store
            .call(move |db| {
                let call = OutboxMcpCall {
                    server: "fixture".into(),
                    tool: "send_email".into(),
                    arguments: "{}".into(),
                    fingerprint: None,
                };
                let dedupe = McpDedupe {
                    prefix: "mcp:fixture".into(),
                    since: 0,
                };
                let (entry, _) = db.enqueue_mcp_outbox(&new, &call, &dedupe)?;
                // Simulate a previously edited row that retained its former recipient.
                Ok(db
                    .edit_mcp_outbox(&entry.id, shown, raw, &new.recipient, now_ms())?
                    .id)
            })
            .await
            .unwrap();
        let masking = Masking::without_rules();
        masking.learn(known);
        let outbox = Outbox::new(f.store, Arc::new(|_| {}), masking);
        let read = outbox.get(id.clone()).await.unwrap().entry;
        assert_eq!(
            read.recipient,
            format!(
                "cc: {}; to: team@example.test",
                navak_redact::Lang::En.label(navak_redact::KNOWN_SECRET)
            )
        );
        let refused = outbox
            .edit(EditOutbox {
                id: id.clone(),
                text: r#"{"to":"replacement@example.test"}"#.into(),
                translation: None,
            })
            .await
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::BadRequest);
        assert_eq!(
            outbox.get(id.clone()).await.unwrap().entry.revision,
            read.revision
        );
        assert_eq!(
            outbox.mcp_call_of(id).await.unwrap().unwrap().arguments,
            raw
        );
    }

    impl Fixture {
        fn new_entry(&self, key: &str) -> NewOutboxEntry {
            NewOutboxEntry {
                session_id: self.session.clone(),
                class: "git_push".to_owned(),
                recipient: "origin".to_owned(),
                text: "git push origin main".to_owned(),
                source: TextSource::Agent,
                translation: None,
                idempotency_key: key.to_owned(),
                cwd: Some(r"C:\p".to_owned()),
                created_at: now_ms(),
            }
        }

        fn event_names(&self) -> Vec<(String, OutboxState)> {
            self.events
                .lock()
                .unwrap()
                .iter()
                .map(|e| match e {
                    Event::OutboxAdded { entry } | Event::OutboxChanged { entry } => {
                        (e.name().to_owned(), entry.state)
                    }
                    other => panic!("unexpected event {other:?}"),
                })
                .collect()
        }
    }

    fn decide(id: &str, decision: OutboxDecision, op: &str) -> DecideOutbox {
        DecideOutbox {
            id: id.to_owned(),
            decision,
            operation_id: op.to_owned(),
            // Every entry of these tests is decided on the text as it was put in.
            expected_revision: Some(0),
        }
    }

    #[tokio::test]
    async fn only_the_desktop_approves_the_exact_preview_once_and_schedules_no_send() {
        use crate::preview_config::review::{launch_target, review_text};
        use navak_preview::config::{self, Source};
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let cwd = root.to_str().unwrap();
        std::fs::create_dir(root.join(".navak")).unwrap();
        let path = root.join(config::LAUNCH_TOML);
        let source = "[[server]]\nname='review'\ncommand='fixture-never-run'\nport=3000\nready='ready1'\nurl='http://localhost:3000/'";
        std::fs::write(&path, source).unwrap();
        let f = fixture_at(cwd).await;
        let target = launch_target(
            root,
            Source::NavakToml,
            &config::load(root).unwrap().unwrap().servers[0],
        )
        .unwrap();
        let text = review_text(cwd, &target, f.outbox.masking()).unwrap();
        let draft = NewOutboxEntry {
            class: navak_store::PREVIEW_LAUNCH_CLASS.into(),
            recipient: "localhost".into(),
            source: TextSource::AgentFile,
            cwd: None,
            text,
            ..f.new_entry("preview:press")
        };
        let held = f.outbox.hold_preview(draft.clone(), target).await.unwrap();
        let request = decide(&held.id, OutboxDecision::Approve, "press");
        let (tx, mut sends) = mpsc::unbounded_channel();
        f.outbox.on_approved(tx);
        assert_eq!(
            f.outbox
                .decide_from_peer(request.clone(), false)
                .await
                .unwrap_err()
                .code,
            ErrorCode::Other(navak_ipc::roles::FORBIDDEN_CODE.into())
        );
        for changed in [
            source.replace("3000", "3001"),
            source.replace("localhost", "127.0.0.1"),
            source.replace("ready1", "ready2"),
        ] {
            std::fs::write(&path, changed).unwrap();
            assert_eq!(
                f.outbox
                    .decide_from_peer(request.clone(), true)
                    .await
                    .unwrap_err()
                    .code,
                ErrorCode::Conflict
            );
        }
        std::fs::write(&path, source).unwrap();
        let corrupt = f
            .outbox
            .hold_preview(
                NewOutboxEntry {
                    text: "different masked text".into(),
                    idempotency_key: "preview:corrupt".into(),
                    ..draft
                },
                target,
            )
            .await
            .unwrap();
        assert_eq!(
            f.outbox
                .decide_from_peer(decide(&corrupt.id, OutboxDecision::Approve, "bad"), true)
                .await
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        assert_eq!(
            f.outbox
                .decide_from_peer(decide(&corrupt.id, OutboxDecision::Reject, "reject"), false)
                .await
                .unwrap()
                .entry
                .state,
            OutboxState::Rejected
        );
        let (a, b) = tokio::join!(
            f.outbox.decide_from_peer(request.clone(), true),
            f.outbox.decide_from_peer(request.clone(), true)
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_ne!(a.already_done, b.already_done);
        assert_eq!(a.entry.state, OutboxState::Approved);
        assert!(f.outbox.decide_from_peer(request, false).await.is_err());
        assert!(f.outbox.approved_ids().await.unwrap().is_empty());
        assert!(matches!(
            sends.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(
            f.events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, Event::OutboxChanged{entry} if entry.id==held.id))
                .count(),
            1
        );
        let session = f.session;
        assert!(
            f.store
                .call(move |db| db.preview_approved(&session, &target))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn outbox_enqueue_should_publish_added_once_per_key() {
        let f = fixture().await;

        let (first, created) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();
        let (again, created_again) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();

        assert!(created && !created_again);
        assert_eq!(again.id, first.id);
        assert_eq!(
            f.event_names(),
            [("outbox.added".to_owned(), OutboxState::Pending)]
        );
    }

    #[tokio::test]
    async fn outbox_a_repeated_press_should_find_the_first_decision_and_a_second_window_should_conflict()
     {
        let f = fixture().await;
        let (entry, _) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();

        let first = f
            .outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "press-1"))
            .await
            .unwrap();
        let repeated = f
            .outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "press-1"))
            .await
            .unwrap();
        let other_window = f
            .outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "press-2"))
            .await
            .unwrap_err();
        let reject_late = f
            .outbox
            .decide(decide(&entry.id, OutboxDecision::Reject, "press-3"))
            .await
            .unwrap_err();

        assert_eq!(
            (first.entry.state, first.already_done),
            (OutboxState::Approved, false)
        );
        assert!(repeated.already_done);
        assert_eq!(other_window.code, ErrorCode::Conflict);
        assert_eq!(reject_late.code, ErrorCode::Conflict);
        assert_eq!(
            f.event_names(),
            [
                ("outbox.added".to_owned(), OutboxState::Pending),
                ("outbox.changed".to_owned(), OutboxState::Approved)
            ]
        );
    }

    #[tokio::test]
    async fn late_masks_cover_mcp_dtos_and_safe_edit_keeps_original_arguments() {
        let f = fixture().await;
        let private = "fixture\nprivate-value";
        let raw = serde_json::json!({"to": private, "subject":"old","count":7});
        let mut new = f.new_entry("late-mcp:1");
        new.text = raw.to_string();
        new.recipient = private.into();
        new.translation = Some(private.into());
        new.cwd = Some(private.into());
        new.class = "message".into();
        let call = OutboxMcpCall {
            server: "fixture".into(),
            tool: private.into(),
            arguments: raw.to_string(),
            fingerprint: None,
        };
        let (entry, _) = f
            .outbox
            .enqueue_mcp(
                new,
                call,
                McpDedupe {
                    prefix: "late-mcp".into(),
                    since: 0,
                },
            )
            .await
            .unwrap();
        f.outbox.masking().learn(private);
        let detail = f.outbox.get(entry.id.clone()).await.unwrap().entry;
        let page = f.outbox.list(OutboxQuery::default()).await.unwrap();
        assert_eq!(page.entries.as_slice(), std::slice::from_ref(&detail));
        let mut draft: serde_json::Value = serde_json::from_str(&detail.text).unwrap();
        let marker = navak_redact::Lang::En.label(navak_redact::KNOWN_SECRET);
        assert_eq!(draft["to"], marker);
        assert_eq!(detail.recipient, marker);
        assert_eq!(detail.translation.as_deref(), Some(marker.as_str()));
        assert_eq!(detail.cwd.as_deref(), Some(marker.as_str()));
        assert_eq!(detail.mcp.as_ref().unwrap().tool, marker);
        draft["subject"] = "safe change".into();
        let saved = f
            .outbox
            .edit(EditOutbox {
                id: entry.id.clone(),
                text: draft.to_string(),
                translation: None,
            })
            .await
            .unwrap();
        assert_eq!(saved.state, OutboxState::Pending);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&saved.text).unwrap(),
            draft
        );
        let held = f
            .outbox
            .mcp_call_of(entry.id.clone())
            .await
            .unwrap()
            .unwrap();
        let args: serde_json::Value = serde_json::from_str(&held.arguments).unwrap();
        assert_eq!(
            args,
            serde_json::json!({"to":private,"subject":"safe change","count":7})
        );
        assert_eq!(held.tool, private);
        f.outbox.masking().learn("subject");
        assert_eq!(
            f.outbox.get(entry.id.clone()).await.unwrap().entry.text,
            navak_core::outbox::HIDDEN_OUTBOX_JSON
        );
        assert!(
            f.outbox
                .edit(EditOutbox {
                    id: entry.id.clone(),
                    text: "{}".into(),
                    translation: None
                })
                .await
                .is_err()
        );
        assert_eq!(
            f.outbox
                .mcp_call_of(entry.id)
                .await
                .unwrap()
                .unwrap()
                .arguments,
            held.arguments
        );
    }

    #[tokio::test]
    async fn old_receipts_use_current_masks_for_results_and_identifiers() {
        use navak_core::outbox::OutboxCheck;
        let f = fixture().await;
        let private = "fixture-hidden-after-publication";
        let url = format!("https://example.test/files/{private}");
        let mut new = f.new_entry("late-receipt:1");
        new.text = "{}".into();
        new.class = "message".into();
        let (entry, _) = f
            .store
            .call(move |db| {
                db.enqueue_mcp_outbox(
                    &new,
                    &OutboxMcpCall {
                        server: "fixture".into(),
                        tool: "message".into(),
                        arguments: "{}".into(),
                        fingerprint: None,
                    },
                    &McpDedupe {
                        prefix: "late-receipt".into(),
                        since: 0,
                    },
                )
            })
            .await
            .unwrap();
        f.outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "receipt-ok"))
            .await
            .unwrap();
        f.outbox.begin_sending(entry.id.clone()).await.unwrap();
        f.outbox
            .finish_sending(
                entry.id.clone(),
                Ok(()),
                Some(OutboxResult {
                    revision: entry.revision,
                    started_at: now_ms(),
                    duration_ms: 1,
                    exit_code: None,
                    output_tail: url.clone(),
                    output_cut: false,
                    check: OutboxCheck::ServerId,
                    sent_id: Some(private.into()),
                }),
            )
            .await
            .unwrap();
        let before = f
            .outbox
            .get(entry.id.clone())
            .await
            .unwrap()
            .entry
            .result
            .unwrap();
        assert_eq!(before.output_tail, url);
        assert!(!before.output_cut);
        f.outbox.masking().learn(private);
        let detail = f.outbox.get(entry.id.clone()).await.unwrap();
        let receipt = detail.entry.result.as_ref().unwrap();
        assert!(!receipt.output_tail.contains(private));
        assert!(!receipt.output_cut);
        assert!(receipt.sent_id.is_none());
        // A previously complete publication URL is now only a masked display string.
        let mut published = detail.entry;
        published.class = navak_core::outbox::ARTIFACT_PUBLISH_CLASS.into();
        published.mcp = None;
        published.result = Some(OutboxResult {
            check: OutboxCheck::UploadAccepted,
            sent_id: None,
            ..before
        });
        let shown = f.outbox.shown(published).result.unwrap();
        assert!(!shown.output_tail.contains(private));
        assert!(shown.output_cut);
    }

    #[tokio::test]
    async fn outbox_a_known_value_in_a_command_should_be_masked_where_shown_and_sent_whole() {
        // Fake and plain: no rule takes it for a key.
        let value = "plain-owner-curl-value";
        let f = fixture().await;
        f.outbox.masking().learn(value);
        let mut new = f.new_entry("k1");
        new.class = "unknown".to_owned();
        new.recipient = format!("https://u:{value}@example.invalid");
        new.text = format!(r#"curl -H "Authorization: Bearer {value}" https://example.invalid"#);

        let (entry, _) = f.outbox.enqueue(new.clone()).await.unwrap();
        let listed = f.outbox.list(OutboxQuery::default()).await.unwrap();
        let detail = f.outbox.get(entry.id.clone()).await.unwrap();
        let decided = f
            .outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "op-1"))
            .await
            .unwrap();
        let shown = format!(
            "{:?} {:?} {:?} {:?} {:?}",
            f.events.lock().unwrap(),
            listed.entries,
            detail.entry,
            decided.entry,
            serde_json::to_string(&detail.entry).unwrap()
        );
        // What the sender reads is the command as the agent wrote it.
        let sent = f.outbox.begin_sending(entry.id.clone()).await.unwrap();

        assert!(!shown.contains("owner-curl"), "{shown}");
        assert_eq!(
            detail.entry.text,
            r#"curl -H "Authorization: Bearer ‹secret: known-secret›" https://example.invalid"#
        );
        assert_eq!(sent.text, new.text);
        assert_eq!(sent.recipient, new.recipient);
    }

    #[tokio::test]
    async fn outbox_an_edit_sending_a_masked_known_value_back_should_be_refused() {
        let value = "plain-owner-curl-value";
        let f = fixture().await;
        f.outbox.masking().learn(value);
        let mut new = f.new_entry("k1");
        new.class = "unknown".to_owned();
        new.text = format!("curl -u u:{value} https://example.invalid");
        let (entry, _) = f.outbox.enqueue(new.clone()).await.unwrap();
        let shown = f.outbox.get(entry.id.clone()).await.unwrap().entry.text;

        let err = f
            .outbox
            .edit(EditOutbox {
                id: entry.id.clone(),
                text: format!("{shown} -v"),
                translation: None,
            })
            .await
            .unwrap_err();

        assert_eq!(err.code, ErrorCode::BadRequest);
        let kept = f.outbox.begin_sending(entry.id.clone()).await;
        // Still pending, so not sendable; the stored text is untouched either way.
        assert!(kept.is_err());
        let raw = f
            .store
            .call(move |db| db.outbox_entry(&entry.id))
            .await
            .unwrap();
        assert_eq!(raw.text, new.text);
    }

    #[tokio::test]
    async fn outbox_approving_after_a_rejection_should_conflict() {
        let f = fixture().await;
        let (entry, _) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();
        f.outbox
            .decide(decide(&entry.id, OutboxDecision::Reject, "op-1"))
            .await
            .unwrap();

        let err = f
            .outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "op-2"))
            .await
            .unwrap_err();

        assert_eq!(err.code, ErrorCode::Conflict);
        let detail = f.outbox.get(entry.id.clone()).await.unwrap();
        assert_eq!(detail.entry.state, OutboxState::Rejected);
        assert_eq!(detail.log.len(), 2);
    }

    #[tokio::test]
    async fn outbox_two_approvals_at_once_should_give_one_winner() {
        let f = fixture().await;
        let (entry, _) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();

        let (a, b) = tokio::join!(
            f.outbox
                .decide(decide(&entry.id, OutboxDecision::Approve, "window-a")),
            f.outbox
                .decide(decide(&entry.id, OutboxDecision::Approve, "window-b")),
        );

        let wins = [&a, &b].iter().filter(|r| r.is_ok()).count();
        assert_eq!(wins, 1, "{a:?} {b:?}");
        let lost = [a, b].into_iter().find_map(Result::err).unwrap();
        assert_eq!(lost.code, ErrorCode::Conflict);
    }

    #[tokio::test]
    async fn outbox_send_should_be_begun_once_and_finished_with_its_outcome() {
        let f = fixture().await;
        let (entry, _) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();
        f.outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "op-1"))
            .await
            .unwrap();

        let (a, b) = tokio::join!(
            f.outbox.begin_sending(entry.id.clone()),
            f.outbox.begin_sending(entry.id.clone()),
        );
        let done = f
            .outbox
            .finish_sending(entry.id.clone(), Err(OutboxFailure::SendFailed), None)
            .await
            .unwrap();

        assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
        assert_eq!(
            (done.state, done.failure),
            (OutboxState::Failed, Some(OutboxFailure::SendFailed))
        );
    }

    #[tokio::test]
    async fn outbox_restart_mid_send_should_fail_the_entry_as_interrupted() {
        let f = fixture().await;
        let (entry, _) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();
        f.outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "op-1"))
            .await
            .unwrap();
        f.outbox.begin_sending(entry.id.clone()).await.unwrap();

        // The next engine on the same database.
        let next = Outbox::with_publish(f.store.clone(), Arc::new(|_: &Event| {}));
        next.recover().await;

        let detail = next.get(entry.id.clone()).await.unwrap();
        assert_eq!(
            (detail.entry.state, detail.entry.failure),
            (OutboxState::Failed, Some(OutboxFailure::Interrupted))
        );
        let last = detail.log.last().unwrap();
        assert_eq!(
            (last.actor, last.step, last.from),
            (
                OutboxActor::Engine,
                OutboxStep::Fail,
                Some(OutboxState::Sending)
            )
        );
        assert_eq!(
            next.begin_sending(entry.id.clone()).await.unwrap_err().code,
            ErrorCode::Conflict
        );
    }

    #[tokio::test]
    async fn outbox_an_entry_that_waited_too_long_should_expire_instead_of_being_approved() {
        let f = fixture().await;
        let mut old = f.new_entry("k1");
        old.created_at = now_ms() - OUTBOX_PENDING_TTL_MS - 1_000;
        let (entry, _) = f.outbox.enqueue(old).await.unwrap();

        let err = f
            .outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "op-1"))
            .await
            .unwrap_err();

        assert_eq!(err.code, ErrorCode::Conflict);
        assert_eq!(
            f.outbox.get(entry.id).await.unwrap().entry.state,
            OutboxState::Expired
        );
        assert_eq!(
            f.event_names().last().unwrap(),
            &("outbox.changed".to_owned(), OutboxState::Expired)
        );
    }

    #[tokio::test]
    async fn outbox_edit_should_change_only_a_waiting_entry() {
        let f = fixture().await;
        let (entry, _) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();

        let edited = f
            .outbox
            .edit(EditOutbox {
                id: entry.id.clone(),
                text: "git push origin fix".to_owned(),
                translation: Some("отправить fix".to_owned()),
            })
            .await
            .unwrap();
        let mut on_the_edit = decide(&entry.id, OutboxDecision::Approve, "op-1");
        on_the_edit.expected_revision = Some(edited.revision);
        f.outbox.decide(on_the_edit).await.unwrap();
        let late = f
            .outbox
            .edit(EditOutbox {
                id: entry.id.clone(),
                text: "other".to_owned(),
                translation: None,
            })
            .await
            .unwrap_err();
        let too_large = {
            let (other, _) = f.outbox.enqueue(f.new_entry("k2")).await.unwrap();
            f.outbox
                .edit(EditOutbox {
                    id: other.id,
                    text: "x".repeat(navak_ipc::MAX_OUTBOX_TEXT_BYTES + 1),
                    translation: None,
                })
                .await
                .unwrap_err()
        };

        assert!(edited.edited);
        assert_eq!(edited.text, "git push origin fix");
        assert_eq!(late.code, ErrorCode::Conflict);
        assert_eq!(too_large.code, ErrorCode::TooLarge);
    }

    #[tokio::test]
    async fn outbox_an_approval_on_a_revision_edited_since_should_conflict() {
        let f = fixture().await;
        let (entry, _) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();
        f.outbox
            .edit(EditOutbox {
                id: entry.id.clone(),
                text: "git push origin fix".to_owned(),
                translation: None,
            })
            .await
            .unwrap();
        let mut stale = decide(&entry.id, OutboxDecision::Approve, "op-1");
        stale.expected_revision = Some(0);
        let mut current = decide(&entry.id, OutboxDecision::Approve, "op-2");
        current.expected_revision = Some(1);

        let refused = f.outbox.decide(stale).await.unwrap_err();
        let approved = f.outbox.decide(current).await.unwrap();

        assert_eq!(refused.code, ErrorCode::Conflict);
        assert_eq!(
            (approved.entry.state, approved.entry.revision),
            (OutboxState::Approved, 1)
        );
    }

    #[tokio::test]
    async fn outbox_an_approval_that_names_no_revision_should_be_refused() {
        let f = fixture().await;
        let (entry, _) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();
        let mut blind = decide(&entry.id, OutboxDecision::Approve, "op-1");
        blind.expected_revision = None;

        let refused = f.outbox.decide(blind).await.unwrap_err();

        assert_eq!(refused.code, ErrorCode::BadRequest);
        let detail = f.outbox.get(entry.id.clone()).await.unwrap();
        assert_eq!(detail.entry.state, OutboxState::Pending);
        assert_eq!(detail.log.len(), 1, "nothing but the creation is logged");
    }

    #[tokio::test]
    async fn outbox_calls_on_an_unknown_entry_or_with_a_bad_operation_id_should_be_refused() {
        let f = fixture().await;
        let (entry, _) = f.outbox.enqueue(f.new_entry("k1")).await.unwrap();

        let missing = f.outbox.get("nope".to_owned()).await.unwrap_err();
        let bad_op = f
            .outbox
            .decide(decide(&entry.id, OutboxDecision::Approve, "has space"))
            .await
            .unwrap_err();

        assert_eq!(missing.code, ErrorCode::NotFound);
        assert_eq!(bad_op.code, ErrorCode::BadRequest);
    }

    #[tokio::test]
    async fn outbox_errors_should_not_carry_the_text_or_the_recipient() {
        let f = fixture().await;
        let mut new = f.new_entry("k1");
        new.text = "secret-text".to_owned();
        new.recipient = "secret-recipient".to_owned();
        let (entry, _) = f.outbox.enqueue(new.clone()).await.unwrap();
        f.outbox
            .decide(decide(&entry.id, OutboxDecision::Reject, "op-1"))
            .await
            .unwrap();
        new.text = "secret-other".to_owned();

        let errors = [
            f.outbox.enqueue(new).await.unwrap_err(),
            f.outbox
                .decide(decide(&entry.id, OutboxDecision::Approve, "op-2"))
                .await
                .unwrap_err(),
            f.outbox
                .edit(EditOutbox {
                    id: entry.id.clone(),
                    text: "secret-new".to_owned(),
                    translation: None,
                })
                .await
                .unwrap_err(),
        ];

        for err in errors {
            assert!(!err.message.contains("secret"), "{}", err.message);
        }
    }

    #[tokio::test]
    async fn outbox_list_should_filter_by_state_and_page() {
        let f = fixture().await;
        let mut ids = Vec::new();
        for n in 0..3 {
            ids.push(
                f.outbox
                    .enqueue(f.new_entry(&format!("k{n}")))
                    .await
                    .unwrap()
                    .0
                    .id,
            );
        }
        f.outbox
            .decide(decide(&ids[0], OutboxDecision::Reject, "op"))
            .await
            .unwrap();

        let first = f
            .outbox
            .list(OutboxQuery {
                state: Some(OutboxState::Pending),
                session_id: Some(f.session.clone()),
                before: None,
                limit: Some(1),
            })
            .await
            .unwrap();
        let rest = f
            .outbox
            .list(OutboxQuery {
                state: Some(OutboxState::Pending),
                session_id: None,
                before: first.next_before,
                limit: None,
            })
            .await
            .unwrap();

        assert_eq!(first.entries[0].id, ids[2]);
        assert_eq!(
            rest.entries.iter().map(|e| &e.id).collect::<Vec<_>>(),
            [&ids[1]]
        );
        assert_eq!(rest.next_before, None);
    }
}

//! Answers client calls by mapping them onto the session manager and the store.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use navak_core::model::{
    AgentKind, DeliveryMode, ProcessInfo, ResourceTotals, Session, SessionState,
};
pub(crate) use navak_ipc::is_client_message_id;
use navak_ipc::{
    AgentInfo, Call, Configured, ConnectionContext, EngineStatus, ErrorCode, Handler, ListSessions,
    ListSummaries, MAX_SUMMARY_LIMIT, Reply, ResourceSnapshot, RpcError, SessionCounts,
    SessionPage, SessionRuntime, SummaryPage, SummaryView,
};
use navak_sessions::SessionManager;
use navak_store::{SessionFilter, Store, SummaryCursor, SummaryFilter};
use tokio::sync::watch;

use crate::agent_cli::AgentCli;
use crate::attachments;
use crate::commands::{self, KnownCommands};
use crate::feed::Feed;
use crate::files::FilesOps;
use crate::git::GitOps;
use crate::history;
use crate::mcp::Mcp;
use crate::models::Models;
use crate::terminals::TerminalOps;
use crate::update::UpdateGate;

/// How long `engine.shutdown` waits before stopping, so its own answer is
/// queued for the client before connections start to close.
const SHUTDOWN_DELAY: Duration = Duration::from_millis(50);

/// Limits reported by `engine.status`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) max_interactive: u32,
    pub(crate) max_background: u32,
    pub(crate) idle_sleep: Duration,
}

/// Longest title `sessions.rename` accepts, in characters: a title is one
/// line of the list, and the row is stored with every session read.
const MAX_TITLE_CHARS: usize = 200;

/// The engine's [`Handler`].
#[derive(Debug, Clone)]
pub(crate) struct EngineHandler {
    pub(crate) browser_stop: crate::browser_stop::BrowserStop,
    pub(crate) appearance_file: std::path::PathBuf,
    pub(crate) devices: crate::devices::Devices,
    pub(crate) preview_servers: crate::preview_config::runtime::Servers,
    pub(crate) browser_views: crate::preview_config::browser::BrowserViews,
    pub(crate) local_voice: crate::local_voice::LocalVoice,
    pub(crate) desktop_policy: crate::desktop_policy::DesktopPolicy,
    pub(crate) desktop_slot: Arc<navak_mcp::DesktopSlot>,
    pub(crate) plugins: crate::plugins::Plugins,
    pub(crate) artifacts: crate::artifacts::Artifacts,
    pub(crate) publications: crate::artifacts::publication::Publications,
    pub(crate) telegram: crate::telegram::Settings,
    pub(crate) manager: SessionManager,
    pub(crate) store: Store,
    pub(crate) cli: Arc<AgentCli>,
    pub(crate) codex_cli: Arc<AgentCli>,
    /// The agents the user added (ACP).
    pub(crate) acp_agents: Arc<crate::acp_agents::AcpAgents>,
    pub(crate) limits: Limits,
    pub(crate) default_model: Option<String>,
    pub(crate) mcp: Arc<Mcp>,
    pub(crate) started: Instant,
    pub(crate) stop: watch::Sender<bool>,
    pub(crate) feed: Feed,
    pub(crate) known_commands: KnownCommands,
    pub(crate) models: Arc<Models>,
    pub(crate) update: UpdateGate,
    pub(crate) git: GitOps,
    pub(crate) files: FilesOps,
    pub(crate) terminals: TerminalOps,
    pub(crate) reviews: crate::reviews::ReviewOps,
    pub(crate) outbox: crate::outbox::Outbox,
    /// Answers the agents' hooks; `None` with the outbox off.
    pub(crate) hooks: Option<HookChecks>,
    pub(crate) schedule: crate::schedule::ScheduleOps,
    pub(crate) search: crate::search::Search,
    pub(crate) rate_limits: crate::rate_limits::RateLimits,
    /// The tool rules: `rules.*` and "remember" on a request card.
    pub(crate) tool_rules: crate::tool_rules::ToolRules,
    /// Decides calls for `rules.test` and makes remembered rules; the same check the
    /// permission point runs, whether the outbox is on or not.
    pub(crate) rules_gate: crate::permission_gate::OutboxGate,
    /// The skills of both agents: `skills.*`.
    pub(crate) skills: crate::skills::SkillsOps,
    /// The notes folder: `notes.*`.
    pub(crate) notes: crate::notes::NotesOps,
    /// `providers.*`, and the provider of each new session.
    pub(crate) providers: crate::providers::Providers,
    /// `replies.*`: replies to clients; `None` when the built-in pipeline did not load.
    pub(crate) replies: Option<crate::replies::Replies>,
    /// The creation time of every session process the last `resources.snapshot` showed,
    /// by session and pid: what `resources.kill` checks a pid against when the client
    /// names no creation time.
    pub(crate) seen_processes: Arc<std::sync::Mutex<SeenProcesses>>,
    /// `resources.subscribe`: one timer for every subscribed connection.
    pub(crate) resource_feed: crate::resource_feed::ResourceFeed,
    /// `compat.*`: the check after an update of the agent CLI.
    pub(crate) compat: crate::compat::Compat,
    /// `gh.*`: pull requests; creating and pushing only through the outbox.
    pub(crate) gh: crate::gh::GhOps,
    /// `codex.config.write`: Codex at the path known now, asked in this folder.
    pub(crate) codex_config: (crate::agent_cli::LocatingSpawner, std::path::PathBuf),
}

/// Creation times (`FILETIME` ticks) of session processes, by session and pid.
pub(crate) type SeenProcesses = std::collections::HashMap<(navak_core::model::SessionId, u32), u64>;

/// What `hook.check` needs: who a token belongs to, and the outbox's check.
#[derive(Debug, Clone)]
pub(crate) struct HookChecks {
    pub(crate) guard: crate::hook_guard::HookGuard,
    pub(crate) gate: crate::permission_gate::OutboxGate,
}

impl EngineHandler {
    /// The instruction file `file` at `place`, and whether its folder may be made: the
    /// agent's global folder may, a project folder must exist.
    async fn instructions_path(
        &self,
        file: navak_ipc::InstructionsFile,
        place: &navak_ipc::InstructionsPlace,
    ) -> Result<(std::path::PathBuf, bool), RpcError> {
        match place {
            navak_ipc::InstructionsPlace::Project { session_id } => {
                let cwd = self
                    .manager
                    .session(session_id)
                    .await
                    .map_err(sessions_error)?
                    .cwd;
                crate::instructions::file_in(Path::new(&cwd), file).map(|p| (p, false))
            }
            navak_ipc::InstructionsPlace::Global => {
                let folder = match file {
                    navak_ipc::InstructionsFile::ClaudeMd => self.skills.claude_dir(),
                    navak_ipc::InstructionsFile::AgentsMd => self.skills.codex_dir(),
                };
                crate::instructions::file_in(folder, file).map(|p| (p, true))
            }
        }
    }

    /// `instructions.read`.
    async fn read_instructions(
        &self,
        read: navak_ipc::ReadInstructions,
    ) -> Result<navak_ipc::InstructionsView, RpcError> {
        let (path, _) = self.instructions_path(read.file, &read.place).await?;
        tokio::task::spawn_blocking(move || crate::instructions::read(&path))
            .await
            .map_err(|e| RpcError::internal(e.to_string()))?
    }

    /// `instructions.write`.
    async fn write_instructions(
        &self,
        write: navak_ipc::WriteInstructions,
    ) -> Result<navak_ipc::InstructionsWritten, RpcError> {
        let (path, create) = self.instructions_path(write.file, &write.place).await?;
        tokio::task::spawn_blocking(move || {
            crate::instructions::write(&path, &write.text, &write.base, create)
        })
        .await
        .map_err(|e| RpcError::internal(e.to_string()))?
    }

    /// `notes.capture`: the session, when named, must exist; it becomes the note's
    /// `source`.
    async fn capture_note(
        &self,
        capture: navak_ipc::CaptureNote,
    ) -> Result<navak_ipc::NoteCaptured, RpcError> {
        let source = match &capture.session_id {
            Some(id) => {
                let id = id.clone();
                let session = self
                    .store
                    .call(move |db| db.session(&id))
                    .await
                    .map_err(store_error)?;
                Some(format!("navak:session/{}", session.id.0))
            }
            None => None,
        };
        self.notes.capture(capture, source).await
    }

    /// `rules.test`: what would happen to a call of a session's agent, and why.
    async fn rules_test(
        &self,
        test: navak_ipc::TestRule,
    ) -> Result<navak_ipc::RuleTestResult, RpcError> {
        let project = match &test.session_id {
            Some(id) => Some(self.manager.session(id).await.map_err(sessions_error)?.cwd),
            None => test.project.clone(),
        };
        let lang = match test.lang.as_deref() {
            Some("ru") => navak_outbox::Lang::Ru,
            _ => navak_outbox::Lang::En,
        };
        Ok(self
            .rules_gate
            .test_call(
                crate::permission_gate::CallSpec {
                    session: test.session_id.as_ref(),
                    agent: test.agent,
                    tool: &test.tool,
                    input: &test.input,
                    project: project.as_deref(),
                },
                lang,
            )
            .await)
    }

    /// `requests.answer` with `remember`: the rule is made and checked first, so a
    /// request no narrow rule can cover is refused and stays open; it is kept once the
    /// answer reached the agent.
    async fn answer_remembering(
        &self,
        id: navak_core::request::RequestId,
        answer: navak_core::request::RequestAnswer,
        scope: navak_ipc::RememberScope,
    ) -> Result<(), RpcError> {
        use navak_core::request::{RequestDecision, RequestKind};
        let Some((pending, input)) = self.manager.open_request(&id) else {
            return Err(sessions_error(navak_sessions::Error::RequestNotOpen(id)));
        };
        if pending.kind != RequestKind::Permission {
            return Err(RpcError::bad_request(
                "only a permission to run a tool can be remembered",
            ));
        }
        let action = match answer.decision {
            RequestDecision::AllowOnce | RequestDecision::AllowSession => {
                navak_outbox::Action::Allow
            }
            RequestDecision::Deny => navak_outbox::Action::Deny,
            _ => {
                return Err(RpcError::bad_request(
                    "only an allow or a refusal can be remembered",
                ));
            }
        };
        // A remembered rule covers the call as asked, never an edited one.
        if answer.updated_input.is_some() {
            return Err(RpcError::bad_request(
                "an edited call cannot be remembered; answer it without remember",
            ));
        }
        let agent = self
            .manager
            .session(&pending.session_id)
            .await
            .map_err(sessions_error)?
            .agent;
        let rules = self
            .rules_gate
            .remember(
                &pending.session_id,
                agent,
                &pending.tool_name,
                &input,
                action,
                scope,
            )
            .await
            .map_err(|why| {
                RpcError::bad_request(format!("this request cannot be remembered: {why}"))
            })?;
        self.manager
            .answer_request(&id, answer)
            .await
            .map_err(sessions_error)?;
        self.tool_rules.remember(&rules).await.map(|_| ())
    }

    /// `hook.check`: only a token the engine gave a session's agent is answered, and a
    /// process of a known session asks only for that session.
    async fn hook_check(
        &self,
        check: navak_ipc::HookCheck,
        role: &navak_ipc::roles::ClientRole,
    ) -> Result<Reply, RpcError> {
        let Some(hooks) = &self.hooks else {
            return Err(RpcError::new(
                navak_ipc::ErrorCode::Unavailable,
                "the outbox is off in the settings",
            ));
        };
        let Some((session, agent)) = hooks
            .guard
            .session_of(&check.token, check.session_id.as_ref())
        else {
            tracing::warn!(
                "outbox: a hook asked with a token no live process of its session has; refused"
            );
            return Err(RpcError::bad_request("unknown hook token"));
        };
        // A token read from another session's process or ticket must not file entries as
        // that session.
        if let Err(err) = navak_ipc::roles::check_acting_for(role, "hook.check", &session) {
            tracing::warn!(
                session = %session,
                "outbox: a process of another session asked with this session's hook token; refused"
            );
            return Err(err);
        }
        // Claude Code says which mode it runs in now; Codex runs in its stored preset (a
        // change of it starts a new process).
        let said = match agent {
            navak_core::model::AgentKind::Claude => check.permission_mode.clone(),
            navak_core::model::AgentKind::Codex | navak_core::model::AgentKind::Other(_) => None,
        };
        let mode = match said {
            Some(mode) => Some(mode),
            None => {
                let id = session.clone();
                match self.store.call(move |db| db.session(&id)).await {
                    Ok(stored) => stored.permission_mode,
                    Err(err) => {
                        tracing::error!(session = %session, error = %err, "outbox: the session of a hook could not be read; refused");
                        return Ok(Reply::HookVerdict(navak_ipc::HookVerdict::deny(
                            "Navak could not check this command, so it did not run. Do not try to run it another way; tell the user.",
                        )));
                    }
                }
            }
        };
        Ok(Reply::HookVerdict(
            hooks.gate.check_hook(session, agent, check, mode).await,
        ))
    }
}

impl Handler for EngineHandler {
    async fn handle(&self, call: Call, ctx: ConnectionContext) -> Result<Reply, RpcError> {
        let method = call.method();
        if matches!(
            &call,
            Call::DesktopRequestAccess(_) | Call::DesktopSnapshot(_) | Call::DesktopApps(_)
        ) && let Some(lifetime) = ctx.desktop_reader_lifetime()
        {
            self.desktop_slot.observe_reader(lifetime);
        }
        let reply = match call {
            Call::BrowserStop
            | Call::BrowserStatus
            | Call::BrowserHostState(_)
            | Call::BrowserHostSync(_)
            | Call::BrowserPair(_) => self.browser_stop.apply(call, ctx).await,
            Call::Plugins(
                request @ (navak_ipc::PluginRequest::InSession { .. }
                | navak_ipc::PluginRequest::RenderPanel { .. }
                | navak_ipc::PluginRequest::ListPanels { .. }
                | navak_ipc::PluginRequest::ListCommands { .. }
                | navak_ipc::PluginRequest::RunCommand { .. }),
            ) => {
                tokio::select! {
                    biased;
                    _ = ctx.closed() => Err(RpcError::conflict("plugin client disconnected")),
                    result = self.plugins.apply_connected(request, ctx.clone()) => result.map(|r| Reply::Plugins(Box::new(r))),
                }
            }
            Call::DesktopRequestAccess(r) => {
                self.desktop_policy.request(&self.manager, ctx, r).await
            }
            Call::DesktopCardNext | Call::DesktopDecide(_) => {
                self.desktop_policy.card(ctx, call).await
            }
            Call::DesktopCheck(request) => {
                self.desktop_policy.check(&self.manager, ctx, request).await
            }
            Call::DesktopSnapshot(request) => {
                let masking = self.providers.masking().live();
                self.desktop_policy
                    .snapshot(&self.manager, ctx, request, masking, &self.desktop_slot)
                    .await
            }
            Call::DesktopApps(request) => {
                self.desktop_policy
                    .apps(
                        &self.manager,
                        ctx,
                        request,
                        self.providers.masking().live(),
                        &self.desktop_slot,
                    )
                    .await
            }
            Call::DesktopGrant(_) | Call::DesktopReload | Call::DesktopRevoke(_) => {
                self.desktop_policy.owner(ctx, call).await
            }
            Call::ThemePeer(request) => self
                .devices
                .theme_peers
                .as_ref()
                .ok_or_else(|| RpcError::new(ErrorCode::Unavailable, "theme peers unavailable"))?
                .owner(request, ctx)
                .await
                .map(|state| Reply::ThemePeer(Box::new(state))),
            Call::ConfigureSlack(_)
            | Call::ConnectorStart(_)
            | Call::ConnectorStatus(_)
            | Call::ConnectorCancel(_) => self.connector_call(call, ctx).await,
            Call::ArtifactPublication(request) if ctx.is_desktop_window() => {
                use navak_ipc::{PublicationReply, PublicationRequest};
                match request {
                    PublicationRequest::Status => self
                        .publications
                        .settings()
                        .await
                        .map(PublicationReply::Settings),
                    PublicationRequest::Configure {
                        url,
                        public_url,
                        token,
                    } => self
                        .publications
                        .configure(url, public_url, token)
                        .await
                        .map(PublicationReply::Settings),
                    PublicationRequest::Disable => self
                        .publications
                        .disable()
                        .await
                        .map(PublicationReply::Settings),
                    PublicationRequest::Hold {
                        session_id,
                        id,
                        version,
                        operation_id,
                    } => self
                        .publications
                        .hold(session_id, id, version, operation_id)
                        .await
                        .map(PublicationReply::Held),
                }
                .map(Reply::ArtifactPublication)
            }
            Call::OutboxDecide(decision) => self
                .outbox
                .decide_from_peer(decision, ctx.is_desktop_window())
                .await
                .map(|decided| Reply::OutboxDecided(Box::new(decided))),
            Call::OutboxRetry(request) => self
                .outbox
                .retry_from_peer(request, ctx.is_desktop_window())
                .await
                .map(|decided| Reply::OutboxDecided(Box::new(decided))),
            Call::PreviewServer(request) => self
                .preview_servers
                .apply(&self.store, request, ctx.is_desktop_window())
                .await
                .map(Reply::PreviewServer),
            Call::PreviewView(request) => self
                .browser_views
                .apply(ctx, request, &self.preview_servers, &self.manager)
                .await
                .map(|()| Reply::Done),
            Call::PreviewNavigate(request) => self
                .browser_views
                .navigate(&ctx, request)
                .await
                .map(Reply::PreviewNavigation),
            Call::PairingOffer(_)
            | Call::PairingList
            | Call::PairingConfirm(_)
            | Call::PairingRefuse(_) => self.devices.pairing_call(call, ctx).await,
            Call::Dictate(request) => {
                if !ctx.is_desktop_window() || !ctx.role().is_owner() {
                    return Err(navak_ipc::roles::forbidden("voice.dictate"));
                }
                self.dictate(&ctx, request).await
            }
            Call::PreviewRecord(request) => self
                .browser_views
                .record(&ctx, request)
                .await
                .map(Reply::PreviewRecord),
            Call::SessionsSendPicked(request) => self.send_picked(&ctx, request).await,
            Call::PreviewPick(request) => {
                let reply = self
                    .browser_views
                    .pick(&ctx, request, self.outbox.masking())
                    .await?;
                if ctx.is_closed() || !ctx.is_desktop_window() {
                    return Err(navak_ipc::roles::forbidden("preview.pick"));
                }
                Ok(Reply::PreviewPick(reply))
            }
            Call::PreviewTabs(request) => self
                .browser_views
                .tabs(&ctx, request)
                .await
                .map(Reply::PreviewTabs),
            // These need the connection: the newest page joins the bus's
            // kept events.
            Call::SessionsTranscript(query) => self
                .feed
                .transcript(query, &ctx)
                .await
                .map(Reply::Transcript),
            Call::SessionsToolOutput(query) => {
                self.feed.tool_output(query).await.map(Reply::ToolOutput)
            }
            Call::SessionsImage(query) => self.feed.image(query).await,
            // Changes go to the connection that watches, until it ends.
            Call::FilesWatch(query) => self.files.watch(query, &ctx).await.map(|()| Reply::Done),
            Call::FilesUnwatch(query) => {
                self.files.unwatch(query, &ctx).await.map(|()| Reply::Done)
            }
            // A terminal's events go to the connections subscribed to it.
            Call::TerminalsOpen(open) => self.terminals.open(open, &ctx).await.map(Reply::Terminal),
            Call::TerminalsSubscribe(r) => {
                self.terminals.subscribe(&r.id, &ctx).map(|()| Reply::Done)
            }
            Call::TerminalsUnsubscribe(r) => self
                .terminals
                .unsubscribe(&r.id, &ctx)
                .map(|()| Reply::Done),
            // Bound to the caller's own session when it is an agent's process.
            Call::HookCheck(check) => self.hook_check(check, ctx.role()).await,
            // Snapshots go to the subscribed connection, until it ends.
            Call::ResourcesSubscribe(s) => {
                let handler = self.clone();
                let closed = ctx.clone();
                self.resource_feed.subscribe(
                    ctx.id(),
                    s.interval_ms,
                    async move { closed.closed().await },
                    Arc::new(move || {
                        let handler = handler.clone();
                        Box::pin(async move { handler.resources().await })
                            as crate::resource_feed::SnapshotFuture
                    }),
                );
                Ok(Reply::Done)
            }
            Call::ResourcesUnsubscribe => {
                self.resource_feed.unsubscribe(ctx.id());
                Ok(Reply::Done)
            }
            // The window names a process by what it showed, creation time included: the
            // engine's own last snapshot may be another window's or older than the row.
            Call::ResourcesKill(k) => self
                .kill_process(k, kill_needs_creation_time(ctx.client_name()))
                .await
                .map(|()| Reply::Done),
            // The command line of an added agent may name the owner's paths and arguments:
            // only the owner's connections read it.
            Call::AgentsList => self
                .dispatch(Call::AgentsList)
                .await
                .map(|reply| owners_agents(reply, ctx.role().is_owner())),
            call => self.dispatch(call).await,
        };
        if let Err(err) = &reply
            && err.code == ErrorCode::Internal
        {
            tracing::error!(method, error = %err.message, "call failed");
        }
        reply
    }
}

fn prepare_send(send: &mut navak_ipc::SendMessage) -> Result<DeliveryMode, RpcError> {
    if !send.comments.is_empty() {
        navak_core::review::check_comments(&send.comments)
            .map_err(|err| RpcError::bad_request(err.to_string()))?;
        send.text = navak_core::review::comments_message(&send.text, &send.comments);
    }
    if send.text.trim().is_empty() && send.attachments.is_empty() {
        return Err(RpcError::bad_request("the message is empty"));
    }
    let delivery = send.delivery.unwrap_or(if send.steer {
        DeliveryMode::Steer
    } else {
        DeliveryMode::AfterTurn
    });
    if let Some(client_id) = &send.client_message_id
        && !is_client_message_id(client_id)
    {
        return Err(RpcError::bad_request(
            "client_message_id must be 1 to 64 letters, digits, '-' or '_'",
        ));
    }
    Ok(delivery)
}

fn sent_reply(pushed: navak_store::Pushed) -> Reply {
    Reply::Sent(navak_ipc::SentItem {
        item: pushed.item,
        already_accepted: pushed.already_accepted,
    })
}

/// Whether a `resources.kill` from client `name` must carry the process's creation time:
/// the window's does; the console may leave it to the engine's last snapshot.
pub(crate) fn kill_needs_creation_time(name: &str) -> bool {
    name == "navak-app" || name.starts_with("navak-app-")
}

/// `agents.list` as a connection of this role reads it: without the commands of added
/// agents unless it is the owner's.
pub(crate) fn owners_agents(reply: Reply, owner: bool) -> Reply {
    match reply {
        Reply::Agents(mut agents) if !owner => {
            for agent in &mut agents {
                agent.command = None;
            }
            Reply::Agents(agents)
        }
        other => other,
    }
}

impl EngineHandler {
    async fn send_picked(
        &self,
        ctx: &ConnectionContext,
        mut request: navak_ipc::SendPicked,
    ) -> Result<Reply, RpcError> {
        let forbidden = || navak_ipc::roles::forbidden("sessions.send_picked");
        let pid = ctx
            .desktop_pid()
            .filter(|_| ctx.role().is_owner() && !ctx.is_closed())
            .ok_or_else(forbidden)?;
        let delivery = prepare_send(&mut request.message)?;
        let operation = request.operation_id()?;
        let send = &request.message;
        if let Some(receipt) = self
            .manager
            .repeated_send(
                &send.id,
                operation,
                &send.text,
                &send.attachments,
                &request.picks,
            )
            .await
            .map_err(sessions_error)?
        {
            // A reconnect may recover the receipt after its gesture is gone.
            return ctx
                .if_registered_desktop(pid, || sent_reply(receipt))
                .ok_or_else(forbidden);
        }
        let proof = self.browser_views.verify_send_picks(
            ctx,
            &send.id,
            operation,
            &request.picks,
            self.outbox.masking(),
        )?;
        self.manager
            .enqueue_picked(proof, &send.text, delivery, &send.attachments)
            .await
            .map(sent_reply)
            .map_err(sessions_error)
    }

    async fn dictate(
        &self,
        ctx: &ConnectionContext,
        request: navak_ipc::DictationRequest,
    ) -> Result<Reply, RpcError> {
        use crate::local_voice::VoiceError;
        use navak_ipc::{
            DictationProblem as Problem, DictationReply as State, DictationRequest as Request,
        };
        use navak_voice::wire::ErrorCode as Helper;
        let state = match request {
            Request::Start { take, model } => self
                .local_voice
                .start(ctx, take.get(), model.id())
                .await
                .map(|()| State::Recording),
            Request::Finish { take } => self
                .local_voice
                .finish(ctx, take.get())
                .await
                .map(|text| State::Finished { text }),
            Request::Cancel { take } => self
                .local_voice
                .cancel(ctx, take.get())
                .await
                .map(|()| State::Cancelled),
        };
        if !ctx.is_desktop_window() || ctx.is_closed() {
            return Err(navak_ipc::roles::forbidden("voice.dictate"));
        }
        let state = match state {
            Ok(state) => state,
            Err(VoiceError::Stale) => State::Cancelled,
            Err(error) => State::Unavailable {
                reason: match error {
                    VoiceError::Busy => Problem::Busy,
                    VoiceError::Unavailable | VoiceError::Helper(Helper::BackendUnavailable) => {
                        Problem::BackendUnavailable
                    }
                    VoiceError::Helper(Helper::ModelMissing | Helper::InvalidModel) => {
                        Problem::ModelUnavailable
                    }
                    VoiceError::Helper(Helper::MicrophoneUnavailable) => {
                        Problem::MicrophoneUnavailable
                    }
                    VoiceError::Helper(Helper::InvalidDetector) => Problem::DetectorUnavailable,
                    VoiceError::Helper(Helper::DictionaryUnavailable) => {
                        Problem::DictionaryUnavailable
                    }
                    _ => Problem::Failed,
                },
            },
        };
        Ok(Reply::Dictation(state))
    }

    async fn dispatch(&self, call: Call) -> Result<Reply, RpcError> {
        let manager = &self.manager;
        match call {
            Call::BrowserStop
            | Call::BrowserStatus
            | Call::BrowserHostState(_)
            | Call::BrowserHostSync(_)
            | Call::BrowserPair(_) => Err(navak_ipc::roles::forbidden(call.method())),
            Call::ConfigureSlack(_)
            | Call::ConnectorStart(_)
            | Call::ConnectorStatus(_)
            | Call::ConnectorCancel(_) => Err(navak_ipc::roles::forbidden(call.method())),
            Call::PreviewServer(_) => Err(navak_ipc::roles::forbidden("preview.server")),
            Call::PreviewView(_) => Err(navak_ipc::roles::forbidden("preview.view")),
            Call::PreviewNavigate(_) => Err(navak_ipc::roles::forbidden("preview.navigate")),
            Call::PreviewTabs(_) => Err(navak_ipc::roles::forbidden("preview.tabs")),
            Call::PreviewRecord(_) => Err(navak_ipc::roles::forbidden("preview.record")),
            Call::PreviewPick(_) => Err(navak_ipc::roles::forbidden("preview.pick")),
            Call::Dictate(_) => Err(navak_ipc::roles::forbidden("voice.dictate")),
            Call::ArtifactPublication(_) => {
                Err(navak_ipc::roles::forbidden("artifacts.publication"))
            }
            Call::EngineStatus => Ok(Reply::EngineStatus(self.status().await?)),
            Call::EngineShutdown => {
                let stop = self.stop.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(SHUTDOWN_DELAY).await;
                    stop.send_replace(true);
                });
                Ok(Reply::Done)
            }
            Call::EnginePrepareUpdate(params) => {
                let turn_wait = match params.turn_wait_ms {
                    Some(ms) if ms > navak_ipc::MAX_TURN_WAIT_MS => {
                        return Err(RpcError::bad_request(format!(
                            "turn_wait_ms may be at most {}",
                            navak_ipc::MAX_TURN_WAIT_MS
                        )));
                    }
                    Some(ms) => Duration::from_millis(ms),
                    None => manager.shutdown_grace(),
                };
                self.update.prepare(turn_wait).await.map(Reply::UpdateReady)
            }
            Call::ProjectsList => Ok(Reply::Projects(
                manager.projects().await.map_err(sessions_error)?,
            )),
            Call::SessionsList(params) => Ok(Reply::SessionPage(self.list(params).await?)),
            Call::SessionsGet(r) => {
                let session = manager.session(&r.id).await.map_err(sessions_error)?;
                // Read after the row: a process that started in between runs
                // with this row's settings anyway.
                let live_settings = manager.live_settings(&r.id).map(live_to_protocol);
                Ok(Reply::SessionView(Box::new(navak_ipc::SessionView {
                    session,
                    live_settings,
                })))
            }
            Call::SessionsCreate(new) => Ok(session_reply(self.create(new).await?)),
            Call::SessionsSend(mut send) => {
                let delivery = prepare_send(&mut send)?;
                manager
                    .send_once(
                        &send.id,
                        &send.text,
                        delivery,
                        &send.attachments,
                        send.client_message_id.as_deref(),
                    )
                    .await
                    .map(sent_reply)
                    .map_err(sessions_error)
            }
            Call::SessionsSendPicked(_) => Err(navak_ipc::roles::forbidden("sessions.send_picked")),
            Call::CommandsList(query) => commands::list(&self.known_commands, manager, query)
                .await
                .map(Reply::Commands),
            Call::AttachmentsPut(put) => {
                attachments::put(manager, put).await.map(Reply::Attachment)
            }
            Call::AttachmentsDelete(r) => attachments::delete(manager, r).await.map(Reply::Flag),
            Call::AgentsList => Ok(Reply::Agents(
                [
                    (AgentKind::Claude, &self.cli),
                    (AgentKind::Codex, &self.codex_cli),
                ]
                .into_iter()
                .map(|(agent, cli)| {
                    let (found, problem) = cli.availability();
                    AgentInfo {
                        agent,
                        capabilities: agent.capabilities(),
                        cli_found: Some(found),
                        cli_problem: problem,
                        name: None,
                        command: None,
                        unguarded: None,
                    }
                })
                .chain(
                    self.acp_agents
                        .list()
                        .iter()
                        .filter_map(crate::acp_agents::AcpAgent::info),
                )
                .collect(),
            )),
            Call::ModesList(q) => Ok(Reply::Modes(navak_ipc::ModeList {
                agent: q.agent,
                modes: match q.agent {
                    AgentKind::Claude => navak_agents::claude::modes::modes(),
                    AgentKind::Codex => navak_agents::codex::mode::modes(),
                    // An ACP agent names its modes in the session it opens.
                    AgentKind::Other(_) => Vec::new(),
                },
            })),
            Call::AgentsAcpCheck(check) => {
                crate::acp_agents::check(&check.command, std::env::temp_dir())
                    .await
                    .map(|checked| Reply::AcpChecked(Box::new(checked)))
            }
            Call::AgentsAcpAdd(add) => {
                let checked = crate::acp_agents::check(&add.command, std::env::temp_dir()).await?;
                crate::acp_agents::check_guard(&checked, add.allow_unguarded)?;
                let agent = crate::acp_agents::agent_of(
                    &add.command,
                    add.name,
                    &checked,
                    add.allow_unguarded,
                );
                self.acp_agents.add(agent.clone())?;
                let info = agent
                    .info()
                    .ok_or_else(|| RpcError::internal("the agent's id is not valid"))?;
                Ok(Reply::Agent(Box::new(info)))
            }
            Call::AgentsAcpRemove(remove) => {
                if remove.agent.is_builtin() {
                    return Err(RpcError::bad_request(
                        "a built-in agent cannot be removed; only an added one",
                    ));
                }
                self.acp_agents
                    .remove(remove.agent.as_str())
                    .map(Reply::Flag)
            }
            Call::SessionsInterrupt(r) => {
                manager
                    .interrupt_with(&r.id, r.resume_queue)
                    .await
                    .map_err(sessions_error)?;
                Ok(Reply::Done)
            }
            Call::QueueSteer(r) => manager
                .steer_queued(r.item_id)
                .await
                .map(Reply::QueueItem)
                .map_err(sessions_error),
            Call::SessionsConfigure(c) => {
                if c.settings.is_empty() {
                    return Err(RpcError::bad_request("name at least one setting to change"));
                }
                // Checked under the edits lock, and kept from removal until the
                // session is stored with it, like `mcp.session.profile` does.
                let profile = match &c.settings.mcp_profile {
                    Some(profile) => Some(self.mcp.use_profile(profile).await?),
                    None => None,
                };
                let (session, mut applied) = manager
                    .configure(&c.id, c.settings)
                    .await
                    .map_err(sessions_error)?;
                if let Some(profile) = profile {
                    let (name, generation) = (profile.profile().to_owned(), profile.generation());
                    drop(profile);
                    // The running process follows the new profile where its agent can.
                    let live = self.session_profile_live(&c.id, &name, generation).await?;
                    applied.mcp_profile = Some(if live.apply == navak_ipc::McpApply::Live {
                        navak_core::model::SettingApplied::Now
                    } else {
                        navak_core::model::SettingApplied::NextStart
                    });
                }
                Ok(Reply::Configured(Configured {
                    session: Box::new(session),
                    applied,
                }))
            }
            Call::ModelsList(q) => match q.provider.as_ref() {
                Some(provider) if provider.builtin_agent().is_none() => self
                    .providers
                    .model_list(provider, q.agent)
                    .await
                    .map(Reply::Models),
                provider => {
                    only_builtin_provider(provider, q.agent)?;
                    self.models.list(q.agent).await.map(Reply::Models)
                }
            },
            Call::RequestsList(q) => {
                if let Some(id) = &q.session_id {
                    // An unknown session is an error, not a session asking nothing.
                    manager.session(id).await.map_err(sessions_error)?;
                }
                Ok(Reply::Requests(manager.requests(q.session_id.as_ref())))
            }
            Call::RequestsInput(q) => {
                let (input, input_bytes) =
                    manager
                        .request_input(&q.request_id)
                        .map_err(|err| match err {
                            // Unlike an answer that lost a race, asking to see a
                            // request that is gone finds nothing to show.
                            navak_sessions::Error::RequestNotOpen(_) => {
                                RpcError::new(ErrorCode::NotFound, err.to_string())
                            }
                            navak_sessions::Error::RequestInputTooLarge { .. } => {
                                RpcError::new(ErrorCode::TooLarge, err.to_string())
                            }
                            other => sessions_error(other),
                        })?;
                Ok(Reply::RequestInput(navak_ipc::RequestInput {
                    request_id: q.request_id,
                    // One copy for the reply; the held one stays for the answer.
                    input: (*input).clone(),
                    input_bytes,
                }))
            }
            Call::RequestsAnswer(a) => {
                if a.remember.is_some() && manager.is_browser_snapshot_request(&a.request_id) {
                    return Err(RpcError::bad_request(
                        "a browser snapshot decision applies to one pending read",
                    ));
                }
                let Some(scope) = a.remember else {
                    manager
                        .answer_request(&a.request_id, a.answer)
                        .await
                        .map_err(sessions_error)?;
                    return Ok(Reply::Done);
                };
                self.answer_remembering(a.request_id, a.answer, scope)
                    .await
                    .map(|()| Reply::Done)
            }
            Call::SessionsSleep(r) => {
                manager.sleep(&r.id).await.map_err(sessions_error)?;
                Ok(Reply::Done)
            }
            Call::SessionsKill(r) => {
                let killed = manager.kill(&r.id).await.map_err(sessions_error)?;
                // A kill ends everything the session runs, its terminals included.
                self.terminals.session_killed(&r.id).await;
                Ok(Reply::Killed(killed))
            }
            Call::SessionsDelete(r) => {
                manager.delete(&r.id).await.map_err(sessions_error)?;
                self.mcp.forget_session(r.id.as_str());
                // Before the answer, also a terminal that was starting: none outlives it.
                self.terminals.session_killed(&r.id).await;
                Ok(Reply::Done)
            }
            Call::SessionsRuntime(r) => {
                // An unknown session is an error, not a session with nothing going on.
                let session = manager.session(&r.id).await.map_err(sessions_error)?;
                Ok(Reply::SessionRuntime(runtime_of(manager, &session)))
            }
            Call::SessionsSummaries(params) => {
                Ok(Reply::SummaryPage(self.summaries(params).await?))
            }
            Call::SessionsPin(p) => manager
                .set_pinned(&p.id, p.pinned)
                .await
                .map(session_reply)
                .map_err(sessions_error),
            Call::SessionsArchive(a) => if a.archived {
                manager.archive(&a.id).await
            } else {
                manager.unarchive(&a.id).await
            }
            .map(session_reply)
            .map_err(sessions_error),
            Call::SessionsRename(r) => {
                // Measured as it will be stored: runs of whitespace become one space.
                let title = r
                    .title
                    .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "));
                if title
                    .as_ref()
                    .is_some_and(|t| t.chars().count() > MAX_TITLE_CHARS)
                {
                    return Err(RpcError::bad_request(format!(
                        "the title is longer than {MAX_TITLE_CHARS} characters"
                    )));
                }
                manager
                    .rename(&r.id, title)
                    .await
                    .map(session_reply)
                    .map_err(sessions_error)
            }
            Call::SessionsMarkRead(r) => manager
                .mark_read(&r.id)
                .await
                .map(session_reply)
                .map_err(sessions_error),
            Call::QueueResume(r) => {
                manager.resume_queue(&r.id).await.map_err(sessions_error)?;
                Ok(Reply::Done)
            }
            Call::QueueList(r) => {
                // An unknown session is an error, not an empty queue.
                manager
                    .session(&r.session_id)
                    .await
                    .map_err(sessions_error)?;
                match r.open_only {
                    // A client from before 1.13: the bare list, bounded
                    // like any other so a long history cannot outgrow a frame.
                    None => manager
                        .recent_queue(&r.session_id)
                        .await
                        .map(|page| Reply::QueueItems(page.items)),
                    Some(true) => manager.open_queue(&r.session_id).await.map(|items| {
                        Reply::QueueList(navak_ipc::QueueList {
                            items,
                            truncated: false,
                        })
                    }),
                    Some(false) => manager.recent_queue(&r.session_id).await.map(|page| {
                        Reply::QueueList(navak_ipc::QueueList {
                            items: page.items,
                            truncated: page.truncated,
                        })
                    }),
                }
                .map_err(sessions_error)
            }
            Call::QueueEdit(edit) => manager
                .edit_queued(edit.item_id, &edit.text)
                .await
                .map(Reply::QueueItem)
                .map_err(sessions_error),
            Call::QueueMove(mv) => manager
                .move_queued(mv.item_id, mv.position)
                .await
                .map(Reply::QueueItem)
                .map_err(sessions_error),
            Call::QueueCancel(r) => manager
                .cancel_queued(r.item_id)
                .await
                .map(Reply::QueueItem)
                .map_err(sessions_error),
            Call::HistoryRescan => manager
                .rescan_history()
                .await
                .map(|stats| Reply::Rescan(history::summary(&stats)))
                .map_err(sessions_error),
            Call::ResourcesSnapshot => Ok(Reply::Resources(self.resources().await?)),
            Call::McpStatus => {
                let mut status = self.mcp.status().await?;
                status.codex_unmanaged = manager
                    .unmanaged_mcp_servers()
                    .into_iter()
                    .map(|(session_id, servers)| navak_ipc::CodexUnmanagedServers {
                        session_id,
                        servers,
                    })
                    .collect();
                Ok(Reply::McpStatus(status))
            }
            Call::McpRestart(r) => {
                self.mcp.restart(&r.server).await?;
                Ok(Reply::Done)
            }
            Call::McpStop(r) => {
                self.mcp.stop(&r.server).await?;
                Ok(Reply::Done)
            }
            Call::McpRelease(r) => self.mcp.release(&r.server, &r.client).map(Reply::Flag),
            Call::McpCalls(params) => self.mcp.calls(params).map(Reply::McpCalls),
            Call::McpReload(params) => {
                let confirm = match params {
                    Some(params) if params.confirm => Some(params.base.ok_or_else(|| {
                        RpcError::bad_request(
                            "confirm needs base: the fingerprint of the reload that listed the \
                             held servers",
                        )
                    })?),
                    _ => None,
                };
                let rules = |server: &navak_core::mcp::ServerName| self.rules_naming(server);
                let (applied, held) = self.mcp.reload(confirm, &rules).await?;
                let summary = crate::mcp_edit::summary_of(
                    &applied.report,
                    held.clone(),
                    &applied.fingerprint,
                );
                self.announce_mcp(applied, held).await;
                Ok(Reply::McpReload(summary))
            }
            Call::McpProfiles => self.mcp.profiles().map(Reply::McpProfiles),
            Call::McpImport(params) => {
                let rules = |server: &navak_core::mcp::ServerName| self.rules_naming(server);
                let (mut summary, applied) = self.mcp.import(params, &rules).await?;
                if let Some((applied, held)) = applied {
                    for server in &held {
                        summary.warnings.push(format!(
                            "server {} is not served yet: tool rules or stored secrets name it; \
                             check them, run `navak mcp reload` and confirm what it lists",
                            server.server
                        ));
                    }
                    self.announce_mcp(applied, held).await;
                }
                Ok(Reply::McpImport(summary))
            }
            Call::McpConfig => self.mcp.config_view().map(Reply::McpConfig),
            Call::McpServerAdd(save) => self
                .mcp_save_server(save, true)
                .await
                .map(Reply::McpApplied),
            Call::McpServerUpdate(save) => self
                .mcp_save_server(save, false)
                .await
                .map(Reply::McpApplied),
            Call::McpServerRemove(remove) => {
                self.mcp_remove_server(remove).await.map(Reply::McpApplied)
            }
            Call::McpProfileSet(set) => self.mcp_set_profile(set).await.map(Reply::McpApplied),
            Call::McpProfileRemove(remove) => {
                self.mcp_remove_profile(remove).await.map(Reply::McpApplied)
            }
            Call::McpSessionProfile(params) => self
                .mcp_session_profile(params)
                .await
                .map(Reply::McpSessionApplied),
            Call::McpSessions => Ok(Reply::McpSessions(self.mcp.session_views())),
            Call::McpSecretSet(set) => {
                self.mcp
                    .secret_set(set.server, set.name, set.value, set.confirm)
                    .await?;
                Ok(Reply::Done)
            }
            Call::McpSecretRemove(r) => self
                .mcp
                .secret_remove(r.server, r.name)
                .await
                .map(Reply::Flag),
            Call::McpSecretList(r) => self
                .mcp
                .secret_list(r.server)
                .await
                .map(Reply::McpSecretNames),
            Call::WorktreesCreate(create) => self
                .git
                .create(create)
                .await
                .map(|created| Reply::WorktreeCreated(Box::new(created))),
            Call::WorktreesList => self.git.list().await.map(Reply::Worktrees),
            Call::WorktreesRemove(remove) => self
                .git
                .remove(remove)
                .await
                .map(|removal| Reply::WorktreeRemoval(Box::new(removal))),
            Call::GitStatus(r) => self.git.status(&r.session_id).await.map(Reply::GitStatus),
            Call::GitDiff(query) => self.git.diff(query).await.map(Reply::GitDiff),
            Call::GitApply(apply) => self.git.apply(apply).await.map(|()| Reply::Done),
            Call::GitCommit(commit) => self
                .git
                .commit(&commit.session_id, commit.message)
                .await
                .map(|oid| Reply::GitCommitted(navak_ipc::GitCommitted { oid })),
            Call::GitBranches(r) => self
                .git
                .branches(&r.session_id)
                .await
                .map(Reply::GitBranches),
            Call::GitSwitch(s) => self
                .git
                .switch(&s.session_id, s.branch)
                .await
                .map(|()| Reply::Done),
            Call::GitBranchCreate(b) => self
                .git
                .branch_create(&b.session_id, b.name, b.start)
                .await
                .map(|()| Reply::Done),
            Call::FilesList(query) => self.files.list(query).await.map(Reply::FileListing),
            Call::FilesRead(query) => self.files.read(query).await.map(Reply::FilePage),
            Call::TerminalsInput(input) => self.terminals.input(&input).map(|()| Reply::Done),
            Call::TerminalsResize(resize) => {
                self.terminals.resize(&resize).await.map(|()| Reply::Done)
            }
            Call::TerminalsClose(r) => self.terminals.close(&r.id).await.map(|()| Reply::Done),
            Call::TerminalsList(q) => self
                .terminals
                .list(q.session_id.as_ref())
                .await
                .map(Reply::Terminals),
            Call::TerminalsSnapshot(q) => self
                .terminals
                .snapshot(q)
                .await
                .map(|s| Reply::TerminalSnapshot(Box::new(s))),
            Call::SessionsHandoff(params) => match params.mode.unwrap_or_default() {
                navak_ipc::HandoffMode::Preview => crate::handoff::preview(self, &params)
                    .await
                    .map(Reply::HandoffPreview),
                navak_ipc::HandoffMode::Create => crate::handoff::create(self, params)
                    .await
                    .map(|done| Reply::HandoffDone(Box::new(done))),
            },
            Call::ReviewsEstimate(q) => self.reviews.estimate(q).await.map(Reply::ReviewEstimate),
            Call::ReviewsStart(s) => self
                .reviews
                .start(s.estimate_id)
                .await
                .map(|started| Reply::ReviewStarted(Box::new(started))),
            Call::ReviewsGet(r) => self
                .reviews
                .get(r.id)
                .await
                .map(|report| Reply::ReviewReport(Box::new(report))),
            Call::ReviewsList(q) => self.reviews.list(q).await.map(Reply::ReviewList),
            Call::OutboxList(q) => self.outbox.list(q).await.map(Reply::OutboxPage),
            Call::OutboxGet(r) => self
                .outbox
                .get(r.id)
                .await
                .map(|detail| Reply::OutboxDetail(Box::new(detail))),
            Call::OutboxDecide(_) => Err(navak_ipc::roles::forbidden("outbox.decide")),
            Call::OutboxRetry(_) => Err(navak_ipc::roles::forbidden("outbox.retry")),
            Call::OutboxEdit(e) => self
                .outbox
                .edit(e)
                .await
                .map(|entry| Reply::OutboxEntry(Box::new(entry))),
            Call::ReviewsCancel(r) => self
                .reviews
                .cancel(r.id)
                .await
                .map(|run| Reply::ReviewRun(Box::new(run))),
            Call::ScheduleList => self.schedule.list().await.map(Reply::ScheduleTasks),
            Call::ScheduleGet(r) => self
                .schedule
                .get(r.id)
                .await
                .map(|detail| Reply::ScheduleTaskDetail(Box::new(detail))),
            Call::ScheduleSave(mut s) => {
                self.providers.prepare_task(&mut s.task).await?;
                self.schedule
                    .save(s.task)
                    .await
                    .map(|view| Reply::ScheduleTask(Box::new(view)))
            }
            Call::ScheduleDelete(r) => self.schedule.delete(r.id).await.map(|()| Reply::Done),
            Call::ScheduleSetEnabled(s) => self
                .schedule
                .set_enabled(s.id, s.enabled)
                .await
                .map(|view| Reply::ScheduleTask(Box::new(view))),
            Call::ScheduleRunNow(r) => self
                .schedule
                .run_now(r.id)
                .await
                .map(|run| Reply::ScheduleRun(Box::new(run))),
            Call::ScheduleRuns(q) => self.schedule.runs(q).await.map(Reply::ScheduleRunPage),
            Call::ScheduleImportPreview => self
                .schedule
                .import_preview(Vec::new())
                .await
                .map(|preview| Reply::ScheduleImportPreview(Box::new(preview))),
            Call::ScheduleImportPreviewSelected(i) if i.folders.is_empty() => {
                Err(RpcError::bad_request("select at least one task folder"))
            }
            Call::ScheduleImportPreviewSelected(i) => self
                .schedule
                .import_preview(i.folders)
                .await
                .map(|preview| Reply::ScheduleImportPreview(Box::new(preview))),
            Call::LimitsGet => Ok(Reply::Limits(Box::new(self.rate_limits.view()))),
            Call::RulesList => Ok(Reply::Rules(self.tool_rules.list())),
            Call::RulesSave(save) => self
                .tool_rules
                .save(&save.text)
                .await
                .map(|ids| Reply::RulesSaved(navak_ipc::RulesSaved { ids })),
            Call::RulesDelete(d) => self.tool_rules.delete(&d.id).await.map(|()| Reply::Done),
            Call::RulesTest(test) => self.rules_test(*test).await.map(Reply::RuleTest),
            Call::ScheduleImport(i) => self
                .schedule
                .import(i)
                .await
                .map(|done| Reply::ScheduleImported(Box::new(done))),
            Call::SearchQuery(q) => self
                .search
                .query_named(q, &self.store)
                .await
                .map(Reply::SearchResults),
            Call::SearchStatus => Ok(Reply::SearchStatus(self.search.status().await)),
            Call::SearchRebuild => self.search.rebuild().await.map(Reply::SearchStatus),
            Call::SkillsList(q) => self.skills.list(q).await.map(Reply::Skills),
            Call::SkillsSetState(s) => self.skills.set_state(s).await.map(|()| Reply::Done),
            Call::SkillsSearch(q) => self.skills.search(q).await.map(Reply::SkillCatalog),
            Call::SkillsPreview(p) => self
                .skills
                .preview(p)
                .await
                .map(|v| Reply::SkillPreview(Box::new(v))),
            Call::SkillsInstall(i) => self.skills.install(i).await.map(Reply::SkillInstalled),
            Call::NotesList(q) => self.notes.list(q).await.map(Reply::Notes),
            Call::NotesSearch(q) => self.notes.search(q).await.map(Reply::NoteHits),
            Call::NotesRead(r) => self.notes.read(r).await.map(|n| Reply::Note(Box::new(n))),
            Call::NotesCapture(c) => self.capture_note(c).await.map(Reply::NoteCaptured),
            Call::ResourcesKill(k) => self.kill_process(k, false).await.map(|()| Reply::Done),
            Call::RepliesStart(r) => self
                .replies()?
                .start(r.session_id, r.draft)
                .await
                .map(|v| Reply::ReplyView(Box::new(v))),
            Call::RepliesAdvance(r) => self
                .replies()?
                .advance(r.reply_id, r.action)
                .await
                .map(|v| Reply::ReplyView(Box::new(v))),
            Call::RepliesGet(r) => self
                .replies()?
                .get(r.reply_id)
                .await
                .map(|v| Reply::ReplyView(Box::new(v))),
            Call::RepliesList(r) => self.replies()?.list(r.session_id).await.map(Reply::Replies),
            // Answered in `handle`: they need the connection.
            Call::ResourcesSubscribe(_) | Call::ResourcesUnsubscribe => {
                Err(RpcError::internal("answered with the connection"))
            }
            Call::PreviewConfig(request) => crate::preview_config::read(self, request.session_id)
                .await
                .map(|reply| Reply::PreviewConfig(Box::new(reply))),
            Call::PreviewReview(request) => {
                crate::preview_config::review::request(&self.store, &self.outbox, request)
                    .await
                    .map(Reply::PreviewReview)
            }
            Call::ArtifactLibrary(request) => self
                .artifacts
                .apply(request)
                .await
                .map(|view| Reply::ArtifactLibrary(Box::new(view))),
            Call::PairingOffer(_)
            | Call::PairingList
            | Call::PairingConfirm(_)
            | Call::PairingRefuse(_) => Err(navak_ipc::roles::forbidden(call.method())),
            Call::DesktopRequestAccess(_)
            | Call::DesktopCardNext
            | Call::DesktopDecide(_)
            | Call::DesktopCheck(_)
            | Call::DesktopSnapshot(_)
            | Call::DesktopApps(_)
            | Call::DesktopGrant(_)
            | Call::DesktopReload
            | Call::DesktopRevoke(_) => Err(navak_ipc::roles::forbidden(call.method())),
            Call::ThemePeer(_) => Err(navak_ipc::roles::forbidden("sync.theme_peer")),
            Call::Plugins(request) => self
                .plugins
                .apply(request)
                .await
                .map(|result| Reply::Plugins(Box::new(result))),
            Call::SyncTheme(request) => {
                let machine = self
                    .store
                    .call(|db| Ok(db.installation_id().clone()))
                    .await
                    .map_err(store_error)?;
                let file = self.appearance_file.clone();
                let current = tokio::task::spawn_blocking(move || {
                    use navak_remote::{Clock as _, SystemClock, theme};
                    theme::exchange(&file, &machine, request.incoming, SystemClock.now())
                })
                .await
                .map_err(|_| RpcError::internal("theme worker failed"))?
                .map_err(|error| match error {
                    navak_remote::theme::ThemeError::Future
                    | navak_remote::theme::ThemeError::Conflict => {
                        RpcError::bad_request(error.to_string())
                    }
                    _ => RpcError::internal(error.to_string()),
                })?;
                Ok(Reply::Theme(navak_ipc::ThemeExchangeResult { current }))
            }
            Call::DevicesList(query) => self.devices.list(query).await.map(Reply::Devices),
            Call::DevicesRevoke(target) => {
                self.devices.revoke(target).await.map(Reply::DeviceRevoked)
            }
            Call::TelegramSettings(action) => self
                .telegram
                .apply(action)
                .await
                .map(|state| Reply::Telegram(Box::new(state))),
            Call::CompatStatus => Ok(Reply::CompatStatus(Box::new(self.compat.status().await))),
            Call::CompatCheck => self
                .compat
                .check_now()
                .await
                .map(|s| Reply::CompatStatus(Box::new(s))),
            Call::GhPrView(v) => self.gh.pr_view(v).await.map(|pr| Reply::GhPr(Box::new(pr))),
            Call::GhPrCreate(c) => self
                .gh
                .pr_create(c)
                .await
                .map(|e| Reply::OutboxEntry(Box::new(self.outbox.shown(e)))),
            Call::GhPush(p) => self
                .gh
                .push(p)
                .await
                .map(|e| Reply::OutboxEntry(Box::new(self.outbox.shown(e)))),
            Call::CodexConfigWrite(w) => self
                .write_codex_config(w)
                .await
                .map(|w| Reply::CodexConfigWritten(Box::new(w))),
            Call::InstructionsRead(r) => self
                .read_instructions(r)
                .await
                .map(|v| Reply::Instructions(Box::new(v))),
            Call::InstructionsWrite(w) => self
                .write_instructions(w)
                .await
                .map(Reply::InstructionsWritten),
            Call::ProvidersList => self.providers.list().await.map(Reply::Providers),
            Call::ProvidersRefresh(r) => self.providers.refresh(r.id).await.map(Reply::Providers),
            Call::ProvidersSave(save) => self
                .providers
                .save(*save)
                .await
                .map(|saved| Reply::ProviderSaved(Box::new(saved))),
            Call::ProvidersSetKey(set) => self.providers.set_key(set).await.map(|()| Reply::Done),
            Call::ProvidersClearKey(r) => {
                self.providers.clear_key(r.id).await.map(|()| Reply::Done)
            }
            Call::ProvidersDelete(d) => self.providers.delete(d).await.map(Reply::ProviderDeletion),
            Call::ProvidersTest(t) => self.providers.test(t).await.map(Reply::ProviderCheck),
            Call::ProvidersModels(t) => self.providers.models(t).await.map(Reply::ProviderModels),
            Call::ProvidersSetDefault(r) => {
                self.providers.set_default(r.id).await.map(|()| Reply::Done)
            }
            Call::SessionsSetProvider(s) => self
                .providers
                .set_session_provider(s)
                .await
                .map(session_reply),
            Call::SessionsTranscript(_)
            | Call::SessionsToolOutput(_)
            | Call::SessionsImage(_)
            | Call::FilesWatch(_)
            | Call::FilesUnwatch(_)
            | Call::TerminalsOpen(_)
            | Call::TerminalsSubscribe(_)
            | Call::TerminalsUnsubscribe(_)
            | Call::HookCheck(_) => Err(RpcError::internal(format!(
                "`{}` is routed before dispatch",
                call.method()
            ))),
            // The server answers these itself; reaching here is a server bug.
            Call::Hello(_)
            | Call::EventsResume(_)
            | Call::EventsSubscribe(_)
            | Call::EventsUnsubscribe(_)
            | Call::SummariesSubscribe
            | Call::SummariesUnsubscribe
            | Call::EngineSubscribe
            | Call::EngineUnsubscribe => Err(RpcError::internal(format!(
                "`{}` is handled by the server",
                call.method()
            ))),
        }
    }

    async fn status(&self) -> Result<EngineStatus, RpcError> {
        let sessions = self
            .store
            .call(|db| {
                let count = |state| {
                    let filter = SessionFilter {
                        state: Some(state),
                        ..SessionFilter::default()
                    };
                    db.count_sessions(&filter)
                        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
                };
                Ok(SessionCounts {
                    asleep: count(SessionState::Asleep)?,
                    waking: count(SessionState::Waking)?,
                    active: count(SessionState::Active)?,
                    idle: count(SessionState::Idle)?,
                    failed: count(SessionState::Failed)?,
                })
            })
            .await
            .map_err(store_error)?;
        let limits = self.limits;
        Ok(EngineStatus {
            engine_version: env!("CARGO_PKG_VERSION").to_owned(),
            pid: std::process::id(),
            uptime_ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            sessions,
            live_process_limit: limits.max_interactive + limits.max_background,
            max_interactive: Some(limits.max_interactive),
            max_background: Some(limits.max_background),
            idle_sleep_secs: Some(limits.idle_sleep.as_secs()),
            agent_cli: Some(self.cli.status()),
            ..EngineStatus::default()
        })
    }

    async fn list(&self, params: ListSessions) -> Result<SessionPage, RpcError> {
        let filter = crate::session_filter::session_filter(params);
        let page = self
            .manager
            .sessions(filter.clone())
            .await
            .map_err(sessions_error)?;
        // A short first page is the whole result; only a full page needs a count.
        let total = if filter.offset == 0 && page.len() < filter.limit as usize {
            page.len() as u64
        } else {
            self.store
                .call(move |db| db.count_sessions(&filter))
                .await
                .map_err(store_error)?
        };
        let runtime = page
            .iter()
            .map(|session| runtime_of(&self.manager, session))
            .filter(|r| r.queue_paused || r.waiting_for_slot || r.limit_paused)
            .collect();
        Ok(SessionPage {
            sessions: page,
            total,
            runtime,
        })
    }

    async fn summaries(&self, params: ListSummaries) -> Result<SummaryPage, RpcError> {
        let after = params
            .cursor
            .as_deref()
            .map(|token| SummaryCursor::parse(token, params.order))
            .transpose()
            .map_err(store_error)?;
        let filter = SummaryFilter {
            archived: match params.view {
                SummaryView::Active => Some(false),
                SummaryView::Archived => Some(true),
                SummaryView::All => None,
            },
            project: params.project_id,
            query: params.query,
            order: params.order,
            after,
            limit: params.limit.min(MAX_SUMMARY_LIMIT),
        };
        let page = self
            .store
            .call(move |db| db.session_summaries(&filter))
            .await
            .map_err(store_error)?;
        Ok(SummaryPage {
            summaries: page.rows,
            next_cursor: page.next.map(|cursor| cursor.to_token()),
            total: page.total,
            revision: page.revision,
        })
    }

    async fn create(&self, create: navak_ipc::CreateSession) -> Result<Session, RpcError> {
        let navak_ipc::CreateSession {
            session: mut new,
            worktree,
        } = create;
        // A custom provider is checked and fills its own defaults; the built-in one is
        // stored as none, like every session made before.
        self.providers.prepare_session(&mut new).await?;
        let custom = new.provider.is_some();
        let cwd = Path::new(&new.cwd);
        if !cwd.is_absolute() {
            return Err(RpcError::bad_request(format!(
                "the working directory must be an absolute path: {}",
                new.cwd
            )));
        }
        if !cwd.is_dir() {
            return Err(RpcError::bad_request(format!(
                "the working directory does not exist: {}",
                new.cwd
            )));
        }
        // The configured default model is the user's own sign-in's; a custom provider
        // has its own.
        // An ACP agent names its own models.
        if new.model.is_none() && !custom && new.agent.is_builtin() {
            new.model.clone_from(&self.default_model);
        }
        // Stored with the session, so a later change of the default does not
        // move existing sessions to other servers.
        let profile = new
            .mcp_profile
            .get_or_insert_with(|| self.mcp.default_profile().to_owned());
        // Checked under the edits lock and kept until the session is stored:
        // `mcp.profile.remove` cannot take the profile away between this check
        // and the new row. The lock itself is not held while the worktree is made.
        let _profile = self.mcp.use_profile(profile).await?;
        let Some(options) = worktree else {
            return self.manager.create(new).await.map_err(sessions_error);
        };
        // Checked before anything is made: the worktree would be taken back anyway.
        if new.agent == AgentKind::Codex {
            navak_agents::codex::Preset::parse(new.permission_mode.as_deref())
                .map_err(|err| RpcError::bad_request(err.to_string()))?;
        }
        let (stored, made) = self
            .git
            .make_for_session(&new.cwd, &options, new.title.as_deref())
            .await?;
        new.cwd.clone_from(&stored.path);
        match self.manager.create_in(new, Some(stored)).await {
            Ok(session) => {
                self.git.session_created(made).await;
                Ok(session)
            }
            Err(err) => {
                self.git.take_back(made).await;
                Err(sessions_error(err))
            }
        }
    }

    /// `resources.snapshot`: the engine, every session and every MCP server
    /// out of one read of the process list, so the parts add up.
    ///
    /// Runs on a blocking thread and reads only what the session actors and
    /// the gateway publish: it never waits for a session, and no session
    /// waits for it.
    async fn resources(&self) -> Result<ResourceSnapshot, RpcError> {
        let started = Instant::now();
        // Read before the process list: a process younger than these readings
        // only reuses the pid of one that has ended since (see `tree_created_by`).
        let servers = self.mcp.servers();
        let servers_read_at = std::time::SystemTime::now();
        let roots = self.manager.session_roots();
        let (mut snapshot, seen) =
            tokio::task::spawn_blocking(move || build_snapshot(&roots, &servers, servers_read_at))
                .await
                .map_err(|err| RpcError::internal(err.to_string()))?
                .map_err(|err| {
                    RpcError::internal(format!("cannot read the process list: {err}"))
                })?;
        if let Ok(mut kept) = self.seen_processes.lock() {
            *kept = seen;
        }
        snapshot.took_us = Some(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
        Ok(snapshot)
    }

    /// `codex.config.write`: the owner's edits, written by a short-lived Codex.
    async fn write_codex_config(
        &self,
        write: navak_ipc::CodexConfigWrite,
    ) -> Result<navak_ipc::CodexConfigWritten, RpcError> {
        if write.edits.is_empty() {
            return Err(RpcError::bad_request("no edits"));
        }
        let (spawner, dir) = &self.codex_config;
        let codex = spawner.codex().map_err(|err| {
            RpcError::new(
                ErrorCode::Unavailable,
                format!("Codex is not installed: {err}"),
            )
        })?;
        let edits = write
            .edits
            .into_iter()
            .map(|edit| {
                serde_json::json!({
                    "keyPath": edit.key_path,
                    "value": edit.value,
                    "mergeStrategy": match edit.merge {
                        navak_ipc::CodexMerge::Replace => "replace",
                        navak_ipc::CodexMerge::Upsert => "upsert",
                    },
                })
            })
            .collect();
        let written =
            codex
                .write_config(dir.clone(), None, edits)
                .await
                .map_err(|err| match err {
                    navak_sessions::ConfigWriteError::Conflict => {
                        RpcError::conflict(err.to_string())
                    }
                    navak_sessions::ConfigWriteError::Backup(_) => {
                        RpcError::internal(err.to_string())
                    }
                    other => RpcError::new(ErrorCode::Unavailable, other.to_string()),
                })?;
        tracing::info!(
            overridden = written.overridden,
            "codex: config.toml written at the owner's request"
        );
        Ok(navak_ipc::CodexConfigWritten {
            file: written.file.display().to_string(),
            version: written.version,
            backup: written.backup.map(|b| b.display().to_string()),
            overridden: written.overridden,
        })
    }

    /// The replies, or `unavailable` when the built-in pipeline did not load.
    fn replies(&self) -> Result<&crate::replies::Replies, RpcError> {
        self.replies.as_ref().ok_or_else(|| {
            RpcError::new(
                ErrorCode::Unavailable,
                "replies are off: the built-in pipeline did not load",
            )
        })
    }

    /// `resources.kill`: ends one process of a session's tree, read again now, if it was
    /// created when the client (or the last snapshot) says. Never the engine itself, and
    /// never a process outside a session's tree.
    async fn kill_process(
        &self,
        kill: navak_ipc::KillProcess,
        needs_creation_time: bool,
    ) -> Result<(), RpcError> {
        if kill.pid == navak_win::process::current_pid() {
            return Err(RpcError::bad_request("the engine does not end itself"));
        }
        if needs_creation_time && kill.created_at.is_none() {
            return Err(RpcError::bad_request(
                "name the process by its creation time as the snapshot showed it",
            ));
        }
        let expected = match kill.created_at {
            Some(created) => Some(created),
            None => self
                .seen_processes
                .lock()
                .ok()
                .and_then(|seen| seen.get(&(kill.session_id.clone(), kill.pid)).copied()),
        };
        let Some(expected) = expected else {
            return Err(RpcError::conflict(
                "the creation time of this process is unknown: take a resources snapshot first",
            ));
        };
        let roots = self.manager.session_roots();
        let session = kill.session_id.clone();
        let pid = kill.pid;
        let ended = tokio::task::spawn_blocking(move || {
            let snapshot = navak_win::process::snapshot().map_err(|err| {
                RpcError::internal(format!("cannot read the process list: {err}"))
            })?;
            let in_tree = roots
                .resources_in(&snapshot)
                .iter()
                .any(|s| s.session_id == session && s.processes.iter().any(|p| p.pid == pid));
            if !in_tree {
                return Err(RpcError::not_found(format!(
                    "process {pid} is not in the tree of session {}",
                    session.0
                )));
            }
            navak_win::process::terminate_if_created(pid, expected)
                .map_err(|err| RpcError::conflict(format!("process {pid} was not ended: {err}")))
        })
        .await
        .map_err(|err| RpcError::internal(err.to_string()))??;
        match ended {
            navak_win::process::Terminated::Ended => {
                tracing::info!(session = %kill.session_id.0, pid, "resources: ended one process");
                Ok(())
            }
            navak_win::process::Terminated::OtherProcess => Err(RpcError::conflict(format!(
                "process {pid} is another process than the one shown (its pid was reused)"
            ))),
        }
    }
}

/// Reads the process list once and splits it into the engine, the sessions
/// and the MCP servers, with their sum.
fn build_snapshot(
    roots: &navak_sessions::SessionRoots,
    servers: &[navak_core::mcp::ServerStatus],
    servers_read_at: std::time::SystemTime,
) -> Result<(ResourceSnapshot, SeenProcesses), navak_win::Error> {
    let snapshot = navak_win::process::snapshot()?;
    let taken_at = now_ms();
    let engine = engine_process(&snapshot)?;
    let sessions = roots.resources_in(&snapshot);
    let seen = sessions
        .iter()
        .flat_map(|s| {
            s.processes.iter().filter_map(|p| {
                snapshot
                    .created(p.pid)
                    .map(|created| ((s.session_id.clone(), p.pid), created))
            })
        })
        .collect();
    let mcp = crate::mcp::server_trees(servers, servers_read_at, &snapshot);
    let mut total = ResourceTotals::default();
    total.add_process(&engine);
    for session in &sessions {
        total.add(&session.totals());
    }
    for server in &mcp {
        total.add(&server.totals());
    }
    Ok((
        ResourceSnapshot {
            engine,
            sessions,
            mcp,
            total: Some(total),
            taken_at: Some(taken_at),
            took_us: None,
            system_processes: Some(u32::try_from(snapshot.len()).unwrap_or(u32::MAX)),
        },
        seen,
    ))
}

/// Now, in Unix milliseconds.
fn now_ms() -> navak_core::model::Timestamp {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or_default()
}

/// The engine's own process, with its parent and memory: from `snapshot`,
/// or asked directly if the list somehow missed it.
fn engine_process(
    snapshot: &navak_win::process::Snapshot,
) -> Result<ProcessInfo, navak_win::Error> {
    let pid = navak_win::process::current_pid();
    if let Some(info) = snapshot.get(pid) {
        return Ok(info.clone());
    }
    let memory = navak_win::process::memory_of(pid)?;
    Ok(ProcessInfo {
        pid,
        parent_pid: 0,
        name: "navak-engine.exe".to_owned(),
        working_set_bytes: memory.working_set_bytes,
        private_bytes: memory.private_bytes,
        private_working_set_bytes: memory.private_working_set_bytes,
        cpu_time_ms: None,
        created_at: None,
    })
}

/// The paused and waiting flags of this session. Only subscription queues share
/// the agent's subscription hold, including when the session is asleep.
fn runtime_of(manager: &SessionManager, session: &Session) -> SessionRuntime {
    let status = manager.runtime(&session.id);
    let agent = session.agent;
    let limit_paused = session.provider.is_none() && manager.is_limit_held(agent);
    SessionRuntime {
        session_id: session.id.clone(),
        queue_paused: status.paused,
        waiting_for_slot: status.waiting_for_slot,
        outbox_unguarded: status.outbox_unguarded,
        limit_paused,
        limit_hold: limit_paused.then(|| navak_ipc::LimitHold {
            agent,
            resume_at: manager.limit_resume_at(agent),
        }),
    }
}

/// [`runtime_of`] as a `session.runtime` event.
pub(crate) fn runtime_event(manager: &SessionManager, session: &Session) -> navak_ipc::Event {
    let runtime = runtime_of(manager, session);
    navak_ipc::Event::SessionRuntime {
        session_id: runtime.session_id,
        queue_paused: runtime.queue_paused,
        waiting_for_slot: runtime.waiting_for_slot,
        limit_paused: runtime.limit_paused,
        outbox_unguarded: runtime.outbox_unguarded,
        limit_hold: runtime.limit_hold,
    }
}

/// The live settings as the protocol carries them.
pub(crate) fn live_to_protocol(live: navak_sessions::LiveSettings) -> navak_ipc::LiveSettings {
    use navak_ipc::SettingName;
    use navak_sessions::LiveSetting;
    navak_ipc::LiveSettings {
        settings: live.settings,
        unconfirmed: live
            .unconfirmed
            .into_iter()
            .map(|setting| match setting {
                LiveSetting::Model => SettingName::Model,
                LiveSetting::Effort => SettingName::Effort,
                LiveSetting::PermissionMode => SettingName::PermissionMode,
            })
            .collect(),
    }
}

fn session_reply(session: Session) -> Reply {
    Reply::Session(Box::new(session))
}

/// The protocol error for a store failure.
pub(crate) fn store_error(err: navak_store::Error) -> RpcError {
    let message = err.to_string();
    store_error_ref(&err, message)
}

/// The protocol error for a session manager failure.
pub(crate) fn sessions_error(err: navak_sessions::Error) -> RpcError {
    use navak_sessions::Error as E;
    let code = match &err {
        E::Store(inner) => return store_error_ref(inner, err.to_string()),
        E::Busy(_) | E::Live(_) | E::RequestNotOpen(_) => ErrorCode::Conflict,
        E::BadRequest(_) => ErrorCode::BadRequest,
        E::Deleted(_) => ErrorCode::NotFound,
        E::ShuttingDown => ErrorCode::Unavailable,
        E::UnsupportedAgent(_) => ErrorCode::BadRequest,
        E::NoHistoryDir => ErrorCode::Unavailable,
        E::AgentWrite(_) => ErrorCode::Unavailable,
        E::Attachment(inner) => attachments::error_code(inner),
        _ => ErrorCode::Internal,
    };
    RpcError::new(code, err.to_string())
}

fn store_error_ref(err: &navak_store::Error, message: String) -> RpcError {
    use navak_store::Error as E;
    let code = match err {
        E::SessionNotFound(_)
        | E::ProjectNotFound(_)
        | E::QueueItemNotFound(_)
        | E::ReviewNotFound(_)
        | E::OutboxNotFound(_)
        | E::HandoffDeleted
        | E::ScheduleTaskNotFound(_)
        | E::ScheduleRunNotFound(_) => ErrorCode::NotFound,
        E::ScheduleTaskBusy(_)
        | E::ScheduleTaskChanged(_)
        | E::ScheduleFull
        | E::ScheduleAlreadyImported => ErrorCode::Conflict,
        E::ScheduleNotOwned(_) => ErrorCode::Other(navak_ipc::roles::FORBIDDEN_CODE.into()),
        E::ProviderNotFound(_) => ErrorCode::NotFound,
        E::ProviderRevision { .. } | E::ProvidersFull | E::ProviderIdRetired(_) => {
            ErrorCode::Conflict
        }
        E::ScheduleInvalid(_) => ErrorCode::BadRequest,
        E::NotQueued { .. }
        | E::SessionBusy(_)
        | E::ClientMessageIdReused(_)
        | E::HandoffConflict
        | E::OutboxTransition { .. }
        | E::OutboxRevision { .. }
        | E::OutboxKeyReused
        | E::PreviewCardMismatch
        | E::OutboxOperationReused => ErrorCode::Conflict,
        E::OutboxInvalid(limit) => crate::outbox::limit_code(*limit),
        E::OutboxRevisionRequired(_) => ErrorCode::BadRequest,
        E::OutboxRetryUnconfirmed { .. } => ErrorCode::ConfirmationRequired,
        E::PickedSendExpired => {
            return RpcError::conflict(
                "preview selection expired. Remove or pick the element again",
            );
        }
        E::BadCursor(_) | E::TooManyPickedElements => ErrorCode::BadRequest,
        E::Closed => ErrorCode::Unavailable,
        _ => ErrorCode::Internal,
    };
    RpcError::new(code, message)
}

/// Before asking a CLI for its built-in models, check that the chosen account belongs
/// to that CLI. Custom accounts have their own model-list path above.
fn only_builtin_provider(
    provider: Option<&navak_core::provider::ProviderId>,
    agent: AgentKind,
) -> Result<(), RpcError> {
    match provider {
        Some(provider) if provider.builtin_agent() != Some(agent) => Err(RpcError::bad_request(
            format!("provider `{provider}` is not the built-in account for this agent"),
        )),
        _ => Ok(()),
    }
}
#[cfg(test)]
mod tests {
    use navak_core::model::{QueueItemId, QueueStatus, SessionId};

    use super::*;

    #[test]
    fn a_custom_provider_should_be_refused_and_the_built_in_one_taken() {
        use navak_core::provider::ProviderId;
        let custom = ProviderId::parse("p-deepseek").unwrap();
        let codex = ProviderId::builtin(AgentKind::Codex);

        let refused = only_builtin_provider(Some(&custom), AgentKind::Claude).unwrap_err();

        assert_eq!(refused.code, ErrorCode::BadRequest);
        assert!(only_builtin_provider(Some(&codex), AgentKind::Claude).is_err());
        assert!(only_builtin_provider(Some(&codex), AgentKind::Codex).is_ok());
        assert!(only_builtin_provider(None, AgentKind::Claude).is_ok());
    }

    #[test]
    fn unknown_session_should_map_to_not_found() {
        let err = navak_sessions::Error::Store(navak_store::Error::SessionNotFound(SessionId(
            "s".to_owned(),
        )));

        assert_eq!(sessions_error(err).code, ErrorCode::NotFound);
    }

    #[test]
    fn sleep_mid_turn_should_map_to_conflict() {
        let err = navak_sessions::Error::Busy(SessionId("s".to_owned()));

        assert_eq!(sessions_error(err).code, ErrorCode::Conflict);
    }

    #[test]
    fn editing_a_sent_message_should_map_to_conflict() {
        let err = navak_sessions::Error::Store(navak_store::Error::NotQueued {
            id: QueueItemId(1),
            status: QueueStatus::Done,
        });

        assert_eq!(sessions_error(err).code, ErrorCode::Conflict);
    }

    #[test]
    fn archiving_a_working_session_should_map_to_conflict_and_a_bad_cursor_to_bad_request() {
        let busy = navak_sessions::Error::Store(navak_store::Error::SessionBusy(SessionId(
            "s".to_owned(),
        )));

        assert_eq!(
            (
                sessions_error(busy).code,
                store_error(navak_store::Error::BadCursor("x".to_owned())).code
            ),
            (ErrorCode::Conflict, ErrorCode::BadRequest)
        );
    }

    #[test]
    fn shutting_down_should_map_to_unavailable() {
        assert_eq!(
            sessions_error(navak_sessions::Error::ShuttingDown).code,
            ErrorCode::Unavailable
        );
    }

    #[test]
    fn unknown_queue_item_should_map_to_not_found() {
        let err = navak_store::Error::QueueItemNotFound(QueueItemId(9));

        assert_eq!(store_error(err).code, ErrorCode::NotFound);
    }
}

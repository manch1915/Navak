//! Start-up, serving and graceful shutdown.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use navak_core::config::Config;
use navak_core::paths::Paths;
use navak_ipc::{EventBus, Server, ServerConfig, UpdateReady};
use navak_sessions::{ManagerConfig, ManagerEvent, SessionManager, SpawnDefaults};
use navak_store::Store;
use tokio::sync::{broadcast, oneshot, watch};

use crate::agent_cli::{AgentCli, CODEX_PATH_ENV, LocatingSpawner};
use crate::commands::KnownCommands;
use crate::error::EngineError;
use crate::feed::Feed;
use crate::handler::{EngineHandler, Limits};
use crate::mcp::{Mcp, McpPaths, SECRET_PREFIX_ENV, SessionServers};
use crate::models::Models;
use crate::notifier::Notifier;
use crate::tray::{PendingTray, TrayControl};
use crate::update::UpdateGate;
use crate::{attachments, bridge, history, logging, mcp, signals, summaries};

/// How long the runtime gets to wind down its last tasks after serving ends.
const RUNTIME_SHUTDOWN: Duration = Duration::from_secs(2);

/// Everything [`Engine::bind`] needs.
#[derive(Debug, Clone)]
pub struct EngineOptions {
    /// Where the database and logs live.
    pub paths: Paths,
    /// The settings, already loaded.
    pub config: Config,
    /// Full pipe name, `\\.\pipe\…`; normally [`navak_ipc::pipe_name`].
    pub pipe_name: String,
}

/// Asks a running [`Engine`] to stop gracefully. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ShutdownHandle(watch::Sender<bool>);

impl ShutdownHandle {
    /// Requests a graceful shutdown; [`Engine::run`] returns once it is done.
    pub fn shutdown(&self) {
        self.0.send_replace(true);
    }
}

/// An engine that owns its pipe, database and session manager, ready to serve.
pub struct Engine {
    server: Server,
    bus: EventBus,
    manager: SessionManager,
    store: Store,
    events: broadcast::Receiver<ManagerEvent>,
    handler: EngineHandler,
    mcp: Arc<Mcp>,
    stop: watch::Receiver<bool>,
    notifications: bool,
    remote_config: navak_core::config::RemoteConfig,
    rescan_every: Option<Duration>,
    tray: Option<PendingTray>,
    update: UpdateGate,
    fingerprints: crate::secrets::FingerprintFeed,
    masking: crate::secrets::Masking,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("pipe", &self.server.pipe_name())
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Claims the pipe, opens the database, finds the agent CLI and starts
    /// the session manager, in that order (see the crate docs for why the
    /// pipe comes first).
    ///
    /// # Errors
    /// [`EngineError::AlreadyRunning`] when another engine owns the pipe (the
    /// database is not touched then), or the first step that failed.
    pub async fn bind(options: EngineOptions) -> Result<Self, EngineError> {
        Self::bind_with_recovery(options, None).await
    }

    async fn bind_with_recovery(
        options: EngineOptions,
        stopping: Option<watch::Receiver<bool>>,
    ) -> Result<Self, EngineError> {
        let EngineOptions {
            paths,
            config,
            pipe_name,
        } = options;
        // One set of known secret values for the whole engine, filled below once the store
        // is read and growing while it runs (see `secrets`).
        let known = navak_redact::SharedKnown::new();
        let masking = crate::secrets::Masking::new(known.clone());
        let bus = EventBus::new().with_text_cutter(Arc::new(crate::secrets::FrameCutter::new(
            masking.clone(),
            config.redact.feed_rules,
        )));
        let mut server_config = ServerConfig::new(env!("CARGO_PKG_VERSION"));
        server_config.pipe_name = pipe_name;
        // The owner is a program of the engine's own folder outside every agent job; any other
        // client gets an agent's smaller rights.
        server_config.roles = Some(Arc::new(navak_ipc::roles::JobRoles::of_install()));
        let server = Server::bind(server_config, bus.clone())?;
        tracing::info!(pipe = server.pipe_name(), "pipe claimed");

        let data_dir = paths.data_dir().to_path_buf();
        std::fs::create_dir_all(&data_dir).map_err(|source| EngineError::DataDir {
            path: data_dir.display().to_string(),
            source,
        })?;
        let db_path = data_dir.join("navak.db");
        // Opening migrates the file: blocking work, kept off the async workers.
        let store = tokio::task::spawn_blocking(move || Store::open(db_path))
            .await?
            .map_err(EngineError::Store)?;

        let secret_prefix = std::env::var(SECRET_PREFIX_ENV)
            .ok()
            .filter(|prefix| !prefix.is_empty());
        // Before anything keeps or shows text: the outbox recovery below already does.
        // The same places `Mcp::start` and `Providers` use.
        let mcp_secrets = match &secret_prefix {
            Some(prefix) => navak_mcp::CredentialSecrets::with_prefix(prefix.clone()),
            None => navak_mcp::CredentialSecrets::new(),
        };
        let installation = store
            .call(|db| Ok(db.installation_id().clone()))
            .await
            .map_err(EngineError::Store)?;
        let push =
            crate::devices::push::Push::new(store.clone(), &installation, secret_prefix.as_deref());
        let theme_peers = crate::theme_peers::ThemePeers::new(
            store.clone(),
            installation,
            navak_remote::theme::appearance_path(&data_dir),
            secret_prefix.as_deref(),
        );
        let telegram_prefix = secret_prefix.clone();
        let telegram_enabled = crate::telegram::startup_enabled(&store, config.telegram.enabled)
            .await
            .map_err(EngineError::Store)?;
        let (server, stored, telegram_token) = crate::startup::load(
            server,
            mcp_secrets,
            telegram_prefix.clone(),
            masking.clone(),
            stopping,
        )
        .await?;
        theme_peers.recover_keys().await;
        let read = crate::secrets::add_all(&known, &stored);
        drop(stored);
        tracing::info!(
            read,
            masked = known.len(),
            "masking: known secret values read from the credential store"
        );
        // Before any session runs: a long text is never cut inside a known value, and a
        // title is stored masked.
        crate::secrets::install_hooks(&masking);
        // Before serving: every window that subscribes gets the fingerprints at once.
        let fingerprints = crate::secrets::FingerprintFeed::start(
            known.clone(),
            bus.clone(),
            config.redact.feed_rules,
        );

        // Before the gateway: it holds outward calls of MCP tools here. Before any session
        // runs: a request opened earlier would not be checked.
        let branches = if config.outbox.enabled {
            crate::telegram::Branches::new(crate::outbox_exec::OwnerPush::new(
                paths.config_dir(),
                &paths.runtime_dir(),
            ))
        } else {
            Default::default()
        };
        let telegram_notices = crate::telegram::Notices::default().with_branches(branches.clone());
        let outbox = crate::outbox::Outbox::new(
            store.clone(),
            Arc::new({
                let bus = bus.clone();
                let notices = telegram_notices.clone();
                move |event| {
                    bus.publish(event);
                    notices.outbox_event(event);
                }
            }),
            masking.clone(),
        );
        let artifacts = crate::artifacts::Artifacts::new(data_dir.clone(), masking.clone());
        let publications = crate::artifacts::publication::Publications::new(
            artifacts.clone(),
            store.clone(),
            outbox.clone(),
            secret_prefix.as_deref(),
        );
        if publications.settings().await.is_err() {
            tracing::warn!("artifacts: publication credential is unavailable");
        }
        outbox.recover().await;
        let tool_rules = {
            let bus = bus.clone();
            crate::tool_rules::ToolRules::load(
                paths.config_dir(),
                Arc::new(move |event| {
                    bus.publish(&event);
                }),
            )
        };
        // The owner's rules are read again before an entry is approved, sent or retried.
        outbox.set_tool_rules(tool_rules.clone());
        // Before the sessions: every process they start gets its servers here.
        let mcp_gate: Option<Arc<dyn navak_mcp::OutboundGate>> = if config.outbox.enabled {
            Some(Arc::new(crate::mcp_outbox::McpOutboxGate::new(
                outbox.clone(),
                store.clone(),
                tool_rules.clone(),
            )))
        } else {
            None
        };
        let mcp = {
            let rules = |server: &navak_core::mcp::ServerName| {
                crate::mcp_edit::rules_naming(&tool_rules, server)
            };
            Mcp::start(
                McpPaths::from(&paths),
                config.mcp.default_profile.clone(),
                secret_prefix,
                mcp_gate,
                masking.clone(),
                store.clone(),
                &rules,
            )
            .await?
        };
        let gateway = mcp
            .gateway()
            .map_err(|_| EngineError::Mcp(navak_mcp::Error::ShuttingDown))?;
        let browser_views =
            crate::preview_config::browser::BrowserViews::new(data_dir.join("recordings"));
        let preview_servers = crate::preview_config::runtime::Servers::new(&data_dir, &masking);
        let agent_servers = crate::preview_config::runtime::AgentServers::new(
            preview_servers.clone(),
            outbox.clone(),
        );
        let browser_stop = crate::browser_stop::BrowserStop::with_store(store.clone());
        gateway
            .install_artifacts(artifacts.session_tools(
                store.clone(),
                Some(browser_views.clone()),
                Some(agent_servers),
                Some(browser_stop.clone()),
                tool_rules.clone(),
            ))
            .map_err(EngineError::Mcp)?;
        let desktop_slot = gateway.install_desktop().map_err(EngineError::Mcp)?;
        // Changes of `mcp.toml` and of running sessions' servers are announced here.
        mcp.set_bus(bus.clone());

        let cli = Arc::new(AgentCli::locate(config.claude.path.as_deref()));
        let codex_path = std::env::var_os(CODEX_PATH_ENV).map(std::path::PathBuf::from);
        let codex_cli = Arc::new(AgentCli::locate_codex(codex_path.as_deref()));
        let codex_defaults = navak_sessions::CodexDefaults {
            config: config.codex.config.clone(),
            disable: config.codex.disable.clone(),
            env: Vec::new(),
        };
        let acp_agents = Arc::new(crate::acp_agents::AcpAgents::load(&data_dir));
        let spawner =
            LocatingSpawner::new(Arc::clone(&cli), Arc::clone(&codex_cli), codex_defaults)
                .with_acp(Arc::clone(&acp_agents));
        let limits = Limits {
            max_interactive: config.sessions.max_live,
            max_background: config.sessions.max_live_background,
            idle_sleep: config.sessions.idle_sleep(),
        };
        let mut manager_config = ManagerConfig::new(cli.placeholder());
        manager_config.provider_paths = Some(paths.clone());
        manager_config.idle_timeout = limits.idle_sleep;
        manager_config.max_interactive = limits.max_interactive as usize;
        manager_config.max_background = limits.max_background as usize;
        manager_config.spawn = SpawnDefaults {
            strict_mcp_config: config.claude.strict_mcp_config,
            mcp_config: config.claude.mcp_config.clone(),
            setting_sources: config.claude.setting_sources.clone(),
            prompt_suggestions: config.claude.prompt_suggestions,
            extra_args: Vec::new(),
        };
        manager_config
            .history_dir
            .clone_from(&config.history.projects_dir);
        manager_config.attachments_dir = Some(data_dir.join("attachments"));
        manager_config.feed_images_dir = Some(data_dir.join("feed-images"));
        manager_config.codex_inputs_dir = Some(data_dir.join("codex-inputs"));
        let manager = SessionManager::with_mcp(
            store.clone(),
            manager_config,
            Arc::new(spawner.clone()),
            Some(Arc::new(SessionServers::new(
                Arc::clone(&mcp),
                server.pipe_name(),
                &config.claude.mcp_config,
            ))),
        )
        .await
        .map_err(EngineError::Sessions)?;
        manager.set_answer_route(answer_route(bus.clone()));
        // Before any session starts: a session on a custom provider never starts
        // without its plan. Nothing is read from the credential store here.
        let providers = crate::providers::Providers::new(
            paths.clone(),
            store.clone(),
            manager.clone(),
            bus.clone(),
            navak_providers::ProviderKeys::new(),
            Arc::clone(&cli),
            Arc::clone(&codex_cli),
            config.sessions.default_model.clone(),
            masking.clone(),
        );
        manager.set_provider_planner(Arc::new(providers.clone()));
        // Before any session reports: a pause the previous engine was in holds again.
        let rate_limits = rate_limits(&config, &store, &manager, &bus);
        rate_limits.on_hold_announced(announce_idle_holds(&bus, &store, &manager));
        rate_limits.load(&store).await;
        let sink = rate_limits.sink();
        // A custom provider's limits say nothing about the user's own subscription.
        manager.set_limits_sink(Arc::new(move |update| {
            if update.is_from_builtin_provider() {
                sink(update);
            }
        }));
        let rules_gate = crate::permission_gate::OutboxGate::with_tool_rules(
            outbox.clone(),
            store.clone(),
            tool_rules.clone(),
        )
        .with_unknown_when_unasked(config.outbox.unknown_when_unasked)
        // An agent's tools never change Navak's own settings or data unasked.
        .with_protected(crate::protected::Protected::of(&paths));
        // Hook tickets of an earlier engine name tokens nobody answers any more.
        let tickets_dir = paths.runtime_dir();
        let cleared = tokio::task::spawn_blocking({
            let dir = tickets_dir.clone();
            move || crate::hook_guard::clear_tickets(&dir)
        })
        .await?;
        if cleared > 0 {
            tracing::info!(cleared, "outbox: removed hook tickets of an earlier engine");
        }
        let hooks = if config.outbox.enabled {
            let gate = rules_gate.clone();
            manager.set_request_gate(Arc::new(gate.clone()));
            let guard = crate::hook_guard::HookGuard::new(
                crate::hook_guard::hook_program(),
                server.pipe_name().to_owned(),
                &data_dir.join("hooks"),
                &tickets_dir,
                spawner.clone(),
                config.outbox.allow_unguarded_modes,
                tool_rules.clone(),
            );
            manager.set_launch_guard(Arc::new(guard.clone()));
            Some(crate::handler::HookChecks { guard, gate })
        } else {
            tracing::warn!(
                "outbox: off in the settings; outward commands of agents are shown as they come"
            );
            None
        };
        let telegram = crate::telegram::Settings::new(
            store.clone(),
            manager.clone(),
            masking.clone(),
            telegram_prefix.as_deref(),
            config.notifications.enabled,
            (telegram_enabled, telegram_token),
        )
        .with_notices(telegram_notices.with_outbox(outbox.clone()))
        .with_providers(providers.clone());
        // Replies to clients: approved ones wait in the outbox and are sent by its sender.
        let replies = {
            let bus = bus.clone();
            crate::replies::Replies::new(
                store.clone(),
                outbox.clone(),
                Arc::new(move |event| {
                    bus.publish(event);
                }),
            )
            .map(|replies| {
                if !config.outbox.enabled {
                    return replies;
                }
                let replies = replies.with_telegram(telegram.handle(), tool_rules.clone());
                match mcp.gateway() {
                    Ok(gateway) => replies.with_channels(
                        paths.config_dir(), gateway, mcp.default_profile(), tool_rules.clone(),
                        config.outbox.send_timeout(),
                    ),
                    Err(_) => replies,
                }
            })
            .inspect_err(|err| {
                tracing::error!(error = %err, "replies: the built-in pipeline did not load; replies are off");
            })
            .ok()
        };
        if let Some(replies) = replies.clone() {
            tokio::spawn(async move { replies.recover_checks().await });
        }
        // After the recovery: entries left `sending` are failed by now and out of reach;
        // entries left approved are sent.
        crate::outbox_exec::Sender::new(
            outbox.clone(),
            crate::outbox_exec::SendSettings {
                timeout: config.outbox.send_timeout(),
                env: Vec::new(),
                work_dir: data_dir.join("outbox-push"),
            },
        )
        .with_mcp(mcp.sender())
        .with_branches(branches)
        .with_replies(replies.clone())
        .with_publications(publications.clone())
        .start()
        .await;
        // Subscribed before anything can happen, so no event is missed.
        let events = manager.subscribe();
        let recovery = manager.recovery();
        if !recovery.interrupted.is_empty() || !recovery.slept.is_empty() {
            tracing::warn!(
                interrupted_messages = recovery.interrupted.len(),
                sessions_put_to_sleep = recovery.slept.len(),
                "the previous engine did not stop cleanly; queues stay paused until the next send"
            );
        }

        let (stop_tx, stop) = watch::channel(false);
        let update = UpdateGate::new();
        let terminals = crate::terminals::Terminals::new(crate::terminals::TerminalSettings::from(
            &config.terminal,
        ));
        let git = crate::git::GitOps::new(
            data_dir.clone(),
            manager.clone(),
            store.clone(),
            terminals.clone(),
        );
        let models = Arc::new(Models::new(
            Arc::clone(&cli),
            spawner.clone(),
            data_dir.clone(),
        ));
        let reviews = crate::reviews::ReviewOps::new(
            manager.clone(),
            store.clone(),
            git.clone(),
            bus.clone(),
            Arc::new(spawner.clone()),
            providers.clone(),
            Arc::clone(&models),
        );
        reviews.recover().await;
        let schedule = schedule_ops(
            &config,
            &store,
            &manager,
            &mcp,
            &bus,
            &providers,
            Arc::clone(&acp_agents),
        );
        let resource_feed = {
            let bus = bus.clone();
            crate::resource_feed::ResourceFeed::new(Arc::new(move |id, event| {
                bus.offer_to(id, event)
            }))
        };
        let compat = {
            let bus = bus.clone();
            crate::compat::Compat::new(
                crate::compat::claude_version(Arc::clone(&cli)),
                config.schedule.compat_command.clone(),
                config
                    .schedule
                    .compat_dir
                    .clone()
                    .unwrap_or_else(|| data_dir.clone()),
                &data_dir,
                Arc::new(move |event| {
                    bus.publish(&event);
                }),
            )
        };
        let gh = crate::gh::GhOps::new(store.clone(), outbox.clone());
        let codex_config = (spawner.clone(), data_dir.clone());
        {
            let limits = rate_limits.clone();
            schedule.set_limit_reader(Arc::new(move |agent| limits.five_hour_used(agent)));
        }
        // Before the first tick: a run the previous engine left going is never repeated.
        schedule.recover().await;
        let conversation_source = Arc::new(
            crate::devices::reads::Source::new(
                masking.clone(),
                config
                    .history
                    .projects_dir
                    .clone()
                    .or_else(navak_agents::claude::history::default_projects_dir),
                crate::search::default_codex_sessions(),
            )
            .with_provider_paths(paths.clone())
            .with_tool_bus(bus.clone()),
        );
        let handler = EngineHandler {
            browser_stop,
            appearance_file: navak_remote::theme::appearance_path(&data_dir),
            devices: crate::devices::Devices::new(
                store.clone(),
                Arc::new(navak_remote::SocketConnections::default()),
            )
            .with_theme_peers(theme_peers)
            .with_push(push)
            .with_phone_sender(manager.clone())
            .with_phone_outbox(outbox.clone())
            .with_permission_gate(config.outbox.enabled.then(|| rules_gate.clone()))
            .with_phone_reads(Arc::clone(&conversation_source)),
            preview_servers,
            browser_views,
            local_voice: crate::local_voice::LocalVoice::new(paths.clone()),
            desktop_policy: crate::desktop_policy::DesktopPolicy::new(paths.config_file()),
            desktop_slot,
            plugins: crate::plugins::Plugins::new(
                store.clone(),
                paths.config_dir(),
                masking.clone(),
            )
            .with_session_feed(conversation_source)
            .with_publications(publications.clone())
            .with_session_sender(manager.clone()),
            telegram,
            manager: manager.clone(),
            store: store.clone(),
            cli: Arc::clone(&cli),
            codex_cli,
            acp_agents,
            limits,
            default_model: config.sessions.default_model.clone(),
            mcp: Arc::clone(&mcp),
            started: Instant::now(),
            stop: stop_tx,
            feed: Feed::new(manager.clone(), config.history.projects_dir.clone()),
            known_commands: KnownCommands::default(),
            models,
            update: update.clone(),
            git: git.clone(),
            reviews: reviews.clone(),
            outbox,
            hooks,
            search: crate::search::Search::new(
                &config.search,
                &data_dir,
                config.history.projects_dir.clone(),
                None,
                masking.clone(),
            ),
            files: crate::files::FilesOps::new(manager.clone()),
            terminals: crate::terminals::TerminalOps::new(manager.clone(), terminals, git),
            schedule,
            rate_limits,
            tool_rules,
            rules_gate,
            skills: crate::skills::SkillsOps::new(
                crate::skills::SkillsSettings::from_config(&config.skills, &data_dir),
                masking.clone(),
            ),
            artifacts,
            publications,
            notes: crate::notes::NotesOps::new(config.notes.folder.clone(), masking.clone()),
            providers,
            replies,
            seen_processes: Arc::default(),
            resource_feed,
            compat,
            gh,
            codex_config,
        };
        let rescan_every = match config.history.rescan_minutes {
            0 => None,
            minutes => Some(Duration::from_secs(u64::from(minutes) * 60)),
        };
        let tray = if config.tray.enabled {
            Some(PendingTray::new(server.pipe_name(), data_dir.clone()))
        } else {
            tracing::info!("tray: off in the settings");
            None
        };
        Ok(Self {
            remote_config: config.remote,
            server,
            bus,
            manager,
            store,
            events,
            handler,
            mcp,
            stop,
            notifications: config.notifications.enabled,
            rescan_every,
            tray,
            update,
            fingerprints,
            masking,
        })
    }

    /// Reaches the notification-area icon: `None` when `tray.enabled` is off.
    /// The icon itself appears once [`run`](Self::run) starts.
    pub fn tray_control(&self) -> Option<TrayControl> {
        self.tray.as_ref().map(PendingTray::control)
    }

    /// Follows the linked bot's local pairing and control handle across startup and stop.
    pub fn telegram_control(&self) -> watch::Receiver<Option<navak_telegram::ServiceHandle>> {
        self.handler.telegram.handle()
    }

    #[cfg(test)]
    pub(crate) fn use_telegram_fixture(&mut self, config: navak_telegram::ServiceConfig) {
        self.handler.telegram.use_fixture(config);
    }

    /// The pipe this engine serves.
    pub fn pipe_name(&self) -> &str {
        self.server.pipe_name()
    }

    /// A handle that stops [`run`](Self::run) gracefully.
    pub fn shutdown_handle(&self) -> ShutdownHandle {
        ShutdownHandle(self.handler.stop.clone())
    }

    /// Serves clients until `engine.shutdown`, `engine.prepare_update`, a
    /// [`ShutdownHandle`], or `stop` asks it to stop, then shuts down
    /// gracefully: every session is put to sleep (its process gets the
    /// configured grace to exit), the connections are closed, and the last
    /// database writes are flushed.
    ///
    /// For an update, running turns first get the asked time to finish while
    /// no new one starts, and the caller is answered only once everything is
    /// saved, before the connections close.
    ///
    /// # Errors
    /// [`EngineError::Pipe`] when the pipe stopped accepting clients.
    pub async fn run(self, stop: impl Future<Output = ()>) -> Result<(), EngineError> {
        let Self {
            server,
            bus,
            manager,
            store,
            events,
            handler,
            mcp,
            stop: mut stop_requested,
            remote_config,
            notifications,
            rescan_every,
            tray,
            update,
            fingerprints,
            masking,
        } = self;
        let fingerprints = tokio::spawn(fingerprints.run());
        let mut mcp_events = mcp
            .subscribe()
            .map(|events| tokio::spawn(mcp::forward_events(events, bus.clone())));
        let list = tokio::spawn(summaries::run(
            store.list_revisions(),
            bus.clone(),
            store.clone(),
        ));
        let telegram = handler.telegram.clone();
        let previews = handler.preview_servers.clone();
        let browser_views = handler.browser_views.clone();
        let local_voice = handler.local_voice.clone();
        let preview_idle = previews.start_idle_timer();
        telegram.launch().await;
        let telegram_handle = telegram.handle();
        let bridge = tokio::spawn(bridge::run(
            events,
            bus,
            Notifier::new(notifications, manager.clone(), masking),
            handler.known_commands.clone(),
            manager.clone(),
        ));
        let sweep = manager
            .attachment_store()
            .ok()
            .map(|store| tokio::spawn(attachments::sweep_forever(store)));
        // Subscribed before serving: a deleted session's terminals always go.
        let terminals = handler.terminals.clone();
        let reviews = handler.reviews.clone();
        let terminal_follow = tokio::spawn(terminals.clone().follow_sessions(manager.subscribe()));
        // Worktrees an earlier run left half removed; in the background, so
        // serving does not wait for git.
        let git = handler.git.clone();
        let worktree_sweep = tokio::spawn(async move { git.sweep().await });
        let history = tokio::spawn(history::run(
            manager.clone(),
            history::FIRST_RESCAN_DELAY,
            rescan_every,
        ));
        let search = handler.search.clone();
        let search_task = search.start();
        // Subscribed here, before serving, like the bridge: nothing is missed.
        let tray =
            tray.map(|tray| tray.start(manager.clone(), manager.subscribe(), handler.stop.clone()));
        // Subscribed before the first tick can start a run, so no run's end is missed.
        let schedule_follow = tokio::spawn(handler.schedule.clone().follow(manager.subscribe()));
        let schedule_tick = tokio::spawn(handler.schedule.clone().run_forever(move || {
            if let Some(bot) = telegram_handle.borrow().as_ref() {
                bot.wake();
            }
        }));
        // A resume from sleep ticks the scheduler at once: one catch-up for what was missed.
        let resume_watch = {
            let wake = handler.schedule.wake_handle();
            navak_win::power::on_resume(move || {
                wake.notify_one();
            })
                .inspect_err(|err| {
                    tracing::warn!(error = %err, "schedule: resumes from sleep are not heard; the tick notices them later")
                })
                .ok()
        };
        let limits_tick = tokio::spawn(handler.rate_limits.clone().run_forever());
        let compat_tick = tokio::spawn(handler.compat.clone().run_forever());
        let remote =
            match crate::remote_http::Listener::start(&remote_config, &handler.devices).await {
                Ok(listener) => listener,
                Err(reason) => {
                    tracing::warn!(reason, "phone access could not start");
                    None
                }
            };
        let (stop_serving, serving_stopped) = oneshot::channel::<()>();
        let mut serve = tokio::spawn(server.serve(Arc::new(handler), async move {
            // A dropped sender also means "stop".
            let _ = serving_stopped.await;
        }));
        tracing::info!("engine ready");

        let ended_early = tokio::select! {
            result = &mut serve => Some(result),
            () = stop => None,
            _ = stop_requested.wait_for(|stop| *stop) => None,
            () = update.requested() => None,
        };
        if let Some(remote) = remote {
            remote.shutdown().await;
        }
        // From here on a request for an update is either taken up (it came
        // first) or refused.
        let turn_wait = update.begin_stop();
        telegram.stop().await;
        let mut ready = UpdateReady::default();
        match turn_wait {
            Some(wait) => {
                tracing::info!(
                    reason = "update",
                    turn_wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
                    "engine stopping"
                );
                manager.begin_drain();
                ready.interrupted = manager
                    .wait_for_turns(tokio::time::Instant::now() + wait)
                    .await;
                if !ready.interrupted.is_empty() {
                    tracing::warn!(
                        sessions = ready.interrupted.len(),
                        "turns still ran when the wait for the update ran out; stopping them"
                    );
                }
            }
            None => tracing::info!("engine stopping"),
        }
        // The icon goes first: a click on it would reach an engine that no
        // longer serves.
        if let Some(tray) = tray {
            tray.stop().await;
        }
        history.abort();
        // A running pass stops at its next file; what it did not commit is dropped.
        search.stop();
        if let Some(task) = search_task {
            task.abort();
        }
        worktree_sweep.abort();
        // No run starts while the sessions go to sleep.
        drop(resume_watch);
        schedule_tick.abort();
        limits_tick.abort();
        compat_tick.abort();
        preview_idle.abort();
        local_voice.shutdown().await;
        browser_views.shutdown().await;
        previews.shutdown().await;
        // Reviews end cancelled, their agents' processes with them.
        reviews.cancel_all().await;
        // Sessions first, while clients are still connected: they see every
        // session go to sleep instead of a connection that simply drops.
        ready.not_asleep = manager.shutdown().await.not_stopped;
        // After the sessions: their runs end as interrupted while the follower listens.
        schedule_follow.abort();
        // Then the terminals, whose shells the engine's job would end anyway.
        terminal_follow.abort();
        terminals.close_all().await;
        if turn_wait.is_some() {
            // Everything is saved before the answer: the caller replaces the
            // files as soon as this process is gone.
            mcp.shutdown().await;
            if let Some(task) = mcp_events.take() {
                task.abort();
            }
            flush(&store).await;
            tracing::info!(
                reason = "update",
                interrupted = ready.interrupted.len(),
                not_asleep = ready.not_asleep.len(),
                "ready to be replaced"
            );
            update.ready(ready);
        }
        let served = match ended_early {
            Some(result) => result,
            None => {
                let _ = stop_serving.send(());
                serve.await
            }
        };
        bridge.abort();
        list.abort();
        fingerprints.abort();
        if let Some(task) = sweep {
            task.abort();
        }
        if turn_wait.is_none() {
            // After the sessions, whose processes were the gateway's clients.
            mcp.shutdown().await;
            if let Some(task) = mcp_events {
                task.abort();
            }
            flush(&store).await;
        }
        served??;
        tracing::info!("engine stopped");
        Ok(())
    }
}

/// The subscription limits, published on `bus` and acted on through `manager`.
fn rate_limits(
    config: &Config,
    store: &Store,
    manager: &SessionManager,
    bus: &EventBus,
) -> crate::rate_limits::RateLimits {
    let bus = bus.clone();
    crate::rate_limits::RateLimits::new(
        store.clone(),
        manager.clone(),
        Arc::new(crate::rate_limits::SystemClock),
        config.limits.clone(),
        Arc::new(move |event| {
            bus.publish(&event);
        }),
    )
}

/// After the sessions of an agent heard of a change of its limit hold: the sessions
/// clients watch one by one that have nothing going on, and so were not told, get their
/// `session.runtime` too. Only watched sessions: every session of the agent (thousands
/// after an import of the history) would flood the clients for nobody.
fn announce_idle_holds(
    bus: &EventBus,
    store: &Store,
    manager: &SessionManager,
) -> crate::rate_limits::HoldAnnounced {
    let (bus, store, manager) = (bus.clone(), store.clone(), manager.clone());
    Arc::new(move |agent, told| {
        let watched: Vec<_> = bus
            .watched_sessions()
            .into_iter()
            .filter(|id| !told.contains(id))
            .collect();
        if watched.is_empty() {
            return;
        }
        let (bus, store, manager) = (bus.clone(), store.clone(), manager.clone());
        tokio::spawn(async move {
            let of_agent = store
                .call(move |db| {
                    Ok(watched
                        .into_iter()
                        .filter_map(|id| db.session(&id).ok())
                        .filter(|s| s.agent == agent && s.provider.is_none())
                        .collect::<Vec<_>>())
                })
                .await;
            match of_agent {
                Ok(sessions) => {
                    for s in sessions {
                        bus.publish(&crate::handler::runtime_event(&manager, &s));
                    }
                }
                Err(err) => tracing::warn!(%err, "limits: watched sessions could not be read"),
            }
        });
    })
}

/// The scheduler, with its sessions started through `manager`.
fn schedule_ops(
    config: &Config,
    store: &Store,
    manager: &SessionManager,
    mcp: &Mcp,
    bus: &EventBus,
    providers: &crate::providers::Providers,
    acp_agents: Arc<crate::acp_agents::AcpAgents>,
) -> crate::schedule::ScheduleOps {
    let bus = bus.clone();
    crate::schedule::Scheduler::new(
        store.clone(),
        crate::schedule::ManagerLauncher {
            manager: manager.clone(),
            store: store.clone(),
            providers: providers.clone(),
            acp_agents,
            default_model: config.sessions.default_model.clone(),
            mcp_profile: mcp.default_profile().to_owned(),
        },
        Arc::new(crate::schedule::SystemClock::new()),
        Arc::new(move |event| {
            bus.publish(&event);
        }),
        crate::schedule::ScheduleSettings {
            enabled: config.schedule.enabled,
            import: crate::schedule::ImportPaths {
                claude_dir: config.schedule.import_claude_dir.clone(),
                desktop_dirs: config.schedule.import_desktop_dirs.clone(),
            },
            max_limit_percent: config.schedule.max_limit_percent,
        },
    )
}

/// Waits until every write queued before it is in the database: the store
/// runs requests in order.
async fn flush(store: &Store) {
    if let Err(err) = store.call(|_| Ok(())).await {
        tracing::warn!(%err, "could not confirm the last database writes");
    }
}

/// Runs the engine in this process until it is asked to stop: the entry point
/// of the `navak-engine` binary.
///
/// `foreground` mirrors warnings and errors to stderr besides the log file.
///
/// # Errors
/// [`EngineError::AlreadyRunning`] when another engine owns the pipe, or
/// whatever stopped the start or the serving.
pub fn run(paths: Paths, foreground: bool) -> Result<(), EngineError> {
    let config = Config::load(&paths.config_file()).map_err(EngineError::Config)?;
    let _log = logging::init(&paths.logs_dir(), &config.log.level, foreground)?;
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        pid = std::process::id(),
        foreground,
        "engine starting"
    );
    join_engine_job();
    // Two workers are plenty for a process that mostly waits on pipes and
    // children, and every extra thread costs stack and allocator arenas.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("navak-engine")
        .enable_all()
        .build()
        .map_err(EngineError::Runtime)?;
    let result = runtime.block_on(async {
        let options = EngineOptions {
            paths,
            config,
            pipe_name: navak_ipc::pipe_name(),
        };
        // Keep one signal listener across both phases. A request received while the
        // regular services are starting must still stop them once initialization returns.
        let (request, mut stopping) = watch::channel(false);
        let signal = tokio::spawn(async move {
            signals::stop_requested().await;
            request.send_replace(true);
        });
        let result = match Engine::bind_with_recovery(options, Some(stopping.clone())).await {
            Ok(engine) => {
                engine
                    .run(async {
                        let _ = stopping.wait_for(|requested| *requested).await;
                    })
                    .await
            }
            Err(EngineError::StartupStopped) => Ok(()),
            Err(error) => Err(error),
        };
        signal.abort();
        result
    });
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
    match &result {
        Ok(()) => {}
        Err(err @ EngineError::AlreadyRunning { .. }) => tracing::warn!(%err, "not starting"),
        Err(err) => tracing::error!(%err, "engine failed"),
    }
    result
}

/// Puts this process into a job that kills every process in it when the
/// engine's process ends, however it ends.
///
/// Agent processes started afterwards are born inside it, which closes the
/// window between starting a child and assigning it to its session's own job.
/// The handle is deliberately never closed: closing it would kill the engine
/// itself. The kernel closes it when the process exits. A failure (an outer
/// job that forbids nesting) is not fatal: each session's own job still
/// covers its tree from the moment it is assigned.
fn join_engine_job() {
    let joined = navak_win::Job::new().and_then(|job| {
        job.assign_current_process()?;
        Ok(job)
    });
    match joined {
        Ok(job) => {
            std::mem::forget(job);
            tracing::info!("engine joined its job object");
        }
        Err(err) => tracing::warn!(
            %err,
            "could not put the engine into a job object; agent processes rely on their own jobs"
        ),
    }
}

/// First protocol minor whose clients can see and answer requests of agents.
const REQUESTS_SINCE_MINOR: u32 = 8;

/// Who could answer a request, judged by the owner's clients connected now; connections of
/// agent processes are not counted ([`EventBus::clients_by_minor`]).
fn answer_route(bus: EventBus) -> navak_sessions::AnswerRouteFn {
    Arc::new(move || match bus.clients_by_minor(REQUESTS_SINCE_MINOR) {
        (0, 0) => navak_sessions::AnswerRoute::Nobody,
        (0, _) => navak_sessions::AnswerRoute::OnlyOlderClients,
        _ => navak_sessions::AnswerRoute::Available,
    })
}

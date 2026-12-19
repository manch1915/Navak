//! One dev server per project: start, status, log, restart, stop, idle stop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::approval::{ApprovalRequest, ApprovalStore, Fingerprint, project_key};
use crate::config::{self, ConfigError, InvalidReason, LocalUrl, ServerConfig};
use crate::logbuf::{self, LogLine, LogSink, LogStream, PreviewMask};
use crate::port::{self, PortError};
use crate::process::{self, ExitState, SpawnSpec, Spawned};
use crate::readiness::{self, Probe, ReadyError};
use crate::view_lease::{RunViews, ViewLease};

/// A source of "now" for the idle timer; tests move it by hand.
pub trait Clock: Send + Sync {
    /// Time since an arbitrary fixed start.
    fn now(&self) -> Duration;
}

/// The real monotonic clock.
#[derive(Debug)]
pub struct SystemClock(Instant);

impl SystemClock {
    /// A clock starting now.
    pub fn new() -> Self {
        Self(Instant::now())
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// Settings of the supervisor.
#[derive(Debug, Clone)]
pub struct Options {
    /// A server whose preview panel is closed is stopped after this long without a request.
    pub idle_timeout: Duration,
    /// Deadline for the server to come up.
    pub ready_timeout: Duration,
    /// Pause between readiness attempts.
    pub ready_poll: Duration,
    /// How long a stop waits for the tree to disappear.
    pub stop_wait: Duration,
    /// How long a local preview may take to close its browser before its server can be replaced.
    pub view_close_wait: Duration,
    /// Lines kept in the log.
    pub log_lines: usize,
    /// Bytes kept in the log.
    pub log_bytes: usize,
    /// Folder for `<project-hash>.log` files; `None` keeps the log in memory only.
    pub log_dir: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            idle_timeout: Duration::from_secs(15 * 60),
            ready_timeout: readiness::DEFAULT_DEADLINE,
            ready_poll: readiness::DEFAULT_POLL,
            stop_wait: Duration::from_secs(5),
            view_close_wait: Duration::from_secs(10),
            log_lines: logbuf::DEFAULT_MAX_LINES,
            log_bytes: logbuf::DEFAULT_MAX_BYTES,
            log_dir: None,
        }
    }
}

/// What a project's server is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    /// Nothing runs.
    Stopped,
    /// Started, waiting until it answers.
    Starting {
        /// The entry.
        server: String,
        /// The port it was given.
        port: u16,
    },
    /// It answers at `url`.
    Running {
        /// The entry.
        server: String,
        /// Where it answers.
        url: LocalUrl,
        /// Main process id; `None` when attached to a server Navak did not start.
        pid: Option<u32>,
        /// Identity of a process started through the desktop's persistent grant.
        reviewed: Option<ReviewedRun>,
    },
    /// It did not come up, or could not be started.
    Failed {
        /// The entry.
        server: String,
        /// Why, in English, for the log and the panel's details.
        reason: String,
    },
    /// It ended on its own after it was running.
    Exited {
        /// The entry.
        server: String,
        /// Its exit code.
        code: Option<i32>,
    },
}

/// A project's server state with the panel and activity facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The state.
    pub state: ServerState,
    /// Whether the preview panel is open.
    pub panel_open: bool,
    /// Time since the last request.
    pub idle_for: Duration,
}

/// A started (or already running) server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// The entry.
    pub server: String,
    /// Where it answers.
    pub url: LocalUrl,
    /// Main process id; `None` when attached.
    pub pid: Option<u32>,
    /// `true` when the server was already running with the same command.
    pub reused: bool,
    /// Identity of a process started through the desktop's persistent grant.
    pub reviewed: Option<ReviewedRun>,
}

/// Identity of one reviewed process, stable until a replacement actually starts.
#[derive(Clone, PartialEq, Eq)]
pub struct ReviewedRun {
    /// Fresh opaque identifier assigned by the engine.
    pub id: String,
    /// Digest of the entire approved launch entry.
    pub digest: Fingerprint,
    /// Session-bound launch selection recorded only for an actual new process.
    pub selection: Option<String>,
}

impl std::fmt::Debug for ReviewedRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewedRun").finish_non_exhaustive()
    }
}

struct SelectedLaunch {
    config: ServerConfig,
    fingerprint: Option<Fingerprint>,
    redactor: Arc<dyn PreviewMask>,
    reviewed: Option<ReviewedRun>,
}

enum StartMode<'a> {
    Vacant,
    Reuse,
    Replace,
    Restart(&'a str),
}

/// Why a start did not happen.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StartError {
    /// The configuration file cannot be read.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The project has neither `.navak/launch.toml` nor `.claude/launch.json`.
    #[error("the project has no launch configuration")]
    NoConfig,
    /// No entry by that name (or no valid entry at all).
    #[error("no valid launch entry {0:?}")]
    UnknownServer(Option<String>),
    /// The entry exists but failed a check.
    #[error("launch entry {server:?} is invalid: {reason}")]
    Invalid {
        /// The entry.
        server: String,
        /// Why.
        reason: InvalidReason,
    },
    /// The command is new or changed: nothing was started. Show the request to the owner and
    /// call [`Supervisor::approve`] only on his yes.
    #[error("the command of {:?} needs the owner's approval before it runs", .0.server)]
    NeedsApproval(Box<ApprovalRequest>),
    /// The selected launch entry no longer describes the command on the approved card.
    #[error("the preview command changed since it was selected")]
    Changed,
    /// The desktop review is absent, revoked or no longer matches the selected entry.
    #[error("this launch needs a current desktop review")]
    NotApproved,
    /// Stop or engine shutdown superseded this start.
    #[error("the preview start was stopped")]
    Cancelled,
    /// A browser or server job could not be confirmed closed. No replacement was launched.
    #[error("preview cleanup could not be confirmed")]
    Cleanup,
    /// No usable port.
    #[error(transparent)]
    Port(#[from] PortError),
    /// The process could not be started.
    #[error("{0}")]
    Spawn(String),
    /// It started but did not come up; it has been stopped.
    #[error(transparent)]
    NotReady(#[from] ReadyError),
}

/// What runs for a project right now.
struct Running {
    server: String,
    fingerprint: Option<Fingerprint>,
    spawned: Option<Spawned>,
}

struct Shared {
    state: ServerState,
    last_activity: Duration,
    panel_open: bool,
    logs: Option<LogSink>,
    log_generation: logbuf::DiskGeneration,
    exit: Option<tokio::sync::watch::Receiver<ExitState>>,
    last_server: Option<String>,
    views: RunViews,
}

struct Project {
    root: PathBuf,
    /// Held for the whole of a start, stop or restart so they never interleave.
    op: tokio::sync::Mutex<Option<Running>>,
    shared: Mutex<Shared>,
    stops: watch::Sender<usize>,
}

impl Project {
    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

// A generation observes only stops after its reservation. Admission stays closed while
// any overlapping stop waits for cleanup. Dropping a stop also reopens admission.
struct StopBarrier(watch::Sender<usize>);

impl StopBarrier {
    fn enter(stops: &watch::Sender<usize>) -> Self {
        stops.send_modify(|count| *count += 1);
        Self(stops.clone())
    }
}

impl Drop for StopBarrier {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

/// A fully prepared launch whose exact program and arguments can be dispatched only once.
pub struct PreparedSpawn(Box<dyn FnOnce() -> Result<DispatchedSpawn, StartError> + Send>);

/// The owned process and its log, transferred directly back to the supervisor.
pub struct DispatchedSpawn(Spawned, LogSink);

impl PreparedSpawn {
    /// Create the prepared process synchronously inside the caller's final authorization.
    /// Readiness and cleanup run outside that authorization.
    pub fn execute(self) -> Result<DispatchedSpawn, StartError> {
        (self.0)()
    }
}

type Dispatch = Box<
    dyn FnOnce(
            PreparedSpawn,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = Result<DispatchedSpawn, StartError>> + Send>,
        > + Send,
>;

struct Generation {
    dispatch: Option<Dispatch>,
    caller: Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>>,
    project: watch::Receiver<usize>,
    all: watch::Receiver<usize>,
}

impl Generation {
    async fn run<T>(&mut self, work: impl Future<Output = T>) -> Result<T, StartError> {
        tokio::select! {
            biased;
            () = async {
                if let Some(signal) = self.caller.as_mut() { signal.as_mut().await } else { std::future::pending().await }
            } => { self.caller=Some(Box::pin(std::future::ready(()))); Err(StartError::Cancelled) },
            _ = self.project.changed() => Err(StartError::Cancelled),
            _ = self.all.changed() => Err(StartError::Cancelled),
            result = work => Ok(result),
        }
    }
}

/// A single start admitted for this project, before asynchronous configuration and grant checks.
pub struct StartAttempt<'a> {
    supervisor: &'a Supervisor,
    project: Arc<Project>,
    generation: Generation,
}

/// A stop admitted in request order. New starts stay blocked until this handle is dropped.
pub struct StopAttempt<'a> {
    supervisor: &'a Supervisor,
    project: Arc<Project>,
    pending: bool,
    _barrier: StopBarrier,
}

impl StopAttempt<'_> {
    /// Wait for this project's browser and process cleanup.
    pub async fn stop(self) -> bool {
        let mut op = self.project.op.lock().await;
        if op.is_none() {
            return self.pending && self.project.shared().views.accepting();
        }
        Supervisor::stop_current(&self.project, &mut op, &self.supervisor.options, || true).await
    }
}

/// Keeps one dev server per project.
pub struct Supervisor {
    approvals: Arc<dyn ApprovalStore>,
    redactor: Arc<dyn PreviewMask>,
    clock: Arc<dyn Clock>,
    options: Options,
    projects: Mutex<HashMap<String, Arc<Project>>>,
    stops: watch::Sender<usize>,
}

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Supervisor")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl Supervisor {
    /// A supervisor with no servers.
    pub fn new(
        approvals: Arc<dyn ApprovalStore>,
        redactor: Arc<dyn PreviewMask>,
        clock: Arc<dyn Clock>,
        options: Options,
    ) -> Self {
        if let Some(dir) = &options.log_dir {
            logbuf::watch_disk(dir, redactor.as_ref());
        }
        Self {
            approvals,
            redactor,
            clock,
            options,
            projects: Mutex::new(HashMap::new()),
            stops: watch::channel(0).0,
        }
    }

    fn project(&self, root: &Path) -> Arc<Project> {
        let now = self.clock.now();
        let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
        projects
            .entry(project_key(root))
            .or_insert_with(|| {
                Arc::new(Project {
                    root: root.to_path_buf(),
                    op: tokio::sync::Mutex::new(None),
                    stops: watch::channel(0).0,
                    shared: Mutex::new(Shared {
                        state: ServerState::Stopped,
                        last_activity: now,
                        panel_open: false,
                        logs: None,
                        log_generation: Default::default(),
                        exit: None,
                        last_server: None,
                        views: RunViews::default(),
                    }),
                })
            })
            .clone()
    }

    fn existing(&self, root: &Path) -> Option<Arc<Project>> {
        self.projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&project_key(root))
            .cloned()
    }

    /// Reserves a generation before reading the launch file. A stop invalidates
    /// the reservation even if configuration loading or another start is still in progress.
    ///
    /// # Errors
    /// Returns a cancellation while this project or all projects are being stopped.
    pub fn reserve_start(&self, root: &Path) -> Result<StartAttempt<'_>, StartError> {
        let all = self.stops.subscribe();
        let project = self.project(root);
        let generation = Generation {
            dispatch: None,
            caller: None,
            project: project.stops.subscribe(),
            all,
        };
        if *generation.project.borrow() != 0 || *generation.all.borrow() != 0 {
            return Err(StartError::Cancelled);
        }
        Ok(StartAttempt {
            supervisor: self,
            project,
            generation,
        })
    }

    /// Records the owner's approval of `request`. Call it only from the owner's answer to
    /// the approval card; a later [`Self::start`] then runs that exact command.
    pub fn approve(&self, request: &ApprovalRequest) {
        self.approvals
            .approve(&request.project, &request.server, &request.fingerprint);
    }

    /// Starts the entry `server` (the first entry when `None`) of the project at `root` and
    /// waits until it answers. A server already running the same command is reused; any
    /// other server of the project is stopped first.
    ///
    /// # Errors
    ///
    /// [`StartError::NeedsApproval`] when the command is new or changed: nothing runs and the
    /// running server, if any, is left alone. The other variants for configuration, port,
    /// spawn and readiness failures.
    pub async fn start(&self, root: &Path, server: Option<&str>) -> Result<Started, StartError> {
        self.start_checked(root, server, None, true).await
    }

    /// Starts the exact command from a previously shown card. Normal approval rules still apply.
    /// A changed configuration cannot substitute another previously approved command.
    pub async fn start_pinned(
        &self,
        root: &Path,
        server: &str,
        expected: Fingerprint,
    ) -> Result<Started, StartError> {
        self.start_checked(root, Some(server), Some(expected), true)
            .await
    }

    async fn start_checked(
        &self,
        root: &Path,
        server: Option<&str>,
        expected: Option<Fingerprint>,
        reuse: bool,
    ) -> Result<Started, StartError> {
        let attempt = self.reserve_start(root)?;
        let file = config::load(root)?.ok_or(StartError::NoConfig)?;
        let Some(config) = file.server(server).cloned() else {
            if let Some(bad) = file
                .invalid
                .iter()
                .find(|bad| server.is_none_or(|name| bad.server == name))
            {
                return Err(StartError::Invalid {
                    server: bad.server.clone(),
                    reason: bad.reason.clone(),
                });
            }
            return Err(StartError::UnknownServer(server.map(str::to_owned)));
        };
        // The approval check comes before anything else touches the project.
        let fingerprint = Fingerprint::of(&config, root);
        if expected.is_some() && expected != fingerprint {
            return Err(StartError::Changed);
        }
        let redactor = file.project_mask(self.redactor.clone());
        if let Some(fingerprint) = &fingerprint
            && !self.approvals.is_approved(root, &config.name, fingerprint)
        {
            let changed = self.approvals.any_approved(root, &config.name);
            if let Some(request) =
                ApprovalRequest::new(root, &file.path, &config, redactor.as_ref(), changed)
            {
                return Err(StartError::NeedsApproval(Box::new(request)));
            }
        }

        let mode = if reuse {
            StartMode::Reuse
        } else {
            StartMode::Replace
        };
        attempt
            .start_selected(
                mode,
                |_| async {
                    Ok(SelectedLaunch {
                        config,
                        fingerprint,
                        redactor,
                        reviewed: None,
                    })
                },
                |_| std::future::ready(Ok(())),
                || Some(()),
            )
            .await
    }

    /// Runs the parsed snapshot selected by the owner. The engine supplies the stable digest
    /// of the entire reviewed entry and checks its durable grant under the project lock.
    pub async fn start_reviewed(
        &self,
        root: &Path,
        file: &config::LaunchFile,
        name: &str,
        digest: Fingerprint,
        authorized: impl Future<Output = bool>,
    ) -> Result<Started, StartError> {
        self.reserve_start(root)?
            .start_reviewed(file, name, digest, authorized)
            .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the final grant check spans only synchronous process creation"
    )]
    async fn launch<P>(
        &self,
        project: &Arc<Project>,
        config: &ServerConfig,
        fingerprint: Option<Fingerprint>,
        reviewed: Option<ReviewedRun>,
        redactor: Arc<dyn PreviewMask>,
        generation: &mut Generation,
        recheck: impl Future<Output = Result<(), StartError>>,
        permit: impl FnOnce() -> Option<P>,
    ) -> Result<(Running, Started), StartError> {
        let log_project = Arc::clone(project);
        let options = self.options.clone();
        let server_name = config.name.clone();
        let open_logs = move || {
            let project = &log_project;
            let mut log_generation = project.shared().log_generation.clone();
            let logs = LogSink::for_generation(
                redactor.clone(),
                options.log_lines,
                options.log_bytes,
                options
                    .log_dir
                    .as_ref()
                    .map(|dir| dir.join(log_file_name(&project.root)))
                    .as_deref(),
                &mut log_generation,
            );
            let previous = {
                let mut shared = project.shared();
                shared.log_generation = log_generation;
                shared.exit = None;
                shared.last_server = Some(server_name.clone());
                shared.logs.replace(logs.clone())
            };
            if let Some(previous) = previous {
                // The last sink may join a disk writer. Status and log readers use the
                // project mutex on the request path and must not wait for that join.
                drop(tokio::task::spawn_blocking(move || drop(previous)));
            }
            logs
        };
        // Preserve ordinary start diagnostics. A queued agent request cannot replace
        // the previous run's log before its final grant has authorized spawning.
        let logs = if generation.caller.is_some() {
            None
        } else {
            Some(open_logs())
        };
        let ready_pattern = config
            .ready
            .as_deref()
            .map(regex::Regex::new)
            .transpose()
            .map_err(|err| StartError::Invalid {
                server: config.name.clone(),
                reason: InvalidReason::BadReadyPattern {
                    message: err.to_string(),
                },
            })?;

        let Some(command) = &config.command else {
            let logs = logs.unwrap_or_else(open_logs);
            // Attach: the owner runs the server; only check that it answers.
            let url = config.url_on(config.port);
            logs.push(LogStream::Navak, &format!("attaching to {url}"));
            let probe = self.probe(url, ready_pattern);
            let ready = generation
                .run(readiness::wait(&probe, None, || None))
                .await??;
            project.shared().state = ServerState::Running {
                server: config.name.clone(),
                url: ready.url.clone(),
                pid: None,
                reviewed: None,
            };
            return Ok((
                Running {
                    server: config.name.clone(),
                    fingerprint,
                    spawned: None,
                },
                Started {
                    server: config.name.clone(),
                    url: ready.url,
                    pid: None,
                    reused: false,
                    reviewed: None,
                },
            ));
        };

        let busy = generation.run(port::in_use(config.port)).await?;
        let plan = port::plan(config, busy, port::free_port)?;
        generation.run(recheck).await??;
        let spawn_project = Arc::clone(project);
        let spawn_config = config.clone();
        let program = command.program.clone();
        let barriers = generation
            .dispatch
            .as_ref()
            .map(|_| (generation.all.clone(), generation.project.clone()));
        let action = PreparedSpawn(Box::new(move || {
            // An owner stop may have arrived while the prepared spawn waited for SQLite.
            // Order that stop with the kernel dispatch, even if its barrier has since left.
            let _barriers = if let Some((all, project)) = &barriers {
                let (global, local) = (all.borrow(), project.borrow());
                if *global != 0
                    || *local != 0
                    || all.has_changed().unwrap_or(true)
                    || project.has_changed().unwrap_or(true)
                {
                    return Err(StartError::Cancelled);
                }
                Some((global, local))
            } else {
                None
            };
            let project = &spawn_project;
            let config = &spawn_config;
            let logs = logs.unwrap_or_else(open_logs);
            if plan.moved {
                logs.push(
                    LogStream::Navak,
                    &format!("port {} is in use; using {}", config.port, plan.port),
                );
            }
            logs.push(
                LogStream::Navak,
                &format!("starting preview server on port {}", plan.port),
            );
            project.shared().state = ServerState::Starting {
                server: config.name.clone(),
                port: plan.port,
            };
            let spawned = process::spawn(
                &SpawnSpec {
                    project: &project.root,
                    program: &program,
                    args: &plan.args,
                    cwd: &config.cwd,
                    env: &config.env,
                    port: plan.port,
                },
                &logs,
            )
            .map_err(|err| StartError::Spawn(err.to_string()))?;
            Ok(DispatchedSpawn(spawned, logs))
        }));
        let DispatchedSpawn(spawned, logs) = if let Some(dispatch) = generation.dispatch.take() {
            dispatch(action).await?
        } else {
            let _permit = permit().ok_or(StartError::Cancelled)?;
            action.execute()?
        };
        {
            let mut shared = project.shared();
            shared.exit = Some(spawned.exit_watch());
            // Cancellation may drop the startup future. Reopen admission only after this
            // process is published or its job is confirmed empty.
            shared.views.fail();
        }

        let probe = self.probe(config.url_on(plan.port), ready_pattern);
        let ready = generation
            .run(readiness::wait_child(&probe, &logs, spawned.exit_watch()))
            .await
            .and_then(|result| result.map_err(StartError::from));
        match ready {
            Ok(ready) => {
                logs.push(LogStream::Navak, &format!("ready at {}", ready.url));
                let pid = Some(spawned.pid);
                let mut shared = project.shared();
                shared.views = RunViews::default();
                shared.state = ServerState::Running {
                    server: config.name.clone(),
                    url: ready.url.clone(),
                    pid,
                    reviewed: reviewed.clone(),
                };
                Ok((
                    Running {
                        server: config.name.clone(),
                        fingerprint,
                        spawned: Some(spawned),
                    },
                    Started {
                        server: config.name.clone(),
                        url: ready.url,
                        pid,
                        reused: false,
                        reviewed,
                    },
                ))
            }
            Err(mut err) => {
                if !spawned.kill(self.options.stop_wait).await {
                    return Err(StartError::Cleanup);
                }
                project.shared().views = RunViews::default();
                if let StartError::NotReady(ReadyError::Exited { tail, .. }) = &mut err {
                    // The exit notification can beat the final stdout/stderr read.
                    *tail = logs.tail(readiness::TAIL_LINES, false);
                }
                if matches!(err, StartError::Cancelled) {
                    logs.push(LogStream::Navak, "stopped");
                } else {
                    logs.push(LogStream::Navak, &format!("not ready: {err}"));
                }
                Err(err)
            }
        }
    }

    fn probe(&self, url: LocalUrl, ready_pattern: Option<regex::Regex>) -> Probe {
        Probe {
            url,
            ready_pattern,
            deadline: self.options.ready_timeout,
            poll: self.options.ready_poll,
        }
    }

    async fn kill(project: &Project, running: Running, stop_wait: Duration) -> bool {
        project.shared().views.fail();
        let gone = match running.spawned {
            Some(spawned) => spawned.kill(stop_wait).await,
            None => true,
        };
        let mut shared = project.shared();
        if gone {
            shared.views = RunViews::default();
            shared.state = ServerState::Stopped;
            if let Some(logs) = &shared.logs {
                logs.push(LogStream::Navak, "stopped");
            }
        } else {
            shared.state = ServerState::Failed {
                server: running.server,
                reason: StartError::Cleanup.to_string(),
            };
        }
        shared.exit = None;
        gone
    }

    async fn stop_current(
        project: &Project,
        op: &mut Option<Running>,
        options: &Options,
        still_requested: impl Fn() -> bool,
    ) -> bool {
        if op.is_none() || !still_requested() {
            return false;
        }
        let views = project.shared().views.clone();
        let Some(waited) = views.drain(options.view_close_wait).await else {
            return false;
        };
        if waited && !still_requested() {
            views.reopen();
            return false;
        }
        match op.take() {
            Some(running) => Self::kill(project, running, options.stop_wait).await,
            None => false,
        }
    }

    /// Admit a stop before awaiting cleanup so callers can release cross-project ordering locks.
    pub fn reserve_stop(&self, root: &Path) -> Option<StopAttempt<'_>> {
        let project = self.existing(root)?;
        let pending = project.stops.receiver_count() != 0;
        let barrier = StopBarrier::enter(&project.stops);
        Some(StopAttempt {
            supervisor: self,
            project,
            pending,
            _barrier: barrier,
        })
    }

    /// Cancels pending starts and stops the project's server and its process tree.
    /// Returns true for a cancelled start or a completed stop of a running server.
    pub async fn stop(&self, root: &Path) -> bool {
        match self.reserve_stop(root) {
            Some(stop) => stop.stop().await,
            None => false,
        }
    }

    /// Checks the listener identity against the exact reviewed process job. Refuses
    /// concurrent starts/stops; a replacement cannot inherit an existing page's proof.
    pub fn listener_for_view(
        &self,
        root: &Path,
        run_id: &str,
    ) -> Option<navak_win::socket::ListenerIdentity> {
        let project = self.existing(root)?;
        let op = project.op.try_lock().ok()?;
        let run = op.as_ref()?.spawned.as_ref()?;
        let url = match &project.shared().state {
            ServerState::Running {
                url,
                reviewed: Some(review),
                pid: Some(pid),
                ..
            } if review.id == run_id && *pid == run.pid => url.clone(),
            _ => return None,
        };
        navak_win::socket::owned_loopback_listener(run.job(), &url.host, url.port)
    }

    /// Identity of a tracked reviewed job, including one whose root has exited.
    /// The caller must independently verify its session and launch permission.
    pub fn tracked_reviewed_run(&self, root: &Path) -> Option<ReviewedRun> {
        let project = self.existing(root)?;
        match &project.shared().state {
            ServerState::Running { reviewed, .. } => reviewed.clone(),
            _ => None,
        }
    }

    /// Stop only the observed, owned process while its grant is still live.
    /// A stale stop never cancels a pending start or removes a replacement.
    pub async fn stop_reviewed_if<P, F>(
        &self,
        root: &Path,
        expected: &ReviewedRun,
        review: impl Fn() -> F,
        permit: impl Fn() -> Option<P>,
    ) -> bool
    where
        F: Future<Output = bool>,
    {
        let Some(project) = self.existing(root) else {
            return false;
        };
        let mut op = project.op.lock().await;
        let current = || matches!(&project.shared().state,ServerState::Running{reviewed:Some(run),..} if run==expected);
        if !current()
            || permit().is_none()
            || !op.as_ref().is_some_and(|r| r.spawned.is_some())
            || !review().await
            || permit().is_none()
        {
            return false;
        }
        let views = project.shared().views.clone();
        if views.drain(self.options.view_close_wait).await.is_none() {
            return false;
        }
        if !review().await || !current() {
            views.reopen();
            return false;
        }
        let running = {
            let Some(_grant) = permit() else {
                views.reopen();
                return false;
            };
            op.take()
        };
        match running {
            Some(running) => Self::kill(&project, running, self.options.stop_wait).await,
            None => {
                views.reopen();
                false
            }
        }
    }

    /// Read only the requested run's live in-memory log. The sink and run are selected together.
    pub fn reviewed_logs(
        &self,
        root: &Path,
        expected: &ReviewedRun,
        n: usize,
        errors_only: bool,
    ) -> Option<Vec<LogLine>> {
        let project = self.existing(root)?;
        let sink = {
            let shared = project.shared();
            if !matches!(&shared.state,ServerState::Running{reviewed:Some(run),..} if run==expected)
            {
                return None;
            }
            shared.logs.clone()?
        };
        Some(sink.tail(n, errors_only))
    }

    /// Keep the current reviewed process in place while its browser can reach it.
    pub fn lease_view(&self, root: &Path, run_id: &str) -> Option<ViewLease> {
        let project = self.existing(root)?;
        let shared = project.shared();
        match &shared.state {
            ServerState::Running {
                reviewed: Some(run),
                ..
            } if run.id == run_id => shared.views.acquire(shared.exit.clone()?),
            _ => None,
        }
    }

    /// Stops the server and starts the same entry again, reading the configuration anew (a
    /// changed command needs approval again).
    ///
    /// # Errors
    ///
    /// As [`Self::start`]; [`StartError::UnknownServer`] when nothing was started before.
    pub async fn restart(&self, root: &Path) -> Result<Started, StartError> {
        let server = self
            .existing(root)
            .and_then(|project| project.shared().last_server.clone())
            .ok_or(StartError::UnknownServer(None))?;
        self.start_checked(root, Some(&server), None, false).await
    }

    /// The project's server state.
    pub fn status(&self, root: &Path) -> Status {
        let now = self.clock.now();
        let Some(project) = self.existing(root) else {
            return Status {
                state: ServerState::Stopped,
                panel_open: false,
                idle_for: Duration::ZERO,
            };
        };
        let shared = project.shared();
        let mut state = shared.state.clone();
        if let (Some(exit), ServerState::Running { server, .. }) = (&shared.exit, &state)
            && let Some(code) = *exit.borrow()
        {
            state = ServerState::Exited {
                server: server.clone(),
                code,
            };
        }
        Status {
            state,
            panel_open: shared.panel_open,
            idle_for: now.saturating_sub(shared.last_activity),
        }
    }

    /// The last `n` lines of the project's server log (secrets masked); with
    /// `errors_only`, only lines that look like errors.
    pub fn logs(&self, root: &Path, n: usize, errors_only: bool) -> Vec<LogLine> {
        self.existing(root)
            .and_then(|project| project.shared().logs.clone())
            .map(|logs| logs.tail(n, errors_only))
            .unwrap_or_default()
    }

    /// Notes a request for the project's server (an agent call, a reload), which resets the
    /// idle timer.
    pub fn touch(&self, root: &Path) {
        if let Some(project) = self.existing(root) {
            self.touch_project(&project);
        }
    }

    fn touch_project(&self, project: &Project) {
        project.shared().last_activity = self.clock.now();
    }

    /// Notes that the preview panel was opened or closed. Closing starts the idle timer.
    pub fn set_panel_open(&self, root: &Path, open: bool) {
        let project = self.project(root);
        let mut shared = project.shared();
        shared.panel_open = open;
        shared.last_activity = self.clock.now();
    }

    /// Stops every server whose panel is closed and that has had no request for
    /// [`Options::idle_timeout`]. Returns the projects stopped. Call it once a minute.
    pub async fn stop_idle(&self) -> Vec<PathBuf> {
        let now = self.clock.now();
        let candidates: Vec<Arc<Project>> = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|project| {
                let shared = project.shared();
                !shared.panel_open
                    && now.saturating_sub(shared.last_activity) >= self.options.idle_timeout
                    && !matches!(shared.state, ServerState::Stopped)
            })
            .cloned()
            .collect();
        self.stop_projects(candidates, true).await
    }

    /// Stops every server (engine shutdown).
    pub async fn stop_all(&self) {
        let _barrier = StopBarrier::enter(&self.stops);
        let projects: Vec<Arc<Project>> = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        self.stop_projects(projects, false).await;
    }

    async fn stop_projects(&self, projects: Vec<Arc<Project>>, idle_only: bool) -> Vec<PathBuf> {
        let mut stops = tokio::task::JoinSet::new();
        for project in projects {
            let clock = self.clock.clone();
            let options = self.options.clone();
            stops.spawn(async move {
                let mut op = project.op.lock().await;
                let still_requested = || {
                    if !idle_only {
                        return true;
                    }
                    let shared = project.shared();
                    !shared.panel_open
                        && clock.now().saturating_sub(shared.last_activity) >= options.idle_timeout
                };
                Self::stop_current(&project, &mut op, &options, still_requested)
                    .await
                    .then(|| project.root.clone())
            });
        }
        stops.join_all().await.into_iter().flatten().collect()
    }
}

impl StartAttempt<'_> {
    /// Verifies the grant under the project lock and runs this exact parsed snapshot.
    ///
    /// # Errors
    /// A superseding stop, a changed or unapproved entry, or a launch or readiness error.
    pub async fn start_reviewed(
        self,
        file: &config::LaunchFile,
        name: &str,
        digest: Fingerprint,
        authorized: impl Future<Output = bool>,
    ) -> Result<Started, StartError> {
        let config = file
            .server(Some(name))
            .filter(|entry| entry.command.is_some())
            .ok_or(StartError::Changed)?
            .clone();
        let mask = file.project_mask(self.supervisor.redactor.clone());
        self.start_selected(
            StartMode::Reuse,
            |_| async {
                if !authorized.await {
                    return Err(StartError::NotApproved);
                }
                Ok(SelectedLaunch {
                    config,
                    fingerprint: Some(digest),
                    redactor: mask,
                    reviewed: None,
                })
            },
            |_| std::future::ready(Ok(())),
            || Some(()),
        )
        .await
    }

    /// Under the project's operation lock, resolve the current file and durable grant.
    /// On restart the callback receives the digest of the required live instance.
    ///
    /// # Errors
    /// A stale instance or entry, an absent grant, a superseding stop, or a launch failure.
    pub async fn start_desktop<F>(
        self,
        new_id: String,
        expected_id: Option<&str>,
        review: impl Fn(Option<Fingerprint>) -> F,
    ) -> Result<Started, StartError>
    where
        F: Future<Output = Result<(config::LaunchFile, String, Fingerprint), StartError>>,
    {
        self.start_for_session(new_id, expected_id, None, review)
            .await
    }

    /// Starts through the desktop and binds the resulting process to the reviewed selection.
    /// Reusing an existing process preserves its original selection.
    ///
    /// # Errors
    /// Returns the same launch and approval errors as [`Self::start_desktop`].
    pub async fn start_for_session<F>(
        self,
        new_id: String,
        expected_id: Option<&str>,
        selection: Option<String>,
        review: impl Fn(Option<Fingerprint>) -> F,
    ) -> Result<Started, StartError>
    where
        F: Future<Output = Result<(config::LaunchFile, String, Fingerprint), StartError>>,
    {
        self.start_scoped(
            expected_id.map_or(StartMode::Reuse, StartMode::Restart),
            new_id,
            selection,
            review,
            || Some(()),
        )
        .await
    }

    /// Launch a reviewed process without replacing an existing run. The final review occurs
    /// after acquiring the project lock and resolving the port. Its permit covers the spawn.
    pub async fn start_if_vacant<F, P, D>(
        mut self,
        new_id: String,
        selection: String,
        review: impl Fn(Option<Fingerprint>) -> F,
        permit: impl Fn() -> Option<P>,
        cancelled: impl Future<Output = ()> + Send + 'static,
        dispatch: impl FnOnce(PreparedSpawn) -> D + Send + 'static,
    ) -> Result<Started, StartError>
    where
        D: Future<Output = Result<DispatchedSpawn, StartError>> + Send + 'static,
        F: Future<Output = Result<(config::LaunchFile, String, Fingerprint), StartError>>,
    {
        self.generation.dispatch = Some(Box::new(move |action| Box::pin(dispatch(action))));
        self.generation.caller = Some(Box::pin(cancelled));
        self.start_scoped(StartMode::Vacant, new_id, Some(selection), review, permit)
            .await
    }

    async fn start_scoped<F, P>(
        self,
        mode: StartMode<'_>,
        new_id: String,
        selection: Option<String>,
        review: impl Fn(Option<Fingerprint>) -> F,
        permit: impl Fn() -> Option<P>,
    ) -> Result<Started, StartError>
    where
        F: Future<Output = Result<(config::LaunchFile, String, Fingerprint), StartError>>,
    {
        let redactor = self.supervisor.redactor.clone();
        self.start_selected(
            mode,
            |expected| {
                let resolve = review(expected);
                async move {
                    let (file, name, digest) = resolve.await?;
                    let config = file
                        .server(Some(&name))
                        .filter(|s| s.command.is_some())
                        .ok_or(StartError::Changed)?
                        .clone();
                    Ok(SelectedLaunch {
                        config,
                        fingerprint: Some(digest),
                        redactor: file.project_mask(redactor),
                        reviewed: Some(ReviewedRun {
                            id: new_id,
                            digest,
                            selection,
                        }),
                    })
                }
            },
            |digest| {
                let resolve = review(digest);
                async move {
                    let (_, _, fresh) = resolve.await?;
                    if Some(fresh) != digest {
                        return Err(StartError::Changed);
                    }
                    Ok(())
                }
            },
            permit,
        )
        .await
    }

    async fn start_selected<F, G, P>(
        self,
        mode: StartMode<'_>,
        select: impl FnOnce(Option<Fingerprint>) -> F,
        recheck: impl Fn(Option<Fingerprint>) -> G,
        permit: impl Fn() -> Option<P>,
    ) -> Result<Started, StartError>
    where
        F: Future<Output = Result<SelectedLaunch, StartError>>,
        G: Future<Output = Result<(), StartError>>,
    {
        let StartAttempt {
            supervisor,
            project,
            mut generation,
        } = self;
        let mut op = generation.run(project.op.lock()).await?;
        // Even after its root exits a job can retain descendants and viewer leases.
        // Never let a start clean up a previous session's tracked operation.
        if matches!(mode, StartMode::Vacant) && (permit().is_none() || op.is_some()) {
            return Err(StartError::Changed);
        }
        let views = project.shared().views.clone();
        if op.is_none() && !views.accepting() {
            return Err(StartError::Cleanup);
        }
        let expected = if let StartMode::Restart(id) = mode {
            match &project.shared().state {
                ServerState::Running {
                    reviewed: Some(run),
                    ..
                } if run.id == id => Some(run.digest),
                _ => return Err(StartError::Changed),
            }
        } else {
            None
        };
        let SelectedLaunch {
            config,
            fingerprint,
            redactor,
            reviewed,
        } = generation.run(select(expected)).await??;
        if expected.is_some()
            && (fingerprint != expected
                || !op.as_ref().is_some_and(|r| {
                    r.server == config.name
                        && r.fingerprint == expected
                        && r.spawned
                            .as_ref()
                            .is_some_and(|child| child.exited().is_none())
                }))
        {
            return Err(StartError::Changed);
        }
        supervisor.touch_project(&project);
        if matches!(mode, StartMode::Reuse)
            && views.accepting()
            && let Some(running) = op.as_ref()
            && running.server == config.name
            && running.fingerprint == fingerprint
            && running
                .spawned
                .as_ref()
                .is_none_or(|spawned| spawned.exited().is_none())
            && let ServerState::Running {
                url, pid, reviewed, ..
            } = project.shared().state.clone()
        {
            return Ok(Started {
                server: config.name,
                url,
                pid,
                reused: true,
                reviewed,
            });
        }
        if op.is_some() {
            let waited = generation
                .run(views.drain(supervisor.options.view_close_wait))
                .await?
                .ok_or(StartError::Cleanup)?;
            if waited && let Err(error) = generation.run(recheck(fingerprint)).await? {
                views.reopen();
                return Err(error);
            }
            if matches!(mode, StartMode::Restart(_))
                && !op
                    .as_ref()
                    .and_then(|r| r.spawned.as_ref())
                    .is_some_and(|child| child.exited().is_none())
            {
                return Err(StartError::Changed);
            }
            if let Some(previous) = op.take()
                && !Supervisor::kill(&project, previous, supervisor.options.stop_wait).await
            {
                return Err(StartError::Cleanup);
            }
        }
        let result = supervisor
            .launch(
                &project,
                &config,
                fingerprint,
                reviewed,
                redactor.clone(),
                &mut generation,
                async {
                    if matches!(mode, StartMode::Vacant) {
                        recheck(fingerprint).await
                    } else {
                        Ok(())
                    }
                },
                permit,
            )
            .await;
        match result {
            Ok((running, started)) => {
                *op = Some(running);
                Ok(started)
            }
            Err(StartError::Cancelled) => {
                let mut shared = project.shared();
                shared.state = ServerState::Stopped;
                shared.exit = None;
                Err(StartError::Cancelled)
            }
            Err(err) => {
                let mut shared = project.shared();
                shared.state = ServerState::Failed {
                    server: config.name.clone(),
                    reason: redactor.mask_text(&err.to_string()),
                };
                shared.exit = None;
                Err(err)
            }
        }
    }
}

/// `preview-<hash>.log`, so project paths never become file names.
fn log_file_name(root: &Path) -> String {
    format!("preview-{}.log", project_key(root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryApprovals;
    use navak_redact::{KnownSecrets, Lang, Redactor, Rules};

    #[tokio::test]
    async fn a_server_job_without_confirmed_shutdown_blocks_restart_and_later_starts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let supervisor = Supervisor::new(
            Arc::new(MemoryApprovals::new()),
            Arc::new(Redactor::new(
                Rules::builtin().unwrap(),
                KnownSecrets::default(),
                Lang::En,
            )),
            Arc::new(SystemClock::new()),
            Options::default(),
        );
        let text = serde_json::json!({"configurations":[{"name":"web",
            "runtimeExecutable":root.join("missing-fixture.exe")}]});
        let file = config::parse_json(&text.to_string(), root, root.join("launch.json")).unwrap();
        let config = &file.servers[0];
        let digest = Fingerprint::of(config, root).unwrap();
        let project = supervisor.project(root);
        // Only an empty test job exists. Its disconnected reaper cannot confirm shutdown.
        let child = Spawned::empty_fixture(None);
        project.shared().state = ServerState::Running {
            server: config.name.clone(),
            url: config.url_on(config.port),
            pid: Some(child.pid),
            reviewed: Some(ReviewedRun {
                id: "old".into(),
                digest,
                selection: None,
            }),
        };
        *project.op.lock().await = Some(Running {
            server: config.name.clone(),
            fingerprint: Some(digest),
            spawned: Some(child),
        });
        for expected in [Some("old"), None] {
            let result = supervisor
                .reserve_start(root)
                .unwrap()
                .start_desktop("new".into(), expected, |_| {
                    std::future::ready(Ok((file.clone(), config.name.clone(), digest)))
                })
                .await;
            assert!(matches!(result, Err(StartError::Cleanup)), "{result:?}");
            assert!(matches!(
                supervisor.status(root).state,
                ServerState::Failed { .. }
            ));
            assert!(
                project.shared().logs.is_none(),
                "a replacement entered launch"
            );
        }
    }
}

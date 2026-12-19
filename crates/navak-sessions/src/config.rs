//! Settings of the session manager.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use crate::attachments::AttachmentLimits;
use crate::feed_images::FeedImageLimits;

/// How every spawned agent process is set up, beyond what each session chooses
/// (working directory, model, effort, permission mode).
///
/// This is what lets the engine and the tests control what a spawned CLI
/// loads: MCP servers, settings files, hooks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpawnDefaults {
    /// `--strict-mcp-config`: ignore every MCP server not listed in `mcp_config`.
    pub strict_mcp_config: bool,
    /// `--mcp-config` values: paths of JSON files or inline JSON.
    pub mcp_config: Vec<String>,
    /// `--setting-sources`; an empty string loads no settings (and no hooks).
    pub setting_sources: Option<String>,
    /// Ask the agent for a suggested next message after each turn
    /// (`SpawnOptions::prompt_suggestions`); off unless configured, because
    /// every suggestion is a model request on the user's subscription.
    pub prompt_suggestions: bool,
    /// Extra arguments appended verbatim.
    pub extra_args: Vec<OsString>,
}

/// Default of [`RequestLimits::held_input_bytes`].
pub const HELD_INPUT_BYTES: u64 = 8 * 1024 * 1024;

/// How many requests of agents the engine keeps open, and how much of their
/// input it holds for the answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestLimits {
    /// Open requests of one session.
    pub per_session: usize,
    /// Open requests over all sessions.
    pub total: usize,
    /// Bytes of full tool input (as JSON) held over all open requests: the
    /// answer sends the input back, so it is kept even when not shown. A
    /// request whose input does not fit is refused to the agent.
    pub held_input_bytes: u64,
}

impl Default for RequestLimits {
    fn default() -> Self {
        Self {
            per_session: navak_core::request::MAX_OPEN_REQUESTS_PER_SESSION,
            total: navak_core::request::MAX_OPEN_REQUESTS,
            // 8 MiB: the engine's 30 MB budget less its busiest measured
            // state (19.4 MB with a full catch-up buffer) less the copies
            // one `requests.input` reply makes (about 2 MiB) leaves this,
            // with a little to spare. Eight full 1 MiB inputs fit.
            held_input_bytes: HELD_INPUT_BYTES,
        }
    }
}

/// Settings of a [`SessionManager`](crate::SessionManager).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerConfig {
    /// How long a session may sit idle with a live process before it is put to sleep.
    pub idle_timeout: Duration,
    /// Live processes allowed for interactive sessions at once. At least 1.
    pub max_interactive: usize,
    /// Live processes allowed for background sessions at once. At least 1.
    pub max_background: usize,
    /// The agent executable, already located by the caller.
    pub agent_executable: PathBuf,
    /// Settings applied to every spawned process.
    pub spawn: SpawnDefaults,
    /// How long a process gets to exit cleanly when put to sleep before it is killed.
    pub shutdown_grace: Duration,
    /// How long `kill` waits for the session's job to count no process after
    /// the root process is gone; past it the kill fails.
    pub kill_drain: Duration,
    /// How long one write to the agent's stdin may take. A CLI that stops
    /// reading its input would otherwise freeze the session; expiry is treated
    /// as a failure of the process.
    pub write_timeout: Duration,
    /// Capacity of the event broadcast. A subscriber that falls further behind
    /// loses the oldest events and is told how many (`RecvError::Lagged`).
    pub event_capacity: usize,
    /// Claude Code's projects directory for history rescans; `None` uses the
    /// CLI's default (`$CLAUDE_CONFIG_DIR/projects` or `~/.claude/projects`).
    pub history_dir: Option<PathBuf>,
    /// Where attachments are kept, one directory per session; `None`
    /// refuses attachments. The session's directory is also given to its
    /// agent process (`--add-dir`) so the agent may read attached files.
    pub attachments_dir: Option<PathBuf>,
    /// Limits of the attachment store.
    pub attachment_limits: AttachmentLimits,
    /// Where pictures of the feed are decoded into files for local clients;
    /// emptied when the manager starts. `None` turns the cache off.
    pub feed_images_dir: Option<PathBuf>,
    /// Limits of the feed picture cache.
    pub feed_image_limits: FeedImageLimits,
    /// Where pictures of messages to Codex are copied for Codex to read
    /// (`localImage`); each copy goes when its turn ends, and the folder is
    /// emptied when the manager starts. `None` sends Codex no pictures.
    pub codex_inputs_dir: Option<PathBuf>,
    /// Navak's paths for reading a sleeping Responses session's private Codex home.
    pub provider_paths: Option<navak_core::paths::Paths>,
    /// How far back a repeated `send` is recognized by its client message id.
    /// The ids live with the queue in the store: nothing is held in memory.
    pub repeat_window: navak_store::RepeatWindow,
    /// Limits of the requests agents keep open.
    pub request_limits: RequestLimits,
}

impl ManagerConfig {
    /// Defaults for everything but the executable: 10 minutes idle, 4
    /// interactive and 2 background processes, 10 s shutdown grace.
    pub fn new(agent_executable: impl Into<PathBuf>) -> Self {
        Self {
            idle_timeout: Duration::from_secs(10 * 60),
            max_interactive: 4,
            max_background: 2,
            agent_executable: agent_executable.into(),
            spawn: SpawnDefaults::default(),
            shutdown_grace: navak_agents::claude::session::DEFAULT_SHUTDOWN_GRACE,
            kill_drain: Duration::from_secs(5),
            write_timeout: Duration::from_secs(10),
            event_capacity: 1024,
            history_dir: None,
            attachments_dir: None,
            attachment_limits: AttachmentLimits::default(),
            feed_images_dir: None,
            feed_image_limits: FeedImageLimits::default(),
            codex_inputs_dir: None,
            provider_paths: None,
            repeat_window: navak_store::RepeatWindow::default(),
            request_limits: RequestLimits::default(),
        }
    }
}

//! Who may call what on the engine's pipe.
//!
//! Every local process of the user can open the pipe, including the commands an agent runs.
//! The engine therefore places each connection in a [`ClientRole`] by the process on the other
//! end ([`JobRoles`], on top of `navak_win::pipe_peer`): a process inside the job of an agent
//! session, a program from outside the folder Navak is installed in, or a process that cannot
//! be checked, is an [`ClientRole::Agent`]; only a program of the install folder outside every
//! agent job (the window, the console client) is the [`ClientRole::Owner`].
//!
//! This keeps an agent that simply runs `navak …` or opens the pipe itself away from the
//! person's decisions. It is not a wall against an agent set on getting around it: a process
//! of the same user can leave the jobs through another service (the task scheduler, WMI) or
//! borrow a handle of the window's connection.
//!
//! One rule decides the table:
//!
//! - [`Access::Anyone`]: reference data that says nothing about any session (`engine.status`,
//!   the lists of agents, models and modes, `limits.get`), the handshake, and dropping the
//!   connection's own subscriptions.
//! - [`Access::KnownSession`]: the hook (`hook.check`), for a process whose session is known;
//!   the engine matches the session of the hook's token with it.
//! - [`Access::OwnSession`]: reading the caller's own session (its record, queue, events,
//!   transcript, tool output, pictures, requests, commands, git status and branches) and
//!   stopping its turn or process. Stopping the turn never lets the queue go on: resuming a
//!   paused queue is the owner's (`queue.resume`).
//! - [`Access::Owner`]: everything else. That is every decision of the person (the outbox,
//!   permission requests, tool rules, settings, secrets, providers, schedules, terminals,
//!   stopping the engine, installing and switching skills, writing notes) and every read beyond the own session: other sessions, the session
//!   list, diffs and files (the engine reads them without the agent's own tool rules), search,
//!   the outbox, MCP calls, schedules, rules and providers, skills and notes.
//!
//! An agent whose session is not known gets the reference methods only. A method
//! of the protocol without a row in [`METHOD_ACCESS`] needs the owner, so a method added to the
//! protocol is closed to agents until someone decides otherwise; a test fails while such a
//! method has no row. A name that is no method of the protocol at all gets the same
//! `unknown_method` answer for every role.

#[cfg(windows)]
use std::time::SystemTime;

use navak_core::model::SessionId;
#[cfg(windows)]
use navak_win::pipe_peer::{AgentJobs, InstallDirs, PeerClass, agent_jobs};
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeServer;

use crate::protocol::call::Call;
use crate::protocol::error::{ErrorCode, RpcError};

/// Wire code of a call refused because of the caller's role.
///
/// Sent as [`ErrorCode::Other`] so that no protocol type changes; a client that does not know
/// the code still reads it.
pub const FORBIDDEN_CODE: &str = "forbidden";

/// What the client behind one connection is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientRole {
    /// Installed native host outside agent jobs.
    BrowserHost,
    /// The person: a program of the install folder outside every agent job.
    Owner,
    /// A process an agent started, any other program, or one that could not be checked.
    Agent {
        /// The session whose job holds the process; `None` when the process is in another
        /// agent job, outside every job, or could not be checked, and then no session counts
        /// as its own.
        session: Option<SessionId>,
    },
}

impl ClientRole {
    /// The role of a client that could not be checked: an agent of no session.
    pub fn unchecked() -> Self {
        Self::Agent { session: None }
    }

    /// Whether this is the owner.
    pub fn is_owner(&self) -> bool {
        matches!(self, Self::Owner)
    }

    /// The caller's own session, for an agent whose session is known.
    pub fn own_session(&self) -> Option<&SessionId> {
        match self {
            Self::Agent { session } => session.as_ref(),
            Self::Owner | Self::BrowserHost => None,
        }
    }
}

/// The least role a method needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Access {
    /// Installed protective host only.
    BrowserHost,
    /// Any client: reference data, the handshake, the connection's own unsubscriptions.
    Anyone,
    /// The owner, or an agent whose session is known; the engine checks that the call acts
    /// for that session once it can tell which ([`check_acting_for`]).
    KnownSession,
    /// The owner, or an agent for the session whose job holds it (see [`target_session`]).
    OwnSession,
    /// The owner only.
    Owner,
}

/// The least role of every method of the protocol, in the order of [`Call::METHODS`].
pub const METHOD_ACCESS: &[(&str, Access)] = &[
    ("hello", Access::Anyone),
    ("engine.status", Access::Anyone),
    ("browser.stop", Access::Owner),
    ("browser.status", Access::Owner),
    ("browser.host_state", Access::BrowserHost),
    ("browser.host_sync", Access::BrowserHost),
    ("browser.pair", Access::Owner),
    ("engine.shutdown", Access::Owner),
    ("projects.list", Access::Owner),
    #[cfg(target_os = "linux")]
    ("projects.page", Access::Owner),
    ("sessions.list", Access::Owner),
    ("sessions.get", Access::OwnSession),
    // A new session chooses its own permission mode, provider and folder.
    ("sessions.create", Access::Owner),
    // Text in the queue is shown and treated as the person's own words.
    ("sessions.send", Access::Owner),
    ("sessions.send_picked", Access::Owner),
    ("sessions.interrupt", Access::OwnSession),
    ("sessions.sleep", Access::OwnSession),
    ("sessions.delete", Access::Owner),
    ("sessions.runtime", Access::OwnSession),
    ("sessions.summaries", Access::Owner),
    // Pinning, archiving, titles and the unread mark are how the person sorts and notices
    // sessions; an agent could hide its own turn from them.
    ("sessions.pin", Access::Owner),
    ("sessions.archive", Access::Owner),
    ("sessions.rename", Access::Owner),
    ("sessions.mark_read", Access::Owner),
    ("summaries.subscribe", Access::Owner),
    ("summaries.unsubscribe", Access::Anyone),
    ("queue.list", Access::OwnSession),
    ("queue.edit", Access::Owner),
    ("queue.move", Access::Owner),
    ("queue.cancel", Access::Owner),
    ("queue.resume", Access::Owner),
    // Only with the own session named: without one it would carry every session.
    ("events.subscribe", Access::OwnSession),
    ("events.unsubscribe", Access::Anyone),
    ("history.rescan", Access::Owner),
    ("resources.snapshot", Access::Owner),
    ("mcp.status", Access::Owner),
    ("mcp.connector.slack.configure", Access::Owner),
    ("mcp.connector.start", Access::Owner),
    ("mcp.connector.status", Access::Owner),
    ("mcp.connector.cancel", Access::Owner),
    ("mcp.restart", Access::Owner),
    ("mcp.stop", Access::Owner),
    ("mcp.release", Access::Owner),
    ("mcp.calls", Access::Owner),
    // Re-reads `mcp.toml`, which an agent can write.
    ("mcp.reload", Access::Owner),
    ("mcp.profiles", Access::Owner),
    ("mcp.import", Access::Owner),
    ("mcp.secret.set", Access::Owner),
    ("mcp.secret.remove", Access::Owner),
    ("mcp.secret.list", Access::Owner),
    // These change which programs the engine starts and which servers a session reaches.
    ("mcp.config", Access::Owner),
    ("mcp.server.add", Access::Owner),
    ("mcp.server.update", Access::Owner),
    ("mcp.server.remove", Access::Owner),
    ("mcp.profile.set", Access::Owner),
    ("mcp.profile.remove", Access::Owner),
    ("mcp.session.profile", Access::Owner),
    ("mcp.sessions", Access::Owner),
    ("events.resume", Access::OwnSession),
    ("sessions.transcript", Access::OwnSession),
    ("sessions.tool_output", Access::OwnSession),
    ("sessions.image", Access::OwnSession),
    // Only with the own session named: a `cwd` or another session would read their folder.
    ("commands.list", Access::OwnSession),
    // Copies any file the engine can read; only `sessions.send` uses it.
    ("attachments.put", Access::Owner),
    ("attachments.delete", Access::Owner),
    ("agents.list", Access::Anyone),
    ("queue.steer", Access::Owner),
    // Changes the permission mode, model and MCP profile.
    ("sessions.configure", Access::Owner),
    ("models.list", Access::Anyone),
    // Only with the own session named: without one it lists every session's requests.
    ("requests.list", Access::OwnSession),
    // Answering an agent's permission request is the person's decision.
    ("requests.answer", Access::Owner),
    ("sessions.kill", Access::OwnSession),
    // Names a request, not a session, so the session cannot be checked before the call.
    ("requests.input", Access::Owner),
    ("engine.prepare_update", Access::Owner),
    ("modes.list", Access::Anyone),
    ("worktrees.create", Access::Owner),
    ("worktrees.list", Access::Owner),
    ("worktrees.remove", Access::Owner),
    ("git.status", Access::OwnSession),
    // File contents read by the engine, without the agent's own tool rules.
    ("git.diff", Access::Owner),
    // Git work through the engine would skip the agent's own tool rules.
    ("git.apply", Access::Owner),
    ("git.commit", Access::Owner),
    ("git.branches", Access::OwnSession),
    ("git.switch", Access::Owner),
    ("git.branch_create", Access::Owner),
    // The engine reads files without the agent's tool rules, which may deny reading some.
    ("files.list", Access::Owner),
    ("files.read", Access::Owner),
    ("files.watch", Access::Owner),
    ("files.unwatch", Access::Anyone),
    ("sessions.handoff", Access::Owner),
    // A terminal's shell runs outside every agent job: opening or typing into one would let
    // an agent act as the owner.
    ("terminals.open", Access::Owner),
    ("terminals.input", Access::Owner),
    ("terminals.resize", Access::Owner),
    ("terminals.close", Access::Owner),
    ("terminals.list", Access::Owner),
    // The owner's screen may show what they typed, secrets included.
    ("terminals.snapshot", Access::Owner),
    ("terminals.subscribe", Access::Owner),
    ("terminals.unsubscribe", Access::Anyone),
    ("reviews.estimate", Access::Owner),
    // Runs two agents on the person's subscriptions.
    ("reviews.start", Access::Owner),
    ("reviews.get", Access::Owner),
    ("reviews.list", Access::Owner),
    ("reviews.cancel", Access::Owner),
    ("outbox.list", Access::Owner),
    ("outbox.get", Access::Owner),
    ("outbox.decide", Access::Owner),
    ("outbox.edit", Access::Owner),
    // Answered only for a token the engine gave a session's agent, and only for the session
    // whose job holds the caller (the engine checks it once the token is resolved).
    ("hook.check", Access::KnownSession),
    ("schedule.list", Access::Owner),
    ("schedule.get", Access::Owner),
    // A scheduled run starts an agent later, with settings the task chose.
    ("schedule.save", Access::Owner),
    ("schedule.delete", Access::Owner),
    ("schedule.set_enabled", Access::Owner),
    ("schedule.run_now", Access::Owner),
    ("schedule.runs", Access::Owner),
    ("schedule.import_preview", Access::Owner),
    ("schedule.import_preview_selected", Access::Owner),
    ("schedule.import", Access::Owner),
    ("search.query", Access::Owner),
    ("search.status", Access::Owner),
    ("search.rebuild", Access::Owner),
    ("limits.get", Access::Anyone),
    ("rules.list", Access::Owner),
    ("rules.save", Access::Owner),
    ("rules.delete", Access::Owner),
    // Exact answers of the classifier would let an agent search for a gap in the rules.
    ("rules.test", Access::Owner),
    ("engine.subscribe", Access::Owner),
    ("engine.unsubscribe", Access::Anyone),
    ("outbox.retry", Access::Owner),
    ("providers.list", Access::Owner),
    ("artifacts.library", Access::Owner),
    ("preview.config", Access::Owner),
    ("preview.review", Access::Owner),
    ("preview.server", Access::Owner),
    ("preview.view", Access::Owner),
    ("preview.navigate", Access::Owner),
    ("preview.tabs", Access::Owner),
    ("preview.pick", Access::Owner),
    ("preview.record", Access::Owner),
    ("voice.dictate", Access::Owner),
    ("artifacts.publication", Access::Owner),
    ("telegram.settings", Access::Owner),
    ("sync.theme", Access::Owner),
    ("sync.theme_peer", Access::Owner),
    ("desktop.request_access", Access::OwnSession),
    ("desktop.card.next", Access::Owner),
    ("desktop.card.decide", Access::Owner),
    ("desktop.check", Access::OwnSession),
    ("desktop.snapshot", Access::OwnSession),
    ("desktop.apps", Access::OwnSession),
    ("desktop.grant", Access::Owner),
    ("desktop.revoke", Access::Owner),
    ("desktop.reload", Access::Owner),
    ("plugins.manage", Access::Owner),
    ("devices.list", Access::Owner),
    ("devices.revoke", Access::Owner),
    ("pairing.offer", Access::Owner),
    ("pairing.list", Access::Owner),
    ("pairing.confirm", Access::Owner),
    ("pairing.refuse", Access::Owner),
    // Runs the CLIs' sign-in checks.
    ("providers.refresh", Access::Owner),
    ("providers.save", Access::Owner),
    ("providers.set_key", Access::Owner),
    ("providers.clear_key", Access::Owner),
    ("providers.delete", Access::Owner),
    // Both send a request with the stored key.
    ("providers.test", Access::Owner),
    ("providers.models", Access::Owner),
    ("providers.set_default", Access::Owner),
    ("sessions.set_provider", Access::Owner),
    // Reads the person's skills folders and settings.
    ("skills.list", Access::Owner),
    // A skill switched on loads into every later session.
    ("skills.set_state", Access::Owner),
    // Both spend the person's GitHub quota; a preview also holds one of the few preview slots
    // the window's own previews need.
    ("skills.search", Access::Owner),
    ("skills.preview", Access::Owner),
    // A skill put into place loads into every later session; `accept_risks` is part of the
    // call, so only the person may make it.
    ("skills.install", Access::Owner),
    // The person's notes: what they wrote is theirs to read.
    ("notes.list", Access::Owner),
    ("notes.search", Access::Owner),
    ("notes.read", Access::Owner),
    // A note is memory for every later session, written as the person's own.
    ("notes.capture", Access::Owner),
    // Ends a process; the window's decision alone.
    ("resources.kill", Access::Owner),
    // A reply to a client: the owner's text and the owner's approval.
    ("replies.start", Access::Owner),
    ("replies.advance", Access::Owner),
    ("replies.get", Access::Owner),
    ("replies.list", Access::Owner),
    // The engine's processes: the window's panel.
    ("resources.subscribe", Access::Owner),
    ("resources.unsubscribe", Access::Owner),
    // Runs the owner's check command.
    ("compat.status", Access::Owner),
    ("compat.check", Access::Owner),
    // Reads the owner's GitHub as the owner; creating and pushing only wait in the outbox.
    ("gh.pr_view", Access::Owner),
    ("gh.pr_create", Access::Owner),
    ("gh.push", Access::Owner),
    // Changes Codex's own settings file.
    ("codex.config.write", Access::Owner),
    // Instruction files steer every later session of the project or of the agent.
    ("instructions.read", Access::Owner),
    ("instructions.write", Access::Owner),
    // Runs a program the owner typed, and keeps it as an agent.
    ("agents.acp_check", Access::Owner),
    ("agents.acp_add", Access::Owner),
    // Changes which programs Navak may start as agents.
    ("agents.acp_remove", Access::Owner),
];

/// The least role `method` needs: its row in [`METHOD_ACCESS`], or [`Access::Owner`] for a
/// method without one (unknown, or added without a decision).
pub fn access(method: &str) -> Access {
    METHOD_ACCESS
        .iter()
        .find(|(name, _)| *name == method)
        .map_or(Access::Owner, |(_, access)| *access)
}

/// What is left to check once the method itself is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Nothing: the call may go on.
    Open,
    /// The call must name the caller's own session; see [`check_call`].
    OwnSessionOnly,
}

/// Decides by the method name alone, before its parameters are read, so a refused caller
/// learns nothing about them and costs no parsing.
///
/// A name that is no method of the protocol passes: reading the call then answers
/// `unknown_method`, the same for every role, so a client of another version learns why.
///
/// # Errors
///
/// A [`FORBIDDEN_CODE`] error when the role may not call `method` at all.
pub fn check_method(role: &ClientRole, method: &str) -> Result<Gate, RpcError> {
    if *role == ClientRole::BrowserHost {
        return match method {
            "hello" | "browser.host_state" | "browser.host_sync" => Ok(Gate::Open),
            _ => Err(forbidden(method)),
        };
    }
    if access(method) == Access::BrowserHost {
        return Err(RpcError::new(
            ErrorCode::Other(FORBIDDEN_CODE.to_owned()),
            format!("`{method}` requires an installed browser host connection"),
        ));
    }
    let ClientRole::Agent { session } = role else {
        return Ok(Gate::Open);
    };
    if !Call::METHODS.contains(&method) {
        return Ok(Gate::Open);
    }
    match access(method) {
        Access::Anyone => Ok(Gate::Open),
        Access::KnownSession if session.is_some() => Ok(Gate::Open),
        Access::OwnSession if session.is_some() => Ok(Gate::OwnSessionOnly),
        Access::BrowserHost | Access::KnownSession | Access::OwnSession | Access::Owner => {
            Err(forbidden(method))
        }
    }
}

/// Decides a parsed call: [`check_method`], then for [`Access::OwnSession`] that the call
/// names the session whose job holds the caller, and that an agent stopping its turn does not
/// let a paused queue go on.
///
/// # Errors
///
/// A [`FORBIDDEN_CODE`] error when the role may not make this call.
pub fn check_call(role: &ClientRole, call: &Call) -> Result<(), RpcError> {
    match check_method(role, call.method())? {
        Gate::Open => Ok(()),
        Gate::OwnSessionOnly => match (role.own_session(), target_session(call)) {
            (Some(own), Some(target)) if own == target => match call {
                // Resuming the queue sends what the person held back: `queue.resume`'s part.
                Call::SessionsInterrupt(params) if params.resume_queue => Err(RpcError::new(
                    ErrorCode::Other(FORBIDDEN_CODE.to_owned()),
                    "a process of an agent session may stop its turn but not resume the queue",
                )),
                _ => Ok(()),
            },
            _ => Err(forbidden_for_other_session(call.method())),
        },
    }
}

/// The session a call of an [`Access::OwnSession`] method acts on or reads; `None` for every
/// other method, and for a call that names no session (all of them).
pub fn target_session(call: &Call) -> Option<&SessionId> {
    match call {
        Call::SessionsGet(params)
        | Call::SessionsSleep(params)
        | Call::SessionsKill(params)
        | Call::SessionsRuntime(params) => Some(&params.id),
        Call::DesktopRequestAccess(params) => Some(&params.session_id),
        Call::DesktopCheck(params) => Some(&params.session_id),
        Call::DesktopSnapshot(params) => Some(&params.session_id),
        Call::DesktopApps(params) => Some(&params.session_id),
        Call::SessionsInterrupt(params) => Some(&params.id),
        Call::QueueList(params) => Some(&params.session_id),
        Call::EventsSubscribe(params) => params.session_id.as_ref(),
        Call::EventsResume(params) => Some(&params.session_id),
        Call::SessionsTranscript(params) => Some(&params.id),
        Call::SessionsToolOutput(params) => Some(&params.id),
        Call::SessionsImage(params) => Some(&params.id),
        Call::RequestsList(params) => params.session_id.as_ref(),
        Call::GitStatus(params) | Call::GitBranches(params) => Some(&params.session_id),
        Call::CommandsList(params) => params.session_id.as_ref(),
        _ => None,
    }
}

/// Decides a call whose session only the engine can tell (`hook.check`, by its token): a
/// process of a known session may act only for that session, and an agent whose session is
/// not known for none. The owner passes.
///
/// # Errors
///
/// A [`FORBIDDEN_CODE`] error when an agent's process acts for a session not its own.
pub fn check_acting_for(
    role: &ClientRole,
    method: &str,
    session: &SessionId,
) -> Result<(), RpcError> {
    match role {
        ClientRole::Owner => Ok(()),
        ClientRole::Agent { session: Some(own) } if own == session => Ok(()),
        ClientRole::BrowserHost | ClientRole::Agent { .. } => {
            Err(forbidden_for_other_session(method))
        }
    }
}

/// The error for a method the caller's role may not call.
pub fn forbidden(method: &str) -> RpcError {
    RpcError::new(
        ErrorCode::Other(FORBIDDEN_CODE.to_owned()),
        format!(
            "`{method}` is for the owner only: a process started by an agent session cannot call it"
        ),
    )
}

/// The error for a call an agent's process made for a session other than its own.
pub fn forbidden_for_other_session(method: &str) -> RpcError {
    RpcError::new(
        ErrorCode::Other(FORBIDDEN_CODE.to_owned()),
        format!("a process of an agent session may call `{method}` only for its own session"),
    )
}

/// Connection metadata derived before reading the handshake. A resolver which
/// supplies only a role contributes no positive desktop identity.
#[cfg(windows)]
#[derive(Debug)]
pub struct ResolvedPeer {
    pub(crate) role: ClientRole,
    pub(crate) session_peer: Option<std::sync::Arc<navak_win::pipe_peer::PeerProcess>>,
    pub(crate) desktop_window: Option<std::sync::Arc<navak_win::pipe_peer::PeerProcess>>,
}

#[cfg(windows)]
impl From<ClientRole> for ResolvedPeer {
    fn from(role: ClientRole) -> Self {
        Self {
            role,
            desktop_window: None,
            session_peer: None,
        }
    }
}

/// Decides the role of a client from the server end of its connection.
#[cfg(windows)]
pub trait RoleResolver: Send + Sync + 'static {
    /// The role of the client behind `pipe`, connected at `connected_at`. Must not fail: a
    /// client that cannot be checked gets [`ClientRole::unchecked`].
    fn role(&self, pipe: &NamedPipeServer, connected_at: SystemTime) -> ClientRole;

    /// Resolves the connection once. Custom role-only resolvers cannot make
    /// their owner connections eligible for desktop-only operations.
    fn resolve(&self, pipe: &NamedPipeServer, connected_at: SystemTime) -> ResolvedPeer {
        self.role(pipe, connected_at).into()
    }
}

/// Places clients by the jobs of agent processes ([`agent_jobs`]) and the folders trusted to
/// hold the person's programs.
#[cfg(windows)]
#[derive(Debug, Clone)]
pub struct JobRoles {
    jobs: &'static AgentJobs,
    install: InstallDirs,
}

#[cfg(windows)]
impl JobRoles {
    /// Trusts the programs in `install` (and below it) outside every agent job of this
    /// process. An empty `install` (its folders could not be resolved) trusts nothing, so every
    /// client is an agent; that is logged as a warning, once.
    pub fn new(install: InstallDirs) -> Self {
        if install.is_empty() {
            // No path in the text: it may name the user's folders.
            tracing::warn!(
                "the engine's own folder could not be resolved; no client will be the owner"
            );
        }
        Self {
            jobs: agent_jobs(),
            install,
        }
    }

    /// Trusts the folder of this process's own program: where the engine is installed, next
    /// to the window and the console client.
    pub fn of_install() -> Self {
        Self::new(InstallDirs::of_current_exe())
    }
}

#[cfg(windows)]
impl RoleResolver for JobRoles {
    fn role(&self, pipe: &NamedPipeServer, connected_at: SystemTime) -> ClientRole {
        self.resolve(pipe, connected_at).role
    }

    fn resolve(&self, pipe: &NamedPipeServer, connected_at: SystemTime) -> ResolvedPeer {
        let (class, desktop_window) = self.jobs.identify_client(pipe, connected_at, &self.install);
        let role = match class {
            PeerClass::Outside => {
                match navak_win::pipe_peer::PeerProcess::of_pipe_client(pipe)
                    .and_then(|p| p.image_path())
                {
                    Ok(image)
                        if self
                            .install
                            .direct_program(&image, "navak-browser-host.exe") =>
                    {
                        ClientRole::BrowserHost
                    }
                    Ok(_) => ClientRole::Owner,
                    Err(_) => ClientRole::unchecked(),
                }
            }
            PeerClass::Inside(session) => ClientRole::Agent {
                session: session.map(SessionId),
            },
            PeerClass::Unknown(why) => {
                tracing::debug!(?why, "pipe client is not the owner's program");
                ClientRole::unchecked()
            }
        };
        ResolvedPeer {
            session_peer: None,
            desktop_window: desktop_window
                .filter(|_| role.is_owner())
                .map(std::sync::Arc::new),
            role,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::protocol::reply::Response;

    fn agent_of(session: &str) -> ClientRole {
        ClientRole::Agent {
            session: Some(SessionId(session.to_owned())),
        }
    }

    fn call(method: &str, params: serde_json::Value) -> Call {
        Call::from_parts(method, Some(params)).unwrap()
    }

    /// Parameters every method that names a session reads as naming `session`.
    fn naming(method: &str, session: &str) -> serde_json::Value {
        if method == "desktop.request_access" {
            return serde_json::json!({"session_id":session,"process_id":12,"level":"view"});
        }
        if method == "desktop.check" {
            return serde_json::json!({ "session_id": session, "target": "fixture", "action": "snapshot" });
        }
        if method == "desktop.apps" {
            return serde_json::json!({"session_id":session});
        }
        if method == "desktop.snapshot" {
            return serde_json::json!({"session_id":session,"target":"fixture"});
        }
        serde_json::json!({
            "id": session,
            "session_id": session,
            "tool_use_id": "toolu_1",
            "image_id": "img_1",
        })
    }

    #[test]
    fn installed_native_host_can_only_handshake_and_exchange_native_state() {
        for method in Call::METHODS {
            assert_eq!(
                check_method(&ClientRole::BrowserHost, method).is_ok(),
                matches!(
                    *method,
                    "hello" | "browser.host_state" | "browser.host_sync"
                ),
                "{method}"
            );
        }
        for role in [
            ClientRole::Owner,
            ClientRole::unchecked(),
            agent_of("session"),
        ] {
            assert!(check_method(&role, "browser.host_state").is_err());
        }
        assert!(check_method(&ClientRole::unchecked(), "browser.stop").is_err());
    }

    #[test]
    fn every_method_of_the_protocol_should_have_a_row() {
        let rows: HashSet<&str> = METHOD_ACCESS.iter().map(|(name, _)| *name).collect();
        let missing: Vec<&str> = Call::METHODS
            .iter()
            .copied()
            .filter(|method| !rows.contains(method))
            .collect();

        assert!(
            missing.is_empty(),
            "methods without a row in METHOD_ACCESS (decide who may call them): {missing:?}"
        );
        assert_eq!(METHOD_ACCESS.len(), Call::METHODS.len());
    }

    #[test]
    fn every_row_should_name_a_method_of_the_protocol_once() {
        let mut seen = HashSet::new();
        for (name, _) in METHOD_ACCESS {
            assert!(
                Call::METHODS.contains(name),
                "row for unknown method {name}"
            );
            assert!(seen.insert(*name), "two rows for {name}");
        }
    }

    #[test]
    fn a_name_that_is_no_method_should_pass_to_the_unknown_method_answer() {
        assert_eq!(access("no.such_method"), Access::Owner);
        for role in [agent_of("s1"), ClientRole::unchecked(), ClientRole::Owner] {
            assert_eq!(check_method(&role, "no.such_method"), Ok(Gate::Open));
        }
    }

    #[test]
    fn the_owner_can_call_every_method_except_native_host_reports() {
        for method in Call::METHODS {
            if matches!(*method, "browser.host_state" | "browser.host_sync") {
                let stop = serde_json::json!({"stopped": true, "receipt": null});
                let params = if *method == "browser.host_sync" {
                    serde_json::json!({"stop": stop, "confirm": null})
                } else {
                    stop
                };
                let report = call(method, params);
                let error = check_method(&ClientRole::Owner, method).unwrap_err();
                assert_eq!(error.code, ErrorCode::Other(FORBIDDEN_CODE.to_owned()));
                assert!(error.message.contains("installed browser host"));
                assert_eq!(check_call(&ClientRole::Owner, &report), Err(error));
                continue;
            }
            assert_eq!(
                check_method(&ClientRole::Owner, method),
                Ok(Gate::Open),
                "{method}"
            );
            if let Ok(call) = Call::from_parts(method, Some(naming(method, "s2"))) {
                assert_eq!(check_call(&ClientRole::Owner, &call), Ok(()), "{method}");
            }
        }
    }

    #[test]
    fn preview_config_is_owner_only_even_for_the_agents_own_session() {
        let request = call("preview.config", serde_json::json!({"session_id":"s1"}));
        assert_eq!(check_call(&ClientRole::Owner, &request), Ok(()));
        for role in [agent_of("s1"), agent_of("s2"), ClientRole::unchecked()] {
            assert_eq!(
                check_call(&role, &request).unwrap_err().code,
                ErrorCode::Other(FORBIDDEN_CODE.to_owned())
            );
        }
    }

    #[test]
    fn preview_review_requires_the_owner_even_for_the_agents_own_session() {
        for request in [
            call(
                "preview.review",
                serde_json::json!({
                    "session_id":"s1","selection":"opaque","operation_id":"attempt"
                }),
            ),
            call(
                "preview.server",
                serde_json::json!({
                    "action":"start","session_id":"s1","selection":"opaque"
                }),
            ),
        ] {
            assert_eq!(check_call(&ClientRole::Owner, &request), Ok(()));
            for role in [agent_of("s1"), agent_of("s2"), ClientRole::unchecked()] {
                assert_eq!(
                    check_call(&role, &request).unwrap_err().code,
                    ErrorCode::Other(FORBIDDEN_CODE.to_owned())
                );
            }
        }
    }

    #[test]
    fn an_agent_should_be_refused_the_persons_decisions() {
        let decisions = [
            "outbox.decide",
            "outbox.edit",
            "outbox.retry",
            "requests.answer",
            "rules.save",
            "rules.delete",
            "sessions.configure",
            "sessions.create",
            "sessions.send",
            "sessions.send_picked",
            "mcp.secret.set",
            "mcp.connector.slack.configure",
            "mcp.connector.start",
            "mcp.connector.status",
            "mcp.connector.cancel",
            "mcp.reload",
            "mcp.config",
            "mcp.server.add",
            "mcp.server.update",
            "mcp.server.remove",
            "mcp.profile.set",
            "mcp.profile.remove",
            "mcp.session.profile",
            "mcp.sessions",
            "resources.kill",
            "replies.start",
            "replies.advance",
            "replies.get",
            "replies.list",
            "resources.subscribe",
            "resources.unsubscribe",
            "compat.status",
            "compat.check",
            "gh.pr_view",
            "gh.pr_create",
            "gh.push",
            "codex.config.write",
            "providers.set_key",
            "artifacts.library",
            "preview.config",
            "preview.review",
            "preview.server",
            "preview.view",
            "preview.navigate",
            "preview.tabs",
            "preview.pick",
            "preview.record",
            "voice.dictate",
            "artifacts.publication",
            "telegram.settings",
            "sync.theme",
            "sync.theme_peer",
            "plugins.manage",
            "devices.list",
            "devices.revoke",
            "pairing.offer",
            "pairing.list",
            "pairing.confirm",
            "pairing.refuse",
            "providers.save",
            "providers.set_default",
            "schedule.save",
            "schedule.run_now",
            "terminals.open",
            "terminals.input",
            "engine.shutdown",
            "engine.prepare_update",
        ];
        for role in [agent_of("s1"), ClientRole::unchecked()] {
            for method in decisions {
                let err = check_method(&role, method).unwrap_err();
                assert_eq!(
                    err.code,
                    ErrorCode::Other(FORBIDDEN_CODE.to_owned()),
                    "{method}"
                );
            }
        }
    }

    #[test]
    fn an_agent_should_be_refused_reads_beyond_its_own_session() {
        let beyond = [
            "sessions.list",
            "sessions.summaries",
            "summaries.subscribe",
            "projects.list",
            "git.diff",
            "search.query",
            "outbox.list",
            "outbox.get",
            "mcp.calls",
            "mcp.status",
            "schedule.list",
            "schedule.runs",
            "rules.list",
            "providers.list",
            "engine.subscribe",
            "resources.snapshot",
            "requests.input",
            "files.read",
            "terminals.list",
            "reviews.list",
        ];
        for role in [agent_of("s1"), ClientRole::unchecked()] {
            for method in beyond {
                assert!(check_method(&role, method).is_err(), "{method}");
            }
        }
    }

    /// Calls of every `skills.*` and `notes.*` method, the session-bound ones naming `s1`.
    fn skills_and_notes() -> Vec<Call> {
        vec![
            call("skills.list", serde_json::json!({"cwd": r"C:\work"})),
            call(
                "skills.set_state",
                serde_json::json!({"agent": "claude", "name": "pdf", "state": "on"}),
            ),
            call("skills.search", serde_json::json!({"query": "pdf"})),
            call("skills.preview", serde_json::json!({"repo": "owner/repo"})),
            call(
                "skills.install",
                serde_json::json!({
                    "preview_id": "p1",
                    "hash": "h1",
                    "agent": "claude",
                    "scope": "user",
                    "accept_risks": true,
                }),
            ),
            call("notes.list", serde_json::json!({})),
            call("notes.search", serde_json::json!({"query": "token"})),
            call("notes.read", serde_json::json!({"path": "inbox/a.md"})),
            call(
                "notes.capture",
                serde_json::json!({"text": "remember", "session_id": "s1"}),
            ),
        ]
    }

    #[test]
    fn skills_and_notes_should_be_the_owners_alone() {
        let calls = skills_and_notes();
        let methods: HashSet<&str> = calls.iter().map(Call::method).collect();
        let protocol: HashSet<&str> = Call::METHODS
            .iter()
            .copied()
            .filter(|method| method.starts_with("skills.") || method.starts_with("notes."))
            .collect();
        assert_eq!(
            methods, protocol,
            "every skills.* and notes.* method is checked"
        );

        for call in &calls {
            let method = call.method();
            assert_eq!(access(method), Access::Owner, "{method}");
            for role in [agent_of("s1"), ClientRole::unchecked()] {
                let err = check_call(&role, call).unwrap_err();
                assert_eq!(
                    err.code,
                    ErrorCode::Other(FORBIDDEN_CODE.to_owned()),
                    "{method}"
                );
            }
            assert_eq!(check_call(&ClientRole::Owner, call), Ok(()), "{method}");
        }
    }

    #[test]
    fn an_agent_should_reach_reference_data_whatever_its_session() {
        let open = [
            "hello",
            "engine.status",
            "agents.list",
            "models.list",
            "modes.list",
            "limits.get",
            "events.unsubscribe",
            "engine.unsubscribe",
        ];
        for role in [agent_of("s1"), ClientRole::unchecked()] {
            for method in open {
                assert_eq!(check_method(&role, method), Ok(Gate::Open), "{method}");
            }
        }
    }

    #[test]
    fn an_agent_should_read_and_stop_only_its_own_session() {
        let own_session: Vec<&str> = METHOD_ACCESS
            .iter()
            .filter(|(_, access)| *access == Access::OwnSession)
            .map(|(name, _)| *name)
            .collect();
        assert!(own_session.contains(&"sessions.transcript"));
        assert!(own_session.contains(&"events.subscribe"));
        for method in own_session {
            let own = call(method, naming(method, "s1"));
            let other = call(method, naming(method, "s2"));

            assert_eq!(check_call(&agent_of("s1"), &own), Ok(()), "{method}");
            assert!(check_call(&agent_of("s1"), &other).is_err(), "{method}");
            assert!(
                check_call(&ClientRole::unchecked(), &own).is_err(),
                "{method}"
            );
            assert_eq!(check_call(&ClientRole::Owner, &other), Ok(()), "{method}");
        }
    }

    #[test]
    fn a_subscription_to_every_session_should_be_the_owners() {
        let all = call("events.subscribe", serde_json::json!({}));
        let all_requests = call("requests.list", serde_json::json!({}));

        for every in [all, all_requests] {
            assert!(check_call(&agent_of("s1"), &every).is_err());
            assert_eq!(check_call(&ClientRole::Owner, &every), Ok(()));
        }
    }

    #[test]
    fn every_own_session_method_should_name_its_session() {
        for (method, access) in METHOD_ACCESS {
            let named = Call::from_parts(method, Some(naming(method, "s1")))
                .ok()
                .is_some_and(|call| target_session(&call).is_some());
            assert_eq!(named, *access == Access::OwnSession, "{method}");
        }
    }

    #[test]
    fn a_hook_should_be_answered_only_for_the_callers_own_session() {
        let own = SessionId("s1".to_owned());
        let other = SessionId("s2".to_owned());

        assert_eq!(
            check_acting_for(&agent_of("s1"), "hook.check", &own),
            Ok(())
        );
        assert!(check_acting_for(&agent_of("s1"), "hook.check", &other).is_err());
        assert!(check_acting_for(&ClientRole::unchecked(), "hook.check", &other).is_err());
        assert_eq!(
            check_acting_for(&ClientRole::Owner, "hook.check", &other),
            Ok(())
        );
    }

    #[test]
    fn an_agent_of_no_session_should_not_reach_the_hook() {
        assert!(check_method(&ClientRole::unchecked(), "hook.check").is_err());
        assert_eq!(check_method(&agent_of("s1"), "hook.check"), Ok(Gate::Open));
        assert_eq!(
            check_method(&ClientRole::Owner, "hook.check"),
            Ok(Gate::Open)
        );
    }

    #[test]
    fn commands_of_another_session_or_any_folder_should_be_the_owners() {
        let own = call("commands.list", serde_json::json!({"session_id": "s1"}));
        let other = call("commands.list", serde_json::json!({"session_id": "s2"}));
        let folder = call(
            "commands.list",
            serde_json::json!({"cwd": r"C:\any\folder"}),
        );

        assert_eq!(check_call(&agent_of("s1"), &own), Ok(()));
        assert!(check_call(&agent_of("s1"), &other).is_err());
        assert!(check_call(&agent_of("s1"), &folder).is_err());
        assert!(check_call(&ClientRole::unchecked(), &own).is_err());
        assert_eq!(check_call(&ClientRole::Owner, &folder), Ok(()));
    }

    #[test]
    fn an_agent_should_not_resume_the_queue_when_it_stops_its_own_turn() {
        let resuming = call(
            "sessions.interrupt",
            serde_json::json!({"id": "s1", "resume_queue": true}),
        );
        let pausing = call("sessions.interrupt", serde_json::json!({"id": "s1"}));

        assert!(check_call(&agent_of("s1"), &resuming).is_err());
        assert_eq!(check_call(&agent_of("s1"), &pausing), Ok(()));
        assert_eq!(check_call(&ClientRole::Owner, &resuming), Ok(()));
    }

    /// Counts the warnings logged while it is the subscriber.
    #[cfg(windows)]
    struct Warnings(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    #[cfg(windows)]
    impl tracing::Subscriber for Warnings {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() == tracing::Level::WARN {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[cfg(windows)]
    fn warnings_while(make: impl FnOnce() -> JobRoles) -> usize {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let _roles =
            tracing::subscriber::with_default(Warnings(std::sync::Arc::clone(&count)), make);
        count.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(windows)]
    #[test]
    fn an_install_folder_that_cannot_be_resolved_should_be_warned_about_once() {
        let missing = std::env::temp_dir().join("navak-roles-test-no-such-folder");

        let unresolved = warnings_while(|| JobRoles::new(InstallDirs::new([missing])));
        let resolved = warnings_while(|| JobRoles::new(InstallDirs::of_current_exe()));

        assert_eq!((unresolved, resolved), (1, 0));
    }

    #[test]
    fn a_refused_call_should_carry_the_forbidden_code_on_the_wire() {
        let response = Response::error(7, forbidden("outbox.decide"));
        let wire = serde_json::to_value(&response).unwrap();

        assert_eq!(wire["error"]["code"], FORBIDDEN_CODE);
    }
}

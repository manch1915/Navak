//! A check every request of an agent passes before anyone sees it.
//!
//! The engine uses it to hold actions that leave the machine: a command the agent asks to
//! run that would push, publish, deploy or send goes to the owner's outbox instead, and
//! the agent is refused with a text that says so. The check comes before the request is
//! shown and before anything could answer it, so no "allow", "allow for the session" or
//! remembered rule offered with the request can let such a command through.
//!
//! A gate that does not answer in time counts as a refusal: a request it could not check
//! is never shown as if it had passed.

use std::ffi::OsString;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use navak_core::model::{AgentKind, Session, SessionId};
use serde_json::Value;

use crate::agent::BoxFuture;

/// A request of an agent, as the gate sees it.
#[derive(Clone)]
pub struct GateRequest {
    /// The session whose agent asks.
    pub session_id: SessionId,
    /// The agent.
    pub agent: AgentKind,
    /// The agent's own id of the request, unique within its process.
    pub agent_request_id: String,
    /// The tool, as the agent names it (`Bash`, `commandExecution`, ...).
    pub tool_name: String,
    /// The tool call the request is about, when the agent names one.
    pub tool_use_id: Option<String>,
    /// The tool's whole input.
    pub input: Arc<Value>,
    /// What the agent offers to remember with the answer (Claude Code's
    /// `permission_suggestions`), as it sent them.
    pub suggestions: Arc<Vec<Value>>,
    /// The input is the one a person wrote into the request in place of the agent's
    /// (an edited command), not the agent's own.
    pub edited: bool,
}

// The input may hold the command and anything in it: it stays out of logs.
impl std::fmt::Debug for GateRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GateRequest")
            .field("session_id", &self.session_id)
            .field("agent", &self.agent)
            .field("tool_name", &self.tool_name)
            .finish_non_exhaustive()
    }
}

/// What happens to a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateVerdict {
    /// Shown as it came.
    Show,
    /// Shown, but it can only be allowed once: no "allow for the session" and none of
    /// the agent's ways to remember the answer, so the same kind of call is asked again
    /// next time.
    AskEveryTime,
    /// Never shown: the agent is refused with this text, which it reads.
    Refuse(String),
    /// Never shown: allowed once at once, by a rule of the owner. Only a permission
    /// request that offers "allow once" is answered so; a question, a plan, or a request
    /// without that choice is shown as it came.
    Allow,
}

/// Decides what happens to each request of an agent; see the module's documentation.
pub trait RequestGate: Send + Sync {
    /// The verdict on `request`. Must not fail open: anything it cannot decide is a
    /// [`GateVerdict::Refuse`].
    fn check(&self, request: GateRequest) -> BoxFuture<'static, GateVerdict>;
}

/// Environment variables of an agent process that may carry a credential: shown only by
/// name.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretEnv(pub Vec<(OsString, OsString)>);

impl std::fmt::Debug for SecretEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(name, _)| name))
            .finish()
    }
}

/// Something that must live exactly as long as one agent process, such as a file the
/// process's hooks read: the session keeps it until the process is gone, then drops it.
#[derive(Clone)]
pub struct ProcessHold(Arc<dyn std::any::Any + Send + Sync>);

impl ProcessHold {
    /// Keeps `value` alive with the process; its `Drop` runs once the process is gone,
    /// or at once when the process never starts.
    pub fn new<T: Send + Sync + 'static>(value: T) -> Self {
        Self(Arc::new(value))
    }
}

impl std::fmt::Debug for ProcessHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProcessHold")
    }
}

impl PartialEq for ProcessHold {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ProcessHold {}

/// What a session's agent process starts with so that each command it runs is checked
/// before it runs, whatever its permission mode and its own rules say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandGuard {
    /// Environment of the agent process: what its hook needs to reach the engine.
    pub env: SecretEnv,
    /// Claude Code: the `--settings` value that holds the hook.
    pub claude_settings: Option<String>,
    /// Codex: `-c` values that hold the hook and its trust; they come after every other
    /// override.
    pub codex_config: Vec<String>,
    /// The process runs without the check: the owner's settings allow a mode that cannot
    /// be checked. Shown in the session's runtime.
    pub unguarded: bool,
    /// What the check needs while the process runs (a file its hook reads); dropped once
    /// the process is gone.
    pub hold: Option<ProcessHold>,
}

/// Gives every agent process its [`CommandGuard`], and refuses a mode that would run
/// commands nobody checks.
pub trait LaunchGuard: Send + Sync {
    /// What `session`'s next process starts with (its stored agent and permission mode
    /// decide), or why it may not start.
    fn guard(&self, session: &Session) -> BoxFuture<'static, Result<CommandGuard, String>>;

    /// Whether a session of `agent` may be set to permission mode `mode` (`None`: the
    /// agent's default); why not otherwise.
    fn check_mode(
        &self,
        agent: AgentKind,
        mode: Option<String>,
    ) -> BoxFuture<'static, Result<(), String>>;
}

/// What a plan was made from (the provider's description and key as they were read), for
/// the planner to compare with what is stored right before the process starts. Opaque to
/// the session; the planner puts in what it needs.
#[derive(Clone)]
pub struct PlanBasis {
    value: Arc<dyn std::any::Any + Send + Sync>,
    /// What the plan's process must keep for its whole life (see
    /// [`ProviderPlan::holding`]). Shared by every copy of the plan and taken out once,
    /// so a copy left behind somewhere cannot keep it past the process.
    process: Arc<Mutex<Option<ProcessHold>>>,
}

impl PlanBasis {
    /// A basis holding `value`.
    pub fn new<T: Send + Sync + 'static>(value: T) -> Self {
        Self {
            value: Arc::new(value),
            process: Arc::new(Mutex::new(None)),
        }
    }

    /// The value, when it is a `T`.
    pub fn get<T: 'static>(&self) -> Option<&T> {
        self.value.downcast_ref()
    }

    fn process_slot(&self) -> MutexGuard<'_, Option<ProcessHold>> {
        // A panic elsewhere while the slot was locked leaves a value that is still whole.
        self.process.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// How a session's next process runs on its custom provider: everything it needs, the
/// key included, already checked. Built anew for every process, so a changed key or
/// address reaches the next process and never a live one. `Debug` shows the kind only.
#[derive(Clone)]
pub enum ProviderPlan {
    /// Claude Code on an Anthropic Messages API: its environment, pinned settings and
    /// model, for the `claude` executable whose version was checked; and what the plan
    /// was made from.
    Claude(
        Arc<navak_agents::claude::provider_env::ProviderLaunch>,
        PlanBasis,
    ),
    /// Codex on a Responses API through the session's local relay.
    Codex(
        Arc<navak_agents::codex::provider::ProviderLaunch>,
        PlanBasis,
    ),
}

impl ProviderPlan {
    /// The same plan, with `hold` kept for the whole life of the process it starts: the
    /// session takes it as soon as the plan is made, keeps it while the process runs
    /// (across a graceful stop and a kill), and drops it once the process is gone, or at
    /// once when the process never starts. Unlike the hold of
    /// [`ProviderPlanner::confirm`], which is let go as soon as the process counts as
    /// live, this one is what the process needs to keep working, such as its access to
    /// the provider. A plan that never reaches a session drops it with its last copy.
    #[must_use]
    pub fn holding(self, hold: ProcessHold) -> Self {
        *self.basis().process_slot() = Some(hold);
        self
    }

    /// Takes the hold given by [`holding`](Self::holding) out of the plan; `None` once
    /// taken, from this copy or any other.
    pub(crate) fn take_hold(&self) -> Option<ProcessHold> {
        self.basis().process_slot().take()
    }

    /// What the planner checked when it prepared this process launch.
    pub fn basis(&self) -> &PlanBasis {
        match self {
            Self::Claude(_, basis) | Self::Codex(_, basis) => basis,
        }
    }
}

impl std::fmt::Debug for ProviderPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Claude(..) => f.write_str("ProviderPlan::Claude"),
            Self::Codex(..) => f.write_str("ProviderPlan::Codex"),
        }
    }
}

impl PartialEq for ProviderPlan {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Claude(a, _), Self::Claude(b, _)) => Arc::ptr_eq(a, b),
            (Self::Codex(a, _), Self::Codex(b, _)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for ProviderPlan {}

/// Builds the [`ProviderPlan`] of a session on a custom provider. A session whose
/// provider is custom never starts without one: with no planner set, or when the plan
/// fails, the wake fails with the planner's words and nothing falls back to the agent's
/// own sign-in.
pub trait ProviderPlanner: Send + Sync {
    /// The plan for `session`'s next process, or why it may not start. Called only for a
    /// session whose provider is custom ([`navak_core::provider::ProviderId::is_custom`]).
    fn plan(&self, session: &Session) -> BoxFuture<'static, Result<ProviderPlan, String>>;

    /// Right before the process starts: whether `plan` still holds (the provider is still
    /// stored as it was read, its key still there), or why the process may not start.
    /// The hold it returns keeps the provider from being changed or deleted until the
    /// session drops it, which it does once the process is started and counted as live,
    /// or the start failed.
    fn confirm(
        &self,
        session: &Session,
        plan: &ProviderPlan,
    ) -> BoxFuture<'static, Result<ProcessHold, String>>;
}

/// What the agent reads when the gate did not answer in time.
pub(crate) const GATE_TIMED_OUT: &str = "Navak could not check this request in time, so it was not shown and nothing ran. Do not try to do the same another way; tell the user.";

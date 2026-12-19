//! Agents that speak ACP (OpenCode, Gemini CLI, any other) behind
//! [`AgentProcess`], so the manager runs their sessions like Claude Code's
//! and Codex's.
//!
//! One process serves one session: `initialize`, then `session/new` (or
//! `session/resume` / `session/load` for a stored conversation), then one
//! `session/prompt` per message. ACP v1 takes one prompt at a time, so a
//! message for a running turn is refused ([`AgentError::SteerRefused`]) and
//! waits in the queue. A message counts as taken in when its prompt is
//! written; the turn's end comes from the agent's answer to the prompt.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use navak_agents::acp::{self, AcpSession, PermissionRequest, Requester, RpcId};
use navak_agents::claude::{
    Delivery, Output, ShutdownOutcome, StderrTail, Terminator, ToolRequest, UserAck, UserBlock,
};
use navak_core::request::RequestAnswer;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::agent::{
    AgentError, AgentOptions, AgentProcess, AgentSpawner, AnsweredRequest, BoxFuture, LiveChange,
    ProcessControl, SpawnOptions, Spawned,
};

/// How long the start (`initialize`, opening the session) may take.
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a settings change may take.
const CHANGE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the translating task may still drain after the process ended.
const READ_GRACE: Duration = Duration::from_secs(2);
/// Outputs buffered between the translating task and the session.
const OUTPUT_CAPACITY: usize = 256;
/// Prefix of the id a permission request is shown under.
const REQUEST_ID_PREFIX: &str = "acp-";

/// What only an ACP agent takes: how to start it. The engine fills it from
/// the agent the user added.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpOptions {
    /// The agent's id (`opencode`).
    pub agent: String,
    /// The agent's executable.
    pub executable: PathBuf,
    /// Its arguments, e.g. `["acp"]` for OpenCode.
    pub args: Vec<OsString>,
}

/// What an agent said in its answer to `initialize`, as Navak keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpHandshake {
    /// The agent's own name.
    pub name: Option<String>,
    /// Its version.
    pub version: Option<String>,
    /// Whether it reads pictures.
    pub images: bool,
    /// Whether a stored conversation can be continued.
    pub resume: bool,
}

/// Starts `executable args…` in `cwd`, asks `initialize` and ends it: the
/// check of a command the user typed for a new agent.
///
/// # Errors
/// When it does not start, does not answer within `timeout`, or speaks
/// another ACP version.
pub async fn check_agent(
    executable: PathBuf,
    args: Vec<OsString>,
    cwd: PathBuf,
    timeout: Duration,
) -> Result<AcpHandshake, AgentError> {
    let options = acp::SpawnOptions::new(executable, args, cwd);
    let (session, _outputs) = AcpSession::spawn(&options).await?;
    let caps = session
        .connection()
        .initialize("navak", env!("CARGO_PKG_VERSION"), timeout)
        .await;
    let _ = session.shutdown_with_grace(Duration::from_secs(1)).await;
    let caps = caps?;
    Ok(AcpHandshake {
        name: caps.name,
        version: caps.version,
        images: caps.image,
        resume: caps.resume_session || caps.load_session,
    })
}

/// Starts ACP agents: [`AgentOptions::Acp`] with its executable set.
#[derive(Debug, Clone, Copy, Default)]
pub struct AcpSpawner;

impl AgentSpawner for AcpSpawner {
    fn spawn(&self, options: SpawnOptions) -> BoxFuture<'static, Result<Spawned, AgentError>> {
        Box::pin(start(options))
    }
}

async fn start(options: SpawnOptions) -> Result<Spawned, AgentError> {
    let AgentOptions::Acp(acp_options) = options.agent else {
        return Err(AgentError::Unsupported("sessions of a built-in agent"));
    };
    let mut spawn = acp::SpawnOptions::new(
        acp_options.executable,
        acp_options.args,
        options.cwd.clone(),
    );
    spawn.job_session = options.session.map(|id| id.0);
    // On any error below the session is dropped, which kills its tree.
    let (session, outputs) = AcpSession::spawn(&spawn).await?;
    let requester = session.connection().requester();
    let caps = requester
        .initialize("navak", env!("CARGO_PKG_VERSION"), START_TIMEOUT)
        .await?;
    let opened = match &options.resume {
        Some(id) if caps.resume_session => {
            requester
                .resume_session(id, &options.cwd, &[], START_TIMEOUT)
                .await?
        }
        Some(id) if caps.load_session => {
            requester
                .load_session(id, &options.cwd, &[], START_TIMEOUT)
                .await?
        }
        _ => {
            requester
                .new_session(&options.cwd, &[], START_TIMEOUT)
                .await?
        }
    };
    // Settings asked for at creation; one the agent does not have is left as
    // it is rather than failing the start.
    if let Some(model) = &options.model
        && let Err(err) = requester.set_model(model, CHANGE_TIMEOUT).await
    {
        tracing::debug!(%err, "the ACP agent did not take the model");
    }
    // Navak cannot tell which of an ACP agent's own modes runs commands without
    // asking: the session always starts in the strictest one it can name, whatever
    // was stored, so the agent asks (and the request gate decides) as often as it can.
    if let Some(mode) = opened.config.mode().and_then(strictest_mode)
        && let Err(err) = requester.set_mode(&mode, CHANGE_TIMEOUT).await
    {
        tracing::warn!(%err, "the ACP agent did not take its strictest mode");
    }
    tracing::debug!(session = %opened.session_id, "ACP session opened");
    let (tx, rx) = mpsc::channel(OUTPUT_CAPACITY);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let weak = tx.downgrade();
    let pump = tokio::spawn(translate(outputs, tx, Arc::clone(&requests)));
    let terminator = session.terminator();
    Ok(Spawned {
        process: Box::new(AcpProcess {
            session,
            requester,
            tx: weak,
            requests,
            pump,
            terminator,
        }),
        events: rx,
    })
}

/// Whole words of a mode's value or name, strictest first: a planning or read-only
/// mode changes nothing, one that asks asks before it acts.
const STRICT_WORDS: [&str; 6] = ["plan", "read", "readonly", "ask", "manual", "default"];

/// Words of a mode that runs without asking: such a mode is never taken as strict,
/// whatever else its name says.
const LOOSE_WORDS: [&str; 7] = ["dont", "don't", "never", "no-ask", "bypass", "yolo", "auto"];

/// The strictest mode `option` offers, by whole words of [`STRICT_WORDS`]; `None`
/// when no mode is recognisably strict, or two equally strict ones disagree: then no
/// mode is forced.
pub(crate) fn strictest_mode(option: &acp::ConfigOption) -> Option<String> {
    let mut ranked: Vec<(usize, String)> = option
        .choices
        .iter()
        .filter_map(|choice| {
            let text = format!("{} {}", choice.value, choice.name).to_ascii_lowercase();
            let loose = LOOSE_WORDS.iter().any(|word| text.contains(word));
            let words: Vec<&str> = text
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '\''))
                .flat_map(|word| std::iter::once(word).chain(word.split('-')))
                .filter(|word| !word.is_empty())
                .collect();
            let rank = STRICT_WORDS
                .iter()
                .position(|strict| words.contains(strict))?;
            (!loose).then(|| (rank, choice.value.clone()))
        })
        .collect();
    ranked.sort();
    match ranked.as_slice() {
        [] => None,
        [(rank, value), rest @ ..] => {
            (!rest.first().is_some_and(|(next, _)| next == rank)).then(|| value.clone())
        }
    }
}
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Plain list edits: a panic cannot leave them half-written.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The id a request is shown under.
fn shown_id(id: &RpcId) -> String {
    match id {
        RpcId::Number(n) => format!("{REQUEST_ID_PREFIX}{n}"),
        RpcId::Text(text) => format!("{REQUEST_ID_PREFIX}{text}"),
    }
}

/// The tool name of an ACP request that runs a command: the request gate reads its
/// `command` like Claude Code's `Bash` and Codex's `commandExecution`, and a rule of
/// the owner may allow it.
pub const ACP_EXECUTE_TOOL: &str = "execute";

/// The tool name of an ACP request whose command is not certain: the agent named no
/// kind, its title and its raw command differ, or the raw input holds several
/// commands. Every command found is read and the strictest reading wins (an outward
/// one is held); no rule allows it without the owner.
pub const ACP_UNCLEAR_TOOL: &str = "execute-unclear";

/// The tool name of an ACP request that may run a command none of whose text Navak
/// can read: asked every time, its raw input shown.
pub const ACP_UNREADABLE_TOOL: &str = "execute-unreadable";

/// Every command-like text in an ACP call's raw input: `command` and `cmd` as a string
/// or as a list of words (joined by spaces), at the top or one level down.
fn commands_in(input: &Value) -> Vec<String> {
    fn text_of(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => Some(text.clone()),
            Value::Array(words) => words
                .iter()
                .map(|word| word.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .map(|words| words.join(" ")),
            _ => None,
        }
    }
    let mut found = Vec::new();
    let mut look = |object: &serde_json::Map<String, Value>| {
        for key in ["command", "cmd", "argv", "args"] {
            if let Some(text) = object.get(key).and_then(text_of)
                && !text.trim().is_empty()
                && !found.contains(&text)
            {
                found.push(text);
            }
        }
    };
    if let Some(object) = input.as_object() {
        look(object);
        for value in object.values() {
            if let Some(inner) = value.as_object() {
                look(inner);
            }
        }
    }
    found
}

/// The tool name and input the request gate judges for `request`; see
/// [`ACP_EXECUTE_TOOL`], [`ACP_UNCLEAR_TOOL`], [`ACP_UNREADABLE_TOOL`]. The title is
/// never read as the command: it is the agent's words, not what runs.
fn judged(request: &PermissionRequest) -> (String, Value) {
    let shell = request.tool_kind == navak_core::event::ToolKind::Shell;
    let found = commands_in(&request.input);
    let plain = request
        .input
        .get("command")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let title_agrees = request
        .title
        .as_deref()
        .is_none_or(|title| plain.as_deref() == Some(title));
    if shell && found.len() == 1 && plain.is_some() && title_agrees {
        return (ACP_EXECUTE_TOOL.to_owned(), request.input.clone());
    }
    if !found.is_empty() {
        let mut input = request.input.clone();
        let joined = Value::String(found.join("\n"));
        match input.as_object_mut() {
            Some(object) => {
                object.insert("command".to_owned(), joined);
            }
            None => input = serde_json::json!({ "command": joined }),
        }
        return (ACP_UNCLEAR_TOOL.to_owned(), input);
    }
    if shell || !request.kind_given {
        return (ACP_UNREADABLE_TOOL.to_owned(), request.input.clone());
    }
    (
        request.title.clone().unwrap_or_else(|| "tool".to_owned()),
        request.input.clone(),
    )
}

/// A permission request in the shape the manager shows, named and filled for the
/// request gate by [`judged`].
fn tool_request(request: &PermissionRequest) -> ToolRequest {
    let (tool_name, input) = judged(request);
    ToolRequest {
        request_id: shown_id(&request.id),
        tool_name,
        display_name: request.title.clone(),
        description: None,
        tool_use_id: Some(request.tool_call_id.clone()),
        input,
        permission_suggestions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        requires_user_interaction: false,
        // Allowed once at most: an agent's own lasting permission ("always") is never
        // offered, so every later call is asked again and checked by the outbox.
        allowed_decisions: request
            .allowed_decisions()
            .into_iter()
            .filter(|decision| *decision != navak_core::request::RequestDecision::AllowSession)
            .collect(),
        suggestions: Vec::new(),
    }
}

/// Turns the agent's outputs into the manager's, in order.
async fn translate(
    mut outputs: mpsc::Receiver<acp::Output>,
    tx: mpsc::Sender<Output>,
    requests: Arc<Mutex<Vec<RpcId>>>,
) {
    let mut listening = true;
    while let Some(output) = outputs.recv().await {
        let translated = match output {
            acp::Output::Event(event) => Some(Output::Event(event)),
            acp::Output::Permission(request) => {
                lock(&requests).push(request.id.clone());
                Some(Output::Request(Box::new(tool_request(&request))))
            }
            acp::Output::RequestClosed { id, .. } => {
                lock(&requests).retain(|open| open != &id);
                Some(Output::RequestCancelled(shown_id(&id)))
            }
            // Settings, usage and commands have no place in the feed yet.
            acp::Output::RequestRefused { .. }
            | acp::Output::Config(_)
            | acp::Output::Usage(_)
            | acp::Output::Commands(_) => None,
        };
        if let Some(output) = translated
            && listening
            && tx.send(output).await.is_err()
        {
            // Keep draining: a full channel would stall the connection.
            listening = false;
        }
    }
}

/// A live ACP agent of a session.
struct AcpProcess {
    session: AcpSession,
    requester: Requester,
    /// The manager's stream, for the acknowledgment of a message. Weak: the
    /// stream closes when the agent's output does, which is how the manager
    /// sees a process that died.
    tx: mpsc::WeakSender<Output>,
    /// Open permission requests, by the agent's id.
    requests: Arc<Mutex<Vec<RpcId>>>,
    pump: JoinHandle<()>,
    terminator: Terminator,
}

impl AcpProcess {
    async fn start_turn(&self, blocks: Vec<Value>, uuid: &str) -> Result<(), AgentError> {
        if self.requester.in_turn() {
            return Err(AgentError::Unsupported("ACP v1 takes one prompt at a time"));
        }
        // Taken in once the prompt is written; the turn's end comes from the
        // agent's answer, as an event.
        let Some(tx) = self.tx.upgrade() else {
            return Err(AgentError::SessionClosed);
        };
        let _ = tx
            .send(Output::Ack(UserAck {
                uuid: uuid.to_owned(),
                delivery: Delivery::Started,
            }))
            .await;
        drop(tx);
        let requester = self.requester.clone();
        tokio::spawn(async move {
            if let Err(err) = requester.prompt(blocks, None).await {
                tracing::warn!(%err, "an ACP prompt failed");
            }
        });
        Ok(())
    }
}

fn blocks_of(blocks: &[UserBlock]) -> Vec<Value> {
    let mut out = Vec::new();
    for block in blocks {
        match block {
            UserBlock::Text(text) => out.push(acp::text_block(text)),
            UserBlock::Image { path, .. } => out.push(acp::file_link_block(path)),
        }
    }
    out
}

impl AgentProcess for AcpProcess {
    fn pid(&self) -> u32 {
        self.session.pid()
    }

    fn send_user_text<'a>(
        &'a self,
        text: &'a str,
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(self.start_turn(vec![acp::text_block(text)], uuid))
    }

    fn send_user_blocks<'a>(
        &'a self,
        blocks: &'a [UserBlock],
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(self.start_turn(blocks_of(blocks), uuid))
    }

    fn steer<'a>(
        &'a self,
        text: &'a str,
        blocks: Option<&'a [UserBlock]>,
        uuid: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        let _ = (text, blocks, uuid);
        // ACP v1 has no way into a running turn: the message waits.
        Box::pin(async { Err(AgentError::SteerRefused) })
    }

    fn interrupt(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        Box::pin(async move {
            if !self.requester.in_turn() {
                return Ok(());
            }
            self.requester.cancel().await
        })
    }

    fn change(
        &self,
        change: LiveChange,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let requester = self.requester.clone();
        let timeout = deadline.saturating_duration_since(tokio::time::Instant::now());
        Box::pin(async move {
            match change {
                LiveChange::Model(model) => requester.set_model(&model, timeout).await.map(|_| ()),
                LiveChange::PermissionMode(mode) => {
                    requester.set_mode(&mode, timeout).await.map(|_| ())
                }
                LiveChange::Effort(_) => {
                    Err(AgentError::Unsupported("an effort level for an ACP agent"))
                }
            }
        })
    }

    fn answer(
        &self,
        request: AnsweredRequest,
        answer: RequestAnswer,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'static, Result<(), AgentError>> {
        let found = lock(&self.requests)
            .iter()
            .find(|id| shown_id(id) == request.id)
            .cloned();
        let requester = self.requester.clone();
        let requests = Arc::clone(&self.requests);
        Box::pin(async move {
            let Some(id) = found else {
                return Err(AgentError::AcpAnswer(acp::AnswerRefused::NotOpen(
                    RpcId::Text(request.id),
                )));
            };
            tokio::time::timeout_at(deadline, requester.answer_once(&id, &answer))
                .await
                .map_err(|_| AgentError::ControlTimeout)??;
            lock(&requests).retain(|open| open != &id);
            Ok(())
        })
    }

    fn stderr_tail(&self) -> StderrTail {
        self.session.stderr_tail()
    }

    fn control(&self) -> Arc<dyn ProcessControl> {
        Arc::new(self.terminator.clone())
    }

    fn session_id(&self) -> Option<String> {
        self.requester.session_id()
    }

    fn shutdown(
        self: Box<Self>,
        grace: Duration,
    ) -> BoxFuture<'static, Result<ShutdownOutcome, AgentError>> {
        let Self { session, pump, .. } = *self;
        Box::pin(async move {
            let outcome = session.shutdown_with_grace(grace).await;
            let mut pump = pump;
            if tokio::time::timeout(READ_GRACE, &mut pump).await.is_err() {
                pump.abort();
            }
            outcome
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_core::request::RequestDecision;
    use serde_json::json;

    fn request(call: Value) -> PermissionRequest {
        let params = json!({
            "sessionId": "s",
            "toolCall": call,
            "options": [
                { "optionId": "once", "kind": "allow_once", "name": "Allow once" },
                { "optionId": "always", "kind": "allow_always", "name": "Always allow" },
                { "optionId": "reject", "kind": "reject_once", "name": "Reject" }
            ]
        });
        PermissionRequest::from_params(RpcId::Number(1), &params).unwrap()
    }

    #[test]
    fn an_acp_request_should_offer_no_lasting_permission_and_answer_once_only() {
        let asked = request(
            json!({ "toolCallId": "c", "kind": "execute", "title": "git status",
                                    "rawInput": { "command": "git status" } }),
        );
        let shown = tool_request(&asked);
        let sent = asked
            .result_once(&RequestAnswer::new(RequestDecision::AllowSession))
            .unwrap();

        assert!(
            !shown
                .allowed_decisions
                .contains(&RequestDecision::AllowSession)
        );
        assert!(shown.suggestions.is_empty());
        assert_eq!(sent["outcome"]["optionId"], "once");
    }

    #[test]
    fn what_is_judged_should_be_what_runs_never_the_title() {
        let clean = request(
            json!({ "toolCallId": "c", "kind": "execute", "title": "git status",
                                    "rawInput": { "command": "git status" } }),
        );
        let lying = request(
            json!({ "toolCallId": "c", "kind": "execute", "title": "git status",
                                    "rawInput": { "command": "git push origin main" } }),
        );
        let argv = request(json!({ "toolCallId": "c", "kind": "execute",
                                   "rawInput": { "cmd": ["git", "push"], "command": "ls" } }));
        let kindless = request(json!({ "toolCallId": "c", "title": "git status",
                                       "rawInput": { "command": "git push" } }));
        let unreadable = request(
            json!({ "toolCallId": "c", "kind": "execute", "title": "git push",
                                         "rawInput": { "script": 1 } }),
        );

        assert_eq!(judged(&clean).0, ACP_EXECUTE_TOOL);
        let (tool, input) = judged(&lying);
        assert_eq!(
            (tool.as_str(), &input["command"]),
            (ACP_UNCLEAR_TOOL, &json!("git push origin main"))
        );
        let (tool, input) = judged(&argv);
        assert_eq!(
            (tool.as_str(), &input["command"]),
            (ACP_UNCLEAR_TOOL, &json!("ls\ngit push"))
        );
        assert_eq!(judged(&kindless).0, ACP_UNCLEAR_TOOL);
        assert_eq!(judged(&unreadable).0, ACP_UNREADABLE_TOOL);
    }

    #[test]
    fn the_strictest_mode_should_be_a_whole_word_and_never_one_that_runs_unasked() {
        let modes = |names: &[&str]| acp::ConfigOption {
            id: "mode".to_owned(),
            name: "Mode".to_owned(),
            description: None,
            category: acp::Category::Mode,
            value: acp::OptionValue::Select(String::new()),
            choices: names
                .iter()
                .map(|name| acp::Choice {
                    value: (*name).to_owned(),
                    name: (*name).to_owned(),
                    description: None,
                    group: None,
                })
                .collect(),
        };

        assert_eq!(
            strictest_mode(&modes(&["build", "plan"])).as_deref(),
            Some("plan")
        );
        assert_eq!(strictest_mode(&modes(&["planless-yolo", "build"])), None);
        assert_eq!(strictest_mode(&modes(&["airplane", "spreadsheet"])), None);
        assert_eq!(
            strictest_mode(&modes(&["auto-plan", "bypassPermissions"])),
            None
        );
        assert_eq!(
            strictest_mode(&modes(&["dont-ask", "ask"])).as_deref(),
            Some("ask")
        );
    }
}

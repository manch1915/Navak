//! Agents the user added: any program that speaks ACP over stdio
//! (`opencode acp`, `gemini --acp`). Each is kept with the command that
//! starts it and what it said in its answer to `initialize`, in
//! `acp-agents.json` in the engine's data folder. A session of such an agent
//! is stored under the agent's id ([`AgentKind::Other`]); the spawner finds
//! the command here when the session wakes.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use navak_core::model::{AgentCapabilities, AgentKind};
use navak_ipc::{AcpChecked, AgentInfo, RpcError};
use serde::{Deserialize, Serialize};

/// How long the check of a command may take.
pub(crate) const CHECK_TIMEOUT: Duration = Duration::from_secs(60);

/// Longest command line kept, in bytes.
const MAX_COMMAND_BYTES: usize = 4096;
/// Longest name kept, in bytes.
const MAX_NAME_BYTES: usize = 128;
/// Most agents kept.
const MAX_AGENTS: usize = 64;

/// One agent the user added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AcpAgent {
    /// Its id.
    pub id: String,
    /// The name to show.
    pub name: String,
    /// The command line as typed.
    pub command: String,
    /// Its version, from `initialize`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether it reads pictures.
    #[serde(default)]
    pub images: bool,
    /// Whether it continues a stored conversation.
    #[serde(default)]
    pub resume: bool,
    /// The owner allowed it to run where the outbox cannot check every command.
    /// Without it (an entry written by hand, or before this flag) it never starts.
    #[serde(default)]
    pub allow_unguarded: bool,
}

impl AcpAgent {
    /// The agent as `agents.list` shows it.
    pub(crate) fn info(&self) -> Option<AgentInfo> {
        let agent = AgentKind::parse(&self.id).ok()?;
        let found = split_command(&self.command)
            .ok()
            .and_then(|(program, _)| resolve_program(&program))
            .is_some();
        Some(AgentInfo {
            agent,
            capabilities: AgentCapabilities {
                images: self.images,
                ..AgentCapabilities::default()
            },
            cli_found: Some(found),
            cli_problem: (!found).then_some(navak_ipc::CliProblem::NotFound),
            name: Some(self.name.clone()),
            command: Some(self.command.clone()),
            unguarded: Some(self.allow_unguarded),
        })
    }
}

/// The agents the user added, and the file that keeps them.
#[derive(Debug)]
pub(crate) struct AcpAgents {
    file: Option<PathBuf>,
    agents: Mutex<Vec<AcpAgent>>,
}

impl Default for AcpAgents {
    fn default() -> Self {
        Self {
            file: None,
            agents: Mutex::new(Vec::new()),
        }
    }
}

impl AcpAgents {
    /// Reads `acp-agents.json` in `data_dir`; a missing or unreadable file is
    /// no agents.
    pub(crate) fn load(data_dir: &Path) -> Self {
        let file = data_dir.join("acp-agents.json");
        let agents: Vec<AcpAgent> = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            file: Some(file),
            agents: Mutex::new(agents),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<AcpAgent>> {
        // Plain list edits: a panic cannot leave them half-written.
        self.agents.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every agent, in the order added.
    pub(crate) fn list(&self) -> Vec<AcpAgent> {
        self.lock().clone()
    }

    /// How to start agent `id`: the program, found now, and its arguments. `None` also
    /// for an agent kept without the owner's word to run unguarded.
    pub(crate) fn launch(&self, id: &str) -> Option<(PathBuf, Vec<OsString>)> {
        let command = self
            .lock()
            .iter()
            .find(|agent| agent.id == id && agent.allow_unguarded)?
            .command
            .clone();
        let (program, args) = split_command(&command).ok()?;
        let program = resolve_program(&program)?;
        Some((program, args.into_iter().map(OsString::from).collect()))
    }

    /// Keeps `agent`, replacing one with the same id.
    pub(crate) fn add(&self, agent: AcpAgent) -> Result<(), RpcError> {
        let snapshot = {
            let mut agents = self.lock();
            agents.retain(|known| known.id != agent.id);
            if agents.len() >= MAX_AGENTS {
                return Err(RpcError::bad_request("too many agents are added already"));
            }
            agents.push(agent);
            agents.clone()
        };
        self.write(&snapshot)
    }

    /// Forgets agent `id`; whether it was kept. Its sessions stay and no longer start.
    pub(crate) fn remove(&self, id: &str) -> Result<bool, RpcError> {
        let snapshot = {
            let mut agents = self.lock();
            let before = agents.len();
            agents.retain(|known| known.id != id);
            if agents.len() == before {
                return Ok(false);
            }
            agents.clone()
        };
        self.write(&snapshot).map(|()| true)
    }

    fn write(&self, snapshot: &[AcpAgent]) -> Result<(), RpcError> {
        if let Some(file) = &self.file {
            let bytes = serde_json::to_vec_pretty(snapshot)
                .map_err(|err| RpcError::internal(err.to_string()))?;
            let temp = file.with_extension("json.tmp");
            std::fs::write(&temp, bytes)
                .and_then(|()| std::fs::rename(&temp, file))
                .map_err(|err| {
                    RpcError::internal(format!("could not write the agents' list: {}", err.kind()))
                })?;
        }
        Ok(())
    }
}

/// Splits a command line into the program and its arguments; double
/// quotes keep spaces.
pub(crate) fn split_command(command: &str) -> Result<(String, Vec<String>), RpcError> {
    if command.len() > MAX_COMMAND_BYTES {
        return Err(RpcError::bad_request("the command is too long"));
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in command.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return Err(RpcError::bad_request(
            "a quote of the command is not closed",
        ));
    }
    if started {
        words.push(word);
    }
    let mut words = words.into_iter();
    let program = words
        .next()
        .filter(|program| !program.is_empty())
        .ok_or_else(|| RpcError::bad_request("name the program that starts the agent"))?;
    Ok((program, words.collect()))
}

/// The program's file: a path as given, or found on `PATH` with the
/// extensions of `PATHEXT` (an npm shim is a `.cmd`).
pub(crate) fn resolve_program(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 || path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    let extensions: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
        .split(';')
        .filter(|ext| !ext.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let dirs = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&dirs) {
        if path.extension().is_some() {
            let candidate = dir.join(path);
            if candidate.is_file() {
                return Some(candidate);
            }
            continue;
        }
        for ext in &extensions {
            let candidate = dir.join(format!("{program}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// An agent id made from a name: lower-case letters, digits and `-`,
/// never a built-in agent's or a custom provider's.
pub(crate) fn id_from_name(name: &str) -> String {
    let mut id = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            id.push(c);
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    let mut id = id.trim_matches('-').to_owned();
    if !id.starts_with(|c: char| c.is_ascii_lowercase()) {
        id.insert_str(0, "agent-");
    }
    id.truncate(24);
    let mut id = id.trim_end_matches('-').to_owned();
    if id == "claude" || id == "codex" || id.starts_with("p-") {
        id.push_str("-acp");
    }
    id
}

/// Starts `command` as an ACP agent, reads its answer to `initialize` and
/// ends it.
pub(crate) async fn check(command: &str, cwd: PathBuf) -> Result<AcpChecked, RpcError> {
    let (program, args) = split_command(command)?;
    let executable = resolve_program(&program).ok_or_else(|| {
        RpcError::new(
            navak_ipc::ErrorCode::NotFound,
            format!("no program {program:?} on this machine"),
        )
    })?;
    let handshake = navak_sessions::check_acp_agent(
        executable.clone(),
        args.into_iter().map(OsString::from).collect(),
        cwd,
        CHECK_TIMEOUT,
    )
    .await
    .map_err(|err| {
        RpcError::new(
            navak_ipc::ErrorCode::Unavailable,
            format!("the program did not answer as an ACP agent: {err}"),
        )
    })?;
    let stem = executable
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let id = id_from_name(handshake.name.as_deref().unwrap_or(&stem));
    let id = AgentKind::parse(&id)
        .map_err(|err| RpcError::bad_request(format!("no id for this agent: {err}")))?;
    Ok(AcpChecked {
        name: handshake
            .name
            .map(|name| navak_core::event::clip(&name, MAX_NAME_BYTES)),
        version: handshake
            .version
            .map(|version| navak_core::event::clip(&version, MAX_NAME_BYTES)),
        images: handshake.images,
        resume: handshake.resume,
        id,
        // ACP v1 says nothing of whether an agent asks before it runs a command, and
        // offers no hook: every ACP agent may run commands the outbox never sees.
        runs_unasked: true,
    })
}

/// Refuses an agent that may run commands unchecked unless the owner said so.
pub(crate) fn check_guard(checked: &AcpChecked, allow_unguarded: bool) -> Result<(), RpcError> {
    if checked.runs_unasked && !allow_unguarded {
        return Err(RpcError::bad_request(UNGUARDED_REFUSED));
    }
    Ok(())
}

/// Why `agents.acp_add` refused an agent without `allow_unguarded`.
pub(crate) const UNGUARDED_REFUSED: &str = "this agent may run commands without asking, past the outbox: \
     only the commands it asks about are checked. Add it with allow_unguarded only if you accept that";

/// The agent kept from a check of `command`, named `name` or by itself.
pub(crate) fn agent_of(
    command: &str,
    name: Option<String>,
    checked: &AcpChecked,
    allow_unguarded: bool,
) -> AcpAgent {
    let name = name
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .or_else(|| checked.name.clone())
        .unwrap_or_else(|| checked.id.as_str().to_owned());
    AcpAgent {
        id: checked.id.as_str().to_owned(),
        name: navak_core::event::clip(&name, MAX_NAME_BYTES),
        command: command.trim().to_owned(),
        version: checked.version.clone(),
        images: checked.images,
        resume: checked.resume,
        allow_unguarded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_should_split_into_the_program_and_its_arguments_keeping_quoted_spaces() {
        let (program, args) = split_command(r#""C:\Program Files\x\a.exe" acp --port 1"#).unwrap();
        assert_eq!(program, r"C:\Program Files\x\a.exe");
        assert_eq!(args, ["acp", "--port", "1"]);
    }

    #[test]
    fn only_the_owner_should_read_an_added_agent_s_command() {
        let agent = AcpAgent {
            id: "opencode".to_owned(),
            name: "OpenCode".to_owned(),
            command: r#""C:\Users\me\bin\opencode.exe" acp --token-file x"#.to_owned(),
            version: None,
            images: false,
            resume: false,
            allow_unguarded: true,
        };
        let listed = || navak_ipc::Reply::Agents(vec![agent.info().unwrap()]);
        let command_of = |reply: navak_ipc::Reply| match reply {
            navak_ipc::Reply::Agents(agents) => agents[0].command.clone(),
            _ => panic!("not a list"),
        };

        assert_eq!(
            command_of(crate::handler::owners_agents(listed(), false)),
            None
        );
        assert_eq!(
            command_of(crate::handler::owners_agents(listed(), true)),
            Some(agent.command.clone())
        );
    }

    #[test]
    fn a_removed_agent_should_be_gone_from_the_file_and_never_start() {
        let dir = tempfile::tempdir().unwrap();
        let agents = AcpAgents::load(dir.path());
        let agent = AcpAgent {
            id: "opencode".to_owned(),
            name: "OpenCode".to_owned(),
            command: "opencode acp".to_owned(),
            version: None,
            images: false,
            resume: false,
            allow_unguarded: true,
        };
        agents.add(agent.clone()).unwrap();
        assert_eq!(agent.info().unwrap().unguarded, Some(true));

        assert!(agents.remove("opencode").unwrap());
        assert!(!agents.remove("opencode").unwrap());

        assert!(AcpAgents::load(dir.path()).list().is_empty());
        assert!(agents.launch("opencode").is_none());
    }

    #[test]
    fn an_id_from_a_name_should_never_be_a_builtin_agent() {
        assert_eq!(id_from_name("OpenCode"), "opencode");
        assert_eq!(id_from_name("Gemini CLI"), "gemini-cli");
        assert_eq!(id_from_name("Claude"), "claude-acp");
        assert_eq!(id_from_name("42"), "agent-42");
    }
}

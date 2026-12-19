//! The slash commands and skills of sessions, for the composer's `/` menu.
//!
//! A live Claude Code process names them in `system/init`; the engine keeps
//! the last names of every session it ran in this engine run (a few kilobytes
//! each, dropped with the session) and fills in descriptions by reading the
//! CLI's command and skill directories. Without names from a process the
//! directories are all there is.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use navak_agents::claude::commands;
use navak_core::event::SessionInfo;
use navak_core::model::{
    AgentKind, CommandEntry, CommandKind, CommandSource, CommandsOrigin, SessionId,
};
use navak_ipc::{CommandList, CommandsQuery, RpcError};
use navak_sessions::SessionManager;

use crate::handler::sessions_error;

/// Names one process reported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Reported {
    slash_commands: Vec<String>,
    skills: Vec<String>,
    terminal: Vec<String>,
}

impl Reported {
    /// The names a process reported; `None` when it reported none of the
    /// lists (an older CLI), as opposed to reporting them empty.
    fn of(info: &SessionInfo) -> Option<Self> {
        if info.slash_commands.is_none()
            && info.skills.is_none()
            && info.terminal_slash_commands.is_none()
        {
            return None;
        }
        Some(Self {
            slash_commands: info.slash_commands.clone().unwrap_or_default(),
            skills: info.skills.clone().unwrap_or_default(),
            terminal: info.terminal_slash_commands.clone().unwrap_or_default(),
        })
    }
}

/// Command names of sessions, as their processes last reported them.
#[derive(Debug, Clone, Default)]
pub(crate) struct KnownCommands(Arc<Mutex<HashMap<SessionId, Reported>>>);

impl KnownCommands {
    /// Records what a process reported; `true` when it differs from what was
    /// known, which is worth an event.
    pub(crate) fn update(&self, session: &SessionId, info: &SessionInfo) -> bool {
        // A process that reports no lists at all (an older CLI) says nothing
        // new: the directories stay the source. Empty lists are a report.
        let Some(reported) = Reported::of(info) else {
            return false;
        };
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if map.get(session) == Some(&reported) {
            return false;
        }
        map.insert(session.clone(), reported);
        true
    }

    /// Forgets a deleted session.
    pub(crate) fn remove(&self, session: &SessionId) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
    }

    fn get(&self, session: &SessionId) -> Option<Reported> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)
            .cloned()
    }
}

/// Entries for reported names: kinds and terminal marks from the report,
/// descriptions and sources from the files found for the same names; a name
/// without a file is the agent's own (built in or from a plugin).
fn merge(reported: &Reported, scanned: Vec<CommandEntry>) -> Vec<CommandEntry> {
    let mut by_name: HashMap<String, CommandEntry> = scanned
        .into_iter()
        .map(|entry| (entry.name.clone(), entry))
        .collect();
    let names = reported
        .slash_commands
        .iter()
        .chain(reported.skills.iter())
        .chain(reported.terminal.iter());
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for name in names {
        if !seen.insert(name.as_str()) || out.len() >= commands::MAX_ENTRIES {
            continue;
        }
        let kind = if reported.skills.contains(name) {
            CommandKind::Skill
        } else {
            CommandKind::Command
        };
        let found = by_name.remove(name);
        out.push(CommandEntry {
            name: name.clone(),
            kind,
            description: found.as_ref().and_then(|e| e.description.clone()),
            argument_hint: found.as_ref().and_then(|e| e.argument_hint.clone()),
            source: found.map_or(CommandSource::Agent, |e| e.source),
            terminal_only: reported.terminal.contains(name),
        });
    }
    out
}

/// Reads the directories on a blocking thread.
async fn scan(cwd: Option<PathBuf>) -> Result<Vec<CommandEntry>, RpcError> {
    tokio::task::spawn_blocking(move || {
        let config = commands::default_config_dir();
        commands::scan(cwd.as_deref(), config.as_deref())
    })
    .await
    .map_err(|err| RpcError::internal(format!("the command scan failed: {err}")))
}

/// Answers `commands.list`.
pub(crate) async fn list(
    known: &KnownCommands,
    manager: &SessionManager,
    query: CommandsQuery,
) -> Result<CommandList, RpcError> {
    if let Some(id) = query.session_id {
        let session = manager.session(&id).await.map_err(sessions_error)?;
        let capabilities = session.agent.capabilities();
        if session.agent != AgentKind::Claude {
            return Ok(CommandList {
                origin: CommandsOrigin::Scanned,
                commands: Vec::new(),
                capabilities,
            });
        }
        let scanned = scan(Some(PathBuf::from(&session.cwd))).await?;
        let (origin, commands) = match known.get(&id) {
            Some(reported) => {
                let origin = if session.state.has_process() {
                    CommandsOrigin::Live
                } else {
                    CommandsOrigin::Remembered
                };
                (origin, merge(&reported, scanned))
            }
            None => (CommandsOrigin::Scanned, scanned),
        };
        return Ok(CommandList {
            origin,
            commands,
            capabilities,
        });
    }
    let Some(cwd) = query.cwd else {
        return Err(RpcError::bad_request("give a session_id or a cwd"));
    };
    let path = PathBuf::from(&cwd);
    if !path.is_absolute() {
        return Err(RpcError::bad_request("cwd must be an absolute path"));
    }
    // Even the existence check touches the disk: it runs with the scan.
    let commands = tokio::task::spawn_blocking(move || {
        path.is_dir().then(|| {
            let config = commands::default_config_dir();
            commands::scan(Some(&path), config.as_deref())
        })
    })
    .await
    .map_err(|err| RpcError::internal(format!("the command scan failed: {err}")))?
    .ok_or_else(|| RpcError::bad_request("cwd must be an existing directory"))?;
    Ok(CommandList {
        origin: CommandsOrigin::Scanned,
        commands,
        capabilities: AgentKind::Claude.capabilities(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn info(commands: &[&str], skills: &[&str], terminal: &[&str]) -> SessionInfo {
        SessionInfo {
            slash_commands: Some(names(commands)),
            skills: Some(names(skills)),
            terminal_slash_commands: Some(names(terminal)),
            ..SessionInfo::default()
        }
    }

    #[test]
    fn reported_names_should_take_details_from_files_and_keep_terminal_marks() {
        // The names recorded in `basic.jsonl`.
        let reported = Reported::of(&info(
            &["deep-research", "design"],
            &["deep-research", "design"],
            &["doctor", "color"],
        ))
        .unwrap();
        let scanned = vec![CommandEntry {
            name: "design".to_owned(),
            kind: CommandKind::Skill,
            description: Some("Make it look good".to_owned()),
            argument_hint: None,
            source: CommandSource::User,
            terminal_only: false,
        }];

        let merged = merge(&reported, scanned);

        let summary: Vec<_> = merged
            .iter()
            .map(|e| {
                (
                    e.name.as_str(),
                    e.kind,
                    e.source.clone(),
                    e.terminal_only,
                    e.description.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "deep-research",
                    CommandKind::Skill,
                    CommandSource::Agent,
                    false,
                    None
                ),
                (
                    "design",
                    CommandKind::Skill,
                    CommandSource::User,
                    false,
                    Some("Make it look good")
                ),
                (
                    "doctor",
                    CommandKind::Command,
                    CommandSource::Agent,
                    true,
                    None
                ),
                (
                    "color",
                    CommandKind::Command,
                    CommandSource::Agent,
                    true,
                    None
                ),
            ]
        );
    }

    #[test]
    fn a_repeated_report_should_not_count_as_a_change() {
        let known = KnownCommands::default();
        let session = SessionId("s".to_owned());
        let first = info(&["a"], &[], &[]);

        let changes = [
            known.update(&session, &first),
            known.update(&session, &first),
            known.update(&session, &info(&["a", "b"], &[], &[])),
        ];
        known.remove(&session);

        assert_eq!(changes, [true, false, true]);
        assert_eq!(known.get(&session), None);
    }

    fn reported(line: &str) -> SessionInfo {
        match navak_agents::claude::parse_line(line).unwrap().as_slice() {
            [navak_core::event::AgentEvent::SessionStarted(info)] => (**info).clone(),
            other => panic!("expected an init, got {other:?}"),
        }
    }

    #[test]
    fn an_explicitly_empty_report_should_clear_the_menu_and_an_absent_one_should_not() {
        let known = KnownCommands::default();
        let session = SessionId("s".to_owned());
        let full = reported(
            r#"{"type":"system","subtype":"init","session_id":"a","slash_commands":["review"],"skills":[],"terminal_slash_commands":[]}"#,
        );
        let empty = reported(
            r#"{"type":"system","subtype":"init","session_id":"a","slash_commands":[],"skills":[],"terminal_slash_commands":[]}"#,
        );
        let absent = reported(r#"{"type":"system","subtype":"init","session_id":"a"}"#);

        let first = known.update(&session, &full);
        let cleared = known.update(&session, &empty);
        let left = known.get(&session).map(|r| merge(&r, Vec::new()).len());
        let ignored = known.update(&session, &absent);

        assert_eq!(
            (first, cleared, left, ignored),
            (true, true, Some(0), false)
        );
    }
}

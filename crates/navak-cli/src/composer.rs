//! `navak commands`, `navak configure`, `navak models`, `navak modes` and
//! the attachments of `navak send --attach`.

use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;

use anyhow::Context as _;
use navak_core::model::{
    AgentKind, Attachment, CommandEntry, CommandKind, CommandSource, CommandsOrigin, ModeDanger,
    SessionId, SessionSettings, SettingApplied, SettingsApplied,
};
use navak_ipc::{Client, CommandList, ModeList, ModelList, ModelsSource, PutAttachment};

use crate::args::{CommandsArgs, ConfigureArgs, ModelsArgs, ModesArgs, SettingsArgs};
use crate::commands::{print_json, resolve};

/// Hands a local file to the engine, which copies it into the session's
/// attachments. The engine runs on this machine, so a path is enough.
pub(crate) async fn attach(
    client: &Client,
    session: &SessionId,
    path: &Path,
) -> anyhow::Result<Attachment> {
    let absolute =
        std::path::absolute(path).with_context(|| format!("cannot resolve {}", path.display()))?;
    client
        .put_attachment(PutAttachment {
            session_id: session.clone(),
            path: Some(absolute.display().to_string()),
            name: None,
            data: None,
            upload: None,
            offset: 0,
            last: true,
        })
        .await
        .with_context(|| format!("cannot attach {}", path.display()))
}

/// `navak commands <ID>`.
pub(crate) async fn commands(client: &Client, args: CommandsArgs) -> anyhow::Result<ExitCode> {
    let session = resolve(client, &args.id).await?;
    let list = client.commands(session.id.clone()).await?;
    if args.json {
        print_json(&list)?;
    } else {
        print!("{}", render(&list, args.all));
    }
    Ok(ExitCode::SUCCESS)
}

/// `navak configure <ID> --model … --mode …`.
pub(crate) async fn configure(client: &Client, args: ConfigureArgs) -> anyhow::Result<ExitCode> {
    let settings = SessionSettings {
        model: args.model,
        effort: args.effort,
        permission_mode: args.permission_mode,
        mcp_profile: args.mcp_profile,
    };
    if settings.is_empty() {
        anyhow::bail!("name something to change: --model, --effort, --mode or --mcp-profile");
    }
    let session = resolve(client, &args.id).await?;
    let configured = client.configure(session.id.clone(), settings).await?;
    if args.json {
        print_json(&configured)?;
    } else {
        print!("{}", applied_lines(&configured.applied));
    }
    Ok(ExitCode::SUCCESS)
}

/// `navak settings <ID>`: the stored settings beside the live process's.
pub(crate) async fn settings(client: &Client, args: SettingsArgs) -> anyhow::Result<ExitCode> {
    let session = resolve(client, &args.id).await?;
    let view = client.session_view(session.id.clone()).await?;
    if args.json {
        print_json(&view)?;
    } else {
        print!("{}", settings_lines(&view, client.has_live_settings()));
    }
    Ok(ExitCode::SUCCESS)
}

/// The settings table of `navak settings`.
fn settings_lines(view: &navak_ipc::SessionView, engine_reports_live: bool) -> String {
    use navak_ipc::SettingName;
    let shown = |value: &Option<String>| value.clone().unwrap_or_else(|| "(default)".to_owned());
    let stored = &view.session;
    let live = view.live_settings.as_ref();
    let rows = [
        (
            "model",
            &stored.model,
            live.map(|l| &l.settings.model),
            SettingName::Model,
        ),
        (
            "effort",
            &stored.effort,
            live.map(|l| &l.settings.effort),
            SettingName::Effort,
        ),
        (
            "mode",
            &stored.permission_mode,
            live.map(|l| &l.settings.permission_mode),
            SettingName::PermissionMode,
        ),
        (
            "mcp profile",
            &stored.mcp_profile,
            live.map(|l| &l.settings.mcp_profile),
            SettingName::Other,
        ),
    ];
    let mut out = String::new();
    let _ = writeln!(out, "{:<12} {:<20} live process", "", "stored");
    let mut differs = false;
    for (name, stored_value, live_value, setting) in rows {
        let live_text = match live_value {
            None => "-".to_owned(),
            Some(value) => {
                let unconfirmed = setting != SettingName::Other
                    && live.is_some_and(|l| l.unconfirmed.contains(&setting));
                differs |= value != stored_value || unconfirmed;
                if unconfirmed {
                    format!(
                        "{} or {} (change not confirmed)",
                        shown(value),
                        shown(stored_value)
                    )
                } else {
                    shown(value)
                }
            }
        };
        let _ = writeln!(out, "{name:<12} {:<20} {live_text}", shown(stored_value));
    }
    let note = if !engine_reports_live {
        "the engine is older than protocol 1.14 and does not report its process's settings"
    } else if live.is_none() {
        "no live process: the next start uses the stored settings"
    } else if differs {
        "the live process keeps its settings until it restarts; the stored ones apply from then"
    } else {
        "the live process runs with the stored settings"
    };
    let _ = writeln!(out, "{note}");
    out
}

fn applied_lines(applied: &SettingsApplied) -> String {
    let mut out = String::new();
    for (name, outcome) in [
        ("model", applied.model),
        ("effort", applied.effort),
        ("mode", applied.permission_mode),
        ("mcp profile", applied.mcp_profile),
    ] {
        let Some(outcome) = outcome else {
            continue;
        };
        let when = match outcome {
            SettingApplied::Now => "changed now",
            SettingApplied::NextStart => "from the next start of the session",
            SettingApplied::Unsupported => "not supported by this agent",
            SettingApplied::Unknown => {
                "sent, not confirmed in time (may be in effect now; certain from the next start)"
            }
        };
        let _ = writeln!(out, "{name}: {when}");
    }
    out
}

/// `navak models [--agent claude]`.
pub(crate) async fn models(client: &Client, args: ModelsArgs) -> anyhow::Result<ExitCode> {
    let agent = match args.agent_name.as_deref().unwrap_or(&args.agent) {
        "claude" => AgentKind::Claude,
        "codex" => AgentKind::Codex,
        other => anyhow::bail!("unknown agent {other:?}: claude or codex"),
    };
    let list = client.models(agent).await?;
    if args.json {
        print_json(&list)?;
    } else {
        print!("{}", render_models(&list));
    }
    Ok(ExitCode::SUCCESS)
}

/// `navak modes <agent>`.
/// `navak acp`: checks a command as an ACP agent, and adds it with `--add`.
pub(crate) async fn acp(client: &Client, args: crate::args::AcpArgs) -> anyhow::Result<ExitCode> {
    let checked = client.agents_acp_check(args.command.clone()).await?;
    println!(
        "{} {} (id {}): pictures {}, continues conversations {}",
        checked.name.as_deref().unwrap_or("agent"),
        checked.version.as_deref().unwrap_or(""),
        checked.id,
        if checked.images { "yes" } else { "no" },
        if checked.resume { "yes" } else { "no" },
    );
    if checked.runs_unasked {
        println!(
            "warning: it may run commands without asking, past the outbox; only the commands it asks about are checked"
        );
    }
    if args.add {
        let info = client
            .agents_acp_add(args.command, args.name, args.allow_unguarded)
            .await?;
        println!("added: {}", info.agent);
    }
    Ok(ExitCode::SUCCESS)
}

/// `navak acp-remove <agent>`: forgets an added agent.
pub(crate) async fn acp_remove(
    client: &Client,
    args: crate::args::AcpRemoveArgs,
) -> anyhow::Result<ExitCode> {
    let agent = AgentKind::parse(&args.agent)
        .map_err(|err| anyhow::anyhow!("not an agent id {:?}: {err}", args.agent))?;
    if client.agents_acp_remove(agent).await? {
        println!("removed: {agent}");
        Ok(ExitCode::SUCCESS)
    } else {
        println!("no added agent {agent}");
        Ok(ExitCode::FAILURE)
    }
}

pub(crate) async fn modes(client: &Client, args: ModesArgs) -> anyhow::Result<ExitCode> {
    let agent = AgentKind::parse(&args.agent).map_err(|err| {
        anyhow::anyhow!(
            "unknown agent {:?}: claude, codex or an added agent's id ({err})",
            args.agent
        )
    })?;
    let list = client.modes(agent).await?;
    if args.json {
        print_json(&list)?;
    } else {
        print!("{}", render_modes(&list));
    }
    Ok(ExitCode::SUCCESS)
}

fn render_modes(list: &ModeList) -> String {
    let agent = list.agent.as_str();
    let mut out = format!("permission modes of {agent}, strictest first\n");
    let width = list.modes.iter().map(|m| m.name.len()).max().unwrap_or(0);
    for mode in &list.modes {
        let danger = match mode.danger {
            ModeDanger::Safe => "safe",
            ModeDanger::Elevated => "elevated",
            ModeDanger::Dangerous => "DANGEROUS",
            ModeDanger::Unknown => "unknown",
        };
        let default = if mode.default { "  (default)" } else { "" };
        let _ = writeln!(
            out,
            "  {:width$}  {danger:9}  {}{default}",
            mode.name, mode.description
        );
    }
    out
}

fn render_models(list: &ModelList) -> String {
    let mut out = match list.source {
        ModelsSource::Cli => "models as the agent's CLI lists them
"
        .to_owned(),
        ModelsSource::BuiltIn => format!(
            "models built into Navak ({})
",
            list.note.as_deref().unwrap_or("the CLI was not asked")
        ),
        ModelsSource::Provider => "models as the provider's API lists them\n".to_owned(),
        ModelsSource::Manual => "models from the provider's description\n".to_owned(),
    };
    for model in &list.models {
        let name = model
            .display_name
            .as_deref()
            .map(|name| format!("  {name}"))
            .unwrap_or_default();
        let efforts = if model.effort_levels.is_empty() {
            String::new()
        } else {
            format!("  effort: {}", model.effort_levels.join(", "))
        };
        let _ = writeln!(out, "  {}{name}{efforts}", model.value);
    }
    out
}

fn render(list: &CommandList, all: bool) -> String {
    let origin = match list.origin {
        CommandsOrigin::Live => "from the running agent",
        CommandsOrigin::Remembered => "as the agent last reported them (it is asleep now)",
        CommandsOrigin::Scanned => {
            "from the command and skill folders (built-in and plugin commands appear once the agent runs)"
        }
    };
    let mut out = format!("commands {origin}\n");
    let shown: Vec<&CommandEntry> = list
        .commands
        .iter()
        .filter(|c| all || !c.terminal_only)
        .collect();
    if shown.is_empty() {
        out.push_str("  (none)\n");
    }
    for entry in shown {
        let _ = write!(out, "  /{}", entry.name);
        if let Some(hint) = &entry.argument_hint {
            let _ = write!(out, " {hint}");
        }
        let kind = match entry.kind {
            CommandKind::Command => "command",
            CommandKind::Skill => "skill",
        };
        let source = match &entry.source {
            CommandSource::Project => "project",
            CommandSource::User => "user",
            CommandSource::Agent => "agent",
            CommandSource::Other(other) => other.as_str(),
        };
        let _ = write!(out, "  ({kind}, {source}");
        if entry.terminal_only {
            out.push_str(", terminal only");
        }
        out.push(')');
        if let Some(description) = &entry.description {
            let _ = write!(out, "  {description}");
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use navak_core::model::AgentKind;

    use super::*;

    fn entry(name: &str, terminal_only: bool) -> CommandEntry {
        CommandEntry {
            name: name.to_owned(),
            kind: CommandKind::Skill,
            description: Some("Ship it".to_owned()),
            argument_hint: Some("[env]".to_owned()),
            source: CommandSource::Project,
            terminal_only,
        }
    }

    fn view(live_mode: Option<&str>, unconfirmed: bool) -> navak_ipc::SessionView {
        let session = navak_core::model::Session {
            provider: None,
            id: SessionId("s1".to_owned()),
            agent: AgentKind::Claude,
            agent_session_id: None,
            project_id: navak_core::model::ProjectId(1),
            cwd: r"C:\p".to_owned(),
            title: "t".to_owned(),
            state: navak_core::model::SessionState::Idle,
            class: navak_core::model::SessionClass::Interactive,
            origin: navak_core::model::SessionOrigin::Navak,
            model: Some("opus".to_owned()),
            effort: None,
            permission_mode: Some("plan".to_owned()),
            transcript_path: None,
            last_error: None,
            failure: None,
            created_at: 1,
            last_activity_at: 2,
            queued: 0,
            mcp_profile: Some("work".to_owned()),
            custom_title: None,
            pinned: false,
            archived: false,
            unread_since: None,
            worktree: None,
            handoff_from: None,
        };
        let live_settings = live_mode.map(|mode| navak_ipc::LiveSettings {
            settings: SessionSettings {
                model: Some("opus".to_owned()),
                effort: None,
                permission_mode: Some(mode.to_owned()),
                mcp_profile: Some("work".to_owned()),
            },
            unconfirmed: if unconfirmed {
                vec![navak_ipc::SettingName::PermissionMode]
            } else {
                Vec::new()
            },
        });
        navak_ipc::SessionView {
            session,
            live_settings,
        }
    }

    #[test]
    fn settings_should_show_a_live_mode_that_differs_from_the_stored_one() {
        let text = settings_lines(&view(Some("acceptEdits"), false), true);

        assert!(
            text.contains("mode         plan                 acceptEdits\n"),
            "{text}"
        );
        assert!(
            text.contains("keeps its settings until it restarts"),
            "{text}"
        );
    }

    #[test]
    fn settings_should_name_both_modes_of_an_unconfirmed_change() {
        let text = settings_lines(&view(Some("acceptEdits"), true), true);

        assert!(
            text.contains("acceptEdits or plan (change not confirmed)"),
            "{text}"
        );
    }

    #[test]
    fn settings_without_a_process_or_from_an_old_engine_should_say_so() {
        let asleep = settings_lines(&view(None, false), true);
        let old = settings_lines(&view(None, false), false);
        let same = settings_lines(&view(Some("plan"), false), true);

        assert!(asleep.contains("no live process"), "{asleep}");
        assert!(old.contains("older than protocol 1.14"), "{old}");
        assert!(same.contains("runs with the stored settings"), "{same}");
    }

    #[test]
    fn terminal_only_commands_should_show_only_with_all() {
        let list = CommandList {
            origin: CommandsOrigin::Live,
            commands: vec![entry("deploy", false), entry("doctor", true)],
            capabilities: AgentKind::Claude.capabilities(),
        };

        assert_eq!(
            render(&list, false),
            "commands from the running agent\n  /deploy [env]  (skill, project)  Ship it\n"
        );
        assert!(render(&list, true).contains("/doctor [env]  (skill, project, terminal only)"));
    }

    #[test]
    fn modes_should_show_danger_and_mark_the_default() {
        let list = ModeList {
            agent: AgentKind::Codex,
            modes: navak_agents::codex::mode::modes(),
        };

        assert_eq!(
            render_modes(&list),
            "permission modes of codex, strictest first\n\
             \x20 read-only    safe       Reads anything and writes nothing; a command that needs more asks\n\
             \x20 auto         elevated   Writes inside the working folder in Codex's sandbox; anything beyond asks  (default)\n\
             \x20 full-access  DANGEROUS  No sandbox and no questions. Only for folders that may be lost\n"
        );
    }
}

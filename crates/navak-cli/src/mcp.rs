//! `navak mcp …`: the shared MCP gateway of the engine.

use std::io::{BufRead as _, IsTerminal as _, Read as _, Write as _};
use std::process::ExitCode;

use anyhow::{Context as _, bail};
use navak_core::mcp::{CallOutcome, CallRecord, Policy, ServerName, ServerState, ServerStatus};
use navak_core::model::{SessionId, Timestamp};
use navak_ipc::{
    Client, McpCalls, McpImport, McpImportSummary, McpProfiles, McpReloadSummary, McpSecretName,
    McpStatus, SecretValue,
};

use crate::args::{McpAction, ProfileAction, SecretAction, ServerAction};
use crate::format::{age, short_id, table};
use crate::render::one_line;

/// Longest error text shown in the status and log tables.
const ERROR_CHARS: usize = 60;

pub(crate) async fn run(
    client: &Client,
    action: McpAction,
    now: Timestamp,
) -> anyhow::Result<ExitCode> {
    match action {
        McpAction::Status(args) => {
            let status = client.mcp_status().await?;
            if args.json {
                crate::commands::print_json(&status)?;
            } else {
                print!("{}", status_text(&status));
            }
        }
        McpAction::Restart { server } => {
            let server = server_name(&server)?;
            client.mcp_restart(server.clone()).await?;
            println!("{server} restarted");
        }
        McpAction::Stop { server } => {
            let server = server_name(&server)?;
            client.mcp_stop(server.clone()).await?;
            println!("{server} stopped; the next call starts it again");
        }
        McpAction::Logs {
            server,
            failures,
            limit,
            json,
        } => {
            let records = client
                .mcp_calls(McpCalls {
                    server: server.as_deref().map(server_name).transpose()?,
                    client: None,
                    failures_only: failures,
                    limit,
                })
                .await?;
            if json {
                crate::commands::print_json(&records)?;
            } else if records.is_empty() {
                println!("no calls recorded");
            } else {
                print!("{}", calls_table(&records, now));
            }
        }
        McpAction::Reload { confirm } => {
            let summary = match confirm {
                Some(base) => client.mcp_reload_confirmed(base).await?,
                None => client.mcp_reload().await?,
            };
            println!("{}", reload_line(&summary));
        }
        McpAction::Import {
            dry_run,
            claude_json,
            mcp_json,
            mcp_proxy,
            json,
        } => {
            let summary = client
                .mcp_import(McpImport {
                    dry_run,
                    claude_json: claude_json.map(|p| p.display().to_string()),
                    mcp_json: mcp_json.iter().map(|p| p.display().to_string()).collect(),
                    mcp_proxy: mcp_proxy.map(|p| p.display().to_string()),
                    claude_code: false,
                    preview_token: None,
                })
                .await?;
            if json {
                crate::commands::print_json(&summary)?;
            } else {
                print!("{}", import_text(&summary));
            }
        }
        McpAction::ImportClaude {
            dry_run,
            claude_json,
            mcp_proxy,
            json,
        } => {
            let summary = client
                .mcp_import(McpImport {
                    dry_run,
                    claude_json: claude_json.map(|p| p.display().to_string()),
                    mcp_json: Vec::new(),
                    mcp_proxy: mcp_proxy.map(|p| p.display().to_string()),
                    claude_code: true,
                    preview_token: None,
                })
                .await?;
            if json {
                crate::commands::print_json(&summary)?;
            } else {
                print!("{}", import_claude_text(&summary));
            }
        }
        McpAction::Profiles(args) => {
            let profiles = client.mcp_profiles().await?;
            if args.json {
                crate::commands::print_json(&profiles)?;
            } else {
                print!("{}", profiles_text(&profiles));
            }
        }
        McpAction::Release {
            server,
            client: holder,
        } => {
            let server = server_name(&server)?;
            let holder = lease_client(client, &holder).await?;
            if client.mcp_release(server.clone(), holder.clone()).await? {
                println!("{server} released by {holder}");
            } else {
                println!("{holder} did not hold {server}");
            }
        }
        McpAction::Secret { action } => secret(client, action).await?,
        McpAction::Config(args) => {
            let config = client.mcp_config().await?;
            if args.json {
                crate::commands::print_json(&config)?;
            } else {
                print!("{}", crate::mcp_edit::config_text(&config));
            }
        }
        McpAction::Server { action } => match action {
            ServerAction::Add(def) => crate::mcp_edit::save_server(client, def, true).await?,
            ServerAction::Set(def) => crate::mcp_edit::save_server(client, def, false).await?,
            ServerAction::Remove { server, json } => {
                let applied = client
                    .mcp_server_remove(navak_ipc::McpServerRemove {
                        server: server_name(&server)?,
                        base: None,
                    })
                    .await?;
                crate::mcp_edit::print_applied(&applied, json)?;
            }
        },
        McpAction::Profile { action } => match action {
            ProfileAction::Set {
                name,
                servers,
                json,
            } => {
                let servers = servers
                    .iter()
                    .map(|server| server_name(server))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                let applied = client
                    .mcp_profile_set(navak_ipc::McpProfileSet {
                        profile: navak_core::mcp::Profile { name, servers },
                        base: None,
                    })
                    .await?;
                crate::mcp_edit::print_applied(&applied, json)?;
            }
            ProfileAction::Remove { name, json } => {
                let applied = client
                    .mcp_profile_remove(navak_ipc::McpProfileRemove { name, base: None })
                    .await?;
                crate::mcp_edit::print_applied(&applied, json)?;
            }
        },
        McpAction::SessionProfile {
            session,
            profile,
            json,
        } => {
            let session = crate::commands::resolve(client, &session).await?;
            let applied = client.mcp_session_profile(session.id, profile).await?;
            if json {
                crate::commands::print_json(&applied)?;
            } else {
                println!("{}", crate::mcp_edit::session_line(&applied));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn secret(client: &Client, action: SecretAction) -> anyhow::Result<()> {
    match action {
        SecretAction::Set {
            server,
            name,
            confirm,
        } => {
            let server = server_name(&server)?;
            let value = read_secret(&server, &name)?;
            if confirm {
                client
                    .mcp_secret_set_confirmed(server.clone(), &name, value)
                    .await?;
            } else {
                client.mcp_secret_set(server.clone(), &name, value).await?;
            }
            println!("stored {name} of {server}; it is used from the server's next start");
        }
        SecretAction::Rm { server, name } => {
            let server = server_name(&server)?;
            if client.mcp_secret_remove(server.clone(), &name).await? {
                println!("deleted {name} of {server}");
            } else {
                println!("{server} has no secret {name}");
            }
        }
        SecretAction::Ls { server, json } => {
            let names = client
                .mcp_secret_list(server.as_deref().map(server_name).transpose()?)
                .await?;
            if json {
                crate::commands::print_json(&names)?;
            } else if names.is_empty() {
                println!("no secrets stored");
            } else {
                print!("{}", secrets_table(&names));
            }
        }
    }
    Ok(())
}

pub(crate) fn server_name(text: &str) -> anyhow::Result<ServerName> {
    ServerName::new(text.trim()).with_context(|| format!("{text:?} is not a server name"))
}

/// A lease holder named on the command line: `anonymous`, or a session id
/// or prefix, completed when it names exactly one session.
async fn lease_client(client: &Client, text: &str) -> anyhow::Result<String> {
    if text == navak_core::mcp::ANONYMOUS_CLIENT {
        return Ok(text.to_owned());
    }
    match crate::commands::resolve(client, text).await {
        Ok(session) => Ok(session.id.0),
        // Someone else's client id is passed as typed.
        Err(_) => Ok(text.to_owned()),
    }
}

/// The value from a hidden prompt when stdin is a console, otherwise all of
/// stdin without the final line break. Never from the command line, where
/// every process could read it.
fn read_secret(server: &ServerName, name: &str) -> anyhow::Result<SecretValue> {
    let stdin = std::io::stdin();
    let mut value = String::new();
    if stdin.is_terminal() {
        eprint!("value of {name} for {server} (not shown): ");
        let _ = std::io::stderr().flush();
        let echo = navak_win::console::echo_off().context("hiding the input")?;
        stdin
            .lock()
            .read_line(&mut value)
            .context("reading the value")?;
        drop(echo);
        eprintln!();
    } else {
        stdin
            .lock()
            .read_to_string(&mut value)
            .context("reading the value from stdin")?;
    }
    let trimmed = value.trim_end_matches(['\r', '\n']).len();
    value.truncate(trimmed);
    if value.is_empty() {
        bail!("the value is empty; nothing stored");
    }
    Ok(SecretValue::new(value))
}

fn state_name(state: ServerState) -> &'static str {
    match state {
        ServerState::Stopped => "stopped",
        ServerState::Starting => "starting",
        ServerState::Running => "running",
        ServerState::Backoff => "backoff",
        ServerState::Failed => "failed",
    }
}

fn policy_name(policy: Policy) -> &'static str {
    match policy {
        Policy::Parallel => "parallel",
        Policy::Serial => "serial",
        Policy::Exclusive => "exclusive",
    }
}

fn holder_label(holder: &str) -> String {
    short_id(&SessionId(holder.to_owned())).to_owned()
}

/// `mcp status` in human form: the gateway, then one row per server.
pub(crate) fn status_text(status: &McpStatus) -> String {
    let mut out = String::new();
    if let Some(address) = &status.address {
        out.push_str(&format!("gateway {address}\n"));
    }
    if let Some(error) = &status.config_error {
        out.push_str(&format!("mcp.toml PROBLEM: {error}\n"));
    }
    for codex in &status.codex_unmanaged {
        out.push_str(&format!(
            "Codex session {}: {} MCP server(s) from Codex's own config, not managed by Navak\n",
            codex.session_id, codex.servers
        ));
    }
    if status.servers.is_empty() {
        out.push_str("no MCP servers configured\n");
        return out;
    }
    let rows: Vec<[String; 13]> = status.servers.iter().map(status_row).collect();
    out.push_str(&table(
        [
            "SERVER",
            "STATE",
            "POLICY",
            "PID",
            "TOOLS",
            "IN FLIGHT",
            "QUEUED",
            "LEASE",
            "RESTARTS",
            "CALLS",
            "ERRORS",
            "MEMORY",
            "LAST ERROR",
        ],
        &rows,
    ));
    out
}

fn status_row(server: &ServerStatus) -> [String; 13] {
    let dash = || "-".to_owned();
    [
        server.name.to_string(),
        state_name(server.state).to_owned(),
        policy_name(server.policy).to_owned(),
        server.pid.map_or_else(dash, |pid| pid.to_string()),
        server.tool_count.map_or_else(dash, |n| n.to_string()),
        server.in_flight.to_string(),
        server.queued.to_string(),
        server
            .lease_holder
            .as_deref()
            .map_or_else(dash, holder_label),
        server.restarts.to_string(),
        server.calls.map_or_else(dash, |n| n.to_string()),
        server.errors.map_or_else(dash, |n| n.to_string()),
        server
            .memory
            .map_or_else(dash, |m| crate::format::bytes(m.working_set_bytes)),
        server
            .last_error
            .as_deref()
            .map_or_else(String::new, |e| one_line(e, ERROR_CHARS)),
    ]
}

fn outcome_name(outcome: CallOutcome) -> &'static str {
    match outcome {
        CallOutcome::Ok => "ok",
        CallOutcome::ToolError => "tool error",
        CallOutcome::Timeout => "timeout",
        CallOutcome::Cancelled => "cancelled",
        CallOutcome::Rejected => "rejected",
        CallOutcome::UpstreamFailure => "upstream failure",
    }
}

/// `mcp logs`: newest first, as the engine returns them.
pub(crate) fn calls_table(records: &[CallRecord], now: Timestamp) -> String {
    let rows: Vec<[String; 8]> = records
        .iter()
        .map(|record| {
            [
                format!("{} ago", age(now, record.at)),
                record.server.to_string(),
                record.name.clone().unwrap_or_default(),
                record
                    .client
                    .as_deref()
                    .map_or_else(String::new, holder_label),
                format!("{} ms", record.queue_ms),
                format!("{} ms", record.duration_ms),
                outcome_name(record.outcome).to_owned(),
                record
                    .error
                    .as_deref()
                    .map_or_else(String::new, |e| one_line(e, ERROR_CHARS)),
            ]
        })
        .collect();
    table(
        [
            "WHEN", "SERVER", "TOOL", "SESSION", "QUEUE", "TOOK", "OUTCOME", "ERROR",
        ],
        &rows,
    )
}

fn names(list: &[ServerName]) -> String {
    if list.is_empty() {
        "-".to_owned()
    } else {
        list.iter()
            .map(ServerName::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

pub(crate) fn reload_line(summary: &McpReloadSummary) -> String {
    let mut line = format!(
        "mcp.toml applied: added {}; removed {}; changed {}; unchanged {}",
        names(&summary.added),
        names(&summary.removed),
        names(&summary.changed),
        names(&summary.unchanged)
    );
    for held in &summary.held {
        let mut why = Vec::new();
        if !held.rules.is_empty() {
            why.push(format!("tool rules {}", held.rules.join(", ")));
        }
        if !held.secrets.is_empty() {
            why.push(format!("stored secrets {}", held.secrets.join(", ")));
        }
        line.push_str(&format!(
            "\nheld: {} (not the program approved for this name; {} would carry over)",
            held.server,
            why.join(" and ")
        ));
    }
    if !summary.held.is_empty() {
        match &summary.fingerprint {
            Some(fingerprint) => line.push_str(&format!(
                "\ncheck mcp.toml, then approve exactly these with `navak mcp reload --confirm {fingerprint}`"
            )),
            None => line.push_str("\nthis engine cannot confirm held servers; update it"),
        }
    }
    line
}

/// `mcp import` in human form. Names only: values never reach the client.
pub(crate) fn import_text(summary: &McpImportSummary) -> String {
    let mut out = String::new();
    let verb = if summary.dry_run {
        "would add"
    } else {
        "added"
    };
    out.push_str(&format!(
        "found {} servers: {}\n",
        summary.found.len(),
        names(&summary.found)
    ));
    out.push_str(&format!(
        "{verb} {}: {}\n",
        summary.added.len(),
        names(&summary.added)
    ));
    if !summary.skipped.is_empty() {
        out.push_str(&format!(
            "already in mcp.toml, left alone: {}\n",
            names(&summary.skipped)
        ));
    }
    let moved = if summary.dry_run {
        "secrets to move into the Windows credential store"
    } else {
        "secrets moved into the Windows credential store"
    };
    out.push_str(&format!("{moved}: {}\n", summary.secrets.len()));
    for secret in &summary.secrets {
        out.push_str(&format!("  {}/{}\n", secret.server, secret.name));
    }
    if !summary.warnings.is_empty() {
        out.push_str(&format!("warnings: {}\n", summary.warnings.len()));
        for warning in &summary.warnings {
            out.push_str(&format!("  {warning}\n"));
        }
    }
    if summary.dry_run {
        out.push_str("dry run: nothing was written\n");
    }
    out
}

/// `mcp import-claude` in human form: one line per server with its type, profiles and
/// secret names, then what was left out and why. Names only.
pub(crate) fn import_claude_text(summary: &McpImportSummary) -> String {
    use navak_ipc::McpImportAction;
    let mut out = String::new();
    let (add, rename) = if summary.dry_run {
        ("would add", "would add as")
    } else {
        ("added", "added as")
    };
    for server in &summary.servers {
        let what = match server.action {
            McpImportAction::Added => add.to_owned(),
            McpImportAction::Renamed => format!("{rename} {}", server.name),
            McpImportAction::Present => "already in Navak".to_owned(),
        };
        out.push_str(&format!(
            "{}  [{}]  {what}  profiles: {}",
            server.source_name,
            server.transport,
            if server.profiles.is_empty() {
                "-".to_owned()
            } else {
                server.profiles.join(", ")
            }
        ));
        if !server.secrets.is_empty() {
            out.push_str(&format!("  secrets: {}", server.secrets.join(", ")));
        }
        out.push_str(&format!("  ({})\n", server.origin));
    }
    if !summary.profiles.is_empty() {
        out.push_str(&format!(
            "profiles {}: {}\n",
            if summary.dry_run {
                "to create or extend"
            } else {
                "created or extended"
            },
            summary.profiles.join(", ")
        ));
    }
    if !summary.not_imported.is_empty() {
        out.push_str(&format!("not imported: {}\n", summary.not_imported.len()));
        for skipped in &summary.not_imported {
            out.push_str(&format!(
                "  {} ({}): {}\n",
                skipped.name, skipped.origin, skipped.reason
            ));
        }
    }
    for warning in &summary.warnings {
        out.push_str(&format!("warning: {warning}\n"));
    }
    out.push_str(&format!(
        "{} {} servers, {} secrets into the Windows credential store\n",
        if summary.dry_run {
            "would add"
        } else {
            "added"
        },
        summary.added.len(),
        summary.secrets.len()
    ));
    if summary.dry_run {
        out.push_str("dry run: nothing was written; run without --dry-run to import\n");
    }
    out
}

pub(crate) fn profiles_text(profiles: &McpProfiles) -> String {
    let rows: Vec<[String; 2]> = profiles
        .profiles
        .iter()
        .map(|profile| {
            let mark = if profile.name == profiles.default_profile {
                " (default)"
            } else {
                ""
            };
            [format!("{}{mark}", profile.name), names(&profile.servers)]
        })
        .collect();
    table(["PROFILE", "SERVERS"], &rows)
}

fn secrets_table(names: &[McpSecretName]) -> String {
    let rows: Vec<[String; 2]> = names
        .iter()
        .map(|n| [n.server.to_string(), n.name.clone()])
        .collect();
    table(["SERVER", "NAME"], &rows)
}

#[cfg(test)]
mod tests {
    use navak_core::mcp::{CallKind, Profile};

    use super::*;

    fn name(text: &str) -> ServerName {
        ServerName::new(text).unwrap()
    }

    fn server(text: &str) -> ServerStatus {
        ServerStatus {
            name: name(text),
            state: ServerState::Stopped,
            policy: Policy::Parallel,
            pid: None,
            tool_count: Some(2),
            in_flight: 0,
            queued: 0,
            restarts: 0,
            last_error: None,
            last_used_at: None,
            catalog_cached: true,
            lease_holder: None,
            queue: Vec::new(),
            next_attempt_at: None,
            calls: None,
            errors: None,
            last_error_at: None,
            memory: None,
        }
    }

    #[test]
    fn a_held_server_should_be_shown_with_the_fingerprint_to_confirm_it_with() {
        let summary = McpReloadSummary {
            held: vec![navak_ipc::McpHeldServer {
                server: name("docs"),
                rules: vec!["docs-by-name".into()],
                secrets: vec!["DOCS_KEY".into()],
                old_program: None,
                new_program: None,
            }],
            fingerprint: Some("f00d".into()),
            ..McpReloadSummary::default()
        };
        let quiet = McpReloadSummary {
            fingerprint: Some("f00d".into()),
            ..McpReloadSummary::default()
        };

        let text = reload_line(&summary);

        assert!(
            text.contains("held: docs") && text.contains("docs-by-name"),
            "{text}"
        );
        assert!(text.contains("navak mcp reload --confirm f00d"), "{text}");
        assert!(!reload_line(&quiet).contains("--confirm"));
    }

    #[test]
    fn status_text_should_list_every_column() {
        let mut browser = server("browser");
        browser.state = ServerState::Running;
        browser.policy = Policy::Exclusive;
        browser.pid = Some(42);
        browser.lease_holder = Some("0b1d2c3e-aaaa".to_owned());
        browser.last_error = Some("boom".to_owned());
        browser.calls = Some(7);
        browser.errors = Some(1);
        browser.memory = Some(navak_core::model::ResourceTotals {
            processes: 1,
            working_set_bytes: 2 * 1024 * 1024,
            ..navak_core::model::ResourceTotals::default()
        });
        let status = McpStatus {
            address: Some("http://127.0.0.1:5".to_owned()),
            servers: vec![browser, server("docs")],
            config_error: None,
            codex_unmanaged: Vec::new(),
        };

        assert_eq!(
            status_text(&status),
            "gateway http://127.0.0.1:5\n\
             SERVER   STATE    POLICY     PID  TOOLS  IN FLIGHT  QUEUED  LEASE     RESTARTS  CALLS  ERRORS  MEMORY  LAST ERROR\n\
             browser  running  exclusive  42   2      0          0       0b1d2c3e  0         7      1       2.0 MB  boom\n\
             docs     stopped  parallel   -    2      0          0       -         0         -      -       -\n"
        );
    }

    #[test]
    fn status_text_should_say_when_nothing_is_configured() {
        let text = status_text(&McpStatus {
            address: None,
            servers: Vec::new(),
            config_error: Some("bad toml".to_owned()),
            codex_unmanaged: Vec::new(),
        });

        assert_eq!(
            text,
            "mcp.toml PROBLEM: bad toml\nno MCP servers configured\n"
        );
    }

    #[test]
    fn status_text_should_count_the_servers_codex_loads_on_its_own() {
        let text = status_text(&McpStatus {
            codex_unmanaged: vec![navak_ipc::CodexUnmanagedServers {
                session_id: navak_core::model::SessionId("s7".to_owned()),
                servers: 3,
            }],
            ..McpStatus::default()
        });

        assert_eq!(
            text,
            "Codex session s7: 3 MCP server(s) from Codex's own config, not managed by Navak\n\
             no MCP servers configured\n"
        );
    }

    #[test]
    fn calls_table_should_show_outcome_and_times() {
        let record = CallRecord {
            at: 0,
            server: name("docs"),
            kind: CallKind::Tool,
            name: Some("echo".to_owned()),
            client: None,
            queue_ms: 1,
            duration_ms: 12,
            outcome: CallOutcome::Timeout,
            error: None,
        };

        let text = calls_table(&[record], 5000);

        assert!(
            text.lines()
                .nth(1)
                .is_some_and(|line| line.split_whitespace().collect::<Vec<_>>()
                    == [
                        "5s", "ago", "docs", "echo", "1", "ms", "12", "ms", "timeout"
                    ]),
            "{text}"
        );
    }

    #[test]
    fn import_text_should_list_secret_names_and_warnings() {
        let summary = McpImportSummary {
            dry_run: true,
            found: vec![name("gh"), name("fs")],
            added: vec![name("gh")],
            skipped: vec![name("fs")],
            secrets: vec![McpSecretName {
                server: name("gh"),
                name: "TOKEN".to_owned(),
            }],
            warnings: vec!["server x: sse skipped".to_owned()],
            ..McpImportSummary::default()
        };

        assert_eq!(
            import_text(&summary),
            "found 2 servers: gh, fs\n\
             would add 1: gh\n\
             already in mcp.toml, left alone: fs\n\
             secrets to move into the Windows credential store: 1\n  gh/TOKEN\n\
             warnings: 1\n  server x: sse skipped\n\
             dry run: nothing was written\n"
        );
    }

    #[test]
    fn import_claude_text_should_list_servers_profiles_and_reasons() {
        let summary = McpImportSummary {
            dry_run: true,
            added: vec![name("fs-claude")],
            secrets: vec![McpSecretName {
                server: name("fs-claude"),
                name: "FS_TOKEN".to_owned(),
            }],
            servers: vec![navak_ipc::McpImportedServer {
                name: name("fs-claude"),
                source_name: "fs".into(),
                origin: "~/.claude.json".into(),
                transport: "stdio".into(),
                profiles: vec!["all".into(), "claude-shop".into()],
                action: navak_ipc::McpImportAction::Renamed,
                secrets: vec!["FS_TOKEN".into()],
            }],
            not_imported: vec![navak_ipc::McpNotImported {
                name: "remote".into(),
                origin: "~/.claude.json".into(),
                reason: "it signs in with OAuth".into(),
            }],
            profiles: vec!["claude-shop".into()],
            ..McpImportSummary::default()
        };

        assert_eq!(
            import_claude_text(&summary),
            "fs  [stdio]  would add as fs-claude  profiles: all, claude-shop  secrets: FS_TOKEN  \
             (~/.claude.json)\n\
             profiles to create or extend: claude-shop\n\
             not imported: 1\n  remote (~/.claude.json): it signs in with OAuth\n\
             would add 1 servers, 1 secrets into the Windows credential store\n\
             dry run: nothing was written; run without --dry-run to import\n"
        );
    }

    #[test]
    fn profiles_text_should_mark_the_default() {
        let profiles = McpProfiles {
            default_profile: "all".to_owned(),
            profiles: vec![
                Profile {
                    name: "all".to_owned(),
                    servers: vec![name("a"), name("b")],
                },
                Profile {
                    name: "web".to_owned(),
                    servers: Vec::new(),
                },
            ],
        };

        assert_eq!(
            profiles_text(&profiles),
            "PROFILE        SERVERS\nall (default)  a, b\nweb            -\n"
        );
    }
}

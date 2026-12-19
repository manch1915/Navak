//! `navak mcp server|profile|session-profile|config`: changing MCP servers and profiles
//! while the engine and its sessions run.

use std::collections::BTreeMap;

use anyhow::{Context as _, bail};
use navak_core::mcp::{Policy, ServerName, ServerSpec, Transport};
use navak_ipc::{
    Client, McpApply, McpConfigApplied, McpConfigView, McpServerSave, McpSessionApplied,
};

use crate::args::ServerDef;
use crate::format::table;
use crate::mcp::{reload_line, server_name};

/// `navak mcp server add|set`.
pub(crate) async fn save_server(
    client: &Client,
    def: ServerDef,
    create: bool,
) -> anyhow::Result<()> {
    let json = def.json;
    let keep_rules = def.keep_rules;
    let keep_secrets = def.keep_secrets;
    let name = server_name(&def.server)?;
    // An update keeps what the command line does not name: policy, timeouts, enabled.
    let current = if create {
        None
    } else {
        let config = client.mcp_config().await?;
        let found = config.servers.into_iter().find(|spec| spec.name == name);
        Some(found.with_context(|| format!("there is no server {name}; add it instead"))?)
    };
    let spec = spec_of(def, name, current)?;
    let save = McpServerSave {
        spec,
        secrets: Vec::new(),
        base: None,
        keep_rules,
        keep_secrets,
    };
    let applied = if create {
        client.mcp_server_add(save).await?
    } else {
        client.mcp_server_update(save).await?
    };
    print_applied(&applied, json)
}

/// The definition the command line describes, on top of `current` for an update.
fn spec_of(
    def: ServerDef,
    name: ServerName,
    current: Option<ServerSpec>,
) -> anyhow::Result<ServerSpec> {
    let transport = match (def.command, def.url) {
        (Some(command), None) => {
            if !def.headers.is_empty() || !def.secret_headers.is_empty() {
                bail!("--header and --secret-header belong to an HTTP server (--url)");
            }
            Transport::Stdio {
                command,
                args: def.args,
                cwd: def.cwd,
                env: pairs(&def.env, "--env")?,
                secret_env: def.secret_env,
            }
        }
        (None, Some(url)) => {
            if !def.args.is_empty()
                || def.cwd.is_some()
                || !def.env.is_empty()
                || !def.secret_env.is_empty()
            {
                bail!("--arg, --cwd, --env and --secret-env belong to a program (--command)");
            }
            Transport::Http {
                url,
                headers: pairs(&def.headers, "--header")?,
                secret_headers: def.secret_headers,
            }
        }
        _ => bail!("give the program with --command or the address with --url"),
    };
    let mut spec = match current {
        Some(mut spec) => {
            spec.transport = transport;
            spec
        }
        None => ServerSpec::new(name, transport),
    };
    if let Some(policy) = def.policy {
        spec.policy = match policy.as_str() {
            "parallel" => Policy::Parallel,
            "serial" => Policy::Serial,
            "exclusive" => Policy::Exclusive,
            other => bail!("{other:?} is not a policy: parallel, serial or exclusive"),
        };
    }
    if def.disabled {
        spec.enabled = false;
    }
    Ok(spec)
}

/// `NAME=VALUE` pairs.
fn pairs(items: &[String], flag: &str) -> anyhow::Result<BTreeMap<String, String>> {
    items
        .iter()
        .map(|item| {
            item.split_once('=')
                .map(|(key, value)| (key.trim().to_owned(), value.to_owned()))
                .with_context(|| format!("{flag} takes NAME=VALUE"))
        })
        .collect()
}

/// What a change did, for people or as JSON.
pub(crate) fn print_applied(applied: &McpConfigApplied, json: bool) -> anyhow::Result<()> {
    if json {
        return crate::commands::print_json(applied);
    }
    println!("{}", reload_line(&applied.reload));
    for session in &applied.sessions {
        println!("{}", session_line(session));
    }
    Ok(())
}

/// One session's part of a change.
pub(crate) fn session_line(applied: &McpSessionApplied) -> String {
    let when = match applied.apply {
        McpApply::Live => "now",
        McpApply::NextTurn => "with a new process before its next turn",
        McpApply::NextStart => "at its next start",
    };
    let mut parts = Vec::new();
    for (label, list) in [
        ("added", &applied.added),
        ("removed", &applied.removed),
        ("changed", &applied.changed),
    ] {
        if !list.is_empty() {
            let names: Vec<&str> = list.iter().map(ServerName::as_str).collect();
            parts.push(format!("{label} {}", names.join(", ")));
        }
    }
    let what = if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join("; "))
    };
    format!(
        "session {} on profile {}{what}: {when}",
        crate::format::short_id(&applied.session_id),
        applied.profile
    )
}

/// `navak mcp config` in human form. Secret values are not in the configuration; values
/// the engine knows to be secret come masked.
pub(crate) fn config_text(config: &McpConfigView) -> String {
    let mut out = String::new();
    if let Some(error) = &config.config_error {
        out.push_str(&format!("mcp.toml cannot be used: {error}\n"));
    }
    let rows: Vec<[String; 4]> = config
        .servers
        .iter()
        .map(|spec| {
            let (kind, target) = match &spec.transport {
                Transport::Stdio { command, args, .. } => (
                    "stdio",
                    format!("{command} {}", args.join(" ")).trim().to_owned(),
                ),
                Transport::Http { url, .. } => ("http", url.clone()),
            };
            [
                spec.name.to_string(),
                if spec.enabled {
                    kind.to_owned()
                } else {
                    format!("{kind}, off")
                },
                format!("{:?}", spec.policy).to_lowercase(),
                target,
            ]
        })
        .collect();
    out.push_str(&table(["SERVER", "KIND", "POLICY", "PROGRAM"], &rows));
    for profile in &config.profiles {
        let names: Vec<&str> = profile.servers.iter().map(ServerName::as_str).collect();
        out.push_str(&format!("profile {}: {}\n", profile.name, names.join(", ")));
    }
    out.push_str(&format!("default profile: {}\n", config.default_profile));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(server: &str) -> ServerDef {
        ServerDef {
            server: server.to_owned(),
            command: None,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            secret_env: Vec::new(),
            url: None,
            headers: Vec::new(),
            secret_headers: Vec::new(),
            policy: None,
            disabled: false,
            keep_rules: false,
            keep_secrets: false,
            json: false,
        }
    }

    #[test]
    fn an_update_should_replace_the_program_and_keep_the_rest() {
        let mut current = ServerSpec::new(
            ServerName::new("docs").unwrap(),
            Transport::Http {
                url: "https://old.test/mcp".into(),
                headers: BTreeMap::new(),
                secret_headers: Vec::new(),
            },
        );
        current.policy = Policy::Serial;
        current.call_timeout_seconds = 7;
        let mut given = def("docs");
        given.command = Some("docs-mcp".into());
        given.args = vec!["--port".into(), "3000".into()];
        given.env = vec!["MODE=fast".into()];

        let spec = spec_of(given, ServerName::new("docs").unwrap(), Some(current)).unwrap();

        assert_eq!(
            (spec.policy, spec.call_timeout_seconds),
            (Policy::Serial, 7)
        );
        assert!(
            matches!(&spec.transport, Transport::Stdio { command, args, env, .. }
            if command == "docs-mcp" && args.len() == 2 && env["MODE"] == "fast")
        );
    }

    #[test]
    fn a_definition_should_name_exactly_one_kind_of_server() {
        let neither = spec_of(def("a"), ServerName::new("a").unwrap(), None);
        let mut mixed = def("a");
        mixed.url = Some("https://x.test/mcp".into());
        mixed.args = vec!["--x".into()];
        let mixed = spec_of(mixed, ServerName::new("a").unwrap(), None);
        let mut bad_env = def("a");
        bad_env.command = Some("a".into());
        bad_env.env = vec!["NOVALUE".into()];

        assert!(neither.is_err() && mixed.is_err());
        assert!(spec_of(bad_env, ServerName::new("a").unwrap(), None).is_err());
    }
}

//! Owner-side signed plugin library.
use navak_ipc::{Client, PluginInfo, PluginRequest, PluginResult};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, clap::Subcommand)]
pub(crate) enum PluginAction {
    /// Page through installed plugins.
    List {
        #[arg(long)]
        after: Option<String>,
    },
    /// Verify the publisher, version, permissions and digest without installing.
    Inspect { path: PathBuf },
    /// Install the archive after inspecting the displayed review receipt.
    Install {
        path: PathBuf,
        #[arg(long)]
        review: String,
    },
    /// Approve the permissions of this installed version.
    Enable {
        id: String,
        #[arg(long)]
        review: String,
    },
    /// Render a declared panel from this enabled installation.
    RenderPanel {
        id: String,
        panel: String,
        /// Provide this session to a plugin with reviewed read-session access.
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        review: String,
    },
    /// Run one registered command with the selected session available to the plugin.
    RunCommand {
        id: String,
        command: String,
        #[arg(long)]
        review: String,
        /// Select the session for an approved read-session or send-to-session command.
        #[arg(long)]
        session: Option<String>,
    },
    /// Disable this installed version.
    Disable {
        id: String,
        #[arg(long)]
        review: String,
    },
}

fn selected(path: PathBuf) -> anyhow::Result<String> {
    std::path::absolute(path)?
        .into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("path must be Unicode"))
}

fn show(info: &PluginInfo) {
    println!("{} {} ({})", info.name, info.version, info.id);
    println!("  publisher  {}", info.publisher);
    println!("  SHA-256    {}", info.digest);
    println!("  review     {}", info.review);
    let state = if !info.trusted {
        "publisher untrusted"
    } else if !info.installed {
        "available"
    } else if info.enabled {
        "enabled"
    } else {
        "disabled"
    };
    println!("  state      {state}");
    if let Some(enabled) = info.enabled_after_install {
        println!(
            "  after install  {}",
            if enabled { "enabled" } else { "disabled" }
        );
    }
    if info.operations.is_empty() && info.http_hosts.is_empty() {
        println!("  permissions  none");
    } else {
        for right in &info.operations {
            println!("  permission  {right}");
        }
        for host in &info.http_hosts {
            println!("  HTTPS host  {host}");
        }
    }
}

pub(crate) async fn run(
    client: &Client,
    action: PluginAction,
    json: bool,
) -> anyhow::Result<ExitCode> {
    let request = match action {
        PluginAction::List { after } => PluginRequest::List { after },
        PluginAction::Inspect { path } => PluginRequest::Inspect {
            path: selected(path)?,
        },
        PluginAction::Install { path, review } => PluginRequest::Install {
            path: selected(path)?,
            review,
        },
        PluginAction::Enable { id, review } => PluginRequest::SetEnabled {
            id,
            review,
            enabled: true,
        },
        PluginAction::RenderPanel {
            id,
            panel,
            review,
            session,
        } => match session {
            Some(id_of_session) => PluginRequest::InSession {
                id,
                review,
                session: navak_core::model::SessionId(id_of_session),
                operation: navak_ipc::SessionPluginAction::Panel(panel),
            },
            None => PluginRequest::RenderPanel { id, panel, review },
        },
        PluginAction::RunCommand {
            id,
            command,
            review,
            session,
        } => match session {
            Some(id_of_session) => PluginRequest::InSession {
                id,
                review,
                session: navak_core::model::SessionId(id_of_session),
                operation: navak_ipc::SessionPluginAction::Command(command),
            },
            None => PluginRequest::RunCommand {
                id,
                review,
                command,
            },
        },
        PluginAction::Disable { id, review } => PluginRequest::SetEnabled {
            id,
            review,
            enabled: false,
        },
    };
    let result = client.plugins(request).await?;
    if json {
        crate::commands::print_json(&result)?;
    } else {
        match result {
            PluginResult::CommandFinished => println!("command finished"),
            PluginResult::Commands { .. } => {
                anyhow::bail!("unexpected plugin command reply")
            }
            PluginResult::Panel { panel } => crate::commands::print_json(&panel)?,
            PluginResult::Package { plugin } => show(&plugin),
            PluginResult::Page {
                plugins,
                next_after,
            } => {
                for plugin in &plugins {
                    show(plugin);
                }
                if let Some(id) = next_after {
                    println!("more: --after {id}");
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

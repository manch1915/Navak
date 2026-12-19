//! `navak compat`, `navak gh` and `navak codex-config`: the compatibility check after a CLI
//! update, pull requests through `gh`, and writing Codex's `config.toml`, for checking
//! `compat.*`, `gh.*` and `codex.config.write` by hand.

use std::process::ExitCode;

use clap::Subcommand;
use navak_ipc::{Client, CodexConfigEdit, CodexMerge, CompatStatus, GhPrCreate, GhPush};

use crate::commands::{print_json, resolve};

/// What to do with the compatibility check.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum CompatAction {
    /// The CLI's version and the last check.
    Status {
        /// Print it as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run the check now and wait for it.
    Check {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

/// Pull requests of a session's repository.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum GhAction {
    /// Show a pull request (`gh pr view`).
    PrView {
        /// The session (id or its start).
        session: String,
        /// The pull request; without it the one of the current branch.
        #[arg(long)]
        number: Option<u32>,
        /// Print it as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Put `gh pr create` in the outbox; it runs only after you approve it there.
    PrCreate {
        /// The session (id or its start).
        session: String,
        /// The title.
        #[arg(long)]
        title: String,
        /// The description.
        #[arg(long, default_value = "")]
        body: String,
        /// The branch it goes into.
        #[arg(long)]
        base: Option<String>,
        /// Open it as a draft.
        #[arg(long)]
        draft: bool,
    },
    /// Put `git push` in the outbox; it runs only after you approve it there.
    Push {
        /// The session (id or its start).
        session: String,
        /// The remote (`origin` without it).
        #[arg(long)]
        remote: Option<String>,
        /// The branch (the current one without it).
        #[arg(long)]
        branch: Option<String>,
    },
}

/// Writing Codex's own `config.toml`.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum CodexConfigAction {
    /// Set one key, through Codex, after a copy of the file is made.
    Set {
        /// The dotted key, e.g. `model`.
        key: String,
        /// The value as JSON (`"gpt-5"`, `true`, `{"url": "…"}`).
        value: String,
        /// Merge a table into the one there instead of replacing it.
        #[arg(long)]
        upsert: bool,
    },
}

fn print_compat(status: &CompatStatus, json: bool) -> anyhow::Result<()> {
    if json {
        return print_json(status);
    }
    println!(
        "CLI version: {}",
        status.cli_version.as_deref().unwrap_or("unknown")
    );
    println!(
        "check command: {}",
        if status.configured { "set" } else { "not set" }
    );
    match &status.last {
        Some(run) => {
            println!(
                "last check: {} for {} (exit {}, {} ms)",
                if run.passed { "passed" } else { "FAILED" },
                run.cli_version,
                run.exit_code
                    .map_or_else(|| "none".to_owned(), |c| c.to_string()),
                run.took_ms
            );
            if !run.passed && !run.output_tail.is_empty() {
                println!("{}", run.output_tail);
            }
        }
        None => println!("last check: none yet"),
    }
    Ok(())
}

/// `navak compat <action>`.
pub(crate) async fn compat(client: &Client, action: CompatAction) -> anyhow::Result<ExitCode> {
    match action {
        CompatAction::Status { json } => print_compat(&client.compat_status().await?, json)?,
        CompatAction::Check { json } => {
            let status = client.compat_check().await?;
            print_compat(&status, json)?;
            if status.last.is_some_and(|run| !run.passed) {
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `navak gh <action>`.
pub(crate) async fn gh(client: &Client, action: GhAction) -> anyhow::Result<ExitCode> {
    match action {
        GhAction::PrView {
            session,
            number,
            json,
        } => {
            let session = resolve(client, &session).await?;
            let pr = client.gh_pr_view(session.id, number).await?;
            if json {
                print_json(&pr)?;
            } else {
                println!(
                    "#{} {} [{}{}] {} -> {}\n{}",
                    pr.number,
                    pr.title,
                    pr.state,
                    if pr.draft { ", draft" } else { "" },
                    pr.head,
                    pr.base,
                    pr.url
                );
            }
        }
        GhAction::PrCreate {
            session,
            title,
            body,
            base,
            draft,
        } => {
            let session = resolve(client, &session).await?;
            let entry = client
                .gh_pr_create(GhPrCreate {
                    session_id: session.id,
                    title,
                    body,
                    base,
                    draft,
                    title_from_commit: false,
                })
                .await?;
            println!(
                "waits in the outbox as {}; approve it there (`navak outbox`)",
                entry.id
            );
        }
        GhAction::Push {
            session,
            remote,
            branch,
        } => {
            let session = resolve(client, &session).await?;
            let entry = client
                .gh_push(GhPush {
                    session_id: session.id,
                    remote,
                    branch,
                })
                .await?;
            println!(
                "waits in the outbox as {} ({}); approve it there (`navak outbox`)",
                entry.id, entry.recipient
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `navak codex-config <action>`.
pub(crate) async fn codex_config(
    client: &Client,
    action: CodexConfigAction,
) -> anyhow::Result<ExitCode> {
    match action {
        CodexConfigAction::Set { key, value, upsert } => {
            let value: serde_json::Value = serde_json::from_str(&value)
                .map_err(|err| anyhow::anyhow!("the value is not JSON: {err}"))?;
            let written = client
                .codex_config_write(vec![CodexConfigEdit {
                    key_path: key,
                    value,
                    merge: if upsert {
                        CodexMerge::Upsert
                    } else {
                        CodexMerge::Replace
                    },
                }])
                .await?;
            println!("written: {} (version {})", written.file, written.version);
            if let Some(backup) = written.backup {
                println!("copy of the old file: {backup}");
            }
            if written.overridden {
                println!("note: a layer above the user's still sets this key");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

//! `navak term …`: terminals of a session, for checking the engine's `terminals.*` methods
//! by hand. The screen is printed as plain text, without colors.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::bail;
use navak_ipc::{
    Client, OpenTerminal, TermLine, TerminalId, TerminalShell, TerminalSnapshot,
    TerminalSnapshotQuery,
};

use crate::args::TermAction;
use crate::commands::{print_json, resolve};

/// `navak term …`.
pub(crate) async fn term(client: &Client, action: TermAction) -> anyhow::Result<ExitCode> {
    match action {
        TermAction::Open {
            id,
            shell,
            cols,
            rows,
            input,
            wait_ms,
            json,
        } => {
            let session = resolve(client, &id).await?;
            let shell = shell.as_deref().map(parse_shell).transpose()?;
            let info = client
                .terminal_open(OpenTerminal {
                    session_id: session.id,
                    cols,
                    rows,
                    shell,
                })
                .await?;
            if json {
                print_json(&info)?;
            } else {
                println!("{}", info.id);
            }
            if let Some(input) = input {
                client.terminal_input(info.id.clone(), input).await?;
            }
            if !json {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                print_screen(&snapshot(client, &info.id, 0).await?);
            }
        }
        TermAction::List { id, json } => {
            let session = match id {
                Some(id) => Some(resolve(client, &id).await?.id),
                None => None,
            };
            let list = client.terminals(session).await?;
            if json {
                print_json(&list)?;
            } else {
                for t in &list.terminals {
                    let state = t
                        .exit_code
                        .map_or_else(|| "running".to_owned(), |code| format!("exited {code}"));
                    println!(
                        "{}  {}  {}  {}x{}  {state}",
                        t.id,
                        t.session_id,
                        shell_name(t.shell),
                        t.cols,
                        t.rows
                    );
                }
                let shells: Vec<&str> = list.shells.iter().map(|s| shell_name(*s)).collect();
                println!("shells: {}", shells.join(", "));
            }
        }
        TermAction::Input {
            terminal,
            text,
            wait_ms,
        } => {
            let id = TerminalId(terminal);
            client
                .terminal_input(id.clone(), format!("{text}\r"))
                .await?;
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            print_screen(&snapshot(client, &id, 0).await?);
        }
        TermAction::Show {
            terminal,
            history,
            json,
        } => {
            let shot = snapshot(client, &TerminalId(terminal), history).await?;
            if json {
                print_json(&shot)?;
            } else {
                print_screen(&shot);
            }
        }
        TermAction::Close { terminal } => {
            client.terminal_close(TerminalId(terminal)).await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn parse_shell(name: &str) -> anyhow::Result<TerminalShell> {
    Ok(match name {
        "cmd" => TerminalShell::Cmd,
        "powershell" => TerminalShell::Powershell,
        "pwsh" => TerminalShell::Pwsh,
        other => bail!("unknown shell {other:?}: cmd, powershell or pwsh"),
    })
}

fn shell_name(shell: TerminalShell) -> &'static str {
    match shell {
        TerminalShell::Cmd => "cmd",
        TerminalShell::Powershell => "powershell",
        TerminalShell::Pwsh => "pwsh",
        TerminalShell::Other => "other",
    }
}

async fn snapshot(
    client: &Client,
    id: &TerminalId,
    history: u32,
) -> anyhow::Result<TerminalSnapshot> {
    Ok(client
        .terminal_snapshot(TerminalSnapshotQuery {
            id: id.clone(),
            history_start: None,
            history_count: (history > 0).then_some(history),
            lines_start: None,
        })
        .await?)
}

/// A line's text without trailing blanks.
fn line_text(line: &TermLine) -> String {
    let text: String = line.runs.iter().map(|run| run.text.as_str()).collect();
    text.trim_end().to_owned()
}

/// The scrollback page and the screen, without the blank rows at the bottom.
fn print_screen(shot: &TerminalSnapshot) {
    let mut lines: Vec<String> = shot
        .history
        .iter()
        .chain(&shot.lines)
        .map(line_text)
        .collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    for line in lines {
        println!("{line}");
    }
    if let Some(code) = shot.exit_code {
        println!("[exited {code}]");
    }
}

//! `navak`: the console client of Navak.
//!
//! On Windows, `paths`, `doctor`, `browser doctor`, `browser install`, `browser uninstall` and `chat` work on their own.
//! Other commands use the background engine. On Linux the CLI starts and stops the installed
//! engine, reports its status and lists sessions from its catalog.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux;

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
mod launch_agent;

#[cfg(any(windows, target_os = "linux"))]
mod session_list;

#[cfg(windows)]
mod args;
#[cfg(windows)]
mod browser_doctor;
#[cfg(windows)]
mod browser_registration;
#[cfg(windows)]
mod chat;
#[cfg(windows)]
mod commands;
#[cfg(windows)]
mod composer;
#[cfg(windows)]
mod desktop_mcp;
#[cfg(windows)]
mod doctor;
#[cfg(windows)]
mod engine_ctl;
#[cfg(windows)]
mod feed;
#[cfg(windows)]
mod files;
#[cfg(windows)]
mod follow;
#[cfg(windows)]
mod format;
#[cfg(windows)]
mod git;
#[cfg(windows)]
mod limits;
#[cfg(windows)]
mod mcp;
#[cfg(windows)]
mod mcp_edit;
#[cfg(windows)]
mod notes;
#[cfg(windows)]
mod outbox;
#[cfg(windows)]
mod plugins;
#[cfg(windows)]
mod providers;
#[cfg(windows)]
mod render;
#[cfg(windows)]
mod replies;
#[cfg(windows)]
mod requests;
#[cfg(windows)]
mod review;
#[cfg(windows)]
mod rules;
#[cfg(windows)]
mod schedule;
#[cfg(windows)]
mod search;
#[cfg(windows)]
mod skills;
#[cfg(windows)]
mod tails;
#[cfg(windows)]
mod term;

use std::process::ExitCode;

#[cfg(windows)]
use clap::Parser;
#[cfg(windows)]
use navak_core::config::Config;
#[cfg(windows)]
use navak_core::paths::Paths;
#[cfg(windows)]
use navak_ipc::ClientError;

#[cfg(windows)]
use args::{Cli, Command};

#[cfg(windows)]
fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("navak: {}", describe(&err));
            ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Command::Paths => {
            let paths = Paths::from_env()?;
            println!("config: {}", paths.config_file().display());
            println!("mcp:    {}", paths.mcp_config_file().display());
            println!("data:   {}", paths.data_dir().display());
            println!("logs:   {}", paths.logs_dir().display());
            Ok(ExitCode::SUCCESS)
        }
        Command::Doctor { json } => {
            let config = Config::load(&Paths::from_env()?.config_file())?;
            doctor::run(config.claude.path.as_deref(), json)
        }
        Command::Browser {
            action: args::BrowserAction::Install(options),
        } => browser_registration::install::run(options.browser.family(), options.json),
        Command::Browser {
            action: args::BrowserAction::Doctor(options),
        } => browser_doctor::run(options.browser.family(), options.json),
        Command::Browser {
            action: args::BrowserAction::Uninstall(options),
        } => browser_registration::uninstall(options.browser.family(), options.json),
        Command::Chat(args) => {
            let paths = Paths::from_env()?;
            let config = Config::load(&paths.config_file())?;
            let _log = navak_core::logging::init(&paths.logs_dir(), "cli", &config.log.level)?;
            chat::run(&args, config.claude.path.as_deref())
        }
        command => commands::run(command, !cli.no_autostart),
    }
}

/// One line for the user: an engine error shows only its own message.
#[cfg(windows)]
fn describe(err: &anyhow::Error) -> String {
    match err.downcast_ref::<ClientError>() {
        Some(ClientError::Rpc(rpc)) => rpc.message.clone(),
        _ => format!("{err:#}"),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> ExitCode {
    linux::main()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn main() -> ExitCode {
    eprintln!("navak: unsupported platform");
    ExitCode::FAILURE
}

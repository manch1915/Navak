//! `navak-browser-host.exe`: started by a registered browser for the Navak extension.
//!
//! stdout carries only frames; diagnostics go to stderr, which the browser logs.

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(not(windows))]
use std::io;
#[cfg(windows)]
mod stop_port;
use std::process::ExitCode;

use navak_browser_host::caller::check_caller;
use navak_browser_host::extension_origin;
use navak_browser_host::manifest::Family;
use navak_browser_host::relay::EXIT_FOREIGN_CALLER;
#[cfg(not(windows))]
use navak_browser_host::relay::{NoEngine, RetryPolicy, run};

fn main() -> ExitCode {
    let Some(args) = std::env::args_os()
        .skip(1)
        .map(|s| s.into_string().ok())
        .collect::<Option<Vec<_>>>()
    else {
        return ExitCode::from(EXIT_FOREIGN_CALLER);
    };
    match validate_caller(&args) {
        Ok(family) => run_host(family),
        Err(e) => {
            eprintln!("navak-browser-host: {e}");
            ExitCode::from(EXIT_FOREIGN_CALLER)
        }
    }
}

fn validate_caller(args: &[String]) -> Result<Family, Box<dyn std::error::Error>> {
    #[cfg(windows)]
    if args
        .first()
        .is_some_and(|first| std::path::Path::new(first).is_absolute())
    {
        let local = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is unset")?;
        navak_browser_host::installation::check_firefox_launch(
            args,
            std::path::Path::new(&local),
            &std::env::current_exe()?,
        )?;
        return Ok(Family::Firefox);
    }
    check_caller(args, &[extension_origin()])?;
    Ok(Family::Chromium)
}

#[cfg(windows)]
fn run_host(family: Family) -> ExitCode {
    ExitCode::from(stop_port::run(family))
}

#[cfg(not(windows))]
fn run_host(_family: Family) -> ExitCode {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let exit = run(
        io::stdin(),
        &mut out,
        &mut NoEngine,
        &RetryPolicy::default(),
    );
    if exit.code() != 0 {
        eprintln!("navak-browser-host: exiting with code {}", exit.code());
    }
    ExitCode::from(exit.code())
}

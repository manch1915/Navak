//! `navak-engine`: the background process that owns every Navak session.
//!
//! ```text
//! navak-engine               serve; the process is normally started detached by `navak engine start`
//! navak-engine --foreground  serve and also print warnings and errors to stderr
//! navak-engine --detach      start another engine fully detached and exit (used at sign-in)
//! navak-engine --version
//! ```
//!
//! Exit codes: 0 after a graceful stop, 3 when another engine already runs,
//! 1 for any other failure.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    #[cfg(feature = "approved-window-capture")]
    if let Some(status) = navak_desktop::approved_capture::capture_worker_entry() {
        return status;
    }
    windows_main::main()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux;
#[cfg(target_os = "linux")]
mod session_filter;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> std::process::ExitCode {
    linux::main()
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn main() -> std::process::ExitCode {
    eprintln!("this platform is not supported by navak-engine");
    std::process::ExitCode::FAILURE
}

#[cfg(windows)]
mod windows_main {
    use std::process::ExitCode;

    use navak_core::paths::Paths;
    use navak_engine::{EXIT_ALREADY_RUNNING, EngineError};

    pub(crate) fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().map(String::as_str).eq(navak_engine::HOOK_ARGS) {
            return hook();
        }
        let mut foreground = false;
        let mut detach = false;
        for arg in args {
            match arg.as_str() {
                "--version" => {
                    println!("navak-engine {}", env!("CARGO_PKG_VERSION"));
                    return ExitCode::SUCCESS;
                }
                "--foreground" => foreground = true,
                "--detach" => detach = true,
                "-h" | "--help" => {
                    println!("usage: navak-engine [--foreground | --detach | --version]");
                    return ExitCode::SUCCESS;
                }
                other => {
                    eprintln!("navak-engine: unknown argument {other:?}");
                    return ExitCode::from(2);
                }
            }
        }
        if detach {
            return relaunch_detached();
        }
        let paths = match Paths::from_env() {
            Ok(paths) => paths,
            Err(err) => {
                eprintln!("navak-engine: {err}");
                return ExitCode::FAILURE;
            }
        };
        match navak_engine::run(paths, foreground) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err @ EngineError::AlreadyRunning { .. }) => {
                eprintln!("navak-engine: {err}");
                ExitCode::from(EXIT_ALREADY_RUNNING)
            }
            Err(err) => {
                eprintln!("navak-engine: {err}");
                ExitCode::FAILURE
            }
        }
    }

    /// The outbox's `PreToolUse` hook of an agent (`--hook pre-tool-use`): reads the call
    /// on stdin, asks the running engine, and answers the agent on stdout, or with exit
    /// code 2 and a reason on stderr when anything fails (see
    /// `navak_ipc::hook_client`). Starts no engine and writes no log.
    fn hook() -> ExitCode {
        use std::io::{Read as _, Write as _};

        let limit = navak_ipc::hook_client::MAX_HOOK_INPUT_BYTES;
        let mut input = Vec::new();
        // One byte over the limit tells a call that is too large from one that fits.
        let read = std::io::stdin()
            .lock()
            .take(u64::try_from(limit).unwrap_or(u64::MAX) + 1)
            .read_to_end(&mut input);
        let outcome = match (
            read,
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build(),
        ) {
            (Ok(_), Ok(runtime)) => runtime.block_on(navak_ipc::hook_client::pre_tool_use(
                &input,
                navak_ipc::hook_client::session_token(
                    std::env::var(navak_ipc::HOOK_TOKEN_ENV).ok(),
                    std::env::var_os(navak_ipc::HOOK_TICKET_ENV),
                ),
                std::env::var(navak_ipc::HOOK_SESSION_ENV).ok(),
                navak_ipc::pipe_name(),
            )),
            _ => {
                eprintln!(
                    "Navak could not check this command, so it did not run. Do not try to run it another way; tell the user."
                );
                return ExitCode::from(2);
            }
        };
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(outcome.stdout.as_bytes());
        let _ = stdout.flush();
        if !outcome.stderr.is_empty() {
            let _ = writeln!(std::io::stderr().lock(), "{}", outcome.stderr);
        }
        ExitCode::from(outcome.exit_code)
    }

    /// Starts this executable again without a console and exits. The sign-in
    /// entry uses this: Windows gives a console program started from the
    /// `Run` key a console window, which this way only flashes.
    fn relaunch_detached() -> ExitCode {
        let program = match std::env::current_exe() {
            Ok(program) => program,
            Err(err) => {
                eprintln!("navak-engine: cannot find its own executable: {err}");
                return ExitCode::FAILURE;
            }
        };
        match navak_win::spawn_detached(&program, &[], None) {
            Ok(_) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("navak-engine: cannot start detached: {err}");
                ExitCode::FAILURE
            }
        }
    }
}

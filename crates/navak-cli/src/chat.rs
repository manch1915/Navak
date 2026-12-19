//! `navak chat`: a line-based conversation with Claude Code.
//!
//! Each stdin line is one turn. Lines typed while a turn runs wait in a queue,
//! so piped input works too. Ctrl+C interrupts the running turn; when idle it
//! (or end of input) ends the session cleanly. A second Ctrl+C while closing
//! stops everything at once.

use std::collections::VecDeque;
use std::path::Path;
use std::process::ExitCode;

use anyhow::Context as _;
use navak_agents::claude::{ClaudeSession, ShutdownOutcome, SpawnOptions, locate};
use navak_core::event::{AgentEvent, TurnOutcome};

use crate::args::ChatArgs;
use crate::render::{Output, Renderer, Screen, stdin_lines};

/// Exit code after the user stopped the shutdown with Ctrl+C, as shells
/// report a Ctrl+C-terminated program.
const STOPPED_BY_USER: u8 = 130;

/// Runs the chat on its own Tokio runtime until the user ends it.
///
/// The exit code is a failure when `claude` quit on its own (mid-turn, before
/// any turn worked, or with a failing exit status) or could not be written to.
pub(crate) fn run(args: &ChatArgs, explicit: Option<&Path>) -> anyhow::Result<ExitCode> {
    let options = spawn_options(args, explicit)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let result = runtime.block_on(chat(&options));
    // The stdin reader sits in a blocking read that cannot be cancelled;
    // do not wait for it on the way out.
    runtime.shutdown_background();
    result
}

/// Translates the command line into session options.
pub(crate) fn spawn_options(
    args: &ChatArgs,
    explicit: Option<&Path>,
) -> anyhow::Result<SpawnOptions> {
    let executable = locate(explicit)?;
    let cwd = match &args.cwd {
        Some(dir) => dir.clone(),
        None => std::env::current_dir().context("reading the current directory")?,
    };
    let mut options = SpawnOptions::new(executable, cwd);
    options.model.clone_from(&args.model);
    options.effort.clone_from(&args.effort);
    options.permission_mode = args.mode.into();
    options.resume.clone_from(&args.resume);
    options.fork = args.fork;
    if args.no_mcp {
        options.strict_mcp_config = true;
        options.mcp_config.clear();
    }
    if args.no_settings {
        options.setting_sources = Some(String::new());
    }
    Ok(options)
}

/// Why the conversation loop stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    /// Ctrl+C while idle.
    UserQuit,
    /// End of input with nothing left to send.
    InputEnded,
    /// `claude` closed its output on its own.
    ClaudeExited {
        /// A turn was still running.
        mid_turn: bool,
        /// At least one turn had completed or been interrupted before.
        any_turn_done: bool,
    },
    /// A message could not be written; the process is gone or broken.
    SendFailed,
}

/// Whether the run failed, given how the loop ended and how the process
/// exited (`None` when it had to be killed after the end was requested).
pub(crate) fn is_failure(ending: Ending, exited_successfully: Option<bool>) -> bool {
    let quit_on_its_own = match ending {
        Ending::ClaudeExited {
            mid_turn,
            any_turn_done,
        } => mid_turn || !any_turn_done,
        Ending::SendFailed => true,
        Ending::UserQuit | Ending::InputEnded => false,
    };
    quit_on_its_own || exited_successfully == Some(false)
}

/// One line saying what went wrong.
fn failure_reason(
    ending: Ending,
    exited_successfully: Option<bool>,
    send_error: Option<&navak_agents::Error>,
) -> String {
    let what = match (ending, send_error) {
        (Ending::SendFailed, Some(err)) => format!("could not talk to claude: {err}"),
        (Ending::ClaudeExited { mid_turn: true, .. }, _) => {
            "claude exited in the middle of a turn".to_owned()
        }
        (Ending::ClaudeExited { .. }, _) => "claude exited before any turn completed".to_owned(),
        _ => "claude ended with an error".to_owned(),
    };
    if exited_successfully == Some(false) {
        format!("{what} (exit status not success)")
    } else {
        what
    }
}

async fn chat(options: &SpawnOptions) -> anyhow::Result<ExitCode> {
    let (session, mut events) = ClaudeSession::spawn(options).await?;
    let stderr_tail = session.stderr_tail();
    let mut lines = stdin_lines();
    let mut ctrl_c = tokio::signal::windows::ctrl_c().context("installing the Ctrl+C handler")?;
    let mut renderer = Renderer::default();
    let mut screen = Screen::default();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut busy = false;
    let mut any_turn_done = false;
    let mut input_open = true;
    let mut send_error = None;

    eprintln!(
        "Type a message and press Enter. Ctrl+C interrupts a turn; Ctrl+C or EOF when idle quits."
    );
    let ending = loop {
        if !busy {
            if let Some(text) = queue.pop_front() {
                if let Err(err) = session.send_user_text(&text).await {
                    send_error = Some(err);
                    break Ending::SendFailed;
                }
                busy = true;
            } else if !input_open {
                break Ending::InputEnded;
            }
        }
        tokio::select! {
            line = lines.recv(), if input_open => match line {
                Some(line) if line.trim().is_empty() => {}
                Some(line) => queue.push_back(line),
                None => input_open = false,
            },
            event = events.recv() => match event {
                Some(event) => {
                    if let AgentEvent::TurnCompleted(summary) = &event {
                        busy = false;
                        any_turn_done |= summary.outcome != TurnOutcome::Failed;
                    }
                    for output in renderer.render(&event) {
                        screen.show(output);
                    }
                }
                None => break Ending::ClaudeExited { mid_turn: busy, any_turn_done },
            },
            _ = ctrl_c.recv() => {
                if !busy {
                    break Ending::UserQuit;
                }
                screen.show(Output::Line("== interrupting".to_owned()));
                if let Err(err) = session.interrupt().await {
                    send_error = Some(err);
                    break Ending::SendFailed;
                }
            }
        }
    };

    // Nobody reads events from here on. Dropping the receiver lets the reader
    // task drain stdout freely, so the CLI never blocks on a full pipe and can
    // exit cleanly instead of being killed at the end of the grace period.
    drop(events);
    let id = session.session_id();
    eprintln!("== closing (Ctrl+C again to stop at once)");
    let exited_successfully = {
        let shutdown = session.shutdown();
        tokio::pin!(shutdown);
        tokio::select! {
            outcome = &mut shutdown => match outcome? {
                ShutdownOutcome::Exited(status) => Some(status.success()),
                ShutdownOutcome::Killed => {
                    eprintln!("claude did not exit in time and was stopped");
                    None
                }
            },
            // Returning drops the unfinished shutdown future and with it the
            // session's job object, which kills the whole process tree.
            _ = ctrl_c.recv() => {
                eprintln!("stopped");
                return Ok(ExitCode::from(STOPPED_BY_USER));
            }
        }
    };

    if is_failure(ending, exited_successfully) {
        eprintln!(
            "{}",
            failure_reason(ending, exited_successfully, send_error.as_ref())
        );
        let tail = stderr_tail.lines();
        if tail.is_empty() {
            eprintln!("(claude printed nothing on stderr)");
        } else {
            eprintln!("claude stderr:");
            for line in tail {
                eprintln!("  {line}");
            }
        }
        return Ok(ExitCode::FAILURE);
    }
    if let Some(id) = id {
        eprintln!("resume with: navak chat --resume {id}");
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::args::{Cli, Command};

    fn options(args: &[&str]) -> SpawnOptions {
        let cli = Cli::try_parse_from(["navak", "chat"].iter().chain(args)).unwrap();
        let Command::Chat(chat) = cli.command else {
            panic!("not chat")
        };
        // Any existing file stands in for the executable.
        let exe = std::env::current_exe().unwrap();
        spawn_options(&chat, Some(&exe)).unwrap()
    }

    #[test]
    fn user_quit_with_clean_exit_is_success() {
        assert!(!is_failure(Ending::UserQuit, Some(true)));
    }

    #[test]
    fn end_of_input_with_failing_exit_status_is_failure() {
        assert!(is_failure(Ending::InputEnded, Some(false)));
    }

    #[test]
    fn user_quit_that_needed_a_kill_is_not_a_failure() {
        assert!(!is_failure(Ending::UserQuit, None));
    }

    #[test]
    fn claude_exiting_mid_turn_is_failure_even_with_exit_zero() {
        let ending = Ending::ClaudeExited {
            mid_turn: true,
            any_turn_done: true,
        };
        assert!(is_failure(ending, Some(true)));
    }

    #[test]
    fn claude_exiting_before_any_turn_is_failure() {
        let ending = Ending::ClaudeExited {
            mid_turn: false,
            any_turn_done: false,
        };
        assert!(is_failure(ending, Some(true)));
    }

    #[test]
    fn claude_exiting_idle_after_a_turn_with_exit_zero_is_success() {
        let ending = Ending::ClaudeExited {
            mid_turn: false,
            any_turn_done: true,
        };
        assert!(!is_failure(ending, Some(true)));
    }

    #[test]
    fn send_failure_is_failure() {
        assert!(is_failure(Ending::SendFailed, Some(true)));
    }

    #[test]
    fn reason_names_a_mid_turn_exit_and_bad_status() {
        let ending = Ending::ClaudeExited {
            mid_turn: true,
            any_turn_done: false,
        };
        assert_eq!(
            failure_reason(ending, Some(false), None),
            "claude exited in the middle of a turn (exit status not success)"
        );
    }

    #[test]
    fn no_mcp_means_strict_config_without_servers() {
        let opts = options(&["--no-mcp"]);
        assert!(opts.strict_mcp_config && opts.mcp_config.is_empty());
    }

    #[test]
    fn no_settings_means_empty_setting_sources() {
        assert_eq!(
            options(&["--no-settings"]).setting_sources.as_deref(),
            Some("")
        );
    }

    #[test]
    fn defaults_load_settings_and_mcp() {
        let opts = options(&[]);
        assert!(!opts.strict_mcp_config && opts.setting_sources.is_none());
    }

    #[test]
    fn resume_and_fork_are_passed_through() {
        let opts = options(&["--resume", "abc", "--fork"]);
        assert!(opts.resume.as_deref() == Some("abc") && opts.fork);
    }
}

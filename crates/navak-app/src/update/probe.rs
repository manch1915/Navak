//! `--update-act`: the window checks, applies and reports updates by itself, for the
//! installer's smoke test.
//!
//! Steps, comma-separated: `check` (a check as the palette command runs it), `apply`
//! (restart and update, the confirmation accepted; the window then exits and
//! `Update.exe` starts the new one with `--update-act=after,quit`), `after` (wait until
//! the outcome of the last update is known), `quit`. Each result is a line
//! `UPDATE <what> …` on standard output and, when `NAVAK_UPDATE_ACT_LOG` names a file,
//! appended to it too: the window `Update.exe` starts has no standard output anyone reads.
//! Lines carry versions, counts and reason names, never paths or addresses.

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::PathBuf;

/// The file the lines are appended to as well.
pub const LOG_ENV: &str = "NAVAK_UPDATE_ACT_LOG";

/// What the window starts again with after `apply`.
pub const AFTER_APPLY_ARGS: [&str; 2] = ["--update-act=after,quit", "--no-focus"];

/// One step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateStep {
    /// Check for updates.
    Check,
    /// Restart and update, confirmed.
    Apply,
    /// Wait for the outcome of the last update.
    After,
    /// Close the window.
    Quit,
}

impl UpdateStep {
    /// Parses `check,apply,…`.
    ///
    /// # Errors
    /// Names the bad step by its place.
    pub fn parse_chain(chain: &str) -> Result<Vec<Self>, String> {
        chain
            .split(',')
            .enumerate()
            .map(|(at, step)| match step.trim() {
                "check" => Ok(Self::Check),
                "apply" => Ok(Self::Apply),
                "after" => Ok(Self::After),
                "quit" => Ok(Self::Quit),
                _ => Err(format!("unknown step {}", at + 1)),
            })
            .collect()
    }
}

/// The steps still to run and where the lines go.
#[derive(Debug)]
pub struct UpdateProbe {
    steps: VecDeque<UpdateStep>,
    log: Option<PathBuf>,
}

impl UpdateProbe {
    /// A probe running `steps`; the log file comes from [`LOG_ENV`].
    pub fn new(steps: Vec<UpdateStep>) -> Self {
        Self {
            steps: steps.into(),
            log: std::env::var_os(LOG_ENV)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
        }
    }

    /// The next step, taken off the list.
    pub fn take_step(&mut self) -> Option<UpdateStep> {
        self.steps.pop_front()
    }

    /// Writes one result line.
    pub fn line(&self, text: &str) {
        let line = format!("UPDATE {text}");
        println!("{line}");
        if let Some(path) = &self.log
            && let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        {
            let _ = writeln!(file, "[pid {}] {line}", std::process::id());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_parse_and_a_bad_one_is_named_by_place() {
        assert_eq!(
            UpdateStep::parse_chain("check,apply,after,quit"),
            Ok(vec![
                UpdateStep::Check,
                UpdateStep::Apply,
                UpdateStep::After,
                UpdateStep::Quit
            ])
        );
        assert_eq!(
            UpdateStep::parse_chain("check,fly"),
            Err("unknown step 2".to_owned())
        );
    }
}

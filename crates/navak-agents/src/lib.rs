//! Adapters that drive coding-agent CLIs as child processes.
//!
//! Each adapter turns its CLI's wire format into [`navak_core::event::AgentEvent`]s,
//! finds the executable on this machine and checks that it is usable.

pub mod acp;
pub mod base64;
pub mod claude;
pub mod codex;
pub mod error;
pub mod image;
mod process;

pub use error::{Error, Result};

#[cfg(all(test, windows))]
pub(crate) mod test_support {
    /// Set in the environment of a test process started by [`in_child_with`].
    const CHILD: &str = "NAVAK_TEST_CHILD";

    /// Runs the unit test `test` (its full path) once more in a child test process
    /// whose environment also holds `vars`, and checks that it passed there.
    /// Returns `true` inside that child, where the test does its work, and `false`
    /// in the parent. Lets a test see variables in "Navak's own environment"
    /// without changing the environment of the running test process.
    #[allow(clippy::unwrap_used)]
    pub(crate) fn in_child_with(test: &str, vars: &[(&str, &str)]) -> bool {
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let exe = std::env::current_exe().unwrap();
        let output = navak_win::spawn::command(exe)
            .args([test, "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .envs(vars.iter().copied())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "the child run of {test} failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }
}

/// A suggestion's label cut to what a request carries.
pub(crate) fn clip_label(label: &str) -> String {
    let max = navak_core::request::MAX_SUGGESTION_LABEL_BYTES;
    if label.len() <= max {
        return label.to_owned();
    }
    let mut end = max - '…'.len_utf8();
    while !label.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &label[..end])
}

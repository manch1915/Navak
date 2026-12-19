//! Environment hygiene for child `claude` processes.
//!
//! When Navak itself runs inside another agent host (Claude Code, Claude Desktop,
//! the Agent SDK), that host exports control variables: session ids, messaging
//! sockets, a redirected API base URL. A child `claude` that inherits them
//! believes it is a nested sub-session of that host and misbehaves, so they are
//! removed. Outside such a host nothing is touched, because then any of these
//! variables was set on purpose by the user.

use std::ffi::{OsStr, OsString};
use std::process::Command;

/// Variables that only an agent host sets; their presence means "we are nested".
const NESTED_MARKERS: [&str; 2] = ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT"];

/// Exact names removed when nested.
const REMOVED_NAMES: [&str; 6] = [
    "CLAUDECODE",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
    "ANTHROPIC_BASE_URL",
    "MCP_SERVER_CONNECTION_BATCH_SIZE",
    "MCP_CONNECTION_NONBLOCKING",
];

/// Name prefixes removed when nested.
const REMOVED_PREFIXES: [&str; 3] = ["CLAUDE_CODE_", "CLAUDE_AGENT_SDK_", "CLAUDE_PREVIEW_"];

/// Always inherited: it points the CLI at the user's own configuration and login.
const ALWAYS_KEPT: &str = "CLAUDE_CONFIG_DIR";

/// Upper-cased name, because Windows environment names are case-insensitive.
fn normalized(name: &OsStr) -> String {
    name.to_string_lossy().to_ascii_uppercase()
}

fn is_host_control(name: &str) -> bool {
    name != ALWAYS_KEPT
        && (REMOVED_NAMES.contains(&name)
            || REMOVED_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix)))
}

/// Names of the variables that must not reach a child `claude`, given the
/// current environment. Empty unless the environment shows an agent host.
pub fn vars_to_remove<I, K, V>(vars: I) -> Vec<OsString>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<OsString>,
    V: Into<OsString>,
{
    let names: Vec<OsString> = vars.into_iter().map(|(name, _)| name.into()).collect();
    let nested = names
        .iter()
        .any(|name| NESTED_MARKERS.contains(&normalized(name).as_str()));
    if !nested {
        return Vec::new();
    }
    names
        .into_iter()
        .filter(|name| is_host_control(&normalized(name)))
        .collect()
}

/// The environment a child `claude` should get: `vars` without host control
/// variables when nested, unchanged otherwise.
pub fn scrubbed<I, K, V>(vars: I) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<OsString>,
    V: Into<OsString>,
{
    let vars: Vec<(OsString, OsString)> = vars
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()))
        .collect();
    let removed = vars_to_remove(vars.iter().map(|(name, value)| (name, value)));
    vars.into_iter()
        .filter(|(name, _)| !removed.contains(name))
        .collect()
}

/// Removes host control variables of the current process environment from `command`.
pub fn apply_clean_env(command: &mut Command) {
    for name in vars_to_remove(std::env::vars_os()) {
        command.env_remove(name);
    }
}

/// The variables of `vars` whose names are in `keep`, compared without regard to
/// case as Windows does. Everything else is left out.
pub fn kept_only<I, K, V>(vars: I, keep: &[OsString]) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<OsString>,
    V: Into<OsString>,
{
    let keep: Vec<String> = keep.iter().map(|name| normalized(name)).collect();
    vars.into_iter()
        .map(|(name, value)| (name.into(), value.into()))
        .filter(|(name, _)| keep.contains(&normalized(name)))
        .collect()
}

/// Gives `command` only the variables of the current process environment named in
/// `keep`: the environment is cleared first, so nothing else is inherited.
pub fn apply_kept_only(command: &mut Command, keep: &[OsString]) {
    command.env_clear();
    command.envs(kept_only(std::env::vars_os(), keep));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(vars: &[(&str, &str)]) -> Vec<String> {
        scrubbed(vars.iter().copied())
            .into_iter()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn outside_a_host_everything_is_kept() {
        let vars = [
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("ANTHROPIC_BASE_URL", "x"),
            ("PATH", "p"),
        ];
        assert_eq!(
            names(&vars),
            vec!["CLAUDE_CODE_USE_BEDROCK", "ANTHROPIC_BASE_URL", "PATH"]
        );
    }

    #[test]
    fn nested_by_claudecode_removes_exact_names_and_prefixes() {
        let vars = [
            ("CLAUDECODE", "1"),
            ("CLAUDE_PID", "1"),
            ("CLAUDE_EFFORT", "high"),
            ("ANTHROPIC_BASE_URL", "x"),
            ("MCP_SERVER_CONNECTION_BATCH_SIZE", "1"),
            ("MCP_CONNECTION_NONBLOCKING", "1"),
            ("CLAUDE_CODE_SESSION_ID", "s"),
            ("CLAUDE_AGENT_SDK_VERSION", "1"),
            ("CLAUDE_PREVIEW_CLASSIFIER_FLOOR", "1"),
            ("PATH", "p"),
        ];
        assert_eq!(names(&vars), vec!["PATH"]);
    }

    #[test]
    fn nested_by_entrypoint_alone_also_scrubs() {
        let vars = [("CLAUDE_CODE_ENTRYPOINT", "sdk-ts"), ("CLAUDE_PID", "1")];
        assert!(names(&vars).is_empty());
    }

    #[test]
    fn config_dir_is_always_kept() {
        let vars = [("CLAUDECODE", "1"), ("CLAUDE_CONFIG_DIR", "c")];
        assert_eq!(names(&vars), vec!["CLAUDE_CONFIG_DIR"]);
    }

    #[test]
    fn unrelated_variables_with_similar_names_are_kept() {
        let vars = [
            ("CLAUDECODE", "1"),
            ("ANTHROPIC_API_KEY", "k"),
            ("MCP_TIMEOUT", "5"),
            ("CLAUDE_HOME", "h"),
        ];
        assert_eq!(
            names(&vars),
            vec!["ANTHROPIC_API_KEY", "MCP_TIMEOUT", "CLAUDE_HOME"]
        );
    }

    #[test]
    fn names_are_matched_case_insensitively() {
        let vars = [("ClaudeCode", "1"), ("claude_code_session_id", "s")];
        assert!(names(&vars).is_empty());
    }

    #[test]
    fn kept_only_matches_names_without_regard_to_case() {
        let vars = [("Path", "p"), ("systemroot", "s"), ("OPENAI_API_KEY", "k")];
        let kept = kept_only(vars, &["PATH".into(), "SystemRoot".into()]);
        let names: Vec<_> = kept.iter().map(|(name, _)| name.to_owned()).collect();
        assert_eq!(names, ["Path", "systemroot"]);
    }

    #[test]
    fn apply_kept_only_sets_only_the_kept_names() {
        let mut command = crate::process::command("claude");
        apply_kept_only(&mut command, &["path".into()]);
        let set: Vec<(String, Option<OsString>)> = command
            .get_envs()
            .map(|(name, value)| (normalized(name), value.map(OsStr::to_owned)))
            .collect();
        assert_eq!(set, [("PATH".to_owned(), std::env::var_os("PATH"))]);
        assert!(std::env::var_os("PATH").is_some());
    }

    #[test]
    fn apply_clean_env_removes_what_vars_to_remove_reports() {
        let mut command = crate::process::command("claude");
        apply_clean_env(&mut command);
        let removed: Vec<OsString> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_owned())
            .collect();
        let mut expected = vars_to_remove(std::env::vars_os());
        let mut removed_sorted = removed;
        expected.sort();
        removed_sorted.sort();
        assert_eq!(removed_sorted, expected);
    }
}

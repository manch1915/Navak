//! A health check of the local `claude` installation: where it is, which
//! version it is and whether the user is logged in.
//!
//! Privacy: `claude auth status` also prints the account e-mail, organisation
//! name and ids. Only `loggedIn`, `authMethod` and `subscriptionType` are
//! deserialized, and command errors never carry the CLI's output, so those
//! values are never stored or logged.

use std::path::{Path, PathBuf};
use std::process::Output;

use serde::{Deserialize, Serialize};

use super::env::apply_clean_env;
use super::locate::locate;
use crate::{Error, Result};

/// Login state as reported by `claude auth status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatus {
    /// Whether a usable login exists.
    pub logged_in: bool,
    /// How the CLI authenticates, e.g. `claude.ai`.
    #[serde(default)]
    pub auth_method: Option<String>,
    /// Subscription plan, e.g. `max`, when logged in with a subscription.
    #[serde(default)]
    pub subscription_type: Option<String>,
}

/// What [`doctor`] found. Checks that failed leave their field empty and add a
/// line to `problems`, so one broken check does not hide the others.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DoctorReport {
    /// The executable that was checked.
    pub executable: PathBuf,
    /// CLI version, e.g. `2.1.302`.
    pub version: Option<String>,
    /// Login state.
    pub auth: Option<AuthStatus>,
    /// Human-readable descriptions of the checks that failed.
    pub problems: Vec<String>,
}

/// Locates `claude` and checks its version and login state.
///
/// Runs `claude --version` and `claude auth status`; neither uses the model.
/// Host control variables are scrubbed first (see [`super::env`]), which is
/// exactly the situation when Navak is started from inside an agent session.
///
/// # Errors
/// Fails only when the executable cannot be located; failures of the
/// individual checks are reported in [`DoctorReport::problems`].
pub fn doctor(explicit: Option<&Path>) -> Result<DoctorReport> {
    let executable = locate(explicit)?;
    let mut problems = Vec::new();

    let version = keep(run_version(&executable), &mut problems);
    let auth = keep(run_auth_status(&executable), &mut problems);

    Ok(DoctorReport {
        executable,
        version,
        auth,
        problems,
    })
}

/// The value of a passed check; a failed check is recorded as a problem instead.
fn keep<T>(check: Result<T>, problems: &mut Vec<String>) -> Option<T> {
    match check {
        Ok(value) => Some(value),
        Err(err) => {
            problems.push(err.to_string());
            None
        }
    }
}

/// Extracts the version from `claude --version` output, e.g. `2.1.302 (Claude Code)`.
///
/// # Errors
/// [`Error::VersionOutput`] when the first word is not a dotted number.
pub fn parse_version(output: &str) -> Result<String> {
    let first = output.split_whitespace().next().unwrap_or_default();
    let looks_like_version = first.contains('.')
        && first.starts_with(|c: char| c.is_ascii_digit())
        && first
            .split(['.', '-', '+'])
            .next()
            .is_some_and(|major| major.chars().all(|c| c.is_ascii_digit()));
    if looks_like_version {
        Ok(first.to_owned())
    } else {
        Err(Error::VersionOutput(
            output.trim().chars().take(80).collect(),
        ))
    }
}

/// Reads the login state from `claude auth status` JSON output.
///
/// # Errors
/// [`Error::AuthStatusOutput`] when the output is not JSON with `loggedIn`.
pub fn parse_auth_status(output: &str) -> Result<AuthStatus> {
    serde_json::from_str(output.trim()).map_err(Error::AuthStatusOutput)
}

fn run(executable: &Path, args: &[&str]) -> Result<Output> {
    let mut command = crate::process::command(executable);
    command.args(args);
    apply_clean_env(&mut command);
    command.output().map_err(|source| Error::Spawn {
        program: executable.to_path_buf(),
        source,
    })
}

fn command_failed(args: &[&str], output: &Output) -> Error {
    Error::CommandFailed {
        command: format!("claude {}", args.join(" ")),
        status: output.status.to_string(),
    }
}

fn run_version(executable: &Path) -> Result<String> {
    let args = ["--version"];
    let output = run(executable, &args)?;
    if !output.status.success() {
        return Err(command_failed(&args, &output));
    }
    parse_version(&String::from_utf8_lossy(&output.stdout))
}

fn run_auth_status(executable: &Path) -> Result<AuthStatus> {
    let args = ["auth", "status"];
    let output = run(executable, &args)?;
    // A logged-out CLI may exit non-zero yet still print valid JSON, so the
    // output decides; the exit code only matters when there is nothing to read.
    match parse_auth_status(&String::from_utf8_lossy(&output.stdout)) {
        Ok(status) => Ok(status),
        Err(_) if !output.status.success() => Err(command_failed(&args, &output)),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_first_word_of_output() {
        assert_eq!(parse_version("2.1.302 (Claude Code)\n").unwrap(), "2.1.302");
    }

    #[test]
    fn version_with_prerelease_suffix_is_kept_whole() {
        assert_eq!(parse_version("2.2.0-beta.1").unwrap(), "2.2.0-beta.1");
    }

    #[test]
    fn non_version_output_is_rejected() {
        assert!(matches!(
            parse_version("error: unknown option"),
            Err(Error::VersionOutput(_))
        ));
    }

    #[test]
    fn empty_version_output_is_rejected() {
        assert!(parse_version("").is_err());
    }

    #[test]
    fn auth_status_reads_only_the_three_public_fields() {
        let json = r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty",
            "email":"someone@example.com","orgId":"o","orgName":"Org","subscriptionType":"max"}"#;
        assert_eq!(
            parse_auth_status(json).unwrap(),
            AuthStatus {
                logged_in: true,
                auth_method: Some("claude.ai".into()),
                subscription_type: Some("max".into()),
            }
        );
    }

    #[test]
    fn serialized_auth_status_never_contains_account_details() {
        let json = r#"{"loggedIn":true,"email":"someone@example.com","orgName":"Org"}"#;
        let status = parse_auth_status(json).unwrap();
        let out = serde_json::to_string(&status).unwrap();
        assert!(!out.contains('@') && !out.contains("Org"));
    }

    #[test]
    fn logged_out_status_has_no_plan() {
        let status = parse_auth_status(r#"{"loggedIn":false}"#).unwrap();
        assert_eq!(
            status,
            AuthStatus {
                logged_in: false,
                auth_method: None,
                subscription_type: None,
            }
        );
    }

    #[test]
    fn auth_status_without_logged_in_is_rejected() {
        assert!(matches!(
            parse_auth_status(r#"{"authMethod":"x"}"#),
            Err(Error::AuthStatusOutput(_))
        ));
    }

    #[test]
    #[ignore = "runs the real claude CLI (version and auth status only, no model usage)"]
    fn live_doctor_reports_version_and_auth() {
        let report = doctor(None).unwrap();
        assert!(
            report.problems.is_empty(),
            "problems: {:?}",
            report.problems
        );
        assert!(report.version.is_some() && report.auth.is_some());
    }
}

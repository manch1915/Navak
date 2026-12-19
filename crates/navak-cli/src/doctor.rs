//! `navak doctor`: a health check of the local Claude Code installation.

use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;

use navak_agents::claude::{DoctorReport, doctor};

/// Runs the check, prints it and returns the process exit code.
///
/// Missing CLI or no login is a failure (exit code 1). Only the fields of
/// [`DoctorReport`] are printed, which never include e-mail or organisation.
pub(crate) fn run(explicit: Option<&Path>, json: bool) -> anyhow::Result<ExitCode> {
    let report = match doctor(explicit) {
        Ok(report) => report,
        Err(err) => {
            if json {
                println!("{}", serde_json::json!({ "error": err.to_string() }));
            } else {
                println!("claude: {err}");
            }
            return Ok(ExitCode::FAILURE);
        }
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", render(&report));
    }
    Ok(if healthy(&report) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Usable means: version known and logged in.
pub(crate) fn healthy(report: &DoctorReport) -> bool {
    report.version.is_some() && report.auth.as_ref().is_some_and(|auth| auth.logged_in)
}

/// The human-readable report.
pub(crate) fn render(report: &DoctorReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "executable: {}", report.executable.display());
    let _ = writeln!(
        out,
        "version:    {}",
        report.version.as_deref().unwrap_or("unknown")
    );
    let login = match &report.auth {
        None => "unknown".to_owned(),
        Some(auth) if !auth.logged_in => "not logged in".to_owned(),
        Some(auth) => {
            let mut parts = vec!["logged in".to_owned()];
            parts.extend(auth.auth_method.iter().map(|m| format!("via {m}")));
            parts.extend(
                auth.subscription_type
                    .iter()
                    .map(|plan| format!("plan {plan}")),
            );
            parts.join(", ")
        }
    };
    let _ = writeln!(out, "login:      {login}");
    if report.problems.is_empty() {
        let _ = writeln!(out, "problems:   none");
    } else {
        let _ = writeln!(out, "problems:");
        for problem in &report.problems {
            let _ = writeln!(out, "  - {problem}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use navak_agents::claude::AuthStatus;

    use super::*;

    fn report(logged_in: bool) -> DoctorReport {
        DoctorReport {
            executable: PathBuf::from("claude.exe"),
            version: Some("2.1.302".into()),
            auth: Some(AuthStatus {
                logged_in,
                auth_method: Some("claude.ai".into()),
                subscription_type: Some("max".into()),
            }),
            problems: Vec::new(),
        }
    }

    #[test]
    fn logged_in_report_shows_method_and_plan() {
        assert!(render(&report(true)).contains("login:      logged in, via claude.ai, plan max"));
    }

    #[test]
    fn logged_out_report_is_unhealthy() {
        assert!(!healthy(&report(false)));
    }

    #[test]
    fn logged_in_report_is_healthy() {
        assert!(healthy(&report(true)));
    }

    #[test]
    fn problems_are_listed() {
        let mut broken = report(true);
        broken.auth = None;
        broken
            .problems
            .push("`claude auth status` exited with 1".into());
        let text = render(&broken);
        assert!(text.contains("login:      unknown") && text.contains("  - `claude auth status`"));
    }
}

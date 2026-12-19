//! `navak review`: the review of a session's diff by two agents, for checking the
//! engine's `reviews.*` methods by hand.

use std::fmt::Write as _;
use std::process::ExitCode;

use anyhow::bail;
use navak_core::model::AgentKind;
use navak_ipc::{
    Client, Event, ReviewDiff, ReviewEstimate, ReviewEstimateQuery, ReviewReport, ReviewState,
    Verdict,
};

use crate::args::ReviewArgs;
use crate::commands::{print_json, resolve};

fn agent(text: &str) -> anyhow::Result<AgentKind> {
    match text {
        "claude" => Ok(AgentKind::Claude),
        "codex" => Ok(AgentKind::Codex),
        other => bail!("unknown agent {other:?}: claude or codex"),
    }
}

fn agent_name(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => "Claude Code",
        AgentKind::Codex => "Codex",
        AgentKind::Other(id) => id.as_str(),
    }
}

/// `navak review <session> [--yes]`.
pub(crate) async fn review(client: &Client, args: ReviewArgs) -> anyhow::Result<ExitCode> {
    let target = match args.target.as_str() {
        "unstaged" => ReviewDiff::Unstaged,
        "staged" => ReviewDiff::Staged,
        "base" => ReviewDiff::Base,
        other => bail!("unknown target {other:?}: unstaged, staged or base"),
    };
    let session = resolve(client, &args.id).await?;
    let estimate = client
        .review_estimate(ReviewEstimateQuery {
            provider: None,
            session_id: session.id.clone(),
            target: Some(target),
            base: args.base,
            agent_a: args.first.as_deref().map(agent).transpose()?,
            agent_b: None,
            timeout_seconds: args.timeout,
        })
        .await?;
    if !args.yes {
        if args.json {
            print_json(&estimate)?;
        } else {
            print!("{}", estimate_text(&estimate));
            println!("Run it with --yes.");
        }
        return Ok(ExitCode::SUCCESS);
    }
    if !args.json {
        print!("{}", estimate_text(&estimate));
    }
    // Subscribed before the start, so the end cannot be missed.
    let mut events = client.events();
    client.subscribe(Some(session.id.clone())).await?;
    let started = client.review_start(estimate.estimate_id.clone()).await?;
    let id = started.run.id.clone();
    if !args.json {
        eprintln!("review {id} started; Ctrl+C leaves it running");
    }
    let mut ended = started.run.state.is_finished();
    while !ended {
        let Some(event) = events.next().await else {
            bail!("the engine closed the connection");
        };
        match event {
            Event::ReviewProgress(progress) if progress.run_id == id && !args.json => {
                eprintln!(
                    "step {} ({} findings so far)",
                    progress.stage.as_str(),
                    progress.findings
                );
            }
            Event::ReviewDone { run } if run.id == id => ended = true,
            _ => {}
        }
    }
    let report = client.review(id).await?;
    if args.json {
        print_json(&report)?;
    } else {
        print!("{}", report_text(&report));
    }
    Ok(match report.run.state {
        ReviewState::Done => ExitCode::SUCCESS,
        _ => ExitCode::from(1),
    })
}

/// What the estimate says, for a person to confirm.
pub(crate) fn estimate_text(estimate: &ReviewEstimate) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Review by {} (finds) and {} (checks): {} file(s), {} characters of diff.",
        agent_name(estimate.agent_a),
        agent_name(estimate.agent_b),
        estimate.files,
        estimate.diff_chars
    );
    let _ = writeln!(
        out,
        "Up to {} agent turns, roughly {} tokens of the subscriptions, at most {} s each.",
        estimate.turns, estimate.approx_tokens, estimate.timeout_seconds
    );
    if estimate.redacted > 0 {
        let _ = writeln!(
            out,
            "{} value(s) that look like secrets go to the agents masked.",
            estimate.redacted
        );
    }
    out
}

fn verdict_word(verdict: Option<Verdict>) -> &'static str {
    match verdict {
        Some(Verdict::Valid) => "VALID",
        Some(Verdict::Invalid) => "INVALID",
        Some(Verdict::Unclear) => "UNCLEAR",
        None => "-",
    }
}

/// The report as a table: finding → verdict → evidence, open ones marked.
pub(crate) fn report_text(report: &ReviewReport) -> String {
    let run = &report.run;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "\nReview {}: {:?}; {} finding(s), {} confirmed, {} to check.",
        run.id, run.state, run.findings, run.confirmed, run.needs_check
    );
    for finding in &report.findings {
        let _ = writeln!(
            out,
            "\n{} {}:{} [{:?}]{}",
            finding.id,
            finding.file,
            finding.line,
            finding.severity,
            if finding.needs_check {
                "  needs check"
            } else {
                ""
            }
        );
        let _ = writeln!(out, "  scenario:  {}", finding.scenario);
        let _ = writeln!(out, "  reproduce: {}", finding.reproduce);
        let _ = writeln!(
            out,
            "  verdict:   {} ({:?})",
            verdict_word(finding.verdict),
            finding.status
        );
        if let Some(evidence) = &finding.evidence {
            let _ = writeln!(out, "  evidence:  {evidence}");
        }
    }
    for note in &run.notes {
        let _ = writeln!(
            out,
            "note: agent {:?}, step {}: {:?} x{}",
            note.side,
            note.stage.as_str(),
            note.kind,
            note.count
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use navak_core::model::SessionId;
    use navak_core::review_run::{
        FindingStatus, NoteKind, ReviewFinding, ReviewNote, ReviewRun, ReviewSide, ReviewStage,
        Severity,
    };

    use super::*;

    #[test]
    fn the_report_should_show_each_finding_with_its_verdict_and_evidence() {
        let report = ReviewReport {
            run: ReviewRun {
                provider: None,
                id: "r1".to_owned(),
                session_id: SessionId("s1".to_owned()),
                target: ReviewDiff::Unstaged,
                base: None,
                agent_a: AgentKind::Claude,
                agent_b: AgentKind::Codex,
                state: ReviewState::Partial,
                stage: ReviewStage::Done,
                files: 1,
                diff_chars: 10,
                findings: 1,
                confirmed: 1,
                needs_check: 0,
                notes: vec![ReviewNote {
                    side: ReviewSide::B,
                    stage: ReviewStage::Verify,
                    kind: NoteKind::TimedOut,
                    count: 1,
                }],
                created_at: 0,
                finished_at: Some(1),
            },
            findings: vec![ReviewFinding {
                id: "A1".to_owned(),
                side: ReviewSide::A,
                file: "src/lib.rs".to_owned(),
                line: 2,
                severity: Severity::High,
                scenario: "divides by zero".to_owned(),
                reproduce: "mean(&[])".to_owned(),
                verdict: Some(Verdict::Valid),
                evidence: Some("src/lib.rs:2".to_owned()),
                status: FindingStatus::Confirmed,
                needs_check: false,
            }],
        };

        let text = report_text(&report);

        for part in [
            "Review r1: Partial; 1 finding(s), 1 confirmed, 0 to check.",
            "A1 src/lib.rs:2 [High]\n",
            "verdict:   VALID (Confirmed)",
            "evidence:  src/lib.rs:2",
            "note: agent B, step verify: TimedOut x1",
        ] {
            assert!(text.contains(part), "missing {part:?} in\n{text}");
        }
    }
}

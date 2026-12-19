//! What the card says of how an approved entry went, worked out from the
//! entry alone and without GPUI: the engine runs an approved entry itself
//! and writes what came of it into [`OutboxEntry::result`] (protocol 1.22).
//! The view only draws what [`outcome`] and [`describe`] return.
//!
//! A failed entry leaves `failed` only by the owner's retry (`outbox.retry`,
//! protocol 1.28, see [`super::Outbox::press_retry`]); the advice here says
//! what to check before that, and what to do with an engine that has none.

use navak_ipc::{OutboxCheck, OutboxEntry, OutboxFailure, OutboxState};

use super::strings::OutboxStrings;
use super::visible;

/// Where an approved entry stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Approved; the engine has not started it yet.
    Approved,
    /// The engine is running it now.
    Sending,
    /// It went out.
    Sent,
    /// It did not go, or whether it went is unknown.
    Failed(OutboxFailure),
}

/// Whether anything ran, and how it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ran {
    /// No result yet.
    Unknown,
    /// The engine refused before starting anything, or could not start it.
    Nothing,
    /// The command ended with this code.
    Exited(i32),
    /// The command was stopped before it ended (out of time).
    Stopped,
    /// A call of an MCP tool reached its server and the server answered
    /// (protocol 1.29).
    Answered,
    /// A call of an MCP tool went to its server, but no answer came: it may
    /// have gone out (protocol 1.29).
    NoAnswer,
}

/// The tail of what the command printed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    /// As it may be drawn: line ends made plain, invisible characters
    /// shown. Nothing else is changed: the engine masked secrets already.
    pub text: String,
    /// The command printed more than the tail holds.
    pub cut: bool,
}

/// What the card shows of an entry past its approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Where it stands.
    pub phase: Phase,
    /// How the engine checked it, once it ran.
    pub check: Option<OutboxCheck>,
    /// Whether and how it ran.
    pub ran: Ran,
    /// How long the attempt took, checks included.
    pub duration_ms: Option<u64>,
    /// What it printed, or the server answered; `None` when nothing ran.
    pub output: Option<Output>,
    /// A call of an MCP tool, not a command (protocol 1.29).
    pub mcp: bool,
    /// The id the server gave what it sent, made visible (protocol 1.29).
    pub sent_id: Option<String>,
}

impl Outcome {
    /// Whether there is output to unfold.
    pub fn has_output(&self) -> bool {
        self.output.is_some()
    }
}

/// The outcome of `entry`, or `None` for an entry that was never approved
/// (waiting, rejected, expired) or is in a state this build does not know.
pub fn outcome(entry: &OutboxEntry) -> Option<Outcome> {
    with_result(entry, entry.result.as_ref())
}

pub(super) fn with_result(
    entry: &OutboxEntry,
    result: Option<&navak_ipc::OutboxResult>,
) -> Option<Outcome> {
    let phase = match entry.state {
        OutboxState::Approved => Phase::Approved,
        OutboxState::Sending => Phase::Sending,
        OutboxState::Sent => Phase::Sent,
        // No reason, or one of a later engine: both read as "unknown".
        OutboxState::Failed => Phase::Failed(entry.failure.unwrap_or(OutboxFailure::Other)),
        OutboxState::Pending
        | OutboxState::Rejected
        | OutboxState::Expired
        | OutboxState::Other => return None,
    };
    let mcp = entry.mcp.is_some();
    let remote = mcp || entry.class == navak_core::outbox::ARTIFACT_PUBLISH_CLASS;
    let Some(result) = result else {
        return Some(Outcome {
            phase,
            check: None,
            ran: Ran::Unknown,
            duration_ms: None,
            output: None,
            mcp,
            sent_id: None,
        });
    };
    let refused_first = matches!(phase, Phase::Failed(failure) if failure.nothing_ran());
    let ran = match (result.exit_code, phase) {
        _ if refused_first => Ran::Nothing,
        // A call has no exit code: it was answered or it was not.
        (
            _,
            Phase::Failed(
                OutboxFailure::TimedOut
                | OutboxFailure::Interrupted
                | OutboxFailure::OutcomeUnknown,
            ),
        ) if remote => Ran::NoAnswer,
        _ if remote => Ran::Answered,
        (Some(code), _) => Ran::Exited(code),
        (None, Phase::Failed(OutboxFailure::TimedOut)) => Ran::Stopped,
        // Interrupted: the engine stopped while it ran.
        (None, Phase::Failed(OutboxFailure::Interrupted)) => Ran::Stopped,
        // No code and not stopped: it could not be started.
        (None, _) => Ran::Nothing,
    };
    let output = (ran != Ran::Nothing || !result.output_tail.is_empty()).then(|| Output {
        text: output_text(&result.output_tail),
        cut: result.output_cut,
    });
    let sent_id = result
        .sent_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .map(visible);
    Some(Outcome {
        phase,
        check: (ran != Ran::Nothing).then_some(result.check),
        ran,
        duration_ms: Some(result.duration_ms),
        output,
        mcp,
        sent_id,
    })
}

/// Output as the card draws it: `\r\n` and a lone `\r` end a line, every
/// other control, direction or zero-width character becomes visible.
pub fn output_text(tail: &str) -> String {
    visible(&tail.replace("\r\n", "\n").replace('\r', "\n"))
}

/// The position of `check` in [`OutboxStrings::checks`].
pub fn check_index(check: OutboxCheck) -> usize {
    match check {
        OutboxCheck::RemoteMatches => 0,
        OutboxCheck::RemoteDiffers => 1,
        OutboxCheck::ExitCode => 2,
        OutboxCheck::NotChecked => 3,
        OutboxCheck::Other => 4,
        OutboxCheck::ServerId => 5,
        OutboxCheck::ToolResult => 6,
        OutboxCheck::UploadAccepted => 7,
    }
}

/// The position of `failure` in [`OutboxStrings::advice`]. A call of an MCP
/// tool (`mcp`) that failed at its server reads apart from a command that did.
pub fn advice_index(failure: OutboxFailure, mcp: bool) -> usize {
    match failure {
        OutboxFailure::SendFailed if mcp => 13,
        OutboxFailure::TimedOut if mcp => 14,
        OutboxFailure::Interrupted => 0,
        OutboxFailure::SendFailed => 1,
        OutboxFailure::TimedOut => 2,
        OutboxFailure::ClassChanged => 3,
        OutboxFailure::FolderMissing => 4,
        OutboxFailure::ShellUnknown => 5,
        OutboxFailure::ShellMissing => 6,
        OutboxFailure::Unsupported => 7,
        OutboxFailure::NotVerified => 8,
        OutboxFailure::Other => 9,
        OutboxFailure::ToolChanged => 10,
        OutboxFailure::ServerUnavailable => 11,
        OutboxFailure::OutcomeUnknown => 12,
        OutboxFailure::TargetChanged => 15,
        OutboxFailure::DeniedByRule => 16,
    }
}

/// The outcome in words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutcomeText {
    /// What is happening now (approved, sending), or `None` once it ended.
    pub progress: Option<&'static str>,
    /// How it was checked.
    pub check: Option<&'static str>,
    /// What to do next, for a failure.
    pub advice: Option<&'static str>,
    /// Whether it ran, its exit code and how long it took.
    pub facts: Vec<String>,
    /// «Sent, id: …» of a call whose server named what it sent.
    pub sent_id: Option<String>,
}

/// The words of `outcome`.
pub fn describe(s: &OutboxStrings, outcome: &Outcome) -> OutcomeText {
    let progress = match outcome.phase {
        Phase::Approved => Some(s.approved_note),
        Phase::Sending => Some(s.sending_note),
        Phase::Sent | Phase::Failed(_) => None,
    };
    let advice = match outcome.phase {
        Phase::Failed(failure) => Some(s.advice[advice_index(failure, outcome.mcp)]),
        _ => None,
    };
    let mut facts = Vec::new();
    match outcome.ran {
        Ran::Unknown => {}
        Ran::Nothing => facts.push(s.nothing_ran.to_owned()),
        Ran::Exited(code) => facts.push(s.exit_code.replace("{code}", &code.to_string())),
        Ran::Stopped => facts.push(s.stopped.to_owned()),
        Ran::Answered => facts.push(s.answered.to_owned()),
        Ran::NoAnswer => facts.push(s.no_answer.to_owned()),
    }
    if let Some(ms) = outcome.duration_ms {
        facts.push(s.took.replace("{s}", &seconds(s, ms)));
    }
    OutcomeText {
        progress,
        check: outcome.check.map(|check| s.checks[check_index(check)]),
        advice,
        facts,
        sent_id: outcome
            .sent_id
            .as_ref()
            .map(|id| s.sent_id.replace("{id}", id)),
    }
}

/// Milliseconds as seconds with one decimal, in the language's separator.
fn seconds(s: &OutboxStrings, ms: u64) -> String {
    format!("{}{}{}", ms / 1000, s.decimal, (ms % 1000) / 100)
}

#[cfg(test)]
mod tests {
    use navak_core::model::SessionId;
    use navak_ipc::{OutboxResult, TextSource};

    use super::*;
    use crate::i18n::Language;

    const FAILURES: [OutboxFailure; 12] = [
        OutboxFailure::TargetChanged,
        OutboxFailure::DeniedByRule,
        OutboxFailure::Interrupted,
        OutboxFailure::SendFailed,
        OutboxFailure::TimedOut,
        OutboxFailure::ClassChanged,
        OutboxFailure::FolderMissing,
        OutboxFailure::ShellUnknown,
        OutboxFailure::ShellMissing,
        OutboxFailure::Unsupported,
        OutboxFailure::NotVerified,
        OutboxFailure::Other,
    ];

    fn entry(state: OutboxState) -> OutboxEntry {
        OutboxEntry {
            id: "e1".to_owned(),
            session_id: SessionId("s1".to_owned()),
            class: "git_push".to_owned(),
            recipient: "origin".to_owned(),
            text: "git push origin main".to_owned(),
            source: TextSource::Agent,
            translation: None,
            idempotency_key: "k".to_owned(),
            state,
            cwd: Some("C:\\work".to_owned()),
            edited: false,
            revision: 0,
            failure: None,
            created_at: 1,
            decided_at: Some(2),
            finished_at: None,
            result: None,
            mcp: None,
        }
    }

    fn result(exit_code: Option<i32>, tail: &str, check: OutboxCheck) -> OutboxResult {
        OutboxResult {
            revision: 0,
            started_at: 3,
            duration_ms: 1_250,
            exit_code,
            output_tail: tail.to_owned(),
            output_cut: false,
            check,
            sent_id: None,
        }
    }

    fn failed(failure: Option<OutboxFailure>, result: Option<OutboxResult>) -> OutboxEntry {
        OutboxEntry {
            failure,
            result,
            ..entry(OutboxState::Failed)
        }
    }

    #[test]
    fn entries_never_approved_have_no_outcome() {
        for state in [
            OutboxState::Pending,
            OutboxState::Rejected,
            OutboxState::Expired,
            OutboxState::Other,
        ] {
            assert_eq!(outcome(&entry(state)), None, "{state:?}");
        }
    }

    #[test]
    fn an_entry_being_sent_says_so_and_has_nothing_to_unfold() {
        for language in [Language::English, Language::Russian] {
            let s = &language.strings().outbox;
            for (state, line) in [
                (OutboxState::Approved, s.approved_note),
                (OutboxState::Sending, s.sending_note),
            ] {
                let got = outcome(&entry(state)).expect("approved has an outcome");
                assert_eq!(got.ran, Ran::Unknown);
                assert!(!got.has_output());
                let text = describe(s, &got);
                assert_eq!(text.progress, Some(line));
                assert_eq!((text.check, text.advice), (None, None));
                assert!(text.facts.is_empty());
            }
        }
    }

    #[test]
    fn a_sent_push_says_it_was_matched_with_the_remote_branch() {
        let sent = OutboxEntry {
            result: Some(result(
                Some(0),
                "To github.com:o/r.git\n",
                OutboxCheck::RemoteMatches,
            )),
            ..entry(OutboxState::Sent)
        };
        let got = outcome(&sent).expect("sent has an outcome");
        assert_eq!(got.phase, Phase::Sent);
        assert_eq!(got.ran, Ran::Exited(0));
        let ru = describe(&Language::Russian.strings().outbox, &got);
        assert!(
            ru.check.is_some_and(|c| c.contains("удалённой веткой")),
            "{ru:?}"
        );
        assert_eq!(ru.advice, None);
        assert!(ru.facts.iter().any(|f| f.contains("0")), "{ru:?}");
        assert!(ru.facts.iter().any(|f| f.contains("1,2")), "{ru:?}");
        let en = describe(&Language::English.strings().outbox, &got);
        assert!(en.facts.iter().any(|f| f.contains("1.2")), "{en:?}");
    }

    #[test]
    fn every_check_reads_apart_in_both_languages() {
        for language in [Language::English, Language::Russian] {
            let s = &language.strings().outbox;
            let all: std::collections::BTreeSet<_> = s.checks.iter().collect();
            assert_eq!(all.len(), s.checks.len());
            for check in [
                OutboxCheck::RemoteMatches,
                OutboxCheck::RemoteDiffers,
                OutboxCheck::ExitCode,
                OutboxCheck::NotChecked,
                OutboxCheck::Other,
            ] {
                assert!(!s.checks[check_index(check)].is_empty());
            }
        }
    }

    #[test]
    fn every_failure_has_its_own_advice_in_both_languages() {
        for language in [Language::English, Language::Russian] {
            let s = &language.strings().outbox;
            let mut seen = std::collections::BTreeSet::new();
            for failure in FAILURES {
                let got = outcome(&failed(Some(failure), None)).expect("failed has an outcome");
                let text = describe(s, &got);
                let advice = text.advice.expect("a failure says what to do");
                assert!(!advice.is_empty() && !advice.contains('{'), "{failure:?}");
                assert!(seen.insert(advice), "{failure:?} repeats another advice");
            }
        }
    }

    #[test]
    fn a_failure_of_a_later_engine_reads_as_unknown_and_still_advises() {
        let s = &Language::Russian.strings().outbox;
        for reason in [None, Some(OutboxFailure::Other)] {
            let got = outcome(&failed(reason, None)).expect("failed has an outcome");
            assert_eq!(got.phase, Phase::Failed(OutboxFailure::Other));
            let advice = describe(s, &got).advice.unwrap_or_default();
            assert!(advice.contains("вручную"), "{advice}");
        }
    }

    #[test]
    fn a_refusal_before_running_says_nothing_ran_and_shows_no_output() {
        for failure in FAILURES.into_iter().filter(|f| f.nothing_ran()) {
            let got = outcome(&failed(
                Some(failure),
                Some(result(None, "", OutboxCheck::NotChecked)),
            ))
            .expect("failed has an outcome");
            assert_eq!(got.ran, Ran::Nothing, "{failure:?}");
            assert_eq!(got.check, None);
            assert!(!got.has_output());
            let s = &Language::English.strings().outbox;
            assert!(describe(s, &got).facts.contains(&s.nothing_ran.to_owned()));
        }
    }

    #[test]
    fn a_failed_send_shows_its_exit_code_and_output() {
        let got = outcome(&failed(
            Some(OutboxFailure::SendFailed),
            Some(result(
                Some(128),
                "fatal: could not read Username\r\n",
                OutboxCheck::ExitCode,
            )),
        ))
        .expect("failed has an outcome");
        assert_eq!(got.ran, Ran::Exited(128));
        assert_eq!(
            got.output.as_ref().map(|o| o.text.as_str()),
            Some("fatal: could not read Username\n")
        );
        let s = &Language::English.strings().outbox;
        assert!(describe(s, &got).facts.iter().any(|f| f.contains("128")));
    }

    #[test]
    fn a_command_that_ran_out_of_time_reads_as_stopped() {
        let got = outcome(&failed(
            Some(OutboxFailure::TimedOut),
            Some(result(None, "", OutboxCheck::NotChecked)),
        ))
        .expect("failed has an outcome");
        assert_eq!(got.ran, Ran::Stopped);
        // It ran: an empty tail is shown as "printed nothing", not hidden.
        assert_eq!(
            got.output,
            Some(Output {
                text: String::new(),
                cut: false
            })
        );
    }

    #[test]
    fn a_send_that_could_not_start_says_nothing_ran() {
        let got = outcome(&failed(
            Some(OutboxFailure::SendFailed),
            Some(result(None, "", OutboxCheck::NotChecked)),
        ))
        .expect("failed has an outcome");
        assert_eq!(got.ran, Ran::Nothing);
        assert!(!got.has_output());
    }

    #[test]
    fn output_keeps_its_words_and_shows_hidden_characters() {
        assert_eq!(
            output_text("a\r\nb\rc\u{202E}d\u{1B}[0m"),
            "a\nb\nc<U+202E>d<U+001B>[0m"
        );
        // A masked secret stays as the engine wrote it.
        assert_eq!(output_text("token ***\n"), "token ***\n");
    }

    fn call(mut entry: OutboxEntry) -> OutboxEntry {
        entry.class = "message".to_owned();
        entry.cwd = None;
        entry.mcp = Some(navak_ipc::OutboxMcp {
            server: "mail".to_owned(),
            tool: "send_email".to_owned(),
        });
        entry
    }

    #[test]
    fn a_sent_call_shows_the_servers_answer_and_the_id_of_what_it_sent() {
        let mut answer = result(None, "{\"id\":\"<m1@mail>\"}", OutboxCheck::ServerId);
        answer.sent_id = Some("<m1@mail>\u{200B}".to_owned());
        let sent = call(OutboxEntry {
            result: Some(answer),
            ..entry(OutboxState::Sent)
        });
        let got = outcome(&sent).expect("sent has an outcome");
        assert_eq!(got.ran, Ran::Answered);
        assert!(got.has_output(), "the server's answer unfolds");
        assert_eq!(got.sent_id.as_deref(), Some("<m1@mail><U+200B>"));
        for language in [Language::English, Language::Russian] {
            let s = &language.strings().outbox;
            let text = describe(s, &got);
            assert_eq!(text.check, Some(s.checks[5]));
            assert!(
                text.sent_id
                    .as_deref()
                    .is_some_and(|t| t.contains("<m1@mail>"))
            );
            assert!(text.facts.contains(&s.answered.to_owned()));
        }
        // An answer without an id.
        let plain = call(OutboxEntry {
            result: Some(result(None, "ok", OutboxCheck::ToolResult)),
            ..entry(OutboxState::Sent)
        });
        let got = outcome(&plain).expect("outcome");
        assert_eq!(got.sent_id, None);
        let s = &Language::English.strings().outbox;
        assert_eq!(describe(s, &got).check, Some(s.checks[6]));
    }

    #[test]
    fn every_failure_of_a_call_has_its_own_advice_in_both_languages() {
        let reasons = [
            OutboxFailure::ToolChanged,
            OutboxFailure::ServerUnavailable,
            OutboxFailure::OutcomeUnknown,
            OutboxFailure::SendFailed,
            OutboxFailure::TimedOut,
        ];
        for language in [Language::English, Language::Russian] {
            let s = &language.strings().outbox;
            let commands: std::collections::BTreeSet<_> = FAILURES
                .iter()
                .map(|f| s.advice[advice_index(*f, false)])
                .collect();
            let mut seen = std::collections::BTreeSet::new();
            for failure in reasons {
                let got = outcome(&call(failed(Some(failure), None))).expect("outcome");
                let advice = describe(s, &got).advice.expect("advice");
                assert!(!advice.contains('{'), "{failure:?}");
                assert!(seen.insert(advice), "{failure:?} repeats");
                assert!(
                    !commands.contains(advice),
                    "{failure:?} reads as a command's"
                );
            }
        }
        let ru = &Language::Russian.strings().outbox;
        let unknown =
            outcome(&call(failed(Some(OutboxFailure::OutcomeUnknown), None))).expect("outcome");
        assert!(
            describe(ru, &unknown)
                .advice
                .is_some_and(|a| a.contains("могло уйти"))
        );
        // A later engine's reason still advises, for a call too.
        let later = outcome(&call(failed(Some(OutboxFailure::Other), None))).expect("outcome");
        assert!(
            describe(ru, &later)
                .advice
                .is_some_and(|a| a.contains("вручную"))
        );
    }

    #[test]
    fn a_call_that_got_no_answer_says_it_may_have_gone() {
        for failure in [OutboxFailure::OutcomeUnknown, OutboxFailure::TimedOut] {
            let got = outcome(&call(failed(
                Some(failure),
                Some(result(None, "", OutboxCheck::NotChecked)),
            )))
            .expect("outcome");
            assert_eq!(got.ran, Ran::NoAnswer, "{failure:?}");
            assert!(failure.may_have_left());
            let s = &Language::English.strings().outbox;
            assert!(describe(s, &got).facts.contains(&s.no_answer.to_owned()));
        }
        // Refused before it went: nothing was sent.
        for failure in [OutboxFailure::ToolChanged, OutboxFailure::ServerUnavailable] {
            let got = outcome(&call(failed(
                Some(failure),
                Some(result(None, "", OutboxCheck::NotChecked)),
            )))
            .expect("outcome");
            assert_eq!(got.ran, Ran::Nothing, "{failure:?}");
            assert!(!got.has_output());
        }
    }

    #[test]
    fn a_cut_output_is_marked() {
        let mut cut = result(Some(1), "tail", OutboxCheck::ExitCode);
        cut.output_cut = true;
        let got = outcome(&failed(Some(OutboxFailure::SendFailed), Some(cut)))
            .expect("failed has an outcome");
        assert!(got.output.is_some_and(|o| o.cut));
    }
}

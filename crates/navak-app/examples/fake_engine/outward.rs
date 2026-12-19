//! The stand-in engine's outbox and checks of changes for the pictures of
//! those panels (`--outward 1`): three entries wait (a push, a letter
//! through an MCP server with its translation, a chat message), the
//! journal holds a sent push, a letter whose outcome is unknown and a
//! rejected pull request, and the session has two finished checks of its
//! changes. Made-up names, addresses and paths only.

use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{
    FindingStatus, NoteKind, OutboxActor, OutboxCheck, OutboxDetail, OutboxEntry, OutboxFailure,
    OutboxLogRecord, OutboxMcp, OutboxPage, OutboxQuery, OutboxResult, OutboxState, OutboxStep,
    ReviewDiff, ReviewEstimate, ReviewEstimateQuery, ReviewFinding, ReviewList, ReviewNote,
    ReviewReport, ReviewRun, ReviewSide, ReviewStage, ReviewState, ReviewsQuery, Severity,
    TextSource, Verdict,
};

use super::now_ms;

const MINUTE: i64 = 60_000;

fn base(n: u32, class: &str, recipient: &str, text: &str, ago_ms: i64) -> OutboxEntry {
    OutboxEntry {
        id: format!("out-{n}"),
        session_id: SessionId("fake-session".to_owned()),
        class: class.to_owned(),
        recipient: recipient.to_owned(),
        text: text.to_owned(),
        source: TextSource::Agent,
        translation: None,
        idempotency_key: format!("key-{n}"),
        state: OutboxState::Pending,
        cwd: None,
        edited: false,
        revision: 0,
        failure: None,
        created_at: now_ms() - ago_ms,
        decided_at: None,
        finished_at: None,
        result: None,
        mcp: None,
    }
}

fn pending() -> Vec<OutboxEntry> {
    let mut push = base(
        13,
        "git_push",
        "fix/reconnect → origin/main, 3 commits",
        "git push origin fix/reconnect:main",
        2 * MINUTE,
    );
    push.cwd = Some("D:\\work\\harbor-api".to_owned());
    push.source = TextSource::Owner;
    let mut letter = base(
        12,
        "message",
        "mira.kovac@example.org",
        "{\"to\":\"mira.kovac@example.org\",\"subject\":\"Weekly report\",\"body\":\"Hi Mira,\\n\\nReconnect is ready. All tests passed. I can show you on Monday.\\n\\nLev\"}",
        9 * MINUTE,
    );
    letter.mcp = Some(OutboxMcp {
        server: "mailer".to_owned(),
        tool: "send_email".to_owned(),
    });
    letter.source = TextSource::AgentMail;
    letter.translation = Some(
        "Мира, добрый день! Переподключение готово. Все тесты прошли. Могу показать в понедельник. Лев".to_owned(),
    );
    let mut chat = base(
        11,
        "message",
        "#harbor-releases",
        "{\"channel\":\"#harbor-releases\",\"text\":\"Version 2.3 is out: reconnect with a growing pause.\"}",
        26 * MINUTE,
    );
    chat.mcp = Some(OutboxMcp {
        server: "chat".to_owned(),
        tool: "post_message".to_owned(),
    });
    chat.edited = true;
    chat.revision = 2;
    vec![push, letter, chat]
}

fn journal() -> Vec<OutboxEntry> {
    let now = now_ms();
    let mut sent = base(
        10,
        "git_push",
        "main → origin/main, 1 commit",
        "git push origin main",
        3 * 60 * MINUTE,
    );
    sent.cwd = Some("D:\\work\\harbor-api".to_owned());
    sent.state = OutboxState::Sent;
    sent.decided_at = Some(now - 3 * 60 * MINUTE + MINUTE);
    sent.finished_at = Some(now - 3 * 60 * MINUTE + 2 * MINUTE);
    sent.result = Some(OutboxResult {
        revision: 0,
        started_at: now - 3 * 60 * MINUTE + MINUTE,
        duration_ms: 2_400,
        exit_code: Some(0),
        output_tail: "To example.org:harbor/harbor-api.git\n   4f1c2aa..9b03e7d  main -> main\n"
            .to_owned(),
        output_cut: false,
        check: OutboxCheck::RemoteMatches,
        sent_id: None,
    });
    let mut unsure = base(
        9,
        "message",
        "ops@example.org",
        "{\"to\":\"ops@example.org\",\"subject\":\"Окно работ в четверг\",\"body\":\"Коллеги, в четверг с 22:00 перезапускаем шлюз.\"}",
        5 * 60 * MINUTE,
    );
    unsure.mcp = Some(OutboxMcp {
        server: "mailer".to_owned(),
        tool: "send_email".to_owned(),
    });
    unsure.state = OutboxState::Failed;
    unsure.failure = Some(OutboxFailure::OutcomeUnknown);
    unsure.decided_at = Some(now - 5 * 60 * MINUTE + MINUTE);
    unsure.finished_at = Some(now - 5 * 60 * MINUTE + 2 * MINUTE);
    let mut rejected = base(
        8,
        "pull_request",
        "github: feat/backoff → main",
        "gh pr create --base main --head feat/backoff --title \"Backoff\"",
        26 * 60 * MINUTE,
    );
    rejected.state = OutboxState::Rejected;
    rejected.decided_at = Some(now - 26 * 60 * MINUTE + 3 * MINUTE);
    vec![sent, unsure, rejected]
}

/// `outbox.list`: the waiting entries, or the journal of decided ones.
pub(crate) fn outbox(query: &OutboxQuery) -> OutboxPage {
    let entries = if query.before.is_some() {
        Vec::new()
    } else if query.state == Some(OutboxState::Pending) {
        pending()
    } else if query.state.is_none() {
        journal()
    } else {
        Vec::new()
    };
    OutboxPage {
        entries,
        next_before: None,
    }
}

fn record(at: i64, actor: OutboxActor, step: OutboxStep, to: OutboxState) -> OutboxLogRecord {
    OutboxLogRecord {
        at,
        actor,
        telegram_user_id: None,
        step,
        from: None,
        to,
    }
}

/// `outbox.get`: an entry and its steps.
pub(crate) fn outbox_get(id: &str) -> Option<OutboxDetail> {
    let entry = pending()
        .into_iter()
        .chain(journal())
        .find(|entry| entry.id == id)?;
    let made = entry.created_at;
    let mut log = vec![record(
        made,
        OutboxActor::Engine,
        OutboxStep::Create,
        OutboxState::Pending,
    )];
    if entry.edited {
        log.push(record(
            made + MINUTE,
            OutboxActor::Owner,
            OutboxStep::Edit,
            OutboxState::Pending,
        ));
    }
    match entry.state {
        OutboxState::Sent => {
            log.push(record(
                made + MINUTE,
                OutboxActor::Owner,
                OutboxStep::Approve,
                OutboxState::Approved,
            ));
            log.push(record(
                made + 2 * MINUTE,
                OutboxActor::Engine,
                OutboxStep::Sent,
                OutboxState::Sent,
            ));
        }
        OutboxState::Failed => {
            log.push(record(
                made + MINUTE,
                OutboxActor::Owner,
                OutboxStep::Approve,
                OutboxState::Approved,
            ));
            log.push(record(
                made + 2 * MINUTE,
                OutboxActor::Engine,
                OutboxStep::Fail,
                OutboxState::Failed,
            ));
        }
        OutboxState::Rejected => log.push(record(
            made + 3 * MINUTE,
            OutboxActor::Owner,
            OutboxStep::Reject,
            OutboxState::Rejected,
        )),
        _ => {}
    }
    Some(OutboxDetail { entry, log })
}

fn run(id: &str, state: ReviewState, findings: u32, confirmed: u32, ago_ms: i64) -> ReviewRun {
    let now = now_ms();
    ReviewRun {
        id: id.to_owned(),
        session_id: SessionId("fake-session".to_owned()),
        target: ReviewDiff::Unstaged,
        base: None,
        agent_a: AgentKind::Claude,
        agent_b: AgentKind::Codex,
        provider: None,
        state,
        stage: ReviewStage::Done,
        files: 5,
        diff_chars: 7_420,
        findings,
        confirmed,
        needs_check: findings - confirmed,
        notes: Vec::new(),
        created_at: now - ago_ms,
        finished_at: Some(now - ago_ms + 4 * MINUTE),
    }
}

fn runs(session: Option<&SessionId>) -> Vec<ReviewRun> {
    let mut partial = run("rev-2", ReviewState::Partial, 1, 0, 26 * 60 * MINUTE);
    partial.notes = vec![ReviewNote {
        side: ReviewSide::B,
        stage: ReviewStage::Verify,
        kind: NoteKind::TimedOut,
        count: 1,
    }];
    let mut list = vec![run("rev-3", ReviewState::Done, 3, 1, 14 * MINUTE), partial];
    if let Some(session) = session {
        for run in &mut list {
            run.session_id = session.clone();
        }
    }
    list
}

/// `reviews.list`: two finished checks of the session's changes.
pub(crate) fn reviews_list(query: &ReviewsQuery) -> ReviewList {
    ReviewList {
        runs: runs(query.session_id.as_ref()),
    }
}

fn finding(
    id: &str,
    side: ReviewSide,
    place: (&str, u32),
    judged: (Severity, Option<Verdict>, FindingStatus),
    texts: (&str, &str, Option<&str>),
) -> ReviewFinding {
    ReviewFinding {
        id: id.to_owned(),
        side,
        file: place.0.to_owned(),
        line: place.1,
        severity: judged.0,
        scenario: texts.0.to_owned(),
        reproduce: texts.1.to_owned(),
        verdict: judged.1,
        evidence: texts.2.map(str::to_owned),
        status: judged.2,
        needs_check: judged.2 != FindingStatus::Confirmed,
    }
}

/// `reviews.get`: the report of a check.
pub(crate) fn reviews_get(id: &str) -> Option<ReviewReport> {
    let run = runs(None).into_iter().find(|run| run.id == id)?;
    let findings = vec![
        finding(
            "A1",
            ReviewSide::A,
            ("src/net/backoff.rs", 42),
            (
                Severity::High,
                Some(Verdict::Valid),
                FindingStatus::Confirmed,
            ),
            (
                "The pause doubles without a ceiling: after twelve failures the client waits over an hour before the next attempt.",
                "Stop the test server, leave the client for 15 minutes, start the server again: the client stays offline.",
                Some(
                    "The test `backoff_caps_at_thirty_seconds` fails on this diff: the twelfth pause is 4096 s.",
                ),
            ),
        ),
        finding(
            "A2",
            ReviewSide::A,
            ("src/net/reconnect.rs", 118),
            (
                Severity::Medium,
                Some(Verdict::Unclear),
                FindingStatus::Unclear,
            ),
            (
                "A reconnect that starts while the old socket still closes may send the greeting twice.",
                "Drop the link twice within 50 ms and watch the server log for two greetings.",
                Some(
                    "Could not reproduce in ten runs; the close and the dial share one lock in the new code.",
                ),
            ),
        ),
        finding(
            "B1",
            ReviewSide::B,
            ("tests/reconnect.rs", 7),
            (
                Severity::Low,
                Some(Verdict::Invalid),
                FindingStatus::Disputed,
            ),
            (
                "The new test sleeps for real time and will be slow on CI.",
                "Run the test suite and time `reconnect_after_drop`.",
                Some("The test uses the paused clock; it takes 3 ms."),
            ),
        ),
    ];
    let findings = findings.into_iter().take(run.findings as usize).collect();
    Some(ReviewReport { run, findings })
}

/// `reviews.estimate`: what a check of the session's changes would take.
pub(crate) fn reviews_estimate(query: &ReviewEstimateQuery) -> ReviewEstimate {
    ReviewEstimate {
        estimate_id: "est-1".to_owned(),
        session_id: query.session_id.clone(),
        target: query.target.unwrap_or(ReviewDiff::Unstaged),
        base: None,
        agent_a: AgentKind::Claude,
        agent_b: AgentKind::Codex,
        files: 5,
        diff_chars: 7_420,
        turns: 4,
        approx_tokens: 38_000,
        timeout_seconds: 900,
        redacted: 1,
        expires_at: now_ms() + 600_000,
        provider: None,
    }
}

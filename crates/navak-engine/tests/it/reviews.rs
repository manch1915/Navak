//! The review of a diff by two agents through a real engine: the fake Claude Code
//! (`fake_agent`) and the fake Codex (`fake_codex`) answer each step from a script file
//! next to their executables (`<exe>.review-<step>`).

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use common::{TestEnv, engine_exe, eventually, next_event, stderr, stdout};
use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{
    Client, ClientError, ErrorCode, Event, FindingStatus, NoteKind, ReviewDiff,
    ReviewEstimateQuery, ReviewReport, ReviewSide, ReviewStage, ReviewState, ReviewsQuery, Verdict,
};

/// A key the diff and an agent's finding carry; it must reach neither agent nor report.
pub(super) const KEY: &str = "ghp_TestOnly1TestOnly1TestOnly1TestOnly1";

fn git(cwd: &Path, args: &[&str]) {
    let output = navak_win::spawn::command("git")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A repository with `src/lib.rs` committed and a change to it not staged: the known
/// defect (a division by the length of a list that may be empty) on line 2.
pub(super) fn repository(env: &TestEnv) -> PathBuf {
    let repo = env.home().join("репо");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.invalid"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(
        repo.join("src").join("lib.rs"),
        "pub fn mean(v: &[i64]) -> i64 {\n    0\n}\n",
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    std::fs::write(
        repo.join("src").join("lib.rs"),
        format!(
            "pub fn mean(v: &[i64]) -> i64 {{\n    v.iter().sum::<i64>() / v.len() as i64\n}}\n\
             // token {KEY}\n"
        ),
    )
    .unwrap();
    repo
}

/// `fake_codex.exe`, copied into the test's home so its log is its own.
pub(super) fn fake_codex(env: &TestEnv, name: &str) -> PathBuf {
    let built = engine_exe()
        .parent()
        .unwrap()
        .join("examples")
        .join("fake_codex.exe");
    assert!(
        built.is_file(),
        "{} is missing; `cargo test --workspace` builds it",
        built.display()
    );
    // A name of its own: processes of other tests are told apart by it.
    let copy = env.home().join(format!("codex-{name}.exe"));
    std::fs::copy(&built, &copy).unwrap();
    copy
}

/// Writes the answer of `exe` for review step `step`.
fn script(exe: &Path, step: &str, text: &str) {
    std::fs::write(format!("{}.review-{step}", exe.display()), text).unwrap();
}

fn finding(file: &str, line: u32, scenario: &str) -> serde_json::Value {
    serde_json::json!({"id": "1", "file": file, "line": line, "severity": "high",
                       "scenario": scenario, "reproduce": "call mean(&[])"})
}

/// An engine with both fakes, a session in the repository, and its event stream.
pub(super) async fn setup(name: &str) -> (TestEnv, PathBuf, Client, SessionId, PathBuf) {
    let mut env = TestEnv::new(name);
    env.signed_in_test_profiles();
    let codex = fake_codex(&env, name);
    env.extra_env.push((
        navak_engine::CODEX_PATH_ENV.to_owned(),
        codex.display().to_string(),
    ));
    let repo = repository(&env);
    env.start_engine().await;
    let client = env.client().await;
    let mut new = env.new_session();
    new.cwd = repo.display().to_string();
    let session = client.create_session(new).await.unwrap();
    (env, codex, client, session.id, repo)
}

pub(super) fn query(session: &SessionId) -> ReviewEstimateQuery {
    ReviewEstimateQuery {
        provider: None,
        session_id: session.clone(),
        target: None,
        base: None,
        agent_a: None,
        agent_b: None,
        timeout_seconds: None,
    }
}

fn code<T: std::fmt::Debug>(result: Result<T, ClientError>) -> ErrorCode {
    match result {
        Err(ClientError::Rpc(err)) => err.code,
        other => panic!("expected an error from the engine, got {other:?}"),
    }
}

/// Waits for `review.done` of `run`; returns every event seen on the way.
async fn wait_done(events: &mut navak_ipc::EventStream, run: &str) -> Vec<Event> {
    let mut seen = Vec::new();
    next_event(events, &mut seen, |event| match event {
        Event::ReviewDone { run: done } if done.id == run => Some(()),
        _ => None,
    })
    .await;
    seen
}

fn stages(seen: &[Event], run: &str) -> Vec<ReviewStage> {
    seen.iter()
        .filter_map(|event| match event {
            Event::ReviewProgress(p) if p.run_id == run => Some(p.stage),
            _ => None,
        })
        .collect()
}

fn notes(report: &ReviewReport) -> Vec<(ReviewSide, ReviewStage, NoteKind, u32)> {
    let mut notes: Vec<_> = report
        .run
        .notes
        .iter()
        .map(|n| (n.side, n.stage, n.kind, n.count))
        .collect();
    notes.sort_by_key(|n| format!("{n:?}"));
    notes
}

fn read_log(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn all_logs(dir: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        text.push_str(&read_log(entry.path()));
    }
    text
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_review_should_run_both_rounds_and_report_each_finding_with_its_verdict() {
    let (env, codex, client, session, _repo) = setup("review-both").await;
    script(
        &env.fake,
        "find",
        &serde_json::json!({"findings": [
            finding("src/lib.rs", 2, "divides by zero on an empty list"),
            finding("src/elsewhere.rs", 1, "not in the diff"),
        ]})
        .to_string(),
    );
    script(
        &codex,
        "verify",
        &format!(
            "```json\n{}\n```",
            serde_json::json!({
                "verdicts": [{"finding_id": "A1", "verdict": "VALID",
                              "evidence": "src/lib.rs:2 divides by v.len()"}],
                "findings": [finding("src/lib.rs", 4, &format!("a token {KEY} is committed"))]
            })
        ),
    );
    script(
        &env.fake,
        "verify-added",
        &serde_json::json!({"verdicts": [
            {"finding_id": "B1", "verdict": "INVALID", "evidence": " "}
        ]})
        .to_string(),
    );
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let estimate = client.review_estimate(query(&session)).await.unwrap();
    let started = client
        .review_start(estimate.estimate_id.clone())
        .await
        .unwrap();
    let seen = wait_done(&mut events, &started.run.id).await;
    let again = client
        .review_start(estimate.estimate_id.clone())
        .await
        .unwrap();
    let report = client.review(started.run.id.clone()).await.unwrap();
    let listed = client
        .reviews(ReviewsQuery {
            session_id: Some(session.clone()),
            limit: None,
        })
        .await
        .unwrap();
    let sessions = client
        .list_sessions(navak_ipc::ListSessions::default())
        .await
        .unwrap()
        .sessions;

    assert_eq!(
        (
            estimate.agent_a,
            estimate.agent_b,
            estimate.files,
            estimate.turns,
            estimate.target,
            estimate.redacted
        ),
        (
            AgentKind::Claude,
            AgentKind::Codex,
            1,
            3,
            ReviewDiff::Unstaged,
            1
        )
    );
    assert!(estimate.approx_tokens > estimate.diff_chars / 4);
    assert!(!started.already_started);
    assert!(again.already_started, "a repeated start runs nothing new");
    assert_eq!(again.run.id, started.run.id);
    assert_eq!(
        stages(&seen, &started.run.id),
        [
            ReviewStage::Find,
            ReviewStage::Verify,
            ReviewStage::VerifyAdded
        ]
    );
    let rows: Vec<_> = report
        .findings
        .iter()
        .map(|f| {
            (
                f.id.as_str(),
                f.file.as_str(),
                f.line,
                f.verdict,
                f.status,
                f.needs_check,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "A1",
                "src/lib.rs",
                2,
                Some(Verdict::Valid),
                FindingStatus::Confirmed,
                false
            ),
            (
                "B1",
                "src/lib.rs",
                4,
                Some(Verdict::Unclear),
                FindingStatus::Unclear,
                true
            ),
        ]
    );
    assert_eq!(
        report.findings[0].evidence.as_deref(),
        Some("src/lib.rs:2 divides by v.len()")
    );
    assert_eq!(
        (
            report.run.state,
            report.run.confirmed,
            report.run.needs_check
        ),
        (ReviewState::Done, 1, 1)
    );
    assert_eq!(
        notes(&report),
        [
            (ReviewSide::A, ReviewStage::Find, NoteKind::OutsideDiff, 1),
            (
                ReviewSide::A,
                ReviewStage::VerifyAdded,
                NoteKind::InvalidWithoutEvidence,
                1
            ),
        ]
    );
    assert_eq!(listed.runs.len(), 1);
    assert_eq!(sessions.len(), 1, "a review's runs are no sessions");
    // The key reached neither the agents (they read the diff masked) nor the report.
    assert!(!serde_json::to_string(&report).unwrap().contains(KEY));
    let claude_log = read_log(env.fake.with_extension("log"));
    let codex_log = read_log(PathBuf::from(format!("{}.log", codex.display())));
    assert!(!claude_log.contains(KEY) && !codex_log.contains(KEY));
    assert!(
        claude_log.contains("\"--permission-mode\",\"plan\""),
        "{claude_log}"
    );
    assert!(claude_log.contains("\"--no-session-persistence\""));
    assert!(claude_log.contains("review find") && claude_log.contains("review verify-added"));
    assert!(codex_log.contains("ephemeral=true"), "{codex_log}");
    assert!(codex_log.contains("sandbox=\"read-only\""));
    assert!(codex_log.contains("approvalPolicy=\"never\""));
    assert!(codex_log.contains("review verify schema=true"));
    // Neither the diff nor a finding is in the engine's journal.
    let journal = all_logs(&env.home().join("data").join("logs"));
    assert!(!journal.is_empty());
    for text in ["divides by zero", "v.iter().sum", "a token"] {
        assert!(!journal.contains(text), "{text:?} is in the journal");
    }
    // No agent process is left.
    assert_eq!(
        env.wait_no_fake(Duration::from_secs(10)).await,
        Vec::<u32>::new()
    );
    assert_eq!(env.pids_of_exe(&codex), Vec::<u32>::new());

    // The console runs the same review and prints the table.
    let output = env.navak(&["review", session.as_str(), "--yes"]);
    let printed = stdout(&output);
    assert!(output.status.success(), "{printed}\n{}", stderr(&output));
    for part in [
        "A1 src/lib.rs:2",
        "VALID (Confirmed)",
        "B1 src/lib.rs:4",
        "needs check",
    ] {
        assert!(printed.contains(part), "missing {part:?} in\n{printed}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_agent_failing_should_leave_a_partial_report_and_a_slow_one_should_be_killed() {
    let (env, codex, client, session, _repo) = setup("review-partial").await;
    // A asks to run something first (refused), then finds; B never answers in time.
    script(
        &env.fake,
        "find",
        &format!(
            "!ask\n{}",
            serde_json::json!({"findings": [finding("src/lib.rs", 2, "divides by zero")]})
        ),
    );
    script(&codex, "verify", "!sleep 60\n{}");
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();
    let mut slow = query(&session);
    slow.timeout_seconds = Some(2);

    let estimate = client.review_estimate(slow).await.unwrap();
    let run = client.review_start(estimate.estimate_id).await.unwrap().run;
    wait_done(&mut events, &run.id).await;
    let report = client.review(run.id).await.unwrap();

    assert_eq!(report.run.state, ReviewState::Partial);
    assert_eq!(
        notes(&report),
        [
            (
                ReviewSide::A,
                ReviewStage::Find,
                NoteKind::RequestsRefused,
                1
            ),
            (ReviewSide::B, ReviewStage::Verify, NoteKind::TimedOut, 1),
        ]
    );
    let rows: Vec<_> = report
        .findings
        .iter()
        .map(|f| (f.id.as_str(), f.status))
        .collect();
    assert_eq!(rows, [("A1", FindingStatus::Unchecked)]);
    assert!(
        env.fake_log().iter().any(|line| line == "answer deny"),
        "{:?}",
        env.fake_log()
    );
    // The Codex process that slept was killed with its tree.
    eventually("the slow agent to be gone", || async {
        env.pids_of_exe(&codex).is_empty().then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_agents_failing_should_fail_the_run_and_a_broken_answer_should_be_noted() {
    let (env, codex, client, session, _repo) = setup("review-failed").await;
    script(&env.fake, "find", "Here is my review: the code looks fine.");
    script(&codex, "verify", "!crash");
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let estimate = client.review_estimate(query(&session)).await.unwrap();
    let run = client.review_start(estimate.estimate_id).await.unwrap().run;
    wait_done(&mut events, &run.id).await;
    let report = client.review(run.id).await.unwrap();

    assert_eq!(
        (report.run.state, report.findings.len()),
        (ReviewState::Failed, 0)
    );
    assert_eq!(
        notes(&report),
        [
            (ReviewSide::A, ReviewStage::Find, NoteKind::Unparsable, 1),
            (ReviewSide::B, ReviewStage::Verify, NoteKind::AgentFailed, 1),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_review_should_stop_its_agent_at_once() {
    let (env, _codex, client, session, _repo) = setup("review-cancel").await;
    script(&env.fake, "find", "!sleep 60\n{\"findings\": []}");
    let mut events = client.events();
    client.subscribe(Some(session.clone())).await.unwrap();

    let estimate = client.review_estimate(query(&session)).await.unwrap();
    let run = client.review_start(estimate.estimate_id).await.unwrap().run;
    eventually("the first agent to start", || async {
        env.fake_log()
            .iter()
            .any(|line| line == "review find")
            .then_some(())
    })
    .await;
    let cancelled = client.review_cancel(run.id.clone()).await.unwrap();
    let seen = wait_done(&mut events, &run.id).await;
    let again = client.review_cancel(run.id.clone()).await.unwrap();

    assert_eq!(cancelled.state, ReviewState::Cancelled);
    assert_eq!(again.state, ReviewState::Cancelled);
    assert_eq!(
        seen.iter()
            .filter(|e| matches!(e, Event::ReviewDone { .. }))
            .count(),
        1
    );
    assert_eq!(
        env.wait_no_fake(Duration::from_secs(10)).await,
        Vec::<u32>::new()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn estimates_should_refuse_what_cannot_be_reviewed() {
    let (_env, _codex, client, session, repo) = setup("review-refusals").await;

    let mut same = query(&session);
    same.agent_b = Some(AgentKind::Claude);
    let mut slow = query(&session);
    slow.timeout_seconds = Some(0);
    let mut staged = query(&session);
    staged.target = Some(ReviewDiff::Staged);
    let unknown = client.review_start("no-such-estimate").await;
    let estimate = client.review_estimate(query(&session)).await.unwrap();
    std::fs::write(repo.join("src").join("lib.rs"), "changed again\n").unwrap();
    let changed = client.review_start(estimate.estimate_id).await;

    assert_eq!(
        code(client.review_estimate(same).await),
        ErrorCode::BadRequest
    );
    assert_eq!(
        code(client.review_estimate(slow).await),
        ErrorCode::BadRequest
    );
    assert_eq!(
        code(client.review_estimate(staged).await),
        ErrorCode::BadRequest,
        "nothing staged: nothing to review"
    );
    assert_eq!(code(unknown), ErrorCode::NotFound);
    assert_eq!(code(changed), ErrorCode::Conflict);
    assert_eq!(code(client.review("nope").await), ErrorCode::NotFound);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_estimate_should_check_login_before_it_selects_a_reviewer() {
    let (env, _codex, client, session, _repo) = setup("review-signed-out").await;
    std::fs::remove_file(env.home().join("codex-config/signed-in.fake")).unwrap();
    let pick = client
        .review_estimate(query(&session))
        .await
        .unwrap()
        .provider
        .unwrap();
    assert!(pick.single_provider);
    assert_eq!(pick.a.provider.builtin_agent(), Some(AgentKind::Claude));
    let mut request = query(&session);
    request.agent_b = Some(AgentKind::Codex);
    assert_eq!(
        code(client.review_estimate(request).await),
        ErrorCode::Unavailable
    );
}

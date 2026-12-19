use std::time::{Duration, Instant};

use navak_core::model::{AgentKind, SessionId};
use navak_ipc::{
    Event, FindingStatus, ReviewDiff, ReviewEstimate, ReviewFinding, ReviewList, ReviewProgress,
    ReviewReport, ReviewRun, ReviewSide, ReviewStage, ReviewStarted, ReviewState, Severity,
    Verdict,
};

use super::*;
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, ReviewRefusal};

fn sid(id: &str) -> SessionId {
    SessionId(id.to_owned())
}

fn estimate(session: &str) -> ReviewEstimate {
    ReviewEstimate {
        provider: None,
        estimate_id: "e1".to_owned(),
        session_id: sid(session),
        target: ReviewDiff::Unstaged,
        base: None,
        agent_a: AgentKind::Claude,
        agent_b: AgentKind::Codex,
        files: 3,
        diff_chars: 1200,
        turns: 3,
        approx_tokens: 4000,
        timeout_seconds: 900,
        redacted: 0,
        expires_at: 0,
    }
}

fn run(id: &str, session: &str, state: ReviewState, stage: ReviewStage) -> ReviewRun {
    ReviewRun {
        provider: None,
        id: id.to_owned(),
        session_id: sid(session),
        target: ReviewDiff::Unstaged,
        base: None,
        agent_a: AgentKind::Claude,
        agent_b: AgentKind::Codex,
        state,
        stage,
        files: 3,
        diff_chars: 1200,
        findings: 0,
        confirmed: 0,
        needs_check: 0,
        notes: Vec::new(),
        created_at: 0,
        finished_at: None,
    }
}

fn finding(id: &str, verdict: Option<Verdict>) -> ReviewFinding {
    let status = FindingStatus::of(verdict);
    ReviewFinding {
        id: id.to_owned(),
        side: ReviewSide::A,
        file: "src/lib.rs".to_owned(),
        line: 42,
        severity: Severity::High,
        scenario: "breaks".to_owned(),
        reproduce: "run it".to_owned(),
        verdict,
        evidence: Some("seen".to_owned()),
        status,
        needs_check: status.needs_check(),
    }
}

/// A card open on session `s` with its (empty) list read.
fn opened() -> Review {
    let mut review = Review::new();
    review.follow(Some(sid("s")));
    let asks = review.open();
    assert_eq!(asks.len(), 1);
    assert!(matches!(asks[0].op, PanelOp::ReviewList(_)));
    review.on_answer(asks[0].request, Ok(PanelReply::ReviewList(Box::default())));
    review
}

/// The estimate for `s` shown at `at`.
fn estimated(at: Instant) -> Review {
    let mut review = opened();
    let asks = review.command(false, at);
    assert_eq!(asks.len(), 1);
    let PanelOp::ReviewEstimate(query) = &asks[0].op else {
        panic!("{:?}", asks[0].op);
    };
    assert_eq!(query.session_id, sid("s"));
    assert_eq!(query.target, Some(ReviewDiff::Unstaged));
    review.on_answer(
        asks[0].request,
        Ok(PanelReply::ReviewEstimate(Box::new(estimate("s")))),
    );
    review.shown(at);
    review
}

fn later(at: Instant) -> Instant {
    at + MIN_SHOWN + Duration::from_millis(10)
}

#[test]
fn selecting_a_model_requests_a_new_estimate_and_cannot_start_a_different_one() {
    let mut review = estimated(Instant::now());
    let builtin = navak_core::provider::ProviderId::builtin;
    let a = ReviewerPick {
        provider: builtin(AgentKind::Claude),
        model: None,
    };
    let b = ReviewerPick {
        provider: builtin(AgentKind::Codex),
        model: None,
    };
    let model = ReviewerPick {
        model: Some("chosen-model".into()),
        ..b.clone()
    };
    let Step::Estimate(shown) = &mut review.step else {
        panic!("expected an estimate")
    };
    shown.estimate.provider = Some(navak_ipc::ReviewProviders {
        a,
        b,
        single_provider: false,
    });
    review.choices = Some(Arc::new(vec![("Chosen model".into(), model.clone())]));
    assert!(
        review
            .choose_reviewer("older", ReviewSide::B, model.clone())
            .is_none()
    );
    let request = review
        .choose_reviewer("e1", ReviewSide::B, model.clone())
        .unwrap();
    let PanelOp::ReviewEstimate(query) = &request.op else {
        panic!("expected recalculation")
    };
    assert_eq!(
        query.provider.as_ref().and_then(|p| p.b.as_ref()),
        Some(&model)
    );
    review.on_answer(
        request.request,
        Ok(PanelReply::ReviewEstimate(Box::new(estimate("s")))),
    );
    assert_eq!(review.problem(), Some(Problem::ChoiceChanged));
    assert_eq!(review.press_start(false, Instant::now()), Press::Ignored);
}

#[test]
fn removing_a_provider_discards_pending_catalog_replies_and_refreshes_only_an_open_picker() {
    let provider = navak_core::provider::ProviderId::builtin(AgentKind::Codex);
    let event = Event::ProvidersRemoved {
        id: navak_core::provider::ProviderId::parse("p-gone").unwrap(),
    };
    let mut review = estimated(Instant::now());
    assert!(Review::wants(&event));
    assert!(review.on_event(&event).is_empty());
    let Step::Estimate(shown) = &mut review.step else {
        panic!("expected an estimate");
    };
    let pick = ReviewerPick {
        provider,
        model: None,
    };
    shown.estimate.provider = Some(navak_ipc::ReviewProviders {
        a: pick.clone(),
        b: pick,
        single_provider: true,
    });
    let stale = review.read_choices().unwrap();
    let refresh = review.on_event(&event);
    assert_eq!(refresh.len(), 1);
    assert!(matches!(refresh[0].op, PanelOp::ProvidersList));
    assert!(
        review
            .on_answer(stale.request, Err(ActionError::Failed))
            .is_empty()
    );
    assert!(review.problem().is_none());
    assert!(review.waiting(Asked::Providers));
}

fn started(review: &mut Review, at: Instant) -> PanelRequest {
    assert_eq!(review.press_start(false, later(at)), Press::Armed);
    let Press::Send(ask) = review.press_start(false, later(at) + Duration::from_millis(300)) else {
        panic!("the second press did not start");
    };
    ask
}

#[test]
fn requests_are_in_their_own_range_inside_the_changes_panels() {
    assert!(Review::owns(RequestId(REVIEW_REQUESTS + 1)));
    assert!(!Review::owns(RequestId(CHANGES_REQUESTS + 1)));
    assert!(crate::changes_view::ChangesView::owns(RequestId(
        REVIEW_REQUESTS + 1
    )));
}

#[test]
fn the_command_asks_for_an_estimate_and_nothing_starts_without_a_second_press() {
    let at = Instant::now();
    let mut review = estimated(at);
    assert!(matches!(review.step(), Step::Estimate(_)));
    // The first press arms; no request goes.
    assert_eq!(review.press_start(false, later(at)), Press::Armed);
    assert!(review.armed());
    // The second press within the time starts exactly that estimate.
    let Press::Send(ask) = review.press_start(false, later(at) + Duration::from_millis(200)) else {
        panic!("not sent");
    };
    assert_eq!(ask.op, PanelOp::ReviewStart("e1".to_owned()));
    assert!(matches!(review.step(), Step::Starting(_)));
}

#[test]
fn the_command_again_over_a_shown_estimate_is_a_press_not_a_start() {
    let at = Instant::now();
    let mut review = estimated(at);
    assert!(review.command(false, later(at)).is_empty());
    assert!(review.armed());
    let asks = review.command(false, later(at) + Duration::from_millis(100));
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].op, PanelOp::ReviewStart("e1".to_owned()));
}

#[test]
fn a_held_key_a_hasty_press_or_a_stale_arm_never_start() {
    let at = Instant::now();
    let mut review = estimated(at);
    // Before the estimate was drawn for long enough.
    assert_eq!(review.press_start(false, at), Press::Ignored);
    // A held key neither arms nor confirms.
    assert_eq!(review.press_start(true, later(at)), Press::Ignored);
    assert!(!review.armed());
    assert_eq!(review.press_start(false, later(at)), Press::Armed);
    assert_eq!(
        review.press_start(true, later(at) + Duration::from_millis(50)),
        Press::Ignored
    );
    // A second press after the arm timed out arms again.
    assert_eq!(
        review.press_start(false, later(at) + ARM_TIMEOUT + Duration::from_secs(1)),
        Press::Armed
    );
    // `Enter` held on the card does nothing either.
    assert!(
        review
            .enter(true, later(at) + ARM_TIMEOUT + Duration::from_secs(2))
            .is_empty()
    );
}

#[test]
fn a_press_on_an_estimate_never_drawn_is_ignored() {
    let at = Instant::now();
    let mut review = opened();
    let asks = review.command(false, at);
    review.on_answer(
        asks[0].request,
        Ok(PanelReply::ReviewEstimate(Box::new(estimate("s")))),
    );
    assert_eq!(review.press_start(false, later(at)), Press::Ignored);
    assert_eq!(review.press_start(false, later(at)), Press::Ignored);
}

#[test]
fn focus_leaving_drops_an_armed_start() {
    let at = Instant::now();
    let mut review = estimated(at);
    assert_eq!(review.press_start(false, later(at)), Press::Armed);
    review.focus_left();
    assert!(!review.armed());
    assert_eq!(
        review.press_start(false, later(at) + Duration::from_millis(100)),
        Press::Armed
    );
}

#[test]
fn progress_names_the_round_and_the_agent_and_cancel_goes_once() {
    let at = Instant::now();
    let mut review = estimated(at);
    let ask = started(&mut review, at);
    review.on_answer(
        ask.request,
        Ok(PanelReply::ReviewStarted(Box::new(ReviewStarted {
            run: run("r1", "s", ReviewState::Running, ReviewStage::Find),
            already_started: false,
        }))),
    );
    let Step::Run(watched) = review.step() else {
        panic!("{:?}", review.step());
    };
    assert_eq!(watched.round(), 1);
    assert_eq!(watched.working(), Some(AgentKind::Claude));
    review.on_event(&Event::ReviewProgress(ReviewProgress {
        run_id: "r1".to_owned(),
        session_id: sid("s"),
        stage: ReviewStage::Verify,
        findings: 4,
    }));
    let Step::Run(watched) = review.step() else {
        panic!();
    };
    assert_eq!(watched.round(), 2);
    assert_eq!(watched.working(), Some(AgentKind::Codex));
    assert_eq!(watched.run.findings, 4);
    // Another session's progress is not this card's.
    review.on_event(&Event::ReviewProgress(ReviewProgress {
        run_id: "r1".to_owned(),
        session_id: sid("other"),
        stage: ReviewStage::VerifyAdded,
        findings: 9,
    }));
    let Step::Run(watched) = review.step() else {
        panic!();
    };
    assert_eq!(watched.run.findings, 4);
    let cancel = review.cancel().expect("cancel goes");
    assert_eq!(cancel.op, PanelOp::ReviewCancel("r1".to_owned()));
    assert_eq!(review.cancel(), None, "a second cancel while one waits");
    // No new estimate while a run goes.
    assert!(review.command(false, later(at)).is_empty());
}

#[test]
fn the_end_of_a_run_reads_its_report_with_verdicts() {
    let at = Instant::now();
    let mut review = estimated(at);
    let ask = started(&mut review, at);
    review.on_answer(
        ask.request,
        Ok(PanelReply::ReviewStarted(Box::new(ReviewStarted {
            run: run("r1", "s", ReviewState::Running, ReviewStage::Find),
            already_started: false,
        }))),
    );
    let done = run("r1", "s", ReviewState::Done, ReviewStage::Done);
    let asks = review.on_event(&Event::ReviewDone {
        run: Box::new(done.clone()),
    });
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].op, PanelOp::ReviewGet("r1".to_owned()));
    review.on_answer(
        asks[0].request,
        Ok(PanelReply::ReviewReport(Box::new(ReviewReport {
            run: done,
            findings: vec![
                finding("A1", Some(Verdict::Valid)),
                finding("A2", Some(Verdict::Invalid)),
                finding("B1", None),
            ],
        }))),
    );
    assert_eq!(review.rows(), 3);
    assert_eq!(review.selected_finding().map(|f| f.id.as_str()), Some("A1"));
    review.step_cursor(true);
    review.step_cursor(true);
    review.step_cursor(true);
    assert_eq!(review.selected_finding().map(|f| f.id.as_str()), Some("B1"));
    // The run is in the list too.
    assert_eq!(review.history()[0].state, ReviewState::Done);
    assert_eq!(review.cancel(), None, "a finished run cancels nothing");
}

#[test]
fn an_empty_report_is_an_empty_list_not_a_loading_one() {
    let mut review = opened();
    // Opening an earlier run of the list reads its report.
    let list = opened_with_runs(
        &mut review,
        vec![run("r0", "s", ReviewState::Done, ReviewStage::Done)],
    );
    let ask = review.open_run(0).expect("opens");
    assert_eq!(ask.op, PanelOp::ReviewGet("r0".to_owned()));
    review.on_answer(
        ask.request,
        Ok(PanelReply::ReviewReport(Box::new(ReviewReport {
            run: list[0].clone(),
            findings: Vec::new(),
        }))),
    );
    let Step::Run(watched) = review.step() else {
        panic!();
    };
    assert_eq!(watched.findings.as_deref(), Some(&[][..]));
}

fn opened_with_runs(review: &mut Review, runs: Vec<ReviewRun>) -> Vec<ReviewRun> {
    let (_, asks) = {
        review.close();
        review.step = Step::Estimate(Box::new(Shown {
            estimate: estimate("s"),
            shown_at: None,
            armed: None,
            unsure: false,
        }));
        review.back()
    };
    assert_eq!(asks.len(), 1);
    review.on_answer(
        asks[0].request,
        Ok(PanelReply::ReviewList(Box::new(ReviewList {
            runs: runs.clone(),
        }))),
    );
    assert_eq!(review.history().len(), runs.len());
    runs
}

#[test]
fn a_refused_start_says_why_and_needs_a_new_estimate() {
    for (refusal, why) in [
        (ReviewRefusal::Gone, "expired"),
        (ReviewRefusal::Changed, "changed"),
        (ReviewRefusal::Limit, "limit"),
    ] {
        let at = Instant::now();
        let mut review = estimated(at);
        let ask = started(&mut review, at);
        review.on_answer(ask.request, Ok(PanelReply::ReviewRefused(refusal)));
        assert_eq!(review.problem(), Some(Problem::Refused(refusal)), "{why}");
        assert!(matches!(review.step(), Step::History), "{why}");
        // Nothing to press: the old estimate is gone.
        assert_eq!(review.press_start(false, later(at)), Press::Ignored);
    }
}

#[test]
fn a_refused_estimate_says_why() {
    let at = Instant::now();
    let mut review = opened();
    let asks = review.command(false, at);
    review.on_answer(
        asks[0].request,
        Ok(PanelReply::ReviewRefused(ReviewRefusal::Empty)),
    );
    assert_eq!(
        review.problem(),
        Some(Problem::Refused(ReviewRefusal::Empty))
    );
    assert!(matches!(review.step(), Step::History));
    let asks = review.command(false, at);
    review.on_answer(asks[0].request, Err(ActionError::Unavailable));
    assert_eq!(
        review.problem(),
        Some(Problem::Failed(ActionError::Unavailable))
    );
}

#[test]
fn a_start_without_an_answer_repeats_the_same_estimate_at_once() {
    let at = Instant::now();
    let mut review = estimated(at);
    let ask = started(&mut review, at);
    review.on_answer(ask.request, Err(ActionError::Unknown));
    let Step::Estimate(shown) = review.step() else {
        panic!("{:?}", review.step());
    };
    assert!(shown.unsure);
    // The engine answers a repeat of one estimate with the same run, so
    // one press repeats; still not a held key.
    assert_eq!(review.press_start(true, later(at)), Press::Ignored);
    let Press::Send(again) = review.press_start(false, later(at)) else {
        panic!("no repeat");
    };
    assert_eq!(again.op, PanelOp::ReviewStart("e1".to_owned()));
}

#[test]
fn an_old_engine_hides_the_check_behind_an_explanation_and_sends_nothing_more() {
    let mut review = Review::new();
    review.follow(Some(sid("s")));
    let asks = review.open();
    review.on_answer(
        asks[0].request,
        Ok(PanelReply::ReviewRefused(ReviewRefusal::Unsupported)),
    );
    assert!(review.unsupported());
    assert_eq!(
        review.problem(),
        Some(Problem::Refused(ReviewRefusal::Unsupported))
    );
    assert!(review.command(false, Instant::now()).is_empty());
    assert!(review.estimate().is_none());
    let (_, asks) = review.back();
    assert!(asks.is_empty());
    // A new connection may be a newer engine.
    review.on_connected();
    assert!(!review.unsupported());
}

#[test]
fn a_switch_of_session_drops_answers_meant_for_the_old_one() {
    let at = Instant::now();
    let mut review = opened();
    let asks = review.command(false, at);
    review.follow(Some(sid("t")));
    review.on_answer(
        asks[0].request,
        Ok(PanelReply::ReviewEstimate(Box::new(estimate("s")))),
    );
    assert!(matches!(review.step(), Step::History));
    assert_eq!(review.press_start(false, later(at)), Press::Ignored);
}

#[test]
fn no_session_says_so() {
    let mut review = Review::new();
    assert!(review.command(false, Instant::now()).is_empty());
    assert_eq!(review.problem(), Some(Problem::NoSession));
}

#[test]
fn back_goes_from_a_report_to_the_list_and_then_closes() {
    let at = Instant::now();
    let mut review = estimated(at);
    let (open, asks) = review.back();
    assert!(open);
    assert_eq!(asks.len(), 1, "the list is read again");
    assert!(matches!(review.step(), Step::History));
    let (open, _) = review.back();
    assert!(!open);
    assert!(!review.is_open());
}

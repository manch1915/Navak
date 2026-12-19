//! The handoff and the lineage, without a window.

use std::time::{Duration, Instant};

use navak_core::model::{
    AgentCapabilities, AgentKind, ProjectId, QueueItem, QueueItemId, QueueStatus, Session,
    SessionClass, SessionId, SessionOrigin, SessionState,
};
use navak_ipc::{AgentInfo, CliProblem, HandoffDone, HandoffPreview};

use super::*;
use crate::engine::{ActionError, PanelOp, PanelReply, RequestId};

fn id(text: &str) -> SessionId {
    SessionId(text.to_owned())
}

fn info(agent: AgentKind, found: Option<bool>) -> AgentInfo {
    AgentInfo {
        agent,
        capabilities: AgentCapabilities::default(),
        cli_found: found,
        cli_problem: (found == Some(false)).then_some(CliProblem::NotFound),
        name: None,
        command: None,
        unguarded: None,
    }
}

fn session(text: &str, from: Option<&str>) -> Session {
    Session {
        provider: None,
        failure: None,
        id: id(text),
        agent: AgentKind::Codex,
        agent_session_id: None,
        project_id: ProjectId(1),
        cwd: r"C:\work".to_owned(),
        title: String::new(),
        state: SessionState::Asleep,
        class: SessionClass::Interactive,
        origin: SessionOrigin::Navak,
        model: None,
        effort: None,
        permission_mode: None,
        transcript_path: None,
        last_error: None,
        created_at: 0,
        last_activity_at: 0,
        queued: 1,
        mcp_profile: None,
        custom_title: None,
        pinned: false,
        archived: false,
        unread_since: None,
        worktree: None,
        handoff_from: from.map(id),
    }
}

fn done(new: &str, from: &str, text: &str, again: bool) -> PanelReply {
    PanelReply::HandedOff(Box::new(HandoffDone {
        session: session(new, Some(from)),
        item: QueueItem {
            id: QueueItemId(1),
            session_id: id(new),
            position: 0,
            text: text.to_owned(),
            status: QueueStatus::Queued,
            created_at: 0,
            attachments: Vec::new(),
            delivery: navak_core::model::DeliveryMode::default(),
            delivered_at: None,
            taken_at: None,
        },
        already_done: again,
        secret_like: false,
    }))
}

fn preview(from: &str, to: AgentKind, text: &str) -> PanelReply {
    PanelReply::HandoffPreview(Box::new(HandoffPreview {
        provider: None,
        from: id(from),
        to_agent: to,
        text: text.to_owned(),
        truncated: false,
        redacted: 2,
        history_path: Some(r"C:\history\a.jsonl".to_owned()),
        secret_like: false,
    }))
}

fn start_legacy(model: &mut Handoff) -> Vec<PanelRequest> {
    let asks = model.start(id("a"));
    assert_eq!(asks[1].op, PanelOp::ProvidersList);
    model.on_answer(
        asks[1].request,
        Ok(PanelReply::ProvidersRefused(
            crate::providers::ProviderRefusal::Unsupported,
        )),
    );
    asks
}

#[test]
fn the_selected_account_must_match_the_preview_and_the_confirmed_recipient() {
    let mut model = Handoff::new();
    let asks = model.start(id("a"));
    let list = serde_json::from_value(serde_json::json!({
        "default":"claude", "providers":[
            {"id":"claude","name":"Claude","kind":"builtin","runtime":"claude","state":{"status":"signed_out"}},
            {"id":"p-work","name":"Work","kind":"custom","runtime":"claude","state":{"status":"connected"}}
        ]
    })).unwrap();
    model.on_answer(asks[1].request, Ok(PanelReply::Providers(list)));
    assert!(model.choose(AgentKind::Claude).is_err());
    let ask = model.choose_provider(1).unwrap().unwrap();
    let provider = ProviderId::parse("p-work").unwrap();
    assert!(
        matches!(ask.op, PanelOp::HandoffPreview { provider: Some(ref picked), .. } if *picked == provider)
    );
    model.on_answer(
        ask.request,
        Ok(preview("a", AgentKind::Claude, "confirmed")),
    );
    assert!(model.shown().is_none());
    let ask = model.retry_summary().unwrap();
    let PanelReply::HandoffPreview(mut correct) = preview("a", AgentKind::Claude, "confirmed")
    else {
        unreachable!()
    };
    correct.provider = Some(provider.clone());
    model.on_answer(ask.request, Ok(PanelReply::HandoffPreview(correct)));
    let at = Instant::now();
    model.mark_shown(at);
    let Press::Send(ask) = model.confirm("confirmed", at + MIN_SHOWN * 2, false) else {
        panic!("expected a create")
    };
    assert!(
        matches!(ask.op, PanelOp::HandoffCreate { provider: Some(ref picked), .. } if *picked == provider)
    );
}

/// A handoff of `a` to Codex with the summary shown since `at`.
fn shown(at: Instant) -> Handoff {
    let mut model = Handoff::new();
    let asks = start_legacy(&mut model);
    assert_eq!(asks.len(), 2);
    assert_eq!(asks[0].op, PanelOp::Agents);
    assert!(model.picking());
    model.on_answer(
        asks[0].request,
        Ok(PanelReply::Agents(vec![
            info(AgentKind::Claude, Some(true)),
            info(AgentKind::Codex, Some(true)),
        ])),
    );
    let ask = model
        .choose(AgentKind::Codex)
        .expect("Codex can take it")
        .expect("the summary is asked for");
    assert_eq!(
        ask.op,
        PanelOp::HandoffPreview {
            session: id("a"),
            to: AgentKind::Codex,
            provider: None,
        }
    );
    assert!(model.dialog_open());
    assert_eq!(
        model.on_answer(
            ask.request,
            Ok(preview("a", AgentKind::Codex, "## Task\nfix it"))
        ),
        Answered::Dialog
    );
    model.mark_shown(at);
    model
}

/// The engine's check of an edited text.
fn checked(text: &str, secret_like: bool) -> PanelReply {
    PanelReply::HandoffPreview(Box::new(HandoffPreview {
        provider: None,
        from: id("a"),
        to_agent: AgentKind::Codex,
        text: text.to_owned(),
        truncated: false,
        redacted: 0,
        history_path: None,
        secret_like,
    }))
}

/// Presses «Hand over» with `text`; an edited text is checked first and
/// found clean, so the create follows.
fn send(model: &mut Handoff, text: &str, now: Instant, held: bool) -> (RequestId, String, String) {
    let press = model.confirm(text, now, held);
    let press = match press {
        Press::Check(check) => {
            let PanelOp::HandoffCheck { text: asked, .. } = &check.op else {
                panic!("{check:?}");
            };
            assert_eq!(asked, text, "the field's text is checked");
            match model.on_answer(check.request, Ok(checked(text, false))) {
                Answered::Send(ask) => Press::Send(ask),
                other => panic!("no create after a clean check: {other:?}"),
            }
        }
        other => other,
    };
    create_of(press)
}

fn create_of(press: Press) -> (RequestId, String, String) {
    let Press::Send(ask) = press else {
        panic!("not sent: {press:?}");
    };
    let PanelOp::HandoffCreate {
        text, operation, ..
    } = ask.op
    else {
        panic!("{ask:?}");
    };
    (ask.request, text, operation)
}

#[test]
fn an_agent_without_its_cli_is_listed_with_the_reason_and_cannot_be_chosen() {
    let mut model = Handoff::new();
    let asks = start_legacy(&mut model);
    model.on_answer(
        asks[0].request,
        Ok(PanelReply::Agents(vec![
            info(AgentKind::Claude, Some(true)),
            info(AgentKind::Codex, Some(false)),
        ])),
    );
    assert_eq!(
        model.agents(),
        [
            (AgentKind::Claude, Availability::Ready),
            (AgentKind::Codex, Availability::Missing(Missing::NotFound)),
        ]
    );
    assert_eq!(model.choose(AgentKind::Codex), Err(Missing::NotFound));
    assert!(model.picking(), "the list stays");
}

#[test]
fn the_summary_is_shown_under_an_operation_id_the_engine_takes() {
    let model = shown(Instant::now());
    let shown = model.shown().expect("the summary shows");
    assert_eq!(shown.preview.redacted, 2);
    assert!(valid_operation(&shown.operation), "{}", shown.operation);
    let mut other = Handoff::new();
    for _ in 0..1000 {
        let operation = other.new_operation();
        assert!(valid_operation(&operation), "{operation}");
    }
    assert!(!valid_operation(""));
    assert!(!valid_operation(&"x".repeat(65)));
    assert!(!valid_operation("a b"));
}

#[test]
fn a_press_too_soon_or_held_hands_nothing_over() {
    let at = Instant::now();
    let mut model = shown(at);
    assert_eq!(
        model.confirm("text", at + Duration::from_millis(100), false),
        Press::Ignored
    );
    assert_eq!(
        model.confirm("text", at + MIN_SHOWN * 2, true),
        Press::Ignored
    );
    // A summary never drawn cannot be confirmed at all.
    let mut fresh = Handoff::new();
    let asks = start_legacy(&mut fresh);
    fresh.on_answer(asks[0].request, Ok(PanelReply::Agents(Vec::new())));
    let ask = fresh
        .choose(AgentKind::Codex)
        .ok()
        .flatten()
        .expect("asked");
    fresh.on_answer(ask.request, Ok(preview("a", AgentKind::Codex, "s")));
    assert_eq!(
        fresh.confirm("s", at + Duration::from_secs(60), false),
        Press::Ignored
    );
}

#[test]
fn the_text_in_the_field_goes_once_and_a_second_press_waits() {
    let at = Instant::now();
    let mut model = shown(at);
    let later = at + MIN_SHOWN * 2;
    let (request, text, operation) =
        send(&mut model, "## Task\nfix it, and the tests", later, false);
    assert_eq!(
        text, "## Task\nfix it, and the tests",
        "exactly what the field holds"
    );
    assert!(model.sending());
    assert_eq!(
        model.confirm("## Task\nfix it", later, false),
        Press::Ignored
    );
    let answered = model.on_answer(request, Ok(done("b", "a", &text, false)));
    assert_eq!(
        answered,
        Answered::Done {
            session: id("b"),
            from: id("a")
        }
    );
    assert_eq!(model.to_open(), Some(&id("b")));
    assert_eq!(*model.step(), Step::Closed);
    assert!(!model.sending());
    model.opened();
    assert_eq!(model.to_open(), None);
    assert!(valid_operation(&operation));
}

#[test]
fn a_lost_answer_repeats_the_same_text_under_the_same_operation() {
    let at = Instant::now();
    let mut model = shown(at);
    let later = at + MIN_SHOWN * 2;
    let (first, text, operation) = send(&mut model, "summary v1", later, false);
    model.on_answer(first, Err(ActionError::Unknown));
    assert_eq!(model.problem(), Some(Problem::Create(ActionError::Unknown)));
    assert!(model.shown().is_some_and(|s| s.unsure));
    // The field was edited meanwhile: the repeat still sends what went.
    let (second, again_text, again_operation) =
        send(&mut model, "summary v2, edited", later, false);
    assert_eq!(
        (again_text.as_str(), again_operation.as_str()),
        (text.as_str(), operation.as_str())
    );
    // The engine recognises it: the session made the first time opens.
    let answered = model.on_answer(second, Ok(done("b", "a", &text, true)));
    assert!(matches!(answered, Answered::Done { .. }));
    assert_eq!(model.to_open(), Some(&id("b")));
}

#[test]
fn a_refusal_lets_the_next_try_carry_another_text() {
    let at = Instant::now();
    let mut model = shown(at);
    let later = at + MIN_SHOWN * 2;
    let (first, _, operation) = send(&mut model, "v1", later, false);
    model.on_answer(first, Err(ActionError::Rejected));
    assert_eq!(
        model.problem(),
        Some(Problem::Create(ActionError::Rejected))
    );
    let (_, text, next_operation) = send(&mut model, "v2", later, false);
    assert_eq!(text, "v2");
    assert_ne!(
        next_operation, operation,
        "nothing was made under the first id"
    );
}

#[test]
fn a_conflict_says_the_first_went_through() {
    let at = Instant::now();
    let mut model = shown(at);
    let (first, _, _) = send(&mut model, "v1", at + MIN_SHOWN * 2, false);
    model.on_answer(first, Ok(PanelReply::HandoffConflict));
    assert_eq!(model.problem(), Some(Problem::Conflict));
}

#[test]
fn an_empty_or_oversized_summary_is_refused_before_sending() {
    let at = Instant::now();
    let mut model = shown(at);
    let later = at + MIN_SHOWN * 2;
    assert_eq!(model.confirm("  \n ", later, false), Press::Refused);
    assert_eq!(model.problem(), Some(Problem::Empty));
    let long = "x".repeat(MAX_HANDOFF_TEXT_BYTES + 1);
    assert_eq!(model.confirm(&long, later, false), Press::Refused);
    assert_eq!(model.problem(), Some(Problem::TooLong));
    assert!(!model.sending());
}

#[test]
fn a_failed_summary_can_be_asked_again_and_a_stale_one_is_ignored() {
    let mut model = Handoff::new();
    let asks = start_legacy(&mut model);
    model.on_answer(asks[0].request, Ok(PanelReply::Agents(Vec::new())));
    let ask = model
        .choose(AgentKind::Codex)
        .ok()
        .flatten()
        .expect("asked");
    model.on_answer(ask.request, Err(ActionError::Unavailable));
    assert_eq!(
        model.problem(),
        Some(Problem::Preview(ActionError::Unavailable))
    );
    let again = model.retry_summary().expect("asked again");
    assert!(model.retry_summary().is_none(), "one read at a time");
    // A summary of another session does not show.
    model.on_answer(again.request, Ok(preview("other", AgentKind::Codex, "x")));
    assert!(model.shown().is_none());
}

#[test]
fn cancelling_while_a_create_is_under_way_still_opens_its_session() {
    let at = Instant::now();
    let mut model = shown(at);
    let (request, text, _) = send(&mut model, "v1", at + MIN_SHOWN * 2, false);
    model.cancel();
    assert!(!model.dialog_open());
    assert!(
        model.start(id("a")).is_empty(),
        "no new handoff while one is under way"
    );
    let answered = model.on_answer(request, Ok(done("b", "a", &text, false)));
    assert!(matches!(answered, Answered::Done { .. }));
    assert_eq!(model.to_open(), Some(&id("b")));
}

#[test]
fn the_lineage_is_asked_once_and_learnt_from_the_record() {
    let mut lineage = Lineage::default();
    let ask = lineage.want(&id("b")).expect("asked");
    assert_eq!(ask.op, PanelOp::SessionGet(id("b")));
    assert!(Lineage::owns(ask.request) && !Handoff::owns(ask.request));
    assert!(lineage.want(&id("b")).is_none(), "asked once");
    let learnt = lineage.on_answer(
        ask.request,
        Ok(PanelReply::Session(Box::new(session("b", Some("a"))))),
    );
    assert_eq!(learnt, Some(id("b")));
    assert_eq!(lineage.from_of(&id("b")), Some(&id("a")));
    assert!(lineage.want(&id("b")).is_none());
    // A session that was not handed over is remembered as such.
    let ask = lineage.want(&id("c")).expect("asked");
    assert_eq!(
        lineage.on_answer(
            ask.request,
            Ok(PanelReply::Session(Box::new(session("c", None))))
        ),
        None
    );
    assert_eq!(lineage.from_of(&id("c")), None);
    assert!(lineage.want(&id("c")).is_none());
    // A failure is asked again later.
    let ask = lineage.want(&id("d")).expect("asked");
    lineage.on_answer(ask.request, Err(ActionError::Unavailable));
    assert!(lineage.want(&id("d")).is_some());
    // A handoff made here needs no question.
    lineage.record(id("e"), id("a"));
    assert!(lineage.want(&id("e")).is_none());
    assert_eq!(lineage.from_of(&id("e")), Some(&id("a")));
}

#[test]
fn a_summary_with_secrets_needs_a_second_press() {
    let at = Instant::now();
    let mut model = Handoff::new();
    let asks = start_legacy(&mut model);
    model.on_answer(asks[0].request, Ok(PanelReply::Agents(Vec::new())));
    let ask = model
        .choose(AgentKind::Codex)
        .ok()
        .flatten()
        .expect("asked");
    let mut flagged = preview("a", AgentKind::Codex, "token=[redacted] and more");
    if let PanelReply::HandoffPreview(preview) = &mut flagged {
        preview.secret_like = true;
    }
    model.on_answer(ask.request, Ok(flagged));
    model.mark_shown(at);
    let later = at + MIN_SHOWN * 2;
    let text = "token=[redacted] and more";
    assert!(model.shown().is_some_and(|shown| shown.warns(text)));
    assert_eq!(model.confirm(text, later, false), Press::Warned);
    assert!(!model.sending(), "the first press sends nothing");
    let (_, sent, _) = create_of(model.confirm(text, later, false));
    assert_eq!(sent, text);
}

#[test]
fn an_edit_is_checked_and_a_secret_in_it_warns_before_anything_goes() {
    let at = Instant::now();
    let mut model = shown(at);
    let later = at + MIN_SHOWN * 2;
    let edited = "## Task\nfix it\nAPI_KEY=sk-live-0123456789abcdef";
    // The pause after typing asks for a check, once.
    let check = model.text_changed(edited).expect("checked");
    assert!(model.text_changed(edited).is_none(), "one check at a time");
    // A press while it runs waits for it.
    assert_eq!(model.confirm(edited, later, false), Press::Checking);
    assert_eq!(
        model.on_answer(check.request, Ok(checked(edited, true))),
        Answered::Dialog,
        "nothing goes when the check finds a secret"
    );
    assert!(!model.sending());
    assert!(model.shown().is_some_and(|shown| shown.warns(edited)));
    // The warning showed after the waiting press: the next press sends.
    let (_, sent, _) = create_of(model.confirm(edited, later, false));
    assert_eq!(sent, edited);
}

#[test]
fn a_press_on_an_unchecked_edit_checks_it_and_sends_when_clean() {
    let at = Instant::now();
    let mut model = shown(at);
    let later = at + MIN_SHOWN * 2;
    let Press::Check(check) = model.confirm("clean text", later, false) else {
        panic!("an edit is checked first");
    };
    assert!(!model.sending());
    // A failed check sends nothing and the next press checks again.
    assert_eq!(
        model.on_answer(check.request, Err(ActionError::Unavailable)),
        Answered::Dialog
    );
    assert!(!model.sending());
    assert!(matches!(
        model.confirm("clean text", later, false),
        Press::Check(_)
    ));
    // The secret is taken out after a warning: the new text is checked anew.
    let mut model = shown(at);
    let check = model.text_changed("with sk-0123").expect("checked");
    model.on_answer(check.request, Ok(checked("with sk-0123", true)));
    assert!(matches!(
        model.confirm("without it", later, false),
        Press::Check(_)
    ));
}

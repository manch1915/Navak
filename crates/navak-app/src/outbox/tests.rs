use std::time::{Duration, Instant};

use navak_core::model::SessionId;
use navak_ipc::{
    DecideOutbox, Event, OutboxDecided, OutboxDecision, OutboxDetail, OutboxEntry, OutboxPage,
    OutboxState, TextSource,
};

use super::*;
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest};

fn entry(id: &str, created_at: i64, state: OutboxState) -> OutboxEntry {
    OutboxEntry {
        id: id.to_owned(),
        session_id: SessionId("s1".to_owned()),
        class: "git_push".to_owned(),
        recipient: "origin".to_owned(),
        text: format!("git push origin {id}"),
        source: TextSource::Agent,
        translation: None,
        idempotency_key: format!("k-{id}"),
        state,
        cwd: Some("C:\\work".to_owned()),
        edited: false,
        revision: 0,
        failure: None,
        created_at,
        decided_at: None,
        finished_at: None,
        result: None,
        mcp: None,
    }
}

fn page(entries: Vec<OutboxEntry>, next_before: Option<i64>) -> Result<PanelReply, ActionError> {
    Ok(PanelReply::OutboxPage(Box::new(OutboxPage {
        entries,
        next_before,
    })))
}

fn decide_of(ask: &PanelRequest) -> DecideOutbox {
    match &ask.op {
        PanelOp::OutboxDecide(decide) => decide.clone(),
        other => panic!("not a decision: {other:?}"),
    }
}

#[test]
fn a_publication_card_shows_the_held_file_and_keeps_the_sealed_version_read_only() {
    let mut e = entry("version-2", 1, OutboxState::Pending);
    e.class = navak_core::outbox::ARTIFACT_PUBLISH_CLASS.into();
    e.recipient = "https://example.test/dav/report-v2.md".into();
    let file = navak_artifacts::PublishRequest::new(
        "report",
        2,
        "Quarterly report",
        navak_artifacts::ArtifactKind::Markdown,
        b"# Report",
        navak_artifacts::PublishTarget::WebdavPut {
            url: e.recipient.clone(),
        },
        &str::to_owned,
    )
    .unwrap();
    e.text = serde_json::to_string(&navak_artifacts::PublicationReview {
        publication: file,
        public_url: "https://example.test/public/report-v2.md".into(),
    })
    .unwrap();
    let parsed = view::publication_review(&e).unwrap();
    assert_eq!(parsed.publication.preview, "# Report");
    assert_eq!(parsed.publication.version, 2);
    let mut shown = e.clone();
    shown.mask_card_fields(|s| {
        let masked = s
            .replace("Quarterly report", "hidden title")
            .replace("# Report", "hidden preview")
            .replace("report-v2", "hidden-file");
        (masked != s).then_some(masked)
    });
    let review = view::publication_review(&shown).unwrap();
    assert_eq!(review.publication.title, "hidden title");
    assert_eq!(review.publication.preview, "hidden preview");
    assert!(!review.public_url.contains("report-v2"));
    assert_eq!(shown.class, e.class);
    assert!(!Card::new(shown, 1).editable());
    let mut outbox = ready(Instant::now());
    outbox.card.as_mut().unwrap().entry = e.clone();
    assert!(outbox.begin_edit().is_none());
    e.recipient.push_str("/elsewhere");
    assert!(view::publication_review(&e).is_none());
}

fn list_of(asks: &[PanelRequest]) -> Vec<&PanelRequest> {
    asks.iter()
        .filter(|ask| matches!(ask.op, PanelOp::OutboxList(_)))
        .collect()
}

/// An open panel with `a` and `b` waiting and `c` sent, the card on `a`
/// drawn at `start`.
fn ready(start: Instant) -> Outbox {
    let mut outbox = Outbox::new("test");
    let asks = outbox.open();
    let lists = list_of(&asks);
    assert_eq!(lists.len(), 2, "{asks:?}");
    let (pending, journal) = (lists[0].request, lists[1].request);
    outbox.on_answer(
        pending,
        page(
            vec![
                entry("b", 20, OutboxState::Pending),
                entry("a", 10, OutboxState::Pending),
            ],
            None,
        ),
    );
    outbox.on_answer(journal, page(vec![entry("c", 5, OutboxState::Sent)], None));
    outbox.select(1);
    outbox.shown(start);
    assert_eq!(outbox.card().map(|c| c.entry.id.as_str()), Some("a"));
    outbox
}

#[test]
fn send_needs_two_fresh_presses_after_the_card_was_seen() {
    let start = Instant::now();
    let mut outbox = ready(start);
    // Too soon after the card was drawn.
    assert_eq!(
        outbox.press_send(false, start + Duration::from_millis(100)),
        Press::Ignored
    );
    let t = start + MIN_SHOWN;
    // A held key is no press.
    assert_eq!(outbox.press_send(true, t), Press::Ignored);
    assert_eq!(outbox.press_send(false, t), Press::Armed);
    assert!(outbox.armed(t));
    let Press::Send(ask) = outbox.press_send(false, t + Duration::from_millis(300)) else {
        panic!("the second press did not send");
    };
    let decide = decide_of(&ask);
    assert_eq!(decide.id, "a");
    assert_eq!(decide.decision, OutboxDecision::Approve);
    assert_eq!(decide.expected_revision, Some(0));
    assert!(decide.operation_id.starts_with("test."));
    assert!(navak_core::outbox::is_outbox_key(&decide.operation_id));
    // While it goes, nothing more goes.
    assert_eq!(
        outbox.press_send(false, t + Duration::from_millis(600)),
        Press::Ignored
    );
}

#[test]
fn an_armed_send_runs_out() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, t), Press::Armed);
    assert_eq!(outbox.press_send(false, t + ARM_TIMEOUT), Press::Armed);
}

#[test]
fn focus_leaving_drops_an_armed_send() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, t), Press::Armed);
    outbox.focus_left();
    assert_eq!(outbox.press_send(false, t), Press::Armed);
}

#[test]
fn a_change_of_the_card_under_the_cursor_drops_the_confirmation() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, t), Press::Armed);
    // Another window edited the text.
    let mut edited = entry("a", 10, OutboxState::Pending);
    edited.text = "git push --force origin main".to_owned();
    edited.edited = true;
    edited.revision = 1;
    outbox.on_event(&Event::OutboxChanged {
        entry: Box::new(edited),
    });
    assert!(!outbox.armed(t));
    // The new version has not been drawn yet: no press counts.
    assert_eq!(outbox.press_send(false, t), Press::Ignored);
    outbox.shown(t);
    assert_eq!(outbox.press_send(false, t), Press::Ignored);
    let later = t + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, later), Press::Armed);
    let Press::Send(ask) = outbox.press_send(false, later) else {
        panic!("no send");
    };
    assert_eq!(decide_of(&ask).expected_revision, Some(1));
}

#[test]
fn moving_the_cursor_drops_the_confirmation() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, t), Press::Armed);
    outbox.step_cursor(false);
    assert_eq!(outbox.card().map(|c| c.entry.id.as_str()), Some("b"));
    outbox.step_cursor(true);
    assert_eq!(outbox.card().map(|c| c.entry.id.as_str()), Some("a"));
    outbox.shown(t);
    let later = t + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, later), Press::Armed);
}

#[test]
fn an_edit_drops_the_confirmation_and_the_next_send_names_the_new_revision() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, t), Press::Armed);
    assert_eq!(outbox.begin_edit().as_deref(), Some("git push origin a"));
    assert!(!outbox.armed(t));
    // No press while the text is being edited.
    assert_eq!(outbox.press_send(false, t), Press::Ignored);
    let Some(ask) = outbox.save_edit("git push origin a:main") else {
        panic!("the edit did not go");
    };
    let PanelOp::OutboxEdit(edit) = &ask.op else {
        panic!("not an edit: {ask:?}");
    };
    assert_eq!(edit.text, "git push origin a:main");
    assert_eq!(edit.translation, None);
    let mut saved = entry("a", 10, OutboxState::Pending);
    saved.text = edit.text.clone();
    saved.edited = true;
    saved.revision = 1;
    let asks = outbox.on_answer(ask.request, Ok(PanelReply::OutboxEdited(Box::new(saved))));
    assert!(
        asks.iter()
            .any(|a| matches!(&a.op, PanelOp::OutboxGet(id) if id == "a"))
    );
    let card = outbox.card().cloned().unwrap_or_else(|| panic!("no card"));
    assert!(!card.editing);
    assert_eq!(card.entry.revision, 1);
    // Drawn anew, then two presses again.
    outbox.shown(t);
    let later = t + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, later), Press::Armed);
    let Press::Send(ask) = outbox.press_send(false, later) else {
        panic!("no send");
    };
    assert_eq!(decide_of(&ask).expected_revision, Some(1));
}

#[test]
fn an_empty_or_unchanged_edit_sends_nothing() {
    let start = Instant::now();
    let mut outbox = ready(start);
    outbox.begin_edit();
    assert_eq!(outbox.save_edit(""), None);
    assert_eq!(outbox.problem(), Some(Problem::EmptyText));
    assert!(outbox.card().is_some_and(|c| c.editing));
    assert_eq!(outbox.save_edit("git push origin a"), None);
    assert!(outbox.card().is_some_and(|c| !c.editing));
}

#[test]
fn only_a_waiting_entry_can_be_edited_or_decided() {
    let start = Instant::now();
    let mut outbox = ready(start);
    outbox.select(2);
    outbox.shown(start);
    assert_eq!(outbox.card().map(|c| c.entry.id.as_str()), Some("c"));
    assert_eq!(outbox.begin_edit(), None);
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, t), Press::Ignored);
    assert_eq!(outbox.reject(false, t), None);
}

#[test]
fn a_decision_without_an_answer_is_repeated_with_the_same_operation_id() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    outbox.press_send(false, t);
    let Press::Send(first) = outbox.press_send(false, t) else {
        panic!("no send");
    };
    let first_id = decide_of(&first).operation_id;
    outbox.on_answer(first.request, Err(ActionError::Unknown));
    assert_eq!(outbox.problem(), Some(Problem::Unsure));
    // One press repeats it, with the same id: the engine finds the first.
    let Press::Send(again) = outbox.press_send(false, t) else {
        panic!("no repeat");
    };
    assert_eq!(decide_of(&again).operation_id, first_id);
    // The link breaks before this answer too; after the reconnect the
    // decision is still the same one.
    outbox.on_connected();
    let Press::Send(third) = outbox.press_send(false, t) else {
        panic!("no repeat after reconnect");
    };
    assert_eq!(decide_of(&third).operation_id, first_id);
    let mut approved = entry("a", 10, OutboxState::Approved);
    approved.decided_at = Some(30);
    outbox.on_answer(
        third.request,
        Ok(PanelReply::OutboxDecided(Box::new(OutboxDecided {
            entry: approved,
            already_done: true,
        }))),
    );
    assert_eq!(outbox.unsure("a"), None);
    assert!(outbox.pending().iter().all(|e| e.id != "a"));
    assert!(outbox.journal().iter().any(|e| e.id == "a"));
    assert_eq!(outbox.press_send(false, t), Press::Ignored);
}

#[test]
fn a_stale_revision_reads_as_changed_and_asks_to_look_again() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    outbox.press_send(false, t);
    let Press::Send(ask) = outbox.press_send(false, t) else {
        panic!("no send");
    };
    let asks = outbox.on_answer(
        ask.request,
        Ok(PanelReply::OutboxRefused(OutboxRefusal::Conflict)),
    );
    assert_eq!(outbox.problem(), Some(Problem::Changed));
    assert!(
        asks.iter()
            .any(|a| matches!(&a.op, PanelOp::OutboxGet(id) if id == "a"))
    );
    // The card must be drawn again and confirmed twice again.
    assert_eq!(outbox.press_send(false, t + MIN_SHOWN), Press::Ignored);
    outbox.shown(t + MIN_SHOWN);
    assert_eq!(outbox.press_send(false, t + MIN_SHOWN * 2), Press::Armed);
}

#[test]
fn reject_takes_one_fresh_press() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.reject(true, t), None);
    let Some(ask) = outbox.reject(false, t) else {
        panic!("no rejection");
    };
    let decide = decide_of(&ask);
    assert_eq!(decide.decision, OutboxDecision::Reject);
    assert_eq!(decide.expected_revision, Some(0));
}

#[test]
fn answers_after_switching_stay_with_their_entry() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    // The log of `a` is asked; the cursor goes to `b` before it comes.
    let asks = outbox.select(1);
    assert!(asks.is_empty(), "the card on `a` was read already");
    let get_a = outbox
        .asked
        .iter()
        .find(|(_, asked)| matches!(asked, Asked::Get(id) if id == "a"))
        .map(|(request, _)| *request)
        .unwrap_or_else(|| panic!("no read of a"));
    outbox.press_send(false, t);
    let Press::Send(decide_a) = outbox.press_send(false, t) else {
        panic!("no send");
    };
    outbox.select(0);
    assert_eq!(outbox.card().map(|c| c.entry.id.as_str()), Some("b"));
    outbox.on_answer(
        get_a,
        Ok(PanelReply::OutboxDetail(Box::new(OutboxDetail {
            entry: entry("a", 10, OutboxState::Pending),
            log: Vec::new(),
        }))),
    );
    // The card on `b` did not take `a`'s log.
    assert!(outbox.card().is_some_and(|c| c.log.is_none()));
    outbox.on_answer(
        decide_a.request,
        Ok(PanelReply::OutboxDecided(Box::new(OutboxDecided {
            entry: entry("a", 10, OutboxState::Approved),
            already_done: false,
        }))),
    );
    assert_eq!(outbox.card().map(|c| c.entry.id.as_str()), Some("b"));
    assert_eq!(outbox.problem(), None);
    assert_eq!(outbox.waiting_count(), (1, false));
    // The cursor stayed on `b`.
    assert_eq!(
        outbox.row(outbox.cursor()).map(|e| e.id.as_str()),
        Some("b")
    );
}

#[test]
fn events_keep_the_counter_and_the_lists_without_asking() {
    let start = Instant::now();
    let mut outbox = ready(start);
    assert_eq!(outbox.waiting_count(), (2, false));
    let asks = outbox.on_event(&Event::OutboxAdded {
        entry: Box::new(entry("d", 30, OutboxState::Pending)),
    });
    assert!(list_of(&asks).is_empty(), "{asks:?}");
    assert_eq!(outbox.waiting_count(), (3, false));
    assert_eq!(outbox.row(0).map(|e| e.id.as_str()), Some("d"));
    // The same event twice is one entry.
    outbox.on_event(&Event::OutboxAdded {
        entry: Box::new(entry("d", 30, OutboxState::Pending)),
    });
    assert_eq!(outbox.waiting_count(), (3, false));
    // Rejected elsewhere: it leaves the waiting list for the journal.
    outbox.on_event(&Event::OutboxChanged {
        entry: Box::new(entry("b", 20, OutboxState::Rejected)),
    });
    assert_eq!(outbox.waiting_count(), (2, false));
    assert_eq!(
        outbox
            .journal()
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        ["b", "c"]
    );
    // An older word does not undo a newer one.
    outbox.on_event(&Event::OutboxChanged {
        entry: Box::new(entry("b", 20, OutboxState::Pending)),
    });
    assert_eq!(outbox.waiting_count(), (2, false));
    // The card stays on `a`.
    assert_eq!(outbox.card().map(|c| c.entry.id.as_str()), Some("a"));
}

#[test]
fn an_entry_heard_of_while_the_list_is_read_is_not_lost() {
    let mut outbox = Outbox::new("test");
    let asks = outbox.on_connected();
    let pending = list_of(&asks)[0].request;
    outbox.on_event(&Event::OutboxAdded {
        entry: Box::new(entry("new", 50, OutboxState::Pending)),
    });
    // The page was read before the entry came.
    outbox.on_answer(
        pending,
        page(vec![entry("a", 10, OutboxState::Pending)], None),
    );
    assert_eq!(outbox.waiting_count(), (2, false));
    assert_eq!(outbox.row(0).map(|e| e.id.as_str()), Some("new"));
}

#[test]
fn the_counter_is_read_on_connect_even_while_the_panel_is_closed() {
    let mut outbox = Outbox::new("test");
    let asks = outbox.on_connected();
    assert_eq!(list_of(&asks).len(), 1);
    let PanelOp::OutboxList(query) = &asks[0].op else {
        panic!("not a list");
    };
    assert_eq!(query.state, Some(OutboxState::Pending));
    outbox.on_answer(
        asks[0].request,
        page(vec![entry("a", 10, OutboxState::Pending)], Some(10)),
    );
    assert_eq!(outbox.waiting_count(), (1, true));
}

#[test]
fn the_journal_is_read_page_by_page() {
    let start = Instant::now();
    let mut outbox = Outbox::new("test");
    let asks = outbox.open();
    let lists = list_of(&asks);
    let (pending, journal) = (lists[0].request, lists[1].request);
    outbox.on_answer(pending, page(Vec::new(), None));
    outbox.on_answer(
        journal,
        page(vec![entry("c", 5, OutboxState::Sent)], Some(5)),
    );
    outbox.shown(start);
    assert!(outbox.has_more());
    let Some(next) = outbox.more() else {
        panic!("no next page");
    };
    let PanelOp::OutboxList(query) = &next.op else {
        panic!("not a list");
    };
    assert_eq!(query.before, Some(5));
    assert_eq!(query.state, None);
    // No second read of the same page while one goes.
    assert_eq!(outbox.more(), None);
    outbox.on_answer(
        next.request,
        page(
            vec![
                entry("x", 3, OutboxState::Expired),
                entry("c", 5, OutboxState::Sent),
            ],
            None,
        ),
    );
    assert_eq!(
        outbox
            .journal()
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        ["c", "x"]
    );
    assert!(!outbox.has_more());
}

#[test]
fn an_old_engine_is_said_once_and_not_asked_again() {
    let mut outbox = Outbox::new("test");
    let asks = outbox.open();
    outbox.on_answer(
        asks[0].request,
        Ok(PanelReply::OutboxRefused(OutboxRefusal::Unsupported)),
    );
    assert!(outbox.unsupported());
    assert_eq!(
        outbox.problem(),
        Some(Problem::Refused(OutboxRefusal::Unsupported))
    );
    // The other answer is no longer awaited.
    assert!(
        outbox
            .on_answer(asks[1].request, page(Vec::new(), None))
            .is_empty()
    );
    outbox.close();
    assert!(outbox.open().is_empty());
    assert_eq!(outbox.more(), None);
    assert!(
        outbox
            .on_event(&Event::OutboxAdded {
                entry: Box::new(entry("a", 1, OutboxState::Pending)),
            })
            .is_empty()
    );
    assert_eq!(outbox.waiting_count(), (0, false));
}

#[test]
fn hidden_and_direction_marks_are_shown() {
    let text = "git push\u{202E}evil\u{200B}\u{7}\r\u{FEFF}\u{E0041}\nnext\tok";
    assert_eq!(
        visible(text),
        "git push<U+202E>evil<U+200B><U+0007><U+000D><U+FEFF><U+E0041>\nnext\tok"
    );
}

#[test]
fn requests_are_numbered_apart_from_the_panes_and_the_terminal() {
    let panes_top = crate::split::request_base(15, (1 << 12) - 1) + (1 << 36);
    assert!(panes_top <= OUTBOX_REQUESTS);
    const { assert!(OUTBOX_REQUESTS < crate::engine::TERMINAL_REQUESTS) };
    let mut outbox = Outbox::new("test");
    for ask in outbox.on_connected() {
        assert!(Outbox::owns(ask.request));
        assert!(!crate::terminal::Terminals::owns(ask.request));
    }
}

#[test]
fn an_old_engine_refusal_is_told_apart() {
    let old = navak_ipc::ClientError::UnsupportedVersion {
        message: "raw".to_owned(),
    };
    assert_eq!(refusal(&old), Some(OutboxRefusal::Unsupported));
    let conflict = navak_ipc::ClientError::Rpc(navak_ipc::RpcError::new(
        navak_ipc::ErrorCode::Conflict,
        "raw",
    ));
    assert_eq!(refusal(&conflict), Some(OutboxRefusal::Conflict));
    assert_eq!(refusal(&navak_ipc::ClientError::Disconnected), None);
}

fn ran(mut entry: OutboxEntry, failure: Option<navak_ipc::OutboxFailure>) -> OutboxEntry {
    entry.failure = failure;
    entry.result = Some(navak_ipc::OutboxResult {
        revision: entry.revision,
        started_at: entry.created_at + 1,
        duration_ms: 900,
        exit_code: Some(1),
        output_tail: "error: failed to push some refs\n".to_owned(),
        output_cut: false,
        check: navak_ipc::OutboxCheck::ExitCode,
        sent_id: None,
    });
    entry
}

#[test]
fn the_output_unfolds_only_on_an_entry_that_has_some() {
    let start = Instant::now();
    let mut outbox = ready(start);
    // `a` waits: nothing ran, nothing to unfold.
    assert!(!outbox.toggle_output());
    assert!(!outbox.card().is_some_and(|c| c.output_open));
    // `c` was sent by an engine before the sender: no result.
    outbox.select(2);
    assert!(!outbox.toggle_output());
    outbox.on_event(&Event::OutboxChanged {
        entry: Box::new(ran(
            entry("c", 5, OutboxState::Failed),
            Some(navak_ipc::OutboxFailure::SendFailed),
        )),
    });
    assert!(outbox.toggle_output());
    assert!(outbox.card().is_some_and(|c| c.output_open));
    assert!(outbox.toggle_output());
    assert!(!outbox.card().is_some_and(|c| c.output_open));
}

#[test]
fn unfolded_output_stays_open_while_its_entry_moves_on_and_folds_on_another_entry() {
    let start = Instant::now();
    let mut outbox = ready(start);
    outbox.select(2);
    let failed = ran(
        entry("c", 5, OutboxState::Failed),
        Some(navak_ipc::OutboxFailure::SendFailed),
    );
    outbox.on_event(&Event::OutboxChanged {
        entry: Box::new(failed.clone()),
    });
    assert!(outbox.toggle_output());
    // A fresh word on the same entry keeps it open.
    let mut again = failed;
    again.finished_at = Some(99);
    outbox.on_event(&Event::OutboxChanged {
        entry: Box::new(again),
    });
    assert!(outbox.card().is_some_and(|c| c.output_open));
    outbox.select(0);
    outbox.select(2);
    assert!(!outbox.card().is_some_and(|c| c.output_open));
}

// --- Sending a failed entry again (protocol 1.28) ---------------------------------

fn failed_with(failure: Option<navak_ipc::OutboxFailure>) -> OutboxEntry {
    OutboxEntry {
        failure,
        decided_at: Some(30),
        finished_at: Some(40),
        ..entry("f", 30, OutboxState::Failed)
    }
}

/// An open panel of a 1.28 engine with the failed entry `f` on the card,
/// drawn at `start`.
fn failed_ready(start: Instant, failure: Option<navak_ipc::OutboxFailure>) -> Outbox {
    let mut outbox = Outbox::new("test");
    outbox.set_engine_events(true);
    let asks = outbox.open();
    let lists = list_of(&asks);
    let (pending, journal) = (lists[0].request, lists[1].request);
    outbox.on_answer(pending, page(Vec::new(), None));
    outbox.on_answer(journal, page(vec![failed_with(failure)], None));
    outbox.select(0);
    outbox.shown(start);
    assert_eq!(outbox.card().map(|c| c.entry.id.as_str()), Some("f"));
    outbox
}

fn retry_of(ask: &PanelRequest) -> navak_ipc::RetryOutbox {
    match &ask.op {
        PanelOp::OutboxRetry(retry) => retry.clone(),
        other => panic!("not a retry: {other:?}"),
    }
}

fn decided(entry: OutboxEntry, already_done: bool) -> Result<PanelReply, ActionError> {
    Ok(PanelReply::OutboxDecided(Box::new(OutboxDecided {
        entry,
        already_done,
    })))
}

#[test]
fn a_failure_where_nothing_ran_is_sent_again_on_one_fresh_press_of_its_own_key() {
    let start = Instant::now();
    let mut outbox = failed_ready(start, Some(navak_ipc::OutboxFailure::FolderMissing));
    assert!(outbox.can_retry());
    // `Enter` (the send of a waiting entry) never sends a failed one again.
    assert_eq!(outbox.press_send(false, start + MIN_SHOWN), Press::Ignored);
    // Too soon after the card was drawn, or a held key: no press.
    assert_eq!(
        outbox.press_retry(false, start + Duration::from_millis(100)),
        None
    );
    assert_eq!(outbox.press_retry(true, start + MIN_SHOWN), None);
    let ask = outbox
        .press_retry(false, start + MIN_SHOWN)
        .expect("one press sends");
    let retry = retry_of(&ask);
    assert_eq!(retry.id, "f");
    assert!(!retry.may_have_left_ok, "nothing ran: no word needed");
    assert!(navak_core::outbox::is_outbox_key(&retry.operation_id));
    // While it goes, nothing more goes.
    assert!(outbox.retrying("f"));
    assert_eq!(outbox.press_retry(false, start + MIN_SHOWN * 2), None);
}

#[test]
fn an_entry_that_may_have_left_asks_first_and_sends_only_on_the_separate_confirmation() {
    for failure in [
        Some(navak_ipc::OutboxFailure::Interrupted),
        Some(navak_ipc::OutboxFailure::SendFailed),
        Some(navak_ipc::OutboxFailure::TimedOut),
        Some(navak_ipc::OutboxFailure::NotVerified),
        Some(navak_ipc::OutboxFailure::Other),
        None,
    ] {
        let start = Instant::now();
        let mut outbox = failed_ready(start, failure);
        let t = start + MIN_SHOWN;
        // The confirmation alone, before the question, sends nothing.
        assert_eq!(outbox.confirm_retry(false, t), None, "{failure:?}");
        assert_eq!(outbox.press_retry(false, t), None, "{failure:?}");
        assert!(outbox.confirming_retry(), "{failure:?}");
        // A second press of «Send again» is no confirmation either.
        assert_eq!(outbox.press_retry(false, t), None, "{failure:?}");
        // The question has to be seen first.
        outbox.shown(t);
        assert_eq!(outbox.confirm_retry(false, t), None, "{failure:?}");
        assert_eq!(outbox.confirm_retry(true, t + MIN_SHOWN), None, "held");
        let ask = outbox
            .confirm_retry(false, t + MIN_SHOWN)
            .expect("the confirmation sends");
        assert!(retry_of(&ask).may_have_left_ok, "{failure:?}");
        assert!(!outbox.confirming_retry());
    }
}

#[test]
fn the_question_before_a_retry_goes_when_the_card_changes_or_focus_leaves() {
    let start = Instant::now();
    let mut outbox = failed_ready(start, Some(navak_ipc::OutboxFailure::SendFailed));
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.press_retry(false, t), None);
    outbox.shown(t);
    outbox.focus_left();
    assert!(!outbox.confirming_retry());
    assert_eq!(outbox.confirm_retry(false, t + MIN_SHOWN), None);

    assert_eq!(outbox.press_retry(false, t), None);
    outbox.shown(t);
    // Another window sent it again meanwhile: a new card version.
    let mut moved = failed_with(Some(navak_ipc::OutboxFailure::SendFailed));
    moved.state = OutboxState::Approved;
    outbox.on_event(&Event::OutboxChanged {
        entry: Box::new(moved),
    });
    assert!(!outbox.confirming_retry());
    assert!(!outbox.can_retry(), "an approved entry is not retried");
    assert_eq!(outbox.confirm_retry(false, t + MIN_SHOWN * 2), None);
}

#[test]
fn a_retry_moves_a_failed_entry_on_by_event_and_an_older_read_does_not_undo_it() {
    let start = Instant::now();
    let mut outbox = failed_ready(start, Some(navak_ipc::OutboxFailure::FolderMissing));
    let mut approved = failed_with(None);
    approved.state = OutboxState::Approved;
    approved.finished_at = None;
    // A read answer saying "approved" may predate the failure: kept failed.
    outbox.on_answer(
        RequestId(OUTBOX_REQUESTS + 999),
        Ok(PanelReply::OutboxDetail(Box::new(OutboxDetail {
            entry: approved.clone(),
            log: Vec::new(),
        }))),
    );
    assert_eq!(
        outbox.card().map(|c| c.entry.state),
        Some(OutboxState::Failed)
    );
    let get = outbox.read_card().expect("a read of the card");
    outbox.on_answer(
        get.request,
        Ok(PanelReply::OutboxDetail(Box::new(OutboxDetail {
            entry: approved.clone(),
            log: Vec::new(),
        }))),
    );
    assert_eq!(
        outbox.card().map(|c| c.entry.state),
        Some(OutboxState::Failed)
    );
    // The retry's own event, in the engine's order, moves it on.
    outbox.on_event(&Event::OutboxChanged {
        entry: Box::new(approved),
    });
    assert_eq!(
        outbox.card().map(|c| c.entry.state),
        Some(OutboxState::Approved)
    );
    assert!(!outbox.can_retry());
}

#[test]
fn the_engine_asking_for_confirmation_opens_the_question_and_changes_nothing() {
    let start = Instant::now();
    // This build thinks nothing ran; the engine knows better.
    let mut outbox = failed_ready(start, Some(navak_ipc::OutboxFailure::ShellMissing));
    let t = start + MIN_SHOWN;
    let ask = outbox.press_retry(false, t).expect("sent");
    let asks = outbox.on_answer(
        ask.request,
        Ok(PanelReply::OutboxRefused(
            OutboxRefusal::ConfirmationRequired,
        )),
    );
    assert!(asks.is_empty());
    assert!(outbox.confirming_retry());
    assert_eq!(
        outbox.card().map(|c| c.entry.state),
        Some(OutboxState::Failed)
    );
    outbox.shown(t);
    let ask = outbox
        .confirm_retry(false, t + MIN_SHOWN)
        .expect("the confirmation sends");
    assert!(retry_of(&ask).may_have_left_ok);
}

#[test]
fn a_retry_without_an_answer_is_repeated_with_the_same_operation_id() {
    let start = Instant::now();
    let mut outbox = failed_ready(start, Some(navak_ipc::OutboxFailure::FolderMissing));
    let t = start + MIN_SHOWN;
    let first = outbox.press_retry(false, t).expect("sent");
    let asks = outbox.on_answer(first.request, Err(ActionError::Unknown));
    assert!(asks.is_empty());
    assert_eq!(outbox.problem(), Some(Problem::RetryUnsure));
    assert!(outbox.unsure_retry("f").is_some());
    let again = outbox.press_retry(false, t).expect("repeated");
    assert_eq!(retry_of(&again).operation_id, retry_of(&first).operation_id);
    // The engine had it already: said in words, nothing started twice.
    let mut approved = failed_with(None);
    approved.state = OutboxState::Approved;
    let asks = outbox.on_answer(again.request, decided(approved, true));
    assert_eq!(outbox.problem(), Some(Problem::AlreadyRetried));
    assert!(outbox.unsure_retry("f").is_none());
    assert!(
        asks.iter()
            .any(|a| a.op == PanelOp::OutboxGet("f".to_owned())),
        "the log is read again: {asks:?}"
    );
}

#[test]
fn a_retry_that_finds_the_entry_moved_on_says_so_and_reads_it_again() {
    let start = Instant::now();
    let mut outbox = failed_ready(start, Some(navak_ipc::OutboxFailure::FolderMissing));
    let ask = outbox.press_retry(false, start + MIN_SHOWN).expect("sent");
    let asks = outbox.on_answer(
        ask.request,
        Ok(PanelReply::OutboxRefused(OutboxRefusal::Conflict)),
    );
    assert_eq!(outbox.problem(), Some(Problem::RetryConflict));
    assert!(
        asks.iter()
            .any(|a| a.op == PanelOp::OutboxGet("f".to_owned()))
    );
    // The outbox itself stays: a refused retry is not an engine without one.
    assert!(!outbox.unsupported());
    assert_eq!(outbox.rows(), 1);
}

#[test]
fn an_engine_older_than_1_28_offers_no_retry() {
    let start = Instant::now();
    let mut outbox = failed_ready(start, Some(navak_ipc::OutboxFailure::FolderMissing));
    outbox.set_engine_events(false);
    assert!(!outbox.can_retry());
    assert_eq!(outbox.press_retry(false, start + MIN_SHOWN), None);

    // An engine that turns out not to have it after all: said, the rest stays.
    let mut outbox = failed_ready(start, Some(navak_ipc::OutboxFailure::FolderMissing));
    let ask = outbox.press_retry(false, start + MIN_SHOWN).expect("sent");
    outbox.on_answer(
        ask.request,
        Ok(PanelReply::OutboxRefused(OutboxRefusal::RetryUnsupported)),
    );
    assert_eq!(
        outbox.problem(),
        Some(Problem::Refused(OutboxRefusal::RetryUnsupported))
    );
    assert!(!outbox.unsupported() && !outbox.can_retry());
    assert_eq!(outbox.rows(), 1);
}

#[test]
fn opening_reads_the_waiting_entries_again_only_without_the_engines_events() {
    // An older engine: events come only for followed sessions.
    let mut outbox = Outbox::new("test");
    let first = outbox.open();
    let pending = list_of(&first)[0].request;
    outbox.on_answer(pending, page(Vec::new(), None));
    outbox.close();
    let again = outbox.open();
    assert_eq!(list_of(&again).len(), 1, "{again:?}");

    // A 1.28 engine sends every session's: what was read stays current.
    let mut outbox = Outbox::new("test");
    outbox.set_engine_events(true);
    let first = outbox.open();
    let lists = list_of(&first);
    let (pending, journal) = (lists[0].request, lists[1].request);
    outbox.on_answer(pending, page(Vec::new(), None));
    outbox.on_answer(journal, page(Vec::new(), None));
    outbox.close();
    // An entry of a session the window does not follow.
    let mut other = entry("z", 50, OutboxState::Pending);
    other.session_id = SessionId("background".to_owned());
    outbox.on_event(&Event::OutboxAdded {
        entry: Box::new(other),
    });
    assert_eq!(outbox.waiting_count(), (1, false));
    let again = outbox.open();
    assert!(list_of(&again).is_empty(), "{again:?}");
}

// --- Calls of MCP tools (protocol 1.29) -------------------------------------------

const MAIL_ARGS: &str = "{\n  \"body\": \"Hello,\\n\\n  see the file.\",\n  \"subject\": \"Report\",\n  \"to\": \"ann@example.com\",\n  \"token\": \"‹secret: github-token›\"\n}";

fn mcp_entry(id: &str, state: OutboxState, text: &str) -> OutboxEntry {
    OutboxEntry {
        class: "message".to_owned(),
        recipient: "ann@example.com".to_owned(),
        text: text.to_owned(),
        cwd: None,
        mcp: Some(navak_ipc::OutboxMcp {
            server: "mail".to_owned(),
            tool: "send_email".to_owned(),
        }),
        ..entry(id, 10, state)
    }
}

/// An open panel with the held letter `m` on the card, drawn at `start`.
pub(super) fn mcp_ready(start: Instant) -> Outbox {
    let mut outbox = Outbox::new("test");
    outbox.set_engine_events(true);
    let asks = outbox.open();
    let lists = list_of(&asks);
    let (pending, journal) = (lists[0].request, lists[1].request);
    outbox.on_answer(
        pending,
        page(vec![mcp_entry("m", OutboxState::Pending, MAIL_ARGS)], None),
    );
    outbox.on_answer(journal, page(Vec::new(), None));
    outbox.select(0);
    outbox.shown(start);
    assert_eq!(outbox.card().map(|c| c.entry.id.as_str()), Some("m"));
    outbox
}

fn edit_of(ask: &PanelRequest) -> EditOutbox {
    match &ask.op {
        PanelOp::OutboxEdit(edit) => edit.clone(),
        other => panic!("not an edit: {other:?}"),
    }
}

#[test]
fn late_masks_closing_an_editor_keeps_an_inflight_save_guarded() {
    let start = Instant::now();
    let mut outbox = mcp_ready(start);
    outbox.begin_field_edit().unwrap();
    let edit = outbox
        .save_fields(&[("subject".into(), "updated".into())])
        .unwrap();
    outbox.cancel_edit();
    assert!(outbox.card().unwrap().saving);
    assert_eq!(outbox.press_send(false, start + MIN_SHOWN), Press::Ignored);
    outbox.on_answer(
        edit.request,
        Ok(PanelReply::OutboxRefused(OutboxRefusal::BadRequest)),
    );
    assert!(!outbox.card().unwrap().saving);
}

#[test]
fn a_call_edits_its_text_fields_in_place_and_keeps_the_secret_as_shown() {
    let start = Instant::now();
    let mut outbox = mcp_ready(start);
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, t), Press::Armed);
    let values = outbox.begin_field_edit().expect("a letter has text fields");
    assert!(!outbox.armed(t), "an edit drops an armed send");
    let keys: Vec<&str> = values.iter().map(|(k, _)| k.as_str()).collect();
    // The masked token is not offered; the order is the letter's.
    assert_eq!(keys, ["to", "subject", "body"]);
    assert_eq!(values[2].1, "Hello,\n\n  see the file.");
    let edits = vec![
        ("to".to_owned(), "ann@example.com".to_owned()),
        ("subject".to_owned(), "Report".to_owned()),
        (
            "body".to_owned(),
            "Hello,\n\n  see the files.\tThanks".to_owned(),
        ),
    ];
    let ask = outbox.save_fields(&edits).expect("a changed field goes");
    let edit = edit_of(&ask);
    let sent: serde_json::Value = serde_json::from_str(&edit.text).expect("JSON");
    assert_eq!(sent["body"], "Hello,\n\n  see the files.\tThanks");
    assert_eq!(sent["token"], "‹secret: github-token›");
    assert_eq!(edit.translation, None);
    // The engine takes it: the card says the owner edited it and the next
    // approval names that revision.
    let mut saved = mcp_entry("m", OutboxState::Pending, &edit.text);
    saved.edited = true;
    saved.revision = 1;
    outbox.on_answer(ask.request, Ok(PanelReply::OutboxEdited(Box::new(saved))));
    let card = outbox.card().cloned().expect("card");
    assert!(!card.editing && !card.fields);
    assert!(card.entry.edited);
    outbox.shown(t);
    let later = t + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, later), Press::Armed);
    let Press::Send(ask) = outbox.press_send(false, later) else {
        panic!("no send");
    };
    assert_eq!(decide_of(&ask).expected_revision, Some(1));
}

#[test]
fn unchanged_fields_leave_the_edit_and_send_nothing() {
    let start = Instant::now();
    let mut outbox = mcp_ready(start);
    let values = outbox.begin_field_edit().expect("fields");
    assert_eq!(outbox.save_fields(&values), None);
    assert!(outbox.card().is_some_and(|c| !c.editing));
}

#[test]
fn a_json_edit_that_changes_a_hidden_value_is_not_sent_and_says_which() {
    let start = Instant::now();
    let mut outbox = mcp_ready(start);
    let text = outbox.begin_edit().expect("JSON edit");
    assert_eq!(text, MAIL_ARGS);
    let changed = text.replace("‹secret: github-token›", "‹secret: github-token› x");
    assert_eq!(outbox.save_edit(&changed), None);
    assert_eq!(
        outbox.problem(),
        Some(Problem::McpEdit(mcp::McpEditError::MaskedChanged(
            "token".to_owned()
        )))
    );
    assert!(outbox.card().is_some_and(|c| c.editing), "the editor stays");
    assert_eq!(outbox.save_edit("not json"), None);
    assert!(matches!(
        outbox.problem(),
        Some(Problem::McpEdit(mcp::McpEditError::NotJson { line: 1, .. }))
    ));
    assert_eq!(outbox.save_edit("[1, 2]"), None);
    assert_eq!(
        outbox.problem(),
        Some(Problem::McpEdit(mcp::McpEditError::NotObject))
    );
    // A valid edit with the secret left as shown goes.
    let ok = text.replace("Report", "Report for May");
    let ask = outbox.save_edit(&ok).expect("goes");
    assert_eq!(edit_of(&ask).text, ok);
}

#[test]
fn the_engine_refusing_an_edit_of_a_call_says_why_and_keeps_the_editor() {
    let start = Instant::now();
    let mut outbox = mcp_ready(start);
    let text = outbox.begin_edit().expect("JSON edit");
    let ask = outbox
        .save_edit(&text.replace("Report", "Re: Report"))
        .expect("goes");
    outbox.on_answer(
        ask.request,
        Ok(PanelReply::OutboxRefused(OutboxRefusal::BadRequest)),
    );
    assert_eq!(outbox.problem(), Some(Problem::McpRefused));
    let card = outbox.card().expect("card");
    assert!(card.editing && !card.saving);
    assert_eq!(card.entry.text, MAIL_ARGS, "the entry is as it was");
}

#[test]
fn a_command_has_no_field_edit_and_no_sent_id() {
    let start = Instant::now();
    let mut outbox = ready(start);
    assert_eq!(outbox.begin_field_edit(), None);
    assert_eq!(outbox.card_sent_id(), None);
    // A command line is never checked as JSON.
    outbox.begin_edit();
    assert!(outbox.save_edit("git push origin a:b").is_some());
}

#[test]
fn a_sent_call_offers_its_id_for_copying_as_it_came() {
    let start = Instant::now();
    let mut outbox = mcp_ready(start);
    let mut sent = mcp_entry("m", OutboxState::Sent, MAIL_ARGS);
    sent.result = Some(navak_ipc::OutboxResult {
        revision: 0,
        started_at: 11,
        duration_ms: 300,
        exit_code: None,
        output_tail: "{\"id\":\"<abc@mail>\"}".to_owned(),
        output_cut: false,
        check: navak_ipc::OutboxCheck::ServerId,
        sent_id: Some("<abc@mail>".to_owned()),
    });
    outbox.on_event(&Event::OutboxChanged {
        entry: Box::new(sent),
    });
    assert_eq!(outbox.card_sent_id(), Some("<abc@mail>"));
}

#[test]
fn a_call_with_an_unknown_outcome_asks_before_it_is_sent_again() {
    let start = Instant::now();
    let mut outbox = Outbox::new("test");
    outbox.set_engine_events(true);
    let asks = outbox.open();
    let lists = list_of(&asks);
    outbox.on_answer(lists[0].request, page(Vec::new(), None));
    let mut failed = mcp_entry("m", OutboxState::Failed, MAIL_ARGS);
    failed.failure = Some(navak_ipc::OutboxFailure::OutcomeUnknown);
    outbox.on_answer(lists[1].request, page(vec![failed], None));
    outbox.select(0);
    outbox.shown(start);
    let t = start + MIN_SHOWN;
    assert_eq!(
        outbox.press_retry(false, t),
        None,
        "may have gone: asks first"
    );
    assert!(outbox.confirming_retry());
    outbox.shown(t);
    let ask = outbox
        .confirm_retry(false, t + MIN_SHOWN)
        .expect("the confirmation sends");
    assert!(retry_of(&ask).may_have_left_ok);
}

#[test]
fn an_arming_past_its_timeout_no_longer_shows_as_armed() {
    let start = Instant::now();
    let mut outbox = ready(start);
    let t = start + MIN_SHOWN;
    assert_eq!(outbox.press_send(false, t), Press::Armed);
    assert!(outbox.armed(t + ARM_TIMEOUT - Duration::from_millis(1)));
    // The view must match what the next press does: past the timeout it
    // arms again instead of sending.
    let late = t + ARM_TIMEOUT;
    assert!(
        !outbox.armed(late),
        "an expired arming still shows as armed"
    );
    assert_eq!(outbox.press_send(false, late), Press::Armed);
}

#[test]
fn the_close_button_during_an_edit_leaves_the_edit_and_keeps_the_panel() {
    let start = Instant::now();
    let mut outbox = ready(start);
    assert!(outbox.begin_edit().is_some());
    assert!(
        !outbox.close_pressed(),
        "the close button hid the panel with an edit open"
    );
    assert!(outbox.is_open(), "the panel closed");
    assert!(outbox.card().is_some_and(|card| !card.editing));
    // Without an edit the same button hides the panel.
    assert!(outbox.close_pressed());
}

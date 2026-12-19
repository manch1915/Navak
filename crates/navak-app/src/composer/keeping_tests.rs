//! What the field keeps of the owner's work: attachments that go with the
//! right message, drafts on disk that survive other windows, restarts and
//! closing, and limits that say what they left out.

use navak_core::model::SessionId;

use super::attach::{AttachmentKind, AttachmentStatus, MAX_ATTACHMENTS, Refusal};
use super::store::{self, SaveDue};
use super::uploads::{Finished, MAX_HELD_BYTES, Uploads};
use super::*;
use crate::engine::{ActionError, ActionRequest, Message, RequestId, SessionAction};

fn session(id: &str) -> SessionId {
    SessionId(id.to_owned())
}

fn desk_with(id: &str, text: &str) -> Desk {
    let mut desk = Desk::new();
    let _ = desk.switch(Some(session(id)));
    desk.composer_mut().buffer_mut().insert(text);
    desk.edited(text.is_empty());
    desk
}

fn message(request: &Option<ActionRequest>) -> Message {
    match request.as_ref().map(|request| &request.action) {
        Some(SessionAction::Send(message)) => message.clone(),
        other => panic!("not a message: {other:?}"),
    }
}

fn status(desk: &Desk, id: AttachmentId) -> AttachmentStatus {
    desk.composer()
        .attachments()
        .get(id)
        .map(|item| item.status.clone())
        .expect("the attachment is there")
}

fn text_on_disk(path: &std::path::Path, id: &str) -> Option<String> {
    store::read(path)
        .into_iter()
        .find(|(session, _)| session.0 == id)
        .map(|(_, draft)| draft.text)
}

#[test]
fn a_late_upload_never_lands_on_an_attachment_added_after_a_switch() {
    let mut desk = desk_with("s", "с файлом");
    let first = desk
        .attach("a.txt".to_owned(), AttachmentKind::File)
        .expect("a");
    desk.composer_mut()
        .attachments_mut()
        .remove(first)
        .expect("removed");
    let _ = desk.switch(Some(session("other")));
    let _ = desk.switch(Some(session("s")));
    let second = desk
        .attach("b.txt".to_owned(), AttachmentKind::File)
        .expect("b");
    assert_ne!(
        first, second,
        "a new attachment took the id of a removed one"
    );
    // The removed file's answer comes first: it finds nothing.
    assert!(!desk.attachment_done(&session("s"), first, Ok("engine-a".to_owned())));
    assert_eq!(
        status(&desk, second),
        AttachmentStatus::Uploading { sent: 0 }
    );
    assert!(desk.attachment_done(&session("s"), second, Ok("engine-b".to_owned())));
    assert_eq!(
        status(&desk, second),
        AttachmentStatus::Ready {
            engine_id: "engine-b".to_owned()
        }
    );
}

#[test]
fn two_windows_saving_keep_each_others_drafts() {
    let dir = tempfile::tempdir().expect("temp");
    let path = store::path_in(dir.path());
    let mut one = Desk::new();
    let mut two = Desk::new();
    let _ = one.preload(store::read(&path));
    let _ = two.preload(store::read(&path));
    let _ = one.switch(Some(session("a")));
    one.composer_mut().buffer_mut().insert("из первого окна");
    one.edited(false);
    let _ = two.switch(Some(session("b")));
    two.composer_mut().buffer_mut().insert("из второго окна");
    two.edited(false);
    one.save_job().run(&path).expect("first write");
    two.save_job().run(&path).expect("second write");
    assert_eq!(
        text_on_disk(&path, "a").as_deref(),
        Some("из первого окна"),
        "the second window's write took the first window's draft"
    );
    assert_eq!(text_on_disk(&path, "b").as_deref(), Some("из второго окна"));
}

#[test]
fn a_message_taken_after_a_switch_leaves_no_draft_on_disk() {
    let dir = tempfile::tempdir().expect("temp");
    let path = store::path_in(dir.path());
    let mut desk = desk_with("a", "отправленное");
    desk.save_job().run(&path).expect("draft written");
    let (_, request) = desk.submit(Phase::Idle, Press::Enter);
    let request = request.expect("sent").request;
    let _ = desk.switch(Some(session("b")));
    // A write already scheduled runs before the answer.
    desk.save_job().run(&path).expect("write");
    let answered = desk.answer(request, Ok(()));
    if answered.touches_drafts() {
        desk.save_job().run(&path).expect("write after the answer");
    }
    assert_eq!(
        text_on_disk(&path, "a"),
        None,
        "a message the engine took comes back as a draft after a restart"
    );
}

#[test]
fn a_message_on_its_way_at_exit_goes_again_under_its_id() {
    let dir = tempfile::tempdir().expect("temp");
    let path = store::path_in(dir.path());
    let mut desk = desk_with("a", "ушло перед выходом");
    let (_, request) = desk.submit(Phase::Idle, Press::Enter);
    let first = message(&request);
    // The write after the press; the window closes before the answer.
    desk.save_job().run(&path).expect("write");
    drop(desk);

    let mut after = Desk::new();
    let _ = after.switch(Some(session("a")));
    let _ = after.preload(store::read(&path));
    let (_, request) = after.submit(Phase::Idle, Press::Enter);
    let again = message(&request);
    assert_eq!(
        again.client_id, first.client_id,
        "after a restart the same message went under a new id and can be queued twice"
    );
    assert!(again.repeat);
}

#[test]
fn closing_before_the_pause_still_writes_the_last_edit() {
    let dir = tempfile::tempdir().expect("temp");
    let path = store::path_in(dir.path());
    let mut due = SaveDue::default();
    let mut desk = desk_with("a", "первое");
    due.changed();
    if due.fire() {
        desk.save_job().run(&path).expect("write");
    }
    desk.composer_mut().buffer_mut().insert(" и второе");
    desk.edited(false);
    due.changed();
    // The window closes before the pause ends.
    if due.closing() {
        desk.save_job().run(&path).expect("write on close");
    }
    assert_eq!(text_on_disk(&path, "a").as_deref(), Some("первое и второе"));
}

#[test]
fn an_attachment_added_while_sending_stays_for_the_next_message() {
    for switch_away in [false, true] {
        let mut desk = desk_with("a", "текст");
        let (_, request) = desk.submit(Phase::Idle, Press::Enter);
        assert!(message(&request).attachments.is_empty());
        let request = request.expect("sent").request;
        let late = desk
            .attach("later.png".to_owned(), AttachmentKind::Image)
            .expect("added");
        if switch_away {
            let _ = desk.switch(Some(session("b")));
        }
        desk.answer(request, Ok(()));
        if switch_away {
            let _ = desk.switch(Some(session("a")));
        }
        let left: Vec<_> = desk
            .composer()
            .attachments()
            .items()
            .iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(
            left,
            [late],
            "the answer took a file the message never carried (switched away: {switch_away})"
        );
        assert!(desk.composer().buffer().text().is_empty());
    }
}

#[test]
fn a_refused_upload_reaches_its_chip_after_a_switch() {
    let mut desk = desk_with("a", "с файлом");
    let id = desk
        .attach("big.bin".to_owned(), AttachmentKind::File)
        .expect("added");
    let mut uploads = Uploads::new(1000);
    let request = uploads.begin(session("a"), id, 0).expect("begun");
    let _ = desk.switch(Some(session("b")));
    uploads.finish(request, Err(ActionError::TooLarge), &mut desk);
    let _ = desk.switch(Some(session("a")));
    assert_eq!(
        status(&desk, id),
        AttachmentStatus::Refused(Refusal::TooLarge),
        "the refusal never reached the session it belongs to"
    );
}

#[test]
fn a_draft_too_large_for_the_file_says_so() {
    let dir = tempfile::tempdir().expect("temp");
    let path = store::path_in(dir.path());
    let mut desk = desk_with("big", &"ж".repeat(store::MAX_DRAFT_TEXT));
    let saved = desk.save_job().run(&path).expect("write");
    desk.saved(&saved);
    assert!(
        text_on_disk(&path, "big").is_some() || desk.notice() == Some(Notice::DraftNotSaved),
        "a draft was left out of the file and nobody was told"
    );

    // Drafts each within the text limit that do not fit the file together.
    let dir = tempfile::tempdir().expect("temp");
    let path = store::path_in(dir.path());
    let mut desk = Desk::new();
    let names: Vec<String> = (0..10).map(|n| format!("s{n}")).collect();
    for name in &names {
        let _ = desk.switch(Some(session(name)));
        desk.composer_mut()
            .buffer_mut()
            .insert(&"\"".repeat(store::MAX_DRAFT_TEXT));
        desk.edited(false);
    }
    let saved = desk.save_job().run(&path).expect("write");
    desk.saved(&saved);
    assert!(
        text_on_disk(&path, names.last().map_or("", String::as_str)).is_some(),
        "the draft open now was left out"
    );
    for name in &names {
        let _ = desk.switch(Some(session(name)));
        assert!(
            text_on_disk(&path, name).is_some() || desk.notice() == Some(Notice::DraftNotSaved),
            "{name} was left out of the file and nobody was told"
        );
    }
}

#[test]
fn files_beyond_the_attachment_limit_say_so() {
    let mut desk = desk_with("a", "много файлов");
    for n in 0..MAX_ATTACHMENTS - 1 {
        desk.attach(format!("{n}.txt"), AttachmentKind::File)
            .expect("room");
    }
    assert!(
        desk.attach("last.txt".to_owned(), AttachmentKind::File)
            .is_some()
    );
    assert!(
        desk.attach("extra.txt".to_owned(), AttachmentKind::File)
            .is_none()
    );
    assert_eq!(
        desk.notice(),
        Some(Notice::AttachmentsOmitted),
        "a file was left out of the message without a word"
    );
}

#[test]
fn uploads_on_their_way_hold_bounded_bytes() {
    let mut desk = desk_with("a", "вставки");
    let mut uploads = Uploads::new(1000);
    let piece = 8 * 1024 * 1024;
    let mut begun = Vec::new();
    let mut busy = 0;
    for n in 0..MAX_ATTACHMENTS {
        let id = desk
            .attach(format!("pasted-{n}.txt"), AttachmentKind::File)
            .expect("room");
        match uploads.begin(session("a"), id, piece) {
            Ok(request) => begun.push((request, id)),
            Err(Refusal::Busy) => busy += 1,
            Err(other) => panic!("{other:?}"),
        }
        assert!(
            uploads.held() <= MAX_HELD_BYTES,
            "uploads on their way hold {} bytes",
            uploads.held()
        );
    }
    assert!(busy > 0);
    // Taking a chip off does not free its bytes: the bridge still holds them
    // until the engine answers.
    let (request, id) = begun[0];
    desk.composer_mut()
        .attachments_mut()
        .remove(id)
        .expect("removed");
    let held = uploads.held();
    assert_eq!(
        uploads.finish(request, Ok("e1".to_owned()), &mut desk),
        Finished::Orphan {
            session: session("a"),
            engine_id: "e1".to_owned()
        }
    );
    assert_eq!(uploads.held(), held - piece);
}

#[test]
fn putting_back_a_draft_with_many_chips_gives_the_input_bounded_work() {
    let mut text = "а".repeat(256 * 1024);
    let mut chips = Vec::new();
    for n in 0..400 {
        text.push(' ');
        let start = text.len();
        text.push_str(&format!("@f{n}.rs"));
        chips.push(Chip {
            range: start..text.len(),
            kind: ChipKind::Path(format!("f{n}.rs")),
        });
    }
    let draft = Draft {
        text,
        chips,
        ..Draft::default()
    };
    let tokens = draft.token_chips();
    assert!(!tokens.is_empty(), "no chip came back as a chip");
    let scanned: usize = tokens
        .iter()
        .map(|chip| chip.range.start + chip.range.end)
        .sum();
    assert!(
        scanned <= draft::TOKEN_SCAN_BYTES,
        "placing the chips reads {scanned} bytes of text on the window's thread"
    );
}

/// The fields of two panes of one window over a drafts file holding
/// `text` (with one uploaded attachment) for session `a`, both read back.
fn two_panes_over(path: &std::path::Path, text: &str) -> (Desk, Desk) {
    let mut before = desk_with("a", text);
    let id = before
        .attach("note.txt".to_owned(), AttachmentKind::File)
        .expect("added");
    assert!(before.attachment_done(&session("a"), id, Ok("e1".to_owned())));
    before.save_job().run(path).expect("draft written");
    drop(before);
    let mut one = Desk::new();
    let mut two = Desk::beside(&one);
    let _ = one.preload(store::read(path));
    let _ = two.preload(store::read(path));
    (one, two)
}

#[test]
fn a_draft_sent_in_one_pane_does_not_come_back_in_another() {
    let dir = tempfile::tempdir().expect("temp");
    let path = store::path_in(dir.path());
    let (mut one, mut two) = two_panes_over(&path, "уже отправлено");
    let _ = one.switch(Some(session("a")));
    let (_, request) = one.submit(Phase::Idle, Press::Enter);
    assert_eq!(message(&request).attachments, ["e1"]);
    // A pane opened later reads the file before the write after the answer.
    let stale = store::read(&path);
    let request = request.expect("sent").request;
    assert_eq!(
        one.answer(request, Ok(())),
        Answered::Open { cleared: true }
    );
    one.save_job().run(&path).expect("write after the answer");
    let _ = one.switch(Some(session("b")));

    let draft = two.switch(Some(session("a"))).expect("opened");
    assert_eq!(
        (draft.text.as_str(), draft.attachments.len()),
        ("", 0),
        "the other pane put back a message already sent: Enter sends it again"
    );
    assert!(two.composer().buffer().text().is_empty());

    let mut late = Desk::beside(&one);
    let _ = late.preload(stale);
    let draft = late.switch(Some(session("a"))).expect("opened");
    assert_eq!(
        draft.text, "",
        "a pane opened later put back a message already sent"
    );
}

#[test]
fn an_edit_in_one_pane_reaches_another() {
    let dir = tempfile::tempdir().expect("temp");
    let path = store::path_in(dir.path());
    let (mut one, mut two) = two_panes_over(&path, "старая редакция");
    let _ = one.switch(Some(session("a")));
    one.composer_mut().buffer_mut().clear();
    one.composer_mut().buffer_mut().insert("новая редакция");
    one.composer_mut().attachments_mut().clear();
    one.edited(false);
    let _ = one.switch(Some(session("b")));

    let draft = two.switch(Some(session("a"))).expect("opened");
    assert_eq!(
        draft.text, "новая редакция",
        "the other pane put back an older text of the draft"
    );
    assert!(
        draft.attachments.is_empty(),
        "an attachment taken off came back"
    );
    assert_eq!(two.composer().buffer().text(), "новая редакция");
}

#[test]
fn an_answer_for_a_draft_open_in_another_pane_empties_it_there() {
    let mut one = desk_with("a", "в пути");
    let mut two = Desk::beside(&one);
    let (_, request) = one.submit(Phase::Idle, Press::Enter);
    let request = request.expect("sent").request;
    let _ = one.switch(Some(session("b")));
    let _ = two.switch(Some(session("a")));
    assert!(
        matches!(
            two.submit(Phase::Idle, Press::Enter).0,
            Decision::Hold(Hold::Sending)
        ),
        "the same message went again from the other pane while on its way"
    );
    assert!(one.answer(request, Ok(())).touches_drafts());
    assert_eq!(
        two.settle().map(|settled| settled.cleared),
        Some(true),
        "the pane holding the draft never learned the message went"
    );
    assert!(two.composer().buffer().text().is_empty());
    assert!(!two.is_sending_from(&session("a")));
}

#[test]
fn an_upload_for_a_draft_open_in_another_pane_lands_there() {
    let mut one = desk_with("a", "с файлом");
    let mut two = Desk::beside(&one);
    let id = one
        .attach("late.txt".to_owned(), AttachmentKind::File)
        .expect("added");
    let _ = one.switch(Some(session("b")));
    let _ = two.switch(Some(session("a")));
    assert!(one.attachment_done(&session("a"), id, Ok("e9".to_owned())));
    let _ = two.settle();
    assert_eq!(
        status(&two, id),
        AttachmentStatus::Ready {
            engine_id: "e9".to_owned()
        },
        "the upload's answer never reached the pane holding the draft"
    );
}

#[test]
fn an_upload_answer_for_another_request_changes_nothing() {
    let mut desk = desk_with("a", "x");
    let mut uploads = Uploads::new(1000);
    assert_eq!(
        uploads.finish(RequestId(5), Ok("e".to_owned()), &mut desk),
        Finished::NotMine
    );
}

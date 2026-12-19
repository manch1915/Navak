use navak_ipc::ReplyStep;

use super::*;

fn session() -> SessionId {
    SessionId("s1".to_owned())
}

fn reply(stage: &str, digest: &str, checked: bool) -> ReplyView {
    let step = |id: &str, done: bool| ReplyStep {
        id: id.to_owned(),
        required: true,
        done,
    };
    ReplyView {
        id: "r1".to_owned(),
        session_id: session(),
        stage: stage.to_owned(),
        problem: None,
        revision: 1,
        digest: digest.to_owned(),
        channel: "gmail".to_owned(),
        recipient: "anna@example.com".to_owned(),
        thread: None,
        language: "en".to_owned(),
        text: "Hello".to_owned(),
        translation_ru: Some("Привет".to_owned()),
        facts: vec![ReplyFact {
            claim: "5 years".to_owned(),
            source: "profile.md".to_owned(),
        }],
        proofread_notes: Some("ok".to_owned()),
        steps: vec![
            step("facts_listed", true),
            step("proofread", true),
            step("translated", true),
            step("owner_checked_facts", checked),
            step("approved", stage != "draft"),
        ],
        outbox_id: (stage == "approved").then(|| "o9".to_owned()),
        sent_id: None,
        created_at: 1,
        updated_at: if checked { 3 } else { 2 },
    }
}

#[test]
fn a_reply_goes_through_the_owners_steps_and_ends_in_the_outbox() {
    let mut replies = Replies::new();
    let list = replies.open(Some(session()));
    assert!(Replies::owns(list.request));
    assert_eq!(list.op, PanelOp::RepliesList(Some(session())));
    replies.on_answer(
        list.request,
        Ok(PanelReply::Replies(vec![reply("draft", "d1", false)])),
    );
    assert_eq!(replies.selected().map(|r| r.id.as_str()), Some("r1"));
    assert!(replies.can(OwnerStep::CheckFacts));

    let check = replies.check_facts().expect("the facts can be checked");
    assert!(replies.approve().is_none(), "one step at a time");
    replies.on_answer(
        check.request,
        Ok(PanelReply::Reply(Box::new(reply("draft", "d1", true)))),
    );
    assert!(!replies.can(OwnerStep::CheckFacts), "checked once");

    // The approval names the digest of the text shown; a changed text is
    // read again instead of approved.
    let approve = replies.approve().expect("a draft can be approved");
    let PanelOp::RepliesAdvance { action, .. } = &approve.op else {
        panic!("{:?}", approve.op);
    };
    assert_eq!(
        **action,
        ReplyAction::Approve {
            digest: "d1".to_owned()
        }
    );
    let again = replies
        .on_answer(
            approve.request,
            Ok(PanelReply::TailRefused {
                refusal: TailRefusal::Conflict,
                message: String::new(),
            }),
        )
        .expect("the reply is read again");
    assert_eq!(again.op, PanelOp::RepliesGet("r1".to_owned()));
    assert_eq!(replies.problem(), Some(&Problem::Changed));

    // `reply.changed` brings the approval and its outbox entry; nothing
    // here sends.
    replies.on_changed(ReplyView {
        updated_at: 9,
        ..reply("approved", "d1", true)
    });
    let shown = replies.selected().expect("still highlighted");
    assert_eq!(shown.outbox_id.as_deref(), Some("o9"));
    assert!(!replies.can(OwnerStep::Approve));

    // A new reply needs a source for every fact.
    assert!(replies.start_new());
    let fields = DraftFields {
        channel: "gmail".to_owned(),
        recipient: "bob@example.com".to_owned(),
        language: "en".to_owned(),
        text: "Hi".to_owned(),
        translation: "Привет".to_owned(),
        facts: "10 projects\nRust | cv.md".to_owned(),
        notes: "checked".to_owned(),
    };
    assert!(replies.submit(&fields).is_none());
    assert_eq!(replies.problem(), Some(&Problem::FactWithoutSource(1)));
    let fixed = DraftFields {
        facts: "10 projects | cv.md".to_owned(),
        ..fields
    };
    let start = replies.submit(&fixed).expect("a complete draft starts");
    assert_eq!(start.op.method(), "replies.start");
}

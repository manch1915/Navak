//! The rules of the reply pipeline, one test per rule.

// The fixture helpers below are not `#[test]` functions, so the in-tests allowance does not reach them.
#![allow(clippy::unwrap_used)]

use navak_pipeline::channel::fake::FakeChannel;
use navak_pipeline::tool::{self, parse_input};
use navak_pipeline::{
    Actor, ChannelError, Delivery, DeliveryProblem, Draft, Fact, InputError, MemoryLedger, Missing,
    PipelineTemplate, Proofread, ReplyRun, RunError, SendOutcome, Sensitive, Stage, StepId,
    UnknownReason,
};
use serde_json::json;

const T0: u64 = 1_765_000_000;
const DAY: u64 = 86_400;
const TEXT: &str = "Hello Anna, I can start on Monday; the fixed price is 900 EUR.";
const TRANSLATION: &str = "Здравствуйте, Анна, могу начать в понедельник; фикс 900 евро.";
const RECIPIENT: &str = "anna@example.com";

fn template() -> PipelineTemplate {
    PipelineTemplate::builtin_reply().unwrap()
}

fn draft() -> Draft {
    Draft {
        channel: "gmail".into(),
        recipient: Sensitive::new(RECIPIENT),
        thread: Some("thread-1".into()),
        language: "en".into(),
        text: Sensitive::new(TEXT),
        translation_ru: Some(Sensitive::new(TRANSLATION)),
        facts: vec![Fact {
            claim: Sensitive::new("fixed price 900 EUR"),
            source: "notes/rates.md".into(),
        }],
        proofread: Some(Proofread {
            notes: Sensitive::new("checked the price against notes"),
        }),
    }
}

fn proposed() -> ReplyRun {
    ReplyRun::propose(&template(), draft(), T0).unwrap()
}

/// A reply that went through every step up to approval.
fn approved() -> ReplyRun {
    let mut run = proposed();
    run.owner_check_facts(Actor::Owner, T0 + 1).unwrap();
    let shown = run.digest();
    run.approve(Actor::Owner, shown, T0 + 2).unwrap();
    run
}

#[test]
fn a_saved_approved_run_should_restore_and_still_send_once() {
    let run = approved();
    let json = serde_json::to_string(&run.to_saved()).unwrap();
    let mut back = ReplyRun::restore(&template(), serde_json::from_str(&json).unwrap());
    assert_eq!(back.stage(), Stage::Approved);
    assert_eq!(back.digest(), run.digest());
    let mut ledger = MemoryLedger::new();
    back.begin_send(&mut ledger, T0 + 10).unwrap();
    back.mark_sent(Some("m-1".into()), T0 + 11).unwrap();
    let mut again = ReplyRun::restore(&template(), back.to_saved());
    assert!(again.mark_sent(Some("m-2".into()), T0 + 12).is_err());
}

/// A reply that was sent with the given id.
fn sent(ledger: &mut MemoryLedger, id: Option<&str>) -> ReplyRun {
    let mut run = approved();
    run.begin_send(ledger, T0 + 10).unwrap();
    run.mark_sent(id.map(str::to_owned), T0 + 11).unwrap();
    run
}

// --- approval and sending ---

#[test]
fn sending_without_approval_is_impossible() {
    let mut ledger = MemoryLedger::new();
    let mut run = proposed();
    run.owner_check_facts(Actor::Owner, T0).unwrap();
    assert_eq!(run.begin_send(&mut ledger, T0), Err(RunError::NotApproved));
    assert_eq!(run.stage(), Stage::Draft);
    assert!(ledger.is_empty(), "a refused send must not reserve the key");
    // Marking it sent without the send having started is refused too.
    assert!(matches!(
        run.mark_sent(Some("id".into()), T0),
        Err(RunError::WrongStage { .. })
    ));
    assert!(!run.is_done(StepId::Sent));
}

#[test]
fn edit_after_approval_requires_a_new_one() {
    let mut ledger = MemoryLedger::new();
    let mut run = approved();
    let old = run.digest();
    run.edit(
        Sensitive::new("Hello Anna, I can start on Tuesday."),
        Some(Sensitive::new(
            "Здравствуйте, Анна, могу начать во вторник.",
        )),
        T0 + 3,
    )
    .unwrap();
    assert_eq!(run.stage(), Stage::Draft);
    assert_eq!(run.revision(), 2);
    assert_eq!(
        run.begin_send(&mut ledger, T0 + 4),
        Err(RunError::NotApproved)
    );

    // The old approval cannot be replayed onto the new text.
    run.mark_proofread(Sensitive::new("re-read"), T0 + 5)
        .unwrap();
    run.owner_check_facts(Actor::Owner, T0 + 5).unwrap();
    assert!(matches!(
        run.approve(Actor::Owner, old, T0 + 6),
        Err(RunError::StaleText { .. })
    ));
    let shown = run.digest();
    run.approve(Actor::Owner, shown, T0 + 7).unwrap();
    let ticket = run.begin_send(&mut ledger, T0 + 8).unwrap();
    assert_eq!(ticket.revision, 2);
    assert_eq!(ticket.digest, shown);
}

#[test]
fn edit_drops_the_owner_fact_check_and_proofreading() {
    let mut run = approved();
    run.edit(
        Sensitive::new("New text"),
        Some(Sensitive::new("Новый текст")),
        T0 + 3,
    )
    .unwrap();
    assert!(!run.is_done(StepId::OwnerCheckedFacts));
    assert!(!run.is_done(StepId::Proofread));
    assert_eq!(
        run.approve(Actor::Owner, run.digest(), T0 + 4),
        Err(RunError::StepsMissing(vec![
            StepId::Proofread,
            StepId::OwnerCheckedFacts
        ]))
    );
}

#[test]
fn edit_is_impossible_once_sending_started() {
    let mut ledger = MemoryLedger::new();
    let mut run = approved();
    run.begin_send(&mut ledger, T0 + 10).unwrap();
    assert!(matches!(
        run.edit(Sensitive::new("x"), Some(Sensitive::new("x")), T0 + 11),
        Err(RunError::WrongStage {
            stage: Stage::Sending,
            ..
        })
    ));
}

#[test]
fn only_the_owner_checks_facts_and_approves() {
    let mut run = proposed();
    assert_eq!(
        run.owner_check_facts(Actor::Agent, T0),
        Err(RunError::NotOwner(StepId::OwnerCheckedFacts))
    );
    run.owner_check_facts(Actor::Owner, T0).unwrap();
    let shown = run.digest();
    for actor in [Actor::Agent, Actor::Engine] {
        assert_eq!(
            run.approve(actor, shown, T0),
            Err(RunError::NotOwner(StepId::Approved))
        );
    }
    assert_eq!(run.stage(), Stage::Draft);
}

#[test]
fn approval_waits_for_the_owner_fact_check() {
    let mut run = proposed();
    assert_eq!(
        run.approve(Actor::Owner, run.digest(), T0),
        Err(RunError::StepsMissing(vec![StepId::OwnerCheckedFacts]))
    );
}

#[test]
fn turned_off_step_is_not_waited_for() {
    let text = PipelineTemplate::builtin_reply_text().replacen(
        "id = \"owner_checked_facts\"\nactor = \"owner\"\nrequired = true",
        "id = \"owner_checked_facts\"\nactor = \"owner\"\nrequired = false",
        1,
    );
    let template = PipelineTemplate::parse(&text).unwrap();
    let mut run = ReplyRun::propose(&template, draft(), T0).unwrap();
    run.approve(Actor::Owner, run.digest(), T0).unwrap();
    assert_eq!(run.stage(), Stage::Approved);
}

#[test]
fn approval_covers_the_recipient_and_thread() {
    let mut other = draft();
    other.recipient = Sensitive::new("bob@example.com");
    let mut run_b = ReplyRun::propose(&template(), other, T0).unwrap();
    run_b.owner_check_facts(Actor::Owner, T0).unwrap();
    // The digest of the same text to Anna does not approve it for Bob.
    let anna = proposed().digest();
    assert!(matches!(
        run_b.approve(Actor::Owner, anna, T0),
        Err(RunError::StaleText { .. })
    ));
}

// --- sent once ---

#[test]
fn second_send_of_the_same_reply_is_refused() {
    let mut ledger = MemoryLedger::new();
    let mut run = sent(&mut ledger, Some("<m1@example.com>"));
    assert!(matches!(
        run.begin_send(&mut ledger, T0 + 20),
        Err(RunError::WrongStage {
            stage: Stage::Sent,
            ..
        })
    ));
    assert!(matches!(
        run.mark_sent(Some("<m2@example.com>".into()), T0 + 21),
        Err(RunError::WrongStage { .. })
    ));
    assert_eq!(run.sent_id(), Some("<m1@example.com>"));
}

#[test]
fn repeat_within_a_day_is_refused() {
    let mut ledger = MemoryLedger::new();
    let _first = sent(&mut ledger, Some("<m1@example.com>"));

    // A new reply from the agent with the same text to the same recipient, even in
    // another thread and with different case and spacing in the address.
    let mut again = draft();
    again.thread = Some("thread-2".into());
    again.recipient = Sensitive::new(" Anna@Example.com ");
    let mut second = ReplyRun::propose(&template(), again, T0 + 100).unwrap();
    second.owner_check_facts(Actor::Owner, T0 + 100).unwrap();
    second
        .approve(Actor::Owner, second.digest(), T0 + 100)
        .unwrap();
    assert_eq!(
        second.begin_send(&mut ledger, T0 + DAY - 1),
        Err(RunError::Duplicate {
            first_at: T0 + 10,
            until: T0 + 10 + DAY,
        })
    );
    assert_eq!(second.stage(), Stage::Approved);

    // After the window the same text may go again.
    assert!(second.begin_send(&mut ledger, T0 + 10 + DAY).is_ok());
}

#[test]
fn other_text_to_the_same_recipient_is_not_a_repeat() {
    let mut ledger = MemoryLedger::new();
    let _first = sent(&mut ledger, Some("<m1@example.com>"));
    let mut other = draft();
    other.text = Sensitive::new("A different reply.");
    let mut run = ReplyRun::propose(&template(), other, T0 + 100).unwrap();
    run.owner_check_facts(Actor::Owner, T0 + 100).unwrap();
    run.approve(Actor::Owner, run.digest(), T0 + 100).unwrap();
    assert!(run.begin_send(&mut ledger, T0 + 101).is_ok());
}

#[test]
fn send_that_surely_failed_frees_the_key_and_unknown_keeps_it() {
    let mut ledger = MemoryLedger::new();
    let mut run = approved();
    run.begin_send(&mut ledger, T0 + 10).unwrap();
    run.mark_send_failed(SendOutcome::NotSent, &mut ledger, T0 + 11)
        .unwrap();
    assert_eq!(run.stage(), Stage::Approved);
    assert!(ledger.is_empty());

    run.begin_send(&mut ledger, T0 + 12).unwrap();
    run.mark_send_failed(SendOutcome::Unknown, &mut ledger, T0 + 13)
        .unwrap();
    assert_eq!(run.stage(), Stage::OutcomeUnknown);
    assert_eq!(ledger.len(), 1);
    // No automatic resend after an unknown outcome.
    assert!(run.begin_send(&mut ledger, T0 + 14).is_err());
}

#[test]
fn one_copy_with_our_id_is_sent_once() {
    let mut ledger = MemoryLedger::new();
    let mut run = sent(&mut ledger, Some("<m1@example.com>"));
    let mut channel = FakeChannel::new();
    channel.push(
        RECIPIENT,
        Some("thread-1"),
        Some("<m1@example.com>"),
        TEXT,
        T0 + 11,
    );
    // Another message in the thread does not count.
    channel.push(
        RECIPIENT,
        Some("thread-1"),
        Some("<m0@example.com>"),
        "Earlier mail",
        T0 - 50,
    );
    assert_eq!(run.verify(&channel, T0 + 60), Ok(Delivery::Verified));
    assert_eq!(run.stage(), Stage::Verified);
    assert!(run.sent_once());
}

#[test]
fn two_copies_found_are_a_delivery_error_not_a_success() {
    let mut ledger = MemoryLedger::new();
    let mut run = sent(&mut ledger, Some("<m1@example.com>"));
    let mut channel = FakeChannel::new();
    channel.push(
        RECIPIENT,
        Some("thread-1"),
        Some("<m1@example.com>"),
        TEXT,
        T0 + 11,
    );
    channel.push(
        RECIPIENT,
        Some("thread-1"),
        Some("<m9@example.com>"),
        TEXT,
        T0 + 12,
    );
    assert_eq!(
        run.verify(&channel, T0 + 60),
        Ok(Delivery::Failed(DeliveryProblem::PossibleDuplicate {
            copies: 2
        }))
    );
    assert!(!run.sent_once());
    assert_eq!(
        run.stage(),
        Stage::DeliveryFailed(DeliveryProblem::PossibleDuplicate { copies: 2 })
    );
    // A failed check is final: it is not re-run into a success.
    assert!(run.verify(&channel, T0 + 70).is_err());
}

#[test]
fn nothing_found_is_a_delivery_error() {
    let mut ledger = MemoryLedger::new();
    let mut run = sent(&mut ledger, Some("<m1@example.com>"));
    let channel = FakeChannel::new();
    assert_eq!(
        run.verify(&channel, T0 + 60),
        Ok(Delivery::Failed(DeliveryProblem::NotFound))
    );
    assert!(!run.sent_once());
}

#[test]
fn one_copy_with_another_id_is_a_delivery_error() {
    let mut ledger = MemoryLedger::new();
    let mut run = sent(&mut ledger, Some("<m1@example.com>"));
    let mut channel = FakeChannel::new();
    channel.push(
        RECIPIENT,
        Some("thread-1"),
        Some("<other@example.com>"),
        TEXT,
        T0 + 11,
    );
    assert_eq!(
        run.verify(&channel, T0 + 60),
        Ok(Delivery::Failed(DeliveryProblem::IdMismatch))
    );
}

#[test]
fn without_a_sent_id_one_copy_is_not_enough() {
    let mut ledger = MemoryLedger::new();
    let mut run = sent(&mut ledger, None);
    let mut channel = FakeChannel::new();
    channel.push(
        RECIPIENT,
        Some("thread-1"),
        Some("<m1@example.com>"),
        TEXT,
        T0 + 11,
    );
    assert_eq!(
        run.verify(&channel, T0 + 60),
        Ok(Delivery::Unknown(UnknownReason::NoSentId))
    );
    assert!(!run.sent_once());
}

#[test]
fn channel_down_leaves_the_check_open_and_never_resends() {
    let mut ledger = MemoryLedger::new();
    let mut run = sent(&mut ledger, Some("<m1@example.com>"));
    let mut channel = FakeChannel::new();
    channel.failure = Some(ChannelError::Unavailable);
    assert_eq!(
        run.verify(&channel, T0 + 60),
        Ok(Delivery::Unknown(UnknownReason::ChannelUnavailable))
    );
    assert!(run.begin_send(&mut ledger, T0 + 61).is_err());

    // The check may run again once the channel answers.
    channel.failure = None;
    channel.push(
        RECIPIENT,
        Some("thread-1"),
        Some("<m1@example.com>"),
        TEXT,
        T0 + 11,
    );
    assert_eq!(run.verify(&channel, T0 + 120), Ok(Delivery::Verified));
    assert_eq!(channel.lookups(), 2);
    assert!(run.sent_once());
}

#[test]
fn check_before_the_send_is_refused() {
    let mut run = approved();
    let channel = FakeChannel::new();
    assert!(matches!(
        run.verify(&channel, T0),
        Err(RunError::WrongStage { .. })
    ));
    assert_eq!(channel.lookups(), 0);
}

// --- what the agent must give ---

#[test]
fn incomplete_draft_lists_what_to_add() {
    let mut bad = draft();
    bad.translation_ru = None;
    bad.proofread = None;
    bad.facts.push(Fact {
        claim: Sensitive::new("five years of Rust"),
        source: " ".into(),
    });
    assert_eq!(
        ReplyRun::propose(&template(), bad, T0).unwrap_err(),
        RunError::Incomplete(vec![
            Missing::FactSource(1),
            Missing::Proofread,
            Missing::Translation
        ])
    );
    let mut empty = draft();
    empty.facts.clear();
    assert_eq!(
        ReplyRun::propose(&template(), empty, T0).unwrap_err(),
        RunError::Incomplete(vec![Missing::Facts])
    );
}

#[test]
fn russian_text_needs_no_translation() {
    let mut ru = draft();
    ru.language = "RU".into();
    ru.text = Sensitive::new(TRANSLATION);
    ru.translation_ru = None;
    let run = ReplyRun::propose(&template(), ru, T0).unwrap();
    assert!(run.is_done(StepId::Translated));
}

#[test]
fn edit_without_translation_is_refused() {
    let mut run = approved();
    assert_eq!(
        run.edit(Sensitive::new("New English text"), None, T0 + 3),
        Err(RunError::Incomplete(vec![Missing::Translation]))
    );
    assert_eq!(
        run.stage(),
        Stage::Approved,
        "a refused edit changes nothing"
    );
    assert_eq!(run.revision(), 1);
}

// --- content stays out of Debug and the journal ---

#[test]
fn content_never_reaches_debug_or_the_journal() {
    let mut ledger = MemoryLedger::new();
    let mut run = sent(&mut ledger, Some("<m1@example.com>"));
    let mut channel = FakeChannel::new();
    channel.push(
        RECIPIENT,
        Some("thread-1"),
        Some("<m1@example.com>"),
        TEXT,
        T0 + 11,
    );
    run.verify(&channel, T0 + 60).unwrap();

    let debug = format!("{run:?}");
    let journal: String = run
        .journal()
        .iter()
        .map(|e| format!("{e}\n{e:?}\n"))
        .collect();
    for secret in [
        "Anna",
        "anna@example.com",
        "900",
        "Здравствуйте",
        "checked the price",
    ] {
        assert!(!debug.contains(secret), "Debug leaks {secret:?}: {debug}");
        assert!(
            !journal.contains(secret),
            "journal leaks {secret:?}: {journal}"
        );
    }
    assert_eq!(run.journal().len(), 6);

    let input_err = ReplyRun::propose(
        &template(),
        Draft {
            translation_ru: None,
            ..draft()
        },
        T0,
    )
    .unwrap_err();
    assert!(!format!("{input_err} {input_err:?}").contains("Anna"));
}

// --- the built-in tool ---

#[test]
fn tool_description_carries_the_agent_steps() {
    let template = template();
    let tool = tool::propose_reply(&template);
    assert_eq!((tool.server, tool.name), ("navak", "propose_reply"));
    for step in [StepId::FactsListed, StepId::Proofread, StepId::Translated] {
        assert!(
            tool.description.contains(template.prompt(step).unwrap()),
            "description lacks {step}"
        );
    }
    let schema = &tool.input_schema;
    assert_eq!(schema["additionalProperties"], json!(false));
    let required: Vec<&str> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        required,
        [
            "channel",
            "recipient",
            "language",
            "text",
            "facts",
            "proofread"
        ]
    );
    assert_eq!(
        schema["properties"]["facts"]["items"]["required"],
        json!(["claim", "source"])
    );
}

#[test]
fn full_tool_call_becomes_a_reply_and_a_partial_one_does_not() {
    let full = json!({
        "channel": "gmail",
        "recipient": RECIPIENT,
        "thread": "thread-1",
        "language": "en",
        "text": TEXT,
        "translation_ru": TRANSLATION,
        "facts": [{ "claim": "fixed price 900 EUR", "source": "notes/rates.md" }],
        "proofread": { "done": true, "notes": "ok" }
    });
    let run = ReplyRun::propose(&template(), parse_input(full.clone()).unwrap(), T0).unwrap();
    assert_eq!(run.digest(), proposed().digest());
    assert_eq!(run.facts().len(), 1);
    assert_eq!(
        run.translation_ru().map(Sensitive::expose),
        Some(TRANSLATION)
    );

    // `done: false` is not proofread; an empty translation is no translation.
    let mut partial = full;
    partial["proofread"]["done"] = json!(false);
    partial["translation_ru"] = json!("  ");
    let draft = parse_input(partial).unwrap();
    assert_eq!(
        ReplyRun::propose(&template(), draft, T0).map(|_| ()),
        Err(RunError::Incomplete(vec![
            Missing::Proofread,
            Missing::Translation
        ]))
    );

    assert!(matches!(
        parse_input(json!({ "channel": "gmail", "text": TEXT })),
        Err(InputError::Malformed(_))
    ));
}

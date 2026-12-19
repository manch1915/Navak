//! Stand-ins of protocol 1.38 and 1.40 for the window's pictures: two client
//! replies (one a draft with its facts checked, one approved and waiting in
//! the outbox), a pull request of the current branch and the last
//! compatibility check. Nothing changes: a step on a reply answers the reply
//! as it is.

use navak_core::model::SessionId;
use navak_ipc::{CompatRun, CompatStatus, GhPr, ReplyFact, ReplyStep, ReplyView};

fn step(id: &str, done: bool) -> ReplyStep {
    ReplyStep {
        id: id.to_owned(),
        required: true,
        done,
    }
}

/// The replies of every session.
pub(crate) fn replies(session: &SessionId) -> Vec<ReplyView> {
    let draft = ReplyView {
        id: "reply-1".to_owned(),
        session_id: session.clone(),
        stage: "draft".to_owned(),
        problem: None,
        revision: 2,
        digest: "d1".to_owned(),
        channel: "gmail".to_owned(),
        recipient: "lee@client.example".to_owned(),
        thread: Some("thread-7".to_owned()),
        language: "en".to_owned(),
        text: "Hi Lee, the export is ready: the CSV keeps the old column order and \
               adds the totals at the end. I can deliver the fix by Friday."
            .to_owned(),
        translation_ru: Some(
            "Привет, Ли! Экспорт готов: CSV сохраняет старый порядок колонок и добавляет \
             итоги в конце. Исправление могу сдать к пятнице."
                .to_owned(),
        ),
        facts: vec![
            ReplyFact {
                claim: "The CSV keeps the old column order".to_owned(),
                source: "src/export/csv.rs".to_owned(),
            },
            ReplyFact {
                claim: "Delivery by Friday".to_owned(),
                source: "docs/STATUS.md".to_owned(),
            },
        ],
        proofread_notes: Some("“totals” instead of “sums”; the date checked".to_owned()),
        steps: vec![
            step("facts_listed", true),
            step("proofread", true),
            step("translated", true),
            step("owner_checked_facts", false),
            step("approved", false),
            step("sent", false),
            step("verified", false),
        ],
        outbox_id: None,
        sent_id: None,
        created_at: 1_765_300_000_000,
        updated_at: 1_765_300_000_000,
    };
    let approved = ReplyView {
        id: "reply-0".to_owned(),
        stage: "approved".to_owned(),
        recipient: "@anna_pm".to_owned(),
        channel: "telegram".to_owned(),
        language: "ru".to_owned(),
        text: "Анна, макет готов, ссылка в задаче.".to_owned(),
        translation_ru: None,
        digest: "d0".to_owned(),
        steps: vec![
            step("facts_listed", true),
            step("proofread", true),
            step("translated", true),
            step("owner_checked_facts", true),
            step("approved", true),
            step("sent", false),
            step("verified", false),
        ],
        outbox_id: Some("ob-12".to_owned()),
        created_at: 1_765_200_000_000,
        updated_at: 1_765_200_000_000,
        ..draft.clone()
    };
    vec![draft, approved]
}

/// The pull request of the current branch.
pub(crate) fn pr() -> GhPr {
    GhPr {
        number: 42,
        title: "feat(export): keep the column order".to_owned(),
        state: "OPEN".to_owned(),
        url: "https://github.com/example/app/pull/42".to_owned(),
        head: "feat/export".to_owned(),
        base: "main".to_owned(),
        draft: false,
    }
}

/// The last compatibility check.
pub(crate) fn compat() -> CompatStatus {
    CompatStatus {
        configured: true,
        cli_version: Some("2.1.7".to_owned()),
        last: Some(CompatRun {
            cli_version: "2.1.7".to_owned(),
            passed: true,
            exit_code: Some(0),
            started_at: 1_765_300_000_000,
            took_ms: 48_000,
            output_tail: String::new(),
        }),
        running: false,
    }
}

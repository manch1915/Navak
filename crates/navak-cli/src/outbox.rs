//! `navak outbox`: actions waiting for the owner's decision, for checking the engine's
//! `outbox.*` methods by hand.
//!
//! `approve` shows the entry whole first and approves only with `--yes` and the
//! revision it showed: what is approved is what was shown, and an entry edited since is
//! refused by the engine. Invisible and direction-changing characters are shown as
//! `<U+XXXX>`, so the text on screen is the text that goes out.

use std::fmt::Write as _;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::bail;
use navak_ipc::{
    Client, DecideOutbox, OutboxDecision, OutboxDetail, OutboxEntry, OutboxQuery, OutboxState,
    RetryOutbox,
};

use crate::args::OutboxAction;
use crate::commands::{print_json, resolve};
use crate::format::{short_id, table};

fn state(text: &str) -> anyhow::Result<OutboxState> {
    match OutboxState::parse(text) {
        OutboxState::Other => bail!(
            "unknown state {text:?}: pending, approved, sending, sent, failed, rejected or expired"
        ),
        state => Ok(state),
    }
}

/// An id for one decision of this command: the engine recognizes it if the same
/// decision arrives twice.
fn operation_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("cli-{}-{nanos}", std::process::id())
}

/// `navak outbox ...`.
pub(crate) async fn outbox(client: &Client, action: OutboxAction) -> anyhow::Result<ExitCode> {
    match action {
        OutboxAction::List {
            session,
            state: wanted,
            limit,
            before,
            json,
        } => {
            let session_id = match session {
                Some(id) => Some(resolve(client, &id).await?.id),
                None => None,
            };
            let page = client
                .outbox(OutboxQuery {
                    state: wanted.as_deref().map(state).transpose()?,
                    session_id,
                    before,
                    limit,
                })
                .await?;
            if json {
                print_json(&page)?;
            } else {
                print!("{}", list_text(&page.entries));
                if let Some(next) = page.next_before {
                    println!("more: --before {next}");
                }
            }
        }
        OutboxAction::Show { id, json } => {
            let detail = client.outbox_entry(id).await?;
            if json {
                print_json(&detail)?;
            } else {
                print!("{}", detail_text(&detail));
            }
        }
        OutboxAction::Approve {
            id,
            yes,
            revision,
            json,
        } => {
            if !yes {
                let detail = client.outbox_entry(id).await?;
                if json {
                    print_json(&detail)?;
                } else {
                    print!("{}", detail_text(&detail));
                    println!(
                        "Approve it with --yes --revision {}.",
                        detail.entry.revision
                    );
                }
                return Ok(ExitCode::SUCCESS);
            }
            let Some(revision) = revision else {
                bail!(
                    "pass --revision as `navak outbox approve {id}` showed it: only what was shown is approved"
                );
            };
            return decide(client, id, OutboxDecision::Approve, Some(revision), json).await;
        }
        OutboxAction::Reject { id, json } => {
            return decide(client, id, OutboxDecision::Reject, None, json).await;
        }
        OutboxAction::Retry {
            id,
            yes,
            may_have_left,
            revision,
            json,
        } => {
            if !yes {
                let detail = client.outbox_entry(id).await?;
                if json {
                    print_json(&detail)?;
                } else {
                    print!("{}", detail_text(&detail));
                    println!("{}", retry_hint(&detail.entry));
                }
                return Ok(ExitCode::SUCCESS);
            }
            let retried = client
                .outbox_retry(RetryOutbox {
                    id,
                    operation_id: operation_id(),
                    may_have_left_ok: may_have_left,
                    expected_revision: revision,
                })
                .await?;
            if json {
                print_json(&retried)?;
            } else {
                println!("{} is {}", retried.entry.id, retried.entry.state.as_str());
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn decide(
    client: &Client,
    id: String,
    decision: OutboxDecision,
    expected_revision: Option<u32>,
    json: bool,
) -> anyhow::Result<ExitCode> {
    let decided = client
        .outbox_decide(DecideOutbox {
            id,
            decision,
            operation_id: operation_id(),
            expected_revision,
        })
        .await?;
    if json {
        print_json(&decided)?;
    } else {
        println!("{} is {}", decided.entry.id, decided.entry.state.as_str());
    }
    Ok(ExitCode::SUCCESS)
}

/// How to retry the entry shown, or why it cannot be.
fn retry_hint(entry: &OutboxEntry) -> String {
    if entry.state != OutboxState::Failed {
        return format!(
            "Only a failed entry can be retried; this one is {}.",
            entry.state.as_str()
        );
    }
    // An entry without a failure is not known to be harmless; the engine asks the same.
    if entry.failure == Some(navak_ipc::OutboxFailure::TargetChanged) {
        return format!(
            "Nothing ran; the entry now shows another target. To send it there, retry it with --yes --revision {}.",
            entry.revision
        );
    }
    if entry
        .failure
        .is_none_or(navak_ipc::OutboxFailure::may_have_left)
    {
        "It may have gone out already: check by hand, then retry it with --yes --may-have-left."
            .to_owned()
    } else {
        "Nothing ran; retry it with --yes.".to_owned()
    }
}

/// `text` with every character that is invisible, or changes the direction of what
/// follows, shown as `<U+XXXX>`. Line breaks and tabs stay.
pub(crate) fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = (c.is_control() && c != '\n' && c != '\t')
            || matches!(
                c,
                '\u{061C}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            );
        if hidden {
            let _ = write!(out, "<U+{:04X}>", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// One line of the list: the first line of the text, cut.
fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    let shown: String = line.chars().take(60).collect();
    let cut = shown.len() < line.len() || text.lines().nth(1).is_some();
    let mut shown = visible(&shown);
    if cut {
        shown.push('…');
    }
    shown
}

/// The entries as a table, newest first.
pub(crate) fn list_text(entries: &[OutboxEntry]) -> String {
    if entries.is_empty() {
        return "the outbox is empty\n".to_owned();
    }
    let rows: Vec<[String; 6]> = entries
        .iter()
        .map(|e| {
            [
                e.id.clone(),
                short_id(&e.session_id).to_owned(),
                e.state.as_str().to_owned(),
                e.class.clone(),
                visible(&e.recipient),
                first_line(&e.text),
            ]
        })
        .collect();
    table(["ID", "SESSION", "STATE", "CLASS", "TO", "TEXT"], &rows)
}

/// The entry whole, with its log.
pub(crate) fn detail_text(detail: &OutboxDetail) -> String {
    let e = &detail.entry;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Entry {} ({}), session {}",
        e.id,
        e.state.as_str(),
        e.session_id
    );
    let _ = writeln!(out, "class:  {}", e.class);
    let _ = writeln!(out, "to:     {}", visible(&e.recipient));
    let _ = writeln!(
        out,
        "source: {}{}",
        e.source.as_str(),
        if e.edited {
            ", edited by the owner"
        } else {
            ""
        }
    );
    if let Some(cwd) = &e.cwd {
        let _ = writeln!(out, "folder: {}", visible(cwd));
    }
    if let Some(mcp) = &e.mcp {
        let _ = writeln!(
            out,
            "mcp:    {} / {} (the text is its arguments, secrets masked)",
            visible(&mcp.server),
            visible(&mcp.tool)
        );
    }
    let _ = writeln!(out, "revision: {}", e.revision);
    if let Some(failure) = e.failure {
        let _ = writeln!(out, "failed: {}", failure.as_str());
    }
    if let Some(sent_id) = e.result.as_ref().and_then(|r| r.sent_id.as_deref()) {
        let _ = writeln!(out, "sent as: {}", visible(sent_id));
    }
    let _ = writeln!(out, "text:\n{}", visible(&e.text));
    if let Some(translation) = &e.translation {
        let _ = writeln!(out, "translation (not sent):\n{}", visible(translation));
    }
    let _ = writeln!(out, "log:");
    for record in &detail.log {
        let actor = record.telegram_user_id.map_or_else(
            || record.actor.as_str().to_owned(),
            |id| format!("{} ({id})", record.actor.as_str()),
        );
        let _ = writeln!(
            out,
            "  {}  {:<6} {:<8} {} -> {}",
            record.at,
            actor,
            record.step.as_str(),
            record.from.map_or("-", OutboxState::as_str),
            record.to.as_str()
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use navak_core::model::SessionId;
    use navak_ipc::{OutboxActor, OutboxFailure, OutboxLogRecord, OutboxStep, TextSource};

    use super::*;

    fn entry() -> OutboxEntry {
        OutboxEntry {
            id: "o1".to_owned(),
            session_id: SessionId("0b1d2c3e-aaaa".to_owned()),
            class: "git_push".to_owned(),
            recipient: "origin".to_owned(),
            text: "git push origin main\u{202E}niam\nsecond line".to_owned(),
            source: TextSource::Agent,
            translation: Some("отправить main".to_owned()),
            idempotency_key: "k".to_owned(),
            cwd: Some(r"C:\work\repo".to_owned()),
            state: OutboxState::Failed,
            edited: true,
            revision: 2,
            failure: Some(OutboxFailure::Interrupted),
            created_at: 1,
            decided_at: Some(2),
            finished_at: Some(3),
            result: None,
            mcp: None,
        }
    }

    #[test]
    fn the_detail_of_an_mcp_call_should_name_its_server_and_tool_and_what_was_sent() {
        let mut entry = entry();
        entry.cwd = None;
        entry.mcp = Some(navak_ipc::OutboxMcp {
            server: "mail".to_owned(),
            tool: "send_email".to_owned(),
        });
        entry.result = Some(navak_ipc::OutboxResult {
            revision: 2,
            started_at: 1,
            duration_ms: 1,
            exit_code: None,
            output_tail: String::new(),
            output_cut: false,
            check: navak_ipc::OutboxCheck::ServerId,
            sent_id: Some("<m1@x>".to_owned()),
        });

        let text = detail_text(&OutboxDetail {
            entry,
            log: Vec::new(),
        });

        assert!(text.contains("mcp:    mail / send_email"), "{text}");
        assert!(text.contains("sent as: <m1@x>"), "{text}");
    }

    #[test]
    fn invisible_and_direction_characters_should_be_shown() {
        assert_eq!(
            visible("a\u{200B}b\u{202E}c\u{1b}d\te\nf"),
            "a<U+200B>b<U+202E>c<U+001B>d\te\nf"
        );
    }

    #[test]
    fn the_detail_should_show_the_whole_text_and_the_log() {
        let text = detail_text(&OutboxDetail {
            entry: entry(),
            log: vec![OutboxLogRecord {
                at: 5,
                actor: OutboxActor::Engine,
                telegram_user_id: None,
                step: OutboxStep::Fail,
                from: Some(OutboxState::Sending),
                to: OutboxState::Failed,
            }],
        });

        for part in [
            "Entry o1 (failed), session 0b1d2c3e-aaaa",
            "source: agent, edited by the owner",
            "folder: C:\\work\\repo\nrevision: 2\nfailed: interrupted",
            "text:\ngit push origin main<U+202E>niam\nsecond line\n",
            "translation (not sent):\nотправить main",
            "engine fail     sending -> failed",
        ] {
            assert!(text.contains(part), "missing {part:?} in\n{text}");
        }
    }

    #[test]
    fn the_list_should_show_one_line_per_entry() {
        let text = list_text(&[entry()]);

        assert!(text.contains("o1"), "{text}");
        assert!(text.contains("0b1d2c3e"), "{text}");
        assert!(text.contains("git push origin main<U+202E>niam…"), "{text}");
        assert_eq!(list_text(&[]), "the outbox is empty\n");
    }
}

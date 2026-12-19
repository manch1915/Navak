//! `navak replies` and `navak resources`: replies to clients and ending one process of a
//! session, for checking `replies.*` and `resources.kill` by hand.

use std::fmt::Write as _;
use std::process::ExitCode;

use anyhow::bail;
use clap::Subcommand;
use navak_ipc::{Client, ReplyAction, ReplyDraft, ReplyFact, ReplyView};

use crate::commands::{print_json, resolve};

/// What to do with replies to clients.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum RepliesAction {
    /// Start a reply from a draft. It goes out only after `approve` and the owner's
    /// approval of its outbox entry.
    Start {
        /// The session (id or its start).
        session: String,
        /// The channel (`gmail`, `telegram`).
        #[arg(long)]
        channel: String,
        /// Who gets it.
        #[arg(long)]
        to: String,
        /// The thread it answers.
        #[arg(long)]
        thread: Option<String>,
        /// The language code of the text.
        #[arg(long)]
        language: String,
        /// The text.
        #[arg(long)]
        text: String,
        /// The Russian translation (not needed for `ru`).
        #[arg(long)]
        translation: Option<String>,
        /// A fact as `claim=source`; repeat for more.
        #[arg(long)]
        fact: Vec<String>,
        /// The proofreading notes; marks the text proofread.
        #[arg(long)]
        proofread: Option<String>,
        /// Print the reply as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The replies, newest first.
    List {
        /// Only this session's.
        session: Option<String>,
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// One reply with its text, steps and digest.
    Show {
        /// The reply id.
        id: String,
        /// Print the reply as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Mark the facts checked by you.
    CheckFacts {
        /// The reply id.
        id: String,
    },
    /// Mark the current text proofread.
    Proofread {
        /// The reply id.
        id: String,
        /// What was changed or doubted.
        notes: String,
    },
    /// Change the text; drops the approval, the check of the facts and the proofreading.
    Edit {
        /// The reply id.
        id: String,
        /// The new text.
        #[arg(long)]
        text: String,
        /// The new translation.
        #[arg(long)]
        translation: Option<String>,
    },
    /// Approve the text you read, named by the digest `show` printed; it then waits in
    /// the outbox for your approval of the send.
    Approve {
        /// The reply id.
        id: String,
        /// The digest of the text shown.
        digest: String,
    },
}

/// What to do with the processes of sessions.
#[derive(Subcommand, Debug, Clone)]
pub(crate) enum ResourcesAction {
    /// End one process of a session's tree (see `navak ps`).
    Kill {
        /// The session (id or its start).
        session: String,
        /// The process id.
        pid: u32,
        /// The creation time the snapshot reported (`FILETIME` ticks); without it the
        /// engine's fresh snapshot is used.
        #[arg(long)]
        created: Option<u64>,
    },
    /// Print the snapshots the engine sends (`resources.subscribe`): one line each.
    Watch {
        /// Milliseconds between snapshots.
        #[arg(long)]
        interval: Option<u32>,
        /// Stop after this many.
        #[arg(long, default_value_t = 5)]
        count: u32,
    },
}

/// `navak resources <action>`.
pub(crate) async fn resources(
    client: &Client,
    action: ResourcesAction,
) -> anyhow::Result<ExitCode> {
    match action {
        ResourcesAction::Kill {
            session,
            pid,
            created,
        } => {
            let session = resolve(client, &session).await?;
            if created.is_none() {
                // The engine checks the pid against the creation time it read last.
                client.resources().await?;
            }
            client.kill_process(session.id, pid, created).await?;
            println!("process {pid} ended");
        }
        ResourcesAction::Watch { interval, count } => {
            let mut events = client.events();
            client.resources_subscribe(interval).await?;
            let mut seen = 0;
            while seen < count {
                let Some(event) = events.next().await else {
                    break;
                };
                if let navak_ipc::Event::ResourcesUpdate(snapshot) = event {
                    seen += 1;
                    let total = snapshot.total.as_ref().map_or(0, |t| t.working_set_bytes);
                    println!(
                        "{} sessions, {} MCP servers, {} MiB in all, took {} us",
                        snapshot.sessions.len(),
                        snapshot.mcp.len(),
                        total / (1024 * 1024),
                        snapshot.took_us.unwrap_or(0)
                    );
                }
            }
            client.resources_unsubscribe().await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn fact(text: &str) -> anyhow::Result<ReplyFact> {
    let Some((claim, source)) = text.split_once('=') else {
        bail!("a fact is `claim=source`: {text}");
    };
    Ok(ReplyFact {
        claim: claim.trim().to_owned(),
        source: source.trim().to_owned(),
    })
}

fn show(view: &ReplyView, json: bool) -> anyhow::Result<()> {
    if json {
        return print_json(view);
    }
    print!("{}", view_text(view));
    Ok(())
}

fn view_text(view: &ReplyView) -> String {
    let mut out = String::new();
    let problem = view
        .problem
        .as_deref()
        .map(|p| format!(" ({p})"))
        .unwrap_or_default();
    let _ = writeln!(out, "reply {}  {}{problem}", view.id, view.stage);
    let _ = writeln!(out, "to {} via {}", view.recipient, view.channel);
    let _ = writeln!(out, "revision {}  digest {}", view.revision, view.digest);
    if let Some(entry) = &view.outbox_id {
        let _ = writeln!(out, "outbox entry {entry}");
    }
    let _ = writeln!(out, "\n{}", view.text);
    if let Some(translation) = &view.translation_ru {
        let _ = writeln!(out, "\n{translation}");
    }
    let _ = writeln!(out);
    for fact in &view.facts {
        let _ = writeln!(out, "fact: {}  [{}]", fact.claim, fact.source);
    }
    for step in &view.steps {
        let mark = if step.done { "x" } else { " " };
        let _ = writeln!(out, "[{mark}] {}", step.id);
    }
    out
}

/// `navak replies <action>`.
pub(crate) async fn replies(client: &Client, action: RepliesAction) -> anyhow::Result<ExitCode> {
    match action {
        RepliesAction::Start {
            session,
            channel,
            to,
            thread,
            language,
            text,
            translation,
            fact: facts,
            proofread,
            json,
        } => {
            let session = resolve(client, &session).await?;
            let draft = ReplyDraft {
                channel,
                recipient: to,
                thread,
                language,
                text,
                translation_ru: translation,
                facts: facts
                    .iter()
                    .map(|f| fact(f))
                    .collect::<anyhow::Result<_>>()?,
                proofread_notes: proofread,
            };
            show(&client.replies_start(session.id, draft).await?, json)?;
        }
        RepliesAction::List { session, json } => {
            let session = match session {
                Some(text) => Some(resolve(client, &text).await?.id),
                None => None,
            };
            let list = client.replies_list(session).await?;
            if json {
                print_json(&list)?;
            } else {
                for view in &list {
                    println!(
                        "{}  {:<16} {} via {}",
                        view.id, view.stage, view.recipient, view.channel
                    );
                }
            }
        }
        RepliesAction::Show { id, json } => show(&client.replies_get(id).await?, json)?,
        RepliesAction::CheckFacts { id } => {
            show(
                &client.replies_advance(id, ReplyAction::CheckFacts).await?,
                false,
            )?;
        }
        RepliesAction::Proofread { id, notes } => show(
            &client
                .replies_advance(id, ReplyAction::Proofread { notes })
                .await?,
            false,
        )?,
        RepliesAction::Edit {
            id,
            text,
            translation,
        } => show(
            &client
                .replies_advance(
                    id,
                    ReplyAction::Edit {
                        text,
                        translation_ru: translation,
                    },
                )
                .await?,
            false,
        )?,
        RepliesAction::Approve { id, digest } => {
            let view = client
                .replies_advance(id, ReplyAction::Approve { digest })
                .await?;
            show(&view, false)?;
            println!("waiting in the outbox: approve it there to send (navak outbox)");
        }
    }
    Ok(ExitCode::SUCCESS)
}

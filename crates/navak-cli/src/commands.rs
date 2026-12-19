//! The commands that talk to the engine.

use std::collections::HashMap;
use std::io::{IsTerminal as _, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use navak_agents::claude::PermissionMode;
use navak_core::model::{
    AgentKind, NewSession, ProjectId, QueueItemId, Session, SessionClass, SessionId,
};
use navak_ipc::{
    Call, Client, ClientError, CreateSession, ErrorCode, ListSessions, ListSummaries, ProviderList,
    RescanSummary,
};

use crate::args::{
    AttachArgs, Command, EngineAction, HistoryAction, NewArgs, QueueAction, QueueArgs, QueueVerb,
    SendArgs, SessionsArgs, SummariesArgs,
};
use crate::engine_ctl::{self, connect_or_start};
use crate::follow::{self, FollowEnd};
use crate::format::{
    match_prefix, ps_table, queue_item_line, queue_runtime_line, queue_table, short_id,
    status_text, summaries_table, summary_event_line,
};

use crate::session_list::{filter, find_project, now_ms, print_page};
#[cfg(test)]
use navak_core::model::Project;

/// A full rescan of a large history can take a while the first time.
const RESCAN_TIMEOUT: Duration = Duration::from_secs(600);

/// Exit code of `engine status` when no engine runs.
const NOT_RUNNING: u8 = 3;

/// Runs an engine command on a fresh runtime.
pub(crate) fn run(command: Command, autostart: bool) -> anyhow::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?;
    let result = runtime.block_on(dispatch(command, autostart));
    // A stdin reader may sit in a blocking read that cannot be cancelled.
    runtime.shutdown_background();
    result
}

async fn dispatch(command: Command, autostart: bool) -> anyhow::Result<ExitCode> {
    match command {
        Command::Engine { action } => match action {
            EngineAction::Start { foreground } => engine_ctl::start(foreground).await,
            EngineAction::Stop => engine_ctl::stop().await,
            EngineAction::Status(args) => engine_status(args.json).await,
            EngineAction::PrepareUpdate { turn_wait, json } => {
                engine_ctl::prepare_update(turn_wait.map(Duration::from_secs), json).await
            }
            EngineAction::Autostart { mode } => engine_ctl::autostart(mode),
            EngineAction::Events { count } => engine_events(count).await,
        },
        Command::Sessions(args) => sessions(&connect_or_start(autostart).await?, args).await,
        Command::New(args) => new(&connect_or_start(autostart).await?, args).await,
        Command::Send(args) => send(&connect_or_start(autostart).await?, args).await,
        Command::Attach(args) => attach(&connect_or_start(autostart).await?, args).await,
        Command::Transcript(args) => {
            crate::feed::transcript(&connect_or_start(autostart).await?, args).await
        }
        Command::Watch(args) => crate::feed::watch(connect_or_start(autostart).await?, args).await,
        Command::Queue(args) => queue(&connect_or_start(autostart).await?, args).await,
        Command::Commands(args) => {
            crate::composer::commands(&connect_or_start(autostart).await?, args).await
        }
        Command::Interrupt(arg) => {
            let client = connect_or_start(autostart).await?;
            let session = resolve(&client, &arg.id).await?;
            client
                .interrupt_with(session.id.clone(), arg.resume_queue)
                .await?;
            let rest = if arg.resume_queue {
                "the queue goes on after it"
            } else {
                "the rest of its queue is paused"
            };
            println!("{}: interrupt sent; {rest}", short_id(&session.id));
            Ok(ExitCode::SUCCESS)
        }
        Command::Configure(args) => {
            crate::composer::configure(&connect_or_start(autostart).await?, args).await
        }
        Command::Settings(args) => {
            crate::composer::settings(&connect_or_start(autostart).await?, args).await
        }
        Command::Models(args) => {
            crate::composer::models(&connect_or_start(autostart).await?, args).await
        }
        Command::Modes(args) => {
            crate::composer::modes(&connect_or_start(autostart).await?, args).await
        }
        Command::Acp(args) => crate::composer::acp(&connect_or_start(autostart).await?, args).await,
        Command::AcpRemove(args) => {
            crate::composer::acp_remove(&connect_or_start(autostart).await?, args).await
        }
        Command::Requests(args) => {
            crate::requests::list(&connect_or_start(autostart).await?, args).await
        }
        Command::Answer(args) => {
            crate::requests::answer(&connect_or_start(autostart).await?, args).await
        }
        Command::RequestInput(args) => {
            crate::requests::input(&connect_or_start(autostart).await?, args).await
        }
        Command::Sleep(arg) => {
            let client = connect_or_start(autostart).await?;
            let session = resolve(&client, &arg.id).await?;
            client.sleep(session.id.clone()).await?;
            println!("{} is asleep", short_id(&session.id));
            Ok(ExitCode::SUCCESS)
        }
        Command::Kill(arg) => {
            let client = connect_or_start(autostart).await?;
            let session = resolve(&client, &arg.id).await?;
            let outcome = client.kill(session.id.clone()).await?;
            println!(
                "{}",
                crate::format::kill_text(short_id(&session.id), outcome)
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Rm(arg) => {
            let client = connect_or_start(autostart).await?;
            let session = resolve(&client, &arg.id).await?;
            client.delete_session(session.id.clone()).await?;
            println!("deleted {}", short_id(&session.id));
            Ok(ExitCode::SUCCESS)
        }
        Command::Summaries(args) => summaries(&connect_or_start(autostart).await?, args).await,
        Command::Pin(arg) => pin(&connect_or_start(autostart).await?, &arg.id, true).await,
        Command::Unpin(arg) => pin(&connect_or_start(autostart).await?, &arg.id, false).await,
        Command::Archive(arg) => archive(&connect_or_start(autostart).await?, &arg.id, true).await,
        Command::Unarchive(arg) => {
            archive(&connect_or_start(autostart).await?, &arg.id, false).await
        }
        Command::Rename(args) => {
            let client = connect_or_start(autostart).await?;
            let session = resolve(&client, &args.id).await?;
            let title = Some(args.title.join(" ")).filter(|t| !t.trim().is_empty());
            let renamed = client.rename_session(session.id.clone(), title).await?;
            println!("{}: {}", short_id(&renamed.id), renamed.title);
            Ok(ExitCode::SUCCESS)
        }
        Command::Read(arg) => {
            let client = connect_or_start(autostart).await?;
            let session = resolve(&client, &arg.id).await?;
            client.mark_read(session.id.clone()).await?;
            println!("{} is read", short_id(&session.id));
            Ok(ExitCode::SUCCESS)
        }
        Command::Ps(args) => ps(&connect_or_start(autostart).await?, args.json).await,
        Command::History {
            action: HistoryAction::Rescan(args),
        } => rescan(&connect_or_start(autostart).await?, args.json).await,
        Command::Mcp { action } => {
            crate::mcp::run(&connect_or_start(autostart).await?, action, now_ms()).await
        }
        Command::Worktree { action } => {
            crate::git::worktree(&connect_or_start(autostart).await?, action).await
        }
        Command::Git { action } => {
            crate::git::git(&connect_or_start(autostart).await?, action).await
        }
        Command::Files { action } => {
            crate::files::files(&connect_or_start(autostart).await?, action).await
        }
        Command::Handoff(args) => {
            crate::files::handoff(&connect_or_start(autostart).await?, args).await
        }
        Command::Term { action } => {
            crate::term::term(&connect_or_start(autostart).await?, action).await
        }
        Command::Review(args) => {
            crate::review::review(&connect_or_start(autostart).await?, args).await
        }
        Command::Outbox { action } => {
            crate::outbox::outbox(&connect_or_start(autostart).await?, action).await
        }
        Command::Schedule { action } => {
            crate::schedule::schedule(&connect_or_start(autostart).await?, action).await
        }
        Command::Search(args) => {
            crate::search::search(&connect_or_start(autostart).await?, args).await
        }
        Command::Limits { json } => {
            crate::limits::limits(&connect_or_start(autostart).await?, json).await
        }
        Command::Rules { action } => {
            crate::rules::rules(&connect_or_start(autostart).await?, action).await
        }
        Command::Notes { action } => {
            crate::notes::notes(&connect_or_start(autostart).await?, action).await
        }
        Command::Instructions {
            agents,
            session,
            write_base,
        } => {
            crate::notes::instructions(
                &connect_or_start(autostart).await?,
                agents,
                session,
                write_base,
            )
            .await
        }
        Command::Skills { action } => {
            crate::skills::skills(&connect_or_start(autostart).await?, action).await
        }
        Command::DesktopMcp { session, worker } => {
            let client = connect_or_start(false).await?;
            crate::desktop_mcp::serve(client, session, worker).await
        }
        Command::Plugins { action, json } => {
            crate::plugins::run(&connect_or_start(autostart).await?, action, json).await
        }
        Command::Providers { action } => {
            crate::providers::providers(&connect_or_start(autostart).await?, action).await
        }
        Command::Replies { action } => {
            crate::replies::replies(&connect_or_start(autostart).await?, action).await
        }
        Command::Resources { action } => {
            crate::replies::resources(&connect_or_start(autostart).await?, action).await
        }
        Command::Compat { action } => {
            crate::tails::compat(&connect_or_start(autostart).await?, action).await
        }
        Command::Gh { action } => {
            crate::tails::gh(&connect_or_start(autostart).await?, action).await
        }
        Command::CodexConfig { action } => {
            crate::tails::codex_config(&connect_or_start(autostart).await?, action).await
        }
        Command::Browser {
            action:
                action @ (crate::args::BrowserAction::Stop | crate::args::BrowserAction::Status(_)),
        } => {
            let client = Client::connect_installed(navak_ipc::ClientConfig::new(
                "navak",
                env!("CARGO_PKG_VERSION"),
            ))
            .await?;
            let stopping = matches!(action, crate::args::BrowserAction::Stop);
            let state = if stopping {
                client.browser_stop().await?
            } else {
                client.browser_status().await?
            };
            let json = matches!(action, crate::args::BrowserAction::Status(opts) if opts.json);
            write_browser_status(&state, json, std::io::stdout().lock())?;
            Ok(if stopping && state.confirmed < state.hosts {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
        Command::Paths | Command::Doctor { .. } | Command::Browser { .. } | Command::Chat(_) => {
            bail!("this command does not use the engine")
        }
    }
}

pub(crate) fn print_json(value: &impl serde::Serialize) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn write_browser_status(
    state: &navak_ipc::BrowserStopStatus,
    json: bool,
    mut out: impl Write,
) -> anyhow::Result<()> {
    if json {
        let value = serde_json::json!({"stopped":state.stopped,"hosts":state.hosts,
            "confirmed":state.confirmed,"ports":state.ports});
        serde_json::to_writer_pretty(&mut out, &value)?;
        writeln!(out)?;
    } else {
        writeln!(
            out,
            "Stop requested: {}. Native hosts: {}. Confirmed: {}.",
            state.stopped, state.hosts, state.confirmed
        )?;
    }
    Ok(())
}

/// How many sessions a prefix lookup fetches at most.
const PREFIX_CANDIDATES: u32 = 8;

/// The session `text` names: a full id or any unambiguous prefix of one.
pub(crate) async fn resolve(client: &Client, text: &str) -> anyhow::Result<Session> {
    let wanted = text.trim().to_ascii_lowercase();
    if wanted.is_empty() {
        bail!("a session id is required");
    }
    // A full UUID needs no listing.
    if wanted.len() == 36 {
        match client.session(SessionId(wanted.clone())).await {
            Ok(session) => return Ok(session),
            Err(ClientError::Rpc(err)) if err.code == ErrorCode::NotFound => {
                bail!("no session {wanted}")
            }
            Err(err) => return Err(err.into()),
        }
    }
    // The engine narrows by prefix with an index; a handful of candidates is
    // enough to name the ambiguity.
    let page = client
        .list_sessions(ListSessions {
            id_prefix: Some(wanted.clone()),
            limit: PREFIX_CANDIDATES,
            ..ListSessions::default()
        })
        .await?;
    let id = match_prefix(page.sessions.iter().map(|s| &s.id), &wanted)?;
    page.sessions
        .into_iter()
        .find(|s| s.id == id)
        .context("the matched session vanished")
}

async fn sessions(client: &Client, args: SessionsArgs) -> anyhow::Result<ExitCode> {
    let projects = client.projects().await?;
    let json = args.json;
    let page = client.list_sessions(filter(args, &projects)?).await?;
    print_page(page, projects, json)?;
    Ok(ExitCode::SUCCESS)
}

async fn pin(client: &Client, id: &str, pinned: bool) -> anyhow::Result<ExitCode> {
    let session = resolve(client, id).await?;
    client.pin_session(session.id.clone(), pinned).await?;
    let verb = if pinned { "pinned" } else { "unpinned" };
    println!("{} is {verb}", short_id(&session.id));
    Ok(ExitCode::SUCCESS)
}

async fn archive(client: &Client, id: &str, archived: bool) -> anyhow::Result<ExitCode> {
    let session = resolve(client, id).await?;
    client.archive_session(session.id.clone(), archived).await?;
    let verb = if archived {
        "is archived"
    } else {
        "is back from the archive"
    };
    println!("{} {verb}", short_id(&session.id));
    Ok(ExitCode::SUCCESS)
}

async fn summaries(client: &Client, args: SummariesArgs) -> anyhow::Result<ExitCode> {
    let projects = client.projects().await?;
    let project_id = match &args.project {
        Some(wanted) => Some(find_project(&projects, wanted)?),
        None => None,
    };
    // Subscribed before the first page, so no change during the walk is lost.
    // Every change after the first page was read carries a higher revision;
    // anything at or below it is already in the pages. Later pages may be
    // newer than the first, but replaying a row is harmless: the event
    // carries the whole row as it was when the event was made.
    let mut events = client.events();
    if args.watch {
        client.subscribe_summaries().await?;
    }
    let mut query = ListSummaries {
        view: args.view.into(),
        order: args.order.into(),
        project_id,
        query: args.query,
        cursor: None,
        limit: args.page.max(1),
    };
    let mut rows = Vec::new();
    let mut revision = None;
    loop {
        let page = client.session_summaries(query.clone()).await?;
        revision.get_or_insert(page.revision);
        rows.extend(page.summaries);
        match page.next_cursor {
            Some(cursor) => query.cursor = Some(cursor),
            None => break,
        }
    }
    let revision = revision.unwrap_or_default();
    if args.json {
        print_json(&serde_json::json!({ "revision": revision, "summaries": rows }))?;
        return Ok(ExitCode::SUCCESS);
    }
    let names: HashMap<ProjectId, String> = projects.into_iter().map(|p| (p.id, p.name)).collect();
    print!("{}", summaries_table(&rows, &names, now_ms()));
    println!("{} sessions, list revision {revision}", rows.len());
    if !args.watch {
        return Ok(ExitCode::SUCCESS);
    }
    let mut ctrl_c = std::pin::pin!(tokio::signal::ctrl_c());
    loop {
        let event = tokio::select! {
            event = events.next() => event,
            _ = &mut ctrl_c => return Ok(ExitCode::SUCCESS),
        };
        let Some(event) = event else {
            bail!("the engine closed the connection");
        };
        if let Some(line) = summary_event_line(&event, revision, &names, now_ms()) {
            println!("{line}");
        }
    }
}

async fn new(client: &Client, args: NewArgs) -> anyhow::Result<ExitCode> {
    let cwd = match &args.cwd {
        Some(dir) => {
            std::path::absolute(dir).with_context(|| format!("resolving {}", dir.display()))?
        }
        None => std::env::current_dir().context("reading the current directory")?,
    };
    let request = new_request(&args, cwd.display().to_string(), client.providers_list()).await?;
    let session = match request.worktree {
        Some(options) => {
            client
                .create_session_in_worktree(request.session, options)
                .await?
        }
        None => client.create_session(request.session).await?,
    };
    let text = args.text.join(" ");
    let follow = !text.trim().is_empty()
        && !args.json
        && (args.follow || (!args.no_follow && std::io::stdout().is_terminal()));
    if args.json {
        print_json(&session)?;
    } else if let Some(worktree) = &session.worktree {
        println!(
            "created {} in worktree {} on {}",
            short_id(&session.id),
            session.cwd,
            worktree.branch
        );
    } else {
        println!("created {} in {}", short_id(&session.id), session.cwd);
    }
    if text.trim().is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    send_and_maybe_follow(client, &session.id, &text, false, follow, args.json).await
}

async fn new_request(
    args: &NewArgs,
    cwd: String,
    providers: impl Future<Output = Result<ProviderList, ClientError>>,
) -> anyhow::Result<CreateSession> {
    let (agent, provider) = match args.agent {
        Some(agent @ AgentKind::Other(_)) => (agent, None),
        requested => crate::providers::select_account(requested, providers.await)?,
    };
    let permission_mode = match (agent, args.mode, &args.preset) {
        (AgentKind::Other(_), Some(_), _) => {
            bail!("--mode is for Claude Code sessions; an ACP agent's mode goes in --preset")
        }
        // An ACP agent's own mode name, as it lists it.
        (AgentKind::Other(_), None, preset) => preset.clone(),
        (AgentKind::Codex, Some(_), _) => {
            bail!("--mode is for Claude Code sessions; a Codex session takes --preset")
        }
        (AgentKind::Claude, _, Some(_)) => {
            bail!("--preset is for Codex sessions; a Claude Code session takes --mode")
        }
        (AgentKind::Codex, None, preset) => preset.clone(),
        (AgentKind::Claude, mode, _) => {
            mode.map(|mode| PermissionMode::from(mode).as_cli_str().to_owned())
        }
    };
    if !args.worktree && args.worktree_options.any() {
        bail!("--slug, --base, --copy and --link go with --worktree");
    }
    let new = NewSession {
        provider,
        agent,
        cwd,
        title: args.title.clone(),
        class: if args.background {
            SessionClass::Background
        } else {
            SessionClass::Interactive
        },
        model: args.model.clone(),
        effort: args.effort.clone(),
        permission_mode,
        mcp_profile: args.mcp_profile.clone(),
    };
    Ok(CreateSession {
        session: new,
        worktree: args.worktree.then(|| args.worktree_options.clone().into()),
    })
}

async fn send(client: &Client, args: SendArgs) -> anyhow::Result<ExitCode> {
    let text = args.text.join(" ");
    if text.trim().is_empty() && args.attach.is_empty() && args.comments.is_empty() {
        bail!("nothing to send: give a message, --attach a file or --comment a line");
    }
    let session = resolve(client, &args.id).await?;
    if !args.comments.is_empty() {
        if !args.attach.is_empty() || args.client_id.is_some() || args.steer || args.follow {
            bail!("--comment goes alone with the text: no --attach, --id, --steer or --follow");
        }
        let comments = crate::git::comments(client, &session.id, &args.comments).await?;
        let item = client
            .send_comments(session.id.clone(), text, comments)
            .await?;
        if args.json {
            print_json(&item)?;
        } else {
            println!("{}: {}", short_id(&session.id), queue_item_line(&item));
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut attachments = Vec::with_capacity(args.attach.len());
    for path in &args.attach {
        let attachment = crate::composer::attach(client, &session.id, path).await?;
        attachments.push(attachment.id);
    }
    send_with_attachments(
        client,
        &session.id,
        &text,
        args.steer,
        args.follow,
        args.json,
        Extras {
            attachments,
            client_id: args.client_id,
        },
    )
    .await
}

/// What a message may carry besides its text.
#[derive(Default)]
struct Extras {
    /// Attachment ids.
    attachments: Vec<String>,
    /// The client's own id of the message, for `--id`.
    client_id: Option<String>,
}

async fn send_and_maybe_follow(
    client: &Client,
    session: &SessionId,
    text: &str,
    steer: bool,
    follow: bool,
    json: bool,
) -> anyhow::Result<ExitCode> {
    send_with_attachments(
        client,
        session,
        text,
        steer,
        follow,
        json,
        Extras::default(),
    )
    .await
}

/// Sends, under the client's own message id when there is one: a repeat is
/// then answered with the first message and `true`.
async fn send_message(
    client: &Client,
    session: &SessionId,
    text: &str,
    steer: bool,
    attachments: Vec<String>,
    client_id: Option<String>,
) -> anyhow::Result<(navak_core::model::QueueItem, bool)> {
    Ok(match client_id {
        Some(client_id) => {
            let delivery = if steer {
                navak_core::model::DeliveryMode::Steer
            } else {
                navak_core::model::DeliveryMode::AfterTurn
            };
            let sent = client
                .send_once(session.clone(), text, delivery, attachments, client_id)
                .await?;
            (sent.item, sent.already_accepted)
        }
        None => (
            client
                .send_with(session.clone(), text, steer, attachments)
                .await?,
            false,
        ),
    })
}

async fn send_with_attachments(
    client: &Client,
    session: &SessionId,
    text: &str,
    steer: bool,
    follow: bool,
    json: bool,
    extras: Extras,
) -> anyhow::Result<ExitCode> {
    let Extras {
        attachments,
        client_id,
    } = extras;
    if !follow {
        let (item, already) =
            send_message(client, session, text, steer, attachments, client_id).await?;
        if json {
            print_json(&item)?;
        } else if already {
            println!(
                "{}: {} (already accepted under this id; not sent again)",
                short_id(session),
                queue_item_line(&item)
            );
        } else {
            println!("{}: {}", short_id(session), queue_item_line(&item));
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut events = follow::FollowStream::subscribe(client, session).await?;
    let send = send_message(client, session, text, steer, attachments, client_id);
    let (item, already) = events.sending(send).await?;
    if already {
        println!(
            "{}: message #{} was already accepted",
            short_id(session),
            item.id.0
        );
    }
    let end = if events.has_transitions() {
        use navak_core::model::QueueStatus;
        match (already, item.status) {
            (true, QueueStatus::Done) => FollowEnd::AlreadyAccepted,
            (true, QueueStatus::Interrupted) => FollowEnd::Interrupted,
            (true, QueueStatus::Cancelled) => FollowEnd::Cancelled,
            _ => follow::follow_transitions(&mut events, session, item.id, already).await?,
        }
    } else {
        follow::follow_item(client, &mut events, session, item.id, already).await?
    };
    match &end {
        FollowEnd::Failed(reason) | FollowEnd::Unavailable(reason) => eprintln!("navak: {reason}"),
        FollowEnd::Cancelled => eprintln!("navak: the message was cancelled"),
        FollowEnd::Interrupted => eprintln!("navak: the turn was interrupted"),
        FollowEnd::Completed | FollowEnd::AlreadyAccepted | FollowEnd::Detached => {}
    }
    Ok(end.exit_code())
}

async fn attach(client: &Client, args: AttachArgs) -> anyhow::Result<ExitCode> {
    let session = resolve(client, &args.id).await?;
    follow::attach(client, session, args.interrupt_on_ctrl_c).await
}

async fn queue(client: &Client, args: QueueArgs) -> anyhow::Result<ExitCode> {
    let item = match args.action {
        Some(QueueAction::Edit { item, text }) => {
            client
                .edit_queued(QueueItemId(item), text.join(" "))
                .await?
        }
        Some(QueueAction::Move { item, position }) => {
            client.move_queued(QueueItemId(item), position).await?
        }
        Some(QueueAction::Cancel { item }) => client.cancel_queued(QueueItemId(item)).await?,
        Some(QueueAction::Steer { item }) => client.steer_queued(QueueItemId(item)).await?,
        None => {
            let Some(id) = args.id else {
                bail!("name a session: navak queue <ID>");
            };
            let session = resolve(client, &id).await?;
            if args.verb == Some(QueueVerb::Resume) {
                client.resume_queue(session.id.clone()).await?;
                println!("{}: the queue is moving again", short_id(&session.id));
                return Ok(ExitCode::SUCCESS);
            }
            let items = client.queue(session.id.clone()).await?;
            let runtime = client.session_runtime(session.id.clone()).await?;
            if args.json {
                print_json(&items)?;
                return Ok(ExitCode::SUCCESS);
            }
            if items.is_empty() {
                println!("{}: the queue is empty", short_id(&session.id));
            } else {
                print!("{}", queue_table(&items));
            }
            if let Some(line) = queue_runtime_line(&session.id, &runtime) {
                println!("{line}");
            }
            return Ok(ExitCode::SUCCESS);
        }
    };
    if args.json {
        print_json(&item)?;
    } else {
        println!("{}", queue_item_line(&item));
    }
    Ok(ExitCode::SUCCESS)
}

async fn ps(client: &Client, json: bool) -> anyhow::Result<ExitCode> {
    let snapshot = client.resources().await?;
    if json {
        print_json(&snapshot)?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut titles = HashMap::new();
    for session in &snapshot.sessions {
        if let Ok(found) = client.session(session.session_id.clone()).await {
            titles.insert(found.id, found.title);
        }
    }
    print!("{}", ps_table(&snapshot, &titles));
    Ok(ExitCode::SUCCESS)
}

async fn rescan(client: &Client, json: bool) -> anyhow::Result<ExitCode> {
    let started = Instant::now();
    let summary: RescanSummary = client
        .call_with_timeout(Call::HistoryRescan, RESCAN_TIMEOUT)
        .await?;
    if json {
        print_json(&serde_json::json!({
            "scanned": summary.scanned,
            "added": summary.added,
            "updated": summary.updated,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        }))?;
    } else {
        println!(
            "scanned {} transcripts: {} new, {} updated in {:.1} s",
            summary.scanned,
            summary.added,
            summary.updated,
            started.elapsed().as_secs_f64()
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// `navak engine events`: the engine-wide events, one JSON line each, without
/// subscribing to any session.
async fn engine_events(count: Option<u32>) -> anyhow::Result<ExitCode> {
    let client = engine_ctl::connect().await?;
    let mut events = client.events();
    client.subscribe_engine().await?;
    let mut printed = 0u32;
    while let Some(event) = events.next().await {
        println!("{}", serde_json::to_string(&event)?);
        printed += 1;
        if count.is_some_and(|count| printed >= count) {
            break;
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn engine_status(json: bool) -> anyhow::Result<ExitCode> {
    let client = match engine_ctl::connect().await {
        Ok(client) => client,
        Err(ClientError::EngineNotRunning { .. }) => {
            if json {
                print_json(&serde_json::json!({ "running": false }))?;
            } else {
                println!("the Navak engine is not running");
            }
            return Ok(ExitCode::from(NOT_RUNNING));
        }
        Err(err) => return Err(err.into()),
    };
    let status = client.status().await?;
    let resources = if status.session_service == Some(false) {
        None
    } else {
        client.resources().await.ok()
    };
    if json {
        print_json(&serde_json::json!({
            "running": true,
            "status": status,
            "resources": resources,
        }))?;
    } else {
        print!("{}", status_text(&status, resources.as_ref()));
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;
    use std::future::ready;

    #[test]
    fn browser_status_keeps_text_and_distinguishes_missing_json_details() {
        let old: navak_ipc::BrowserStopStatus =
            serde_json::from_value(serde_json::json!({"stopped":true,"hosts":2,"confirmed":1}))
                .unwrap();
        let mut output = Vec::new();
        write_browser_status(&old, false, &mut output).unwrap();
        assert_eq!(
            output,
            b"Stop requested: true. Native hosts: 2. Confirmed: 1.\n"
        );
        output.clear();
        write_browser_status(&old, true, &mut output).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"stopped":true,"hosts":2,"confirmed":1,"ports":null})
        );
        let current = navak_ipc::BrowserStopStatus {
            ports: Some(Vec::new()),
            hosts: 0,
            confirmed: 0,
            stopped: false,
        };
        output.clear();
        write_browser_status(&current, true, &mut output).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(json["ports"], serde_json::json!([]));
        let current = navak_ipc::BrowserStopStatus {
            ports: Some(vec![navak_ipc::NativePortStatus {
                family: navak_ipc::NativeBrowserFamily::Firefox,
                capabilities: vec![navak_ipc::NativePortCapability::Stop],
            }]),
            hosts: 1,
            ..current
        };
        output.clear();
        write_browser_status(&current, true, &mut output).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(
            json["ports"],
            serde_json::json!([{"family":"firefox","capabilities":["stop"]}])
        );
        let parsed =
            crate::args::Cli::try_parse_from(["navak", "browser", "status", "--json"]).unwrap();
        assert!(
            matches!(parsed.command,Command::Browser{action:crate::args::BrowserAction::Status(options)} if options.json)
        );
    }

    fn new_args(args: &[&str]) -> NewArgs {
        let cli = crate::args::Cli::try_parse_from(
            ["navak", "new"].into_iter().chain(args.iter().copied()),
        )
        .unwrap();
        let Command::New(args) = cli.command else {
            unreachable!()
        };
        args
    }

    fn providers(default: &str, custom_status: &str) -> ProviderList {
        serde_json::from_value(serde_json::json!({
            "default": default,
            "providers": [
                {"id":"claude","name":"Claude","runtime":"claude","kind":"builtin","state":{"status":"connected"}},
                {"id":"codex","name":"Codex","runtime":"codex","kind":"builtin","state":{"status":"signed_out"}},
                {"id":"p-office","name":"Office","runtime":"codex","kind":"custom","state":{"status":custom_status},
                 "default_model":"office-default","models":[{"value":"office-default"},{"value":"office-model"}]}
            ]
        })).unwrap()
    }

    async fn plan(
        argv: &[&str],
        listed: Result<ProviderList, ClientError>,
    ) -> anyhow::Result<CreateSession> {
        new_request(&new_args(argv), "project".into(), ready(listed)).await
    }

    #[tokio::test]
    async fn new_uses_the_selected_account_and_model_in_both_create_requests() {
        for argv in [
            &["--model", "office-model"][..],
            &["--agent", "codex", "--model", "office-model", "--worktree"][..],
        ] {
            let request = plan(argv, Ok(providers("p-office", "connected")))
                .await
                .unwrap();
            assert_eq!(request.session.agent, AgentKind::Codex);
            assert_eq!(
                request.session.provider.as_ref().unwrap().as_str(),
                "p-office"
            );
            assert_eq!(request.session.model.as_deref(), Some("office-model"));
            assert_eq!(request.worktree.is_some(), argv.contains(&"--worktree"));
        }
    }

    #[tokio::test]
    async fn new_preserves_an_explicit_runtime_and_refuses_an_unavailable_account() {
        let claude = plan(
            &["--agent", "claude"],
            Ok(providers("p-office", "unavailable")),
        )
        .await
        .unwrap();
        assert_eq!(claude.session.agent, AgentKind::Claude);
        assert_eq!(claude.session.provider, None);
        for (default, status) in [("p-office", "signed_out"), ("p-missing", "connected")] {
            assert!(plan(&[], Ok(providers(default, status))).await.is_err());
        }
        let mut office = providers("p-office", "connected");
        office.providers[0].state.status = navak_core::provider::ProviderStatus::SignedOut;
        assert!(plan(&["--agent", "claude"], Ok(office)).await.is_err());
    }

    #[tokio::test]
    async fn new_on_its_own_account_can_create_a_draft_before_sign_in() {
        for (args, default) in [(&[][..], "codex"), (&["--agent", "codex"][..], "claude")] {
            let draft = plan(args, Ok(providers(default, "connected")))
                .await
                .unwrap();
            assert_eq!(
                (draft.session.agent, draft.session.provider),
                (AgentKind::Codex, None)
            );
        }
    }

    #[tokio::test]
    async fn new_keeps_old_engines_and_acp_separate_from_provider_lookup_failures() {
        for (flags, agent) in [
            (&[][..], AgentKind::Claude),
            (&["--agent", "codex"][..], AgentKind::Codex),
        ] {
            let legacy = Err(ClientError::UnsupportedVersion {
                message: "old engine".into(),
            });
            let request = plan(flags, legacy).await.unwrap();
            assert_eq!(
                (request.session.agent, request.session.provider),
                (agent, None)
            );
        }
        let missing_method = navak_ipc::RpcError::new(ErrorCode::UnknownMethod, "missing method");
        for err in [ClientError::Disconnected, ClientError::Rpc(missing_method)] {
            assert!(plan(&[], Err(err)).await.is_err());
        }
        let acp = new_request(
            &new_args(&["--agent", "local-acp"]),
            "project".into(),
            async { panic!("ACP should not query providers") },
        )
        .await
        .unwrap();
        assert_eq!(acp.session.agent.as_str(), "local-acp");
        assert_eq!(acp.session.provider, None);
    }

    fn project(id: i64, path: &str, name: &str) -> Project {
        Project {
            id: ProjectId(id),
            path: path.to_owned(),
            name: name.to_owned(),
            hidden: None,
        }
    }

    #[test]
    fn find_project_should_match_by_name_ignoring_case() {
        let projects = [project(1, r"C:\a\navak", "navak"), project(2, r"C:\b", "b")];

        assert_eq!(find_project(&projects, "Navak").unwrap(), ProjectId(1));
    }

    #[test]
    fn find_project_should_prefer_an_exact_path() {
        let projects = [
            project(1, r"C:\a\navak", "navak"),
            project(2, r"C:\b\navak", "navak"),
        ];

        assert_eq!(
            find_project(&projects, r"c:\b\navak").unwrap(),
            ProjectId(2)
        );
    }

    #[test]
    fn find_project_should_refuse_an_ambiguous_name() {
        let projects = [
            project(1, r"C:\a\navak", "navak"),
            project(2, r"C:\b\navak", "navak"),
        ];

        let error = find_project(&projects, "navak").unwrap_err().to_string();

        assert!(error.contains("2 projects"), "{error}");
    }
}

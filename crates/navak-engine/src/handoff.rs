//! `sessions.handoff`: a summary of a session for another agent, then the new session.
//!
//! The summary is built from what Navak can read without the old agent's help: the
//! session's feed (through the agent's own history), `git status` of its folder, and where
//! the old agent keeps the whole conversation. It holds the task (the first message), the
//! results of the last turns, the last messages, the changed files and the path to the
//! history; each part has its own budget and the whole stays within
//! [`MAX_HANDOFF_SUMMARY_BYTES`]. Values that look like secrets are masked
//! ([`crate::redact`]). Nothing is kept between the two steps: the client holds the text.

use std::fmt::Write as _;

use navak_core::event::{AgentEvent, ContentBlock, FeedItem, TurnSummary};
use navak_core::model::{
    AgentKind, NewSession, PROVIDER_OTHER_AGENT_WORDS, PROVIDER_REMOVED_WORDS, Session, SessionId,
};
use navak_core::provider::ProviderId;
use navak_ipc::{
    ErrorCode, GitChange, GitStatus, HandoffDone, HandoffPreview, HandoffSession,
    MAX_HANDOFF_SUMMARY_BYTES, MAX_HANDOFF_TEXT_BYTES, RpcError,
};

use crate::handler::{EngineHandler, is_client_message_id, sessions_error, store_error};
use crate::secrets::Masking;

/// Items asked for per history page.
const PAGE_ITEMS: usize = 200;
/// Most items read while looking back for the first message; a longer conversation
/// keeps its title as the task.
const MAX_SCANNED_ITEMS: usize = 5_000;
/// Newest items kept for the last messages and results.
const RECENT_ITEMS: usize = 400;
/// Last messages shown.
const RECENT_MESSAGES: usize = 8;
/// Last turn results shown.
const RECENT_RESULTS: usize = 5;
/// Changed files named; the rest are counted.
const MAX_FILES: usize = 100;

/// Bytes for each part of the summary.
const TASK_BYTES: usize = 4 * 1024;
const RESULT_BYTES: usize = 1536;
const RESULTS_BYTES: usize = 8 * 1024;
const MESSAGE_BYTES: usize = 1200;
const MESSAGES_BYTES: usize = 12 * 1024;
const FILES_BYTES: usize = 5 * 1024;

/// What the summary is made of.
#[derive(Debug, Default)]
pub(crate) struct SummaryInput {
    /// The first message of the conversation, when the history was read back to it.
    pub(crate) task: Option<String>,
    /// The newest items of the feed, oldest first.
    pub(crate) recent: Vec<FeedItem>,
    /// The history could not be read.
    pub(crate) history_failed: bool,
    /// `git status` of the session's folder; `None` outside a repository.
    pub(crate) status: Option<GitStatus>,
    /// Git failed for another reason than "not a repository".
    pub(crate) git_failed: bool,
    /// Where the old agent keeps the whole conversation.
    pub(crate) history_path: Option<String>,
}

/// The summary as the client gets it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Summary {
    pub(crate) text: String,
    pub(crate) truncated: bool,
    pub(crate) redacted: u32,
}

fn agent_name(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => "Claude Code",
        AgentKind::Codex => "Codex",
        AgentKind::Other(id) => id.as_str(),
    }
}

/// Masks known and secret-like values before cutting the text to `max` bytes.
/// Returns the text, whether it was cut, and how many values were masked.
fn masked_cut(masking: &Masking, text: &str, max: usize) -> (String, bool, u32) {
    let (masked, redacted) = masking.outbound(text);
    let (text, cut_off) = cut(&masked, max);
    (text, cut_off, redacted)
}

/// `text` cut to at most `max` bytes on a character boundary, with `…` when cut.
fn cut(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    let mut end = max.saturating_sub('…'.len_utf8());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}…", text.get(..end).unwrap_or_default()), true)
}

fn user_text(event: &AgentEvent) -> Option<&str> {
    match event {
        AgentEvent::UserMessage { text, .. } if !text.trim().is_empty() => Some(text),
        _ => None,
    }
}

/// The visible text of a message of the main conversation (not of a sub-agent).
fn assistant_text(event: &AgentEvent) -> Option<String> {
    let AgentEvent::AssistantMessage {
        blocks,
        parent_tool_use_id: None,
        ..
    } = event
    else {
        return None;
    };
    let text: Vec<&str> = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    (!text.is_empty()).then(|| text.join("\n"))
}

fn turn_result(event: &AgentEvent) -> Option<&str> {
    match event {
        AgentEvent::TurnCompleted(TurnSummary {
            result: Some(result),
            ..
        }) if !result.trim().is_empty() => Some(result),
        _ => None,
    }
}

fn change_code(change: GitChange) -> char {
    match change {
        GitChange::Modified => 'M',
        GitChange::TypeChanged => 'T',
        GitChange::Added => 'A',
        GitChange::Deleted => 'D',
        GitChange::Renamed => 'R',
        GitChange::Copied => 'C',
        GitChange::Unmerged => 'U',
        GitChange::Untracked => '?',
        GitChange::Ignored => '!',
        _ => ' ',
    }
}

/// Appends lines (newest last) while they fit in `budget`; returns whether some were left
/// out.
fn push_within(out: &mut String, lines: &[String], budget: usize) -> bool {
    // Newest first decides what fits, then they are written oldest first.
    let mut used = 0;
    let mut kept = 0;
    for line in lines.iter().rev() {
        if used + line.len() + 1 > budget {
            break;
        }
        used += line.len() + 1;
        kept += 1;
    }
    for line in lines.iter().skip(lines.len() - kept) {
        out.push_str(line);
        out.push('\n');
    }
    kept < lines.len()
}

/// Builds the summary of `session` for `to_agent`.
fn build(
    masking: &Masking,
    session: &Session,
    to_agent: AgentKind,
    input: &SummaryInput,
) -> Summary {
    let mut truncated = false;
    let mut masked: u32 = 0;
    let mut out = String::new();
    let from = agent_name(session.agent);
    let _ = writeln!(
        out,
        "# Handoff from {from}\n\nThis conversation continues work started in a {from} session \
         (Navak session {id}, \"{title}\"). You are now {to}; the summary below is what the \
         previous agent left. Check the files before relying on it.\n\nWorking folder: {dir}",
        id = session.id,
        title = session.title,
        to = agent_name(to_agent),
        dir = crate::git::session_dir(session).display(),
    );
    if let Some(worktree) = &session.worktree {
        let _ = writeln!(
            out,
            "Git worktree on branch `{}`, made from {}.",
            worktree.branch, worktree.repo
        );
    }

    out.push_str("\n## Task\n\n");
    match &input.task {
        Some(task) => {
            let (task, cut_off, n) = masked_cut(masking, task.trim(), TASK_BYTES);
            truncated |= cut_off;
            masked = masked.saturating_add(n);
            out.push_str(&task);
            out.push('\n');
        }
        None => {
            let _ = writeln!(
                out,
                "{}\n(The start of the conversation was not read; this is its title.)",
                session.title
            );
        }
    }

    let results: Vec<String> = input
        .recent
        .iter()
        .filter_map(|item| turn_result(&item.event))
        .map(|r| {
            let (r, cut_off, n) = masked_cut(masking, r.trim(), RESULT_BYTES);
            truncated |= cut_off;
            masked = masked.saturating_add(n);
            format!("- {}", r.replace('\n', "\n  "))
        })
        .collect();
    let results = results
        .get(results.len().saturating_sub(RECENT_RESULTS)..)
        .unwrap_or_default();
    if !results.is_empty() {
        out.push_str("\n## Decisions and results so far\n\nThe last turns ended with:\n\n");
        truncated |= push_within(&mut out, results, RESULTS_BYTES);
    }

    let messages: Vec<String> = input
        .recent
        .iter()
        .filter_map(|item| {
            let (who, text) = match user_text(&item.event) {
                Some(text) => ("User", text.to_owned()),
                None => ("Agent", assistant_text(&item.event)?),
            };
            let (text, cut_off, n) = masked_cut(masking, text.trim(), MESSAGE_BYTES);
            truncated |= cut_off;
            masked = masked.saturating_add(n);
            Some(format!("**{who}:** {}\n", text))
        })
        .collect();
    let messages = messages
        .get(messages.len().saturating_sub(RECENT_MESSAGES)..)
        .unwrap_or_default();
    out.push_str("\n## Recent messages\n\n");
    if messages.is_empty() {
        out.push_str(if input.history_failed {
            "(The history could not be read.)\n"
        } else {
            "(None yet.)\n"
        });
    } else {
        truncated |= push_within(&mut out, messages, MESSAGES_BYTES);
    }

    out.push_str("\n## Changed files\n\n");
    match &input.status {
        Some(status) if status.entries.is_empty() => {
            out.push_str("None: the working tree is clean.\n");
        }
        Some(status) => {
            if let Some(head) = &status.branch.head {
                let _ = writeln!(out, "On branch `{head}`; `git status`:\n");
            }
            let mut lines: Vec<String> = status
                .entries
                .iter()
                .take(MAX_FILES)
                .map(|e| {
                    let code = if e.worktree == GitChange::Unmodified {
                        change_code(e.index)
                    } else {
                        change_code(e.worktree)
                    };
                    match &e.orig_path {
                        Some(orig) => format!("{code} {orig} -> {}", e.path),
                        None => format!("{code} {}", e.path),
                    }
                })
                .collect();
            let mut used = 0;
            lines.retain(|line| {
                used += line.len() + 1;
                used <= FILES_BYTES
            });
            out.push_str("```\n");
            for line in &lines {
                out.push_str(line);
                out.push('\n');
            }
            out.push_str("```\n");
            let left = status.entries.len() - lines.len();
            if left > 0 || status.truncated {
                let _ = writeln!(out, "…and {left} more.");
            }
        }
        None if input.git_failed => out.push_str("(git status failed.)\n"),
        None => out.push_str("(The folder is not a git repository.)\n"),
    }

    out.push_str("\n## Full history\n\n");
    match &input.history_path {
        Some(path) => {
            let _ = writeln!(
                out,
                "The previous agent's own record of the conversation: {path}\nIts format is \
                 internal to {from}; read it as text only if the summary is not enough."
            );
        }
        None => out.push_str("The previous agent's record is not available.\n"),
    }

    // The parts were masked before they were cut; this pass masks the rest (the title,
    // paths, file names) before the whole is cut.
    let (text, cut_off, rest) = masked_cut(masking, &out, MAX_HANDOFF_SUMMARY_BYTES);
    Summary {
        text,
        truncated: truncated || cut_off,
        redacted: masked.saturating_add(rest),
    }
}

/// `sessions.handoff` with `mode: preview`: the summary; nothing is created.
pub(crate) async fn preview(
    handler: &EngineHandler,
    params: &HandoffSession,
) -> Result<HandoffPreview, RpcError> {
    if params
        .text
        .as_ref()
        .is_some_and(|t| t.len() > MAX_HANDOFF_TEXT_BYTES)
    {
        return Err(RpcError::new(
            ErrorCode::TooLarge,
            format!("the text may be at most {MAX_HANDOFF_TEXT_BYTES} bytes"),
        ));
    }
    let session = handler
        .manager
        .session(&params.id)
        .await
        .map_err(sessions_error)?;
    let provider = target_provider(
        handler,
        &session,
        params.to_agent,
        params.to_provider.clone(),
    )
    .await?;
    let mut input = read_history(handler, &session.id).await;
    match handler.git.status(&session.id).await {
        Ok(status) => input.status = Some(status),
        Err(err) if err.code == ErrorCode::NotARepository => {}
        Err(err) => {
            tracing::debug!(error = %err.message, "no git status for a handoff");
            input.git_failed = true;
        }
    }
    input.history_path = match session.transcript_path.clone() {
        Some(path) => Some(path),
        None => handler
            .feed
            .file_of(&session.id)
            .await
            .ok()
            .flatten()
            .map(|p| crate::files::plain_path(&p)),
    };
    let masking = handler.providers.masking();
    let summary = build(masking, &session, params.to_agent, &input);
    // A text of the client's is only looked at, never logged or kept.
    let secret_like = match &params.text {
        Some(text) => masking.outbound(text).1 > 0,
        None => summary.redacted > 0,
    };
    Ok(HandoffPreview {
        provider,
        from: session.id,
        to_agent: params.to_agent,
        text: summary.text,
        truncated: summary.truncated,
        redacted: summary.redacted,
        history_path: input.history_path,
        secret_like,
    })
}

/// The provider of the new session: the one the client named (`to_provider`), or, when
/// it named none, the custom provider of the session handed over, which must run
/// `to_agent`. Nothing is handed over to the agent's own sign-in in silence: a session on
/// a custom provider that cannot go on with `to_agent` is refused with words of
/// [`PROVIDER_REMOVED_WORDS`] or [`PROVIDER_OTHER_AGENT_WORDS`]; to leave the provider
/// the client names the agent's built-in one. `None`: the built-in provider.
pub(crate) async fn target_provider(
    handler: &EngineHandler,
    from: &Session,
    to_agent: AgentKind,
    asked: Option<ProviderId>,
) -> Result<Option<ProviderId>, RpcError> {
    if let Some(asked) = asked {
        if asked == ProviderId::builtin(to_agent) {
            return builtin_destination(handler, to_agent).await;
        }
        return match asked.builtin_agent() {
            Some(_) => Err(RpcError::bad_request(format!(
                "the provider `{asked}` does not run sessions of this agent"
            ))),
            None => {
                let spec = handler
                    .providers
                    .stored(&asked)
                    .await?
                    .ok_or_else(|| RpcError::bad_request(format!("no provider `{asked}`")))?;
                crate::providers::check_runs(&spec, to_agent)?;
                connected(
                    &asked,
                    handler.providers.custom_info(spec).await.state.status,
                )?;
                Ok(Some(asked))
            }
        };
    }
    let Some(carried) = from.provider.clone().filter(ProviderId::is_custom) else {
        return builtin_destination(handler, to_agent).await;
    };
    let leave = ProviderId::builtin(to_agent);
    let Some(spec) = handler.providers.stored(&carried).await? else {
        return Err(RpcError::bad_request(format!(
            "Navak did not hand the session over: {PROVIDER_REMOVED_WORDS} (`{carried}`). \
             Name `to_provider: \"{leave}\"` to hand it over to the agent's own sign-in."
        )));
    };
    if spec.runtime() != to_agent {
        let runs = spec.runtime();
        return Err(RpcError::bad_request(format!(
            "Navak did not hand the session over: {PROVIDER_OTHER_AGENT_WORDS} (`{carried}` \
             runs {runs:?}). Hand it over to {runs:?}, or name `to_provider: \"{leave}\"` \
             to hand it over to the agent's own sign-in."
        )));
    }
    crate::providers::check_runs(&spec, to_agent)?;
    connected(
        &carried,
        handler.providers.custom_info(spec).await.state.status,
    )?;
    Ok(Some(carried))
}

async fn builtin_destination(
    handler: &EngineHandler,
    agent: AgentKind,
) -> Result<Option<ProviderId>, RpcError> {
    if let AgentKind::Other(id) = agent {
        if handler.acp_agents.launch(id.as_str()).is_none() {
            return Err(RpcError::new(
                ErrorCode::Unavailable,
                "the chosen ACP agent cannot start",
            ));
        }
    } else {
        connected(
            &ProviderId::builtin(agent),
            handler.providers.checked_builtin_state(agent).await.status,
        )?;
    }
    Ok(None)
}

fn connected(
    id: &ProviderId,
    status: navak_core::provider::ProviderStatus,
) -> Result<(), RpcError> {
    if status != navak_core::provider::ProviderStatus::Connected {
        return Err(RpcError::new(
            ErrorCode::Unavailable,
            format!("the handoff provider `{id}` cannot start a session ({status:?})"),
        ));
    }
    Ok(())
}

/// Whether a client's handoff id has the accepted form: short and plain, like every
/// client id, and not shaped like a key or token, which a client must not use as one.
fn is_operation_id(masking: &Masking, id: &str) -> bool {
    is_client_message_id(id) && masking.outbound(id).1 == 0
}

/// The permission mode of the new session: never wider than the old one's. Where the two
/// agents have no exact match, the nearest stricter mode; an old session that asked for
/// nothing (Claude Code's `bypassPermissions`, Codex's `full-access`) hands over to the
/// new agent's default, not to its widest mode, and a mode Navak does not know to the
/// strictest one. `None` is the agent's default.
pub(crate) fn handoff_mode(from: AgentKind, mode: Option<&str>, to: AgentKind) -> Option<String> {
    use navak_agents::claude::session::PermissionMode as Claude;
    use navak_agents::codex::Preset as Codex;

    /// What the old session may do without asking, from least to most.
    #[derive(Clone, Copy)]
    enum Reach {
        /// Nothing but reading and planning (Claude Code `plan`).
        Plan,
        /// Asks before edits and commands (Claude Code `default`, Codex `read-only`).
        Ask,
        /// Edits the folder, asks before commands (Claude Code `acceptEdits`).
        Edits,
        /// Edits the folder and runs commands in Codex's sandbox (Codex `auto`).
        SandboxedCommands,
        /// Decides by itself (Claude Code `auto`).
        Classifier,
        /// Asks nothing (Claude Code `bypassPermissions`, Codex `full-access`).
        Everything,
    }

    let reach = match from {
        AgentKind::Claude => match Claude::parse(mode) {
            Ok(Claude::Plan) | Err(_) => Reach::Plan,
            Ok(Claude::Default) => Reach::Ask,
            Ok(Claude::AcceptEdits) => Reach::Edits,
            Ok(Claude::Auto) => Reach::Classifier,
            Ok(Claude::BypassPermissions) => Reach::Everything,
        },
        AgentKind::Codex => match Codex::parse(mode) {
            Ok(Codex::ReadOnly) => Reach::Ask,
            Ok(Codex::Auto) => Reach::SandboxedCommands,
            Ok(Codex::FullAccess) => Reach::Everything,
            // Unknown: the strictest of either agent.
            Err(_) => Reach::Plan,
        },
        // An ACP agent's modes are its own: read as the strictest.
        AgentKind::Other(_) => Reach::Plan,
    };
    let mode = match to {
        AgentKind::Claude => match reach {
            Reach::Plan => Some(Claude::Plan),
            Reach::Ask | Reach::Everything => None,
            Reach::Edits | Reach::SandboxedCommands => Some(Claude::AcceptEdits),
            Reach::Classifier => Some(Claude::Auto),
        }
        .map(|m| m.as_cli_str()),
        AgentKind::Codex => match reach {
            // Codex `auto` runs commands without asking: wider than asking first.
            Reach::Plan | Reach::Ask | Reach::Edits => Some(Codex::ReadOnly),
            Reach::SandboxedCommands | Reach::Classifier | Reach::Everything => None,
        }
        .map(|m| m.as_str()),
        // The ACP agent's own default: Navak knows none of its modes.
        AgentKind::Other(_) => None,
    };
    mode.map(str::to_owned)
}

/// The first message and the newest items, read back through the agent's history.
async fn read_history(handler: &EngineHandler, id: &SessionId) -> SummaryInput {
    let mut input = SummaryInput::default();
    let mut cursor = None;
    let mut scanned = 0;
    let mut first: Option<String> = None;
    let mut from_start = false;
    loop {
        let page = match handler.manager.history_page(id, cursor, PAGE_ITEMS).await {
            Ok(Some(page)) => page,
            Ok(None) => {
                from_start = true;
                break;
            }
            Err(err) => {
                tracing::debug!(%err, "no history for a handoff");
                input.history_failed = true;
                break;
            }
        };
        scanned += page.items.len();
        if let Some(text) = page.items.iter().find_map(|i| user_text(&i.event)) {
            first = Some(text.to_owned());
        }
        if input.recent.len() < RECENT_ITEMS {
            let mut older = page.items;
            older.append(&mut input.recent);
            input.recent = older;
        }
        match page.before {
            None => {
                from_start = true;
                break;
            }
            Some(before) if scanned < MAX_SCANNED_ITEMS => cursor = Some(before),
            Some(_) => break,
        }
    }
    if from_start {
        input.task = first;
    }
    input
}

/// `sessions.handoff` with `mode: create`: the new session of `to_agent` in the same
/// folder, `handoff_from` set, and the confirmed text queued as its first message.
pub(crate) async fn create(
    handler: &EngineHandler,
    params: HandoffSession,
) -> Result<HandoffDone, RpcError> {
    let text = params
        .text
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| RpcError::bad_request("mode create needs the confirmed text"))?;
    if text.len() > MAX_HANDOFF_TEXT_BYTES {
        return Err(RpcError::new(
            ErrorCode::TooLarge,
            format!("the text may be at most {MAX_HANDOFF_TEXT_BYTES} bytes"),
        ));
    }
    // The id itself is never put into an answer or a log.
    let masking = handler.providers.masking();
    let operation = params
        .operation_id
        .filter(|id| is_operation_id(masking, id))
        .ok_or_else(|| {
            RpcError::bad_request(
                "mode create needs operation_id: 1 to 64 letters, digits, '-' or '_', \
                 not shaped like a key or token (a UUID fits)",
            )
        })?;
    let from = handler
        .manager
        .session(&params.id)
        .await
        .map_err(sessions_error)?;
    // An exact repeat returns the original result even after its destination
    // goes offline. New work still checks the destination immediately below.
    let source = from.id.clone();
    let destination = params
        .to_provider
        .clone()
        .or_else(|| from.provider.clone())
        .unwrap_or_else(|| ProviderId::builtin(params.to_agent));
    let op = operation.clone();
    let confirmed = text.clone();
    let agent = params.to_agent;
    if let Some(prior) = handler
        .store
        .call(move |db| db.prior_handoff(&source, &op, agent, &destination, &confirmed))
        .await
        .map_err(store_error)?
    {
        return Ok(HandoffDone {
            session: prior.session,
            item: prior.item,
            already_done: true,
            secret_like: masking.outbound(&text).1 > 0,
        });
    }
    // The old profile when it still exists: the new agent sees the same servers.
    let profile = from
        .mcp_profile
        .clone()
        .filter(|p| handler.mcp.check_profile(p).is_ok())
        .unwrap_or_else(|| handler.mcp.default_profile().to_owned());
    // The title is the old one, or for an untitled session the start of the text; masked
    // either way, also when the user confirmed the text with a key in it.
    let title_source = if from.title.trim().is_empty() {
        text.as_str()
    } else {
        from.title.as_str()
    };
    let provider = target_provider(handler, &from, params.to_agent, params.to_provider).await?;
    // Model and effort are words of the old agent: the new one starts with its own
    // defaults (on a custom provider its main model). The permission mode is carried
    // over, never wider (see `handoff_mode`); Claude on a custom account requires its default.
    let permission_mode = if provider.is_some() && params.to_agent == AgentKind::Claude {
        None
    } else {
        handoff_mode(from.agent, from.permission_mode.as_deref(), params.to_agent)
    };
    let mut new = NewSession {
        provider,
        agent: params.to_agent,
        cwd: from.cwd.clone(),
        title: Some(masking.outbound(title_source).0),
        class: from.class,
        model: None,
        effort: None,
        permission_mode,
        mcp_profile: Some(profile),
    };
    handler.providers.prepare_session(&mut new).await?;
    let secret_like = masking.outbound(&text).1 > 0;
    let made = handler
        .manager
        .create_handoff(new, from.worktree.clone(), from.id.clone(), operation, text)
        .await
        .map_err(sessions_error)?;
    let session = handler
        .manager
        .session(&made.session.id)
        .await
        .map_err(sessions_error)?;
    Ok(HandoffDone {
        session,
        item: made.item,
        already_done: !made.created,
        secret_like,
    })
}

#[cfg(test)]
mod tests {
    use navak_core::event::TurnOutcome;
    use navak_core::model::{ProjectId, SessionClass, SessionOrigin, SessionState};
    use navak_ipc::{GitBranchState, GitStatusEntry};

    use super::*;

    fn session() -> Session {
        Session {
            provider: None,
            id: SessionId("6f1c0d2e-aaaa-bbbb-cccc-000000000001".to_owned()),
            agent: AgentKind::Claude,
            agent_session_id: Some("abc".to_owned()),
            project_id: ProjectId(1),
            cwd: r"C:\src\shop".to_owned(),
            title: "Fix the login form".to_owned(),
            state: SessionState::Asleep,
            class: SessionClass::Interactive,
            origin: SessionOrigin::Navak,
            model: None,
            effort: None,
            permission_mode: None,
            transcript_path: None,
            last_error: None,
            failure: None,
            created_at: 0,
            last_activity_at: 0,
            queued: 0,
            mcp_profile: None,
            custom_title: None,
            pinned: false,
            archived: false,
            unread_since: None,
            worktree: None,
            handoff_from: None,
        }
    }

    fn item(event: AgentEvent) -> FeedItem {
        FeedItem {
            at: None,
            seq: None,
            event,
        }
    }

    fn user(text: &str) -> FeedItem {
        item(AgentEvent::UserMessage {
            id: None,
            text: text.to_owned(),
            truncated: None,
            images: Vec::new(),
        })
    }

    fn agent(text: &str) -> FeedItem {
        item(AgentEvent::AssistantMessage {
            blocks: vec![ContentBlock::Text {
                text: text.to_owned(),
            }],
            parent_tool_use_id: None,
            id: None,
            usage: None,
        })
    }

    fn done(result: &str) -> FeedItem {
        let mut summary: TurnSummary = serde_json::from_value(serde_json::json!({
            "outcome": "completed", "result": null, "terminal_reason": null,
            "duration_ms": 10, "total_cost_usd": null
        }))
        .unwrap();
        summary.outcome = TurnOutcome::Completed;
        summary.result = Some(result.to_owned());
        item(AgentEvent::TurnCompleted(summary))
    }

    fn status(paths: &[(&str, GitChange)]) -> GitStatus {
        GitStatus {
            root: r"C:\src\shop".to_owned(),
            branch: GitBranchState {
                head: Some("main".to_owned()),
                ..GitBranchState::default()
            },
            entries: paths
                .iter()
                .map(|(path, change)| GitStatusEntry {
                    path: (*path).to_owned(),
                    orig_path: None,
                    index: GitChange::Unmodified,
                    worktree: *change,
                })
                .collect(),
            truncated: false,
        }
    }

    /// A feed in which the user and the agent pass keys around, as people do.
    fn sample() -> SummaryInput {
        SummaryInput {
            task: Some(
                "The login form rejects valid users. Fix it. The staging key is \
                 sk-ant-api03-Zx9Yw8Vu7Ts6Rq5Po4Nm3Lk2Ji1Hg0FeDcBa and DB_PASSWORD=Hunter2Hunter2"
                    .to_owned(),
            ),
            recent: vec![
                user("Start with the validator."),
                agent("The validator trims the e-mail twice; I changed src/auth/validate.rs."),
                done(
                    "Validator fixed; tests pass. Used token ghp_TestOnly1TestOnly1TestOnly1TestOnly1 to fetch.",
                ),
                user(
                    "Now the error message. Here is the bot: 123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsawq",
                ),
                agent(
                    "Done. Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJlLXZhbHVlLWxvbmc was in the log; I removed it.",
                ),
                done("Error message reworded."),
            ],
            history_failed: false,
            status: Some(status(&[
                ("src/auth/validate.rs", GitChange::Modified),
                ("src/auth/new_test.rs", GitChange::Untracked),
            ])),
            git_failed: false,
            history_path: Some(r"C:\Users\me\.claude\projects\C--src-shop\abc.jsonl".to_owned()),
        }
    }

    const SECRETS: &[&str] = &[
        "sk-ant-api03-Zx9Yw8Vu7Ts6Rq5Po4Nm3Lk2Ji1Hg0FeDcBa",
        "Hunter2Hunter2",
        "ghp_TestOnly1TestOnly1TestOnly1TestOnly1",
        "AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsawq",
        "eyJhbGciOiJIUzI1NiJ9",
    ];

    #[test]
    fn the_summary_should_carry_the_task_results_messages_files_and_history() {
        let summary = build(
            &Masking::detached(),
            &session(),
            AgentKind::Codex,
            &sample(),
        );
        let text = &summary.text;

        for part in [
            "# Handoff from Claude Code",
            "You are now Codex",
            "## Task\n\nThe login form rejects valid users. Fix it.",
            "## Decisions and results so far",
            "- Error message reworded.",
            "## Recent messages",
            "**User:** Start with the validator.",
            "**Agent:** The validator trims the e-mail twice",
            "## Changed files",
            "M src/auth/validate.rs",
            "? src/auth/new_test.rs",
            r"C:\Users\me\.claude\projects\C--src-shop\abc.jsonl",
            r"Working folder: C:\src\shop",
        ] {
            assert!(text.contains(part), "missing {part:?} in\n{text}");
        }
        assert!(!summary.truncated);
        assert!(text.len() <= MAX_HANDOFF_SUMMARY_BYTES);
    }

    #[test]
    fn the_summary_should_hold_no_value_that_looks_like_a_key() {
        let summary = build(
            &Masking::detached(),
            &session(),
            AgentKind::Codex,
            &sample(),
        );

        for secret in SECRETS {
            assert!(
                !summary.text.contains(secret),
                "{secret} leaked into\n{}",
                summary.text
            );
        }
        assert!(summary.redacted >= 5, "{}", summary.redacted);
        // Masking the summary again finds nothing more.
        assert_eq!(
            Masking::detached().outbound(&summary.text).1,
            0,
            "{}",
            summary.text
        );
    }

    #[test]
    fn a_known_secret_crossing_a_message_cut_should_be_masked_before_the_handoff() {
        let masking = Masking::detached();
        let secret = "orchard blossom on thursday";
        masking.learn(secret);
        let mut input = sample();
        input.task = Some(format!("{} {secret}", "w".repeat(TASK_BYTES - 8)));
        let summary = build(&masking, &session(), AgentKind::Codex, &input);

        assert!(summary.truncated);
        assert!(summary.redacted > 0);
        assert!(!summary.text.contains("orchard"));
    }

    #[test]
    fn a_long_feed_should_be_cut_to_the_limit_keeping_the_newest() {
        let mut input = sample();
        input.task = Some("x".repeat(100_000));
        input.recent = (0..300)
            .flat_map(|n| {
                [
                    user(&format!("question {n} {}", "q".repeat(3000))),
                    done(&format!("answer {n} {}", "a".repeat(3000))),
                ]
            })
            .collect();
        input.status = Some(status(
            &(0..500)
                .map(|n| {
                    (
                        Box::leak(format!("src/f{n}.rs").into_boxed_str()) as &str,
                        GitChange::Modified,
                    )
                })
                .collect::<Vec<_>>(),
        ));

        let summary = build(&Masking::detached(), &session(), AgentKind::Codex, &input);

        assert!(summary.truncated);
        assert!(summary.text.len() <= MAX_HANDOFF_SUMMARY_BYTES);
        assert!(summary.text.contains("question 299"));
        assert!(summary.text.contains("answer 299"));
        assert!(!summary.text.contains("question 0 "));
        assert!(summary.text.contains("more."));
    }

    #[test]
    fn an_unread_start_a_clean_tree_and_no_repository_should_say_so() {
        let mut input = SummaryInput {
            status: Some(status(&[])),
            ..SummaryInput::default()
        };
        let clean = build(&Masking::detached(), &session(), AgentKind::Codex, &input);
        input.status = None;
        let outside = build(&Masking::detached(), &session(), AgentKind::Codex, &input);

        assert!(
            clean
                .text
                .contains("Fix the login form\n(The start of the conversation was not read")
        );
        assert!(clean.text.contains("None: the working tree is clean."));
        assert!(clean.text.contains("(None yet.)"));
        assert!(outside.text.contains("not a git repository"));
        assert!(outside.text.contains("record is not available"));
    }

    /// Whether `text` holds ten or more characters in a row of `secret`.
    fn holds_a_piece_of(text: &str, secret: &str) -> Option<String> {
        (0..=secret.len().saturating_sub(10))
            .filter_map(|i| secret.get(i..i + 10))
            .find(|piece| text.contains(piece))
            .map(str::to_owned)
    }

    #[test]
    fn a_key_cut_by_a_section_budget_should_leave_no_piece_behind() {
        let key = SECRETS[0];
        for kept in [1, 5, 11, 14, 20, 30] {
            // The task is cut so that `kept` characters of the key stay before the `…`.
            let lead = "x".repeat(TASK_BYTES - '…'.len_utf8() - 1 - kept);
            let mut input = sample();
            input.task = Some(format!("{lead} {key} and more after it"));
            let message = "m".repeat(MESSAGE_BYTES - '…'.len_utf8() - 1 - kept);
            input.recent = vec![user(&format!("{message} {key} tail"))];

            let summary = build(&Masking::detached(), &session(), AgentKind::Codex, &input);

            if let Some(piece) = holds_a_piece_of(&summary.text, key) {
                panic!("{piece:?} of the key stayed with {kept} characters kept");
            }
        }
    }

    /// Every mode of either agent handed to either agent: `None` is the new agent's default.
    const MODE_TABLE: &[(AgentKind, Option<&str>, AgentKind, Option<&str>)] = &[
        // Claude Code to Codex: Codex `auto` runs commands without asking, so only a
        // session that decided by itself or asked nothing gets it.
        (
            AgentKind::Claude,
            Some("plan"),
            AgentKind::Codex,
            Some("read-only"),
        ),
        (AgentKind::Claude, None, AgentKind::Codex, Some("read-only")),
        (
            AgentKind::Claude,
            Some("default"),
            AgentKind::Codex,
            Some("read-only"),
        ),
        (
            AgentKind::Claude,
            Some("manual"),
            AgentKind::Codex,
            Some("read-only"),
        ),
        (
            AgentKind::Claude,
            Some("acceptEdits"),
            AgentKind::Codex,
            Some("read-only"),
        ),
        (AgentKind::Claude, Some("auto"), AgentKind::Codex, None),
        (
            AgentKind::Claude,
            Some("bypassPermissions"),
            AgentKind::Codex,
            None,
        ),
        (
            AgentKind::Claude,
            Some("unknown"),
            AgentKind::Codex,
            Some("read-only"),
        ),
        // Codex to Claude Code.
        (AgentKind::Codex, Some("read-only"), AgentKind::Claude, None),
        (
            AgentKind::Codex,
            None,
            AgentKind::Claude,
            Some("acceptEdits"),
        ),
        (
            AgentKind::Codex,
            Some("auto"),
            AgentKind::Claude,
            Some("acceptEdits"),
        ),
        (
            AgentKind::Codex,
            Some("full-access"),
            AgentKind::Claude,
            None,
        ),
        (
            AgentKind::Codex,
            Some("unknown"),
            AgentKind::Claude,
            Some("plan"),
        ),
        // The same agent keeps the mode, except one that asked nothing.
        (
            AgentKind::Claude,
            Some("plan"),
            AgentKind::Claude,
            Some("plan"),
        ),
        (AgentKind::Claude, None, AgentKind::Claude, None),
        (
            AgentKind::Claude,
            Some("acceptEdits"),
            AgentKind::Claude,
            Some("acceptEdits"),
        ),
        (
            AgentKind::Claude,
            Some("auto"),
            AgentKind::Claude,
            Some("auto"),
        ),
        (
            AgentKind::Claude,
            Some("bypassPermissions"),
            AgentKind::Claude,
            None,
        ),
        (
            AgentKind::Codex,
            Some("read-only"),
            AgentKind::Codex,
            Some("read-only"),
        ),
        (AgentKind::Codex, Some("auto"), AgentKind::Codex, None),
        (
            AgentKind::Codex,
            Some("full-access"),
            AgentKind::Codex,
            None,
        ),
        (
            AgentKind::Codex,
            Some("unknown"),
            AgentKind::Codex,
            Some("read-only"),
        ),
    ];

    /// How much a mode lets the agent do without asking, comparable across agents.
    fn reach(agent: AgentKind, mode: Option<&str>) -> u8 {
        match (agent, mode) {
            (AgentKind::Claude, Some("plan")) => 0,
            (AgentKind::Claude, None | Some("default" | "manual")) => 1,
            (AgentKind::Codex, Some("read-only")) => 1,
            (AgentKind::Claude, Some("acceptEdits")) => 2,
            (AgentKind::Codex, None | Some("auto")) => 3,
            (AgentKind::Claude, Some("auto")) => 4,
            (AgentKind::Claude, Some("bypassPermissions")) => 5,
            (AgentKind::Codex, Some("full-access")) => 5,
            _ => 0,
        }
    }

    #[test]
    fn a_handoff_should_never_widen_the_permission_mode() {
        for &(from, mode, to, want) in MODE_TABLE {
            let got = handoff_mode(from, mode, to);
            assert_eq!(got.as_deref(), want, "{from:?} {mode:?} -> {to:?}");
            let source = reach(from, mode).min(4);
            assert!(
                reach(to, got.as_deref()) <= source.max(1),
                "{from:?} {mode:?} -> {to:?} {got:?} is wider"
            );
            if let Some(name) = &got {
                match to {
                    AgentKind::Claude => {
                        assert!(
                            navak_agents::claude::session::PermissionMode::parse(Some(name))
                                .is_ok()
                        );
                    }
                    AgentKind::Codex => {
                        assert!(navak_agents::codex::Preset::parse(Some(name)).is_ok());
                    }
                    AgentKind::Other(_) => panic!("no mode is named for an ACP agent"),
                }
            }
        }
    }

    #[test]
    fn an_operation_id_should_be_short_plain_and_not_shaped_like_a_key() {
        for good in ["op-1", "6f1c0d2e-aaaa-bbbb-cccc-000000000001", "handoff_2"] {
            assert!(is_operation_id(&Masking::detached(), good), "{good}");
        }
        for bad in [
            "",
            "bad id!",
            &"a".repeat(65),
            "ghp_TestOnly1TestOnly1TestOnly1TestOnly1",
            "sk-ant-api03-Zx9Yw8Vu7Ts6Rq5Po4Nm3Lk2Ji1Hg0FeDcBa",
            "AKIAIOSFODNN7EXAMPLE",
        ] {
            assert!(!is_operation_id(&Masking::detached(), bad), "{bad}");
        }
    }

    #[test]
    fn cut_should_keep_whole_characters() {
        let (text, cut_off) = cut("абвгд", 7);
        assert!(cut_off);
        assert_eq!(text, "аб…");
        assert_eq!(cut("abc", 3), ("abc".to_owned(), false));
    }
}

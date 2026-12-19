//! The sender: carries out an approved outbox entry once, checks what came of it and
//! records the outcome.
//!
//! An entry is sent when a person approves it, and at engine start for every entry the
//! previous engine left approved. Entries it left `sending` are not: the outbox fails
//! them as `interrupted` before the sender starts, because whether they went out is
//! unknown.
//!
//! One send, in order:
//! 1. `approved → sending` in one transaction ([`Outbox::begin_sending`]): of two callers
//!    (two approvals, an approval racing the start-up pass) only one gets the entry, the
//!    other does nothing.
//! 2. Checks before anything runs, each failing the entry with its own reason: the entry
//!    names a folder (an entry with neither a folder nor a call of an MCP tool is
//!    refused unsent; a call of an MCP tool takes its own path, see `mcp_outbox`),
//!    the entry names the shell its command was written for, the
//!    folder is an existing absolute folder, and the text, read again by the classifier
//!    with that shell, is still of the approved class with nothing else outward and
//!    nothing unreadable in it.
//!    The owner's tool rules are read again too: an entry a rule denies now fails as
//!    `denied_by_rule`. A command that sends files (`--body-file`, `-d @file`) runs only
//!    while they are what they were when it was held (see `payload`), otherwise it fails as
//!    `target_changed` and the entry records them as they are now. A push is sent only when it is written alone and plainly, and is
//!    checked against where it went when it was held (see `push`): another address, other
//!    commits, other refs on the remote, another repository, or settings of the repository
//!    that could take it elsewhere or run code fail it as `target_changed`, and the entry
//!    shows the new target when there is one.
//! 3. A push runs as the engine's own `git push` of the pinned commits to the pinned refs
//!    and addresses, never as the entry's text. Any other entry's text, exactly as
//!    approved, runs with its shell. Either runs in the entry's folder: no console window,
//!    started suspended inside its own job object so the whole tree can be ended, prompts
//!    for credentials turned off, a time limit over the run and the check after it, and
//!    git kept from running what the repository names (hooks, an ssh program, credential
//!    helpers, signing programs; see `push`). bash reads the text from its stdin, which is
//!    then closed, so the text never stands on a command line nor in a file; PowerShell and
//!    `cmd.exe` still take it on theirs.
//! 4. A push is checked against the remote (`git ls-remote` on every pinned address and
//!    ref, compared with the pinned commits); other classes go by the exit code.
//!
//! A person's retry of a failed entry (`outbox.retry`) takes the same path. A retried push
//! is checked against the remote first, after the checks of step 2: if the remote already
//! holds what would be pushed, the earlier attempt got out after all, and the entry is
//! marked sent without running anything.
//! 5. `sending → sent | failed` with the result: exit code, time, the tail of the output
//!    with secrets masked, how it was checked.
//!
//! The text and the output never reach the engine's log or an error text: only the id,
//! the class, the outcome and the exit code do.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, Read};
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use navak_core::model::Timestamp;
use navak_core::outbox::{
    MAX_OUTBOX_OUTPUT_TAIL_BYTES, OutboxCheck, OutboxEntry, OutboxFailure, OutboxResult,
    OutboxShell,
};
use navak_ipc::ErrorCode;
use navak_outbox::{Class, RuleSet, Shell, Verdict};
use navak_redact::{Lang, LiveRedactor};
use navak_win::pipe_peer::new_agent_job;
use navak_win::spawn::NoWindow as _;
use tokio::sync::mpsc as async_mpsc;

use crate::mcp_outbox::McpSend;
use crate::outbox::Outbox;

/// Raw output kept while a command runs; the stored tail is cut from it after masking.
const RAW_TAIL_BYTES: usize = 32 * 1024;
/// Size of each pipe read and the unit used to bound queued output.
const READ_CHUNK_BYTES: usize = 8 * 1024;
const QUEUED_CHUNKS: usize = RAW_TAIL_BYTES / READ_CHUNK_BYTES;
/// At least this long for the checks before a command runs (reading the repository's
/// settings and where a push goes): on a busy machine they must not fail for lack of time.
const CHECKS_BEFORE_RUN: Duration = Duration::from_secs(60);
/// How long the sender waits for the output pipes to close once the command has ended
/// or was ended.
const DRAIN_WAIT: Duration = Duration::from_secs(5);

/// How approved entries are sent.
#[derive(Debug, Clone)]
pub(crate) struct SendSettings {
    /// The longest a command and the check after it may take.
    pub(crate) timeout: Duration,
    /// Variables added to the environment of every command and check, on top of the
    /// engine's own. Empty in the product; tests isolate git's configuration with it.
    pub(crate) env: Vec<(OsString, OsString)>,
    /// Where the engine makes the git folder of each approved push (`push::PushDir`), in
    /// its own data folder.
    pub(crate) work_dir: PathBuf,
}

/// The sender. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Sender {
    outbox: Outbox,
    rules: Option<Arc<RuleSet>>,
    /// The outbox's known values with the rules and labels in the owner's language; `None`
    /// when the masking rules did not load: then no output is kept at all.
    redactor: Option<Arc<LiveRedactor>>,
    settings: Arc<SendSettings>,
    /// The MCP classifier, read again before an approved call is sent; `None` when it did
    /// not load (approved calls then fail unsent).
    mcp_rules: Option<Arc<navak_outbox::McpRuleSet>>,
    /// The gateway approved MCP calls are sent through; `None` sends none of them.
    mcp: Option<Arc<dyn McpSend>>,
    /// Replies to clients: an approved entry that holds one is sent through them.
    replies: Option<crate::replies::Replies>,
    publications: Option<crate::artifacts::publication::Publications>,
    branches: crate::telegram::Branches,
}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender")
            .field("rules", &self.rules.is_some())
            .field("redactor", &self.redactor.is_some())
            .field("timeout", &self.settings.timeout)
            .finish_non_exhaustive()
    }
}

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl Sender {
    /// A sender with the built-in command and masking rules.
    pub(crate) fn new(outbox: Outbox, settings: SendSettings) -> Self {
        let rules = match RuleSet::builtin() {
            Ok(rules) => Some(Arc::new(rules)),
            Err(err) => {
                tracing::error!(error = %err, "outbox: the command rules did not load; approved commands will fail unread");
                None
            }
        };
        let lang = if sys_locale::get_locale().is_some_and(|l| l.starts_with("ru")) {
            Lang::Ru
        } else {
            Lang::En
        };
        let redactor = outbox.masking().live_in(lang);
        if redactor.is_none() {
            tracing::error!(
                "outbox: the masking rules did not load; no output of sent commands will be kept"
            );
        }
        let mcp_rules = match navak_outbox::McpRuleSet::builtin() {
            Ok(rules) => Some(Arc::new(rules)),
            Err(err) => {
                tracing::error!(error = %err, "outbox: the MCP rules did not load; approved MCP calls will fail unsent");
                None
            }
        };
        // What an engine stopped in the middle of a push left behind goes first.
        push::clear_work_dir(&settings.work_dir);
        // A held push is pinned with the same environment it is sent with.
        outbox.set_git_env(settings.env.clone(), settings.work_dir.clone());
        Self {
            outbox,
            rules,
            redactor,
            settings: Arc::new(settings),
            mcp_rules,
            mcp: None,
            replies: None,
            publications: None,
            branches: Default::default(),
        }
    }

    /// Sends approved entries that hold a reply to a client through `replies`.
    pub(crate) fn with_replies(mut self, replies: Option<crate::replies::Replies>) -> Self {
        self.replies = replies;
        self
    }

    pub(crate) fn with_branches(mut self, branches: crate::telegram::Branches) -> Self {
        self.branches = branches;
        self
    }

    pub(crate) fn with_publications(
        mut self,
        publications: crate::artifacts::publication::Publications,
    ) -> Self {
        self.publications = Some(publications);
        self
    }

    /// Sends approved MCP calls through `mcp`.
    pub(crate) fn with_mcp(mut self, mcp: Arc<dyn McpSend>) -> Self {
        self.mcp = Some(mcp);
        self
    }

    /// Starts sending: every entry approved from now on, and every entry left approved
    /// before. Call after the outbox recovered, so no entry left `sending` is in reach.
    pub(crate) async fn start(&self) {
        let (tx, mut rx) = async_mpsc::unbounded_channel::<String>();
        self.outbox.on_approved(tx.clone());
        match self.outbox.approved_ids().await {
            Ok(ids) => {
                if !ids.is_empty() {
                    tracing::info!(
                        count = ids.len(),
                        "outbox: sending entries approved before the start"
                    );
                }
                for id in ids {
                    // An id queued twice (approved right now as well) is sent once:
                    // `begin_sending` lets one caller through.
                    let _ = tx.send(id);
                }
            }
            Err(err) => {
                tracing::error!(code = ?err.code, "outbox: approved entries could not be read at start");
            }
        }
        let sender = self.clone();
        tokio::spawn(async move {
            while let Some(id) = rx.recv().await {
                let sender = sender.clone();
                tokio::spawn(async move { sender.send(id).await });
            }
        });
    }

    /// Sends one approved entry, if it is still approved; see the module's documentation.
    pub(crate) async fn send(&self, id: String) {
        let started_at = now_ms();
        let clock = Instant::now();
        let entry = match self.outbox.begin_sending(id.clone()).await {
            Ok(entry) => entry,
            Err(err) if matches!(err.code, ErrorCode::Conflict | ErrorCode::NotFound) => {
                tracing::debug!(entry = %id, "outbox: not approved any more; another send has it");
                return;
            }
            Err(err) => {
                tracing::error!(entry = %id, code = ?err.code, "outbox: the entry could not be marked as being sent");
                return;
            }
        };
        if let Some(why) = self.outbox.denied_by_rule(&entry).await {
            // A rule of the owner's, possibly newer than the approval, denies it.
            let result = OutboxResult {
                revision: entry.revision,
                started_at,
                duration_ms: 0,
                exit_code: None,
                output_tail: why,
                output_cut: false,
                check: OutboxCheck::NotChecked,
                sent_id: None,
            };
            self.finish(&id, Some(OutboxFailure::DeniedByRule), Some(result))
                .await;
            return;
        }
        if entry.class == navak_core::outbox::ARTIFACT_PUBLISH_CLASS {
            Box::pin(self.send_publication(&entry, started_at, clock)).await;
            return;
        }
        if let Some(replies) = &self.replies {
            match replies.holds(id.clone()).await {
                Ok(true) => {
                    let sent = Box::pin(replies.send_entry(&entry)).await;
                    let duration_ms =
                        u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let result = sent.result(entry.revision, started_at, duration_ms);
                    self.finish(&id, sent.failure, Some(result)).await;
                    return;
                }
                Ok(false) => {}
                Err(err) => {
                    // Whether it is a reply is unknown: nothing is sent.
                    tracing::error!(entry = %id, code = ?err.code, "outbox: the entry could not be read before sending");
                    self.finish(&id, Some(OutboxFailure::Unsupported), None)
                        .await;
                    return;
                }
            }
        }
        match self.outbox.mcp_call_of(id.clone()).await {
            Ok(Some(call)) => return Box::pin(self.send_mcp(entry, call, started_at, clock)).await,
            Ok(None) => {}
            Err(err) => {
                // Whether it is a call or a command is unknown: nothing is run.
                tracing::error!(entry = %id, code = ?err.code, "outbox: the entry could not be read before sending");
                self.finish(&id, Some(OutboxFailure::Unsupported), None)
                    .await;
                return;
            }
        }
        // In doubt whether this is a retry, check the remote first anyway: the check only
        // ever keeps a push from running, never makes one run.
        let check_remote_first = match self.outbox.was_retried(id.clone()).await {
            Ok(retried) => retried,
            Err(err) => {
                tracing::warn!(entry = %id, code = ?err.code, "outbox: the log of the entry could not be read; checking the remote first");
                true
            }
        };
        let shell = match self.outbox.shell_of(id.clone()).await {
            Ok(shell) => shell,
            Err(err) => {
                tracing::error!(entry = %id, code = ?err.code, "outbox: the shell of the entry could not be read");
                None
            }
        };
        let pin = if entry.class == Class::GitPush.name() {
            match self.outbox.push_pin_of(id.clone()).await {
                Ok(pin) => pin,
                Err(err) => {
                    tracing::error!(entry = %id, code = ?err.code, "outbox: where the push goes could not be read");
                    None
                }
            }
        } else {
            None
        };
        let payload_pin = if pin.is_none() {
            match self.outbox.payload_pin_of(id.clone()).await {
                Ok(pin) => pin,
                Err(err) => {
                    // Read as unrecorded: a command that sends files then does not run.
                    tracing::error!(entry = %id, code = ?err.code, "outbox: the files a command sends could not be read");
                    None
                }
            }
        } else {
            None
        };
        let mut settings = self.settings.clone();
        let branch = if entry.class == Class::GitPush.name() {
            match self
                .outbox
                .telegram_push_dispatch(id.clone(), entry.revision)
                .await
            {
                Ok(navak_store::TelegramPushDispatch::Desktop) => None,
                Ok(navak_store::TelegramPushDispatch::Granted(grant)) => {
                    Arc::make_mut(&mut settings).env.retain(|(key, _)| {
                        !key.to_string_lossy()
                            .eq_ignore_ascii_case("GIT_SSL_NO_VERIFY")
                    });
                    Some(BranchDispatch {
                        grant,
                        policy: self.branches.clone(),
                        outbox: self.outbox.clone(),
                        runtime: tokio::runtime::Handle::current(),
                    })
                }
                Ok(navak_store::TelegramPushDispatch::Denied) | Err(_) => {
                    self.finish(&id, Some(OutboxFailure::DeniedByRule), None)
                        .await;
                    return;
                }
            }
        } else {
            None
        };
        let plan = Plan {
            text: entry.text.clone(),
            class: entry.class.clone(),
            cwd: entry.cwd.clone(),
            shell,
            rules: self.rules.clone(),
            settings,
            branch,
            check_remote_first,
            pin,
            payload_pin,
        };
        let outcome = match tokio::task::spawn_blocking(move || carry_out(&plan)).await {
            Ok(outcome) => outcome,
            Err(err) => {
                tracing::error!(entry = %id, error = %err, "outbox: the send failed inside the engine");
                Outcome::failed(OutboxFailure::SendFailed)
            }
        };
        if let Some(now) = &outcome.repin {
            // The card shows the new target from now on; a retry is checked against it.
            if let Err(err) = self.outbox.repin_push(id.clone(), now).await {
                tracing::error!(entry = %id, code = ?err.code, "outbox: the new target of a push could not be recorded");
            }
        }
        if let Some(now) = outcome.repin_payload.clone() {
            // A retry is checked against the files as they are now.
            if let Err(err) = self.outbox.repin_payload(id.clone(), now).await {
                tracing::error!(entry = %id, code = ?err.code, "outbox: the files a command sends could not be recorded");
            }
        }
        let (output_tail, output_cut) = self.tail(&outcome);
        let result = OutboxResult {
            revision: entry.revision,
            started_at,
            duration_ms: u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX),
            exit_code: outcome.exit_code,
            output_tail,
            output_cut,
            check: outcome.check,
            sent_id: None,
        };
        self.finish(&id, outcome.failure, Some(result)).await;
    }

    async fn send_publication(&self, entry: &OutboxEntry, started_at: Timestamp, clock: Instant) {
        let sent = match &self.publications {
            Some(publications) => publications.send_entry(entry).await,
            None => Err(OutboxFailure::Unsupported),
        };
        let (mut output_tail, mut output_cut) = (String::new(), false);
        let (check, failure) = match sent {
            Ok(url) => {
                if let Some(redactor) = &self.redactor {
                    let masked = redactor.get().redact(&url).text;
                    let (kept, cut) = last_bytes(&masked, MAX_OUTBOX_OUTPUT_TAIL_BYTES);
                    output_tail = kept.to_owned();
                    output_cut = cut;
                } else {
                    output_cut = true;
                }
                (OutboxCheck::UploadAccepted, None)
            }
            Err(failure) => (OutboxCheck::NotChecked, Some(failure)),
        };
        let result = OutboxResult {
            revision: entry.revision,
            started_at,
            duration_ms: u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX),
            exit_code: None,
            check,
            output_tail,
            output_cut,
            sent_id: None,
        };
        self.finish(&entry.id, failure, Some(result)).await;
    }

    /// Sends an approved call of an MCP tool; see `mcp_outbox`.
    async fn send_mcp(
        &self,
        entry: OutboxEntry,
        call: navak_core::outbox::OutboxMcpCall,
        started_at: Timestamp,
        clock: Instant,
    ) {
        let outcome = crate::mcp_outbox::send_approved(
            &entry,
            call,
            self.mcp_rules.as_deref(),
            self.mcp.as_ref(),
            self.settings.timeout,
        )
        .await;
        let result = OutboxResult {
            revision: entry.revision,
            started_at,
            duration_ms: u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX),
            exit_code: None,
            output_tail: outcome.output_tail,
            output_cut: outcome.output_cut,
            check: outcome.check,
            sent_id: outcome.sent_id,
        };
        self.finish(&entry.id, outcome.failure, Some(result)).await;
    }

    /// Records how a send ended.
    async fn finish(&self, id: &str, failure: Option<OutboxFailure>, result: Option<OutboxResult>) {
        match self
            .outbox
            .finish_sending(id.to_owned(), failure.map_or(Ok(()), Err), result)
            .await
        {
            Ok(done) => log_done(&done),
            Err(err) => {
                tracing::error!(entry = %id, code = ?err.code, "outbox: the outcome of a send could not be recorded");
            }
        }
    }

    /// The stored tail: masked, then cut to the limit from the end.
    fn tail(&self, outcome: &Outcome) -> (String, bool) {
        if outcome.output.is_empty() {
            return (String::new(), outcome.prefix_cut || outcome.incomplete);
        }
        let Some(redactor) = &self.redactor else {
            return (String::new(), true);
        };
        let mut raw: &[u8] = &outcome.output;
        if outcome.prefix_cut {
            // The first line was cut in the middle; a secret on it may no longer look
            // like one.
            if let Some(newline) = raw.iter().position(|&b| b == b'\n') {
                raw = &raw[newline + 1..];
            } else {
                raw = &[];
            }
        }
        let text = String::from_utf8_lossy(raw);
        let masked = redactor.get().redact(&text).text;
        let (kept, shortened) = last_bytes(&masked, MAX_OUTBOX_OUTPUT_TAIL_BYTES);
        (
            kept.to_owned(),
            outcome.prefix_cut || outcome.incomplete || shortened,
        )
    }
}

fn log_done(done: &OutboxEntry) {
    let exit_code = done.result.as_ref().and_then(|r| r.exit_code);
    let check = done.result.as_ref().map(|r| r.check);
    match done.failure {
        None => tracing::info!(
            entry = %done.id,
            class = %done.class,
            ?exit_code,
            ?check,
            "outbox: sent"
        ),
        Some(failure) => tracing::warn!(
            entry = %done.id,
            class = %done.class,
            failure = failure.as_str(),
            ?exit_code,
            ?check,
            "outbox: the send failed"
        ),
    }
}

/// The end of `text`, at most `max` bytes, starting on a character boundary; and
/// whether anything was left out.
fn last_bytes(text: &str, max: usize) -> (&str, bool) {
    if text.len() <= max {
        return (text, false);
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (&text[start..], true)
}

/// Everything one send needs, off the async workers.
struct Plan {
    text: String,
    class: String,
    cwd: Option<String>,
    shell: Option<OutboxShell>,
    rules: Option<Arc<RuleSet>>,
    settings: Arc<SendSettings>,
    /// A retry: a push whose result the remote already holds is not run again.
    check_remote_first: bool,
    /// Where a push went when it was held or last shown (`push::PushPin`, as kept).
    pin: Option<String>,
    /// The files any other command sends, as they were when it was held (`payload`).
    payload_pin: Option<String>,
    branch: Option<BranchDispatch>,
}

/// Carries the local approval through the blocking repository and transport checks.
struct BranchDispatch {
    grant: navak_store::TelegramBranchGrant,
    policy: crate::telegram::Branches,
    outbox: Outbox,
    runtime: tokio::runtime::Handle,
}

impl BranchDispatch {
    fn authorize(
        &self,
        pin: &push::PushPin,
        dir: &push::PushDir,
        checks: &Checks<'_>,
    ) -> Option<(OwnerBranch, Vec<push::Setting>, Vec<String>)> {
        let (branch, tip) = self
            .runtime
            .block_on(self.policy.dispatch_target(&self.grant))?;
        let transport = branch.transport_settings(pin)?;
        let args = branch.push_args(
            pin,
            &tip,
            dir,
            checks.settings,
            checks.deadline,
            checks.config,
        )?;
        Some((branch, transport, args))
    }

    fn start(&self, target: OwnerBranch, verdict: &Verdict, pid: u32) -> io::Result<bool> {
        let policy = self.policy.clone();
        let grant = self.grant.clone();
        let masking = self.outbox.masking().clone();
        self.outbox
            .start_telegram_push(&self.grant, verdict, move || {
                if !policy.still_allowed(&grant, &target)
                    || !crate::telegram::Branches::visible(&target, &masking)
                {
                    return Ok(false);
                }
                navak_win::resume_process(pid)
                    .map(|()| true)
                    .map_err(io::Error::other)
            })
    }
}

/// What came of one send.
#[derive(Debug)]
struct Outcome {
    failure: Option<OutboxFailure>,
    exit_code: Option<i32>,
    /// The raw end of the output.
    output: Vec<u8>,
    /// Whether the bounded tail discarded a prefix or a pipe failed to reach EOF.
    prefix_cut: bool,
    incomplete: bool,
    check: OutboxCheck,
    /// A push whose target changed: what the entry shows and is checked against from now on.
    repin: Option<Box<push::PushPin>>,
    /// A command whose files changed: the files as they are now (`payload`).
    repin_payload: Option<String>,
}

impl Outcome {
    /// Failed before anything ran, or without a trace of what did.
    fn failed(failure: OutboxFailure) -> Self {
        Self {
            failure: Some(failure),
            exit_code: None,
            output: Vec::new(),
            prefix_cut: false,
            incomplete: false,
            check: OutboxCheck::NotChecked,
            repin: None,
            repin_payload: None,
        }
    }
}

/// Carries out one entry; see the module's documentation.
fn carry_out(plan: &Plan) -> Outcome {
    let Some(cwd) = plan.cwd.as_deref() else {
        return Outcome::failed(OutboxFailure::Unsupported);
    };
    let shell = match plan.shell {
        Some(OutboxShell::Posix) => Shell::Posix,
        Some(OutboxShell::Cmd) => Shell::Cmd,
        Some(OutboxShell::PowerShell) => Shell::PowerShell,
        Some(OutboxShell::Other) | None => return Outcome::failed(OutboxFailure::ShellUnknown),
    };
    let folder = Path::new(cwd);
    if !folder.is_absolute() || !folder.is_dir() {
        return Outcome::failed(OutboxFailure::FolderMissing);
    }
    let Some(rules) = &plan.rules else {
        return Outcome::failed(OutboxFailure::ClassChanged);
    };
    let verdict = rules.classify(&plan.text, shell);
    if !still_the_approved_class(&verdict, &plan.class) {
        return Outcome::failed(OutboxFailure::ClassChanged);
    }
    let is_push = plan.class == Class::GitPush.name();
    if !is_push
        && let Err((why, now)) = payload::check(&verdict, folder, plan.payload_pin.as_deref())
    {
        let mut outcome = Outcome::failed(OutboxFailure::TargetChanged);
        outcome.output = why.into_bytes();
        outcome.repin_payload = Some(now);
        return outcome;
    }
    // A push is run as the engine's own git, never through a shell.
    let program = if is_push {
        None
    } else {
        // bash reads the text up to the first NUL; anything after it would never be seen.
        if shell == Shell::Posix && plan.text.contains('\0') {
            return Outcome::failed(OutboxFailure::Unsupported);
        }
        match ShellProgram::locate(shell) {
            Some(program) => Some(program),
            None => return Outcome::failed(OutboxFailure::ShellMissing),
        }
    };
    // The checks before the run have their own time; the run and the check after it get
    // the whole limit from when they start.
    let checks_until = Instant::now() + plan.settings.timeout.max(CHECKS_BEFORE_RUN);
    let mut config = push::hardening(&plan.settings, checks_until);
    let mut pin = None;
    let mut approved_args = None;
    let mut approved_target = None;
    if is_push {
        match push::check(
            &verdict,
            &plan.text,
            plan.pin.as_deref(),
            folder,
            &plan.settings,
            checks_until,
            &config,
        ) {
            Ok((pinned, dir)) => {
                config.extend(pinned.settings());
                if let Some(approval) = &plan.branch {
                    let checks = Checks {
                        settings: &plan.settings,
                        deadline: checks_until,
                        config: &config,
                    };
                    let Some((target, secure_transport, args)) =
                        approval.authorize(&pinned, &dir, &checks)
                    else {
                        return Outcome::failed(OutboxFailure::DeniedByRule);
                    };
                    config.extend(secure_transport);
                    approved_args = Some(args);
                    approved_target = Some(target);
                }
                pin = Some((pinned, dir));
            }
            Err(changed) => {
                let mut outcome = Outcome::failed(OutboxFailure::TargetChanged);
                outcome.output = changed.why.into_bytes();
                outcome.repin = changed.now;
                return outcome;
            }
        }
    }
    let deadline = Instant::now() + plan.settings.timeout;
    let checks = Checks {
        settings: &plan.settings,
        deadline,
        config: &config,
    };
    if plan.check_remote_first
        && let Some((pin, dir)) = &pin
        && !pin.dry_run()
        && verify_push(pin, dir, &checks) == OutboxCheck::RemoteMatches
    {
        // The earlier attempt reached the remote after all: pushing again could only
        // repeat it. Nothing runs.
        return Outcome {
            failure: None,
            exit_code: None,
            output: Vec::new(),
            prefix_cut: false,
            incomplete: false,
            check: OutboxCheck::RemoteMatches,
            repin: None,
            repin_payload: None,
        };
    }

    // A push runs in the engine's own git folder; any other text in the entry's folder.
    let (launch, run_in) = match (&pin, &program) {
        (Some((pin, dir)), _) => {
            let mut launch = Launch::git(approved_args.unwrap_or_else(|| pin.args()));
            launch.env = dir.env();
            (launch, dir.path())
        }
        (None, Some(program)) => (program.command(&plan.text), folder),
        (None, None) => return Outcome::failed(OutboxFailure::ShellMissing),
    };
    let resume = |pid| match (&plan.branch, approved_target) {
        (Some(approval), Some(target)) => approval.start(target, &verdict, pid),
        (Some(_), None) => Ok(false),
        (None, _) => navak_win::resume_process(pid)
            .map(|()| true)
            .map_err(io::Error::other),
    };
    let run = match run(&launch, run_in, &plan.settings, deadline, &config, resume) {
        Ok(Some(run)) => run,
        Ok(None) => return Outcome::failed(OutboxFailure::DeniedByRule),
        Err(_) => return Outcome::failed(OutboxFailure::SendFailed),
    };
    let mut outcome = Outcome {
        failure: None,
        exit_code: if run.timed_out { None } else { run.exit_code },
        prefix_cut: run.total > RAW_TAIL_BYTES,
        incomplete: run.incomplete,
        output: run.tail.into_iter().collect(),
        check: OutboxCheck::NotChecked,
        repin: None,
        repin_payload: None,
    };
    if let Some(note) = pin.as_ref().and_then(|(pin, _)| pin.upstream_note()) {
        outcome.output.extend_from_slice(note.as_bytes());
    }
    if run.timed_out {
        outcome.failure = Some(OutboxFailure::TimedOut);
        return outcome;
    }
    if run.exit_code != Some(0) {
        outcome.failure = Some(OutboxFailure::SendFailed);
        return outcome;
    }
    outcome.check = match &pin {
        Some((pin, dir)) if !pin.dry_run() => verify_push(pin, dir, &checks),
        _ => OutboxCheck::ExitCode,
    };
    if outcome.check == OutboxCheck::RemoteDiffers {
        outcome.failure = Some(OutboxFailure::NotVerified);
    }
    outcome
}

/// Whether every part of the command read again is either safe or of the approved class,
/// and at least one is of that class: an edit that made it something else, added another
/// outward action or something unreadable, or took the action out, is refused.
fn still_the_approved_class(verdict: &Verdict, class: &str) -> bool {
    let mut found = false;
    for part in &verdict.parts {
        match &part.class {
            Class::Safe => {}
            // Never run, whatever the entry's class says.
            Class::Unknown => return false,
            other if other.name() == class => found = true,
            _ => return false,
        }
    }
    found
}

/// A shell program and how it takes a command line.
#[derive(Debug, Clone)]
struct ShellProgram {
    path: PathBuf,
    shell: Shell,
}

/// How a command is started.
struct Launch {
    program: PathBuf,
    args: Vec<OsString>,
    /// Appended verbatim after `args` (`cmd.exe` reads its own command line).
    raw: Option<OsString>,
    /// Written to the program's stdin, which is then closed: the text of a bash command
    /// never stands on the command line, which any process of the user can read, nor in a
    /// file.
    stdin: Option<String>,
    /// Variables set after every other (the engine's own git folder of a push).
    env: Vec<(String, String)>,
}

/// What bash runs: the text from stdin, up to the NUL that ends it, then with stdin closed,
/// so a command that reads stdin cannot eat the rest of the text. A text that did not
/// arrive whole (no NUL at its end) is not run at all.
const BASH_READS_STDIN: &str =
    r#"IFS= read -r -d '' navak_text || exit 97; exec 0</dev/null; eval "$navak_text""#;

impl Launch {
    /// The engine's own git with `args`.
    fn git(args: Vec<String>) -> Self {
        Self {
            program: PathBuf::from("git"),
            args: args.into_iter().map(OsString::from).collect(),
            raw: None,
            stdin: None,
            env: Vec::new(),
        }
    }
}

impl ShellProgram {
    fn locate(shell: Shell) -> Option<Self> {
        let path = match shell {
            Shell::Posix => git_bash(),
            Shell::Cmd => cmd_exe(),
            Shell::PowerShell => powershell(),
        }?;
        Some(Self { path, shell })
    }

    fn command(&self, text: &str) -> Launch {
        match self.shell {
            Shell::Posix => Launch {
                program: self.path.clone(),
                args: vec![
                    "--noprofile".into(),
                    "--norc".into(),
                    "-c".into(),
                    BASH_READS_STDIN.into(),
                ],
                raw: None,
                // The NUL marks the end: bash runs nothing of a text that stops short.
                stdin: Some(format!("{text}\0")),
                env: Vec::new(),
            },
            Shell::Cmd => Launch {
                program: self.path.clone(),
                args: vec!["/d".into(), "/s".into(), "/c".into()],
                // `/s` drops the outer quotes and keeps everything between them as typed.
                raw: Some(format!("\"{text}\"").into()),
                stdin: None,
                env: Vec::new(),
            },
            Shell::PowerShell => {
                // Progress records would come out as CLIXML on a redirected stream; the
                // command itself is passed encoded, so no quoting can change it.
                let script = format!("$ProgressPreference = 'SilentlyContinue'\n{text}");
                Launch {
                    program: self.path.clone(),
                    args: vec![
                        "-NoLogo".into(),
                        "-NoProfile".into(),
                        "-NonInteractive".into(),
                        "-EncodedCommand".into(),
                        encode_utf16_base64(&script).into(),
                    ],
                    raw: None,
                    stdin: None,
                    env: Vec::new(),
                }
            }
        }
    }
}

/// The folders of `PATH`.
fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default()
}

/// Git Bash: where Claude Code is told to find it, or next to the `git` on `PATH`, or
/// where Git for Windows installs by default. Never the `bash.exe` of the Windows
/// folder, which is WSL's.
fn git_bash() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CLAUDE_CODE_GIT_BASH_PATH").map(PathBuf::from)
        && path.is_file()
    {
        return Some(path);
    }
    for dir in path_dirs() {
        if !dir.join("git.exe").is_file() {
            continue;
        }
        let mut candidates = vec![dir.join("bash.exe")];
        if let Some(parent) = dir.parent() {
            candidates.push(parent.join("bin").join("bash.exe"));
            if let Some(grand) = parent.parent() {
                candidates.push(grand.join("bin").join("bash.exe"));
            }
        }
        if let Some(found) = candidates.into_iter().find(|c| c.is_file()) {
            return Some(found);
        }
    }
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from)?;
    Some(program_files.join("Git").join("bin").join("bash.exe")).filter(|p| p.is_file())
}

fn system_dir() -> Option<PathBuf> {
    std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .map(|root| PathBuf::from(root).join("System32"))
}

fn cmd_exe() -> Option<PathBuf> {
    system_dir()
        .map(|dir| dir.join("cmd.exe"))
        .filter(|p| p.is_file())
}

/// PowerShell 7 when it is on `PATH`, Windows PowerShell otherwise.
fn powershell() -> Option<PathBuf> {
    path_dirs()
        .into_iter()
        .map(|dir| dir.join("pwsh.exe"))
        .find(|p| p.is_file())
        .or_else(|| {
            system_dir()
                .map(|dir| {
                    dir.join("WindowsPowerShell")
                        .join("v1.0")
                        .join("powershell.exe")
                })
                .filter(|p| p.is_file())
        })
}

/// `-EncodedCommand` wants Base64 of UTF-16LE.
fn encode_utf16_base64(text: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// One finished (or ended) process.
#[derive(Debug, Default)]
struct Run {
    incomplete: bool,
    exit_code: Option<i32>,
    timed_out: bool,
    /// The last [`RAW_TAIL_BYTES`] of stdout and stderr together, in arrival order.
    tail: VecDeque<u8>,
    /// Bytes printed in all.
    total: usize,
}

impl Run {
    // Stop reading at the drain deadline, but keep the bounded backlog already received.
    fn finish_drain(&mut self, rx: &mpsc::Receiver<Message>, mut open: usize) {
        for message in rx.try_iter().take(QUEUED_CHUNKS) {
            match message {
                Message::Chunk(bytes) => self.push(&bytes),
                Message::Closed => open -= 1,
                Message::Exit => {}
            }
        }
        self.incomplete = open != 0;
        if self.incomplete {
            // A missing suffix may cut through a value before it can be masked.
            let complete = self
                .tail
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |n| n + 1);
            self.tail.truncate(complete);
        }
    }

    fn observe_stop(&mut self, exit: Option<&ProcessExit>, deadline: Instant) {
        if let Some(exit) = exit {
            self.exit_code = exit.code;
            self.timed_out |= exit.observed > deadline;
        } else {
            self.timed_out = true;
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.total = self.total.saturating_add(chunk.len());
        self.tail.extend(chunk);
        let over = self.tail.len().saturating_sub(RAW_TAIL_BYTES);
        self.tail.drain(..over);
    }
}

struct ProcessExit {
    observed: Instant,
    code: Option<i32>,
}

enum Message {
    Chunk(Vec<u8>),
    Closed,
    Exit,
}

/// The environment of every command and git the sender starts: no prompt anybody would
/// have to answer, the settings in `config` above every file of git's, only the allowed
/// transports, and no program taken from the folder the command runs in.
fn set_env(command: &mut std::process::Command, settings: &SendSettings, config: &[push::Setting]) {
    // Git reads only what the engine sets: none of the engine's own `GIT_*` variables
    // (`GIT_DIR`, `GIT_SSH_COMMAND`, `GIT_CONFIG_GLOBAL`, `GIT_TRACE`, ...) reaches it.
    for name in inherited_git_vars(std::env::vars_os().map(|(name, _)| name)) {
        command.env_remove(name);
    }
    // Git Credential Manager writes what it does, secrets too, to a file its settings name;
    // the repository's settings could name one.
    command
        .env("GCM_TRACE", "0")
        .env("GCM_TRACE_SECRETS", "0")
        .env("GCM_TRACE_MSAUTH", "0");
    // Nobody is there to answer a prompt: git, Git Credential Manager and ssh fail at once
    // instead of waiting on a console no one sees.
    // No git fetches a missing object from a remote the repository names as its promisor:
    // that fetch would run the transport and programs the repository's settings name.
    command.env("GIT_NO_LAZY_FETCH", "1");
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env("SSH_ASKPASS", "navak-no-askpass")
        .env_remove("GIT_ASK_YESNO");
    for (key, value) in &settings.env {
        command.env(key, value);
    }
    if config.is_empty() {
        return;
    }
    command.env("GIT_CONFIG_COUNT", config.len().to_string());
    for (index, (key, value)) in config.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    command
        .env("GIT_ALLOW_PROTOCOL", push::ALLOWED_PROTOCOLS)
        // `cmd.exe` would otherwise look for `git` in the folder first.
        .env("NoDefaultCurrentDirectoryInExePath", "1");
}

/// The names among `names` of variables git reads (`GIT_*`, in any case).
fn inherited_git_vars(names: impl Iterator<Item = OsString>) -> Vec<OsString> {
    names
        .filter(|name| {
            name.to_str()
                .is_some_and(|n| n.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("GIT_")))
        })
        .collect()
}

/// Runs `launch` in `cwd` until it ends or `deadline` passes; then the whole tree goes.
fn run(
    launch: &Launch,
    cwd: &Path,
    settings: &SendSettings,
    deadline: Instant,
    config: &[push::Setting],
    resume: impl FnOnce(u32) -> io::Result<bool>,
) -> io::Result<Option<Run>> {
    let mut command = navak_win::spawn::command(&launch.program);
    command
        .no_window_with(navak_win::CREATE_SUSPENDED)
        .args(&launch.args)
        .current_dir(cwd)
        .stdin(if launch.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(raw) = &launch.raw {
        command.raw_arg(raw);
    }
    set_env(&mut command, settings, config);
    command.envs(launch.env.iter().map(|(k, v)| (k, v)));
    // Listed as an agent's before the command runs: an agent wrote it.
    let job = new_agent_job(None).map_err(|e| io::Error::other(e.to_string()))?;
    let mut child = command.spawn()?;
    if let Err(err) = job.assign(&child) {
        stop(&mut child);
        return Err(io::Error::other(err.to_string()));
    }
    let started = resume(child.id());
    if !matches!(started, Ok(true)) {
        let _ = job.terminate(1);
        stop(&mut child);
        return started.map(|_| None);
    }

    if let (Some(text), Some(mut stdin)) = (launch.stdin.clone(), child.stdin.take()) {
        // A thread of its own: a text larger than the pipe would block until the shell
        // reads it. Dropping the pipe closes it, which ends the text.
        thread::spawn(move || {
            use std::io::Write as _;
            let _ = stdin.write_all(text.as_bytes());
        });
    }
    Ok(Some(collect_child(child, &job, deadline)))
}

fn next_output(
    rx: &mpsc::Receiver<Message>,
    deadline: Instant,
) -> Result<Message, mpsc::RecvTimeoutError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(mpsc::RecvTimeoutError::Timeout);
    }
    rx.recv_timeout(remaining)
}

/// Observe a running job through its deadline, then drain its pipes for a bounded interval.
fn collect_child(mut child: Child, job: &navak_win::Job, deadline: Instant) -> Run {
    // A slow reader must not accumulate more than one additional tail in the channel.
    let (tx, rx) = mpsc::sync_channel::<Message>(QUEUED_CHUNKS);
    let mut open = 0;
    if let Some(stdout) = child.stdout.take() {
        spawn_reader(stdout, tx.clone());
        open += 1;
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_reader(stderr, tx.clone());
        open += 1;
    }
    // An exit observed in time must keep its result even if output fills the channel.
    let completion = Arc::new(std::sync::OnceLock::new());
    let watcher = Arc::clone(&completion);
    thread::spawn(move || {
        let code = child.wait().ok().and_then(|status| status.code());
        let _ = watcher.set(ProcessExit {
            observed: Instant::now(),
            code,
        });
        let _ = tx.send(Message::Exit);
    });

    let mut run = Run::default();
    let mut exited = false;
    // After the end (or the kill) the pipes get a short while to close.
    let mut drain_until: Option<Instant> = None;
    while !(exited && open == 0) {
        let until = drain_until.unwrap_or(deadline);
        match next_output(&rx, until) {
            Ok(Message::Chunk(bytes)) => {
                run.push(&bytes);
                continue;
            }
            Ok(Message::Closed) => {
                open -= 1;
                continue;
            }
            Ok(Message::Exit) => {}
            Err(mpsc::RecvTimeoutError::Timeout) if drain_until.is_some() => {
                run.finish_drain(&rx, open);
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let exit = completion.get();
        exited = exit.is_some();
        run.observe_stop(exit, deadline);
        if drain_until.is_none() {
            // Descendants must not keep the pipes open after exit or timeout.
            let _ = job.terminate(1);
            drain_until = Some(Instant::now() + DRAIN_WAIT);
        }
    }
    run
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn spawn_reader(mut source: impl Read + Send + 'static, tx: mpsc::SyncSender<Message>) {
    thread::spawn(move || {
        let mut buf = vec![0_u8; READ_CHUNK_BYTES];
        loop {
            match source.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Message::Chunk(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = tx.send(Message::Closed);
    });
}

/// One ref the push was to leave on the remote: the local object it should point at,
/// or none for a deleted ref.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Expected {
    remote_ref: String,
    object: Option<String>,
}

/// What the checks of a push run git with.
struct Checks<'a> {
    settings: &'a SendSettings,
    deadline: Instant,
    /// The settings above every file of git's ([`push::hardening`] and the pin).
    config: &'a [push::Setting],
}

/// Compares every address the push was held to with what it was to leave there, from the
/// engine's own git folder. Anything that cannot be read is [`OutboxCheck::NotChecked`],
/// not a failure: the push itself said it succeeded.
fn verify_push(pin: &push::PushPin, dir: &push::PushDir, checks: &Checks<'_>) -> OutboxCheck {
    let expected: Vec<Expected> = pin
        .expected()
        .into_iter()
        .map(|(remote_ref, object)| Expected {
            remote_ref,
            object: Some(object),
        })
        .collect();
    let env = dir.env();
    let mut check = OutboxCheck::RemoteMatches;
    for args in pin.listings() {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let listed = git_output_in(
            &args,
            dir.path(),
            checks.settings,
            checks.deadline,
            checks.config,
            &env,
        )
        .filter(|(code, _)| *code == 0);
        let Some((_, listed)) = listed else {
            return OutboxCheck::NotChecked;
        };
        if compare_remote(&expected, &listed) != OutboxCheck::RemoteMatches {
            check = OutboxCheck::RemoteDiffers;
        }
    }
    check
}

/// Whether `git ls-remote` output shows every expected ref as expected.
fn compare_remote(expected: &[Expected], listed: &str) -> OutboxCheck {
    let found = |name: &str| {
        listed.lines().find_map(|line| {
            let (object, reference) = line.split_once('\t')?;
            (reference.trim() == name).then(|| object.trim().to_owned())
        })
    };
    let all = expected.iter().all(|e| found(&e.remote_ref) == e.object);
    if all {
        OutboxCheck::RemoteMatches
    } else {
        OutboxCheck::RemoteDiffers
    }
}

/// Runs git with `args` in `cwd`, with `config` above every file of git's; its exit code and
/// stdout, none when it could not run or did not end in time.
fn git_output(
    args: &[&str],
    cwd: &Path,
    settings: &SendSettings,
    deadline: Instant,
    config: &[push::Setting],
) -> Option<(i32, String)> {
    git_output_in(args, cwd, settings, deadline, config, &[])
}

/// As [`git_output`], with `env` set after everything else.
fn git_output_in(
    args: &[&str],
    cwd: &Path,
    settings: &SendSettings,
    deadline: Instant,
    config: &[push::Setting],
    env: &[(String, String)],
) -> Option<(i32, String)> {
    let mut launch = Launch::git(args.iter().map(|a| (*a).to_owned()).collect());
    launch.env = env.to_vec();
    // Only stdout is wanted; stderr goes to a pipe that is read and dropped.
    run_stdout(&launch, cwd, settings, deadline, config)
}

/// As [`run`], keeping stdout only.
fn run_stdout(
    launch: &Launch,
    cwd: &Path,
    settings: &SendSettings,
    deadline: Instant,
    config: &[push::Setting],
) -> Option<(i32, String)> {
    let mut command = navak_win::spawn::command(&launch.program);
    command
        .args(&launch.args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    set_env(&mut command, settings, config);
    command.envs(launch.env.iter().map(|(k, v)| (k, v)));
    command.no_window_with(navak_win::CREATE_SUSPENDED);
    let job = new_agent_job(None).ok()?;
    let mut child = command.spawn().ok()?;
    if job.assign(&child).is_err() || navak_win::resume_process(child.id()).is_err() {
        let _ = job.terminate(1);
        stop(&mut child);
        return None;
    }
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel::<Option<(i32, String)>>();
    thread::spawn(move || {
        let mut text = String::new();
        let mut limited = stdout.take(1024 * 1024);
        let read = limited.read_to_string(&mut text).is_ok();
        let code = child.wait().ok().and_then(|s| s.code());
        let _ = tx.send(code.filter(|_| read).map(|code| (code, text)));
    });
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        Err(_) => {
            let _ = job.terminate(1);
            None
        }
    }
}

pub(crate) mod payload;
mod push;

pub(crate) use push::{OwnerBranch, OwnerPush, VerifiedOwner};
pub(crate) use push::{PushPin, UNPINNED, pin_command};

/// Whether `text` is a push the engine could send as written ([`push::target_of`]): why
/// not otherwise.
pub(crate) fn push_target(verdict: &Verdict, text: &str) -> Result<(), String> {
    push::target_of(verdict, text).map(|_| ())
}

#[cfg(test)]
mod tests;

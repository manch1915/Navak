//! `reviews.*`: the review of a session's diff by two agents.
//!
//! `reviews.estimate` reads the diff through `navak-git` (bounded by
//! [`navak_ipc::MAX_REVIEW_DIFF_BYTES`]) and keeps a small estimate in memory for
//! [`REVIEW_ESTIMATE_TTL_SECONDS`]: the session, the agents, the target and a hash of the
//! diff, never the diff itself. `reviews.start` with that estimate's id reads the diff
//! again, refuses it when it changed, stores the run and runs it in the background:
//!
//! 1. agent A looks for findings (a one-shot, read-only turn; see
//!    [`navak_sessions::run_oneshot`]);
//! 2. agent B gives a verdict on each and adds what A missed;
//! 3. agent A gives a verdict on what B added (only when B added something and A has
//!    not failed).
//!
//! Answers are read strictly ([`navak_core::review_run`]); findings, verdicts and what
//! was dropped are stored as each step ends, and `review.progress` / `review.done`
//! follow the run. One agent failing leaves a partial report with a note; both failing
//! a failed one. `reviews.cancel` aborts the run's task, which drops the agent's
//! process: its job object kills the whole tree.
//!
//! The engine masks the diff and peer findings with the current registered values and
//! secret rules before each submission. It masks replies before truncation and storage.
//! Neither the diff nor any finding is written to the journal: only ids, counts and
//! kinds of failures.
//!
//! Nothing is held while no review runs and no estimate is fresh.

mod selection;

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::hash::{Hash as _, Hasher as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use navak_core::model::{SessionId, Timestamp};
use navak_core::review_run::{
    FindingStatus, MAX_FINDINGS_PER_AGENT, NewFinding, NoteKind, ParseError, ParsedAnswer,
    ReviewDiff, ReviewFinding, ReviewNote, ReviewReport, ReviewRun, ReviewSide, ReviewStage,
    ReviewState, findings_schema, parse_findings_masked, parse_verdicts_masked, verdicts_schema,
};
use navak_ipc::{
    DEFAULT_REVIEW_TIMEOUT_SECONDS, ErrorCode, Event, EventBus, ModelsSource,
    REVIEW_ESTIMATE_TTL_SECONDS, REVIEW_TIMEOUT_SECONDS, ReviewEstimate, ReviewEstimateQuery,
    ReviewList, ReviewProgress, ReviewStarted, ReviewsQuery, RpcError,
};
use navak_providers::net::ReviewError;
use navak_sessions::{
    AgentSpawner, OneShot, OneShotError, OneShotReply, ProcessHold, SessionManager,
};
use navak_store::{NewReviewRun, Store, StoredVerdict};
use tokio::task::JoinHandle;

use crate::git::GitOps;
use crate::handler::{sessions_error, store_error};
use crate::models::Models;
use crate::providers::Providers;
use crate::providers::launch::ReviewLaunch;
use crate::secrets::Masking;
use selection::Reviewers;

/// Reviews running at once in one engine; another start is refused.
pub(crate) const MAX_RUNNING_REVIEWS: usize = 2;
/// Estimates kept at once; the oldest goes first.
const MAX_ESTIMATES: usize = 32;
/// Longest answer of one agent's turn, in bytes.
const MAX_ANSWER_BYTES: usize = 128 * 1024;
/// Runs listed when the client names no limit.
const DEFAULT_LIST_LIMIT: u32 = 20;
/// Characters of each prompt besides the diff and the findings, roughly.
const PROMPT_CHARS: u64 = 2_000;
/// Characters of the findings shown in a verdict round, roughly.
const FINDINGS_CHARS: u64 = 4_000;
/// Tokens an agent writes per turn, roughly.
const ANSWER_TOKENS: u64 = 2_000;

/// What an estimate keeps until it is started or goes stale.
#[derive(Debug, Clone)]
struct Estimate {
    session_id: SessionId,
    target: ReviewDiff,
    base: Option<String>,
    reviewers: Reviewers,
    timeout: Duration,
    /// A hash of the diff: a start refuses a diff that changed since.
    fingerprint: u64,
    made: Instant,
}

/// Reviews for the engine. Cheap to clone.
#[derive(Clone)]
pub(crate) struct ReviewOps {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ReviewOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewOps").finish_non_exhaustive()
    }
}

struct Inner {
    manager: SessionManager,
    store: Store,
    git: GitOps,
    bus: EventBus,
    spawner: Arc<dyn AgentSpawner>,
    providers: Providers,
    models: Arc<Models>,
    estimates: Mutex<HashMap<String, Estimate>>,
    running: Mutex<HashMap<String, JoinHandle<()>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Plain map operations: a panic cannot leave them half done.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn fingerprint(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Rough tokens of a run: three turns that read the prompt and the diff (the verdict
/// rounds also the findings) and write an answer. Four characters make a token.
pub(crate) fn approx_tokens(diff_chars: u64) -> u64 {
    let read = |extra: u64| diff_chars.saturating_add(PROMPT_CHARS + extra) / 4;
    read(0)
        .saturating_add(read(FINDINGS_CHARS).saturating_mul(2))
        .saturating_add(ANSWER_TOKENS * 3)
}

impl ReviewOps {
    pub(crate) fn new(
        manager: SessionManager,
        store: Store,
        git: GitOps,
        bus: EventBus,
        spawner: Arc<dyn AgentSpawner>,
        providers: Providers,
        models: Arc<Models>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                manager,
                store,
                git,
                bus,
                spawner,
                providers,
                models,
                estimates: Mutex::new(HashMap::new()),
                running: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// At engine start: runs a previous engine left running end cancelled.
    pub(crate) async fn recover(&self) {
        let at = now_ms();
        match self
            .inner
            .store
            .call(move |db| db.cancel_running_reviews(at))
            .await
        {
            Ok(0) => {}
            Ok(n) => tracing::info!(
                reviews = n,
                "reviews of a previous engine ended as cancelled"
            ),
            Err(err) => tracing::warn!(%err, "could not end the reviews of a previous engine"),
        }
    }

    /// `reviews.estimate`.
    pub(crate) async fn estimate(
        &self,
        query: ReviewEstimateQuery,
    ) -> Result<ReviewEstimate, RpcError> {
        let timeout_seconds = query
            .timeout_seconds
            .unwrap_or(DEFAULT_REVIEW_TIMEOUT_SECONDS);
        if !REVIEW_TIMEOUT_SECONDS.contains(&timeout_seconds) {
            return Err(RpcError::bad_request(format!(
                "timeout_seconds must be {} to {}",
                REVIEW_TIMEOUT_SECONDS.start(),
                REVIEW_TIMEOUT_SECONDS.end()
            )));
        }
        let session = self
            .inner
            .manager
            .session(&query.session_id)
            .await
            .map_err(sessions_error)?;
        let mut catalog = self.inner.providers.list().await?;
        for info in &mut catalog.providers {
            if let Some(agent) = info.id.builtin_agent() {
                info.state = self.inner.providers.checked_builtin_state(agent).await;
            }
        }
        let mut reviewers = selection::select(
            &session.effective_provider(),
            session.model.as_deref(),
            &query,
            &catalog.providers,
        )?;
        let target = query.target.unwrap_or_default();
        let diff = self
            .inner
            .git
            .review_diff(&session.id, target, query.base)
            .await?;
        for reviewer in [&mut reviewers.a, &mut reviewers.b] {
            if reviewer.provider.is_custom() {
                let spec = catalog
                    .providers
                    .iter()
                    .find(|p| p.id == reviewer.provider)
                    .and_then(|p| p.spec.as_deref())
                    .ok_or_else(|| {
                        RpcError::new(
                            ErrorCode::Unavailable,
                            "the custom review provider is unavailable",
                        )
                    })?;
                reviewer.binding = Some(
                    self.inner
                        .providers
                        .bind_review(spec)
                        .await
                        .map_err(|e| RpcError::new(ErrorCode::Unavailable, e))?,
                );
            }
        }
        if let Some(info) = catalog
            .providers
            .iter()
            .find(|p| p.id == reviewers.a.provider && p.id.is_custom())
        {
            if reviewers.a.model.is_none() {
                reviewers.a.model.clone_from(&info.default_model);
            }
            if reviewers.need_models() {
                reviewers.choose_models(&info.models);
            }
        }
        if let Some(info) = catalog
            .providers
            .iter()
            .find(|p| p.id == reviewers.b.provider && p.id.is_custom())
            && reviewers.b.model.is_none()
        {
            reviewers.b.model.clone_from(&info.default_model);
        }
        if reviewers.need_models() && !reviewers.a.provider.is_custom() {
            let list = self.inner.models.list(reviewers.a.agent).await?;
            // Only an account's own list establishes which models it can use.
            reviewers.choose_models(if list.source == ModelsSource::Cli {
                &list.models
            } else {
                &[]
            });
        }
        let diff_chars = u64::try_from(diff.text.chars().count()).unwrap_or(u64::MAX);
        let redacted = self.inner.providers.masking().outbound(&diff.text).1;
        let estimate_id = uuid::Uuid::new_v4().to_string();
        let expires_at = now_ms().saturating_add(i64::from(REVIEW_ESTIMATE_TTL_SECONDS) * 1000);
        {
            let mut estimates = lock(&self.inner.estimates);
            let ttl = Duration::from_secs(u64::from(REVIEW_ESTIMATE_TTL_SECONDS));
            estimates.retain(|_, e| e.made.elapsed() < ttl);
            while estimates.len() >= MAX_ESTIMATES {
                let oldest = estimates
                    .iter()
                    .min_by_key(|(_, e)| e.made)
                    .map(|(id, _)| id.clone());
                match oldest {
                    Some(id) => estimates.remove(&id),
                    None => break,
                };
            }
            estimates.insert(
                estimate_id.clone(),
                Estimate {
                    session_id: session.id.clone(),
                    target,
                    base: diff.base.clone(),
                    reviewers: reviewers.clone(),
                    timeout: Duration::from_secs(u64::from(timeout_seconds)),
                    fingerprint: fingerprint(&diff.text),
                    made: Instant::now(),
                },
            );
        }
        tracing::debug!(files = diff.files.len(), diff_chars, "review estimated");
        Ok(ReviewEstimate {
            provider: Some(reviewers.providers()),
            estimate_id,
            session_id: session.id,
            target,
            base: diff.base,
            agent_a: reviewers.a.agent,
            agent_b: reviewers.b.agent,
            files: u32::try_from(diff.files.len()).unwrap_or(u32::MAX),
            diff_chars,
            turns: 3,
            approx_tokens: approx_tokens(diff_chars),
            timeout_seconds,
            redacted,
            expires_at,
        })
    }

    /// `reviews.start`.
    pub(crate) async fn start(&self, estimate_id: String) -> Result<ReviewStarted, RpcError> {
        if !crate::handler::is_client_message_id(&estimate_id) {
            return Err(RpcError::bad_request(
                "estimate_id is not one the engine gave",
            ));
        }
        // A start repeated for the same estimate finds the first run, also after the
        // estimate went stale or the engine restarted.
        let key = estimate_id.clone();
        if let Some(run) = self
            .inner
            .store
            .call(move |db| db.review_run_of_estimate(&key))
            .await
            .map_err(store_error)?
        {
            return Ok(ReviewStarted {
                run,
                already_started: true,
            });
        }
        let ttl = Duration::from_secs(u64::from(REVIEW_ESTIMATE_TTL_SECONDS));
        let estimate = lock(&self.inner.estimates)
            .get(&estimate_id)
            .filter(|e| e.made.elapsed() < ttl)
            .cloned()
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::NotFound,
                    "no such estimate, or it went stale: ask for a new one with reviews.estimate",
                )
            })?;
        if lock(&self.inner.running).len() >= MAX_RUNNING_REVIEWS {
            return Err(RpcError::new(
                ErrorCode::LimitReached,
                format!("{MAX_RUNNING_REVIEWS} reviews run already; wait for one or cancel it"),
            ));
        }
        let diff = self
            .inner
            .git
            .review_diff(&estimate.session_id, estimate.target, estimate.base.clone())
            .await?;
        if fingerprint(&diff.text) != estimate.fingerprint {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "the diff changed since the estimate: ask for a new one",
            ));
        }
        // Start only on the accounts the user saw in the estimate.
        self.review_launch(&estimate.reviewers, None).await?;
        let new = NewReviewRun {
            providers: Some(estimate.reviewers.providers()),
            id: uuid::Uuid::new_v4().to_string(),
            session_id: estimate.session_id.clone(),
            estimate_id: estimate_id.clone(),
            target: estimate.target,
            base: estimate.base.clone(),
            agent_a: estimate.reviewers.a.agent,
            agent_b: estimate.reviewers.b.agent,
            files: u32::try_from(diff.files.len()).unwrap_or(u32::MAX),
            diff_chars: u64::try_from(diff.text.chars().count()).unwrap_or(u64::MAX),
            created_at: now_ms(),
        };
        // The estimate id is unique in the table: of two starts of one estimate that
        // both got here, the second finds the first's run.
        let (run, created) = {
            let store = self.inner.store.clone();
            store
                .call(move |db| db.create_review_run(&new))
                .await
                .map_err(store_error)?
        };
        if !created {
            return Ok(ReviewStarted {
                run,
                already_started: true,
            });
        }
        lock(&self.inner.estimates).remove(&estimate_id);
        let plan = Plan {
            run_id: run.id.clone(),
            session_id: run.session_id.clone(),
            dir: diff.dir,
            diff: diff.text,
            files: diff.files.into_iter().collect(),
            reviewers: estimate.reviewers,
            timeout: estimate.timeout,
        };
        self.publish_progress(&run.id, &run.session_id, ReviewStage::Find, 0);
        tracing::info!(run = %run.id, files = run.files, "review started");
        let ops = self.clone();
        let id = run.id.clone();
        // The task is registered before it can finish and unregister itself.
        let mut running = lock(&self.inner.running);
        let task = tokio::spawn(async move { ops.run(plan).await });
        running.insert(id, task);
        drop(running);
        Ok(ReviewStarted {
            run,
            already_started: false,
        })
    }

    /// `reviews.get`.
    pub(crate) async fn get(&self, id: String) -> Result<ReviewReport, RpcError> {
        let masking = self.inner.providers.masking().clone();
        self.inner
            .store
            .call(move |db| {
                let run = db.review_run(&id)?;
                let mut findings = db.review_findings(&id)?;
                mask_findings(&mut findings, &masking);
                Ok(ReviewReport { run, findings })
            })
            .await
            .map_err(store_error)
    }

    /// `reviews.list`.
    pub(crate) async fn list(&self, query: ReviewsQuery) -> Result<ReviewList, RpcError> {
        let limit = query.limit.unwrap_or(DEFAULT_LIST_LIMIT) as usize;
        let session = query.session_id;
        let runs = self
            .inner
            .store
            .call(move |db| db.review_runs(session.as_ref(), limit))
            .await
            .map_err(store_error)?;
        Ok(ReviewList { runs })
    }

    /// `reviews.cancel`: the run's task is aborted, its agent's process tree killed.
    /// A run that already ended is returned as it is.
    pub(crate) async fn cancel(&self, id: String) -> Result<ReviewRun, RpcError> {
        let task = lock(&self.inner.running).remove(&id);
        let had_task = task.is_some();
        if let Some(task) = task {
            task.abort();
            // Wait until the run's future, and with it the agent's process, is gone.
            let _ = task.await;
        }
        let key = id.clone();
        let at = now_ms();
        let (run, ended) = self
            .inner
            .store
            .call(move |db| db.finish_review_run(&key, ReviewState::Cancelled, at))
            .await
            .map_err(store_error)?;
        if ended {
            tracing::info!(run = %id, had_task, "review cancelled");
            self.publish_done(&run);
        }
        Ok(run)
    }

    /// At engine stop: every running review ends cancelled.
    pub(crate) async fn cancel_all(&self) {
        let ids: Vec<String> = lock(&self.inner.running).keys().cloned().collect();
        for id in ids {
            if let Err(err) = self.cancel(id).await {
                tracing::warn!(error = %err.message, "could not cancel a review at stop");
            }
        }
    }

    fn publish_progress(&self, run_id: &str, session_id: &SessionId, stage: ReviewStage, n: u32) {
        self.inner
            .bus
            .publish(&Event::ReviewProgress(ReviewProgress {
                run_id: run_id.to_owned(),
                session_id: session_id.clone(),
                stage,
                findings: n,
            }));
    }

    fn publish_done(&self, run: &ReviewRun) {
        self.inner.bus.publish(&Event::ReviewDone {
            run: Box::new(run.clone()),
        });
    }

    /// The whole run; ends it with its state and unregisters its task.
    async fn run(self, plan: Plan) {
        let state = match self.rounds(&plan).await {
            Ok(state) => state,
            Err(err) => {
                // The store failed under the run (the session was deleted, or the
                // database is gone): nothing more can be kept.
                tracing::warn!(run = %plan.run_id, error = %err.message, "a review stopped");
                ReviewState::Failed
            }
        };
        lock(&self.inner.running).remove(&plan.run_id);
        let id = plan.run_id.clone();
        let at = now_ms();
        match self
            .inner
            .store
            .call(move |db| db.finish_review_run(&id, state, at))
            .await
        {
            Ok((run, true)) => {
                tracing::info!(
                    run = %run.id,
                    state = ?run.state,
                    findings = run.findings,
                    confirmed = run.confirmed,
                    "review ended"
                );
                self.publish_done(&run);
            }
            Ok((_, false)) => {}
            Err(err) => tracing::warn!(run = %plan.run_id, %err, "could not end a review"),
        }
    }

    /// Rechecks the estimate's pair and prepares the selected side to receive a diff.
    async fn review_launch(
        &self,
        pair: &Reviewers,
        side: Option<&selection::Reviewer>,
    ) -> Result<(ReviewLaunch, Option<ProcessHold>), RpcError> {
        for reviewer in [&pair.a, &pair.b] {
            if reviewer.provider.is_custom() {
                if reviewer.binding.is_none() {
                    return Err(RpcError::new(
                        ErrorCode::Unavailable,
                        "no confirmed account for this review",
                    ));
                }
            } else {
                selection::check_connected(
                    &reviewer.provider,
                    self.inner
                        .providers
                        .checked_builtin_state(reviewer.agent)
                        .await
                        .status,
                )?;
            }
        }
        let chosen = side
            .filter(|r| r.provider.is_custom())
            .map(|r| {
                r.model
                    .as_deref()
                    .map(|model| (&r.provider, model))
                    .ok_or_else(|| RpcError::bad_request("the custom reviewer needs a model"))
            })
            .transpose()?;
        self.inner
            .providers
            .review_launch([pair.a.binding.as_ref(), pair.b.binding.as_ref()], chosen)
            .await
            .map_err(|e| RpcError::new(ErrorCode::Unavailable, e))
    }

    /// Runs one agent's turn and reads its answer with `parse`.
    async fn turn(
        &self,
        plan: &Plan,
        side: ReviewSide,
        stage: ReviewStage,
        prompt: impl FnOnce(&str, &str) -> String,
        schema: serde_json::Value,
        parse: impl FnOnce(&str) -> Result<ParsedAnswer, ParseError>,
    ) -> Turn {
        let reviewer = match side {
            ReviewSide::A => &plan.reviewers.a,
            ReviewSide::B => &plan.reviewers.b,
        };
        let note = |kind, count| ReviewNote {
            side,
            stage,
            kind,
            count,
        };
        let Ok((provider, hold)) = self.review_launch(&plan.reviewers, Some(reviewer)).await else {
            return Turn::Failed(vec![note(NoteKind::AgentFailed, 1)]);
        };
        let rules = match &provider {
            ReviewLaunch::Cli(None) => RULES,
            _ => DIFF_ONLY_RULES,
        };
        let prepare =
            |diff: String| prompt(&self.inner.providers.masking().outbound(&diff).0, rules);
        let reply = match provider {
            ReviewLaunch::Responses(request) => request
                .send(
                    prepare(plan.diff.clone()),
                    schema,
                    plan.timeout,
                    MAX_ANSWER_BYTES,
                    move || drop(hold),
                )
                .await
                .map(|text| OneShotReply {
                    text,
                    refused_requests: 0,
                })
                .map_err(|error| match error {
                    ReviewError::TimedOut => NoteKind::TimedOut,
                    ReviewError::TooLarge => NoteKind::TooLarge,
                    ReviewError::Incompatible => NoteKind::ProviderIncompatible,
                    ReviewError::Route | ReviewError::Request => NoteKind::AgentFailed,
                }),
            ReviewLaunch::Cli(provider) => OneShot {
                agent: reviewer.agent,
                cwd: plan.dir.clone(),
                prompt: plan.diff.clone(),
                output_schema: Some(schema),
                model: reviewer.model.clone(),
                max_output_bytes: MAX_ANSWER_BYTES,
                timeout: plan.timeout,
                provider,
            }
            .run_with_hold(self.inner.spawner.as_ref(), hold, prepare)
            .await
            .map_err(|error| match error {
                OneShotError::TimedOut(_) => NoteKind::TimedOut,
                OneShotError::TooLarge(_) => NoteKind::TooLarge,
                _ => NoteKind::AgentFailed,
            }),
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(kind) => {
                // Only the kind: an agent's error may quote what it read.
                tracing::info!(run = %plan.run_id, ?side, ?kind, "a review agent gave no answer");
                return Turn::Failed(vec![note(kind, 1)]);
            }
        };
        let mut notes = Vec::new();
        if reply.refused_requests > 0 {
            notes.push(note(NoteKind::RequestsRefused, reply.refused_requests));
        }
        match parse(&reply.text) {
            Ok(parsed) => {
                notes.extend(parsed.notes.iter().map(|(kind, n)| note(*kind, *n)));
                Turn::Answered(parsed, notes)
            }
            Err(_) => {
                tracing::info!(run = %plan.run_id, ?side, "a review agent's answer could not be read");
                notes.push(note(NoteKind::Unparsable, 1));
                Turn::Failed(notes)
            }
        }
    }

    /// Round 1 and round 2 (both halves); the state the run ends with.
    async fn rounds(&self, plan: &Plan) -> Result<ReviewState, RpcError> {
        // Round 1: agent A finds.
        let files = &plan.files;
        let masking = self.inner.providers.masking();
        let mask = |value: &str| masking.outbound(value).0;
        let first = self
            .turn(
                plan,
                ReviewSide::A,
                ReviewStage::Find,
                find_prompt,
                findings_schema(),
                |text| parse_findings_masked(text, files, &mask),
            )
            .await;
        let (a_failed, a_findings) = match first {
            Turn::Answered(parsed, notes) => {
                self.notes(plan, notes).await?;
                (false, numbered(ReviewSide::A, parsed.findings))
            }
            Turn::Failed(notes) => {
                self.notes(plan, notes).await?;
                (true, Vec::new())
            }
        };
        if !self.add_findings(plan, &a_findings).await? {
            return Ok(ReviewState::Cancelled);
        }

        // Round 2: agent B gives verdicts and adds.
        if !self
            .stage(plan, ReviewStage::Verify, a_findings.len())
            .await?
        {
            return Ok(ReviewState::Cancelled);
        }
        let shown: Vec<String> = a_findings.iter().map(|f| f.id.clone()).collect();
        let second = self
            .turn(
                plan,
                ReviewSide::B,
                ReviewStage::Verify,
                |diff, rules| verify_prompt(diff, rules, &a_findings, true, masking),
                verdicts_schema(true),
                |text| parse_verdicts_masked(text, &shown, true, files, &mask),
            )
            .await;
        let (b_failed, b_findings) = match second {
            Turn::Answered(parsed, notes) => {
                self.notes(plan, notes).await?;
                if !self.verdicts(plan, &parsed).await? {
                    return Ok(ReviewState::Cancelled);
                }
                (false, numbered(ReviewSide::B, parsed.findings))
            }
            Turn::Failed(notes) => {
                self.notes(plan, notes).await?;
                (true, Vec::new())
            }
        };
        if !self.add_findings(plan, &b_findings).await? {
            return Ok(ReviewState::Cancelled);
        }

        // Round 2, second half: agent A gives verdicts on what B added.
        let mut a_failed_again = false;
        if !b_findings.is_empty() && !a_failed {
            let total = a_findings.len() + b_findings.len();
            if !self.stage(plan, ReviewStage::VerifyAdded, total).await? {
                return Ok(ReviewState::Cancelled);
            }
            let shown: Vec<String> = b_findings.iter().map(|f| f.id.clone()).collect();
            let third = self
                .turn(
                    plan,
                    ReviewSide::A,
                    ReviewStage::VerifyAdded,
                    |diff, rules| verify_prompt(diff, rules, &b_findings, false, masking),
                    verdicts_schema(false),
                    |text| parse_verdicts_masked(text, &shown, false, files, &mask),
                )
                .await;
            match third {
                Turn::Answered(parsed, notes) => {
                    self.notes(plan, notes).await?;
                    if !self.verdicts(plan, &parsed).await? {
                        return Ok(ReviewState::Cancelled);
                    }
                }
                Turn::Failed(notes) => {
                    self.notes(plan, notes).await?;
                    a_failed_again = true;
                }
            }
        }
        Ok(match (a_failed, b_failed) {
            (true, true) => ReviewState::Failed,
            (false, false) if !a_failed_again => ReviewState::Done,
            _ => ReviewState::Partial,
        })
    }

    async fn stage(
        &self,
        plan: &Plan,
        stage: ReviewStage,
        findings: usize,
    ) -> Result<bool, RpcError> {
        let id = plan.run_id.clone();
        let running = self
            .inner
            .store
            .call(move |db| db.set_review_stage(&id, stage))
            .await
            .map_err(store_error)?;
        if running {
            let n = u32::try_from(findings).unwrap_or(u32::MAX);
            self.publish_progress(&plan.run_id, &plan.session_id, stage, n);
        }
        Ok(running)
    }

    async fn notes(&self, plan: &Plan, notes: Vec<ReviewNote>) -> Result<(), RpcError> {
        let id = plan.run_id.clone();
        self.inner
            .store
            .call(move |db| db.add_review_notes(&id, &notes))
            .await
            .map_err(store_error)
    }

    async fn add_findings(
        &self,
        plan: &Plan,
        findings: &[ReviewFinding],
    ) -> Result<bool, RpcError> {
        if findings.is_empty() {
            return Ok(true);
        }
        let id = plan.run_id.clone();
        let masking = self.inner.providers.masking().clone();
        let mut findings = findings.to_vec();
        self.inner
            .store
            .call(move |db| {
                mask_findings(&mut findings, &masking);
                db.add_review_findings(&id, &findings)
            })
            .await
            .map_err(store_error)
    }

    async fn verdicts(&self, plan: &Plan, parsed: &ParsedAnswer) -> Result<bool, RpcError> {
        let masking = self.inner.providers.masking().clone();
        let mut verdicts: Vec<StoredVerdict> = parsed
            .verdicts
            .iter()
            .map(|v| StoredVerdict {
                finding_id: v.finding_id.clone(),
                verdict: v.verdict,
                evidence: v.evidence.clone(),
            })
            .collect();
        let id = plan.run_id.clone();
        self.inner
            .store
            .call(move |db| {
                for verdict in &mut verdicts {
                    verdict.evidence = masking.outbound(&verdict.evidence).0;
                }
                db.set_review_verdicts(&id, &verdicts)
            })
            .await
            .map_err(store_error)
    }
}

/// What a running review works with; dropped with its task.
struct Plan {
    run_id: String,
    session_id: SessionId,
    dir: PathBuf,
    /// The original diff, masked afresh for each prompt. Never persisted.
    diff: String,
    files: HashSet<String>,
    reviewers: Reviewers,
    timeout: Duration,
}

/// What one agent's turn gave.
enum Turn {
    Answered(ParsedAnswer, Vec<ReviewNote>),
    Failed(Vec<ReviewNote>),
}

/// Assigns stable per-side ids to the findings already masked by the parser.
fn numbered(side: ReviewSide, findings: Vec<NewFinding>) -> Vec<ReviewFinding> {
    let prefix = match side {
        ReviewSide::A => 'A',
        ReviewSide::B => 'B',
    };
    findings
        .into_iter()
        .take(MAX_FINDINGS_PER_AGENT)
        .zip(1..)
        .map(|(finding, n)| ReviewFinding {
            id: format!("{prefix}{n}"),
            side,
            file: finding.file,
            line: finding.line,
            severity: finding.severity,
            scenario: finding.scenario,
            reproduce: finding.reproduce,
            verdict: None,
            evidence: None,
            status: FindingStatus::Unchecked,
            needs_check: true,
        })
        .collect()
}

/// Apply any secrets learned since parsing or since the report was written.
fn mask_findings(findings: &mut [ReviewFinding], masking: &Masking) {
    for finding in findings {
        for text in [
            &mut finding.file,
            &mut finding.scenario,
            &mut finding.reproduce,
        ]
        .into_iter()
        .chain(finding.evidence.iter_mut())
        {
            *text = masking.outbound(text).0;
        }
    }
}

/// The diff inside a fence no line of it can close.
fn fenced_diff(diff: &str) -> String {
    let mut fence = "```".to_owned();
    while diff.contains(&fence) {
        fence.push('`');
    }
    format!("{fence}diff\n{diff}{fence}\n")
}

const RULES: &str = "You are reviewing a change to the code in the current folder. You may read \
any file there to understand it; change nothing, and do not run anything that writes or \
reaches the network. Values that look like secrets were replaced with [redacted].";

const DIFF_ONLY_RULES: &str = "Review only the supplied diff and findings. Tools are disabled. Values that look like secrets were replaced with [redacted].";

const FINDING_FORM: &str = r#"{"id": "1", "file": "<path as in the diff>", "line": <line number in the file as it is now>, "severity": "critical|high|medium|low", "scenario": "<what goes wrong, and when>", "reproduce": "<how to see it happen>"}"#;

/// Round 1's prompt.
fn find_prompt(diff: &str, rules: &str) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "Review step: find\n\n{rules}\n\nFind real defects this change brings: wrong \
         behaviour, lost or exposed data, races, broken error handling, security holes. \
         Leave out style and taste. Only files of the diff count.\n\nAnswer with one JSON \
         object and nothing else:\n{{\"findings\": [{FINDING_FORM}]}}\nAn empty list is a \
         good answer when there is nothing. At most {MAX_FINDINGS_PER_AGENT} findings, the \
         most severe first.\n\nThe diff:\n"
    );
    out.push_str(&fenced_diff(diff));
    out
}

/// A verdict round's prompt: `findings` are the other agent's; with `add`, the agent
/// also adds what was missed.
fn verify_prompt(
    diff: &str,
    rules: &str,
    findings: &[ReviewFinding],
    add: bool,
    masking: &Masking,
) -> String {
    let step = if add { "verify" } else { "verify-added" };
    let shown: Vec<serde_json::Value> = findings
        .iter()
        .map(|f| {
            serde_json::json!({
                "id": f.id, "file": masking.outbound(&f.file).0, "line": f.line, "severity": f.severity,
                "scenario": masking.outbound(&f.scenario).0, "reproduce": masking.outbound(&f.reproduce).0,
            })
        })
        .collect();
    let shown = serde_json::to_string_pretty(&shown).unwrap_or_else(|_| "[]".to_owned());
    let mut out = String::new();
    let _ = write!(
        out,
        "Review step: {step}\n\n{rules}\n\nAnother reviewer reported the findings below about \
         this change. Check each against the code and give a verdict: VALID (it holds), \
         INVALID (it does not) or UNCLEAR (the code does not tell). Give evidence for each: \
         a file:line and what the code there does. INVALID needs evidence; without it, it \
         counts as UNCLEAR.\n\n"
    );
    if add {
        let _ = write!(
            out,
            "Then add real defects of this change the other reviewer missed, in the same \
             form. Answer with one JSON object and nothing else:\n{{\"verdicts\": \
             [{{\"finding_id\": \"A1\", \"verdict\": \"VALID|INVALID|UNCLEAR\", \"evidence\": \
             \"<file:line, what the code does>\"}}], \"findings\": [{FINDING_FORM}]}}\nAt most \
             {MAX_FINDINGS_PER_AGENT} new findings; an empty list is a good answer.\n\n"
        );
    } else {
        out.push_str(
            "Answer with one JSON object and nothing else:\n{\"verdicts\": [{\"finding_id\": \
             \"B1\", \"verdict\": \"VALID|INVALID|UNCLEAR\", \"evidence\": \"<file:line, what \
             the code does>\"}]}\n\n",
        );
    }
    let _ = write!(out, "The findings:\n{shown}\n\nThe diff:\n");
    out.push_str(&fenced_diff(diff));
    out
}

#[cfg(test)]
mod tests {
    use navak_core::review_run::Severity;

    use super::*;

    #[test]
    fn prompts_should_name_their_step_and_carry_the_diff_in_a_fence_it_cannot_close() {
        let diff = "+let a = 1;\n+```\n";
        let masking = Masking::detached();
        let finding = numbered(
            ReviewSide::A,
            vec![NewFinding {
                file: "src/lib.rs".to_owned(),
                line: 2,
                severity: Severity::Low,
                scenario: "s".to_owned(),
                reproduce: "r".to_owned(),
            }],
        );

        let find = find_prompt(diff, RULES);
        let verify = verify_prompt(diff, RULES, &finding, true, &masking);
        let added = verify_prompt(diff, RULES, &finding, false, &masking);

        assert!(find.starts_with("Review step: find\n"));
        assert!(verify.starts_with("Review step: verify\n"));
        assert!(added.starts_with("Review step: verify-added\n"));
        assert!(
            find.contains("````diff\n+let a = 1;\n+```\n````\n"),
            "{find}"
        );
        assert!(verify.contains("\"id\": \"A1\""), "{verify}");
        assert!(verify.contains("\"findings\""));
        assert!(!added.contains("Then add"));
    }

    #[test]
    fn findings_should_be_numbered_per_side_with_secrets_masked() {
        let key = "ghp_TestOnly1TestOnly1TestOnly1TestOnly1";
        let mut found = numbered(
            ReviewSide::B,
            (0..MAX_FINDINGS_PER_AGENT + 3)
                .map(|n| NewFinding {
                    file: "a.rs".to_owned(),
                    line: 1,
                    severity: Severity::High,
                    scenario: format!("token {key} leaks {n}"),
                    reproduce: "r".to_owned(),
                })
                .collect(),
        );
        mask_findings(&mut found, &Masking::detached());

        assert_eq!(found.len(), MAX_FINDINGS_PER_AGENT);
        assert_eq!((found[0].id.as_str(), found[1].id.as_str()), ("B1", "B2"));
        assert!(found.iter().all(|f| !f.scenario.contains(key)));
    }

    #[test]
    fn findings_should_mask_decoded_secrets_before_the_output_length_limit() {
        let masking = Masking::detached();
        let value = "moonlit\"crater-cabin";
        masking.learn(value);
        let body = serde_json::json!({"findings":[{
            "file":"a.rs","id":"1","line":1,"severity":"high",
            "scenario":format!("{} {value}", "x".repeat(navak_core::review_run::MAX_FINDING_TEXT_BYTES - 12)),
            "reproduce":value
        }]}).to_string();
        let parsed = parse_findings_masked(&body, &HashSet::from(["a.rs".to_owned()]), &|s| {
            masking.outbound(s).0
        })
        .unwrap();
        assert!(parsed.findings[0].scenario.ends_with("[redacted]"));
        assert_eq!(parsed.findings[0].reproduce, "[redacted]");
    }

    #[test]
    fn the_estimate_should_grow_with_the_diff() {
        let small = approx_tokens(1_000);
        let large = approx_tokens(100_000);

        assert!(small > 0 && large > small);
        // Three readings of the diff, a token per four characters.
        assert!(large - small >= 3 * 99_000 / 4 - 3);
    }
}

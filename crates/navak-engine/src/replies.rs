//! Replies to clients: the `replies.*` methods and the one send of an approved reply.
//!
//! The steps and their rules are `navak_pipeline`'s ([`ReplyRun`]); this module keeps runs
//! in the database, publishes `reply.changed` and joins the pipeline to the outbox:
//!
//! 1. `replies.start` proposes a run from the owner's draft.
//! 2. `replies.advance` takes the owner's steps: check the facts, proofread, edit, approve.
//! 3. Approval puts the text in the outbox as a `message` entry. Nothing leaves here.
//! 4. Only when the owner approves that entry does the outbox's sender call
//!    [`Replies::send_entry`]: the idempotency key is reserved, the text goes to the
//!    channel once, and the channel is read to see that it left once.
//!
//! Configured Slack replies use the same profiled gateway as the session.
//!
//! The text and the recipient never reach the log: only ids and stages do.

mod delivery;
mod transport;

use delivery::Prepared;
use navak_pipeline::{ChannelError, DeliveryChannel, FoundMessage, LookupQuery};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use transport::Channels;

use navak_core::model::{SessionId, Timestamp};
use navak_core::outbox::{
    NewOutboxEntry, OutboxCheck, OutboxEntry, OutboxFailure, OutboxResult, TextSource,
};
use navak_ipc::{
    ErrorCode, Event, ReplyAction, ReplyDraft, ReplyFact, ReplyStep, ReplyView, RpcError,
};
use navak_pipeline::{
    Actor, Delivery, DeliveryProblem, Digest, Draft, Duplicate, Fact, IdempotencyKey,
    PipelineTemplate, Proofread, ReplyRun, RunError, SavedRun, SendLedger, SendOutcome, Sensitive,
    Stage, StepId, UnknownReason,
};
use navak_store::{Db, Store, StoredReply};

use crate::handler::store_error;
use crate::outbox::Outbox;

type Publish = Arc<dyn Fn(&Event) + Send + Sync>;

/// The outbox class of an approved reply.
pub(crate) const REPLY_CLASS: &str = "message";

/// The ledger of sent keys over the database, used on the database thread.
struct DbLedger<'a>(&'a mut Db);

impl SendLedger for DbLedger<'_> {
    fn reserve(
        &mut self,
        key: &IdempotencyKey,
        now: u64,
        window_secs: u64,
    ) -> Result<(), Duplicate> {
        match self.0.reserve_reply_key(&key.to_hex(), now, window_secs) {
            Ok(None) => Ok(()),
            Ok(Some(first_at)) => Err(Duplicate { first_at }),
            // A key that cannot be recorded is not sent: refusing is the safe side.
            Err(err) => {
                tracing::error!(error = %err, "replies: the sent key could not be recorded");
                Err(Duplicate { first_at: now })
            }
        }
    }

    fn release(&mut self, key: &IdempotencyKey) {
        if let Err(err) = self.0.release_reply_key(&key.to_hex()) {
            tracing::error!(error = %err, "replies: the sent key could not be released");
        }
    }
}

/// Replies for the engine. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Replies {
    store: Store,
    outbox: Outbox,
    template: Arc<PipelineTemplate>,
    publish: Publish,
    channels: Option<Channels>,
    telegram: Option<delivery::OwnerChannel>,
}

impl std::fmt::Debug for Replies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replies")
            .field("channel", &self.channels.is_some())
            .finish_non_exhaustive()
    }
}

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn run_error(err: &RunError) -> RpcError {
    let code = match err {
        RunError::Incomplete(_) | RunError::StepsMissing(_) => ErrorCode::BadRequest,
        _ => ErrorCode::Conflict,
    };
    RpcError::new(code, err.to_string())
}

fn not_found(id: &str) -> RpcError {
    RpcError::not_found(format!("no reply {id}"))
}

fn stage_name(stage: Stage) -> (&'static str, Option<&'static str>) {
    match stage {
        Stage::Draft => ("draft", None),
        Stage::Approved => ("approved", None),
        Stage::Sending => ("sending", None),
        Stage::Sent => ("sent", None),
        Stage::OutcomeUnknown => ("outcome_unknown", None),
        Stage::Verified => ("verified", None),
        Stage::DeliveryFailed(problem) => (
            "delivery_failed",
            Some(match problem {
                DeliveryProblem::NotFound => "not_found",
                DeliveryProblem::PossibleDuplicate { .. } => "possible_duplicate",
                DeliveryProblem::IdMismatch => "id_mismatch",
            }),
        ),
        Stage::VerifyUnknown(reason) => (
            "verify_unknown",
            Some(match reason {
                UnknownReason::ChannelUnavailable => "channel_unavailable",
                UnknownReason::NoSentId => "no_sent_id",
                UnknownReason::ChannelGaveNoId => "channel_gave_no_id",
            }),
        ),
    }
}

/// The protocol's view of a run.
fn view(stored: &StoredReply, run: &ReplyRun, template: &PipelineTemplate) -> ReplyView {
    let (stage, problem) = stage_name(run.stage());
    ReplyView {
        id: stored.id.clone(),
        session_id: stored.session_id.clone(),
        stage: stage.to_owned(),
        problem: problem.map(str::to_owned),
        revision: run.revision(),
        digest: run.digest().to_hex(),
        channel: run.channel().to_owned(),
        recipient: run.recipient().expose().to_owned(),
        thread: run.thread().map(str::to_owned),
        language: run.language().to_owned(),
        text: run.text().expose().to_owned(),
        translation_ru: run.translation_ru().map(|t| t.expose().to_owned()),
        facts: run
            .facts()
            .iter()
            .map(|f| ReplyFact {
                claim: f.claim.expose().to_owned(),
                source: f.source.clone(),
            })
            .collect(),
        proofread_notes: run.proofread().map(|p| p.notes.expose().to_owned()),
        steps: StepId::ALL
            .into_iter()
            .map(|step| ReplyStep {
                id: step.as_str().to_owned(),
                required: template.requires(step),
                done: run.is_done(step),
            })
            .collect(),
        outbox_id: stored.outbox_id.clone(),
        sent_id: run.sent_id().map(str::to_owned),
        created_at: stored.created_at,
        updated_at: stored.updated_at,
    }
}

fn draft_of(draft: ReplyDraft) -> Draft {
    Draft {
        channel: draft.channel,
        recipient: Sensitive::new(draft.recipient),
        thread: draft.thread,
        language: draft.language,
        text: Sensitive::new(draft.text),
        translation_ru: draft.translation_ru.map(Sensitive::new),
        facts: draft
            .facts
            .into_iter()
            .map(|f| Fact {
                claim: Sensitive::new(f.claim),
                source: f.source,
            })
            .collect(),
        proofread: draft.proofread_notes.map(|notes| Proofread {
            notes: Sensitive::new(notes),
        }),
    }
}

/// A stored run, read back.
fn load(stored: &StoredReply, template: &PipelineTemplate) -> Result<ReplyRun, RpcError> {
    let saved: SavedRun = serde_json::from_str(&stored.data)
        .map_err(|err| RpcError::internal(format!("reply {} does not read: {err}", stored.id)))?;
    Ok(ReplyRun::restore(template, saved))
}

fn save_data(run: &ReplyRun) -> Result<String, RpcError> {
    serde_json::to_string(&run.to_saved()).map_err(|err| RpcError::internal(err.to_string()))
}

/// What a send of a reply came to, for the outbox entry.
pub(crate) struct ReplySent {
    pub(crate) failure: Option<OutboxFailure>,
    pub(crate) note: String,
    pub(crate) check: OutboxCheck,
    pub(crate) sent_id: Option<String>,
}

impl ReplySent {
    fn failed(failure: OutboxFailure, note: &str) -> Self {
        Self {
            failure: Some(failure),
            note: note.to_owned(),
            check: OutboxCheck::NotChecked,
            sent_id: None,
        }
    }

    /// The result the outbox entry keeps.
    pub(crate) fn result(
        &self,
        revision: u32,
        started_at: Timestamp,
        duration_ms: u64,
    ) -> OutboxResult {
        OutboxResult {
            revision,
            started_at,
            duration_ms,
            exit_code: None,
            output_tail: self.note.clone(),
            output_cut: false,
            check: self.check,
            sent_id: self.sent_id.clone(),
        }
    }
}

impl Replies {
    /// Replies on `store`, put in `outbox` once approved, with the built-in pipeline.
    pub(crate) fn new(store: Store, outbox: Outbox, publish: Publish) -> Result<Self, String> {
        let template = PipelineTemplate::builtin_reply().map_err(|err| err.to_string())?;
        Ok(Self {
            store,
            outbox,
            template: Arc::new(template),
            publish,
            channels: None,
            telegram: None,
        })
    }

    pub(crate) fn with_channels(
        mut self,
        config_dir: &Path,
        gateway: Arc<navak_mcp::Gateway>,
        profile: &str,
        rules: crate::tool_rules::ToolRules,
        timeout: Duration,
    ) -> Self {
        self.channels = Some(Channels::new(
            config_dir,
            gateway,
            profile,
            self.store.clone(),
            rules,
            timeout,
        ));
        self
    }

    pub(crate) fn with_telegram(
        mut self,
        handle: tokio::sync::watch::Receiver<Option<navak_telegram::ServiceHandle>>,
        rules: crate::tool_rules::ToolRules,
    ) -> Self {
        self.telegram = Some(delivery::OwnerChannel { handle, rules });
        self
    }

    fn emit(&self, view: &ReplyView) {
        (self.publish)(&Event::ReplyChanged(Box::new(view.clone())));
    }

    async fn stored(&self, id: String) -> Result<StoredReply, RpcError> {
        let lookup = id.clone();
        self.store
            .call(move |db| db.reply(&lookup))
            .await
            .map_err(store_error)?
            .ok_or_else(|| not_found(&id))
    }

    async fn save(&self, stored: StoredReply) -> Result<StoredReply, RpcError> {
        let saved = stored.clone();
        self.store
            .call(move |db| db.save_reply(&saved))
            .await
            .map_err(store_error)?;
        Ok(stored)
    }

    /// `replies.start`.
    pub(crate) async fn start(
        &self,
        session_id: SessionId,
        draft: ReplyDraft,
    ) -> Result<ReplyView, RpcError> {
        let run = ReplyRun::propose(&self.template, draft_of(draft), now_secs())
            .map_err(|err| run_error(&err))?;
        let now = now_ms();
        let stored = self
            .save(StoredReply {
                id: uuid::Uuid::new_v4().to_string(),
                session_id,
                outbox_id: None,
                data: save_data(&run)?,
                created_at: now,
                updated_at: now,
            })
            .await?;
        tracing::info!(reply = %stored.id, "replies: started");
        let view = view(&stored, &run, &self.template);
        self.emit(&view);
        Ok(view)
    }

    /// `replies.get`.
    pub(crate) async fn get(&self, id: String) -> Result<ReplyView, RpcError> {
        let stored = self.stored(id).await?;
        let run = load(&stored, &self.template)?;
        Ok(view(&stored, &run, &self.template))
    }

    /// `replies.list`.
    pub(crate) async fn list(
        &self,
        session: Option<SessionId>,
    ) -> Result<Vec<ReplyView>, RpcError> {
        let rows = self
            .store
            .call(move |db| db.replies(session.as_ref()))
            .await
            .map_err(store_error)?;
        rows.iter()
            .map(|stored| Ok(view(stored, &load(stored, &self.template)?, &self.template)))
            .collect()
    }

    /// `replies.advance`. Approval puts the text in the outbox, where it waits for the
    /// owner's approval of the send.
    pub(crate) async fn advance(
        &self,
        id: String,
        action: ReplyAction,
    ) -> Result<ReplyView, RpcError> {
        let mut stored = self.stored(id).await?;
        let mut run = load(&stored, &self.template)?;
        let now = now_secs();
        let approving = matches!(action, ReplyAction::Approve { .. });
        match action {
            ReplyAction::CheckFacts => run.owner_check_facts(Actor::Owner, now),
            ReplyAction::Proofread { notes } => run.mark_proofread(Sensitive::new(notes), now),
            ReplyAction::Edit {
                text,
                translation_ru,
            } => run.edit(
                Sensitive::new(text),
                translation_ru.map(Sensitive::new),
                now,
            ),
            ReplyAction::Approve { digest } => {
                let shown = Digest::from_hex(digest.trim())
                    .ok_or_else(|| RpcError::bad_request("the digest does not read"))?;
                run.approve(Actor::Owner, shown, now)
            }
        }
        .map_err(|err| run_error(&err))?;
        let previous = std::mem::replace(&mut stored.data, save_data(&run)?);
        stored.updated_at = now_ms();
        if approving {
            stored.outbox_id = Some(self.hold(&stored, &run, previous).await?);
        } else {
            let saved = stored.clone();
            if !self
                .store
                .call(move |db| db.advance_reply(&saved, &previous))
                .await
                .map_err(store_error)?
            {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "the reply changed during this step",
                ));
            }
        }
        let view = view(&stored, &run, &self.template);
        self.emit(&view);
        Ok(view)
    }

    /// Puts the approved text in the outbox; the key names the reply and its revision, so
    /// approving the same revision again finds the same entry.
    async fn hold(
        &self,
        stored: &StoredReply,
        run: &ReplyRun,
        previous: String,
    ) -> Result<String, RpcError> {
        let prepared = self.prepare(&stored.session_id, run).await?;
        let (recipient, pin) = prepared.map_or_else(
            || (run.recipient().expose().to_owned(), None),
            |channel| {
                (
                    channel.recipient_card(),
                    Some((run.revision(), channel.pin())),
                )
            },
        );
        let new = NewOutboxEntry {
            session_id: stored.session_id.clone(),
            class: REPLY_CLASS.to_owned(),
            recipient,
            text: run.text().expose().to_owned(),
            // The draft and all edits reach this pipeline through the owner's replies.* methods.
            source: TextSource::Owner,
            translation: run.translation_ru().map(|t| t.expose().to_owned()),
            idempotency_key: format!("reply:{}:{}", stored.id, run.revision()),
            cwd: None,
            created_at: now_ms(),
        };
        let entry = self
            .outbox
            .enqueue_reply(new, stored.clone(), previous, pin)
            .await?;
        tracing::info!(reply = %stored.id, entry = %entry, "replies: approved; waiting in the outbox");
        Ok(entry)
    }

    /// Whether the outbox entry holds a reply.
    pub(crate) async fn holds(&self, outbox_id: String) -> Result<bool, RpcError> {
        self.store
            .call(move |db| db.reply_of_outbox(&outbox_id))
            .await
            .map(|found| found.is_some())
            .map_err(store_error)
    }

    /// Sends the reply an approved outbox entry holds, once, and checks the channel. The
    /// entry is already `sending`; the caller records what this returns.
    pub(crate) async fn send_entry(&self, entry: &OutboxEntry) -> ReplySent {
        let outbox_id = entry.id.clone();
        let found = self
            .store
            .call(move |db| db.reply_of_outbox(&outbox_id))
            .await;
        let stored = match found {
            Ok(Some(stored)) => stored,
            Ok(None) | Err(_) => {
                return ReplySent::failed(OutboxFailure::Unsupported, "the reply was not found");
            }
        };
        let mut run = match load(&stored, &self.template) {
            Ok(run) => run,
            Err(_) => {
                return ReplySent::failed(OutboxFailure::Unsupported, "the reply does not read");
            }
        };
        // The owner approved the reply's text; a text changed in the outbox is not it.
        if entry.text != run.text().expose() || entry.edited {
            return ReplySent::failed(
                OutboxFailure::Unsupported,
                "the text was changed in the outbox; edit the reply and approve it again",
            );
        }
        if entry.recipient == run.recipient().expose() {
            return ReplySent::failed(
                OutboxFailure::Unsupported,
                "this reply has no approved channel",
            );
        }
        if self.channels.is_none() && (run.channel() != "telegram" || self.telegram.is_none()) {
            return ReplySent::failed(
                OutboxFailure::Unsupported,
                "no channel for replies is connected",
            );
        }
        let Ok(Some(channel)) = self.prepare(&stored.session_id, &run).await else {
            return ReplySent::failed(
                OutboxFailure::ToolChanged,
                "the approved channel is unavailable or no longer allowed",
            );
        };
        let id = stored.id.clone();
        let revision = run.revision();
        let pin = channel.pin();
        if entry.recipient != channel.recipient_card()
            || !matches!(
                self.store
                    .call(move |db| db.reply_route_matches(&id, revision, &pin))
                    .await,
                Ok(true)
            )
        {
            return ReplySent::failed(
                OutboxFailure::ToolChanged,
                "the channel changed since approval",
            );
        }
        let outcome = self
            .send_once(stored, &mut run, channel, entry.revision)
            .await;
        outcome.unwrap_or_else(|err| {
            tracing::error!(code = ?err.code, "replies: the send could not be recorded");
            ReplySent::failed(
                OutboxFailure::OutcomeUnknown,
                "the send could not be recorded",
            )
        })
    }

    async fn send_once(
        &self,
        mut stored: StoredReply,
        run: &mut ReplyRun,
        channel: Prepared,
        entry_revision: u32,
    ) -> Result<ReplySent, RpcError> {
        // 1. Reserve the key, on the database thread, and save the run as sending.
        let begun = {
            let mut moved = run.clone();
            let mut row = stored.clone();
            let result = self
                .store
                .call(move |db| {
                    // Discovery can await the tool catalog. An owner edit completed in
                    // the meantime invalidates the earlier approval, even with the same body.
                    if db.reply(&row.id)?.as_ref() != Some(&row) {
                        return Ok(None);
                    }
                    let begun = moved.begin_send(&mut DbLedger(db), now_secs());
                    let Ok(data) = serde_json::to_string(&moved.to_saved()) else {
                        return Ok(None);
                    };
                    row.data = data;
                    row.updated_at = now_ms();
                    db.save_reply(&row)?;
                    Ok(Some((begun.map(|_| ()), moved, row)))
                })
                .await
                .map_err(store_error)?;
            let Some(result) = result else {
                return Ok(ReplySent::failed(
                    OutboxFailure::SendFailed,
                    "the approved revision is no longer current",
                ));
            };
            *run = result.1;
            stored = result.2;
            result.0
        };
        if let Err(err) = begun {
            self.emit(&view(&stored, run, &self.template));
            let note = match err {
                RunError::Duplicate { .. } => "already sent to this recipient within the window",
                _ => "the reply is not approved for this text",
            };
            return Ok(ReplySent::failed(OutboxFailure::SendFailed, note));
        }
        // 2. The one send.
        let started = now_secs();
        let entry_id = stored
            .outbox_id
            .as_deref()
            .ok_or_else(|| RpcError::conflict("the approved reply has no outbox entry"))?;
        let sent = channel.send(entry_id, entry_revision).await;
        match sent {
            Ok(id) => {
                run.mark_sent(id.clone(), started)
                    .map_err(|err| run_error(&err))?;
                let receipt = ReplySent {
                    failure: None,
                    note: "sent; awaiting channel check".to_owned(),
                    check: OutboxCheck::ServerId,
                    sent_id: id,
                }
                .result(
                    entry_revision,
                    i64::try_from(started.saturating_mul(1000)).unwrap_or(i64::MAX),
                    0,
                );
                let acknowledged = ReplySent {
                    failure: None,
                    note: receipt.output_tail.clone(),
                    check: receipt.check,
                    sent_id: receipt.sent_id.clone(),
                };
                if let Err(err) = self
                    .record_delivery(&mut stored, run, &receipt, channel.owner_link())
                    .await
                {
                    tracing::warn!(code = ?err.code, "replies: preserving a confirmed receipt in the outbox");
                    return Ok(acknowledged);
                }
                Ok(self.verify_receipt(&mut stored, run, Some(channel), receipt).await.unwrap_or_else(|err| {
                    tracing::warn!(code = ?err.code, "replies: the acknowledged send awaits verification");
                    acknowledged
                }))
            }
            Err(outcome) => {
                let mut moved = run.clone();
                let (back, result) = self
                    .store
                    .call(move |db| {
                        let result = moved.mark_send_failed(outcome, &mut DbLedger(db), now_secs());
                        Ok((moved, result))
                    })
                    .await
                    .map_err(store_error)?;
                *run = back;
                result.map_err(|err| run_error(&err))?;
                stored.data = save_data(run)?;
                stored.updated_at = now_ms();
                let stored = self.save(stored).await?;
                self.emit(&view(&stored, run, &self.template));
                Ok(match outcome {
                    SendOutcome::NotSent => {
                        ReplySent::failed(OutboxFailure::SendFailed, "the channel did not send it")
                    }
                    SendOutcome::Unknown => ReplySent::failed(
                        OutboxFailure::OutcomeUnknown,
                        "whether it left is unknown; it is not sent again on its own",
                    ),
                })
            }
        }
    }

    async fn record_delivery(
        &self,
        stored: &mut StoredReply,
        run: &ReplyRun,
        result: &OutboxResult,
        owner_route: Option<navak_store::TelegramOwnerLink>,
    ) -> Result<(), RpcError> {
        let previous = std::mem::replace(&mut stored.data, save_data(run)?);
        stored.updated_at = now_ms();
        let row = stored.clone();
        let result = result.clone();
        if !self
            .store
            .call(move |db| {
                db.record_reply_delivery(&row, &previous, &result, owner_route.as_ref())
            })
            .await
            .map_err(store_error)?
        {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "the reply or its outbox entry changed during delivery",
            ));
        }
        Ok(())
    }

    async fn verify_receipt(
        &self,
        stored: &mut StoredReply,
        run: &ReplyRun,
        channel: Option<Prepared>,
        mut receipt: OutboxResult,
    ) -> Result<ReplySent, RpcError> {
        struct Reader(Option<Prepared>);
        impl DeliveryChannel for Reader {
            fn find_sent(
                &self,
                query: &LookupQuery<'_>,
            ) -> Result<Vec<FoundMessage>, ChannelError> {
                self.0
                    .as_ref()
                    .ok_or(ChannelError::Unavailable)?
                    .find_sent(query)
            }
        }
        let server_receipt = matches!(channel.as_ref(), Some(Prepared::OwnerChat { .. }));
        let mut checked = run.clone();
        let (checked, delivery) = tokio::task::spawn_blocking(move || {
            let delivery = checked.verify(&Reader(channel), now_secs());
            (checked, delivery)
        })
        .await
        .map_err(|err| RpcError::internal(err.to_string()))?;
        let (stage, _) = stage_name(checked.stage());
        receipt.output_tail = format!("sent; check: {stage}");
        receipt.check = match delivery.map_err(|err| run_error(&err))? {
            Delivery::Verified => OutboxCheck::RemoteMatches,
            Delivery::Failed(_) => OutboxCheck::RemoteDiffers,
            Delivery::Unknown(_) if server_receipt => OutboxCheck::ServerId,
            Delivery::Unknown(_) => OutboxCheck::NotChecked,
        };
        self.record_delivery(stored, &checked, &receipt, None)
            .await?;
        self.emit(&view(stored, &checked, &self.template));
        Ok(ReplySent {
            failure: None,
            note: receipt.output_tail,
            check: receipt.check,
            sent_id: receipt.sent_id,
        })
    }

    /// A persisted send receipt may have outlived the process that was reading its thread.
    pub(crate) async fn recover_checks(&self) {
        let Ok(ids) = self.store.call(|db| db.pending_reply_checks()).await else {
            tracing::error!("replies: pending receipt checks could not be read");
            return;
        };
        for id in ids {
            if let Err(err) = self.recover_check(id).await {
                tracing::warn!(code = ?err.code, "replies: receipt check could not be recorded");
            }
        }
    }

    async fn recover_check(&self, id: String) -> Result<(), RpcError> {
        let mut stored = self.stored(id.clone()).await?;
        let run = load(&stored, &self.template)?;
        let Some(outbox) = stored.outbox_id.clone() else {
            return Ok(());
        };
        let entry = self
            .store
            .call(move |db| db.outbox_entry(&outbox))
            .await
            .map_err(store_error)?;
        let Some(receipt) = entry.result else {
            return Ok(());
        };
        if run.stage() != Stage::Sent || run.sent_id() != receipt.sent_id.as_deref() {
            return Ok(());
        }
        let channel = self.prepare(&stored.session_id, &run).await.ok().flatten();
        let channel = if let Some(channel) = channel {
            let pin = channel.pin();
            let revision = run.revision();
            let matches = self
                .store
                .call(move |db| db.reply_route_matches(&id, revision, &pin))
                .await
                .map_err(store_error)?;
            (matches && entry.recipient == channel.recipient_card()).then_some(channel)
        } else {
            None
        };
        self.verify_receipt(&mut stored, &run, channel, receipt)
            .await?;
        self.outbox.publish_receipt(entry.id).await
    }
}

#[cfg(test)]
mod tests;

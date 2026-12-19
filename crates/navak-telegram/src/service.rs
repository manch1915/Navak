//! The bot as one engine service: start checks, polling, the send queue and the owner's
//! requests, tied together.
//!
//! [`Bot::connect`] reads the token through [`TokenSource`] (no token, no service), checks
//! it with `getMe`, forbids groups with `setMySettings` and sets the command menu.
//! [`Service::run`] then drives three loops in one future (it spawns nothing, so the
//! engine decides where it runs and dropping it stops everything): the [`Poller`], the
//! [`Dispatcher`] and the worker that acts on what the owner sent. The window and the
//! engine talk to the running service through a [`ServiceHandle`]; the service reports
//! through [`ServiceEvent`]s.
//!
//! Who may do what is decided before the worker sees an update: only the linked owner's
//! private chat gets through ([`crate::classify`]), and anything else is counted and
//! dropped without a single request to Telegram or a call into the engine. Buttons are
//! one-time; a decision is recorded by the engine before the press is answered.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::access::{
    Access, AccessError, AccessStatus, Owner, PairingCode, PairingEvent, SharedAccess,
};
use crate::actions::{ButtonAction, Decision, PromptRef};
use crate::api::{ApiConfig, BotApi};
use crate::buttons::{BUTTON_TTL, ButtonError, ButtonKey, ButtonStore, Buttons};
use crate::error::ApiError;
use crate::filter::TextFilter;
use crate::inbound::{Accepted, IgnoreReason, Inbound};
use crate::notify::{BotLang, Notification, Notifier, PlannedButton, Rendered, Texts, short_name};
use crate::owner_delivery::{OwnerRequest, OwnerSendError, OwnerSendPermit, OwnerSender};
use crate::poll::{PollConfig, PollControl, PollEvent, Poller, StopReason};
use crate::ports::{Decided, Delivered, EnginePort, StatePort, TokenSource, Via};
use crate::send::{
    BranchButton, CHAT_INTERVAL, Dispatcher, DropReason, Outgoing, QueueLimits, Queued, SendOutcome,
};
use crate::store::{StoreError, UpdateStore};
use crate::types::{BotCommand, InlineButton, InlineKeyboard, User};
mod voice;

/// Most sessions offered by `/sessions`.
const MAX_LISTED_SESSIONS: usize = 10;
/// Most status messages followed at once.
const MAX_STATUS: usize = 64;
/// Forwarded texts held for "send as is".
const MAX_FORWARDED: usize = 16;
/// Session names remembered.
const MAX_NAMES: usize = 128;
/// Recent button receipts kept for the lifetime of this service generation.
const MAX_DECIDED_BUTTONS: usize = 4096;
/// At most this many recovery edits per interval, leaving room for interactive work.
const CLEANUP_BATCH: u32 = 8;

/// Service settings.
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    /// Bot API client.
    pub api: ApiConfig,
    /// Long polling.
    pub poll: PollConfig,
    /// Language of the bot's texts.
    pub lang: BotLang,
    /// Engine run number, raised by the engine at every start; voids older buttons.
    pub generation: u64,
    /// Lifetime of buttons.
    pub button_ttl: Duration,
    /// Least time between two messages in the chat.
    pub send_interval: Duration,
    /// Send queue limits.
    pub limits: QueueLimits,
    /// How often expired buttons are taken off.
    pub sweep_every: Duration,
    /// Longest wait for an engine call.
    pub engine_timeout: Duration,
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            api: ApiConfig::default(),
            poll: PollConfig::default(),
            lang: BotLang::default(),
            generation: 0,
            button_ttl: BUTTON_TTL,
            send_interval: CHAT_INTERVAL,
            limits: QueueLimits::default(),
            sweep_every: Duration::from_secs(30),
            engine_timeout: Duration::from_secs(10),
        }
    }
}

/// Why the service did not start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StartError {
    /// No token is stored; the bot is off.
    #[error("no bot token is stored")]
    NoToken,
    /// The credential or state store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The Bot API refused or could not be reached (the token was checked with `getMe`).
    #[error(transparent)]
    Api(#[from] ApiError),
}

/// A refused link confirmation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    /// The pairing state refused it.
    #[error(transparent)]
    Access(#[from] AccessError),
    /// The owner could not be stored; nothing was linked.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What the service reports to the engine and the window. Holds no message text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceEvent {
    /// A pairing attempt; [`PairingEvent::Matched`] asks the window for confirmation.
    Pairing(PairingEvent),
    /// An update from someone other than the owner (or from a group, a bot, …) was
    /// dropped; `total` counts them since start, for the window.
    Ignored {
        /// Why.
        reason: IgnoreReason,
        /// Dropped so far.
        total: u64,
    },
    /// Polling fails; it is repeated after a growing pause.
    Trouble {
        /// Failures in a row.
        attempt: u32,
        /// The error, free of the token.
        error: String,
    },
    /// Polling works again.
    Recovered,
    /// The service ended. [`StopReason::Conflict`] means the token is used somewhere else
    /// and [`StopReason::Unauthorized`] that it was revoked: both deserve a notice.
    Stopped(StopReason),
}

/// A bot whose token was checked.
#[derive(Clone)]
pub struct Bot {
    api: BotApi,
    me: User,
}

impl fmt::Debug for Bot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bot")
            .field("api", &self.api)
            .field("username", &self.me.username)
            .finish()
    }
}

impl Bot {
    /// Reads the token, checks it with `getMe`, forbids groups (`setMySettings`) and sets
    /// the command menu. Without a stored token nothing is sent anywhere.
    ///
    /// # Errors
    /// [`StartError::NoToken`], [`StartError::Store`], or [`StartError::Api`] when the
    /// token is refused or the server cannot be reached.
    pub async fn connect(
        tokens: &dyn TokenSource,
        config: &ServiceConfig,
        builder: reqwest::ClientBuilder,
    ) -> Result<Self, StartError> {
        let token = tokens.load_token()?.ok_or(StartError::NoToken)?;
        let api = BotApi::with_client_builder(builder, token, config.api.clone())?;
        let me = api.get_me().await?;
        match api.forbid_groups().await {
            Ok(()) => {}
            Err(ApiError::Unauthorized) => return Err(ApiError::Unauthorized.into()),
            // Groups are refused by the sender filter anyway; a server without the method
            // must not keep the bot off.
            Err(e) => tracing::warn!(error = %e, "telegram: could not forbid groups"),
        }
        let texts = Texts::new(config.lang);
        let commands: Vec<BotCommand> = [
            ("sessions", texts.cmd_sessions()),
            ("help", texts.cmd_help()),
        ]
        .into_iter()
        .filter_map(|(c, d)| BotCommand::new(c, d))
        .collect();
        if let Err(e) = api.set_my_commands(&commands).await {
            tracing::warn!(error = %e, "telegram: could not set the command menu");
        }
        Ok(Self { api, me })
    }

    /// The bot's `@username` without the `@`.
    pub fn username(&self) -> Option<&str> {
        self.me.username.as_deref()
    }

    /// The bot id authenticated by `getMe`, used to scope its durable state.
    pub fn id(&self) -> i64 {
        self.me.id
    }

    /// The client.
    pub fn api(&self) -> &BotApi {
        &self.api
    }
}

/// Requests from the handle to the worker.
#[derive(Debug)]
enum Control {
    VoiceConsent {
        owner: Owner,
        epoch: u64,
        deadline: Instant,
        receipt: tokio::sync::oneshot::Sender<i64>,
    },
    Notify(Owner, u64, Box<Notification>),
    DecidedElsewhere(PromptRef),
    RequestsClosed(Option<String>),
    OutboxChanged(Option<(String, u32)>),
    Linked,
}

/// The engine's and the window's handle on a running service. Clones share it.
#[derive(Clone)]
pub struct ServiceHandle {
    approved: OwnerSender,
    link_epoch: tokio::sync::watch::Sender<u64>,
    ignored: Arc<AtomicU64>,
    access: SharedAccess,
    state: Arc<dyn StatePort>,
    control: mpsc::Sender<Control>,
    poll: PollControl,
    username: Option<String>,
}

/// Space reserved for one notification on the owner's current link.
/// Dropping it releases the slot without publishing anything.
pub struct NoticePermit<'a> {
    slot: mpsc::Permit<'a, Control>,
    handle: &'a ServiceHandle,
    owner: Owner,
    epoch: u64,
}

impl NoticePermit<'_> {
    /// Queues the freshly read notification if this link is still current.
    pub fn send(self, notification: Notification) -> bool {
        if self.handle.access().owner() != Some(self.owner)
            || *self.handle.link_epoch.borrow() != self.epoch
        {
            return false;
        }
        self.slot.send(Control::Notify(
            self.owner,
            self.epoch,
            Box::new(notification),
        ));
        true
    }
}

impl fmt::Debug for ServiceHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceHandle")
            .field("access", &self.access)
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

impl ServiceHandle {
    /// Sends one explicitly approved Outgoing entry to this bot's own private owner.
    /// The caller must first durably claim the entry once, binding the approved text,
    /// authenticated bot id, user id and durable pairing id in that claim.
    /// A positive result is Telegram's message id in the specified private chat.
    ///
    /// # Errors
    /// [`OwnerSendError::NotSent`] for a refused or expired attempt.
    /// [`OwnerSendError::Unknown`] when delivery may already have occurred. A caller
    /// that cancels this future must also treat the outcome as unknown.
    pub async fn send_approved_owner_text(
        &self,
        bot: i64,
        user: i64,
        link_id: &str,
        text: &str,
        permit: OwnerSendPermit,
    ) -> Result<i64, OwnerSendError> {
        let epoch = *self.link_epoch.borrow();
        self.approved
            .send(bot, user, link_id, text, epoch, permit)
            .await
    }

    /// Sends a single silent marker on explicit opt-in and returns Telegram's timestamp.
    ///
    /// # Errors
    /// A closed or busy service, changed private link, timeout or invalid send receipt.
    pub async fn voice_consent_date(&self, user_id: i64) -> Result<i64, StoreError> {
        let failed = || StoreError::new("Telegram did not confirm the voice consent message");
        let owner = Owner {
            user_id,
            chat_id: user_id,
        };
        let epoch = *self.link_epoch.borrow();
        if user_id <= 0 || self.access().owner() != Some(owner) {
            return Err(failed());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let (receipt, confirmed) = tokio::sync::oneshot::channel();
        self.control
            .try_send(Control::VoiceConsent {
                owner,
                epoch,
                deadline,
                receipt,
            })
            .map_err(|_| failed())?;
        let date = tokio::time::timeout_at(deadline, confirmed)
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(failed)?;
        if *self.link_epoch.borrow() != epoch || self.access().owner() != Some(owner) {
            return Err(failed());
        }
        Ok(date)
    }
    /// Content-free count of untrusted updates dropped during this service run.
    pub fn ignored_count(&self) -> u64 {
        self.ignored.load(Ordering::Relaxed)
    }

    fn access(&self) -> std::sync::MutexGuard<'_, Access> {
        self.access.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new pairing code and, when the bot has a username, the `t.me` link with it.
    ///
    /// # Errors
    /// As [`Access::issue_code`].
    pub fn issue_code(&self) -> Result<(PairingCode, Option<String>), AccessError> {
        let code = self.access().issue_code(Instant::now())?;
        let link = self.username.as_deref().map(|u| code.start_link(u));
        Ok((code, link))
    }

    /// The pairing state for the window.
    pub fn status(&self) -> AccessStatus {
        self.access().status(Instant::now())
    }

    /// The window's "link": confirms the account that sent the code and stores only its
    /// `user_id` and `chat_id`.
    ///
    /// # Errors
    /// [`LinkError::Access`] when nothing (or another account) waits;
    /// [`LinkError::Store`] when the owner could not be stored, and then nothing is linked.
    pub fn confirm(&self, user_id: i64) -> Result<Owner, LinkError> {
        let mut access = self.access();
        let owner = access.confirm(user_id, Instant::now())?;
        if let Err(e) = self.state.save_owner(owner) {
            access.unlink();
            return Err(e.into());
        }
        drop(access);
        let _ = self.control.try_send(Control::Linked);
        Ok(owner)
    }

    /// The window's "not me": drops the waiting account and the code.
    pub fn reject(&self) {
        self.access().reject();
    }

    /// The window's "unlink". The bot stops listening to the account before this
    /// returns, even when storing the change fails.
    ///
    /// # Errors
    /// [`StoreError`] when the change could not be stored.
    pub fn unlink(&self) -> Result<(), StoreError> {
        self.access().unlink();
        self.link_epoch
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        let access = self.access();
        if access.owner().is_some() {
            return Ok(());
        }
        self.state.clear_owner()
    }

    /// Queues a notification; `false` when the service is gone or too busy (the event
    /// is then only in the window).
    pub fn notify(&self, notification: Notification) -> bool {
        let Some(owner) = self.access().owner() else {
            return false;
        };
        self.notify_owner(owner, notification)
    }

    /// Queues a notification for the link that subscribed to the engine events.
    pub fn notify_owner(&self, owner: Owner, notification: Notification) -> bool {
        let epoch = *self.link_epoch.borrow();
        if self.access().owner() != Some(owner) {
            return false;
        }
        self.control
            .try_send(Control::Notify(owner, epoch, Box::new(notification)))
            .is_ok()
    }

    /// Wait for space for an engine event while its original owner link is current.
    pub async fn notify_owner_wait(&self, owner: Owner, notification: Notification) -> bool {
        self.reserve_notice(owner)
            .await
            .is_some_and(|slot| slot.send(notification))
    }

    /// Reserves a slot before the caller reads mutable card contents from storage.
    pub async fn reserve_notice(&self, owner: Owner) -> Option<NoticePermit<'_>> {
        let epoch = *self.link_epoch.borrow();
        if self.access().owner() != Some(owner) {
            return None;
        }
        let slot = self.control.reserve().await.ok()?;
        if *self.link_epoch.borrow() != epoch || self.access().owner() != Some(owner) {
            return None;
        }
        Some(NoticePermit {
            slot,
            handle: self,
            owner,
            epoch,
        })
    }

    /// The prompt was decided in the window: its buttons are taken off in Telegram.
    pub fn decided_elsewhere(&self, prompt: PromptRef) -> bool {
        self.control
            .try_send(Control::DecidedElsewhere(prompt))
            .is_ok()
    }

    /// Retires keyboards through the changed revision, or all outgoing keyboards after an event gap.
    pub async fn close_outbox_prompts(&self, through: Option<(String, u32)>) {
        let _ = self.control.send(Control::OutboxChanged(through)).await;
    }

    /// Records a confirmed local answer; wait for space before reading more events.
    pub async fn session_request_answered(&self, id: String) {
        let _ = self
            .control
            .send(Control::DecidedElsewhere(PromptRef::Request(id)))
            .await;
    }

    /// Retires one withdrawn session request, or every open session keyboard after an
    /// event gap. Waits for space so a busy control queue cannot lose the closure.
    pub async fn close_session_requests(&self, request: Option<String>) {
        let _ = self.control.send(Control::RequestsClosed(request)).await;
    }

    /// The machine woke up or the network changed: drop the request in flight and poll
    /// again at once.
    pub fn wake(&self) {
        self.poll.restart();
    }

    /// The bot's `@username` without the `@`.
    pub fn bot_username(&self) -> Option<&str> {
        self.username.as_deref()
    }
}

/// The bot service for one engine run.
pub struct Service<E, B> {
    bot: Bot,
    approved: mpsc::Receiver<OwnerRequest>,
    poller: Poller<BotApi>,
    worker: Worker<E, B>,
    control: mpsc::Receiver<Control>,
    config: ServiceConfig,
}

impl<E, B> fmt::Debug for Service<E, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Service")
            .field("bot", &self.bot)
            .field("generation", &self.config.generation)
            .finish_non_exhaustive()
    }
}

impl<E, B> Service<E, B>
where
    E: EnginePort,
    B: ButtonStore<ButtonAction> + Send,
{
    /// A service around a checked `bot`. The linked owner is read from `state`;
    /// `buttons` holds button records; `filter` is the one every outgoing text passes;
    /// reports go to `events`.
    ///
    /// # Errors
    /// [`StoreError`] when the owner cannot be read.
    pub fn new(
        bot: Bot,
        engine: E,
        buttons: B,
        state: Arc<dyn StatePort>,
        filter: Arc<dyn TextFilter>,
        events: mpsc::Sender<ServiceEvent>,
        config: ServiceConfig,
    ) -> Result<(Self, ServiceHandle), StoreError> {
        let access = match state.load_owner()? {
            Some(owner) => Access::linked(owner),
            None => Access::unlinked(),
        }
        .shared();
        let poller = Poller::new(bot.api.clone(), config.poll.clone(), access.clone());
        let (control_tx, control_rx) = mpsc::channel(256);
        let ignored = Arc::new(AtomicU64::new(0));
        let (link_epoch, voice_epoch) = tokio::sync::watch::channel(0);
        let (approved, approved_rx) = OwnerSender::channel(
            bot.api.clone(),
            bot.me.is_bot.then_some(bot.id()),
            access.clone(),
            state.clone(),
            filter.clone(),
        );
        let handle = ServiceHandle {
            approved,
            link_epoch,
            ignored: Arc::clone(&ignored),
            access: access.clone(),
            state: state.clone(),
            control: control_tx,
            poll: poller.control(),
            username: bot.me.username.clone(),
        };
        let worker = Worker {
            voice_epoch,
            dispatch_epoch: 0,
            voice: None,
            voice_jobs: tokio::task::JoinSet::new(),
            recognizer: None,
            api: bot.api.clone(),
            engine,
            buttons: Buttons::new(buttons, config.generation, Instant::now())
                .with_ttl(config.button_ttl),
            state,
            filter,
            events,
            access,
            notifier: Notifier::new(config.lang),
            generation: config.generation,
            button_ttl: config.button_ttl,
            engine_timeout: config.engine_timeout,
            out: None,
            send_slot: None,
            next_tag: 0,
            purposes: HashMap::new(),
            cleanup: HashMap::new(),
            cleanup_after: None,
            prompts: Vec::new(),
            decided: VecDeque::new(),
            status: HashMap::new(),
            forwarded: VecDeque::new(),
            names: HashMap::new(),
            ignored,
        };
        Ok((
            Self {
                bot,
                approved: approved_rx,
                poller,
                worker,
                control: control_rx,
                config,
            },
            handle,
        ))
    }

    /// Enables voice recognition for this run. Without this port, no audio is fetched.
    pub fn with_voice_recognizer(mut self, recognizer: Arc<dyn crate::VoiceRecognizer>) -> Self {
        self.worker.recognizer = Some(recognizer);
        self
    }

    /// Runs until `cancel` fires or polling stops (`409`, `401`, a store failure), then
    /// reports [`ServiceEvent::Stopped`] and returns why.
    pub async fn run<U: UpdateStore>(self, updates: U, cancel: CancellationToken) -> StopReason {
        let Self {
            bot,
            approved,
            poller,
            mut worker,
            control,
            config,
        } = self;
        let inner = cancel.child_token();
        let (poll_tx, poll_rx) = mpsc::channel(64);
        let (out_tx, out_rx) = mpsc::channel(256);
        let (outcome_tx, outcome_rx) = mpsc::channel(256);
        worker.out = Some(out_tx);
        let events = worker.events.clone();
        let dispatcher = Dispatcher::with_settings(
            bot.api.clone(),
            worker.filter.clone(),
            config.send_interval,
            config.limits,
        )
        .with_owner_requests(approved);
        let poll = async {
            let reason = poller.run(updates, poll_tx, inner.clone()).await;
            inner.cancel();
            reason
        };
        let send = dispatcher.run_for_link(
            out_rx,
            outcome_tx,
            inner.clone(),
            worker.voice_epoch.clone(),
            std::convert::identity,
        );
        let work = async {
            tokio::select! {
                biased;
                () = inner.cancelled() => {}
                () = worker.run(poll_rx, outcome_rx, control, inner.clone()) => {}
            }
            worker.voice_jobs.shutdown().await;
        };
        let (reason, (), ()) = tokio::join!(poll, send, work);
        tracing::info!(?reason, "telegram service stopped");
        let _ = events.try_send(ServiceEvent::Stopped(reason.clone()));
        reason
    }
}

/// What a queued item was for.
#[derive(Debug)]
enum Purpose {
    Status { session_id: String },
    Message { session_id: Option<String> },
    Prompt { session_id: Option<String> },
    RetiredPrompt,
}

/// A message with buttons.
#[derive(Debug)]
struct OpenPrompt {
    owner: Owner,
    link_epoch: u64,
    tag: u64,
    prompt: Option<PromptRef>,
    keys: Vec<ButtonKey>,
    actions: Vec<ButtonAction>,
    branch_button: Option<BranchButton>,
    message_id: Option<i64>,
    text: String,
    expires: Instant,
}

/// An acknowledgement for a retired key. It holds neither the action nor the card text.
struct DecidedButton {
    key: ButtonKey,
    owner: Owner,
    link_epoch: u64,
    message_id: i64,
    expires: Instant,
}

#[derive(Debug, Default)]
struct StatusMessage {
    message_id: Option<i64>,
    pending: Option<String>,
    finished: bool,
}

struct Worker<E, B> {
    recognizer: Option<Arc<dyn crate::VoiceRecognizer>>,
    voice_epoch: tokio::sync::watch::Receiver<u64>,
    dispatch_epoch: u64,
    voice: Option<voice::Draft>,
    voice_jobs: tokio::task::JoinSet<(i64, Option<String>)>,
    api: BotApi,
    engine: E,
    buttons: Buttons<ButtonAction, B>,
    state: Arc<dyn StatePort>,
    filter: Arc<dyn TextFilter>,
    events: mpsc::Sender<ServiceEvent>,
    access: SharedAccess,
    notifier: Notifier,
    generation: u64,
    button_ttl: Duration,
    engine_timeout: Duration,
    out: Option<mpsc::Sender<(u64, Queued)>>,
    send_slot: Option<mpsc::OwnedPermit<(u64, Queued)>>,
    next_tag: u64,
    purposes: HashMap<u64, (Owner, u64, Purpose)>,
    cleanup: HashMap<u64, (i64, i64)>,
    cleanup_after: Option<(i64, i64)>,
    prompts: Vec<OpenPrompt>,
    decided: VecDeque<DecidedButton>,
    status: HashMap<String, StatusMessage>,
    forwarded: VecDeque<(i64, String)>,
    names: HashMap<String, String>,
    ignored: Arc<AtomicU64>,
}

impl<E, B> Worker<E, B>
where
    E: EnginePort,
    B: ButtonStore<ButtonAction> + Send,
{
    async fn run(
        &mut self,
        mut polls: mpsc::Receiver<PollEvent>,
        mut outcomes: mpsc::Receiver<SendOutcome>,
        mut control: mpsc::Receiver<Control>,
        cancel: CancellationToken,
    ) {
        let Some(out) = self.out.clone() else { return };
        let mut link = self.voice_epoch.clone();
        let mut recovery = tokio::time::interval(Duration::from_secs(30));
        recovery.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut sweep = tokio::time::interval(self.button_ttl.min(Duration::from_secs(30)));
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                Ok(()) = link.changed() => self.sync_link(),
                Some(outcome) = outcomes.recv() => { self.sync_link(); self.on_outcome(outcome); }
                // Each incoming event can produce one new owner message, plus best-effort
                // edits or callback answers. Keep its send slot before accepting the event.
                // Outcomes stay readable even if the dispatcher's input is full.
                permit = out.clone().reserve_owned(), if self.send_slot.is_none() => {
                    let Ok(permit) = permit else { return };
                    self.send_slot = Some(permit);
                }
                Some(result) = self.voice_jobs.join_next(), if !self.voice_jobs.is_empty() && self.send_slot.is_some() => {
                    self.sync_link();
                    if let Ok((id, text)) = result { self.voice_recognized(id, text); }
                }
                event = polls.recv(), if self.send_slot.is_some() => match event {
                    Some(event) => { self.sync_link(); self.on_poll(event).await; }
                    None => return,
                },
                Some(request) = control.recv(), if self.send_slot.is_some() => { self.sync_link(); self.on_control(request).await; }
                _ = sweep.tick() => self.sweep(Instant::now()),
                _ = recovery.tick() => self.clear_earlier_prompts(),
            }
        }
    }

    fn owner(&self) -> Option<Owner> {
        self.access
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .owner()
    }

    fn texts(&self) -> Texts {
        self.notifier.texts()
    }

    fn tag(&mut self) -> u64 {
        self.next_tag = self.next_tag.wrapping_add(1);
        self.next_tag
    }

    fn report(&self, event: ServiceEvent) {
        if self.events.try_send(event).is_err() {
            tracing::warn!("telegram: an event for the window was dropped");
        }
    }

    /// Queues `item`; a full or closed queue counts as a dropped item.
    fn push(&mut self, item: impl Into<Queued>, purpose: Option<Purpose>) {
        let queued = item.into();
        let tag = queued.item.tag();
        if let Some(purpose) = purpose
            && let Some(owner) = self.owner()
            && matches!(&queued.item, Outgoing::Send {chat_id,..} if *chat_id == owner.chat_id)
        {
            self.purposes
                .insert(tag, (owner, self.dispatch_epoch, purpose));
        }
        if matches!(&queued.item, Outgoing::Send { .. })
            && let Some(permit) = self.send_slot.take()
        {
            permit.send((self.dispatch_epoch, queued));
            return;
        }
        let queued = self
            .out
            .as_ref()
            .is_some_and(|out| out.try_send((self.dispatch_epoch, queued)).is_ok());
        if !queued {
            self.on_outcome(SendOutcome::Dropped {
                tag,
                reason: DropReason::QueueFull,
            });
        }
    }

    fn say(&mut self, chat_id: i64, text: String, silent: bool, session_id: Option<String>) {
        let tag = self.tag();
        self.push(
            Outgoing::Send {
                tag,
                chat_id,
                text,
                keyboard: None,
                silent,
            },
            Some(Purpose::Message { session_id }),
        );
    }

    fn answer(&mut self, query_id: String, text: &str) {
        let tag = self.tag();
        self.push(
            Outgoing::Answer {
                tag,
                query_id,
                text: Some(text.to_owned()),
            },
            None,
        );
    }

    fn remember_name(&mut self, session_id: &str, name: &str) {
        if self.names.len() >= MAX_NAMES && !self.names.contains_key(session_id) {
            self.names.clear();
        }
        self.names.insert(session_id.to_owned(), name.to_owned());
    }

    fn name_of(&self, session_id: &str) -> String {
        let name = self
            .names
            .get(session_id)
            .map_or(session_id, String::as_str);
        short_name(&*self.filter, name)
    }

    // ---- updates ----------------------------------------------------------------

    async fn on_poll(&mut self, event: PollEvent) {
        match event {
            PollEvent::Update {
                update_id,
                accepted,
                owner,
                handled,
            } => {
                let done = self.on_update(update_id, owner, accepted).await;
                if let Some(handled) = handled {
                    let _ = handled.send(done);
                }
            }
            PollEvent::Trouble { attempt, error, .. } => {
                self.report(ServiceEvent::Trouble { attempt, error });
            }
            PollEvent::Recovered => self.report(ServiceEvent::Recovered),
            PollEvent::Throttled { .. } => {}
        }
    }

    async fn on_update(
        &mut self,
        update_id: i64,
        sender: Option<Owner>,
        accepted: Accepted,
    ) -> bool {
        match accepted {
            Accepted::Owner(inbound) => {
                // A different owner may have linked since receipt, especially on replay.
                if let Some(owner) = sender.filter(|owner| Some(*owner) == self.owner()) {
                    return self.on_owner(owner, update_id, inbound).await;
                }
            }
            Accepted::Pairing(event) => self.report(ServiceEvent::Pairing(event)),
            Accepted::Leave { chat_id } => {
                if let Err(e) = self.api.leave_chat(chat_id).await {
                    tracing::warn!(error = %e, "telegram: could not leave a group");
                }
            }
            Accepted::Ignored(IgnoreReason::Unsupported) => {}
            Accepted::Ignored(reason) => {
                let total = self
                    .ignored
                    .fetch_add(1, Ordering::Relaxed)
                    .saturating_add(1);
                tracing::debug!(?reason, "telegram: update from someone else dropped");
                self.report(ServiceEvent::Ignored { reason, total });
            }
            Accepted::Stale(_) => {
                tracing::debug!("telegram: an old message from the owner was not acted on");
            }
        }
        true
    }

    async fn on_owner(&mut self, owner: Owner, update_id: i64, inbound: Inbound) -> bool {
        let chat = owner.chat_id;
        let via = Via {
            telegram_user_id: owner.user_id,
            update_id,
        };
        match inbound {
            Inbound::Command { name, .. } => match name.as_str() {
                "sessions" => self.list_sessions(chat).await,
                _ => {
                    let help = self.texts().help().to_owned();
                    self.say(chat, help, true, None);
                }
            },
            Inbound::Text { text, reply_to, .. } => {
                if self.voice_edit(owner, reply_to, &text) {
                    return true;
                }
                let Ok(target) = self.state.text_target(owner, update_id, reply_to) else {
                    return false;
                };
                let Some(session_id) = target else {
                    let hint = if reply_to.is_some() {
                        self.texts().unknown_reply()
                    } else {
                        self.texts().need_session()
                    };
                    self.say(chat, hint.to_owned(), true, None);
                    return true;
                };
                return self.deliver(chat, &session_id, &text, via).await;
            }
            Inbound::Forwarded {
                message_id, text, ..
            } => {
                let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
                    return true;
                };
                let Ok(selected) = self.state.selected_session(owner) else {
                    return false;
                };
                let Some(session_id) = selected else {
                    let hint = self.texts().need_session().to_owned();
                    self.say(chat, hint, true, None);
                    return true;
                };
                if self.forwarded.len() >= MAX_FORWARDED {
                    self.forwarded.pop_front();
                }
                self.forwarded.push_back((message_id, text));
                let prompt = format!(
                    "{} «{}»?",
                    self.texts().forwarded_held(),
                    self.name_of(&session_id)
                );
                let label = self.texts().send_as_is().to_owned();
                self.open_prompt(
                    chat,
                    prompt,
                    vec![vec![PlannedButton {
                        label,
                        action: ButtonAction::SendForwarded {
                            forward_id: message_id,
                            session_id: session_id.clone(),
                        },
                    }]],
                    None,
                    true,
                    Some(session_id),
                );
            }
            Inbound::Voice { voice, date, .. } => {
                self.voice_note(owner, update_id, date, voice);
            }
            Inbound::Button {
                query_id,
                message_id,
                key,
            } => return self.on_press(chat, via, query_id, message_id, key).await,
        }
        true
    }

    async fn list_sessions(&mut self, chat: i64) {
        let listed = tokio::time::timeout(self.engine_timeout, self.engine.sessions()).await;
        let sessions = match listed {
            Ok(Ok(sessions)) => sessions,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "telegram: session list failed");
                let text = self.texts().engine_failed().to_owned();
                self.say(chat, text, true, None);
                return;
            }
            Err(_) => {
                let text = self.texts().engine_failed().to_owned();
                self.say(chat, text, true, None);
                return;
            }
        };
        if sessions.is_empty() {
            let text = self.texts().no_sessions().to_owned();
            self.say(chat, text, true, None);
            return;
        }
        let mut rows = Vec::new();
        for session in sessions.into_iter().take(MAX_LISTED_SESSIONS) {
            self.remember_name(&session.id, &session.name);
            let mut label = short_name(&*self.filter, &session.name);
            if session.busy {
                label.push_str(" •");
            }
            rows.push(vec![PlannedButton {
                label,
                action: ButtonAction::PickSession {
                    session_id: session.id,
                },
            }]);
        }
        let text = self.texts().pick_session().to_owned();
        self.open_prompt(chat, text, rows, None, true, None);
    }

    async fn deliver(&mut self, chat: i64, session_id: &str, text: &str, via: Via) -> bool {
        let sent = tokio::time::timeout(
            self.engine_timeout,
            self.engine.send_to_session(session_id, text, via),
        )
        .await;
        let reply = match sent {
            Ok(Ok(Delivered::Accepted)) => format!(
                "{} «{}»",
                self.texts().delivered(),
                self.name_of(session_id)
            ),
            Ok(Ok(Delivered::NoSuchSession)) => {
                if let Some(owner) = self.owner()
                    && self.state.selected_session(owner).ok().flatten().as_deref()
                        == Some(session_id)
                {
                    let _ = self.state.select_session(owner, None);
                }
                self.texts().no_such_session().to_owned()
            }
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "telegram: text for a session failed");
                return false;
            }
            Err(_) => return false,
        };
        self.say(chat, reply, true, Some(session_id.to_owned()));
        true
    }

    async fn on_press(
        &mut self,
        chat: i64,
        via: Via,
        query_id: String,
        message_id: i64,
        key: ButtonKey,
    ) -> bool {
        let t = self.texts();
        let owner = Owner {
            user_id: via.telegram_user_id,
            chat_id: chat,
        };
        let now = Instant::now();
        let epoch = *self.voice_epoch.borrow();
        let Some((prompt, index)) = self
            .prompts
            .iter()
            .find_map(|p| p.keys.iter().position(|k| *k == key).map(|i| (p, i)))
        else {
            let decided = self.decided.iter().any(|receipt| {
                receipt.key == key
                    && receipt.owner == owner
                    && receipt.link_epoch == epoch
                    && receipt.message_id == message_id
                    && self.state.load_owner().ok().flatten() == Some(owner)
                    && self.owner() == Some(owner)
                    && *self.voice_epoch.borrow() == epoch
                    && Instant::now() < receipt.expires
            });
            self.answer(
                query_id,
                if decided {
                    t.already_decided()
                } else {
                    t.expired()
                },
            );
            return true;
        };
        if now >= prompt.expires || prompt.link_epoch != epoch {
            self.answer(query_id, t.expired());
            return true;
        }
        // The owner can press as soon as Telegram shows a message, before sendMessage
        // returns its id. Leave the action pending until the outgoing receipt arrives.
        let Some(shown) = prompt.message_id else {
            return false;
        };
        if (prompt.owner, shown) != (owner, message_id) {
            self.answer(query_id, t.unknown_button());
            return true;
        }
        let expected = prompt.actions[index].clone();
        let action = match self.buttons.resolve(&key, chat, Instant::now()) {
            Ok(action) => action,
            Err(ButtonError::AlreadyUsed) => {
                self.answer(query_id, t.already_decided());
                return true;
            }
            Err(ButtonError::Expired | ButtonError::StaleGeneration) => {
                self.answer(query_id, t.expired());
                if !self.close_prompt_with_key(&key, t.marked_expired()) {
                    let tag = self.tag();
                    self.push(
                        Outgoing::ClearButtons {
                            tag,
                            chat_id: chat,
                            message_id,
                        },
                        None,
                    );
                }
                return true;
            }
            Err(ButtonError::Store(_)) => return false,
            Err(e) => {
                tracing::debug!(error = %e, "telegram: button refused");
                self.answer(query_id, t.unknown_button());
                return true;
            }
        };
        if action != expected || !action.allowed_from_telegram() {
            tracing::warn!("telegram: a button asked for a decision kept for the window");
            self.answer(query_id, t.not_from_telegram());
            return true;
        }
        match action {
            ButtonAction::Voice { voice_id, choice } => {
                self.voice_press(via, message_id, key, query_id, voice_id, choice)
                    .await;
            }
            ButtonAction::Decide { decision, .. } => {
                let prompt = decision.prompt();
                if !self.prompts.iter().any(|p| {
                    p.prompt.as_ref() == Some(&prompt)
                        && p.owner == owner
                        && p.message_id == Some(message_id)
                        && p.keys.contains(&key)
                }) {
                    self.answer(query_id, t.unknown_button());
                    return true;
                }
                // The decision is stored by the engine before the press is answered.
                let decided =
                    tokio::time::timeout(self.engine_timeout, self.engine.decide(&decision, via))
                        .await;
                let (notice, marker, resolved) = match decided {
                    Ok(Ok(Decided::Applied)) => {
                        let marker = if matches!(
                            decision,
                            Decision::Outbox {
                                choice: crate::OutboxChoice::Postpone,
                                ..
                            }
                        ) {
                            t.marked_postponed()
                        } else {
                            t.marked_decided()
                        };
                        (t.applied(), marker, true)
                    }
                    Ok(Ok(Decided::AlreadyDecided)) => {
                        (t.already_decided(), t.marked_decided(), true)
                    }
                    Ok(Ok(Decided::Closed)) => (t.expired(), t.marked_expired(), false),
                    Ok(Ok(Decided::Refused)) => (t.refused(), t.refused(), false),
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "telegram: decision failed");
                        (t.unknown_outcome(), t.unknown_outcome(), false)
                    }
                    Err(_) => (t.unknown_outcome(), t.unknown_outcome(), false),
                };
                self.answer(query_id, notice);
                if let Some(prompt) = self.take_prompt(&key) {
                    if resolved {
                        self.remember_decision(&prompt, message_id);
                    }
                    self.retire(prompt, Some(marker));
                }
            }
            ButtonAction::PickSession { session_id } => {
                let notice = format!("{} «{}»", t.session_picked(), self.name_of(&session_id));
                if self.state.select_session(owner, Some(&session_id)).is_err() {
                    self.answer(query_id, t.engine_failed());
                    return false;
                }
                if self.voice.as_ref().is_some_and(|v| v.session != session_id) {
                    self.discard_voice();
                }
                self.answer(query_id, &notice);
            }
            ButtonAction::SendForwarded {
                forward_id,
                session_id,
            } => {
                let held = self
                    .forwarded
                    .iter()
                    .position(|(id, _)| *id == forward_id)
                    .and_then(|i| self.forwarded.remove(i));
                self.close_prompt_with_key(&key, t.marked_decided());
                match held {
                    Some((_, text)) => {
                        self.answer(query_id, t.applied());
                        if !self.deliver(chat, &session_id, &text, via).await {
                            self.say(chat, t.engine_failed().to_owned(), true, None);
                        }
                    }
                    None => self.answer(query_id, t.forwarded_gone()),
                }
            }
        }
        true
    }

    // ---- notifications and prompts ------------------------------------------------

    async fn on_control(&mut self, request: Control) {
        match request {
            Control::VoiceConsent {
                owner,
                epoch,
                deadline,
                mut receipt,
            } => {
                let mut link = self.voice_epoch.clone();
                if *link.borrow_and_update() != epoch
                    || self.owner() != Some(owner)
                    || self.state.load_owner().ok().flatten() != Some(owner)
                {
                    return;
                }
                let text = crate::FilteredText::from_filter(
                    self.filter.as_ref(),
                    self.texts().voice_consent(),
                );
                // The regular dispatcher retries. This marker must have its own single
                // sendMessage receipt, including the server's private chat and date.
                let sent = tokio::select! {
                    biased;
                    () = receipt.closed() => return,
                    _ = link.changed() => return,
                    () = tokio::time::sleep_until(deadline) => return,
                    sent = self.api.send_message(owner.chat_id,&text,None,true) => sent,
                };
                if let Ok(msg) = sent
                    && msg.message_id > 0
                    && msg.date > 0
                    && msg.chat.id == owner.chat_id
                    && msg.chat.kind == crate::ChatKind::Private
                    && !msg.chat.is_direct_messages
                    && *link.borrow() == epoch
                    && self.owner() == Some(owner)
                    && self.state.load_owner().ok().flatten() == Some(owner)
                {
                    let _ = receipt.send(msg.date);
                }
            }
            Control::Notify(owner, epoch, notification) => {
                if self.owner() == Some(owner) && self.dispatch_epoch == epoch {
                    self.on_notification(owner, *notification);
                }
            }
            close @ (Control::DecidedElsewhere(_)
            | Control::RequestsClosed(_)
            | Control::OutboxChanged(_)) => {
                let answered = matches!(close, Control::DecidedElsewhere(_));
                let marker = if answered {
                    self.texts().marked_decided()
                } else {
                    self.texts().marked_expired()
                };
                let keys: Vec<ButtonKey> = self
                    .prompts
                    .iter()
                    .filter(|p| match (&close, &p.prompt) {
                        (Control::DecidedElsewhere(closed), Some(shown)) => closed == shown,
                        (Control::RequestsClosed(id), Some(PromptRef::Request(shown))) => {
                            id.as_ref().is_none_or(|id| id == shown)
                        }
                        (Control::OutboxChanged(through), Some(PromptRef::Outbox(shown, rev))) => {
                            through
                                .as_ref()
                                .is_none_or(|(id, latest)| shown == id && rev <= latest)
                        }
                        _ => false,
                    })
                    .filter_map(|p| p.keys.first().copied())
                    .collect();
                for key in keys {
                    if let Some(prompt) = self.take_prompt(&key) {
                        if answered && let Some(message_id) = prompt.message_id {
                            self.remember_decision(&prompt, message_id);
                        }
                        self.retire(prompt, Some(marker));
                    }
                }
            }
            Control::Linked => {
                if let Some(owner) = self.owner() {
                    let help = self.texts().help().to_owned();
                    self.say(owner.chat_id, help, false, None);
                }
            }
        }
    }

    fn sync_link(&mut self) {
        let epoch = *self.voice_epoch.borrow();
        if epoch == self.dispatch_epoch {
            return;
        }
        self.dispatch_epoch = epoch;
        self.decided.clear();
        self.voice = None;
        self.voice_jobs.abort_all();
        self.status.clear();
        self.names.clear();
        self.forwarded.clear();
        self.purposes.retain(|_, (_, _, purpose)| {
            matches!(purpose, Purpose::Prompt { .. } | Purpose::RetiredPrompt)
        });
        while let Some(prompt) = self.prompts.pop() {
            self.retire(prompt, None);
        }
    }

    fn on_notification(&mut self, owner: Owner, notification: Notification) {
        let chat = owner.chat_id;
        let session_id = notification.session_id().to_owned();
        match &notification {
            Notification::TurnStatus { session, .. }
            | Notification::TurnFinished { session, .. }
            | Notification::AgentQuestion { session, .. }
            | Notification::PermissionRequest { session, .. }
            | Notification::NewOutbox { session, .. }
            | Notification::OwnerBranchPush { session, .. }
            | Notification::SessionError { session, .. } => {
                let session = session.clone();
                self.remember_name(&session_id, &session);
            }
        }
        let rendered = self.notifier.render(&*self.filter, &notification);
        match notification {
            Notification::TurnStatus { .. } => self.show_status(chat, session_id, rendered.text),
            Notification::TurnFinished { .. } | Notification::SessionError { .. } => {
                self.end_status(chat, &session_id);
                let tag = self.tag();
                self.push(
                    Outgoing::Send {
                        tag,
                        chat_id: chat,
                        text: rendered.text,
                        keyboard: None,
                        silent: rendered.silent,
                    },
                    Some(Purpose::Message {
                        session_id: Some(session_id),
                    }),
                );
            }
            _ => {
                self.open_rendered(
                    chat,
                    rendered,
                    Some(session_id),
                    matches!(notification, Notification::OwnerBranchPush { .. }),
                );
            }
        }
    }

    fn show_status(&mut self, chat: i64, session_id: String, text: String) {
        if let Some(entry) = self.status.get_mut(&session_id) {
            let Some(message_id) = entry.message_id else {
                entry.pending = Some(text);
                return;
            };
            let tag = self.tag();
            self.push(
                Outgoing::EditStatus {
                    tag,
                    chat_id: chat,
                    message_id,
                    text,
                    keyboard: None,
                },
                None,
            );
            return;
        }
        let tracked = self.status.len() < MAX_STATUS;
        if tracked {
            self.status
                .insert(session_id.clone(), StatusMessage::default());
        }
        let tag = self.tag();
        let purpose = if tracked {
            Purpose::Status { session_id }
        } else {
            Purpose::Message {
                session_id: Some(session_id),
            }
        };
        self.push(
            Outgoing::Send {
                tag,
                chat_id: chat,
                text,
                keyboard: None,
                silent: true,
            },
            Some(purpose),
        );
    }

    fn end_status(&mut self, chat: i64, session_id: &str) {
        let Some(entry) = self.status.get_mut(session_id) else {
            return;
        };
        match entry.message_id {
            Some(message_id) => {
                self.status.remove(session_id);
                let tag = self.tag();
                self.push(
                    Outgoing::Delete {
                        tag,
                        chat_id: chat,
                        message_id,
                    },
                    None,
                );
            }
            // Still being sent: deleted once its id is known.
            None => entry.finished = true,
        }
    }

    /// Sends `text` with buttons whose actions are stored under fresh keys.
    fn open_prompt(
        &mut self,
        chat: i64,
        text: String,
        rows: Vec<Vec<PlannedButton>>,
        prompt: Option<PromptRef>,
        silent: bool,
        session_id: Option<String>,
    ) {
        self.open_rendered(
            chat,
            Rendered {
                text,
                buttons: rows,
                prompt,
                silent,
            },
            session_id,
            false,
        );
    }

    fn open_rendered(
        &mut self,
        chat: i64,
        rendered: Rendered,
        session_id: Option<String>,
        owner_branch: bool,
    ) {
        let Rendered {
            text,
            buttons: rows,
            prompt,
            silent,
        } = rendered;
        let link_epoch = self.dispatch_epoch;
        let Some(owner) = self.owner().filter(|owner| owner.chat_id == chat) else {
            return;
        };
        let now = Instant::now();
        let mut keys = Vec::new();
        let mut actions = Vec::new();
        let mut keyboard = InlineKeyboard::default();
        let mut branch_button = None;
        for row in rows {
            let mut buttons = Vec::new();
            for planned in row {
                let guarded = owner_branch
                    && matches!(
                        &planned.action,
                        ButtonAction::Decide {
                            decision: Decision::Outbox {
                                choice: crate::OutboxChoice::Send,
                                ..
                            },
                            ..
                        }
                    );
                let key = if guarded {
                    ButtonKey::random()
                } else {
                    self.buttons.issue(planned.action.clone(), chat, now)
                };
                match key {
                    Ok(key) => {
                        if guarded {
                            branch_button = Some(BranchButton::new(key, planned.label.clone()));
                        }
                        keys.push(key);
                        actions.push(planned.action);
                        buttons.push(InlineButton {
                            text: planned.label,
                            callback_data: key.to_callback_data(),
                        });
                    }
                    Err(e) => tracing::warn!(error = %e, "telegram: a button was not issued"),
                }
            }
            if !buttons.is_empty() {
                keyboard.rows.push(buttons);
            }
        }
        let tag = self.tag();
        let has_buttons = !keys.is_empty();
        if has_buttons {
            self.prompts.push(OpenPrompt {
                owner,
                link_epoch,
                tag,
                prompt,
                keys,
                actions,
                branch_button: branch_button.clone(),
                message_id: None,
                text: text.clone(),
                expires: now + self.button_ttl,
            });
        }
        self.push(
            Queued {
                item: Outgoing::Send {
                    tag,
                    chat_id: chat,
                    text,
                    keyboard: has_buttons.then_some(keyboard),
                    silent,
                },
                branch_button,
            },
            Some(if has_buttons {
                Purpose::Prompt { session_id }
            } else {
                Purpose::Message { session_id }
            }),
        );
    }

    fn take_prompt(&mut self, key: &ButtonKey) -> Option<OpenPrompt> {
        let index = self.prompts.iter().position(|p| p.keys.contains(key))?;
        Some(self.prompts.swap_remove(index))
    }

    fn remember_decision(&mut self, prompt: &OpenPrompt, message_id: i64) {
        for key in &prompt.keys {
            if self.decided.len() >= MAX_DECIDED_BUTTONS {
                self.decided.pop_front();
            }
            self.decided.push_back(DecidedButton {
                key: *key,
                owner: prompt.owner,
                link_epoch: prompt.link_epoch,
                message_id,
                expires: prompt.expires,
            });
        }
    }

    /// Closes the prompt holding `key`: its keys are used up and, once its message is
    /// known, the buttons are replaced by `marker`. Returns whether a prompt was found.
    fn close_prompt_with_key(&mut self, key: &ButtonKey, marker: &str) -> bool {
        let Some(prompt) = self.take_prompt(key) else {
            return false;
        };
        self.retire(prompt, Some(marker));
        true
    }

    fn retire(&mut self, prompt: OpenPrompt, marker: Option<&str>) {
        for key in &prompt.keys {
            if let Err(e) = self.buttons.revoke(key) {
                tracing::warn!(error = %e, "telegram: a button could not be revoked");
            }
        }
        let Some(message_id) = prompt.message_id else {
            if let Some((_, _, purpose)) = self.purposes.get_mut(&prompt.tag) {
                *purpose = Purpose::RetiredPrompt;
            }
            return;
        };
        self.purposes.remove(&prompt.tag);
        let chat_id = prompt.owner.chat_id;
        self.remember_retired(chat_id, message_id);
        let tag = self.tag();
        let item = match marker.filter(|_| prompt.link_epoch == *self.voice_epoch.borrow()) {
            Some(marker) => Outgoing::EditStatus {
                tag,
                chat_id,
                message_id,
                text: format!("{}\n{marker}", prompt.text),
                keyboard: None,
            },
            None => Outgoing::ClearButtons {
                tag,
                chat_id,
                message_id,
            },
        };
        self.cleanup.insert(tag, (chat_id, message_id));
        self.push(item, None);
    }

    fn sweep(&mut self, now: Instant) {
        self.decided.retain(|receipt| now < receipt.expires);
        if self.voice.as_ref().is_some_and(|v| now >= v.expires) {
            self.discard_voice();
        }
        let marker = self.texts().marked_expired();
        let expired: Vec<ButtonKey> = self
            .prompts
            .iter()
            .filter(|p| p.expires <= now)
            .filter_map(|p| p.keys.first().copied())
            .collect();
        for key in expired {
            self.close_prompt_with_key(&key, marker);
        }
    }

    fn remember_retired(&self, chat: i64, message: i64) {
        if let Err(e) = self.state.remember_prompt(None, chat, message) {
            tracing::warn!(error = %e, "telegram: a retired keyboard could not be recorded");
        }
    }

    fn clear_buttons(&mut self, chat_id: i64, message_id: i64) {
        let tag = self.tag();
        self.cleanup.insert(tag, (chat_id, message_id));
        self.push(
            Outgoing::ClearButtons {
                tag,
                chat_id,
                message_id,
            },
            None,
        );
    }

    fn clear_earlier_prompts(&mut self) {
        let limit =
            CLEANUP_BATCH.saturating_sub(u32::try_from(self.cleanup.len()).unwrap_or(u32::MAX));
        if limit == 0 {
            return;
        }
        match self
            .state
            .earlier_prompts(self.generation, self.cleanup_after, limit)
        {
            Ok(earlier) => {
                // Advance past even a failed edit, so one unreachable chat cannot starve later rows.
                self.cleanup_after = if earlier.len() == limit as usize {
                    earlier.last().copied()
                } else {
                    None
                };
                for target in earlier {
                    if !self.cleanup.values().any(|other| *other == target) {
                        self.clear_buttons(target.0, target.1);
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "telegram: earlier buttons could not be read"),
        }
    }

    // ---- outcomes ----------------------------------------------------------------

    fn on_outcome(&mut self, outcome: SendOutcome) {
        match outcome {
            SendOutcome::Sent { tag, message_ids } => {
                let Some(last) = message_ids.last().copied() else {
                    return;
                };
                let Some((owner, epoch, purpose)) = self.purposes.remove(&tag) else {
                    return;
                };
                let current = self.owner() == Some(owner) && epoch == *self.voice_epoch.borrow();
                if !current && !matches!(purpose, Purpose::Prompt { .. } | Purpose::RetiredPrompt) {
                    return;
                }
                match purpose {
                    Purpose::RetiredPrompt => {
                        self.remember_retired(owner.chat_id, last);
                        self.clear_buttons(owner.chat_id, last);
                    }
                    Purpose::Prompt { .. } if !current => {
                        if let Some(index) = self.prompts.iter().position(|p| p.tag == tag) {
                            let mut prompt = self.prompts.swap_remove(index);
                            prompt.message_id = Some(last);
                            self.retire(prompt, None);
                        }
                    }
                    Purpose::Status { session_id } => {
                        self.remember_messages(owner, &message_ids, &session_id);
                        self.status_sent(session_id, last);
                    }
                    Purpose::Message {
                        session_id: Some(session_id),
                    } => self.remember_messages(owner, &message_ids, &session_id),
                    Purpose::Prompt { session_id } => {
                        if let Some(id) = session_id {
                            self.remember_messages(owner, &message_ids, &id);
                        }
                        self.prompt_sent(tag, last);
                    }
                    Purpose::Message { session_id: None } => {}
                }
            }
            SendOutcome::Failed { tag, .. } | SendOutcome::Dropped { tag, .. } => {
                self.cleanup.remove(&tag);
                match self.purposes.remove(&tag).map(|(_, _, purpose)| purpose) {
                    Some(Purpose::Status { session_id }) => {
                        self.status.remove(&session_id);
                    }
                    Some(Purpose::Prompt { .. }) => {
                        // The owner never saw these buttons.
                        if let Some(index) = self.prompts.iter().position(|p| p.tag == tag) {
                            let prompt = self.prompts.swap_remove(index);
                            self.retire(prompt, None);
                        }
                    }
                    _ => {}
                }
            }
            SendOutcome::Done { tag } => {
                if let Some((chat, message)) = self.cleanup.remove(&tag)
                    && let Err(e) = self.state.forget_prompt(chat, message)
                {
                    tracing::warn!(error = %e, "telegram: a cleared keyboard could not be forgotten");
                }
                self.purposes.remove(&tag);
            }
            SendOutcome::Superseded { tag } => {
                self.cleanup.remove(&tag);
                self.purposes.remove(&tag);
            }
        }
    }

    fn remember_messages(&self, owner: Owner, message_ids: &[i64], session_id: &str) {
        for message_id in message_ids {
            if let Err(error) = self.state.remember_message(owner, *message_id, session_id) {
                tracing::warn!(%error, "telegram: could not remember a reply route");
            }
        }
    }

    fn status_sent(&mut self, session_id: String, message_id: i64) {
        let Some(owner) = self.owner() else { return };
        let Some(entry) = self.status.get_mut(&session_id) else {
            return;
        };
        entry.message_id = Some(message_id);
        let pending = entry.pending.take();
        if entry.finished {
            self.status.remove(&session_id);
            let tag = self.tag();
            self.push(
                Outgoing::Delete {
                    tag,
                    chat_id: owner.chat_id,
                    message_id,
                },
                None,
            );
            return;
        }
        if let Some(text) = pending {
            let tag = self.tag();
            self.push(
                Outgoing::EditStatus {
                    tag,
                    chat_id: owner.chat_id,
                    message_id,
                    text,
                    keyboard: None,
                },
                None,
            );
        }
    }

    fn prompt_sent(&mut self, tag: u64, message_id: i64) {
        let Some(position) = self.prompts.iter().position(|p| p.tag == tag) else {
            return;
        };
        let prompt = &mut self.prompts[position];
        if let Some(approval) = prompt.branch_button.take()
            && let Some(index) = prompt.keys.iter().position(|key| *key == approval.key)
        {
            // The random key has no durable action until the queue kept its complete
            // card and Telegram acknowledged that particular message.
            let active = if approval.visible() && Instant::now() < prompt.expires {
                let issued = prompt.expires - self.button_ttl;
                let action = prompt.actions[index].clone();
                self.buttons.record(approval.key, action, prompt.owner.chat_id, issued)
                    .inspect_err(|e| {
                        tracing::warn!(error = %e, "telegram: a branch button could not be recorded");
                    })
                    .is_ok()
            } else {
                false
            };
            if !active {
                prompt.keys.remove(index);
                prompt.actions.remove(index);
            }
        }
        if prompt.keys.is_empty() {
            let prompt = self.prompts.swap_remove(position);
            self.clear_buttons(prompt.owner.chat_id, message_id);
            return;
        }
        prompt.message_id = Some(message_id);
        let owner = self.owner();
        if let Some(owner) = owner
            && let Err(e) =
                self.state
                    .remember_prompt(Some(self.generation), owner.chat_id, message_id)
        {
            tracing::warn!(error = %e, "telegram: a prompt could not be recorded");
        }
    }
}

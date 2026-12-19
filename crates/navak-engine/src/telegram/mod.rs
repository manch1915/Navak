//! The optional Telegram polling service. The engine owns its lifetime and durable ports.

mod branches;
mod notices;
pub(crate) use branches::Branches;
mod requests;
pub(crate) use notices::Notices;
mod settings;
mod storage;
pub(crate) use settings::Settings;
#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use navak_core::model::{DeliveryMode, SessionId, SessionState};
use navak_sessions::SessionManager;
use navak_store::{SessionFilter, Store};
use navak_telegram::{
    ApiError, Bot, BotApi, BotToken, Decided, Decision, Delivered, EngineError, EnginePort,
    Service, ServiceConfig, ServiceEvent, ServiceHandle, SessionInfo, StartError, StopReason,
    StoreError, TextFilter, TokenSource, Via,
};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::secrets::Masking;
use storage::BotStore;

#[derive(Clone)]
pub(crate) struct Token(Option<BotToken>);

fn credential_target(prefix: Option<&str>) -> String {
    format!("{}telegram-bot", prefix.unwrap_or("Navak/"))
}

fn learn_token(masking: &Masking, raw: &str) {
    masking.learn(raw.trim());
    if let Some((_, part)) = raw.trim().split_once(':') {
        masking.learn(part);
    }
}

pub(crate) async fn startup_enabled(store: &Store, fallback: bool) -> navak_store::Result<bool> {
    let enabled = store.call(|db| db.setting(settings::ENABLED)).await?;
    Ok(enabled.as_ref().map_or(fallback, |value| value == "true"))
}

impl Token {
    pub(crate) fn load(prefix: Option<&str>, masking: &Masking) -> Result<Self, StoreError> {
        let target = credential_target(prefix);
        let secret = navak_win::credential::read(&target)
            .map_err(|_| StoreError::new("cannot read Telegram credential"))?;
        // An invalid saved value can still occur in past output. Learn any text before
        // reporting the bot as unconfigured so the owner can replace it in settings.
        let token = if let Some(secret) = &secret {
            let raw = secret
                .expose_str()
                .ok_or_else(|| StoreError::new("invalid Telegram credential encoding"))?
                .trim();
            learn_token(masking, raw);
            BotToken::new(raw).ok()
        } else {
            None
        };
        if secret.is_some() && token.is_none() {
            tracing::warn!("invalid saved Telegram credential");
        }
        Ok(Self(token))
    }

    pub(crate) fn present(&self) -> bool {
        self.0.is_some()
    }
}

impl TokenSource for Token {
    fn load_token(&self) -> Result<Option<BotToken>, StoreError> {
        Ok(self.0.clone())
    }
}

struct Filter(Masking);

impl TextFilter for Filter {
    fn filter(&self, text: &str) -> String {
        match self.0.redactor() {
            Some(redactor) => navak_telegram::mask_paths(&redactor.redact(text).text),
            None => "‹hidden›".into(),
        }
    }
}

/// The ordinary owner message queue; external decisions require a separate checked route.
struct Sessions {
    manager: SessionManager,
    state: BotStore,
    filter: Filter,
    outbox: Option<crate::outbox::Outbox>,
    branches: Branches,
}

impl EnginePort for Sessions {
    async fn sessions(&self) -> Result<Vec<SessionInfo>, EngineError> {
        self.manager
            .sessions(SessionFilter {
                archived: Some(false),
                limit: 10,
                ..Default::default()
            })
            .await
            .map(|rows| {
                rows.into_iter()
                    .map(|row| SessionInfo {
                        id: row.id.0,
                        name: row.title,
                        busy: row.state == SessionState::Active,
                    })
                    .collect()
            })
            .map_err(|_| EngineError::new("cannot list sessions"))
    }

    async fn decide(&self, decision: &Decision, via: Via) -> Result<Decided, EngineError> {
        if let Decision::Outbox {
            outbox_id,
            revision,
            choice,
        } = decision
        {
            return decide_outbox(
                &self.state,
                self.outbox.as_ref(),
                &self.branches,
                outbox_id.clone(),
                *revision,
                *choice,
                via,
            )
            .await;
        }
        requests::decide(&self.manager, &self.state, &self.filter, decision, via).await
    }

    async fn send_to_session(
        &self,
        session: &str,
        text: &str,
        via: Via,
    ) -> Result<Delivered, EngineError> {
        let key = format!(
            "telegram:{}:{}:{}",
            self.state.bot, via.telegram_user_id, via.update_id
        );
        match self
            .manager
            .send_once(
                &SessionId(session.into()),
                text,
                DeliveryMode::AfterTurn,
                &[],
                Some(&key),
            )
            .await
        {
            Ok(_) => Ok(Delivered::Accepted),
            Err(
                navak_sessions::Error::Deleted(_)
                | navak_sessions::Error::Store(navak_store::Error::SessionNotFound(_)),
            ) => Ok(Delivered::NoSuchSession),
            Err(_) => Err(EngineError::new("cannot enqueue session message")),
        }
    }
}

async fn decide_outbox(
    state: &BotStore,
    outbox: Option<&crate::outbox::Outbox>,
    branches: &Branches,
    id: String,
    revision: u32,
    choice: navak_telegram::OutboxChoice,
    via: Via,
) -> Result<Decided, EngineError> {
    use navak_core::outbox::OutboxStep;
    use navak_telegram::OutboxChoice;
    let step = match choice {
        OutboxChoice::Reject => OutboxStep::Reject,
        OutboxChoice::Postpone => OutboxStep::Postpone,
        OutboxChoice::Send => OutboxStep::Approve,
    };
    let Some(outbox) = outbox else {
        return Ok(Decided::Refused);
    };
    let bot = state.bot;
    let (user, update) = (via.telegram_user_id, via.update_id);
    let grant = if step == OutboxStep::Approve {
        branches
            .for_press(&state.db, user, &id, revision, outbox.masking())
            .await
            .map_err(|_| EngineError::new("cannot verify Telegram branch approval"))?
    } else {
        None
    };
    let entry = state
        .db
        .call(move |db| {
            if let Some(grant) = grant {
                return db.telegram_branch_decision(
                    bot,
                    (user, update),
                    &id,
                    revision,
                    &grant,
                    crate::providers::ops::now_ms(),
                );
            }
            db.telegram_outbox_decision(
                bot,
                (user, update),
                &id,
                revision,
                step,
                crate::providers::ops::now_ms(),
            )
        })
        .await
        .map_err(|_| EngineError::new("cannot record Telegram outgoing decision"))?;
    if let Some(entry) = entry {
        outbox.remote_decided(entry).await;
        Ok(Decided::Applied)
    } else {
        Ok(Decided::Refused)
    }
}

pub(crate) struct Running {
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    pub(crate) async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

pub(super) struct BotServices {
    notify: bool,
    notices: Notices,
    providers: Option<crate::providers::Providers>,
}

fn start(
    token: Token,
    store: Store,
    manager: SessionManager,
    masking: Masking,
    handle: watch::Sender<Option<ServiceHandle>>,
    services: BotServices,
    mut config: ServiceConfig,
) -> Running {
    let generation = uuid::Uuid::new_v4().as_u128() as u64 & i64::MAX.cast_unsigned();
    config.generation = generation;
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let task = tokio::spawn(async move {
        let BotServices {
            notify,
            notices,
            providers,
        } = services;
        let live_store = store.clone();
        let live_manager = manager.clone();
        let live_masking = masking.clone();
        let request_store = store.clone();
        let request_filter = Filter(masking.clone());
        let outbox = notices.outbox.clone();
        let branches = notices.branches.clone();
        let ended = run(
            &token,
            store,
            |bot| Sessions {
                manager,
                state: BotStore {
                    db: request_store,
                    bot,
                },
                filter: request_filter,
                outbox,
                branches,
            },
            (masking, providers),
            |running| {
                notices.attach(
                    &running,
                    || live_manager.subscribe(),
                    &live_store,
                    &live_masking,
                );
                handle.send_replace(Some(running));
            },
            config,
            stop,
        )
        .await;
        notices.detach();
        handle.send_replace(None);
        match ended {
            Ok(StopReason::Conflict) | Err(StartError::Api(ApiError::Conflict)) => {
                tracing::warn!("telegram: token in use by another client");
                if notify {
                    let _ = tokio::task::spawn_blocking(|| {
                        navak_notify::notify(&navak_notify::Notification {
                            kind: navak_notify::Kind::Failed,
                            title: "Telegram".into(),
                            body: "Токен бота используется где-то ещё".into(),
                            session_key: "telegram-poll-conflict".into(),
                            session_title: String::new(),
                        })
                    })
                    .await;
                }
            }
            Err(StartError::NoToken) | Ok(StopReason::Cancelled) => {}
            Err(error) => tracing::warn!(%error, "telegram: startup failed"),
            Ok(reason) => tracing::warn!(?reason, "telegram: polling stopped"),
        }
    });
    Running { cancel, task }
}

async fn run<E: EnginePort>(
    token: &dyn TokenSource,
    store: Store,
    engine: impl FnOnce(i64) -> E,
    services: (Masking, Option<crate::providers::Providers>),
    connected: impl FnOnce(ServiceHandle),
    config: ServiceConfig,
    cancel: CancellationToken,
) -> Result<StopReason, StartError> {
    let (masking, providers) = services;
    let mut backoff = Duration::from_secs(1);
    let bot = loop {
        let builder = BotApi::client_builder();
        let builder = if config.api.require_https {
            builder
        } else {
            builder.no_proxy()
        };
        let connect = Bot::connect(token, &config, builder);
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(StopReason::Cancelled),
            result = connect => result,
        };
        match result {
            Ok(bot) => break bot,
            Err(StartError::Api(e)) if e.is_transient() => {
                let wait = if let ApiError::RetryAfter(wait) = e {
                    wait
                } else {
                    backoff
                };
                tokio::select! {
                    () = cancel.cancelled() => return Ok(StopReason::Cancelled),
                    () = tokio::time::sleep(wait) => {}
                }
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
            Err(e) => return Err(e),
        }
    };
    let authenticated_id = bot.id();
    store
        .call(move |db| db.verify_telegram_bot(authenticated_id))
        .await
        .map_err(|_| StoreError::new("cannot record the verified bot id"))?;
    let state = BotStore {
        db: store,
        bot: bot.id(),
    };
    let (events_tx, mut events) = mpsc::channel(64);
    let (service, running) = Service::new(
        bot,
        engine(state.bot),
        state.clone(),
        Arc::new(state.clone()),
        Arc::new(Filter(masking)),
        events_tx,
        config,
    )?;
    let service = match providers {
        Some(providers) => match providers.speech_for_bot(authenticated_id).await {
            Some(speech) => service.with_voice_recognizer(speech),
            None => service,
        },
        None => service,
    };
    connected(running);
    let run = service.run(state, cancel);
    tokio::pin!(run);
    loop {
        tokio::select! {
            reason = &mut run => return Ok(reason),
            Some(event) = events.recv() => if let ServiceEvent::Trouble { attempt, .. } = event {
                tracing::debug!(attempt, "telegram: connection trouble");
            },
        }
    }
}

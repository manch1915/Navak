//! Serializes changes of the bot credential, service lifetime and local pairing.

use std::sync::Arc;

use navak_ipc::{RpcError, SecretValue, TelegramPairing, TelegramSettings, TelegramStatus};
use navak_sessions::SessionManager;
use navak_store::Store;
use navak_telegram::{AccessStatus, BotToken, ServiceHandle};
use tokio::sync::{Mutex, watch};

use super::{Notices, Running, Token};
use crate::handler::store_error;
use crate::secrets::Masking;

/// The explicit switch in the owner's settings overrides the file default.
pub(super) const ENABLED: &str = "telegram.enabled";

struct State {
    enabled: bool,
    closed: bool,
    token: Option<Token>,
    task: Option<Running>,
}

#[derive(Clone)]
pub(crate) struct Settings {
    state: Arc<Mutex<State>>,
    handle: watch::Sender<Option<ServiceHandle>>,
    store: Store,
    manager: SessionManager,
    masking: Masking,
    target: String,
    notify: bool,
    notices: Notices,
    providers: Option<crate::providers::Providers>,
    config: navak_telegram::ServiceConfig,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TelegramSettings")
    }
}

impl Settings {
    pub(crate) fn new(
        store: Store,
        manager: SessionManager,
        masking: Masking,
        prefix: Option<&str>,
        notify: bool,
        initial: (bool, Option<Token>),
    ) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                enabled: initial.0,
                token: initial.1,
                closed: false,
                task: None,
            })),
            handle: watch::channel(None).0,
            target: super::credential_target(prefix),
            store,
            manager,
            masking,
            notify,
            notices: Notices::default(),
            providers: None,
            config: Default::default(),
        }
    }

    pub(crate) fn with_notices(mut self, notices: Notices) -> Self {
        self.notices = notices;
        self
    }

    pub(crate) fn with_providers(mut self, providers: crate::providers::Providers) -> Self {
        self.providers = Some(providers);
        self
    }

    pub(crate) fn handle(&self) -> watch::Receiver<Option<ServiceHandle>> {
        self.handle.subscribe()
    }

    pub(crate) async fn launch(&self) {
        let mut state = self.state.lock().await;
        self.spawn(&mut state);
    }

    fn spawn(&self, state: &mut State) {
        if state.enabled
            && !state.closed
            && state.task.is_none()
            && let Some(token) = &state.token
        {
            state.task = Some(super::start(
                token.clone(),
                self.store.clone(),
                self.manager.clone(),
                self.masking.clone(),
                self.handle.clone(),
                super::BotServices {
                    notify: self.notify,
                    notices: self.notices.clone(),
                    providers: self.providers.clone(),
                },
                self.config.clone(),
            ));
        }
    }

    #[cfg(test)]
    pub(crate) fn use_fixture(&mut self, config: navak_telegram::ServiceConfig) {
        self.config = config;
    }

    pub(crate) async fn stop(&self) {
        let mut state = self.state.lock().await;
        state.closed = true;
        self.notices.detach();
        if let Some(task) = state.task.take() {
            task.stop().await;
        }
    }

    pub(crate) async fn apply(&self, action: TelegramSettings) -> Result<TelegramStatus, RpcError> {
        let mut state = self.state.lock().await;
        if state.closed {
            return Err(RpcError::conflict("Telegram is stopping"));
        }
        let service = self.handle.borrow().clone();
        let current = || {
            service
                .as_ref()
                .ok_or_else(|| RpcError::conflict("Telegram is offline"))
        };
        let mut code = None;
        let mut link = None;
        match action {
            TelegramSettings::Status => {}
            TelegramSettings::SetToken { token } => {
                let raw = token.into_inner();
                let parsed = BotToken::new(&raw)
                    .map_err(|_| RpcError::bad_request("invalid Telegram token"))?;
                if state.token.as_ref().and_then(|t| t.0.as_ref()) != Some(&parsed) {
                    self.disable(&mut state).await?;
                    let masking = self.masking.clone();
                    let target = self.target.clone();
                    tokio::task::spawn_blocking(move || {
                        super::learn_token(&masking, &raw);
                        navak_win::credential::write(&target, &navak_win::Secret::from(raw))
                    })
                    .await
                    .map_err(|_| RpcError::internal("credential worker stopped"))?
                    .map_err(|_| RpcError::internal("cannot save Telegram credential"))?;
                    state.token = Some(Token(Some(parsed)));
                }
                self.enable(&mut state).await?;
            }
            TelegramSettings::SetEnabled { enabled: true } => {
                self.enable(&mut state).await?;
            }
            TelegramSettings::SetEnabled { enabled: false } => self.disable(&mut state).await?,
            TelegramSettings::IssueCode => {
                let (new, url) = current()?
                    .issue_code()
                    .map_err(|_| RpcError::conflict("cannot issue pairing code"))?;
                code = Some(SecretValue::new(new.as_str()));
                link = url.map(SecretValue::new);
            }
            TelegramSettings::Confirm { user_id } => {
                let running = current()?;
                running
                    .confirm(user_id)
                    .map_err(|_| RpcError::conflict("candidate changed or code expired"))?;
                self.notices.attach(
                    running,
                    || self.manager.subscribe(),
                    &self.store,
                    &self.masking,
                );
            }
            TelegramSettings::Reject => current()?.reject(),
            TelegramSettings::SetVoice {
                user_id,
                link_id,
                route,
            } => {
                if !matches!(current()?.status(), AccessStatus::Linked(owner) if owner.user_id == user_id && owner.chat_id == user_id)
                {
                    return Err(RpcError::conflict("the linked account changed"));
                }
                let providers = self
                    .providers
                    .as_ref()
                    .ok_or_else(|| RpcError::bad_request("speech providers are unavailable"))?;
                let service = current()?;
                providers
                    .configure_voice(user_id, link_id, route, async {
                        service.voice_consent_date(user_id).await.map_err(|_| {
                            RpcError::conflict("Telegram could not confirm the voice destination")
                        })
                    })
                    .await?;
                self.notices.detach();
                if let Some(task) = state.task.take() {
                    task.stop().await;
                }
                self.spawn(&mut state);
            }
            TelegramSettings::Unlink => {
                // Drop the old send queue and persistently revoke its session routes
                // before a different account can begin pairing with this bot.
                self.disable(&mut state).await?;
                self.enable(&mut state).await?;
            }
        }
        let current = self.handle.borrow().clone();
        let pairing = match current.as_ref().map(ServiceHandle::status) {
            Some(AccessStatus::Linked(owner)) => TelegramPairing::Linked {
                user_id: owner.user_id,
            },
            Some(AccessStatus::CodeIssued { .. }) => TelegramPairing::Waiting,
            Some(AccessStatus::AwaitingConfirm(candidate)) => TelegramPairing::Candidate {
                user_id: candidate.user_id,
                name: candidate.first_name,
                username: candidate.username,
            },
            _ => TelegramPairing::Unlinked,
        };
        Ok(TelegramStatus {
            voice_link: match pairing {
                TelegramPairing::Linked { user_id } => self
                    .store
                    .call(move |db| db.telegram_voice_link(user_id))
                    .await
                    .map_err(store_error)?,
                _ => None,
            },
            voice: match (&pairing, &self.providers) {
                (TelegramPairing::Linked { user_id }, Some(providers)) => {
                    providers.voice_route(*user_id).await?
                }
                _ => None,
            },
            enabled: state.enabled,
            has_token: state.token.is_some(),
            running: current.is_some(),
            ignored: current.as_ref().map_or(0, ServiceHandle::ignored_count),
            pairing,
            code,
            link,
        })
    }

    async fn enable(&self, state: &mut State) -> Result<(), RpcError> {
        if state.token.is_none() {
            return Err(RpcError::bad_request("set a Telegram token first"));
        }
        self.store
            .call(|db| db.set_setting(ENABLED, "true"))
            .await
            .map_err(|_| RpcError::internal("cannot enable Telegram"))?;
        state.enabled = true;
        if state
            .task
            .as_ref()
            .is_some_and(|task| task.task.is_finished())
        {
            state.task.take();
        }
        self.spawn(state);
        Ok(())
    }

    async fn disable(&self, state: &mut State) -> Result<(), RpcError> {
        self.notices.detach();
        if let Some(task) = state.task.take() {
            task.stop().await;
        }
        self.store
            .call(|db| db.disable_telegram())
            .await
            .map_err(|_| RpcError::internal("cannot persist Telegram shutdown"))?;
        state.enabled = false;
        Ok(())
    }
}
